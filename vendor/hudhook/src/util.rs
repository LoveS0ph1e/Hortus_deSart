//! General-purpose Win32 and DX12 utilities for `hudhook`.

use std::ffi::{c_void, OsString};
use std::fmt::Display;
use std::mem::{size_of, ManuallyDrop};
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::{RwLock, RwLockReadGuard};
use tracing::{debug, error};
use windows::core::{s, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HMODULE, HWND, MAX_PATH, RECT};
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::{
    D3D12GetDebugInterface, ID3D12Debug, ID3D12Device, ID3D12Fence, ID3D12Resource,
    D3D12_FENCE_FLAG_NONE, D3D12_RESOURCE_BARRIER, D3D12_RESOURCE_BARRIER_0,
    D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES, D3D12_RESOURCE_BARRIER_FLAG_NONE,
    D3D12_RESOURCE_BARRIER_TYPE_TRANSITION, D3D12_RESOURCE_STATES,
    D3D12_RESOURCE_TRANSITION_BARRIER,
};
use windows::Win32::Graphics::Dxgi::{
    DXGIGetDebugInterface1, IDXGIInfoQueue, DXGI_DEBUG_ALL, DXGI_INFO_QUEUE_MESSAGE,
};
use windows::Win32::System::LibraryLoader::{
    GetModuleFileNameW, GetModuleHandleExA, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
    GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
};
use windows::Win32::System::Memory::{
    VirtualQuery, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
    PAGE_PROTECTION_FLAGS, PAGE_READONLY, PAGE_READWRITE,
};
use windows::Win32::System::SystemInformation::{GetSystemInfo, SYSTEM_INFO};
use windows::Win32::System::Threading::{
    CreateEventExW, WaitForSingleObjectEx, CREATE_EVENT, EVENT_ALL_ACCESS,
};
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

/// Helper for fallible `windows` APIs that take an out-param with `Default`.
pub fn try_out_param<T, F, E, O>(mut f: F) -> Result<T, E>
where
    T: Default,
    F: FnMut(&mut T) -> Result<O, E>,
{
    let mut t: T = Default::default();
    match f(&mut t) {
        Ok(_) => Ok(t),
        Err(e) => Err(e),
    }
}

/// Helper for fallible `windows` APIs that take an `Option<T>` out-pointer.
pub fn try_out_ptr<T, F, E, O>(mut f: F) -> Result<T, E>
where
    F: FnMut(&mut Option<T>) -> Result<O, E>,
{
    let mut t: Option<T> = None;
    match f(&mut t) {
        Ok(_) => Ok(t.unwrap()),
        Err(e) => Err(e),
    }
}

/// Helper for fallible `windows` APIs that take an output pointer and an error blob pointer.
pub fn try_out_err_blob<T1, T2, F, E, O>(mut f: F) -> Result<T1, (E, Option<T2>)>
where
    F: FnMut(&mut Option<T1>, &mut Option<T2>) -> Result<O, E>,
{
    let mut t1: Option<T1> = None;
    let mut t2: Option<T2> = None;
    match f(&mut t1, &mut t2) {
        Ok(_) => Ok(t1.unwrap()),
        Err(e) => Err((e, t2)),
    }
}

/// Use together with [`try_out_err_blob`] for printing Direct3D error blobs safely (without freeing COM memory as Rust String!).
pub fn print_error_blob<D: Display, E>(msg: D) -> impl Fn((E, Option<ID3DBlob>)) -> E {
    move |(e, err_blob): (E, Option<ID3DBlob>)| {
        if let Some(blob) = err_blob {
            let buf_ptr = unsafe { blob.GetBufferPointer() } as *const u8;
            let buf_size = unsafe { blob.GetBufferSize() };
            if !buf_ptr.is_null() && buf_size > 0 {
                let bytes = unsafe { std::slice::from_raw_parts(buf_ptr, buf_size) };
                let text = String::from_utf8_lossy(bytes);
                error!("{msg}: {text}");
            }
        }
        e
    }
}

/// Enables the Direct3D12 debug interface (best-effort).
pub fn enable_debug_interface() {
    let debug_interface: Result<ID3D12Debug, _> =
        try_out_ptr(|v| unsafe { D3D12GetDebugInterface(v) });

    match debug_interface {
        Ok(debug_interface) => unsafe { debug_interface.EnableDebugLayer() },
        Err(e) => error!("Could not create debug interface: {e:?}"),
    }
}

/// Prints stored DXGI debug messages if the debug info queue is active.
pub fn print_dxgi_debug_messages() {
    let Ok(diq): Result<IDXGIInfoQueue, _> = (unsafe { DXGIGetDebugInterface1(0) }) else {
        return;
    };

    let n = unsafe { diq.GetNumStoredMessages(DXGI_DEBUG_ALL) };
    for i in 0..n {
        let mut msg_len: usize = 0;
        if unsafe { diq.GetMessage(DXGI_DEBUG_ALL, i, None, &mut msg_len as _) }.is_err()
            || msg_len == 0
        {
            continue;
        }
        let mut diqm_buf = vec![0u8; msg_len];
        let pdiqm = diqm_buf.as_mut_ptr() as *mut DXGI_INFO_QUEUE_MESSAGE;
        if unsafe { diq.GetMessage(DXGI_DEBUG_ALL, i, Some(pdiqm), &mut msg_len as _) }.is_err() {
            continue;
        }
        let diqm = unsafe { &*pdiqm };
        if !diqm.pDescription.is_null() && diqm.DescriptionByteLength > 1 {
            debug!(
                "[DIQ] {}",
                String::from_utf8_lossy(unsafe {
                    std::slice::from_raw_parts(diqm.pDescription, diqm.DescriptionByteLength - 1)
                })
            );
        }
    }
    unsafe { diq.ClearStoredMessages(DXGI_DEBUG_ALL) };
}

/// Returns client width and height of a given `HWND`.
pub fn win_size(hwnd: HWND) -> (i32, i32) {
    let mut rect = RECT::default();
    if unsafe { GetClientRect(hwnd, &mut rect) }.is_err() {
        return (0, 0);
    }
    (rect.right - rect.left, rect.bottom - rect.top)
}

/// Returns the path of the current module.
pub fn get_dll_path() -> Option<PathBuf> {
    let mut hmodule = HMODULE::default();
    if let Err(e) = unsafe {
        GetModuleHandleExA(
            GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT | GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
            s!("DllMain"),
            &mut hmodule,
        )
    } {
        error!("get_dll_path: GetModuleHandleExA error: {e:?}");
        return None;
    }

    let mut sz_filename = [0u16; MAX_PATH as usize];
    let len = unsafe { GetModuleFileNameW(hmodule, &mut sz_filename) } as usize;

    Some(OsString::from_wide(&sz_filename[..len]).into())
}

/// Creates a [`D3D12_RESOURCE_BARRIER`] transition. Must be paired with [`drop_barrier`].
pub fn create_barrier(
    resource: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                pResource: ManuallyDrop::new(Some(resource.clone())),
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

/// Drops the COM reference held inside a [`D3D12_RESOURCE_BARRIER`] transition.
pub fn drop_barrier(barrier: D3D12_RESOURCE_BARRIER) {
    let transition = ManuallyDrop::into_inner(unsafe { barrier.Anonymous.Transition });
    let _ = ManuallyDrop::into_inner(transition.pResource);
}

/// Wrapper around `ID3D12Fence` with properly initialized fence counter (`1`, not `0`!).
pub struct Fence {
    fence: ID3D12Fence,
    value: AtomicU64,
    event: HANDLE,
}

unsafe impl Send for Fence {}
unsafe impl Sync for Fence {}

impl Fence {
    /// Construct the fence starting at GPU value `0` and next signal value `1`.
    pub fn new(device: &ID3D12Device) -> windows::core::Result<Self> {
        let fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }?;
        let value = AtomicU64::new(1);
        let event = unsafe {
            CreateEventExW(None, PCWSTR::null(), CREATE_EVENT(0), EVENT_ALL_ACCESS.0)
        }?;

        Ok(Fence { fence, value, event })
    }

    /// Retrieve the underlying `ID3D12Fence`.
    pub fn fence(&self) -> &ID3D12Fence {
        &self.fence
    }

    /// Retrieve the current fence value to signal/wait on.
    pub fn value(&self) -> u64 {
        self.value.load(Ordering::SeqCst)
    }

    /// Atomically advance the fence value for the next GPU submission.
    pub fn incr(&self) {
        self.value.fetch_add(1, Ordering::SeqCst);
    }

    /// Wait until the GPU reaches the current fence value.
    pub fn wait(&self) -> windows::core::Result<()> {
        let value = self.value();
        unsafe {
            if self.fence.GetCompletedValue() < value {
                self.fence.SetEventOnCompletion(value, self.event)?;
                WaitForSingleObjectEx(self.event, u32::MAX, false);
            }
        }

        Ok(())
    }
}

impl Drop for Fence {
    fn drop(&mut self) {
        if !self.event.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.event);
            }
        }
    }
}

/// Returns a slice of up to `limit` readable elements of type `T` starting at `ptr`.
///
/// # Safety
///
/// `ptr` must be non-null and aligned for `T`.
pub unsafe fn readable_region<T>(ptr: *const T, limit: usize) -> &'static [T] {
    unsafe fn is_readable(
        ptr: *const c_void,
        memory_basic_info: &mut MEMORY_BASIC_INFORMATION,
    ) -> bool {
        const PAGE_READABLE: PAGE_PROTECTION_FLAGS = PAGE_PROTECTION_FLAGS(
            PAGE_READONLY.0 | PAGE_READWRITE.0 | PAGE_EXECUTE_READ.0 | PAGE_EXECUTE_READWRITE.0,
        );

        (VirtualQuery(Some(ptr), memory_basic_info, size_of::<MEMORY_BASIC_INFORMATION>()) != 0)
            && (memory_basic_info.Protect & PAGE_READABLE).0 != 0
    }

    let page_size_bytes = {
        let mut system_info = SYSTEM_INFO::default();
        GetSystemInfo(&mut system_info);
        system_info.dwPageSize as usize
    };
    let page_align_mask = page_size_bytes - 1;

    let first_page_addr = (ptr as usize) & !page_align_mask;
    let last_page_addr = (ptr as usize + (limit * size_of::<T>()) - 1) & !page_align_mask;

    let mut memory_basic_info = MEMORY_BASIC_INFORMATION::default();
    for page_addr in (first_page_addr..=last_page_addr).step_by(page_size_bytes) {
        if is_readable(page_addr as _, &mut memory_basic_info) {
            continue;
        }

        let num_readable = page_addr.saturating_sub(ptr as usize) / size_of::<T>();
        return std::slice::from_raw_parts(ptr, num_readable);
    }

    std::slice::from_raw_parts(ptr, limit)
}

/// Barrier to coordinate safe ejection of active hooks.
pub struct HookEjectionBarrier(RwLock<()>);

impl HookEjectionBarrier {
    /// Construct a new ejection barrier.
    pub const fn new() -> Self {
        Self(RwLock::new(()))
    }

    /// Acquire a read guard preventing ejection while a hook callback executes.
    pub fn acquire_ejection_guard(&self) -> RwLockReadGuard<'_, ()> {
        self.0.read()
    }

    /// Block until all active hook callbacks have exited.
    pub fn wait_for_all_guards(&self) {
        let _wait_guard = self.0.write();
    }
}

impl Default for HookEjectionBarrier {
    fn default() -> Self {
        Self::new()
    }
}

//! Hooks for DirectX 12 with dynamic SwapChain format & HDR color-space tracking.

use std::ffi::c_void;
use std::mem::{self, ManuallyDrop};
use std::sync::atomic::Ordering;
use std::sync::OnceLock;

use imgui::Context;
use once_cell::sync::OnceCell;
use parking_lot::Mutex;
use tracing::{debug, error, trace, warn};
use windows::core::{Error, Interface, Result, HRESULT};
use windows::Win32::Foundation::BOOL;
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
use windows::Win32::Graphics::Direct3D12::{
    D3D12CreateDevice, ID3D12CommandList, ID3D12CommandQueue, ID3D12Device, ID3D12Resource,
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMMAND_QUEUE_DESC, D3D12_COMMAND_QUEUE_FLAG_NONE,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709, DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_TYPE, DXGI_FORMAT,
    DXGI_FORMAT_B8G8R8A8_TYPELESS, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_B8G8R8A8_UNORM_SRGB,
    DXGI_FORMAT_R10G10B10A2_TYPELESS, DXGI_FORMAT_R10G10B10A2_UNORM,
    DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R16G16B16A16_TYPELESS,
    DXGI_FORMAT_R8G8B8A8_TYPELESS, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
    DXGI_MODE_DESC, DXGI_MODE_SCALING_UNSPECIFIED, DXGI_MODE_SCANLINE_ORDER_UNSPECIFIED,
    DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, IDXGIFactory2, IDXGIOutput6, IDXGISwapChain, IDXGISwapChain3,
    DXGI_CREATE_FACTORY_FLAGS, DXGI_SWAP_CHAIN_DESC, DXGI_SWAP_CHAIN_FLAG_ALLOW_MODE_SWITCH,
    DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};

use super::{cursor, DummyHwnd};
use crate::mh::MhHook;
use crate::renderer::{D3D12RenderEngine, Pipeline};
use crate::{perform_eject, util, Hooks, ImguiRenderLoop, EJECT_REQUESTED, HOOK_EJECTION_BARRIER};

type DXGISwapChainPresentType =
    unsafe extern "system" fn(this: *mut c_void, sync_interval: u32, flags: u32) -> HRESULT;

type DXGISwapChainResizeBuffersType = unsafe extern "system" fn(
    this: *mut c_void,
    buffer_count: u32,
    width: u32,
    height: u32,
    new_format: DXGI_FORMAT,
    flags: u32,
) -> HRESULT;

type DXGISwapChainSetColorSpace1Type =
    unsafe extern "system" fn(this: *mut c_void, color_space: DXGI_COLOR_SPACE_TYPE) -> HRESULT;

type D3D12CommandQueueExecuteCommandListsType = unsafe extern "system" fn(
    this: *mut c_void,
    num_command_lists: u32,
    command_lists: *mut ID3D12CommandList,
);

struct Trampolines {
    dxgi_swap_chain_present: DXGISwapChainPresentType,
    dxgi_swap_chain_resize_buffers: DXGISwapChainResizeBuffersType,
    dxgi_swap_chain_set_color_space1: Option<DXGISwapChainSetColorSpace1Type>,
    d3d12_command_queue_execute_command_lists: D3D12CommandQueueExecuteCommandListsType,
}

static mut TRAMPOLINES: OnceLock<Trampolines> = OnceLock::new();

#[derive(Debug, Clone, Copy)]
struct CachedSwapChainColorState {
    format: Option<DXGI_FORMAT>,
    explicit_color_space: Option<DXGI_COLOR_SPACE_TYPE>,
    resolved_color_space: DXGI_COLOR_SPACE_TYPE,
    dirty: bool,
}

impl CachedSwapChainColorState {
    const fn new() -> Self {
        Self {
            format: None,
            explicit_color_space: None,
            resolved_color_space: DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
            dirty: true,
        }
    }

    fn reset(&mut self) {
        *self = Self::new();
    }

    /// Resolves effective color space for `rtv_format` with zero per-frame DXGI output queries
    /// on steady-state frames. Invokes `probe_output_hdr` ONLY on init, `ResizeBuffers`, or
    /// swapchain format transitions when `SetColorSpace1` was not yet observed for the format.
    fn sync_format(
        &mut self,
        rtv_format: DXGI_FORMAT,
        force_reprobe: bool,
        probe_output_hdr: impl FnOnce() -> Option<bool>,
    ) -> DXGI_COLOR_SPACE_TYPE {
        let format_changed = self.format != Some(rtv_format);
        if format_changed {
            // Drop any stale SetColorSpace1 value from a prior format (e.g. R10G10B10A2 -> R8G8B8A8).
            self.explicit_color_space = None;
        }

        if !force_reprobe && !format_changed && !self.dirty {
            return self.resolved_color_space;
        }

        let resolved =
            resolve_effective_color_space(rtv_format, self.explicit_color_space, probe_output_hdr);
        self.format = Some(rtv_format);
        self.resolved_color_space = resolved;
        self.dirty = false;
        resolved
    }

    fn on_set_color_space1(
        &mut self,
        rtv_format: DXGI_FORMAT,
        color_space: DXGI_COLOR_SPACE_TYPE,
    ) -> DXGI_COLOR_SPACE_TYPE {
        self.explicit_color_space = Some(color_space);
        self.format = Some(rtv_format);
        let resolved = resolve_effective_color_space(rtv_format, Some(color_space), || None);
        self.resolved_color_space = resolved;
        self.dirty = false;
        resolved
    }
}

/// Pure format-vs-colorspace resolver:
/// - 8-bit SDR formats (`R8G8B8A8_*`, `B8G8R8A8_*`) ALWAYS clamp to SDR `G22_NONE_P709`
///   (never allowing stale HDR10 `G2084` PQ into an 8-bit backbuffer).
/// - 16-bit float (`R16G16B16A16_FLOAT`) defaults to scRGB `G10_NONE_P709` (respects explicit `G22`/`G10`).
/// - 10-bit (`R10G10B10A2_UNORM`) respects explicit `SetColorSpace1` (clamping out `G10`),
///   otherwise consults `probe_output_hdr()` once (defaulting to `G2084` if borderless probe fails).
fn resolve_effective_color_space(
    rtv_format: DXGI_FORMAT,
    explicit_cs: Option<DXGI_COLOR_SPACE_TYPE>,
    probe_output_hdr: impl FnOnce() -> Option<bool>,
) -> DXGI_COLOR_SPACE_TYPE {
    if matches!(
        rtv_format,
        DXGI_FORMAT_R8G8B8A8_UNORM
            | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB
            | DXGI_FORMAT_R8G8B8A8_TYPELESS
            | DXGI_FORMAT_B8G8R8A8_UNORM
            | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB
            | DXGI_FORMAT_B8G8R8A8_TYPELESS
    ) {
        return DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709;
    }

    if matches!(
        rtv_format,
        DXGI_FORMAT_R16G16B16A16_FLOAT | DXGI_FORMAT_R16G16B16A16_TYPELESS
    ) {
        return match explicit_cs {
            Some(cs) if cs == DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709 => cs,
            _ => DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709,
        };
    }

    if matches!(
        rtv_format,
        DXGI_FORMAT_R10G10B10A2_UNORM | DXGI_FORMAT_R10G10B10A2_TYPELESS
    ) {
        if let Some(cs) = explicit_cs {
            return if cs == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020 {
                cs
            } else {
                DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709
            };
        }
        return match probe_output_hdr() {
            Some(true) => DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
            Some(false) => DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
            // Borderless/multi-monitor fallback: R10G10B10A2 swapchains in FromSoft DX12 engines
            // are created specifically for HDR10 ST.2084 PQ output.
            None => DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
        };
    }

    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709
}

static CACHED_SWAP_CHAIN_STATE: Mutex<CachedSwapChainColorState> =
    Mutex::new(CachedSwapChainColorState::new());

enum InitializationContext {
    Empty,
    WithSwapChain(IDXGISwapChain3),
    Complete(IDXGISwapChain3, ID3D12CommandQueue),
    Done,
}

impl InitializationContext {
    fn insert_swap_chain(&mut self, swap_chain: &IDXGISwapChain3) {
        *self = match mem::replace(self, InitializationContext::Empty) {
            InitializationContext::Empty => {
                InitializationContext::WithSwapChain(swap_chain.clone())
            },
            s => s,
        }
    }

    fn insert_command_queue(&mut self, command_queue: &ID3D12CommandQueue) {
        *self = match mem::replace(self, InitializationContext::Empty) {
            InitializationContext::WithSwapChain(swap_chain) => {
                if unsafe { Self::check_command_queue(&swap_chain, command_queue) } {
                    trace!(
                        "Found command queue matching swap chain {swap_chain:?} at \
                         {command_queue:?}"
                    );
                    InitializationContext::Complete(swap_chain, command_queue.clone())
                } else {
                    InitializationContext::WithSwapChain(swap_chain)
                }
            },
            s => s,
        }
    }

    fn get(&self) -> Option<(IDXGISwapChain3, ID3D12CommandQueue)> {
        if let InitializationContext::Complete(swap_chain, command_queue) = self {
            Some((swap_chain.clone(), command_queue.clone()))
        } else {
            None
        }
    }

    fn done(&mut self) {
        if let InitializationContext::Complete(..) = self {
            *self = InitializationContext::Done;
        }
    }

    unsafe fn check_command_queue(
        swap_chain: &IDXGISwapChain3,
        command_queue: &ID3D12CommandQueue,
    ) -> bool {
        let swap_chain_ptr = swap_chain.as_raw() as *mut *mut c_void;
        let readable_ptrs = util::readable_region(swap_chain_ptr, 512);

        match readable_ptrs.iter().position(|&ptr| std::ptr::eq(ptr, command_queue.as_raw())) {
            Some(idx) => {
                debug!(
                    "Found command queue pointer in swap chain struct at offset +0x{:x}",
                    idx * mem::size_of::<usize>(),
                );
                true
            },
            None => {
                warn!(
                    "Couldn't find command queue pointer in swap chain struct ({} out of 512 \
                     pointers were readable)",
                    readable_ptrs.len()
                );
                false
            },
        }
    }
}

static INITIALIZATION_CONTEXT: Mutex<InitializationContext> =
    Mutex::new(InitializationContext::Empty);
static mut PIPELINE: OnceCell<Mutex<Pipeline<D3D12RenderEngine>>> = OnceCell::new();
static mut RENDER_LOOP: OnceCell<Box<dyn ImguiRenderLoop + Send + Sync>> = OnceCell::new();

/// Probes the containing DXGI output ONCE via `IDXGIOutput6::GetDesc1()` to check if the
/// display is actively outputting HDR10 PQ (`G2084_NONE_P2020`).
unsafe fn probe_output_is_hdr10_pq(swap_chain: &IDXGISwapChain3) -> Option<bool> {
    let output = swap_chain.GetContainingOutput().ok()?;
    let output6 = output.cast::<IDXGIOutput6>().ok()?;
    let desc1 = output6.GetDesc1().ok()?;
    Some(desc1.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020)
}

/// Queries swapchain dimensions & format via cheap `GetDesc1()` and returns the cached
/// effective color space (probing `IDXGIOutput6` ONLY when `force_reprobe` is true, on first
/// init, or when the swapchain `Format` actually changes).
unsafe fn query_swap_chain_format_and_colorspace(
    swap_chain: &IDXGISwapChain3,
    force_reprobe: bool,
) -> Result<(DXGI_FORMAT, DXGI_COLOR_SPACE_TYPE, u32, u32)> {
    let desc1 = swap_chain.GetDesc1()?;
    let color_space = CACHED_SWAP_CHAIN_STATE.lock().sync_format(
        desc1.Format,
        force_reprobe,
        || probe_output_is_hdr10_pq(swap_chain),
    );
    Ok((desc1.Format, color_space, desc1.Width, desc1.Height))
}

unsafe fn init_pipeline() -> Result<Mutex<Pipeline<D3D12RenderEngine>>> {
    let Some((swap_chain, command_queue)) = ({ INITIALIZATION_CONTEXT.lock().get() }) else {
        return Err(Error::from_hresult(HRESULT(-1)));
    };

    let hwnd = swap_chain.GetDesc()?.OutputWindow;
    let (rtv_format, color_space, _width, _height) =
        query_swap_chain_format_and_colorspace(&swap_chain, true)?;

    let mut ctx = Context::create();
    let engine = D3D12RenderEngine::new(&command_queue, rtv_format, color_space, &mut ctx)?;

    let Some(render_loop) = RENDER_LOOP.take() else {
        error!("Render loop not yet initialized");
        return Err(Error::from_hresult(HRESULT(-1)));
    };

    let pipeline = Pipeline::new(hwnd, ctx, engine, render_loop).map_err(|(e, render_loop)| {
        let _ = RENDER_LOOP.set(render_loop);
        e
    })?;

    {
        INITIALIZATION_CONTEXT.lock().done();
    }

    Ok(Mutex::new(pipeline))
}

fn render(swap_chain: &IDXGISwapChain3) -> Result<()> {
    unsafe {
        let pipeline = PIPELINE.get_or_try_init(|| init_pipeline())?;

        let Some(mut pipeline) = pipeline.try_lock() else {
            error!("Could not lock pipeline");
            return Err(Error::from_hresult(HRESULT(-1)));
        };

        // Keep RTV format & color space synced via cheap cached GetDesc1() check
        // (zero GetContainingOutput/IDXGIOutput6 calls on steady-state frames).
        if let Ok((rtv_format, color_space, width, height)) =
            query_swap_chain_format_and_colorspace(swap_chain, false)
        {
            pipeline.resize(width, height);
            pipeline.engine_mut().update_swap_chain_state(rtv_format, color_space)?;
        }

        pipeline.prepare_render()?;

        let target: ID3D12Resource =
            swap_chain.GetBuffer(swap_chain.GetCurrentBackBufferIndex())?;

        pipeline.render(target)?;
    }

    Ok(())
}

unsafe extern "system" fn dxgi_swap_chain_present_impl(
    this: *mut c_void,
    sync_interval: u32,
    flags: u32,
) -> HRESULT {
    let _hook_ejection_guard = HOOK_EJECTION_BARRIER.acquire_ejection_guard();

    let borrowed = ManuallyDrop::new(IDXGISwapChain::from_raw(this));
    if let Ok(swap_chain3) = borrowed.cast::<IDXGISwapChain3>() {
        {
            INITIALIZATION_CONTEXT.lock().insert_swap_chain(&swap_chain3);
        }

        if let Err(e) = render(&swap_chain3) {
            if PIPELINE.get().is_some() {
                util::print_dxgi_debug_messages();
                error!("Render error: {e:?}");
            }
        }
    }

    let Trampolines { dxgi_swap_chain_present, .. } =
        TRAMPOLINES.get().expect("DirectX 12 trampolines uninitialized");

    trace!("Call IDXGISwapChain::Present trampoline");
    let result = dxgi_swap_chain_present(this, sync_interval, flags);

    if EJECT_REQUESTED.load(Ordering::SeqCst) {
        perform_eject();
    }

    result
}

unsafe extern "system" fn dxgi_swap_chain_resize_buffers_impl(
    this: *mut c_void,
    buffer_count: u32,
    width: u32,
    height: u32,
    new_format: DXGI_FORMAT,
    flags: u32,
) -> HRESULT {
    let _hook_ejection_guard = HOOK_EJECTION_BARRIER.acquire_ejection_guard();
    let Trampolines { dxgi_swap_chain_resize_buffers, .. } =
        TRAMPOLINES.get().expect("DirectX 12 trampolines uninitialized");

    trace!("Call IDXGISwapChain::ResizeBuffers trampoline");
    let result = dxgi_swap_chain_resize_buffers(this, buffer_count, width, height, new_format, flags);

    if result.is_ok() {
        let borrowed = ManuallyDrop::new(IDXGISwapChain::from_raw(this));
        if let Ok(swap_chain3) = borrowed.cast::<IDXGISwapChain3>() {
            if let Ok((fmt, cs, actual_w, actual_h)) =
                query_swap_chain_format_and_colorspace(&swap_chain3, true)
            {
                if let Some(pipeline_mtx) = PIPELINE.get() {
                    if let Some(mut pipeline) = pipeline_mtx.try_lock() {
                        pipeline.resize(actual_w, actual_h);
                        if let Err(e) = pipeline.engine_mut().update_swap_chain_state(fmt, cs) {
                            error!("Failed updating DX12 state after ResizeBuffers: {e:?}");
                        }
                    }
                }
            }
        }
    }

    result
}

unsafe extern "system" fn dxgi_swap_chain_set_color_space1_impl(
    this: *mut c_void,
    color_space: DXGI_COLOR_SPACE_TYPE,
) -> HRESULT {
    let _hook_ejection_guard = HOOK_EJECTION_BARRIER.acquire_ejection_guard();
    let Trampolines { dxgi_swap_chain_set_color_space1, .. } =
        TRAMPOLINES.get().expect("DirectX 12 trampolines uninitialized");

    let trampoline = dxgi_swap_chain_set_color_space1
        .expect("IDXGISwapChain3::SetColorSpace1 trampoline missing");
    let result = trampoline(this, color_space);

    if result.is_ok() {
        debug!("IDXGISwapChain3::SetColorSpace1 -> {:?}", color_space);
        let borrowed = ManuallyDrop::new(IDXGISwapChain::from_raw(this));
        if let Ok(swap_chain3) = borrowed.cast::<IDXGISwapChain3>() {
            if let Ok(desc1) = swap_chain3.GetDesc1() {
                let effective_cs = CACHED_SWAP_CHAIN_STATE
                    .lock()
                    .on_set_color_space1(desc1.Format, color_space);
                if let Some(pipeline_mtx) = PIPELINE.get() {
                    if let Some(mut pipeline) = pipeline_mtx.try_lock() {
                        if let Err(e) = pipeline
                            .engine_mut()
                            .update_swap_chain_state(desc1.Format, effective_cs)
                        {
                            error!("Failed updating DX12 state after SetColorSpace1: {e:?}");
                        }
                    }
                }
            }
        }
    }

    result
}

unsafe extern "system" fn d3d12_command_queue_execute_command_lists_impl(
    this: *mut c_void,
    num_command_lists: u32,
    command_lists: *mut ID3D12CommandList,
) {
    let _hook_ejection_guard = HOOK_EJECTION_BARRIER.acquire_ejection_guard();

    let borrowed = ManuallyDrop::new(ID3D12CommandQueue::from_raw(this));
    {
        INITIALIZATION_CONTEXT.lock().insert_command_queue(&borrowed);
    }

    let Trampolines { d3d12_command_queue_execute_command_lists, .. } =
        TRAMPOLINES.get().expect("DirectX 12 trampolines uninitialized");

    d3d12_command_queue_execute_command_lists(this, num_command_lists, command_lists);
}

fn get_target_addrs() -> (
    DXGISwapChainPresentType,
    DXGISwapChainResizeBuffersType,
    Option<DXGISwapChainSetColorSpace1Type>,
    D3D12CommandQueueExecuteCommandListsType,
) {
    let dummy_hwnd = DummyHwnd::new();

    let factory: IDXGIFactory2 =
        unsafe { CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)) }.unwrap();
    let adapter = unsafe { factory.EnumAdapters(0) }.unwrap();

    let device: ID3D12Device =
        util::try_out_ptr(|v| unsafe { D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, v) })
            .expect("D3D12CreateDevice failed");

    let command_queue: ID3D12CommandQueue = unsafe {
        device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
            Priority: 0,
            Flags: D3D12_COMMAND_QUEUE_FLAG_NONE,
            NodeMask: 0,
        })
    }
    .unwrap();

    let swap_chain: IDXGISwapChain = match util::try_out_ptr(|v| unsafe {
        let mut desc = DXGI_SWAP_CHAIN_DESC {
            BufferDesc: DXGI_MODE_DESC {
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                ScanlineOrdering: DXGI_MODE_SCANLINE_ORDER_UNSPECIFIED,
                Scaling: DXGI_MODE_SCALING_UNSPECIFIED,
                Width: 640,
                Height: 480,
                RefreshRate: DXGI_RATIONAL { Numerator: 60, Denominator: 1 },
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            OutputWindow: dummy_hwnd.hwnd(),
            Windowed: BOOL(1),
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: DXGI_SWAP_CHAIN_FLAG_ALLOW_MODE_SWITCH.0 as _,
        };
        factory.CreateSwapChain(&command_queue, &mut desc, v).ok()
    }) {
        Ok(swap_chain) => swap_chain,
        Err(e) => {
            util::print_dxgi_debug_messages();
            panic!("{e:?}");
        },
    };

    let present_ptr: DXGISwapChainPresentType =
        unsafe { mem::transmute(swap_chain.vtable().Present) };
    let resize_buffers_ptr: DXGISwapChainResizeBuffersType =
        unsafe { mem::transmute(swap_chain.vtable().ResizeBuffers) };
    let set_color_space1_ptr: Option<DXGISwapChainSetColorSpace1Type> =
        swap_chain.cast::<IDXGISwapChain3>().ok().map(|sc3| unsafe {
            mem::transmute::<_, DXGISwapChainSetColorSpace1Type>(sc3.vtable().SetColorSpace1)
        });
    let cqecl_ptr: D3D12CommandQueueExecuteCommandListsType =
        unsafe { mem::transmute(command_queue.vtable().ExecuteCommandLists) };

    (present_ptr, resize_buffers_ptr, set_color_space1_ptr, cqecl_ptr)
}

/// Hooks for DirectX 12.
pub struct ImguiDx12Hooks(Vec<MhHook>);

impl ImguiDx12Hooks {
    /// Construct DirectX 12 hooks (`Present`, `ResizeBuffers`, `SetColorSpace1`,
    /// and `ExecuteCommandLists`) driving the provided [`ImguiRenderLoop`].
    ///
    /// # Safety
    ///
    /// Installs process-wide DXGI/D3D12 vtable detours via MinHook.
    pub unsafe fn new<T>(t: T) -> Self
    where
        T: ImguiRenderLoop + Send + Sync + 'static,
    {
        let (
            dxgi_swap_chain_present_addr,
            dxgi_swap_chain_resize_buffers_addr,
            dxgi_swap_chain_set_color_space1_addr,
            d3d12_command_queue_execute_command_lists_addr,
        ) = get_target_addrs();

        trace!("IDXGISwapChain::Present = {:p}", dxgi_swap_chain_present_addr as *const c_void);
        let hook_present = MhHook::new(
            dxgi_swap_chain_present_addr as *mut _,
            dxgi_swap_chain_present_impl as *mut _,
        )
        .expect("couldn't create IDXGISwapChain::Present hook");
        let hook_resize_buffers = MhHook::new(
            dxgi_swap_chain_resize_buffers_addr as *mut _,
            dxgi_swap_chain_resize_buffers_impl as *mut _,
        )
        .expect("couldn't create IDXGISwapChain::ResizeBuffers hook");
        let hook_cqecl = MhHook::new(
            d3d12_command_queue_execute_command_lists_addr as *mut _,
            d3d12_command_queue_execute_command_lists_impl as *mut _,
        )
        .expect("couldn't create ID3D12CommandQueue::ExecuteCommandLists hook");

        let mut hooks = vec![hook_present, hook_resize_buffers, hook_cqecl];
        let mut set_cs_trampoline = None;

        if let Some(set_cs_addr) = dxgi_swap_chain_set_color_space1_addr {
            match MhHook::new(set_cs_addr as *mut _, dxgi_swap_chain_set_color_space1_impl as *mut _)
            {
                Ok(hook_set_cs) => {
                    set_cs_trampoline = Some(mem::transmute::<
                        *mut c_void,
                        DXGISwapChainSetColorSpace1Type,
                    >(hook_set_cs.trampoline()));
                    hooks.push(hook_set_cs);
                },
                Err(e) => warn!("Couldn't create IDXGISwapChain3::SetColorSpace1 hook: {e:?}"),
            }
        }

        // Attach surgical user32 SetCursorPos/ClipCursor hooks (100% pass-through unless
        // `hudhook::set_cursor_unlocked(true)` is active for standalone overlay interaction).
        hooks.extend(cursor::create_cursor_hooks());

        let _ = RENDER_LOOP.set(Box::new(t));

        let present_trampoline =
            mem::transmute::<*mut c_void, DXGISwapChainPresentType>(hooks[0].trampoline());
        let resize_trampoline =
            mem::transmute::<*mut c_void, DXGISwapChainResizeBuffersType>(hooks[1].trampoline());
        let cqecl_trampoline = mem::transmute::<
            *mut c_void,
            D3D12CommandQueueExecuteCommandListsType,
        >(hooks[2].trampoline());

        let _ = TRAMPOLINES.set(Trampolines {
            dxgi_swap_chain_present: present_trampoline,
            dxgi_swap_chain_resize_buffers: resize_trampoline,
            dxgi_swap_chain_set_color_space1: set_cs_trampoline,
            d3d12_command_queue_execute_command_lists: cqecl_trampoline,
        });

        Self(hooks)
    }
}

impl Hooks for ImguiDx12Hooks {
    fn from_render_loop<T>(t: T) -> Box<Self>
    where
        Self: Sized,
        T: ImguiRenderLoop + Send + Sync + 'static,
    {
        Box::new(unsafe { Self::new(t) })
    }

    fn hooks(&self) -> &[MhHook] {
        &self.0
    }

    unsafe fn unhook(&mut self) {
        cursor::on_unhook();
        TRAMPOLINES.take();
        if let Some(p) = PIPELINE.take() {
            p.into_inner().cleanup();
        }
        RENDER_LOOP.take();
        CACHED_SWAP_CHAIN_STATE.lock().reset();
        *INITIALIZATION_CONTEXT.lock() = InitializationContext::Empty;
    }
}

impl Drop for ImguiDx12Hooks {
    fn drop(&mut self) {
        cursor::on_unhook();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_color_space_cache_avoids_per_frame_output_probe_and_clamps_sdr() {
        let mut cache = CachedSwapChainColorState::new();
        let mut probe_calls = 0usize;

        // 1. Delayed attach in HDR10 (R10G10B10A2_UNORM, no prior SetColorSpace1):
        // probes output ONCE during init.
        let cs = cache.sync_format(DXGI_FORMAT_R10G10B10A2_UNORM, true, || {
            probe_calls += 1;
            Some(true)
        });
        assert_eq!(cs, DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020);
        assert_eq!(probe_calls, 1);

        // 2. Steady-state Present() frames MUST NOT re-probe DXGI output!
        for _ in 0..120 {
            let steady = cache.sync_format(DXGI_FORMAT_R10G10B10A2_UNORM, false, || {
                probe_calls += 1;
                Some(true)
            });
            assert_eq!(steady, DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020);
        }
        assert_eq!(probe_calls, 1, "steady-state Present must not call IDXGIOutput6 probe");

        // 3. Explicit SetColorSpace1(G2084) on 10-bit, then ResizeBuffers switches to 8-bit SDR
        // without another SetColorSpace1 -> stale G2084 MUST be cleared & clamped to G22!
        let set_hdr = cache.on_set_color_space1(
            DXGI_FORMAT_R10G10B10A2_UNORM,
            DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
        );
        assert_eq!(set_hdr, DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020);

        let after_sdr_resize = cache.sync_format(DXGI_FORMAT_R8G8B8A8_UNORM, true, || {
            probe_calls += 1;
            Some(true)
        });
        assert_eq!(after_sdr_resize, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
        assert_eq!(probe_calls, 1, "8-bit SDR never needs output probe");

        // 4. Even an explicit SetColorSpace1(G2084) on 8-bit BGRA8/RGBA8 is clamped to G22.
        assert_eq!(
            cache.on_set_color_space1(
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
            ),
            DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709
        );

        // 5. 16-bit float resolves directly to scRGB G10 without output probe.
        assert_eq!(
            cache.sync_format(DXGI_FORMAT_R16G16B16A16_FLOAT, true, || {
                probe_calls += 1;
                Some(true)
            }),
            DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709
        );
        assert_eq!(probe_calls, 1);
    }
}

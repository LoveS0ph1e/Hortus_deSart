//! Minimal DX12 HDR-patched `hudhook` (derived from upstream `hudhook 0.8.3`, MIT License).
//!
//! Surgical patches over upstream `hudhook 0.8.3`:
//! 1. Dynamic DX12 SwapChain format across init & `ResizeBuffers` (`GetDesc1().Format`
//!    applied to both PSO `RTVFormats[0]` and `CreateRenderTargetView`).
//! 2. HDR10 ST.2084 PQ & scRGB Pixel Shader with premultiplied alpha blending and
//!    global paper-white luminance atomic (`set_hdr_paper_white_nits` / `hdr_paper_white_nits`).
//! 3. Selective per-message WndProc blocking (`ImguiRenderLoop::should_block_message`).
//! 4. Enlarged shader-visible SRV heap (128 initial slots, auto-growing) + DX12 device,
//!    command queue, and external SRV registration hooks on `RenderContext`.
//! 5. Unified `minhook 0.9` backend (zero duplicate `libminhook.a` symbols) and fixed
//!    DX12 fence initialization + texture re-upload state transitions.

#![allow(clippy::needless_doctest_main)]
#![allow(static_mut_refs)]
#![deny(missing_docs)]

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread;

use imgui::{Context, Io, TextureId, Ui};
use once_cell::sync::OnceCell;
use tracing::{error, trace};
use windows::core::Error;
use windows::Win32::Foundation::{E_NOTIMPL, HINSTANCE, HMODULE, HWND, LPARAM, WPARAM};
use windows::Win32::System::Console::{
    AllocConsole, FreeConsole, GetConsoleMode, GetStdHandle, SetConsoleMode, CONSOLE_MODE,
    ENABLE_VIRTUAL_TERMINAL_PROCESSING, STD_OUTPUT_HANDLE,
};
use windows::Win32::System::LibraryLoader::FreeLibraryAndExitThread;
pub use {imgui, tracing, windows};

use crate::mh::{MH_ApplyQueued, MhHook, MH_STATUS};
use crate::util::HookEjectionBarrier;

pub mod hooks;
pub mod mh;
pub(crate) mod renderer;
pub mod util;

pub use renderer::msg_filter::MessageFilter;

// Global state objects.
static mut MODULE: OnceCell<HINSTANCE> = OnceCell::new();
static mut HUDHOOK: OnceCell<Hudhook> = OnceCell::new();
static CONSOLE_ALLOCATED: AtomicBool = AtomicBool::new(false);
static EJECT_REQUESTED: AtomicBool = AtomicBool::new(false);
static HOOK_EJECTION_BARRIER: HookEjectionBarrier = HookEjectionBarrier::new();

/// Default HDR paper-white luminance in nits (`200.0`).
const DEFAULT_HDR_PAPER_WHITE_NITS: f32 = 200.0;
static HDR_PAPER_WHITE_NITS_BITS: AtomicU32 =
    AtomicU32::new(DEFAULT_HDR_PAPER_WHITE_NITS.to_bits());
static CURSOR_UNLOCKED: AtomicBool = AtomicBool::new(false);

/// Controls whether Win32 `SetCursorPos` and non-null `ClipCursor` calls from the host
/// game are suppressed so the user can freely drag the mouse over a standalone overlay.
///
/// On a `false -> true` transition, immediately calls the original `ClipCursor(NULL)` once
/// (when hooks are installed) to release any active cursor confinement rect.
pub fn set_cursor_unlocked(unlocked: bool) {
    let prev = CURSOR_UNLOCKED.swap(unlocked, Ordering::SeqCst);
    #[cfg(feature = "dx12")]
    if !prev && unlocked {
        hooks::cursor::release_active_cursor_clip();
    }
    #[cfg(not(feature = "dx12"))]
    let _ = prev;
}

/// Returns `true` when Win32 cursor re-centering and confinement are suppressed.
pub fn is_cursor_unlocked() -> bool {
    CURSOR_UNLOCKED.load(Ordering::Acquire)
}

/// Sets the HDR paper-white luminance in nits read by the DX12 HDR10 PQ / scRGB pixel shader.
///
/// Non-finite inputs fall back to `200.0` nits; values are clamped to `[80.0, 1000.0]`.
pub fn set_hdr_paper_white_nits(nits: f32) {
    let clamped = if nits.is_finite() {
        nits.clamp(80.0, 1000.0)
    } else {
        DEFAULT_HDR_PAPER_WHITE_NITS
    };
    HDR_PAPER_WHITE_NITS_BITS.store(clamped.to_bits(), Ordering::Relaxed);
}

/// Returns the current HDR paper-white luminance in nits.
pub fn hdr_paper_white_nits() -> f32 {
    f32::from_bits(HDR_PAPER_WHITE_NITS_BITS.load(Ordering::Relaxed))
}

/// Texture loader and DX12 resource bridge for [`ImguiRenderLoop`] callbacks.
pub trait RenderContext {
    /// Load an RGBA8 texture and return a [`TextureId`] to use in `ImDrawList`.
    fn load_texture(&mut self, data: &[u8], width: u32, height: u32) -> Result<TextureId, Error>;

    /// Upload an RGBA8 image to an existing texture, replacing its content.
    fn replace_texture(
        &mut self,
        texture_id: TextureId,
        data: &[u8],
        width: u32,
        height: u32,
    ) -> Result<(), Error>;

    /// Returns a cloned `ID3D12Device` when running on the DX12 backend.
    #[cfg(feature = "dx12")]
    fn dx12_device(&self) -> Option<windows::Win32::Graphics::Direct3D12::ID3D12Device> {
        None
    }

    /// Returns a cloned `ID3D12CommandQueue` when running on the DX12 backend.
    #[cfg(feature = "dx12")]
    fn dx12_command_queue(
        &self,
    ) -> Option<windows::Win32::Graphics::Direct3D12::ID3D12CommandQueue> {
        None
    }

    /// Allocates an SRV slot in hudhook's shader-visible descriptor heap for a
    /// plugin-owned `ID3D12Resource` (e.g. hardware BC7 DDS or dynamic RGBA8 atlas)
    /// and returns its [`TextureId`].
    #[cfg(feature = "dx12")]
    fn register_dx12_texture(
        &mut self,
        _resource: windows::Win32::Graphics::Direct3D12::ID3D12Resource,
        _srv_desc: &windows::Win32::Graphics::Direct3D12::D3D12_SHADER_RESOURCE_VIEW_DESC,
        _width: u32,
        _height: u32,
    ) -> Result<TextureId, Error> {
        Err(Error::from_hresult(E_NOTIMPL))
    }
}

/// Allocate a Windows console.
pub fn alloc_console() -> Result<(), Error> {
    if !CONSOLE_ALLOCATED.swap(true, Ordering::SeqCst) {
        unsafe { AllocConsole()? };
    }

    Ok(())
}

/// Enable console colors if the console is allocated.
pub fn enable_console_colors() {
    if CONSOLE_ALLOCATED.load(Ordering::SeqCst) {
        unsafe {
            if let Ok(stdout_handle) = GetStdHandle(STD_OUTPUT_HANDLE) {
                let mut current_console_mode = CONSOLE_MODE(0);
                if GetConsoleMode(stdout_handle, &mut current_console_mode).is_ok() {
                    current_console_mode.0 |= ENABLE_VIRTUAL_TERMINAL_PROCESSING.0;
                    let _ = SetConsoleMode(stdout_handle, current_console_mode);
                }
            }
        }
    }
}

/// Free the previously allocated Windows console.
pub fn free_console() -> Result<(), Error> {
    if CONSOLE_ALLOCATED.swap(false, Ordering::SeqCst) {
        unsafe { FreeConsole()? };
    }

    Ok(())
}

/// Disable hooks and eject the DLL.
pub fn eject() {
    trace!("Requesting eject");
    EJECT_REQUESTED.store(true, Ordering::SeqCst);
}

/// Perform the ejection that was previously requested.
unsafe fn perform_eject() {
    trace!("Performing eject");
    if let Err(e) = free_console() {
        error!("{e:?}");
    }

    if let Some(mut hudhook) = HUDHOOK.take() {
        if let Err(e) = hudhook.unapply() {
            error!("Couldn't unapply hooks: {e:?}");
        }
    }

    thread::spawn(|| unsafe {
        HOOK_EJECTION_BARRIER.wait_for_all_guards();

        if let Some(module) = MODULE.take() {
            FreeLibraryAndExitThread(HMODULE(module.0), 0);
        }
        trace!("Finished ejecting!");
    });
}

/// Implement your `imgui` rendering logic via this trait.
pub trait ImguiRenderLoop {
    /// Called once at the first occurrence of the hook.
    fn initialize<'a>(
        &'a mut self,
        _ctx: &mut Context,
        _render_context: &'a mut dyn RenderContext,
    ) {
    }

    /// Called before rendering each frame.
    fn before_render<'a>(
        &'a mut self,
        _ctx: &mut Context,
        _render_context: &'a mut dyn RenderContext,
    ) {
    }

    /// Called every frame to build the ImGui UI.
    fn render(&mut self, ui: &mut Ui);

    /// Called during the window procedure (queued onto render thread).
    fn on_wnd_proc(&self, _hwnd: HWND, _umsg: u32, _wparam: WPARAM, _lparam: LPARAM) {}

    /// Returns coarse message categories to block from propagating to the main window.
    fn message_filter(&self, _io: &Io) -> MessageFilter {
        MessageFilter::empty()
    }

    /// Called synchronously in the hooked `WndProc` to decide whether a specific
    /// message should be swallowed (returning `LRESULT(1)`) instead of calling
    /// `CallWindowProcW` for the host game.
    ///
    /// `imgui` still receives the message via the internal pipeline queue regardless
    /// of this return value. Defaults to `false` (pass through to the game).
    fn should_block_message(&mut self, _u_msg: u32, _wparam: usize, _lparam: isize) -> bool {
        false
    }
}

/// Generic trait for graphics API hooks.
pub trait Hooks {
    /// Construct a boxed instance of the implementor, storing the provided render loop.
    fn from_render_loop<T>(t: T) -> Box<Self>
    where
        Self: Sized,
        T: ImguiRenderLoop + Send + Sync + 'static;

    /// Return the list of hooks to be enabled, in order.
    fn hooks(&self) -> &[MhHook];

    /// Cleanup global data and disable the hooks.
    ///
    /// # Safety
    ///
    /// Caller must ensure no hooked callbacks remain active.
    unsafe fn unhook(&mut self);
}

/// Holds all the activated hooks and manages their lifetime.
pub struct Hudhook(Vec<Box<dyn Hooks>>);
unsafe impl Send for Hudhook {}
unsafe impl Sync for Hudhook {}

impl Hudhook {
    /// Create a builder object.
    pub fn builder() -> HudhookBuilder {
        HudhookBuilder(Hudhook::new())
    }

    fn new() -> Self {
        Hudhook(Vec::new())
    }

    fn hooks(&self) -> impl IntoIterator<Item = &MhHook> {
        self.0.iter().flat_map(|h| h.hooks())
    }

    /// Apply the hooks.
    pub fn apply(self) -> Result<(), MH_STATUS> {
        for hook in self.hooks() {
            unsafe { hook.queue_enable()? };
        }

        unsafe { MH_ApplyQueued()? };

        unsafe {
            let _ = HUDHOOK.set(self);
        }

        Ok(())
    }

    /// Disable and cleanup the hooks (without uninitializing shared global MinHook).
    pub fn unapply(&mut self) -> Result<(), MH_STATUS> {
        trace!("Unapply hook");
        for hook in self.hooks() {
            unsafe { hook.queue_disable()? };
        }

        unsafe { MH_ApplyQueued()? };

        for hook in &mut self.0 {
            unsafe { hook.unhook() };
        }
        trace!("Finished removing hook");

        Ok(())
    }
}

/// Builder object for [`Hudhook`].
pub struct HudhookBuilder(Hudhook);

impl HudhookBuilder {
    /// Add a hook object.
    pub fn with<T: Hooks + 'static>(
        mut self,
        render_loop: impl ImguiRenderLoop + Send + Sync + 'static,
    ) -> Self {
        self.0 .0.push(T::from_render_loop(render_loop));
        self
    }

    /// Save the DLL instance (for [`eject`]).
    pub fn with_hmodule(self, module: HINSTANCE) -> Self {
        unsafe {
            let _ = MODULE.set(module);
        }
        self
    }

    /// Build the [`Hudhook`] object.
    pub fn build(self) -> Hudhook {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct DummyLoop;

    impl ImguiRenderLoop for DummyLoop {
        fn render(&mut self, _ui: &mut Ui) {}
    }

    #[test]
    fn test_default_should_block_message_returns_false() {
        let mut rl = DummyLoop;
        assert!(!rl.should_block_message(0x0201, 0, 0));
        assert!(!rl.should_block_message(0x0100, 0x57, 0));
    }

    #[test]
    fn test_hdr_paper_white_nits_atomic_clamping() {
        let prev = hdr_paper_white_nits();
        set_hdr_paper_white_nits(250.0);
        assert!((hdr_paper_white_nits() - 250.0).abs() < 1e-4);

        set_hdr_paper_white_nits(10.0);
        assert!((hdr_paper_white_nits() - 80.0).abs() < 1e-4);

        set_hdr_paper_white_nits(f32::NAN);
        assert!((hdr_paper_white_nits() - 200.0).abs() < 1e-4);

        set_hdr_paper_white_nits(prev);
    }

    #[test]
    fn test_cursor_unlocked_atomic_state_transitions() {
        let prev = is_cursor_unlocked();
        set_cursor_unlocked(false);
        assert!(!is_cursor_unlocked());

        set_cursor_unlocked(true);
        assert!(is_cursor_unlocked());

        // Idempotent true -> true and clean true -> false transition.
        set_cursor_unlocked(true);
        assert!(is_cursor_unlocked());
        set_cursor_unlocked(false);
        assert!(!is_cursor_unlocked());

        set_cursor_unlocked(prev);
    }
}

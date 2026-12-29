use std::collections::HashMap;
use std::mem;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use imgui::Context;
use once_cell::sync::{Lazy, OnceCell};
use parking_lot::Mutex;
use tracing::error;
use windows::core::{Error, Result, HRESULT};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, DefWindowProcW, SetWindowLongPtrW, GWLP_WNDPROC, WM_INPUT,
};

use crate::renderer::input::{imgui_wnd_proc_impl, WndProcType};
use crate::renderer::RenderEngine;
use crate::{util, ImguiRenderLoop, MessageFilter};

pub(crate) type RenderLoop = Box<dyn ImguiRenderLoop + Send + Sync>;

static PIPELINE_STATES: Lazy<Mutex<HashMap<isize, Arc<PipelineSharedState>>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

#[derive(Debug)]
pub(crate) struct PipelineMessage(
    pub(crate) isize,
    pub(crate) u32,
    pub(crate) WPARAM,
    pub(crate) LPARAM,
);

pub(crate) struct PipelineSharedState {
    pub(crate) message_filter: AtomicU32,
    pub(crate) wnd_proc: WndProcType,
    pub(crate) tx: Mutex<Sender<PipelineMessage>>,
    /// Shared render-loop mutex unlocked during GPU work (`engine.render`), enabling
    /// synchronous per-message `should_block_message` queries directly from `WndProc`.
    pub(crate) render_loop: Arc<Mutex<RenderLoop>>,
}

pub(crate) struct Pipeline<T: RenderEngine> {
    hwnd_raw: isize,
    ctx: Context,
    engine: T,
    render_loop: Arc<Mutex<RenderLoop>>,
    rx: Receiver<PipelineMessage>,
    shared_state: Arc<PipelineSharedState>,
    queue_buffer: OnceCell<Vec<PipelineMessage>>,
    start_of_first_frame: OnceCell<Instant>,
}

impl<T: RenderEngine> Pipeline<T> {
    pub(crate) fn new(
        hwnd: HWND,
        mut ctx: Context,
        mut engine: T,
        mut render_loop: RenderLoop,
    ) -> std::result::Result<Self, (Error, RenderLoop)> {
        let (width, height) = util::win_size(hwnd);

        ctx.io_mut().display_size = [width as f32, height as f32];

        render_loop.initialize(&mut ctx, &mut engine);

        if let Err(e) = engine.setup_fonts(&mut ctx) {
            return Err((e, render_loop));
        }

        let wnd_proc = unsafe {
            #[cfg(target_arch = "x86")]
            type SwlpRet = i32;
            #[cfg(target_arch = "x86_64")]
            type SwlpRet = isize;

            mem::transmute::<SwlpRet, WndProcType>(SetWindowLongPtrW(
                hwnd,
                GWLP_WNDPROC,
                pipeline_wnd_proc as *const () as _,
            ))
        };

        let render_loop = Arc::new(Mutex::new(render_loop));
        let (tx, rx) = mpsc::channel();
        let shared_state = Arc::new(PipelineSharedState {
            message_filter: AtomicU32::new(MessageFilter::empty().bits()),
            wnd_proc,
            tx: Mutex::new(tx),
            render_loop: Arc::clone(&render_loop),
        });

        PIPELINE_STATES.lock().insert(hwnd.0 as isize, Arc::clone(&shared_state));

        let queue_buffer = OnceCell::from(Vec::new());

        Ok(Self {
            hwnd_raw: hwnd.0 as isize,
            ctx,
            engine,
            render_loop,
            rx,
            shared_state,
            queue_buffer,
            start_of_first_frame: OnceCell::new(),
        })
    }

    pub(crate) fn prepare_render(&mut self) -> Result<()> {
        let mut queue_buffer = self.queue_buffer.take().unwrap();
        queue_buffer.clear();
        queue_buffer.extend(self.rx.try_iter());
        queue_buffer.drain(..).for_each(|PipelineMessage(hwnd_raw, umsg, wparam, lparam)| {
            imgui_wnd_proc_impl(HWND(hwnd_raw as *mut std::ffi::c_void), umsg, wparam, lparam, self);
        });
        self.queue_buffer.set(queue_buffer).expect("OnceCell should be empty");

        let message_filter = {
            let rl = self.render_loop.lock();
            rl.message_filter(self.ctx.io())
        };

        self.shared_state.message_filter.store(message_filter.bits(), Ordering::SeqCst);

        let io = self.ctx.io_mut();
        io.nav_active = true;
        io.nav_visible = true;

        {
            let mut rl = self.render_loop.lock();
            rl.before_render(&mut self.ctx, &mut self.engine);
        }

        Ok(())
    }

    pub(crate) fn render(&mut self, render_target: T::RenderTarget) -> Result<()> {
        let delta_time = Instant::now()
            .checked_duration_since(*self.start_of_first_frame.get_or_init(Instant::now))
            .unwrap_or(Duration::ZERO)
            .checked_sub(Duration::from_secs_f64(self.ctx.time()))
            .unwrap_or(Duration::ZERO);

        self.ctx.io_mut().update_delta_time(delta_time);

        let [w, h] = self.ctx.io().display_size;
        let [fsw, fsh] = self.ctx.io().display_framebuffer_scale;

        if (w * fsw) <= 0.0 || (h * fsh) <= 0.0 {
            error!("Insufficient display size: {w}x{h}");
            return Err(Error::from_hresult(HRESULT(-1)));
        }

        let draw_data = {
            let ui = self.ctx.frame();
            {
                let mut rl = self.render_loop.lock();
                rl.render(ui);
            }
            // Drop `render_loop` mutex BEFORE GPU submit/fence wait so `WndProc`
            // `should_block_message` never stalls behind GPU frame completion.
            self.ctx.render()
        };

        self.engine.render(draw_data, render_target)?;

        Ok(())
    }

    pub(crate) fn context(&mut self) -> &mut Context {
        &mut self.ctx
    }

    pub(crate) fn engine_mut(&mut self) -> &mut T {
        &mut self.engine
    }

    pub(crate) fn with_render_loop<R>(&mut self, f: impl FnOnce(&mut RenderLoop) -> R) -> R {
        let mut rl = self.render_loop.lock();
        f(&mut rl)
    }

    pub(crate) fn resize(&mut self, width: u32, height: u32) {
        if width > 0 && height > 0 {
            self.ctx.io_mut().display_size = [width as f32, height as f32];
        }
    }

    pub(crate) fn cleanup(&mut self) {
        let hwnd = HWND(self.hwnd_raw as *mut std::ffi::c_void);
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_WNDPROC, self.shared_state.wnd_proc as usize as _)
        };
        PIPELINE_STATES.lock().remove(&self.hwnd_raw);
    }
}

unsafe extern "system" fn pipeline_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let shared_state = {
        let Some(shared_state_guard) = PIPELINE_STATES.try_lock() else {
            error!("Could not lock shared state in window procedure");
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        };

        let Some(shared_state) = shared_state_guard.get(&(hwnd.0 as isize)) else {
            error!("Could not get shared state for handle {hwnd:?}");
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        };

        Arc::clone(shared_state)
    };

    // Always forward the event to ImGui's internal queue so ImGui stays in sync
    // regardless of whether the host game is allowed to observe the message.
    if let Err(e) =
        shared_state.tx.lock().send(PipelineMessage(hwnd.0 as isize, msg, wparam, lparam))
    {
        error!("Could not send window message through pipeline: {e:?}");
    }

    let message_filter =
        MessageFilter::from_bits_retain(shared_state.message_filter.load(Ordering::SeqCst));
    let blocked_by_filter = message_filter.is_blocking(msg);

    let blocked_by_callback = if blocked_by_filter {
        true
    } else if let Some(mut rl) = shared_state.render_loop.try_lock_for(Duration::from_millis(8)) {
        rl.should_block_message(msg, wparam.0, lparam.0)
    } else {
        false
    };

    if blocked_by_filter || blocked_by_callback {
        if msg == WM_INPUT {
            // Per MSDN WM_INPUT contract, call DefWindowProcW (NOT the game's original
            // WndProc) so Windows frees the kernel HRAWINPUT buffer without forwarding
            // raw mouse deltas to the host game.
            DefWindowProcW(hwnd, msg, wparam, lparam)
        } else {
            LRESULT(1)
        }
    } else {
        CallWindowProcW(Some(shared_state.wnd_proc), hwnd, msg, wparam, lparam)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_wm_input_flows_through_should_block_message_contract() {
        struct WmInputBlocker(bool);
        impl ImguiRenderLoop for WmInputBlocker {
            fn render(&mut self, _ui: &mut imgui::Ui) {}
            fn should_block_message(&mut self, u_msg: u32, _wparam: usize, _lparam: isize) -> bool {
                self.0 && u_msg == WM_INPUT
            }
        }

        let mut blocker = WmInputBlocker(true);
        assert!(blocker.should_block_message(WM_INPUT, 0, 0));
        assert!(!blocker.should_block_message(0x0100, 0x57, 0)); // WM_KEYDOWN 'W' passes

        blocker.0 = false;
        assert!(!blocker.should_block_message(WM_INPUT, 0, 0));
    }
}

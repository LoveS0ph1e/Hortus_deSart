//! Win32 `user32.dll` cursor-unlock hooks (`SetCursorPos` and `ClipCursor`) backed by
//! the unified `minhook 0.9` runtime.
//!
//! - When `crate::is_cursor_unlocked() == false` (normal gameplay & native `Esc` menu):
//!   100% pass-through to the original `SetCursorPos` and `ClipCursor`.
//! - When `crate::is_cursor_unlocked() == true` (standalone `Ctrl+'` overlay open):
//!   - `SetCursorPos` returns `TRUE` (no-op) so the host game cannot re-center the cursor.
//!   - `ClipCursor(rect)` returns `TRUE` (no-op) when `rect` is non-null, and still passes
//!     `ClipCursor(NULL)` through so releasing a clip always succeeds.

use std::ffi::c_void;
use std::mem;
use std::ptr;
use std::sync::atomic::{AtomicPtr, Ordering};

use tracing::{debug, warn};
use windows::core::{s, w};
use windows::Win32::Foundation::{BOOL, RECT, TRUE};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};

use crate::mh::MhHook;
use crate::HOOK_EJECTION_BARRIER;

type SetCursorPosType = unsafe extern "system" fn(x: i32, y: i32) -> BOOL;
type ClipCursorType = unsafe extern "system" fn(rect: *const RECT) -> BOOL;

static SET_CURSOR_POS_ORIG: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
static CLIP_CURSOR_ORIG: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

unsafe extern "system" fn set_cursor_pos_detour(x: i32, y: i32) -> BOOL {
    let _hook_ejection_guard = HOOK_EJECTION_BARRIER.acquire_ejection_guard();
    if crate::is_cursor_unlocked() {
        return TRUE;
    }

    let orig_ptr = SET_CURSOR_POS_ORIG.load(Ordering::Acquire);
    if !orig_ptr.is_null() {
        let orig: SetCursorPosType = mem::transmute(orig_ptr);
        return orig(x, y);
    }

    TRUE
}

unsafe extern "system" fn clip_cursor_detour(rect: *const RECT) -> BOOL {
    let _hook_ejection_guard = HOOK_EJECTION_BARRIER.acquire_ejection_guard();
    if crate::is_cursor_unlocked() && !rect.is_null() {
        return TRUE;
    }

    let orig_ptr = CLIP_CURSOR_ORIG.load(Ordering::Acquire);
    if !orig_ptr.is_null() {
        let orig: ClipCursorType = mem::transmute(orig_ptr);
        return orig(rect);
    }

    TRUE
}

/// Invokes the original `ClipCursor(NULL)` trampoline once to immediately free any
/// active cursor confinement when transitioning `cursor_unlocked` from `false -> true`.
pub(crate) fn release_active_cursor_clip() {
    let orig_ptr = CLIP_CURSOR_ORIG.load(Ordering::Acquire);
    if !orig_ptr.is_null() {
        unsafe {
            let orig: ClipCursorType = mem::transmute(orig_ptr);
            let _ = orig(ptr::null());
        }
    }
}

/// Resolves `user32.dll!SetCursorPos` and `user32.dll!ClipCursor` export addresses.
fn resolve_cursor_targets() -> (Option<*mut c_void>, Option<*mut c_void>) {
    unsafe {
        let user32 = match GetModuleHandleW(w!("user32.dll")) {
            Ok(h) => h,
            Err(_) => match LoadLibraryW(w!("user32.dll")) {
                Ok(h) => h,
                Err(_) => {
                    warn!("user32.dll unavailable; skipping cursor unlock hooks");
                    return (None, None);
                },
            },
        };
        let set_cursor_pos = GetProcAddress(user32, s!("SetCursorPos")).map(|f| f as *mut c_void);
        let clip_cursor = GetProcAddress(user32, s!("ClipCursor")).map(|f| f as *mut c_void);
        (set_cursor_pos, clip_cursor)
    }
}

/// Creates (without enabling yet; caller queues via `Hudhook::apply`) MinHook detours for
/// `user32.dll!SetCursorPos` and `user32.dll!ClipCursor`.
pub(crate) unsafe fn create_cursor_hooks() -> Vec<MhHook> {
    let mut hooks = Vec::with_capacity(2);
    let (set_cursor_pos_addr, clip_cursor_addr) = resolve_cursor_targets();

    if let Some(addr) = set_cursor_pos_addr {
        match MhHook::new(addr, set_cursor_pos_detour as *mut c_void) {
            Ok(hook) => {
                SET_CURSOR_POS_ORIG.store(hook.trampoline(), Ordering::Release);
                debug!("Prepared user32!SetCursorPos cursor-unlock hook at {:p}", addr);
                hooks.push(hook);
            },
            Err(e) => warn!("Couldn't create SetCursorPos hook: {e:?}"),
        }
    }

    if let Some(addr) = clip_cursor_addr {
        match MhHook::new(addr, clip_cursor_detour as *mut c_void) {
            Ok(hook) => {
                CLIP_CURSOR_ORIG.store(hook.trampoline(), Ordering::Release);
                debug!("Prepared user32!ClipCursor cursor-unlock hook at {:p}", addr);
                hooks.push(hook);
            },
            Err(e) => warn!("Couldn't create ClipCursor hook: {e:?}"),
        }
    }

    hooks
}

/// Restores cursor-unlock state on hook teardown.
pub(crate) fn on_unhook() {
    crate::set_cursor_unlocked(false);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_user32_cursor_exports_are_resolvable() {
        let (set_pos, clip) = resolve_cursor_targets();
        assert!(set_pos.is_some(), "user32!SetCursorPos export must resolve");
        assert!(clip.is_some(), "user32!ClipCursor export must resolve");
    }
}

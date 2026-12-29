//! Thin wrapper around the workspace `minhook 0.9` crate so `hudhook` and
//! host engine hooks share a single MinHook table without duplicate C symbols.
#![allow(dead_code, non_snake_case, non_camel_case_types, missing_docs)]

use std::ffi::c_void;

pub use minhook::MH_STATUS;
use minhook::MinHook;
use tracing::error;

pub unsafe fn MH_ApplyQueued() -> Result<(), MH_STATUS> {
    MinHook::apply_queued().map_err(|e| {
        error!("MH_ApplyQueued: {e:?}");
        e
    })
}

/// Structure holding the original function address, detour address, and trampoline address.
pub struct MhHook {
    addr: *mut c_void,
    hook_impl: *mut c_void,
    trampoline: *mut c_void,
}

impl MhHook {
    /// Create a new hook via shared `minhook::MinHook`.
    ///
    /// # Safety
    ///
    /// `addr` must point to a valid hookable function and `hook_impl` must have a matching ABI.
    pub unsafe fn new(addr: *mut c_void, hook_impl: *mut c_void) -> Result<Self, MH_STATUS> {
        let trampoline = MinHook::create_hook(addr, hook_impl).map_err(|e| {
            error!("MH_CreateHook: {e:?}");
            e
        })?;
        Ok(Self { addr, hook_impl, trampoline })
    }

    pub fn trampoline(&self) -> *mut c_void {
        self.trampoline
    }

    /// Queue enabling this hook.
    ///
    /// # Safety
    ///
    /// Caller must ensure enabling the detour is safe for the target process.
    pub unsafe fn queue_enable(&self) -> Result<(), MH_STATUS> {
        MinHook::queue_enable_hook(self.addr).map_err(|e| {
            error!("MH_QueueEnableHook: {e:?}");
            e
        })
    }

    /// Queue disabling this hook.
    ///
    /// # Safety
    ///
    /// Caller must ensure disabling the detour is safe for the target process.
    pub unsafe fn queue_disable(&self) -> Result<(), MH_STATUS> {
        MinHook::queue_disable_hook(self.addr).map_err(|e| {
            error!("MH_QueueDisableHook: {e:?}");
            e
        })
    }
}

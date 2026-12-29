use std::cell::Cell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use minhook::{MinHook, MH_STATUS};
use thiserror::Error;
use windows::core::{w, PCWSTR};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;

use crate::hooks::{enumerate_pe_text_sections, resolve_rel32_call, resolve_rip_rel32, scan_aob};
use crate::state::{ActiveOverride, WardrobeState};

// ============================================================================
// Verified Retail AOB Signatures (`nightreign.exe`, TimeDateStamp=0x69E0DC2A)
// Every primary pattern was proven to yield `hits == 1` across all `.text`
// sections of the full 118 MB retail executable (zero blind RVA hooking!).
// ============================================================================

/// `PlayerIns::UpdateParts` (retail RVA `0x00670C40`, hits == 1).
const AOB_UPDATE_PARTS: &str =
    "40 57 48 83 EC 50 48 83 B9 78 06 00 00 00 48 8B F9 0F 84 ?? ?? ?? ?? 48 8B 81 A0 05 00 00";

/// Local CALL inside `PlayerIns::UpdateParts` invoking `PartsRequestManager::ProcessRequests`.
/// `E8` opcode sits at relative offset +32 from match start.
const AOB_UPDATE_PARTS_CALL_PR: &str =
    "48 8B 97 70 06 00 00 44 0F B6 CD 48 8B 8F 78 06 00 00 88 44 24 30 44 88 74 24 28 40 88 74 24 20 E8 ?? ?? ?? ??";
const UPDATE_PARTS_CALL_PR_E8_OFFSET: usize = 32;

/// `PartsRequestManager::ProcessRequests` (retail RVA `0x00ADA590`, hits == 1).
const AOB_PROCESS_REQUESTS: &str =
    "40 55 53 56 57 41 54 41 55 41 56 41 57 48 8D AC 24 ?? ?? ?? ?? 48 81 EC ?? ?? ?? ?? 48 8B 05 ?? ?? ?? ?? 48 33 C4 48 89 85 ?? ?? ?? ?? 41 0F B6 F9 44 88 4C 24 ?? 4C 89 85 ?? ?? ?? ?? 48 8B DA 48 89 54 24 ?? 4C 8B E1 4C 8D 79 08 49 83 3F 00 0F 85 ?? ?? ?? ?? 8B 01 85 C0";

/// `WorldChrMan` global singleton pointer load + `MainPlayer` (`+0x174E8`) dereference
/// (retail RVA `0x001F058F` -> global `0x03C0F0A8`, hits == 1).
const AOB_WORLD_CHR_MAN_LOAD: &str =
    "48 8B 05 ?? ?? ?? ?? 48 85 C0 74 ?? 48 8B 88 E8 74 01 00 48 85 C9 74 ?? 48 81 C1 38 03 00 00";
const WORLD_CHR_MAN_DISP_OFFSET: usize = 3;
const WORLD_CHR_MAN_NEXT_IP_OFFSET: usize = 7;
const WORLD_CHR_MAN_MAIN_PLAYER_DISP_OFFSET: usize = 15;

/// Local CALL site inside `ProcessRequests` (`+0x0000..+0x1C00`) for `BuildFaceHairPartName`
/// (retail CALL `0x00ADA8CF` -> target `0x001F84E0`). `E8` sits at +23.
const AOB_LOCAL_CALL_FACE_HAIR: &str =
    "44 0F B6 4C 24 ?? 44 8B C3 48 8D 95 ?? ?? ?? ?? 48 8B 8D ?? ?? ?? ?? E8 ?? ?? ?? ?? 84 C0";
const LOCAL_CALL_FACE_HAIR_E8_OFFSET: usize = 23;

/// Local CALL site inside `ProcessRequests` (`+0x0000..+0x1C00`) for `BuildProtectorPartName`
/// (retail CALL `0x00ADAC67` -> target `0x00E992B0`). `E8` sits at +31.
const AOB_LOCAL_CALL_PROTECTOR: &str =
    "44 0F B6 8D ?? ?? ?? ?? 0F B6 5C 24 ?? 44 0F B6 C3 48 8D 95 ?? ?? ?? ?? 48 8D 8D ?? ?? ?? ?? E8 ?? ?? ?? ?? 84 C0";
const LOCAL_CALL_PROTECTOR_E8_OFFSET: usize = 31;

/// Local 3× CALL sequence inside `ProcessRequests` (`+0x0000..+0x1C00`) for the 3 `invisibleFlag`
/// getters (`0x00ADADD8 -> 0x00E98020`, `0x00ADADEB -> 0x00E98C80`, `0x00ADADFE -> 0x00E98650`).
const AOB_LOCAL_CALL_INVISIBLE_FLAGS: &str =
    "0F B6 D3 48 8D 8D ?? ?? ?? ?? E8 ?? ?? ?? ?? 41 89 45 44 0F B6 D3 48 8D 8D ?? ?? ?? ?? E8 ?? ?? ?? ?? 41 89 45 4C 0F B6 D3 48 8D 8D ?? ?? ?? ?? E8 ?? ?? ?? ?? 41 89 45 54";
const LOCAL_CALL_INVIS_1_E8_OFFSET: usize = 10;
const LOCAL_CALL_INVIS_2_E8_OFFSET: usize = 29;
const LOCAL_CALL_INVIS_3_E8_OFFSET: usize = 48;

/// Local CALL inside `BuildProtectorPartName` (`+0x000..+0x120`) invoking
/// `FD4BasicHashString::append_wstr(this: *mut c_void, wstr: *const u16) -> *mut c_void`
/// (retail CALL `0x00E9931F` -> target `0x0012FFE0`). `E8` sits at +21.
const AOB_LOCAL_CALL_FD4_APPEND_WSTR: &str =
    "0F B6 90 D4 00 00 00 48 8B CB 48 8D 05 ?? ?? ?? ?? 48 8B 14 D0 E8 ?? ?? ?? ??";
const LOCAL_CALL_FD4_APPEND_E8_OFFSET: usize = 21;

const PROCESS_REQUESTS_SCAN_WINDOW: usize = 0x1C00;
const UPDATE_PARTS_SCAN_WINDOW: usize = 0x120;
const BUILD_PROTECTOR_SCAN_WINDOW: usize = 0x120;

// ============================================================================
// Verified Retail Struct Offsets (`nightreign.exe`, TimeDateStamp=0x69E0DC2A)
// ============================================================================

/// `WorldChrMan` -> alternate/override MainPlayer pointer checked in `GetMainPlayer` (`0x519430`).
const WORLD_CHR_MAN_ALT_MAIN_PLAYER_OFFSET: usize = 0x174F0;
/// `PlayerIns` -> `PlayerGameData*`.
const PLAYER_INS_GAME_DATA_OFFSET: usize = 0x5A0;
/// `PlayerIns` -> `PartsRequestManager*`.
const PLAYER_INS_PARTS_REQ_MGR_OFFSET: usize = 0x678;
/// `PlayerGameData` -> primary `chara_init` Nightfarer archetype ID (`i32`).
const GAME_DATA_CHARA_INIT_OFFSET: usize = 0x868;
/// `PlayerGameData` -> fallback archetype ID (`i32`) used by engine when `+0x868 <= -1` (`0x66C359`).
const GAME_DATA_FALLBACK_HERO_OFFSET: usize = 0xE8;

/// `PartsRequestManager` field offsets (verified from `0xADA590..0xADA72B`).
const PRM_COMMIT_COUNTDOWN_OFFSET: usize = 0x00; // i32 > 0 while committing loaded parts
const PRM_ASYNC_HANDLE_OFFSET: usize = 0x08; // *const c_void != null while loading
const PRM_FORCE_REFRESH_OFFSET: usize = 0x20; // u8 force-rebuild flag
const PRM_DEFER_STATE_OFFSET: usize = 0x21; // u8 == 2 skips loop for 1 frame
const PRM_CACHED_GENDER_OFFSET: usize = 0x22; // u8 compared against arg4 `gender` at 0xADA6FB
const PRM_CACHED_LOW_RES_OFFSET: usize = 0x23; // u8 compared against arg6 `is_low_res` at 0xADA706

/// `ProtectorCtx` -> `EquipParamProtector*` row pointer (`[rcx + 0x08]`).
const PROTECTOR_CTX_ROW_OFFSET: usize = 0x08;
/// `EquipParamProtector` -> `partsType` byte (`5=HD, 2=BD, 1=AM, 6=LG`, verified at `0xE9930A`).
const PROTECTOR_ROW_PARTS_TYPE_OFFSET: usize = 0xD4;

/// `FD4BasicHashString` field offsets (verified from `0xE992B0` & `0x110D10`).
const FD4_STR_BUF_OFFSET: usize = 0x08; // *mut u16 (UTF-16LE buffer)
const FD4_STR_LEN_OFFSET: usize = 0x10; // usize (UTF-16 code unit count)
const FD4_STR_FLAGS_OFFSET: usize = 0x1F; // bit 0 = cached hash valid

// ============================================================================
// Public Error & Guard Types
// ============================================================================

#[derive(Debug, Error)]
pub enum HookError {
    #[error("unable to locate game module handle for nightreign.exe")]
    ModuleNotFound,
    #[error("unable to parse executable .text sections from module PE headers")]
    PeHeaderParseFailed,
    #[error("AOB signature '{name}' expected exactly 1 hit, found {hits}")]
    SignatureMatchCount { name: &'static str, hits: usize },
    #[error("failed to resolve relative target '{name}' at offset 0x{offset:X}")]
    RelativeTargetResolutionFailed { name: &'static str, offset: usize },
    #[error("cross-check mismatch: UpdateParts CALL resolved ProcessRequests to 0x{from_call:X}, AOB found 0x{from_aob:X}")]
    ProcessRequestsMismatch { from_call: usize, from_aob: usize },
    #[error("engine hooks are already installed")]
    AlreadyInstalled,
    #[error("MinHook failed while {stage} for '{hook}': {status}")]
    MinHookFailed {
        stage: &'static str,
        hook: &'static str,
        status: MH_STATUS,
    },
}

/// Keeps all installed MinHook engine detours enabled for the lifetime of the DLL.
pub struct EngineHookGuard {
    targets: Vec<usize>,
}

// Raw hook target addresses are static executable code pointers managed exclusively via
// MinHook's thread-safe API during install and Drop.
unsafe impl Send for EngineHookGuard {}
unsafe impl Sync for EngineHookGuard {}

impl Drop for EngineHookGuard {
    fn drop(&mut self) {
        for &target in self.targets.iter().rev() {
            let ptr = target as *mut c_void;
            unsafe {
                let _ = MinHook::disable_hook(ptr);
                let _ = MinHook::remove_hook(ptr);
            }
        }
    }
}

// ============================================================================
// Pure Domain Helpers (Unit-Testable Without Running Game)
// ============================================================================

/// Formats the engine protector asset stem for armor slot `slot_edi` (`1..=4`).
///
/// Mapping verified against `ProcessRequests` switch table `0x00ADC150`:
/// - `1` -> `HD` (Head)
/// - `2` -> `BD` (Body)
/// - `3` -> `AM` (Arms)
/// - `4` -> `LG` (Legs)
/// - any other slot -> `None`
pub fn format_protector_part_name(slot_edi: u32, part_id: u16, is_low_res: bool) -> Option<String> {
    let prefix = match slot_edi {
        1 => "HD",
        2 => "BD",
        3 => "AM",
        4 => "LG",
        _ => return None,
    };

    if is_low_res {
        Some(format!("{prefix}_M_{part_id:04}_L"))
    } else {
        Some(format!("{prefix}_M_{part_id:04}"))
    }
}

/// Maps `EquipParamProtector + 0xD4` (`partsType`, verified from table `0x1439B3BC0` at `0xE9930A`)
/// to `ProcessRequests` armor slot `edi` (`1..=4`).
pub(crate) fn parts_type_to_slot_edi(parts_type: u8) -> Option<u32> {
    match parts_type {
        5 => Some(1), // HD_
        2 => Some(2), // BD_
        1 => Some(3), // AM_
        6 => Some(4), // LG_
        _ => None,
    }
}

/// Resolves canonical `hero_id` from `PlayerGameData` fields `+0x868` and `+0xE8`, matching
/// `nightreign.exe` `0x0066C34C..0x0066C359` (falls back to `+0xE8` when `+0x868 <= -1`).
pub(crate) fn select_canonical_hero_id(primary_chara_init: i32, fallback_id: i32) -> Option<u32> {
    if primary_chara_init >= 0 {
        Some(primary_chara_init as u32)
    } else if fallback_id >= 0 {
        Some(fallback_id as u32)
    } else {
        None
    }
}

// ============================================================================
// Thread-Local RAII Override Guard (Unconditionally Cleared on Drop & Unwind)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TlsOverrideContext {
    override_cfg: ActiveOverride,
    /// True when `[r12 + 0x20] == 1` (all 4 armor slots `edi = 1..=4` will invoke
    /// `BuildProtectorPartName` sequentially in exact order 1, 2, 3, 4).
    all_four_slots: bool,
    /// Sequential count of `BuildProtectorPartName` calls within the active `ProcessRequests` frame.
    protector_call_count: u32,
}

thread_local! {
    static TLS_ACTIVE_OVERRIDE: Cell<Option<TlsOverrideContext>> = const { Cell::new(None) };
}

/// RAII scope guard that activates a thread-local skin override for the duration of a single
/// `PartsRequestManager::ProcessRequests` call and unconditionally restores the previous state
/// on normal return or panic unwind.
pub(crate) struct TlsOverrideGuard {
    previous: Option<TlsOverrideContext>,
}

impl TlsOverrideGuard {
    pub(crate) fn enter(override_cfg: Option<ActiveOverride>, all_four_slots: bool) -> Self {
        let next = override_cfg.map(|cfg| TlsOverrideContext {
            override_cfg: cfg,
            all_four_slots,
            protector_call_count: 0,
        });
        let previous = TLS_ACTIVE_OVERRIDE.with(|cell| cell.replace(next));
        Self { previous }
    }
}

impl Drop for TlsOverrideGuard {
    fn drop(&mut self) {
        TLS_ACTIVE_OVERRIDE.with(|cell| {
            cell.set(self.previous);
        });
    }
}

#[inline]
fn current_tls_override() -> Option<ActiveOverride> {
    TLS_ACTIVE_OVERRIDE.with(|cell| cell.get().map(|ctx| ctx.override_cfg))
}

#[inline]
fn next_tls_protector_call() -> Option<(ActiveOverride, bool, u32)> {
    TLS_ACTIVE_OVERRIDE.with(|cell| {
        let mut ctx = cell.get()?;
        ctx.protector_call_count = ctx.protector_call_count.saturating_add(1);
        cell.set(Some(ctx));
        Some((
            ctx.override_cfg,
            ctx.all_four_slots,
            ctx.protector_call_count,
        ))
    })
}

// ============================================================================
// Refresh State Tracker (Triggers Immediate Hot-Swap on State / Player Change)
// ============================================================================

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct RefreshSnapshot {
    player_ptr: usize,
    req_mgr_ptr: usize,
    hero_id: u32,
    revision: u64,
    effective_override: Option<ActiveOverride>,
}

#[derive(Debug, Default)]
struct RefreshTracker {
    applied: Option<RefreshSnapshot>,
}

impl RefreshTracker {
    /// Returns `true` if a parts rebuild should be triggered now.
    ///
    /// When `is_busy` is `true` (`PartsRequestManager` is already loading/committing),
    /// the snapshot is NOT committed yet so the refresh automatically fires on the very
    /// next idle frame without losing a hot-swap request.
    fn check_and_commit(&mut self, desired: RefreshSnapshot, is_busy: bool) -> bool {
        let needs_refresh = self.applied != Some(desired);
        if !needs_refresh {
            return false;
        }
        if is_busy {
            return false;
        }
        self.applied = Some(desired);
        true
    }
}

// ============================================================================
// Global Hook Runtime Context & Trampolines
// ============================================================================

type UpdatePartsFn = unsafe extern "system" fn(player_ins: *mut u8, dt: f32);
type ProcessRequestsFn = unsafe extern "system" fn(
    req_mgr: *mut u8,
    chr_asm: *mut c_void,
    face_data: *mut c_void,
    gender: u8,
    arg5: u8,
    is_low_res: u8,
    arg7: u8,
) -> u8;
type BuildProtectorPartNameFn = unsafe extern "system" fn(
    protector_ctx: *const c_void,
    out_str: *mut c_void,
    is_male: u8,
    is_low_res: u8,
) -> u8;
type BuildFaceHairPartNameFn = unsafe extern "system" fn(
    face_data: *const c_void,
    out_str: *mut c_void,
    slot: i32,
    gender: u8,
    is_low_res: u8,
) -> u8;
type InvisibleFlagFn = unsafe extern "system" fn(protector_ctx: *const c_void, flag: u8) -> u32;
type Fd4AppendWstrFn =
    unsafe extern "system" fn(hash_str: *mut c_void, wstr: *const u16) -> *mut c_void;

struct HookRuntime {
    state: Arc<WardrobeState>,
    world_chr_man_global: usize,
    main_player_offset: usize,
    fd4_append_wstr: Fd4AppendWstrFn,
    refresh_tracker: Mutex<RefreshTracker>,
}

static RUNTIME: OnceLock<HookRuntime> = OnceLock::new();

static ORIG_UPDATE_PARTS: AtomicUsize = AtomicUsize::new(0);
static ORIG_PROCESS_REQUESTS: AtomicUsize = AtomicUsize::new(0);
static ORIG_BUILD_PROTECTOR: AtomicUsize = AtomicUsize::new(0);
static ORIG_BUILD_FACE_HAIR: AtomicUsize = AtomicUsize::new(0);
static ORIG_INVIS_1: AtomicUsize = AtomicUsize::new(0);
static ORIG_INVIS_2: AtomicUsize = AtomicUsize::new(0);
static ORIG_INVIS_3: AtomicUsize = AtomicUsize::new(0);

// ============================================================================
// Engine Memory Readers & FD4BasicHashString Writer
// ============================================================================

/// Resolves the local player (`MainPlayer`, `PlayerIns*`) via `WorldChrMan` singleton pointer.
///
/// Mirrors `WorldChrMan::GetMainPlayer` (`0x00519430`):
/// reads `[WorldChrMan + 0x174E8]` and prefers `[WorldChrMan + 0x174F0]` if non-null.
unsafe fn resolve_main_player(rt: &HookRuntime) -> *mut u8 {
    let wcm_slot = rt.world_chr_man_global as *const *const u8;
    if wcm_slot.is_null() {
        return std::ptr::null_mut();
    }
    let wcm = *wcm_slot;
    if wcm.is_null() {
        return std::ptr::null_mut();
    }
    let primary = *(wcm.add(rt.main_player_offset) as *const *mut u8);
    let alt = *(wcm.add(WORLD_CHR_MAN_ALT_MAIN_PLAYER_OFFSET) as *const *mut u8);
    if !alt.is_null() {
        alt
    } else {
        primary
    }
}

/// Returns `true` when `player_ins` matches the currently live local `MainPlayer` (`PlayerIns*`).
///
/// Used by optional feel hooks to enforce strict local-player isolation so teammates, online
/// co-op phantoms, and NPCs are never modified.
pub(crate) unsafe fn is_main_player(player_ins: *const u8) -> bool {
    if player_ins.is_null() {
        return false;
    }
    let Some(rt) = RUNTIME.get() else {
        return false;
    };
    let main_player = resolve_main_player(rt);
    !main_player.is_null() && std::ptr::eq(player_ins, main_player)
}

/// Resolves the active `ActiveOverride` for the live local `MainPlayer`, if any custom skin is
/// selected and physically present on disk.
pub(crate) unsafe fn active_override_for_main_player() -> Option<ActiveOverride> {
    let rt = RUNTIME.get()?;
    let main_player = resolve_main_player(rt);
    if main_player.is_null() {
        return None;
    }
    let hero_id = read_player_hero_id(main_player).or_else(|| rt.state.current_hero_id())?;
    rt.state.resolve_effective_override(hero_id)
}

/// Reads the Nightfarer archetype `hero_id` from `[[PlayerIns + 0x5A0] + 0x868]`
/// (with engine-canonical fallback to `+0xE8` when `+0x868 <= -1`).
unsafe fn read_player_hero_id(player_ins: *const u8) -> Option<u32> {
    if player_ins.is_null() {
        return None;
    }
    let game_data = *(player_ins.add(PLAYER_INS_GAME_DATA_OFFSET) as *const *const u8);
    if game_data.is_null() {
        return None;
    }
    let primary = *(game_data.add(GAME_DATA_CHARA_INIT_OFFSET) as *const i32);
    let fallback = *(game_data.add(GAME_DATA_FALLBACK_HERO_OFFSET) as *const i32);
    select_canonical_hero_id(primary, fallback)
}

/// Writes an ASCII/UTF-8 part name into an engine `FD4BasicHashString` as UTF-16LE using the
/// game's own `FD4BasicHashString::append_wstr` (`0x0012FFE0`), guaranteeing allocator/capacity
/// parity and hash-cache invalidation (`[str+0x1F] &= 0xFE`).
unsafe fn write_fd4_hash_string(
    rt: &HookRuntime,
    out_str: *mut c_void,
    ascii_name: &str,
) -> bool {
    if out_str.is_null() {
        return false;
    }

    let base = out_str as *mut u8;

    // Reset string length & invalidate cached hash bit 0 before appending.
    *(base.add(FD4_STR_LEN_OFFSET) as *mut usize) = 0;
    *base.add(FD4_STR_FLAGS_OFFSET) &= 0xFE;
    let existing_buf = *(base.add(FD4_STR_BUF_OFFSET) as *const *mut u16);
    if !existing_buf.is_null() {
        *existing_buf = 0;
    }

    // Encode into stack buffer (max expected length is 11 chars e.g. "BD_M_4045_L" + NUL).
    let mut wide_buf = [0u16; 32];
    let mut wide_len = 0usize;
    for unit in ascii_name.encode_utf16() {
        if wide_len + 1 >= wide_buf.len() {
            return false;
        }
        wide_buf[wide_len] = unit;
        wide_len += 1;
    }
    wide_buf[wide_len] = 0;

    (rt.fd4_append_wstr)(out_str, wide_buf.as_ptr());

    // Confirm engine append updated the string length (reserve succeeded).
    let resulting_len = *(base.add(FD4_STR_LEN_OFFSET) as *const usize);
    resulting_len == wide_len
}

// ============================================================================
// Detour Implementations
// ============================================================================

unsafe extern "system" fn detour_update_parts(player_ins: *mut u8, dt: f32) {
    if let Some(rt) = RUNTIME.get() {
        let main_player = resolve_main_player(rt);
        if !main_player.is_null() && player_ins == main_player {
            if let Some(hero_id) = read_player_hero_id(main_player) {
                rt.state.set_current_hero_id(hero_id);
            }
        }
    }

    let orig_addr = ORIG_UPDATE_PARTS.load(Ordering::Acquire);
    if orig_addr != 0 {
        let orig: UpdatePartsFn = std::mem::transmute(orig_addr);
        orig(player_ins, dt);
    }
}

unsafe extern "system" fn detour_process_requests(
    req_mgr: *mut u8,
    chr_asm: *mut c_void,
    face_data: *mut c_void,
    gender: u8,
    arg5: u8,
    is_low_res: u8,
    arg7: u8,
) -> u8 {
    let orig_addr = ORIG_PROCESS_REQUESTS.load(Ordering::Acquire);
    if orig_addr == 0 {
        return 0;
    }
    let orig: ProcessRequestsFn = std::mem::transmute(orig_addr);

    let Some(rt) = RUNTIME.get() else {
        return orig(req_mgr, chr_asm, face_data, gender, arg5, is_low_res, arg7);
    };

    if req_mgr.is_null() {
        return orig(req_mgr, chr_asm, face_data, gender, arg5, is_low_res, arg7);
    }

    // Strict local-player isolation: ONLY intercept when req_mgr == [MainPlayer + 0x678].
    let main_player = resolve_main_player(rt);
    if main_player.is_null() {
        return orig(req_mgr, chr_asm, face_data, gender, arg5, is_low_res, arg7);
    }
    let main_req_mgr = *(main_player.add(PLAYER_INS_PARTS_REQ_MGR_OFFSET) as *const *mut u8);
    if req_mgr != main_req_mgr {
        return orig(req_mgr, chr_asm, face_data, gender, arg5, is_low_res, arg7);
    }

    // Keep current hero_id fresh for hotkey actions and state lookup.
    let Some(hero_id) = read_player_hero_id(main_player) else {
        return orig(req_mgr, chr_asm, face_data, gender, arg5, is_low_res, arg7);
    };
    rt.state.set_current_hero_id(hero_id);

    // If engine explicitly requested hiding/unloading all parts (arg7 != 0), do not override.
    if arg7 != 0 {
        return orig(req_mgr, chr_asm, face_data, gender, arg5, is_low_res, arg7);
    }

    let desired_rev = rt.state.revision();
    let effective_override = rt.state.resolve_effective_override(hero_id);

    // Inspect PartsRequestManager state machine (verified at 0xADA5DC..0xADA727):
    // When async load is in flight ([+0x08] != 0), commit countdown active ([+0x00] > 0),
    // or defer state == 2 ([+0x21] == 2), ProcessRequests skips the 31-slot request loop.
    let commit_countdown = *(req_mgr.add(PRM_COMMIT_COUNTDOWN_OFFSET) as *const i32);
    let async_handle = *(req_mgr.add(PRM_ASYNC_HANDLE_OFFSET) as *const usize);
    let defer_state = *req_mgr.add(PRM_DEFER_STATE_OFFSET);
    let is_busy = async_handle != 0 || commit_countdown > 0 || defer_state == 2;

    let desired_snapshot = RefreshSnapshot {
        player_ptr: main_player as usize,
        req_mgr_ptr: req_mgr as usize,
        hero_id,
        revision: desired_rev,
        effective_override,
    };

    let triggered = {
        let mut tracker = rt
            .refresh_tracker
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        tracker.check_and_commit(desired_snapshot, is_busy)
    };

    if triggered {
        // Set native force-refresh byte `[r12 + 0x20] = 1` AND invalidate cached gender byte
        // `[r12 + 0x22] = gender ^ 1` so `0xADA6FB..0xADA727` preserves `[r12 + 0x20] = 1`
        // (instead of clearing it to 0) and immediately restores `[r12 + 0x22] = gender`.
        *req_mgr.add(PRM_FORCE_REFRESH_OFFSET) = 1;
        *req_mgr.add(PRM_CACHED_GENDER_OFFSET) = gender ^ 1;
        log::info!(
            "Triggered immediate parts reload: hero_id={}, override={:?}, rev={}",
            hero_id,
            effective_override,
            desired_rev
        );
    }

    // All 4 armor slots (edi = 1..=4) run sequentially when force-refresh will be active.
    let cached_gender = *req_mgr.add(PRM_CACHED_GENDER_OFFSET);
    let cached_low_res = *req_mgr.add(PRM_CACHED_LOW_RES_OFFSET);
    let all_four_slots = !is_busy && (cached_gender != gender || cached_low_res != is_low_res);

    let _tls_guard = TlsOverrideGuard::enter(effective_override, all_four_slots);
    orig(req_mgr, chr_asm, face_data, gender, arg5, is_low_res, arg7)
}

unsafe extern "system" fn detour_build_protector_part_name(
    protector_ctx: *const c_void,
    out_str: *mut c_void,
    is_male: u8,
    is_low_res: u8,
) -> u8 {
    let orig_addr = ORIG_BUILD_PROTECTOR.load(Ordering::Acquire);
    let call_orig = || -> u8 {
        if orig_addr != 0 {
            let orig: BuildProtectorPartNameFn = std::mem::transmute(orig_addr);
            orig(protector_ctx, out_str, is_male, is_low_res)
        } else {
            0
        }
    };

    let Some((override_cfg, all_four_slots, call_idx)) = next_tls_protector_call() else {
        return call_orig();
    };
    let Some(rt) = RUNTIME.get() else {
        return call_orig();
    };

    // Primary slot detection: read `EquipParamProtector + 0xD4` (`partsType`) when a row exists.
    let mut slot_edi: Option<u32> = None;
    if !protector_ctx.is_null() {
        let row_ptr = *((protector_ctx as *const u8).add(PROTECTOR_CTX_ROW_OFFSET)
            as *const *const u8);
        if !row_ptr.is_null() {
            let parts_type = *row_ptr.add(PROTECTOR_ROW_PARTS_TYPE_OFFSET);
            slot_edi = parts_type_to_slot_edi(parts_type);
        }
    }

    // Fallback for bare-headed / empty armor slots (e.g. Duchess/Recluse/Ironeye with null head
    // row in `EquipParamProtector`): during a full 4-slot rebuild (`all_four_slots == true`),
    // `ProcessRequests` invokes `BuildProtectorPartName` strictly in order `edi = 1, 2, 3, 4`.
    if slot_edi.is_none() && all_four_slots && (1..=4).contains(&call_idx) {
        slot_edi = Some(call_idx);
    }

    let Some(slot) = slot_edi else {
        return call_orig();
    };

    let Some(part_name) = format_protector_part_name(slot, override_cfg.part_id, is_low_res != 0)
    else {
        return call_orig();
    };

    if write_fd4_hash_string(rt, out_str, &part_name) {
        1
    } else {
        log::warn!(
            "write_fd4_hash_string failed for slot={} part='{}'; falling back to vanilla",
            slot,
            part_name
        );
        call_orig()
    }
}

unsafe extern "system" fn detour_build_face_hair_part_name(
    face_data: *const c_void,
    out_str: *mut c_void,
    slot: i32,
    gender: u8,
    is_low_res: u8,
) -> u8 {
    if let Some(override_cfg) = current_tls_override() {
        if override_cfg.hide_vanilla_head {
            return 0;
        }
    }

    let orig_addr = ORIG_BUILD_FACE_HAIR.load(Ordering::Acquire);
    if orig_addr != 0 {
        let orig: BuildFaceHairPartNameFn = std::mem::transmute(orig_addr);
        orig(face_data, out_str, slot, gender, is_low_res)
    } else {
        0
    }
}

unsafe extern "system" fn detour_invisible_flag_1(protector_ctx: *const c_void, flag: u8) -> u32 {
    if current_tls_override().is_some() {
        return 0;
    }
    let orig_addr = ORIG_INVIS_1.load(Ordering::Acquire);
    if orig_addr != 0 {
        let orig: InvisibleFlagFn = std::mem::transmute(orig_addr);
        orig(protector_ctx, flag)
    } else {
        0
    }
}

unsafe extern "system" fn detour_invisible_flag_2(protector_ctx: *const c_void, flag: u8) -> u32 {
    if current_tls_override().is_some() {
        return 0;
    }
    let orig_addr = ORIG_INVIS_2.load(Ordering::Acquire);
    if orig_addr != 0 {
        let orig: InvisibleFlagFn = std::mem::transmute(orig_addr);
        orig(protector_ctx, flag)
    } else {
        0
    }
}

unsafe extern "system" fn detour_invisible_flag_3(protector_ctx: *const c_void, flag: u8) -> u32 {
    if current_tls_override().is_some() {
        return 0;
    }
    let orig_addr = ORIG_INVIS_3.load(Ordering::Acquire);
    if orig_addr != 0 {
        let orig: InvisibleFlagFn = std::mem::transmute(orig_addr);
        orig(protector_ctx, flag)
    } else {
        0
    }
}

// ============================================================================
// AOB Resolution & MinHook Installation
// ============================================================================

struct ResolvedAddresses {
    update_parts: usize,
    process_requests: usize,
    build_protector: usize,
    build_face_hair: usize,
    invis_1: usize,
    invis_2: usize,
    invis_3: usize,
    fd4_append_wstr: usize,
    world_chr_man_global: usize,
    main_player_offset: usize,
}

/// Scans all executable `.text` sections and enforces `hits == 1` globally across the binary.
unsafe fn scan_unique_rva(
    module_base: *const u8,
    sections: &[crate::hooks::PeSection],
    name: &'static str,
    pattern: &str,
) -> Result<(usize, usize), HookError> {
    let mut hits = Vec::new();
    for (sec_idx, sec) in sections.iter().enumerate() {
        let slice = std::slice::from_raw_parts(module_base.add(sec.rva), sec.virtual_size);
        for off in scan_aob(slice, pattern) {
            hits.push((sec_idx, sec.rva + off));
        }
    }
    if hits.len() != 1 {
        return Err(HookError::SignatureMatchCount {
            name,
            hits: hits.len(),
        });
    }
    Ok(hits[0])
}

unsafe fn resolve_engine_addresses(module_base: *const u8) -> Result<ResolvedAddresses, HookError> {
    let sections =
        enumerate_pe_text_sections(module_base).ok_or(HookError::PeHeaderParseFailed)?;
    let base_addr = module_base as usize;

    // 1. Primary AOBs (each must match with hits == 1 across all `.text` sections).
    let (up_sec_idx, update_parts_rva) =
        scan_unique_rva(module_base, &sections, "PlayerIns::UpdateParts", AOB_UPDATE_PARTS)?;
    let (pr_sec_idx, process_requests_rva) = scan_unique_rva(
        module_base,
        &sections,
        "PartsRequestManager::ProcessRequests",
        AOB_PROCESS_REQUESTS,
    )?;
    let (wcm_sec_idx, wcm_load_rva) = scan_unique_rva(
        module_base,
        &sections,
        "WorldChrMan::MainPlayer",
        AOB_WORLD_CHR_MAN_LOAD,
    )?;

    // 2. Resolve WorldChrMan global singleton pointer + MainPlayer struct offset directly from code.
    let wcm_sec = sections[wcm_sec_idx];
    let wcm_slice = std::slice::from_raw_parts(module_base.add(wcm_sec.rva), wcm_sec.virtual_size);
    let wcm_rel_off = wcm_load_rva - wcm_sec.rva;
    let wcm_global_in_sec = resolve_rip_rel32(
        wcm_slice,
        wcm_rel_off + WORLD_CHR_MAN_DISP_OFFSET,
        wcm_rel_off + WORLD_CHR_MAN_NEXT_IP_OFFSET,
    )
    .ok_or(HookError::RelativeTargetResolutionFailed {
        name: "WorldChrMan",
        offset: wcm_load_rva,
    })?;
    let world_chr_man_rva = wcm_sec.rva + wcm_global_in_sec;

    let mp_off_slice = &wcm_slice
        [wcm_rel_off + WORLD_CHR_MAN_MAIN_PLAYER_DISP_OFFSET
            ..wcm_rel_off + WORLD_CHR_MAN_MAIN_PLAYER_DISP_OFFSET + 4];
    let main_player_offset = u32::from_le_bytes(mp_off_slice.try_into().unwrap()) as usize;

    // 3. Cross-verify UpdateParts -> ProcessRequests CALL target matches the ProcessRequests AOB.
    let up_sec = sections[up_sec_idx];
    let up_slice = std::slice::from_raw_parts(module_base.add(up_sec.rva), up_sec.virtual_size);
    let up_rel_off = update_parts_rva - up_sec.rva;
    let up_win_end = (up_rel_off + UPDATE_PARTS_SCAN_WINDOW).min(up_slice.len());
    let up_call_hits = scan_aob(&up_slice[up_rel_off..up_win_end], AOB_UPDATE_PARTS_CALL_PR);
    if up_call_hits.len() != 1 {
        return Err(HookError::SignatureMatchCount {
            name: "UpdateParts->ProcessRequests CALL",
            hits: up_call_hits.len(),
        });
    }
    let pr_from_call_rva = up_sec.rva
        + resolve_rel32_call(
            up_slice,
            up_rel_off + up_call_hits[0] + UPDATE_PARTS_CALL_PR_E8_OFFSET,
        )
        .ok_or(HookError::RelativeTargetResolutionFailed {
            name: "UpdateParts->ProcessRequests",
            offset: update_parts_rva + up_call_hits[0] + UPDATE_PARTS_CALL_PR_E8_OFFSET,
        })?;
    if pr_from_call_rva != process_requests_rva {
        return Err(HookError::ProcessRequestsMismatch {
            from_call: pr_from_call_rva,
            from_aob: process_requests_rva,
        });
    }

    // 4. Resolve the 5 engine callee RVAs via local AOB + signed E8 rel32 inside ProcessRequests.
    let pr_sec = sections[pr_sec_idx];
    let pr_slice = std::slice::from_raw_parts(module_base.add(pr_sec.rva), pr_sec.virtual_size);
    let pr_rel_off = process_requests_rva - pr_sec.rva;
    let pr_win_end = (pr_rel_off + PROCESS_REQUESTS_SCAN_WINDOW).min(pr_slice.len());
    let pr_body = &pr_slice[pr_rel_off..pr_win_end];

    let face_hits = scan_aob(pr_body, AOB_LOCAL_CALL_FACE_HAIR);
    if face_hits.len() != 1 {
        return Err(HookError::SignatureMatchCount {
            name: "ProcessRequests->BuildFaceHairPartName",
            hits: face_hits.len(),
        });
    }
    let build_face_hair_rva = pr_sec.rva
        + resolve_rel32_call(
            pr_slice,
            pr_rel_off + face_hits[0] + LOCAL_CALL_FACE_HAIR_E8_OFFSET,
        )
        .ok_or(HookError::RelativeTargetResolutionFailed {
            name: "BuildFaceHairPartName",
            offset: process_requests_rva + face_hits[0] + LOCAL_CALL_FACE_HAIR_E8_OFFSET,
        })?;

    let prot_hits = scan_aob(pr_body, AOB_LOCAL_CALL_PROTECTOR);
    if prot_hits.len() != 1 {
        return Err(HookError::SignatureMatchCount {
            name: "ProcessRequests->BuildProtectorPartName",
            hits: prot_hits.len(),
        });
    }
    let build_protector_rva = pr_sec.rva
        + resolve_rel32_call(
            pr_slice,
            pr_rel_off + prot_hits[0] + LOCAL_CALL_PROTECTOR_E8_OFFSET,
        )
        .ok_or(HookError::RelativeTargetResolutionFailed {
            name: "BuildProtectorPartName",
            offset: process_requests_rva + prot_hits[0] + LOCAL_CALL_PROTECTOR_E8_OFFSET,
        })?;

    let invis_hits = scan_aob(pr_body, AOB_LOCAL_CALL_INVISIBLE_FLAGS);
    if invis_hits.len() != 1 {
        return Err(HookError::SignatureMatchCount {
            name: "ProcessRequests->invisibleFlag_3x",
            hits: invis_hits.len(),
        });
    }
    let invis_base = pr_rel_off + invis_hits[0];
    let invis_1_rva = pr_sec.rva
        + resolve_rel32_call(pr_slice, invis_base + LOCAL_CALL_INVIS_1_E8_OFFSET).ok_or(
            HookError::RelativeTargetResolutionFailed {
                name: "invisibleFlag_1",
                offset: pr_sec.rva + invis_base + LOCAL_CALL_INVIS_1_E8_OFFSET,
            },
        )?;
    let invis_2_rva = pr_sec.rva
        + resolve_rel32_call(pr_slice, invis_base + LOCAL_CALL_INVIS_2_E8_OFFSET).ok_or(
            HookError::RelativeTargetResolutionFailed {
                name: "invisibleFlag_2",
                offset: pr_sec.rva + invis_base + LOCAL_CALL_INVIS_2_E8_OFFSET,
            },
        )?;
    let invis_3_rva = pr_sec.rva
        + resolve_rel32_call(pr_slice, invis_base + LOCAL_CALL_INVIS_3_E8_OFFSET).ok_or(
            HookError::RelativeTargetResolutionFailed {
                name: "invisibleFlag_3",
                offset: pr_sec.rva + invis_base + LOCAL_CALL_INVIS_3_E8_OFFSET,
            },
        )?;

    // 5. Resolve FD4BasicHashString::append_wstr from inside BuildProtectorPartName.
    let bp_rel_off = build_protector_rva
        .checked_sub(pr_sec.rva)
        .ok_or(HookError::RelativeTargetResolutionFailed {
            name: "BuildProtectorPartName section",
            offset: build_protector_rva,
        })?;
    let bp_win_end = (bp_rel_off + BUILD_PROTECTOR_SCAN_WINDOW).min(pr_slice.len());
    let append_hits = scan_aob(
        &pr_slice[bp_rel_off..bp_win_end],
        AOB_LOCAL_CALL_FD4_APPEND_WSTR,
    );
    if append_hits.len() != 1 {
        return Err(HookError::SignatureMatchCount {
            name: "BuildProtectorPartName->FD4BasicHashString::append_wstr",
            hits: append_hits.len(),
        });
    }
    let fd4_append_rva = pr_sec.rva
        + resolve_rel32_call(
            pr_slice,
            bp_rel_off + append_hits[0] + LOCAL_CALL_FD4_APPEND_E8_OFFSET,
        )
        .ok_or(HookError::RelativeTargetResolutionFailed {
            name: "FD4BasicHashString::append_wstr",
            offset: build_protector_rva + append_hits[0] + LOCAL_CALL_FD4_APPEND_E8_OFFSET,
        })?;

    log::info!(
        "AOB resolution complete (base=0x{:X}): UpdateParts=+0x{:X}, ProcessRequests=+0x{:X}, \
         BuildProtector=+0x{:X}, BuildFaceHair=+0x{:X}, invis=[+0x{:X}, +0x{:X}, +0x{:X}], \
         FD4_append=+0x{:X}, WorldChrMan=+0x{:X} (MainPlayer=+0x{:X})",
        base_addr,
        update_parts_rva,
        process_requests_rva,
        build_protector_rva,
        build_face_hair_rva,
        invis_1_rva,
        invis_2_rva,
        invis_3_rva,
        fd4_append_rva,
        world_chr_man_rva,
        main_player_offset
    );

    Ok(ResolvedAddresses {
        update_parts: base_addr + update_parts_rva,
        process_requests: base_addr + process_requests_rva,
        build_protector: base_addr + build_protector_rva,
        build_face_hair: base_addr + build_face_hair_rva,
        invis_1: base_addr + invis_1_rva,
        invis_2: base_addr + invis_2_rva,
        invis_3: base_addr + invis_3_rva,
        fd4_append_wstr: base_addr + fd4_append_rva,
        world_chr_man_global: base_addr + world_chr_man_rva,
        main_player_offset,
    })
}

/// Scans `nightreign.exe` using unique (`hits == 1`) AOB signatures and installs the
/// zero-`regulation.bin` armor/head/visibility engine hooks via MinHook.
///
/// Aborts cleanly without patching any instruction if any signature does not match uniquely.
pub fn install_engine_hooks(state: Arc<WardrobeState>) -> Result<EngineHookGuard, HookError> {
    if RUNTIME.get().is_some() {
        return Err(HookError::AlreadyInstalled);
    }

    let hmodule = unsafe {
        GetModuleHandleW(w!("nightreign.exe"))
            .or_else(|_| GetModuleHandleW(PCWSTR::null()))
            .map_err(|_| HookError::ModuleNotFound)?
    };
    let module_base = hmodule.0 as *const u8;
    if module_base.is_null() {
        return Err(HookError::ModuleNotFound);
    }

    let addrs = unsafe { resolve_engine_addresses(module_base) }?;

    let fd4_append_fn: Fd4AppendWstrFn = unsafe { std::mem::transmute(addrs.fd4_append_wstr) };
    let runtime = HookRuntime {
        state,
        world_chr_man_global: addrs.world_chr_man_global,
        main_player_offset: addrs.main_player_offset,
        fd4_append_wstr: fd4_append_fn,
        refresh_tracker: Mutex::new(RefreshTracker::default()),
    };

    let hook_specs: [(&'static str, usize, *mut c_void, &AtomicUsize); 7] = [
        (
            "PlayerIns::UpdateParts",
            addrs.update_parts,
            detour_update_parts as *mut c_void,
            &ORIG_UPDATE_PARTS,
        ),
        (
            "PartsRequestManager::ProcessRequests",
            addrs.process_requests,
            detour_process_requests as *mut c_void,
            &ORIG_PROCESS_REQUESTS,
        ),
        (
            "BuildProtectorPartName",
            addrs.build_protector,
            detour_build_protector_part_name as *mut c_void,
            &ORIG_BUILD_PROTECTOR,
        ),
        (
            "BuildFaceHairPartName",
            addrs.build_face_hair,
            detour_build_face_hair_part_name as *mut c_void,
            &ORIG_BUILD_FACE_HAIR,
        ),
        (
            "invisibleFlag_1",
            addrs.invis_1,
            detour_invisible_flag_1 as *mut c_void,
            &ORIG_INVIS_1,
        ),
        (
            "invisibleFlag_2",
            addrs.invis_2,
            detour_invisible_flag_2 as *mut c_void,
            &ORIG_INVIS_2,
        ),
        (
            "invisibleFlag_3",
            addrs.invis_3,
            detour_invisible_flag_3 as *mut c_void,
            &ORIG_INVIS_3,
        ),
    ];

    let mut created_targets = Vec::with_capacity(hook_specs.len());

    // Create all hooks first and store trampolines BEFORE enabling any hook so no detour
    // can ever observe a zero trampoline pointer.
    for (name, target_addr, detour_ptr, slot) in hook_specs {
        let create_res = unsafe { MinHook::create_hook(target_addr as *mut c_void, detour_ptr) };
        match create_res {
            Ok(trampoline) => {
                slot.store(trampoline as usize, Ordering::Release);
                created_targets.push(target_addr);
            }
            Err(status) => {
                log::error!("MinHook::create_hook failed for '{}': {}", name, status);
                for &prev in created_targets.iter().rev() {
                    unsafe {
                        let _ = MinHook::remove_hook(prev as *mut c_void);
                    }
                }
                return Err(HookError::MinHookFailed {
                    stage: "creating hook",
                    hook: name,
                    status,
                });
            }
        }
    }

    if RUNTIME.set(runtime).is_err() {
        for &prev in created_targets.iter().rev() {
            unsafe {
                let _ = MinHook::remove_hook(prev as *mut c_void);
            }
        }
        return Err(HookError::AlreadyInstalled);
    }

    // Queue-enable all 7 hooks atomically so the engine never sees a half-hooked state.
    for (name, target_addr, _, _) in hook_specs {
        if let Err(status) = unsafe { MinHook::queue_enable_hook(target_addr as *mut c_void) } {
            log::error!(
                "MinHook::queue_enable_hook failed for '{}': {}",
                name,
                status
            );
            for &prev in created_targets.iter().rev() {
                unsafe {
                    let _ = MinHook::remove_hook(prev as *mut c_void);
                }
            }
            return Err(HookError::MinHookFailed {
                stage: "queueing hook enable",
                hook: name,
                status,
            });
        }
    }

    if let Err(status) = unsafe { MinHook::apply_queued() } {
        log::error!("MinHook::apply_queued failed: {}", status);
        for &prev in created_targets.iter().rev() {
            unsafe {
                let _ = MinHook::disable_hook(prev as *mut c_void);
                let _ = MinHook::remove_hook(prev as *mut c_void);
            }
        }
        return Err(HookError::MinHookFailed {
            stage: "applying queued hooks",
            hook: "all",
            status,
        });
    }

    let feel_targets = unsafe { crate::hooks::feel::install_feel_hooks(module_base) };
    created_targets.extend(feel_targets);

    log::info!(
        "Enabled {} engine hooks cleanly via MinHook",
        created_targets.len()
    );
    Ok(EngineHookGuard {
        targets: created_targets,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_engine_hook_guard_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<EngineHookGuard>();
    }

    #[test]
    fn test_format_protector_part_name_all_four_slots() {
        assert_eq!(
            format_protector_part_name(1, 4045, false).as_deref(),
            Some("HD_M_4045")
        );
        assert_eq!(
            format_protector_part_name(2, 4045, false).as_deref(),
            Some("BD_M_4045")
        );
        assert_eq!(
            format_protector_part_name(3, 4045, false).as_deref(),
            Some("AM_M_4045")
        );
        assert_eq!(
            format_protector_part_name(4, 4045, false).as_deref(),
            Some("LG_M_4045")
        );

        // Low-res (_L) suffix & zero-padding below 1000
        assert_eq!(
            format_protector_part_name(1, 4045, true).as_deref(),
            Some("HD_M_4045_L")
        );
        assert_eq!(
            format_protector_part_name(2, 42, true).as_deref(),
            Some("BD_M_0042_L")
        );
        assert_eq!(
            format_protector_part_name(3, 4045, true).as_deref(),
            Some("AM_M_4045_L")
        );
        assert_eq!(
            format_protector_part_name(4, 4045, true).as_deref(),
            Some("LG_M_4045_L")
        );

        // Non-armor slots (face=0, hair=5, weapons=6..23, facegen=24..30) return None
        assert_eq!(format_protector_part_name(0, 4045, false), None);
        assert_eq!(format_protector_part_name(5, 4045, false), None);
        assert_eq!(format_protector_part_name(6, 4045, false), None);
        assert_eq!(format_protector_part_name(30, 4045, false), None);
    }

    #[test]
    fn test_tls_override_guard_clears_on_drop_and_panic() {
        assert_eq!(current_tls_override(), None);

        let ov = ActiveOverride::new(4045, true);

        // Normal RAII drop clears TLS unconditionally.
        {
            let _guard = TlsOverrideGuard::enter(Some(ov), true);
            assert_eq!(current_tls_override(), Some(ov));
            assert_eq!(next_tls_protector_call(), Some((ov, true, 1)));
            assert_eq!(next_tls_protector_call(), Some((ov, true, 2)));
        }
        assert_eq!(current_tls_override(), None);

        // Panic unwind inside guarded scope must still drop guard and clear TLS!
        let panic_result = std::panic::catch_unwind(|| {
            let _guard = TlsOverrideGuard::enter(Some(ov), false);
            assert_eq!(current_tls_override(), Some(ov));
            panic!("simulated engine detour panic");
        });
        assert!(panic_result.is_err());
        assert_eq!(current_tls_override(), None);
    }

    #[test]
    fn test_parts_type_mapping_and_hero_id_fallback() {
        assert_eq!(parts_type_to_slot_edi(5), Some(1)); // HD
        assert_eq!(parts_type_to_slot_edi(2), Some(2)); // BD
        assert_eq!(parts_type_to_slot_edi(1), Some(3)); // AM
        assert_eq!(parts_type_to_slot_edi(6), Some(4)); // LG
        assert_eq!(parts_type_to_slot_edi(0), None);
        assert_eq!(parts_type_to_slot_edi(7), None);

        assert_eq!(select_canonical_hero_id(5030, 100), Some(5030));
        assert_eq!(select_canonical_hero_id(-1, 5010), Some(5010));
        assert_eq!(select_canonical_hero_id(-1, -1), None);
    }

    #[test]
    fn test_refresh_tracker_defers_while_busy_and_triggers_on_state_change() {
        let mut tracker = RefreshTracker::default();
        let snap1 = RefreshSnapshot {
            player_ptr: 0x1000,
            req_mgr_ptr: 0x2000,
            hero_id: 5030,
            revision: 0,
            effective_override: None,
        };

        // Busy frame must defer without losing pending refresh.
        assert!(!tracker.check_and_commit(snap1, true));
        // Next idle frame fires and commits.
        assert!(tracker.check_and_commit(snap1, false));
        // Repeated idle frame with unchanged state does not re-trigger.
        assert!(!tracker.check_and_commit(snap1, false));

        // Hotkey revision bump triggers immediate reload on next idle frame.
        let snap2 = RefreshSnapshot {
            revision: 1,
            effective_override: Some(ActiveOverride::new(4045, true)),
            ..snap1
        };
        assert!(tracker.check_and_commit(snap2, false));
        assert!(!tracker.check_and_commit(snap2, false));

        // Player respawn / warp (new PlayerIns* pointer) re-triggers cleanly.
        let snap3 = RefreshSnapshot {
            player_ptr: 0x3000,
            ..snap2
        };
        assert!(tracker.check_and_commit(snap3, false));
    }
}

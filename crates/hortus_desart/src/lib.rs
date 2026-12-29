pub mod assets;
pub mod config;
pub mod discovery;
pub mod hooks;
pub mod i18n;
pub mod input;
pub mod render;
pub mod state;
pub mod ui;

use std::ffi::{c_void, OsString};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use log::{LevelFilter, Log, Metadata, Record};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, BOOL, HANDLE, HMODULE, HWND, LPARAM, MAX_PATH, TRUE};
use windows::Win32::Globalization::GetUserDefaultUILanguage;
use windows::Win32::System::LibraryLoader::{
    DisableThreadLibraryCalls, GetModuleFileNameW, GetModuleHandleW,
};
use windows::Win32::System::SystemServices::DLL_PROCESS_ATTACH;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
};

use crate::assets::{
    default_game_dir, default_me3_cache_dir, font_gfx::load_font_chain,
    load_vanilla_bundle_and_fonts,
};
use crate::config::Config;
use crate::discovery::discover_skins_from_env;
use crate::hooks::menu::MenuBridge;
use crate::hooks::parts::{install_engine_hooks, EngineHookGuard};
use crate::i18n::{resolve_language, ResolvedLang, Strings};
use crate::state::WardrobeState;
use crate::ui::appearance::{AppearanceOverlay, PreloadedUiAssets};

pub const COMPANION_SUBDIR: &str = "hortus_desart";

const MODULE_WAIT_ATTEMPTS: usize = 50;
const MODULE_WAIT_INTERVAL: Duration = Duration::from_millis(200);
const HOOK_INSTALL_ATTEMPTS: usize = 5;
const HOOK_RETRY_INTERVAL: Duration = Duration::from_millis(500);
const OVERLAY_READY_WAIT_ATTEMPTS: usize = 75;
const OVERLAY_READY_WAIT_INTERVAL: Duration = Duration::from_millis(200);
/// Short settle delay after `d3d12.dll` + visible game window are detected so Steam Overlay
/// (`GameOverlayRenderer64.dll`) and Nightreign's SwapChain finish initial setup cleanly.
const STEAM_OVERLAY_SETTLE_DELAY: Duration = Duration::from_millis(1500);

/// Keeps engine hook trampolines alive for the lifetime of the DLL.
static ENGINE_HOOKS: OnceLock<EngineHookGuard> = OnceLock::new();

#[link(name = "kernel32")]
extern "system" {
    fn CreateThread(
        lp_thread_attributes: *const c_void,
        dw_stack_size: usize,
        lp_start_address: unsafe extern "system" fn(*mut c_void) -> u32,
        lp_parameter: *mut c_void,
        dw_creation_flags: u32,
        lp_thread_id: *mut u32,
    ) -> *mut c_void;
}

/// Lightweight, panic-free file logger writing UTC timestamped lines to `<dll_dir>/hortus_desart.log`.
struct FileLogger {
    file: Mutex<File>,
}

impl FileLogger {
    fn open(path: &Path) -> Option<Self> {
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(path)
            .ok()?;
        Some(Self {
            file: Mutex::new(file),
        })
    }
}

impl Log for FileLogger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.level() <= log::Level::Debug
    }

    fn log(&self, record: &Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let ts = format_utc_timestamp(SystemTime::now());
        let line = format!(
            "[{}] [{:<5}] [{}] {}\r\n",
            ts,
            record.level(),
            record.target(),
            record.args()
        );
        if let Ok(mut guard) = self.file.lock() {
            let _ = guard.write_all(line.as_bytes());
            let _ = guard.flush();
        }
    }

    fn flush(&self) {
        if let Ok(mut guard) = self.file.lock() {
            let _ = guard.flush();
        }
    }
}

/// Formats `SystemTime` as `YYYY-MM-DD HH:MM:SS.mmmZ` without external dependencies.
fn format_utc_timestamp(now: SystemTime) -> String {
    let dur = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    let total_secs = dur.as_secs();
    let millis = dur.subsec_millis();

    let secs_of_day = total_secs % 86_400;
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;

    // Howard Hinnant's civil_from_days algorithm (days since 1970-01-01).
    let z = (total_secs / 86_400) as i64 + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let day = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let month = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let year = y + if month <= 2 { 1 } else { 0 };

    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

fn init_file_logger(log_path: &Path) {
    if let Some(logger) = FileLogger::open(log_path) {
        if log::set_boxed_logger(Box::new(logger)).is_ok() {
            log::set_max_level(LevelFilter::Debug);
        }
    }
}

/// Resolves the directory containing our DLL using `GetModuleFileNameW`.
/// Must ONLY be called outside the Windows loader lock.
fn resolve_dll_dir(hinst_raw: usize) -> PathBuf {
    let hmodule = HMODULE(hinst_raw as *mut c_void);
    let mut cap = MAX_PATH as usize;

    loop {
        let mut buf = vec![0u16; cap];
        let len = unsafe { GetModuleFileNameW(hmodule, &mut buf) } as usize;
        if len == 0 {
            break;
        }
        if len < buf.len() {
            let full = PathBuf::from(OsString::from_wide(&buf[..len]));
            if let Some(parent) = full.parent() {
                return parent.to_path_buf();
            }
            return full;
        }
        if cap >= 32_768 {
            break;
        }
        cap *= 2;
    }

    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn wait_for_nightreign_module() -> bool {
    for attempt in 0..MODULE_WAIT_ATTEMPTS {
        let ready = unsafe { GetModuleHandleW(w!("nightreign.exe")).is_ok() };
        if ready {
            if attempt > 0 {
                log::info!("nightreign.exe module ready after {} checks", attempt + 1);
            }
            return true;
        }
        thread::sleep(MODULE_WAIT_INTERVAL);
    }

    // Fall back to main executable module handle if process binary was renamed.
    let fallback = unsafe { GetModuleHandleW(PCWSTR::null()).is_ok() };
    log::warn!(
        "nightreign.exe module handle not found after {}ms; fallback main module present={}",
        MODULE_WAIT_ATTEMPTS as u64 * MODULE_WAIT_INTERVAL.as_millis() as u64,
        fallback
    );
    fallback
}

/// Checks whether this process has at least one visible top-level window.
fn has_visible_process_window() -> bool {
    struct SearchCtx {
        pid: u32,
        found: bool,
    }

    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut SearchCtx);
        let mut wpid: u32 = 0;
        let _ = GetWindowThreadProcessId(hwnd, Some(&mut wpid));
        if wpid == ctx.pid && IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() {
            ctx.found = true;
            return BOOL(0);
        }
        BOOL(1)
    }

    let mut ctx = SearchCtx {
        pid: unsafe { GetCurrentProcessId() },
        found: false,
    };
    unsafe {
        let _ = EnumWindows(Some(enum_cb), LPARAM(&mut ctx as *mut SearchCtx as isize));
    }
    ctx.found
}

/// Waits until `d3d12.dll` is loaded and the game main window is visible, followed by a brief
/// settle delay so Steam Overlay (`GameOverlayRenderer64.dll`) coexists cleanly.
fn wait_for_dx12_and_window_ready() -> bool {
    for attempt in 0..OVERLAY_READY_WAIT_ATTEMPTS {
        let d3d12_loaded = unsafe { GetModuleHandleW(w!("d3d12.dll")).is_ok() };
        let window_ready = has_visible_process_window();
        if d3d12_loaded && window_ready {
            log::info!(
                "DX12 + visible game window ready after {} checks; settling {}ms for Steam Overlay coexistence",
                attempt + 1,
                STEAM_OVERLAY_SETTLE_DELAY.as_millis()
            );
            thread::sleep(STEAM_OVERLAY_SETTLE_DELAY);
            return true;
        }
        thread::sleep(OVERLAY_READY_WAIT_INTERVAL);
    }

    let d3d12_loaded = unsafe { GetModuleHandleW(w!("d3d12.dll")).is_ok() };
    log::warn!(
        "Timed out waiting for DX12/window readiness (d3d12_loaded={}); proceeding cautiously",
        d3d12_loaded
    );
    d3d12_loaded
}

/// Loads retail UI sprites (`SB_In_Game_0/1`), `DefineFont3` / Windows-serif glyph atlas,
/// `appearance_icon.png`, and per-skin PNGs on the detached background thread.
fn preload_overlay_assets(
    dll_dir: &Path,
    state: &WardrobeState,
    lang: ResolvedLang,
) -> PreloadedUiAssets {
    let (vanilla_bundle, glyph_atlas) = match (default_game_dir(), default_me3_cache_dir()) {
        (Some(game_dir), Some(cache_dir)) => {
            log::info!(
                "Loading retail UI bundle & DefineFont3 fonts (game_dir={}, cache_dir={})",
                game_dir.display(),
                cache_dir.display()
            );
            load_vanilla_bundle_and_fonts(&game_dir, &cache_dir, lang)
        }
        (game_dir, cache_dir) => {
            log::info!(
                "Retail BHD5 paths incomplete (game_dir={:?}, cache_dir={:?}); using procedural UI + Windows serif fallback",
                game_dir,
                cache_dir
            );
            (None, load_font_chain(None, lang))
        }
    };

    let skins = state.skins();
    let (appearance_icon, default_icon, skin_images) =
        PreloadedUiAssets::decode_skin_and_tab_pngs(dll_dir, &skins);
    log::info!(
        "Preloaded overlay PNGs: appearance_icon={}, default_icon={}, skins={}",
        appearance_icon.is_some(),
        default_icon.is_some(),
        skin_images.len()
    );

    PreloadedUiAssets {
        vanilla_bundle,
        glyph_atlas,
        appearance_icon,
        default_icon,
        skin_images,
    }
}

fn init_dx12_overlay(
    dll_dir: &Path,
    cfg: &Config,
    lang: ResolvedLang,
    state: Arc<WardrobeState>,
    ui_toggle: Arc<AtomicBool>,
    overlay_owns_escape: Arc<AtomicBool>,
) {
    // 1. Configure HDR paper-white nits before DX12 shaders initialize.
    render::set_hdr_paper_white_nits(cfg.hdr_paper_white_nits);
    log::info!(
        "OverlayUI=1: HDR paper-white configured to {:.1} nits",
        render::hdr_paper_white_nits()
    );

    // 2. Load retail UI sprites, DefineFont3/fallback font atlas, and skin PNGs off DllMain.
    let preloaded = preload_overlay_assets(dll_dir, &state, lang);

    // 3. Install CS::MainDialog tail-tab hook and optional custom Scaleform tab-icon hook
    //    (falls back to native mirror icons 40335/40329 when appearance_icon.png is absent).
    let tab_icon_rgba = preloaded
        .appearance_icon
        .as_ref()
        .map(|img| (img.rgba.as_slice(), img.width, img.height));
    let menu_bridge = MenuBridge::install_for_process_with_icon(lang, tab_icon_rgba);
    log::info!(
        "OverlayUI=1: CS::MainDialog tail-tab bridge initialized (custom_scaleform_icon={})",
        menu_bridge.is_custom_scaleform_icon_active()
    );

    // 4. Wait until d3d12.dll + visible main game window are ready (Steam Overlay coexistence).
    if !wait_for_dx12_and_window_ready() {
        log::error!("OverlayUI=1: d3d12.dll not loaded; skipping hudhook attachment (hotkeys remain active)");
        return;
    }

    // 5. Build and attach DX12 HDR-patched hudhook overlay.
    let overlay = AppearanceOverlay::new(state, ui_toggle, lang, menu_bridge, preloaded);
    match hudhook::Hudhook::builder()
        .with::<hudhook::hooks::dx12::ImguiDx12Hooks>(overlay)
        .build()
        .apply()
    {
        Ok(()) => {
            // Hand Escape handling exclusively to synchronous WndProc interception so the
            // 15ms hotkey poller never races ahead and leaks Esc into Nightreign's pause menu.
            overlay_owns_escape.store(true, Ordering::Release);
            log::info!("OverlayUI=1: hudhook DX12 Appearance overlay attached successfully");
        }
        Err(status) => log::error!(
            "OverlayUI=1: hudhook DX12 attachment failed ({:?}); hotkeys remain active",
            status
        ),
    }
}

/// Resolves the INI configuration file path relative to the DLL directory.
///
/// Prefers `<dll_dir>/hortus_desart/config.ini` (ME3 Manager native companion layout),
/// falling back to `<dll_dir>/hortus_desart.ini` and `<dll_dir>/hortus_desart/hortus_desart.ini`.
pub fn resolve_ini_path(dll_dir: &Path) -> PathBuf {
    let companion_dir = dll_dir.join(COMPANION_SUBDIR);
    let candidates = [
        companion_dir.join("config.ini"),
        dll_dir.join("hortus_desart.ini"),
        companion_dir.join("hortus_desart.ini"),
    ];
    for candidate in &candidates {
        if candidate.is_file() {
            return candidate.clone();
        }
    }
    candidates[0].clone()
}

fn bootstrap_worker(hinst_raw: usize) {
    // 1. Resolve DLL directory off the loader lock.
    let dll_dir = resolve_dll_dir(hinst_raw);

    // 2. Initialize lightweight file logger (best-effort, never panics).
    let log_path = dll_dir.join("hortus_desart.log");
    init_file_logger(&log_path);

    log::info!(
        "Hortus deSart v{} initializing (dll_dir={})",
        env!("CARGO_PKG_VERSION"),
        dll_dir.display()
    );

    // 3. Load configuration via Config::load_or_default.
    let ini_path = resolve_ini_path(&dll_dir);
    let cfg = Config::load_or_default(&ini_path);
    log::info!(
        "Config loaded from {} (exists={}): overlay_ui={}, language={:?}, hdr_paper_white_nits={:.1}",
        ini_path.display(),
        ini_path.exists(),
        cfg.overlay_ui,
        cfg.language,
        cfg.hdr_paper_white_nits
    );

    // 4. Resolve language from INI preference + Windows UI language.
    let os_lcid = unsafe { GetUserDefaultUILanguage() };
    let lang = resolve_language(cfg.language, os_lcid);
    let strings = Strings::for_lang(lang);
    log::info!(
        "Resolved language: {:?} (os_lcid=0x{:04X}, ui_title='{}')",
        lang,
        os_lcid,
        strings.title
    );

    // 5. Discover skins from ME3_LAUNCHER_HOST_CONFIG_PATH (or sibling packages fallback).
    match std::env::var("ME3_LAUNCHER_HOST_CONFIG_PATH") {
        Ok(val) => log::info!("ME3_LAUNCHER_HOST_CONFIG_PATH={}", val),
        Err(_) => log::info!("ME3_LAUNCHER_HOST_CONFIG_PATH not set; using sibling package scan"),
    }
    let skins = discover_skins_from_env(&dll_dir);
    log::info!("Discovered {} skin package(s):", skins.len());
    for skin in &skins {
        log::info!(
            "  skin id='{}' part_id={:04} name='{}' on_disk={} dir={}",
            skin.id,
            skin.part_id,
            skin.name,
            skin.has_bd_partsbnd_on_disk(),
            skin.package_dir.display()
        );
    }

    // 6. Initialize persistent WardrobeState.
    let state_path = dll_dir.join("state.json");
    let state = Arc::new(WardrobeState::new(skins, state_path.clone()));
    log::info!(
        "WardrobeState initialized (state_path={})",
        state_path.display()
    );

    // 7. Wait until nightreign.exe module is mapped, then install engine hooks and keep guard alive.
    let _module_ready = wait_for_nightreign_module();
    let mut installed = false;
    for attempt in 1..=HOOK_INSTALL_ATTEMPTS {
        match install_engine_hooks(Arc::clone(&state)) {
            Ok(guard) => {
                if ENGINE_HOOKS.set(guard).is_err() {
                    log::warn!("Engine hooks guard already initialized");
                }
                log::info!(
                    "Engine hooks installed successfully on attempt {}/{}",
                    attempt,
                    HOOK_INSTALL_ATTEMPTS
                );
                installed = true;
                break;
            }
            Err(err) => {
                log::error!(
                    "Engine hook installation attempt {}/{} failed: {}",
                    attempt,
                    HOOK_INSTALL_ATTEMPTS,
                    err
                );
                if attempt < HOOK_INSTALL_ATTEMPTS {
                    thread::sleep(HOOK_RETRY_INTERVAL);
                }
            }
        }
    }
    if !installed {
        log::error!("Engine hooks could not be installed; wardrobe hot-swapping will be inactive");
    }

    // 8. Spawn foreground-only hardware scan-code hotkey listener (detached for process lifetime).
    let ui_toggle = Arc::new(AtomicBool::new(false));
    let overlay_owns_escape = Arc::new(AtomicBool::new(false));
    let _hotkey_thread = input::spawn_hotkey_loop_with_overlay_flag(
        cfg.hotkeys.clone(),
        Arc::clone(&state),
        Arc::clone(&ui_toggle),
        Arc::clone(&overlay_owns_escape),
    );

    // 9. Skip DX12 overlay initialization and retail asset loading when OverlayUI=0.
    if !cfg.overlay_ui {
        log::info!("OverlayUI=0: pure hotkey mode active (DX12/hudhook/BHD5 completely skipped)");
        return;
    }

    // 10. OverlayUI=1: preload retail assets/fonts off DllMain and attach delayed DX12 overlay.
    init_dx12_overlay(&dll_dir, &cfg, lang, state, ui_toggle, overlay_owns_escape);
}

unsafe extern "system" fn bootstrap_thread_proc(param: *mut c_void) -> u32 {
    let hinst_raw = param as usize;
    let res = std::panic::catch_unwind(move || {
        bootstrap_worker(hinst_raw);
    });
    if res.is_err() {
        log::error!("Hortus deSart bootstrap worker panicked unexpectedly");
        return 1;
    }
    0
}

/// Loader-lock-safe DLL entry point.
///
/// Calls `DisableThreadLibraryCalls` and spawns a detached bootstrap worker thread via
/// `CreateThread` so file I/O, module scanning, and hook setup run outside the loader lock.
#[no_mangle]
pub unsafe extern "system" fn DllMain(
    hinst: HMODULE,
    reason: u32,
    _reserved: *mut c_void,
) -> BOOL {
    if reason == DLL_PROCESS_ATTACH {
        let _ = DisableThreadLibraryCalls(hinst);
        let thread_handle = CreateThread(
            std::ptr::null(),
            0,
            bootstrap_thread_proc,
            hinst.0,
            0,
            std::ptr::null_mut(),
        );
        if !thread_handle.is_null() {
            let _ = CloseHandle(HANDLE(thread_handle));
        }
    }
    TRUE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_format_utc_timestamp_epoch_and_known_date() {
        assert_eq!(
            format_utc_timestamp(UNIX_EPOCH),
            "1970-01-01 00:00:00.000Z"
        );
        // 2026-12-29 03:38:25.123Z = 1_798_515_505 s + 123 ms
        let ts = UNIX_EPOCH + Duration::from_secs(1_798_515_505) + Duration::from_millis(123);
        assert_eq!(format_utc_timestamp(ts), "2026-12-29 03:38:25.123Z");
    }

    #[test]
    fn test_resolve_ini_path_prefers_companion_config_and_falls_back_to_flat() {
        let root = std::env::temp_dir().join(format!(
            "hortus_ini_resolve_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let companion_cfg = root.join(COMPANION_SUBDIR).join("config.ini");
        let flat_ini = root.join("hortus_desart.ini");

        // Neither present -> canonical companion config.ini path returned.
        assert_eq!(resolve_ini_path(&root), companion_cfg);

        // Flat legacy hortus_desart.ini present -> used as fallback.
        std::fs::write(&flat_ini, "[General]\nOverlayUI = 0\n").unwrap();
        assert_eq!(resolve_ini_path(&root), flat_ini);

        // Companion config.ini present -> takes precedence over flat ini.
        std::fs::create_dir_all(companion_cfg.parent().unwrap()).unwrap();
        std::fs::write(&companion_cfg, "[General]\nOverlayUI = 1\n").unwrap();
        assert_eq!(resolve_ini_path(&root), companion_cfg);

        let _ = std::fs::remove_dir_all(&root);
    }
}

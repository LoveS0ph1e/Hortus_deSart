use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, MapVirtualKeyW, MAPVK_VSC_TO_VK_EX, VK_CONTROL, VK_ESCAPE, VK_LCONTROL,
    VK_LMENU, VK_LSHIFT, VK_MENU, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

use crate::config::{HotkeyBinding, HotkeyConfig};
use crate::state::WardrobeState;
use crate::ui::layout::Rect;

/// Windows virtual key sent by IMEs (e.g. Chinese Pinyin) when intercepting keystrokes.
pub const VK_PROCESSKEY: u16 = 0xE5;
/// Standard virtual key code for Escape.
pub const VK_ESCAPE_CODE: u16 = 0x1B;
/// Standard virtual key code for Return / Enter.
pub const VK_RETURN_CODE: u16 = 0x0D;
/// Standard virtual key codes for Arrow navigation.
pub const VK_LEFT_CODE: u16 = 0x25;
pub const VK_UP_CODE: u16 = 0x26;
pub const VK_RIGHT_CODE: u16 = 0x27;
pub const VK_DOWN_CODE: u16 = 0x28;
/// Standard virtual key code for `F` (native Nightreign `[F]:替换` equip key).
pub const VK_F_CODE: u16 = 0x46;
/// Standard virtual key code for `Q` (native Nightreign menu close key).
pub const VK_Q_CODE: u16 = 0x51;
/// Standard virtual key code for `R` (reset vanilla while panel is open).
pub const VK_R_CODE: u16 = 0x52;
/// Standard virtual key codes for F1 / F2 tab navigation.
pub const VK_F1_CODE: u16 = 0x70;
pub const VK_F2_CODE: u16 = 0x71;

/// Hardware scan code for Escape (Row 0, Esc).
pub const SCANCODE_ESCAPE: u16 = 0x01;
/// Hardware scan code for Apostrophe / Quote (`'` on US ANSI layout).
pub const SCANCODE_APOSTROPHE: u16 = 0x28;
/// Hardware scan code for Slash (`/` on US ANSI layout).
pub const SCANCODE_SLASH: u16 = 0x35;
/// Hardware scan code for Right Bracket (`]` on US ANSI layout).
pub const SCANCODE_RBRACKET: u16 = 0x1B;
/// Hardware scan code for Backslash (`\` on US ANSI layout).
pub const SCANCODE_BACKSLASH: u16 = 0x2B;

// Win32 raw input, mouse & keyboard message constants (used by selective WndProc interception).
pub const WM_INPUT: u32 = 0x00FF;
pub const WM_KEYDOWN: u32 = 0x0100;
pub const WM_KEYUP: u32 = 0x0101;
pub const WM_CHAR: u32 = 0x0102;
pub const WM_SYSKEYDOWN: u32 = 0x0104;
pub const WM_SYSKEYUP: u32 = 0x0105;
pub const WM_MOUSEMOVE: u32 = 0x0200;
pub const WM_LBUTTONDOWN: u32 = 0x0201;
pub const WM_LBUTTONUP: u32 = 0x0202;
pub const WM_LBUTTONDBLCLK: u32 = 0x0203;
pub const WM_RBUTTONDOWN: u32 = 0x0204;
pub const WM_RBUTTONUP: u32 = 0x0205;
pub const WM_RBUTTONDBLCLK: u32 = 0x0206;
pub const WM_MBUTTONDOWN: u32 = 0x0207;
pub const WM_MBUTTONUP: u32 = 0x0208;
pub const WM_MBUTTONDBLCLK: u32 = 0x0209;
pub const WM_MOUSEWHEEL: u32 = 0x020A;
pub const WM_XBUTTONDOWN: u32 = 0x020B;
pub const WM_XBUTTONUP: u32 = 0x020C;
pub const WM_MOUSEHWHEEL: u32 = 0x020E;

const POLL_INTERVAL: Duration = Duration::from_millis(15);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyAction {
    TogglePanel,
    CycleNext,
    ResetVanilla,
    ClosePanel,
}

/// Pure keyboard navigation actions available while the Appearance panel is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelNavAction {
    MoveUp,
    MoveDown,
    MoveLeft,
    MoveRight,
    Confirm,
    ResetVanilla,
    ClosePanel,
    PrevTab,
    NextTab,
}

/// Selective per-message game input blocker for Steam Overlay and 3D gameplay coexistence.
///
/// When `!panel_open`, returns `false`. When `panel_open`, blocks mouse button and wheel
/// messages only when `cursor` lies inside any rect in `hit_rects`, passing viewport clicks,
/// movement keys, `WM_MOUSEMOVE`, and Steam `Shift+Tab` through to Nightreign.
pub fn should_block_game_message(
    msg: u32,
    cursor: (f32, f32),
    panel_open: bool,
    hit_rects: &[Rect],
) -> bool {
    if !panel_open {
        return false;
    }

    let is_mouse_click_or_wheel = matches!(
        msg,
        WM_LBUTTONDOWN
            | WM_LBUTTONUP
            | WM_LBUTTONDBLCLK
            | WM_RBUTTONDOWN
            | WM_RBUTTONUP
            | WM_RBUTTONDBLCLK
            | WM_MBUTTONDOWN
            | WM_MBUTTONUP
            | WM_MBUTTONDBLCLK
            | WM_MOUSEWHEEL
            | WM_MOUSEHWHEEL
            | WM_XBUTTONDOWN
            | WM_XBUTTONUP
    );

    if !is_mouse_click_or_wheel {
        return false;
    }

    hit_rects
        .iter()
        .any(|rect| rect.contains(cursor.0, cursor.1))
}

/// Decides whether a keyboard event maps to a panel navigation action while `panel_open`.
///
/// Strictly leaves `WASD`, `Space`, `Shift+Tab`, and all modifier combinations untouched
/// so character movement and Steam Overlay always work freely while browsing skins.
pub fn match_panel_nav_key(
    vk: u16,
    panel_open: bool,
    ctrl_down: bool,
    alt_down: bool,
    shift_down: bool,
) -> Option<PanelNavAction> {
    if !panel_open || ctrl_down || alt_down || shift_down {
        return None;
    }

    match vk {
        VK_UP_CODE => Some(PanelNavAction::MoveUp),
        VK_DOWN_CODE => Some(PanelNavAction::MoveDown),
        VK_LEFT_CODE => Some(PanelNavAction::MoveLeft),
        VK_RIGHT_CODE => Some(PanelNavAction::MoveRight),
        VK_RETURN_CODE | VK_F_CODE => Some(PanelNavAction::Confirm),
        VK_R_CODE => Some(PanelNavAction::ResetVanilla),
        VK_ESCAPE_CODE | VK_Q_CODE => Some(PanelNavAction::ClosePanel),
        VK_F1_CODE => Some(PanelNavAction::PrevTab),
        VK_F2_CODE => Some(PanelNavAction::NextTab),
        _ => None,
    }
}

/// Returns `true` when raw mouse input (`WM_INPUT`) should be swallowed from Nightreign's
/// 3D camera controller: ONLY in standalone `Ctrl+'` mode (`panel_open && !native_menu_open`)
/// while the cursor is unlocked so dragging the cursor to pick a skin does not spin the camera.
#[inline]
pub fn should_block_raw_camera_input(
    msg: u32,
    panel_open: bool,
    native_menu_open: bool,
) -> bool {
    msg == WM_INPUT && panel_open && !native_menu_open
}

/// Selective keyboard filter for panel navigation keys (`Esc`, `Q`, `Enter`, `F`, arrows, `R`)
/// while leaving movement keys (`WASD`, `Space`) and Steam `Shift+Tab` unblocked.
pub fn should_block_panel_nav_key(
    msg: u32,
    vk: u16,
    panel_open: bool,
    ctrl_down: bool,
    alt_down: bool,
    shift_down: bool,
) -> bool {
    if !panel_open || ctrl_down || alt_down || shift_down {
        return false;
    }
    if !matches!(msg, WM_KEYDOWN | WM_KEYUP | WM_CHAR) {
        return false;
    }
    matches!(
        vk,
        VK_ESCAPE_CODE
            | VK_Q_CODE
            | VK_RETURN_CODE
            | VK_F_CODE
            | VK_LEFT_CODE
            | VK_UP_CODE
            | VK_RIGHT_CODE
            | VK_DOWN_CODE
            | VK_R_CODE
            | VK_F1_CODE
            | VK_F2_CODE
    )
}

/// Extracts signed `(x, y)` client coordinates from a Win32 mouse `lParam`.
#[inline]
pub fn decode_lparam_cursor(lparam: isize) -> (f32, f32) {
    let x = (lparam & 0xFFFF) as i16 as f32;
    let y = ((lparam >> 16) & 0xFFFF) as i16 as f32;
    (x, y)
}

/// Extracts signed mouse wheel delta notches (`+1.0` scroll up, `-1.0` scroll down) from `wParam`.
#[inline]
pub fn decode_wheel_delta(wparam: usize) -> f32 {
    let raw = ((wparam >> 16) & 0xFFFF) as i16;
    raw as f32 / 120.0
}

/// Checks whether a single key event matches a configured `HotkeyBinding`.
///
/// To remain immune to Chinese/CJK IME translation (where Windows substitutes
/// `VK_PROCESSKEY = 0xE5` for `vk`), non-zero hardware `scan_code` is always
/// matched first whenever the binding defines a `scan_code`. Falls back to `vk`
/// matching only when `scan_code == 0` or the binding specifies no `scan_code`.
fn binding_matches(
    binding: &HotkeyBinding,
    vk: u16,
    scan_code: u16,
    ctrl_down: bool,
    alt_down: bool,
    shift_down: bool,
) -> bool {
    if binding.ctrl != ctrl_down || binding.alt != alt_down || binding.shift != shift_down {
        return false;
    }

    if scan_code != 0 {
        if let Some(expected_sc) = binding.scan_code {
            return expected_sc == scan_code;
        }
    }

    if vk != 0 {
        if let Some(expected_vk) = binding.vk {
            return expected_vk == vk;
        }
    }

    false
}

/// Full modifier-aware hotkey matcher.
///
/// Always returns `None` when `!is_game_foreground` so background/alt-tabbed
/// keystrokes never leak into the game.
pub fn match_hotkey_with_mods(
    vk: u16,
    scan_code: u16,
    ctrl_down: bool,
    alt_down: bool,
    shift_down: bool,
    is_game_foreground: bool,
    cfg: &HotkeyConfig,
) -> Option<HotkeyAction> {
    if !is_game_foreground {
        return None;
    }

    if binding_matches(&cfg.toggle_panel, vk, scan_code, ctrl_down, alt_down, shift_down) {
        return Some(HotkeyAction::TogglePanel);
    }
    if binding_matches(&cfg.cycle_next, vk, scan_code, ctrl_down, alt_down, shift_down) {
        return Some(HotkeyAction::CycleNext);
    }
    if binding_matches(&cfg.reset_vanilla, vk, scan_code, ctrl_down, alt_down, shift_down) {
        return Some(HotkeyAction::ResetVanilla);
    }

    // Handle Escape -> ClosePanel only without Ctrl/Alt/Shift modifiers.
    // Note: hardware scan_code 0x1B is `]`, whereas VK_ESCAPE is 0x1B with scan_code 0x01.
    // Gate the VK fallback strictly on `scan_code == 0` so bare `]` never triggers ClosePanel.
    let is_escape = scan_code == SCANCODE_ESCAPE || (scan_code == 0 && vk == VK_ESCAPE_CODE);
    if is_escape && !ctrl_down && !alt_down && !shift_down {
        return Some(HotkeyAction::ClosePanel);
    }

    None
}

/// Matches a raw key event (`vk`, `scan_code`, `ctrl_down`) against `cfg` when the game
/// window is in the foreground.
pub fn match_hotkey(
    vk: u16,
    scan_code: u16,
    ctrl_down: bool,
    is_game_foreground: bool,
    cfg: &HotkeyConfig,
) -> Option<HotkeyAction> {
    match_hotkey_with_mods(vk, scan_code, ctrl_down, false, false, is_game_foreground, cfg)
}

/// Pure rising-edge debouncer so holding a hotkey only triggers once per physical press.
///
/// Updates tracked pressed state even while backgrounded so returning focus while holding
/// a key combination does not produce a spurious trigger.
#[derive(Debug, Default, Clone, Copy)]
struct EdgeLatch {
    was_down: bool,
}

impl EdgeLatch {
    fn poll(&mut self, is_down: bool, is_foreground: bool) -> bool {
        let rising = is_down && !self.was_down;
        self.was_down = is_down;
        rising && is_foreground
    }
}

/// Returns `true` iff the current Windows foreground window belongs to this process.
pub fn is_current_process_foreground() -> bool {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return false;
        }
        let mut fg_pid: u32 = 0;
        let _ = GetWindowThreadProcessId(hwnd, Some(&mut fg_pid));
        fg_pid != 0 && fg_pid == GetCurrentProcessId()
    }
}

#[inline]
pub fn is_vk_down(vk: u16) -> bool {
    if vk == 0 {
        return false;
    }
    // High bit (0x8000) indicates the physical key is currently pressed.
    // Never rely on bit 0x0001 (toggle/since-last-call) because other processes can clear it.
    unsafe { (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0 }
}

/// Returns `(ctrl_down, alt_down, shift_down)` from physical key state.
#[inline]
pub fn current_modifiers() -> (bool, bool, bool) {
    let ctrl_down =
        is_vk_down(VK_CONTROL.0) || is_vk_down(VK_LCONTROL.0) || is_vk_down(VK_RCONTROL.0);
    let alt_down = is_vk_down(VK_MENU.0) || is_vk_down(VK_LMENU.0) || is_vk_down(VK_RMENU.0);
    let shift_down = is_vk_down(VK_SHIFT.0) || is_vk_down(VK_LSHIFT.0) || is_vk_down(VK_RSHIFT.0);
    (ctrl_down, alt_down, shift_down)
}

/// Resolves the physical virtual-key code for polling a binding via `GetAsyncKeyState`.
///
/// Translates hardware `scan_code` via `MapVirtualKeyW(..., MAPVK_VSC_TO_VK_EX)` first so
/// physical key polling works regardless of active Chinese/CJK IME composition state.
fn resolve_poll_vk(binding: &HotkeyBinding) -> u16 {
    if let Some(sc) = binding.scan_code {
        if sc != 0 {
            let mapped = unsafe { MapVirtualKeyW(sc as u32, MAPVK_VSC_TO_VK_EX) };
            if mapped != 0 && mapped <= u16::MAX as u32 {
                return mapped as u16;
            }
        }
    }
    binding.vk.unwrap_or(0)
}

fn dispatch_action(action: HotkeyAction, state: &WardrobeState, ui_toggle: &AtomicBool) {
    match action {
        HotkeyAction::TogglePanel => {
            let prev = ui_toggle.fetch_xor(true, Ordering::SeqCst);
            let now_open = !prev;
            log::info!("Hotkey TogglePanel pressed (panel_open={})", now_open);
        }
        HotkeyAction::CycleNext => match state.current_hero_id() {
            Some(hero_id) => match state.cycle_next(hero_id) {
                Some(part_id) => {
                    let skin_name = state
                        .skins()
                        .into_iter()
                        .find(|s| s.part_id == part_id)
                        .map(|s| s.name)
                        .unwrap_or_else(|| format!("#{part_id:04}"));
                    log::info!(
                        "Hotkey CycleNext: hero_id={} -> skin '{}' (#{:04}, revision={})",
                        hero_id,
                        skin_name,
                        part_id,
                        state.revision()
                    );
                }
                None => {
                    let skin_count = state.skins().len();
                    log::info!(
                        "Hotkey CycleNext: hero_id={} -> Vanilla (discovered_skins={}, revision={})",
                        hero_id,
                        skin_count,
                        state.revision()
                    );
                }
            },
            None => {
                log::info!(
                    "Hotkey CycleNext ignored: local player character is not loaded yet (current_hero_id=None)"
                );
            }
        },
        HotkeyAction::ResetVanilla => match state.current_hero_id() {
            Some(hero_id) => {
                let rev = state.reset_vanilla(hero_id);
                log::info!(
                    "Hotkey ResetVanilla: hero_id={} -> Vanilla (revision={})",
                    hero_id,
                    rev
                );
            }
            None => {
                log::info!(
                    "Hotkey ResetVanilla ignored: local player character is not loaded yet (current_hero_id=None)"
                );
            }
        },
        HotkeyAction::ClosePanel => {
            if ui_toggle.swap(false, Ordering::SeqCst) {
                log::info!("Hotkey ClosePanel: panel_open set to false");
            }
        }
    }
}

/// Spawns a lightweight foreground-only hardware scan-code hotkey polling loop.
///
/// Polls physical key states via `MapVirtualKeyW(MAPVK_VSC_TO_VK_EX)` + `GetAsyncKeyState`
/// every 15ms with rising-edge debouncing. Never installs a global Windows input hook and
/// stays 100% immune to Chinese IME `VK_PROCESSKEY` translation.
pub fn spawn_hotkey_loop(
    cfg: HotkeyConfig,
    state: Arc<WardrobeState>,
    ui_toggle: Arc<AtomicBool>,
) -> JoinHandle<()> {
    spawn_hotkey_loop_with_overlay_flag(cfg, state, ui_toggle, Arc::new(AtomicBool::new(false)))
}

/// Spawns the foreground-only hotkey polling loop with an `overlay_owns_escape` handoff flag.
///
/// When `overlay_owns_escape` is `true` (after `hudhook` DX12 overlay attaches cleanly),
/// `VK_ESCAPE` is skipped by the 15ms poller so it never races ahead of synchronous `WndProc`
/// interception and leaks `Esc` into Nightreign's native pause menu.
pub fn spawn_hotkey_loop_with_overlay_flag(
    cfg: HotkeyConfig,
    state: Arc<WardrobeState>,
    ui_toggle: Arc<AtomicBool>,
    overlay_owns_escape: Arc<AtomicBool>,
) -> JoinHandle<()> {
    let runner = move || {
        log::info!(
            "Hotkey polling thread started (toggle={:?}, cycle_next={:?}, reset_vanilla={:?})",
            cfg.toggle_panel,
            cfg.cycle_next,
            cfg.reset_vanilla
        );

        let mut toggle_latch = EdgeLatch::default();
        let mut cycle_latch = EdgeLatch::default();
        let mut reset_latch = EdgeLatch::default();
        let mut esc_latch = EdgeLatch::default();

        loop {
            let fg = is_current_process_foreground();
            let (ctrl_down, alt_down, shift_down) = current_modifiers();

            let check_binding =
                |binding: &HotkeyBinding, latch: &mut EdgeLatch| -> Option<HotkeyAction> {
                    let poll_vk = resolve_poll_vk(binding);
                    let mods_match = binding.ctrl == ctrl_down
                        && binding.alt == alt_down
                        && binding.shift == shift_down;
                    let combo_down = mods_match && is_vk_down(poll_vk);
                    if latch.poll(combo_down, fg) {
                        match_hotkey_with_mods(
                            poll_vk,
                            binding.scan_code.unwrap_or(0),
                            ctrl_down,
                            alt_down,
                            shift_down,
                            fg,
                            &cfg,
                        )
                    } else {
                        None
                    }
                };

            if let Some(action) = check_binding(&cfg.toggle_panel, &mut toggle_latch) {
                dispatch_action(action, &state, &ui_toggle);
            }
            if let Some(action) = check_binding(&cfg.cycle_next, &mut cycle_latch) {
                dispatch_action(action, &state, &ui_toggle);
            }
            if let Some(action) = check_binding(&cfg.reset_vanilla, &mut reset_latch) {
                dispatch_action(action, &state, &ui_toggle);
            }

            let esc_down = !ctrl_down && !alt_down && !shift_down && is_vk_down(VK_ESCAPE.0);
            let esc_rising = esc_latch.poll(esc_down, fg);
            if esc_rising && !overlay_owns_escape.load(Ordering::Acquire) {
                if let Some(action) = match_hotkey_with_mods(
                    VK_ESCAPE.0,
                    SCANCODE_ESCAPE,
                    ctrl_down,
                    alt_down,
                    shift_down,
                    fg,
                    &cfg,
                ) {
                    dispatch_action(action, &state, &ui_toggle);
                }
            }

            thread::sleep(POLL_INTERVAL);
        }
    };

    thread::Builder::new()
        .name("hortus-hotkey".to_string())
        .spawn(runner)
        .unwrap_or_else(|err| {
            log::warn!(
                "Failed to spawn named hotkey thread ({err}); falling back to default spawn"
            );
            thread::spawn(|| {})
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::layout::AppearanceLayout;

    fn default_hotkeys() -> HotkeyConfig {
        HotkeyConfig::default()
    }

    #[test]
    fn test_ctrl_apostrophe_matches_by_scancode_0x28_even_with_ime_vk_processkey() {
        let cfg = default_hotkeys();

        // Chinese IME translates apostrophe VK to VK_PROCESSKEY (0xE5),
        // while the physical hardware scan code stays 0x28.
        assert_eq!(
            match_hotkey(VK_PROCESSKEY, SCANCODE_APOSTROPHE, true, true, &cfg),
            Some(HotkeyAction::TogglePanel)
        );

        // Standard US English VK_OEM_7 (0xDE) + scan code 0x28.
        assert_eq!(
            match_hotkey(0xDE, SCANCODE_APOSTROPHE, true, true, &cfg),
            Some(HotkeyAction::TogglePanel)
        );

        // Fallback to VK match when scan_code is unavailable (0).
        assert_eq!(
            match_hotkey(0xDE, 0, true, true, &cfg),
            Some(HotkeyAction::TogglePanel)
        );

        // Without Ctrl, apostrophe must not toggle the panel.
        assert_eq!(
            match_hotkey(VK_PROCESSKEY, SCANCODE_APOSTROPHE, false, true, &cfg),
            None
        );
        assert_eq!(
            match_hotkey(0xDE, SCANCODE_APOSTROPHE, false, true, &cfg),
            None
        );
    }

    #[test]
    fn test_hotkeys_ignored_when_game_not_foreground() {
        let cfg = default_hotkeys();

        assert_eq!(
            match_hotkey(0xDE, SCANCODE_APOSTROPHE, true, false, &cfg),
            None
        );
        assert_eq!(
            match_hotkey(VK_PROCESSKEY, SCANCODE_APOSTROPHE, true, false, &cfg),
            None
        );
        assert_eq!(
            match_hotkey(0xBF, SCANCODE_SLASH, true, false, &cfg),
            None
        );
        assert_eq!(
            match_hotkey(0xDC, SCANCODE_BACKSLASH, true, false, &cfg),
            None
        );
        assert_eq!(
            match_hotkey(VK_ESCAPE_CODE, SCANCODE_ESCAPE, false, false, &cfg),
            None
        );
    }

    #[test]
    fn test_cycle_next_and_reset_vanilla_bindings() {
        let cfg = default_hotkeys();

        // Ctrl+/ -> CycleNext (normal VK_OEM_2 0xBF, IME VK_PROCESSKEY, and VK fallback).
        assert_eq!(
            match_hotkey(0xBF, SCANCODE_SLASH, true, true, &cfg),
            Some(HotkeyAction::CycleNext)
        );
        assert_eq!(
            match_hotkey(VK_PROCESSKEY, SCANCODE_SLASH, true, true, &cfg),
            Some(HotkeyAction::CycleNext)
        );
        assert_eq!(
            match_hotkey(0xBF, 0, true, true, &cfg),
            Some(HotkeyAction::CycleNext)
        );

        // Ctrl+\ -> ResetVanilla (normal VK, IME VK_PROCESSKEY, and VK fallback).
        assert_eq!(
            match_hotkey(0xDC, SCANCODE_BACKSLASH, true, true, &cfg),
            Some(HotkeyAction::ResetVanilla)
        );
        assert_eq!(
            match_hotkey(VK_PROCESSKEY, SCANCODE_BACKSLASH, true, true, &cfg),
            Some(HotkeyAction::ResetVanilla)
        );
        assert_eq!(
            match_hotkey(0xDC, 0, true, true, &cfg),
            Some(HotkeyAction::ResetVanilla)
        );

        // Bare Escape -> ClosePanel, while Ctrl+Escape is ignored.
        assert_eq!(
            match_hotkey(VK_ESCAPE_CODE, SCANCODE_ESCAPE, false, true, &cfg),
            Some(HotkeyAction::ClosePanel)
        );
        assert_eq!(
            match_hotkey(VK_PROCESSKEY, SCANCODE_ESCAPE, false, true, &cfg),
            Some(HotkeyAction::ClosePanel)
        );
        assert_eq!(
            match_hotkey(VK_ESCAPE_CODE, 0, false, true, &cfg),
            Some(HotkeyAction::ClosePanel)
        );
        assert_eq!(
            match_hotkey(VK_ESCAPE_CODE, SCANCODE_ESCAPE, true, true, &cfg),
            None
        );

        // Bare `]` (scan_code == 0x1B, same numeric value as VK_ESCAPE) must NEVER match ClosePanel!
        assert_eq!(
            match_hotkey(0xDD, SCANCODE_RBRACKET, false, true, &cfg),
            None
        );
    }

    #[test]
    fn test_edge_latch_debounces_held_keys_and_alt_tab() {
        let mut latch = EdgeLatch::default();

        // First press while foreground fires once.
        assert!(latch.poll(true, true));
        // Holding key does not re-fire.
        assert!(!latch.poll(true, true));
        assert!(!latch.poll(true, true));
        // Release resets latch.
        assert!(!latch.poll(false, true));
        // Second press fires once.
        assert!(latch.poll(true, true));
        assert!(!latch.poll(false, true));

        // Pressing while backgrounded must not fire, and regaining foreground while still held
        // must not spuriously fire either.
        assert!(!latch.poll(true, false));
        assert!(!latch.poll(true, true));
    }

    #[test]
    fn test_selective_input_blocks_click_inside_panel_but_passes_wasd_and_left_viewport() {
        let layout = AppearanceLayout::compute(2560.0, 1440.0, 2, 0);
        let hits = &layout.panel_hit_rects;

        let inside_panel = layout.drawer_rect.center();
        let right_viewport = (2560.0 * 0.78, 1440.0 * 0.50);
        let center_character = (2560.0 * 0.50, 1440.0 * 0.65);
        let native_top_bar = (layout.stage.x(600.0), layout.stage.y(350.0));

        // 1. Panel closed -> NEVER blocks anything, even inside panel coordinates.
        assert!(!should_block_game_message(WM_LBUTTONDOWN, inside_panel, false, hits));
        assert!(!should_block_game_message(WM_RBUTTONDOWN, inside_panel, false, hits));
        assert!(!should_block_game_message(WM_MOUSEWHEEL, inside_panel, false, hits));
        assert!(!should_block_game_message(WM_KEYDOWN, inside_panel, false, hits));

        // 2. Panel open + cursor inside left drawer -> blocks mouse clicks & wheel.
        for &msg in &[
            WM_LBUTTONDOWN,
            WM_LBUTTONUP,
            WM_LBUTTONDBLCLK,
            WM_RBUTTONDOWN,
            WM_RBUTTONUP,
            WM_MBUTTONDOWN,
            WM_MBUTTONUP,
            WM_MOUSEWHEEL,
            WM_MOUSEHWHEEL,
        ] {
            assert!(
                should_block_game_message(msg, inside_panel, true, hits),
                "expected msg 0x{msg:X} inside panel to be blocked"
            );
        }

        // 3. Panel open + cursor in center 3D character, right viewport, OR native Scaleform top bar -> passes ALL clicks & wheel through!
        for &pt in &[right_viewport, center_character, native_top_bar] {
            for &msg in &[
                WM_LBUTTONDOWN,
                WM_LBUTTONUP,
                WM_RBUTTONDOWN,
                WM_MBUTTONDOWN,
                WM_MOUSEWHEEL,
                WM_MOUSEMOVE,
            ] {
                assert!(
                    !should_block_game_message(msg, pt, true, hits),
                    "expected msg 0x{msg:X} at {pt:?} to pass through"
                );
            }
        }

        // 4. Keyboard messages (WASD, Space, Steam Shift+Tab) ALWAYS pass through `should_block_game_message`!
        assert!(!should_block_game_message(WM_KEYDOWN, inside_panel, true, hits));
        assert!(!should_block_game_message(WM_KEYUP, inside_panel, true, hits));
        assert!(!should_block_game_message(WM_SYSKEYDOWN, inside_panel, true, hits));
        assert!(!should_block_game_message(WM_CHAR, inside_panel, true, hits));

        // Panel keyboard navigation leaves WASD, Space, and Steam Shift+Tab untouched.
        for &vk in &[b'W' as u16, b'A' as u16, b'S' as u16, b'D' as u16, 0x20 /* Space */, 0x09 /* Tab */] {
            assert_eq!(match_panel_nav_key(vk, true, false, false, false), None);
            assert!(!should_block_panel_nav_key(WM_KEYDOWN, vk, true, false, false, false));
        }
        assert!(!should_block_panel_nav_key(WM_KEYDOWN, 0x09, true, false, false, true));
        assert!(!should_block_panel_nav_key(WM_KEYDOWN, VK_ESCAPE_CODE, true, false, false, true));

        // Arrow / Enter / R / Esc work cleanly while panel is open.
        assert_eq!(
            match_panel_nav_key(VK_LEFT_CODE, true, false, false, false),
            Some(PanelNavAction::MoveLeft)
        );
        assert_eq!(
            match_panel_nav_key(VK_RIGHT_CODE, true, false, false, false),
            Some(PanelNavAction::MoveRight)
        );
        assert_eq!(
            match_panel_nav_key(VK_UP_CODE, true, false, false, false),
            Some(PanelNavAction::MoveUp)
        );
        assert_eq!(
            match_panel_nav_key(VK_DOWN_CODE, true, false, false, false),
            Some(PanelNavAction::MoveDown)
        );
        assert_eq!(
            match_panel_nav_key(VK_RETURN_CODE, true, false, false, false),
            Some(PanelNavAction::Confirm)
        );
        assert_eq!(
            match_panel_nav_key(VK_F_CODE, true, false, false, false),
            Some(PanelNavAction::Confirm)
        );
        assert!(should_block_panel_nav_key(WM_KEYDOWN, VK_F_CODE, true, false, false, false));
        assert!(!should_block_panel_nav_key(WM_KEYDOWN, VK_F_CODE, false, false, false, false));
        assert_eq!(
            match_panel_nav_key(VK_F_CODE, false, false, false, false),
            None
        );
        assert_eq!(
            match_panel_nav_key(VK_R_CODE, true, false, false, false),
            Some(PanelNavAction::ResetVanilla)
        );
        assert_eq!(
            match_panel_nav_key(VK_ESCAPE_CODE, true, false, false, false),
            Some(PanelNavAction::ClosePanel)
        );
        assert_eq!(
            match_panel_nav_key(VK_Q_CODE, true, false, false, false),
            Some(PanelNavAction::ClosePanel)
        );
        assert_eq!(
            match_panel_nav_key(VK_RETURN_CODE, false, false, false, false),
            None
        );
        // Standalone Ctrl+' mode swallows WM_INPUT camera deltas; native Esc reuse & closed state never do.
        assert!(should_block_raw_camera_input(WM_INPUT, true, false));
        assert!(!should_block_raw_camera_input(WM_INPUT, true, true));
        assert!(!should_block_raw_camera_input(WM_INPUT, false, false));
        assert!(!should_block_raw_camera_input(WM_KEYDOWN, true, false));
    }
}

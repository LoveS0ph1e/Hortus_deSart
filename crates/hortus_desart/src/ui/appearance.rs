//! Nightreign `Appearance` DX12 overlay (`hudhook::ImguiRenderLoop`).
//!
//! 1. **`CS::MainDialog` Integration**:
//!    - Nightreign's Scaleform `CS::MainDialog` (`02_000_IngameTop`) appends the localized
//!      `"外观"` / `"Appearance"` tail tab (`tab_id = 0x4844`) with our Scaleform `RawImage`
//!      Mimic's Veil icon (`MENU_MenuIcon_49999/49998`, falling back to `40335/40329`), native
//!      `F1`/`F2`/`LB`/`RB` switching, scroll chevrons, child-dialog hiding, cursor management,
//!      and `Esc`/`Q`/`B` closing.
//!    - When `NativeMenuState::AppearanceTabActive`: renders the left equipment drawer and detail
//!      card below `y = 444` (4K stage) while leaving top-bar clicks routed to `CS::MainDialog`.
//!    - When `NativeMenuState::NativeTab`: clears standalone `ui_toggle` so native tabs remain clean.
//!    - When `NativeMenuState::Closed` and `Ctrl+'` is active: unlocks the Win32 cursor via
//!      `render::set_cursor_unlocked(true)`, enables `io.mouse_draw_cursor`, blocks raw `WM_INPUT`
//!      camera deltas, and closes on `Ctrl+'`, `Q`, or `Esc`.
//! 2. **Left Equipment Drawer & Detail Card (Centered 16:9 4K Stage)**:
//!    - Left `MENU_In_bg_07` drawer (`124, 372, 1052, 1660`; hit rect `y >= 444`).
//!    - 4-column x 2-row icon grid (8 visible slots, scrollable when `> 8` skins). Every grid cell
//!      is focusable via hover and arrow keys: Slot 0 (`DefaultRed`, `MENU_In_Mark_05`), Slots
//!      `1..=K` (`CustomGold`, `preview.png`), and trailing `EmptyWeaponGlass` slots (`MENU_In_bg_09`
//!      with subtle silhouette; clicking or confirming an empty slot is a silent no-op).
//!    - Detail card anchored at `Status_Left = (1200, 444)`:
//!      - Recessed dark backing (`MENU_In_bg_12`, `1236..2420, 552..826`) and optional rarity splash
//!        (`MENU_In_bg_13`, `1240..2420, 552..826`), bounded by `MENU_In_Line_02` (`1236..2420`)
//!        and `MENU_In_Line_00` (`1260..2400`).
//!      - Left rarity frame (`MENU_In_RaritySlot_03` Gold, `10` Red, or `00` White for empty slots)
//!        with portrait clipped to `(3..242, 79..353)`. Empty slots keep `RARITY_WHITE`'s dark
//!        interior empty and display `Strings::empty_slot` (`"空"` / `"Empty"`).
//!      - Right-shoulder W5 `0.68` alpha `~150ms` cross-fading `backdrop.png` (`1970..2410, 444..826`)
//!        automatically trimmed to its opaque content bounds, bottom-anchored and clipped at `y = 826`.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use hudhook::imgui::{Context, DrawListMut, MouseButton, TextureId, Ui};
use hudhook::{ImguiRenderLoop, RenderContext};

use crate::assets::font_gfx::LazyGlyphAtlas;
use crate::assets::sblyt::{sprites, AtlasLayout, SubTexture};
use crate::assets::{DecodedRgbaImage, VanillaUiBundle};
use crate::discovery::SkinEntry;
use crate::hooks::menu::{MenuBridge, NativeMenuState};
use crate::i18n::{ResolvedLang, Strings};
use crate::input::{
    current_modifiers, decode_lparam_cursor, match_panel_nav_key, should_block_game_message,
    should_block_panel_nav_key, should_block_raw_camera_input, PanelNavAction, VK_ESCAPE_CODE,
    VK_F1_CODE, VK_F2_CODE, VK_Q_CODE, WM_CHAR, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN,
    WM_MBUTTONDOWN, WM_MOUSEMOVE, WM_MOUSEHWHEEL, WM_MOUSEWHEEL, WM_RBUTTONDOWN,
};
use crate::render::dx12_tex::Dx12TexturePool;
use crate::state::WardrobeState;
use crate::ui::layout::{
    aspect_fill_uv, aspect_fit_rect, AppearanceLayout, DetailStripLayout, Rect, SlotLayout,
    GRID_COLS, MIN_VISIBLE_ROWS,
};

/// W5 transparency tier (`0.68`) for optional `backdrop.png` on the right shoulder of the detail card.
pub const BACKDROP_TARGET_ALPHA: f32 = 0.68;
/// Cross-fade duration (`150ms`) when switching focus between skins, `Default`, or empty slots.
pub const BACKDROP_FADE_DURATION_SECS: f32 = 0.150;

// Nightreign SDR/HDR-safe sRGB palette.
const COL_TEXT_PRIMARY: [f32; 4] = [0.92, 0.94, 0.98, 1.0];
const COL_TEXT_SHADOW: [f32; 4] = [0.02, 0.04, 0.08, 0.80];
const COL_SILVER_EQU_MARK: [f32; 4] = [0.90, 0.95, 1.00, 1.0];
const COL_SILVER_LINE: [f32; 4] = [0.64, 0.78, 0.94, 0.78];
const COL_DETAIL_BOTTOM_LINE: [f32; 4] = [0.84, 0.92, 1.00, 0.68];
// Retail `01_121_ItemSummary_Weapon.gfx` ColorTransform multipliers for `MENU_In_bg_13`.
const COL_BG13_GOLD_GLOW: [f32; 4] = [0.539, 0.309, 0.020, 1.0];
const COL_BG13_RED_GLOW: [f32; 4] = [0.441, 0.051, 0.020, 1.0];
// Crimson-garnet tint for the Default slot.
const COL_RED_MOTIF_BG: [f32; 4] = [0.64, 0.22, 0.24, 0.82];
const COL_RED_MOTIF_BORDER: [f32; 4] = [0.82, 0.34, 0.34, 0.92];
// Antique gold tint for custom skin slots.
const COL_GOLD_MOTIF_BG: [f32; 4] = [0.78, 0.64, 0.34, 0.85];
const COL_GOLD_MOTIF_BORDER: [f32; 4] = [0.92, 0.78, 0.46, 0.96];
// Translucent empty equipment-slot glass matching Nightreign's left Equipment slots.
const COL_EMPTY_GLASS_TINT: [f32; 4] = [0.86, 0.91, 0.98, 0.72];
const COL_EMPTY_HAIRLINE: [f32; 4] = [0.52, 0.64, 0.80, 0.18];
const COL_EMPTY_FALLBACK_BG: [f32; 4] = [0.03, 0.05, 0.10, 0.36];
const COL_EMPTY_SILHOUETTE_VEIL: [f32; 4] = [0.62, 0.72, 0.88, 0.18];
const COL_EMPTY_SILHOUETTE_MARK: [f32; 4] = [0.62, 0.72, 0.88, 0.16];
// Fallback colors matching `MENU_In_RaritySlot_00.png` when retail BC7 atlases are unavailable.
const COL_EMPTY_TASSEL_FILL: [f32; 4] = [25.0 / 255.0, 25.0 / 255.0, 25.0 / 255.0, 1.0];
const COL_EMPTY_TASSEL_BORDER: [f32; 4] = [0.62, 0.66, 0.72, 0.45];

/// Visual style assigned to each slot cell in the 4-column equipment grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotVisual {
    /// Slot 0 (`Default` / vanilla): crimson-garnet `MENU_In_Motif_02/03` with `MENU_In_Mark_05`.
    DefaultRed,
    /// Slots `1..=K` (discovered custom skins): antique gold `MENU_In_Motif_02/03` with `preview.png`.
    CustomGold,
    /// Trailing padding slots (`> K`): translucent `MENU_In_bg_09` glass with subtle silhouette;
    /// focusable for inspection while ignoring equip actions.
    EmptyWeaponGlass,
}

/// Classifies a logical slot index (`0`, `1..=skin_count`, `>skin_count`) into its `SlotVisual`.
#[inline]
pub fn classify_slot_visual(slot_index: usize, skin_count: usize) -> SlotVisual {
    if slot_index == 0 {
        SlotVisual::DefaultRed
    } else if slot_index <= skin_count {
        SlotVisual::CustomGold
    } else {
        SlotVisual::EmptyWeaponGlass
    }
}

/// Cross-fade controller (`150ms`) for optional skin `backdrop.png` (W5 `0.68` target alpha).
#[derive(Debug, Clone, PartialEq)]
pub struct BackdropFadeState {
    /// Currently targeted custom skin `part_id` (`None` for `Default`, empty slot, or no backdrop).
    pub current_part_id: Option<u16>,
    /// Previous custom skin `part_id` fading out during a cross-fade.
    pub outgoing_part_id: Option<u16>,
    /// Current opacity of `current_part_id` in `[0.0, BACKDROP_TARGET_ALPHA]`.
    pub current_alpha: f32,
    /// Current opacity of `outgoing_part_id` fading toward `0.0`.
    pub outgoing_alpha: f32,
}

impl Default for BackdropFadeState {
    fn default() -> Self {
        Self::new()
    }
}

impl BackdropFadeState {
    pub const fn new() -> Self {
        Self {
            current_part_id: None,
            outgoing_part_id: None,
            current_alpha: 0.0,
            outgoing_alpha: 0.0,
        }
    }

    /// Switches target skin (`None` for `Default` / empty / no backdrop) and preserves any visible
    /// current backdrop as the outgoing fade-out layer.
    pub fn set_target(&mut self, target_part_id: Option<u16>) {
        if target_part_id == self.current_part_id {
            return;
        }
        if self.current_part_id.is_some() && self.current_alpha > 0.001 {
            self.outgoing_part_id = self.current_part_id;
            self.outgoing_alpha = self.current_alpha;
        }
        self.current_part_id = target_part_id;
        self.current_alpha = 0.0;
    }

    /// Advances the cross-fade by `dt_secs` seconds toward `target_part_id`.
    pub fn update(&mut self, target_part_id: Option<u16>, dt_secs: f32) {
        self.set_target(target_part_id);
        let dt = if dt_secs.is_finite() {
            dt_secs.clamp(0.0, 0.25)
        } else {
            0.0
        };
        let step = (dt / BACKDROP_FADE_DURATION_SECS) * BACKDROP_TARGET_ALPHA;

        if self.current_part_id.is_some() {
            self.current_alpha = (self.current_alpha + step).min(BACKDROP_TARGET_ALPHA);
        } else {
            self.current_alpha = (self.current_alpha - step).max(0.0);
        }

        if self.outgoing_part_id.is_some() {
            self.outgoing_alpha = (self.outgoing_alpha - step).max(0.0);
            if self.outgoing_alpha <= 1e-4 {
                self.outgoing_part_id = None;
                self.outgoing_alpha = 0.0;
            }
        }
    }

    /// Returns the strongest active opacity across current and outgoing layers.
    pub fn max_active_alpha(&self) -> f32 {
        self.current_alpha.max(self.outgoing_alpha)
    }
}

/// CPU-decoded optional PNG images for a single custom skin (preloaded on the background thread).
#[derive(Debug, Default)]
pub struct PreloadedSkinImages {
    pub part_id: u16,
    pub icon: Option<DecodedRgbaImage>,
    /// Populated only when `portrait_path` points to a distinct file from `icon_path`.
    pub portrait: Option<DecodedRgbaImage>,
    pub backdrop: Option<DecodedRgbaImage>,
    pub origin_logo: Option<DecodedRgbaImage>,
}

/// Retail and custom assets preloaded on the background thread before DX12 hook attachment.
pub struct PreloadedUiAssets {
    pub vanilla_bundle: Option<VanillaUiBundle>,
    pub glyph_atlas: LazyGlyphAtlas,
    pub appearance_icon: Option<DecodedRgbaImage>,
    pub default_icon: Option<DecodedRgbaImage>,
    pub skin_images: Vec<PreloadedSkinImages>,
}

/// Resolves an optional plugin-level PNG (`appearance_icon.png` or `default_icon.png`).
///
/// Search order:
/// 1. `<dll_dir>/<filename>` (direct override beside `hortus_desart.dll`)
/// 2. `<dll_dir>/hortus_desart/<filename>` (ME3 Manager native companion directory)
/// 3. Discovered skin package directories and their sibling `Hortus_deSart/` folders.
pub fn resolve_plugin_icon_path(
    dll_dir: &std::path::Path,
    skins: &[SkinEntry],
    filename: &str,
) -> Option<std::path::PathBuf> {
    let direct = dll_dir.join(filename);
    if direct.is_file() {
        return Some(direct);
    }

    let companion = dll_dir.join(crate::COMPANION_SUBDIR).join(filename);
    if companion.is_file() {
        return Some(companion);
    }

    for skin in skins {
        let in_pkg = skin.package_dir.join(filename);
        if in_pkg.is_file() {
            return Some(in_pkg);
        }
        if let Some(parent) = skin.package_dir.parent() {
            let sibling_companion = parent
                .join("Hortus_deSart")
                .join(crate::COMPANION_SUBDIR)
                .join(filename);
            if sibling_companion.is_file() {
                return Some(sibling_companion);
            }
            let sibling_direct = parent.join("Hortus_deSart").join(filename);
            if sibling_direct.is_file() {
                return Some(sibling_direct);
            }
        }
    }

    None
}

impl PreloadedUiAssets {
    /// Decodes optional plugin icons (`appearance_icon.png`, `default_icon.png`)
    /// and per-skin RGBA PNGs on the caller thread.
    pub fn decode_skin_and_tab_pngs(
        dll_dir: &std::path::Path,
        skins: &[SkinEntry],
    ) -> (
        Option<DecodedRgbaImage>,
        Option<DecodedRgbaImage>,
        Vec<PreloadedSkinImages>,
    ) {
        let appearance_icon = resolve_plugin_icon_path(dll_dir, skins, "appearance_icon.png")
            .and_then(|p| {
                log::info!("Loading appearance_icon.png from {}", p.display());
                crate::assets::load_png_rgba(&p)
            });
        let default_icon = resolve_plugin_icon_path(dll_dir, skins, "default_icon.png")
            .and_then(|p| {
                log::info!("Loading default_icon.png from {}", p.display());
                crate::assets::load_png_rgba(&p)
            });
        let mut skin_images = Vec::with_capacity(skins.len());

        for skin in skins {
            let icon = skin
                .icon_path
                .as_deref()
                .and_then(crate::assets::load_png_rgba);

            let portrait = match (&skin.portrait_path, &skin.icon_path) {
                (Some(p), Some(i)) if p == i => None,
                (Some(p), _) => crate::assets::load_png_rgba(p),
                (None, _) => None,
            };

            let backdrop = skin
                .backdrop_path
                .as_deref()
                .and_then(crate::assets::load_png_rgba);

            let origin_logo = skin
                .origin_logo_path
                .as_deref()
                .and_then(crate::assets::load_png_rgba);

            skin_images.push(PreloadedSkinImages {
                part_id: skin.part_id,
                icon,
                portrait,
                backdrop,
                origin_logo,
            });
        }

        (appearance_icon, default_icon, skin_images)
    }
}

/// Alpha threshold used when auto-trimming transparent margins around `backdrop.png`.
pub const BACKDROP_ALPHA_TRIM_THRESHOLD: u8 = 8;

/// Normalized UV bounds and pixel dimensions of the non-transparent content region in an RGBA image.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AlphaTrimBounds {
    pub u0: f32,
    pub v0: f32,
    pub u1: f32,
    pub v1: f32,
    pub trim_w: f32,
    pub trim_h: f32,
}

/// Computes the tight non-transparent bounding box (`alpha >= alpha_threshold`) of an RGBA8 image.
///
/// Falls back to full-image bounds `(0, 0, 1, 1)` and `(w, h)` when the buffer is empty,
/// malformed, or fully transparent.
pub fn compute_alpha_trim_bounds(
    rgba: &[u8],
    w: u32,
    h: u32,
    alpha_threshold: u8,
) -> AlphaTrimBounds {
    let fallback = AlphaTrimBounds {
        u0: 0.0,
        v0: 0.0,
        u1: 1.0,
        v1: 1.0,
        trim_w: w as f32,
        trim_h: h as f32,
    };
    let expected_len = match (w as usize).checked_mul(h as usize).and_then(|n| n.checked_mul(4)) {
        Some(len) if len > 0 && rgba.len() >= len => len,
        _ => return fallback,
    };

    let mut min_x = w;
    let mut min_y = h;
    let mut max_x = 0u32;
    let mut max_y = 0u32;
    let mut found = false;

    for y in 0..h {
        let row_base = (y as usize) * (w as usize) * 4;
        for x in 0..w {
            let alpha_idx = row_base + (x as usize) * 4 + 3;
            if alpha_idx < expected_len && rgba[alpha_idx] >= alpha_threshold {
                found = true;
                if x < min_x {
                    min_x = x;
                }
                if y < min_y {
                    min_y = y;
                }
                if x > max_x {
                    max_x = x;
                }
                if y > max_y {
                    max_y = y;
                }
            }
        }
    }

    if !found {
        return fallback;
    }

    let fw = w as f32;
    let fh = h as f32;
    let x1_excl = (max_x + 1).min(w);
    let y1_excl = (max_y + 1).min(h);
    AlphaTrimBounds {
        u0: min_x as f32 / fw,
        v0: min_y as f32 / fh,
        u1: x1_excl as f32 / fw,
        v1: y1_excl as f32 / fh,
        trim_w: (x1_excl - min_x) as f32,
        trim_h: (y1_excl - min_y) as f32,
    }
}

#[derive(Debug, Clone, Copy)]
struct UploadedTex {
    id: TextureId,
    width: f32,
    height: f32,
    trim_u0: f32,
    trim_v0: f32,
    trim_u1: f32,
    trim_v1: f32,
    trim_w: f32,
    trim_h: f32,
}

#[derive(Debug, Default, Clone, Copy)]
struct SkinGpuTextures {
    icon: Option<UploadedTex>,
    portrait: Option<UploadedTex>,
    backdrop: Option<UploadedTex>,
    origin_logo: Option<UploadedTex>,
}

impl SkinGpuTextures {
    /// Prefers optional `portrait` (`portrait.png`), falling back to `icon` (`preview.png`).
    fn preferred_portrait(&self) -> Option<UploadedTex> {
        self.portrait.or(self.icon)
    }
}

struct VanillaGpuSprites {
    atlas_0: TextureId,
    atlas_1: TextureId,
    layout: AtlasLayout,
}

impl VanillaGpuSprites {
    fn resolve(&self, name: &str) -> Option<(TextureId, SubTexture)> {
        let sub = *self.layout.get(name)?;
        let tex = match sub.atlas_idx {
            0 => self.atlas_0,
            1 => self.atlas_1,
            _ => return None,
        };
        Some((tex, sub))
    }
}

/// Win32 focus-loss message used to clear any pending close-key key-up swallow latch.
const WM_KILLFOCUS: u32 = 0x0008;

/// Synchronous `WndProc` close-key (`Esc` & `Q`) swallow state for standalone `Ctrl+'` mode.
///
/// Active only when `CS::MainDialog` is `Closed`. In `NativeAppearanceTab`, `CS::MainDialog`
/// owns `Esc`/`Q`/`B`/`F1`/`F2` directly.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct EscSwallowState {
    pub swallow_next_esc_up: bool,
    pub swallow_next_q_up: bool,
}

impl EscSwallowState {
    /// Evaluates a single `WndProc` message in standalone mode.
    ///
    /// Returns `(should_swallow_message, should_close_panel_now)`.
    pub fn process_message(
        &mut self,
        u_msg: u32,
        vk: u16,
        standalone_open: bool,
        ctrl: bool,
        alt: bool,
        shift: bool,
    ) -> (bool, bool) {
        if u_msg == WM_KILLFOCUS {
            self.reset();
            return (false, false);
        }

        if self.swallow_next_esc_up && vk == VK_ESCAPE_CODE {
            match u_msg {
                WM_KEYUP => {
                    self.swallow_next_esc_up = false;
                    return (true, false);
                }
                WM_CHAR | WM_KEYDOWN => {
                    return (true, false);
                }
                _ => {}
            }
        }

        if self.swallow_next_q_up
            && (vk == VK_Q_CODE || (u_msg == WM_CHAR && (vk == b'q' as u16 || vk == b'Q' as u16)))
        {
            match u_msg {
                WM_KEYUP => {
                    self.swallow_next_q_up = false;
                    return (true, false);
                }
                WM_CHAR | WM_KEYDOWN => {
                    return (true, false);
                }
                _ => {}
            }
        }

        if standalone_open && !ctrl && !alt && !shift && u_msg == WM_KEYDOWN {
            if vk == VK_ESCAPE_CODE {
                self.swallow_next_esc_up = true;
                return (true, true);
            }
            if vk == VK_Q_CODE {
                self.swallow_next_q_up = true;
                return (true, true);
            }
        }

        (false, false)
    }

    pub fn reset(&mut self) {
        self.swallow_next_esc_up = false;
        self.swallow_next_q_up = false;
    }
}

/// Native menu sound event emitted by slot navigation and equip actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MenuSeTrigger {
    Hover,
    Equip,
}

/// Active display mode derived from `NativeMenuState` and the standalone `Ctrl+'` toggle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveOverlayMode {
    /// Overlay hidden; cursor and game input pass through untouched.
    Hidden,
    /// `CS::MainDialog` is open on the appended `Appearance` tab (`0x4844`).
    /// `MainDialog` owns top-bar clicks, `F1`/`F2`/`Esc`/`Q`/`B`, and the unlocked cursor.
    NativeAppearanceTab,
    /// Standalone `Ctrl+'` mode while `CS::MainDialog` is closed.
    /// Unlocks the Win32 cursor, draws the ImGui cursor, and blocks raw `WM_INPUT` camera deltas.
    StandaloneFallback,
}

/// Unites `CS::MainDialog` state with the standalone `Ctrl+'` toggle.
///
/// Returns `(mode, should_clear_standalone_toggle)`.
#[inline]
pub fn resolve_overlay_mode(
    native_state: NativeMenuState,
    standalone_toggle: bool,
) -> (ActiveOverlayMode, bool) {
    match native_state {
        NativeMenuState::AppearanceTabActive { .. } => {
            (ActiveOverlayMode::NativeAppearanceTab, standalone_toggle)
        }
        NativeMenuState::NativeTab { .. } => (ActiveOverlayMode::Hidden, standalone_toggle),
        NativeMenuState::Closed => {
            if standalone_toggle {
                (ActiveOverlayMode::StandaloneFallback, false)
            } else {
                (ActiveOverlayMode::Hidden, false)
            }
        }
    }
}

/// `hudhook::ImguiRenderLoop` implementation for the Nightreign `Appearance` overlay.
pub struct AppearanceOverlay {
    state: Arc<WardrobeState>,
    ui_toggle: Arc<AtomicBool>,
    lang: ResolvedLang,
    strings: &'static Strings,
    menu_bridge: MenuBridge,

    // Preloaded CPU assets consumed once inside `initialize` and released after GPU upload.
    pending_vanilla: Option<VanillaUiBundle>,
    pending_appearance_icon: Option<DecodedRgbaImage>,
    pending_default_icon: Option<DecodedRgbaImage>,
    pending_skin_images: Vec<PreloadedSkinImages>,

    // Runtime font atlas and DX12 GPU resources.
    glyph_atlas: LazyGlyphAtlas,
    glyph_tex_id: Option<TextureId>,
    tex_pool: Option<Dx12TexturePool>,
    vanilla_gpu: Option<VanillaGpuSprites>,
    appearance_icon_gpu: Option<UploadedTex>,
    default_icon_gpu: Option<UploadedTex>,
    skin_gpu: HashMap<u16, SkinGpuTextures>,

    // Interactive panel state.
    focused_slot: usize,
    scroll_row: usize,
    was_visible: bool,
    backdrop_fade: BackdropFadeState,
    cached_hit_rects: Vec<Rect>,
    cached_mode: ActiveOverlayMode,
    last_cursor_client: (f32, f32),
    last_hovered_slot: Option<usize>,
    pending_nav_actions: VecDeque<PanelNavAction>,
    esc_swallow: EscSwallowState,
}

impl AppearanceOverlay {
    pub fn new(
        state: Arc<WardrobeState>,
        ui_toggle: Arc<AtomicBool>,
        lang: ResolvedLang,
        menu_bridge: MenuBridge,
        preloaded: PreloadedUiAssets,
    ) -> Self {
        Self {
            state,
            ui_toggle,
            lang,
            strings: Strings::for_lang(lang),
            menu_bridge,
            pending_vanilla: preloaded.vanilla_bundle,
            pending_appearance_icon: preloaded.appearance_icon,
            pending_default_icon: preloaded.default_icon,
            pending_skin_images: preloaded.skin_images,
            glyph_atlas: preloaded.glyph_atlas,
            glyph_tex_id: None,
            tex_pool: None,
            vanilla_gpu: None,
            appearance_icon_gpu: None,
            default_icon_gpu: None,
            skin_gpu: HashMap::new(),
            focused_slot: 0,
            scroll_row: 0,
            was_visible: false,
            backdrop_fade: BackdropFadeState::new(),
            cached_hit_rects: Vec::new(),
            cached_mode: ActiveOverlayMode::Hidden,
            last_cursor_client: (0.0, 0.0),
            last_hovered_slot: None,
            pending_nav_actions: VecDeque::new(),
            esc_swallow: EscSwallowState::default(),
        }
    }

    fn prewarm_glyph_atlas(&mut self) {
        let skins = self.state.skins();
        let common_sizes = [18.0f32, 22.0, 26.0, 30.0, 34.0];
        let ui_tokens = [
            self.strings.title,
            self.strings.default_skin,
            self.strings.empty_slot,
        ];

        for &sz in &common_sizes {
            for token in ui_tokens {
                let _ = self.glyph_atlas.measure_text(token, sz);
            }
            for skin in &skins {
                let _ = self
                    .glyph_atlas
                    .measure_text(skin.display_name(self.lang), sz);
            }
        }
    }

    fn upload_rgba_helper(
        pool: &mut Option<Dx12TexturePool>,
        render_ctx: &mut dyn RenderContext,
        img: &DecodedRgbaImage,
        compute_trim: bool,
    ) -> Option<UploadedTex> {
        let tex_id = if let Some(p) = pool.as_mut() {
            p.upload_rgba8(render_ctx, img.width, img.height, &img.rgba)
                .ok()?
        } else {
            render_ctx
                .load_texture(&img.rgba, img.width, img.height)
                .ok()?
        };
        let trim = if compute_trim {
            compute_alpha_trim_bounds(&img.rgba, img.width, img.height, BACKDROP_ALPHA_TRIM_THRESHOLD)
        } else {
            AlphaTrimBounds {
                u0: 0.0,
                v0: 0.0,
                u1: 1.0,
                v1: 1.0,
                trim_w: img.width as f32,
                trim_h: img.height as f32,
            }
        };
        Some(UploadedTex {
            id: tex_id,
            width: img.width as f32,
            height: img.height as f32,
            trim_u0: trim.u0,
            trim_v0: trim.v0,
            trim_u1: trim.u1,
            trim_v1: trim.v1,
            trim_w: trim.trim_w,
            trim_h: trim.trim_h,
        })
    }

    fn sync_focus_to_equipped(&mut self, skins: &[SkinEntry]) {
        let equipped_part = self
            .state
            .current_hero_id()
            .and_then(|hero_id| self.state.resolve_effective_override(hero_id))
            .map(|ov| ov.part_id);
        self.focused_slot = match equipped_part {
            Some(pid) => skins
                .iter()
                .position(|s| s.part_id == pid)
                .map(|idx| idx + 1)
                .unwrap_or(0),
            None => 0,
        };
        self.ensure_focus_visible();
    }

    fn ensure_focus_visible(&mut self) {
        let focus_row = self.focused_slot / GRID_COLS;
        if focus_row < self.scroll_row {
            self.scroll_row = focus_row;
        } else if focus_row >= self.scroll_row + MIN_VISIBLE_ROWS {
            self.scroll_row = focus_row + 1 - MIN_VISIBLE_ROWS;
        }
    }

    /// Applies an equip or vanilla-reset action on `slot_index` and returns `true` when
    /// an occupied slot was acted on (used to trigger the native confirm SE).
    fn equip_slot_index(&self, slot_index: usize, skins: &[SkinEntry]) -> bool {
        if classify_slot_visual(slot_index, skins.len()) == SlotVisual::EmptyWeaponGlass {
            return false;
        }
        let Some(hero_id) = self.state.current_hero_id() else {
            log::info!(
                "AppearanceOverlay: cannot equip slot {} before local player loads",
                slot_index
            );
            return false;
        };
        if slot_index == 0 {
            let rev = self.state.reset_vanilla(hero_id);
            log::info!(
                "AppearanceOverlay: hero_id={} -> Default (rev={})",
                hero_id,
                rev
            );
            self.menu_bridge.play_equip_se();
            return true;
        } else if let Some(skin) = skins.get(slot_index - 1) {
            let rev = self.state.select_skin(hero_id, Some(skin.part_id));
            log::info!(
                "AppearanceOverlay: hero_id={} -> '{}' (#{:04}, rev={})",
                hero_id,
                skin.name,
                skin.part_id,
                rev
            );
            self.menu_bridge.play_equip_se();
            return true;
        }
        false
    }

    fn apply_nav_action(
        &mut self,
        action: PanelNavAction,
        skins: &[SkinEntry],
        total_slots: usize,
    ) -> Option<MenuSeTrigger> {
        let max_slot = total_slots.saturating_sub(1);
        match action {
            PanelNavAction::MoveLeft => self.move_focus_with_se(max_slot, -1, 0),
            PanelNavAction::MoveRight => self.move_focus_with_se(max_slot, 1, 0),
            PanelNavAction::MoveUp => self.move_focus_with_se(max_slot, 0, -1),
            PanelNavAction::MoveDown => self.move_focus_with_se(max_slot, 0, 1),
            PanelNavAction::Confirm => {
                if self.equip_slot_index(self.focused_slot, skins) {
                    Some(MenuSeTrigger::Equip)
                } else {
                    None
                }
            }
            PanelNavAction::ResetVanilla => {
                self.focused_slot = 0;
                self.ensure_focus_visible();
                if self.equip_slot_index(0, skins) {
                    Some(MenuSeTrigger::Equip)
                } else {
                    None
                }
            }
            PanelNavAction::ClosePanel => {
                if self.cached_mode == ActiveOverlayMode::StandaloneFallback {
                    self.ui_toggle.store(false, Ordering::SeqCst);
                    crate::render::set_cursor_unlocked(false);
                }
                None
            }
            PanelNavAction::PrevTab | PanelNavAction::NextTab => None,
        }
    }

    /// Moves `focused_slot` by `(dx, dy)` and plays the native cursor-move SE when focus changes.
    fn move_focus_with_se(&mut self, max_slot: usize, dx: isize, dy: isize) -> Option<MenuSeTrigger> {
        let prev = self.focused_slot;
        let next = step_grid_focus(prev, max_slot, dx, dy);
        self.focused_slot = next;
        self.ensure_focus_visible();
        if next != prev {
            self.menu_bridge.play_hover_se();
            Some(MenuSeTrigger::Hover)
        } else {
            None
        }
    }

    /// Handles hover entry and optional left-click on a slot index, returning any SE triggered.
    ///
    /// Hover focus changes trigger the native cursor-move SE only when the cursor enters a new
    /// grid cell after the panel is already open (suppressing spurious first-frame sounds).
    fn handle_slot_pointer(
        &mut self,
        hovered_slot: Option<usize>,
        left_clicked: bool,
        skins: &[SkinEntry],
        total_slots: usize,
        allow_hover_focus_change: bool,
    ) -> Option<MenuSeTrigger> {
        let valid_hover = hovered_slot.filter(|&idx| idx < total_slots);
        let prev_hover = self.last_hovered_slot;
        self.last_hovered_slot = valid_hover;

        let mut triggered = None;
        if let Some(hovered_idx) = valid_hover {
            if allow_hover_focus_change
                && valid_hover != prev_hover
                && hovered_idx != self.focused_slot
            {
                self.focused_slot = hovered_idx;
                self.menu_bridge.play_hover_se();
                triggered = Some(MenuSeTrigger::Hover);
            }
            if left_clicked {
                if self.focused_slot != hovered_idx {
                    self.focused_slot = hovered_idx;
                }
                if self.equip_slot_index(hovered_idx, skins) {
                    triggered = Some(MenuSeTrigger::Equip);
                }
            }
        }
        triggered
    }

    fn draw_sprite(
        &self,
        dl: &DrawListMut<'_>,
        sprite_name: &str,
        rect: Rect,
        tint: [f32; 4],
        flip_x: bool,
    ) -> bool {
        let Some(vg) = self.vanilla_gpu.as_ref() else {
            return false;
        };
        let Some((tex_id, sub)) = vg.resolve(sprite_name) else {
            return false;
        };
        let (uv_min, uv_max) = if flip_x {
            ([sub.u1, sub.v0], [sub.u0, sub.v1])
        } else {
            ([sub.u0, sub.v0], [sub.u1, sub.v1])
        };
        dl.add_image(tex_id, rect.min(), rect.max())
            .uv_min(uv_min)
            .uv_max(uv_max)
            .col(tint)
            .build();
        true
    }

    /// Draws a normalized UV sub-region `[sub_uv_min..sub_uv_max]` of an atlas sprite.
    fn draw_sprite_sub_uv(
        &self,
        dl: &DrawListMut<'_>,
        sprite_name: &str,
        rect: Rect,
        sub_uv_min: [f32; 2],
        sub_uv_max: [f32; 2],
        tint: [f32; 4],
    ) -> bool {
        let Some(vg) = self.vanilla_gpu.as_ref() else {
            return false;
        };
        let Some((tex_id, sub)) = vg.resolve(sprite_name) else {
            return false;
        };
        let du = sub.u1 - sub.u0;
        let dv = sub.v1 - sub.v0;
        let uv_min = [sub.u0 + du * sub_uv_min[0], sub.v0 + dv * sub_uv_min[1]];
        let uv_max = [sub.u0 + du * sub_uv_max[0], sub.v0 + dv * sub_uv_max[1]];
        dl.add_image(tex_id, rect.min(), rect.max())
            .uv_min(uv_min)
            .uv_max(uv_max)
            .col(tint)
            .build();
        true
    }

    fn draw_glyph_text(
        &mut self,
        dl: &DrawListMut<'_>,
        x: f32,
        y: f32,
        px_size: f32,
        color: [f32; 4],
        text: &str,
    ) -> (f32, f32) {
        let (w, h) = self.glyph_atlas.measure_text(text, px_size);
        let Some(atlas_tex) = self.glyph_tex_id else {
            dl.add_text([x + 1.0, y + 1.0], COL_TEXT_SHADOW, text);
            dl.add_text([x, y], color, text);
            return (w, h);
        };

        let glyphs = self.glyph_atlas.layout_text(text, px_size);
        let shadow_col = [
            COL_TEXT_SHADOW[0],
            COL_TEXT_SHADOW[1],
            COL_TEXT_SHADOW[2],
            COL_TEXT_SHADOW[3] * color[3],
        ];
        for g in &glyphs {
            let p0 = [x + g.x + 1.0, y + g.y + 1.0];
            let p1 = [x + g.x + g.w + 1.0, y + g.y + g.h + 1.0];
            dl.add_image(atlas_tex, p0, p1)
                .uv_min([g.u0, g.v0])
                .uv_max([g.u1, g.v1])
                .col(shadow_col)
                .build();
        }
        for g in &glyphs {
            let p0 = [x + g.x, y + g.y];
            let p1 = [x + g.x + g.w, y + g.y + g.h];
            dl.add_image(atlas_tex, p0, p1)
                .uv_min([g.u0, g.v0])
                .uv_max([g.u1, g.v1])
                .col(color)
                .build();
        }
        (w, h)
    }

    /// Draws the left `MENU_In_bg_07` equipment drawer.
    fn draw_drawer_background(&self, dl: &DrawListMut<'_>, drawer: Rect) {
        if self.draw_sprite(dl, sprites::BG_07, drawer, [1.0, 1.0, 1.0, 0.96], false) {
            return;
        }

        let feather_w = drawer.w * 0.16;
        let solid_right = drawer.right() - feather_w;
        dl.add_rect_filled_multicolor(
            [drawer.x, drawer.y],
            [solid_right, drawer.bottom()],
            [0.02, 0.04, 0.10, 0.92],
            [0.04, 0.07, 0.14, 0.88],
            [0.04, 0.06, 0.13, 0.88],
            [0.02, 0.04, 0.09, 0.92],
        );
        dl.add_rect_filled_multicolor(
            [solid_right, drawer.y],
            [drawer.right(), drawer.bottom()],
            [0.03, 0.05, 0.11, 0.86],
            [0.03, 0.05, 0.11, 0.0],
            [0.03, 0.05, 0.11, 0.0],
            [0.03, 0.05, 0.11, 0.86],
        );

        let edge_x = drawer.x + 2.0;
        dl.add_line(
            [edge_x, drawer.y + drawer.h * 0.03],
            [edge_x, drawer.bottom() - drawer.h * 0.03],
            [0.58, 0.72, 0.90, 0.36],
        )
        .thickness(1.2)
        .build();
    }

    /// Draws optional `backdrop.png` (W5 `0.68` alpha with `150ms` cross-fade) on the right
    /// shoulder of the detail card, bottom-anchored and clipped at `detail.bottom_line_y`.
    fn draw_detail_backdrop(&self, dl: &DrawListMut<'_>, layout: &AppearanceLayout) {
        let layers = [
            (
                self.backdrop_fade.outgoing_part_id,
                self.backdrop_fade.outgoing_alpha,
            ),
            (
                self.backdrop_fade.current_part_id,
                self.backdrop_fade.current_alpha,
            ),
        ];

        let clip_min = [layout.backdrop_rect.x, layout.backdrop_rect.y];
        let clip_max = [layout.backdrop_rect.right(), layout.detail.bottom_line_y];
        dl.with_clip_rect_intersect(clip_min, clip_max, || {
            for (part_opt, alpha) in layers {
                if alpha <= 0.002 {
                    continue;
                }
                let Some(part_id) = part_opt else {
                    continue;
                };
                let Some(tex) = self.skin_gpu.get(&part_id).and_then(|s| s.backdrop) else {
                    continue;
                };

                let fit = aspect_fit_rect(tex.trim_w, tex.trim_h, layout.backdrop_rect, false);
                let anchored = Rect::new(
                    fit.x,
                    layout.detail.bottom_line_y - fit.h,
                    fit.w,
                    fit.h,
                );
                dl.add_image(tex.id, anchored.min(), anchored.max())
                    .uv_min([tex.trim_u0, tex.trim_v0])
                    .uv_max([tex.trim_u1, tex.trim_v1])
                    .col([1.0, 1.0, 1.0, alpha.clamp(0.0, BACKDROP_TARGET_ALPHA)])
                    .build();
            }
        });
    }

    /// Renders the emblem for Slot 0 (`Default`) inside the inner clip rect.
    fn draw_default_crest(&self, dl: &DrawListMut<'_>, clip_rect: Rect, is_detail_card: bool) {
        let (cx, cy) = clip_rect.center();

        if let Some(tex) = self.default_icon_gpu {
            let bounds = if is_detail_card {
                let w = clip_rect.w * 0.86;
                let h = clip_rect.h * 0.84;
                Rect::new(cx - w * 0.5, cy - h * 0.5, w, h)
            } else {
                let icon_side = clip_rect.w.min(clip_rect.h) * 0.72;
                Rect::new(
                    cx - icon_side * 0.5,
                    cy - icon_side * 0.5,
                    icon_side,
                    icon_side,
                )
            };
            let fit = aspect_fit_rect(tex.width, tex.height, bounds, false);
            dl.add_image(tex.id, fit.min(), fit.max())
                .col([0.92, 0.78, 0.78, 0.68])
                .build();
            return;
        }

        let icon_side = clip_rect.w.min(clip_rect.h) * 0.54;
        let emblem_rect = Rect::new(
            cx - icon_side * 0.5,
            cy - icon_side * 0.5,
            icon_side,
            icon_side,
        );

        if self.draw_sprite(
            dl,
            sprites::MARK_05,
            emblem_rect,
            [0.88, 0.72, 0.72, 0.84],
            false,
        ) {
            return;
        }
        if let Some(tex) = self.appearance_icon_gpu {
            let fit = aspect_fit_rect(tex.width, tex.height, emblem_rect, false);
            dl.add_image(tex.id, fit.min(), fit.max())
                .col([0.86, 0.78, 0.78, 0.76])
                .build();
            return;
        }
        draw_restrained_silver_filigree(dl, clip_rect);
    }

    /// Draws a subtle centered silhouette (`~18%` alpha) inside an empty equipment grid cell.
    fn draw_empty_slot_silhouette(&self, dl: &DrawListMut<'_>, clip_rect: Rect) {
        let side = clip_rect.w * 0.48;
        let (cx, cy) = clip_rect.center();
        let icon_rect = Rect::new(cx - side * 0.5, cy - side * 0.5, side, side);

        dl.with_clip_rect_intersect(clip_rect.min(), clip_rect.max(), || {
            if let Some(tex) = self.appearance_icon_gpu {
                let fit = aspect_fit_rect(tex.width, tex.height, icon_rect, false);
                dl.add_image(tex.id, fit.min(), fit.max())
                    .col(COL_EMPTY_SILHOUETTE_VEIL)
                    .build();
            } else if !self.draw_sprite(
                dl,
                sprites::MARK_03,
                icon_rect,
                COL_EMPTY_SILHOUETTE_MARK,
                false,
            ) {
                draw_minimal_empty_veil_glyph(dl, icon_rect, COL_EMPTY_SILHOUETTE_VEIL);
            }
        });
    }

    fn draw_slot_cursor(&self, dl: &DrawListMut<'_>, slot: &SlotLayout) {
        if !self.draw_sprite(
            dl,
            sprites::CURSOR_01,
            slot.cursor_rect,
            [0.92, 0.97, 1.0, 1.0],
            false,
        ) {
            draw_procedural_cursor_frame(dl, slot.outer_rect);
        }
    }

    fn draw_slot_cell(
        &self,
        dl: &DrawListMut<'_>,
        slot: &SlotLayout,
        skins: &[SkinEntry],
        equipped_part_id: Option<u16>,
        is_focused: bool,
    ) {
        let visual = classify_slot_visual(slot.grid_index, skins.len());

        // Trailing empty slot: translucent `MENU_In_bg_09` glass, hairline border,
        // subtle centered silhouette, and `MENU_In_Cursor_01` when focused.
        if visual == SlotVisual::EmptyWeaponGlass {
            if !self.draw_sprite(
                dl,
                sprites::BG_09,
                slot.outer_rect,
                COL_EMPTY_GLASS_TINT,
                false,
            ) {
                dl.add_rect(
                    slot.outer_rect.min(),
                    slot.outer_rect.max(),
                    COL_EMPTY_FALLBACK_BG,
                )
                .filled(true)
                .build();
            }
            dl.add_rect(
                slot.outer_rect.min(),
                slot.outer_rect.max(),
                COL_EMPTY_HAIRLINE,
            )
            .thickness(1.0)
            .build();
            self.draw_empty_slot_silhouette(dl, slot.inner_clip_rect);
            if is_focused {
                self.draw_slot_cursor(dl, slot);
            }
            return;
        }

        let (bg_tint, border_tint, is_equipped) = match visual {
            SlotVisual::DefaultRed => (
                COL_RED_MOTIF_BG,
                COL_RED_MOTIF_BORDER,
                equipped_part_id.is_none(),
            ),
            SlotVisual::CustomGold => {
                let skin = &skins[slot.grid_index - 1];
                (
                    COL_GOLD_MOTIF_BG,
                    COL_GOLD_MOTIF_BORDER,
                    equipped_part_id == Some(skin.part_id),
                )
            }
            SlotVisual::EmptyWeaponGlass => unreachable!(),
        };

        // Layer 1: `MENU_In_bg_09` and tinted `MENU_In_Motif_02`.
        let drew_bg09 = self.draw_sprite(
            dl,
            sprites::BG_09,
            slot.outer_rect,
            [1.0, 1.0, 1.0, 0.94],
            false,
        );
        let drew_motif02 =
            self.draw_sprite(dl, sprites::MOTIF_02, slot.outer_rect, bg_tint, false);
        if !drew_bg09 || !drew_motif02 {
            draw_procedural_slot_backing(dl, slot.outer_rect, bg_tint);
        }

        // Layer 2: Avatar clipped to inner `(2..182, 2..206)` with centered aspect-fill.
        dl.with_clip_rect_intersect(
            slot.inner_clip_rect.min(),
            slot.inner_clip_rect.max(),
            || match visual {
                SlotVisual::DefaultRed => {
                    self.draw_default_crest(dl, slot.inner_clip_rect, false);
                }
                SlotVisual::CustomGold => {
                    let skin = &skins[slot.grid_index - 1];
                    if let Some(icon) = self.skin_gpu.get(&skin.part_id).and_then(|s| s.icon) {
                        let (uv0, uv1) = aspect_fill_uv(
                            icon.width,
                            icon.height,
                            slot.inner_clip_rect.w,
                            slot.inner_clip_rect.h,
                        );
                        dl.add_image(
                            icon.id,
                            slot.inner_clip_rect.min(),
                            slot.inner_clip_rect.max(),
                        )
                        .uv_min(uv0)
                        .uv_max(uv1)
                        .col([1.0, 1.0, 1.0, 1.0])
                        .build();
                    } else {
                        draw_restrained_silver_filigree(dl, slot.inner_clip_rect);
                    }
                }
                SlotVisual::EmptyWeaponGlass => {}
            },
        );

        // Layer 3: Tinted `MENU_In_Motif_03` metal frame drawn over the clipped avatar.
        if !self.draw_sprite(dl, sprites::MOTIF_03, slot.outer_rect, border_tint, false) {
            draw_procedural_slot_frame(dl, slot.outer_rect, border_tint);
        }

        // Layer 4: `MENU_EquMark` at `(8, 8)` when equipped and `MENU_In_Cursor_01` when focused.
        if is_equipped {
            self.draw_equ_mark(dl, slot.equ_mark_rect);
        }
        if is_focused {
            self.draw_slot_cursor(dl, slot);
        }
    }

    fn draw_equ_mark(&self, dl: &DrawListMut<'_>, rect: Rect) {
        if self.draw_sprite(dl, sprites::EQU_MARK, rect, COL_SILVER_EQU_MARK, false) {
            return;
        }
        draw_procedural_equ_mark(dl, rect);
    }

    fn draw_detail_strip(
        &mut self,
        dl: &DrawListMut<'_>,
        layout: &AppearanceLayout,
        skins: &[SkinEntry],
        equipped_part_id: Option<u16>,
    ) {
        let detail: &DetailStripLayout = &layout.detail;
        let visual = classify_slot_visual(self.focused_slot, skins.len());
        let focused_skin = match visual {
            SlotVisual::CustomGold => skins.get(self.focused_slot - 1),
            SlotVisual::DefaultRed | SlotVisual::EmptyWeaponGlass => None,
        };
        let is_equipped = match visual {
            SlotVisual::DefaultRed => equipped_part_id.is_none(),
            SlotVisual::CustomGold => {
                focused_skin.is_some_and(|skin| equipped_part_id == Some(skin.part_id))
            }
            SlotVisual::EmptyWeaponGlass => false,
        };

        // 1. Recessed dark detail band (`MENU_In_bg_12`, `1236..2420, 552..826`) drawn under the
        //    left rarity frame to match `01_121_ItemSummary_Weapon.gfx` layer order. Slicing
        //    `v = 0.12..0.88` retains full `168/255` navy-black density between the top and bottom
        //    hairlines while keeping natural soft horizontal feathering on both edges.
        let band = detail.info_band_rect;
        if !self.draw_sprite_sub_uv(
            dl,
            sprites::BG_12,
            band,
            [0.0, 0.12],
            [1.0, 0.88],
            [1.0, 1.0, 1.0, 1.0],
        ) {
            draw_procedural_detail_band(dl, band);
        }

        // 2. Retail `MENU_In_bg_13` rarity splash behind the tassel for occupied slots
        //    (omitted on empty slots, matching `01_121_ItemSummary_Weapon.gfx` frame 0).
        match visual {
            SlotVisual::CustomGold => {
                let _ = self.draw_sprite(
                    dl,
                    sprites::BG_13,
                    detail.rarity_glow_rect,
                    COL_BG13_GOLD_GLOW,
                    false,
                );
            }
            SlotVisual::DefaultRed => {
                let _ = self.draw_sprite(
                    dl,
                    sprites::BG_13,
                    detail.rarity_glow_rect,
                    COL_BG13_RED_GLOW,
                    false,
                );
            }
            SlotVisual::EmptyWeaponGlass => {}
        }

        // 3. Right-shoulder W5 `0.68` `backdrop.png`, anchored and clipped to `y = 826`.
        self.draw_detail_backdrop(dl, layout);

        // 4. Recessed hairlines (`MENU_In_Line_02` top `1236..2420`, `MENU_In_Line_00` bottom `1260..2400`).
        if !self.draw_sprite(
            dl,
            sprites::LINE_02,
            detail.top_glow_line_rect,
            [1.0, 1.0, 1.0, 1.0],
            false,
        ) {
            let half_t = detail.line_thickness * 0.5;
            let top_fallback =
                Rect::new(band.x, detail.top_line_y - half_t, band.w, detail.line_thickness);
            if !self.draw_sprite(dl, sprites::LINE_00, top_fallback, COL_SILVER_LINE, false) {
                draw_procedural_hairline(dl, band.x, band.right(), detail.top_line_y);
            }
        }
        if !self.draw_sprite(
            dl,
            sprites::LINE_00,
            detail.bottom_line_rect,
            COL_DETAIL_BOTTOM_LINE,
            false,
        ) {
            draw_procedural_hairline(
                dl,
                detail.bottom_line_rect.x,
                detail.bottom_line_rect.right(),
                detail.bottom_line_y,
            );
        }

        // Row 1: Left-aligned `DefineFont3` serif title and optional `MENU_EquMark` shield.
        let display_name = match visual {
            SlotVisual::CustomGold => focused_skin
                .map(|skin| skin.display_name(self.lang))
                .unwrap_or(self.strings.default_skin)
                .to_string(),
            SlotVisual::DefaultRed => self.strings.default_skin.to_string(),
            SlotVisual::EmptyWeaponGlass => self.strings.empty_slot.to_string(),
        };
        let name_px = (detail.name_row_rect.h * 0.72).clamp(15.0, 34.0);
        let name_y = detail.name_row_rect.y + (detail.name_row_rect.h - name_px * 1.15) * 0.5;
        let (text_w, _) = self.draw_glyph_text(
            dl,
            detail.name_row_rect.x,
            name_y,
            name_px,
            COL_TEXT_PRIMARY,
            &display_name,
        );
        if is_equipped {
            let mark_sz = detail.equ_mark_size;
            let mark_x = (detail.name_row_rect.x + text_w + mark_sz * 0.40)
                .min(detail.name_row_rect.right() - mark_sz);
            let mark_y = detail.name_row_rect.y + (detail.name_row_rect.h - mark_sz) * 0.5;
            self.draw_equ_mark(
                dl,
                Rect::new(mark_x, mark_y, mark_sz, mark_sz * (42.0 / 40.0)),
            );
        }

        // Row 2: Left-aligned transparent `origin_logo.png` for custom skins.
        if let Some(skin) = focused_skin {
            if let Some(logo) = self
                .skin_gpu
                .get(&skin.part_id)
                .and_then(|s| s.origin_logo)
            {
                let logo_rect = aspect_fit_rect(logo.width, logo.height, detail.logo_row_rect, true);
                dl.add_image(logo.id, logo_rect.min(), logo_rect.max())
                    .col([1.0, 1.0, 1.0, 0.96])
                    .build();
            }
        }

        // 5. Left rarity frame (`MENU_In_RaritySlot_03` Gold, `10` Red, or `00` White for empty slots).
        let tassel_sprite = match visual {
            SlotVisual::CustomGold => sprites::RARITY_GOLD,
            SlotVisual::DefaultRed => sprites::RARITY_RED,
            SlotVisual::EmptyWeaponGlass => sprites::RARITY_WHITE,
        };
        let drew_tassel = self.draw_sprite(
            dl,
            tassel_sprite,
            detail.tassel_rect,
            [1.0, 1.0, 1.0, 1.0],
            false,
        );

        // Empty slots retain `MENU_In_RaritySlot_00`'s opaque dark charcoal interior with nothing drawn inside.
        if visual == SlotVisual::EmptyWeaponGlass {
            if !drew_tassel {
                dl.add_rect(
                    detail.avatar_clip_rect.min(),
                    detail.avatar_clip_rect.max(),
                    COL_EMPTY_TASSEL_FILL,
                )
                .filled(true)
                .build();
                dl.add_rect(
                    detail.avatar_clip_rect.min(),
                    detail.avatar_clip_rect.max(),
                    COL_EMPTY_TASSEL_BORDER,
                )
                .thickness(1.0)
                .build();
            }
            return;
        }

        if !drew_tassel {
            let accent = if visual == SlotVisual::CustomGold {
                COL_GOLD_MOTIF_BORDER
            } else {
                COL_RED_MOTIF_BORDER
            };
            draw_procedural_tassel_frame(dl, detail.tassel_rect, detail.avatar_clip_rect, accent);
        }

        // Inner clip rect `(3..242, 79..353)` inside `392x356`:
        // prefers `portrait.png` and falls back to `preview.png`.
        dl.with_clip_rect_intersect(
            detail.avatar_clip_rect.min(),
            detail.avatar_clip_rect.max(),
            || {
                if let Some(skin) = focused_skin {
                    if let Some(tex) = self
                        .skin_gpu
                        .get(&skin.part_id)
                        .and_then(SkinGpuTextures::preferred_portrait)
                    {
                        let (uv0, uv1) = aspect_fill_uv(
                            tex.width,
                            tex.height,
                            detail.avatar_clip_rect.w,
                            detail.avatar_clip_rect.h,
                        );
                        dl.add_image(
                            tex.id,
                            detail.avatar_clip_rect.min(),
                            detail.avatar_clip_rect.max(),
                        )
                        .uv_min(uv0)
                        .uv_max(uv1)
                        .col([1.0, 1.0, 1.0, 1.0])
                        .build();
                    } else {
                        draw_restrained_silver_filigree(dl, detail.avatar_clip_rect);
                    }
                } else {
                    self.draw_default_crest(dl, detail.avatar_clip_rect, true);
                }
            },
        );

        let seam_col = if visual == SlotVisual::CustomGold {
            [0.78, 0.68, 0.44, if drew_tassel { 0.34 } else { 0.70 }]
        } else {
            [0.74, 0.36, 0.36, if drew_tassel { 0.34 } else { 0.70 }]
        };
        dl.add_rect(
            detail.avatar_clip_rect.min(),
            detail.avatar_clip_rect.max(),
            seam_col,
        )
        .thickness(1.0)
        .build();
    }
}

impl ImguiRenderLoop for AppearanceOverlay {
    fn initialize<'a>(
        &'a mut self,
        ctx: &mut Context,
        render_context: &'a mut dyn RenderContext,
    ) {
        ctx.set_ini_filename(None);
        ctx.set_log_filename(None);

        // Pre-warm `DefineFont3` / fallback glyphs before initial GPU upload.
        self.prewarm_glyph_atlas();

        let mut pool = match Dx12TexturePool::from_render_context(render_context) {
            Ok(p) => {
                log::info!("AppearanceOverlay: Dx12TexturePool initialized");
                Some(p)
            }
            Err(err) => {
                log::warn!(
                    "AppearanceOverlay: Dx12TexturePool unavailable ({}); falling back to RenderContext::load_texture",
                    err
                );
                None
            }
        };

        // 1. Upload hardware BC7 `SB_In_Game_0` and `SB_In_Game_1` atlases directly and drop CPU DDS buffers.
        if let Some(bundle) = self.pending_vanilla.take() {
            if let Some(p) = pool.as_mut() {
                let r0 = p.upload_bc7_dds(
                    render_context,
                    bundle.atlas_0.width,
                    bundle.atlas_0.height,
                    bundle.atlas_0.dxgi_format,
                    bundle.atlas_0.row_pitch,
                    &bundle.atlas_0.data,
                );
                let r1 = p.upload_bc7_dds(
                    render_context,
                    bundle.atlas_1.width,
                    bundle.atlas_1.height,
                    bundle.atlas_1.dxgi_format,
                    bundle.atlas_1.row_pitch,
                    &bundle.atlas_1.data,
                );
                match (r0, r1) {
                    (Ok(tex0), Ok(tex1)) => {
                        log::info!(
                            "AppearanceOverlay: uploaded BC7 vanilla UI atlases ({} sprites)",
                            bundle.layout.textures.len()
                        );
                        self.vanilla_gpu = Some(VanillaGpuSprites {
                            atlas_0: tex0,
                            atlas_1: tex1,
                            layout: bundle.layout,
                        });
                    }
                    (e0, e1) => {
                        log::warn!(
                            "AppearanceOverlay: BC7 atlas upload failed (atlas_0={:?}, atlas_1={:?}); using procedural UI fallback",
                            e0.err(),
                            e1.err()
                        );
                    }
                }
            }
        }

        // 2. Upload 1024x1024 dynamic RGBA8 `DefineFont3` glyph atlas.
        let atlas_size = self.glyph_atlas.atlas_size();
        let glyph_upload = if let Some(p) = pool.as_mut() {
            p.upload_rgba8(
                render_context,
                atlas_size,
                atlas_size,
                self.glyph_atlas.pixels_rgba8(),
            )
            .ok()
        } else {
            render_context
                .load_texture(self.glyph_atlas.pixels_rgba8(), atlas_size, atlas_size)
                .ok()
        };
        if let Some(tex_id) = glyph_upload {
            self.glyph_tex_id = Some(tex_id);
            self.glyph_atlas.mark_clean();
            log::info!(
                "AppearanceOverlay: uploaded {}x{} dynamic DefineFont3 glyph atlas",
                atlas_size,
                atlas_size
            );
        }

        // 3. Upload optional `appearance_icon.png` and `default_icon.png` and release CPU buffers.
        if let Some(icon_img) = self.pending_appearance_icon.take() {
            self.appearance_icon_gpu =
                Self::upload_rgba_helper(&mut pool, render_context, &icon_img, false);
        }
        if let Some(default_img) = self.pending_default_icon.take() {
            self.default_icon_gpu =
                Self::upload_rgba_helper(&mut pool, render_context, &default_img, false);
        }

        // 4. Upload per-skin PNGs and release CPU buffers.
        let pending_skins = std::mem::take(&mut self.pending_skin_images);
        for skin_imgs in pending_skins {
            let gpu = SkinGpuTextures {
                icon: skin_imgs
                    .icon
                    .as_ref()
                    .and_then(|img| Self::upload_rgba_helper(&mut pool, render_context, img, false)),
                portrait: skin_imgs
                    .portrait
                    .as_ref()
                    .and_then(|img| Self::upload_rgba_helper(&mut pool, render_context, img, false)),
                backdrop: skin_imgs
                    .backdrop
                    .as_ref()
                    .and_then(|img| Self::upload_rgba_helper(&mut pool, render_context, img, true)),
                origin_logo: skin_imgs
                    .origin_logo
                    .as_ref()
                    .and_then(|img| Self::upload_rgba_helper(&mut pool, render_context, img, false)),
            };
            self.skin_gpu.insert(skin_imgs.part_id, gpu);
        }

        self.tex_pool = pool;
    }

    fn before_render<'a>(
        &'a mut self,
        ctx: &mut Context,
        render_context: &'a mut dyn RenderContext,
    ) {
        let standalone_open = self.cached_mode == ActiveOverlayMode::StandaloneFallback;
        // Unlock the Win32 cursor and draw the ImGui cursor in standalone `Ctrl+'` mode;
        // in `NativeAppearanceTab`, `CS::MainDialog` manages the cursor directly.
        crate::render::set_cursor_unlocked(standalone_open);
        ctx.io_mut().mouse_draw_cursor = standalone_open;

        // Flush newly rasterized lazy glyphs in-place onto GPU without reallocation.
        if self.glyph_atlas.is_dirty() {
            if let Some(tex_id) = self.glyph_tex_id {
                let sz = self.glyph_atlas.atlas_size();
                let res = if let Some(pool) = self.tex_pool.as_mut() {
                    pool.update_rgba8(tex_id, sz, sz, self.glyph_atlas.pixels_rgba8())
                        .is_ok()
                } else {
                    render_context
                        .replace_texture(tex_id, self.glyph_atlas.pixels_rgba8(), sz, sz)
                        .is_ok()
                };
                if res {
                    self.glyph_atlas.mark_clean();
                }
            }
        }
    }

    fn should_block_message(&mut self, u_msg: u32, wparam: usize, lparam: isize) -> bool {
        let mode = self.cached_mode;
        let is_visible = mode != ActiveOverlayMode::Hidden;
        let is_standalone = mode == ActiveOverlayMode::StandaloneFallback;
        let is_native_tab = mode == ActiveOverlayMode::NativeAppearanceTab;
        let vk = (wparam & 0xFFFF) as u16;

        if matches!(
            u_msg,
            WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN
        ) {
            self.last_cursor_client = decode_lparam_cursor(lparam);
        }

        // Block raw `WM_INPUT` mouse deltas in standalone mode so cursor movement does not rotate the camera.
        if should_block_raw_camera_input(u_msg, is_standalone, is_native_tab) {
            return true;
        }

        // Handle standalone `Esc`/`Q` close and matching key-up swallow while `CS::MainDialog` is closed.
        if !is_native_tab
            && (u_msg == WM_KILLFOCUS || u_msg == WM_KEYDOWN || u_msg == WM_KEYUP || u_msg == WM_CHAR)
        {
            let (ctrl, alt, shift) = current_modifiers();
            let (swallow_close, close_now) =
                self.esc_swallow
                    .process_message(u_msg, vk, is_standalone, ctrl, alt, shift);
            if close_now {
                self.ui_toggle.store(false, Ordering::SeqCst);
                self.cached_mode = ActiveOverlayMode::Hidden;
                self.cached_hit_rects.clear();
                self.pending_nav_actions.clear();
                crate::render::set_cursor_unlocked(false);
                log::info!(
                    "AppearanceOverlay: standalone close key (vk=0x{:02X}) closed panel cleanly",
                    vk
                );
            }
            if swallow_close {
                return true;
            }
        }

        if !is_visible {
            return false;
        }

        // Use cached client coordinates for wheel messages (`WM_MOUSEWHEEL` packs screen coords in `lParam`).
        let cursor = if matches!(u_msg, WM_MOUSEWHEEL | WM_MOUSEHWHEEL) {
            self.last_cursor_client
        } else {
            decode_lparam_cursor(lparam)
        };

        // Block mouse clicks/wheel inside `[drawer_hit_rect, detail.hit_rect]` (clamped below `y = 444`).
        if should_block_game_message(u_msg, cursor, is_visible, &self.cached_hit_rects) {
            return true;
        }

        // Forward panel navigation keys (`Arrow`, `Enter`, `F`, `R`) while allowing `CS::MainDialog`
        // to handle `Esc`/`Q`/`F1`/`F2` in native tab mode.
        let (ctrl, alt, shift) = current_modifiers();
        let allow_key = !is_native_tab
            || !matches!(vk, VK_ESCAPE_CODE | VK_Q_CODE | VK_F1_CODE | VK_F2_CODE);
        if allow_key {
            if u_msg == WM_KEYDOWN {
                if let Some(action) = match_panel_nav_key(vk, true, ctrl, alt, shift) {
                    if self.pending_nav_actions.len() < 16 {
                        self.pending_nav_actions.push_back(action);
                    }
                }
            }
            if should_block_panel_nav_key(u_msg, vk, true, ctrl, alt, shift) {
                return true;
            }
        }

        false
    }

    fn render(&mut self, ui: &mut Ui) {
        let [disp_w, disp_h] = ui.io().display_size;
        if disp_w < 64.0 || disp_h < 64.0 {
            return;
        }

        let mouse = ui.io().mouse_pos;
        if mouse[0].is_finite() && mouse[1].is_finite() && mouse[0] >= 0.0 && mouse[1] >= 0.0 {
            self.last_cursor_client = (mouse[0], mouse[1]);
        }
        let dt = ui.io().delta_time.max(0.0);
        let skins = self.state.skins();
        let native_state = self.menu_bridge.query_native_menu_state();
        let standalone_toggle = self.ui_toggle.load(Ordering::Acquire);

        let (mode, clear_standalone) = resolve_overlay_mode(native_state, standalone_toggle);
        if clear_standalone {
            self.ui_toggle.store(false, Ordering::SeqCst);
        }
        self.cached_mode = mode;

        let is_visible = mode != ActiveOverlayMode::Hidden;
        let is_standalone = mode == ActiveOverlayMode::StandaloneFallback;

        crate::render::set_cursor_unlocked(is_standalone);

        if !is_visible {
            self.was_visible = false;
            self.last_hovered_slot = None;
            self.cached_hit_rects.clear();
            self.pending_nav_actions.clear();
            if matches!(native_state, NativeMenuState::NativeTab { .. }) {
                self.esc_swallow.reset();
            }
            return;
        }

        // Align focus to the currently equipped skin when entering the overlay.
        let just_opened = !self.was_visible;
        if just_opened {
            self.sync_focus_to_equipped(&skins);
            self.pending_nav_actions.clear();
            self.esc_swallow.reset();
        }
        self.was_visible = true;

        let layout = AppearanceLayout::compute(disp_w, disp_h, skins.len(), self.scroll_row);
        self.scroll_row = layout.scroll_row;
        self.cached_hit_rects = layout.panel_hit_rects.clone();

        if self.focused_slot >= layout.total_slots {
            self.focused_slot = layout.total_slots.saturating_sub(1);
        }

        // Process queued keyboard navigation actions across all `0..layout.total_slots` grid cells.
        while let Some(action) = self.pending_nav_actions.pop_front() {
            let _ = self.apply_nav_action(action, &skins, layout.total_slots);
            if is_standalone && !self.ui_toggle.load(Ordering::Acquire) {
                self.cached_mode = ActiveOverlayMode::Hidden;
                self.cached_hit_rects.clear();
                self.was_visible = false;
                self.last_hovered_slot = None;
                return;
            }
        }

        // Mouse-wheel vertical scrolling over the left drawer when `> 8` slots exist.
        if layout.max_scroll_row > 0 && layout.drawer_hit_rect.contains(mouse[0], mouse[1]) {
            let wheel = ui.io().mouse_wheel;
            if wheel > 0.25 {
                self.scroll_row = self.scroll_row.saturating_sub(1);
            } else if wheel < -0.25 {
                self.scroll_row = (self.scroll_row + 1).min(layout.max_scroll_row);
            }
        }

        let layout = if self.scroll_row != layout.scroll_row {
            AppearanceLayout::compute(disp_w, disp_h, skins.len(), self.scroll_row)
        } else {
            layout
        };

        // Update focus on hover across all visible slots (including trailing empty slots) and
        // emit native cursor/confirm SE; suppress hover-change SE on the initial opening frame.
        let hovered_idx = layout.hit_test_slot(mouse[0], mouse[1]);
        let left_clicked = ui.is_mouse_clicked(MouseButton::Left);
        let _ = self.handle_slot_pointer(
            hovered_idx,
            left_clicked,
            &skins,
            layout.total_slots,
            !just_opened,
        );

        // Advance `150ms` W5 `0.68` backdrop cross-fade (`Default` and empty slots resolve to `None`).
        let target_backdrop_part = if self.focused_slot >= 1 {
            skins.get(self.focused_slot - 1).and_then(|skin| {
                self.skin_gpu
                    .get(&skin.part_id)
                    .and_then(|g| g.backdrop)
                    .map(|_| skin.part_id)
            })
        } else {
            None
        };
        self.backdrop_fade.update(target_backdrop_part, dt);

        let equipped_part_id = self
            .state
            .current_hero_id()
            .and_then(|hero_id| self.state.resolve_effective_override(hero_id))
            .map(|ov| ov.part_id);

        let dl = ui.get_foreground_draw_list();

        // 1. Left `MENU_In_bg_07` drawer (`124, 372, 1052, 1660` in 4K).
        self.draw_drawer_background(&dl, layout.drawer_rect);

        // 2. 4x2 icon slot grid.
        for slot in &layout.slots {
            let is_focused = slot.grid_index == self.focused_slot;
            self.draw_slot_cell(&dl, slot, &skins, equipped_part_id, is_focused);
        }

        if layout.max_scroll_row > 0 {
            draw_scroll_indicator(
                &dl,
                layout.grid_rect,
                layout.scroll_row,
                layout.max_scroll_row,
                layout.total_rows,
            );
        }

        // 3. Detail card anchored at `Status_Left = (1200, 444)`.
        self.draw_detail_strip(&dl, &layout, &skins, equipped_part_id);
    }
}

/// 2D grid focus movement across `0..=max_slot` (`GRID_COLS = 4`).
pub fn step_grid_focus(current: usize, max_slot: usize, dx: isize, dy: isize) -> usize {
    if max_slot == 0 {
        return 0;
    }
    let clamped = current.min(max_slot);
    let col = (clamped % GRID_COLS) as isize;
    let row = (clamped / GRID_COLS) as isize;
    let max_row = (max_slot / GRID_COLS) as isize;

    let new_col = (col + dx).clamp(0, (GRID_COLS - 1) as isize);
    let new_row = (row + dy).clamp(0, max_row);
    let candidate = (new_row as usize) * GRID_COLS + (new_col as usize);
    candidate.min(max_slot)
}

// ============================================================================
// Procedural `ImDrawList` Fallbacks (used when retail BC7 atlases are unavailable)
// ============================================================================

/// Feathered deep navy-black detail band approximating `MENU_In_bg_12` (`(10, 14, 26)` at `66%` alpha).
fn draw_procedural_detail_band(dl: &DrawListMut<'_>, band: Rect) {
    let left_feather = band.w * 0.10;
    let right_feather = band.w * 0.10;
    let x_l = band.x + left_feather;
    let x_r = band.right() - right_feather;
    let clear = [10.0 / 255.0, 14.0 / 255.0, 26.0 / 255.0, 0.0];
    let solid = [10.0 / 255.0, 14.0 / 255.0, 26.0 / 255.0, 0.66];

    dl.add_rect_filled_multicolor(
        [band.x, band.y],
        [x_l, band.bottom()],
        clear,
        solid,
        solid,
        clear,
    );
    dl.add_rect_filled_multicolor(
        [x_l, band.y],
        [x_r, band.bottom()],
        solid,
        solid,
        solid,
        solid,
    );
    dl.add_rect_filled_multicolor(
        [x_r, band.y],
        [band.right(), band.bottom()],
        solid,
        clear,
        clear,
        solid,
    );
}

fn draw_procedural_slot_backing(dl: &DrawListMut<'_>, rect: Rect, tint: [f32; 4]) {
    let top_col = [tint[0] * 0.20, tint[1] * 0.20, tint[2] * 0.24, 0.86];
    let bot_col = [tint[0] * 0.08, tint[1] * 0.09, tint[2] * 0.14, 0.90];
    dl.add_rect_filled_multicolor(rect.min(), rect.max(), top_col, top_col, bot_col, bot_col);
}

fn draw_procedural_slot_frame(dl: &DrawListMut<'_>, rect: Rect, border_tint: [f32; 4]) {
    dl.add_rect(rect.min(), rect.max(), border_tint)
        .thickness(1.5)
        .build();
    let inner = rect.inset(2.0, 2.0);
    dl.add_rect(
        inner.min(),
        inner.max(),
        [border_tint[0], border_tint[1], border_tint[2], 0.30],
    )
    .thickness(1.0)
    .build();
}

fn draw_procedural_cursor_frame(dl: &DrawListMut<'_>, rect: Rect) {
    let glow = [0.84, 0.93, 1.0, 0.90];
    let outer = Rect::new(rect.x - 3.0, rect.y - 3.0, rect.w + 6.0, rect.h + 6.0);
    dl.add_rect(outer.min(), outer.max(), [0.70, 0.85, 1.0, 0.36])
        .thickness(1.5)
        .build();

    let arm = rect.w.min(rect.h) * 0.16;
    let corners = [
        (outer.x, outer.y, arm, arm),
        (outer.right(), outer.y, -arm, arm),
        (outer.x, outer.bottom(), arm, -arm),
        (outer.right(), outer.bottom(), -arm, -arm),
    ];
    for (cx, cy, dx, dy) in corners {
        dl.add_line([cx, cy], [cx + dx, cy], glow)
            .thickness(2.0)
            .build();
        dl.add_line([cx, cy], [cx, cy + dy], glow)
            .thickness(2.0)
            .build();
    }
}

fn draw_procedural_equ_mark(dl: &DrawListMut<'_>, rect: Rect) {
    let (cx, cy) = rect.center();
    let rx = rect.w * 0.36;
    let ry = rect.h * 0.40;

    dl.add_line(
        [cx - rx, cy - ry * 0.85],
        [cx + rx, cy + ry * 0.85],
        COL_SILVER_EQU_MARK,
    )
    .thickness(1.6)
    .build();
    dl.add_line(
        [cx + rx, cy - ry * 0.85],
        [cx - rx, cy + ry * 0.85],
        COL_SILVER_EQU_MARK,
    )
    .thickness(1.6)
    .build();

    let top_l = [cx - rx * 0.70, cy - ry * 0.52];
    let top_r = [cx + rx * 0.70, cy - ry * 0.52];
    let mid_r = [cx + rx * 0.60, cy + ry * 0.22];
    let tip = [cx, cy + ry * 0.88];
    let mid_l = [cx - rx * 0.60, cy + ry * 0.22];
    dl.add_triangle(top_l, top_r, tip, [0.08, 0.12, 0.20, 0.90])
        .filled(true)
        .build();
    let pts = [top_l, top_r, mid_r, tip, mid_l, top_l];
    for w in pts.windows(2) {
        dl.add_line(w[0], w[1], COL_SILVER_EQU_MARK)
            .thickness(1.5)
            .build();
    }
}

/// Minimal monochrome veil outline fallback for empty slots when neither `appearance_icon.png`
/// nor `MENU_In_Mark_03` is loaded.
fn draw_minimal_empty_veil_glyph(dl: &DrawListMut<'_>, rect: Rect, col: [f32; 4]) {
    let (cx, cy) = rect.center();
    let rx = rect.w * 0.34;
    let ry = rect.h * 0.42;
    let crown = [cx, cy - ry];
    let sh_l = [cx - rx * 0.80, cy - ry * 0.14];
    let sh_r = [cx + rx * 0.80, cy - ry * 0.14];
    let hem_l = [cx - rx, cy + ry * 0.84];
    let hem_m = [cx, cy + ry];
    let hem_r = [cx + rx, cy + ry * 0.84];
    for seg in [crown, sh_r, hem_r, hem_m, hem_l, sh_l, crown].windows(2) {
        dl.add_line(seg[0], seg[1], col).thickness(1.2).build();
    }
    dl.add_line([cx, cy - ry * 0.42], [cx - rx * 0.32, cy + ry * 0.68], col)
        .thickness(1.0)
        .build();
    dl.add_line([cx, cy - ry * 0.42], [cx + rx * 0.32, cy + ry * 0.68], col)
        .thickness(1.0)
        .build();
}

/// Concentric antique-silver filigree fallback when `MENU_In_Mark_05` and skin PNGs are absent.
fn draw_restrained_silver_filigree(dl: &DrawListMut<'_>, rect: Rect) {
    let (cx, cy) = rect.center();
    let r = rect.w.min(rect.h) * 0.24;
    let outer_col = [0.80, 0.84, 0.92, 0.58];
    let inner_col = [0.76, 0.80, 0.88, 0.36];
    dl.add_circle([cx, cy], r, outer_col)
        .thickness(1.2)
        .num_segments(32)
        .build();
    dl.add_circle([cx, cy], r * 0.62, inner_col)
        .thickness(1.0)
        .num_segments(24)
        .build();
}

fn draw_procedural_tassel_frame(
    dl: &DrawListMut<'_>,
    tassel: Rect,
    avatar_clip: Rect,
    accent: [f32; 4],
) {
    dl.add_rect_filled_multicolor(
        avatar_clip.min(),
        avatar_clip.max(),
        [accent[0] * 0.18, accent[1] * 0.16, accent[2] * 0.14, 0.88],
        [accent[0] * 0.18, accent[1] * 0.16, accent[2] * 0.14, 0.88],
        [0.04, 0.06, 0.11, 0.92],
        [0.04, 0.06, 0.11, 0.92],
    );

    let tail_y = avatar_clip.y + 3.0;
    let tail_h = avatar_clip.h * 0.12;
    dl.add_rect_filled_multicolor(
        [avatar_clip.right(), tail_y],
        [tassel.right(), tail_y + tail_h],
        [accent[0], accent[1], accent[2], 0.36],
        [accent[0], accent[1], accent[2], 0.0],
        [accent[0], accent[1], accent[2], 0.0],
        [accent[0], accent[1], accent[2], 0.28],
    );
}

fn draw_procedural_hairline(dl: &DrawListMut<'_>, x0: f32, x1: f32, y: f32) {
    let mid = (x0 + x1) * 0.5;
    dl.add_rect_filled_multicolor(
        [x0, y - 0.75],
        [mid, y + 0.75],
        [0.62, 0.78, 0.96, 0.28],
        [0.78, 0.90, 1.00, 0.78],
        [0.78, 0.90, 1.00, 0.78],
        [0.62, 0.78, 0.96, 0.28],
    );
    dl.add_rect_filled_multicolor(
        [mid, y - 0.75],
        [x1, y + 0.75],
        [0.78, 0.90, 1.00, 0.78],
        [0.62, 0.78, 0.96, 0.0],
        [0.62, 0.78, 0.96, 0.0],
        [0.78, 0.90, 1.00, 0.78],
    );
}

fn draw_scroll_indicator(
    dl: &DrawListMut<'_>,
    grid: Rect,
    scroll_row: usize,
    max_scroll_row: usize,
    total_rows: usize,
) {
    let rail_x = grid.right() + 7.0;
    let rail_w = 2.5;
    dl.add_rect(
        [rail_x, grid.y],
        [rail_x + rail_w, grid.bottom()],
        [0.45, 0.58, 0.78, 0.20],
    )
    .filled(true)
    .rounding(1.2)
    .build();

    let frac_h = (MIN_VISIBLE_ROWS as f32 / total_rows.max(1) as f32).clamp(0.18, 1.0);
    let thumb_h = grid.h * frac_h;
    let t = if max_scroll_row == 0 {
        0.0
    } else {
        scroll_row as f32 / max_scroll_row as f32
    };
    let thumb_y = grid.y + (grid.h - thumb_h) * t;
    dl.add_rect(
        [rail_x, thumb_y],
        [rail_x + rail_w, thumb_y + thumb_h],
        [0.74, 0.86, 1.0, 0.68],
    )
    .filled(true)
    .rounding(1.2)
    .build();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets::font_gfx::load_font_chain;
    use crate::discovery::{SkinFeelConfig, SkinRarity};
    use std::path::PathBuf;

    fn sample_skin(part_id: u16) -> SkinEntry {
        SkinEntry {
            id: format!("skin_{part_id}"),
            part_id,
            name: "Leva".to_string(),
            name_zh: Some("莱娅".to_string()),
            package_dir: PathBuf::from("."),
            icon_path: None,
            portrait_path: None,
            backdrop_path: None,
            origin_logo_path: None,
            hide_vanilla_head: false,
            rarity: SkinRarity::Gold,
            feel: SkinFeelConfig::default(),
        }
    }

    #[test]
    fn test_appearance_overlay_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<AppearanceOverlay>();
    }

    #[test]
    fn test_slot_rarity_assignment() {
        let k = 2;
        assert_eq!(classify_slot_visual(0, k), SlotVisual::DefaultRed);
        assert_eq!(classify_slot_visual(1, k), SlotVisual::CustomGold);
        assert_eq!(classify_slot_visual(2, k), SlotVisual::CustomGold);
        assert_eq!(classify_slot_visual(3, k), SlotVisual::EmptyWeaponGlass);
        assert_eq!(classify_slot_visual(7, k), SlotVisual::EmptyWeaponGlass);

        assert_eq!(classify_slot_visual(0, 0), SlotVisual::DefaultRed);
        assert_eq!(classify_slot_visual(1, 0), SlotVisual::EmptyWeaponGlass);
    }

    #[test]
    fn test_backdrop_fade_state_transitions() {
        let mut fade = BackdropFadeState::new();
        assert_eq!(fade.current_part_id, None);
        assert_eq!(fade.current_alpha, 0.0);

        for _ in 0..5 {
            fade.update(Some(4045), 0.015);
        }
        assert_eq!(fade.current_part_id, Some(4045));
        assert!((fade.current_alpha - BACKDROP_TARGET_ALPHA * 0.5).abs() < 1e-3);

        for _ in 0..5 {
            fade.update(Some(4045), 0.015);
        }
        assert!((fade.current_alpha - BACKDROP_TARGET_ALPHA).abs() < 1e-4);
        fade.update(Some(4045), 0.100);
        assert!((fade.current_alpha - BACKDROP_TARGET_ALPHA).abs() < 1e-5);

        fade.update(Some(4102), 0.075);
        assert_eq!(fade.current_part_id, Some(4102));
        assert_eq!(fade.outgoing_part_id, Some(4045));
        assert!((fade.current_alpha - 0.34).abs() < 1e-3);
        assert!((fade.outgoing_alpha - 0.34).abs() < 1e-3);

        fade.update(Some(4102), 0.075);
        assert!((fade.current_alpha - BACKDROP_TARGET_ALPHA).abs() < 1e-4);
        assert_eq!(fade.outgoing_part_id, None);
        assert_eq!(fade.outgoing_alpha, 0.0);

        fade.update(None, 0.075);
        assert_eq!(fade.current_part_id, None);
        assert_eq!(fade.current_alpha, 0.0);
        assert_eq!(fade.outgoing_part_id, Some(4102));
        assert!((fade.outgoing_alpha - 0.34).abs() < 1e-3);

        fade.update(None, 0.075);
        assert_eq!(fade.current_part_id, None);
        assert_eq!(fade.outgoing_part_id, None);
        assert_eq!(fade.max_active_alpha(), 0.0);
    }

    #[test]
    fn test_step_grid_focus_navigates_full_grid_including_empty_slots() {
        // 4x2 padded grid (`total_slots = 8`, `max_slot = 7`):
        // Row 0: [0, 1, 2, 3], Row 1: [4, 5, 6, 7].
        assert_eq!(step_grid_focus(0, 7, 1, 0), 1);
        assert_eq!(step_grid_focus(1, 7, 1, 0), 2); // moves into empty slot 2
        assert_eq!(step_grid_focus(2, 7, 1, 0), 3);
        assert_eq!(step_grid_focus(3, 7, 0, 1), 7); // moves down into empty slot 7
        assert_eq!(step_grid_focus(7, 7, 1, 0), 7);
        assert_eq!(step_grid_focus(7, 7, -1, 0), 6);
        assert_eq!(step_grid_focus(6, 7, 0, -1), 2);
        assert_eq!(step_grid_focus(0, 7, -1, 0), 0);
    }

    #[test]
    fn test_empty_slot_focus_and_confirm_leaves_wardrobe_state_unchanged() {
        let skins = vec![sample_skin(4045)];
        let state_path = std::env::temp_dir().join(format!(
            "hortus_empty_slot_test_{}.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&state_path);
        let state = Arc::new(WardrobeState::new(skins.clone(), state_path.clone()));
        state.set_current_hero_id(8);
        let rev_after_equip = state.select_skin(8, Some(4045));
        assert_eq!(state.selected_part_id(8), Some(4045));

        let preloaded = PreloadedUiAssets {
            vanilla_bundle: None,
            glyph_atlas: load_font_chain(None, ResolvedLang::Zh),
            appearance_icon: None,
            default_icon: None,
            skin_images: Vec::new(),
        };
        let mut overlay = AppearanceOverlay::new(
            Arc::clone(&state),
            Arc::new(AtomicBool::new(false)),
            ResolvedLang::Zh,
            MenuBridge::disabled(),
            preloaded,
        );
        overlay.prewarm_glyph_atlas();

        // Navigate across the full 4x2 grid (total_slots = 8) onto empty slots 2 and 6.
        overlay.focused_slot = 1;
        assert_eq!(
            overlay.apply_nav_action(PanelNavAction::MoveRight, &skins, 8),
            Some(MenuSeTrigger::Hover)
        );
        assert_eq!(overlay.focused_slot, 2);
        assert_eq!(
            classify_slot_visual(overlay.focused_slot, skins.len()),
            SlotVisual::EmptyWeaponGlass
        );
        assert_eq!(
            overlay.apply_nav_action(PanelNavAction::MoveDown, &skins, 8),
            Some(MenuSeTrigger::Hover)
        );
        assert_eq!(overlay.focused_slot, 6);
        // Moving against a grid boundary without changing focus emits no SE.
        assert_eq!(
            overlay.apply_nav_action(PanelNavAction::MoveDown, &skins, 8),
            None
        );

        // Confirm (Enter / F) and direct click on empty slots must stay silent and not mutate WardrobeState.
        assert_eq!(
            overlay.apply_nav_action(PanelNavAction::Confirm, &skins, 8),
            None
        );
        assert!(!overlay.equip_slot_index(6, &skins));
        assert!(!overlay.equip_slot_index(2, &skins));
        assert_eq!(
            overlay.handle_slot_pointer(Some(6), true, &skins, 8, true),
            None
        );
        assert_eq!(state.selected_part_id(8), Some(4045));
        assert_eq!(state.revision(), rev_after_equip);

        // First-frame opening pointer over another slot suppresses initial hover SE.
        overlay.focused_slot = 1;
        overlay.last_hovered_slot = None;
        assert_eq!(
            overlay.handle_slot_pointer(Some(3), false, &skins, 8, false),
            None
        );
        assert_eq!(overlay.focused_slot, 1);

        // Subsequent mouse movement into another slot (including an empty slot) triggers Hover SE once.
        assert_eq!(
            overlay.handle_slot_pointer(Some(4), false, &skins, 8, true),
            Some(MenuSeTrigger::Hover)
        );
        assert_eq!(overlay.focused_slot, 4);
        assert_eq!(
            overlay.handle_slot_pointer(Some(4), false, &skins, 8, true),
            None
        );

        // Hovering and clicking Slot 1 (custom skin) triggers Equip SE.
        assert_eq!(
            overlay.handle_slot_pointer(Some(1), true, &skins, 8, true),
            Some(MenuSeTrigger::Equip)
        );
        assert_eq!(overlay.focused_slot, 1);

        // ResetVanilla (`R`) resets to Default and triggers Equip SE.
        assert_eq!(
            overlay.apply_nav_action(PanelNavAction::ResetVanilla, &skins, 8),
            Some(MenuSeTrigger::Equip)
        );
        assert_eq!(overlay.focused_slot, 0);
        assert_eq!(state.selected_part_id(8), None);
        assert!(state.revision() > rev_after_equip);

        // Confirm on Slot 0 (Default) also triggers Equip SE cleanly.
        assert_eq!(
            overlay.apply_nav_action(PanelNavAction::Confirm, &skins, 8),
            Some(MenuSeTrigger::Equip)
        );

        // Confirm localized empty-slot strings match EN/ZH specifications.
        assert_eq!(Strings::for_lang(ResolvedLang::En).empty_slot, "Empty");
        assert_eq!(Strings::for_lang(ResolvedLang::Zh).empty_slot, "空");

        let _ = std::fs::remove_file(&state_path);
    }

    #[test]
    fn test_compute_alpha_trim_bounds_trims_margins_and_handles_transparent() {
        // 10x8 canvas with opaque block at x=2..=6 (w=5), y=1..=5 (h=5) and a faint alpha=7 pixel outside.
        let (w, h) = (10u32, 8u32);
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        rgba[3] = 7; // below threshold 8 -> ignored
        for y in 1..=5 {
            for x in 2..=6 {
                let idx = ((y * w + x) * 4) as usize;
                rgba[idx] = 255;
                rgba[idx + 1] = 255;
                rgba[idx + 2] = 255;
                rgba[idx + 3] = 180;
            }
        }
        let b = compute_alpha_trim_bounds(&rgba, w, h, BACKDROP_ALPHA_TRIM_THRESHOLD);
        assert!((b.u0 - 0.2).abs() < 1e-6);
        assert!((b.u1 - 0.7).abs() < 1e-6);
        assert!((b.v0 - 0.125).abs() < 1e-6);
        assert!((b.v1 - 0.75).abs() < 1e-6);
        assert!((b.trim_w - 5.0).abs() < 1e-6);
        assert!((b.trim_h - 5.0).abs() < 1e-6);

        // Fully transparent image falls back to full UV bounds and original dimensions.
        let empty = vec![0u8; (w * h * 4) as usize];
        let fb = compute_alpha_trim_bounds(&empty, w, h, BACKDROP_ALPHA_TRIM_THRESHOLD);
        assert_eq!(
            fb,
            AlphaTrimBounds {
                u0: 0.0,
                v0: 0.0,
                u1: 1.0,
                v1: 1.0,
                trim_w: 10.0,
                trim_h: 8.0,
            }
        );
    }

    #[test]
    fn test_esc_swallow_closes_immediately_and_swallows_matching_keyup() {
        let mut esc = EscSwallowState::default();

        assert_eq!(
            esc.process_message(WM_KEYDOWN, VK_ESCAPE_CODE, true, false, false, false),
            (true, true)
        );
        assert!(esc.swallow_next_esc_up);
        assert_eq!(
            esc.process_message(WM_CHAR, VK_ESCAPE_CODE, false, false, false, false),
            (true, false)
        );
        assert_eq!(
            esc.process_message(WM_KEYDOWN, VK_ESCAPE_CODE, false, false, false, false),
            (true, false)
        );
        assert_eq!(
            esc.process_message(WM_KEYDOWN, b'W' as u16, false, false, false, false),
            (false, false)
        );
        assert_eq!(
            esc.process_message(WM_KEYUP, VK_ESCAPE_CODE, false, false, false, false),
            (true, false)
        );
        assert!(!esc.swallow_next_esc_up);
        assert_eq!(
            esc.process_message(WM_KEYDOWN, VK_ESCAPE_CODE, false, false, false, false),
            (false, false)
        );

        assert_eq!(
            esc.process_message(WM_KEYDOWN, VK_Q_CODE, true, false, false, false),
            (true, true)
        );
        assert!(esc.swallow_next_q_up);
        assert_eq!(
            esc.process_message(WM_KEYUP, VK_Q_CODE, false, false, false, false),
            (true, false)
        );
        assert!(!esc.swallow_next_q_up);

        assert_eq!(
            esc.process_message(WM_KEYDOWN, VK_ESCAPE_CODE, true, false, false, false),
            (true, true)
        );
        assert_eq!(
            esc.process_message(WM_KILLFOCUS, 0, false, false, false, false),
            (false, false)
        );
        assert!(!esc.swallow_next_esc_up);
    }

    #[test]
    fn test_resolve_overlay_mode_native_main_dialog_vs_standalone() {
        assert_eq!(
            resolve_overlay_mode(NativeMenuState::Closed, false),
            (ActiveOverlayMode::Hidden, false)
        );
        assert_eq!(
            resolve_overlay_mode(NativeMenuState::Closed, true),
            (ActiveOverlayMode::StandaloneFallback, false)
        );

        let equip = NativeMenuState::NativeTab {
            tab_id: 1,
            index: 0,
            total_tabs: 6,
        };
        assert_eq!(
            resolve_overlay_mode(equip, false),
            (ActiveOverlayMode::Hidden, false)
        );
        assert_eq!(
            resolve_overlay_mode(equip, true),
            (ActiveOverlayMode::Hidden, true)
        );

        let app_tab = NativeMenuState::AppearanceTabActive {
            index: 5,
            total_tabs: 6,
        };
        assert_eq!(
            resolve_overlay_mode(app_tab, false),
            (ActiveOverlayMode::NativeAppearanceTab, false)
        );
        assert_eq!(
            resolve_overlay_mode(app_tab, true),
            (ActiveOverlayMode::NativeAppearanceTab, true)
        );
    }

    #[test]
    fn test_resolve_plugin_icon_path_priority_and_fallbacks() {
        let root = std::env::temp_dir().join(format!(
            "hortus_icon_resolve_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);

        let dll_dir = root.join("dll_host");
        let companion_dir = dll_dir.join(crate::COMPANION_SUBDIR);
        let mods_root = root.join("mods");
        let skin_dir = mods_root.join("Leva");
        let sibling_companion = mods_root.join("Hortus_deSart").join(crate::COMPANION_SUBDIR);

        std::fs::create_dir_all(&companion_dir).unwrap();
        std::fs::create_dir_all(&skin_dir).unwrap();
        std::fs::create_dir_all(&sibling_companion).unwrap();

        let mut skin = sample_skin(4045);
        skin.package_dir = skin_dir.clone();
        let skins = vec![skin];

        assert_eq!(
            resolve_plugin_icon_path(&dll_dir, &skins, "default_icon.png"),
            None
        );

        let p_sibling = sibling_companion.join("default_icon.png");
        std::fs::write(&p_sibling, b"png").unwrap();
        assert_eq!(
            resolve_plugin_icon_path(&dll_dir, &skins, "default_icon.png"),
            Some(p_sibling)
        );

        let p_skin = skin_dir.join("default_icon.png");
        std::fs::write(&p_skin, b"png").unwrap();
        assert_eq!(
            resolve_plugin_icon_path(&dll_dir, &skins, "default_icon.png"),
            Some(p_skin)
        );

        let p_companion = companion_dir.join("default_icon.png");
        std::fs::write(&p_companion, b"png").unwrap();
        assert_eq!(
            resolve_plugin_icon_path(&dll_dir, &skins, "default_icon.png"),
            Some(p_companion)
        );

        let p_direct = dll_dir.join("default_icon.png");
        std::fs::write(&p_direct, b"png").unwrap();
        assert_eq!(
            resolve_plugin_icon_path(&dll_dir, &skins, "default_icon.png"),
            Some(p_direct)
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}

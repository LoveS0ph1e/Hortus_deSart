//! Resolution-independent layout geometry for the Hortus deSart `Appearance` overlay.
//!
//! Coordinates follow Nightreign's centered 16:9 4K (`3840x2160`) Scaleform stage across
//! `16:9`, `16:10`, and `21:9` viewports using stage-relative metrics from
//! `/menu/02_013_Equip.gfx`, `/menu/01_121_ItemSummary_Weapon.gfx`, and
//! `/menu/02_000_IngameTop.gfx`:
//! ```text
//! scale    = (vw / 3840.0).min(vh / 2160.0)
//! origin_x = (vw - 3840.0 * scale) * 0.5
//! origin_y = (vh - 2160.0 * scale) * 0.5
//! ```
//! - Left `MENU_In_bg_07` (`1052x1660`): placed at `(124, 372, 1052, 1660)` so its 71px top glow
//!   feather places the crisp top edge at `y = 444.0`, aligned with `02_000_IngameTop`. The
//!   interactive hit rect is clamped to `y >= 444.0` so native top-bar clicks reach `CS::MainDialog`.
//! - 4-column x 2-row slot grid (`GRID_COLS = 4`, `MIN_VISIBLE_ROWS = 2`, scrollable when `> 8`
//!   skins): slot size `184x208`, origin `(212, 528)`, gaps `28x28`, inner portrait clip
//!   `(2..182, 2..206)`, `MENU_EquMark` at `(8, 8, 40, 42)`, and `MENU_In_Cursor_01` (`222x246`)
//!   at offset `(-20, -20)`.
//! - Detail card anchored at `Status_Left = (1200, 444)`:
//!   - Left rarity frame (`MENU_In_RaritySlot_*`, `392x356`) at `(1200, 444)` with inner portrait
//!     clip `(3..242, 79..353)` landing at `(1203..1442, 523..797)`.
//!   - Recessed horizontal detail band (`MENU_In_bg_12`, `1236..2420, 552..826`) and optional
//!     rarity glow (`MENU_In_bg_13`, `1240..2420, 552..826`), bounded by `MENU_In_Line_02`
//!     (`1236..2420, 552..612`) and `MENU_In_Line_00` (`1260..2400, 820..832`).
//!   - Text and `origin_logo.png` occupy `1460..1920`, while optional `backdrop.png` occupies
//!     `1970..2410, 444..826` bottom-anchored and clipped at `y = 826.0`.

/// Native 4K 16:9 authoring stage dimensions for Nightreign Scaleform & `SB_In_Game_0/1` assets.
pub const REF_VIEWPORT_W: f32 = 3840.0;
pub const REF_VIEWPORT_H: f32 = 2160.0;

/// Number of columns in the left equipment-style slot grid (`02_013_Equip.gfx`).
pub const GRID_COLS: usize = 4;
/// Minimum visible rows in the slot grid (2 rows = 8 slots; scrolls vertically when > 8 skins).
pub const MIN_VISIBLE_ROWS: usize = 2;
/// Minimum visible slots (`4 * 2 = 8`).
pub const MIN_VISIBLE_SLOTS: usize = GRID_COLS * MIN_VISIBLE_ROWS;

/// 4K stage coordinates for the left `MENU_In_bg_07` drawer.
/// The sprite includes a 71px top glow feather so its crisp top edge lands at `372 + 72 = 444.0`.
pub const DRAWER_4K_X: f32 = 124.0;
pub const DRAWER_4K_Y: f32 = 372.0;
pub const DRAWER_4K_W: f32 = 1052.0;
pub const DRAWER_4K_H: f32 = 1660.0;

/// 4K bottom hairline Y of `CS::MainDialog`'s top tab bar (`02_000_IngameTop`).
/// Hit-test rects are clamped to `y >= NATIVE_TOP_BAR_BOTTOM_4K` so top-bar clicks pass through.
pub const NATIVE_TOP_BAR_BOTTOM_4K: f32 = 444.0;

/// `02_013_Equip.gfx` `BackItemList`/`ItemList` 4K slot metrics (`col X = 212, 424, 636, 848`, `row Y = 528, 764`).
pub const SLOT_REF_W: f32 = 184.0;
pub const SLOT_REF_H: f32 = 208.0;
pub const SLOT_GAP_X_REF: f32 = 28.0;
pub const SLOT_GAP_Y_REF: f32 = 28.0;
pub const GRID_4K_X: f32 = 212.0;
pub const GRID_4K_Y: f32 = 528.0;

/// Slot inner clip rect `(x = 2..182, y = 2..206)` inside `184x208`.
pub const SLOT_INNER_X0_RATIO: f32 = 2.0 / SLOT_REF_W;
pub const SLOT_INNER_Y0_RATIO: f32 = 2.0 / SLOT_REF_H;
pub const SLOT_INNER_W_RATIO: f32 = 180.0 / SLOT_REF_W;
pub const SLOT_INNER_H_RATIO: f32 = 204.0 / SLOT_REF_H;

/// `MENU_EquMark` (`40x42`) placement at `(8, 8)` inside `184x208`.
pub const SLOT_EQU_X_RATIO: f32 = 8.0 / SLOT_REF_W;
pub const SLOT_EQU_Y_RATIO: f32 = 8.0 / SLOT_REF_H;
pub const SLOT_EQU_W_RATIO: f32 = 40.0 / SLOT_REF_W;
pub const SLOT_EQU_H_RATIO: f32 = 42.0 / SLOT_REF_H;

/// `02_013_Equip.gfx` `MENU_In_Cursor_01.png` (`222x246`) offset `(-20, -20)` over a `184x208` slot.
pub const SLOT_CURSOR_OFFSET_X_4K: f32 = -20.0;
pub const SLOT_CURSOR_OFFSET_Y_4K: f32 = -20.0;
pub const SLOT_CURSOR_REF_W: f32 = 222.0;
pub const SLOT_CURSOR_REF_H: f32 = 246.0;

/// `02_013_Equip.gfx` `Status_Left` anchor for the detail card rarity frame (`392x356`).
pub const TASSEL_4K_X: f32 = 1200.0;
pub const TASSEL_4K_Y: f32 = 444.0;
pub const TASSEL_REF_W: f32 = 392.0;
pub const TASSEL_REF_H: f32 = 356.0;

/// Rarity frame inner clip rect `(x = 3..242, y = 79..353)` (`239x274`) inside `392x356`.
/// At `Status_Left = (1200, 444)`, this lands at 4K `(1203..1442, 523..797)`.
pub const TASSEL_INNER_X0_RATIO: f32 = 3.0 / TASSEL_REF_W;
pub const TASSEL_INNER_Y0_RATIO: f32 = 79.0 / TASSEL_REF_H;
pub const TASSEL_INNER_W_RATIO: f32 = 239.0 / TASSEL_REF_W;
pub const TASSEL_INNER_H_RATIO: f32 = 274.0 / TASSEL_REF_H;

/// `01_121_ItemSummary_Weapon.gfx` hairline drops relative to `Status_Left` (`y = 444.0`):
/// - Top luminous hairline (`MENU_In_Line_02`): `+108.0` -> `y = 552.0` (`+29` below inner top `523.0`).
/// - Bottom hairline (`MENU_In_Line_00` center): `+382.0` -> `y = 826.0` (`+29` below inner bottom `797.0`).
pub const DETAIL_TOP_LINE_DROP_4K: f32 = 108.0;
pub const DETAIL_BOTTOM_LINE_DROP_4K: f32 = 382.0;
pub const FOCUS_LINE_TOP_RATIO: f32 = DETAIL_TOP_LINE_DROP_4K / TASSEL_REF_H;
pub const FOCUS_LINE_BOTTOM_RATIO: f32 = DETAIL_BOTTOM_LINE_DROP_4K / TASSEL_REF_H;

/// `01_121_ItemSummary_Weapon.gfx` horizontal spans in 4K stage coordinates:
/// - `MENU_In_bg_12` and `MENU_In_Line_02`: `1236.0..2420.0` (`w = 1184.0`).
/// - `MENU_In_bg_13` rarity glow: `1240.0..2420.0` (`w = 1180.0`).
/// - `MENU_In_Line_00` bottom hairline: `1260.0..2400.0` (`w = 1140.0`).
/// - Skin title and `origin_logo.png` content column: `1460.0..1920.0` (`w = 460.0`).
pub const INFO_BAND_4K_X0: f32 = 1236.0;
pub const INFO_BAND_4K_X1: f32 = 2420.0;
pub const INFO_RARITY_GLOW_4K_X0: f32 = 1240.0;
pub const INFO_BAND_BOTTOM_LINE_4K_X0: f32 = 1260.0;
pub const INFO_BAND_BOTTOM_LINE_4K_X1: f32 = 2400.0;
pub const INFO_CONTENT_4K_X0: f32 = 1460.0;
pub const INFO_CONTENT_4K_X1: f32 = 1920.0;

/// Right-shoulder 4K canvas for optional `backdrop.png` (`1970..2410, 444..826`),
/// top-aligned with `TASSEL_4K_Y` and bottom-anchored on `y = 826.0`.
pub const BACKDROP_4K_X: f32 = 1970.0;
pub const BACKDROP_4K_Y: f32 = TASSEL_4K_Y;
pub const BACKDROP_4K_W: f32 = 440.0;
pub const BACKDROP_4K_BOTTOM_Y: f32 = TASSEL_4K_Y + DETAIL_BOTTOM_LINE_DROP_4K;

/// Vertical breathing room inside the detail band (`552..826`).
pub const FOCUS_BAND_BREATHING_RATIO: f32 = 0.17;

/// Axis-aligned 2D rectangle in screen pixel coordinates (`+X` right, `+Y` down).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    #[inline]
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    #[inline]
    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    #[inline]
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }

    #[inline]
    pub fn center(&self) -> (f32, f32) {
        (self.x + self.w * 0.5, self.y + self.h * 0.5)
    }

    #[inline]
    pub fn min(&self) -> [f32; 2] {
        [self.x, self.y]
    }

    #[inline]
    pub fn max(&self) -> [f32; 2] {
        [self.x + self.w, self.y + self.h]
    }

    #[inline]
    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.right() && py >= self.y && py <= self.bottom()
    }

    #[inline]
    pub fn inset(&self, dx: f32, dy: f32) -> Self {
        Self {
            x: self.x + dx,
            y: self.y + dy,
            w: (self.w - 2.0 * dx).max(0.0),
            h: (self.h - 2.0 * dy).max(0.0),
        }
    }
}

/// Centered 16:9 4K Scaleform stage transform matching Nightreign's native UI across aspect ratios.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StageTransform {
    pub scale: f32,
    pub origin_x: f32,
    pub origin_y: f32,
}

impl StageTransform {
    #[inline]
    pub fn from_viewport(vw: f32, vh: f32) -> Self {
        let scale = (vw / REF_VIEWPORT_W).min(vh / REF_VIEWPORT_H);
        let origin_x = (vw - REF_VIEWPORT_W * scale) * 0.5;
        let origin_y = (vh - REF_VIEWPORT_H * scale) * 0.5;
        Self {
            scale,
            origin_x,
            origin_y,
        }
    }

    #[inline]
    pub fn x(&self, x_4k: f32) -> f32 {
        self.origin_x + x_4k * self.scale
    }

    #[inline]
    pub fn y(&self, y_4k: f32) -> f32 {
        self.origin_y + y_4k * self.scale
    }

    #[inline]
    pub fn rect_4k(&self, x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect::new(
            self.origin_x + x * self.scale,
            self.origin_y + y * self.scale,
            w * self.scale,
            h * self.scale,
        )
    }
}

/// Layout geometry for a single visible slot cell in the 4-column x 2-row left grid.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SlotLayout {
    /// Logical grid index (`0` = Default, `1..=K` = custom skins, `>K` = empty slot).
    pub grid_index: usize,
    /// Visible row index (`0..MIN_VISIBLE_ROWS`).
    pub visible_row: usize,
    /// Column index (`0..GRID_COLS`).
    pub visible_col: usize,
    /// Outer `184x208 * scale` slot frame rect.
    pub outer_rect: Rect,
    /// Inner clip rect `(2..182, 2..206)` for portrait/icon rendering.
    pub inner_clip_rect: Rect,
    /// Top-left `(8, 8)` rect for the `MENU_EquMark` shield emblem (`40x42 * scale`).
    pub equ_mark_rect: Rect,
    /// `MENU_In_Cursor_01` (`222x246 * scale`) selection highlight rect at offset `(-20, -20)`.
    pub cursor_rect: Rect,
}

/// Layout geometry for the detail card anchored at `Status_Left = (1200, 444)`
/// with recessed top (`552`) and bottom (`826`) hairlines.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DetailStripLayout {
    /// Left rarity frame (`MENU_In_RaritySlot_*`, `392x356 * scale` at 4K `1200, 444`).
    pub tassel_rect: Rect,
    /// Inner clip rect `(3..242, 79..353)` (`239x274 * scale`, 4K `1203..1442, 523..797`).
    pub avatar_clip_rect: Rect,
    /// Recessed horizontal detail band (`MENU_In_bg_12`, 4K `1236..2420, 552..826`).
    pub info_band_rect: Rect,
    /// Subtle rarity splash rect (`MENU_In_bg_13`, 4K `1240..2420, 552..826`).
    pub rarity_glow_rect: Rect,
    /// Top luminous hairline sprite rect (`MENU_In_Line_02`, 4K `1236..2420, 552..612`).
    pub top_glow_line_rect: Rect,
    /// Bottom hairline rect (`MENU_In_Line_00`, 4K `1260..2400, 820..832`).
    pub bottom_line_rect: Rect,
    /// Hit-test rect covering the detail card (`1200..2420`, `y >= 444`).
    pub hit_rect: Rect,
    /// Y coordinate of the top luminous hairline (`tassel.y + 108 * scale` = 4K `552.0`).
    pub top_line_y: f32,
    /// Y coordinate of the bottom hairline center (`tassel.y + 382 * scale` = 4K `826.0`).
    pub bottom_line_y: f32,
    /// Visual height of `MENU_In_Line_00` (`12 * scale`).
    pub line_thickness: f32,
    /// Row 1 rect (`4K x = 1460..1920`): skin title and optional `MENU_EquMark`.
    pub name_row_rect: Rect,
    /// Row 2 rect (`4K x = 1460..1920`): left-aligned `origin_logo.png`.
    pub logo_row_rect: Rect,
    /// Side length of the `MENU_EquMark` shield emblem displayed beside the skin name.
    pub equ_mark_size: f32,
}

/// Complete computed geometry for one frame of the `Appearance` overlay.
#[derive(Debug, Clone, PartialEq)]
pub struct AppearanceLayout {
    pub viewport_w: f32,
    pub viewport_h: f32,
    /// Centered 16:9 4K stage transform (`scale`, `origin_x`, `origin_y`).
    pub stage: StageTransform,
    /// Bottom Y of `CS::MainDialog`'s top tab bar (`origin_y + 444 * scale`).
    pub native_top_bar_bottom: f32,
    /// Left `MENU_In_bg_07` draw rect (`rect_4k(124, 372, 1052, 1660)`, including top feather).
    pub drawer_rect: Rect,
    /// Interactive left drawer hit rect clamped to `y >= 444` below the top tab bar.
    pub drawer_hit_rect: Rect,
    /// Bounding box of the 4-column x 2-row visible slot grid (`origin (212, 528)` in 4K).
    pub grid_rect: Rect,
    /// Visible slot cells (padded to at least `2 rows x 4 cols = 8` slots).
    pub slots: Vec<SlotLayout>,
    /// Total logical slots across all rows (rounded up to multiples of 4, `>= 8`).
    pub total_slots: usize,
    /// Total logical rows (`>= 2`).
    pub total_rows: usize,
    /// Clamped top visible row index.
    pub scroll_row: usize,
    /// Maximum valid `scroll_row` (`total_rows.saturating_sub(MIN_VISIBLE_ROWS)`).
    pub max_scroll_row: usize,
    /// Right-shoulder `backdrop.png` canvas (`rect_4k(1970, 444, 440, 382)`),
    /// top-aligned with `Status_Left` (`y = 444`) and bottom-anchored at `bottom_line_y = 826`.
    pub backdrop_rect: Rect,
    /// Detail card anchored at `Status_Left = (1200, 444)`.
    pub detail: DetailStripLayout,
    /// Hit-test rects (`[drawer_hit_rect, detail.hit_rect]`, clamped to `y >= 444`).
    pub panel_hit_rects: Vec<Rect>,
}

impl AppearanceLayout {
    /// Computes centered-16:9 4K layout geometry for any viewport resolution.
    ///
    /// `skin_count` is the number of discovered custom skins (excluding slot 0 `Default`).
    /// `scroll_row` is clamped to `0..=max_scroll_row`.
    pub fn compute(
        viewport_w: f32,
        viewport_h: f32,
        skin_count: usize,
        scroll_row: usize,
    ) -> Self {
        let vw = viewport_w.max(320.0);
        let vh = viewport_h.max(240.0);
        let stage = StageTransform::from_viewport(vw, vh);
        let scale = stage.scale;

        let native_top_bar_bottom = stage.y(NATIVE_TOP_BAR_BOTTOM_4K);

        // 1. Left `MENU_In_bg_07` drawer (`124, 372, 1052, 1660` in 4K).
        //    Hit rect starts at `y = 444` so the 71px top glow feather does not intercept top-bar clicks.
        let drawer_rect = stage.rect_4k(DRAWER_4K_X, DRAWER_4K_Y, DRAWER_4K_W, DRAWER_4K_H);
        let drawer_hit_rect = Rect::new(
            drawer_rect.x,
            native_top_bar_bottom,
            drawer_rect.w,
            (drawer_rect.bottom() - native_top_bar_bottom).max(0.0),
        );

        // 2. 4-column x 2-visible-row slot grid (`02_013_Equip.gfx` metrics).
        let occupied_entries = 1usize.saturating_add(skin_count);
        let total_rows = ((occupied_entries.max(MIN_VISIBLE_SLOTS)) + GRID_COLS - 1) / GRID_COLS;
        let total_slots = total_rows * GRID_COLS;
        let max_scroll_row = total_rows.saturating_sub(MIN_VISIBLE_ROWS);
        let clamped_scroll = scroll_row.min(max_scroll_row);

        let slot_w = SLOT_REF_W * scale;
        let slot_h = SLOT_REF_H * scale;
        let gap_x = SLOT_GAP_X_REF * scale;
        let gap_y = SLOT_GAP_Y_REF * scale;

        let grid_x = stage.x(GRID_4K_X);
        let grid_y = stage.y(GRID_4K_Y);
        let grid_w = slot_w * GRID_COLS as f32 + gap_x * (GRID_COLS as f32 - 1.0);
        let grid_h =
            slot_h * MIN_VISIBLE_ROWS as f32 + gap_y * (MIN_VISIBLE_ROWS as f32 - 1.0);
        let grid_rect = Rect::new(grid_x, grid_y, grid_w, grid_h);

        let mut slots = Vec::with_capacity(MIN_VISIBLE_SLOTS);
        for vrow in 0..MIN_VISIBLE_ROWS {
            for col in 0..GRID_COLS {
                let grid_index = (clamped_scroll + vrow) * GRID_COLS + col;
                let sx = grid_x + col as f32 * (slot_w + gap_x);
                let sy = grid_y + vrow as f32 * (slot_h + gap_y);
                let outer_rect = Rect::new(sx, sy, slot_w, slot_h);

                let inner_clip_rect = Rect::new(
                    outer_rect.x + outer_rect.w * SLOT_INNER_X0_RATIO,
                    outer_rect.y + outer_rect.h * SLOT_INNER_Y0_RATIO,
                    outer_rect.w * SLOT_INNER_W_RATIO,
                    outer_rect.h * SLOT_INNER_H_RATIO,
                );

                let equ_mark_rect = Rect::new(
                    outer_rect.x + outer_rect.w * SLOT_EQU_X_RATIO,
                    outer_rect.y + outer_rect.h * SLOT_EQU_Y_RATIO,
                    outer_rect.w * SLOT_EQU_W_RATIO,
                    outer_rect.h * SLOT_EQU_H_RATIO,
                );

                let cursor_rect = Rect::new(
                    outer_rect.x + SLOT_CURSOR_OFFSET_X_4K * scale,
                    outer_rect.y + SLOT_CURSOR_OFFSET_Y_4K * scale,
                    SLOT_CURSOR_REF_W * scale,
                    SLOT_CURSOR_REF_H * scale,
                );

                slots.push(SlotLayout {
                    grid_index,
                    visible_row: vrow,
                    visible_col: col,
                    outer_rect,
                    inner_clip_rect,
                    equ_mark_rect,
                    cursor_rect,
                });
            }
        }

        // 3. Detail card anchored at `Status_Left = (1200, 444)` with recessed `552..826` band.
        let tassel_rect = stage.rect_4k(TASSEL_4K_X, TASSEL_4K_Y, TASSEL_REF_W, TASSEL_REF_H);

        let avatar_clip_rect = Rect::new(
            tassel_rect.x + tassel_rect.w * TASSEL_INNER_X0_RATIO,
            tassel_rect.y + tassel_rect.h * TASSEL_INNER_Y0_RATIO,
            tassel_rect.w * TASSEL_INNER_W_RATIO,
            tassel_rect.h * TASSEL_INNER_H_RATIO,
        );

        let top_line_y = tassel_rect.y + DETAIL_TOP_LINE_DROP_4K * scale;
        let bottom_line_y = tassel_rect.y + DETAIL_BOTTOM_LINE_DROP_4K * scale;
        let band_h = (bottom_line_y - top_line_y).max(20.0);

        let info_x = stage.x(INFO_BAND_4K_X0);
        let info_w = (INFO_BAND_4K_X1 - INFO_BAND_4K_X0) * scale;
        let info_band_rect = Rect::new(info_x, top_line_y, info_w, band_h);

        let glow_x = stage.x(INFO_RARITY_GLOW_4K_X0);
        let glow_w = (INFO_BAND_4K_X1 - INFO_RARITY_GLOW_4K_X0) * scale;
        let rarity_glow_rect = Rect::new(glow_x, top_line_y, glow_w, band_h);

        let top_glow_line_rect = Rect::new(info_x, top_line_y, info_w, 60.0 * scale);

        let line_thickness = (12.0 * scale).clamp(3.0, 12.0);
        let bot_x = stage.x(INFO_BAND_BOTTOM_LINE_4K_X0);
        let bot_w = (INFO_BAND_BOTTOM_LINE_4K_X1 - INFO_BAND_BOTTOM_LINE_4K_X0) * scale;
        let bottom_line_rect = Rect::new(
            bot_x,
            bottom_line_y - line_thickness * 0.5,
            bot_w,
            line_thickness,
        );

        let breath = band_h * FOCUS_BAND_BREATHING_RATIO;
        let content_top = top_line_y + breath;
        let content_h = (band_h - 2.0 * breath).max(16.0);

        let content_x = stage.x(INFO_CONTENT_4K_X0);
        let content_w = (INFO_CONTENT_4K_X1 - INFO_CONTENT_4K_X0) * scale;
        let name_row_h = content_h * 0.48;
        let name_row_rect = Rect::new(content_x, content_top, content_w, name_row_h);
        let logo_row_y = content_top + content_h * 0.54;
        let logo_row_h = (content_top + content_h - logo_row_y).max(10.0);
        let logo_row_rect = Rect::new(content_x, logo_row_y, content_w, logo_row_h);
        let equ_mark_size = (40.0 * scale).clamp(16.0, 42.0);

        let detail_hit_rect = Rect::new(
            tassel_rect.x,
            tassel_rect.y,
            info_band_rect.right() - tassel_rect.x,
            bottom_line_rect.bottom() - tassel_rect.y,
        );

        let detail = DetailStripLayout {
            tassel_rect,
            avatar_clip_rect,
            info_band_rect,
            rarity_glow_rect,
            top_glow_line_rect,
            bottom_line_rect,
            hit_rect: detail_hit_rect,
            top_line_y,
            bottom_line_y,
            line_thickness,
            name_row_rect,
            logo_row_rect,
            equ_mark_size,
        };

        // 4. Right-shoulder `backdrop.png` canvas (`1970..2410, 444..826` in 4K),
        //    top-aligned with `TASSEL_4K_Y` and bottom-anchored/clipped at `bottom_line_y = 826.0`.
        let backdrop_rect = stage.rect_4k(
            BACKDROP_4K_X,
            BACKDROP_4K_Y,
            BACKDROP_4K_W,
            BACKDROP_4K_BOTTOM_Y - BACKDROP_4K_Y,
        );

        let panel_hit_rects = vec![drawer_hit_rect, detail.hit_rect];

        Self {
            viewport_w: vw,
            viewport_h: vh,
            stage,
            native_top_bar_bottom,
            drawer_rect,
            drawer_hit_rect,
            grid_rect,
            slots,
            total_slots,
            total_rows,
            scroll_row: clamped_scroll,
            max_scroll_row,
            backdrop_rect,
            detail,
            panel_hit_rects,
        }
    }

    /// Returns `true` iff `(x, y)` lies inside any interactive overlay hit rect.
    #[inline]
    pub fn hit_test(&self, x: f32, y: f32) -> bool {
        self.panel_hit_rects.iter().any(|r| r.contains(x, y))
    }

    /// Returns the logical `grid_index` of the visible slot under `(x, y)`, if any.
    pub fn hit_test_slot(&self, x: f32, y: f32) -> Option<usize> {
        self.slots
            .iter()
            .find(|s| s.outer_rect.contains(x, y))
            .map(|s| s.grid_index)
    }
}

/// Computes centered `aspect-fill` UV coordinates `(uv0, uv1)` with symmetric cropping.
pub fn aspect_fill_uv(src_w: f32, src_h: f32, dst_w: f32, dst_h: f32) -> ([f32; 2], [f32; 2]) {
    if src_w <= 0.0 || src_h <= 0.0 || dst_w <= 0.0 || dst_h <= 0.0 {
        return ([0.0, 0.0], [1.0, 1.0]);
    }
    let src_aspect = src_w / src_h;
    let dst_aspect = dst_w / dst_h;
    if src_aspect > dst_aspect {
        let vis_u = (dst_aspect / src_aspect).clamp(0.0, 1.0);
        let pad_u = (1.0 - vis_u) * 0.5;
        ([pad_u, 0.0], [1.0 - pad_u, 1.0])
    } else {
        let vis_v = (src_aspect / dst_aspect).clamp(0.0, 1.0);
        let pad_v = (1.0 - vis_v) * 0.5;
        ([0.0, pad_v], [1.0, 1.0 - pad_v])
    }
}

/// Fits a source image (`src_w x src_h`) inside `bounds` while preserving aspect ratio.
///
/// When `align_left` is `true`, anchors horizontally to `bounds.x`; otherwise centers horizontally.
/// Vertically centered inside `bounds`.
pub fn aspect_fit_rect(src_w: f32, src_h: f32, bounds: Rect, align_left: bool) -> Rect {
    if src_w <= 0.0 || src_h <= 0.0 || bounds.w <= 0.0 || bounds.h <= 0.0 {
        return bounds;
    }
    let scale = (bounds.w / src_w).min(bounds.h / src_h);
    let draw_w = src_w * scale;
    let draw_h = src_h * scale;
    let x = if align_left {
        bounds.x
    } else {
        bounds.x + (bounds.w - draw_w) * 0.5
    };
    let y = bounds.y + (bounds.h - draw_h) * 0.5;
    Rect::new(x, y, draw_w, draw_h)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_approx(actual: f32, expected: f32, tol: f32, label: &str) {
        assert!(
            (actual - expected).abs() <= tol,
            "{label}: actual={actual:.6}, expected={expected:.6}, diff={:.6} > {tol}",
            (actual - expected).abs()
        );
    }

    #[test]
    fn test_left_native_equipment_layout_across_16_9_16_10_and_21_9() {
        let viewports = [
            (2560.0f32, 1440.0f32), // 16:9 QHD
            (1920.0f32, 1080.0f32), // 16:9 FHD
            (2000.0f32, 1125.0f32), // 16:9 intermediate
            (3440.0f32, 1440.0f32), // 21:9 ultrawide (pillarboxed 16:9 stage)
            (2560.0f32, 1600.0f32), // 16:10 (letterboxed 16:9 stage)
        ];

        for &(w, h) in &viewports {
            let layout = AppearanceLayout::compute(w, h, 1, 0);
            let st = layout.stage;

            // 1. Centered 16:9 stage transform invariants.
            let expected_scale = (w / 3840.0).min(h / 2160.0);
            assert_approx(st.scale, expected_scale, 1e-6, "stage scale");
            assert_approx(
                st.origin_x,
                (w - 3840.0 * expected_scale) * 0.5,
                1e-4,
                "origin_x",
            );
            assert_approx(
                st.origin_y,
                (h - 2160.0 * expected_scale) * 0.5,
                1e-4,
                "origin_y",
            );

            // 2. Left `MENU_In_bg_07` sits at 4K (124, 372, 1052, 1660) with hit rect y >= 444.
            assert_approx(layout.drawer_rect.x, st.x(124.0), 1e-3, "drawer x");
            assert_approx(layout.drawer_rect.y, st.y(372.0), 1e-3, "drawer y");
            assert_approx(layout.drawer_rect.w, 1052.0 * st.scale, 1e-3, "drawer w");
            assert_approx(layout.drawer_rect.h, 1660.0 * st.scale, 1e-3, "drawer h");
            assert_approx(
                layout.drawer_hit_rect.y,
                st.y(444.0),
                1e-3,
                "drawer hit y >= 444",
            );

            // 3. 4 cols x 2 rows = 8 visible slots (`02_013_Equip.gfx` metrics).
            assert_eq!(layout.slots.len(), 8);
            assert_eq!(layout.total_slots, 8);
            assert_approx(layout.grid_rect.x, st.x(212.0), 1e-3, "grid x");
            assert_approx(layout.grid_rect.y, st.y(528.0), 1e-3, "grid y");
            for (col, &expected_x) in [212.0f32, 424.0, 636.0, 848.0].iter().enumerate() {
                assert_approx(
                    layout.slots[col].outer_rect.x,
                    st.x(expected_x),
                    1e-2,
                    "slot col x",
                );
                assert_approx(layout.slots[col].outer_rect.y, st.y(528.0), 1e-2, "row 0 y");
                assert_approx(
                    layout.slots[col + 4].outer_rect.y,
                    st.y(764.0),
                    1e-2,
                    "row 1 y",
                );
            }
            assert_approx(layout.slots[0].outer_rect.w, 184.0 * st.scale, 1e-3, "slot w");
            assert_approx(layout.slots[0].outer_rect.h, 208.0 * st.scale, 1e-3, "slot h");
            assert!(layout.grid_rect.right() < layout.drawer_rect.right());

            // 4. Slot inner clip rect (2..182, 2..206) inside 184x208.
            for slot in &layout.slots {
                let o = slot.outer_rect;
                let c = slot.inner_clip_rect;
                assert_approx((c.x - o.x) / o.w, 2.0 / 184.0, 1e-4, "slot clip x0");
                assert_approx((c.y - o.y) / o.h, 2.0 / 208.0, 1e-4, "slot clip y0");
                assert_approx(c.w / o.w, 180.0 / 184.0, 1e-4, "slot clip w");
                assert_approx(c.h / o.h, 204.0 / 208.0, 1e-4, "slot clip h");
            }

            // 5. Detail card anchored at `Status_Left = (1200, 444)` with retail `2420 / 2400` widths.
            let t = layout.detail.tassel_rect;
            assert!(t.x > layout.drawer_rect.right());
            assert_approx(t.x, st.x(1200.0), 1e-3, "tassel x = 1200");
            assert_approx(t.y, st.y(444.0), 1e-3, "tassel y = 444");
            assert_approx(t.w, 392.0 * st.scale, 1e-3, "tassel w");
            assert_approx(t.h, 356.0 * st.scale, 1e-3, "tassel h");

            let ac = layout.detail.avatar_clip_rect;
            assert_approx(ac.x, st.x(1203.0), 1e-2, "tassel inner x0 = 1203");
            assert_approx(ac.y, st.y(523.0), 1e-2, "tassel inner y0 = 523");
            assert_approx(ac.right(), st.x(1442.0), 1e-2, "tassel inner x1 = 1442");
            assert_approx(ac.bottom(), st.y(797.0), 1e-2, "tassel inner y1 = 797");

            assert_approx(
                layout.detail.info_band_rect.x,
                st.x(1236.0),
                1e-2,
                "info band x0 = 1236",
            );
            assert_approx(
                layout.detail.info_band_rect.right(),
                st.x(2420.0),
                1e-2,
                "info band x1 = 2420",
            );
            assert_approx(
                layout.detail.rarity_glow_rect.x,
                st.x(1240.0),
                1e-2,
                "rarity glow x0 = 1240",
            );
            assert_approx(
                layout.detail.rarity_glow_rect.right(),
                st.x(2420.0),
                1e-2,
                "rarity glow x1 = 2420",
            );
            assert_approx(
                layout.detail.top_glow_line_rect.x,
                st.x(1236.0),
                1e-2,
                "top glow line x0 = 1236",
            );
            assert_approx(
                layout.detail.top_glow_line_rect.right(),
                st.x(2420.0),
                1e-2,
                "top glow line x1 = 2420",
            );
            assert_approx(
                layout.detail.bottom_line_rect.x,
                st.x(1260.0),
                1e-2,
                "bottom line x0 = 1260",
            );
            assert_approx(
                layout.detail.bottom_line_rect.right(),
                st.x(2400.0),
                1e-2,
                "bottom line x1 = 2400",
            );
            assert_approx(
                layout.detail.top_line_y,
                st.y(552.0),
                1e-2,
                "recessed top line y = 552",
            );
            assert_approx(
                layout.detail.bottom_line_y,
                st.y(826.0),
                1e-2,
                "recessed bottom line y = 826",
            );
            assert_approx(
                (layout.detail.top_line_y - t.y) / t.h,
                108.0 / 356.0,
                1e-4,
                "top ratio 108/356",
            );
            assert_approx(
                (layout.detail.bottom_line_y - t.y) / t.h,
                382.0 / 356.0,
                1e-4,
                "bottom ratio 382/356",
            );

            // Right-shoulder backdrop stays strictly to the right of name/logo content,
            // aligns its top edge to `y = 444`, and anchors its bottom edge to `y = 826`.
            assert!(layout.backdrop_rect.x >= layout.detail.name_row_rect.right() - 1e-3);
            assert!(layout.backdrop_rect.x >= layout.detail.logo_row_rect.right() - 1e-3);
            assert_approx(layout.backdrop_rect.x, st.x(1970.0), 1e-2, "backdrop x = 1970");
            assert_approx(layout.backdrop_rect.y, st.y(444.0), 1e-2, "backdrop y = 444");
            assert_approx(
                layout.backdrop_rect.right(),
                st.x(2410.0),
                1e-2,
                "backdrop right = 2410",
            );
            assert_approx(
                layout.backdrop_rect.bottom(),
                st.y(826.0),
                1e-2,
                "backdrop bottom = 826",
            );

            // 6. Native Scaleform top bar (`y < origin_y + 444 * scale`) stays outside hit-test rects.
            assert!(!layout.hit_test(st.x(500.0), st.y(350.0)));
            assert!(!layout.hit_test(st.x(500.0), st.y(410.0)));
            assert!(!layout.hit_test(st.x(1200.0), st.y(350.0)));
            for r in &layout.panel_hit_rects {
                assert!(
                    r.y >= st.y(444.0) - 0.5,
                    "panel hit rect y={} must stay below native top bar y={}",
                    r.y,
                    st.y(444.0)
                );
            }

            // 7. Center 3D viewport below detail card and right side remain open.
            assert!(!layout.hit_test(st.x(1920.0), st.y(1250.0)));
            assert!(!layout.hit_test(0.75 * w, 0.50 * h));
            assert!(!layout.hit_test(0.85 * w, 0.30 * h));
            assert!(layout.hit_test(
                layout.drawer_hit_rect.center().0,
                layout.drawer_hit_rect.center().1
            ));
        }
    }

    #[test]
    fn test_layout_scrolling_and_aspect_helpers() {
        // 10 custom skins + 1 Default = 11 entries = 3 rows of 4 -> max_scroll_row == 1.
        let scrolled = AppearanceLayout::compute(2560.0, 1440.0, 10, 99);
        assert_eq!(scrolled.total_slots, 12);
        assert_eq!(scrolled.total_rows, 3);
        assert_eq!(scrolled.max_scroll_row, 1);
        assert_eq!(scrolled.scroll_row, 1);
        assert_eq!(scrolled.slots.len(), 8);
        assert_eq!(scrolled.slots[0].grid_index, 4);
        assert_eq!(scrolled.slots[7].grid_index, 11);

        let (uv0, uv1) = aspect_fill_uv(1000.0, 500.0, 200.0, 200.0);
        assert_approx(uv0[0], 0.25, 1e-5, "aspect fill u0");
        assert_approx(uv1[0], 0.75, 1e-5, "aspect fill u1");
        assert_approx(uv0[1], 0.0, 1e-5, "aspect fill v0");
        assert_approx(uv1[1], 1.0, 1e-5, "aspect fill v1");

        let bounds = Rect::new(100.0, 200.0, 300.0, 50.0);
        let fit = aspect_fit_rect(512.0, 161.0, bounds, true);
        assert_approx(fit.x, 100.0, 1e-4, "left-aligned x");
        assert_approx(fit.h, 50.0, 1e-4, "fit height");
        assert_approx(fit.w / fit.h, 512.0 / 161.0, 1e-4, "preserved aspect ratio");
    }
}

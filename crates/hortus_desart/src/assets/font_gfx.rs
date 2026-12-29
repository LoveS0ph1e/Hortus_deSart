use std::collections::HashMap;
use std::fs;
use std::path::Path;

use swf::{ShapeRecord, Tag};
use thiserror::Error;
use tiny_skia::{Color, FillRule, Paint, PathBuilder, Pixmap, Transform};

use crate::assets::bhd5::RetailArchiveReader;
use crate::i18n::ResolvedLang;

/// Standard SWF `DefineFont3` EM square resolution (1024 × 20 twips).
const DEFINE_FONT3_EM_SQUARE: f32 = 20480.0;
/// Default dynamic glyph atlas dimension (1024 × 1024 RGBA8).
pub const DEFAULT_ATLAS_SIZE: u32 = 1024;
/// Maximum rasterized glyph bitmap side to protect against pathological shapes.
const MAX_GLYPH_BITMAP_DIM: u32 = 512;

#[derive(Debug, Error)]
pub enum FontError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid GFx/SWF header: {0}")]
    InvalidHeader(String),
    #[error("SWF parse error: {0}")]
    SwfParse(String),
    #[error("no DefineFont3 tag found in GFx stream")]
    MissingDefineFont3,
    #[error("TTF/TTC parse error: {0}")]
    TtfParse(String),
}

/// Screen-space positioned glyph quad and normalized atlas UV coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PositionedGlyph {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub u0: f32,
    pub v0: f32,
    pub u1: f32,
    pub v1: f32,
}

#[derive(Debug, Clone)]
struct SwfGlyph {
    advance: f32,
    shape_records: Vec<ShapeRecord>,
}

/// Scaleform GFx `DefineFont3` vector font face.
pub struct SwfFontFace {
    name: String,
    ascent: f32,
    descent: f32,
    glyphs: HashMap<char, SwfGlyph>,
}

impl SwfFontFace {
    /// Parses a retail FromSoft/Scaleform `font.gfx` (`GFX\x2B`) or uncompressed `FWS` stream.
    ///
    /// Rewrites `GFX` header magic in-memory to `FWS\x0A` and strips custom Scaleform tags
    /// (`tag_code >= 1000`, e.g. Tag 1000 ExporterInfo) before handing Tag 75 (`DefineFont3`)
    /// to the `swf` crate so custom GFx tags can never cause parse errors.
    pub fn from_gfx_bytes(gfx_bytes: &[u8]) -> Result<Self, FontError> {
        let sanitized_fws = rewrite_gfx_to_sanitized_fws(gfx_bytes)?;
        let swf_buf = swf::decompress_swf(&sanitized_fws[..])
            .map_err(|err| FontError::SwfParse(err.to_string()))?;
        let swf =
            swf::parse_swf(&swf_buf).map_err(|err| FontError::SwfParse(err.to_string()))?;

        for tag in swf.tags {
            if let Tag::DefineFont2(font) = tag {
                let name = font
                    .name
                    .to_string_lossy(swf::UTF_8)
                    .trim_end_matches('\0')
                    .to_string();
                let (ascent, descent) = match &font.layout {
                    Some(layout) => (layout.ascent as f32, layout.descent as f32),
                    None => (16384.0, 4096.0),
                };

                let mut glyphs = HashMap::with_capacity(font.glyphs.len());
                for g in font.glyphs {
                    let Some(ch) = char::from_u32(g.code as u32) else {
                        continue;
                    };
                    let advance = g.advance as f32;
                    glyphs.insert(
                        ch,
                        SwfGlyph {
                            advance,
                            shape_records: g.shape_records,
                        },
                    );
                }

                return Ok(Self {
                    name,
                    ascent,
                    descent,
                    glyphs,
                });
            }
        }

        Err(FontError::MissingDefineFont3)
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn glyph_count(&self) -> usize {
        self.glyphs.len()
    }

    pub fn has_glyph(&self, ch: char) -> bool {
        self.glyphs.contains_key(&ch)
    }

    pub fn ascent_em(&self) -> f32 {
        (self.ascent / DEFINE_FONT3_EM_SQUARE).clamp(0.70, 0.92)
    }

    pub fn line_height_em(&self) -> f32 {
        ((self.ascent + self.descent) / DEFINE_FONT3_EM_SQUARE).clamp(1.15, 1.35)
    }

    fn rasterize_glyph(&self, ch: char, px_size: f32) -> Option<RasterizedGlyph> {
        let glyph = self.glyphs.get(&ch)?;
        let scale = px_size / DEFINE_FONT3_EM_SQUARE;
        let advance = (glyph.advance * scale).max(0.0);

        let commands = extract_swf_outline_commands(&glyph.shape_records, scale);
        if commands.is_empty() {
            return Some(RasterizedGlyph {
                width: 0,
                height: 0,
                bearing_x: 0.0,
                bearing_y: 0.0,
                advance,
                alpha: Vec::new(),
            });
        }

        Some(rasterize_outline_commands(&commands, advance))
    }
}

/// Validates a `GFX` or `FWS` header, rewrites `GFX*` to `FWS\x0A`, and emits a minimal valid
/// SWF stream containing only Tag 75 (`DefineFont3`) + Tag 0 (`End`), skipping Scaleform tags
/// (`>= 1000`) and non-font tags.
fn rewrite_gfx_to_sanitized_fws(bytes: &[u8]) -> Result<Vec<u8>, FontError> {
    if bytes.len() < 16 {
        return Err(FontError::InvalidHeader(
            "buffer shorter than 16 bytes".into(),
        ));
    }

    let sig = &bytes[0..3];
    if sig != b"GFX" && sig != b"FWS" {
        return Err(FontError::InvalidHeader(format!(
            "unsupported signature {:?} (expected GFX or FWS)",
            String::from_utf8_lossy(sig)
        )));
    }

    // Parse bit-packed SWF RECT header immediately following the 8-byte signature+length.
    let nbits = (bytes[8] >> 3) as usize;
    let rect_bits = 5usize
        .checked_add(nbits.saturating_mul(4))
        .ok_or_else(|| FontError::InvalidHeader("RECT bit size overflow".into()))?;
    let rect_bytes = rect_bits.div_ceil(8);
    let tags_start = 8usize
        .checked_add(rect_bytes)
        .and_then(|v| v.checked_add(4)) // frame_rate (2) + frame_count (2)
        .ok_or_else(|| FontError::InvalidHeader("SWF header length overflow".into()))?;
    if tags_start > bytes.len() {
        return Err(FontError::InvalidHeader(
            "SWF header extends past EOF".into(),
        ));
    }

    let mut out = Vec::with_capacity(bytes.len());
    // Rewrite magic to standard uncompressed SWF v10 (`FWS\x0A`).
    out.extend_from_slice(b"FWS\x0A");
    out.extend_from_slice(&0u32.to_le_bytes()); // patched once final size is known
    out.extend_from_slice(&bytes[8..tags_start]);

    let mut pos = tags_start;
    let mut found_font = false;
    while pos + 2 <= bytes.len() {
        let tag_start = pos;
        let tcl = u16::from_le_bytes([bytes[pos], bytes[pos + 1]]);
        pos += 2;
        let tag_code = tcl >> 6;
        let short_len = (tcl & 0x3F) as usize;
        let tag_len = if short_len == 0x3F {
            if pos + 4 > bytes.len() {
                return Err(FontError::InvalidHeader(
                    "truncated long SWF tag length".into(),
                ));
            }
            let len = u32::from_le_bytes(bytes[pos..pos + 4].try_into().unwrap()) as usize;
            pos += 4;
            len
        } else {
            short_len
        };

        let tag_end = pos
            .checked_add(tag_len)
            .ok_or_else(|| FontError::InvalidHeader("SWF tag length overflow".into()))?;
        if tag_end > bytes.len() {
            return Err(FontError::InvalidHeader(format!(
                "SWF tag {} extends past EOF ({} > {})",
                tag_code,
                tag_end,
                bytes.len()
            )));
        }

        // Skip Scaleform GFx custom tags (>= 1000) and non-font tags; keep DefineFont3 (75) / DefineFont2 (48).
        if tag_code == 75 || tag_code == 48 {
            out.extend_from_slice(&bytes[tag_start..tag_end]);
            found_font = true;
            break;
        }

        pos = tag_end;
        if tag_code == 0 {
            break;
        }
    }

    if !found_font {
        return Err(FontError::MissingDefineFont3);
    }

    // Append Tag 0 (End).
    out.extend_from_slice(&0u16.to_le_bytes());
    let total_len = out.len() as u32;
    out[4..8].copy_from_slice(&total_len.to_le_bytes());
    Ok(out)
}

/// Windows system TrueType/OpenType font face backed by `ttf-parser` and `tiny-skia`.
pub struct SystemFontFace {
    data: Vec<u8>,
    face_index: u32,
    units_per_em: f32,
    ascent: f32,
    descent: f32,
}

impl SystemFontFace {
    /// Loads a `.ttf` / `.ttc` / `.otf` file from disk (read-only).
    pub fn from_file(path: &Path, face_index: u32) -> Result<Self, FontError> {
        let data = fs::read(path)?;
        Self::from_bytes(data, face_index)
    }

    /// Parses an owned TrueType/OpenType buffer (validates face table immediately).
    pub fn from_bytes(data: Vec<u8>, face_index: u32) -> Result<Self, FontError> {
        let face = ttf_parser::Face::parse(&data, face_index)
            .map_err(|err| FontError::TtfParse(err.to_string()))?;
        let units_per_em = (face.units_per_em() as f32).max(1.0);
        let ascent = (face.ascender() as f32).max(0.0);
        let descent = (-face.descender() as f32).max(0.0);
        Ok(Self {
            data,
            face_index,
            units_per_em,
            ascent,
            descent,
        })
    }

    pub fn has_glyph(&self, ch: char) -> bool {
        let Ok(face) = ttf_parser::Face::parse(&self.data, self.face_index) else {
            return false;
        };
        matches!(face.glyph_index(ch), Some(gid) if gid.0 != 0)
    }

    pub fn ascent_em(&self) -> f32 {
        (self.ascent / self.units_per_em).clamp(0.70, 0.92)
    }

    pub fn line_height_em(&self) -> f32 {
        ((self.ascent + self.descent) / self.units_per_em).clamp(1.15, 1.35)
    }

    fn rasterize_glyph(&self, ch: char, px_size: f32) -> Option<RasterizedGlyph> {
        let face = ttf_parser::Face::parse(&self.data, self.face_index).ok()?;
        let gid = face.glyph_index(ch)?;
        if gid.0 == 0 {
            return None;
        }

        let scale = px_size / self.units_per_em;
        let advance = face
            .glyph_hor_advance(gid)
            .map(|a| a as f32 * scale)
            .unwrap_or(px_size * 0.5);

        let mut collector = TtfOutlineCollector {
            scale,
            commands: Vec::new(),
        };
        let _ = face.outline_glyph(gid, &mut collector);

        if collector.commands.is_empty() {
            return Some(RasterizedGlyph {
                width: 0,
                height: 0,
                bearing_x: 0.0,
                bearing_y: 0.0,
                advance,
                alpha: Vec::new(),
            });
        }

        Some(rasterize_outline_commands(&collector.commands, advance))
    }
}

/// Polymorphic font source inside a multi-locale fallback chain.
pub enum FontSource {
    Swf(SwfFontFace),
    SystemTtf(SystemFontFace),
}

impl FontSource {
    fn ascent_em(&self) -> f32 {
        match self {
            FontSource::Swf(f) => f.ascent_em(),
            FontSource::SystemTtf(f) => f.ascent_em(),
        }
    }

    fn line_height_em(&self) -> f32 {
        match self {
            FontSource::Swf(f) => f.line_height_em(),
            FontSource::SystemTtf(f) => f.line_height_em(),
        }
    }

    fn rasterize_glyph(&self, ch: char, px_size: f32) -> Option<RasterizedGlyph> {
        match self {
            FontSource::Swf(f) => f.rasterize_glyph(ch, px_size),
            FontSource::SystemTtf(f) => f.rasterize_glyph(ch, px_size),
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum OutlineCmd {
    MoveTo(f32, f32),
    LineTo(f32, f32),
    QuadTo(f32, f32, f32, f32),
    CubicTo(f32, f32, f32, f32, f32, f32),
    Close,
}

struct TtfOutlineCollector {
    scale: f32,
    commands: Vec<OutlineCmd>,
}

impl ttf_parser::OutlineBuilder for TtfOutlineCollector {
    fn move_to(&mut self, x: f32, y: f32) {
        self.commands
            .push(OutlineCmd::MoveTo(x * self.scale, -y * self.scale));
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.commands
            .push(OutlineCmd::LineTo(x * self.scale, -y * self.scale));
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.commands.push(OutlineCmd::QuadTo(
            x1 * self.scale,
            -y1 * self.scale,
            x * self.scale,
            -y * self.scale,
        ));
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.commands.push(OutlineCmd::CubicTo(
            x1 * self.scale,
            -y1 * self.scale,
            x2 * self.scale,
            -y2 * self.scale,
            x * self.scale,
            -y * self.scale,
        ));
    }

    fn close(&mut self) {
        self.commands.push(OutlineCmd::Close);
    }
}

fn extract_swf_outline_commands(records: &[ShapeRecord], scale: f32) -> Vec<OutlineCmd> {
    let mut commands = Vec::with_capacity(records.len());
    let mut pen_x: f32 = 0.0;
    let mut pen_y: f32 = 0.0;
    let mut contour_open = false;

    for rec in records {
        match rec {
            ShapeRecord::StyleChange(sc) => {
                if let Some(pt) = sc.move_to {
                    if contour_open {
                        commands.push(OutlineCmd::Close);
                    }
                    pen_x = pt.x.get() as f32 * scale;
                    pen_y = pt.y.get() as f32 * scale;
                    commands.push(OutlineCmd::MoveTo(pen_x, pen_y));
                    contour_open = true;
                }
            }
            ShapeRecord::StraightEdge { delta } => {
                if !contour_open {
                    commands.push(OutlineCmd::MoveTo(pen_x, pen_y));
                    contour_open = true;
                }
                pen_x += delta.dx.get() as f32 * scale;
                pen_y += delta.dy.get() as f32 * scale;
                commands.push(OutlineCmd::LineTo(pen_x, pen_y));
            }
            ShapeRecord::CurvedEdge {
                control_delta,
                anchor_delta,
            } => {
                if !contour_open {
                    commands.push(OutlineCmd::MoveTo(pen_x, pen_y));
                    contour_open = true;
                }
                let cx = pen_x + control_delta.dx.get() as f32 * scale;
                let cy = pen_y + control_delta.dy.get() as f32 * scale;
                pen_x = cx + anchor_delta.dx.get() as f32 * scale;
                pen_y = cy + anchor_delta.dy.get() as f32 * scale;
                commands.push(OutlineCmd::QuadTo(cx, cy, pen_x, pen_y));
            }
        }
    }

    if contour_open {
        commands.push(OutlineCmd::Close);
    }
    commands
}

struct RasterizedGlyph {
    width: u32,
    height: u32,
    bearing_x: f32,
    bearing_y: f32,
    advance: f32,
    alpha: Vec<u8>,
}

fn rasterize_outline_commands(commands: &[OutlineCmd], advance: f32) -> RasterizedGlyph {
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;

    let mut include_pt = |x: f32, y: f32| {
        if x.is_finite() && y.is_finite() {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
    };

    for &cmd in commands {
        match cmd {
            OutlineCmd::MoveTo(x, y) | OutlineCmd::LineTo(x, y) => include_pt(x, y),
            OutlineCmd::QuadTo(cx, cy, ax, ay) => {
                include_pt(cx, cy);
                include_pt(ax, ay);
            }
            OutlineCmd::CubicTo(x1, y1, x2, y2, ax, ay) => {
                include_pt(x1, y1);
                include_pt(x2, y2);
                include_pt(ax, ay);
            }
            OutlineCmd::Close => {}
        }
    }

    if !min_x.is_finite() || !min_y.is_finite() || max_x <= min_x || max_y <= min_y {
        return RasterizedGlyph {
            width: 0,
            height: 0,
            bearing_x: 0.0,
            bearing_y: 0.0,
            advance,
            alpha: Vec::new(),
        };
    }

    let ix0 = min_x.floor() as i32 - 1;
    let iy0 = min_y.floor() as i32 - 1;
    let ix1 = max_x.ceil() as i32 + 1;
    let iy1 = max_y.ceil() as i32 + 1;

    let w = (ix1 - ix0).clamp(1, MAX_GLYPH_BITMAP_DIM as i32) as u32;
    let h = (iy1 - iy0).clamp(1, MAX_GLYPH_BITMAP_DIM as i32) as u32;
    let ox = -(ix0 as f32);
    let oy = -(iy0 as f32);

    let mut pb = PathBuilder::new();
    for &cmd in commands {
        match cmd {
            OutlineCmd::MoveTo(x, y) => pb.move_to(x + ox, y + oy),
            OutlineCmd::LineTo(x, y) => pb.line_to(x + ox, y + oy),
            OutlineCmd::QuadTo(cx, cy, ax, ay) => pb.quad_to(cx + ox, cy + oy, ax + ox, ay + oy),
            OutlineCmd::CubicTo(x1, y1, x2, y2, ax, ay) => {
                pb.cubic_to(x1 + ox, y1 + oy, x2 + ox, y2 + oy, ax + ox, ay + oy)
            }
            OutlineCmd::Close => pb.close(),
        }
    }

    let Some(path) = pb.finish() else {
        return RasterizedGlyph {
            width: 0,
            height: 0,
            bearing_x: 0.0,
            bearing_y: 0.0,
            advance,
            alpha: Vec::new(),
        };
    };

    let Some(mut pixmap) = Pixmap::new(w, h) else {
        return RasterizedGlyph {
            width: 0,
            height: 0,
            bearing_x: 0.0,
            bearing_y: 0.0,
            advance,
            alpha: Vec::new(),
        };
    };

    let mut paint = Paint::default();
    paint.set_color(Color::WHITE);
    paint.anti_alias = true;
    pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);

    let raw = pixmap.data();
    let mut alpha = Vec::with_capacity((w * h) as usize);
    for px in raw.chunks_exact(4) {
        alpha.push(px[3]);
    }

    RasterizedGlyph {
        width: w,
        height: h,
        bearing_x: ix0 as f32,
        bearing_y: iy0 as f32,
        advance,
        alpha,
    }
}

/// Generates a deterministic crisp hollow replacement box (`□`) for unmapped codepoints.
fn rasterize_replacement_box(px_size: f32) -> RasterizedGlyph {
    let w = (px_size * 0.60).round().clamp(6.0, 256.0) as u32;
    let h = (px_size * 0.72).round().clamp(8.0, 256.0) as u32;
    let stroke = (px_size * 0.09).round().clamp(1.0, 4.0) as u32;
    let mut alpha = vec![0u8; (w * h) as usize];

    for y in 0..h {
        for x in 0..w {
            let on_border = x < stroke || x + stroke >= w || y < stroke || y + stroke >= h;
            if on_border {
                alpha[(y * w + x) as usize] = 255;
            }
        }
    }

    RasterizedGlyph {
        width: w,
        height: h,
        bearing_x: (px_size * 0.06).round(),
        bearing_y: -(h as f32),
        advance: (w as f32) + (px_size * 0.14).round().max(1.0),
        alpha,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct GlyphKey {
    ch: char,
    size_half_px: u16,
}

#[derive(Debug, Clone, Copy)]
struct CachedGlyph {
    width: f32,
    height: f32,
    bearing_x: f32,
    bearing_y: f32,
    advance: f32,
    u0: f32,
    v0: f32,
    u1: f32,
    v1: f32,
}

/// On-demand dynamic RGBA8 glyph atlas (`(255, 255, 255, alpha)`) supporting multi-font
/// fallback routing (`SwfFontFace` + `SystemFontFace`) and bounded shelf reset on full atlas.
pub struct LazyGlyphAtlas {
    faces: Vec<FontSource>,
    atlas_size: u32,
    pixels: Vec<u8>,
    dirty: bool,
    cache: HashMap<GlyphKey, CachedGlyph>,
    shelf_x: u32,
    shelf_y: u32,
    shelf_h: u32,
}

impl LazyGlyphAtlas {
    /// Creates an empty dynamic glyph atlas backed by the ordered `faces` routing chain.
    pub fn new(faces: Vec<FontSource>, atlas_size: u32) -> Self {
        let size = atlas_size.max(64);
        Self {
            faces,
            atlas_size: size,
            pixels: vec![0u8; (size as usize) * (size as usize) * 4],
            dirty: false,
            cache: HashMap::new(),
            shelf_x: 1,
            shelf_y: 1,
            shelf_h: 0,
        }
    }

    pub fn atlas_size(&self) -> u32 {
        self.atlas_size
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn pixels_rgba8(&self) -> &[u8] {
        &self.pixels
    }

    pub fn mark_clean(&mut self) {
        self.dirty = false;
    }

    /// Lays out a single line of text at `px_size` (pixels), lazily rasterizing and packing any
    /// newly encountered glyphs into the RGBA8 atlas.
    ///
    /// Returned coordinates are relative to the top-left of the text line (`y = 0` at top).
    pub fn layout_text(&mut self, text: &str, px_size: f32) -> Vec<PositionedGlyph> {
        let px = px_size.clamp(6.0, 256.0);
        let size_key = quantize_px_size(px);
        let baseline_y = self.primary_ascent_em() * px;

        // If the atlas fills mid-string and performs a shelf reset, re-run layout once from the
        // beginning so every glyph in the returned vector has a live UV in the current atlas.
        for attempt in 0..2 {
            let mut cursor_x = 0.0f32;
            let mut out = Vec::with_capacity(text.chars().count());
            let mut reset_triggered = false;

            for ch in text.chars() {
                if ch == '\r' || ch == '\n' {
                    continue;
                }
                let (glyph, did_reset) = self.ensure_glyph(ch, px, size_key);
                if did_reset && attempt == 0 {
                    reset_triggered = true;
                    break;
                }
                if glyph.width > 0.0 && glyph.height > 0.0 {
                    out.push(PositionedGlyph {
                        x: (cursor_x + glyph.bearing_x).round(),
                        y: (baseline_y + glyph.bearing_y).round(),
                        w: glyph.width,
                        h: glyph.height,
                        u0: glyph.u0,
                        v0: glyph.v0,
                        u1: glyph.u1,
                        v1: glyph.v1,
                    });
                }
                cursor_x += glyph.advance;
            }

            if !reset_triggered {
                return out;
            }
        }

        Vec::new()
    }

    /// Measures `(width, line_height)` in pixels for `text` at `px_size`.
    pub fn measure_text(&mut self, text: &str, px_size: f32) -> (f32, f32) {
        let px = px_size.clamp(6.0, 256.0);
        let size_key = quantize_px_size(px);
        let mut width = 0.0f32;
        for ch in text.chars() {
            if ch == '\r' || ch == '\n' {
                continue;
            }
            let (glyph, _) = self.ensure_glyph(ch, px, size_key);
            width += glyph.advance;
        }
        let line_height = (self.primary_line_height_em() * px).ceil();
        (width, line_height)
    }

    fn primary_ascent_em(&self) -> f32 {
        self.faces.first().map_or(0.84, FontSource::ascent_em)
    }

    fn primary_line_height_em(&self) -> f32 {
        self.faces
            .first()
            .map_or(1.22, FontSource::line_height_em)
    }

    fn ensure_glyph(&mut self, ch: char, px_size: f32, size_half_px: u16) -> (CachedGlyph, bool) {
        let key = GlyphKey { ch, size_half_px };
        if let Some(&cached) = self.cache.get(&key) {
            return (cached, false);
        }

        let raster = self.rasterize_from_chain(ch, px_size);
        let (cached, did_reset) = self.pack_rasterized(raster);
        self.cache.insert(key, cached);
        (cached, did_reset)
    }

    fn rasterize_from_chain(&self, ch: char, px_size: f32) -> RasterizedGlyph {
        for face in &self.faces {
            if let Some(raster) = face.rasterize_glyph(ch, px_size) {
                return raster;
            }
        }

        if ch.is_whitespace() {
            return RasterizedGlyph {
                width: 0,
                height: 0,
                bearing_x: 0.0,
                bearing_y: 0.0,
                advance: (px_size * 0.30).max(2.0),
                alpha: Vec::new(),
            };
        }

        rasterize_replacement_box(px_size)
    }

    fn pack_rasterized(&mut self, raster: RasterizedGlyph) -> (CachedGlyph, bool) {
        if raster.width == 0 || raster.height == 0 {
            return (
                CachedGlyph {
                    width: 0.0,
                    height: 0.0,
                    bearing_x: raster.bearing_x,
                    bearing_y: raster.bearing_y,
                    advance: raster.advance,
                    u0: 0.0,
                    v0: 0.0,
                    u1: 0.0,
                    v1: 0.0,
                },
                false,
            );
        }

        let pad = 1u32;
        if raster.width + pad * 2 > self.atlas_size || raster.height + pad * 2 > self.atlas_size {
            // Pathological glyph larger than atlas: degrade gracefully without panic.
            return (
                CachedGlyph {
                    width: 0.0,
                    height: 0.0,
                    bearing_x: 0.0,
                    bearing_y: 0.0,
                    advance: raster.advance,
                    u0: 0.0,
                    v0: 0.0,
                    u1: 0.0,
                    v1: 0.0,
                },
                false,
            );
        }

        let mut did_reset = false;
        if self.shelf_x + raster.width + pad > self.atlas_size {
            self.shelf_x = pad;
            self.shelf_y = self.shelf_y.saturating_add(self.shelf_h + pad);
            self.shelf_h = 0;
        }
        if self.shelf_y + raster.height + pad > self.atlas_size {
            // Reset shelves when the atlas fills to bound memory usage.
            self.cache.clear();
            self.pixels.fill(0);
            self.shelf_x = pad;
            self.shelf_y = pad;
            self.shelf_h = 0;
            self.dirty = true;
            did_reset = true;
        }

        let dst_x = self.shelf_x;
        let dst_y = self.shelf_y;
        self.shelf_x += raster.width + pad;
        self.shelf_h = self.shelf_h.max(raster.height);

        let stride = self.atlas_size as usize;
        for row in 0..raster.height {
            let src_row = (row * raster.width) as usize;
            let dst_row = ((dst_y + row) as usize) * stride + (dst_x as usize);
            for col in 0..raster.width as usize {
                let a = raster.alpha[src_row + col];
                let off = (dst_row + col) * 4;
                // Store white RGB (255, 255, 255, alpha) so ImDrawList vertex color tints cleanly
                // in both SDR and HDR10 PQ pipelines.
                self.pixels[off] = 255;
                self.pixels[off + 1] = 255;
                self.pixels[off + 2] = 255;
                self.pixels[off + 3] = a;
            }
        }
        self.dirty = true;

        let inv = 1.0 / (self.atlas_size as f32);
        let cached = CachedGlyph {
            width: raster.width as f32,
            height: raster.height as f32,
            bearing_x: raster.bearing_x,
            bearing_y: raster.bearing_y,
            advance: raster.advance,
            u0: (dst_x as f32) * inv,
            v0: (dst_y as f32) * inv,
            u1: ((dst_x + raster.width) as f32) * inv,
            v1: ((dst_y + raster.height) as f32) * inv,
        };
        (cached, did_reset)
    }
}

fn quantize_px_size(px_size: f32) -> u16 {
    (px_size * 2.0).round().clamp(12.0, 512.0) as u16
}

/// Builds the ordered multi-font routing chain for `lang`:
/// - When `reader` is `Some`: loads retail `/font/EU_Std/font.gfx` + `/font/SimplifiedChinese/font.gfx`
///   ordered for `lang`, with lightweight Windows serif fallback appended at the tail.
/// - When `reader` is `None`: falls back cleanly to Windows system serif fonts in `C:\Windows\Fonts\`.
pub fn load_font_chain(
    reader: Option<&RetailArchiveReader>,
    lang: ResolvedLang,
) -> LazyGlyphAtlas {
    let mut faces: Vec<FontSource> = Vec::new();
    let mut has_retail_latin = false;
    let mut has_retail_cjk = false;

    if let Some(archive) = reader {
        let retail_order: &[(&str, bool)] = match lang {
            ResolvedLang::En => &[
                ("/font/EU_Std/font.gfx", false),
                ("/font/SimplifiedChinese/font.gfx", true),
            ],
            ResolvedLang::Zh => &[
                ("/font/SimplifiedChinese/font.gfx", true),
                ("/font/EU_Std/font.gfx", false),
            ],
        };

        for &(vpath, is_cjk) in retail_order {
            match archive
                .read_file(vpath)
                .map_err(|e| FontError::SwfParse(e.to_string()))
                .and_then(|bytes| SwfFontFace::from_gfx_bytes(&bytes))
            {
                Ok(face) => {
                    log::info!(
                        "Loaded retail DefineFont3 '{}' from {} ({} glyphs)",
                        face.name(),
                        vpath,
                        face.glyph_count()
                    );
                    if is_cjk {
                        has_retail_cjk = true;
                    } else {
                        has_retail_latin = true;
                    }
                    faces.push(FontSource::Swf(face));
                }
                Err(err) => {
                    log::warn!("Failed to load retail font {}: {}", vpath, err);
                }
            }
        }
    }

    // Append Windows system serif fallback faces.
    let fonts_dir = Path::new(r"C:\Windows\Fonts");
    let latin_candidates = ["georgia.ttf", "times.ttf"];
    let cjk_candidates = ["simsun.ttc", "mingliub.ttc", "yumin.ttf", "batang.ttc"];

    let mut try_push_system_group = |candidates: &[&str]| {
        for file_name in candidates {
            let path = fonts_dir.join(file_name);
            if !path.is_file() {
                continue;
            }
            match SystemFontFace::from_file(&path, 0) {
                Ok(face) => {
                    log::info!("Loaded Windows serif fallback font: {}", path.display());
                    faces.push(FontSource::SystemTtf(face));
                    return;
                }
                Err(err) => {
                    log::debug!("Skipping system font '{}': {}", path.display(), err);
                }
            }
        }
    };

    match lang {
        ResolvedLang::En => {
            // Always attach a lightweight Latin serif fallback (~220 KB), plus CJK serif if retail CJK wasn't loaded.
            try_push_system_group(&latin_candidates);
            if !has_retail_cjk {
                try_push_system_group(&cjk_candidates);
            }
        }
        ResolvedLang::Zh => {
            if !has_retail_cjk {
                try_push_system_group(&cjk_candidates);
            }
            if !has_retail_latin {
                try_push_system_group(&latin_candidates);
            } else {
                // Keep a tiny Latin serif fallback at tail when retail fonts are present.
                try_push_system_group(&latin_candidates);
            }
        }
    }

    LazyGlyphAtlas::new(faces, DEFAULT_ATLAS_SIZE)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bit-writer helper for synthesizing valid SWF `DefineFont3` glyph records in unit tests.
    struct BitWriter {
        bytes: Vec<u8>,
        cur: u8,
        used_bits: u8,
    }

    impl BitWriter {
        fn new() -> Self {
            Self {
                bytes: Vec::new(),
                cur: 0,
                used_bits: 0,
            }
        }

        fn write_u(&mut self, value: u32, bits: u8) {
            for i in (0..bits).rev() {
                let bit = ((value >> i) & 1) as u8;
                self.cur = (self.cur << 1) | bit;
                self.used_bits += 1;
                if self.used_bits == 8 {
                    self.bytes.push(self.cur);
                    self.cur = 0;
                    self.used_bits = 0;
                }
            }
        }

        fn write_s(&mut self, value: i32, bits: u8) {
            let mask = if bits == 32 {
                u32::MAX
            } else {
                (1u32 << bits) - 1
            };
            self.write_u((value as u32) & mask, bits);
        }

        fn finish(mut self) -> Vec<u8> {
            if self.used_bits > 0 {
                self.cur <<= 8 - self.used_bits;
                self.bytes.push(self.cur);
            }
            self.bytes
        }
    }

    /// Builds a valid SWF glyph shape (a filled rectangle from `(x0, y0)` to `(x1, y1)` in twips).
    fn build_rect_shape(x0: i32, y0: i32, x1: i32, y1: i32) -> Vec<u8> {
        let mut bw = BitWriter::new();
        bw.write_u(1, 4); // num_fill_bits = 1
        bw.write_u(0, 4); // num_line_bits = 0

        // StyleChangeRecord: move_to (x0, y0), fill_style0 = 1
        bw.write_u(0, 1); // type_flag = 0 (non-edge)
        bw.write_u(0b00011, 5); // StateFillStyle0 (0x02) | StateMoveTo (0x01)
        bw.write_u(16, 5); // move_bits = 16
        bw.write_s(x0, 16);
        bw.write_s(y0, 16);
        bw.write_u(1, 1); // fill_style0 = 1

        let dx = x1 - x0;
        let dy = y1 - y0;
        // 4 straight edges closing the rectangle (nbits = 16 -> num_bits_field = 14)
        for (ex, ey) in [(dx, 0), (0, dy), (-dx, 0), (0, -dy)] {
            bw.write_u(1, 1); // edge record
            bw.write_u(1, 1); // straight edge
            bw.write_u(14, 4); // num_bits = 14 + 2 = 16
            bw.write_u(1, 1); // general_line_flag = 1
            bw.write_s(ex, 16);
            bw.write_s(ey, 16);
        }

        // EndShapeRecord (6 zero bits)
        bw.write_u(0, 6);
        bw.finish()
    }

    /// Synthesizes a minimal `GFX\x2B` stream containing Scaleform Tag 1000 + Tag 75 (`DefineFont3`).
    fn build_synthetic_gfx(font_name: &str, glyphs: &[(char, i16, (i32, i32, i32, i32))]) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&1u16.to_le_bytes()); // font_id
        body.push(0x8C); // HasLayout (0x80) | WideOffsets (0x08) | WideCodes (0x04)
        body.push(1); // language_code = Latin
        let name_bytes = font_name.as_bytes();
        body.push(name_bytes.len() as u8);
        body.extend_from_slice(name_bytes);
        body.extend_from_slice(&(glyphs.len() as u16).to_le_bytes());

        let shapes: Vec<Vec<u8>> = glyphs
            .iter()
            .map(|&(_, _, (x0, y0, x1, y1))| build_rect_shape(x0, y0, x1, y1))
            .collect();

        // Wide offset table: `num_glyphs` u32 shape offsets + 1 u32 code_table_offset.
        let mut rel = ((glyphs.len() + 1) * 4) as u32;
        for s in &shapes {
            body.extend_from_slice(&rel.to_le_bytes());
            rel += s.len() as u32;
        }
        body.extend_from_slice(&rel.to_le_bytes()); // code_table_offset

        for s in &shapes {
            body.extend_from_slice(s);
        }
        for &(ch, _, _) in glyphs {
            body.extend_from_slice(&(ch as u16).to_le_bytes());
        }

        // FontLayout: ascent, descent, leading, advance_table, bounds_table, kerning_count.
        body.extend_from_slice(&16384i16.to_le_bytes()); // ascent
        body.extend_from_slice(&4096i16.to_le_bytes()); // descent
        body.extend_from_slice(&0i16.to_le_bytes()); // leading
        for &(_, adv, _) in glyphs {
            body.extend_from_slice(&adv.to_le_bytes());
        }
        for _ in glyphs {
            body.push(0x00); // empty SWF RECT (nbits=0 -> 1 byte)
        }
        body.extend_from_slice(&0u16.to_le_bytes()); // kerning_count = 0

        let mut gfx = Vec::new();
        gfx.extend_from_slice(b"GFX\x2B");
        gfx.extend_from_slice(&0u32.to_le_bytes()); // file_length patched below
        gfx.push(0x00); // minimal stage RECT (nbits=0)
        gfx.extend_from_slice(&0x1E00u16.to_le_bytes()); // 30 fps (8.8 fixed)
        gfx.extend_from_slice(&1u16.to_le_bytes()); // 1 frame

        // Scaleform custom Tag 1000 (16-byte ExporterInfo stub) that MUST be safely skipped.
        let tag1000_hdr: u16 = (1000u16 << 6) | 16u16;
        gfx.extend_from_slice(&tag1000_hdr.to_le_bytes());
        gfx.extend_from_slice(&[0xAA; 16]);

        // Tag 75 (DefineFont3) with long header.
        let tag75_hdr: u16 = (75u16 << 6) | 0x3Fu16;
        gfx.extend_from_slice(&tag75_hdr.to_le_bytes());
        gfx.extend_from_slice(&(body.len() as u32).to_le_bytes());
        gfx.extend_from_slice(&body);

        // Tag 0 (End).
        gfx.extend_from_slice(&0u16.to_le_bytes());

        let total = gfx.len() as u32;
        gfx[4..8].copy_from_slice(&total.to_le_bytes());
        gfx
    }

    #[test]
    fn test_lazy_glyph_atlas_is_send() {
        fn assert_send<T: Send>() {}
        assert_send::<LazyGlyphAtlas>();
    }

    #[test]
    fn test_gfx_magic_rewrite_and_definefont3_parse() {
        let gfx = build_synthetic_gfx(
            "TestSerif",
            &[
                ('A', 13600, (1000, -14000, 12000, 0)),
                ('B', 12400, (1000, -14000, 11000, 0)),
            ],
        );

        let face = SwfFontFace::from_gfx_bytes(&gfx).expect("GFX->FWS DefineFont3 parse must succeed");
        assert_eq!(face.name(), "TestSerif");
        assert_eq!(face.glyph_count(), 2);
        assert!(face.has_glyph('A'));
        assert!(face.has_glyph('B'));
        assert!(!face.has_glyph('Z'));

        let raster_a = face
            .rasterize_glyph('A', 24.0)
            .expect("glyph 'A' must rasterize");
        assert!(raster_a.width > 0 && raster_a.height > 0);
        assert!(raster_a.advance > 10.0);
        assert!(
            raster_a.alpha.iter().any(|&a| a > 200),
            "rasterized glyph 'A' must contain solid alpha coverage"
        );
    }

    #[test]
    fn test_lazy_atlas_mixed_en_zh_and_missing_symbol() {
        // Two-face chain: Latin face has "Leva ", CJK face has "莱娅", neither has '★'.
        let latin_gfx = build_synthetic_gfx(
            "LatinFace",
            &[
                ('L', 11000, (800, -13000, 10000, 0)),
                ('e', 9000, (800, -8500, 8000, 0)),
                ('v', 9500, (800, -8500, 8600, 0)),
                ('a', 9500, (800, -8500, 8600, 0)),
                (' ', 4500, (0, 0, 0, 0)),
            ],
        );
        let cjk_gfx = build_synthetic_gfx(
            "CjkFace",
            &[
                ('莱', 20480, (1000, -16000, 19400, 1800)),
                ('娅', 20480, (1000, -16000, 19400, 1800)),
            ],
        );

        let latin_face = SwfFontFace::from_gfx_bytes(&latin_gfx).unwrap();
        let cjk_face = SwfFontFace::from_gfx_bytes(&cjk_gfx).unwrap();
        let mut atlas = LazyGlyphAtlas::new(
            vec![FontSource::Swf(latin_face), FontSource::Swf(cjk_face)],
            256,
        );
        assert!(!atlas.is_dirty());

        let glyphs = atlas.layout_text("Leva 莱娅 ★", 24.0);
        assert!(atlas.is_dirty(), "packing new glyphs must mark atlas dirty");
        // 7 visible glyphs ('L','e','v','a','莱','娅','★'); spaces emit advance only.
        assert_eq!(glyphs.len(), 7);

        // Verify all 7 glyphs have positive dimensions, valid UVs, and non-overlapping atlas rects.
        for (i, g) in glyphs.iter().enumerate() {
            assert!(g.w > 0.0 && g.h > 0.0, "glyph {i} has non-positive size");
            assert!(g.u0 >= 0.0 && g.u1 > g.u0 && g.u1 <= 1.0);
            assert!(g.v0 >= 0.0 && g.v1 > g.v0 && g.v1 <= 1.0);
            for (j, other) in glyphs.iter().enumerate().skip(i + 1) {
                let overlaps =
                    g.u0 < other.u1 && g.u1 > other.u0 && g.v0 < other.v1 && g.v1 > other.v0;
                assert!(
                    !overlaps,
                    "distinct glyphs {i} and {j} must not overlap in atlas"
                );
            }
        }

        // Verify atlas RGBA8 stores pure white RGB (255,255,255) on all visible pixels.
        let mut opaque_count = 0usize;
        for px in atlas.pixels_rgba8().chunks_exact(4) {
            if px[3] > 0 {
                assert_eq!(px[0], 255);
                assert_eq!(px[1], 255);
                assert_eq!(px[2], 255);
                opaque_count += 1;
            }
        }
        assert!(opaque_count > 50);

        let (tw, th) = atlas.measure_text("Leva 莱娅 ★", 24.0);
        assert!(tw > 100.0 && th >= 24.0);

        atlas.mark_clean();
        assert!(!atlas.is_dirty());

        // Exercise bounded shelf reset on a tiny 64x64 atlas.
        let mut tiny_atlas = LazyGlyphAtlas::new(vec![], 64);
        let many = tiny_atlas.layout_text("★☆◆◇■□▲△●○", 20.0);
        assert!(!many.is_empty());
    }

    #[test]
    fn test_windows_serif_fallback_when_bhd_unavailable() {
        let mut en_atlas = load_font_chain(None, ResolvedLang::En);
        let en_glyphs = en_atlas.layout_text("Appearance Leva", 22.0);
        assert!(!en_glyphs.is_empty());
        assert!(en_atlas.is_dirty());

        let mut zh_atlas = load_font_chain(None, ResolvedLang::Zh);
        let zh_glyphs = zh_atlas.layout_text("外观 莱娅 (Leva)", 22.0);
        assert!(!zh_glyphs.is_empty());
        assert!(zh_atlas.is_dirty());
        let (w, h) = zh_atlas.measure_text("外观 莱娅 (Leva)", 22.0);
        assert!(w > 80.0 && h >= 22.0);
    }

    /// Live read-only integration test against local retail Nightreign `data0.bdt` + ME3 cache.
    /// Run explicitly via: `cargo test test_retail_nightreign_bhd5_ui_and_fonts_live -- --ignored`
    #[test]
    #[ignore]
    fn test_retail_nightreign_bhd5_ui_and_fonts_live() {
        use crate::assets::sblyt::sprites;
        use crate::assets::{default_game_dir, default_me3_cache_dir, load_vanilla_ui_assets};

        let game_dir = default_game_dir().expect("local Nightreign Game dir must exist");
        let cache_dir = default_me3_cache_dir().expect("local ME3 cache dir must exist");

        // 1. Verify SB_In_Game_0, SB_In_Game_1, and all 12 sprites in 01_common_h.sblytbnd.dcx.
        let bundle = load_vanilla_ui_assets(&game_dir, &cache_dir)
            .expect("retail VanillaUiBundle must extract cleanly");
        assert_eq!(bundle.atlas_0.width, 4096);
        assert_eq!(bundle.atlas_0.height, 4096);
        assert_eq!(bundle.atlas_0.dxgi_format, 98); // DXGI_FORMAT_BC7_UNORM
        assert_eq!(bundle.atlas_0.data.len(), 16_777_216);

        assert_eq!(bundle.atlas_1.width, 4096);
        assert_eq!(bundle.atlas_1.height, 4096);
        assert_eq!(bundle.atlas_1.dxgi_format, 98);
        assert_eq!(bundle.atlas_1.data.len(), 16_777_216);

        let all_sprites = [
            sprites::BG_07,
            sprites::BG_08,
            sprites::BG_09,
            sprites::MOTIF_02,
            sprites::MOTIF_03,
            sprites::RARITY_GOLD,
            sprites::RARITY_RED,
            sprites::EQU_MARK,
            sprites::CURSOR_00,
            sprites::CURSOR_01,
            sprites::LINE_00,
            sprites::LINE_02,
        ];
        for name in all_sprites {
            let st = bundle
                .layout
                .get(name)
                .unwrap_or_else(|| panic!("missing retail sprite {}", name));
            assert!(st.atlas_idx <= 1);
            assert!(st.u1 > st.u0 && st.v1 > st.v0);
            assert!(st.width > 0.0 && st.height > 0.0);
        }

        // 2. Verify direct DefineFont3 parsing of EU_Std (~910 glyphs) & SimplifiedChinese (~9,068 glyphs).
        let reader = RetailArchiveReader::open_from_me3_cache(&game_dir, &cache_dir)
            .expect("RetailArchiveReader must open local cache");

        let eu_bytes = reader
            .read_file("/font/EU_Std/font.gfx")
            .expect("read EU_Std/font.gfx");
        let eu_face = SwfFontFace::from_gfx_bytes(&eu_bytes).expect("parse EU_Std DefineFont3");
        assert!(
            eu_face.glyph_count() >= 900,
            "expected ~910 EU_Std glyphs, got {}",
            eu_face.glyph_count()
        );
        assert!(eu_face.has_glyph('A'));

        let zh_bytes = reader
            .read_file("/font/SimplifiedChinese/font.gfx")
            .expect("read SimplifiedChinese/font.gfx");
        let zh_face = SwfFontFace::from_gfx_bytes(&zh_bytes)
            .expect("parse SimplifiedChinese DefineFont3");
        assert!(
            zh_face.glyph_count() >= 9000,
            "expected ~9,068 SimplifiedChinese glyphs, got {}",
            zh_face.glyph_count()
        );
        assert!(zh_face.has_glyph('莱'));
        assert!(zh_face.has_glyph('娅'));

        // 3. Verify live multi-font layout & rasterization of mixed EN + ZH + missing symbol.
        let mut atlas = load_font_chain(Some(&reader), ResolvedLang::Zh);
        let glyphs = atlas.layout_text("Leva 莱娅 ★", 26.0);
        assert_eq!(glyphs.len(), 7);
        assert!(atlas.is_dirty());
        assert!(atlas
            .pixels_rgba8()
            .chunks_exact(4)
            .any(|px| px[3] > 200));
    }
}

use std::collections::HashMap;

use quick_xml::events::Event;
use quick_xml::Reader;

use crate::assets::bhd5::AssetError;

/// Verified retail Nightreign `01_common_h` SubTexture sprite names (`SB_In_Game_0` & `SB_In_Game_1`).
pub mod sprites {
    // Primary UI sprite constants (verified in `SB_In_Game_0` and `SB_In_Game_1`).
    pub const BG_07: &str = "MENU_In_bg_07.png";
    pub const BG_08: &str = "MENU_In_bg_08.png";
    pub const BG_09: &str = "MENU_In_bg_09.png";
    pub const BG_12: &str = "MENU_In_bg_12.png";
    pub const BG_13: &str = "MENU_In_bg_13.png";
    pub const MOTIF_02: &str = "MENU_In_Motif_02.png";
    pub const MOTIF_03: &str = "MENU_In_Motif_03.png";
    pub const RARITY_GOLD: &str = "MENU_In_RaritySlot_03.png";
    pub const RARITY_RED: &str = "MENU_In_RaritySlot_10.png";
    pub const EQU_MARK: &str = "MENU_EquMark.png";
    pub const CURSOR_00: &str = "MENU_In_Cursor_00.png";
    pub const CURSOR_01: &str = "MENU_In_Cursor_01.png";
    pub const LINE_00: &str = "MENU_In_Line_00.png";
    pub const LINE_02: &str = "MENU_In_Line_02.png";

    // Additional verified retail `SB_In_Game_0` & `SB_In_Game_1` UI sprites.
    pub const BG_18: &str = "MENU_In_bg_18.png";
    pub const BG_20: &str = "MENU_In_bg_20.png";
    pub const BG_22: &str = "MENU_In_bg_22.png";
    pub const BG_30: &str = "MENU_In_bg_30.png";
    pub const BG_31: &str = "MENU_In_bg_31.png";
    pub const BTN_00: &str = "MENU_In_btn_00.png";
    pub const CURSOR_06: &str = "MENU_In_Cursor_06.png";
    pub const CURSOR_07: &str = "MENU_In_Cursor_07.png";
    pub const LINE_03: &str = "MENU_In_Line_03.png";
    pub const LINE_04: &str = "MENU_In_Line_04.png";
    pub const MENU_LINE_00: &str = "MENU_Line_00.png";
    pub const TOP_BG: &str = "MENU_TopBg.png";
    pub const RARITY_WHITE: &str = "MENU_In_RaritySlot_00.png";
    pub const RARITY_BLUE: &str = "MENU_In_RaritySlot_01.png";
    pub const RARITY_PURPLE: &str = "MENU_In_RaritySlot_02.png";
    pub const MOTIF_04: &str = "MENU_In_Motif_04.png";
    pub const MOTIF_08: &str = "MENU_In_Motif_08.png";
    pub const MARK_03: &str = "MENU_In_Mark_03.png";
    pub const MARK_04: &str = "MENU_In_Mark_04.png";
    pub const MARK_05: &str = "MENU_In_Mark_05.png";
    pub const RESET_00: &str = "MENU_In_Reset_00.png";
    pub const INV_MARK: &str = "MENU_InvMark.png";
}

/// Normalized UV rectangle for a single sprite inside an atlas texture.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SubTexture {
    pub atlas_idx: usize,
    pub u0: f32,
    pub v0: f32,
    pub u1: f32,
    pub v1: f32,
    pub width: f32,
    pub height: f32,
}

/// Sprite UV catalog merged across one or more `SB_In_Game_*.layout` XML sheets.
#[derive(Debug, Default, Clone)]
pub struct AtlasLayout {
    pub textures: HashMap<String, SubTexture>,
}

impl AtlasLayout {
    /// Parses a FromSoft Scaleform `<TextureAtlas>` XML layout into normalized UV coordinates.
    pub fn parse_layout_xml(xml: &str, atlas_idx: usize) -> Result<AtlasLayout, AssetError> {
        let stripped = xml.strip_prefix('\u{FEFF}').unwrap_or(xml);
        let mut reader = Reader::from_str(stripped);
        reader.config_mut().trim_text(true);

        let mut atlas_w: Option<f32> = None;
        let mut atlas_h: Option<f32> = None;
        let mut textures = HashMap::new();

        loop {
            match reader.read_event() {
                Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                    let tag = e.name();
                    let tag_bytes = tag.as_ref();
                    if tag_bytes.eq_ignore_ascii_case(b"TextureAtlas") {
                        for attr in e.attributes().flatten() {
                            let key = attr.key.as_ref();
                            let val = attr
                                .unescape_value()
                                .map_err(|err| AssetError::XmlParse(err.to_string()))?;
                            if key.eq_ignore_ascii_case(b"width") {
                                atlas_w = parse_positive_f32(&val);
                            } else if key.eq_ignore_ascii_case(b"height") {
                                atlas_h = parse_positive_f32(&val);
                            }
                        }
                    } else if tag_bytes.eq_ignore_ascii_case(b"SubTexture") {
                        let aw = atlas_w.ok_or_else(|| {
                            AssetError::XmlParse(
                                "SubTexture encountered before valid TextureAtlas dimensions"
                                    .into(),
                            )
                        })?;
                        let ah = atlas_h.ok_or_else(|| {
                            AssetError::XmlParse(
                                "SubTexture encountered before valid TextureAtlas dimensions"
                                    .into(),
                            )
                        })?;

                        let mut name: Option<String> = None;
                        let mut x: Option<f32> = None;
                        let mut y: Option<f32> = None;
                        let mut width: Option<f32> = None;
                        let mut height: Option<f32> = None;

                        for attr in e.attributes().flatten() {
                            let key = attr.key.as_ref();
                            let val = attr
                                .unescape_value()
                                .map_err(|err| AssetError::XmlParse(err.to_string()))?;
                            if key.eq_ignore_ascii_case(b"name") {
                                name = Some(val.into_owned());
                            } else if key.eq_ignore_ascii_case(b"x") {
                                x = val.trim().parse::<f32>().ok();
                            } else if key.eq_ignore_ascii_case(b"y") {
                                y = val.trim().parse::<f32>().ok();
                            } else if key.eq_ignore_ascii_case(b"width") {
                                width = val.trim().parse::<f32>().ok();
                            } else if key.eq_ignore_ascii_case(b"height") {
                                height = val.trim().parse::<f32>().ok();
                            }
                        }

                        if let (Some(name), Some(x), Some(y), Some(w), Some(h)) =
                            (name, x, y, width, height)
                        {
                            if w > 0.0 && h > 0.0 && x.is_finite() && y.is_finite() {
                                let u0 = (x / aw).clamp(0.0, 1.0);
                                let v0 = (y / ah).clamp(0.0, 1.0);
                                let u1 = ((x + w) / aw).clamp(0.0, 1.0);
                                let v1 = ((y + h) / ah).clamp(0.0, 1.0);
                                textures.insert(
                                    name,
                                    SubTexture {
                                        atlas_idx,
                                        u0,
                                        v0,
                                        u1,
                                        v1,
                                        width: w,
                                        height: h,
                                    },
                                );
                            }
                        }
                    }
                }
                Ok(Event::Eof) => break,
                Err(err) => {
                    return Err(AssetError::XmlParse(format!(
                        "SBLYT XML error at pos {}: {}",
                        reader.error_position(),
                        err
                    )));
                }
                _ => {}
            }
        }

        if atlas_w.is_none() || atlas_h.is_none() {
            return Err(AssetError::XmlParse(
                "Missing valid <TextureAtlas width=... height=...> root element".into(),
            ));
        }

        Ok(AtlasLayout { textures })
    }

    /// Merges another parsed atlas sheet into this catalog (later entries overwrite duplicates).
    pub fn merge(&mut self, other: AtlasLayout) {
        self.textures.extend(other.textures);
    }

    /// Looks up a sprite by exact SubTexture name (e.g. `sprites::BG_07`).
    pub fn get(&self, name: &str) -> Option<&SubTexture> {
        self.textures.get(name)
    }
}

/// Free-function convenience wrapper matching `AtlasLayout::parse_layout_xml`.
pub fn parse_layout_xml(xml: &str, atlas_idx: usize) -> Result<AtlasLayout, AssetError> {
    AtlasLayout::parse_layout_xml(xml, atlas_idx)
}

fn parse_positive_f32(raw: &str) -> Option<f32> {
    let val = raw.trim().parse::<f32>().ok()?;
    (val.is_finite() && val > 0.0).then_some(val)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_sblyt_subtexture_uv_normalization() {
        let xml = r#"<TextureAtlas imagePath="SB_In_Game_1.tif" width="4096" height="4096">
            <SubTexture name="MENU_In_RaritySlot_00.png" x="3684" width="392" y="296" height="356" originalWidth="392" originalHeight="356" half="0"/>
            <SubTexture name="MENU_In_RaritySlot_03.png" x="1320" width="392" y="1040" height="356"/>
        </TextureAtlas>"#;

        let layout = AtlasLayout::parse_layout_xml(xml, 1).expect("valid SBLYT XML must parse");
        assert_eq!(layout.textures.len(), 2);

        let slot00 = layout
            .get("MENU_In_RaritySlot_00.png")
            .expect("MENU_In_RaritySlot_00.png present");
        assert_eq!(slot00.atlas_idx, 1);
        assert!((slot00.u0 - 3684.0 / 4096.0).abs() < 1e-6);
        assert!((slot00.v0 - 296.0 / 4096.0).abs() < 1e-6);
        assert!((slot00.u1 - (3684.0 + 392.0) / 4096.0).abs() < 1e-6);
        assert!((slot00.v1 - (296.0 + 356.0) / 4096.0).abs() < 1e-6);
        assert_eq!(slot00.width, 392.0);
        assert_eq!(slot00.height, 356.0);

        let gold = layout
            .get(sprites::RARITY_GOLD)
            .expect("MENU_In_RaritySlot_03.png present");
        assert_eq!(gold.atlas_idx, 1);
        assert!((gold.u0 - 1320.0 / 4096.0).abs() < 1e-6);
        assert!((gold.v0 - 1040.0 / 4096.0).abs() < 1e-6);

        // Verify merge across two sheets preserves atlas_idx per sheet.
        let xml0 = r#"<TextureAtlas width="4096" height="4096">
            <SubTexture name="MENU_In_bg_07.png" x="0" y="0" width="1052" height="1660"/>
        </TextureAtlas>"#;
        let mut combined = parse_layout_xml(xml0, 0).unwrap();
        combined.merge(layout);
        assert_eq!(combined.get(sprites::BG_07).unwrap().atlas_idx, 0);
        assert_eq!(combined.get(sprites::RARITY_GOLD).unwrap().atlas_idx, 1);
    }
}

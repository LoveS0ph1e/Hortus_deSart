pub mod bhd5;
pub mod font_gfx;
pub mod sblyt;

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use crate::i18n::ResolvedLang;

/// Retail Nightreign vanilla UI textures (`SB_In_Game_0` & `SB_In_Game_1`, native BC7 mip-0)
/// paired with their merged `SubTexture` UV catalog.
#[derive(Debug, Clone)]
pub struct VanillaUiBundle {
    pub atlas_0: bhd5::DdsSlice,
    pub atlas_1: bhd5::DdsSlice,
    pub layout: sblyt::AtlasLayout,
}

/// Decoded RGBA8 image ready for DX12 SRV upload (used for skin previews, portraits, backdrops,
/// origin logos, and optional `appearance_icon.png`).
#[derive(Debug, Clone)]
pub struct DecodedRgbaImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Returns `%LOCALAPPDATA%\garyttierney\me3\cache` when present on disk.
pub fn default_me3_cache_dir() -> Option<PathBuf> {
    let local_app_data = env::var_os("LOCALAPPDATA")?;
    let path = PathBuf::from(local_app_data)
        .join("garyttierney")
        .join("me3")
        .join("cache");
    path.is_dir().then_some(path)
}

/// Locates the Nightreign `Game` directory containing `data0.bdt`.
///
/// Checks `NIGHTREIGN_GAME_DIR` (if set), then the current executable's directory
/// (exact match when running inside `nightreign.exe`), then standard Steam library roots.
pub fn default_game_dir() -> Option<PathBuf> {
    if let Some(dir) = env::var_os("NIGHTREIGN_GAME_DIR").map(PathBuf::from) {
        if dir.join("data0.bdt").is_file() || dir.join("nightreign.exe").is_file() {
            return Some(dir);
        }
    }

    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            if dir.join("data0.bdt").is_file() {
                return Some(dir.to_path_buf());
            }
        }
    }

    let relative_candidates = [
        r"Program Files (x86)\Steam\steamapps\common\ELDEN RING NIGHTREIGN\Game",
        r"Program Files\Steam\steamapps\common\ELDEN RING NIGHTREIGN\Game",
        r"Steam\steamapps\common\ELDEN RING NIGHTREIGN\Game",
        r"SteamLibrary\steamapps\common\ELDEN RING NIGHTREIGN\Game",
        r"Games\Steam\steamapps\common\ELDEN RING NIGHTREIGN\Game",
    ];
    for drive in ['C', 'D', 'E', 'F', 'G', 'H'] {
        let root = format!("{drive}:\\");
        for rel in relative_candidates {
            let candidate = PathBuf::from(&root).join(rel);
            if candidate.join("data0.bdt").is_file() {
                return Some(candidate);
            }
        }
    }

    None
}

/// Extracts ONLY `SB_In_Game_0`, `SB_In_Game_1`, and their `01_common_h.sblytbnd.dcx` layout XMLs
/// from retail `data0.bdt` via ME3's decrypted `.bhd.zz` cache. Returns `None` cleanly on any failure.
pub fn load_vanilla_ui_assets(game_dir: &Path, me3_cache_dir: &Path) -> Option<VanillaUiBundle> {
    let reader = match bhd5::RetailArchiveReader::open_from_me3_cache(game_dir, me3_cache_dir) {
        Ok(r) => r,
        Err(err) => {
            log::warn!(
                "Retail BHD5 archive unavailable (game_dir={}, cache_dir={}): {}; using procedural UI fallback",
                game_dir.display(),
                me3_cache_dir.display(),
                err
            );
            return None;
        }
    };
    load_vanilla_ui_assets_from_reader(&reader)
}

/// Opens the retail BHD5 reader once and loads both the vanilla UI atlas bundle and the
/// `DefineFont3` + Windows-serif `LazyGlyphAtlas` font chain.
pub fn load_vanilla_bundle_and_fonts(
    game_dir: &Path,
    me3_cache_dir: &Path,
    lang: ResolvedLang,
) -> (Option<VanillaUiBundle>, font_gfx::LazyGlyphAtlas) {
    let reader = match bhd5::RetailArchiveReader::open_from_me3_cache(game_dir, me3_cache_dir) {
        Ok(r) => Some(r),
        Err(err) => {
            log::warn!(
                "Retail BHD5 archive unavailable (game_dir={}, cache_dir={}): {}; falling back to procedural UI + Windows serif fonts",
                game_dir.display(),
                me3_cache_dir.display(),
                err
            );
            None
        }
    };

    let bundle = reader
        .as_ref()
        .and_then(load_vanilla_ui_assets_from_reader);
    let atlas = font_gfx::load_font_chain(reader.as_ref(), lang);
    (bundle, atlas)
}

fn load_vanilla_ui_assets_from_reader(reader: &bhd5::RetailArchiveReader) -> Option<VanillaUiBundle> {
    let sblyt_bytes = match reader.read_file("/menu/01_common_h.sblytbnd.dcx") {
        Ok(b) => b,
        Err(err) => {
            log::warn!("Failed to read /menu/01_common_h.sblytbnd.dcx: {}", err);
            return None;
        }
    };
    let entries = match bhd5::parse_bnd4_entries(&sblyt_bytes) {
        Ok(e) => e,
        Err(err) => {
            log::warn!("Failed to parse 01_common_h.sblytbnd BND4: {}", err);
            return None;
        }
    };

    let mut layout = sblyt::AtlasLayout::default();
    let mut loaded_0 = false;
    let mut loaded_1 = false;
    for (name, bytes) in entries {
        let lower = name.to_ascii_lowercase();
        if lower.ends_with("sb_in_game_0.layout") {
            let xml = String::from_utf8_lossy(&bytes);
            match sblyt::AtlasLayout::parse_layout_xml(&xml, 0) {
                Ok(parsed) => {
                    layout.merge(parsed);
                    loaded_0 = true;
                }
                Err(err) => log::warn!("Failed to parse SB_In_Game_0.layout: {}", err),
            }
        } else if lower.ends_with("sb_in_game_1.layout") {
            let xml = String::from_utf8_lossy(&bytes);
            match sblyt::AtlasLayout::parse_layout_xml(&xml, 1) {
                Ok(parsed) => {
                    layout.merge(parsed);
                    loaded_1 = true;
                }
                Err(err) => log::warn!("Failed to parse SB_In_Game_1.layout: {}", err),
            }
        }
    }
    if !loaded_0 || !loaded_1 {
        log::warn!(
            "Missing SB_In_Game layout sheets (loaded_0={}, loaded_1={})",
            loaded_0,
            loaded_1
        );
        return None;
    }

    // Extract ONLY SB_In_Game_0 and SB_In_Game_1 from the 70 MB TPF and drop the TPF immediately.
    let mut extracted = {
        let tpf_bytes = match reader.read_file("/menu/01_common_h.tpf.dcx") {
            Ok(b) => b,
            Err(err) => {
                log::warn!("Failed to read /menu/01_common_h.tpf.dcx: {}", err);
                return None;
            }
        };
        match bhd5::extract_tpf_dds(&tpf_bytes, &["SB_In_Game_0", "SB_In_Game_1"]) {
            Ok(map) => map,
            Err(err) => {
                log::warn!("Failed to extract SB_In_Game_0/1 from TPF: {}", err);
                return None;
            }
        }
    };

    let atlas_0 = extracted.remove("SB_In_Game_0")?;
    let atlas_1 = extracted.remove("SB_In_Game_1")?;

    log::info!(
        "Loaded vanilla UI bundle: SB_In_Game_0 ({}x{}, DXGI {}), SB_In_Game_1 ({}x{}, DXGI {}), {} sprites",
        atlas_0.width,
        atlas_0.height,
        atlas_0.dxgi_format,
        atlas_1.width,
        atlas_1.height,
        atlas_1.dxgi_format,
        layout.textures.len()
    );

    Some(VanillaUiBundle {
        atlas_0,
        atlas_1,
        layout,
    })
}

/// Decodes an RGBA8 PNG file from disk (preserving full alpha transparency).
pub fn load_png_rgba(path: &Path) -> Option<DecodedRgbaImage> {
    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(err) => {
            log::debug!("Unable to read PNG '{}': {}", path.display(), err);
            return None;
        }
    };
    match image::load_from_memory_with_format(&bytes, image::ImageFormat::Png) {
        Ok(img) => {
            let rgba = img.to_rgba8();
            let (width, height) = rgba.dimensions();
            Some(DecodedRgbaImage {
                width,
                height,
                rgba: rgba.into_raw(),
            })
        }
        Err(err) => {
            log::warn!("Failed to decode PNG '{}': {}", path.display(), err);
            None
        }
    }
}

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::i18n::ResolvedLang;

pub const ME3_HOST_CONFIG_ENV: &str = "ME3_LAUNCHER_HOST_CONFIG_PATH";
pub const FALLBACK_PART_ID_MIN: u16 = 4000;
pub const FALLBACK_PART_ID_MAX: u16 = 4999;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkinRarity {
    Red,
    Gold,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SoundProfile {
    #[default]
    Inherit,
    DuchessDarknessHeels,
    LightCloth,
    LeatherBoots,
    HeavyArmor,
    Barefoot,
    Custom {
        hero_id: u8,
        hero_skin: u8,
        shoes: u16,
        tops: Option<u16>,
        bottoms: Option<u16>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BloodVfx {
    #[default]
    Inherit,
    Red,
    White,
    Blue,
}

impl BloodVfx {
    pub const fn variation_value(self) -> Option<u8> {
        match self {
            Self::Inherit => None,
            Self::Red => Some(0),
            Self::White => Some(1),
            Self::Blue => Some(2),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FootprintDecal {
    #[default]
    Inherit,
    FeminineBoot,
    Boot,
    HeavyBoot,
    Talons,
    Barefoot,
    Custom(i32),
}

impl FootprintDecal {
    pub const fn decal_base_id(self) -> Option<i32> {
        match self {
            Self::Inherit => None,
            Self::FeminineBoot => Some(110),
            Self::Boot => Some(111),
            Self::HeavyBoot => Some(112),
            Self::Talons => Some(161),
            Self::Barefoot => Some(100),
            Self::Custom(id) => Some(id),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SkinFeelConfig {
    pub sound_profile: SoundProfile,
    pub blood_vfx: BloodVfx,
    pub suppress_ceramics: bool,
    pub footprint_decal: FootprintDecal,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkinEntry {
    pub id: String,
    pub part_id: u16,
    pub name: String,
    pub name_zh: Option<String>,
    pub package_dir: PathBuf,
    pub icon_path: Option<PathBuf>,
    pub portrait_path: Option<PathBuf>,
    pub backdrop_path: Option<PathBuf>,
    pub origin_logo_path: Option<PathBuf>,
    pub hide_vanilla_head: bool,
    pub rarity: SkinRarity,
    pub feel: SkinFeelConfig,
}

impl SkinEntry {
    pub fn display_name(&self, lang: ResolvedLang) -> &str {
        match lang {
            ResolvedLang::Zh => self
                .name_zh
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&self.name),
            ResolvedLang::En => &self.name,
        }
    }

    pub fn bd_partsbnd_path(&self) -> PathBuf {
        self.package_dir
            .join("parts")
            .join(format!("bd_m_{:04}.partsbnd.dcx", self.part_id))
    }

    pub fn has_bd_partsbnd_on_disk(&self) -> bool {
        self.bd_partsbnd_path().is_file()
    }
}

#[derive(Debug, Deserialize)]
struct AttachConfigToml {
    #[serde(default)]
    packages: Vec<AttachPackageToml>,
    #[serde(default)]
    profile: Option<AttachProfileToml>,
}

#[derive(Debug, Deserialize)]
struct AttachProfileToml {
    #[serde(default)]
    packages: Vec<AttachPackageToml>,
}

#[derive(Debug, Deserialize)]
struct AttachPackageToml {
    #[serde(default, alias = "source")]
    path: Option<String>,
    #[serde(default = "default_true")]
    enabled: bool,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawSoundProfile {
    Preset(String),
    Custom {
        hero_id: u8,
        hero_skin: u8,
        shoes: u16,
        #[serde(default)]
        tops: Option<u16>,
        #[serde(default)]
        bottoms: Option<u16>,
    },
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawFootprintDecal {
    Preset(String),
    CustomId(i32),
    CustomObj { custom: i32 },
}

#[derive(Debug, Deserialize)]
struct WardrobeSkinManifest {
    #[serde(default)]
    schema_version: Option<u32>,
    #[serde(default)]
    id: Option<String>,
    part_id: u16,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    name_zh: Option<String>,
    #[serde(default)]
    icon: Option<String>,
    #[serde(default)]
    portrait: Option<String>,
    #[serde(default)]
    backdrop: Option<String>,
    #[serde(default)]
    origin_logo: Option<String>,
    #[serde(default = "default_true")]
    hide_vanilla_head: bool,
    #[serde(default)]
    rarity: Option<String>,
    #[serde(default)]
    sound_profile: Option<RawSoundProfile>,
    #[serde(default)]
    blood_vfx: Option<String>,
    #[serde(default)]
    suppress_ceramics: Option<bool>,
    #[serde(default)]
    footprint_decal: Option<RawFootprintDecal>,
}

fn default_true() -> bool {
    true
}

/// Normalizes a path value read from `ME3_LAUNCHER_HOST_CONFIG_PATH`.
///
/// `me3 0.11.0` sets the environment variable with literal surrounding double quotes and
/// JSON-escaped backslashes (e.g. `"C:\\Users\\...\\.tmpIB3XVA"`), which causes Windows
/// `fs::read_to_string` to fail with `os error 123` unless unquoted and unescaped first.
pub fn normalize_env_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    let normalized = if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        if let Ok(unescaped) = serde_json::from_str::<String>(trimmed) {
            unescaped
        } else {
            let inner = &trimmed[1..trimmed.len() - 1];
            if inner.starts_with("\\\\") {
                format!("\\\\{}", inner[2..].replace("\\\\", "\\"))
            } else {
                inner.replace("\\\\", "\\")
            }
        }
    } else {
        trimmed.to_string()
    };

    let final_str = normalized.trim();
    if final_str.is_empty() {
        None
    } else {
        Some(PathBuf::from(final_str))
    }
}

pub fn discover_skins_from_env(dll_dir: &Path) -> Vec<SkinEntry> {
    let attach_cfg = env::var_os(ME3_HOST_CONFIG_ENV).and_then(|os| match os.to_str() {
        Some(s) => normalize_env_path(s),
        None => (!os.is_empty()).then(|| PathBuf::from(os)),
    });
    let fallback_parent = dll_dir.parent().unwrap_or(dll_dir);
    discover_skins(attach_cfg.as_deref(), fallback_parent)
}

pub fn discover_skins(attach_cfg_path: Option<&Path>, fallback_parent: &Path) -> Vec<SkinEntry> {
    let package_dirs = match attach_cfg_path.and_then(load_package_dirs_from_attach_config) {
        Some(dirs) => dirs,
        None => collect_fallback_child_dirs(fallback_parent),
    };

    // Deduplicate by part_id: manifest entries always win over regex fallback entries.
    // BTreeMap ensures deterministic ascending ordering by part_id.
    let mut by_part_id: BTreeMap<u16, (bool, SkinEntry)> = BTreeMap::new();

    for pkg_dir in package_dirs {
        if !pkg_dir.is_dir() {
            continue;
        }

        if let Some(entry) = load_manifest_entry(&pkg_dir) {
            insert_entry(&mut by_part_id, entry, true);
            continue;
        }

        for entry in scan_fallback_entries(&pkg_dir) {
            insert_entry(&mut by_part_id, entry, false);
        }
    }

    by_part_id
        .into_values()
        .map(|(_, entry)| entry)
        .collect()
}

fn insert_entry(
    by_part_id: &mut BTreeMap<u16, (bool, SkinEntry)>,
    entry: SkinEntry,
    is_manifest: bool,
) {
    match by_part_id.get(&entry.part_id) {
        None => {
            by_part_id.insert(entry.part_id, (is_manifest, entry));
        }
        Some((existing_is_manifest, _)) => {
            if !*existing_is_manifest && is_manifest {
                by_part_id.insert(entry.part_id, (true, entry));
            }
        }
    }
}

fn load_package_dirs_from_attach_config(attach_cfg_path: &Path) -> Option<Vec<PathBuf>> {
    let raw = match fs::read_to_string(attach_cfg_path) {
        Ok(content) => content,
        Err(err) => {
            log::warn!(
                "Unable to read ME3 attach config '{}': {}; falling back to sibling scan",
                attach_cfg_path.display(),
                err
            );
            return None;
        }
    };

    let stripped = raw.strip_prefix('\u{FEFF}').unwrap_or(&raw);
    let parsed: AttachConfigToml = match toml::from_str(stripped) {
        Ok(cfg) => cfg,
        Err(err) => {
            log::warn!(
                "Unable to parse ME3 attach config '{}': {}; falling back to sibling scan",
                attach_cfg_path.display(),
                err
            );
            return None;
        }
    };

    let base_dir = attach_cfg_path.parent().unwrap_or_else(|| Path::new("."));
    let mut dirs = Vec::new();
    let iter = parsed
        .packages
        .into_iter()
        .chain(parsed.profile.into_iter().flat_map(|p| p.packages));

    for pkg in iter {
        if !pkg.enabled {
            continue;
        }
        let Some(path_str) = pkg.path.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
        else {
            continue;
        };
        let p = PathBuf::from(path_str);
        let resolved = if p.is_absolute() {
            p
        } else {
            base_dir.join(p)
        };
        dirs.push(resolved);
    }

    Some(dirs)
}

fn collect_fallback_child_dirs(parent: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(parent) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = entries
        .filter_map(|res| res.ok())
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    dirs
}

fn non_empty_trimmed(opt: Option<&str>) -> Option<&str> {
    opt.map(str::trim).filter(|s| !s.is_empty())
}

fn resolve_manifest_asset(package_dir: &Path, rel: Option<&str>) -> Option<PathBuf> {
    non_empty_trimmed(rel).map(|p| {
        let path = PathBuf::from(p);
        if path.is_absolute() {
            path
        } else {
            package_dir.join(path)
        }
    })
}

fn parse_rarity(raw: Option<&str>) -> SkinRarity {
    match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("red") => SkinRarity::Red,
        _ => SkinRarity::Gold,
    }
}

fn parse_sound_profile(raw: Option<RawSoundProfile>, manifest_path: &Path) -> SoundProfile {
    match raw {
        None => SoundProfile::Inherit,
        Some(RawSoundProfile::Custom {
            hero_id,
            hero_skin,
            shoes,
            tops,
            bottoms,
        }) => SoundProfile::Custom {
            hero_id,
            hero_skin,
            shoes,
            tops,
            bottoms,
        },
        Some(RawSoundProfile::Preset(name)) => match name.trim().to_ascii_lowercase().as_str() {
            "" | "inherit" => SoundProfile::Inherit,
            "duchess_darkness_heels" => SoundProfile::DuchessDarknessHeels,
            "light_cloth" => SoundProfile::LightCloth,
            "leather_boots" => SoundProfile::LeatherBoots,
            "heavy_armor" => SoundProfile::HeavyArmor,
            "barefoot" => SoundProfile::Barefoot,
            other => {
                log::warn!(
                    "Unknown sound_profile '{}' in '{}'; falling back to inherit",
                    other,
                    manifest_path.display()
                );
                SoundProfile::Inherit
            }
        },
    }
}

fn parse_blood_vfx(raw: Option<&str>, manifest_path: &Path) -> BloodVfx {
    match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        None | Some("") | Some("inherit") => BloodVfx::Inherit,
        Some("red") => BloodVfx::Red,
        Some("white") => BloodVfx::White,
        Some("blue") => BloodVfx::Blue,
        Some(other) => {
            log::warn!(
                "Unknown blood_vfx '{}' in '{}'; falling back to inherit",
                other,
                manifest_path.display()
            );
            BloodVfx::Inherit
        }
    }
}

fn parse_footprint_decal(raw: Option<RawFootprintDecal>, manifest_path: &Path) -> FootprintDecal {
    match raw {
        None => FootprintDecal::Inherit,
        Some(RawFootprintDecal::CustomId(id)) | Some(RawFootprintDecal::CustomObj { custom: id }) => {
            FootprintDecal::Custom(id)
        }
        Some(RawFootprintDecal::Preset(name)) => match name.trim().to_ascii_lowercase().as_str() {
            "" | "inherit" => FootprintDecal::Inherit,
            "feminine_boot" => FootprintDecal::FeminineBoot,
            "boot" => FootprintDecal::Boot,
            "heavy_boot" => FootprintDecal::HeavyBoot,
            "talons" => FootprintDecal::Talons,
            "barefoot" => FootprintDecal::Barefoot,
            other => {
                log::warn!(
                    "Unknown footprint_decal '{}' in '{}'; falling back to inherit",
                    other,
                    manifest_path.display()
                );
                FootprintDecal::Inherit
            }
        },
    }
}

fn load_manifest_entry(package_dir: &Path) -> Option<SkinEntry> {
    let manifest_path = package_dir.join("wardrobe_skin.json");
    if !manifest_path.is_file() {
        return None;
    }

    let raw = match fs::read_to_string(&manifest_path) {
        Ok(content) => content,
        Err(err) => {
            log::warn!(
                "Failed to read '{}': {}",
                manifest_path.display(),
                err
            );
            return None;
        }
    };

    let stripped = raw.strip_prefix('\u{FEFF}').unwrap_or(&raw);
    let manifest: WardrobeSkinManifest = match serde_json::from_str(stripped) {
        Ok(m) => m,
        Err(err) => {
            log::warn!(
                "Invalid JSON in '{}': {}",
                manifest_path.display(),
                err
            );
            return None;
        }
    };

    if manifest.part_id == 0 || manifest.part_id > 9999 {
        log::warn!(
            "Invalid part_id {} in '{}'; expected 1..=9999",
            manifest.part_id,
            manifest_path.display()
        );
        return None;
    }

    if let Some(ver) = manifest.schema_version {
        if ver != 1 {
            log::warn!(
                "Unexpected schema_version {} in '{}' (continuing with v1 parser)",
                ver,
                manifest_path.display()
            );
        }
    }

    let folder_name = package_dir
        .file_name()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("skin_{:04}", manifest.part_id));

    let id = non_empty_trimmed(manifest.id.as_deref())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| slugify(&folder_name, manifest.part_id));

    let name = non_empty_trimmed(manifest.name.as_deref())
        .map(ToOwned::to_owned)
        .unwrap_or(folder_name);

    let name_zh = non_empty_trimmed(manifest.name_zh.as_deref()).map(ToOwned::to_owned);

    let icon_path = resolve_manifest_asset(package_dir, manifest.icon.as_deref());
    let portrait_path = resolve_manifest_asset(package_dir, manifest.portrait.as_deref())
        .or_else(|| icon_path.clone());
    let backdrop_path = resolve_manifest_asset(package_dir, manifest.backdrop.as_deref());
    let origin_logo_path = resolve_manifest_asset(package_dir, manifest.origin_logo.as_deref());

    let sound_profile = parse_sound_profile(manifest.sound_profile, &manifest_path);
    let blood_vfx = parse_blood_vfx(manifest.blood_vfx.as_deref(), &manifest_path);
    let suppress_ceramics = manifest
        .suppress_ceramics
        .unwrap_or(blood_vfx != BloodVfx::Inherit);
    let footprint_decal = parse_footprint_decal(manifest.footprint_decal, &manifest_path);

    Some(SkinEntry {
        id,
        part_id: manifest.part_id,
        name,
        name_zh,
        package_dir: package_dir.to_path_buf(),
        icon_path,
        portrait_path,
        backdrop_path,
        origin_logo_path,
        hide_vanilla_head: manifest.hide_vanilla_head,
        rarity: parse_rarity(manifest.rarity.as_deref()),
        feel: SkinFeelConfig {
            sound_profile,
            blood_vfx,
            suppress_ceramics,
            footprint_decal,
        },
    })
}

fn scan_fallback_entries(package_dir: &Path) -> Vec<SkinEntry> {
    let parts_dir = package_dir.join("parts");
    let Ok(read_dir) = fs::read_dir(&parts_dir) else {
        return Vec::new();
    };

    let mut found_ids: Vec<u16> = read_dir
        .filter_map(|res| res.ok())
        .filter(|e| e.path().is_file())
        .filter_map(|e| {
            let name = e.file_name();
            parse_fallback_bd_part_id(name.to_str()?)
        })
        .collect();
    found_ids.sort_unstable();
    found_ids.dedup();

    if found_ids.is_empty() {
        return Vec::new();
    }

    let folder_name = package_dir
        .file_name()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("skin_{:04}", found_ids[0]));

    let existing_file = |name: &str| {
        let p = package_dir.join(name);
        p.is_file().then_some(p)
    };
    let icon_path = existing_file("preview.png");
    let portrait_path = existing_file("portrait.png").or_else(|| icon_path.clone());
    let backdrop_path = existing_file("backdrop.png");
    let origin_logo_path = existing_file("origin_logo.png");

    let multi = found_ids.len() > 1;
    found_ids
        .into_iter()
        .map(|part_id| {
            let base_slug = slugify(&folder_name, part_id);
            let id = if multi {
                format!("{base_slug}_{part_id:04}")
            } else {
                base_slug
            };
            let name = if multi {
                format!("{folder_name} ({part_id:04})")
            } else {
                folder_name.clone()
            };
            SkinEntry {
                id,
                part_id,
                name,
                name_zh: None,
                package_dir: package_dir.to_path_buf(),
                icon_path: icon_path.clone(),
                portrait_path: portrait_path.clone(),
                backdrop_path: backdrop_path.clone(),
                origin_logo_path: origin_logo_path.clone(),
                hide_vanilla_head: true,
                rarity: SkinRarity::Gold,
                feel: SkinFeelConfig::default(),
            }
        })
        .collect()
}

fn parse_fallback_bd_part_id(file_name: &str) -> Option<u16> {
    let lower = file_name.to_ascii_lowercase();
    let rest = lower.strip_prefix("bd_m_")?;
    let digits = rest.strip_suffix(".partsbnd.dcx")?;
    if digits.len() != 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let part_id: u16 = digits.parse().ok()?;
    if (FALLBACK_PART_ID_MIN..=FALLBACK_PART_ID_MAX).contains(&part_id) {
        Some(part_id)
    } else {
        None
    }
}

fn slugify(raw: &str, part_id: u16) -> String {
    let mut slug = String::with_capacity(raw.len());
    let mut prev_sep = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_sep = false;
        } else if !prev_sep && !slug.is_empty() {
            slug.push('_');
            prev_sep = true;
        }
    }
    let trimmed = slug.trim_matches('_');
    if trimmed.is_empty() {
        format!("skin_{part_id:04}")
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn touch_file(path: &Path, content: &[u8]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }

    #[test]
    fn test_parse_me3_attach_config_and_wardrobe_json() {
        let root = tempdir().unwrap();
        let leva_dir = root.path().join("Leva");
        let disabled_dir = root.path().join("DisabledSkin");

        touch_file(
            &leva_dir.join("parts").join("bd_m_4045.partsbnd.dcx"),
            b"stub",
        );
        touch_file(&leva_dir.join("preview.png"), b"png");
        touch_file(&leva_dir.join("origin_logo.png"), b"png");
        touch_file(
            &leva_dir.join("wardrobe_skin.json"),
            r#"{
                "schema_version": 1,
                "id": "leva_default",
                "part_id": 4045,
                "name": "Leva",
                "name_zh": "莱娅 (Leva)",
                "icon": "preview.png",
                "origin_logo": "origin_logo.png",
                "hide_vanilla_head": true,
                "rarity": "gold",
                "heroes": "all"
            }"#
            .as_bytes(),
        );

        touch_file(
            &disabled_dir.join("parts").join("bd_m_4099.partsbnd.dcx"),
            b"stub",
        );
        touch_file(
            &disabled_dir.join("wardrobe_skin.json"),
            br#"{
                "schema_version": 1,
                "id": "disabled_skin",
                "part_id": 4099,
                "name": "Disabled",
                "rarity": "gold"
            }"#,
        );

        let attach_cfg = root.path().join("attach_config.toml");
        touch_file(
            &attach_cfg,
            br#"
[[packages]]
id = "Leva"
path = "./Leva"
enabled = true

[[packages]]
id = "DisabledSkin"
path = "./DisabledSkin"
enabled = false
"#,
        );

        let skins = discover_skins(Some(&attach_cfg), root.path());
        assert_eq!(skins.len(), 1);
        let leva = &skins[0];
        assert_eq!(leva.id, "leva_default");
        assert_eq!(leva.part_id, 4045);
        assert_eq!(leva.name, "Leva");
        assert_eq!(leva.name_zh.as_deref(), Some("莱娅 (Leva)"));
        assert_eq!(leva.display_name(ResolvedLang::En), "Leva");
        assert_eq!(leva.display_name(ResolvedLang::Zh), "莱娅 (Leva)");
        assert_eq!(leva.rarity, SkinRarity::Gold);
        assert!(leva.hide_vanilla_head);
        assert!(leva.has_bd_partsbnd_on_disk());
        assert_eq!(leva.icon_path, Some(leva_dir.join("preview.png")));
        // Portrait falls back to icon_path when omitted from JSON.
        assert_eq!(leva.portrait_path, Some(leva_dir.join("preview.png")));
        assert_eq!(leva.backdrop_path, None);
        assert_eq!(leva.origin_logo_path, Some(leva_dir.join("origin_logo.png")));
    }

    #[test]
    fn test_fallback_scan_4000_range_without_json() {
        let root = tempdir().unwrap();

        // Package without wardrobe_skin.json containing a valid 4000-range skin,
        // a `_l` mirror (must be ignored), and a 5000-range vanilla slot (must be ignored).
        let custom_dir = root.path().join("KlukaiMod");
        touch_file(
            &custom_dir.join("parts").join("bd_m_4102.partsbnd.dcx"),
            b"stub",
        );
        touch_file(
            &custom_dir.join("parts").join("bd_m_4102_l.partsbnd.dcx"),
            b"stub",
        );
        touch_file(
            &custom_dir.join("parts").join("bd_m_5030.partsbnd.dcx"),
            b"stub",
        );

        // Second package with manifest claiming the SAME part_id 4102 -> manifest must win!
        let manifest_override = root.path().join("ZZZ_ManifestWins");
        touch_file(
            &manifest_override.join("parts").join("bd_m_4102.partsbnd.dcx"),
            b"stub",
        );
        touch_file(
            &manifest_override.join("wardrobe_skin.json"),
            br#"{"schema_version":1,"id":"klukai_manifest","part_id":4102,"name":"Klukai","rarity":"gold"}"#,
        );

        // Another fallback-only package at 4050 -> should sort before 4102.
        let earlier_dir = root.path().join("AlphaSkin");
        touch_file(
            &earlier_dir.join("parts").join("bd_m_4050.partsbnd.dcx"),
            b"stub",
        );

        let skins = discover_skins(None, root.path());
        assert_eq!(skins.len(), 2);

        assert_eq!(skins[0].part_id, 4050);
        assert_eq!(skins[0].name, "AlphaSkin");
        assert!(skins[0].hide_vanilla_head);
        assert_eq!(skins[0].rarity, SkinRarity::Gold);
        assert!(skins[0].has_bd_partsbnd_on_disk());

        assert_eq!(skins[1].part_id, 4102);
        assert_eq!(skins[1].id, "klukai_manifest");
        assert_eq!(skins[1].name, "Klukai");
    }

    #[test]
    fn test_optional_portrait_fallback_and_backdrop() {
        let root = tempdir().unwrap();

        // Case 1: explicit portrait + backdrop present in JSON.
        let full_dir = root.path().join("SkinWithPortraitAndBackdrop");
        touch_file(
            &full_dir.join("parts").join("bd_m_4045.partsbnd.dcx"),
            b"stub",
        );
        touch_file(
            &full_dir.join("wardrobe_skin.json"),
            br#"{
                "schema_version": 1,
                "id": "leva_full",
                "part_id": 4045,
                "name": "Leva",
                "icon": "preview.png",
                "portrait": "portrait.png",
                "backdrop": "backdrop.png",
                "rarity": "gold"
            }"#,
        );

        // Case 2: portrait omitted / backdrop omitted -> portrait falls back to icon_path.
        let minimal_dir = root.path().join("SkinIconOnly");
        touch_file(
            &minimal_dir.join("parts").join("bd_m_4046.partsbnd.dcx"),
            b"stub",
        );
        touch_file(
            &minimal_dir.join("wardrobe_skin.json"),
            br#"{
                "schema_version": 1,
                "id": "icon_only",
                "part_id": 4046,
                "name": "IconOnly",
                "icon": "preview.png",
                "rarity": "red"
            }"#,
        );

        let skins = discover_skins(None, root.path());
        assert_eq!(skins.len(), 2);

        let s0 = &skins[0];
        assert_eq!(s0.part_id, 4045);
        assert_eq!(s0.icon_path, Some(full_dir.join("preview.png")));
        assert_eq!(s0.portrait_path, Some(full_dir.join("portrait.png")));
        assert_eq!(s0.backdrop_path, Some(full_dir.join("backdrop.png")));

        let s1 = &skins[1];
        assert_eq!(s1.part_id, 4046);
        assert_eq!(s1.rarity, SkinRarity::Red);
        assert_eq!(s1.icon_path, Some(minimal_dir.join("preview.png")));
        assert_eq!(s1.portrait_path, Some(minimal_dir.join("preview.png")));
        assert_eq!(s1.backdrop_path, None);
    }

    #[test]
    fn test_normalize_me3_host_config_env_path_strips_quotes_and_escapes() {
        // Exact format emitted by `me3 0.11.0`: literal quotes + JSON-escaped `\\`.
        let me3_raw = r#""C:\\Users\\Player\\AppData\\Local\\garyttierney\\me3\\cache\\.tmpIB3XVA""#;
        assert_eq!(
            normalize_env_path(me3_raw),
            Some(PathBuf::from(
                r"C:\Users\Player\AppData\Local\garyttierney\me3\cache\.tmpIB3XVA"
            ))
        );

        // Quoted path with unescaped single backslashes (non-JSON).
        let quoted_single = r#"  "C:\Users\Player\me3\attach.toml"  "#;
        assert_eq!(
            normalize_env_path(quoted_single),
            Some(PathBuf::from(r"C:\Users\Player\me3\attach.toml"))
        );

        // Plain unquoted path stays untouched.
        let plain = r"D:\Mods\Nightreign\attach.toml";
        assert_eq!(
            normalize_env_path(plain),
            Some(PathBuf::from(r"D:\Mods\Nightreign\attach.toml"))
        );

        // Empty / whitespace / empty quoted strings yield None.
        assert_eq!(normalize_env_path(""), None);
        assert_eq!(normalize_env_path("   "), None);
        assert_eq!(normalize_env_path(r#""""#), None);
        assert_eq!(normalize_env_path(r#""   ""#), None);

        // End-to-end check: a real attach config file serialized with `serde_json::to_string`
        // (matching `me3 0.11.0`) resolves cleanly and discovers the enabled package.
        let root = tempdir().unwrap();
        let leva_dir = root.path().join("Leva");
        touch_file(
            &leva_dir.join("parts").join("bd_m_4045.partsbnd.dcx"),
            b"stub",
        );
        touch_file(
            &leva_dir.join("wardrobe_skin.json"),
            br#"{"schema_version":1,"id":"leva_default","part_id":4045,"name":"Leva","rarity":"gold"}"#,
        );
        let attach_cfg = root.path().join(".tmpIB3XVA");
        touch_file(
            &attach_cfg,
            br#"[[packages]]
id = "Leva"
path = "./Leva"
enabled = true
"#,
        );
        let quoted_env = serde_json::to_string(&attach_cfg.to_string_lossy().into_owned()).unwrap();
        let normalized = normalize_env_path(&quoted_env).expect("normalized path");
        assert_eq!(normalized, attach_cfg);

        let skins = discover_skins(Some(&normalized), &root.path().join("nonexistent_fallback"));
        assert_eq!(skins.len(), 1);
        assert_eq!(skins[0].part_id, 4045);
    }

    #[test]
    fn test_wardrobe_skin_feel_fields_and_defaults() {
        let root = tempdir().unwrap();

        // 1. Minimal manifest with all feel fields omitted -> all Inherit + suppress_ceramics = false.
        let minimal_dir = root.path().join("MinimalSkin");
        touch_file(
            &minimal_dir.join("parts").join("bd_m_4010.partsbnd.dcx"),
            b"stub",
        );
        touch_file(
            &minimal_dir.join("wardrobe_skin.json"),
            br#"{"schema_version":1,"id":"minimal","part_id":4010,"name":"Minimal"}"#,
        );

        // 2. Leva preset with blood_vfx="blue" and suppress_ceramics omitted -> auto-enables suppress_ceramics=true.
        let leva_dir = root.path().join("Leva");
        touch_file(
            &leva_dir.join("parts").join("bd_m_4045.partsbnd.dcx"),
            b"stub",
        );
        touch_file(
            &leva_dir.join("wardrobe_skin.json"),
            br#"{
                "schema_version": 1,
                "id": "leva",
                "part_id": 4045,
                "name": "Leva",
                "sound_profile": "duchess_darkness_heels",
                "blood_vfx": "blue",
                "footprint_decal": "feminine_boot"
            }"#,
        );

        // 3. Explicit suppress_ceramics=false overrides the non-Inherit blood_vfx auto-default,
        //    plus custom sound_profile object and numeric custom footprint_decal.
        let custom_dir = root.path().join("CustomFeel");
        touch_file(
            &custom_dir.join("parts").join("bd_m_4060.partsbnd.dcx"),
            b"stub",
        );
        touch_file(
            &custom_dir.join("wardrobe_skin.json"),
            br#"{
                "schema_version": 1,
                "id": "custom_feel",
                "part_id": 4060,
                "name": "CustomFeel",
                "sound_profile": {
                    "hero_id": 4,
                    "hero_skin": 20,
                    "shoes": 108,
                    "tops": 113,
                    "bottoms": 108
                },
                "blood_vfx": "white",
                "suppress_ceramics": false,
                "footprint_decal": 161
            }"#,
        );

        // 4. Presets coverage (light_cloth, leather_boots, heavy_armor, barefoot) + regex fallback.
        let presets_dir = root.path().join("HeavySkin");
        touch_file(
            &presets_dir.join("parts").join("bd_m_4070.partsbnd.dcx"),
            b"stub",
        );
        touch_file(
            &presets_dir.join("wardrobe_skin.json"),
            br#"{
                "part_id": 4070,
                "sound_profile": "heavy_armor",
                "blood_vfx": "red",
                "footprint_decal": "heavy_boot"
            }"#,
        );

        let fallback_dir = root.path().join("FallbackNoJson");
        touch_file(
            &fallback_dir.join("parts").join("bd_m_4080.partsbnd.dcx"),
            b"stub",
        );

        let skins = discover_skins(None, root.path());
        assert_eq!(skins.len(), 5);

        // 4010: all defaults.
        assert_eq!(skins[0].part_id, 4010);
        assert_eq!(skins[0].feel, SkinFeelConfig::default());
        assert!(!skins[0].feel.suppress_ceramics);
        assert_eq!(skins[0].feel.blood_vfx.variation_value(), None);
        assert_eq!(skins[0].feel.footprint_decal.decal_base_id(), None);

        // 4045: Leva preset with auto suppress_ceramics = true.
        assert_eq!(skins[1].part_id, 4045);
        assert_eq!(
            skins[1].feel,
            SkinFeelConfig {
                sound_profile: SoundProfile::DuchessDarknessHeels,
                blood_vfx: BloodVfx::Blue,
                suppress_ceramics: true,
                footprint_decal: FootprintDecal::FeminineBoot,
            }
        );
        assert_eq!(skins[1].feel.blood_vfx.variation_value(), Some(2));
        assert_eq!(skins[1].feel.footprint_decal.decal_base_id(), Some(110));

        // 4060: Custom sound_profile object + explicit suppress_ceramics = false + custom decal id.
        assert_eq!(skins[2].part_id, 4060);
        assert_eq!(
            skins[2].feel,
            SkinFeelConfig {
                sound_profile: SoundProfile::Custom {
                    hero_id: 4,
                    hero_skin: 20,
                    shoes: 108,
                    tops: Some(113),
                    bottoms: Some(108),
                },
                blood_vfx: BloodVfx::White,
                suppress_ceramics: false,
                footprint_decal: FootprintDecal::Custom(161),
            }
        );
        assert_eq!(skins[2].feel.blood_vfx.variation_value(), Some(1));
        assert_eq!(skins[2].feel.footprint_decal.decal_base_id(), Some(161));

        // 4070: HeavyArmor + Red + HeavyBoot.
        assert_eq!(skins[3].part_id, 4070);
        assert_eq!(
            skins[3].feel,
            SkinFeelConfig {
                sound_profile: SoundProfile::HeavyArmor,
                blood_vfx: BloodVfx::Red,
                suppress_ceramics: true,
                footprint_decal: FootprintDecal::HeavyBoot,
            }
        );
        assert_eq!(skins[3].feel.blood_vfx.variation_value(), Some(0));
        assert_eq!(skins[3].feel.footprint_decal.decal_base_id(), Some(112));

        // 4080: Fallback regex-discovered skin gets default Inherit feel.
        assert_eq!(skins[4].part_id, 4080);
        assert_eq!(skins[4].feel, SkinFeelConfig::default());

        // Check remaining preset parsers directly.
        let dummy = Path::new("wardrobe_skin.json");
        assert_eq!(
            parse_sound_profile(Some(RawSoundProfile::Preset("light_cloth".into())), dummy),
            SoundProfile::LightCloth
        );
        assert_eq!(
            parse_sound_profile(Some(RawSoundProfile::Preset("leather_boots".into())), dummy),
            SoundProfile::LeatherBoots
        );
        assert_eq!(
            parse_sound_profile(Some(RawSoundProfile::Preset("barefoot".into())), dummy),
            SoundProfile::Barefoot
        );
        assert_eq!(
            parse_footprint_decal(Some(RawFootprintDecal::Preset("boot".into())), dummy),
            FootprintDecal::Boot
        );
        assert_eq!(
            parse_footprint_decal(Some(RawFootprintDecal::Preset("talons".into())), dummy),
            FootprintDecal::Talons
        );
        assert_eq!(
            parse_footprint_decal(Some(RawFootprintDecal::Preset("barefoot".into())), dummy),
            FootprintDecal::Barefoot
        );
    }
}

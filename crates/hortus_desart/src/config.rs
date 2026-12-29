use std::fs;
use std::path::Path;

pub const DEFAULT_HDR_PAPER_WHITE_NITS: f32 = 200.0;
pub const MIN_HDR_PAPER_WHITE_NITS: f32 = 80.0;
pub const MAX_HDR_PAPER_WHITE_NITS: f32 = 400.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LanguagePref {
    #[default]
    Auto,
    En,
    Zh,
}

impl LanguagePref {
    fn from_ini_value(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "en" | "en-us" | "en_us" | "english" => Some(Self::En),
            "zh" | "zh-cn" | "zh_cn" | "zh-tw" | "zh_tw" | "chinese" => Some(Self::Zh),
            _ => None,
        }
    }

    pub fn as_ini_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::En => "en",
            Self::Zh => "zh",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HotkeyBinding {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub scan_code: Option<u16>,
    pub vk: Option<u16>,
}

impl HotkeyBinding {
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }

        let mut ctrl = false;
        let mut alt = false;
        let mut shift = false;
        // Handle literal '+' key like "Ctrl++" as well as standard "Ctrl+]" forms.
        let mut rest = trimmed;
        let token = loop {
            if let Some(idx) = rest.find('+') {
                let prefix = rest[..idx].trim();
                let after = &rest[idx + 1..];
                if after.is_empty() {
                    // Trailing '+' itself is the key token.
                    break rest.trim();
                }
                match prefix.to_ascii_lowercase().as_str() {
                    "ctrl" | "control" => {
                        ctrl = true;
                        rest = after;
                        continue;
                    }
                    "alt" | "menu" => {
                        alt = true;
                        rest = after;
                        continue;
                    }
                    "shift" => {
                        shift = true;
                        rest = after;
                        continue;
                    }
                    _ => break rest.trim(),
                }
            } else {
                break rest.trim();
            }
        };

        if token.is_empty() {
            return None;
        }

        let (scan_code, vk) = lookup_key_codes(token)?;
        Some(Self {
            ctrl,
            alt,
            shift,
            scan_code,
            vk,
        })
    }

    pub fn to_ini_string(&self) -> String {
        let mut out = String::new();
        if self.ctrl {
            out.push_str("Ctrl+");
        }
        if self.alt {
            out.push_str("Alt+");
        }
        if self.shift {
            out.push_str("Shift+");
        }
        out.push_str(&format_key_name(self.scan_code, self.vk));
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HotkeyConfig {
    pub toggle_panel: HotkeyBinding,
    pub cycle_next: HotkeyBinding,
    pub reset_vanilla: HotkeyBinding,
}

impl Default for HotkeyConfig {
    fn default() -> Self {
        Self {
            // Ctrl+' (US QWERTY OEM_7: scan 0x28, VK 0xDE)
            toggle_panel: HotkeyBinding {
                ctrl: true,
                alt: false,
                shift: false,
                scan_code: Some(0x28),
                vk: Some(0xDE),
            },
            // Ctrl+/ (US QWERTY OEM_2: scan 0x35, VK 0xBF)
            cycle_next: HotkeyBinding {
                ctrl: true,
                alt: false,
                shift: false,
                scan_code: Some(0x35),
                vk: Some(0xBF),
            },
            // Ctrl+\ (US QWERTY OEM_5: scan 0x2B, VK 0xDC)
            reset_vanilla: HotkeyBinding {
                ctrl: true,
                alt: false,
                shift: false,
                scan_code: Some(0x2B),
                vk: Some(0xDC),
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub overlay_ui: bool,
    pub language: LanguagePref,
    pub hdr_paper_white_nits: f32,
    pub hotkeys: HotkeyConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            overlay_ui: true,
            language: LanguagePref::Auto,
            hdr_paper_white_nits: DEFAULT_HDR_PAPER_WHITE_NITS,
            hotkeys: HotkeyConfig::default(),
        }
    }
}

impl Config {
    pub fn load_or_default(ini_path: &Path) -> Self {
        match fs::read_to_string(ini_path) {
            Ok(content) => Self::parse_ini(&content),
            Err(err) => {
                log::info!(
                    "Config file '{}' not loaded ({}); using defaults",
                    ini_path.display(),
                    err
                );
                Self::default()
            }
        }
    }

    pub fn parse_ini(content: &str) -> Self {
        let mut cfg = Self::default();
        let mut section = String::new();

        let stripped = content.strip_prefix('\u{FEFF}').unwrap_or(content);
        for raw_line in stripped.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') && line.len() >= 2 {
                section = line[1..line.len() - 1].trim().to_ascii_lowercase();
                continue;
            }

            let Some((raw_key, raw_val)) = line.split_once('=') else {
                continue;
            };
            let key = raw_key.trim().to_ascii_lowercase();
            let val = raw_val.trim();

            match section.as_str() {
                "" => {
                    apply_general_key(&mut cfg, &key, val);
                    apply_hotkey_key(&mut cfg, &key, val);
                }
                "general" => apply_general_key(&mut cfg, &key, val),
                "hotkeys" => apply_hotkey_key(&mut cfg, &key, val),
                _ => {}
            }
        }

        cfg.hdr_paper_white_nits = if cfg.hdr_paper_white_nits.is_finite() {
            cfg.hdr_paper_white_nits
                .clamp(MIN_HDR_PAPER_WHITE_NITS, MAX_HDR_PAPER_WHITE_NITS)
        } else {
            DEFAULT_HDR_PAPER_WHITE_NITS
        };

        cfg
    }

    pub fn to_clean_ini(&self) -> String {
        let overlay = if self.overlay_ui { 1 } else { 0 };
        let nits = if self.hdr_paper_white_nits.is_finite() {
            self.hdr_paper_white_nits
                .clamp(MIN_HDR_PAPER_WHITE_NITS, MAX_HDR_PAPER_WHITE_NITS)
        } else {
            DEFAULT_HDR_PAPER_WHITE_NITS
        };
        let nits_str = if (nits.fract()).abs() < 1e-4 {
            format!("{nits:.1}")
        } else {
            format!("{nits}")
        };

        format!(
            "[General]\nOverlayUI = {overlay}\nLanguage = {}\nHdrPaperWhiteNits = {nits_str}\n\n[Hotkeys]\nTogglePanel = {}\nCycleNext = {}\nResetVanilla = {}\n",
            self.language.as_ini_str(),
            self.hotkeys.toggle_panel.to_ini_string(),
            self.hotkeys.cycle_next.to_ini_string(),
            self.hotkeys.reset_vanilla.to_ini_string(),
        )
    }
}

fn apply_general_key(cfg: &mut Config, key: &str, val: &str) {
    match key {
        "overlayui" | "overlay_ui" => {
            if let Some(parsed) = parse_bool(val) {
                cfg.overlay_ui = parsed;
            }
        }
        "language" => {
            if let Some(lang) = LanguagePref::from_ini_value(val) {
                cfg.language = lang;
            }
        }
        "hdrpaperwhitenits" | "hdr_paper_white_nits" => {
            if let Ok(nits) = val.parse::<f32>() {
                if nits.is_finite() {
                    cfg.hdr_paper_white_nits =
                        nits.clamp(MIN_HDR_PAPER_WHITE_NITS, MAX_HDR_PAPER_WHITE_NITS);
                }
            }
        }
        _ => {}
    }
}

fn apply_hotkey_key(cfg: &mut Config, key: &str, val: &str) {
    match key {
        "togglepanel" | "toggle_panel" => {
            if let Some(binding) = HotkeyBinding::parse(val) {
                cfg.hotkeys.toggle_panel = binding;
            }
        }
        "cyclenext" | "cycle_next" => {
            if let Some(binding) = HotkeyBinding::parse(val) {
                cfg.hotkeys.cycle_next = binding;
            }
        }
        "resetvanilla" | "reset_vanilla" => {
            if let Some(binding) = HotkeyBinding::parse(val) {
                cfg.hotkeys.reset_vanilla = binding;
            }
        }
        _ => {}
    }
}

fn parse_bool(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn parse_hex_u16(s: &str) -> Option<u16> {
    let trimmed = s.trim();
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        u16::from_str_radix(hex, 16).ok()
    } else {
        trimmed.parse::<u16>().ok()
    }
}

fn lookup_key_codes(token: &str) -> Option<(Option<u16>, Option<u16>)> {
    let lower = token.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("scan:") {
        return Some((Some(parse_hex_u16(rest)?), None));
    }
    if let Some(rest) = lower.strip_prefix("vk:") {
        return Some((None, Some(parse_hex_u16(rest)?)));
    }

    let pair = match lower.as_str() {
        "'" | "apostrophe" | "quote" | "oem_7" => (0x28, 0xDE),
        "]" | "rbracket" | "oem_6" => (0x1B, 0xDD),
        "\\" | "backslash" | "oem_5" => (0x2B, 0xDC),
        "[" | "lbracket" | "oem_4" => (0x1A, 0xDB),
        ";" | "semicolon" | "oem_1" => (0x27, 0xBA),
        "," | "comma" => (0x33, 0xBC),
        "." | "period" => (0x34, 0xBE),
        "/" | "slash" | "oem_2" => (0x35, 0xBF),
        "`" | "grave" | "tilde" | "oem_3" => (0x29, 0xC0),
        "-" | "minus" => (0x0C, 0xBD),
        "=" | "+" | "equals" | "plus" => (0x0D, 0xBB),
        "esc" | "escape" => (0x01, 0x1B),
        "tab" => (0x0F, 0x09),
        "space" => (0x39, 0x20),
        "enter" | "return" => (0x1C, 0x0D),
        "backspace" => (0x0E, 0x08),
        "insert" | "ins" => (0x52, 0x2D),
        "delete" | "del" => (0x53, 0x2E),
        "home" => (0x47, 0x24),
        "end" => (0x4F, 0x23),
        "pageup" | "pgup" => (0x49, 0x21),
        "pagedown" | "pgdn" => (0x51, 0x22),
        "f1" => (0x3B, 0x70),
        "f2" => (0x3C, 0x71),
        "f3" => (0x3D, 0x72),
        "f4" => (0x3E, 0x73),
        "f5" => (0x3F, 0x74),
        "f6" => (0x40, 0x75),
        "f7" => (0x41, 0x76),
        "f8" => (0x42, 0x77),
        "f9" => (0x43, 0x78),
        "f10" => (0x44, 0x79),
        "f11" => (0x57, 0x7A),
        "f12" => (0x58, 0x7B),
        "0" => (0x0B, 0x30),
        "1" => (0x02, 0x31),
        "2" => (0x03, 0x32),
        "3" => (0x04, 0x33),
        "4" => (0x05, 0x34),
        "5" => (0x06, 0x35),
        "6" => (0x07, 0x36),
        "7" => (0x08, 0x37),
        "8" => (0x09, 0x38),
        "9" => (0x0A, 0x39),
        "a" => (0x1E, 0x41),
        "b" => (0x30, 0x42),
        "c" => (0x2E, 0x43),
        "d" => (0x20, 0x44),
        "e" => (0x12, 0x45),
        "f" => (0x21, 0x46),
        "g" => (0x22, 0x47),
        "h" => (0x23, 0x48),
        "i" => (0x17, 0x49),
        "j" => (0x24, 0x4A),
        "k" => (0x25, 0x4B),
        "l" => (0x26, 0x4C),
        "m" => (0x32, 0x4D),
        "n" => (0x31, 0x4E),
        "o" => (0x18, 0x4F),
        "p" => (0x19, 0x50),
        "q" => (0x10, 0x51),
        "r" => (0x13, 0x52),
        "s" => (0x1F, 0x53),
        "t" => (0x14, 0x54),
        "u" => (0x16, 0x55),
        "v" => (0x2F, 0x56),
        "w" => (0x11, 0x57),
        "x" => (0x2D, 0x58),
        "y" => (0x15, 0x59),
        "z" => (0x2C, 0x5A),
        _ => return None,
    };

    Some((Some(pair.0), Some(pair.1)))
}

fn format_key_name(scan_code: Option<u16>, vk: Option<u16>) -> String {
    match (scan_code, vk) {
        (Some(0x28), _) | (_, Some(0xDE)) => "'".to_string(),
        (Some(0x1B), _) | (_, Some(0xDD)) => "]".to_string(),
        (Some(0x2B), _) | (_, Some(0xDC)) => "\\".to_string(),
        (Some(0x1A), _) | (_, Some(0xDB)) => "[".to_string(),
        (Some(0x27), _) | (_, Some(0xBA)) => ";".to_string(),
        (Some(0x33), _) | (_, Some(0xBC)) => ",".to_string(),
        (Some(0x34), _) | (_, Some(0xBE)) => ".".to_string(),
        (Some(0x35), _) | (_, Some(0xBF)) => "/".to_string(),
        (Some(0x29), _) | (_, Some(0xC0)) => "`".to_string(),
        (Some(0x0C), _) | (_, Some(0xBD)) => "-".to_string(),
        (Some(0x0D), _) | (_, Some(0xBB)) => "=".to_string(),
        (Some(0x01), _) | (_, Some(0x1B)) => "Esc".to_string(),
        (Some(0x0F), _) | (_, Some(0x09)) => "Tab".to_string(),
        (Some(0x39), _) | (_, Some(0x20)) => "Space".to_string(),
        (Some(0x1C), _) | (_, Some(0x0D)) => "Enter".to_string(),
        (Some(0x0E), _) | (_, Some(0x08)) => "Backspace".to_string(),
        (Some(0x52), _) | (_, Some(0x2D)) => "Insert".to_string(),
        (Some(0x53), _) | (_, Some(0x2E)) => "Delete".to_string(),
        (Some(0x47), _) | (_, Some(0x24)) => "Home".to_string(),
        (Some(0x4F), _) | (_, Some(0x23)) => "End".to_string(),
        (Some(0x49), _) | (_, Some(0x21)) => "PageUp".to_string(),
        (Some(0x51), _) | (_, Some(0x22)) => "PageDown".to_string(),
        (_, Some(code @ 0x70..=0x7B)) => format!("F{}", code - 0x70 + 1),
        (_, Some(code @ 0x30..=0x39)) => ((code as u8) as char).to_string(),
        (_, Some(code @ 0x41..=0x5A)) => ((code as u8) as char).to_string(),
        (Some(sc), _) => format!("scan:0x{sc:02X}"),
        (None, Some(v)) => format!("vk:0x{v:02X}"),
        (None, None) => "'".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_config_defaults_and_ini_parse() {
        let def = Config::default();
        assert!(def.overlay_ui);
        assert_eq!(def.language, LanguagePref::Auto);
        assert!((def.hdr_paper_white_nits - 200.0).abs() < 1e-6);
        assert_eq!(
            def.hotkeys.toggle_panel,
            HotkeyBinding {
                ctrl: true,
                alt: false,
                shift: false,
                scan_code: Some(0x28),
                vk: Some(0xDE),
            }
        );
        assert_eq!(
            def.hotkeys.cycle_next,
            HotkeyBinding {
                ctrl: true,
                alt: false,
                shift: false,
                scan_code: Some(0x35),
                vk: Some(0xBF),
            }
        );
        assert_eq!(
            def.hotkeys.reset_vanilla,
            HotkeyBinding {
                ctrl: true,
                alt: false,
                shift: false,
                scan_code: Some(0x2B),
                vk: Some(0xDC),
            }
        );

        let ini = "\u{FEFF}[General]\nOverlayUI = 0\nLanguage = en\nHdrPaperWhiteNits = 250.5\n\n[Hotkeys]\nTogglePanel = Ctrl+F9\nCycleNext = Ctrl+/\nResetVanilla = Ctrl+\\\n";
        let parsed = Config::parse_ini(ini);
        assert!(!parsed.overlay_ui);
        assert_eq!(parsed.language, LanguagePref::En);
        assert!((parsed.hdr_paper_white_nits - 250.5).abs() < 1e-4);
        assert_eq!(parsed.hotkeys.toggle_panel.vk, Some(0x78));
        assert_eq!(parsed.hotkeys.toggle_panel.scan_code, Some(0x43));
        assert!(parsed.hotkeys.toggle_panel.ctrl);
        assert_eq!(parsed.hotkeys.cycle_next.scan_code, Some(0x35));
        assert_eq!(parsed.hotkeys.cycle_next.vk, Some(0xBF));

        // Verify HDR clamping at both low and high bounds and NaN guard.
        let low = Config::parse_ini("[General]\nHdrPaperWhiteNits = 12.0\n");
        assert!((low.hdr_paper_white_nits - 80.0).abs() < 1e-6);

        let high = Config::parse_ini("[General]\nHdrPaperWhiteNits = 1200.0\n");
        assert!((high.hdr_paper_white_nits - 400.0).abs() < 1e-6);

        let nan = Config::parse_ini("[General]\nHdrPaperWhiteNits = NaN\n");
        assert!((nan.hdr_paper_white_nits - 200.0).abs() < 1e-6);

        // Missing file falls back to defaults.
        let dir = tempdir().unwrap();
        let loaded_missing = Config::load_or_default(&dir.path().join("missing.ini"));
        assert_eq!(loaded_missing, Config::default());

        // Existing file loads cleanly.
        let ini_path = dir.path().join("hortus_desart.ini");
        fs::write(&ini_path, "[General]\nOverlayUI = 0\nLanguage = zh\n").unwrap();
        let loaded = Config::load_or_default(&ini_path);
        assert!(!loaded.overlay_ui);
        assert_eq!(loaded.language, LanguagePref::Zh);
    }

    #[test]
    fn test_clean_ini_has_zero_comments() {
        let cfg = Config::default();
        let rendered = cfg.to_clean_ini();

        for line in rendered.lines() {
            let trimmed = line.trim();
            assert!(
                !trimmed.starts_with('#') && !trimmed.starts_with(';'),
                "clean ini must not contain comment lines: {trimmed:?}"
            );
            assert!(
                !trimmed.contains(" #") && !trimmed.contains(" ;"),
                "clean ini must not contain inline comments: {trimmed:?}"
            );
        }

        assert!(rendered.contains("OverlayUI = 1"));
        assert!(rendered.contains("Language = auto"));
        assert!(rendered.contains("HdrPaperWhiteNits = 200.0"));
        assert!(rendered.contains("TogglePanel = Ctrl+'"));
        assert!(rendered.contains("CycleNext = Ctrl+/"));
        assert!(rendered.contains("ResetVanilla = Ctrl+\\"));

        // Must round-trip identically through parse_ini.
        let roundtrip = Config::parse_ini(&rendered);
        assert_eq!(roundtrip, cfg);
    }
}

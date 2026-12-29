use crate::config::LanguagePref;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolvedLang {
    En,
    Zh,
}

pub fn resolve_language(pref: LanguagePref, os_lcid: u16) -> ResolvedLang {
    match pref {
        LanguagePref::En => ResolvedLang::En,
        LanguagePref::Zh => ResolvedLang::Zh,
        LanguagePref::Auto => {
            // Windows LANGID primary language identifier occupies bits 0..=9.
            // LANG_CHINESE (0x04) covers zh-CN (0x0804), zh-TW (0x0404), zh-HK (0x0C04), zh-SG (0x1004).
            if (os_lcid & 0x03FF) == 0x04 {
                ResolvedLang::Zh
            } else {
                ResolvedLang::En
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Strings {
    pub title: &'static str,
    pub default_skin: &'static str,
    pub empty_slot: &'static str,
    pub equip_hint: &'static str,
    pub reset_hint: &'static str,
    pub close_hint: &'static str,
}

const EN_STRINGS: Strings = Strings {
    title: "Appearance",
    default_skin: "Default",
    empty_slot: "Empty",
    equip_hint: "Equip",
    reset_hint: "Default",
    close_hint: "Close",
};

const ZH_STRINGS: Strings = Strings {
    title: "外观",
    default_skin: "默认外观",
    empty_slot: "空",
    equip_hint: "穿戴",
    reset_hint: "原皮",
    close_hint: "关闭",
};

impl Strings {
    pub fn for_lang(lang: ResolvedLang) -> &'static Strings {
        match lang {
            ResolvedLang::En => &EN_STRINGS,
            ResolvedLang::Zh => &ZH_STRINGS,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_i18n_en_and_zh_resolution() {
        // Auto mode follows primary Windows LCID.
        assert_eq!(resolve_language(LanguagePref::Auto, 0x0804), ResolvedLang::Zh);
        assert_eq!(resolve_language(LanguagePref::Auto, 0x0404), ResolvedLang::Zh);
        assert_eq!(resolve_language(LanguagePref::Auto, 0x0C04), ResolvedLang::Zh);
        assert_eq!(resolve_language(LanguagePref::Auto, 0x0409), ResolvedLang::En);
        assert_eq!(resolve_language(LanguagePref::Auto, 0x0411), ResolvedLang::En);

        // Explicit preferences override OS LCID.
        assert_eq!(resolve_language(LanguagePref::En, 0x0804), ResolvedLang::En);
        assert_eq!(resolve_language(LanguagePref::Zh, 0x0409), ResolvedLang::Zh);

        // String tables are populated cleanly for both EN and ZH.
        let en = Strings::for_lang(ResolvedLang::En);
        assert_eq!(en.title, "Appearance");
        assert_eq!(en.empty_slot, "Empty");
        assert!(!en.default_skin.is_empty());
        assert!(!en.equip_hint.is_empty());
        assert!(!en.reset_hint.is_empty());
        assert!(!en.close_hint.is_empty());

        let zh = Strings::for_lang(ResolvedLang::Zh);
        assert_eq!(zh.title, "外观");
        assert_eq!(zh.empty_slot, "空");
        assert!(!zh.default_skin.is_empty());
        assert!(!zh.equip_hint.is_empty());
        assert!(!zh.reset_hint.is_empty());
        assert!(!zh.close_hint.is_empty());
    }
}

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LanguagePreference {
    #[default]
    System,
    En,
    ZhCn,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Locale {
    En,
    ZhCn,
}

pub fn parse_locale_tag(raw: &str) -> Option<Locale> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_lowercase();
    if lower.starts_with("zh") {
        Some(Locale::ZhCn)
    } else if lower.starts_with("en") || lower == "c" || lower == "posix" {
        Some(Locale::En)
    } else {
        None
    }
}

#[cfg(windows)]
fn detect_windows_locale() -> Option<Locale> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetUserDefaultUILanguage() -> u16;
    }
    let lang_id = unsafe { GetUserDefaultUILanguage() };
    let primary = lang_id & 0x03ff;
    if primary == 0x04 {
        Some(Locale::ZhCn)
    } else {
        Some(Locale::En)
    }
}

pub fn detect_system_locale() -> Locale {
    for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(val) = std::env::var(var)
            && let Some(loc) = parse_locale_tag(&val)
        {
            return loc;
        }
    }
    #[cfg(windows)]
    if let Some(loc) = detect_windows_locale() {
        return loc;
    }
    Locale::En
}

pub fn resolve_locale(pref: LanguagePreference) -> Locale {
    match pref {
        LanguagePreference::System => detect_system_locale(),
        LanguagePreference::En => Locale::En,
        LanguagePreference::ZhCn => Locale::ZhCn,
    }
}

#[inline]
pub const fn t(locale: Locale, en: &'static str, zh: &'static str) -> &'static str {
    match locale {
        Locale::En => en,
        Locale::ZhCn => zh,
    }
}

pub fn items_count_label(
    locale: Locale,
    item_count: usize,
    total_matched: usize,
    truncated: bool,
    filtered: bool,
    fmt: impl Fn(usize) -> String,
) -> String {
    match locale {
        Locale::En => {
            if truncated {
                format!("{}+ items", fmt(item_count))
            } else if filtered && total_matched > item_count {
                format!("{} / {} items", fmt(item_count), fmt(total_matched))
            } else if item_count == 1 {
                "1 item".to_string()
            } else {
                format!("{} items", fmt(item_count))
            }
        }
        Locale::ZhCn => {
            if truncated {
                format!("{}+ 项", fmt(item_count))
            } else if filtered && total_matched > item_count {
                format!("{} / {} 项", fmt(item_count), fmt(total_matched))
            } else {
                format!("{} 项", fmt(item_count))
            }
        }
    }
}

pub fn selected_count_label(locale: Locale, count: usize) -> String {
    match locale {
        Locale::En => format!("{count} selected"),
        Locale::ZhCn => format!("已选 {count} 项"),
    }
}

pub fn scanning_label(locale: Locale, count: usize, fmt: impl Fn(usize) -> String) -> String {
    match locale {
        Locale::En => {
            if count > 0 {
                format!("Scanning {}…", fmt(count))
            } else {
                "Scanning…".to_string()
            }
        }
        Locale::ZhCn => {
            if count > 0 {
                format!("正在扫描 {}…", fmt(count))
            } else {
                "正在扫描…".to_string()
            }
        }
    }
}

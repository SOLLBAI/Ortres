pub const SYSTEM_LANGUAGE: &str = "system";
pub const DEFAULT_LOCALE: &str = "en";
/// `SUPPORTED_LOCALES`: `DEFAULT_LOCALE` first, then gt.config.json's `locales`.
pub const SUPPORTED_LOCALES: [&str; 10] = [
    "en", "de", "es", "fr", "ja", "ko", "pt-BR", "ru", "sv", "zh",
];

fn js_trim_char(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n'
            | '\u{b}'
            | '\u{c}'
            | '\r'
            | ' '
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'
            | '\u{2001}'
            | '\u{2002}'
            | '\u{2003}'
            | '\u{2004}'
            | '\u{2005}'
            | '\u{2006}'
            | '\u{2007}'
            | '\u{2008}'
            | '\u{2009}'
            | '\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

fn js_trim(s: &str) -> &str {
    let chars: Vec<char> = s.chars().collect();
    let mut start = 0;
    while start < chars.len() && js_trim_char(chars[start]) {
        start += 1;
    }
    let mut end = chars.len();
    while end > start && js_trim_char(chars[end - 1]) {
        end -= 1;
    }
    // Re-slice to original string boundaries via char count mapping: rebuild from trimmed chars
    // To avoid UTF-8 slicing issues, return a string slice by byte positions computed via char_indices
    // Simpler: build from chars vec slice then find corresponding byte range is complex.
    // Instead, we can iterate char_indices to get byte positions.
    // Approach: get byte index of start-th char and end-th char.
    if start >= end {
        // Empty after trim?
        if start == 0 && end == chars.len() {
            return s;
        }
        if start >= chars.len() || end == 0 {
            return "";
        }
    }
    if start == 0 && end == chars.len() {
        return s;
    }
    let mut byte_start = 0;
    let mut byte_end = s.len();
    for (char_idx, (b, _)) in s.char_indices().enumerate() {
        if char_idx == start {
            byte_start = b;
        }
        if char_idx == end {
            byte_end = b;
            break;
        }
    }
    if end == chars.len() {
        byte_end = s.len();
    }
    if start == 0 {
        byte_start = 0;
    }
    &s[byte_start..byte_end]
}

fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn is_traditional_chinese(normalized: &str) -> bool {
    // /^zh[-_](hant|tw|hk|mo)\b/
    let chars: Vec<char> = normalized.chars().collect();
    if chars.len() < 4 {
        return false;
    }
    if chars[0] != 'z' || chars[1] != 'h' {
        return false;
    }
    let sep = chars[2];
    if !['-', '_'].contains(&sep) {
        return false;
    }
    // Try to match the four options (use strip_prefix to satisfy clippy)
    let rest: String = chars[3..].iter().collect();
    for prefix in ["hant", "tw", "hk", "mo"] {
        if let Some(stripped) = rest.strip_prefix(prefix) {
            let after = stripped.chars().next();
            if after.is_none() || after.is_some_and(|c| !is_word_char(c)) {
                return true;
            }
        }
    }
    false
}

fn match_supported_locale(tag: &str, supported: &[&str]) -> Option<String> {
    let trimmed = js_trim(tag);
    let normalized = trimmed.to_lowercase();
    let language = normalized.split(['-', '_']).next().unwrap_or("").to_owned();

    // exact match (case-insensitive)
    let mut exact: Option<String> = None;
    for &loc in supported {
        if loc.to_lowercase() == normalized {
            exact = Some(loc.to_owned());
            break;
        }
    }
    if exact.is_some() || is_traditional_chinese(&normalized) {
        return exact;
    }
    for &loc in supported {
        if loc.to_lowercase() == language {
            return Some(loc.to_owned());
        }
    }
    None
}

/// `nativeLanguageName`: the name from `NATIVE_LANGUAGE_NAMES`, else the locale itself.
pub fn native_language_name(locale: &str) -> &str {
    match locale {
        "en" => "English",
        "de" => "Deutsch",
        "es" => "Español",
        "fr" => "Français",
        "ja" => "日本語",
        "ko" => "한국어",
        "pt-BR" => "Português (Brasil)",
        "ru" => "Русский",
        "sv" => "Svenska",
        "zh" => "中文（简体）",
        _ => locale,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocaleSelection {
    pub catalog_locale: String,
    pub formatting_locale: String,
}

/// `resolveLocaleSelection(language, systemLocales, supported, fallback)`.
pub fn resolve_locale_selection(
    language: &str,
    system_locales: &[&str],
    supported: &[&str],
    fallback: &str,
) -> LocaleSelection {
    if supported.contains(&language) {
        return LocaleSelection {
            catalog_locale: language.to_owned(),
            formatting_locale: language.to_owned(),
        };
    }
    for &tag in system_locales {
        if let Some(m) = match_supported_locale(tag, supported) {
            let trimmed = js_trim(tag);
            let formatting = trimmed.replace('_', "-");
            return LocaleSelection {
                catalog_locale: m,
                formatting_locale: formatting,
            };
        }
    }
    LocaleSelection {
        catalog_locale: fallback.to_owned(),
        formatting_locale: fallback.to_owned(),
    }
}

/// `resolveLocale`: the selection's catalog locale.
pub fn resolve_locale(
    language: &str,
    system_locales: &[&str],
    supported: &[&str],
    fallback: &str,
) -> String {
    resolve_locale_selection(language, system_locales, supported, fallback).catalog_locale
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebLocaleSelection {
    pub catalog_locale: String,
    /// `None` = Node's `undefined`: format with the host's own locale.
    pub formatting_locale: Option<String>,
}

fn is_en_prefix(tag: &str) -> bool {
    // /^en(?:-|$)/i  -> ASCII case-insensitive "en", then '-' or end
    if tag.len() < 2 {
        return false;
    }
    let lower: String = tag.chars().take(2).collect::<String>().to_lowercase();
    if lower != "en" {
        return false;
    }
    if tag.len() == 2 {
        return true;
    }
    // third char must be '-'
    let third = tag.chars().nth(2).unwrap_or('_');
    third == '-'
}

/// `resolveWebLocaleSelection(language, browserLocales)` with `SUPPORTED_LOCALES` and `DEFAULT_LOCALE`.
pub fn resolve_app_locale_selection(language: &str, system_locales: &[&str]) -> WebLocaleSelection {
    let catalog = resolve_locale(language, system_locales, &SUPPORTED_LOCALES, DEFAULT_LOCALE);
    let first_tag = system_locales.first().copied().unwrap_or("");
    let keep_english_region = language == DEFAULT_LOCALE && is_en_prefix(first_tag);
    let formatting_locale = if language == catalog && !keep_english_region {
        Some(language.to_owned())
    } else {
        None
    };
    WebLocaleSelection {
        catalog_locale: catalog,
        formatting_locale,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn sel(lang: &str, sys: &[&str]) -> (String, String) {
        let r = resolve_locale_selection(lang, sys, &SUPPORTED_LOCALES, "en");
        (r.catalog_locale, r.formatting_locale)
    }

    #[test]
    fn test_cases() {
        assert_eq!(sel("de", &[]), ("de".to_owned(), "de".to_owned()));
        assert_eq!(
            sel("system", &["fr-CA", "de"]),
            ("fr".to_owned(), "fr-CA".to_owned())
        );
        assert_eq!(
            sel("system", &["pt_br"]),
            ("en".to_owned(), "en".to_owned())
        );
        assert_eq!(
            sel("system", &["pt-PT"]),
            ("en".to_owned(), "en".to_owned())
        );
        assert_eq!(
            sel("system", &["zh-TW", "ja"]),
            ("ja".to_owned(), "ja".to_owned())
        );
        assert_eq!(
            sel("system", &["zh-Hans-CN"]),
            ("zh".to_owned(), "zh-Hans-CN".to_owned())
        );
        assert_eq!(
            sel("system", &["zh_HK"]),
            ("en".to_owned(), "en".to_owned())
        );
        assert_eq!(
            sel("system", &["zh-twx"]),
            ("zh".to_owned(), "zh-twx".to_owned())
        );
        assert_eq!(
            sel("system", &[" ES-mx "]),
            ("es".to_owned(), "ES-mx".to_owned())
        );
        assert_eq!(
            sel("system", &["xx", "yy"]),
            ("en".to_owned(), "en".to_owned())
        );
        assert_eq!(
            sel("klingon", &["sv-SE"]),
            ("sv".to_owned(), "sv-SE".to_owned())
        );
        assert_eq!(
            sel("system", &["\u{a0}ko-KR\u{a0}"]),
            ("ko".to_owned(), "ko-KR".to_owned())
        );
        assert_eq!(
            sel("system", &["\u{85}ko"]),
            ("en".to_owned(), "en".to_owned())
        );
        assert_eq!(
            sel("system", &["zh-tw-x"]),
            ("en".to_owned(), "en".to_owned())
        );
        assert_eq!(
            sel("system", &["zh-mo_x"]),
            ("zh".to_owned(), "zh-mo-x".to_owned())
        );
        assert_eq!(
            sel("system", &["ZH-HANT"]),
            ("en".to_owned(), "en".to_owned())
        );
        assert_eq!(native_language_name("ja"), "日本語");
        assert_eq!(native_language_name("pt-BR"), "Português (Brasil)");
        assert_eq!(native_language_name("xx"), "xx");
    }

    #[test]
    fn web_selection() {
        let cases: Vec<(&str, &[&str], &str, Option<&str>)> = vec![
            ("en", &["en-GB"], "en", None),
            ("en", &["de-DE"], "en", Some("en")),
            ("system", &["en-GB"], "en", None),
            ("system", &["de-AT"], "de", None),
            ("de", &["en-US"], "de", Some("de")),
            ("en", &[], "en", Some("en")),
            ("system", &[], "en", None),
            ("fr", &["fr-FR"], "fr", Some("fr")),
            ("en", &["EN"], "en", None),
            ("en", &["eng"], "en", Some("en")),
            ("system", &["xx"], "en", None),
        ];
        for (lang, sys, expected_catalog, expected_fmt) in cases {
            let res = resolve_app_locale_selection(lang, sys);
            assert_eq!(
                res.catalog_locale, expected_catalog,
                "lang={} sys={:?}",
                lang, sys
            );
            assert_eq!(
                res.formatting_locale.as_deref(),
                expected_fmt,
                "lang={} sys={:?}",
                lang,
                sys
            );
        }
    }
}

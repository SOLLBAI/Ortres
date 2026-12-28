use std::cmp::Ordering;
use std::sync::LazyLock;

use icu_collator::{CollatorBorrowed, options::CollatorOptions};
use icu_locale_core::locale;

/// Node's default collator (`en-US`). `None` only if ICU data fails to load.
static COLLATOR: LazyLock<Option<CollatorBorrowed<'static>>> = LazyLock::new(|| {
    icu_collator::Collator::try_new(locale!("en-US").into(), CollatorOptions::default()).ok()
});

/// JavaScript's `\s` (with or without the `u` flag) and the set `trim()` removes.
pub fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\u{9}'..='\u{d}'
            | '\u{20}'
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

/// `text.trim()`
pub fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_space)
}

/// `text.replace(/\s+/g, " ")`
pub fn collapse_js_spaces(text: &str) -> String {
    let mut collapsed = String::with_capacity(text.len());
    let mut after_space = false;
    for c in text.chars() {
        let space = is_js_space(c);
        if !space {
            collapsed.push(c);
        } else if !after_space {
            collapsed.push(' ');
        }
        after_space = space;
    }
    collapsed
}

/// `text.trimStart()`
pub fn js_trim_start(text: &str) -> &str {
    text.trim_start_matches(is_js_space)
}

/// `text.trimEnd()`
pub fn js_trim_end(text: &str) -> &str {
    text.trim_end_matches(is_js_space)
}

/// `value.toLocaleString("en-US")` for a whole number: digits in groups of three, joined by `,`.
pub fn en_us_integer(value: u64) -> String {
    let digits = value.to_string();
    let len = digits.len();
    let mut grouped = String::with_capacity(len + len / 3);
    for (index, byte) in digits.bytes().enumerate() {
        if index > 0 && (len - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(char::from(byte));
    }
    grouped
}

/// `left.localeCompare(right)` as Node compares in the `en-US` locale (ICU, default options).
pub fn locale_compare(left: &str, right: &str) -> Ordering {
    match COLLATOR.as_ref() {
        Some(collator) => collator.compare(left, right),
        None => left.cmp(right),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::cmp::Ordering;

    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn javascript_whitespace_matches_the_node_set() {
        let spaces = [
            '\u{9}', '\u{a}', '\u{b}', '\u{c}', '\u{d}', '\u{20}', '\u{a0}', '\u{1680}',
            '\u{2000}', '\u{2001}', '\u{2002}', '\u{2003}', '\u{2004}', '\u{2005}', '\u{2006}',
            '\u{2007}', '\u{2008}', '\u{2009}', '\u{200a}', '\u{2028}', '\u{2029}', '\u{202f}',
            '\u{205f}', '\u{3000}', '\u{feff}',
        ];
        for space in spaces {
            assert!(is_js_space(space), "expected space U+{:04X}", space as u32);
        }
        for not_space in ['\u{85}', '\u{180e}', '\u{200b}', 'a', '_'] {
            assert!(
                !is_js_space(not_space),
                "expected not space U+{:04X}",
                not_space as u32
            );
        }
    }

    #[test]
    fn trims_with_javascript_whitespace() {
        assert_eq!(js_trim("\u{85}a\u{85}"), "\u{85}a\u{85}");
        assert_eq!(js_trim("\u{feff}\u{a0}a\u{3000}\u{2028}"), "a");
        assert_eq!(js_trim_start("  a  "), "a  ");
        assert_eq!(js_trim_end("  a  "), "  a");
        assert_eq!(js_trim(""), "");
    }

    #[test]
    fn groups_en_us_integers() {
        assert_eq!(en_us_integer(1234567), "1,234,567");
        assert_eq!(en_us_integer(0), "0");
        assert_eq!(en_us_integer(999), "999");
        assert_eq!(en_us_integer(1000), "1,000");
        assert_eq!(en_us_integer(1000000), "1,000,000");
    }

    #[test]
    fn compares_like_nodes_en_us_collator() {
        assert_eq!(locale_compare("a", "B"), Ordering::Less);
        assert_eq!(locale_compare("Z", "z"), Ordering::Greater);
        assert_eq!(locale_compare("a", "a"), Ordering::Equal);
        assert_eq!(locale_compare("é", "f"), Ordering::Less);
        assert_eq!(locale_compare("10", "9"), Ordering::Less);
    }
}

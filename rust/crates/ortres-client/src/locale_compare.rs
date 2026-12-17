use std::cmp::Ordering;
use std::sync::LazyLock;

use icu_collator::{CollatorBorrowed, options::CollatorOptions};
use icu_locale_core::locale;

/// Node's default collator (`en-US`). `None` only if ICU data fails to load.
pub static COLLATOR: LazyLock<Option<CollatorBorrowed<'static>>> = LazyLock::new(|| {
    icu_collator::Collator::try_new(locale!("en-US").into(), CollatorOptions::default()).ok()
});

/// `left.localeCompare(right)` under Node's default `en-US` locale, as an `Ordering`
/// (`-1` → `Less`, `0` → `Equal`, `1` → `Greater`). Falls back to `left.cmp(right)` (plain byte
/// order) when the collator data fails to load.
pub fn locale_compare(left: &str, right: &str) -> Ordering {
    match COLLATOR.as_ref() {
        Some(collator) => collator.compare(left, right),
        None => left.cmp(right),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn has_the_collator() {
        assert!(COLLATOR.is_some());
    }

    #[test]
    fn compares_like_node() {
        let cases: &[(&str, &str, Ordering)] = &[
            ("a", "b", Ordering::Less),
            ("a", "A", Ordering::Less),
            ("A", "a", Ordering::Greater),
            ("a", "a", Ordering::Equal),
            ("", "a", Ordering::Less),
            ("", "", Ordering::Equal),
            ("a", "", Ordering::Greater),
            ("é", "e", Ordering::Greater),
            ("é", "f", Ordering::Less),
            ("Z", "a", Ordering::Greater),
            ("10", "9", Ordering::Less),
            ("file10", "file9", Ordering::Less),
            ("_x", "a", Ordering::Less),
            ("-a", "a", Ordering::Less),
            ("a-b", "ab", Ordering::Less),
            ("a b", "ab", Ordering::Less),
            ("src/a.ts", "src-a.ts", Ordering::Greater),
            ("src/b.ts", "src/a/b.ts", Ordering::Greater),
            ("README.md", "readme.md", Ordering::Greater),
            ("Ärger", "Zebra", Ordering::Less),
            ("ä", "a", Ordering::Greater),
            ("a.ts", "a_ts", Ordering::Greater),
            ("x/y", "x.y", Ordering::Greater),
            ("octo/repo", "octo-org/repo", Ordering::Greater),
        ];
        for (left, right, expected) in cases {
            assert_eq!(
                locale_compare(left, right),
                *expected,
                "left={left:?} right={right:?}"
            );
        }
    }

    #[test]
    fn sorts_like_node() {
        let mut values = vec![
            "b", "a", "B", "é", "e", "_x", "10", "9", "Á", "z", "", "a-b", "ab",
        ];
        values.sort_by(|left, right| locale_compare(left, right));
        assert_eq!(
            values,
            vec![
                "", "_x", "10", "9", "a", "Á", "a-b", "ab", "b", "B", "e", "é", "z"
            ]
        );
    }
}

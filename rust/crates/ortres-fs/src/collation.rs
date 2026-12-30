//! Node's `localeCompare` for the collation locales whose order icu4x reproduces.
//!
//! `a.localeCompare(b)` sorts by the process locale, which Node reports as `collationLocale`
//! (`new Intl.Collator().resolvedOptions().locale`). Only locales proven against Node goldens
//! are ported: English (`en`, `en-*`, compared with `rust/fixtures/golden/collation.en/`) and
//! Vietnamese (`vi`, `vi-VN`, compared with `rust/fixtures/golden/collation.vi/`). For any
//! other locale, and for text outside the proven ranges ([`sortable`]), ortresd hands the
//! locale-sorted methods back to Node.
//!
//! A server without Node calls [`sort_alone`]: nobody else could sort, so every locale and every
//! text is answered for, in the order of icu4x.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, OnceLock};

use icu_collator::{CollatorBorrowed, options::CollatorOptions};
use icu_locale_core::{Locale, locale};
use icu_normalizer::DecomposingNormalizerBorrowed;
use icu_normalizer::properties::CanonicalCombiningClassMapBorrowed;

/// The collation in use, fixed the first time `COLLATOR` is built.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Collation {
    /// `en` and `en-*`, sorted with `en-US`.
    English,
    /// `vi` and `vi-VN`.
    Vietnamese,
}

impl Collation {
    /// The ported collation for Node's `collationLocale`, if any.
    pub fn for_node_locale(locale: &str) -> Option<Self> {
        if locale == "en" || locale.starts_with("en-") {
            Some(Self::English)
        } else if locale == "vi" || locale == "vi-VN" {
            Some(Self::Vietnamese)
        } else {
            None
        }
    }

    fn locale(self) -> Locale {
        match self {
            Self::English => locale!("en-US"),
            Self::Vietnamese => locale!("vi"),
        }
    }
}

static COLLATION: OnceLock<Collation> = OnceLock::new();

/// Set when Node's `collationLocale` is not one `COLLATOR` sorts like.
static UNPORTED: AtomicBool = AtomicBool::new(false);

/// The locale given to [`sort_alone`].
static ALONE: OnceLock<Locale> = OnceLock::new();

/// Node's `localeCompare` under the collation chosen with [`set_node_locale`], English
/// until then.
pub static COLLATOR: LazyLock<Option<CollatorBorrowed<'static>>> = LazyLock::new(|| {
    let collation = *COLLATION.get_or_init(|| Collation::English);
    let locale = ALONE.get().cloned().unwrap_or_else(|| collation.locale());
    icu_collator::Collator::try_new(locale.into(), CollatorOptions::default()).ok()
});

/// Sorts by `locale` without comparing with Node: there is none behind this process. Call it before
/// anything is sorted. A locale that cannot be read sorts as English.
pub fn sort_alone(locale: &str) {
    let locale = locale.parse().unwrap_or(locale!("en-US"));
    let _ = ALONE.set(locale);
}

/// Whether [`sort_alone`] was called: there is no Node to hand anything to.
pub fn alone() -> bool {
    ALONE.get().is_some()
}

/// Picks the collation for Node's `collationLocale`. True when `COLLATOR` sorts like Node:
/// the locale is ported and no comparison ran under another collation before this call.
/// When false, [`sortable`] refuses every text, so every sort guarded by it hands back.
pub fn set_node_locale(locale: &str) -> bool {
    if alone() {
        return true;
    }
    let ported = Collation::for_node_locale(locale).is_some_and(|collation| {
        let _ = COLLATION.set(collation);
        COLLATION.get() == Some(&collation) && COLLATOR.is_some()
    });
    if !ported {
        UNPORTED.store(true, Ordering::Relaxed);
    }
    ported
}

/// Whether Node's `collationLocale` is ported: false only after [`set_node_locale`] refused it.
pub fn ported() -> bool {
    !UNPORTED.load(Ordering::Relaxed)
}

/// A sort key [`sortable`] refuses: the request goes back to Node, logged as `locale`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unsortable;

/// `Ok` when every text is [`sortable`].
pub fn check_sortable<'a>(texts: impl IntoIterator<Item = &'a str>) -> Result<(), Unsortable> {
    if texts.into_iter().all(sortable) {
        Ok(())
    } else {
        Err(Unsortable)
    }
}

/// The collation `COLLATOR` uses.
pub fn current() -> Collation {
    *COLLATION.get_or_init(|| Collation::English)
}

/// Whether `COLLATOR` orders `text` exactly like Node against any other string.
///
/// False for every text when Node's locale is not ported. Otherwise only characters from
/// [`PROVEN`] are answered for, under English and Vietnamese alike: Node 24's ICU 78
/// (Unicode 17, CLDR 48) and icu4x 2.4 (Unicode 18, CLDR 49) order Han ideographs and code
/// points assigned in only one of the two versions differently. Under Vietnamese, ICU4C and
/// icu4x also match Vietnamese contractions (`ô`, `ơ`, `ă`, ...) differently when one
/// combining sequence carries two of their marks, for example `o` + horn + circumflex; no
/// Vietnamese word does. Such text is left to Node.
pub fn sortable(text: &str) -> bool {
    alone() || (ported() && sortable_under(current(), text))
}

/// Whether any fixed `en-US` collator (`ortres_shared::js_text::locale_compare`, which cannot
/// follow [`set_node_locale`]) orders `text` like Node: ASCII under a ported locale. Both
/// goldens prove ASCII, and the Vietnamese tailoring only reorders non-ASCII letters and
/// combining marks, so ASCII sorts alike under every ported collation.
pub fn ascii_sortable(text: &str) -> bool {
    alone() || (ported() && text.is_ascii())
}

fn sortable_under(collation: Collation, text: &str) -> bool {
    text.is_ascii()
        || (text.chars().all(proven)
            && (collation == Collation::English || !doubles_vietnamese_marks(text)))
}

/// The code point ranges the English and Vietnamese goldens prove one by one against Node
/// (`rust/fixtures/golden/collation.en/`, `rust/fixtures/golden/collation.vi/`).
pub const PROVEN: &[(char, char)] = &[
    // Latin, IPA, spacing modifiers, combining diacritics, Greek, Cyrillic.
    ('\u{0}', '\u{52f}'),
    // Latin Extended Additional: every precomposed Vietnamese vowel with a tone.
    ('\u{1e00}', '\u{1eff}'),
    // General punctuation.
    ('\u{2000}', '\u{206f}'),
    // Currency symbols up to U+20BF.
    ('\u{20a0}', '\u{20bf}'),
    // Letterlike symbols, number forms, arrows, mathematical operators, misc technical.
    ('\u{2100}', '\u{23ff}'),
    // Enclosed alphanumerics through dingbats.
    ('\u{2460}', '\u{27bf}'),
    // CJK symbols and punctuation, hiragana, katakana (no ideographs).
    ('\u{3000}', '\u{3004}'),
    ('\u{3008}', '\u{3020}'),
    ('\u{3030}', '\u{3037}'),
    ('\u{303c}', '\u{30ff}'),
    // Hangul syllables.
    ('\u{ac00}', '\u{d7a3}'),
    // Halfwidth and fullwidth forms.
    ('\u{ff00}', '\u{ffef}'),
    // Emoji: pictographs, emoticons, supplemental symbols.
    ('\u{1f300}', '\u{1f64f}'),
    ('\u{1f900}', '\u{1f9ff}'),
];

fn proven(c: char) -> bool {
    PROVEN
        .iter()
        .any(|(first, last)| (*first..=*last).contains(&c))
}

/// Whether some combining sequence of `text` (a starter and the non-starters after it, in
/// NFD) holds two or more circumflex, breve or horn marks.
fn doubles_vietnamese_marks(text: &str) -> bool {
    let classes = CanonicalCombiningClassMapBorrowed::new();
    let mut marks = 0;
    for c in DecomposingNormalizerBorrowed::new_nfd().normalize_iter(text.chars()) {
        if classes.get_u8(c) == 0 {
            marks = 0;
        } else if matches!(c, '\u{302}' | '\u{306}' | '\u{31b}') {
            marks += 1;
            if marks >= 2 {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ports_english_and_vietnamese_only() {
        assert_eq!(Collation::for_node_locale("en"), Some(Collation::English));
        assert_eq!(
            Collation::for_node_locale("en-GB"),
            Some(Collation::English)
        );
        assert_eq!(
            Collation::for_node_locale("vi"),
            Some(Collation::Vietnamese)
        );
        assert_eq!(
            Collation::for_node_locale("vi-VN"),
            Some(Collation::Vietnamese)
        );
        for other in ["", "fr", "fr-FR", "vi-US", "vi-VN-u-co-trad", "vie", "de"] {
            assert_eq!(Collation::for_node_locale(other), None, "{other}");
        }
    }

    #[test]
    fn refuses_what_icu4x_orders_unlike_node_under_both_collations() {
        for collation in [Collation::English, Collation::Vietnamese] {
            for text in [
                "",
                "README.md",
                "feature/login-2",
                "café",
                "Ångström",
                "Straße",
                "naïve résumé",
                "Москва",
                "Αθήνα",
                "ひらがな",
                "한국어",
                "😀",
                "Ｆｉｌｅ",
            ] {
                assert!(sortable_under(collation, text), "{collation:?} {text:?}");
            }
            for text in [
                "中文",
                "src/漢字.ts",
                "\u{3400}",
                "\u{20000}",
                // Assigned in only one of Unicode 17 and 18, or newer emoji.
                "a\u{557}",
                "\u{b52}",
                "\u{20c1}",
                "\u{12000}",
                "\u{1fae9}",
            ] {
                assert!(!sortable_under(collation, text), "{collation:?} {text:?}");
            }
        }
        // Two Vietnamese contraction marks in one sequence: a Vietnamese tailoring rule only.
        assert!(sortable_under(Collation::English, "ơ\u{302}"));
        assert!(!sortable_under(Collation::Vietnamese, "ơ\u{302}"));
    }

    #[test]
    fn fixed_en_us_sorts_answer_ascii_only() {
        assert!(ascii_sortable(""));
        assert!(ascii_sortable("2026-09-27T00:17:00.000Z"));
        assert!(!ascii_sortable("café"));
        assert!(!ascii_sortable("２０２６-09-27"));
    }

    #[test]
    fn finds_doubled_vietnamese_marks() {
        for text in [
            "",
            "abc",
            "đường",
            "Việt Nam",
            "ộp",
            "ợ",
            "ặ",
            "ừ",
            "o\u{323}\u{302}",
        ] {
            assert!(!doubles_vietnamese_marks(text), "{text:?}");
        }
        for text in [
            "ơ\u{302}",
            "o\u{31b}\u{323}\u{302}",
            "ă\u{302}",
            "Ô\u{306}x",
            "ư\u{31b}",
        ] {
            assert!(doubles_vietnamese_marks(text), "{text:?}");
        }
        // A starter in between ends the sequence.
        assert!(!doubles_vietnamese_marks("ơa\u{302}"));
    }
}

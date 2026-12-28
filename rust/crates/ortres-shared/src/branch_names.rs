//! The branch name formatters of `packages/shared/src/git.ts`.

use std::sync::LazyLock;

use icu_normalizer::DecomposingNormalizerBorrowed;
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::js_text::{is_js_space, js_trim};

/// `BranchNamingMode` of `packages/contracts/src/settings.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BranchNamingMode {
    Static,
    Semantic,
    Custom,
}

/// `BranchNamingOptions` of `packages/contracts/src/settings.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct BranchNamingOptions {
    pub mode: BranchNamingMode,
    #[serde(default)]
    pub prefix: String,
    #[serde(default)]
    pub instructions: String,
}

/// `LATIN_FOLDS` of `packages/shared/src/path.ts`: letters NFKD leaves whole or splits with a
/// spacing mark.
const LATIN_FOLDS: [(char, &str); 27] = [
    ('Ŀ', "L"),
    ('ŀ', "l"),
    ('ŉ', "n"),
    ('Đ', "D"),
    ('đ', "d"),
    ('Ð', "D"),
    ('ð', "d"),
    ('ß', "ss"),
    ('ẞ', "SS"),
    ('Ł', "L"),
    ('ł', "l"),
    ('Ø', "O"),
    ('ø', "o"),
    ('Æ', "AE"),
    ('æ', "ae"),
    ('Œ', "OE"),
    ('œ', "oe"),
    ('Þ', "TH"),
    ('þ', "th"),
    ('Ħ', "H"),
    ('ħ', "h"),
    ('ı', "i"),
    ('ĸ', "q"),
    ('Ŋ', "N"),
    ('ŋ', "n"),
    ('Ŧ', "T"),
    ('ŧ', "t"),
];

/// `foldLatinDiacritics` of `packages/shared/src/path.ts`.
pub fn fold_latin_diacritics(text: &str) -> String {
    let mut folded = String::with_capacity(text.len());
    for letter in text.chars() {
        match LATIN_FOLDS.iter().find(|(from, _)| *from == letter) {
            Some((_, to)) => folded.push_str(to),
            None => folded.push(letter),
        }
    }
    DecomposingNormalizerBorrowed::new_nfkd()
        .normalize(&folded)
        .chars()
        .filter(|letter| !('\u{300}'..='\u{36f}').contains(letter))
        .collect()
}

/// `WINDOWS_RESERVED_NAME` of `packages/shared/src/path.ts`.
fn is_windows_reserved_name(slug: &str) -> bool {
    let numbered = |name: &str| {
        slug.strip_prefix(name)
            .is_some_and(|number| matches!(number.as_bytes(), [b'1'..=b'9']))
    };
    matches!(slug, "con" | "prn" | "aux" | "nul") || numbered("com") || numbered("lpt")
}

/// `newProjectFolderName` of `packages/shared/src/path.ts`.
pub fn new_project_folder_name(name: &str) -> String {
    let lower = fold_latin_diacritics(name).to_lowercase();
    let words: Vec<&str> = lower
        .split(|letter| !matches!(letter, 'a'..='z' | '0'..='9'))
        .filter(|word| !word.is_empty())
        .collect();
    // Only ASCII is left, so 64 characters are the 64 UTF-16 units of `slice`.
    let slug: String = words.join("-").chars().take(64).collect();
    let slug = slug.trim_end_matches('-');
    if slug.is_empty() {
        return "project".to_string();
    }
    if is_windows_reserved_name(slug) {
        format!("{slug}-project")
    } else {
        slug.to_string()
    }
}

/// `sanitizeBranchFragment`.
pub fn sanitize_branch_fragment(raw: &str) -> String {
    let is_edge = |letter: char| matches!(letter, '.' | '/' | '_' | '-');
    let folded = fold_latin_diacritics(raw);
    let normalized = js_trim(&folded)
        .to_lowercase()
        .replace(['\'', '"', '`'], "");
    let normalized = normalized.trim_matches(|letter| is_edge(letter) || is_js_space(letter));
    let mut fragment = String::with_capacity(normalized.len());
    for letter in normalized.chars() {
        let letter = match letter {
            'a'..='z' | '0'..='9' | '/' | '_' => letter,
            _ => '-',
        };
        // Runs of `/` and of `-` each become one.
        if !(matches!(letter, '/' | '-') && fragment.ends_with(letter)) {
            fragment.push(letter);
        }
    }
    // Only ASCII is left, so 64 characters are the 64 UTF-16 units of `slice`.
    let fragment: String = fragment.trim_matches(is_edge).chars().take(64).collect();
    let fragment = fragment.trim_end_matches(is_edge);
    if fragment.is_empty() {
        "update".to_string()
    } else {
        fragment.to_string()
    }
}

/// `sanitizeFeatureBranchName`.
pub fn sanitize_feature_branch_name(raw: &str) -> String {
    let fragment = sanitize_branch_fragment(raw);
    if fragment.contains('/') {
        fragment
    } else {
        format!("feature/{fragment}")
    }
}

/// `resolveAutoFeatureBranchName`: the preferred name, numbered where a branch is in its way.
pub fn resolve_auto_feature_branch_name(existing: &[String], preferred: &str) -> String {
    let preferred = js_trim(preferred);
    let base = sanitize_feature_branch_name(if preferred.is_empty() {
        "feature/update"
    } else {
        preferred
    });
    let existing: Vec<String> = existing.iter().map(|name| name.to_lowercase()).collect();
    let parts: Vec<&str> = base.split('/').collect();
    let mut resolved = String::new();
    for (index, part) in parts.iter().enumerate() {
        let base = if resolved.is_empty() {
            (*part).to_owned()
        } else {
            format!("{resolved}/{part}")
        };
        let is_last = index + 1 == parts.len();
        let is_taken = |candidate: &str| {
            existing.iter().any(|name| {
                name == candidate
                    || (is_last
                        && (name.strip_prefix(candidate)).is_some_and(|rest| rest.starts_with('/')))
            })
        };
        let mut candidate = base.clone();
        let mut suffix = 2;
        while is_taken(&candidate) {
            candidate = format!("{base}-{suffix}");
            suffix += 1;
        }
        resolved = candidate;
    }
    resolved
}

/// `buildTemporaryWorktreeBranchName`, from random hex digits.
pub fn build_temporary_worktree_branch_name(random_hex: &str) -> String {
    let token = random_hex.to_lowercase();
    let token = token.chars().filter(char::is_ascii_hexdigit).take(8);
    format!("{WORKTREE_BRANCH_PREFIX}/{}", token.collect::<String>())
}

/// `formatGeneratedBranchName`.
pub fn format_generated_branch_name(raw: &str, naming: Option<&BranchNamingOptions>) -> String {
    if naming.is_some_and(|naming| naming.mode == BranchNamingMode::Custom) {
        return js_trim(raw).to_string();
    }
    let branch = sanitize_branch_fragment(raw);
    let Some(naming) = naming.filter(|naming| naming.mode == BranchNamingMode::Static) else {
        return branch;
    };
    let prefix = naming
        .prefix
        .split('/')
        .map(sanitize_prefix_part)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("/");
    if prefix.is_empty() {
        branch
    } else {
        format!("{prefix}/{branch}")
    }
}

/// One `/`-separated part of a static prefix; its case is kept.
fn sanitize_prefix_part(part: &str) -> String {
    let mut sanitized = String::with_capacity(part.len());
    for letter in part.chars() {
        let letter = if letter.is_ascii_alphanumeric() || letter == '_' {
            letter
        } else {
            '-'
        };
        if !(letter == '-' && sanitized.ends_with('-')) {
            sanitized.push(letter);
        }
    }
    sanitized.trim_matches('-').to_string()
}

/// `sanitizeFeatureBranchName`.
pub fn sanitize_feature_branch_name(raw: &str) -> String {
    let sanitized = sanitize_branch_fragment(raw);
    if sanitized.contains('/') {
        sanitized
    } else {
        format!("feature/{sanitized}")
    }
}

const WORKTREE_BRANCH_PREFIX: &str = "ortres";

static TEMPORARY_WORKTREE_BRANCH: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"\A(?:(?:ortres|t3|t3code)[-/][0-9a-f]{8}|t3code/[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12})\z",
    )
    .ok()
});

/// `flattenTemporaryWorktreeBranchName`: a temporary `ortres/<hex>` name without its slash, as an
/// existing `ortres` branch blocks names nested under it.
pub fn flatten_temporary_worktree_branch_name(ref_name: &str) -> String {
    let normalized = js_trim(ref_name).to_lowercase();
    let token = (normalized.find(['-', '/'])).map_or(normalized.as_str(), |separator| {
        &normalized[separator + 1..]
    });
    let token: String = token.chars().take(8).collect();
    format!("{WORKTREE_BRANCH_PREFIX}-{token}")
}

/// `isTemporaryWorktreeBranch`: a name this app, or the one it is a fork of, made up.
pub fn is_temporary_worktree_branch(ref_name: &str) -> bool {
    let normalized = js_trim(ref_name).to_lowercase();
    (TEMPORARY_WORKTREE_BRANCH.as_ref()).is_some_and(|pattern| pattern.is_match(&normalized))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn numbers_a_feature_branch_whose_name_is_taken() {
        for (preferred, existing, resolved) in [
            (
                "fix/refine-toolbar",
                &["FIX/refine-toolbar", "fix/refine-toolbar-2"][..],
                "fix/refine-toolbar-3",
            ),
            ("fix/name", &["fix"], "fix-2/name"),
            ("fix/name", &["fix/name/child"], "fix/name-2"),
            ("fix/name", &["fixes", "fix/name-extra/child"], "fix/name"),
            ("Fix the Thing!", &[], "feature/fix-the-thing"),
            ("  ", &["feature/update"], "feature/update-2"),
        ] {
            let existing: Vec<String> = existing.iter().map(|name| (*name).to_owned()).collect();
            assert_eq!(
                resolve_auto_feature_branch_name(&existing, preferred),
                resolved
            );
        }
    }

    #[test]
    fn tells_a_temporary_worktree_branch_from_one_someone_named() {
        for (name, temporary) in [
            ("ortres/deadbeef", true),
            (" ortres/deadbeef ", true),
            ("ortres/DEADBEEF", true),
            // Names of before the fork.
            ("t3/deadbeef", true),
            ("t3-deadbeef", true),
            ("t3code/deadbeef", true),
            ("t3code-deadbeef", true),
            ("t3code/f4ae4e0e-f971-4d48-b4f2-9cf0aa54ab12", true),
            ("ortres/f4ae4e0e-f971-4d48-b4f2-9cf0aa54ab12", false),
            // Not a version 4 UUID.
            ("t3code/f4ae4e0e-f971-1d48-b4f2-9cf0aa54ab12", false),
            ("t3code/f4ae4e0e-f971-4d48-c4f2-9cf0aa54ab12", false),
            ("ortres-deadbeef", true),
            ("ortres-deadbeef-extra", false),
            ("ortres-feature", false),
            ("ortres/feature/demo", false),
            ("main", false),
            ("ortres/deadbeef-extra", false),
        ] {
            assert_eq!(is_temporary_worktree_branch(name), temporary, "{name}");
        }
    }

    #[test]
    fn flattens_a_temporary_worktree_branch() {
        for (name, flat) in [
            ("ortres/deadbeef", "ortres-deadbeef"),
            (
                "t3code/f4ae4e0e-f971-4d48-b4f2-9cf0aa54ab12",
                "ortres-f4ae4e0e",
            ),
            ("t3code-deadbeef", "ortres-deadbeef"),
            ("t3code/deadbeef", "ortres-deadbeef"),
        ] {
            assert_eq!(flatten_temporary_worktree_branch_name(name), flat);
        }
    }

    #[test]
    fn names_a_new_projects_folder_from_any_typed_name() {
        let named = [
            ("Pinball Stats", "pinball-stats"),
            ("  Café & Crème!  ", "cafe-creme"),
            ("Đặt tên dự án", "dat-ten-du-an"),
            ("Straßenbahn GROẞ", "strassenbahn-gross"),
            ("Łódź sklep", "lodz-sklep"),
            ("Øl på Þingvellir ı", "ol-pa-thingvellir-i"),
            ("Aŉa", "ana"),
            ("../../etc", "etc"),
            ("🎱🎱", "project"),
            ("Con", "con-project"),
            ("LPT1", "lpt1-project"),
            ("console", "console"),
        ];
        for (name, folder) in named {
            assert_eq!(new_project_folder_name(name), folder);
        }
        let long = "a".repeat(63);
        assert_eq!(new_project_folder_name(&format!("{long} b")), long);
    }

    #[test]
    fn sanitizes_an_explicit_namespace_before_preserving_it() {
        assert_eq!(
            sanitize_feature_branch_name(" \"FIX//Calendar recruitment filter\" "),
            "fix/calendar-recruitment-filter"
        );
    }

    // regression: #15615 generated branch namespaces are preserved
    #[test]
    fn keeps_the_fallback_for_unprefixed_input() {
        for (input, expected) in [
            ("refine toolbar", "feature/refine-toolbar"),
            (" /?. / ", "feature/update"),
            ("fix///", "feature/fix"),
        ] {
            assert_eq!(sanitize_feature_branch_name(input), expected, "{input}");
        }
    }

    #[test]
    fn keeps_accented_letters_as_their_plain_letters() {
        assert_eq!(
            sanitize_feature_branch_name("fix/Añadir validación del café"),
            "fix/anadir-validacion-del-cafe"
        );
    }

    #[test]
    fn keeps_words_with_letters_that_have_no_unicode_decomposition_whole() {
        assert_eq!(
            sanitize_feature_branch_name("Größe der Straße korrigieren"),
            "feature/grosse-der-strasse-korrigieren"
        );
        assert_eq!(sanitize_feature_branch_name("fix/Đặt tên"), "fix/dat-ten");
        assert_eq!(
            sanitize_feature_branch_name("Napraw błąd w żółtym przycisku"),
            "feature/napraw-blad-w-zoltym-przycisku"
        );
    }

    #[test]
    fn normalizes_an_invalid_static_prefix() {
        for (prefix, expected) in [
            (" Team / Jules.lock/", "Team/Jules-lock/add-search"),
            ("-team//feature@{new}", "team/feature-new/add-search"),
            (" /?. / ", "add-search"),
        ] {
            let naming = BranchNamingOptions {
                mode: BranchNamingMode::Static,
                prefix: prefix.to_string(),
                instructions: String::new(),
            };
            assert_eq!(
                format_generated_branch_name("Add Search", Some(&naming)),
                expected,
                "{prefix}"
            );
        }
    }

    #[test]
    fn builds_a_temporary_worktree_branch_from_random_hex() {
        assert_eq!(
            build_temporary_worktree_branch_name("DEADBEEF-1234"),
            "ortres/deadbeef"
        );
    }

    #[test]
    fn uses_the_models_semantic_prefix_without_the_stored_static_prefix() {
        let naming = BranchNamingOptions {
            mode: BranchNamingMode::Semantic,
            prefix: "t3code".to_string(),
            instructions: String::new(),
        };
        assert_eq!(
            format_generated_branch_name("feat/Add Search", Some(&naming)),
            "feat/add-search"
        );
    }
}

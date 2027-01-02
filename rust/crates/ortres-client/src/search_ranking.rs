//! Search scoring helpers for the native client, ported from
//! `packages/shared/src/searchRanking.ts` (the scoring part only).

/// JavaScript's `String.prototype.trim` / regex `\s` whitespace set.
pub fn is_js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

/// `value.trim()` in JavaScript.
pub fn js_trim(value: &str) -> &str {
    value.trim_matches(is_js_whitespace)
}

/// `normalizeSearchQuery(input)` without `trimLeadingPattern`: `js_trim`, lowercase, and fold
/// accents by decomposing and dropping combining marks. `""` when the trimmed text is empty.
pub fn normalize_search_query(input: &str) -> String {
    use unicode_normalization::UnicodeNormalization;

    let trimmed = js_trim(input);
    if trimmed.is_empty() {
        return String::new();
    }
    trimmed
        .to_lowercase()
        .nfd()
        .filter(|character| !is_combining_mark(*character))
        .collect()
}

fn is_combining_mark(character: char) -> bool {
    matches!(
        u32::from(character),
        0x0300..=0x036F
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x20D0..=0x20FF
            | 0xFE20..=0xFE2F
    )
}

fn utf16(value: &str) -> Vec<u16> {
    value.encode_utf16().collect()
}

fn utf16_len(value: &[u16]) -> i64 {
    i64::try_from(value.len()).unwrap_or(i64::MAX)
}

/// First index of `needle` in `haystack`, in UTF-16 code units.
fn find_subslice(haystack: &[u16], needle: &[u16]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

pub fn score_subsequence_match(value: &str, query: &str, ignore_position: bool) -> Option<i64> {
    let value = utf16(value);
    let query = utf16(query);
    if query.is_empty() {
        return Some(0);
    }
    let mut query_index = 0usize;
    let mut first_match: Option<i64> = None;
    let mut previous_match: Option<i64> = None;
    let mut gap_penalty: i64 = 0;
    for (value_index, unit) in value.iter().enumerate() {
        if *unit != query[query_index] {
            continue;
        }
        let value_index = i64::try_from(value_index).unwrap_or(i64::MAX);
        if first_match.is_none() {
            first_match = Some(value_index);
        }
        if let Some(previous) = previous_match {
            gap_penalty += value_index - previous - 1;
        }
        previous_match = Some(value_index);
        query_index += 1;
        if query_index == query.len() {
            let span_penalty = value_index - first_match.unwrap_or(0) + 1 - utf16_len(&query);
            if ignore_position {
                return Some(gap_penalty * 3 + span_penalty);
            }
            let length_penalty = (utf16_len(&value) - utf16_len(&query)).min(64);
            return Some(
                first_match.unwrap_or(0) * 2 + gap_penalty * 3 + span_penalty + length_penalty,
            );
        }
    }
    None
}

fn length_penalty(value: &[u16], query: &[u16]) -> i64 {
    (utf16_len(value) - utf16_len(query)).clamp(0, 64)
}

fn find_boundary_match_index(value: &[u16], query: &[u16], markers: &[&str]) -> Option<i64> {
    let mut best: Option<i64> = None;
    for marker in markers {
        let marker_units = utf16(marker);
        let mut needle = marker_units.clone();
        needle.extend_from_slice(query);
        let Some(index) = find_subslice(value, &needle) else {
            continue;
        };
        let candidate = i64::try_from(index).unwrap_or(i64::MAX) + utf16_len(&marker_units);
        if best.is_none_or(|current| candidate < current) {
            best = Some(candidate);
        }
    }
    best
}

/// `scoreQueryMatch`'s input object. `None` = the TS property is absent.
#[derive(Debug, Clone, Default)]
pub struct QueryMatchInput<'a> {
    pub value: &'a str,
    pub query: &'a str,
    pub exact_base: i64,
    pub prefix_base: Option<i64>,
    pub boundary_base: Option<i64>,
    pub includes_base: Option<i64>,
    pub fuzzy_base: Option<i64>,
    /// `boundaryMarkers`; `None` means the default `[" ", "-", "_", "/"]`.
    pub boundary_markers: Option<&'a [&'a str]>,
    pub ignore_position: bool,
}

pub fn score_query_match(input: &QueryMatchInput<'_>) -> Option<i64> {
    let value = utf16(input.value);
    let query = utf16(input.query);
    let penalty = if input.ignore_position {
        0
    } else {
        length_penalty(&value, &query)
    };
    if value.is_empty() || query.is_empty() {
        return None;
    }
    if value == query {
        return Some(input.exact_base);
    }
    if let Some(prefix_base) = input.prefix_base
        && value.starts_with(&query)
    {
        return Some(prefix_base + penalty);
    }
    if let Some(boundary_base) = input.boundary_base {
        let markers: &[&str] = input.boundary_markers.unwrap_or(&[" ", "-", "_", "/"]);
        if let Some(index) = find_boundary_match_index(&value, &query, markers) {
            let position = if input.ignore_position { 0 } else { index * 2 };
            return Some(boundary_base + position + penalty);
        }
    }
    if let Some(includes_base) = input.includes_base
        && let Some(index) = find_subslice(&value, &query)
    {
        let position = if input.ignore_position {
            0
        } else {
            i64::try_from(index).unwrap_or(i64::MAX) * 2
        };
        return Some(includes_base + position + penalty);
    }
    if let Some(fuzzy_base) = input.fuzzy_base
        && let Some(score) =
            score_subsequence_match(input.value, input.query, input.ignore_position)
    {
        return Some(fuzzy_base + score);
    }
    None
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn base<'a>(value: &'a str, query: &'a str) -> QueryMatchInput<'a> {
        QueryMatchInput {
            value,
            query,
            exact_base: 0,
            prefix_base: Some(10),
            boundary_base: Some(20),
            includes_base: Some(30),
            fuzzy_base: None,
            boundary_markers: None,
            ignore_position: false,
        }
    }

    #[test]
    fn normalizes_queries_like_javascript() {
        assert_eq!(normalize_search_query("  Hello World  "), "hello world");
        assert_eq!(normalize_search_query("   "), "");
        assert_eq!(normalize_search_query("\u{a0}ÉCOLE\t"), "ecole");
        assert_eq!(normalize_search_query("  Café Noël  "), "cafe noel");
        assert_eq!(normalize_search_query("e\u{301}"), "e");
        assert_eq!(normalize_search_query("\u{feff}Abc"), "abc");
        assert_eq!(js_trim("\u{85}a"), "\u{85}a");
    }

    #[test]
    fn scores_subsequence_matches_in_utf16_units() {
        assert_eq!(score_subsequence_match("ghfixci", "gfc", false), Some(16));
        assert_eq!(
            score_subsequence_match("github-fix-ci", "gfc", false),
            Some(46)
        );
        assert_eq!(
            score_subsequence_match("github-fix-ci", "gfc", true),
            Some(36)
        );
        assert_eq!(score_subsequence_match("abc", "", false), Some(0));
        assert_eq!(score_subsequence_match("abc", "abd", false), None);
        assert_eq!(score_subsequence_match("😀abc", "ac", false), Some(11));
    }

    #[test]
    fn scores_query_matches_like_node() {
        let mut input = base("gh-fix-ci", "fix");
        input.boundary_markers = Some(&["-"]);
        assert_eq!(score_query_match(&input), Some(32));

        let mut input = base("highfixci", "fix");
        input.boundary_markers = Some(&["-"]);
        assert_eq!(score_query_match(&input), Some(44));

        assert_eq!(score_query_match(&base("fix", "fix")), Some(0));
        assert_eq!(score_query_match(&base("fixture", "fix")), Some(14));
        assert_eq!(score_query_match(&base("a fix", "fix")), Some(26));
        let mut input = base("a fix", "fix");
        input.ignore_position = true;
        assert_eq!(score_query_match(&input), Some(20));

        assert_eq!(score_query_match(&base("", "fix")), None);
        assert_eq!(score_query_match(&base("fox", "")), None);

        let mut input = base("f-i-x", "fix");
        input.fuzzy_base = Some(100);
        assert_eq!(score_query_match(&input), Some(110));
        assert_eq!(score_query_match(&base("f-i-x", "fix")), None);

        assert_eq!(score_query_match(&base("x/a_fix b-fix", "fix")), Some(38));
        assert_eq!(score_query_match(&base("😀😀 fix", "fix")), Some(35));
        let long = format!("{}fix", "a".repeat(100));
        assert_eq!(score_query_match(&base(&long, "fix")), Some(294));
    }

    #[test]
    fn exact_only_input_misses_the_rest() {
        let input = QueryMatchInput {
            value: "fixture",
            query: "fix",
            exact_base: 5,
            ..Default::default()
        };
        assert_eq!(score_query_match(&input), None);
        assert_eq!(
            score_query_match(&QueryMatchInput {
                value: "fix",
                query: "fix",
                exact_base: 5,
                ..Default::default()
            }),
            Some(5)
        );
    }
}

use crate::js_text::{js_trim, locale_compare};

#[derive(Clone, Debug, PartialEq)]
pub struct RankedSearchResult<T> {
    pub item: T,
    pub score: i64,
    pub tie_breaker: String,
}

/// `normalizeSearchQuery(input, { trimLeadingPattern })`. Every caller's pattern has the form
/// `/^[…] +/`, so it is passed as the character test of that class.
pub fn normalize_search_query(input: &str, trim_leading: Option<&dyn Fn(char) -> bool>) -> String {
    let trimmed = js_trim(input);
    if trimmed.is_empty() {
        return String::new();
    }
    let stripped = match trim_leading {
        Some(test) => trimmed.trim_start_matches(test),
        None => trimmed,
    };
    stripped.to_lowercase()
}

fn utf16(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

fn find_index(haystack: &[u16], needle: &[u16], from: usize) -> Option<usize> {
    if needle.is_empty() {
        return Some(from.min(haystack.len()));
    }
    haystack
        .get(from..)?
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|offset| from + offset)
}

pub fn score_subsequence_match(value: &str, query: &str, ignore_position: bool) -> Option<i64> {
    let value_units = utf16(value);
    let query_units = utf16(query);
    if query_units.is_empty() {
        return Some(0);
    }
    let mut query_index = 0usize;
    let mut first_match_index: i64 = -1;
    let mut previous_match_index: i64 = -1;
    let mut gap_penalty: i64 = 0;
    for (value_index, unit) in value_units.iter().enumerate() {
        if *unit != query_units[query_index] {
            continue;
        }
        let value_index = value_index as i64;
        if first_match_index == -1 {
            first_match_index = value_index;
        }
        if previous_match_index != -1 {
            gap_penalty += value_index - previous_match_index - 1;
        }
        previous_match_index = value_index;
        query_index += 1;
        if query_index == query_units.len() {
            let span_penalty = value_index - first_match_index + 1 - query_units.len() as i64;
            if ignore_position {
                return Some(gap_penalty * 3 + span_penalty);
            }
            let length_penalty = (value_units.len() as i64 - query_units.len() as i64).min(64);
            return Some(first_match_index * 2 + gap_penalty * 3 + span_penalty + length_penalty);
        }
    }
    None
}

fn length_penalty(value_len: i64, query_len: i64) -> i64 {
    (value_len - query_len).clamp(0, 64)
}

fn find_boundary_match_index(
    value: &[u16],
    query: &[u16],
    boundary_markers: &[&str],
) -> Option<i64> {
    let mut best_index: Option<i64> = None;
    for marker in boundary_markers {
        let marker_units = utf16(marker);
        let mut needle = marker_units.clone();
        needle.extend_from_slice(query);
        let Some(index) = find_index(value, &needle, 0) else {
            continue;
        };
        let match_index = (index + marker_units.len()) as i64;
        if best_index.is_none_or(|best| match_index < best) {
            best_index = Some(match_index);
        }
    }
    best_index
}

#[derive(Clone, Debug)]
pub struct QueryMatchInput<'a> {
    pub value: &'a str,
    pub query: &'a str,
    pub exact_base: i64,
    pub prefix_base: Option<i64>,
    pub boundary_base: Option<i64>,
    pub includes_base: Option<i64>,
    pub fuzzy_base: Option<i64>,
    /// `None` means TypeScript's default `[" ", "-", "_", "/"]`.
    pub boundary_markers: Option<&'a [&'a str]>,
    pub ignore_position: bool,
}

pub fn score_query_match(input: &QueryMatchInput<'_>) -> Option<i64> {
    let value = input.value;
    let query = input.query;
    let value_units = utf16(value);
    let query_units = utf16(query);
    let ignore_position = input.ignore_position;
    let penalty = if ignore_position {
        0
    } else {
        length_penalty(value_units.len() as i64, query_units.len() as i64)
    };
    if value_units.is_empty() || query_units.is_empty() {
        return None;
    }
    if value == query {
        return Some(input.exact_base);
    }
    if let Some(prefix_base) = input.prefix_base
        && value_units.starts_with(&query_units)
    {
        return Some(prefix_base + penalty);
    }
    if let Some(boundary_base) = input.boundary_base {
        let default_markers = [" ", "-", "_", "/"];
        let markers = input.boundary_markers.unwrap_or(&default_markers[..]);
        if let Some(boundary_index) = find_boundary_match_index(&value_units, &query_units, markers)
        {
            return Some(
                boundary_base
                    + (if ignore_position {
                        0
                    } else {
                        boundary_index * 2
                    })
                    + penalty,
            );
        }
    }
    if let Some(includes_base) = input.includes_base
        && let Some(includes_index) = find_index(&value_units, &query_units, 0)
    {
        return Some(
            includes_base
                + (if ignore_position {
                    0
                } else {
                    includes_index as i64 * 2
                })
                + penalty,
        );
    }
    if let Some(fuzzy_base) = input.fuzzy_base
        && let Some(fuzzy_score) = score_subsequence_match(value, query, ignore_position)
    {
        return Some(fuzzy_base + fuzzy_score);
    }
    None
}

fn compare_ranked<T>(
    left: &RankedSearchResult<T>,
    right: &RankedSearchResult<T>,
) -> std::cmp::Ordering {
    match left.score.cmp(&right.score) {
        std::cmp::Ordering::Equal => locale_compare(&left.tie_breaker, &right.tie_breaker),
        ordering => ordering,
    }
}

fn find_insertion_index<T>(
    ranked: &[RankedSearchResult<T>],
    candidate: &RankedSearchResult<T>,
) -> usize {
    let mut low = 0usize;
    let mut high = ranked.len();
    while low < high {
        let middle = low + (high - low) / 2;
        if compare_ranked(candidate, &ranked[middle]).is_lt() {
            high = middle;
        } else {
            low = middle + 1;
        }
    }
    low
}

pub fn insert_ranked_search_result<T>(
    ranked: &mut Vec<RankedSearchResult<T>>,
    candidate: RankedSearchResult<T>,
    limit: usize,
) {
    if limit == 0 {
        return;
    }
    let insertion_index = find_insertion_index(ranked, &candidate);
    if ranked.len() < limit {
        ranked.insert(insertion_index, candidate);
        return;
    }
    if insertion_index >= limit {
        return;
    }
    ranked.insert(insertion_index, candidate);
    ranked.pop();
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[allow(clippy::too_many_arguments)]
    fn match_score(
        value: &str,
        query: &str,
        prefix_base: Option<i64>,
        boundary_base: Option<i64>,
        includes_base: Option<i64>,
        fuzzy_base: Option<i64>,
        boundary_markers: Option<&[&str]>,
        ignore_position: bool,
    ) -> Option<i64> {
        score_query_match(&QueryMatchInput {
            value,
            query,
            exact_base: 0,
            prefix_base,
            boundary_base,
            includes_base,
            fuzzy_base,
            boundary_markers,
            ignore_position,
        })
    }

    fn default_match(value: &str, query: &str) -> Option<i64> {
        match_score(
            value,
            query,
            Some(100),
            Some(200),
            Some(300),
            Some(400),
            None,
            false,
        )
    }

    fn ranked_item<'a>(ranked: &[RankedSearchResult<&'a str>]) -> Vec<&'a str> {
        ranked.iter().map(|entry| entry.item).collect()
    }

    fn insert<'a>(
        ranked: &mut Vec<RankedSearchResult<&'a str>>,
        item: &'a str,
        score: i64,
        tie_breaker: &str,
    ) {
        insert_ranked_search_result(
            ranked,
            RankedSearchResult {
                item,
                score,
                tie_breaker: tie_breaker.to_owned(),
            },
            4,
        );
    }

    #[test]
    fn normalizes_search_queries() {
        assert_eq!(
            normalize_search_query("  Hello World ", None),
            "hello world"
        );
        assert_eq!(normalize_search_query("   ", None), "");
        let slash = |character: char| character == '/';
        assert_eq!(normalize_search_query(" /Cmd ", Some(&slash)), "cmd");
    }

    #[test]
    fn scores_subsequence_matches() {
        assert_eq!(score_subsequence_match("hello", "hlo", false), Some(10));
        assert_eq!(score_subsequence_match("hello", "hlo", true), Some(8));
        assert_eq!(score_subsequence_match("abc", "", false), Some(0));
        assert_eq!(score_subsequence_match("abc", "abcd", false), None);
        assert_eq!(score_subsequence_match("xxabxc", "abc", false), Some(11));
        assert_eq!(score_subsequence_match("a-b-c", "abc", false), Some(10));
    }

    #[test]
    fn scores_query_matches() {
        assert_eq!(default_match("model", "model"), Some(0));
        assert_eq!(default_match("model picker", "model"), Some(107));
        assert_eq!(default_match("open model", "model"), Some(215));
        assert_eq!(
            match_score(
                "open model",
                "model",
                Some(100),
                Some(200),
                Some(300),
                Some(400),
                None,
                true
            ),
            Some(200)
        );
        assert_eq!(default_match("foo/bar", "bar"), Some(212));
        assert_eq!(default_match("xbarx", "bar"), Some(304));
        assert_eq!(default_match("bxaxr", "bar"), Some(410));
        assert_eq!(default_match("abc", "zzz"), None);
        assert_eq!(default_match("", "a"), None);
        assert_eq!(
            match_score(
                "a.bar",
                "bar",
                Some(100),
                Some(200),
                Some(300),
                Some(400),
                Some(&["."]),
                false
            ),
            Some(206)
        );
        assert_eq!(
            match_score(
                "model picker",
                "model",
                None,
                Some(200),
                Some(300),
                Some(400),
                None,
                false
            ),
            Some(307)
        );
        assert_eq!(
            match_score(
                "thread new",
                "new",
                Some(100),
                None,
                Some(300),
                Some(400),
                None,
                false
            ),
            Some(321)
        );
        assert_eq!(
            match_score(
                "thread new",
                "new",
                Some(100),
                None,
                None,
                Some(400),
                None,
                false
            ),
            Some(421)
        );
    }

    #[test]
    fn inserts_ranked_results_in_order() {
        let mut ranked: Vec<RankedSearchResult<&str>> = Vec::new();
        insert(&mut ranked, "a", 5, "b");
        assert_eq!(ranked_item(&ranked), ["a"]);
        insert(&mut ranked, "b", 3, "z");
        assert_eq!(ranked_item(&ranked), ["b", "a"]);
        insert(&mut ranked, "c", 5, "a");
        assert_eq!(ranked_item(&ranked), ["b", "c", "a"]);
        insert(&mut ranked, "d", 1, "m");
        assert_eq!(ranked_item(&ranked), ["d", "b", "c", "a"]);
        insert(&mut ranked, "e", 5, "a");
        assert_eq!(ranked_item(&ranked), ["d", "b", "c", "e"]);
        insert(&mut ranked, "f", 9, "a");
        assert_eq!(ranked_item(&ranked), ["d", "b", "c", "e"]);
        insert(&mut ranked, "g", 0, "Z");
        assert_eq!(ranked_item(&ranked), ["g", "d", "b", "c"]);
        insert(&mut ranked, "h", 0, "z");
        assert_eq!(ranked_item(&ranked), ["h", "g", "d", "b"]);

        let mut empty: Vec<RankedSearchResult<&str>> = Vec::new();
        insert_ranked_search_result(
            &mut empty,
            RankedSearchResult {
                item: "a",
                score: 1,
                tie_breaker: "b".to_owned(),
            },
            0,
        );
        assert_eq!(empty, Vec::new());
    }
}

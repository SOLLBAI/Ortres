//! The one-line snippet shown for a thread search hit, ported from `buildSearchSnippet` in
//! `apps/server/src/orchestration-v2/ThreadSearch.ts`. Positions count UTF-16 code units, like
//! JavaScript strings.

/// `SNIPPET_LENGTH`.
const SNIPPET_LENGTH: usize = 240;
/// `SNIPPET_LEAD`.
const SNIPPET_LEAD: usize = 24;
const ELLIPSIS: u16 = 0x2026;
const BACKTICK: u16 = 0x60;
const ASTERISK: u16 = 0x2a;

/// The JS `\s` set, the characters `crate::payload_scalars::js_trim` removes. All are one unit.
fn is_js_space(unit: u16) -> bool {
    matches!(
        unit,
        0x09..=0x0d
            | 0x20
            | 0xa0
            | 0x1680
            | 0x2000..=0x200a
            | 0x2028
            | 0x2029
            | 0x202f
            | 0x205f
            | 0x3000
            | 0xfeff
    )
}

/// `isLowSurrogate(text.charCodeAt(index))`; past the end `charCodeAt` is `NaN`, never low.
fn is_low_surrogate_at(units: &[u16], index: usize) -> bool {
    units
        .get(index)
        .is_some_and(|unit| (0xdc00..=0xdfff).contains(unit))
}

/// `.replace(/\*\*|`+/g, "")`.
fn strip_marks(units: &[u16]) -> Vec<u16> {
    let mut out = Vec::with_capacity(units.len());
    let mut index = 0;
    while index < units.len() {
        let unit = units[index];
        if unit == ASTERISK && units.get(index + 1) == Some(&ASTERISK) {
            index += 2;
        } else if unit == BACKTICK {
            while units.get(index) == Some(&BACKTICK) {
                index += 1;
            }
        } else {
            out.push(unit);
            index += 1;
        }
    }
    out
}

/// `.replace(/\s+/g, " ").trim()`.
fn collapse_whitespace(units: &[u16]) -> Vec<u16> {
    let mut out: Vec<u16> = Vec::with_capacity(units.len());
    let mut in_space = false;
    for &unit in units {
        if is_js_space(unit) {
            if !in_space {
                out.push(0x20);
                in_space = true;
            }
        } else {
            out.push(unit);
            in_space = false;
        }
    }
    let start = out.iter().position(|unit| !is_js_space(*unit));
    let end = out.iter().rposition(|unit| !is_js_space(*unit));
    match (start, end) {
        (Some(start), Some(end)) => out[start..=end].to_vec(),
        _ => Vec::new(),
    }
}

/// `buildSearchSnippet(text, matchStart)`. `match_start` is a UTF-16 code unit offset into `text`.
pub fn build_search_snippet(text: &str, match_start: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    let length = units.len();
    let mut start = match_start.saturating_sub(SNIPPET_LEAD);
    let match_start = match_start.min(length);
    // `slice` gives "" when its start is past its end or past the text.
    let lead = units.get(start..match_start).unwrap_or(&[]);
    if start > 0
        && let Some(offset) = lead.iter().position(|unit| is_js_space(*unit))
    {
        start += offset + 1;
    }
    if is_low_surrogate_at(&units, start) {
        start += 1;
    }
    let mut raw_end = length.min(start.saturating_add(SNIPPET_LENGTH * 2));
    if is_low_surrogate_at(&units, raw_end) {
        raw_end += 1;
    }
    let raw = units.get(start..raw_end.min(length)).unwrap_or(&[]);
    let shown = collapse_whitespace(&strip_marks(raw));
    let mut end = shown.len().min(SNIPPET_LENGTH - 2);
    if is_low_surrogate_at(&shown, end) {
        end -= 1;
    }
    let cut = end < shown.len() || raw_end < length;
    let mut result: Vec<u16> = Vec::with_capacity(end + 2);
    if start > 0 {
        result.push(ELLIPSIS);
    }
    result.extend_from_slice(&shown[..end]);
    if cut {
        result.push(ELLIPSIS);
    }
    String::from_utf16_lossy(&result)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::build_search_snippet;
    use pretty_assertions::assert_eq;

    const E: &str = "\u{1f600}";

    fn long() -> String {
        "word ".repeat(100)
    }

    #[test]
    fn search_snippet_table() {
        let long = long();
        let rows: Vec<(String, usize, String)> = vec![
            (
                "Hello **world**, see \u{60}code\u{60} here".into(),
                6,
                "Hello world, see code here".into(),
            ),
            ("abc".into(), 0, "abc".into()),
            (String::new(), 0, String::new()),
            (
                "The quick brown fox jumps over the lazy dog and keeps running far away".into(),
                40,
                "…jumps over the lazy dog and keeps running far away".into(),
            ),
            (
                "x".repeat(50) + "MATCH",
                50,
                format!("…{}MATCH", "x".repeat(24)),
            ),
            ("a\n\n\tb   c".into(), 0, "a b c".into()),
            (long.clone(), 0, format!("{}…", &long[..238])),
            (long.clone(), 250, format!("…{}…", &long[230..468])),
            (
                format!("ab{}zz", E.repeat(20)),
                27,
                format!("…{}zz", E.repeat(19)),
            ),
            (
                "\u{60}\u{60}\u{60}js\nconst x = 1;\n\u{60}\u{60}\u{60}".into(),
                0,
                "js const x = 1;".into(),
            ),
            ("abc   \n".into(), 0, "abc".into()),
            ("y".repeat(238), 0, "y".repeat(238)),
            ("y".repeat(239), 0, format!("{}…", "y".repeat(238))),
            (
                format!("{} {}", "z".repeat(470), "q".repeat(20)),
                0,
                format!("{}…", "z".repeat(238)),
            ),
            (
                format!("{}{E}{E}", "e".repeat(237)),
                0,
                format!("{}…", "e".repeat(237)),
            ),
            ("a\u{a0}\u{a0}b\u{85}c".into(), 0, "a b\u{85}c".into()),
            (
                "one two three four five six seven eight".into(),
                30,
                "…three four five six seven eight".into(),
            ),
            (
                "**bold** \u{60}x\u{60}\u{60} y".into(),
                0,
                "bold x y".into(),
            ),
        ];
        for (text, match_start, expected) in rows {
            assert_eq!(
                build_search_snippet(&text, match_start),
                expected,
                "{text:?} at {match_start}"
            );
        }
    }

    #[test]
    fn search_snippet_match_start_past_the_end() {
        // Node: the lead starts past the text, so nothing shows but the leading ellipsis.
        assert_eq!(build_search_snippet("abc", 99), "\u{2026}");
        assert_eq!(build_search_snippet("abc", 4), "abc");
    }
}

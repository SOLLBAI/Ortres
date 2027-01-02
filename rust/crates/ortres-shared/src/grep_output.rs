use std::sync::LazyLock;

use regex::{Captures, Regex};
use serde_json::{Map, Value};

use crate::js_text::{is_js_space, js_trim, js_trim_end};

const PREVIEW_BUDGET_CHARS: i64 = 8_000;
const NOTE_MAX_CHARS: usize = 500;

static SUMMARY_PREFIX: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:Found \d+ (?:match(?:es)?|files?)|No (?:files|matches) found)").ok()
});
static QUOTED_SUMMARY: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r#"(?i)^(?:Found \d+ (?:files with )?match(?:es)?|No matches found) for pattern ".*"(?: |[.:]$)"#).ok()
});
static FILE_HEADING: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^File: ([^\r\n\x{2028}\x{2029}]+)$").ok());
static NUMBERED_LINE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"^\s*(?:(?:Line |L)(\d+): ?|(\d+):)([^\r\n\x{2028}\x{2029}]*)$").ok()
});
static CONTEXT_LINE: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"^\s*\d+-").ok());
static PATH_LINE_TEXT: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"^(\s*\S[^\r\n\x{2028}\x{2029}]*?):(\d+):([^\r\n\x{2028}\x{2029}]*)$").ok()
});
static PATH_POSITIVE_LINE_TEXT: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"^(\s*\S[^\r\n\x{2028}\x{2029}]*?):(0*[1-9]\d*):([^\r\n\x{2028}\x{2029}]*)$").ok()
});
static COLON_HEADING: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^(\S[^\r\n\x{2028}\x{2029}]*):$").ok());
static OPENCODE_NUMBERED_LINE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^\s+Line \d+:").ok());
static RIPGREP_NUMBERED_LINE: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"^\d+:").ok());

fn pattern_matches(pattern: &Option<Regex>, text: &str) -> bool {
    pattern
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(text))
}

fn pattern_captures<'a>(pattern: &'a Option<Regex>, text: &'a str) -> Option<Captures<'a>> {
    pattern.as_ref()?.captures(text)
}

fn group(captures: &Captures<'_>, index: usize) -> Option<String> {
    captures
        .get(index)
        .map(|matched| matched.as_str().to_owned())
}

fn has_stray_break(text: &str) -> bool {
    text.contains(['\r', '\u{2028}', '\u{2029}'])
}

struct InlineMatch {
    file_name: String,
    line: u64,
    text: String,
}

fn inline_match(line: &str, searched_file: Option<&str>) -> Option<InlineMatch> {
    if let Some(root) = searched_file
        && let Some(rest) = line
            .strip_prefix(root)
            .and_then(|rest| rest.strip_prefix(':'))
        && let Some((digits, text)) = rest.split_once(':')
        && !digits.is_empty()
        && digits.bytes().all(|byte| byte.is_ascii_digit())
        && let Ok(number) = digits.parse::<u64>()
    {
        return Some(InlineMatch {
            file_name: root.to_owned(),
            line: number,
            text: text.to_owned(),
        });
    }
    if has_stray_break(line) {
        return None;
    }
    let captures = pattern_captures(&PATH_LINE_TEXT, line)?;
    let number = captures.get(2)?.as_str().parse::<u64>().ok()?;
    if number == 0 {
        if let Some(positive) = pattern_captures(&PATH_POSITIVE_LINE_TEXT, line) {
            let positive_number = positive.get(2)?.as_str().parse::<u64>().ok()?;
            return Some(InlineMatch {
                file_name: group(&positive, 1).unwrap_or_default(),
                line: positive_number,
                text: group(&positive, 3).unwrap_or_default(),
            });
        }
    }
    Some(InlineMatch {
        file_name: group(&captures, 1).unwrap_or_default(),
        line: number,
        text: group(&captures, 3).unwrap_or_default(),
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrepOutputResult {
    pub file_name: String,
    pub line: Option<u64>,
    pub preview: Option<String>,
}

impl GrepOutputResult {
    /// `{"fileName", "line"?, "preview"?}` in that key order; absent fields are left out.
    pub fn to_json(&self) -> Value {
        let mut out = Map::new();
        out.insert("fileName".to_owned(), Value::String(self.file_name.clone()));
        if let Some(line) = self.line {
            out.insert("line".to_owned(), Value::from(line));
        }
        if let Some(preview) = &self.preview {
            out.insert("preview".to_owned(), Value::String(preview.clone()));
        }
        Value::Object(out)
    }
}

fn has_line_terminator(text: &str) -> bool {
    text.chars()
        .any(|c| matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}'))
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn is_summary_line(trimmed: &str) -> bool {
    let Some(prefix) = pattern_captures(&SUMMARY_PREFIX, trimmed) else {
        return false;
    };
    let Some(prefix) = prefix.get(0) else {
        return false;
    };
    let rest = &trimmed[prefix.end()..];
    rest.is_empty()
        || rest
            .chars()
            .next()
            .is_some_and(|c| is_js_space(c) || c == ':' || c == '(')
        || (!rest.is_empty() && rest.chars().all(|c| c == '.' || c == '!'))
}

fn is_note_line(trimmed: &str) -> bool {
    trimmed.chars().count() >= 2
        && trimmed.starts_with('(')
        && trimmed.ends_with(')')
        && !has_line_terminator(trimmed)
}

/// `parseGrepOutput(output, root, { searchedFile })`; `None` is TypeScript's `undefined`.
pub fn parse_grep_output(
    output: &str,
    root: &str,
    searched_file: bool,
) -> Option<Vec<GrepOutputResult>> {
    let lines: Vec<&str> = output
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect();
    let mut matches: Vec<(String, u64, String)> = Vec::new();
    let mut notes: Vec<&str> = Vec::new();
    let mut file: Option<String> = None;
    let mut ripgrep_format: Option<&'static str> = None;
    if searched_file {
        let simple = lines.iter().all(|line| {
            let trimmed = js_trim(line);
            trimmed.is_empty()
                || ((pattern_matches(&RIPGREP_NUMBERED_LINE, line)
                    || pattern_matches(&CONTEXT_LINE, line)
                    || *line == "--")
                    && *line != root
                    && !line
                        .strip_prefix(root)
                        .is_some_and(|rest| rest.starts_with(':')))
        });
        if simple {
            file = Some(root.to_owned());
        }
    }

    for (index, raw_line) in lines.iter().enumerate() {
        let line = *raw_line;
        let trimmed = js_trim(line);
        if trimmed.is_empty() {
            if ripgrep_format == Some("heading") {
                file = None;
            }
            continue;
        }
        if trimmed == "--" || trimmed == "---" {
            continue;
        }
        let heading =
            pattern_captures(&FILE_HEADING, trimmed).and_then(|captures| group(&captures, 1));
        let names_searched_file = searched_file
            && (line == root
                || line
                    .strip_prefix(root)
                    .and_then(|rest| rest.strip_prefix(':'))
                    .is_some_and(|rest| pattern_matches(&RIPGREP_NUMBERED_LINE, rest)));
        if let Some(heading) = heading
            && !names_searched_file
        {
            file = Some(heading);
            ripgrep_format = None;
            continue;
        }
        let next_line = lines.get(index + 1).copied().unwrap_or("");
        let inline = inline_match(line, searched_file.then_some(root));
        if is_summary_line(trimmed)
            && (inline.is_none() || pattern_matches(&QUOTED_SUMMARY, trimmed))
        {
            continue;
        }
        if let Some(inline) = &inline {
            let previous = (inline.line > 1 && index > 0).then(|| {
                let marker = format!("{}-{}-", inline.file_name, inline.line - 1);
                lines[index - 1].starts_with(&marker)
            });
            if previous == Some(true)
                || next_line.starts_with(&format!("{}-{}-", inline.file_name, inline.line + 1))
            {
                return None;
            }
        }
        if let Some(current_file) = file.as_deref()
            && let Some(captures) = pattern_captures(&NUMBERED_LINE, line)
        {
            let line_number = captures
                .get(1)
                .or_else(|| captures.get(2))
                .and_then(|digits| digits.as_str().parse::<u64>().ok())?;
            matches.push((
                current_file.to_owned(),
                line_number,
                group(&captures, 3).unwrap_or_default(),
            ));
            continue;
        }
        if file.is_some() && pattern_matches(&CONTEXT_LINE, line) {
            return None;
        }
        let trimmed_end = js_trim_end(line);
        let colon_heading =
            pattern_captures(&COLON_HEADING, trimmed_end).and_then(|captures| group(&captures, 1));
        if ripgrep_format != Some("inline") && pattern_matches(&RIPGREP_NUMBERED_LINE, next_line) {
            if ripgrep_format.is_none()
                && (!searched_file || line != root)
                && pattern_matches(&PATH_LINE_TEXT, next_line)
                && pattern_matches(&PATH_LINE_TEXT, trimmed)
            {
                return None;
            }
            file = Some(line.to_owned());
            ripgrep_format = Some("heading");
            continue;
        }
        if let Some(inline) = inline
            && !(colon_heading.is_some() && pattern_matches(&OPENCODE_NUMBERED_LINE, next_line))
        {
            ripgrep_format = Some("inline");
            matches.push((inline.file_name, inline.line, inline.text));
            continue;
        }
        if let Some(heading) = colon_heading {
            file = Some(heading);
            ripgrep_format = None;
            continue;
        }
        if is_note_line(trimmed) {
            notes.push(trimmed);
            continue;
        }
        if !trimmed_end.chars().any(is_js_space) {
            file = Some(trimmed_end.to_owned());
            ripgrep_format = None;
            continue;
        }
        return None;
    }

    if matches.is_empty()
        || matches
            .iter()
            .any(|(file_name, line, _)| *line < 1 || js_trim(file_name).is_empty())
    {
        return None;
    }

    let joined_notes = notes.join("\n");
    let mut note = String::new();
    let mut note_units = 0usize;
    for character in joined_notes.chars() {
        let width = character.len_utf16();
        if note_units + width > NOTE_MAX_CHARS {
            break;
        }
        note_units += width;
        note.push(character);
    }
    let mut budget = PREVIEW_BUDGET_CHARS - note_units as i64;
    let mut results: Vec<GrepOutputResult> = matches
        .into_iter()
        .map(|(file_name, line, text)| {
            let text_units = utf16_len(&text) as i64;
            let fits = text_units <= budget;
            if fits {
                budget -= text_units;
            }
            GrepOutputResult {
                file_name,
                line: Some(line),
                preview: fits.then_some(text),
            }
        })
        .collect();
    if !note.is_empty() {
        results.push(GrepOutputResult {
            file_name: root.to_owned(),
            line: None,
            preview: Some(note),
        });
    }
    Some(results)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    type ParsedRow = (String, Option<u64>, Option<String>);

    fn parse(output: &str) -> Option<Vec<ParsedRow>> {
        parse_with(output, "/root", false)
    }

    fn parse_with(output: &str, root: &str, searched_file: bool) -> Option<Vec<ParsedRow>> {
        parse_grep_output(output, root, searched_file).map(|results| {
            results
                .into_iter()
                .map(|result| (result.file_name, result.line, result.preview))
                .collect()
        })
    }

    fn row(file: &str, line: u64, preview: &str) -> ParsedRow {
        (file.to_owned(), Some(line), Some(preview.to_owned()))
    }

    #[test]
    fn parses_ripgrep_inline_and_heading_forms() {
        assert_eq!(
            parse("src/a.ts:12:const x = 1;\nsrc/b.ts:3:  return y;"),
            Some(vec![
                row("src/a.ts", 12, "const x = 1;"),
                row("src/b.ts", 3, "  return y;"),
            ])
        );
        assert_eq!(
            parse("src/a.ts\n12:hello\n13:world\n--\nsrc/b.ts\n1:x"),
            Some(vec![
                row("src/a.ts", 12, "hello"),
                row("src/a.ts", 13, "world"),
                row("src/b.ts", 1, "x"),
            ])
        );
        assert_eq!(parse("src/a.ts\n12:hello\n13-context"), None);
    }

    #[test]
    fn parses_opencode_and_gemini_forms() {
        assert_eq!(
            parse(
                "Found 2 matches\nsrc/a.ts:\n  Line 4: foo\n  Line 9: bar baz\n\nsrc/c.ts:\n  Line 1: qux"
            ),
            Some(vec![
                row("src/a.ts", 4, "foo"),
                row("src/a.ts", 9, "bar baz"),
                row("src/c.ts", 1, "qux"),
            ])
        );
        assert_eq!(
            parse(
                "File: lib/x.py\nL10: def f():\nL20:     pass\n---\nFile: lib/y.py\nL3: import os"
            ),
            Some(vec![
                row("lib/x.py", 10, "def f():"),
                row("lib/x.py", 20, "    pass"),
                row("lib/y.py", 3, "import os"),
            ])
        );
    }

    #[test]
    fn rejects_empty_prose_and_zero_line_numbers() {
        assert_eq!(parse("No files found"), None);
        assert_eq!(parse(""), None);
        assert_eq!(parse("some prose here\nsrc/a.ts:1:x"), None);
        assert_eq!(parse("src/a.ts:0:x"), None);
    }

    #[test]
    fn keeps_truncation_notes_on_the_root() {
        assert_eq!(
            parse(
                "src/a.ts:1:x\n(Results are truncated. Consider using a more specific path or pattern.)"
            ),
            Some(vec![
                row("src/a.ts", 1, "x"),
                (
                    "/root".to_owned(),
                    None,
                    Some(
                        "(Results are truncated. Consider using a more specific path or pattern.)"
                            .to_owned()
                    ),
                ),
            ])
        );
        let results =
            parse_grep_output("src/a.ts:1:x\n(Results are truncated. Consider using a more specific path or pattern.)", "/root", false)
                .unwrap();
        assert_eq!(
            serde_json::to_string(
                &results
                    .iter()
                    .map(GrepOutputResult::to_json)
                    .collect::<Vec<_>>()
            )
            .unwrap(),
            r#"[{"fileName":"src/a.ts","line":1,"preview":"x"},{"fileName":"/root","preview":"(Results are truncated. Consider using a more specific path or pattern.)"}]"#
        );
    }

    #[test]
    fn handles_windows_paths_colons_and_crlf() {
        assert_eq!(
            parse(r"C:\repo\a.ts:5:text"),
            Some(vec![row(r"C:\repo\a.ts", 5, "text")])
        );
        let many_y = "y".repeat(7990);
        let many_z = "z".repeat(20);
        assert_eq!(
            parse(&format!(
                "src/a.ts:1:{many_y}\nsrc/b.ts:2:{many_z}\nsrc/c.ts:3:ok"
            )),
            Some(vec![
                row("src/a.ts", 1, &many_y),
                ("src/b.ts".to_owned(), Some(2), None),
                row("src/c.ts", 3, "ok"),
            ])
        );
        assert_eq!(
            parse("src/a.ts:12:a:b:c\r\nsrc/b.ts:4:"),
            Some(vec![row("src/a.ts", 12, "a:b:c"), row("src/b.ts", 4, ""),])
        );
    }

    #[test]
    fn parses_single_file_output_and_timestamped_lines() {
        let log = "build-2026-12-13T10:30:00.log";
        assert_eq!(
            parse_with("3:2027-01-01 12:34:56 ok\n", log, true),
            Some(vec![row(log, 3, "2027-01-01 12:34:56 ok")])
        );
        assert_eq!(
            parse_with(
                &format!("{log}\n2:12:34:56 failed\n3:12:35:00 failed again\n"),
                log,
                true
            ),
            Some(vec![
                row(log, 2, "12:34:56 failed"),
                row(log, 3, "12:35:00 failed again"),
            ])
        );
        assert_eq!(
            parse_with(&format!("{log}:7:failed\n"), log, true),
            Some(vec![row(log, 7, "failed")])
        );
        assert_eq!(
            parse(&format!(
                "{log}\n2:12:34:56 failed\n3:12:35:00 failed again\n"
            )),
            None
        );
        assert_eq!(parse_with("1-before\n2:needle", "src/a.ts", true), None);
    }

    #[test]
    fn parses_headings_with_spaces_and_context_ambiguities() {
        assert_eq!(
            parse("my notes.txt\n4:hello"),
            Some(vec![row("my notes.txt", 4, "hello")])
        );
        assert_eq!(
            parse("docs/Release notes.md \n2:match\n\ndocs/Release notes.md\n6:another"),
            Some(vec![
                row("docs/Release notes.md ", 2, "match"),
                row("docs/Release notes.md", 6, "another"),
            ])
        );
        assert_eq!(parse("app.log-1-12:34:56 start\napp.log:2:needle"), None);
        assert_eq!(parse("app.log:2:needle\napp.log-3-done"), None);
        assert_eq!(
            parse("README.md\n1:needle first\n\ndocs/Release notes:12:draft.md\n2:needle second\n"),
            Some(vec![
                row("README.md", 1, "needle first"),
                row("docs/Release notes:12:draft.md", 2, "needle second"),
            ])
        );
    }

    #[test]
    fn serializes_results_with_optional_fields_left_out() {
        let result = GrepOutputResult {
            file_name: "/root".to_owned(),
            line: None,
            preview: None,
        };
        assert_eq!(result.to_json(), json!({"fileName": "/root"}));
    }
}

use serde_json::{Map, Value};

use crate::js_text::{is_js_space, js_trim, js_trim_end};

const PREVIEW_BUDGET_CHARS: i64 = 8_000;
const NOTE_MAX_CHARS: usize = 500;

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

fn starts_with_ascii_ci(text: &str, prefix: &str) -> bool {
    text.as_bytes()
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
}

fn strip_ascii_ci_prefix<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    starts_with_ascii_ci(text, prefix).then(|| &text[prefix.len()..])
}

fn is_summary_line(trimmed: &str) -> bool {
    if starts_with_ascii_ci(trimmed, "no files found")
        || starts_with_ascii_ci(trimmed, "no matches found")
    {
        return true;
    }
    let Some(after_found) = strip_ascii_ci_prefix(trimmed, "found ") else {
        return false;
    };
    let digit_count = after_found.bytes().take_while(u8::is_ascii_digit).count();
    if digit_count == 0 {
        return false;
    }
    let after_digits = &after_found[digit_count..];
    starts_with_ascii_ci(after_digits, " match") || starts_with_ascii_ci(after_digits, " file")
}

fn parse_file_heading(trimmed: &str) -> Option<String> {
    let rest = trimmed.strip_prefix("File: ")?;
    if rest.is_empty() || has_line_terminator(rest) {
        return None;
    }
    Some(rest.to_owned())
}

fn parse_numbered_line(line: &str) -> Option<(u64, String)> {
    let rest = line.trim_start_matches(is_js_space);
    let after_prefix = if let Some(after) = rest.strip_prefix("Line ") {
        after
    } else if let Some(after) = rest.strip_prefix('L') {
        after
    } else {
        rest
    };
    let digit_count = after_prefix.bytes().take_while(u8::is_ascii_digit).count();
    if digit_count == 0 {
        return None;
    }
    let digits = &after_prefix[..digit_count];
    let after_digits = &after_prefix[digit_count..];
    let after_colon = after_digits.strip_prefix(':')?;
    let text = after_colon.strip_prefix(' ').unwrap_or(after_colon);
    if has_line_terminator(text) {
        return None;
    }
    let line_number = digits.parse::<u64>().ok()?;
    Some((line_number, text.to_owned()))
}

fn is_context_line(line: &str) -> bool {
    let rest = line.trim_start_matches(is_js_space);
    let digit_count = rest.bytes().take_while(u8::is_ascii_digit).count();
    digit_count > 0 && rest.as_bytes().get(digit_count) == Some(&b'-')
}

fn parse_path_line_text(line: &str) -> Option<(String, u64, String)> {
    let first = line.chars().next()?;
    if is_js_space(first) || has_line_terminator(line) {
        return None;
    }
    for (char_index, (byte_index, character)) in line.char_indices().enumerate() {
        if char_index == 0 || character != ':' {
            continue;
        }
        let after = &line[byte_index + 1..];
        let digit_count = after.bytes().take_while(u8::is_ascii_digit).count();
        if digit_count == 0 || after.as_bytes().get(digit_count) != Some(&b':') {
            continue;
        }
        let line_number = after[..digit_count].parse::<u64>().ok()?;
        return Some((
            line[..byte_index].to_owned(),
            line_number,
            after[digit_count + 1..].to_owned(),
        ));
    }
    None
}

fn parse_colon_heading(line: &str) -> Option<String> {
    let trimmed_end = js_trim_end(line);
    let first = trimmed_end.chars().next()?;
    if is_js_space(first) || has_line_terminator(trimmed_end) {
        return None;
    }
    if !trimmed_end.ends_with(':') || trimmed_end.chars().count() < 2 {
        return None;
    }
    Some(trimmed_end[..trimmed_end.len() - 1].to_owned())
}

fn is_note_line(trimmed: &str) -> bool {
    trimmed.chars().count() >= 2
        && trimmed.starts_with('(')
        && trimmed.ends_with(')')
        && !has_line_terminator(trimmed)
}

/// `parseGrepOutput(output, root)`; `None` is TypeScript's `undefined`.
pub fn parse_grep_output(output: &str, root: &str) -> Option<Vec<GrepOutputResult>> {
    let mut matches: Vec<(String, u64, String)> = Vec::new();
    let mut notes: Vec<&str> = Vec::new();
    let mut file: Option<String> = None;

    for raw_line in output.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let trimmed = js_trim(line);
        if trimmed.is_empty() || trimmed == "--" || trimmed == "---" || is_summary_line(trimmed) {
            continue;
        }
        if let Some(heading) = parse_file_heading(trimmed) {
            file = Some(heading);
            continue;
        }
        if let Some(current_file) = file.as_deref()
            && let Some((line_number, text)) = parse_numbered_line(line)
        {
            matches.push((current_file.to_owned(), line_number, text));
            continue;
        }
        if file.is_some() && is_context_line(line) {
            return None;
        }
        if let Some((file_name, line_number, text)) = parse_path_line_text(line) {
            matches.push((file_name, line_number, text));
            continue;
        }
        if let Some(heading) = parse_colon_heading(line) {
            file = Some(heading);
            continue;
        }
        if is_note_line(trimmed) {
            notes.push(trimmed);
            continue;
        }
        let trimmed_end = js_trim_end(line);
        if !trimmed_end.chars().any(is_js_space) {
            file = Some(trimmed_end.to_owned());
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
        parse_grep_output(output, "/root").map(|results| {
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
            parse_grep_output("src/a.ts:1:x\n(Results are truncated. Consider using a more specific path or pattern.)", "/root")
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
    fn serializes_results_with_optional_fields_left_out() {
        let result = GrepOutputResult {
            file_name: "/root".to_owned(),
            line: None,
            preview: None,
        };
        assert_eq!(result.to_json(), json!({"fileName": "/root"}));
    }
}

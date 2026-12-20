#![allow(dead_code)]

//! Port of `apps/server/src/pullRequest/pullRequestReviewGuideNormalize.ts`: parse a review
//! guide's changed hunks and normalize the guide's excerpts, files, notes and questions.

use serde_json::{Map, Value};

pub const MAX_EXCERPT_LINES: i64 = 25;
pub const HUNK_HEADER: &str = r"^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineRange {
    pub start: i64,
    pub end: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileHunks {
    pub new: Vec<LineRange>,
    pub old: Vec<LineRange>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewGuideChange {
    pub files: Vec<String>,
    pub hunks: Vec<(String, FileHunks)>,
}

fn is_js_whitespace(character: char) -> bool {
    matches!(
        character,
        '\u{0009}'..='\u{000D}'
            | ' '
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
            | '\u{FEFF}'
    )
}

fn js_trim(value: &str) -> &str {
    value.trim_matches(is_js_whitespace)
}

pub fn non_empty(value: &str) -> bool {
    !js_trim(value).is_empty()
}

fn named_escape(byte: u8) -> Option<u8> {
    match byte {
        b'"' => Some(0x22),
        b'\\' => Some(0x5c),
        b'a' => Some(0x07),
        b'b' => Some(0x08),
        b'f' => Some(0x0c),
        b'n' => Some(0x0a),
        b'r' => Some(0x0d),
        b't' => Some(0x09),
        b'v' => Some(0x0b),
        _ => None,
    }
}

// Mirrors `@ortres/shared/gitPatchPath` (covered by #1296); ortresd has no ortres-shared dep.
fn unescape_body(body: &str) -> String {
    if !body.contains('\\') {
        return body.to_string();
    }
    let input = body.as_bytes();
    let mut bytes: Vec<u8> = Vec::new();
    let mut at = 0_usize;
    while at < input.len() {
        let Some(&byte) = input.get(at) else {
            break;
        };
        if byte != b'\\' {
            let Some(character) = body.get(at..).and_then(|rest| rest.chars().next()) else {
                break;
            };
            let end = at + character.len_utf8();
            if let Some(slice) = input.get(at..end) {
                bytes.extend_from_slice(slice);
            }
            at = end;
            continue;
        }
        let next_at = at + 1;
        let Some(&escaped) = input.get(next_at) else {
            bytes.push(0x5c);
            break;
        };
        if let Some(named) = named_escape(escaped) {
            bytes.push(named);
            at += 2;
            continue;
        }
        let digits = input.get(next_at..next_at.saturating_add(3));
        if let Some(digits) = digits
            && digits.iter().all(|digit| (b'0'..=b'7').contains(digit))
            && let (Some(first), Some(second), Some(third)) =
                (digits.first(), digits.get(1), digits.get(2))
        {
            let value = u16::from(first - b'0') * 64
                + u16::from(second - b'0') * 8
                + u16::from(third - b'0');
            bytes.push(value as u8);
            at += 4;
            continue;
        }
        let Some(character) = body.get(next_at..).and_then(|rest| rest.chars().next()) else {
            break;
        };
        let mut buffer = [0_u8; 4];
        bytes.extend_from_slice(character.encode_utf8(&mut buffer).as_bytes());
        at = next_at + character.len_utf8();
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn unquote_git_patch_path(token: &str) -> String {
    let bytes = token.as_bytes();
    if token.len() >= 2
        && bytes.first() == Some(&b'"')
        && bytes.last() == Some(&b'"')
        && let Some(body) = token.get(1..token.len() - 1)
    {
        return unescape_body(body);
    }
    unescape_body(token)
}

pub fn hunk_range(start: &str, count: Option<&str>) -> Option<LineRange> {
    let lines = match count {
        None => 1_i64,
        Some(count) => count.parse::<i64>().ok()?,
    };
    if lines == 0 {
        return None;
    }
    let start = start.parse::<i64>().ok()?;
    Some(LineRange {
        start,
        end: start + lines - 1,
    })
}

pub(crate) struct ParsedHunkHeader<'a> {
    pub(crate) old_start: &'a str,
    pub(crate) old_count: Option<&'a str>,
    pub(crate) new_start: &'a str,
    pub(crate) new_count: Option<&'a str>,
}

fn consume_digits(value: &str, start: usize) -> usize {
    let bytes = value.as_bytes();
    let mut index = start;
    while bytes.get(index).is_some_and(|byte| byte.is_ascii_digit()) {
        index += 1;
    }
    index
}

pub(crate) fn parse_hunk_header(line: &str) -> Option<ParsedHunkHeader<'_>> {
    let rest = line.strip_prefix("@@ -")?;
    let old_end = consume_digits(rest, 0);
    if old_end == 0 {
        return None;
    }
    let old_start = rest.get(..old_end)?;
    let mut cursor = old_end;
    let mut old_count = None;
    if rest.as_bytes().get(cursor) == Some(&b',') {
        let count_start = cursor + 1;
        let count_end = consume_digits(rest, count_start);
        if count_end == count_start {
            return None;
        }
        old_count = rest.get(count_start..count_end);
        cursor = count_end;
    }
    if !rest.get(cursor..)?.starts_with(" +") {
        return None;
    }
    cursor += 2;
    let new_start_end = consume_digits(rest, cursor);
    if new_start_end == cursor {
        return None;
    }
    let new_start = rest.get(cursor..new_start_end)?;
    cursor = new_start_end;
    let mut new_count = None;
    if rest.as_bytes().get(cursor) == Some(&b',') {
        let count_start = cursor + 1;
        let count_end = consume_digits(rest, count_start);
        if count_end == count_start {
            return None;
        }
        new_count = rest.get(count_start..count_end);
        cursor = count_end;
    }
    if !rest.get(cursor..)?.starts_with(" @@") {
        return None;
    }
    Some(ParsedHunkHeader {
        old_start,
        old_count,
        new_start,
        new_count,
    })
}

/// Git quotes a name holding a tab, quote or backslash, and ends an unquoted name holding a
/// space with a tab; the first literal tab is never part of the file name.
pub fn header_path(line: &str, prefix: &str) -> Option<String> {
    let rest = line.get(4..).unwrap_or("");
    let token = match rest.find('\t') {
        Some(tab) => rest.get(..tab).unwrap_or(""),
        None => rest,
    };
    let path = if token.starts_with('"') {
        unquote_git_patch_path(token)
    } else {
        token.to_string()
    };
    path.starts_with(prefix)
        .then(|| path.get(prefix.len()..).unwrap_or("").to_string())
}

pub fn parse_review_guide_change(name_only: &str, patch: &str) -> ReviewGuideChange {
    let mut hunks: Vec<(String, FileHunks)> = Vec::new();
    let mut old_path: Option<String> = None;
    let mut current: Option<usize> = None;
    let mut in_hunks = false;
    for line in patch.split('\n') {
        if line.starts_with("diff --git ") {
            old_path = None;
            current = None;
            in_hunks = false;
        } else if !in_hunks && line.starts_with("--- ") {
            old_path = header_path(line, "a/");
        } else if !in_hunks && line.starts_with("+++ ") {
            let path = match header_path(line, "b/") {
                Some(path) => Some(path),
                None => old_path.clone(),
            };
            let Some(path) = path else {
                continue;
            };
            let index = match hunks.iter().position(|(candidate, _)| candidate == &path) {
                Some(index) => index,
                None => {
                    hunks.push((
                        path,
                        FileHunks {
                            new: Vec::new(),
                            old: Vec::new(),
                        },
                    ));
                    hunks.len() - 1
                }
            };
            current = Some(index);
        } else if let Some(index) = current {
            let Some(header) = parse_hunk_header(line) else {
                continue;
            };
            in_hunks = true;
            let removed = hunk_range(header.old_start, header.old_count);
            let added = hunk_range(header.new_start, header.new_count);
            if let Some((_, file)) = hunks.get_mut(index) {
                if let Some(removed) = removed {
                    file.old.push(removed);
                }
                if let Some(added) = added {
                    file.new.push(added);
                }
            }
        }
    }
    ReviewGuideChange {
        files: name_only
            .split('\0')
            .filter(|path| !path.is_empty())
            .map(str::to_string)
            .collect(),
        hunks,
    }
}

fn string_field(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn number_field(value: &Value, key: &str) -> i64 {
    value.get(key).and_then(Value::as_i64).unwrap_or(0)
}

fn array_field(value: &Value, key: &str) -> Vec<Value> {
    match value.get(key) {
        Some(Value::Array(items)) => items.clone(),
        _ => Vec::new(),
    }
}

fn with_overrides(base: &Value, overrides: &[(&str, Value)]) -> Value {
    let mut map = match base {
        Value::Object(map) => map.clone(),
        _ => Map::new(),
    };
    for (key, value) in overrides {
        map.insert((*key).to_string(), value.clone());
    }
    Value::Object(map)
}

pub fn clamp_excerpt(excerpt: &Value, change: &ReviewGuideChange) -> Option<Value> {
    let original_start = number_field(excerpt, "start");
    let original_end = number_field(excerpt, "end");
    let start = original_start.min(original_end);
    let end = original_start.max(original_end);
    let path = string_field(excerpt, "path");
    let side = string_field(excerpt, "side");
    let (_, file_hunks) = change
        .hunks
        .iter()
        .find(|(candidate, _)| candidate == &path)?;
    let hunks: &[LineRange] = match side.as_str() {
        "new" => &file_hunks.new,
        "old" => &file_hunks.old,
        _ => &[],
    };
    let overlapping: Vec<&LineRange> = hunks
        .iter()
        .filter(|hunk| hunk.start <= end && start <= hunk.end)
        .collect();
    let first = overlapping.first()?;
    let last = overlapping.last()?;
    Some(with_overrides(
        excerpt,
        &[
            ("start", Value::Number(start.max(first.start).into())),
            ("end", Value::Number(end.min(last.end).into())),
        ],
    ))
}

pub fn merge_excerpts(excerpts: &[Value]) -> Vec<Value> {
    let mut merged: Vec<Value> = Vec::new();
    for excerpt in excerpts {
        let path = string_field(excerpt, "path");
        let side = string_field(excerpt, "side");
        let excerpt_start = number_field(excerpt, "start");
        let excerpt_end = number_field(excerpt, "end");
        let touches = |other: &Value| -> bool {
            string_field(other, "path") == path
                && string_field(other, "side") == side
                && number_field(other, "start") <= excerpt_end + 1
                && excerpt_start <= number_field(other, "end") + 1
        };
        let group: Vec<usize> = merged
            .iter()
            .enumerate()
            .filter(|(_, other)| touches(other))
            .map(|(index, _)| index)
            .collect();
        let Some(&first_index) = group.first() else {
            merged.push(excerpt.clone());
            continue;
        };
        let mut combined_start = excerpt_start;
        let mut combined_end = excerpt_end;
        for &index in &group {
            if let Some(other) = merged.get(index) {
                combined_start = combined_start.min(number_field(other, "start"));
                combined_end = combined_end.max(number_field(other, "end"));
            }
        }
        let group_caption = group.iter().find_map(|&index| {
            let caption = merged.get(index)?.get("caption")?.as_str()?;
            if caption.is_empty() {
                None
            } else {
                Some(caption.to_string())
            }
        });
        let excerpt_caption = excerpt.get("caption").cloned().unwrap_or(Value::Null);
        let combined = with_overrides(
            merged.get(first_index).unwrap_or(&Value::Null),
            &[
                ("start", Value::Number(combined_start.into())),
                ("end", Value::Number(combined_end.into())),
                (
                    "caption",
                    group_caption.map(Value::String).unwrap_or(excerpt_caption),
                ),
            ],
        );
        let mut next: Vec<Value> = Vec::new();
        for (index, other) in merged.iter().enumerate() {
            if index == first_index {
                next.push(combined.clone());
            } else if !touches(other) {
                next.push(other.clone());
            }
        }
        merged = next;
    }
    merged
        .into_iter()
        .map(|mut excerpt| {
            let start = number_field(&excerpt, "start");
            let capped = number_field(&excerpt, "end").min(start + MAX_EXCERPT_LINES - 1);
            if let Some(map) = excerpt.as_object_mut() {
                map.insert("end".to_string(), Value::Number(capped.into()));
            }
            excerpt
        })
        .collect()
}

pub fn normalize_review_guide(guide: &Value, change: &ReviewGuideChange) -> Value {
    let changed: Vec<&str> = change.files.iter().map(String::as_str).collect();
    let in_change = |path: &str| changed.contains(&path);
    let mut shaped: Vec<Value> = Vec::new();
    for stop in array_field(guide, "stops") {
        if !stop
            .get("title")
            .and_then(Value::as_str)
            .is_some_and(non_empty)
        {
            continue;
        }
        let mut candidates: Vec<Value> = Vec::new();
        for excerpt in array_field(&stop, "excerpts") {
            let path = string_field(&excerpt, "path");
            if in_change(&path)
                && let Some(clamped) = clamp_excerpt(&excerpt, change)
            {
                candidates.push(clamped);
            }
        }
        let excerpts = merge_excerpts(&candidates);
        let attention = match stop.get("attention") {
            Some(Value::Object(attention))
                if attention
                    .get("note")
                    .and_then(Value::as_str)
                    .is_some_and(non_empty) =>
            {
                Value::Object(attention.clone())
            }
            _ => Value::Null,
        };
        let mut files: Vec<Value> = Vec::new();
        for file in array_field(&stop, "files") {
            let path = string_field(&file, "path");
            if !in_change(&path) {
                continue;
            }
            let mut shaped_file = Map::new();
            shaped_file.insert(
                "path".to_string(),
                file.get("path").cloned().unwrap_or(Value::Null),
            );
            if let Some(Value::String(note)) = file.get("note")
                && non_empty(note)
            {
                shaped_file.insert("note".to_string(), Value::String(note.clone()));
            }
            files.push(Value::Object(shaped_file));
        }
        let mut notes: Vec<Value> = Vec::new();
        for note in array_field(&stop, "notes") {
            if !note
                .get("title")
                .and_then(Value::as_str)
                .is_some_and(non_empty)
            {
                continue;
            }
            let note_path = string_field(&note, "path");
            let note_line = number_field(&note, "line");
            let inside = excerpts.iter().any(|excerpt| {
                string_field(excerpt, "path") == note_path
                    && number_field(excerpt, "start") <= note_line
                    && note_line <= number_field(excerpt, "end")
            });
            if inside {
                notes.push(note);
            }
        }
        let questions: Vec<Value> = array_field(&stop, "questions")
            .into_iter()
            .filter(|question| question.as_str().is_some_and(non_empty))
            .collect();
        shaped.push(with_overrides(
            &stop,
            &[
                ("attention", attention),
                ("excerpts", Value::Array(excerpts)),
                ("files", Value::Array(files)),
                ("notes", Value::Array(notes)),
                ("questions", Value::Array(questions)),
            ],
        ));
    }

    let mut placed: Vec<String> = Vec::new();
    for stop in &shaped {
        for excerpt in array_field(stop, "excerpts") {
            let path = string_field(&excerpt, "path");
            if !path.is_empty() && !placed.contains(&path) {
                placed.push(path);
            }
        }
    }
    let mut stops: Vec<Value> = Vec::new();
    for stop in shaped {
        let kept: Vec<Value> = array_field(&stop, "files")
            .into_iter()
            .filter(|file| !placed.contains(&string_field(file, "path")))
            .collect();
        for file in &kept {
            let path = string_field(file, "path");
            if !path.is_empty() && !placed.contains(&path) {
                placed.push(path);
            }
        }
        stops.push(with_overrides(&stop, &[("files", Value::Array(kept))]));
    }
    let unplaced: Vec<String> = change
        .files
        .iter()
        .filter(|path| !placed.contains(path))
        .cloned()
        .collect();
    if !unplaced.is_empty() {
        let mut other = Map::new();
        other.insert(
            "title".to_string(),
            Value::String("Other files".to_string()),
        );
        other.insert(
            "summary".to_string(),
            Value::String("Changed files the tour does not otherwise cover.".to_string()),
        );
        other.insert("attention".to_string(), Value::Null);
        other.insert("excerpts".to_string(), Value::Array(Vec::new()));
        other.insert(
            "files".to_string(),
            Value::Array(
                unplaced
                    .into_iter()
                    .map(|path| {
                        let mut file = Map::new();
                        file.insert("path".to_string(), Value::String(path));
                        Value::Object(file)
                    })
                    .collect(),
            ),
        );
        other.insert("notes".to_string(), Value::Array(Vec::new()));
        other.insert("questions".to_string(), Value::Array(Vec::new()));
        stops.push(Value::Object(other));
    }
    let mut result = match guide {
        Value::Object(map) => map.clone(),
        _ => Map::new(),
    };
    result.insert("stops".to_string(), Value::Array(stops));
    Value::Object(result)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    fn patch() -> String {
        [
            "diff --git a/src/a.ts b/src/a.ts",
            "index 1111111..2222222 100644",
            "--- a/src/a.ts",
            "+++ b/src/a.ts",
            "@@ -9,0 +10,5 @@ export const x = 1;",
            "+added",
            "@@ -30 +34,0 @@ function y() {",
            "-removed",
            "@@ -35,0 +40,20 @@",
            "+added",
            "diff --git a/src/gone.ts b/src/gone.ts",
            "deleted file mode 100644",
            "--- a/src/gone.ts",
            "+++ /dev/null",
            "@@ -1,20 +0,0 @@",
            "-removed",
            "diff --git a/docs/readme.md b/docs/readme.md",
            "--- a/docs/readme.md",
            "+++ b/docs/readme.md",
            "@@ -2,0 +3 @@",
            "+added",
            "",
        ]
        .join("\n")
    }

    fn change() -> ReviewGuideChange {
        parse_review_guide_change("src/a.ts\0src/gone.ts\0docs/readme.md\0", &patch())
    }

    fn hunks_for<'a>(change: &'a ReviewGuideChange, path: &str) -> Option<&'a FileHunks> {
        change
            .hunks
            .iter()
            .find(|(candidate, _)| candidate == path)
            .map(|(_, hunks)| hunks)
    }

    fn range(start: i64, end: i64) -> LineRange {
        LineRange { start, end }
    }

    fn stop(overrides: Value) -> Value {
        let mut base = json!({
            "title": "Stop",
            "summary": "",
            "attention": null,
            "excerpts": [],
            "files": [],
            "notes": [],
            "questions": []
        });
        if let (Some(base_map), Value::Object(extra)) = (base.as_object_mut(), overrides) {
            for (key, value) in extra {
                base_map.insert(key, value);
            }
        }
        base
    }

    fn guide(stops: Vec<Value>) -> Value {
        let mut map = Map::new();
        map.insert("stops".to_string(), Value::Array(stops));
        Value::Object(map)
    }

    fn excerpt(path: &str, start: i64, end: i64, side: &str) -> Value {
        json!({
            "path": path,
            "side": side,
            "start": start,
            "end": end,
            "caption": ""
        })
    }

    #[test]
    fn reads_a_removed_or_added_line_that_looks_like_a_file_header_as_a_source_line() {
        let tricky = [
            "diff --git a/notes.md b/notes.md",
            "--- a/notes.md",
            "+++ b/notes.md",
            "@@ -3,1 +3,2 @@",
            "--- a/old-heading",
            "+++ b/other.ts",
            "+tail",
            "@@ -9,0 +10,1 @@",
            "+later",
            "",
        ]
        .join("\n");
        let parsed = parse_review_guide_change("notes.md\0", &tricky);
        assert_eq!(
            parsed
                .hunks
                .iter()
                .map(|(path, _)| path.as_str())
                .collect::<Vec<_>>(),
            vec!["notes.md"]
        );
        assert_eq!(
            hunks_for(&parsed, "notes.md"),
            Some(&FileHunks {
                new: vec![range(3, 4), range(10, 10)],
                old: vec![range(3, 3)],
            })
        );
    }

    #[test]
    fn reads_each_sides_hunks_keying_a_deleted_file_by_its_old_path() {
        let change = change();
        assert_eq!(
            change.files,
            vec![
                "src/a.ts".to_string(),
                "src/gone.ts".to_string(),
                "docs/readme.md".to_string()
            ]
        );
        assert_eq!(
            hunks_for(&change, "src/a.ts"),
            Some(&FileHunks {
                new: vec![range(10, 14), range(40, 59)],
                old: vec![range(30, 30)],
            })
        );
        assert_eq!(
            hunks_for(&change, "src/gone.ts"),
            Some(&FileHunks {
                new: Vec::new(),
                old: vec![range(1, 20)],
            })
        );
        assert_eq!(
            hunks_for(&change, "docs/readme.md"),
            Some(&FileHunks {
                new: vec![range(3, 3)],
                old: Vec::new(),
            })
        );
    }

    #[test]
    fn reads_file_names_git_quotes_or_ends_with_a_tab() {
        let unusual = [
            "diff --git a/with space.txt b/with space.txt",
            "--- a/with space.txt\t",
            "+++ b/with space.txt\t",
            "@@ -1,0 +2 @@",
            r#"diff --git "a/tab\tname.txt" "b/tab\tname.txt""#,
            r#"--- "a/tab\tname.txt""#,
            r#"+++ "b/tab\tname.txt""#,
            "@@ -1,0 +2 @@",
            r#"diff --git "a/back\\slash.txt" "b/back\\slash.txt""#,
            r#"--- "a/back\\slash.txt""#,
            r#"+++ "b/back\\slash.txt""#,
            "@@ -1,0 +2 @@",
            r#"diff --git "a/gone\tfile.txt" "b/gone\tfile.txt""#,
            r#"--- "a/gone\tfile.txt""#,
            "+++ /dev/null",
            "@@ -1 +0,0 @@",
            "",
        ]
        .join("\n");
        let names = [
            "with space.txt",
            "tab\tname.txt",
            r"back\slash.txt",
            "gone\tfile.txt",
        ];
        let parsed = parse_review_guide_change(&names.join("\0"), &unusual);
        assert_eq!(
            parsed
                .hunks
                .iter()
                .map(|(path, _)| path.as_str())
                .collect::<Vec<_>>(),
            names.to_vec()
        );
        assert_eq!(
            hunks_for(&parsed, "gone\tfile.txt"),
            Some(&FileHunks {
                new: Vec::new(),
                old: vec![range(1, 1)],
            })
        );
        let excerpts: Vec<Value> = names[..3]
            .iter()
            .map(|path| excerpt(path, 1, 5, "new"))
            .collect();
        let result =
            normalize_review_guide(&guide(vec![stop(json!({ "excerpts": excerpts }))]), &parsed);
        let expected: Vec<Value> = names[..3]
            .iter()
            .map(|path| excerpt(path, 2, 2, "new"))
            .collect();
        assert_eq!(result["stops"][0]["excerpts"], Value::Array(expected));
    }

    #[test]
    fn clamps_excerpts_to_changed_lines_merges_touching_ones_and_caps_their_length() {
        let result = normalize_review_guide(
            &guide(vec![stop(json!({
                "excerpts": [
                    excerpt("src/a.ts", 5, 12, "new"),
                    excerpt("src/a.ts", 13, 14, "new"),
                    excerpt("src/a.ts", 38, 80, "new"),
                    excerpt("src/a.ts", 20, 25, "new"),
                    excerpt("src/gone.ts", 2, 8, "old")
                ],
                "files": [{"path": "docs/readme.md", "note": ""}]
            }))]),
            &change(),
        );
        assert_eq!(
            result["stops"][0]["excerpts"],
            json!([
                excerpt("src/a.ts", 10, 14, "new"),
                excerpt("src/a.ts", 40, 59, "new"),
                excerpt("src/gone.ts", 2, 8, "old")
            ])
        );
        assert_eq!(
            result["stops"][0]["files"],
            json!([{"path": "docs/readme.md"}])
        );
        assert_eq!(result["stops"].as_array().map(Vec::len), Some(1));
    }

    #[test]
    fn merges_excerpts_that_a_later_excerpt_bridges_into_one() {
        let result = normalize_review_guide(
            &guide(vec![stop(json!({
                "excerpts": [
                    excerpt("src/a.ts", 40, 41, "new"),
                    with_overrides(&excerpt("src/a.ts", 50, 51, "new"), &[("caption", json!("Second"))]),
                    excerpt("src/a.ts", 41, 50, "new")
                ]
            }))]),
            &change(),
        );
        assert_eq!(
            result["stops"][0]["excerpts"],
            json!([with_overrides(
                &excerpt("src/a.ts", 40, 51, "new"),
                &[("caption", json!("Second"))]
            )])
        );

        let tail_note =
            json!({"path": "src/a.ts", "line": 40, "title": "Tail", "body": "Keep this note."});
        let wide = normalize_review_guide(
            &guide(vec![stop(json!({
                "excerpts": [
                    excerpt("src/a.ts", 1, 25, "new"),
                    with_overrides(&excerpt("src/a.ts", 30, 45, "new"), &[("caption", json!("Second"))]),
                    excerpt("src/a.ts", 24, 32, "new")
                ],
                "notes": [tail_note]
            }))]),
            &parse_review_guide_change(
                "src/a.ts\0",
                "diff --git a/src/a.ts b/src/a.ts\n--- a/src/a.ts\n+++ b/src/a.ts\n@@ -0,0 +1,60 @@\n+added",
            ),
        );
        assert_eq!(
            wide["stops"][0]["excerpts"],
            json!([with_overrides(
                &excerpt("src/a.ts", 1, 25, "new"),
                &[("caption", json!("Second"))]
            )])
        );
        assert_eq!(wide["stops"][0]["notes"], json!([]));
    }

    #[test]
    fn drops_notes_outside_the_stops_remaining_excerpts() {
        let result = normalize_review_guide(
            &guide(vec![stop(json!({
                "excerpts": [excerpt("src/a.ts", 5, 12, "new")],
                "notes": [
                    {"path": "src/a.ts", "line": 11, "title": "Inside", "body": ""},
                    {"path": "src/a.ts", "line": 6, "title": "Clamped away", "body": ""},
                    {"path": "src/other.ts", "line": 11, "title": "Other file", "body": ""}
                ]
            }))]),
            &change(),
        );
        let titles: Vec<&str> = result["stops"][0]["notes"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|note| note["title"].as_str())
            .collect();
        assert_eq!(titles, vec!["Inside"]);
    }

    #[test]
    fn drops_excerpts_and_files_outside_the_change() {
        let result = normalize_review_guide(
            &guide(vec![stop(json!({
                "excerpts": [excerpt("src/unchanged.ts", 1, 5, "new")],
                "files": [{"path": "src/a.ts", "note": "edited"}, {"path": "src/unchanged.ts"}]
            }))]),
            &change(),
        );
        assert_eq!(result["stops"][0]["excerpts"], json!([]));
        assert_eq!(
            result["stops"][0]["files"],
            json!([{"path": "src/a.ts", "note": "edited"}])
        );
    }

    #[test]
    fn puts_changed_files_the_tour_left_out_into_a_closing_stop() {
        let result = normalize_review_guide(
            &guide(vec![stop(json!({
                "excerpts": [excerpt("src/a.ts", 10, 12, "new")]
            }))]),
            &change(),
        );
        let last = result["stops"].as_array().unwrap().last().unwrap();
        assert_eq!(last["title"], json!("Other files"));
        assert_eq!(
            last["files"],
            json!([{"path": "src/gone.ts"}, {"path": "docs/readme.md"}])
        );
    }

    #[test]
    fn lets_stops_show_different_parts_of_one_file_and_lists_an_unshown_file_once() {
        let result = normalize_review_guide(
            &guide(vec![
                stop(json!({
                    "title": "Shape",
                    "excerpts": [excerpt("src/a.ts", 10, 14, "new")],
                    "files": [{"path": "docs/readme.md"}]
                })),
                stop(json!({
                    "title": "Implementation",
                    "excerpts": [excerpt("src/a.ts", 40, 50, "new")],
                    "files": [
                        {"path": "src/a.ts"},
                        {"path": "docs/readme.md"},
                        {"path": "src/gone.ts"}
                    ]
                })),
            ]),
            &change(),
        );
        let summary: Vec<(String, Vec<i64>, Value)> = result["stops"]
            .as_array()
            .unwrap()
            .iter()
            .map(|stop| {
                let title = stop["title"].as_str().unwrap().to_string();
                let starts = stop["excerpts"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|excerpt| excerpt["start"].as_i64().unwrap())
                    .collect();
                (title, starts, stop["files"].clone())
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                (
                    "Shape".to_string(),
                    vec![10],
                    json!([{"path": "docs/readme.md"}])
                ),
                (
                    "Implementation".to_string(),
                    vec![40],
                    json!([{"path": "src/gone.ts"}])
                ),
            ]
        );
    }
}

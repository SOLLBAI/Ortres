use serde_json::{Map, Value};

use crate::acp_content::utf16_len;
use crate::tool_activity::js_trim;

pub const TOOL_CALL_CONTENT_MAX_CHARS: usize = 8_000;
pub const TOOL_CALL_CONTENT_TRUNCATION_MARKER: &str = "[Earlier output truncated]\n\n";
pub const RAW_OUTPUT_TEXT_FIELDS: [&str; 4] = ["content", "stdout", "stderr", "output"];

/// The tail to keep, or `None` when the text fits or was already bounded.
pub fn retained_tool_call_output_tail(text: &str) -> Option<&str> {
    if utf16_len(text) <= TOOL_CALL_CONTENT_MAX_CHARS {
        return None;
    }
    if text.starts_with(TOOL_CALL_CONTENT_TRUNCATION_MARKER)
        && utf16_len(text)
            <= TOOL_CALL_CONTENT_MAX_CHARS + utf16_len(TOOL_CALL_CONTENT_TRUNCATION_MARKER)
    {
        return None;
    }
    let mut units = 0usize;
    let mut start = text.len();
    for (index, character) in text.char_indices().rev() {
        let width = character.len_utf16();
        if units + width > TOOL_CALL_CONTENT_MAX_CHARS {
            break;
        }
        units += width;
        start = index;
    }
    Some(&text[start..])
}

pub fn bound_tool_call_output_text(text: &str) -> String {
    match retained_tool_call_output_tail(text) {
        Some(tail) => format!("{TOOL_CALL_CONTENT_TRUNCATION_MARKER}{tail}"),
        None => text.to_owned(),
    }
}

/// `Some(new value)` only when a field was bounded; `None` means "unchanged, keep the original".
pub fn bound_tool_call_raw_output(raw_output: &Value) -> Option<Value> {
    let Value::Object(original) = raw_output else {
        return None;
    };
    let mut bounded = original.clone();
    let mut changed = false;
    for field in RAW_OUTPUT_TEXT_FIELDS {
        let replacement = match original.get(field) {
            Some(Value::String(value)) if utf16_len(value) > TOOL_CALL_CONTENT_MAX_CHARS => {
                Some(bound_tool_call_output_text(value))
            }
            _ => None,
        };
        if let Some(replacement) = replacement {
            bounded.insert(field.to_owned(), Value::String(replacement));
            changed = true;
        }
    }
    changed.then_some(Value::Object(bounded))
}

/// The text of a `{"type":"content","content":{"type":"text","text":..}}` entry.
pub fn tool_call_content_text(entry: &Value) -> Option<&str> {
    if entry.get("type")?.as_str()? != "content" {
        return None;
    }
    let content = entry.get("content")?;
    if content.get("type")?.as_str()? != "text" {
        return None;
    }
    content.get("text")?.as_str()
}

fn text_content_entry(text: String) -> Value {
    let mut content = Map::new();
    content.insert("type".to_owned(), Value::String("text".to_owned()));
    content.insert("text".to_owned(), Value::String(text));
    let mut entry = Map::new();
    entry.insert("type".to_owned(), Value::String("content".to_owned()));
    entry.insert("content".to_owned(), Value::Object(content));
    Value::Object(entry)
}

pub fn bound_tool_call_content_entries(content: &[Value]) -> Vec<Value> {
    content
        .iter()
        .map(|entry| match tool_call_content_text(entry) {
            Some(text) if utf16_len(text) > TOOL_CALL_CONTENT_MAX_CHARS => {
                let trimmed = js_trim(text);
                let selected = if trimmed.is_empty() { text } else { trimmed };
                text_content_entry(bound_tool_call_output_text(selected))
            }
            _ => entry.clone(),
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExtractedToolCallContent {
    pub text: Option<String>,
    pub content: Option<Vec<Value>>,
}

/// `content` is the field as sent: `None` when absent, `Some(&Value::Null)` when null.
pub fn extract_text_content_from_tool_call_content(
    content: Option<&Value>,
) -> ExtractedToolCallContent {
    let entries = match content {
        Some(Value::Array(entries)) => entries.as_slice(),
        _ => {
            return ExtractedToolCallContent {
                text: None,
                content: None,
            };
        }
    };
    let chunks: Vec<&str> = entries
        .iter()
        .filter_map(|entry| tool_call_content_text(entry).map(js_trim))
        .filter(|text| !text.is_empty())
        .collect();
    if chunks.is_empty() {
        return ExtractedToolCallContent {
            text: None,
            content: Some(bound_tool_call_content_entries(entries)),
        };
    }
    let joined = chunks.join("\n");
    match retained_tool_call_output_tail(&joined) {
        None => ExtractedToolCallContent {
            text: Some(joined),
            content: Some(bound_tool_call_content_entries(entries)),
        },
        Some(tail) => ExtractedToolCallContent {
            text: Some(format!("{TOOL_CALL_CONTENT_TRUNCATION_MARKER}{tail}")),
            content: Some(distribute_retained_tail_across_content(entries, tail)),
        },
    }
}

fn utf16_byte_index(text: &str, target: usize) -> usize {
    let mut units = 0usize;
    for (index, character) in text.char_indices() {
        if units >= target {
            return index;
        }
        units += character.len_utf16();
    }
    text.len()
}

fn utf16_slice(text: &str, from: usize, to: usize) -> &str {
    let start = utf16_byte_index(text, from);
    let end = utf16_byte_index(text, to);
    &text[start..end]
}

pub fn distribute_retained_tail_across_content(content: &[Value], tail: &str) -> Vec<Value> {
    let mut ranges: Vec<Option<(usize, usize, &str)>> = vec![None; content.len()];
    let mut offset = 0usize;
    let mut seen_text = false;
    for (index, entry) in content.iter().enumerate() {
        let Some(text) = tool_call_content_text(entry).map(js_trim) else {
            continue;
        };
        if text.is_empty() {
            continue;
        }
        if seen_text {
            offset += 1;
        }
        seen_text = true;
        let start = offset;
        let end = offset + utf16_len(text);
        ranges[index] = Some((start, end, text));
        offset = end;
    }
    let tail_start = offset.saturating_sub(utf16_len(tail));
    let mut marker_pending = true;
    let mut output = Vec::new();
    for (index, entry) in content.iter().enumerate() {
        if tool_call_content_text(entry).is_none() {
            output.push(entry.clone());
            continue;
        }
        let Some((start, end, text)) = ranges[index] else {
            continue;
        };
        let overlap_start = start.max(tail_start);
        let overlap_end = end.min(offset);
        if overlap_end <= overlap_start {
            continue;
        }
        let piece = utf16_slice(text, overlap_start - start, overlap_end - start);
        let piece = if marker_pending {
            marker_pending = false;
            format!("{TOOL_CALL_CONTENT_TRUNCATION_MARKER}{piece}")
        } else {
            piece.to_owned()
        };
        output.push(text_content_entry(piece));
    }
    output
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    const MK: &str = TOOL_CALL_CONTENT_TRUNCATION_MARKER;
    const E: &str = "😀";

    fn text(value: &str) -> Value {
        json!({"type": "content", "content": {"type": "text", "text": value}})
    }

    #[test]
    fn tail_bounds_by_utf16_units() {
        let at_limit = "a".repeat(8000);
        assert_eq!(retained_tool_call_output_tail(&at_limit), None);
        let over_limit = "a".repeat(8001);
        let tail = retained_tool_call_output_tail(&over_limit).unwrap();
        assert_eq!(utf16_len(tail), 8000);

        let marked_at_limit = format!("{MK}{}", "a".repeat(8000));
        assert_eq!(retained_tool_call_output_tail(&marked_at_limit), None);
        let marked_over_limit = format!("{MK}{}", "a".repeat(8001));
        let tail = retained_tool_call_output_tail(&marked_over_limit).unwrap();
        assert_eq!(utf16_len(tail), 8000);
        assert!(tail.chars().all(|character| character == 'a'));

        let split = format!("{}a", E.repeat(4000));
        let tail = retained_tool_call_output_tail(&split).unwrap();
        assert_eq!(utf16_len(tail), 7999);
        assert_eq!(tail, format!("{}a", E.repeat(3999)));

        let astral = format!("a{}", E.repeat(4000));
        let tail = retained_tool_call_output_tail(&astral).unwrap();
        assert_eq!(utf16_len(tail), 8000);
        assert_eq!(tail, E.repeat(4000));

        let prefixed = format!("{}{}a", "b".repeat(10), E.repeat(4000));
        let tail = retained_tool_call_output_tail(&prefixed).unwrap();
        assert_eq!(tail, format!("{}a", E.repeat(3999)));
    }

    #[test]
    fn bound_text_prepends_marker_only_with_tail() {
        let bounded = bound_tool_call_output_text(&"a".repeat(8001));
        assert_eq!(utf16_len(&bounded), 8028);
        assert!(bounded.starts_with(MK));
        assert_eq!(bound_tool_call_output_text("short"), "short");
        let astral = bound_tool_call_output_text(&format!("{}a", E.repeat(4000)));
        assert_eq!(astral, format!("{MK}{}a", E.repeat(3999)));
        assert_eq!(utf16_len(&astral), 8027);
    }

    #[test]
    fn raw_output_bounds_text_fields_in_place() {
        let input = json!({
            "exitCode": 0,
            "content": "c".repeat(8001),
            "stdout": "s",
            "output": "o".repeat(9000),
            "stderr": 5
        });
        let bounded = bound_tool_call_raw_output(&input).unwrap();
        let object = bounded.as_object().unwrap();
        let keys: Vec<&str> = object.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            vec!["exitCode", "content", "stdout", "output", "stderr"]
        );
        assert_eq!(utf16_len(object["content"].as_str().unwrap()), 8028);
        assert_eq!(object["stdout"], json!("s"));
        assert_eq!(utf16_len(object["output"].as_str().unwrap()), 8028);
        assert_eq!(object["stderr"], json!(5));

        assert_eq!(
            bound_tool_call_raw_output(&json!({"stdout": "x".repeat(8000)})),
            None
        );
        assert_eq!(bound_tool_call_raw_output(&json!("str")), None);
        assert_eq!(bound_tool_call_raw_output(&json!(["x".repeat(9000)])), None);
    }

    #[test]
    fn extract_small_content_keeps_padding() {
        assert_eq!(
            extract_text_content_from_tool_call_content(None),
            ExtractedToolCallContent {
                text: None,
                content: None
            }
        );
        assert_eq!(
            extract_text_content_from_tool_call_content(Some(&Value::Null)),
            ExtractedToolCallContent {
                text: None,
                content: None
            }
        );

        let content = vec![
            text("  hi  "),
            json!({"type": "terminal", "terminalId": "t"}),
            text("there"),
        ];
        let input = Value::Array(content.clone());
        let extracted = extract_text_content_from_tool_call_content(Some(&input));
        assert_eq!(extracted.text, Some("hi\nthere".to_owned()));
        assert_eq!(extracted.content, Some(content));

        let content = vec![
            text("   "),
            json!({"type": "diff", "path": "p", "newText": "n"}),
        ];
        let input = Value::Array(content.clone());
        let extracted = extract_text_content_from_tool_call_content(Some(&input));
        assert_eq!(extracted.text, None);
        assert_eq!(extracted.content, Some(content));
    }

    #[test]
    fn extract_keeps_entries_in_order() {
        let diff_one = json!({"type": "diff", "path": "/repo/file.ts", "oldText": "before", "newText": "after"});
        let diff_two =
            json!({"type": "diff", "path": "/repo/other.ts", "oldText": "old", "newText": "new"});
        let content = vec![
            text(&"x".repeat(25000)),
            diff_one.clone(),
            text(&"y".repeat(25000)),
            diff_two.clone(),
            text("   "),
        ];
        let input = Value::Array(content);
        let extracted = extract_text_content_from_tool_call_content(Some(&input));
        let text_value = extracted.text.unwrap();
        assert_eq!(utf16_len(&text_value), 8028);
        assert!(text_value.starts_with(MK));
        assert!(text_value.ends_with('y'));
        assert_eq!(
            extracted.content,
            Some(vec![
                diff_one,
                text(&format!("{MK}{}", "y".repeat(8000))),
                diff_two
            ])
        );
    }

    #[test]
    fn extract_bounds_padded_text() {
        let padded = format!("{}ok{}", " ".repeat(40000), " ".repeat(40000));
        let input = Value::Array(vec![text(&padded)]);
        let extracted = extract_text_content_from_tool_call_content(Some(&input));
        assert_eq!(extracted.text, Some("ok".to_owned()));
        let content = extracted.content.unwrap();
        assert_eq!(
            serde_json::to_string(&content).unwrap(),
            r#"[{"type":"content","content":{"type":"text","text":"ok"}}]"#
        );
    }

    #[test]
    fn extract_spreads_tail_across_entries() {
        let input = Value::Array(vec![
            text(&"a".repeat(3000)),
            text(&format!(" {} ", "b".repeat(6000))),
            text(&"c".repeat(100)),
        ]);
        let extracted = extract_text_content_from_tool_call_content(Some(&input));
        let text_value = extracted.text.unwrap();
        assert_eq!(utf16_len(&text_value), 8028);
        assert!(text_value.ends_with('c'));
        let content = extracted.content.unwrap();
        assert_eq!(
            content,
            vec![
                text(&format!("{MK}{}", "a".repeat(1898))),
                text(&"b".repeat(6000)),
                text(&"c".repeat(100)),
            ]
        );
        assert_eq!(
            utf16_len(tool_call_content_text(&content[0]).unwrap()),
            1926
        );
        assert_eq!(
            utf16_len(tool_call_content_text(&content[1]).unwrap()),
            6000
        );
        assert_eq!(utf16_len(tool_call_content_text(&content[2]).unwrap()), 100);
    }

    #[test]
    fn extract_handles_astral_characters() {
        let input = Value::Array(vec![
            text(&"a".repeat(5000)),
            text(&E.repeat(2000)),
            text("z"),
        ]);
        let extracted = extract_text_content_from_tool_call_content(Some(&input));
        assert_eq!(utf16_len(&extracted.text.unwrap()), 8028);
        let content = extracted.content.unwrap();
        assert_eq!(
            content,
            vec![
                text(&format!("{MK}{}", "a".repeat(3997))),
                text(&E.repeat(2000)),
                text("z"),
            ]
        );
        assert_eq!(
            utf16_len(tool_call_content_text(&content[0]).unwrap()),
            4025
        );
        assert_eq!(
            utf16_len(tool_call_content_text(&content[1]).unwrap()),
            4000
        );
        assert_eq!(utf16_len(tool_call_content_text(&content[2]).unwrap()), 1);
    }

    #[test]
    fn extract_keeps_non_text_entries() {
        let image =
            json!({"type": "content", "content": {"type": "image", "data": "x", "mimeType": "m"}});
        let input = Value::Array(vec![text(&"q".repeat(9000)), image.clone()]);
        let extracted = extract_text_content_from_tool_call_content(Some(&input));
        assert_eq!(
            extracted.content,
            Some(vec![text(&format!("{MK}{}", "q".repeat(8000))), image])
        );
    }

    #[test]
    fn extract_only_whitespace_bounds_raw_entries() {
        let input = Value::Array(vec![text(&" ".repeat(9000))]);
        let extracted = extract_text_content_from_tool_call_content(Some(&input));
        assert_eq!(extracted.text, None);
        let content = extracted.content.unwrap();
        assert_eq!(content, vec![text(&format!("{MK}{}", " ".repeat(8000)))]);
        assert_eq!(
            utf16_len(tool_call_content_text(&content[0]).unwrap()),
            8028
        );
    }
}

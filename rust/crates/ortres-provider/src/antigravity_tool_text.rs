#![allow(dead_code)]
//! Bounds and sanitizes Antigravity tool text and payloads, ported from
//! `AntigravityProtocol.ts` and `AntigravityEditLocation.ts`.

use serde_json::{Map, Value};

pub const TOOL_TEXT_LIMIT: usize = 8_000;
pub const TOOL_TEXT_TRUNCATED: &str = "[Earlier output truncated]\n\n";
pub const COMMAND_LINE_TRUNCATED: &str = "\n\n[Command truncated]";
pub const SNIPPET_LABEL: &str = " snippet, line unknown";

const COMMAND_LINE_FIELDS: &[&str] = &["CommandLine", "command_line", "commandLine", "command"];
const COMMAND_TEXT_FIELDS: &[&str] = &[
    "aggregatedOutput",
    "combinedOutput",
    "combined_output",
    "output",
    "text",
];

/// `ToolPayloadBudget`. Both counters can go below zero, as in the source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolPayloadBudget {
    pub nodes: i64,
    pub text: i64,
}

fn utf16_length(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `boundText` / `boundAntigravityToolText`. `limit` is in UTF-16 code units.
pub fn bound_antigravity_tool_text(text: &str, limit: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    if units.len() <= limit {
        return text.to_string();
    }
    let start = units.len() - limit;
    let mut result = String::from(TOOL_TEXT_TRUNCATED);
    result.push_str(&String::from_utf16_lossy(&units[start..]));
    result
}

/// `boundCommandText`.
pub fn bound_command_text(text: &str, limit: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    if units.len() <= limit
        || (units.len() <= limit.saturating_add(TOOL_TEXT_TRUNCATED.len())
            && text.starts_with(TOOL_TEXT_TRUNCATED))
    {
        return text.to_string();
    }
    let mut tail: &[u16] = &units[units.len() - limit..];
    if let Some(first) = tail.first()
        && (0xdc00..=0xdfff).contains(first)
    {
        tail = &tail[1..];
    }
    let mut result = String::from(TOOL_TEXT_TRUNCATED);
    result.push_str(&String::from_utf16_lossy(tail));
    result
}

/// `boundCommandLine`.
pub fn bound_command_line(text: &str, limit: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    if units.len() <= limit
        || (units.len() <= limit.saturating_add(COMMAND_LINE_TRUNCATED.len())
            && text.ends_with(COMMAND_LINE_TRUNCATED))
    {
        return text.to_string();
    }
    let mut head: &[u16] = &units[..limit];
    if let Some(last) = head.last()
        && (0xd800..=0xdbff).contains(last)
    {
        head = &head[..head.len() - 1];
    }
    let mut result = String::from_utf16_lossy(head);
    result.push_str(COMMAND_LINE_TRUNCATED);
    result
}

/// `isCutAntigravityToolText`.
pub fn is_cut_antigravity_tool_text(text: &str) -> bool {
    text.contains(TOOL_TEXT_TRUNCATED)
}

fn is_data_image(value: &str) -> bool {
    value
        .as_bytes()
        .get(..11)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"data:image/"))
}

fn js_strict_equals(left: Option<&Value>, right: &Value) -> bool {
    let Some(left) = left else {
        return false;
    };
    match (left, right) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(left), Value::Bool(right)) => left == right,
        (Value::String(left), Value::String(right)) => left == right,
        (Value::Number(left), Value::Number(right)) => left.as_f64() == right.as_f64(),
        _ => false,
    }
}

/// `sanitizeToolValue`. `None` is the source's `undefined` (the value is dropped).
pub fn sanitize_tool_value(
    value: &Value,
    budget: &mut ToolPayloadBudget,
    depth: u32,
    field: Option<&str>,
) -> Option<Value> {
    if depth > 12 {
        return None;
    }
    let nodes = budget.nodes;
    budget.nodes -= 1;
    if nodes <= 0 {
        return None;
    }

    match value {
        Value::String(text) => {
            if is_data_image(text) || budget.text <= 0 {
                return None;
            }
            let bound = if field.is_none_or(|field| {
                !COMMAND_LINE_FIELDS.contains(&field) && !COMMAND_TEXT_FIELDS.contains(&field)
            }) {
                bound_antigravity_tool_text
            } else if field.is_some_and(|field| COMMAND_LINE_FIELDS.contains(&field)) {
                bound_command_line
            } else {
                bound_command_text
            };
            let limit = usize::try_from(budget.text)
                .map_or(TOOL_TEXT_LIMIT, |text| text.min(TOOL_TEXT_LIMIT));
            let bounded = bound(text, limit);
            budget.text -= i64::try_from(utf16_length(&bounded)).unwrap_or(i64::MAX);
            Some(Value::String(bounded))
        }
        Value::Array(entries) => {
            let mut result = Vec::new();
            for entry in entries {
                if budget.nodes <= 0 {
                    break;
                }
                if let Some(sanitized) = sanitize_tool_value(entry, budget, depth + 1, None) {
                    result.push(sanitized);
                }
            }
            Some(Value::Array(result))
        }
        Value::Object(map) => {
            let is_image = map.get("type").and_then(Value::as_str) == Some("image");
            let mime_is_image = map
                .get("mimeType")
                .and_then(Value::as_str)
                .is_some_and(|mime| mime.starts_with("image/"));
            let combined_output = map.get("combinedOutput");
            let combined_output_snake = map.get("combined_output");
            let mut result = Map::new();
            for (key, entry) in map {
                if budget.nodes <= 0 {
                    break;
                }
                if (is_image && (key.as_str() == "data" || key.as_str() == "blob"))
                    || (key.as_str() == "blob" && mime_is_image)
                    || ((key.as_str() == "formatted_output" || key.as_str() == "formattedOutput")
                        && (js_strict_equals(combined_output, entry)
                            || js_strict_equals(combined_output_snake, entry)))
                {
                    continue;
                }
                if let Some(sanitized) =
                    sanitize_tool_value(entry, budget, depth + 1, Some(key.as_str()))
                {
                    result.insert(key.clone(), sanitized);
                }
            }
            Some(Value::Object(result))
        }
        other => Some(other.clone()),
    }
}

/// `sanitizeAntigravityToolPayload`: budget `{ nodes: 512, text: 64_000 }`, depth 0, no field.
pub fn sanitize_antigravity_tool_payload(payload: &Value) -> Option<Value> {
    let mut budget = ToolPayloadBudget {
        nodes: 512,
        text: 64_000,
    };
    sanitize_tool_value(payload, &mut budget, 0, None)
}

/// `isAntigravitySnippetPatch`.
pub fn is_antigravity_snippet_patch(patch: &str) -> bool {
    for line in patch.split(['\n', '\r', '\u{2028}', '\u{2029}']) {
        if line.starts_with("@@ ") && line[3..].contains(" @@") {
            return line.ends_with(SNIPPET_LABEL);
        }
    }
    false
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    fn digits(n: usize) -> String {
        "0123456789".chars().cycle().take(n).collect()
    }

    fn a(n: usize) -> String {
        "a".repeat(n)
    }

    fn keys(value: &Value) -> Vec<String> {
        value.as_object().expect("object").keys().cloned().collect()
    }

    fn nested_objects(levels: usize, inner: Value) -> Value {
        (0..levels).fold(inner, |inner, _| json!({"k": inner}))
    }

    fn nested_arrays(levels: usize, inner: Value) -> Value {
        (0..levels).fold(inner, |inner, _| json!([inner]))
    }

    fn nine_plus(extras: Vec<(&str, Value)>) -> Value {
        let mut map = Map::new();
        for i in 0..9 {
            let letter = (b'a' + i as u8) as char;
            map.insert(
                format!("k{i}"),
                Value::String(letter.to_string().repeat(7000)),
            );
        }
        for (key, value) in extras {
            map.insert(key.to_string(), value);
        }
        Value::Object(map)
    }

    #[test]
    fn bound_tool_text_cases() {
        let cases = [
            (a(8000), 8000usize, a(8000)),
            (a(8001), 8000, format!("{}{}", TOOL_TEXT_TRUNCATED, a(8000))),
            (digits(12), 5, format!("{}78901", TOOL_TEXT_TRUNCATED)),
            (
                format!("{}{}", TOOL_TEXT_TRUNCATED, a(10)),
                5,
                format!("{}aaaaa", TOOL_TEXT_TRUNCATED),
            ),
            (
                "x😀aaaa".to_string(),
                5,
                format!("{}\u{FFFD}aaaa", TOOL_TEXT_TRUNCATED),
            ),
            (
                "😀😀".to_string(),
                3,
                format!("{}\u{FFFD}😀", TOOL_TEXT_TRUNCATED),
            ),
        ];
        for (text, limit, expected) in cases {
            assert_eq!(bound_antigravity_tool_text(&text, limit), expected);
        }
        let truncated = bound_antigravity_tool_text(&a(8001), 8000);
        assert_eq!(truncated.encode_utf16().count(), 8028);
    }

    #[test]
    fn bound_command_text_cases() {
        let cases = [
            (digits(12), 5, format!("{}78901", TOOL_TEXT_TRUNCATED)),
            (
                format!("{}01234", TOOL_TEXT_TRUNCATED),
                5,
                format!("{}01234", TOOL_TEXT_TRUNCATED),
            ),
            (
                format!("{}012345", TOOL_TEXT_TRUNCATED),
                5,
                format!("{}12345", TOOL_TEXT_TRUNCATED),
            ),
            (
                "😀0123".to_string(),
                5,
                format!("{}0123", TOOL_TEXT_TRUNCATED),
            ),
            (
                "ab😀cd".to_string(),
                4,
                format!("{}😀cd", TOOL_TEXT_TRUNCATED),
            ),
            (
                "ab😀cd".to_string(),
                3,
                format!("{}cd", TOOL_TEXT_TRUNCATED),
            ),
        ];
        for (text, limit, expected) in cases {
            assert_eq!(bound_command_text(&text, limit), expected);
        }
    }

    #[test]
    fn bound_command_line_cases() {
        let cases = [
            (digits(12), 5, format!("01234{}", COMMAND_LINE_TRUNCATED)),
            (
                format!("01234{}", COMMAND_LINE_TRUNCATED),
                5,
                format!("01234{}", COMMAND_LINE_TRUNCATED),
            ),
            (
                format!("012345{}", COMMAND_LINE_TRUNCATED),
                5,
                format!("01234{}", COMMAND_LINE_TRUNCATED),
            ),
            (
                "abcd😀x".to_string(),
                5,
                format!("abcd{}", COMMAND_LINE_TRUNCATED),
            ),
            (
                "abc😀x".to_string(),
                5,
                format!("abc😀{}", COMMAND_LINE_TRUNCATED),
            ),
        ];
        for (text, limit, expected) in cases {
            assert_eq!(bound_command_line(&text, limit), expected);
        }
    }

    #[test]
    fn cut_text_detection() {
        assert!(is_cut_antigravity_tool_text(&format!(
            "x{}y",
            TOOL_TEXT_TRUNCATED
        )));
        assert!(!is_cut_antigravity_tool_text("[Earlier output truncated]"));
    }

    #[test]
    fn snippet_patch_detection() {
        let cases = [
            (
                "--- a\n+++ b\n@@ -1,1 +1,1 @@ snippet, line unknown\n-x\n+y\n",
                true,
            ),
            (
                "@@ -1 +1 @@\n-x\n+y\n@@ -9 +9 @@ snippet, line unknown\n",
                false,
            ),
            ("@@ -1 +1 @@ snippet, line unknown \n", false),
            ("x\n@@ @@ snippet, line unknown", false),
            ("@@  @@ snippet, line unknown", true),
            ("@@ snippet, line unknown", false),
            ("@@ a @@ b snippet, line unknown\r\nz", true),
            ("pre @@ a @@ snippet, line unknown", false),
            ("", false),
            ("@@ a @@x\u{2028}@@ b @@ snippet, line unknown", false),
        ];
        for (patch, expected) in cases {
            assert_eq!(is_antigravity_snippet_patch(patch), expected, "{patch:?}");
        }
    }

    #[test]
    fn sanitize_payload_scalars_and_arrays() {
        assert_eq!(
            sanitize_antigravity_tool_payload(&json!(null)),
            Some(json!(null))
        );
        assert_eq!(sanitize_antigravity_tool_payload(&json!(5)), Some(json!(5)));
        assert_eq!(
            sanitize_antigravity_tool_payload(&json!(true)),
            Some(json!(true))
        );
        assert_eq!(
            sanitize_antigravity_tool_payload(&json!("plain")),
            Some(json!("plain"))
        );
        assert_eq!(
            sanitize_antigravity_tool_payload(&json!("data:image/png;base64,AAA")),
            None
        );
        assert_eq!(
            sanitize_antigravity_tool_payload(&json!("DATA:IMAGE/x")),
            None
        );
        assert_eq!(
            sanitize_antigravity_tool_payload(&json!([1, "x", null, {}])),
            Some(json!([1, "x", null, {}]))
        );
    }

    #[test]
    fn sanitize_payload_drops_images_and_duplicate_formatted_outputs() {
        let image = sanitize_antigravity_tool_payload(&json!({
            "type": "image", "data": "abc", "blob": "b",
            "mimeType": "image/png", "uri": "u"
        }));
        assert_eq!(
            image,
            Some(json!({"type": "image", "mimeType": "image/png", "uri": "u"}))
        );
        assert_eq!(keys(&image.unwrap()), strings(&["type", "mimeType", "uri"]));

        let resource = sanitize_antigravity_tool_payload(&json!({
            "type": "resource", "blob": "abc", "mimeType": "image/jpeg", "text": "t"
        }));
        assert_eq!(
            resource,
            Some(json!({"type": "resource", "mimeType": "image/jpeg", "text": "t"}))
        );
        assert_eq!(
            keys(&resource.unwrap()),
            strings(&["type", "mimeType", "text"])
        );

        let plain = json!({"type": "resource", "blob": "abc", "mimeType": "text/plain"});
        assert_eq!(
            sanitize_antigravity_tool_payload(&plain),
            Some(plain.clone())
        );

        let formatted = sanitize_antigravity_tool_payload(&json!({
            "combinedOutput": "same", "formatted_output": "same", "formattedOutput": "other"
        }));
        assert_eq!(
            formatted,
            Some(json!({"combinedOutput": "same", "formattedOutput": "other"}))
        );
        assert_eq!(
            keys(&formatted.unwrap()),
            strings(&["combinedOutput", "formattedOutput"])
        );

        let formatted_snake = sanitize_antigravity_tool_payload(&json!({
            "combined_output": "o", "formattedOutput": "o", "formatted_output": "o2"
        }));
        assert_eq!(
            formatted_snake,
            Some(json!({"combined_output": "o", "formatted_output": "o2"}))
        );
        assert_eq!(
            keys(&formatted_snake.unwrap()),
            strings(&["combined_output", "formatted_output"])
        );
    }

    #[test]
    fn sanitize_payload_nested_and_list_cases() {
        let nested = json!({"nested": {"deep": [[["x"]]]}});
        assert_eq!(
            sanitize_antigravity_tool_payload(&nested),
            Some(nested.clone())
        );

        let list = sanitize_antigravity_tool_payload(&json!({
            "list": [{"image": "data:image/gif;base64,R0"}, "data:text/plain,x"]
        }));
        assert_eq!(list, Some(json!({"list": [{}, "data:text/plain,x"]})));

        let deep = nested_objects(14, json!("leaf"));
        let expected = nested_objects(12, json!({}));
        assert_eq!(sanitize_antigravity_tool_payload(&deep), Some(expected));

        let arrays = nested_arrays(12, json!("leaf"));
        assert_eq!(
            sanitize_antigravity_tool_payload(&arrays),
            Some(arrays.clone())
        );
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn sanitize_payload_caps_nodes() {
        let array = Value::Array((0..600).map(|index| json!(index)).collect());
        let result = sanitize_antigravity_tool_payload(&array).unwrap();
        let entries = result.as_array().unwrap();
        assert_eq!(entries.len(), 511);
        assert_eq!(entries.first(), Some(&json!(0)));
        assert_eq!(entries.last(), Some(&json!(510)));

        let mut object = Map::new();
        for index in 0..600 {
            object.insert(format!("k{index}"), json!(index));
        }
        let result = sanitize_antigravity_tool_payload(&Value::Object(object)).unwrap();
        let map = result.as_object().unwrap();
        assert_eq!(map.len(), 511);
        assert_eq!(
            map.keys().cloned().collect::<Vec<_>>(),
            (0..=510)
                .map(|index| format!("k{index}"))
                .collect::<Vec<_>>()
        );
        assert_eq!(map.get("k510"), Some(&json!(510)));
    }

    #[test]
    fn sanitize_payload_caps_text_budget() {
        let input = Value::Array(
            (0..10)
                .map(|index| {
                    let letter = (b'a' + index as u8) as char;
                    Value::String(letter.to_string().repeat(7000))
                })
                .collect(),
        );
        let result = sanitize_antigravity_tool_payload(&input).unwrap();
        let entries = result.as_array().unwrap();
        assert_eq!(entries.len(), 10);
        for (index, entry) in entries.iter().take(9).enumerate() {
            let letter = (b'a' + index as u8) as char;
            assert_eq!(entry, &json!(letter.to_string().repeat(7000)));
        }
        let expected_tenth = format!("{}{}", TOOL_TEXT_TRUNCATED, "j".repeat(1000));
        assert_eq!(entries[9], json!(expected_tenth));
        assert_eq!(entries[9].as_str().unwrap().encode_utf16().count(), 1028);
    }

    #[test]
    fn sanitize_payload_nine_strings_then_command_line() {
        let input = nine_plus(vec![
            ("CommandLine", json!(digits(1010))),
            ("output", json!("x")),
        ]);
        let result = sanitize_antigravity_tool_payload(&input).unwrap();
        let expected = format!("{}{}", digits(1000), COMMAND_LINE_TRUNCATED);
        assert_eq!(result.get("CommandLine"), Some(&json!(expected)));
        assert_eq!(
            result
                .get("CommandLine")
                .and_then(Value::as_str)
                .unwrap()
                .encode_utf16()
                .count(),
            1021
        );
        assert!(result.get("output").is_none());
    }

    #[test]
    fn sanitize_payload_nine_strings_then_output() {
        let input = nine_plus(vec![("output", json!(digits(1010))), ("z", json!("y"))]);
        let result = sanitize_antigravity_tool_payload(&input).unwrap();
        let expected = format!("{}{}", TOOL_TEXT_TRUNCATED, &digits(1010)[10..]);
        assert_eq!(result.get("output"), Some(&json!(expected)));
        assert_eq!(
            result
                .get("output")
                .and_then(Value::as_str)
                .unwrap()
                .encode_utf16()
                .count(),
            1028
        );
        assert!(result.get("z").is_none());
    }

    #[test]
    fn sanitize_payload_nine_strings_then_unchanged_text() {
        let text = format!("{}{}", TOOL_TEXT_TRUNCATED, digits(1000));
        let input = nine_plus(vec![("text", json!(text))]);
        let result = sanitize_antigravity_tool_payload(&input).unwrap();
        assert_eq!(result.get("text"), Some(&json!(text)));
        assert_eq!(text.encode_utf16().count(), 1028);
    }

    #[test]
    fn sanitize_payload_nine_strings_then_command_and_number() {
        let command = format!("{}😀", digits(999));
        let input = nine_plus(vec![("command", json!(command)), ("n", json!(7))]);
        let result = sanitize_antigravity_tool_payload(&input).unwrap();
        let expected = format!("{}{}", digits(999), COMMAND_LINE_TRUNCATED);
        assert_eq!(result.get("command"), Some(&json!(expected)));
        assert_eq!(
            result
                .get("command")
                .and_then(Value::as_str)
                .unwrap()
                .encode_utf16()
                .count(),
            1020
        );
        assert_eq!(result.get("n"), Some(&json!(7)));
    }

    #[test]
    fn sanitize_tool_value_custom_budgets() {
        let mut budget = ToolPayloadBudget {
            nodes: 512,
            text: 5,
        };
        let result = sanitize_tool_value(
            &json!({"a": "hello world", "b": "zz"}),
            &mut budget,
            0,
            None,
        );
        assert_eq!(
            result,
            Some(json!({"a": format!("{}world", TOOL_TEXT_TRUNCATED)}))
        );

        let mut budget = ToolPayloadBudget {
            nodes: 4,
            text: 100,
        };
        let result = sanitize_tool_value(
            &json!({"a": 1, "b": [1, 2, 3], "c": 3}),
            &mut budget,
            0,
            None,
        );
        assert_eq!(result, Some(json!({"a": 1, "b": [1]})));

        let mut budget = ToolPayloadBudget {
            nodes: 3,
            text: 100,
        };
        let result = sanitize_tool_value(&json!([1, [2, 3], 4]), &mut budget, 0, None);
        assert_eq!(result, Some(json!([1, []])));
    }
}

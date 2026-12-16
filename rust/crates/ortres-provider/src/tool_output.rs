use serde::Serialize;
use serde_json::{Map, Value};

pub const PROVIDER_SEND_TURN_MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
pub const PROVIDER_SEND_TURN_SUPPORTED_IMAGE_MIME_TYPES: [&str; 4] =
    ["image/gif", "image/jpeg", "image/png", "image/webp"];
pub const MAX_TOOL_OUTPUT_IMAGES: usize = 8;
/// `Math.ceil(PROVIDER_SEND_TURN_MAX_IMAGE_BYTES / 3) * 4` = 13_981_016.
pub const MAX_TOOL_OUTPUT_IMAGE_BASE64_LENGTH: usize =
    PROVIDER_SEND_TURN_MAX_IMAGE_BYTES.div_ceil(3) * 4;

/// `ToolOutputImage`. Serializes as `{"mimeType":..,"data":..}`; `data` left out when `None`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolOutputImage {
    pub mime_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
}

pub fn is_provider_send_turn_supported_image_mime_type(mime_type: &str) -> bool {
    PROVIDER_SEND_TURN_SUPPORTED_IMAGE_MIME_TYPES
        .iter()
        .any(|supported| supported.eq_ignore_ascii_case(mime_type))
}

pub fn read_tool_output_image(block: &Value) -> Option<ToolOutputImage> {
    let object = block.as_object()?;
    if object.get("type").and_then(Value::as_str) != Some("image") {
        return None;
    }
    let source = object.get("source").and_then(Value::as_object);
    if let Some(source) = source
        && source.get("type").and_then(Value::as_str) != Some("base64")
    {
        return None;
    }
    let (mime, data) = match source {
        Some(source) => (source.get("media_type"), source.get("data")),
        None => (object.get("mimeType"), object.get("data")),
    };
    let mime = mime.and_then(Value::as_str)?;
    if !is_provider_send_turn_supported_image_mime_type(mime) {
        return None;
    }
    Some(ToolOutputImage {
        mime_type: mime.to_ascii_lowercase(),
        data: data.and_then(Value::as_str).map(str::to_owned),
    })
}

fn output_blocks(value: &Value) -> Vec<&Value> {
    match value {
        Value::Array(items) => items.iter().collect(),
        Value::Object(object) => match object.get("content") {
            Some(Value::Array(items)) => items.iter().collect(),
            _ => vec![value],
        },
        _ => vec![value],
    }
}

/// Clones of the accepted blocks, at most `MAX_TOOL_OUTPUT_IMAGES`.
pub fn tool_output_image_blocks(value: &Value) -> Vec<Value> {
    let mut blocks = Vec::new();
    for block in output_blocks(value) {
        if read_tool_output_image(block).is_none() {
            continue;
        }
        blocks.push(block.clone());
        if blocks.len() == MAX_TOOL_OUTPUT_IMAGES {
            break;
        }
    }
    blocks
}

pub fn tool_output_images(value: &Value) -> Vec<ToolOutputImage> {
    tool_output_image_blocks(value)
        .iter()
        .filter_map(read_tool_output_image)
        .collect()
}

fn is_empty_structured_content(value: &Value) -> bool {
    match value {
        Value::Array(items) => items.is_empty(),
        Value::Object(object) => object.is_empty(),
        _ => false,
    }
}

/// `None` for an argument means the TS key was absent (`undefined`); `Some(&Value::Null)` means `null`.
/// Returns `None` when the TS result is `undefined`.
pub fn mcp_tool_result_output(
    content: Option<&Value>,
    structured_content: Option<&Value>,
) -> Option<Value> {
    let structured_content =
        structured_content.filter(|value| !value.is_null() && !is_empty_structured_content(value));
    if let Some(structured_content) = structured_content {
        let images = content.map_or_else(Vec::new, tool_output_images);
        if !images.is_empty() {
            let mut map = Map::new();
            map.insert(
                "content".to_owned(),
                content.cloned().unwrap_or(Value::Null),
            );
            map.insert("structuredContent".to_owned(), structured_content.clone());
            return Some(Value::Object(map));
        }
        return Some(structured_content.clone());
    }
    content.cloned()
}

fn omit_block(block: &Value) -> Value {
    match read_tool_output_image(block) {
        Some(image) if image.data.is_some() => {
            let mut map = Map::new();
            map.insert("type".to_owned(), Value::String("image".to_owned()));
            map.insert("mimeType".to_owned(), Value::String(image.mime_type));
            Value::Object(map)
        }
        _ => block.clone(),
    }
}

pub fn omit_tool_output_image_data(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(omit_block).collect()),
        Value::Object(object) => match object.get("content") {
            Some(Value::Array(items)) => {
                let mut cloned = object.clone();
                cloned.insert(
                    "content".to_owned(),
                    Value::Array(items.iter().map(omit_block).collect()),
                );
                Value::Object(cloned)
            }
            _ => omit_block(value),
        },
        _ => omit_block(value),
    }
}

/// JS `\s`: U+0009–U+000D, U+0020, U+00A0, U+1680, U+2000–U+200A, U+2028, U+2029,
/// U+202F, U+205F, U+3000, U+FEFF.
fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\u{9}'..='\u{d}'
            | '\u{20}'
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles
        .iter()
        .any(|needle| !needle.is_empty() && haystack.contains(needle))
}

/// `/exit(?:ed)? with exit code\s+[1-9]\d*/i` over a lowercased ASCII-cased copy of the text.
fn has_exit_with_exit_code(lower: &str) -> bool {
    for phrase in ["exited with exit code", "exit with exit code"] {
        let mut search_from = 0usize;
        while let Some(relative) = lower.get(search_from..).and_then(|rest| rest.find(phrase)) {
            let after = search_from + relative + phrase.len();
            let rest = &lower[after..];
            let mut saw_space = false;
            let mut next = None;
            for c in rest.chars() {
                if is_js_space(c) {
                    saw_space = true;
                } else {
                    next = Some(c);
                    break;
                }
            }
            if saw_space && next.is_some_and(|c| ('1'..='9').contains(&c)) {
                return true;
            }
            search_from = after;
        }
    }
    false
}

/// `/exit code\s*[:\s]\s*[1-9]\d*\b/i` over a lowercased ASCII-cased copy of the text.
fn has_exit_code_with_value(lower: &str) -> bool {
    let mut search_from = 0usize;
    while let Some(relative) = lower
        .get(search_from..)
        .and_then(|rest| rest.find("exit code"))
    {
        let after_phrase = search_from + relative + "exit code".len();
        let mut pos = after_phrase;
        let mut middle_chars = 0usize;
        while let Some(c) = lower.get(pos..).and_then(|rest| rest.chars().next()) {
            if is_js_space(c) {
                middle_chars += 1;
                pos += c.len_utf8();
            } else {
                break;
            }
        }
        if lower.get(pos..).is_some_and(|rest| rest.starts_with(':')) {
            middle_chars += 1;
            pos += 1;
        }
        while let Some(c) = lower.get(pos..).and_then(|rest| rest.chars().next()) {
            if is_js_space(c) {
                middle_chars += 1;
                pos += c.len_utf8();
            } else {
                break;
            }
        }
        if middle_chars > 0
            && let Some(first) = lower.get(pos..).and_then(|rest| rest.chars().next())
            && ('1'..='9').contains(&first)
        {
            let mut end = pos + first.len_utf8();
            while lower.as_bytes().get(end).is_some_and(u8::is_ascii_digit) {
                end += 1;
            }
            let boundary = lower
                .as_bytes()
                .get(end)
                .is_none_or(|byte| !(*byte == b'_' || byte.is_ascii_alphanumeric()));
            if boundary {
                return true;
            }
        }
        search_from = after_phrase;
    }
    false
}

pub fn tool_output_indicates_failure(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    if !contains_any(
        &lower,
        &[
            "enoent",
            "no such",
            "no files found",
            "not found",
            "commandnotfound",
            "not recognized",
            "cannot find path",
            "cannot be found",
            "exit",
        ],
    ) {
        return false;
    }
    contains_any(
        &lower,
        &[
            "file not found",
            "no files found",
            "enoent",
            "no such file",
            "commandnotfoundexception",
            "command not found",
            "is not recognized as the name of a cmdlet",
            "a parameter cannot be found that matches parameter name",
        ],
    ) || (lower.contains("cannot find path") && lower.contains("because it does not exist"))
        || (lower.contains("is not recognized") && lower.contains("the term '"))
        || has_exit_with_exit_code(&lower)
        || has_exit_code_with_value(&lower)
}

/// First `max_units` UTF-16 code units, without splitting a char.
fn utf16_prefix(text: &str, max_units: usize) -> &str {
    let mut units = 0usize;
    for (index, c) in text.char_indices() {
        let next = units + c.len_utf16();
        if next > max_units {
            return &text[..index];
        }
        units = next;
    }
    text
}

pub fn command_indicates_failure(
    exit_code: Option<i64>,
    output_indicates_failure: Option<bool>,
    output: Option<&str>,
) -> bool {
    if let Some(exit_code) = exit_code {
        return exit_code != 0;
    }
    output_indicates_failure == Some(true)
        || output.is_some_and(|text| tool_output_indicates_failure(utf16_prefix(text, 32_768)))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn mcp() -> Value {
        json!({"type": "image", "data": "AAAA", "mimeType": "image/png"})
    }

    fn claude() -> Value {
        json!({
            "type": "image",
            "source": {"type": "base64", "media_type": "image/JPEG", "data": "BBBB"}
        })
    }

    fn text() -> Value {
        json!({"type": "text", "text": "{}"})
    }

    fn json_string(value: &impl Serialize) -> String {
        serde_json::to_string(value).expect("serializes")
    }

    #[test]
    fn keeps_tool_output_images_in_order() {
        assert_eq!(
            json_string(&tool_output_images(
                &json!({"content": [text(), claude(), mcp()]})
            )),
            json_string(&json!([
                {"mimeType": "image/jpeg", "data": "BBBB"},
                {"mimeType": "image/png", "data": "AAAA"}
            ]))
        );
        let expected = json_string(&json!([{"mimeType": "image/png", "data": "AAAA"}]));
        assert_eq!(json_string(&tool_output_images(&json!([mcp()]))), expected);
        assert_eq!(json_string(&tool_output_images(&mcp())), expected);
    }

    #[test]
    fn skips_unsafe_or_non_base64_image_types() {
        let value = json!([
            {"type": "image", "data": "AAAA", "mimeType": "image/svg+xml"},
            {"type": "image", "data": "AAAA", "mimeType": "text/html"},
            {"type": "image", "source": {"type": "url", "url": "https://example.com/a.png"}}
        ]);
        assert_eq!(json_string(&tool_output_images(&value)), "[]");
    }

    #[test]
    fn caps_tool_output_images_at_eight() {
        let blocks: Vec<Value> = (0..20)
            .map(|index| {
                json!({"type": "image", "data": format!("D{index}"), "mimeType": "image/png"})
            })
            .collect();
        let images = tool_output_images(&Value::Array(blocks));
        assert_eq!(images.len(), MAX_TOOL_OUTPUT_IMAGES);
        let data: Vec<&str> = images
            .iter()
            .map(|image| image.data.as_deref().unwrap_or_default())
            .collect();
        assert_eq!(data, ["D0", "D1", "D2", "D3", "D4", "D5", "D6", "D7"]);
    }

    #[test]
    fn reads_odd_image_shapes_and_empty_values() {
        let value = json!([
            {"type": "image", "mimeType": "IMAGE/WEBP"},
            {"type": "image", "source": [1], "mimeType": "image/png"},
            {"type": "image", "source": {"type": "base64", "media_type": "image/gif"}},
            {"type": "image", "mimeType": 5},
            "x",
            null,
            [mcp()]
        ]);
        assert_eq!(
            json_string(&tool_output_images(&value)),
            json_string(&json!([
                {"mimeType": "image/webp"},
                {"mimeType": "image/png"},
                {"mimeType": "image/gif"}
            ]))
        );
        assert_eq!(
            json_string(&tool_output_images(&json!({"content": "nope"}))),
            "[]"
        );
        assert_eq!(
            json_string(&tool_output_images(&json!({
                "content": [mcp()],
                "type": "image",
                "mimeType": "image/png"
            }))),
            json_string(&json!([{"mimeType": "image/png", "data": "AAAA"}]))
        );
        assert_eq!(json_string(&tool_output_images(&Value::Null)), "[]");
    }

    #[test]
    fn picks_mcp_result_output() {
        let sc = json!({"screenshot": {"mimeType": "image/png", "width": 728, "height": 354}});
        assert_eq!(
            json_string(&mcp_tool_result_output(
                Some(&json!([text(), mcp()])),
                Some(&sc)
            )),
            json_string(&json!({
                "content": [
                    {"type": "text", "text": "{}"},
                    {"type": "image", "data": "AAAA", "mimeType": "image/png"}
                ],
                "structuredContent": {
                    "screenshot": {"mimeType": "image/png", "width": 728, "height": 354}
                }
            }))
        );
        assert_eq!(
            mcp_tool_result_output(Some(&json!([text()])), Some(&sc)),
            Some(sc.clone())
        );
        let content = json!([text()]);
        for structured in [None, Some(&json!({})), Some(&json!([])), Some(&Value::Null)] {
            assert_eq!(
                mcp_tool_result_output(Some(&content), structured),
                Some(content.clone())
            );
        }
        assert_eq!(
            mcp_tool_result_output(None, Some(&json!("s"))),
            Some(json!("s"))
        );
        assert_eq!(
            json_string(&mcp_tool_result_output(
                Some(&json!([mcp()])),
                Some(&json!(0))
            )),
            json_string(&json!({
                "content": [{"type": "image", "data": "AAAA", "mimeType": "image/png"}],
                "structuredContent": 0
            }))
        );
        assert_eq!(mcp_tool_result_output(None, None), None);
    }

    #[test]
    fn omits_image_data_for_display() {
        assert_eq!(
            json_string(&omit_tool_output_image_data(&json!([
                mcp(),
                text(),
                claude()
            ]))),
            json_string(&json!([
                {"type": "image", "mimeType": "image/png"},
                {"type": "text", "text": "{}"},
                {"type": "image", "mimeType": "image/jpeg"}
            ]))
        );
        assert_eq!(
            json_string(&omit_tool_output_image_data(&json!({
                "isError": false,
                "content": [mcp()]
            }))),
            json_string(&json!({
                "isError": false,
                "content": [{"type": "image", "mimeType": "image/png"}]
            }))
        );
        assert_eq!(
            json_string(&omit_tool_output_image_data(&claude())),
            json_string(&json!({"type": "image", "mimeType": "image/jpeg"}))
        );
        assert_eq!(omit_tool_output_image_data(&json!("plain")), json!("plain"));
    }

    #[test]
    fn detects_failure_text() {
        for text in [
            "FILE NOT FOUND",
            "No files found",
            "ENOENT",
            "No such file or directory",
            "CommandNotFoundException",
            "command not found",
            "Cannot find path 'a' because it does not exist",
            "The term 'example' is not recognized",
            "is not recognized as the name of a cmdlet",
            "A parameter cannot be found that matches parameter name",
            "<exited with exit code 2>",
            "Exited with exit code 1",
            "exit code: 127",
            "clean exit first, then ExIt CoDe: 3",
            "exit code:\t5",
            "exit code  7",
            "Exited  with exit code 9",
            "exited with exit code 0 then exit code 2",
            "ſtuff no such file",
        ] {
            assert!(
                tool_output_indicates_failure(text),
                "expected failure: {text:?}"
            );
        }
    }

    #[test]
    fn ignores_non_failure_text() {
        for text in [
            "Done",
            "exit code: 0",
            "Exited with exit code 0",
            "cannot find path",
            "is not recognized",
            "exit",
            "not found",
            "the path cannot be found",
            "exit code 12abc",
            "exit code:: 4",
            "exitcode 3",
            "exit code 05",
            "exit code 1x",
            "CANNOT BE FOUND because it does not exist",
        ] {
            assert!(
                !tool_output_indicates_failure(text),
                "expected no failure: {text:?}"
            );
        }
    }

    #[test]
    fn decides_command_failure() {
        assert!(!command_indicates_failure(Some(0), None, Some("ENOENT")));
        assert!(command_indicates_failure(Some(2), None, None));
        assert!(command_indicates_failure(None, Some(true), None));
        let long_cut = format!("{}ENOENT", "x".repeat(32_768));
        assert!(!command_indicates_failure(None, None, Some(&long_cut)));
        let long_kept = format!("{}ENOENT", "x".repeat(32_762));
        assert!(command_indicates_failure(None, None, Some(&long_kept)));
        assert!(!command_indicates_failure(None, None, None));
    }

    #[test]
    fn constants_match_node() {
        assert_eq!(MAX_TOOL_OUTPUT_IMAGE_BASE64_LENGTH, 13_981_016);
    }
}

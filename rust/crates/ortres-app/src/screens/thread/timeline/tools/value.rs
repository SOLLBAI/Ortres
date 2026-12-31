//! The words of tool results and terminal output, from `work-log/itemDetail.ts` of the web app.

use ortres_client::command_output::{normalize_terminal_output, terminal_output_plain_text};
use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value};

const MAX_DEPTH: usize = 4;
const MAX_OUTPUT_CHARS: usize = 256 * 1024;
/// `MCP_APP_OUTPUT_KEY`
const MCP_APP_KEY: &str = "t3McpApp";

/// `textFromBlocks`: the words of a tool result, or `None` for data of another shape.
fn words(value: &Value, depth: usize) -> Option<String> {
    if depth > MAX_DEPTH {
        return None;
    }
    let record = match value {
        Value::String(text) => return Some(text.clone()),
        Value::Array(blocks) => {
            let parts = blocks.iter().map(|block| words(block, depth + 1));
            let parts: Vec<String> = parts.collect::<Option<_>>()?;
            let parts: Vec<String> = parts.into_iter().filter(|part| !part.is_empty()).collect();
            return Some(parts.join("\n"));
        }
        Value::Object(record) => record,
        _ => return None,
    };
    let text = |record: &Map<String, Value>, key: &str| {
        record.get(key).and_then(Value::as_str).map(str::to_owned)
    };
    match record.get("type").and_then(Value::as_str) {
        Some("text") if record.get("text").is_some_and(Value::is_string) => {
            return text(record, "text");
        }
        Some("image") => return Some("[image]".to_owned()),
        Some("resource_link") if record.get("uri").is_some_and(Value::is_string) => {
            return text(record, "uri");
        }
        Some("resource") => {
            let resource = record.get("resource").and_then(Value::as_object);
            let said = resource.and_then(|held| text(held, "text").or_else(|| text(held, "uri")));
            if said.is_some() {
                return said;
            }
        }
        _ => {}
    }
    let mut keys = record
        .keys()
        .filter(|key| !matches!(&***key, "isError" | "is_error"));
    let content = record.get("content")?;
    match (keys.next(), keys.next(), keys.next()) {
        (Some(_), None, None) => words(content, depth + 1),
        (Some(_), Some(_), None) => {
            let structured = record.get("structuredContent")?;
            let said = words(content, depth + 1).filter(|text| !js_trim(text).is_empty());
            let blocks = content.as_array().into_iter().flatten();
            let images = blocks.filter(|block| block["type"] == "image").count();
            // Beside an image the words are only its marker, so the data is what was said.
            match json_text(structured).filter(|_| images > 0 || said.is_none()) {
                Some(data) => Some(data + &"\n[image]".repeat(images)),
                None => said,
            }
        }
        _ => None,
    }
}

/// `formatJsonValue`
fn json_text(value: &Value) -> Option<String> {
    let is_empty = match value {
        Value::Null => true,
        Value::String(text) => js_trim(text).is_empty(),
        Value::Array(items) => items.is_empty(),
        Value::Object(record) => record.is_empty(),
        _ => false,
    };
    if is_empty {
        return None;
    }
    serde_json::to_string_pretty(value).ok()
}

/// Whether reading and writing `value` again keeps each number as it was.
fn keeps_numbers(value: &Value) -> bool {
    match value {
        Value::Number(number) => {
            const SAFE: f64 = 9_007_199_254_740_991.0;
            let is_safe = |value: f64| value.fract() != 0.0 || value.abs() <= SAFE;
            number.is_i64() || number.is_u64() || number.as_f64().is_some_and(is_safe)
        }
        Value::Array(items) => items.iter().all(keeps_numbers),
        Value::Object(record) => record.values().all(keeps_numbers),
        _ => true,
    }
}

/// `prettyJsonText`: JSON, or a line of JSON each, spread over lines.
fn pretty(text: &str) -> String {
    let trimmed = js_trim(text);
    if !trimmed.starts_with(['[', '{']) {
        return text.to_owned();
    }
    let spread = |text: &str| {
        let value: Value = serde_json::from_str(text).ok()?;
        serde_json::to_string_pretty(&value)
            .ok()
            .filter(|_| keeps_numbers(&value))
    };
    if serde_json::from_str::<Value>(trimmed).is_ok() {
        return spread(trimmed).unwrap_or_else(|| text.to_owned());
    }
    let lines = trimmed.lines().filter(|line| !js_trim(line).is_empty());
    let documents: Option<Vec<String>> = lines.map(|line| spread(js_trim(line))).collect();
    documents.map_or_else(|| text.to_owned(), |documents| documents.join("\n\n"))
}

/// `formatToolValue`
pub fn tool_value(value: &Value) -> Option<String> {
    match words(value, 0) {
        Some(text) if js_trim(&text).is_empty() => None,
        Some(text) => Some(pretty(&text)),
        None => json_text(value),
    }
}

pub fn dynamic_output(output: &Value) -> Option<String> {
    let result = output
        .get("result")
        .filter(|_| output.get(MCP_APP_KEY).is_some());
    let Some(result) = result else {
        return tool_value(output);
    };
    // `mcpToolResultOutput`
    let structured = result.get("structuredContent");
    let structured = structured.filter(|value| json_text(value).is_some());
    let content = result.get("content");
    let has_image = || {
        let mut blocks = content.and_then(Value::as_array).into_iter().flatten();
        blocks.any(|block| block["type"] == "image")
    };
    match (structured, content) {
        (Some(structured), Some(content)) if has_image() => {
            tool_value(&serde_json::json!({"content": content, "structuredContent": structured}))
        }
        _ => tool_value(structured.or(content).unwrap_or(result)),
    }
}

/// What a terminal would show of `output`, without colors, and whether its start is cut.
pub fn terminal_text(output: &str) -> (String, bool) {
    let (text, is_cut) = normalize_terminal_output(output, MAX_OUTPUT_CHARS);
    (terminal_output_plain_text(&text), is_cut)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_results_of_every_shape() {
        for (value, wanted) in [
            (json!("{\"a\":1}"), Some("{\n  \"a\": 1\n}")),
            (
                json!("{\"a\":1}\n{\"b\":2}"),
                Some("{\n  \"a\": 1\n}\n\n{\n  \"b\": 2\n}"),
            ),
            // Spreading these out would change the number.
            (
                json!("{\"a\":123456789012345678901234}"),
                Some("{\"a\":123456789012345678901234}"),
            ),
            (json!("[broken"), Some("[broken")),
            (
                json!({"content": [], "structuredContent": {"a": [1]}}),
                Some("{\n  \"a\": [\n    1\n  ]\n}"),
            ),
            (
                json!({"content": "words", "structuredContent": {"a": 1}}),
                Some("words"),
            ),
            (json!({"content": "words", "isError": true}), Some("words")),
            (
                json!({"type": "resource", "resource": {"uri": "a://b"}}),
                Some("a://b"),
            ),
            (json!({"a": 1}), Some("{\n  \"a\": 1\n}")),
            (json!({}), None),
            (json!("  "), None),
            (json!(null), None),
        ] {
            assert_eq!(tool_value(&value).as_deref(), wanted, "{value}");
        }
        let pictured = json!({"content": [{"type": "image", "data": "AA==", "mimeType": "image/png"}],
            "structuredContent": {"a": 1}});
        let wanted = Some("{\n  \"a\": 1\n}\n[image]");
        assert_eq!(tool_value(&pictured).as_deref(), wanted);
        let app = json!({"t3McpApp": {}, "result": pictured});
        assert_eq!(dynamic_output(&app).as_deref(), wanted);
        let app = json!({"t3McpApp": {}, "result": {"content": "words", "structuredContent": {}}});
        assert_eq!(dynamic_output(&app).as_deref(), Some("words"));
    }

    #[test]
    fn reads_output_as_a_terminal_shows_it() {
        for (output, shown) in [
            ("a\r\nb\r\n", "a\nb\n"),
            ("1%\r2%\n\u{1b}[1mbold\u{1b}[0m", "2%\nbold"),
            ("plain", "plain"),
        ] {
            assert_eq!(terminal_text(output), (shown.to_owned(), false));
        }
        let line = "\u{1b}[31mđỏ\u{1b}[0m\n";
        let count = 1_000;
        let (text, is_cut) = terminal_text(&line.repeat(count));
        assert_eq!((text, is_cut), ("đỏ\n".repeat(count), false));
        let (text, is_cut) = terminal_text(&"0123456789\n".repeat(50_000));
        assert!(is_cut && text.len() <= MAX_OUTPUT_CHARS && text.starts_with("0123456789\n"));
    }
}

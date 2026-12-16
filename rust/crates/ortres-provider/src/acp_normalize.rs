//! ACP v2 normalizers ported from the private helpers in
//! `packages/effect-acp/src/client.ts`; the output shapes are in
//! `packages/effect-acp/src/compat.ts`.

use serde_json::{Map, Value};

fn unknown_placeholder(value: &Value) -> Value {
    let mut object = Map::new();
    object.insert("type".to_string(), Value::String("_t3_unknown".to_string()));
    object.insert(
        "originalType".to_string(),
        value.get("type").cloned().unwrap_or(Value::Null),
    );
    object.insert("raw".to_string(), value.clone());
    Value::Object(object)
}

/// `normalizeContentBlock`.
pub fn normalize_content_block(content: &Value) -> Value {
    let known = matches!(
        content.get("type").and_then(Value::as_str),
        Some("text" | "image" | "audio" | "resource_link" | "resource")
    );
    if known {
        content.clone()
    } else {
        unknown_placeholder(content)
    }
}

/// `normalizeToolCallContent`.
pub fn normalize_tool_call_content(content: &Value) -> Value {
    match content.get("type").and_then(Value::as_str) {
        Some("content") => {
            let Some(object) = content.as_object() else {
                return unknown_placeholder(content);
            };
            let inner = object.get("content").cloned().unwrap_or(Value::Null);
            let mut next = object.clone();
            next.insert("content".to_string(), normalize_content_block(&inner));
            Value::Object(next)
        }
        Some("terminal" | "diff") => content.clone(),
        _ => unknown_placeholder(content),
    }
}

fn copy_if_present(target: &mut Map<String, Value>, source: &Map<String, Value>, key: &str) {
    if let Some(value) = source.get(key) {
        target.insert(key.to_string(), value.clone());
    }
}

/// `normalizeToolCallUpdate`. `update` is a v2 `ToolCallUpdate` object.
pub fn normalize_tool_call_update(update: &Value) -> Value {
    let mut next = Map::new();
    let empty = Map::new();
    let source = update.as_object().unwrap_or(&empty);
    next.insert(
        "toolCallId".to_string(),
        source.get("toolCallId").cloned().unwrap_or(Value::Null),
    );
    for key in ["name", "title", "kind", "status"] {
        copy_if_present(&mut next, source, key);
    }
    if let Some(content) = source.get("content") {
        let value = match content {
            Value::Null => Value::Null,
            Value::Array(items) => {
                Value::Array(items.iter().map(normalize_tool_call_content).collect())
            }
            other => other.clone(),
        };
        next.insert("content".to_string(), value);
    }
    for key in ["locations", "rawInput", "rawOutput", "_meta"] {
        copy_if_present(&mut next, source, key);
    }
    Value::Object(next)
}

fn required_field(object: &Map<String, Value>, key: &str) -> Value {
    object.get(key).cloned().unwrap_or(Value::Null)
}

/// `normalizeConfigOption`. `None` for an unknown option type.
pub fn normalize_config_option(option: &Value) -> Option<Value> {
    let object = option.as_object()?;
    let kind = object.get("type").and_then(Value::as_str)?;
    let mut next = Map::new();
    match kind {
        "boolean" => {
            next.insert("type".to_string(), Value::String("boolean".to_string()));
            next.insert("id".to_string(), required_field(object, "configId"));
            next.insert("name".to_string(), required_field(object, "name"));
            next.insert(
                "currentValue".to_string(),
                required_field(object, "currentValue"),
            );
        }
        "select" => {
            next.insert("type".to_string(), Value::String("select".to_string()));
            next.insert("id".to_string(), required_field(object, "configId"));
            next.insert("name".to_string(), required_field(object, "name"));
            next.insert(
                "currentValue".to_string(),
                required_field(object, "currentValue"),
            );
            next.insert("options".to_string(), required_field(object, "options"));
        }
        _ => return None,
    }
    for key in ["description", "category", "_meta"] {
        copy_if_present(&mut next, object, key);
    }
    Some(Value::Object(next))
}

/// `normalizeConfigOptions`. `None` when `options` is `None` (the key was absent).
pub fn normalize_config_options(options: Option<&Value>) -> Option<Vec<Value>> {
    let options = options?;
    let Value::Array(items) = options else {
        return Some(Vec::new());
    };
    Some(items.iter().filter_map(normalize_config_option).collect())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn compact(value: &Value) -> String {
        serde_json::to_string(value).unwrap()
    }

    #[test]
    fn normalizes_content_blocks() {
        let cases = [
            (
                json!({"type": "text", "text": "hi", "annotations": {"a": 1}}),
                r#"{"type":"text","text":"hi","annotations":{"a":1}}"#,
            ),
            (
                json!({"type": "image", "data": "AA", "mimeType": "image/png"}),
                r#"{"type":"image","data":"AA","mimeType":"image/png"}"#,
            ),
            (
                json!({"type": "widget", "foo": 1}),
                r#"{"type":"_t3_unknown","originalType":"widget","raw":{"type":"widget","foo":1}}"#,
            ),
            (
                json!({"type": "resource", "resource": {"uri": "x", "text": "t"}}),
                r#"{"type":"resource","resource":{"uri":"x","text":"t"}}"#,
            ),
        ];
        for (input, expected) in cases {
            assert_eq!(compact(&normalize_content_block(&input)), expected);
        }
    }

    #[test]
    fn normalizes_tool_call_content() {
        let cases = [
            (
                json!({"type": "content", "content": {"type": "chart", "x": 1}, "_meta": {"m": 1}}),
                r#"{"type":"content","content":{"type":"_t3_unknown","originalType":"chart","raw":{"type":"chart","x":1}},"_meta":{"m":1}}"#,
            ),
            (
                json!({"type": "content", "content": {"type": "text", "text": "t"}}),
                r#"{"type":"content","content":{"type":"text","text":"t"}}"#,
            ),
            (
                json!({"type": "terminal", "terminalId": "t1"}),
                r#"{"type":"terminal","terminalId":"t1"}"#,
            ),
            (
                json!({"type": "diff", "path": "a", "newText": "n"}),
                r#"{"type":"diff","path":"a","newText":"n"}"#,
            ),
            (
                json!({"type": "bogus", "z": 2}),
                r#"{"type":"_t3_unknown","originalType":"bogus","raw":{"type":"bogus","z":2}}"#,
            ),
        ];
        for (input, expected) in cases {
            assert_eq!(compact(&normalize_tool_call_content(&input)), expected);
        }
    }

    #[test]
    fn normalizes_tool_call_updates_in_contract_order() {
        let input = json!({
            "_meta": {"k": 1},
            "rawOutput": {"o": 1},
            "rawInput": null,
            "locations": [{"path": "a"}],
            "content": [
                {"type": "content", "content": {"type": "blob"}},
                {"type": "x"}
            ],
            "status": "completed",
            "kind": "edit",
            "title": null,
            "name": "n",
            "toolCallId": "c1",
            "extra": 5
        });
        assert_eq!(
            compact(&normalize_tool_call_update(&input)),
            r#"{"toolCallId":"c1","name":"n","title":null,"kind":"edit","status":"completed","content":[{"type":"content","content":{"type":"_t3_unknown","originalType":"blob","raw":{"type":"blob"}}},{"type":"_t3_unknown","originalType":"x","raw":{"type":"x"}}],"locations":[{"path":"a"}],"rawInput":null,"rawOutput":{"o":1},"_meta":{"k":1}}"#
        );
        assert_eq!(
            compact(&normalize_tool_call_update(
                &json!({"toolCallId": "c2", "content": null})
            )),
            r#"{"toolCallId":"c2","content":null}"#
        );
        assert_eq!(
            compact(&normalize_tool_call_update(&json!({"toolCallId": "c3"}))),
            r#"{"toolCallId":"c3"}"#
        );
    }

    #[test]
    fn normalizes_config_options_and_drops_unknown_types() {
        let options = json!([
            {"type": "boolean", "configId": "fast", "name": "Fast", "currentValue": true, "_meta": {"a": 1}, "category": "other", "description": "d"},
            {"type": "select", "configId": "model", "name": "Model", "currentValue": "m1", "options": [{"value": "m1", "name": "M1"}], "category": "model"},
            {"type": "slider", "configId": "x", "name": "X"},
            {"name": "N", "type": "select", "currentValue": "a", "configId": "y", "options": [], "description": null, "extra": 1}
        ]);
        assert_eq!(
            compact(&Value::Array(
                normalize_config_options(Some(&options)).unwrap()
            )),
            r#"[{"type":"boolean","id":"fast","name":"Fast","currentValue":true,"description":"d","category":"other","_meta":{"a":1}},{"type":"select","id":"model","name":"Model","currentValue":"m1","options":[{"value":"m1","name":"M1"}],"category":"model"},{"type":"select","id":"y","name":"N","currentValue":"a","options":[],"description":null}]"#
        );
        assert_eq!(normalize_config_options(None), None);
        assert_eq!(normalize_config_options(Some(&json!([]))), Some(Vec::new()));
    }
}

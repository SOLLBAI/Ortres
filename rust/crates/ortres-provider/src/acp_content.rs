use serde_json::{Map, Value};

use crate::tool_activity::js_trim;

pub const MAX_ACP_CONTENT_TEXT_LENGTH: usize = 65_536;

/// Number of UTF-16 code units in `value` (JavaScript's `.length`).
pub fn utf16_len(value: &str) -> usize {
    value.encode_utf16().count()
}

/// JavaScript's `value.slice(0, max)`, cut back to a character boundary (see Rules).
pub fn utf16_prefix(value: &str, max: usize) -> &str {
    let mut units = 0usize;
    let mut end = 0usize;
    for (index, character) in value.char_indices() {
        let width = character.len_utf16();
        if units + width > max {
            break;
        }
        units += width;
        end = index + character.len_utf8();
    }
    &value[..end]
}

/// `boundedContentMetadata`: `value` is the field as sent (`None` when absent).
pub fn bounded_content_metadata(value: Option<&Value>, maximum_length: usize) -> String {
    match value {
        Some(Value::String(text)) => utf16_prefix(js_trim(text), maximum_length).to_owned(),
        _ => String::new(),
    }
}

fn bounded_content_text(text: &str) -> String {
    utf16_prefix(text, MAX_ACP_CONTENT_TEXT_LENGTH).to_owned()
}

fn bounded_content_uri(value: Option<&Value>) -> String {
    let uri = bounded_content_metadata(value, 4_096);
    if uri.to_lowercase().starts_with("data:") {
        String::new()
    } else {
        uri
    }
}

fn string_field<'a>(object: &'a Value, key: &str) -> &'a str {
    object.get(key).and_then(Value::as_str).unwrap_or("")
}

pub fn acp_content_block_display_text(content: &Value) -> Option<String> {
    match content.get("type").and_then(Value::as_str)? {
        "text" => Some(bounded_content_text(string_field(content, "text"))),
        "resource_link" => {
            let title = bounded_content_metadata(content.get("title"), 512);
            let name = bounded_content_metadata(content.get("name"), 512);
            let label = if !title.is_empty() {
                title
            } else if !name.is_empty() {
                name
            } else {
                "resource".to_owned()
            };
            let description = bounded_content_metadata(content.get("description"), 2_048);
            let uri = bounded_content_uri(content.get("uri"));
            let mut out = if description.is_empty() {
                label
            } else {
                format!("{label}: {description}")
            };
            if !uri.is_empty() {
                out.push('\n');
                out.push_str(&uri);
            }
            Some(out)
        }
        "resource" => {
            let resource = content.get("resource").unwrap_or(&Value::Null);
            let has_text = resource
                .as_object()
                .is_some_and(|object| object.contains_key("text"));
            if has_text {
                return Some(bounded_content_text(string_field(resource, "text")));
            }
            let mime_type = bounded_content_metadata(resource.get("mimeType"), 256);
            let uri = bounded_content_uri(resource.get("uri"));
            let mut out = String::from("[ACP binary resource");
            if !mime_type.is_empty() {
                out.push_str(" (");
                out.push_str(&mime_type);
                out.push(')');
            }
            if !uri.is_empty() {
                out.push_str(": ");
                out.push_str(&uri);
            }
            out.push(']');
            Some(out)
        }
        "image" => {
            let mime_type = match bounded_content_metadata(content.get("mimeType"), 256) {
                mime_type if mime_type.is_empty() => "unknown type".to_owned(),
                mime_type => mime_type,
            };
            let uri = bounded_content_uri(content.get("uri"));
            let mut out = format!("[ACP image ({mime_type})");
            if !uri.is_empty() {
                out.push_str(": ");
                out.push_str(&uri);
            }
            out.push(']');
            Some(out)
        }
        "audio" => {
            let mime_type = match bounded_content_metadata(content.get("mimeType"), 256) {
                mime_type if mime_type.is_empty() => "unknown type".to_owned(),
                mime_type => mime_type,
            };
            Some(format!("[ACP audio ({mime_type})]"))
        }
        "_t3_unknown" => {
            let original = match bounded_content_metadata(content.get("originalType"), 128) {
                original if original.is_empty() => "unknown".to_owned(),
                original => original,
            };
            Some(format!("[Unsupported ACP content: {original}]"))
        }
        _ => None,
    }
}

fn text_content(text: String) -> Value {
    let mut inner = Map::new();
    inner.insert("type".to_owned(), Value::String("text".to_owned()));
    inner.insert("text".to_owned(), Value::String(text));
    let mut outer = Map::new();
    outer.insert("type".to_owned(), Value::String("content".to_owned()));
    outer.insert("content".to_owned(), Value::Object(inner));
    Value::Object(outer)
}

pub fn sanitize_acp_tool_call_content(content: &[Value]) -> Vec<Value> {
    content
        .iter()
        .map(|entry| match entry.get("type").and_then(Value::as_str) {
            Some("content") => {
                let display = entry
                    .get("content")
                    .and_then(acp_content_block_display_text)
                    .unwrap_or_default();
                text_content(display)
            }
            Some("diff") => {
                let mut out = Map::new();
                out.insert("type".to_owned(), Value::String("diff".to_owned()));
                let object = entry.as_object();
                let has_key = |key: &str| object.is_some_and(|map| map.contains_key(key));
                if has_key("changes") {
                    out.insert(
                        "changes".to_owned(),
                        entry.get("changes").cloned().unwrap_or(Value::Null),
                    );
                    if has_key("patch") {
                        out.insert(
                            "patch".to_owned(),
                            entry.get("patch").cloned().unwrap_or(Value::Null),
                        );
                    }
                } else {
                    for key in ["path", "oldText", "newText"] {
                        if has_key(key) {
                            out.insert(
                                key.to_owned(),
                                entry.get(key).cloned().unwrap_or(Value::Null),
                            );
                        }
                    }
                }
                Value::Object(out)
            }
            Some("terminal") => {
                let mut out = Map::new();
                out.insert("type".to_owned(), Value::String("terminal".to_owned()));
                out.insert(
                    "terminalId".to_owned(),
                    entry.get("terminalId").cloned().unwrap_or(Value::Null),
                );
                Value::Object(out)
            }
            Some("_t3_unknown") => {
                let original = match bounded_content_metadata(entry.get("originalType"), 128) {
                    original if original.is_empty() => "unknown".to_owned(),
                    original => original,
                };
                let mut out = Map::new();
                out.insert("type".to_owned(), Value::String("_t3_unknown".to_owned()));
                out.insert("originalType".to_owned(), Value::String(original));
                out.insert("raw".to_owned(), Value::Null);
                Value::Object(out)
            }
            _ => entry.clone(),
        })
        .collect()
}

pub fn session_update_is_replay(params: &Value) -> bool {
    params
        .get("_meta")
        .and_then(Value::as_object)
        .and_then(|meta| meta.get("isReplay"))
        .and_then(Value::as_bool)
        == Some(true)
}

pub fn session_update_counts_as_load_replay_activity(
    params: &Value,
    gated_session_id: Option<&str>,
) -> bool {
    if let Some(gated_session_id) = gated_session_id
        && params.get("sessionId").and_then(Value::as_str) != Some(gated_session_id)
    {
        return false;
    }
    if session_update_is_replay(params) {
        return true;
    }
    let Some(update) = params.get("update") else {
        return false;
    };
    let Some(session_update) = update.get("sessionUpdate").and_then(Value::as_str) else {
        return false;
    };
    match session_update {
        "agent_message_chunk" | "agent_thought_chunk" => update
            .get("content")
            .and_then(acp_content_block_display_text)
            .is_some_and(|text| !text.is_empty()),
        "agent_message" | "agent_thought" => update
            .get("content")
            .and_then(Value::as_array)
            .is_some_and(|contents| {
                contents.iter().any(|content| {
                    acp_content_block_display_text(content).is_some_and(|text| !text.is_empty())
                })
            }),
        "tool_call"
        | "tool_call_update"
        | "plan"
        | "plan_update"
        | "plan_removed"
        | "available_commands_update"
        | "current_mode_update"
        | "config_option_update"
        | "session_info_update"
        | "usage_update"
        | "compaction_update"
        | "compaction_summary_chunk" => true,
        _ => false,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn display(content: Value) -> Option<String> {
        acp_content_block_display_text(&content)
    }

    #[test]
    fn renders_content_blocks_as_display_text() {
        let cases = [
            (json!({"type":"text","text":"hello"}), Some("hello")),
            (
                json!({"type":"resource_link","name":" spec.md ","uri":" file:///a/spec.md ","description":"  "}),
                Some("spec.md\nfile:///a/spec.md"),
            ),
            (
                json!({"type":"resource_link","title":"Spec","name":"n","description":" The spec ","uri":"DATA:text/plain,abc"}),
                Some("Spec: The spec"),
            ),
            (
                json!({"type":"resource_link","title":" ","name":"","uri":"https://x"}),
                Some("resource\nhttps://x"),
            ),
            (
                json!({"type":"resource","resource":{"text":"inner","uri":"file:///a"}}),
                Some("inner"),
            ),
            (
                json!({"type":"resource","resource":{"blob":"AAA","mimeType":"application/octet-stream","uri":"file:///workspace/archive.bin"}}),
                Some(
                    "[ACP binary resource (application/octet-stream): file:///workspace/archive.bin]",
                ),
            ),
            (
                json!({"type":"resource","resource":{"blob":"AAA","uri":"data:x"}}),
                Some("[ACP binary resource]"),
            ),
            (
                json!({"type":"image","data":"AAA","mimeType":"image/png","uri":"file:///workspace/image.png"}),
                Some("[ACP image (image/png): file:///workspace/image.png]"),
            ),
            (
                json!({"type":"image","data":"AAA","mimeType":" ","uri":null}),
                Some("[ACP image (unknown type)]"),
            ),
            (
                json!({"type":"audio","data":"AAA","mimeType":"audio/wav"}),
                Some("[ACP audio (audio/wav)]"),
            ),
            (
                json!({"type":"audio","data":"AAA"}),
                Some("[ACP audio (unknown type)]"),
            ),
            (
                json!({"type":"_t3_unknown","originalType":"chart","raw":{}}),
                Some("[Unsupported ACP content: chart]"),
            ),
            (
                json!({"type":"_t3_unknown","originalType":"  ","raw":{}}),
                Some("[Unsupported ACP content: unknown]"),
            ),
            (json!({"type":"video"}), None),
        ];
        for (content, expected) in cases {
            assert_eq!(display(content.clone()).as_deref(), expected, "{content}");
        }
    }

    #[test]
    fn bounds_display_text_in_utf16_units() {
        let long_text = display(json!({"type":"text","text":"a".repeat(70000)})).unwrap();
        assert_eq!(utf16_len(&long_text), 65536);

        let long_link = display(json!({
            "type":"resource_link",
            "name":"x".repeat(600),
            "description":"",
            "uri":""
        }))
        .unwrap();
        assert_eq!(utf16_len(&long_link), 512);

        let unknown = display(json!({
            "type":"_t3_unknown",
            "originalType":"y".repeat(200),
            "raw":{}
        }))
        .unwrap();
        assert_eq!(utf16_len(&unknown), 155);

        let combined = display(json!({
            "type":"resource_link",
            "name":"x",
            "description":"d".repeat(3000),
            "uri":"u".repeat(5000)
        }))
        .unwrap();
        assert_eq!(utf16_len(&combined), 6148);
    }

    #[test]
    fn drops_a_surrogate_pair_split_by_the_bound() {
        let name = format!("{}😀b", "a".repeat(511));
        assert_eq!(
            display(json!({"type":"resource_link","name":name,"uri":""})),
            Some("a".repeat(511))
        );
    }

    #[test]
    fn sanitizes_tool_call_content() {
        let content = vec![
            json!({"content":{"type":"image","data":"AAA","mimeType":"image/png"},"type":"content"}),
            json!({"type":"content","content":{"text":"t","type":"text","annotations":{"a":1}}}),
            json!({"type":"diff","path":"a.ts","newText":"new","oldText":null,"_meta":{"x":1}}),
            json!({"type":"diff","path":"b.ts","newText":"n"}),
            json!({"type":"diff","changes":[{"path":"c"}],"patch":"@@","_meta":{}}),
            json!({"type":"diff","changes":[]}),
            json!({"type":"terminal","terminalId":"t1","_meta":{}}),
            json!({"type":"_t3_unknown","originalType":" widget ","raw":{"secret":1}}),
            json!({"type":"_t3_unknown","originalType":"","raw":{}}),
        ];
        assert_eq!(
            serde_json::to_string(&sanitize_acp_tool_call_content(&content)).unwrap(),
            r#"[{"type":"content","content":{"type":"text","text":"[ACP image (image/png)]"}},{"type":"content","content":{"type":"text","text":"t"}},{"type":"diff","path":"a.ts","oldText":null,"newText":"new"},{"type":"diff","path":"b.ts","newText":"n"},{"type":"diff","changes":[{"path":"c"}],"patch":"@@"},{"type":"diff","changes":[]},{"type":"terminal","terminalId":"t1"},{"type":"_t3_unknown","originalType":"widget","raw":null},{"type":"_t3_unknown","originalType":"unknown","raw":null}]"#
        );
    }

    #[test]
    fn reads_the_replay_flag() {
        assert!(session_update_is_replay(
            &json!({"_meta":{"isReplay":true},"sessionId":"s1","update":{}})
        ));
        assert!(!session_update_is_replay(
            &json!({"_meta":{"isReplay":"true"},"sessionId":"s1","update":{}})
        ));
        assert!(!session_update_is_replay(
            &json!({"sessionId":"s1","update":{}})
        ));
    }

    #[test]
    fn counts_replay_activity_from_session_updates() {
        let params = |session_id: &str, update: Value, meta: Option<Value>| {
            let mut object = Map::new();
            object.insert("sessionId".to_owned(), Value::String(session_id.to_owned()));
            object.insert("update".to_owned(), update);
            if let Some(meta) = meta {
                object.insert("_meta".to_owned(), meta);
            }
            Value::Object(object)
        };
        let counts = |params: &Value, gated: Option<&str>| {
            session_update_counts_as_load_replay_activity(params, gated)
        };
        assert!(!counts(
            &params(
                "s1",
                json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":""}}),
                None
            ),
            None
        ));
        assert!(counts(
            &params(
                "s1",
                json!({"sessionUpdate":"tool_call","toolCallId":"r"}),
                Some(json!({"isReplay":true}))
            ),
            None
        ));
        let same_update =
            json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"u"}});
        assert!(!counts(
            &params("other", same_update.clone(), None),
            Some("s1")
        ));
        assert!(counts(&params("s1", same_update, None), Some("s1")));
        assert!(counts(
            &params(
                "s1",
                json!({"sessionUpdate":"agent_thought_chunk","content":{"type":"audio","data":"x"}}),
                None
            ),
            None
        ));
        assert!(counts(
            &params(
                "s1",
                json!({"sessionUpdate":"agent_message","content":[{"type":"text","text":""},{"type":"text","text":"x"}]}),
                None
            ),
            None
        ));
        assert!(!counts(
            &params(
                "s1",
                json!({"sessionUpdate":"agent_thought","content":[{"type":"text","text":""}]}),
                None
            ),
            None
        ));
        assert!(!counts(
            &params("s1", json!({"sessionUpdate":"agent_message"}), None),
            None
        ));
        assert!(counts(
            &params(
                "s1",
                json!({"sessionUpdate":"usage_update","used":1,"size":2}),
                None
            ),
            None
        ));
        assert!(counts(
            &params(
                "s1",
                json!({"sessionUpdate":"compaction_summary_chunk"}),
                None
            ),
            None
        ));
        assert!(!counts(
            &params(
                "s1",
                json!({"sessionUpdate":"notice","title":"x","severity":"info"}),
                None
            ),
            None
        ));
        assert!(!counts(
            &params(
                "s1",
                json!({"sessionUpdate":"terminal_output_chunk","terminalId":"t","data":""}),
                None
            ),
            None
        ));
        assert!(!counts(
            &params(
                "s1",
                json!({"sessionUpdate":"_t3_unknown","originalSessionUpdate":"x","raw":{}}),
                Some(json!({"isReplay":true}))
            ),
            Some("other")
        ));
    }
}

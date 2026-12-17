//! Normalize ACP `session/update` notifications (v2 and v1) into the compat shape, ported from
//! `packages/effect-acp/src/client.ts`.

use serde_json::{Map, Value};

use crate::acp_normalize::{
    normalize_config_options, normalize_content_block, normalize_tool_call_content,
    normalize_tool_call_update,
};

fn unknown_update(update: &Value) -> Value {
    let mut out = Map::new();
    out.insert(
        "sessionUpdate".to_string(),
        Value::String("_t3_unknown".to_string()),
    );
    out.insert(
        "originalSessionUpdate".to_string(),
        update.get("sessionUpdate").cloned().unwrap_or(Value::Null),
    );
    out.insert("raw".to_string(), update.clone());
    Value::Object(out)
}

/// `decodeNoticeUpdate`: `Some(<decoded notice>)` when `update` is a valid notice.
pub fn decode_notice_update(update: &Value) -> Option<Value> {
    let object = update.as_object()?;
    if object.get("sessionUpdate").and_then(Value::as_str) != Some("notice") {
        return None;
    }
    let severity = match object.get("severity")? {
        Value::String(severity) => severity.clone(),
        _ => return None,
    };
    let title = match object.get("title")? {
        Value::String(title) if !title.is_empty() => title.clone(),
        _ => return None,
    };
    let description = match object.get("description") {
        None => None,
        Some(Value::Null) => Some(Value::Null),
        Some(Value::String(description)) => Some(Value::String(description.clone())),
        Some(_) => return None,
    };
    let meta = match object.get("_meta") {
        None => None,
        Some(Value::Null) => Some(Value::Null),
        Some(Value::Object(meta)) => Some(Value::Object(meta.clone())),
        Some(_) => return None,
    };
    let mut out = Map::new();
    out.insert(
        "sessionUpdate".to_string(),
        Value::String("notice".to_string()),
    );
    out.insert("severity".to_string(), Value::String(severity));
    out.insert("title".to_string(), Value::String(title));
    if let Some(description) = description {
        out.insert("description".to_string(), description);
    }
    if let Some(meta) = meta {
        out.insert("_meta".to_string(), meta);
    }
    Some(Value::Object(out))
}

fn normalize_chunk_update(update: &Value) -> Value {
    let mut object = update.as_object().cloned().unwrap_or_default();
    let content = update.get("content").cloned().unwrap_or(Value::Null);
    object.insert("content".to_string(), normalize_content_block(&content));
    Value::Object(object)
}

fn normalize_message_update(update: &Value) -> Value {
    let mut object = update.as_object().cloned().unwrap_or_default();
    if let Some(content) = object.get("content").cloned() {
        let normalized = match content {
            Value::Null => Value::Null,
            Value::Array(items) => Value::Array(
                items
                    .iter()
                    .map(normalize_content_block)
                    .collect::<Vec<Value>>(),
            ),
            other => other,
        };
        object.insert("content".to_string(), normalized);
    }
    Value::Object(object)
}

fn normalize_available_commands_update(update: &Value) -> Value {
    let mut object = update.as_object().cloned().unwrap_or_default();
    let commands = update
        .get("availableCommands")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mapped: Vec<Value> = commands
        .iter()
        .map(|command| {
            let Some(command_object) = command.as_object() else {
                return command.clone();
            };
            let mut normalized = command_object.clone();
            let is_text = normalized
                .get("input")
                .and_then(Value::as_object)
                .is_some_and(|input| input.get("type").and_then(Value::as_str) == Some("text"));
            let input = if is_text {
                command.get("input").cloned().unwrap_or(Value::Null)
            } else {
                Value::Null
            };
            normalized.insert("input".to_string(), input);
            Value::Object(normalized)
        })
        .collect();
    object.insert("availableCommands".to_string(), Value::Array(mapped));
    Value::Object(object)
}

fn normalize_v2_update(update: &Value) -> Value {
    match update.get("sessionUpdate").and_then(Value::as_str) {
        Some("user_message_chunk" | "agent_message_chunk" | "agent_thought_chunk") => {
            normalize_chunk_update(update)
        }
        Some("user_message" | "agent_message" | "agent_thought") => {
            normalize_message_update(update)
        }
        Some("tool_call_update") => {
            let mut out = Map::new();
            out.insert(
                "sessionUpdate".to_string(),
                Value::String("tool_call_update".to_string()),
            );
            if let Value::Object(rest) = normalize_tool_call_update(update) {
                for (key, value) in rest {
                    out.insert(key, value);
                }
            }
            Value::Object(out)
        }
        Some("tool_call_content_chunk") => {
            let mut out = Map::new();
            out.insert(
                "sessionUpdate".to_string(),
                Value::String("tool_call_content_chunk".to_string()),
            );
            out.insert(
                "toolCallId".to_string(),
                update.get("toolCallId").cloned().unwrap_or(Value::Null),
            );
            let content = update.get("content").cloned().unwrap_or(Value::Null);
            out.insert("content".to_string(), normalize_tool_call_content(&content));
            if let Some(meta) = update.get("_meta") {
                out.insert("_meta".to_string(), meta.clone());
            }
            Value::Object(out)
        }
        Some("config_option_update") => {
            let mut out = Map::new();
            out.insert(
                "sessionUpdate".to_string(),
                Value::String("config_option_update".to_string()),
            );
            let options = normalize_config_options(update.get("configOptions")).unwrap_or_default();
            out.insert("configOptions".to_string(), Value::Array(options));
            if let Some(meta) = update.get("_meta") {
                out.insert("_meta".to_string(), meta.clone());
            }
            Value::Object(out)
        }
        Some(
            "state_update"
            | "terminal_update"
            | "terminal_output_chunk"
            | "plan_update"
            | "plan_removed"
            | "session_info_update"
            | "usage_update"
            | "compaction_update"
            | "compaction_summary_chunk",
        ) => update.clone(),
        Some("available_commands_update") => normalize_available_commands_update(update),
        _ => match decode_notice_update(update) {
            Some(notice) => notice,
            None => unknown_update(update),
        },
    }
}

/// `normalizeSessionUpdate`. `notification` is `{"sessionId", "_meta"?, "update"}`.
pub fn normalize_session_update(notification: &Value) -> Value {
    let mut out = Map::new();
    out.insert(
        "sessionId".to_string(),
        notification
            .get("sessionId")
            .cloned()
            .unwrap_or(Value::Null),
    );
    if let Some(meta) = notification.get("_meta") {
        out.insert("_meta".to_string(), meta.clone());
    }
    let update = notification.get("update").cloned().unwrap_or(Value::Null);
    out.insert("update".to_string(), normalize_v2_update(&update));
    Value::Object(out)
}

fn replace_update(notification: &Value, update: Value) -> Value {
    let mut object = notification.as_object().cloned().unwrap_or_default();
    object.insert("update".to_string(), update);
    Value::Object(object)
}

fn normalize_v1_available_commands(update: &Value) -> Value {
    let mut object = update.as_object().cloned().unwrap_or_default();
    let commands = update
        .get("availableCommands")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mapped: Vec<Value> = commands
        .iter()
        .map(|command| {
            let Some(command_object) = command.as_object() else {
                return command.clone();
            };
            let input = command_object.get("input").cloned();
            let mut normalized = command_object.clone();
            normalized.shift_remove("input");
            if let Some(input) = input
                && !input.is_null()
            {
                let hint = input.get("hint").cloned().unwrap_or(Value::Null);
                let mut text_input = Map::new();
                text_input.insert("type".to_string(), Value::String("text".to_string()));
                text_input.insert("hint".to_string(), hint);
                normalized.insert("input".to_string(), Value::Object(text_input));
            }
            Value::Object(normalized)
        })
        .collect();
    object.insert("availableCommands".to_string(), Value::Array(mapped));
    Value::Object(object)
}

/// `normalizeV1SessionUpdate`.
pub fn normalize_v1_session_update(notification: &Value) -> Value {
    let update = notification.get("update").cloned().unwrap_or(Value::Null);
    let kind = update.get("sessionUpdate").and_then(Value::as_str);
    if kind == Some("notice") {
        let replacement = decode_notice_update(&update).unwrap_or_else(|| unknown_update(&update));
        return replace_update(notification, replacement);
    }
    if matches!(kind, Some("tool_call" | "tool_call_update"))
        && update.get("name") == Some(&Value::Null)
        && let Some(mut update_object) = update.as_object().cloned()
    {
        update_object.shift_remove("name");
        return replace_update(notification, Value::Object(update_object));
    }
    if kind != Some("available_commands_update") {
        return notification.clone();
    }
    replace_update(notification, normalize_v1_available_commands(&update))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::from_str;

    #[test]
    fn normalizes_v2_session_updates() {
        let cases: &[(&str, &str)] = &[
            (
                r#"{"sessionId":"s1","_meta":{"z":1},"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"video","u":1},"messageId":"m1"}}"#,
                r#"{"sessionId":"s1","_meta":{"z":1},"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"_t3_unknown","originalType":"video","raw":{"type":"video","u":1}},"messageId":"m1"}}"#,
            ),
            (
                r#"{"sessionId":"s1","update":{"sessionUpdate":"agent_message","content":[{"type":"text","text":"a"},{"type":"gif"}],"messageId":"m2"}}"#,
                r#"{"sessionId":"s1","update":{"sessionUpdate":"agent_message","content":[{"type":"text","text":"a"},{"type":"_t3_unknown","originalType":"gif","raw":{"type":"gif"}}],"messageId":"m2"}}"#,
            ),
            (
                r#"{"sessionId":"s1","update":{"sessionUpdate":"user_message","content":null}}"#,
                r#"{"sessionId":"s1","update":{"sessionUpdate":"user_message","content":null}}"#,
            ),
            (
                r#"{"sessionId":"s1","update":{"sessionUpdate":"agent_thought"}}"#,
                r#"{"sessionId":"s1","update":{"sessionUpdate":"agent_thought"}}"#,
            ),
            (
                r#"{"sessionId":"s1","update":{"sessionUpdate":"tool_call_update","toolCallId":"t1","status":"in_progress","title":"T","extra":1,"_meta":{"a":1}}}"#,
                r#"{"sessionId":"s1","update":{"sessionUpdate":"tool_call_update","toolCallId":"t1","title":"T","status":"in_progress","_meta":{"a":1}}}"#,
            ),
            (
                r#"{"sessionId":"s1","update":{"sessionUpdate":"tool_call_content_chunk","toolCallId":"t1","content":{"type":"content","content":{"type":"text","text":"o"}},"_meta":{"q":2},"junk":3}}"#,
                r#"{"sessionId":"s1","update":{"sessionUpdate":"tool_call_content_chunk","toolCallId":"t1","content":{"type":"content","content":{"type":"text","text":"o"}},"_meta":{"q":2}}}"#,
            ),
            (
                r#"{"sessionId":"s1","update":{"sessionUpdate":"tool_call_content_chunk","toolCallId":"t2","content":{"type":"weird"}}}"#,
                r#"{"sessionId":"s1","update":{"sessionUpdate":"tool_call_content_chunk","toolCallId":"t2","content":{"type":"_t3_unknown","originalType":"weird","raw":{"type":"weird"}}}}"#,
            ),
            (
                r#"{"sessionId":"s1","update":{"sessionUpdate":"config_option_update","configOptions":[{"type":"boolean","configId":"f","name":"F","currentValue":false},{"type":"range","configId":"r","name":"R"}]}}"#,
                r#"{"sessionId":"s1","update":{"sessionUpdate":"config_option_update","configOptions":[{"type":"boolean","id":"f","name":"F","currentValue":false}]}}"#,
            ),
            (
                r#"{"sessionId":"s1","update":{"sessionUpdate":"usage_update","used":5,"size":10,"extra":"kept"}}"#,
                r#"{"sessionId":"s1","update":{"sessionUpdate":"usage_update","used":5,"size":10,"extra":"kept"}}"#,
            ),
            (
                r#"{"sessionId":"s1","update":{"sessionUpdate":"available_commands_update","availableCommands":[{"name":"a","description":"A","input":{"type":"text","hint":"h"}},{"name":"b","description":"B","input":{"type":"choice","x":1}},{"name":"c","description":"C"}]}}"#,
                r#"{"sessionId":"s1","update":{"sessionUpdate":"available_commands_update","availableCommands":[{"name":"a","description":"A","input":{"type":"text","hint":"h"}},{"name":"b","description":"B","input":null},{"name":"c","description":"C","input":null}]}}"#,
            ),
            (
                r#"{"sessionId":"s1","update":{"sessionUpdate":"notice","severity":"warning","title":"Heads up","description":"d","_meta":{"m":1},"extra":1}}"#,
                r#"{"sessionId":"s1","update":{"sessionUpdate":"notice","severity":"warning","title":"Heads up","description":"d","_meta":{"m":1}}}"#,
            ),
            (
                r#"{"sessionId":"s1","update":{"_meta":{"b":2},"description":"d","title":"T","severity":"error","sessionUpdate":"notice"}}"#,
                r#"{"sessionId":"s1","update":{"sessionUpdate":"notice","severity":"error","title":"T","description":"d","_meta":{"b":2}}}"#,
            ),
            (
                r#"{"sessionId":"s1","update":{"sessionUpdate":"notice","severity":"info","title":"T","description":null,"_meta":null}}"#,
                r#"{"sessionId":"s1","update":{"sessionUpdate":"notice","severity":"info","title":"T","description":null,"_meta":null}}"#,
            ),
            (
                r#"{"sessionId":"s1","update":{"sessionUpdate":"notice","severity":"info","title":"   "}}"#,
                r#"{"sessionId":"s1","update":{"sessionUpdate":"notice","severity":"info","title":"   "}}"#,
            ),
            (
                r#"{"sessionId":"s1","update":{"sessionUpdate":"notice","severity":"info","title":""}}"#,
                r#"{"sessionId":"s1","update":{"sessionUpdate":"_t3_unknown","originalSessionUpdate":"notice","raw":{"sessionUpdate":"notice","severity":"info","title":""}}}"#,
            ),
            (
                r#"{"sessionId":"s1","update":{"sessionUpdate":"notice","title":"T"}}"#,
                r#"{"sessionId":"s1","update":{"sessionUpdate":"_t3_unknown","originalSessionUpdate":"notice","raw":{"sessionUpdate":"notice","title":"T"}}}"#,
            ),
            (
                r#"{"sessionId":"s1","update":{"sessionUpdate":"notice","severity":"info","title":"T","description":3}}"#,
                r#"{"sessionId":"s1","update":{"sessionUpdate":"_t3_unknown","originalSessionUpdate":"notice","raw":{"sessionUpdate":"notice","severity":"info","title":"T","description":3}}}"#,
            ),
            (
                r#"{"sessionId":"s1","update":{"sessionUpdate":"notice","severity":"info","title":"T","_meta":[1]}}"#,
                r#"{"sessionId":"s1","update":{"sessionUpdate":"_t3_unknown","originalSessionUpdate":"notice","raw":{"sessionUpdate":"notice","severity":"info","title":"T","_meta":[1]}}}"#,
            ),
            (
                r#"{"sessionId":"s1","update":{"sessionUpdate":"timeline_update","entries":[]}}"#,
                r#"{"sessionId":"s1","update":{"sessionUpdate":"_t3_unknown","originalSessionUpdate":"timeline_update","raw":{"sessionUpdate":"timeline_update","entries":[]}}}"#,
            ),
            (
                r#"{"sessionId":"s1","update":{"sessionUpdate":"tool_call","toolCallId":"t9","title":"x"}}"#,
                r#"{"sessionId":"s1","update":{"sessionUpdate":"_t3_unknown","originalSessionUpdate":"tool_call","raw":{"sessionUpdate":"tool_call","toolCallId":"t9","title":"x"}}}"#,
            ),
        ];
        for (input, expected) in cases {
            let result = normalize_session_update(&from_str(input).unwrap());
            assert_eq!(
                serde_json::to_string(&result).unwrap(),
                *expected,
                "input {input}"
            );
        }
    }

    #[test]
    fn normalizes_v1_session_updates() {
        let cases: &[(&str, &str)] = &[
            (
                r#"{"sessionId":"s1","update":{"sessionUpdate":"notice","severity":"warning","title":"Hi","extra":2}}"#,
                r#"{"sessionId":"s1","update":{"sessionUpdate":"notice","severity":"warning","title":"Hi"}}"#,
            ),
            (
                r#"{"sessionId":"s1","update":{"sessionUpdate":"notice","severity":"warning","title":""}}"#,
                r#"{"sessionId":"s1","update":{"sessionUpdate":"_t3_unknown","originalSessionUpdate":"notice","raw":{"sessionUpdate":"notice","severity":"warning","title":""}}}"#,
            ),
            (
                r#"{"sessionId":"s1","_meta":{"a":1},"update":{"sessionUpdate":"tool_call","toolCallId":"t1","name":null,"title":"T"}}"#,
                r#"{"sessionId":"s1","_meta":{"a":1},"update":{"sessionUpdate":"tool_call","toolCallId":"t1","title":"T"}}"#,
            ),
            (
                r#"{"sessionId":"s1","update":{"sessionUpdate":"tool_call_update","toolCallId":"t1","name":"n"}}"#,
                r#"{"sessionId":"s1","update":{"sessionUpdate":"tool_call_update","toolCallId":"t1","name":"n"}}"#,
            ),
            (
                r#"{"sessionId":"s1","update":{"sessionUpdate":"available_commands_update","availableCommands":[{"name":"a","description":"A","input":{"hint":"h","extra":1}},{"name":"b","description":"B","input":null},{"name":"c","description":"C"}]}}"#,
                r#"{"sessionId":"s1","update":{"sessionUpdate":"available_commands_update","availableCommands":[{"name":"a","description":"A","input":{"type":"text","hint":"h"}},{"name":"b","description":"B"},{"name":"c","description":"C"}]}}"#,
            ),
            (
                r#"{"sessionId":"s1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"video"}}}"#,
                r#"{"sessionId":"s1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"video"}}}"#,
            ),
            (
                r#"{"sessionId":"s1","update":{"sessionUpdate":"current_mode_update","currentModeId":"x"}}"#,
                r#"{"sessionId":"s1","update":{"sessionUpdate":"current_mode_update","currentModeId":"x"}}"#,
            ),
        ];
        for (input, expected) in cases {
            let result = normalize_v1_session_update(&from_str(input).unwrap());
            assert_eq!(
                serde_json::to_string(&result).unwrap(),
                *expected,
                "input {input}"
            );
        }
    }
}

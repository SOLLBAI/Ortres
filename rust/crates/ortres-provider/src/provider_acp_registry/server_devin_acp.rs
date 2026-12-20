#![allow(dead_code)]
//! Port of `packages/provider-acp-registry/src/server/devinAcp.ts`.

use serde_json::{Map, Value};

use crate::acp_tool_call::{AcpToolCallState, TOOL_FALLBACK_SUMMARY};
use crate::tool_activity::js_trim;

fn record(value: Option<&Value>) -> Option<&Map<String, Value>> {
    value.and_then(Value::as_object)
}

pub fn normalize_devin_session_update(notification: &Value) -> Value {
    let Some(update) = notification.get("update").and_then(Value::as_object) else {
        return notification.clone();
    };
    let meta = record(update.get("_meta"));
    let parent_agent_id = record(meta.and_then(|meta| meta.get("cognition.ai/subagent_context")))
        .and_then(|context| context.get("parentAgentId"))
        .and_then(Value::as_str);
    let mut routed = notification.clone();
    if let Some(parent_agent_id) = parent_agent_id
        && parent_agent_id != "root"
        && let Some(routed_object) = routed.as_object_mut()
    {
        routed_object.insert(
            "sessionId".to_owned(),
            Value::String(parent_agent_id.to_owned()),
        );
    }
    let message_id = meta
        .and_then(|meta| meta.get("cognition.ai/streamingMessageId"))
        .and_then(Value::as_str);
    let session_update = update.get("sessionUpdate").and_then(Value::as_str);
    if matches!(
        session_update,
        Some("agent_message_chunk" | "agent_thought_chunk")
    ) && let Some(message_id) = message_id
        && let Some(routed_update) = routed.get_mut("update").and_then(Value::as_object_mut)
    {
        routed_update.insert("messageId".to_owned(), Value::String(message_id.to_owned()));
    }
    routed
}

pub fn normalize_devin_tool_call(tool: &AcpToolCallState) -> AcpToolCallState {
    let name = record(tool.data.get("meta"))
        .and_then(|meta| meta.get("cognition.ai/inferenceToolName"))
        .and_then(Value::as_str);
    let should_replace_title = tool
        .title
        .as_deref()
        .is_none_or(|title| title.is_empty() || title == TOOL_FALLBACK_SUMMARY);
    if let Some(name) = name
        && should_replace_title
    {
        let mut normalized = tool.clone();
        normalized.title = Some(name.to_owned());
        return normalized;
    }
    tool.clone()
}

pub fn extract_devin_subagent_update(tool: &AcpToolCallState) -> Option<Value> {
    let meta = record(tool.data.get("meta"))?;
    let completed = record(meta.get("cognition.ai/subagent_completed"));
    let started = record(meta.get("cognition.ai/subagent_started"));
    let data = completed.or(started)?;
    let agent_id = data.get("agentId").and_then(Value::as_str)?;
    let prompt = started
        .and_then(|started| started.get("task"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let title = match started.and_then(|started| started.get("title")) {
        Some(Value::String(title)) => Value::String(title.clone()),
        _ => Value::Null,
    };
    let model = match started.and_then(|started| started.get("model")) {
        Some(Value::String(model)) => Value::String(model.clone()),
        _ => Value::Null,
    };
    let status = if completed.is_some() {
        if completed
            .and_then(|completed| completed.get("success"))
            .is_some_and(|success| success == &Value::Bool(false))
        {
            "failed"
        } else {
            "completed"
        }
    } else {
        "running"
    };
    let result = match completed.and_then(|completed| completed.get("summary")) {
        Some(Value::String(summary)) => Value::String(summary.clone()),
        _ => Value::Null,
    };
    let mut update = Map::new();
    update.insert(
        "nativeTaskId".to_owned(),
        Value::String(agent_id.to_owned()),
    );
    update.insert(
        "childSessionId".to_owned(),
        Value::String(agent_id.to_owned()),
    );
    update.insert("prompt".to_owned(), Value::String(prompt.to_owned()));
    update.insert("title".to_owned(), title);
    update.insert("model".to_owned(), model);
    update.insert("status".to_owned(), Value::String(status.to_owned()));
    update.insert("result".to_owned(), result);
    Some(Value::Object(update))
}

pub fn devin_answerable_permission_options(request: &Value) -> Vec<Value> {
    request
        .get("options")
        .and_then(Value::as_array)
        .map(|options| {
            options
                .iter()
                .filter(|option| {
                    option
                        .get("optionId")
                        .and_then(Value::as_str)
                        .map(|option_id| js_trim(option_id) != "plan_bypass")
                        .unwrap_or(true)
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    fn tool(data: Value) -> AcpToolCallState {
        AcpToolCallState {
            tool_call_id: "tool-1".to_owned(),
            kind: None,
            title: None,
            status: None,
            command: None,
            detail: None,
            data: data.as_object().cloned().unwrap_or_default(),
        }
    }

    #[test]
    fn record_rejects_null_arrays_and_primitives() {
        let notification = json!({"update": {"sessionUpdate": "agent_message_chunk", "_meta": []}});
        assert_eq!(normalize_devin_session_update(&notification), notification);
    }

    #[test]
    fn routes_non_root_subagent_updates_to_the_parent_session() {
        let notification = json!({
            "sessionId": "child",
            "update": {"_meta": {"cognition.ai/subagent_context": {"parentAgentId": "parent"}}}
        });
        let normalized = normalize_devin_session_update(&notification);
        assert_eq!(normalized["sessionId"], "parent");
        let root = json!({
            "sessionId": "child",
            "update": {"_meta": {"cognition.ai/subagent_context": {"parentAgentId": "root"}}}
        });
        assert_eq!(normalize_devin_session_update(&root)["sessionId"], "child");
    }

    #[test]
    fn adds_streaming_message_id_only_to_message_and_thought_chunks() {
        let notification = json!({
            "sessionId": "s",
            "update": {
                "sessionUpdate": "agent_message_chunk",
                "_meta": {"cognition.ai/streamingMessageId": "message-1"}
            }
        });
        assert_eq!(
            normalize_devin_session_update(&notification)["update"]["messageId"],
            "message-1"
        );
        let thought = json!({
            "update": {
                "sessionUpdate": "agent_thought_chunk",
                "_meta": {"cognition.ai/streamingMessageId": "thought-1"}
            }
        });
        assert_eq!(
            normalize_devin_session_update(&thought)["update"]["messageId"],
            "thought-1"
        );
        let other = json!({
            "update": {
                "sessionUpdate": "tool_call",
                "_meta": {"cognition.ai/streamingMessageId": "message-1"}
            }
        });
        assert!(
            normalize_devin_session_update(&other)["update"]
                .get("messageId")
                .is_none()
        );
    }

    #[test]
    fn normalize_tool_call_replaces_missing_or_placeholder_title() {
        let state = tool(json!({"meta": {"cognition.ai/inferenceToolName": "Run shell"}}));
        assert_eq!(
            normalize_devin_tool_call(&state).title.as_deref(),
            Some("Run shell")
        );
        let mut placeholder = state.clone();
        placeholder.title = Some(TOOL_FALLBACK_SUMMARY.to_owned());
        assert_eq!(
            normalize_devin_tool_call(&placeholder).title.as_deref(),
            Some("Run shell")
        );
        placeholder.title = Some("Specific title".to_owned());
        assert_eq!(
            normalize_devin_tool_call(&placeholder).title.as_deref(),
            Some("Specific title")
        );
    }

    #[test]
    fn normalize_tool_call_leaves_non_string_name_alone() {
        let state = tool(json!({"meta": {"cognition.ai/inferenceToolName": 12}}));
        assert_eq!(normalize_devin_tool_call(&state), state);
    }

    #[test]
    fn extracts_running_and_completed_subagent_updates() {
        let running = tool(json!({"meta": {
            "cognition.ai/subagent_started": {"agentId": "agent-1", "task": "Do work", "title": "Worker", "model": "m"}
        }}));
        assert_eq!(
            extract_devin_subagent_update(&running),
            Some(json!({
                "nativeTaskId": "agent-1",
                "childSessionId": "agent-1",
                "prompt": "Do work",
                "title": "Worker",
                "model": "m",
                "status": "running",
                "result": null
            }))
        );
        let completed = tool(json!({"meta": {
            "cognition.ai/subagent_started": {"agentId": "agent-1", "task": "Do work"},
            "cognition.ai/subagent_completed": {"agentId": "agent-1", "success": false, "summary": "Broke"}
        }}));
        assert_eq!(
            extract_devin_subagent_update(&completed),
            Some(json!({
                "nativeTaskId": "agent-1",
                "childSessionId": "agent-1",
                "prompt": "Do work",
                "title": null,
                "model": null,
                "status": "failed",
                "result": "Broke"
            }))
        );
        let success = tool(json!({"meta": {"cognition.ai/subagent_completed": {"agentId": "a"}}}));
        assert_eq!(
            extract_devin_subagent_update(&success).expect("completed")["status"],
            "completed"
        );
        assert_eq!(extract_devin_subagent_update(&tool(json!({}))), None);
        assert_eq!(
            extract_devin_subagent_update(&tool(
                json!({"meta": {"cognition.ai/subagent_started": {"task": "x"}}})
            )),
            None
        );
    }

    #[test]
    fn permission_options_drop_plan_bypass_after_trimming() {
        let request = json!({"options": [
            {"optionId": "allow_once"},
            {"optionId": " plan_bypass "},
            {"optionId": "reject_once"}
        ]});
        assert_eq!(
            devin_answerable_permission_options(&request),
            vec![
                json!({"optionId": "allow_once"}),
                json!({"optionId": "reject_once"})
            ]
        );
        assert_eq!(
            devin_answerable_permission_options(&json!({})),
            Vec::<Value>::new()
        );
    }
}

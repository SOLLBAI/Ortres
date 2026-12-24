#![allow(dead_code)]

//! Port of `packages/provider-acp-registry/src/server/claudeAcp.ts`. ACP values stay decoded JSON.

use serde_json::{Map, Value};

use crate::acp_tool_call::{AcpToolCallState, AcpToolCallStatus};
use crate::provider_acp::server_adapter::acp_mcp_call_launcher::acp_unfinished_stop_message;
use crate::provider_acp::server_adapter::acp_negotiated_flag::{
    AcpAdapterV2SubagentUpdate, AcpChildSessionStatus, AcpSubagentSessionEvent,
    AcpSubagentUpdateStatus,
};

/// An `optionalKey`: `None` when the key is there with another type.
fn optional_key<'a, T>(
    object: &'a Map<String, Value>,
    key: &str,
    read: impl Fn(&'a Value) -> Option<T>,
) -> Option<Option<T>> {
    match object.get(key) {
        None => Some(None),
        Some(value) => read(value).map(Some),
    }
}

/// An `optionalKey(NullOr(...))`.
fn optional_nullable_key<'a, T>(
    object: &'a Map<String, Value>,
    key: &str,
    read: impl Fn(&'a Value) -> Option<T>,
) -> Option<Option<T>> {
    match object.get(key) {
        None | Some(Value::Null) => Some(None),
        Some(value) => read(value).map(Some),
    }
}

fn required<'a>(object: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    object.get(key)?.as_str()
}

struct AgentInput<'a> {
    prompt: &'a str,
    description: Option<&'a str>,
    model: Option<&'a str>,
    run_in_background: Option<bool>,
}

fn decode_agent_input(value: &Value) -> Option<AgentInput<'_>> {
    let input = value.as_object()?;
    Some(AgentInput {
        prompt: required(input, "prompt")?,
        description: optional_key(input, "description", Value::as_str)?,
        model: optional_key(input, "model", Value::as_str)?,
        run_in_background: optional_key(input, "run_in_background", Value::as_bool)?,
    })
}

/// `claudeCode.toolResponse.isAsync`.
fn decode_async_response(value: &Value) -> Option<bool> {
    value
        .get("claudeCode")?
        .get("toolResponse")?
        .get("isAsync")?
        .as_bool()
}

fn is_agent_tool(tool: &AcpToolCallState) -> bool {
    matches!(
        tool.data.get("name").and_then(Value::as_str),
        Some("Agent" | "Task")
    )
}

fn agent_input(tool: &AcpToolCallState) -> Option<AgentInput<'_>> {
    decode_agent_input(tool.data.get("rawInput")?)
}

pub fn is_claude_provisional_subagent_tool(tool: &AcpToolCallState) -> bool {
    is_agent_tool(tool)
        && !matches!(
            tool.status,
            Some(AcpToolCallStatus::Failed | AcpToolCallStatus::Completed)
        )
        && agent_input(tool).is_none()
}

pub fn extract_claude_subagent_update(
    tool: &AcpToolCallState,
) -> Option<AcpAdapterV2SubagentUpdate> {
    if !is_agent_tool(tool) {
        return None;
    }
    let input = agent_input(tool)?;
    let background = input.run_in_background == Some(true)
        || tool.data.get("meta").and_then(decode_async_response) == Some(true);
    let status = match tool.status {
        Some(AcpToolCallStatus::Failed) => AcpSubagentUpdateStatus::Failed,
        Some(AcpToolCallStatus::Completed) if !background => AcpSubagentUpdateStatus::Completed,
        _ => AcpSubagentUpdateStatus::Running,
    };
    Some(AcpAdapterV2SubagentUpdate {
        native_task_id: tool.tool_call_id.clone(),
        child_session_id: None,
        prompt: input.prompt.to_owned(),
        title: input.description.map(str::to_owned),
        model: input.model.map(str::to_owned),
        status,
        result: None,
        suppress_normal_tool: false,
    })
}

struct ChildState<'a> {
    session_id: &'a str,
    state: &'a str,
    stop_reason: Option<&'a str>,
    error_message: Option<&'a str>,
}

fn decode_child_state(value: &Value) -> Option<ChildState<'_>> {
    let child = value.as_object()?;
    let state = child.get("state")?.as_object()?;
    Some(ChildState {
        session_id: required(child, "sessionId")?,
        state: required(state, "state")?,
        stop_reason: optional_nullable_key(state, "stopReason", Value::as_str)?,
        error_message: optional_nullable_key(state, "error", |error| {
            error.get("message")?.as_str()
        })?,
    })
}

struct Delegation<'a> {
    message_id: &'a str,
    sender_session_id: Option<&'a str>,
    /// The `text` of each `text` block.
    texts: Vec<&'a str>,
}

fn decode_delegation(value: &Value) -> Option<Delegation<'_>> {
    let delegation = value.as_object()?;
    let mut texts = Vec::new();
    for block in delegation.get("content")?.as_array()? {
        let block = block.as_object()?;
        let kind = required(block, "type")?;
        let text = optional_key(block, "text", Value::as_str)?;
        if kind == "text" {
            texts.extend(text);
        }
    }
    Some(Delegation {
        message_id: required(delegation, "messageId")?,
        sender_session_id: optional_key(delegation, "senderSessionId", Value::as_str)?,
        texts,
    })
}

// Claude's session_message id is the Agent/Task or SendMessage tool-use id.
pub fn extract_claude_subagent_session_event(
    notification: &Value,
) -> Option<AcpSubagentSessionEvent> {
    let update = notification.get("update")?;
    if update.get("sessionUpdate")?.as_str()? != "_t3_unknown" {
        return None;
    }
    let session_id = notification.get("sessionId")?.as_str()?;
    match update.get("originalSessionUpdate")?.as_str()? {
        "subagent_update" => {
            let child = decode_child_state(update.get("raw")?)?;
            let unfinished = acp_unfinished_stop_message(child.stop_reason);
            let status = if matches!(child.state, "running" | "requires_action") {
                AcpChildSessionStatus::Running
            } else if child.stop_reason == Some("error") || unfinished.is_some() {
                AcpChildSessionStatus::Failed
            } else if child.stop_reason == Some("cancelled") || child.state == "unknown" {
                AcpChildSessionStatus::Cancelled
            } else {
                AcpChildSessionStatus::Completed
            };
            Some(AcpSubagentSessionEvent::State {
                child_session_id: child.session_id.to_owned(),
                parent_session_id: session_id.to_owned(),
                status,
                result: child.error_message.or(unfinished).map(str::to_owned),
            })
        }
        "session_message" => {
            let delegation = decode_delegation(update.get("raw")?)?;
            Some(AcpSubagentSessionEvent::Delegation {
                child_session_id: session_id.to_owned(),
                parent_session_id: delegation.sender_session_id.map(str::to_owned),
                delegation_id: delegation.message_id.to_owned(),
                prompt: delegation.texts.join("\n"),
            })
        }
        _ => None,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn tool(status: Option<AcpToolCallStatus>, data: Value) -> AcpToolCallState {
        AcpToolCallState {
            tool_call_id: "tool-1".to_owned(),
            kind: None,
            title: None,
            status,
            command: None,
            detail: None,
            data: data.as_object().unwrap().clone(),
        }
    }

    #[test]
    fn an_agent_tool_without_its_input_is_provisional_until_it_ends() {
        for name in ["Agent", "Task"] {
            let pending = tool(None, json!({ "name": name }));
            assert!(is_claude_provisional_subagent_tool(&pending));
        }
        for status in [AcpToolCallStatus::Failed, AcpToolCallStatus::Completed] {
            let ended = tool(Some(status), json!({ "name": "Agent" }));
            assert!(!is_claude_provisional_subagent_tool(&ended));
        }
        let ready = tool(
            None,
            json!({ "name": "Agent", "rawInput": { "prompt": "p" } }),
        );
        assert!(!is_claude_provisional_subagent_tool(&ready));
        assert!(!is_claude_provisional_subagent_tool(&tool(
            None,
            json!({ "name": "Bash" })
        )));
    }

    #[test]
    fn reads_a_subagent_from_the_agent_tool_input() {
        let update = extract_claude_subagent_update(&tool(
            Some(AcpToolCallStatus::Completed),
            json!({
                "name": "Task",
                "rawInput": { "prompt": "p", "description": "d", "model": "m" },
            }),
        ));
        assert_eq!(
            update,
            Some(AcpAdapterV2SubagentUpdate {
                native_task_id: "tool-1".to_owned(),
                child_session_id: None,
                prompt: "p".to_owned(),
                title: Some("d".to_owned()),
                model: Some("m".to_owned()),
                status: AcpSubagentUpdateStatus::Completed,
                result: None,
                suppress_normal_tool: false,
            })
        );
    }

    #[test]
    fn a_background_subagent_keeps_running_after_its_tool_completes() {
        for data in [
            json!({ "name": "Agent", "rawInput": { "prompt": "p", "run_in_background": true } }),
            json!({
                "name": "Agent",
                "rawInput": { "prompt": "p" },
                "meta": { "claudeCode": { "toolResponse": { "isAsync": true } } },
            }),
        ] {
            let update =
                extract_claude_subagent_update(&tool(Some(AcpToolCallStatus::Completed), data));
            assert_eq!(update.unwrap().status, AcpSubagentUpdateStatus::Running);
        }
        let failed = extract_claude_subagent_update(&tool(
            Some(AcpToolCallStatus::Failed),
            json!({ "name": "Agent", "rawInput": { "prompt": "p" } }),
        ));
        assert_eq!(failed.unwrap().status, AcpSubagentUpdateStatus::Failed);
    }

    #[test]
    fn other_tools_and_undecodable_inputs_are_not_subagents() {
        for data in [
            json!({ "name": "Bash", "rawInput": { "prompt": "p" } }),
            json!({ "name": "Agent" }),
            json!({ "name": "Agent", "rawInput": { "prompt": 1 } }),
            json!({ "name": "Agent", "rawInput": { "prompt": "p", "model": null } }),
        ] {
            assert_eq!(extract_claude_subagent_update(&tool(None, data)), None);
        }
    }

    fn unknown(original: &str, raw: Value) -> Value {
        json!({
            "sessionId": "session",
            "update": {
                "sessionUpdate": "_t3_unknown",
                "originalSessionUpdate": original,
                "raw": raw,
            },
        })
    }

    fn state_event(state: Value) -> Option<(AcpChildSessionStatus, Option<String>)> {
        let notification = unknown(
            "subagent_update",
            json!({ "sessionId": "child", "state": state }),
        );
        match extract_claude_subagent_session_event(&notification)? {
            AcpSubagentSessionEvent::State {
                child_session_id,
                parent_session_id,
                status,
                result,
            } => {
                assert_eq!(child_session_id, "child");
                assert_eq!(parent_session_id, "session");
                Some((status, result))
            }
            AcpSubagentSessionEvent::Delegation { .. } => panic!("expected a state event"),
        }
    }

    #[test]
    fn maps_each_child_state() {
        use AcpChildSessionStatus::{Cancelled, Completed, Failed, Running};
        let message = |reason| acp_unfinished_stop_message(Some(reason)).map(str::to_owned);
        for (state, expected) in [
            (json!({ "state": "running" }), (Running, None)),
            (json!({ "state": "requires_action" }), (Running, None)),
            (
                json!({ "state": "idle", "stopReason": "error" }),
                (Failed, None),
            ),
            (
                json!({ "state": "idle", "stopReason": "refusal" }),
                (Failed, message("refusal")),
            ),
            (
                json!({ "state": "idle", "stopReason": "max_tokens", "error": { "message": "e" } }),
                (Failed, Some("e".to_owned())),
            ),
            (
                json!({ "state": "idle", "stopReason": "cancelled" }),
                (Cancelled, None),
            ),
            (json!({ "state": "unknown" }), (Cancelled, None)),
            (
                json!({ "state": "idle", "stopReason": null, "error": null }),
                (Completed, None),
            ),
        ] {
            assert_eq!(state_event(state), Some(expected));
        }
        assert_eq!(state_event(json!({ "state": 1 })), None);
    }

    #[test]
    fn reads_a_delegation_from_a_session_message() {
        let content = json!([
            { "type": "text", "text": "one" },
            { "type": "image" },
            { "type": "text" },
            { "type": "text", "text": "two" },
        ]);
        let notification = unknown(
            "session_message",
            json!({ "messageId": "m", "senderSessionId": "parent", "content": content }),
        );
        assert_eq!(
            extract_claude_subagent_session_event(&notification),
            Some(AcpSubagentSessionEvent::Delegation {
                child_session_id: "session".to_owned(),
                parent_session_id: Some("parent".to_owned()),
                delegation_id: "m".to_owned(),
                prompt: "one\ntwo".to_owned(),
            })
        );
        let undecodable = unknown("session_message", json!({ "messageId": "m" }));
        assert_eq!(extract_claude_subagent_session_event(&undecodable), None);
    }

    #[test]
    fn ignores_other_updates() {
        let chunk = json!({
            "sessionId": "session",
            "update": { "sessionUpdate": "agent_message_chunk" },
        });
        assert_eq!(extract_claude_subagent_session_event(&chunk), None);
        let other = unknown("plan_update", json!({}));
        assert_eq!(extract_claude_subagent_session_event(&other), None);
    }
}

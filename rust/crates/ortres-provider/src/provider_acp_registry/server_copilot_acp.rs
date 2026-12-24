#![allow(dead_code)]

//! GitHub Copilot ACP session routing, ported from
//! `packages/provider-acp-registry/src/server/copilotAcp.ts`.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use futures::FutureExt;
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::provider_acp::server_adapter::acp_runtime::{AcpNotificationHandler, AcpRuntimeRef};
use crate::provider_acp::server_adapter::{
    AcpAdapterV2ExtensionContext, AcpForegroundState, AcpForegroundWorkNotice, AcpSubagentNotice,
    AcpSubagentStatus,
};
use crate::server_acp_session_router::AcpError;

pub const COPILOT_META_KEY: &str = "github.com/copilot";
pub const COPILOT_SESSION_EVENT: &str = "github.com/copilot/sessionEvent";

/// `copilotClientCapabilitiesMeta`.
#[allow(non_upper_case_globals)]
pub static copilot_client_capabilities_meta: LazyLock<Value> = LazyLock::new(|| {
    json!({
        COPILOT_META_KEY: {
            "events": [
                "subagent.started",
                "subagent.completed",
                "subagent.failed",
                "assistant.message_delta",
                "assistant.reasoning_delta",
                "session.compaction_complete",
                "assistant.turn_start",
                "assistant.idle",
                "tool.execution_start",
            ],
        },
    })
});

/// `isAcpRequestError` over the JSON error shape (`method` string, `code` number).
pub fn is_acp_request_error(error: &Value) -> bool {
    error.as_object().is_some_and(|object| {
        object.get("_tag").and_then(Value::as_str) == Some("AcpRequestError")
            || (object.get("method").is_some_and(Value::is_string)
                && object.get("code").is_some_and(Value::is_number))
    })
}

/// `COPILOT_LOST_SESSION_MARKERS`.
pub const COPILOT_LOST_SESSION_MARKERS: [&str; 2] = [
    "session event delivery failed: session not found: ",
    "session lock unavailable during is_session_generation_current: acquisition timed out",
];

/// `isCopilotLostSessionError`.
pub fn is_copilot_lost_session_error(error: &Value) -> bool {
    let Some(object) = error.as_object() else {
        return false;
    };
    if !is_acp_request_error(error)
        || object.get("method").and_then(Value::as_str) != Some("session/prompt")
        || object.get("code").and_then(Value::as_f64) != Some(-32603.0)
    {
        return false;
    }
    let matches = |text: Option<&Value>| {
        text.and_then(Value::as_str).is_some_and(|text| {
            COPILOT_LOST_SESSION_MARKERS
                .iter()
                .any(|marker| text.contains(marker))
        })
    };
    matches(object.get("errorMessage"))
        || matches(
            object
                .get("data")
                .and_then(record)
                .and_then(|data| data.get("details")),
        )
}

/// `CopilotSessionEvent`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CopilotSessionEvent {
    pub session_id: String,
    #[serde(rename = "type")]
    pub r#type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Map<String, Value>>,
}

/// `record`.
pub fn record(value: &Value) -> Option<&Map<String, Value>> {
    value.as_object()
}

/// `childSessionId`.
pub fn child_session_id(task_tool_call_id: &str) -> String {
    format!("copilot-task:{task_tool_call_id}")
}

/// `CopilotToolIdentity`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CopilotToolIdentity {
    Mcp { server: String, tool: String },
    Search,
}

/// `COPILOT_SEARCH_TOOLS`.
pub const COPILOT_SEARCH_TOOLS: [&str; 3] = ["glob", "grep", "rg"];

/// `CopilotSessionAttribution`; `delta` is `{ kind, text, task? }` when present.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CopilotSessionAttribution {
    pub delta: Option<Value>,
    pub task_by_agent_id: HashMap<String, String>,
    pub tool_identity_by_call_id: HashMap<String, CopilotToolIdentity>,
}

/// `copilotToolIdentity`.
pub fn copilot_tool_identity(data: &Map<String, Value>) -> Option<CopilotToolIdentity> {
    let server = data
        .get("mcpServerName")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let tool = data
        .get("mcpToolName")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if !server.is_empty() && !tool.is_empty() {
        return Some(CopilotToolIdentity::Mcp { server, tool });
    }
    data.get("toolName")
        .and_then(Value::as_str)
        .filter(|tool_name| COPILOT_SEARCH_TOOLS.contains(tool_name))
        .map(|_| CopilotToolIdentity::Search)
}

/// The `{ registerExtensions, normalizeSessionUpdate }` object returned by
/// `makeCopilotSubagentRouting`.
#[derive(Debug, Default)]
pub struct CopilotSubagentRouting {
    sessions: HashMap<String, CopilotSessionAttribution>,
}

fn should_release(current: &CopilotSessionAttribution) -> bool {
    current.delta.is_none()
        && current.task_by_agent_id.is_empty()
        && current.tool_identity_by_call_id.is_empty()
}

/// `registerExtensions`; `routing` is also what normalizes the session's updates.
pub fn register_copilot_extensions(
    routing: &Arc<Mutex<CopilotSubagentRouting>>,
    context: AcpAdapterV2ExtensionContext<AcpRuntimeRef>,
) -> BoxFuture<'static, Result<(), AcpError>> {
    let routing = Arc::clone(routing);
    let runtime = Arc::clone(&context.runtime);
    let context = Arc::new(context);
    let handler: AcpNotificationHandler = Arc::new(move |params| {
        let Ok(event) = serde_json::from_value::<CopilotSessionEvent>(params) else {
            let error =
                AcpError::invalid_extension_payload(COPILOT_SESSION_EVENT, "CopilotSessionEvent");
            return std::future::ready(Err(error)).boxed();
        };
        let effect = routing
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .session_event(event);
        let context = Arc::clone(&context);
        async move {
            match effect {
                Some(CopilotSessionEffect::FinishSubagent(notice)) => {
                    (context.finish_subagent)(notice).await;
                }
                Some(CopilotSessionEffect::MarkSessionCompacted(session_id)) => {
                    (context.mark_session_compacted)(session_id).await;
                }
                Some(CopilotSessionEffect::ReportForegroundWork(notice)) => {
                    (context.report_foreground_work)(notice).await;
                }
                None => {}
            }
            Ok(())
        }
        .boxed()
    });
    async move {
        runtime
            .handle_ext_notification(COPILOT_SESSION_EVENT, handler)
            .await;
        Ok(())
    }
    .boxed()
}

/// What a session event asks of the extension context.
#[derive(Debug, Clone, PartialEq, Eq)]
enum CopilotSessionEffect {
    FinishSubagent(AcpSubagentNotice),
    MarkSessionCompacted(String),
    ReportForegroundWork(AcpForegroundWorkNotice),
}

impl CopilotSubagentRouting {
    fn session(&mut self, session_id: &str) -> &mut CopilotSessionAttribution {
        self.sessions.entry(session_id.to_owned()).or_default()
    }

    /// The handler of `registerExtensions`, up to the context call it ends in.
    fn session_event(&mut self, event: CopilotSessionEvent) -> Option<CopilotSessionEffect> {
        let data = event.data.unwrap_or_default();
        let string = |key: &str| data.get(key).and_then(Value::as_str).map(str::to_owned);
        match event.r#type.as_str() {
            "assistant.message_delta" | "assistant.reasoning_delta" => {
                let text = string("deltaContent")?;
                let current = self.session(&event.session_id);
                // Copilot 1.0.114+ names a subagent's deltas only by agentId, without
                // parentToolCallId.
                let task = string("parentToolCallId").or_else(|| {
                    current
                        .task_by_agent_id
                        .get(event.agent_id.as_deref()?)
                        .cloned()
                });
                let mut delta = json!({ "kind": event.r#type, "text": text });
                if let Some(task) = task {
                    delta["task"] = json!(task);
                }
                current.delta = Some(delta);
                None
            }
            "subagent.started" => {
                let (agent_id, tool_call_id) = (event.agent_id?, string("toolCallId")?);
                self.session(&event.session_id)
                    .task_by_agent_id
                    .insert(agent_id, tool_call_id);
                None
            }
            "tool.execution_start" => {
                let (identity, tool_call_id) =
                    (copilot_tool_identity(&data)?, string("toolCallId")?);
                self.session(&event.session_id)
                    .tool_identity_by_call_id
                    .insert(tool_call_id, identity);
                None
            }
            "subagent.completed" | "subagent.failed" => {
                if let (Some(current), Some(agent_id)) =
                    (self.sessions.get_mut(&event.session_id), &event.agent_id)
                {
                    current.task_by_agent_id.remove(agent_id);
                    if should_release(current) {
                        self.sessions.remove(&event.session_id);
                    }
                }
                // Background tasks end only here; their tool call settles at launch.
                Some(CopilotSessionEffect::FinishSubagent(AcpSubagentNotice {
                    child_session_id: child_session_id(&string("toolCallId")?),
                    session_id: event.session_id,
                    status: if event.r#type == "subagent.failed" {
                        AcpSubagentStatus::Failed
                    } else {
                        AcpSubagentStatus::Completed
                    },
                    result: string("error"),
                }))
            }
            // Copilot sends no ACP compaction_update; agentId marks a subagent's own compaction.
            // Older Copilot builds report a successful compaction without `outcome`.
            "session.compaction_complete" => {
                let applied = event.agent_id.is_none()
                    && data.get("success") == Some(&json!(true))
                    && data
                        .get("outcome")
                        .is_none_or(|outcome| outcome == "applied");
                applied.then_some(CopilotSessionEffect::MarkSessionCompacted(event.session_id))
            }
            // Copilot holds session/prompt while an attached async shell runs
            // (github/copilot-cli#5293).
            "assistant.turn_start" | "assistant.idle" => {
                if event.agent_id.is_some() || data.get("aborted") == Some(&json!(true)) {
                    return None;
                }
                Some(CopilotSessionEffect::ReportForegroundWork(
                    AcpForegroundWorkNotice {
                        session_id: event.session_id,
                        state: if event.r#type == "assistant.idle" {
                            AcpForegroundState::Idle
                        } else {
                            AcpForegroundState::Running
                        },
                    },
                ))
            }
            _ => None,
        }
    }

    /// `normalizeSessionUpdate`.
    pub fn normalize_session_update(&mut self, notification: &Value) -> Value {
        let Some(notification_object) = notification.as_object() else {
            return notification.clone();
        };
        let Some(session_id) = notification_object.get("sessionId").and_then(Value::as_str) else {
            return notification.clone();
        };
        let Some(update) = notification_object.get("update").and_then(Value::as_object) else {
            return notification.clone();
        };
        let Some(current) = self.sessions.get(session_id) else {
            return notification.clone();
        };
        let mut task: Option<String> = None;
        let mut normalized = notification.clone();
        let update_kind = update
            .get("sessionUpdate")
            .and_then(Value::as_str)
            .unwrap_or("");
        if update_kind == "agent_message_chunk" || update_kind == "agent_thought_chunk" {
            let delta = current.delta.clone();
            if let Some(current) = self.sessions.get_mut(session_id) {
                current.delta = None;
            }
            if self.sessions.get(session_id).is_some_and(should_release) {
                self.sessions.remove(session_id);
            }
            let kind = if update_kind == "agent_message_chunk" {
                "assistant.message_delta"
            } else {
                "assistant.reasoning_delta"
            };
            if let Some(delta) = delta.as_ref().and_then(Value::as_object) {
                let content = update.get("content").and_then(Value::as_object);
                if delta.get("kind").and_then(Value::as_str) == Some(kind)
                    && content
                        .and_then(|content| content.get("type"))
                        .and_then(Value::as_str)
                        == Some("text")
                    && content
                        .and_then(|content| content.get("text"))
                        .and_then(Value::as_str)
                        == delta.get("text").and_then(Value::as_str)
                {
                    task = delta
                        .get("task")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                }
            }
        } else if update_kind == "tool_call" || update_kind == "tool_call_update" {
            let agent_id = update
                .get("_meta")
                .and_then(record)
                .and_then(|meta| meta.get(COPILOT_META_KEY))
                .and_then(record)
                .and_then(|copilot| copilot.get("agentId"))
                .and_then(Value::as_str);
            task = agent_id.and_then(|agent_id| current.task_by_agent_id.get(agent_id).cloned());
            let tool_call_id = update.get("toolCallId").and_then(Value::as_str);
            let identity = tool_call_id
                .and_then(|id| current.tool_identity_by_call_id.get(id))
                .cloned();
            if let Some(identity) = identity {
                if matches!(
                    update.get("status").and_then(Value::as_str),
                    Some("completed") | Some("failed")
                ) {
                    if let (Some(current), Some(tool_call_id)) =
                        (self.sessions.get_mut(session_id), tool_call_id)
                    {
                        current.tool_identity_by_call_id.remove(tool_call_id);
                    }
                    if self.sessions.get(session_id).is_some_and(should_release) {
                        self.sessions.remove(session_id);
                    }
                }
                let mut next_update = update.clone();
                match identity {
                    CopilotToolIdentity::Search => {
                        next_update.insert("kind".to_string(), Value::String("search".to_string()));
                    }
                    CopilotToolIdentity::Mcp { server, tool } => {
                        let mut meta = next_update
                            .get("_meta")
                            .and_then(Value::as_object)
                            .cloned()
                            .unwrap_or_default();
                        meta.insert("serverId".to_string(), Value::String(server));
                        meta.insert("toolName".to_string(), Value::String(tool));
                        next_update.insert("_meta".to_string(), Value::Object(meta));
                    }
                }
                let mut next_notification = notification_object.clone();
                next_notification.insert("update".to_string(), Value::Object(next_update));
                normalized = Value::Object(next_notification);
            }
        }
        match task {
            None => normalized,
            Some(task) => {
                let mut next = normalized.as_object().cloned().unwrap_or_default();
                next.insert(
                    "sessionId".to_string(),
                    Value::String(child_session_id(&task)),
                );
                Value::Object(next)
            }
        }
    }
}

/// `makeCopilotSubagentRouting`.
pub fn make_copilot_subagent_routing() -> CopilotSubagentRouting {
    CopilotSubagentRouting::default()
}

/// `extractCopilotSubagentUpdate`.
pub fn extract_copilot_subagent_update(tool: &Value) -> Option<Value> {
    let tool_object = record(tool)?;
    let data = tool_object.get("data").and_then(record)?;
    let input = data.get("rawInput").and_then(record)?;
    let agent_type = input.get("agent_type").and_then(Value::as_str)?;
    let _ = agent_type;
    let prompt = input.get("prompt").and_then(Value::as_str)?;
    let output = data
        .get("rawOutput")
        .and_then(record)
        .and_then(|raw_output| raw_output.get("content"));
    let background = input.get("mode").and_then(Value::as_str) == Some("background");
    let tool_status = tool_object.get("status").and_then(Value::as_str);
    let status = if tool_status == Some("failed") {
        "failed"
    } else if tool_status == Some("completed") && !background {
        "completed"
    } else {
        "running"
    };
    let tool_call_id = tool_object.get("toolCallId").and_then(Value::as_str)?;
    let title = input
        .get("description")
        .and_then(Value::as_str)
        .map_or(Value::Null, |value| Value::String(value.to_string()));
    let model = input
        .get("model")
        .and_then(Value::as_str)
        .map_or(Value::Null, |value| Value::String(value.to_string()));
    let result = if status != "running" {
        output
            .and_then(Value::as_str)
            .map_or(Value::Null, |value| Value::String(value.to_string()))
    } else {
        Value::Null
    };
    Some(json!({
        "nativeTaskId": tool_call_id,
        "childSessionId": child_session_id(tool_call_id),
        "prompt": prompt,
        "title": title,
        "model": model,
        "status": status,
        "result": result,
    }))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn capabilities_meta_lists_the_copilot_session_events() {
        let meta = &copilot_client_capabilities_meta[COPILOT_META_KEY];
        let events: Vec<&str> = meta["events"]
            .as_array()
            .expect("events")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(
            events,
            vec![
                "subagent.started",
                "subagent.completed",
                "subagent.failed",
                "assistant.message_delta",
                "assistant.reasoning_delta",
                "session.compaction_complete",
                "assistant.turn_start",
                "assistant.idle",
                "tool.execution_start",
            ]
        );
    }

    #[test]
    fn recognizes_lost_session_errors_in_message_or_data_details() {
        assert!(is_copilot_lost_session_error(&json!({
            "method": "session/prompt",
            "code": -32603,
            "errorMessage": "rpc failed: session event delivery failed: session not found: abc",
        })));
        assert!(is_copilot_lost_session_error(&json!({
            "_tag": "AcpRequestError",
            "method": "session/prompt",
            "code": -32603,
            "data": {"details": "session lock unavailable during is_session_generation_current: acquisition timed out"},
        })));
        assert!(!is_copilot_lost_session_error(&json!({
            "method": "session/prompt",
            "code": -32603,
            "errorMessage": "some other failure",
        })));
        assert!(!is_copilot_lost_session_error(&json!({
            "method": "session/load",
            "code": -32603,
            "errorMessage": "session event delivery failed: session not found: abc",
        })));
        assert!(!is_copilot_lost_session_error(&json!({
            "method": "session/prompt",
            "code": -32602,
            "errorMessage": "session event delivery failed: session not found: abc",
        })));
    }

    #[test]
    fn identifies_mcp_and_search_tool_calls_and_records() {
        assert_eq!(
            copilot_tool_identity(
                &json!({"mcpServerName": " github ", "mcpToolName": " list_issues ", "toolName": "glob"})
                    .as_object()
                    .unwrap()
                    .clone()
            ),
            Some(CopilotToolIdentity::Mcp {
                server: "github".to_string(),
                tool: "list_issues".to_string(),
            })
        );
        assert_eq!(
            copilot_tool_identity(&json!({"toolName": "grep"}).as_object().unwrap().clone()),
            Some(CopilotToolIdentity::Search)
        );
        assert_eq!(
            copilot_tool_identity(&json!({"toolName": "read"}).as_object().unwrap().clone()),
            None
        );
        assert_eq!(record(&json!(["not-record"])), None);
        assert!(record(&json!({"a": 1})).is_some());
        assert_eq!(child_session_id("call-1"), "copilot-task:call-1");
    }

    #[test]
    fn turns_session_events_into_attribution_and_context_calls() {
        let mut routing = make_copilot_subagent_routing();
        let mut send = |kind: &str, agent_id: Option<&str>, data: Value| {
            let mut event = json!({ "sessionId": "root", "type": kind, "data": data });
            if let Some(agent_id) = agent_id {
                event["agentId"] = json!(agent_id);
            }
            let effect = routing.session_event(serde_json::from_value(event).unwrap());
            (effect, routing.sessions.get("root").cloned())
        };
        let foreground = |state| {
            Some(CopilotSessionEffect::ReportForegroundWork(
                AcpForegroundWorkNotice {
                    session_id: "root".to_owned(),
                    state,
                },
            ))
        };
        let compacted = Some(CopilotSessionEffect::MarkSessionCompacted(
            "root".to_owned(),
        ));

        send(
            "subagent.started",
            Some("agent-1"),
            json!({ "toolCallId": "task-1" }),
        );
        for (parent, agent_id, task) in [
            (json!({}), Some("agent-1"), Some("task-1")),
            (
                json!({ "parentToolCallId": "task-2" }),
                None,
                Some("task-2"),
            ),
            (json!({}), None, None),
        ] {
            let mut data = parent;
            data["deltaContent"] = json!("hi");
            let (_, current) = send("assistant.message_delta", agent_id, data);
            let mut delta = json!({ "kind": "assistant.message_delta", "text": "hi" });
            if let Some(task) = task {
                delta["task"] = json!(task);
            }
            assert_eq!(current.unwrap().delta, Some(delta));
        }
        let (_, current) = send(
            "tool.execution_start",
            None,
            json!({ "toolCallId": "call-1", "toolName": "rg" }),
        );
        assert_eq!(
            current.unwrap().tool_identity_by_call_id["call-1"],
            CopilotToolIdentity::Search
        );
        let (effect, current) = send(
            "subagent.failed",
            Some("agent-1"),
            json!({ "toolCallId": "task-1", "error": "boom" }),
        );
        assert_eq!(
            effect,
            Some(CopilotSessionEffect::FinishSubagent(AcpSubagentNotice {
                session_id: "root".to_owned(),
                child_session_id: "copilot-task:task-1".to_owned(),
                status: AcpSubagentStatus::Failed,
                result: Some("boom".to_owned()),
            }))
        );
        assert!(current.unwrap().task_by_agent_id.is_empty());

        for (agent_id, data, expected) in [
            (None, json!({ "success": true }), compacted.clone()),
            (
                None,
                json!({ "success": true, "outcome": "applied" }),
                compacted,
            ),
            (None, json!({ "success": true, "outcome": "skipped" }), None),
            (Some("agent-1"), json!({ "success": true }), None),
            (None, json!({ "success": false }), None),
        ] {
            let (effect, _) = send("session.compaction_complete", agent_id, data);
            assert_eq!(effect, expected);
        }
        let idle = "assistant.idle";
        let (running, _) = send("assistant.turn_start", None, json!({}));
        assert_eq!(running, foreground(AcpForegroundState::Running));
        assert_eq!(
            send(idle, None, json!({})).0,
            foreground(AcpForegroundState::Idle)
        );
        assert_eq!(send(idle, None, json!({ "aborted": true })).0, None);
        assert_eq!(send(idle, Some("agent-1"), json!({})).0, None);
    }

    #[test]
    fn routes_subagent_deltas_and_tool_identity_through_session_updates() {
        let mut routing = make_copilot_subagent_routing();
        routing.sessions.insert(
            "session-1".to_string(),
            CopilotSessionAttribution {
                delta: Some(
                    json!({"kind": "assistant.message_delta", "text": "hi", "task": "task-1"}),
                ),
                task_by_agent_id: HashMap::from([("agent-1".to_string(), "task-1".to_string())]),
                tool_identity_by_call_id: HashMap::from([(
                    "call-1".to_string(),
                    CopilotToolIdentity::Search,
                )]),
            },
        );
        let delta = routing.normalize_session_update(&json!({
            "sessionId": "session-1",
            "update": {
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": "hi"},
            },
        }));
        assert_eq!(delta["sessionId"], json!("copilot-task:task-1"));

        let mut routing = make_copilot_subagent_routing();
        routing.sessions.insert(
            "session-1".to_string(),
            CopilotSessionAttribution {
                delta: None,
                task_by_agent_id: HashMap::from([("agent-1".to_string(), "task-1".to_string())]),
                tool_identity_by_call_id: HashMap::from([(
                    "call-1".to_string(),
                    CopilotToolIdentity::Search,
                )]),
            },
        );
        let tool_call = routing.normalize_session_update(&json!({
            "sessionId": "session-1",
            "update": {
                "sessionUpdate": "tool_call",
                "toolCallId": "call-1",
                "status": "running",
                "_meta": {"github.com/copilot": {"agentId": "agent-1"}},
            },
        }));
        assert_eq!(tool_call["sessionId"], json!("copilot-task:task-1"));
        assert_eq!(tool_call["update"]["kind"], json!("search"));
        let untouched = routing.normalize_session_update(&json!({
            "sessionId": "missing",
            "update": {"sessionUpdate": "tool_call"},
        }));
        assert_eq!(untouched["sessionId"], json!("missing"));
    }

    #[test]
    fn extracts_subagent_updates_for_completed_background_failed_and_invalid_tools() {
        let completed = extract_copilot_subagent_update(&json!({
            "toolCallId": "call-1",
            "status": "completed",
            "data": {
                "rawInput": {"agent_type": "task", "prompt": "Readme check", "description": "Readme", "model": "gpt"},
                "rawOutput": {"content": "marker 4242 found"},
            },
        }))
        .expect("completed update");
        assert_eq!(
            completed,
            json!({
                "nativeTaskId": "call-1",
                "childSessionId": "copilot-task:call-1",
                "prompt": "Readme check",
                "title": "Readme",
                "model": "gpt",
                "status": "completed",
                "result": "marker 4242 found",
            })
        );
        let background = extract_copilot_subagent_update(&json!({
            "toolCallId": "call-2",
            "status": "completed",
            "data": {
                "rawInput": {"agent_type": "task", "prompt": "Run", "mode": "background"},
                "rawOutput": {"content": "out"},
            },
        }))
        .expect("background update");
        assert_eq!(background["status"], json!("running"));
        assert_eq!(background["result"], Value::Null);
        let failed = extract_copilot_subagent_update(&json!({
            "toolCallId": "call-3",
            "status": "failed",
            "data": {"rawInput": {"agent_type": "task", "prompt": "Run"}},
        }))
        .expect("failed update");
        assert_eq!(failed["status"], json!("failed"));
        assert_eq!(failed["title"], Value::Null);
        assert_eq!(failed["model"], Value::Null);
        assert_eq!(failed["result"], Value::Null);
        assert_eq!(
            extract_copilot_subagent_update(&json!({
                "toolCallId": "call-4",
                "status": "completed",
                "data": {"rawInput": {"prompt": "missing type"}},
            })),
            None
        );
    }
}

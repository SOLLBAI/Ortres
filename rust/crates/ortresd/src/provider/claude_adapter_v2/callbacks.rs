//! The SDK callbacks beside `canUseTool`: MCP elicitations, the resume dialog, and the hooks of a
//! query (`onElicitation`, `onUserDialog` and `onStop` in `ClaudeAdapterV2.ts`).

use std::sync::Arc;

use ortres_provider::claude_session::{ClaudeCallback, ClaudeCallbackRequest};
use ortres_provider::claude_session_runtime::ClaudeToolPermissionOutcome;
use ortres_provider::runtime_instructions::t3_code_device_tool_instructions_with_tool_search;
use serde_json::{Map, Value, json};

use super::query::LiveQuery;
use super::session::SessionInner;
use crate::codex_mcp_elicitation::to_mcp_elicitation_response;

pub(super) const RESUME_DIALOG: &str = "resume_return";

fn without_schema_defaults(schema: &Value) -> Value {
    let mut schema = schema.clone();
    if let Some(properties) = schema.get_mut("properties").and_then(Value::as_object_mut) {
        for field in properties.values_mut() {
            if let Some(field) = field.as_object_mut() {
                field.shift_remove("default");
            }
        }
    }
    schema
}

fn is_elicitation_value(value: &Value) -> bool {
    match value {
        Value::String(_) | Value::Number(_) | Value::Bool(_) => true,
        Value::Array(items) => items.iter().all(Value::is_string),
        Value::Null | Value::Object(_) => false,
    }
}

/// `claudeMcpElicitationAcceptance`: the card collects consent only; schema defaults must never
/// grant unseen permissions.
pub(super) fn claude_mcp_elicitation_acceptance(request: &Value) -> Option<Value> {
    let schema = request
        .get("requested_schema")
        .filter(|schema| !schema.is_null())?;
    if request["mode"] == "url" {
        return None;
    }
    let payload = json!({ "mode": "form", "requestedSchema": without_schema_defaults(schema) });
    let response = to_mcp_elicitation_response(&payload, "accept");
    // The helper leaves content out when the schema is not a form it can read.
    let content: &Map<String, Value> = response.get("content")?.as_object()?;
    (response["action"] == "accept" && content.values().all(is_elicitation_value))
        .then(|| json!({ "action": "accept", "content": content }))
}

/// What the `SubagentStart` hook answers.
pub fn subagent_start_output() -> Value {
    json!({
        "hookSpecificOutput": {
            "hookEventName": "SubagentStart",
            "additionalContext": t3_code_device_tool_instructions_with_tool_search(),
        },
    })
}

impl SessionInner {
    /// Answers a callback, or leaves it to the card it opened.
    pub(super) async fn answer_callback(
        self: &Arc<Self>,
        live: &Arc<LiveQuery>,
        call: ClaudeCallbackRequest,
    ) {
        let asked = match call.callback {
            ClaudeCallback::Hook => {
                // The goal's wake check can take a while; the messages go on meanwhile.
                let session = Arc::downgrade(self);
                let live = Arc::clone(live);
                self.spawn(async move {
                    let Some(session) = session.upgrade() else {
                        return;
                    };
                    let returned = session.run_hook(&live, &call.request).await;
                    live.answer_callback(&call.request_id, returned).await;
                });
                return;
            }
            ClaudeCallback::Elicitation => {
                let acceptance = claude_mcp_elicitation_acceptance(&call.request);
                if acceptance.is_none() {
                    tracing::warn!(
                        server_name = call.request["mcp_server_name"].as_str(),
                        mode = call.request["mode"].as_str(),
                        "Cancelled an MCP elicitation the approval card cannot answer."
                    );
                }
                self.ask(live, |runtime| {
                    runtime.handle_elicitation(&call.request_id, &call.request, acceptance)
                })
            }
            ClaudeCallback::UserDialog if call.request["dialog_kind"] != RESUME_DIALOG => {
                let cancelled = json!({ "behavior": "cancelled" });
                Some(Ok(ClaudeToolPermissionOutcome::Answer(cancelled)))
            }
            ClaudeCallback::UserDialog => {
                let adapter = &self.state.input;
                let idle_compaction = (adapter.idle_compaction)()
                    .await
                    .unwrap_or_else(|| adapter.settings.idle_compaction.clone());
                if idle_compaction == "off" {
                    let resumed = json!({ "behavior": "completed", "result": "continue" });
                    Some(Ok(ClaudeToolPermissionOutcome::Answer(resumed)))
                } else {
                    self.ask(live, |runtime| {
                        runtime.handle_resume_dialog(&call.request_id, &call.request)
                    })
                }
            }
        };
        let returned = match asked {
            None
            | Some(Ok(
                ClaudeToolPermissionOutcome::Pending { .. }
                | ClaudeToolPermissionOutcome::AwaitingTurn,
            )) => return,
            Some(Ok(ClaudeToolPermissionOutcome::Answer(answer))) => Ok(answer),
            Some(Err(error)) => Err(error.to_string()),
        };
        live.answer_callback(&call.request_id, returned).await;
    }

    async fn run_hook(&self, live: &LiveQuery, request: &Value) -> Result<Value, String> {
        match request["input"]["hook_event_name"].as_str() {
            Some("SubagentStart") => Ok(subagent_start_output()),
            // Claude Code defers its goal check only for its own background tasks, so a goal
            // re-prompts in a loop while our work that will wake this thread is still running.
            Some("Stop") => {
                if let Some(session_crons) = request["input"].get("session_crons") {
                    self.with_runtime(|runtime| {
                        runtime.set_session_crons(&live.native_thread_id, session_crons);
                    });
                }
                let goal_is_active =
                    self.with_runtime(|runtime| runtime.has_active_goal(&live.native_thread_id));
                let pending_wake = goal_is_active
                    .then(|| self.state.input.mcp_sessions.read(&live.opened_for))
                    .flatten()
                    .and_then(|session| session.has_pending_wake);
                let waits = match pending_wake {
                    Some(pending_wake) => pending_wake().await,
                    None => false,
                };
                Ok(if waits {
                    json!({ "continue": false })
                } else {
                    json!({})
                })
            }
            _ => Err(format!(
                "No hook callback found for ID: {}",
                request["callback_id"].as_str().unwrap_or_default()
            )),
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
#[path = "callbacks_tests.rs"]
mod tests;

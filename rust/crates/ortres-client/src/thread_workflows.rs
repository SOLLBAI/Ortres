//! What the thread's runs allow next, from
//! `packages/client-runtime/src/state/threadWorkflows.ts`.

use crate::composer_dispatch::is_compact_command;
use crate::store::{Row, ThreadProjection};
use serde_json::Value;

pub fn run_status(run: &Row) -> &str {
    run.str("status").unwrap_or_default()
}

pub fn is_active_run(run: &Row) -> bool {
    matches!(
        run_status(run),
        "preparing" | "starting" | "running" | "waiting"
    )
}

pub fn latest_run<'a>(runs: impl Iterator<Item = &'a Row>) -> Option<&'a Row> {
    runs.max_by_key(|run| run.get("ordinal").and_then(Value::as_i64))
}

/// `resolveActiveThreadRun`
pub fn active_run(projection: &ThreadProjection) -> Option<&Row> {
    latest_run(projection.runs.iter().filter(|run| is_active_run(run)))
}

/// `deriveThreadActivityRun`: the run whose state the thread shows. A queued run the user is
/// holding back does not count as work in progress.
pub fn activity_run(projection: &ThreadProjection) -> Option<&Row> {
    active_run(projection).or_else(|| {
        latest_run(projection.runs.iter().filter(|run| {
            !(run_status(run) == "queued" && run.get("queueHeld") == Some(&Value::Bool(true)))
                && !(run_status(run) == "cancelled" && run.str("startedAt").is_none())
        }))
    })
}

/// `resolveThreadProviderSession`
pub fn provider_session<'a>(
    projection: &'a ThreadProjection,
    active_run: Option<&Row>,
) -> Option<&'a Row> {
    let provider_thread_id = active_run
        .and_then(|run| run.str("providerThreadId"))
        .or_else(|| projection.thread.str("activeProviderThreadId"));
    let provider_thread = provider_thread_id
        .and_then(|id| {
            projection
                .provider_threads
                .iter()
                .find(|row| row.id() == id)
        })
        .or_else(|| {
            projection.provider_threads.iter().find(|row| {
                row.str("appThreadId") == Some(projection.thread.id())
                    && row.str("providerSessionId").is_some()
            })
        });
    match provider_thread.and_then(|row| row.str("providerSessionId")) {
        Some(id) => projection
            .provider_sessions
            .iter()
            .find(|row| row.id() == id),
        None => projection
            .provider_sessions
            .iter()
            .rfind(|row| !matches!(row.str("status"), Some("stopped" | "error"))),
    }
}

/// Whether the session's turns have this capability.
pub fn turn_supports(session: Option<&Row>, key: &str) -> bool {
    session
        .and_then(|session| session.get("capabilities")?.get("turns")?.get(key))
        .is_some_and(|value| value == &Value::Bool(true))
}

/// `supportsSteering`. `None` before a session attached.
pub fn session_steers(session: Option<&Row>) -> Option<bool> {
    session?.get("capabilities")?.get("turns")?;
    let supports = |key| turn_supports(session, key);
    Some(
        supports("supportsActiveSteering")
            || (supports("supportsInterrupt") && supports("supportsSteeringByInterruptRestart")),
    )
}

pub fn attachments(row: &Row) -> &[Value] {
    row.get("attachments")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

#[derive(Clone, Debug, PartialEq)]
pub struct QueuedRun {
    pub run_id: String,
    pub fresh_context: bool,
    pub model_selection: Option<Value>,
    /// `None` until the message itself arrives.
    pub message: Option<Row>,
}

impl QueuedRun {
    fn guest(&self) -> Option<&Value> {
        self.message.as_ref()?.get("context")?.get("guest")
    }

    pub fn is_from_guest(&self) -> bool {
        self.guest().is_some()
    }

    /// A guest's message shows the guest's words; the agent still gets the attributed text.
    pub fn text(&self) -> Option<&str> {
        self.guest()
            .and_then(|guest| guest.get("text")?.as_str())
            .or_else(|| self.message.as_ref()?.str("text"))
    }

    pub fn attachments(&self) -> &[Value] {
        self.message.as_ref().map_or(&[], attachments)
    }
}

/// `ThreadQueueWorkflowState`
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ThreadQueue {
    pub active_run: Option<String>,
    pub runs: Vec<QueuedRun>,
    pub can_send_now: bool,
    pub can_promote_to_steer: bool,
    pub promote_skips_compaction: bool,
}

impl ThreadQueue {
    /// `deriveThreadQueueWorkflowState`
    pub fn read(projection: &ThreadProjection) -> Self {
        let active = active_run(projection);
        let find_message = |id: Option<&str>| {
            let id = id?;
            projection.messages.iter().find(|row| row.id() == id)
        };
        let mut queued: Vec<(&Row, QueuedRun)> = projection
            .runs
            .iter()
            .filter(|run| run_status(run) == "queued")
            .map(|run| {
                let message = find_message(run.str("userMessageId")).cloned();
                let queued = QueuedRun {
                    run_id: run.id().to_owned(),
                    fresh_context: run.get("freshContext") == Some(&Value::Bool(true)),
                    model_selection: run.get("modelSelection").cloned(),
                    message,
                };
                (run, queued)
            })
            // Delivered by the server on its own, not written by the user.
            .filter(|(_, queued)| {
                queued.message.as_ref().is_none_or(|message| {
                    let has = |key| message.get(key).is_some_and(|value| !value.is_null());
                    !has("delegatedCompletion") && !has("notification")
                })
            })
            .collect();
        queued.sort_by_key(|(run, _)| {
            let number = |key| run.get(key).and_then(Value::as_i64);
            let ordinal = number("ordinal").unwrap_or_default();
            (number("queuePosition").unwrap_or(ordinal), ordinal)
        });
        let session_steers = session_steers(provider_session(projection, active));
        let promote_skips_compaction = active
            .and_then(|run| find_message(run.str("userMessageId")))
            .is_some_and(|message| {
                attachments(message).is_empty()
                    && is_compact_command(message.str("text").unwrap_or_default())
            });
        let can_steer_active = active.is_some_and(|run| match run_status(run) {
            "preparing" | "starting" => session_steers != Some(false),
            "running" => {
                session_steers == Some(true)
                    && run.str("activeAttemptId").is_some_and(|attempt| {
                        projection.provider_turns.iter().any(|turn| {
                            turn.str("runAttemptId") == Some(attempt)
                                && turn.str("status") == Some("running")
                        })
                    })
            }
            _ => false,
        });
        let is_set = |key| projection.thread.str(key).is_some();
        Self {
            active_run: active.map(|run| run.id().to_owned()),
            runs: queued.into_iter().map(|(_, queued)| queued).collect(),
            can_send_now: active.is_none() && !is_set("archivedAt") && !is_set("deletedAt"),
            can_promote_to_steer: promote_skips_compaction || can_steer_active,
            promote_skips_compaction,
        }
    }

    /// A fresh message starts its own turn: it may skip compaction, but not steer into a turn.
    pub fn can_send(&self, run: &QueuedRun) -> bool {
        self.can_send_now
            || (self.can_promote_to_steer && (!run.fresh_context || self.promote_skips_compaction))
    }
}

#[cfg(test)]
#[allow(clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::store::Rows;
    use serde_json::json;
    use std::sync::Arc;

    fn queue(parts: Value) -> ThreadQueue {
        let rows = |key: &str| -> Rows {
            let rows = parts.get(key).and_then(Value::as_array).cloned();
            Arc::new(
                rows.unwrap_or_default()
                    .into_iter()
                    .map(Row::from)
                    .collect(),
            )
        };
        ThreadQueue::read(&ThreadProjection {
            thread: Row::from(
                json!({"id": "thread", "activeProviderThreadId": parts["providerThread"]}),
            ),
            runs: rows("runs"),
            attempts: Rows::default(),
            nodes: Rows::default(),
            subagents: Rows::default(),
            provider_sessions: rows("sessions"),
            provider_threads: rows("providerThreads"),
            provider_turns: rows("turns"),
            runtime_requests: Rows::default(),
            messages: rows("messages"),
            plans: Rows::default(),
            turn_items: Rows::default(),
            checkpoint_scopes: Rows::default(),
            checkpoints: Rows::default(),
            context_handoffs: Rows::default(),
            context_transfers: Rows::default(),
            visible_turn_items: Arc::default(),
            updated_at: "".into(),
        })
    }

    fn texts(queue: &ThreadQueue) -> Vec<&str> {
        queue.runs.iter().filter_map(QueuedRun::text).collect()
    }

    #[test]
    fn sorts_queued_messages_and_gates_promotion_from_capabilities() {
        let state = queue(json!({
            "providerThread": "pt",
            "runs": [
                {"id": "active", "status": "running", "providerThreadId": "pt",
                    "activeAttemptId": "attempt", "ordinal": 1},
                {"id": "later", "status": "queued", "userMessageId": "m-later", "ordinal": 3},
                {"id": "first", "status": "queued", "userMessageId": "m-first", "ordinal": 2,
                    "queuePosition": 1},
            ],
            "messages": [
                {"id": "m-first", "text": "First", "attachments": [{"id": "file"}]},
                {"id": "m-later", "text": "Later"},
            ],
            "turns": [{"id": "turn", "runAttemptId": "attempt", "status": "running"}],
            "providerThreads": [{"id": "pt", "appThreadId": "thread", "providerSessionId": "s"}],
            "sessions": [{"id": "s", "status": "running", "capabilities": {"turns":
                {"supportsInterrupt": true, "supportsSteeringByInterruptRestart": true}}}],
        }));
        assert_eq!(texts(&state), ["First", "Later"]);
        assert_eq!(state.runs[0].attachments().len(), 1);
        assert_eq!(state.active_run.as_deref(), Some("active"));
        assert!(state.can_promote_to_steer && !state.can_send_now);
        assert!(state.can_send(&state.runs[0]));
    }

    #[test]
    fn a_held_message_can_be_sent_once_no_turn_runs() {
        for status in ["completed", "interrupted", "cancelled", "failed"] {
            let state = queue(json!({
                "runs": [
                    {"id": "previous", "status": status, "ordinal": 1},
                    {"id": "queued", "status": "queued", "userMessageId": "m", "ordinal": 2,
                        "queueHeld": true},
                ],
                "messages": [{"id": "m", "text": "Send this"}],
            }));
            assert!(state.can_send_now && !state.can_promote_to_steer);
        }
        for status in ["preparing", "starting", "running", "waiting"] {
            let state = queue(json!({"runs": [{"id": "active", "status": status, "ordinal": 1}]}));
            assert!(!state.can_send_now);
        }
    }

    #[test]
    fn a_running_compaction_can_be_skipped() {
        let state = queue(json!({
            "runs": [
                {"id": "compact", "status": "running", "userMessageId": "c", "ordinal": 1},
                {"id": "queued", "status": "queued", "userMessageId": "q", "ordinal": 2,
                    "freshContext": true},
            ],
            "messages": [
                {"id": "c", "text": "/compact", "attachments": []},
                {"id": "q", "text": "Next", "attachments": []},
            ],
        }));
        assert!(state.can_promote_to_steer && state.promote_skips_compaction);
        assert!(state.can_send(&state.runs[0]));
    }

    #[test]
    fn a_fresh_message_does_not_steer_into_a_turn() {
        let state = queue(json!({
            "runs": [
                {"id": "active", "status": "starting", "ordinal": 1},
                {"id": "queued", "status": "queued", "ordinal": 2, "freshContext": true},
                {"id": "plain", "status": "queued", "ordinal": 3},
            ],
        }));
        assert!(!state.can_send(&state.runs[0]) && state.can_send(&state.runs[1]));
    }

    #[test]
    fn hides_what_the_server_delivers_on_its_own() {
        let state = queue(json!({
            "runs": [
                {"id": "wake", "status": "queued", "userMessageId": "wake", "ordinal": 4},
                {"id": "automatic", "status": "queued", "userMessageId": "auto", "ordinal": 2},
                {"id": "visible", "status": "queued", "userMessageId": "v", "ordinal": 3},
                {"id": "guest", "status": "queued", "userMessageId": "g", "ordinal": 5},
            ],
            "messages": [
                {"id": "wake", "text": "x", "notification": {"summary": "Monitor updated"}},
                {"id": "auto", "text": "x", "delegatedCompletion": {"generation": 1}},
                {"id": "v", "text": "Visible"},
                {"id": "g", "text": "Bo says: hi", "context": {"guest": {"text": "hi"}}},
            ],
        }));
        assert_eq!(texts(&state), ["Visible", "hi"]);
        assert!(state.runs[1].is_from_guest());
    }
}

//! What the composer needs to know about the open thread, read once per change. From
//! `packages/client-runtime/src/state/threadWorkflows.ts` and `apps/web/src/session-logic.ts`.

use ortres_client::composer_dispatch::{
    CompactionMessage, compaction_blocks_steering, is_compact_command,
};
use ortres_client::composer_pull_requests::PullRequest;
use ortres_client::store::{Row, ThreadProjection};
use ortres_client::thread_requests::{PendingThreadRequests, pending_thread_requests};
use ortres_client::thread_workflows::{
    ThreadQueue, active_run, activity_run, attachments, is_active_run, provider_session,
    run_status, session_steers, turn_supports,
};
use ortres_shared::js_text::js_trim;
use serde_json::Value;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ThreadInfo {
    /// `None` until the thread has loaded.
    pub model_selection: Option<Value>,
    pub project_id: String,
    pub title: String,
    pub worktree_path: Option<String>,
    /// `None` until the thread has loaded.
    pub runtime_mode: Option<String>,
    /// A message sent now meets a turn that has not ended.
    pub running: bool,
    /// The run Stop ends.
    pub active_run: Option<String>,
    pub can_steer: bool,
    pub queue: ThreadQueue,
    pub pull_requests: Vec<PullRequest>,
    /// The provider is waiting for the user to approve something or to answer.
    pub request_pending: bool,
    pub question_pending: bool,
    pub requests: PendingThreadRequests,
    pub has_messages: bool,
    /// `hasCompactableConversation`
    pub compactable: bool,
}

fn can_steer(projection: &ThreadProjection, active_run: Option<&Row>) -> bool {
    let session = provider_session(projection, active_run);
    if session_steers(session) == Some(false) {
        return false;
    }
    let Some(run) = active_run else {
        return true;
    };
    let in_run = |row: &Row| row.str("runId") == Some(run.id());
    let items = || projection.visible_turn_items.iter().map(|row| &row.item);
    let compactions =
        || items().filter(|item| item.str("type") == Some("compaction") && in_run(item));
    let compaction_running = compactions().any(|item| item.str("status") == Some("running"));
    let compaction_settled = compactions().any(|item| item.str("status") != Some("running"));
    let compact_command_is_active = !compaction_settled
        && items()
            .rfind(|item| item.str("type") == Some("user_message"))
            .is_some_and(|item| {
                in_run(item)
                    && attachments(item).is_empty()
                    && js_trim(item.str("text").unwrap_or_default()).to_lowercase() == "/compact"
            });
    let user_message_id = run.str("userMessageId");
    let message: Option<Vec<CompactionMessage<'_>>> = user_message_id
        .and_then(|id| projection.messages.iter().find(|row| row.id() == id))
        .map(|row| {
            vec![CompactionMessage {
                id: row.id(),
                text: row.str("text").unwrap_or_default(),
                attachment_count: attachments(row).len(),
            }]
        });
    !compaction_blocks_steering(
        compact_command_is_active,
        compaction_running,
        turn_supports(session, "activeSteeringDuringCompaction"),
        user_message_id,
        message.as_deref(),
    )
}

impl ThreadInfo {
    /// `has_more_history` says that older messages are not in the projection.
    pub fn read(projection: &ThreadProjection, has_more_history: bool) -> Self {
        let active_run = active_run(projection);
        let activity = activity_run(projection);
        let thread = &projection.thread;
        let pending = |kinds: &[&str]| {
            projection.runtime_requests.iter().any(|request| {
                request.str("status") == Some("pending")
                    && (kinds.is_empty()
                        || kinds.contains(&request.str("kind").unwrap_or_default()))
            })
        };
        let mut messages = projection
            .visible_turn_items
            .iter()
            .map(|row| &row.item)
            .filter(|item| item.str("type") == Some("user_message"));
        let links = thread.get("pullRequests").and_then(Value::as_array);
        Self {
            model_selection: thread.get("modelSelection").cloned(),
            project_id: thread.str("projectId").unwrap_or_default().to_owned(),
            title: thread.str("title").unwrap_or_default().to_owned(),
            runtime_mode: thread.str("runtimeMode").map(str::to_owned),
            worktree_path: thread.str("worktreePath").map(str::to_owned),
            running: activity.is_some_and(|run| is_active_run(run) || run_status(run) == "queued"),
            active_run: active_run.map(|run| run.id().to_owned()),
            can_steer: can_steer(projection, active_run),
            queue: ThreadQueue::read(projection),
            pull_requests: links
                .into_iter()
                .flatten()
                .filter_map(PullRequest::from_link)
                .collect(),
            request_pending: pending(&[]),
            question_pending: pending(&["user_input"]),
            requests: pending_thread_requests(projection),
            has_messages: has_more_history || !projection.messages.is_empty(),
            compactable: has_more_history
                || messages.any(|item| {
                    !is_compact_command(item.str("text").unwrap_or_default())
                        || !attachments(item).is_empty()
                }),
        }
    }

    pub fn is_loaded(&self) -> bool {
        self.model_selection.is_some()
    }

    /// The provider instance that answers.
    pub fn instance_id(&self) -> Option<&str> {
        self.model_selection.as_ref()?.get("instanceId")?.as_str()
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub mod tests {
    use std::sync::Arc;

    use ortres_client::store::{RowVisibility, VisibleRow};
    use serde_json::json;

    use super::*;

    fn rows(value: Value) -> Arc<Vec<Row>> {
        let Value::Array(rows) = value else { panic!() };
        Arc::new(rows.into_iter().map(Row::from).collect())
    }

    pub fn projection(runs: Value, turns: Value, items: Value) -> ThreadProjection {
        let empty = || rows(json!([]));
        let visible = rows(items)
            .iter()
            .map(|item| VisibleRow {
                visibility: RowVisibility::Local,
                source_thread_id: "t".into(),
                source_item_id: item.id().into(),
                item: item.clone(),
            })
            .collect();
        ThreadProjection {
            thread: Row::from(json!({"id": "t", "projectId": "p", "worktreePath": null,
                "activeProviderThreadId": "pt", "modelSelection": {"model": "m"}})),
            runs: rows(runs),
            attempts: empty(),
            nodes: empty(),
            subagents: empty(),
            provider_sessions: rows(json!([{"id": "s", "status": "running",
                "capabilities": {"turns": turns}}])),
            provider_threads: rows(json!([{"id": "pt", "providerSessionId": "s"}])),
            provider_turns: empty(),
            runtime_requests: empty(),
            messages: empty(),
            plans: empty(),
            turn_items: empty(),
            checkpoint_scopes: empty(),
            checkpoints: empty(),
            context_handoffs: empty(),
            context_transfers: empty(),
            visible_turn_items: Arc::new(visible),
            updated_at: "".into(),
        }
    }

    #[test]
    fn a_turn_in_progress_can_be_stopped_and_a_finished_one_cannot() {
        let info = |runs| ThreadInfo::read(&projection(runs, json!({}), json!([])), false);
        let running = info(json!([
            {"id": "a", "ordinal": 1, "status": "completed"},
            {"id": "b", "ordinal": 2, "status": "running"},
            {"id": "c", "ordinal": 3, "status": "queued"},
        ]));
        assert!(running.running);
        assert_eq!(running.active_run.as_deref(), Some("b"));
        assert_eq!(running.model_selection, Some(json!({"model": "m"})));
        let done = info(json!([{"id": "a", "ordinal": 1, "status": "completed"}]));
        assert!(!done.running && done.active_run.is_none());
        let queued = info(json!([{"id": "a", "ordinal": 1, "status": "queued"}]));
        assert!(queued.running && queued.active_run.is_none());
        let held = info(json!([{"id": "a", "ordinal": 1, "status": "queued", "queueHeld": true}]));
        assert!(!held.running);
    }

    #[test]
    fn steering_follows_the_provider_and_waits_for_compaction() {
        let runs =
            json!([{"id": "a", "ordinal": 1, "status": "running", "providerThreadId": "pt"}]);
        let steers = |turns: Value, items: Value| {
            ThreadInfo::read(&projection(runs.clone(), turns, items), false).can_steer
        };
        let active = json!({"supportsActiveSteering": true});
        assert!(steers(active.clone(), json!([])));
        assert!(!steers(json!({"supportsActiveSteering": false}), json!([])));
        assert!(steers(
            json!({"supportsInterrupt": true, "supportsSteeringByInterruptRestart": true}),
            json!([])
        ));
        let compaction =
            json!([{"id": "i", "type": "compaction", "runId": "a", "status": "running"}]);
        assert!(!steers(active.clone(), compaction.clone()));
        assert!(steers(
            json!({"supportsActiveSteering": true, "activeSteeringDuringCompaction": true}),
            compaction
        ));
        let command =
            json!([{"id": "i", "type": "user_message", "runId": "a", "text": "/compact"}]);
        assert!(!steers(active, command));
    }
}

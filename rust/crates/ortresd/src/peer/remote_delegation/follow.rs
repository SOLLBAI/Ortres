//! The followers of remote tasks.

use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::time::Duration;

use futures::{FutureExt as _, StreamExt as _, future, stream};
use ortres_provider::provider_core::server_subagent_projection::with_executed_model_note;
use tokio::task::JoinSet;

use super::*;

/// How long one wait on the thread there is asked for; the forwarder bounds it.
const FOLLOW_WAIT_MS: u32 = 600_000;
const FOLLOW_FIRST_BACKOFF: Duration = Duration::from_secs(2);
const FOLLOW_MAX_BACKOFF: Duration = Duration::from_secs(300);
/// Panics in a row after which a task fails.
const FOLLOW_MAX_DEFECTS: u32 = 3;
const PAGE: i64 = 100;
const MAX_CHARS: u32 = 20_000;

/// A task's thread there that ended without a reply.
const NO_REPLY: &str = "(The thread in the linked environment ended without a reply.)";

enum FollowError {
    Refused(OrchestratorMcpFailure),
    Here(String),
}

impl From<OrchestratorMcpFailure> for FollowError {
    fn from(refused: OrchestratorMcpFailure) -> Self {
        Self::Refused(refused)
    }
}

impl From<String> for FollowError {
    fn from(error: String) -> Self {
        Self::Here(error)
    }
}

type Followed<T> = std::result::Result<T, FollowError>;

pub(super) fn terminal_status(status: &str) -> &'static str {
    match status {
        "completed" => "completed",
        "failed" => "failed",
        "interrupted" => "interrupted",
        _ => "cancelled",
    }
}

fn is_terminal(status: &str) -> bool {
    matches!(
        status,
        "completed" | "failed" | "cancelled" | "interrupted" | "rolled_back"
    )
}

/// The other side refused because the thread there runs above this caller's modes.
fn is_mode_refusal(error: &OrchestratorMcpFailure) -> bool {
    matches!(
        error.code,
        "runtime_mode_escalation_denied" | "interaction_mode_escalation_denied"
    )
}

/// Refusals that following again cannot change: the link was revoked, expired or forgotten, or the
/// thread or run there is gone. Anything else (the other machine asleep, a dropped route) is worth
/// retrying.
fn is_final(error: &OrchestratorMcpFailure) -> bool {
    matches!(
        error.code,
        "capability_denied" | "thread_not_found" | "run_not_found"
    )
}

struct Backoff(Duration);

impl Backoff {
    fn next(&mut self) -> Duration {
        let delay = self.0;
        self.0 = (delay * 2).min(FOLLOW_MAX_BACKOFF);
        delay
    }
}

/// Runs a follower for every open task, for each one asked for, and again for a finished task that
/// a Stop here owes its thread there a stop: at most one per task. A task asked for while its
/// follower runs is looked at once more after it, so that stop is not missed.
pub(super) async fn follow_all(
    delegation: Arc<RemoteDelegation>,
    asked: mpsc::UnboundedReceiver<RemoteTask>,
) {
    let threads = Arc::clone(&delegation.threads);
    // Subscribed before the scan. A Stop that slips between stays owed for the next start.
    let stopped = threads.domain_events().filter_map(|event| {
        let event = event.unwrap_or_else(|error| {
            tracing::warn!(%error, "the stops of remote tasks are not followed");
            Value::Null
        });
        let owes = event["type"] == "subagent.updated"
            && event["payload"]["remoteChild"]["stoppedThere"] == false;
        let task = owes.then(|| RemoteTask {
            parent_thread_id: owned(&event, "threadId"),
            task_id: owned(&event["payload"], "id"),
        });
        future::ready(task)
    });
    let open = stream::once(async move {
        let open = threads.open_tasks().await.unwrap_or_else(|error| {
            tracing::warn!(%error, "the open remote tasks could not be read");
            Vec::new()
        });
        stream::iter(open)
    });
    let open = open.flatten();
    let mut asked = stream::select_all([asked.boxed(), stopped.boxed(), open.boxed()]);
    let mut following: HashMap<RemoteTask, bool> = HashMap::new();
    let mut followers = JoinSet::new();
    let follow = |followers: &mut JoinSet<RemoteTask>, task: RemoteTask| {
        let delegation = Arc::clone(&delegation);
        followers.spawn(async move {
            delegation.follow_until_done(&task).await;
            task
        });
    };
    loop {
        tokio::select! {
            Some(task) = asked.next() => match following.get_mut(&task) {
                Some(again) => *again = true,
                None => {
                    following.insert(task.clone(), false);
                    follow(&mut followers, task);
                }
            },
            Some(done) = followers.join_next() => {
                let Ok(task) = done else { continue };
                if following.remove(&task) == Some(true) {
                    following.insert(task.clone(), false);
                    follow(&mut followers, task);
                }
            }
            else => return,
        }
    }
}

struct Reply {
    text: Option<String>,
    executed_model: Option<String>,
}

impl RemoteDelegation {
    /// Waits for the task's run there to end, completes the task here, and stops it there if it
    /// ended here first. A revoked, expired or forgotten link, or a thread or run gone there, fails
    /// the task with nothing left to stop; repeated defects here fail it too. Anything else is
    /// retried with back-off, and so is completing.
    async fn follow_until_done(&self, task: &RemoteTask) {
        let task_id = task.task_id.as_str();
        let mut defects = 0;
        let mut backoff = Backoff(FOLLOW_FIRST_BACKOFF);
        while defects < FOLLOW_MAX_DEFECTS {
            match AssertUnwindSafe(self.look(task)).catch_unwind().await {
                Ok(Ok(true)) => return,
                // Still running there: follow again straight away.
                Ok(Ok(false)) => {
                    defects = 0;
                    continue;
                }
                Ok(Err(FollowError::Here(error))) => {
                    defects = 0;
                    tracing::warn!(task_id, %error, "a remote task could not be followed");
                }
                Ok(Err(FollowError::Refused(_))) => defects = 0,
                Err(_) => {
                    defects += 1;
                    tracing::warn!(task_id, "a remote task's follower hit a defect");
                    if defects == FOLLOW_MAX_DEFECTS {
                        break;
                    }
                }
            }
            (self.sleep)(backoff.next()).await;
        }
        let mut backoff = Backoff(FOLLOW_FIRST_BACKOFF);
        loop {
            if let Ok(Ok(())) = AssertUnwindSafe(self.give_up(task)).catch_unwind().await {
                return;
            }
            (self.sleep)(backoff.next()).await;
        }
    }

    async fn give_up(&self, followed: &RemoteTask) -> std::result::Result<(), String> {
        let (_, task) = self.read_task(followed).await?;
        // A task with its result keeps it; completing it again would owe another stop there.
        let task = task.filter(|task| task.get("remoteChild").is_some());
        let Some(task) = task.filter(|task| task["result"].is_null()) else {
            return Ok(());
        };
        let remote = &task["remoteChild"];
        let result = format!(
            "Following the thread {} in {} failed repeatedly, so it may still run there (task_cancel stops it).",
            owned(remote, "threadId"),
            owned(remote, "label"),
        );
        let end = End {
            status: "failed",
            result: &result,
            stopped_there: None,
            stop_count: None,
            executed_model: None,
        };
        self.complete(followed, end).await
    }

    /// `followOnce`, and the end of a task that it can never follow.
    async fn look(&self, task: &RemoteTask) -> Followed<bool> {
        let refused = match self.follow_once(task).await {
            Err(FollowError::Refused(refused)) => refused,
            looked => return looked,
        };
        let Some(reason) = self.final_reason(task, &refused).await else {
            return Err(refused.into());
        };
        // Gone there, or no link to reach it by: nothing left to stop there.
        let (_, row) = self.read_task(task).await?;
        let stop_count = row.and_then(|row| row["remoteChild"]["stopCount"].as_i64());
        let end = End {
            status: "failed",
            result: &reason,
            stopped_there: Some("stopped"),
            stop_count,
            executed_model: None,
        };
        self.complete(task, end).await?;
        Ok(true)
    }

    /// Why following a task can never succeed, if that is what `error` means. The far side's
    /// message already says what was refused and what to do; a link forgotten here only reads as a
    /// bad request, so it is named.
    async fn final_reason(
        &self,
        task: &RemoteTask,
        error: &OrchestratorMcpFailure,
    ) -> Option<String> {
        if is_final(error) {
            return Some(error.message.clone());
        }
        if error.code != "invalid_request" {
            return None;
        }
        let (_, task) = self.read_task(task).await.ok()?;
        let environment_id = task.and_then(|task| {
            let id = text(&task["remoteChild"], "environmentId");
            id.map(str::to_owned)
        });
        if let Some(environment_id) = environment_id {
            let link = self.forwarding.link(&environment_id).await.ok()?;
            if link.is_some() {
                return None;
            }
        }
        Some(error.message.clone())
    }

    /// Resolves once the task here has its result.
    async fn ended_here(
        &self,
        task: &RemoteTask,
        sequence: f64,
    ) -> std::result::Result<(), String> {
        let mut updates = self.threads.task_updates(&task.parent_thread_id, sequence);
        while let Some(stored) = updates.next().await {
            let stored = stored?;
            let updated = &stored["event"]["payload"];
            if text(updated, "id") == Some(&task.task_id) && !updated["result"].is_null() {
                return Ok(());
            }
        }
        future::pending().await
    }

    /// One wait on the task's thread there; true once the task here is done. A task completed here
    /// first (cancelled, or its parent stopped) is stopped there, and done once that stop is
    /// recorded here.
    async fn follow_once(&self, followed: &RemoteTask) -> Followed<bool> {
        let parent_thread_id = followed.parent_thread_id.as_str();
        let sequence = self.threads.event_sequence(parent_thread_id).await?;
        let (thread, task) = self.read_task(followed).await?;
        let Some(task) = task.filter(|task| task.get("remoteChild").is_some()) else {
            return Ok(true);
        };
        let remote = &task["remoteChild"];
        let instance_id = text(&thread, "providerInstanceId").unwrap_or_default();
        let scope = self.follow_scope(parent_thread_id, instance_id, remote);
        // Ended here, maybe while this follower backed off from an unreachable machine or before a
        // restart: it still has to be stopped there. So does one its parent here was stopped
        // after, for what followed there.
        if let Some(result) = text(&task, "result") {
            return self
                .stop_finished(followed, &scope, &task, remote, result)
                .await;
        }
        let environment_id = text(remote, "environmentId").unwrap_or_default();
        let mut wait = json!({
            "threadId": remote["threadId"],
            "timeoutMs": FOLLOW_WAIT_MS,
            // A thread there whose run ended may still be waiting on its own tasks to wake it for
            // the answer, which a task here waits for too. An older peer ignores this and reports
            // the run alone.
            "untilDelegatedWorkSettled": true,
        });
        if let Some(run_id) = remote.get("runId") {
            wait["runId"] = run_id.clone();
        }
        let waited = tokio::select! {
            waited = self.forwarding.wait_for_thread(&scope, environment_id, arguments(wait)) => waited?,
            ended = self.ended_here(followed, sequence) => {
                ended?;
                // The next look reads the result and stops it there.
                return Ok(false);
            }
        };
        if waited["timedOut"] == true {
            return Ok(false);
        }
        // A task recorded without its run waits on the thread's latest; a thread there with none
        // has nothing left to wait for.
        let Some(run_id) = text(&waited, "runId") else {
            let reply = self.last_reply(&scope, remote, None, "").await?;
            let end = End {
                status: if reply.text.is_none() {
                    "failed"
                } else {
                    "completed"
                },
                result: reply
                    .text
                    .as_deref()
                    .unwrap_or("The thread in the linked environment has no run to follow."),
                stopped_there: Some("ran-out"),
                stop_count: None,
                executed_model: None,
            };
            self.complete(followed, end).await?;
            return Ok(self.settled(followed).await?);
        };
        let status = text(&waited, "status").unwrap_or_default();
        if !is_terminal(status) {
            return Ok(false);
        }
        let later = waited.get("resultRun").filter(|run| !run.is_null());
        let mut result_run = (run_id, status);
        if let Some(later) = later {
            let later_id = text(later, "runId").unwrap_or_default();
            if later_id == run_id || !self.shares_thread(followed, remote).await? {
                result_run = (later_id, text(later, "status").unwrap_or_default());
            }
        }
        let (run_id, status) = result_run;
        let reply = self
            .last_reply(&scope, remote, Some(run_id), status)
            .await?;
        let end = End {
            status: terminal_status(status),
            result: reply.text.as_deref().unwrap_or(NO_REPLY),
            stopped_there: Some("ran-out"),
            stop_count: None,
            executed_model: reply.executed_model.as_deref(),
        };
        self.complete(followed, end).await?;
        Ok(self.settled(followed).await?)
    }

    async fn stop_finished(
        &self,
        followed: &RemoteTask,
        scope: &McpInvocationScope,
        task: &Value,
        remote: &Value,
        result: &str,
    ) -> Followed<bool> {
        let status = text(task, "status").unwrap_or_default();
        let stopped_there = remote.get("stoppedThere").and_then(Value::as_bool);
        let was_stopped = matches!(status, "cancelled" | "interrupted");
        if stopped_there != Some(false) && !(was_stopped && stopped_there != Some(true)) {
            return Ok(true);
        }
        let stop_count = remote["stopCount"].as_i64();
        let count = stop_count.map_or_else(|| "stop".to_owned(), |count| format!("stop-{count}"));
        // Named for its run too: a follow-up task shares the thread there and counts its own stops.
        let key = match text(remote, "runId") {
            None => count,
            Some(run_id) => format!("{count}:{run_id}"),
        };
        match self.stop_there(scope, remote, &key, None).await {
            Ok(()) => {}
            // Its thread there now runs above what this side may touch, say because the parent here
            // was lowered since; no retry changes that.
            Err(refused) if is_mode_refusal(&refused) => tracing::warn!(
                task_id = %followed.task_id,
                reason = %refused.message,
                "a linked environment refused to stop a delegated task"
            ),
            Err(error) => return Err(error.into()),
        }
        let end = End {
            status: terminal_status(status),
            result,
            stopped_there: Some("stopped"),
            stop_count,
            executed_model: None,
        };
        self.complete(followed, end).await?;
        Ok(self.settled(followed).await?)
    }

    /// Whether another task here follows the same thread there. A later run's answer there may then
    /// be that one's, or its restart, which no run id here names; concurrent sends may record here
    /// out of their order there. So this task's answer is its own run's latest restart, the one
    /// waited on.
    async fn shares_thread(
        &self,
        followed: &RemoteTask,
        remote: &Value,
    ) -> std::result::Result<bool, String> {
        let fields = [Field::Subagents];
        let filter = ProjectionRecordFilter::default();
        let records = self
            .threads
            .records(&followed.parent_thread_id, &fields, filter)
            .await?;
        let time = |task: &Value, key: &str| text(task, key).and_then(crate::iso::parse);
        let is_own = |task: &&Value| text(task, "id") == Some(&followed.task_id);
        let own = records.subagents.iter().find(is_own);
        let recorded_at = own.and_then(|task| time(task, "startedAt"));
        Ok(records.subagents.iter().any(|other| {
            let there = &other["remoteChild"];
            !is_own(&other)
                && there["environmentId"] == remote["environmentId"]
                && there["threadId"] == remote["threadId"]
                // One that settled before this was recorded ran before it there.
                && match (recorded_at, time(other, "completedAt")) {
                    (Some(recorded_at), Some(completed_at)) => completed_at > recorded_at,
                    _ => true,
                }
        }))
    }

    /// Whether the task is done here after the follower reported its run ran out there. A cancel or
    /// Stop that landed while the reply was read keeps its result, and still owes a stop there for
    /// what may follow the run; the next look sends it.
    async fn settled(&self, task: &RemoteTask) -> std::result::Result<bool, String> {
        let (_, task) = self.read_task(task).await?;
        Ok(task.is_some_and(|task| task["remoteChild"]["stoppedThere"] == true))
    }

    /// The last reply `run_id` gave on the task's thread there, which is its result, read whole
    /// however long it is. A failed run prefers its error from the activity view over an earlier
    /// reply, without taking another run's. Led by a note when its provider reported running
    /// another model than it asked for.
    async fn last_reply(
        &self,
        scope: &McpInvocationScope,
        remote: &Value,
        run_id: Option<&str>,
        status: &str,
    ) -> Followed<Reply> {
        let failed = status == "failed";
        let mut may_probe = run_id.is_none() || status == "completed";
        let environment_id = text(remote, "environmentId").unwrap_or_default();
        let read = |input: Value| self.forwarding.read_thread(scope, environment_id, input);
        let last = |page: &Value, kind: &str| {
            let mut items = rows(page, "items").iter().rev();
            let of_run = |item: &&Value| run_id.is_none() || text(item, "runId") == run_id;
            let found = items.find(|item| text(item, "type") == Some(kind) && of_run(item));
            found.cloned()
        };
        let (mut reply, mut error, mut run) = (None, None, None);
        // Linked peers read newest first without a cursor; this scan runs forward.
        let mut after_position = -1;
        let mut remaining_items = 0;
        loop {
            // Keep the first and expected final activity pages whole. A result on a middle page
            // then needs an extra text read after the scan.
            let max_chars = if failed && remaining_items > PAGE {
                1
            } else {
                MAX_CHARS
            };
            let page = read(json!({
                "threadId": remote["threadId"],
                "view": if failed { "activity" } else { "messages" },
                "limit": PAGE,
                "runLimit": 50,
                "maxCharsPerItem": max_chars,
                "afterPosition": after_position,
            }))
            .await?;
            if run.is_none() && run_id.is_some() {
                let mut runs = rows(&page, "recentRuns").iter();
                run = runs.find(|run| text(run, "runId") == run_id).cloned();
            }
            reply = last(&page, "assistant_message").or(reply);
            if failed {
                error = last(&page, "error").or(error);
            }
            let next = page["nextPosition"].as_i64();
            let Some(next) = next.filter(|_| page["hasMore"] == true) else {
                break;
            };
            let item_count = page["thread"]["itemCount"].as_i64().unwrap_or_default();
            if may_probe {
                may_probe = false;
                let tail_position = (item_count - 1).div_euclid(PAGE) * PAGE - 1;
                if tail_position > next {
                    let tail = read(json!({
                        "threadId": remote["threadId"],
                        "view": "messages",
                        "limit": PAGE,
                        "maxCharsPerItem": MAX_CHARS,
                        "afterPosition": tail_position,
                    }))
                    .await?;
                    let tail_reply = last(&tail, "assistant_message");
                    if tail["hasMore"] != true && tail_reply.is_some() {
                        reply = tail_reply;
                        break;
                    }
                }
            }
            after_position = next;
            remaining_items = item_count - after_position - 1;
        }
        let executed_model = run.as_ref().and_then(|run| text(run, "executedModel"));
        let executed_model = executed_model.map(str::to_owned);
        let Some(reply) = error.or(reply) else {
            return Ok(Reply {
                text: None,
                executed_model,
            });
        };
        let next_offset = |item: &Value| {
            let offset = item.get("nextTextOffset").filter(|it| !it.is_null());
            offset.filter(|_| item["textTruncated"] == true).cloned()
        };
        let mut whole = owned(&reply, "text");
        let mut text_offset = next_offset(&reply);
        while let Some(offset) = text_offset {
            let rest = read(json!({
                "threadId": remote["threadId"],
                "itemId": reply["itemId"],
                "textOffset": offset,
                "maxCharsPerItem": MAX_CHARS,
            }))
            .await?;
            let Some(part) = rows(&rest, "items").first() else {
                break;
            };
            whole.push_str(text(part, "text").unwrap_or_default());
            text_offset = next_offset(part);
        }
        let whole = match &run {
            None => whole,
            Some(run) => {
                let requested = text(run, "model").unwrap_or_default();
                with_executed_model_note(&whole, requested, executed_model.as_deref())
            }
        };
        Ok(Reply {
            text: Some(whole),
            executed_model,
        })
    }
}

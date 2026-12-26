//! What the orchestrator does by itself after a commit: three followers of the event stream, whose
//! reactions run one at a time per thread.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::StreamExt;
use futures::future::poll_immediate;
use ortres_shared::keyed_lock::{self, KeyedLock};
use ortres_shared::orchestration_timing::is_orchestration_v2_work_active;

use super::prelude::*;
use super::scope::{self, Scope, ScopeRef};
use crate::event_sink::EventSinkStreamError;
use crate::event_sink::stream::{StreamEvent, StreamInput};

/// The scopes of the reactions. Dropping them ends what still runs.
pub(super) struct Reactions {
    reactions: Scope,
    _parent_task_sync_retries: Scope,
}

impl Reactions {
    /// The reactions that have not ended, without the followers.
    #[cfg(test)]
    pub(super) fn running(&self) -> usize {
        // `Reacting` holds one reference, and each of the followers is a fiber.
        self.reactions.fibers(1) - FOLLOWED.len()
    }
}

/// The event types that a follower reads.
const FOLLOWED: [&str; 4] = [
    "run.updated",
    "provider-turn.updated",
    "provider-thread.updated",
    "subagent.updated",
];

struct Reacting {
    orchestrator: Arc<Orchestrator>,
    /// One thread's reactions run in event order; a reaction waiting on one thread's lock must not
    /// hold up another thread's.
    thread_reactions: Arc<KeyedLock<String>>,
    reactions: ScopeRef,
    parent_task_sync_retries: ScopeRef,
    holding_task_ids_by_provider_thread: Mutex<HashMap<String, HashSet<String>>>,
}

/// Starts the reactions to what is stored from now on. Projections already contain historical
/// terminals; replaying them delays startup queue promotion with database size.
pub(super) async fn start(
    orchestrator: &Arc<Orchestrator>,
) -> Result<Reactions, EventSinkStreamError> {
    let event_sink = &orchestrator.services.event_sink;
    let after_sequence = event_sink.latest_sequence(None).await?;
    let (reactions, reactions_ref) = scope::make();
    let (retries, retries_ref) = scope::make();
    let reacting = Arc::new(Reacting {
        orchestrator: Arc::clone(orchestrator),
        thread_reactions: Arc::new(keyed_lock::make()),
        reactions: reactions_ref.clone(),
        parent_task_sync_retries: retries_ref,
        holding_task_ids_by_provider_thread: Mutex::default(),
    });
    for event_type in FOLLOWED {
        let mut events = event_sink.stream(StreamInput {
            after_sequence: Some(after_sequence),
            event_type: Some(event_type.to_owned()),
            ..StreamInput::default()
        });
        let reacting = Arc::clone(&reacting);
        reactions_ref.fork(async move {
            while let Some(stored) = events.next().await {
                match stored {
                    Ok(stored) => reacting.react(stored).await,
                    Err(cause) => {
                        tracing::warn!(event_type, %cause, "Stopped reacting to stored events");
                    }
                }
            }
        });
    }
    Ok(Reactions {
        reactions,
        _parent_task_sync_retries: retries,
    })
}

/// Filters run updates before they queue, so that blocked queue promotion does not retain
/// unrelated tool bodies.
fn is_reacted_run_update(stored: &Value) -> bool {
    let run = &stored["event"]["payload"];
    let status = text(run, "status").unwrap_or_default();
    let is_task = run.get("delegatedTaskId").is_some();
    let reconciled = text(stored, "commandId")
        .is_some_and(|command_id| command_id.starts_with("command:runtime-reconcile:"));
    (!reconciled || (is_task && status == "queued" && run["queueHeld"] == true))
        && ((is_task && matches!(status, "queued" | "starting" | "waiting"))
            || matches!(
                status,
                "completed" | "interrupted" | "failed" | "cancelled" | "rolled_back"
            ))
}

fn holds_completion(task: &&Value) -> bool {
    task["awaited"] == true || matches!(text(task, "kind"), Some("subagent" | "background_task"))
}

impl Reacting {
    async fn react(self: &Arc<Self>, stored: StreamEvent) {
        let event = &stored["event"];
        let reacting = Arc::clone(self);
        let thread_id = required(event, "threadId").to_owned();
        match required(event, "type") {
            "run.updated" if is_reacted_run_update(&stored) => {
                self.run(thread_id, async move {
                    reacting.handle_run_update(&stored).await;
                })
                .await;
            }
            "provider-turn.updated" if event["payload"]["status"] == "running" => {
                self.run(thread_id, async move {
                    let event = &stored["event"];
                    let thread_id = required(event, "threadId");
                    let orchestrator = &reacting.orchestrator;
                    let delivered = orchestrator
                        .with_thread_lock(
                            thread_id,
                            orchestrator.deliver_deferred_steers(thread_id, &event["payload"]),
                        )
                        .await;
                    if let Err(cause) = delivered {
                        tracing::warn!(%cause, "Failed to deliver deferred steering");
                    }
                })
                .await;
            }
            "provider-thread.updated" | "subagent.updated" if self.settles_child_work(event) => {
                self.run(thread_id.clone(), async move {
                    reacting
                        .update_delegated_parent_task(&thread_id, None)
                        .await;
                })
                .await;
            }
            _ => {}
        }
    }

    /// `threadReactions.run`. The reaction takes its place in the thread's line here, because a
    /// spawned task starts in no fixed order.
    async fn run(&self, thread_id: String, reaction: impl Future<Output = ()> + Send + 'static) {
        let thread_reactions = Arc::clone(&self.thread_reactions);
        let mut fiber = Box::pin(self.reactions.enclose(async move {
            thread_reactions.with_lock(thread_id, reaction).await;
        }));
        if poll_immediate(&mut fiber).await.is_none() {
            tokio::spawn(fiber);
        }
    }

    /// `settlesChildWork`. A child whose run ends while its background tasks or its own subagents
    /// still run has no result yet. When that work settles there is no run update to finalize it,
    /// so these events do it. A roster counts when a task seen holding leaves it, since that may be
    /// one follow-up's.
    fn settles_child_work(&self, event: &Value) -> bool {
        let payload = &event["payload"];
        if text(event, "type") == Some("subagent.updated") {
            return !is_orchestration_v2_work_active(required(payload, "status"));
        }
        let holding: HashSet<String> = list(payload, "pendingBackgroundTasks")
            .iter()
            .filter(holds_completion)
            .map(|task| required(task, "taskId").to_owned())
            .collect();
        let provider_thread_id = required(payload, "id");
        let mut holding_by_thread = self
            .holding_task_ids_by_provider_thread
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let previous = holding_by_thread.remove(provider_thread_id);
        let settles = previous.is_some_and(|previous| !previous.is_subset(&holding));
        if !holding.is_empty() {
            holding_by_thread.insert(provider_thread_id.to_owned(), holding);
        }
        settles
    }

    /// `handleRunUpdate`. It takes parent and child locks one after the other, never nested:
    /// delegation holds the parent while writing child events, so nesting parent inside child would
    /// invert the order. The locks are neither reentrant nor deadlock-aware.
    async fn handle_run_update(self: &Arc<Self>, stored: &Value) {
        let event = &stored["event"];
        let thread_id = required(event, "threadId");
        let run = &event["payload"];
        let run_id = required(run, "id");
        let orchestrator = &self.orchestrator;
        if delegated_task_terminal_status(required(run, "status")).is_some()
            && !orchestrator.awaits_checkpoint_capture(run).await
        {
            // Before the parent hears of the failure: a pending continuation keeps the task open.
            if text(run, "status") == Some("failed")
                && run.get("restartContinuationOfRunId").is_some()
                && let Err(cause) = orchestrator
                    .with_thread_lock(
                        thread_id,
                        orchestrator.retry_continuation_start(thread_id, run_id),
                    )
                    .await
            {
                tracing::warn!(thread_id, run_id, %cause, "Failed to schedule a restart continuation retry");
            }
            if let Err(cause) = orchestrator
                .with_thread_lock(
                    thread_id,
                    orchestrator.finalize_delegated_completion_delivery(thread_id, run_id),
                )
                .await
            {
                tracing::warn!(thread_id, run_id, %cause, "Failed to settle a delegated completion delivery");
            }
            if let Err(cause) = orchestrator
                .with_thread_lock(thread_id, orchestrator.advance_queue(thread_id, run))
                .await
            {
                tracing::warn!(thread_id, %cause, "Failed to start the next queued V2 run");
            }
        }
        self.update_delegated_parent_task(thread_id, Some(run_id))
            .await;
    }

    /// `updateDelegatedParentTask`. Only these reactions tell a parent about its child before a
    /// restart; a dropped one leaves its task running.
    async fn update_delegated_parent_task(
        self: &Arc<Self>,
        child_thread_id: &str,
        sync_run_id: Option<&str>,
    ) {
        let orchestrator = &self.orchestrator;
        let Err(cause) = orchestrator
            .sync_delegated_parent_task(child_thread_id, sync_run_id, false)
            .await
        else {
            return;
        };
        tracing::warn!(
            thread_id = child_thread_id,
            run_id = sync_run_id,
            %cause,
            "Retrying a delegated task update for its parent"
        );
        let orchestrator = Arc::clone(orchestrator);
        let child_thread_id = child_thread_id.to_owned();
        let sync_run_id = sync_run_id.map(str::to_owned);
        self.parent_task_sync_retries.fork(async move {
            orchestrator
                .retry_delegated_parent_task(&child_thread_id, sync_run_id.as_deref())
                .await;
        });
    }
}

impl Orchestrator {
    /// The last step of `handleRunUpdate` under the thread's lock.
    async fn advance_queue(&self, thread_id: &str, run: &Value) -> Dispatched {
        let run_id = required(run, "id");
        if text(run, "status") == Some("completed") {
            self.release_unattended_holds(thread_id, run_id).await?;
        }
        if let Err(cause) = self
            .requeue_unread_steers(thread_id, Some(vec![run_id.to_owned()]))
            .await
        {
            tracing::warn!(thread_id, %cause, "Failed to read unread steers");
        }
        self.start_next_queued_run(
            thread_id,
            StartNextQueuedRun {
                ended_run_id: Some(run_id.to_owned()),
                failed_run_id: (text(run, "status") == Some("failed")).then(|| run_id.to_owned()),
                ..StartNextQueuedRun::default()
            },
        )
        .await
    }

    /// `deliverDeferredSteers`: `turn` started, so the messages parked for its run steer into it.
    /// The caller holds the thread's lock.
    async fn deliver_deferred_steers(&self, thread_id: &str, turn: &Value) -> Dispatched {
        let projection = self
            .projection_store
            .get_thread_records(
                thread_id,
                &[ProjectionRecordField::Runs],
                ProjectionRecordFilter {
                    run_statuses: strings(&["queued", "running"]),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await
            .map_err(projection_error(thread_id))?;
        let attempt_id = required(turn, "runAttemptId");
        let Some(run) = projection.runs.iter().find(|run| {
            text(run, "activeAttemptId") == Some(attempt_id)
                && text(run, "status") == Some("running")
        }) else {
            return Ok(());
        };
        let run_id = required(run, "id");
        let mut pending: Vec<&Value> = projection
            .runs
            .iter()
            .filter(|queued| {
                text(queued, "status") == Some("queued")
                    && text(queued, "steerWhenReadyRunId") == Some(run_id)
            })
            .collect();
        pending.sort_by_key(|queued| {
            queued["queuePosition"]
                .as_i64()
                .unwrap_or_else(|| number(queued, "ordinal"))
        });
        for queued in pending {
            let queued_run_id = required(queued, "id");
            let command = json!({
                "type": "queued-message.promote-to-steer",
                "commandId": format!("command:deferred-steer:{queued_run_id}:{run_id}:{attempt_id}"),
                "threadId": thread_id,
                "queuedRunId": queued_run_id,
                "targetRunId": run_id,
            });
            if let Err(cause) = self.dispatch_with_receipt_effect(&command, &[], None).await {
                tracing::warn!(
                    thread_id,
                    run_id = queued_run_id,
                    %cause,
                    "Failed to deliver a deferred steer"
                );
            }
        }
        Ok(())
    }

    /// `syncDelegatedParentTask`.
    async fn sync_delegated_parent_task(
        &self,
        child_thread_id: &str,
        sync_run_id: Option<&str>,
        retry: bool,
    ) -> Dispatched {
        let parent_thread_id = self
            .app_owned_subagent_parent_thread_id(child_thread_id)
            .await
            .map_err(projection_error(child_thread_id))?;
        let Some(parent_thread_id) = parent_thread_id else {
            return Ok(());
        };
        self.with_thread_lock(&parent_thread_id, async {
            // A failed attempt may have committed the result before offering its wake.
            if retry {
                self.offer_child_task_deliveries(&parent_thread_id, child_thread_id)
                    .await?;
            }
            self.finalize_app_owned_subagent(
                child_thread_id,
                FinalizeAppOwnedSubagent {
                    settled_continuation_of: None,
                    sync_run_id,
                },
            )
            .await
        })
        .await
    }

    /// The retries of `updateDelegatedParentTask`, one second after the first attempt.
    async fn retry_delegated_parent_task(&self, child_thread_id: &str, sync_run_id: Option<&str>) {
        let clock = &self.services.clock;
        clock.sleep(Duration::from_secs(1)).await;
        let started_at = clock.now();
        let mut attempt = 0;
        loop {
            let Err(cause) = self
                .sync_delegated_parent_task(child_thread_id, sync_run_id, true)
                .await
            else {
                return;
            };
            let elapsed = clock.now().saturating_sub(started_at);
            let elapsed = Duration::from_millis(u64::try_from(elapsed).unwrap_or_default());
            let Some(delay) = parent_task_sync_retry(attempt, elapsed) else {
                tracing::warn!(
                    thread_id = child_thread_id,
                    run_id = sync_run_id,
                    %cause,
                    "Failed to update a delegated task for its parent"
                );
                return;
            };
            attempt += 1;
            clock.sleep(delay).await;
        }
    }
}

#[cfg(test)]
mod tests;

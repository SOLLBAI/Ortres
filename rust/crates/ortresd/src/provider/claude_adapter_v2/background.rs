//! Background work around the session runtime: output files followed while a command runs, what
//! the CLI's storage says about subagents, stopping tasks, and continuations that never start.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use futures::FutureExt as _;
use ortres_orchestration::adapters_claude_task_output_tail::{
    claude_task_output_root, tail_claude_task_output,
};
use ortres_provider::adapter_event::{CommandOutputDelta, ProviderAdapterV2Event};
use ortres_provider::claude_query_runner_layer::ClaudeAgentSdkSubagentLookupInput;
use ortres_provider::claude_session_runtime::{
    ClaudeContinuationRequest, ClaudeSubagentLookups, ClaudeSubagentOutcome, ClaudeSubagentStop,
    ClaudeTaskOutputTail,
};
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2AwaitBackgroundTasksInput, ProviderAdapterV2AwaitBackgroundTasksResult,
    ProviderAdapterV2StopSubagentInput, ProviderAdapterV2StopTaskInput,
    ProviderAdapterV2SubagentOutcome, ProviderAdapterV2SubagentOutcomeStatus,
};
use ortres_provider::provider_core::server_provider_continuation_requests::{
    EffectFuture, ProviderContinuationRequest,
};
use serde_json::Value;
use tokio::sync::watch;

use super::history::native_id;
use super::query::{LiveQuery, driver};
use super::session::{Runtime, SessionInner};
use super::{DRIVER, failure, lock, protocol};

const SUBAGENT_STOP_TIMEOUT: Duration = Duration::from_secs(2);
const WORKFLOW_STOP_TIMEOUT: Duration = Duration::from_secs(15);
pub(super) const BACKGROUND_MOVE_TIMEOUT: Duration = Duration::from_secs(5);

/// An output file being followed.
struct OutputTail {
    stop: watch::Sender<bool>,
    done: watch::Receiver<bool>,
}

/// The followed output files by tool call, and the stops that wait for a native outcome by task.
#[derive(Default)]
pub(super) struct BackgroundWork {
    output_tails: Mutex<HashMap<String, OutputTail>>,
    awaited_stops: Mutex<HashMap<String, watch::Sender<Option<ClaudeSubagentOutcome>>>>,
    /// Subagents being moved to the background, by the tool call that runs them.
    moves: Mutex<HashMap<String, watch::Receiver<bool>>>,
}

fn protocol_with_cause(detail: &str, cause: Value) -> ProviderAdapterV2Error {
    ProviderAdapterV2Error::Protocol {
        driver: driver(),
        detail: detail.to_owned(),
        reason: None,
        payload: None,
        cause: Some(Box::new(cause)),
    }
}

fn subagent_outcome(outcome: ClaudeSubagentOutcome) -> ProviderAdapterV2SubagentOutcome {
    ProviderAdapterV2SubagentOutcome {
        status: match outcome.status {
            "completed" => ProviderAdapterV2SubagentOutcomeStatus::Completed,
            "cancelled" => ProviderAdapterV2SubagentOutcomeStatus::Cancelled,
            _ => ProviderAdapterV2SubagentOutcomeStatus::Failed,
        },
        completed_at: outcome.completed_at,
        result: outcome.result,
    }
}

impl SessionInner {
    /// The folder Claude Code writes the output of its tasks to, for a CLI started in `cwd`.
    pub(super) fn task_output_root(&self, cwd: Option<&str>) -> Option<String> {
        let resolved = std::fs::canonicalize(cwd.unwrap_or("."))
            .ok()
            .map(|path| path.to_string_lossy().into_owned());
        let environment: HashMap<String, String> =
            self.state.input.environment.iter().cloned().collect();
        claude_task_output_root(
            Some(&environment),
            resolved.as_deref().or(cwd),
            &self.state.input.platform,
            ortres_shared::host_process::user_id(),
        )
    }

    /// Does what the runtime asked for beside its events: following output files, stopping
    /// workflows, and answering stops. `runtime` is locked by the caller.
    pub(super) fn follow_up(&self, runtime: &mut Runtime) {
        let tails = runtime.take_output_tails();
        let stops = runtime.take_stop_requests();
        let live = if tails.is_empty() && stops.is_empty() {
            None
        } else {
            self.live()
        };
        if let Some(live) = live {
            for tail in tails {
                self.follow_output(&live, tail);
            }
            for task_id in stops {
                let live = Arc::clone(&live);
                self.spawn(async move {
                    // The turn already settled its workflow; the CLI may have ended it too.
                    let _ =
                        tokio::time::timeout(WORKFLOW_STOP_TIMEOUT, live.query.stop_task(&task_id))
                            .await;
                });
            }
        }
        for (task_id, outcome) in runtime.take_confirmed_stops() {
            if let Some(waiting) = lock(&self.background.awaited_stops).get(&task_id) {
                waiting.send_replace(Some(outcome));
            }
        }
    }

    fn follow_output(&self, live: &LiveQuery, tail: ClaudeTaskOutputTail) {
        let Some(root) = live.task_output_root.clone() else {
            return;
        };
        let mut tails = lock(&self.background.output_tails);
        if tails.contains_key(&tail.native_item_id) {
            return;
        }
        let (stop, stopped) = watch::channel(false);
        let (finished, done) = watch::channel(false);
        tails.insert(tail.native_item_id.clone(), OutputTail { stop, done });
        drop(tails);
        let events = self.events.clone();
        self.spawn(async move {
            tail_claude_task_output(&root, &tail.session_id, &tail.task_id, stopped, |chunk| {
                let _ = events.send(ProviderAdapterV2Event::CommandOutputDelta(
                    CommandOutputDelta {
                        driver: driver(),
                        thread_id: tail.thread_id.clone(),
                        item_id: tail.item_id.clone(),
                        chunk,
                    },
                ));
                std::future::ready(())
            })
            .await;
            finished.send_replace(true);
        });
    }

    /// Waits for the last read of these calls' output files, so their output lands before the
    /// calls settle. `None` ends every one.
    pub(super) async fn stop_output_tails(&self, native_item_ids: Option<&[String]>) {
        let ending: Vec<OutputTail> = {
            let mut tails = lock(&self.background.output_tails);
            match native_item_ids {
                None => tails.drain().map(|(_, tail)| tail).collect(),
                Some(ids) => ids.iter().filter_map(|id| tails.remove(id)).collect(),
            }
        };
        for tail in &ending {
            tail.stop.send_replace(true);
        }
        for mut tail in ending {
            // An aborted task drops its sender, which ends the wait too.
            let _ = tail.done.wait_for(|done| *done).await;
        }
    }

    /// Reads what the runtime needs from the CLI's storage before it handles the next frames.
    pub(super) async fn look_up_subagents(
        &self,
        native_thread_id: &str,
        cwd: Option<String>,
        thread_id: &str,
        lookups: ClaudeSubagentLookups,
    ) {
        let runner = &self.state.input.query_runner;
        let input = |agent_id: &str| ClaudeAgentSdkSubagentLookupInput {
            session_id: native_thread_id.to_owned(),
            agent_id: agent_id.to_owned(),
            dir: cwd.clone(),
            thread_id: thread_id.to_owned(),
            provider_session_id: self.provider_session_id.clone(),
        };
        for task_id in lookups.launches {
            match Arc::clone(runner)
                .subagent_launch_tool_use_id(input(&task_id))
                .await
            {
                Ok(Some(tool_use_id)) => self.with_runtime(|runtime| {
                    runtime.provide_subagent_launch(&task_id, tool_use_id);
                }),
                Ok(None) => {}
                Err(_) => tracing::warn!(
                    task_id,
                    "orchestration-v2.claude-subagent-launch-lookup-failed"
                ),
            }
        }
        for task_id in lookups.models {
            match Arc::clone(runner).subagent_model(input(&task_id)).await {
                Ok(Some(model)) => self.with_runtime(|runtime| {
                    runtime.provide_subagent_model(&task_id, model);
                }),
                Ok(None) => {}
                Err(_) => tracing::warn!(
                    task_id,
                    "orchestration-v2.claude-subagent-model-lookup-failed"
                ),
            }
        }
    }

    /// `backgroundForegroundSubagents`: Claude reads a steer only once no foreground subagent
    /// holds its turn. A move that takes longer than `deadline` goes on without the steer.
    pub(super) async fn move_foreground_subagents(
        &self,
        live: &Arc<LiveQuery>,
        deadline: tokio::time::Instant,
    ) {
        let foreground = self.with_runtime(|runtime| runtime.foreground_subagents());
        let waiting: Vec<watch::Receiver<bool>> = {
            let mut moves = lock(&self.background.moves);
            // A finished move dropped its sender.
            moves.retain(|_, done| !*done.borrow() && done.has_changed().is_ok());
            foreground
                .into_iter()
                .map(|(task_id, tool_use_id)| {
                    if let Some(moving) = moves.get(&tool_use_id) {
                        return moving.clone();
                    }
                    let (finished, done) = watch::channel(false);
                    moves.insert(tool_use_id.clone(), done.clone());
                    let session = self.this.clone();
                    let live = Arc::clone(live);
                    self.spawn(async move {
                        let moved = live.query.background_tasks(&tool_use_id).await;
                        match (moved, session.upgrade()) {
                            (Ok(true), Some(session)) => session.with_runtime(|runtime| {
                                runtime.subagent_moved_to_background(&task_id, &tool_use_id);
                            }),
                            (Err(_), _) => tracing::warn!(
                                task_id,
                                tool_use_id,
                                "orchestration-v2.claude-steer-background-subagent-failed"
                            ),
                            _ => {}
                        }
                        finished.send_replace(true);
                    });
                    done
                })
                .collect()
        };
        let _ = tokio::time::timeout_at(deadline, async {
            for mut moving in waiting {
                let _ = moving.wait_for(|done| *done).await;
            }
        })
        .await;
    }

    /// `stopTask`.
    pub(super) async fn stop_workflow(
        &self,
        input: ProviderAdapterV2StopTaskInput,
    ) -> Result<(), ProviderAdapterV2Error> {
        let task_id = input.task_id.as_str();
        let live = self.with_runtime(|runtime| {
            runtime
                .begin_workflow_stop(
                    native_id(&input.provider_thread),
                    input.provider_thread["appThreadId"].as_str(),
                    task_id,
                )
                .then(|| self.live())
                .flatten()
        });
        let Some(live) = live else {
            return Err(*protocol(
                "No running workflow task belongs to this provider thread",
            ));
        };
        live.query.stop_task(task_id).await.map_err(|error| {
            self.with_runtime(|runtime| runtime.forget_workflow_stop(task_id));
            protocol_with_cause("Workflow stop request failed", error.to_cause())
        })
    }

    pub(super) fn await_background_tasks(
        &self,
        input: &ProviderAdapterV2AwaitBackgroundTasksInput,
    ) -> ProviderAdapterV2AwaitBackgroundTasksResult {
        let matched = native_id(&input.provider_thread)
            .map(|native_thread_id| {
                self.with_runtime(|runtime| {
                    runtime.await_background_tasks(native_thread_id, &input.task_ids, input.awaited)
                })
            })
            .unwrap_or_default();
        ProviderAdapterV2AwaitBackgroundTasksResult { matched }
    }

    /// `stopSubagent`: the outcome Claude confirmed, or `None` for a subagent that started again.
    pub(super) async fn stop_subagent(
        &self,
        input: ProviderAdapterV2StopSubagentInput,
    ) -> Result<Option<ProviderAdapterV2SubagentOutcome>, ProviderAdapterV2Error> {
        let task_id = input.native_task_id.as_str();
        let requested_at = input
            .requested_at
            .as_deref()
            .and_then(ortres_shared::date_parse::date_parse);
        let (stop, live, confirmed) = self.with_runtime(|runtime| {
            let stop = runtime.begin_subagent_stop(
                native_id(&input.provider_thread),
                input.provider_thread["appThreadId"].as_str(),
                task_id,
                requested_at,
            );
            let confirmed = matches!(stop, ClaudeSubagentStop::Requested { .. }).then(|| {
                lock(&self.background.awaited_stops)
                    .entry(task_id.to_owned())
                    .or_insert_with(|| watch::Sender::new(None))
                    .subscribe()
            });
            (stop, self.live(), confirmed)
        });
        let started_at = match stop {
            ClaudeSubagentStop::UnknownTask => {
                return Err(*protocol(
                    "Claude subagent has no known owning task to confirm its outcome.",
                ));
            }
            ClaudeSubagentStop::Restarted => return Ok(None),
            ClaudeSubagentStop::Confirmed(outcome) => return Ok(Some(subagent_outcome(outcome))),
            ClaudeSubagentStop::NoOwningQuery => {
                return Err(*protocol(
                    "Claude subagent has no live owning query with task stopping support.",
                ));
            }
            ClaudeSubagentStop::Requested { started_at } => started_at,
        };
        let (Some(live), Some(mut confirmed)) = (live, confirmed) else {
            return Err(*protocol(
                "Claude subagent has no live owning query with task stopping support.",
            ));
        };
        let waiting = async {
            live.query
                .stop_task(task_id)
                .await
                .map_err(|error| error.to_cause())?;
            let outcome = confirmed
                .wait_for(Option::is_some)
                .await
                .map_err(|error| failure("SessionClosed", &error))?;
            Ok::<_, Value>(outcome.clone())
        };
        let outcome = tokio::time::timeout(SUBAGENT_STOP_TIMEOUT, waiting)
            .await
            .unwrap_or_else(|elapsed| Err(failure("TimeoutError", &elapsed)));
        drop(confirmed);
        let unchanged = self.with_runtime(|runtime| {
            let mut stops = lock(&self.background.awaited_stops);
            if stops
                .get(task_id)
                .is_none_or(|waiting| waiting.receiver_count() == 0)
            {
                stops.remove(task_id);
                runtime.end_subagent_stop(task_id);
            }
            drop(stops);
            runtime.subagent_started_at(task_id) == started_at
        });
        match outcome {
            Ok(outcome) => Ok(outcome.filter(|_| unchanged).map(subagent_outcome)),
            Err(cause) => Err(protocol_with_cause(
                "Claude subagent Stop was not confirmed by a native outcome.",
                cause,
            )),
        }
    }
}

/// The continuation as orchestration takes it. One that never starts retires its wake.
pub(super) fn continuation_request(
    session: &Weak<SessionInner>,
    request: ClaudeContinuationRequest,
) -> ProviderContinuationRequest {
    let session = Weak::clone(session);
    let native_thread_id = request.native_thread_id;
    let token = request.token;
    let retire = Arc::new(move || -> EffectFuture<()> {
        let session = Weak::clone(&session);
        let native_thread_id = native_thread_id.clone();
        async move {
            if let Some(session) = session.upgrade() {
                session.with_runtime(|runtime| {
                    runtime.retire_offered_wake(&native_thread_id, token);
                });
            }
        }
        .boxed()
    });
    ProviderContinuationRequest {
        notification: request.notification,
        clear_if_current: Some(retire.clone()),
        on_run_ended_without_starting: Some(retire),
        ..ProviderContinuationRequest::new(
            request.thread_id,
            request.provider_thread_id,
            DRIVER,
            request.detail,
        )
    }
}

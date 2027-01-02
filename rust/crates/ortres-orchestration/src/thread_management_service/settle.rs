//! `settleAfterRun` and `settleThread`.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use ortres_store::thread_pull_requests::thread_pull_requests_of;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::{Value, json};

use super::errors::{ThreadManagementError, ThreadManagementFailure};
use super::reads::ProjectThread;
use super::runs::{cancelled_before_start, is_terminal, latest_run};
use super::wait::ThreadManagementWaitInput;
use super::{ThreadManagement, ThreadManagementOrchestrator, ThreadManagementService};
use crate::event_sink::stream::StreamInput;
use crate::orchestrator::mode_limit::{dispatch_mode_limit, with_dispatch_mode_limit};
use crate::orchestrator::prelude::{millis, number, required, strings, text};
use crate::orchestrator::{OrchestratorError, OrchestratorV2DispatchResult};

const SETTLE_AFTER_RUN_WAIT_MS: u64 = 24 * 60 * 60 * 1_000;

/// The input of `settleAfterRun`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettleAfterRunInput {
    pub project_id: String,
    pub thread_id: String,
    pub run_id: String,
}

/// The input of `settleThread`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettleThreadInput {
    pub thread_id: String,
    pub command_id: String,
    pub by_own_agent: bool,
}

/// What `settleThread` answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettleThreadResult {
    Settled { sequence: i64 },
    SettlesWhenTurnEnds,
}

impl SettleThreadResult {
    pub fn to_value(self) -> Value {
        match self {
            Self::Settled { sequence } => json!({ "sequence": sequence }),
            Self::SettlesWhenTurnEnds => json!({ "settlesWhenTurnEnds": true }),
        }
    }
}

/// What `archiveThread` answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveThreadResult {
    Archived { sequence: i64 },
    ArchivesWhenTurnEnds,
}

impl ArchiveThreadResult {
    pub fn to_value(self) -> Value {
        match self {
            Self::Archived { sequence } => json!({ "sequence": sequence }),
            Self::ArchivesWhenTurnEnds => json!({ "archivesWhenTurnEnds": true }),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CloseAction {
    Settle,
    Archive,
}

impl CloseAction {
    fn command_type(self) -> &'static str {
        match self {
            Self::Settle => "thread.settle",
            Self::Archive => "thread.archive",
        }
    }

    fn after_run_id(self, run_id: &str, sequence: f64) -> String {
        let name = match self {
            Self::Settle => "settle-after-run",
            Self::Archive => "archive-after-run",
        };
        format!("server:{name}:{run_id}:{sequence}")
    }
}

enum CloseThreadResult {
    Closed { sequence: i64 },
    ClosesWhenTurnEnds,
}

fn ids(rows: &[&Value], key: &str) -> Option<Vec<String>> {
    let texts = rows.iter().map(|row| required(row, key).to_owned());
    Some(texts.collect())
}

/// Whether the guarded settle was refused because a notification started between the projection
/// read and the dispatch.
fn lost_race(settled: &Result<OrchestratorV2DispatchResult, ThreadManagementFailure>) -> bool {
    matches!(
        settled,
        Err(error @ ThreadManagementFailure::Orchestrator(
            OrchestratorError::Dispatch { .. }
                | OrchestratorError::CommandPreviouslyRejected { .. }
        )) if !error.is_defect()
    )
}

impl<O: ThreadManagementOrchestrator> ThreadManagement<O> {
    /// `settleAfterRun`. Waits for the agent's run and automatic follow-ups before settling. A new
    /// user turn or an unsuccessful ending leaves the thread active.
    pub async fn settle_after_run(
        &self,
        input: &SettleAfterRunInput,
    ) -> Result<(), ThreadManagementFailure> {
        self.close_after_run(CloseAction::Settle, input).await
    }

    /// `archiveAfterRun`. Archives the thread once the agent's run and automatic follow-ups end;
    /// the same cancellations and holds as `settleAfterRun` leave the thread open.
    pub async fn archive_after_run(
        &self,
        input: &SettleAfterRunInput,
    ) -> Result<(), ThreadManagementFailure> {
        self.close_after_run(CloseAction::Archive, input).await
    }

    async fn close_after_run(
        &self,
        action: CloseAction,
        input: &SettleAfterRunInput,
    ) -> Result<(), ThreadManagementFailure> {
        let requested_at = self.services.clock.now();
        let thread = ProjectThread {
            project_id: &input.project_id,
            thread_id: &input.thread_id,
        };
        let waited = self
            .wait_for_thread(&ThreadManagementWaitInput {
                project_id: input.project_id.clone(),
                thread_id: input.thread_id.clone(),
                run_id: Some(input.run_id.clone()),
                timeout_ms: SETTLE_AFTER_RUN_WAIT_MS,
                ..ThreadManagementWaitInput::default()
            })
            .await?;
        let Some(run) = waited
            .run
            .filter(|run| text(run, "status") == Some("completed"))
        else {
            return Ok(());
        };
        // A message steered into this run and read after the request supersedes it.
        let read = self
            .get_project_thread_records(
                thread,
                &[ProjectionRecordField::TurnItems],
                ProjectionRecordFilter {
                    turn_item_run_ids: Some(vec![Some(required(&run, "id").to_owned())]),
                    turn_item_types: strings(&["user_message"]),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await?;
        let steered = read.turn_items.iter().any(|item| {
            text(item, "type") == Some("user_message")
                && matches!(
                    text(item, "inputIntent"),
                    Some("steer" | "promoted_queued_to_steer")
                )
                && !item["completedAt"].is_null()
                && millis(item, "completedAt") >= requested_at
        });
        if steered {
            return Ok(());
        }
        let orchestrator = &self.services.orchestrator;
        let after_sequence = orchestrator
            .get_thread_event_sequence(&input.thread_id)
            .await?;
        let settles = async {
            let mut updates = orchestrator.stream_stored_events_from(StreamInput {
                thread_id: Some(input.thread_id.clone()),
                after_sequence: Some(after_sequence),
                event_type: Some("run.updated".to_owned()),
                bounded: true,
            });
            while !self.try_close(action, input, &run, requested_at).await? {
                match updates.next().await {
                    Some(update) => update?,
                    None => break,
                };
            }
            Ok(())
        };
        let limit = Duration::from_millis(SETTLE_AFTER_RUN_WAIT_MS);
        self.within(limit, settles).await.unwrap_or(Ok(()))
    }

    /// `trySettle`: whether there is nothing left to wait for, settled or not.
    async fn try_close(
        &self,
        action: CloseAction,
        input: &SettleAfterRunInput,
        run: &Value,
        requested_at: i64,
    ) -> Result<bool, ThreadManagementFailure> {
        let thread = ProjectThread {
            project_id: &input.project_id,
            thread_id: &input.thread_id,
        };
        let sequence = self
            .services
            .orchestrator
            .get_thread_event_sequence(&input.thread_id)
            .await?;
        let records = self
            .get_project_thread_records(
                thread,
                &[ProjectionRecordField::Runs],
                ProjectionRecordFilter::default(),
            )
            .await?;
        // Settling ends every watch; one the agent started after asking to settle must outlive it.
        let hosts = self.services.change_request_hosts.as_ref();
        let links = thread_pull_requests_of(hosts, &records.thread);
        if links.iter().any(|link| {
            link.get("watch")
                .is_some_and(|watch| millis(watch, "startedAt") >= requested_at)
        }) {
            return Ok(true);
        }
        let following = self.following_runs(thread, run, &records.runs).await?;
        if !following.is_empty() {
            let messages = self
                .get_project_thread_records(
                    thread,
                    &[ProjectionRecordField::Messages],
                    ProjectionRecordFilter {
                        message_run_ids: ids(&following, "id"),
                        message_roles: strings(&["user"]),
                        ..ProjectionRecordFilter::default()
                    },
                )
                .await?
                .messages;
            let automatic: HashSet<&str> = messages
                .iter()
                .filter(|message| {
                    text(message, "role") == Some("user")
                        && (message.get("notification").is_some()
                            || message.get("delegatedCompletion").is_some())
                })
                .map(|message| required(message, "id"))
                .collect();
            if messages
                .iter()
                .any(|message| !automatic.contains(required(message, "id")))
                || following
                    .iter()
                    .any(|run| !automatic.contains(required(run, "userMessageId")))
            {
                return Ok(true);
            }
            let is_queued = |run: &Value| text(run, "status") == Some("queued");
            if following
                .iter()
                .any(|run| !is_queued(run) && !is_terminal(run))
            {
                return Ok(false);
            }
            // A wake cancelled before it started (its result was already read in-turn) did nothing.
            if following.iter().any(|run| {
                !is_queued(run)
                    && text(run, "status") != Some("completed")
                    && !cancelled_before_start(run)
            }) {
                return Ok(true);
            }
        }
        let Some(latest) = latest_run(&records.runs) else {
            return Ok(true);
        };
        let command_id = action.after_run_id(&input.run_id, sequence);
        let command = match action {
            CloseAction::Settle => json!({
                "type": action.command_type(),
                "commandId": command_id,
                "threadId": input.thread_id,
                "expectedLatestRunId": latest["id"],
            }),
            CloseAction::Archive => json!({
                "type": action.command_type(),
                "commandId": command_id,
                "threadId": input.thread_id,
            }),
        };
        let closed = self.dispatch(&command).await;
        if lost_race(&closed) {
            return Ok(false);
        }
        closed?;
        Ok(true)
    }

    /// The runs after `run` that are a turn of their own. Send now cancels a queued run and moves
    /// its message into the running turn.
    async fn following_runs<'a>(
        &self,
        thread: ProjectThread<'_>,
        run: &Value,
        runs: &'a [Value],
    ) -> Result<Vec<&'a Value>, ThreadManagementError> {
        let is_cancelled = |run: &Value| text(run, "status") == Some("cancelled");
        let later = runs
            .iter()
            .filter(|candidate| number(candidate, "ordinal") > number(run, "ordinal"));
        let cancelled: Vec<&Value> = later.clone().filter(|run| is_cancelled(run)).collect();
        if cancelled.is_empty() {
            return Ok(later.collect());
        }
        let moved = self
            .get_project_thread_records(
                thread,
                &[ProjectionRecordField::Messages],
                ProjectionRecordFilter {
                    message_ids: ids(&cancelled, "userMessageId"),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await?
            .messages;
        let steered: HashSet<&str> = moved
            .iter()
            .filter(|message| message["runId"] == run["id"])
            .map(|message| required(message, "id"))
            .collect();
        Ok(later
            .filter(|run| !is_cancelled(run) || !steered.contains(required(run, "userMessageId")))
            .collect())
    }
}

impl<O: ThreadManagementOrchestrator> ThreadManagementService<O> {
    /// `settleThread`. An agent that settles its own thread is still in its turn, so the thread
    /// settles once that ends.
    pub async fn settle_thread(
        &self,
        input: &SettleThreadInput,
    ) -> Result<SettleThreadResult, ThreadManagementFailure> {
        Ok(match self.close_thread(CloseAction::Settle, input).await? {
            CloseThreadResult::Closed { sequence } => SettleThreadResult::Settled { sequence },
            CloseThreadResult::ClosesWhenTurnEnds => SettleThreadResult::SettlesWhenTurnEnds,
        })
    }

    /// `archiveThread`. An agent that archives its own thread is still in its turn, so the thread
    /// is archived once that ends.
    pub async fn archive_thread(
        &self,
        input: &SettleThreadInput,
    ) -> Result<ArchiveThreadResult, ThreadManagementFailure> {
        Ok(
            match self.close_thread(CloseAction::Archive, input).await? {
                CloseThreadResult::Closed { sequence } => {
                    ArchiveThreadResult::Archived { sequence }
                }
                CloseThreadResult::ClosesWhenTurnEnds => ArchiveThreadResult::ArchivesWhenTurnEnds,
            },
        )
    }

    async fn close_thread(
        &self,
        action: CloseAction,
        input: &SettleThreadInput,
    ) -> Result<CloseThreadResult, ThreadManagementFailure> {
        let shell = if input.by_own_agent {
            let orchestrator = &self.services.orchestrator;
            orchestrator.get_thread_shell(&input.thread_id).await?
        } else {
            None
        };
        if let Some(shell) = &shell
            && let Some(active_run_id) = text(shell, "activeRunId")
        {
            let after_run = SettleAfterRunInput {
                project_id: required(shell, "projectId").to_owned(),
                thread_id: required(shell, "id").to_owned(),
                run_id: active_run_id.to_owned(),
            };
            let management = Arc::clone(&self.management);
            let closes = async move {
                let closed = match action {
                    CloseAction::Settle => management.settle_after_run(&after_run).await,
                    CloseAction::Archive => management.archive_after_run(&after_run).await,
                };
                if let Err(error) = closed {
                    let thread_id = &after_run.thread_id;
                    let verb = match action {
                        CloseAction::Settle => "settle",
                        CloseAction::Archive => "archive",
                    };
                    tracing::warn!(
                        thread_id,
                        %error,
                        verb,
                        "could not close the thread after its run"
                    );
                }
            };
            // A spawned task does not inherit the caller's limit, as a fiber does.
            match dispatch_mode_limit() {
                Some(limit) => {
                    let limited = with_dispatch_mode_limit(limit, closes);
                    self.layer_scope.fork(limited)
                }
                None => self.layer_scope.fork(closes),
            };
            return Ok(CloseThreadResult::ClosesWhenTurnEnds);
        }
        let closed = self
            .dispatch(&json!({
                "type": action.command_type(),
                "commandId": input.command_id,
                "threadId": input.thread_id,
            }))
            .await?;
        Ok(CloseThreadResult::Closed {
            sequence: closed.sequence,
        })
    }
}

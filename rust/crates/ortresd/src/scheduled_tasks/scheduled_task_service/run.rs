//! Runs: the due tick, one run from reservation to record, and what a restart leaves behind.

use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures::FutureExt;
use ortres_orchestration::orchestrator::{dispatch_mode_limit, with_dispatch_mode_limit};
use ortres_orchestration::restart_background_note::{
    ErrorTurnItemRef, Run, latest_root_provider_failure,
};
use ortres_orchestration::sql_client::SqlClient;
use ortres_orchestration::thread_launch_service::{ThreadLaunchInitialMessage, ThreadLaunchInput};
use ortres_orchestration::thread_management_service::{
    ThreadManagementSendInput, ThreadManagementSendMode, ThreadManagementWaitInput,
    is_terminal_run_status,
};
use ortres_shared::date_parse::date_parse;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use rusqlite::params;
use serde_json::Value;

use super::{Inner, ScheduledTask, ScheduledTaskError, SendFailure, format_iso, lock, store};
use super::{RunStatus, ThreadMode, scheduled_task_thread_mode};
use crate::scheduled_tasks::schedule::{DateTime, ScheduledTaskSchedule, is_missed_fixed_time_run};

const RUN_OUTCOME_WAIT_MS: u64 = 24 * 60 * 60 * 1_000;
const HELD_OCCURRENCE_ERROR: &str = "A previous occurrence is held in the thread queue. Resume or remove it to run this task again.";
/// How long a launch or send may take before the run is recorded as failed.
const DISPATCH_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const DISPATCH_TIMEOUT_ERROR: &str = "The scheduled run timed out while starting.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Trigger {
    Scheduled,
    Manual,
    Webhook,
}

impl Trigger {
    fn as_str(self) -> &'static str {
        match self {
            Self::Scheduled => "scheduled",
            Self::Manual => "manual",
            Self::Webhook => "webhook",
        }
    }
}

/// What a webhook delivery adds to a run.
#[derive(Clone)]
pub(super) struct WebhookRun {
    pub delivery_id: String,
    pub prompt: String,
    /// Set once the dispatch is out, so a later failure does not release its replay key.
    pub dispatched: Arc<AtomicBool>,
}

#[derive(Debug)]
pub(super) enum RunError {
    /// `WebhookDeliverySkipped`.
    Skipped(String),
    Failed(ScheduledTaskError),
}

impl From<ScheduledTaskError> for RunError {
    fn from(error: ScheduledTaskError) -> Self {
        Self::Failed(error)
    }
}

impl RunError {
    fn message(&self) -> &str {
        match self {
            Self::Skipped(_) => "WebhookDeliverySkipped",
            Self::Failed(error) => &error.message,
        }
    }
}

/// `ScheduledTaskRunNowResult` with the thread the run went to.
#[derive(Debug, Clone, PartialEq)]
pub struct RunNowResult {
    pub task: ScheduledTask,
    pub thread_id: Option<String>,
}

pub(super) struct RunResult {
    pub task: ScheduledTask,
    pub thread_id: Option<String>,
    pub dispatch_failed: bool,
}

impl RunResult {
    fn untouched(task: ScheduledTask) -> Self {
        Self {
            task,
            thread_id: None,
            dispatch_failed: false,
        }
    }
}

/// Holds the task in `activeRuns`, also when the run is dropped.
struct Reservation {
    inner: Arc<Inner>,
    task_id: String,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        lock(&self.inner.active_runs).remove(&self.task_id);
    }
}

/// The pause before a record that found the database busy is written again.
const WRITE_AGAIN: Duration = Duration::from_secs(1);

/// Whether another connection held the database past the busy timeout.
fn is_busy(cause: &rusqlite::Error) -> bool {
    matches!(
        cause.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
    )
}

pub(super) fn panic_message(panic: &(dyn std::any::Any + Send)) -> String {
    panic
        .downcast_ref::<&str>()
        .map(|message| (*message).to_owned())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "The task stopped unexpectedly.".to_owned())
}

/// `listDueTasks`.
pub async fn list_due_tasks(sql: &SqlClient, now: i64) -> rusqlite::Result<Vec<ScheduledTask>> {
    let now_iso = format_iso(now).unwrap_or_default();
    let rows = sql
        .read(|connection| store::due_rows(connection, &now_iso))
        .await?;
    let mut tasks = Vec::new();
    for row in &rows {
        match store::decode_row(row, None) {
            // `next_run_at` is freeform; skip unparseable values before they reach the poll.
            Ok(task)
                if task
                    .next_run_at
                    .as_deref()
                    .is_none_or(|next| date_parse(next).is_some()) =>
            {
                tasks.push(task);
            }
            Ok(_) => tracing::warn!(
                task_id = row.text("task_id"),
                "Skipping schedule task row with invalid next_run_at"
            ),
            Err(cause) => tracing::warn!(
                task_id = row.text("task_id"),
                %cause,
                "Skipping undecodable schedule task row"
            ),
        }
    }
    Ok(tasks)
}

/// The run of a send or a wait, as `latestRootProviderFailure` reads it.
fn error_turn_item(item: &Value) -> Option<ErrorTurnItemRef> {
    let text = |key: &str| item[key].as_str().map(str::to_owned);
    Some(ErrorTurnItemRef {
        id: text("id")?,
        run_id: text("runId"),
        node_id: text("nodeId"),
        status: text("status")?,
        ordinal: item["ordinal"].as_i64().unwrap_or_default(),
        updated_at: text("updatedAt")?,
        failure_class: item["failure"]["class"].as_str().map(str::to_owned),
    })
}

/// `latestRootProviderFailure(run, turnItems)?.message`.
fn provider_failure_message(run: &Value, turn_items: &[Value]) -> Option<String> {
    let run: Run = serde_json::from_value(run.clone()).ok()?;
    let errors: Vec<ErrorTurnItemRef> = turn_items.iter().filter_map(error_turn_item).collect();
    let id = &latest_root_provider_failure(&run, &errors)?.id;
    let item = turn_items.iter().find(|item| item["id"] == id.as_str())?;
    item["failure"]["message"].as_str().map(str::to_owned)
}

impl Inner {
    /// `nextRunAfterRun`: a one-time task counts from the run's start, so a manual run that began
    /// before its time does not use it up.
    fn next_run_after_run(
        &self,
        task: &ScheduledTask,
        last_run_at: Option<&str>,
        now: i64,
    ) -> Option<String> {
        let started = match task.schedule {
            ScheduledTaskSchedule::Once { .. } => last_run_at.and_then(date_parse),
            _ => None,
        };
        self.next_run_at(task.enabled, &task.schedule, started.unwrap_or(now))
    }

    /// `markRunning` for a due run, unless its row changed since `task` was read: another process
    /// on the same database may have taken the run, which `active_runs` does not show.
    async fn claim_due_run(
        &self,
        task: &ScheduledTask,
        started_at: &str,
        fire_key: &str,
    ) -> Result<bool, ScheduledTaskError> {
        let claimed = self.services.sql.run(|connection| {
            connection.execute(
                "UPDATE scheduled_tasks
        SET updated_at = ?1,
            last_run_at = ?1,
            last_run_webhook_delivery_id = NULL,
            last_run_fire_key = ?6,
            last_run_status = 'running',
            last_run_error = NULL
        WHERE task_id = ?2
          AND created_at = ?3
          AND next_run_at IS ?4
          AND last_run_at IS ?5
          AND last_run_status <> 'running'",
                params![
                    started_at,
                    task.id,
                    task.created_at,
                    task.next_run_at,
                    task.last_run_at,
                    fire_key
                ],
            )
        });
        claimed.await.map(|rows| rows > 0).map_err(|cause| {
            ScheduledTaskError::new("Could not mark schedule task as running.")
                .task(&task.id)
                .cause(cause)
        })
    }

    /// `markRunning`.
    async fn mark_running(
        &self,
        id: &str,
        started_at: &str,
        webhook_delivery_id: Option<&str>,
        fire_key: &str,
    ) -> Result<(), ScheduledTaskError> {
        let marked = self
            .services
            .sql
            .run(|connection| {
                connection.execute(
                    "UPDATE scheduled_tasks
        SET updated_at = ?1,
            last_run_at = ?1,
            last_run_webhook_delivery_id = ?2,
            last_run_fire_key = ?3,
            last_run_status = 'running',
            last_run_error = NULL
        WHERE task_id = ?4",
                    params![started_at, webhook_delivery_id, fire_key, id],
                )
            })
            .await
            .map_err(|cause| {
                ScheduledTaskError::new("Could not mark schedule task as running.")
                    .task(id)
                    .cause(cause)
            })?;
        if marked == 0 {
            return Err(ScheduledTaskError::new("Schedule task not found.").task(id));
        }
        Ok(())
    }

    /// `releaseStuckRun`: a failure between `markRunning` and the record must still write one, or
    /// the due filter skips the `running` row forever.
    async fn release_stuck_run(
        &self,
        task: &ScheduledTask,
        started_at: &str,
        message: &str,
        pending_delivery_id: Option<&str>,
    ) {
        let now = self.now();
        let source = match self.find_task(&task.id).await {
            Ok(None) => return,
            Ok(Some(stored)) => stored,
            Err(_) => task.clone(),
        };
        let next = self.next_run_after_run(&source, Some(started_at), now);
        let released = loop {
            let written = self
                .services
                .sql
                .run(|connection| {
                    connection.execute(
                        "UPDATE scheduled_tasks
          SET last_run_status = 'failed',
              last_run_error = ?1,
              last_run_fire_key = NULL,
              next_run_at = ?2,
              updated_at = ?3,
              run_count = run_count + CASE WHEN EXISTS (
                SELECT 1 FROM scheduled_task_webhook_pending
                WHERE delivery_id = ?4 AND state = 'running'
              ) THEN 0 ELSE 1 END
          WHERE task_id = ?5 AND last_run_status = 'running'",
                        params![message, next, format_iso(now), pending_delivery_id, task.id],
                    )
                })
                .await;
            match written {
                Err(cause) if is_busy(&cause) && self.is_open() => {
                    tokio::time::sleep(WRITE_AGAIN).await;
                }
                written => break written,
            }
        };
        match released {
            Ok(_) => self.notify_changed(),
            Err(cause) => tracing::warn!(
                task_id = %task.id,
                %cause,
                "Could not release stuck schedule task run"
            ),
        }
    }

    /// `queuedOccurrence`: whether the thread still queues a run this task sent, and whether it is
    /// held.
    async fn queued_occurrence(
        &self,
        task_id: &str,
        thread_id: &str,
    ) -> Result<Option<bool>, String> {
        let threads = &self.services.threads;
        let records = threads
            .get_thread_records(
                thread_id,
                &[ProjectionRecordField::Runs],
                ProjectionRecordFilter::default(),
            )
            .await?;
        let queued: Vec<&Value> = records
            .runs
            .iter()
            .filter(|run| run["status"] == "queued")
            .collect();
        if queued.is_empty() {
            return Ok(None);
        }
        let mut message_ids: Vec<String> = Vec::new();
        for id in queued
            .iter()
            .filter_map(|run| run["userMessageId"].as_str())
        {
            if !message_ids.iter().any(|known| known == id) {
                message_ids.push(id.to_owned());
            }
        }
        let filter = ProjectionRecordFilter {
            message_ids: Some(message_ids),
            ..ProjectionRecordFilter::default()
        };
        let messages = threads
            .get_thread_records(thread_id, &[ProjectionRecordField::Messages], filter)
            .await?
            .messages;
        let of_task = |run: &&&Value| {
            messages.iter().any(|message| {
                message["scheduledTaskId"] == task_id && message["id"] == run["userMessageId"]
            })
        };
        let occurrences: Vec<&&Value> = queued.iter().filter(of_task).collect();
        Ok((!occurrences.is_empty())
            .then(|| occurrences.iter().any(|run| run["queueHeld"] == true)))
    }

    /// `bindThread`. The run already started the thread, so a failed write only costs the binding.
    async fn bind_thread(&self, task: &ScheduledTask, thread_id: &str) {
        let bound: Result<(), String> = async {
            self.services
                .sql
                .run(|connection| {
                    connection.execute(
                        "UPDATE scheduled_tasks SET thread_id = ?1
          WHERE task_id = ?2 AND created_at = ?3
            AND project_id = ?4
            AND thread_id IS NULL AND thread_mode != 'new_thread'",
                        params![thread_id, task.id, task.created_at, task.project_id],
                    )
                })
                .await
                .map_err(|error| error.to_string())?;
            // A thread deleted before the binding landed already ran its task cleanup, so apply
            // it here; a later deletion finds the binding. An unconfirmed lookup keeps it.
            let shell = self.services.threads.get_thread_shell(thread_id).await?;
            if shell.is_none_or(|shell| !shell["deletedAt"].is_null()) {
                self.delete_for_thread(thread_id)
                    .await
                    .map_err(|error| error.message)?;
            }
            Ok(())
        }
        .await;
        if let Err(cause) = bound {
            tracing::warn!(%cause, "Could not bind a scheduled task to its first thread.");
        }
    }

    /// `recordRunOutcome`: a dispatch is recorded once the message is accepted; the provider can
    /// still reject the turn, so follow the run. A one-time task whose turn completed at or after
    /// its `runAt` is spent, so it is removed; its thread stays.
    async fn record_run_outcome(
        &self,
        task_id: &str,
        started_at: &str,
        thread_id: &str,
        message_id: &str,
    ) -> Result<(), String> {
        let threads = &self.services.threads;
        let Some(shell) = threads.get_thread_shell(thread_id).await? else {
            return Ok(());
        };
        let project_id = shell["projectId"].as_str().unwrap_or_default();
        let records = threads
            .get_project_thread_records(
                project_id,
                thread_id,
                &[ProjectionRecordField::Runs],
                ProjectionRecordFilter::default(),
            )
            .await?;
        let Some(dispatched) = records
            .runs
            .iter()
            .find(|run| run["userMessageId"] == message_id)
        else {
            return Ok(());
        };
        let run = threads
            .wait_for_thread(ThreadManagementWaitInput {
                project_id: project_id.to_owned(),
                thread_id: thread_id.to_owned(),
                run_id: dispatched["id"].as_str().map(str::to_owned),
                timeout_ms: RUN_OUTCOME_WAIT_MS,
                until_delegated_work_settled: false,
                until_output: false,
                until_input: false,
            })
            .await?;
        let Some(run) = run else {
            return Ok(());
        };
        let status = run["status"].as_str().unwrap_or_default();
        if !is_terminal_run_status(status) {
            return Ok(());
        }
        let sql = &self.services.sql;
        if status == "completed" {
            let removed = sql
                .run(|connection| {
                    connection.execute(
                        "DELETE FROM scheduled_tasks
          WHERE task_id = ?1 AND last_run_at = ?2
            AND last_run_status = 'succeeded' AND next_run_at IS NULL
            AND json_extract(schedule_json, '$.type') = 'once'
            AND julianday(last_run_at) >= julianday(json_extract(schedule_json, '$.runAt'))",
                        params![task_id, started_at],
                    )
                })
                .await
                .map_err(|error| error.to_string())?;
            if removed > 0 {
                self.notify_changed();
            }
            return Ok(());
        }
        let run_id = run["id"].as_str().unwrap_or_default().to_owned();
        // Only the run's failed errors feed `latestRootProviderFailure`; a long-lived task thread
        // holds tens of thousands of items.
        let filter = ProjectionRecordFilter {
            message_ids: Some(vec![message_id.to_owned()]),
            turn_item_run_id: Some(run_id.clone()),
            turn_item_types: Some(vec!["error".to_owned()]),
            turn_item_statuses: Some(vec!["failed".to_owned()]),
            ..ProjectionRecordFilter::default()
        };
        let records = threads
            .get_project_thread_records(
                project_id,
                thread_id,
                &[
                    ProjectionRecordField::TurnItems,
                    ProjectionRecordField::Messages,
                ],
                filter,
            )
            .await?;
        // A queued message promoted to a steer cancels its run and joins the active one.
        if status == "cancelled"
            && records
                .messages
                .iter()
                .find(|message| message["id"] == message_id)
                .is_none_or(|message| message["runId"] != run_id.as_str())
        {
            return Ok(());
        }
        let error = provider_failure_message(&run, &records.turn_items).unwrap_or_else(|| {
            match status {
                "failed" => "The run failed.",
                "interrupted" => "The run was stopped.",
                "cancelled" => "The run was cancelled.",
                _ => "The run was rolled back.",
            }
            .to_owned()
        });
        let updated = sql
            .run(|connection| {
                connection.execute(
                    "UPDATE scheduled_tasks
        SET last_run_status = 'failed', last_run_error = ?1
        WHERE task_id = ?2 AND last_run_at = ?3
          AND (last_run_status = 'succeeded'
            OR (last_run_status = 'failed' AND last_run_error = ?4))",
                    params![error, task_id, started_at, HELD_OCCURRENCE_ERROR],
                )
            })
            .await
            .map_err(|error| error.to_string())?;
        if updated > 0 {
            self.notify_changed();
        }
        Ok(())
    }

    /// `sendBound`: a bound thread can move to another project while this fires. Follow it; one
    /// move needs at most two retries, and the same ids replay safely.
    async fn send_bound(
        &self,
        task: &ScheduledTask,
        thread_id: &str,
        command_id: &str,
        message_id: &str,
        prompt: &str,
    ) -> Result<(), String> {
        let threads = &self.services.threads;
        let mut project_id = task.project_id.clone();
        let mut retries = 2;
        loop {
            let failure = threads
                .send_to_thread(ThreadManagementSendInput {
                    project_id: project_id.clone(),
                    command_id: command_id.to_owned(),
                    thread_id: thread_id.to_owned(),
                    message_id: message_id.to_owned(),
                    scheduled_task_id: Some(task.id.clone()),
                    sender_thread_id: None,
                    linked_sender: None,
                    text: prompt.to_owned(),
                    attachments: Vec::new(),
                    model_selection: None,
                    mode: ThreadManagementSendMode::Queue,
                    fresh_context: scheduled_task_thread_mode(task) == ThreadMode::FreshSession,
                    output_schema: None,
                    created_by: task.created_by.clone(),
                    creation_source: task.creation_source.clone(),
                })
                .await;
            let message = match failure {
                Ok(()) => return Ok(()),
                Err(SendFailure::Failed(message)) => return Err(message),
                Err(SendFailure::ThreadNotFound(message)) => message,
            };
            if retries == 0 {
                return Err(message);
            }
            retries -= 1;
            let shell = threads.get_thread_shell(thread_id).await.ok().flatten();
            match shell.as_ref().and_then(|shell| shell["projectId"].as_str()) {
                Some(moved) if moved != project_id => project_id = moved.to_owned(),
                _ => return Err(message),
            }
        }
    }

    /// Launches or sends, answering the thread the prompt went to.
    async fn dispatch(
        &self,
        task: &ScheduledTask,
        command_id: &str,
        message_id: &str,
        prompt: &str,
    ) -> Result<String, String> {
        if let Some(thread_id) = &task.thread_id {
            // The stored selection only seeds fresh threads. A bound run follows the thread's
            // current provider, so it passes none.
            self.send_bound(task, thread_id, command_id, message_id, prompt)
                .await?;
            return Ok(thread_id.clone());
        }
        let thread_id = self
            .services
            .threads
            .launch(ThreadLaunchInput {
                command_id: command_id.to_owned(),
                thread_id: None,
                reuse_existing_thread: false,
                project_id: task.project_id.clone(),
                title: task.title.clone(),
                generate_title: false,
                title_renamed: false,
                model_selection: task.model_selection.clone(),
                runtime_mode: task.runtime_mode,
                interaction_mode: task.interaction_mode,
                workspace_strategy: task.workspace_strategy.clone(),
                agent_profile_id: None,
                initial_message: Some(ThreadLaunchInitialMessage {
                    message_id: Some(message_id.to_owned()),
                    scheduled_task_id: Some(task.id.clone()),
                    text: prompt.to_owned(),
                    ..ThreadLaunchInitialMessage::default()
                }),
                imported_native_thread: None,
                created_by: task.created_by.clone(),
                creation_source: task.creation_source.clone(),
                link_origin: None,
                delegated_from: None,
                workflow_run: None,
            })
            .await?;
        if scheduled_task_thread_mode(task) != ThreadMode::NewThread {
            self.bind_thread(task, &thread_id).await;
        }
        Ok(thread_id)
    }

    /// The record of a finished dispatch, in one transaction so that an edit cannot land between
    /// reading the schedule and writing the next run computed from it.
    #[allow(clippy::too_many_arguments)]
    async fn record_run(
        &self,
        task: &ScheduledTask,
        started_at: i64,
        completed_at: i64,
        status: RunStatus,
        error: Option<&str>,
        webhook: Option<&WebhookRun>,
    ) -> Result<(ScheduledTask, bool), ScheduledTaskError> {
        // Read first: it reads files, and the transaction holds SQLite's writer lock.
        let origin = self.webhook_origin().await;
        let started_iso = format_iso(started_at).unwrap_or_default();
        let failed = |cause: rusqlite::Error| {
            let message = if webhook.is_none() {
                "Could not record schedule task run."
            } else {
                "Could not record webhook completion."
            };
            ScheduledTaskError::new(message).task(&task.id).cause(cause)
        };
        let sql = &self.services.sql;
        loop {
            let transaction = async {
                let current = sql
                    .run(|connection| store::get_rows(connection, &task.id))
                    .await?
                    .first()
                    .map(|row| store::decode_row(row, origin.as_deref()))
                    .transpose()
                    .map_err(Recording::Decode)?;
                let source = current.clone().unwrap_or_else(|| task.clone());
                let from = match source.schedule {
                    // A manual run that starts before a one-time run must not use it up.
                    ScheduledTaskSchedule::Once { .. } => started_at,
                    _ => completed_at,
                };
                let completed = ScheduledTask {
                    updated_at: format_iso(completed_at).unwrap_or_default(),
                    last_run_at: Some(started_iso.clone()),
                    next_run_at: self.next_run_at(source.enabled, &source.schedule, from),
                    last_run_status: status,
                    last_run_error: error.map(str::to_owned),
                    run_count: source.run_count + 1,
                    ..source
                };
                let Some(current) = current else {
                    return Ok((completed, false));
                };
                let written = sql
                    .run(|connection| {
                        if let Some(webhook) = webhook {
                            let pending = connection
                                .prepare(
                                    "SELECT 1 FROM scheduled_task_webhook_pending WHERE delivery_id = ?1",
                                )?
                                .exists(params![webhook.delivery_id])?;
                            if pending {
                                let state = if status == RunStatus::Succeeded {
                                    "completed"
                                } else {
                                    "failed"
                                };
                                let counted = connection.execute(
                                    "UPDATE scheduled_task_webhook_pending SET state = ?1
                    WHERE delivery_id = ?2 AND state NOT IN ('completed', 'failed')",
                                    params![state, webhook.delivery_id],
                                )?;
                                if counted == 0 {
                                    return Ok(false);
                                }
                            }
                        }
                        // `started_at` in the guard keeps this off a row this run did not mark: a
                        // task deleted mid-run and recreated under the same id is not stamped.
                        connection
                            .execute(
                                "UPDATE scheduled_tasks
            SET updated_at = ?1,
                next_run_at = ?2,
                last_run_status = ?3,
                last_run_error = ?4,
                last_run_fire_key = NULL,
                run_count = run_count + 1
            WHERE task_id = ?5
              AND last_run_status = 'running'
              AND last_run_at = ?6",
                                params![
                                    completed.updated_at,
                                    completed.next_run_at,
                                    status.as_str(),
                                    error,
                                    task.id,
                                    started_iso
                                ],
                            )
                            .map(|rows| rows > 0)
                    })
                    .await?;
                // A row recreated mid-run is not this run's, so report what is stored.
                Ok((if written { completed } else { current }, written))
            };
            match sql.with_transaction(transaction).await {
                Ok(recorded) => return Ok(recorded),
                // Left unrecorded the task would read as running until a restart.
                Err(Recording::Sql(cause)) if is_busy(&cause) && self.is_open() => {
                    tokio::time::sleep(WRITE_AGAIN).await;
                }
                Err(Recording::Decode(error)) => return Err(error),
                Err(Recording::Sql(cause)) => return Err(failed(cause)),
            }
        }
    }

    /// The part of `runTask` that runs while the task is reserved.
    async fn run_reserved(
        self: &Arc<Self>,
        task: &ScheduledTask,
        trigger: Trigger,
        webhook: Option<&WebhookRun>,
        started_at: i64,
        forced_fire_key: Option<String>,
    ) -> Result<RunResult, RunError> {
        let started_iso = format_iso(started_at).unwrap_or_default();
        // Re-read stale poll snapshots so deleted, paused or postponed tasks cannot fire.
        let Some(active) = self.find_task(&task.id).await? else {
            if webhook.is_some() {
                return Err(RunError::Skipped(
                    "The task was deleted before this delivery ran.".to_owned(),
                ));
            }
            if trigger != Trigger::Scheduled {
                return Err(ScheduledTaskError::new("Schedule task not found.")
                    .task(&task.id)
                    .into());
            }
            return Ok(RunResult::untouched(task.clone()));
        };
        if let Some(webhook) = webhook {
            let completed = self
                .services
                .sql
                .read(|connection| {
                    connection
                        .prepare(
                            "SELECT 1 FROM scheduled_task_webhook_pending WHERE delivery_id = ?1 AND state = 'completed'",
                        )?
                        .exists(params![webhook.delivery_id])
                })
                .await
                .map_err(|cause| {
                    ScheduledTaskError::new("Could not start webhook run.")
                        .task(&task.id)
                        .cause(cause)
                })?;
            if completed {
                return Ok(RunResult::untouched(ScheduledTask {
                    last_run_status: RunStatus::Succeeded,
                    ..active
                }));
            }
        }
        if trigger == Trigger::Scheduled {
            let due = active.next_run_at.as_deref().and_then(date_parse);
            if !active.enabled || due.is_none_or(|due| due > started_at) {
                return Ok(RunResult::untouched(active));
            }
            // A thread that stays busy would otherwise collect one copy of the prompt per
            // interval. A failed read falls through to the normal send.
            if !matches!(active.schedule, ScheduledTaskSchedule::Once { .. })
                && let Some(thread_id) = &active.thread_id
                && let Ok(Some(held)) = self.queued_occurrence(&active.id, thread_id).await
            {
                self.reschedule_missed_run(
                    &active,
                    started_at,
                    "previous occurrence still queued",
                    held.then_some(HELD_OCCURRENCE_ERROR),
                )
                .await?;
                return Ok(RunResult::untouched(active));
            }
        }
        // Reject queued deliveries after pause, same-id recreation or trigger changes.
        if webhook.is_some() {
            let reason = if active.created_at != task.created_at {
                Some("The task was replaced before this delivery ran.".to_owned())
            } else if !matches!(active.schedule, ScheduledTaskSchedule::Webhook { .. }) {
                Some("The task's trigger changed before this delivery ran.".to_owned())
            } else if let Some(block) = &self.webhook_policy_block {
                Some(block.clone())
            } else if !active.enabled {
                Some("The task was paused before this delivery ran.".to_owned())
            } else {
                None
            };
            if let Some(reason) = reason {
                return Err(RunError::Skipped(reason));
            }
        }

        let fire_key = forced_fire_key.unwrap_or_else(|| match webhook {
            None => format!("{}:{}:{}", active.id, started_at, trigger.as_str()),
            Some(webhook) => format!("{}:webhook:{}", active.id, webhook.delivery_id),
        });
        match webhook {
            None if trigger == Trigger::Scheduled => {
                if !self.claim_due_run(&active, &started_iso, &fire_key).await? {
                    return Ok(RunResult::untouched(active));
                }
            }
            None => {
                self.mark_running(&active.id, &started_iso, None, &fire_key)
                    .await?
            }
            Some(webhook) => {
                let sql = &self.services.sql;
                sql.with_transaction(async {
                    self.mark_running(
                        &active.id,
                        &started_iso,
                        Some(&webhook.delivery_id),
                        &fire_key,
                    )
                    .await
                    .map_err(Recording::Decode)?;
                    // Recovery must tell this delivery from other windows waiting on the task.
                    sql.run(|connection| {
                        connection.execute(
                            "UPDATE scheduled_task_webhook_pending SET state = 'running' WHERE delivery_id = ?1",
                            params![webhook.delivery_id],
                        )
                    })
                    .await?;
                    Ok::<_, Recording>(())
                })
                .await
                .map_err(|error| {
                    let failed =
                        ScheduledTaskError::new("Could not start webhook run.").task(&task.id);
                    match error {
                        Recording::Decode(error) => failed.cause(error),
                        Recording::Sql(cause) => failed.cause(cause),
                    }
                })?;
            }
        }
        self.notify_changed();

        let command_id = format!("scheduled-task:{fire_key}");
        let message_id = format!("scheduled-task-message:{fire_key}");
        let prompt = webhook.map_or(active.prompt.as_str(), |webhook| &webhook.prompt);
        // A panic too must reach the record, and a dispatch that never returns must still fail
        // the run instead of holding its reservation and the due tick.
        let dispatch = AssertUnwindSafe(self.dispatch(&active, &command_id, &message_id, prompt))
            .catch_unwind();
        let result = match tokio::time::timeout(DISPATCH_TIMEOUT, dispatch).await {
            Ok(result) => result.unwrap_or_else(|panic| Err(panic_message(panic.as_ref()))),
            Err(_) => Err(DISPATCH_TIMEOUT_ERROR.to_owned()),
        };

        if let Some(webhook) = webhook
            && result.is_ok()
        {
            webhook.dispatched.store(true, Ordering::SeqCst);
        }
        let status = if result.is_ok() {
            RunStatus::Succeeded
        } else {
            RunStatus::Failed
        };
        let error = result.as_ref().err().map(String::as_str);
        let (recorded, written) = self
            .record_run(task, started_at, self.now(), status, error, webhook)
            .await?;
        if written {
            self.notify_changed();
        }
        let thread_id = result.ok();
        if written
            && let Some(thread_id) = &thread_id
            && let Some(scope) = self.scope.upgrade()
        {
            let inner = Arc::clone(self);
            let task_id = active.id.clone();
            let thread_id = thread_id.clone();
            scope.spawn(async move {
                let recorded = inner
                    .record_run_outcome(&task_id, &started_iso, &thread_id, &message_id)
                    .await;
                if let Err(cause) = recorded {
                    tracing::warn!(%task_id, %cause, "Could not record scheduled run outcome");
                }
            });
        }
        // The stored row can belong to a replacement, so report this dispatch separately.
        Ok(RunResult {
            task: recorded,
            dispatch_failed: thread_id.is_none(),
            thread_id,
        })
    }

    pub(super) async fn run_owned(
        self: Arc<Self>,
        task: ScheduledTask,
        trigger: Trigger,
        webhook: Option<WebhookRun>,
        fire_key: Option<String>,
    ) -> Result<RunResult, RunError> {
        // Read before reserving: nothing between the reservation and its release may fail.
        let started_at = self.now();
        if !lock(&self.active_runs).insert(task.id.clone()) {
            if trigger != Trigger::Scheduled {
                return Err(ScheduledTaskError::new("Schedule task is already running.")
                    .task(&task.id)
                    .into());
            }
            return Ok(RunResult::untouched(task));
        }
        let _reservation = Reservation {
            inner: Arc::clone(&self),
            task_id: task.id.clone(),
        };
        let run = self.run_reserved(&task, trigger, webhook.as_ref(), started_at, fire_key);
        let outcome = AssertUnwindSafe(run)
            .catch_unwind()
            .await
            .unwrap_or_else(|panic| {
                Err(ScheduledTaskError::new(panic_message(panic.as_ref()))
                    .task(&task.id)
                    .into())
            });
        if let Err(error) = &outcome {
            self.release_stuck_run(
                &task,
                &format_iso(started_at).unwrap_or_default(),
                error.message(),
                webhook.as_ref().map(|webhook| webhook.delivery_id.as_str()),
            )
            .await;
        }
        outcome
    }

    /// `runTask`. It runs in the service's scope: a caller that goes away leaves the run to
    /// finish and record itself. A service that is dropped aborts it, and the next start resets
    /// the `running` row.
    pub(super) async fn run_task(
        self: &Arc<Self>,
        task: ScheduledTask,
        trigger: Trigger,
        webhook: Option<WebhookRun>,
        fire_key: Option<String>,
    ) -> Result<RunResult, RunError> {
        let stopped = || ScheduledTaskError::new("Could not run schedule task.").task(&task.id);
        let Some(scope) = self.scope.upgrade() else {
            return Err(stopped().into());
        };
        let failure = stopped();
        let (answer, answered) = tokio::sync::oneshot::channel();
        let inner = Arc::clone(self);
        let limit = dispatch_mode_limit();
        scope.spawn_critical(async move {
            // A task does not inherit the caller's limit, which the dispatch must be held to.
            let run = inner.run_owned(task, trigger, webhook, fire_key);
            let result = match limit {
                Some(limit) => with_dispatch_mode_limit(limit, run).await,
                None => run.await,
            };
            // Nobody left to tell is not an error: the record is written.
            let _ = answer.send(result);
        });
        drop(scope);
        answered.await.unwrap_or_else(|_| Err(failure.into()))
    }

    /// `rescheduleMissedRun`. `task` can be a stale batch snapshot; a run or edit since then
    /// already moved the row on.
    async fn reschedule_missed_run(
        &self,
        task: &ScheduledTask,
        now: i64,
        reason: &str,
        run_error: Option<&str>,
    ) -> Result<(), ScheduledTaskError> {
        let next = self.next_run_at(task.enabled, &task.schedule, now);
        tracing::info!(
            task_id = %task.id,
            reason,
            missed_run_at = ?task.next_run_at,
            rescheduled_to = ?next,
            "Skipping schedule task run"
        );
        let failure = if run_error.is_some() {
            ", last_run_status = CASE
                    WHEN last_run_status IS ?6 AND last_run_error IS ?7
                    THEN 'failed' ELSE last_run_status END,
                  last_run_error = CASE
                    WHEN last_run_status IS ?6 AND last_run_error IS ?7
                    THEN ?8 ELSE last_run_error END"
        } else {
            ""
        };
        let statement = format!(
            "UPDATE scheduled_tasks
        SET next_run_at = ?1,
            updated_at = ?2
            {failure}
        WHERE task_id = ?3
          AND next_run_at IS ?4
          AND last_run_at IS ?5"
        );
        let now_iso = format_iso(now);
        let updated = self
            .services
            .sql
            .run(|connection| match run_error {
                None => connection.execute(
                    &statement,
                    params![next, now_iso, task.id, task.next_run_at, task.last_run_at],
                ),
                Some(run_error) => connection.execute(
                    &statement,
                    params![
                        next,
                        now_iso,
                        task.id,
                        task.next_run_at,
                        task.last_run_at,
                        task.last_run_status.as_str(),
                        task.last_run_error,
                        run_error
                    ],
                ),
            })
            .await
            .map_err(|cause| {
                ScheduledTaskError::new("Could not reschedule missed schedule task run.")
                    .task(&task.id)
                    .cause(cause)
            })?;
        if updated > 0 {
            self.notify_changed();
        }
        Ok(())
    }

    /// Whether the service still takes work, so that a retry is worth another try.
    pub(super) fn is_open(&self) -> bool {
        self.scope.upgrade().is_some_and(|scope| !scope.is_closed())
    }

    /// `runDueTasks`.
    pub(super) async fn run_due_tasks(self: &Arc<Self>) -> Result<(), ScheduledTaskError> {
        if self.scope.upgrade().is_none_or(|scope| scope.is_closed()) {
            return Ok(());
        }
        let now = self.now();
        let read_version = {
            let hint = lock(&self.due_tasks);
            if hint.is_idle(now) {
                return Ok(());
            }
            hint.version()
        };
        let could_not_list = |cause: rusqlite::Error| {
            ScheduledTaskError::new("Could not list schedule tasks.").cause(cause)
        };
        let next: Option<String> = self
            .services
            .sql
            .read(|connection| {
                connection.query_row(
                    "SELECT MIN(next_run_at) AS next_run_at FROM scheduled_tasks
        WHERE enabled = 1 AND next_run_at IS NOT NULL AND last_run_status <> 'running'",
                    [],
                    |row| row.get(0),
                )
            })
            .await
            .map_err(could_not_list)?;
        // Compared as text like `list_due_tasks`: expanded years (`+011533-…`) sort first but
        // parse far ahead.
        let now_iso = format_iso(now).unwrap_or_default();
        if next.as_deref().is_none_or(|next| next > now_iso.as_str()) {
            let due = match next.as_deref() {
                None => Some(i64::MAX),
                Some(next) => date_parse(next),
            };
            if let Some(due) = due.filter(|due| *due > now) {
                lock(&self.due_tasks).record(read_version, due, now);
            }
            return Ok(());
        }
        let tasks = list_due_tasks(&self.services.sql, now)
            .await
            .map_err(could_not_list)?;
        for task in tasks {
            // Closed meanwhile: the rest stays due for the next start.
            if !self.is_open() {
                return Ok(());
            }
            let Some(due) = task.next_run_at.as_deref().and_then(date_parse) else {
                continue;
            };
            let Some(scope) = self.scope.upgrade() else {
                return Ok(());
            };
            let task_id = task.id.clone();
            let missed = is_missed_fixed_time_run(&task.schedule, DateTime(due), DateTime(now));
            let inner = Arc::clone(self);
            // Each due task runs on its own; a slow or hung dispatch must not hold back the rest.
            scope.spawn(async move {
                let ran = if missed {
                    inner
                        .reschedule_missed_run(
                            &task,
                            now,
                            "missed",
                            Some(
                                "Missed a scheduled run because the server was not running at that time.",
                            ),
                        )
                        .await
                        .map_err(RunError::from)
                } else {
                    inner
                        .run_task(task, Trigger::Scheduled, None, None)
                        .await
                        .map(|_| ())
                };
                if let Err(cause) = ran {
                    tracing::warn!(%task_id, ?cause, "Scheduled task run failed");
                }
            });
        }
        Ok(())
    }

    /// `runNow`.
    pub(super) async fn run_now(
        self: &Arc<Self>,
        id: &str,
    ) -> Result<RunNowResult, ScheduledTaskError> {
        let task = self.load_task(id).await?;
        if matches!(task.schedule, ScheduledTaskSchedule::Webhook { .. }) {
            return Err(ScheduledTaskError::new(
                "Webhook tasks run when their URL receives a request.",
            )
            .task(id));
        }
        if !self.services.threads.are_ready() {
            return Err(ScheduledTaskError::new(
                "Scheduled tasks are not ready yet. Try again shortly.",
            )
            .task(id));
        }
        match self.run_task(task, Trigger::Manual, None, None).await {
            Ok(result) => Ok(RunNowResult {
                task: result.task,
                thread_id: result.thread_id,
            }),
            Err(RunError::Failed(error)) => Err(error),
            Err(RunError::Skipped(reason)) => {
                Err(ScheduledTaskError::new("Could not run schedule task.")
                    .task(id)
                    .cause(reason))
            }
        }
    }

    async fn recovered_message_exists(&self, task: &ScheduledTask, fire_key: &str) -> bool {
        let message_id = format!("scheduled-task-message:{fire_key}");
        let filter = ProjectionRecordFilter {
            message_ids: Some(vec![message_id.clone()]),
            ..ProjectionRecordFilter::default()
        };
        let thread_id = task.thread_id.as_deref().unwrap_or_default();
        match self
            .services
            .threads
            .get_thread_records(thread_id, &[ProjectionRecordField::Messages], filter)
            .await
        {
            Ok(records) => records
                .messages
                .iter()
                .any(|message| message["id"] == message_id.as_str()),
            Err(cause) => {
                tracing::warn!(
                    task_id = %task.id,
                    %cause,
                    "Could not check whether an interrupted schedule task message was dispatched"
                );
                false
            }
        }
    }

    /// Resets the runs a restart cut, which the due filter would otherwise skip forever.
    pub(super) async fn recover_interrupted_runs(self: &Arc<Self>) {
        let recovered: Result<(), String> = async {
            let sql = &self.services.sql;
            let rows = sql
                .read(store::select_all_rows)
                .await
                .map_err(|error| error.to_string())?;
            let stuck: Vec<&store::Row> = rows.iter().filter(|row| row.is_running()).collect();
            if stuck.is_empty() {
                return Ok(());
            }
            let now = self.now();
            let now_iso = format_iso(now);
            for row in stuck {
                let task = match store::decode_row(row, None) {
                    Ok(task) => Some(task),
                    Err(cause) => {
                        tracing::warn!(
                            task_id = row.task_id(),
                            %cause,
                            "Recovering undecodable schedule task row without rescheduling"
                        );
                        None
                    }
                };
                let task_id = row.text("task_id");
                let command_ids: Vec<String> = match task_id {
                    None => Vec::new(),
                    Some(task_id) => match row.text("last_run_webhook_delivery_id") {
                        Some(delivery) => {
                            vec![format!("scheduled-task:{task_id}:webhook:{delivery}")]
                        }
                        None => row
                            .text("last_run_at")
                            .and_then(date_parse)
                            .map(|started_at| {
                                ["scheduled", "manual"]
                                    .into_iter()
                                    .map(|trigger| {
                                        format!("scheduled-task:{task_id}:{started_at}:{trigger}")
                                    })
                                    .collect()
                            })
                            .unwrap_or_default(),
                    },
                };
                let fire_key = row.text("last_run_fire_key").map(str::to_owned);
                let rerun = match (&task, &fire_key) {
                    (Some(task), Some(fire_key)) if fire_key.ends_with(":scheduled") => {
                        !self.recovered_message_exists(task, fire_key).await
                    }
                    _ => false,
                };
                if rerun {
                    let (Some(task), Some(fire_key)) = (task, fire_key) else {
                        continue;
                    };
                    let reset = sql
                        .run(|connection| {
                            connection.execute(
                                "UPDATE scheduled_tasks
                SET last_run_status = 'failed',
                    last_run_error = 'Run was interrupted by a server restart.',
                    last_run_fire_key = NULL,
                    updated_at = ?1
                WHERE task_id IS ?2 AND last_run_status = 'running'",
                                params![now_iso, row.text("task_id")],
                            )
                        })
                        .await
                        .map_err(|error| error.to_string())?;
                    if reset > 0 {
                        self.notify_changed();
                        if let Err(cause) = self
                            .run_task(task, Trigger::Scheduled, None, Some(fire_key))
                            .await
                        {
                            tracing::warn!(
                                task_id = row.task_id(),
                                ?cause,
                                "Could not re-run an interrupted schedule task"
                            );
                        }
                    }
                    continue;
                }
                let next = task
                    .as_ref()
                    .map(|task| self.next_run_after_run(task, task.last_run_at.as_deref(), now));
                sql.run(|connection| {
                    if let Some(task_id) = task_id
                        && !command_ids.is_empty()
                    {
                        let placeholders = vec!["?"; command_ids.len()].join(", ");
                        let sql = format!(
                            "UPDATE scheduled_tasks
                SET thread_id = (
                  SELECT thread.thread_id
                  FROM orchestration_command_receipts AS receipt
                  JOIN orchestration_v2_projection_threads AS thread
                    ON thread.thread_id = receipt.aggregate_id
                  WHERE receipt.command_id IN ({placeholders})
                    AND receipt.status = 'accepted'
                    AND receipt.command_type = 'thread.create'
                    AND thread.project_id = scheduled_tasks.project_id
                    AND thread.deleted_at IS NULL
                  LIMIT 1
                )
                WHERE task_id IS ?
                  AND last_run_status = 'running'
                  AND thread_id IS NULL
                  AND thread_mode != 'new_thread'
                  AND enabled = 1
                  AND updated_at = last_run_at"
                        );
                        let params = command_ids
                            .iter()
                            .map(String::as_str)
                            .chain(std::iter::once(task_id));
                        connection.execute(&sql, rusqlite::params_from_iter(params))?;
                    }
                    connection.execute(
                        "UPDATE scheduled_tasks
                SET last_run_status = 'failed',
                    last_run_error = 'Run was interrupted by a server restart.',
                    last_run_fire_key = NULL,
                    next_run_at = CASE WHEN ?1 = 1 THEN ?2 ELSE next_run_at END,
                    updated_at = ?3,
                    run_count = run_count + CASE WHEN EXISTS (
                      SELECT 1 FROM scheduled_task_webhook_pending
                      WHERE task_id IS ?4 AND state = 'running'
                        AND delivery_id = scheduled_tasks.last_run_webhook_delivery_id
                    ) THEN 0 ELSE 1 END
                WHERE task_id IS ?4 AND last_run_status = 'running'",
                        params![
                            i64::from(next.is_some()),
                            next.clone().flatten(),
                            now_iso,
                            // NULL stays NULL, for `IS` to match it.
                            task_id
                        ],
                    )
                })
                .await
                .map_err(|error| error.to_string())?;
            }
            self.notify_changed();
            Ok(())
        }
        .await;
        if let Err(cause) = recovered {
            tracing::warn!(%cause, "Could not reset interrupted schedule task runs");
        }
    }
}

/// How the record's transaction fails.
enum Recording {
    Decode(ScheduledTaskError),
    Sql(rusqlite::Error),
}

impl From<rusqlite::Error> for Recording {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sql(error)
    }
}

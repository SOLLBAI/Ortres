#![allow(dead_code)]

//! Port of `apps/server/src/orchestration-v2/RestartContinuation.ts`: whether a run that a restart
//! or a provider exit cut short goes on, and the message that makes it go on.
//!
//! Records are encoded contract JSON.

use futures::future::BoxFuture;
use ortres_shared::orchestration_timing::is_orchestration_v2_work_active;
use ortres_shared::project_settings::resolve_project_settings;
use ortres_shared::server_settings::ServerSettings;
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::{Value, json};

use crate::effect_worker::{EffectThreads, ThreadCallError, error_cause};
use crate::orchestrator::OrchestratorError;
use crate::orchestrator::closure::{required, strings};
use crate::orchestrator::helpers::{
    find, latest_provider_turn_for_attempt, list, millis, provider_turn_state,
    restart_background_note_run, run_ran_after, spread, text,
};
use crate::orchestrator::policy_views::is_native_maintenance_command;
use crate::restart_background_note::{
    Attempt, BackgroundWorkLossCause, PendingBackgroundTask, RestartNoteSource,
    RunProviderThreadRef, RunStartState, TurnItem, Work, awaiting_provider_thread_id,
    cancelled_before_start, cancelled_roster_task_work, cancelled_turn_item_work,
    continuation_failed_before_prompt, is_awaited_work, is_restart_continuation_source,
    is_restart_note_source_for_turns, never_started, restart_cancelled_background_work_note,
    restart_continuation_note,
};
use crate::run_execution_service::RunExecutionServerSettings;
use crate::sql_client::Clock;

const CONTINUE_PROMPT: &str = "Continue where you left off. Your last turn was cut short, so a command or other action it started may have finished or may still be running. Before you repeat one that changes state, confirm it did not take effect and is not still running; if you cannot tell, say so instead of repeating it.";

const MAX_CONTINUATION_CHAIN: i64 = 3;
const CONTINUATION_LOOP_WINDOW_MS: i64 = 5 * 60 * 1_000;

/// A run as the checks of [`crate::restart_background_note`] read its start.
pub(crate) fn run_start_state(run: &Value) -> RunStartState<'_> {
    RunStartState {
        status: required(run, "status"),
        started_at: text(run, "startedAt"),
        restart_continuation_of_run_id: text(run, "restartContinuationOfRunId"),
    }
}

/// A turn item as the background note reads it, or `None` for one that is no work.
pub(crate) fn note_turn_item(item: &Value) -> Option<TurnItem> {
    let texts = json!({"origin": "", "prompt": "", "input": ""});
    match serde_json::from_value(spread(&texts, item.clone())) {
        Ok(TurnItem::Other) => None,
        Ok(item) => Some(item),
        Err(error) => {
            tracing::warn!(turn_item_id = text(item, "id"), %error, "Skipping an unreadable turn item");
            None
        }
    }
}

/// `cancelledRosterTaskWork` of the tasks that a provider thread still lists.
pub(crate) fn roster_work(tasks: &[Value]) -> impl Iterator<Item = Work> + '_ {
    tasks.iter().filter_map(|task| {
        match serde_json::from_value::<PendingBackgroundTask>(task.clone()) {
            Ok(task) => Some(cancelled_roster_task_work(&task)),
            Err(error) => {
                tracing::warn!(task_id = text(task, "taskId"), %error, "Skipping an unreadable background task");
                None
            }
        }
    })
}

/// The runs that [`awaiting_provider_thread_id`] looks an item's run up in.
pub(crate) fn run_provider_threads(runs: &[Value]) -> Vec<RunProviderThreadRef> {
    runs.iter()
        .map(|run| RunProviderThreadRef {
            id: required(run, "id").to_owned(),
            provider_thread_id: text(run, "providerThreadId").map(str::to_owned),
        })
        .collect()
}

/// `restartContinuationBlocked`. Reads the thread, its runtime requests, provider turns and turn
/// items.
pub fn restart_continuation_blocked(
    projection: &ThreadRecords,
    source: &Value,
    now: i64,
    settled: bool,
) -> bool {
    let thread = &projection.thread;
    if !thread["archivedAt"].is_null()
        || !thread["deletedAt"].is_null()
        || text(thread, "settledOverride") == Some("settled")
        || (text(thread, "snoozedUntil").is_some() && millis(thread, "snoozedUntil") > now)
    {
        return true;
    }
    let turn = latest_provider_turn_for_attempt(
        &projection.provider_turns,
        text(source, "activeAttemptId"),
    );
    if !settled
        && turn.is_some_and(|turn| {
            matches!(
                text(turn, "status"),
                Some("completed" | "failed" | "interrupted")
            )
        })
    {
        return true;
    }
    let waiting_request = projection.runtime_requests.iter().any(|request| {
        let capability = text(&request["responseCapability"], "type");
        !matches!(
            text(request, "kind"),
            Some("dynamic_tool_call" | "auth_refresh")
        ) && capability != Some("message")
            && match text(request, "status") {
                Some("pending") => true,
                Some("expired" | "cancelled") => {
                    capability == Some("not_resumable")
                        && turn.is_some_and(|turn| turn["id"] == request["providerTurnId"])
                }
                _ => false,
            }
    });
    if waiting_request {
        return true;
    }
    projection.turn_items.iter().any(|item| {
        text(item, "type") == Some("secret_request")
            && item["runId"] == source["id"]
            && match text(item, "secretStatus") {
                Some("pending") => true,
                Some("cancelled") => {
                    text(item, "completedAt").is_some()
                        && text(source, "completedAt").is_some()
                        && millis(item, "completedAt") == millis(source, "completedAt")
                }
                _ => false,
            }
    })
}

/// `restartStopRequested`: a Stop from the user, or from the parent that delegated the task, that a
/// restart cut short. `thread` has an `id`, `lineage` and `forkedFrom`.
pub(crate) async fn restart_stop_requested<'a, E>(
    get_thread_records: impl Fn(
        String,
        &'static [ProjectionRecordField],
        ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, E>>
    + Send
    + Sync,
    thread: &Value,
    source: &Value,
) -> Result<bool, E> {
    let stops_of = |run_id: &str| ProjectionRecordFilter {
        turn_item_run_ids: Some(vec![Some(run_id.to_owned())]),
        turn_item_types: strings(&["run_interrupt_request"]),
        ..ProjectionRecordFilter::default()
    };
    let records = get_thread_records(
        required(thread, "id").to_owned(),
        &[ProjectionRecordField::TurnItems],
        stops_of(required(source, "id")),
    )
    .await?;
    if records.turn_items.iter().any(|item| {
        item["runId"] == source["id"] && text(item, "type") == Some("run_interrupt_request")
    }) {
        return Ok(true);
    }
    let forked_from = &thread["forkedFrom"];
    let task_id = text(source, "delegatedTaskId").or_else(|| {
        (text(forked_from, "type") == Some("node"))
            .then(|| text(forked_from, "nodeId"))
            .flatten()
    });
    let lineage = &thread["lineage"];
    let (Some("subagent"), Some(parent_thread_id), Some(task_id)) = (
        text(lineage, "relationshipToParent"),
        text(lineage, "parentThreadId"),
        task_id,
    ) else {
        return Ok(false);
    };
    let of_task = ProjectionRecordFilter {
        subagent_ids: strings(&[task_id]),
        ..ProjectionRecordFilter::default()
    };
    let records = get_thread_records(
        parent_thread_id.to_owned(),
        &[ProjectionRecordField::Subagents],
        of_task,
    )
    .await?;
    // A settled task no longer owns later work in its thread.
    let parent_run_id = find(&records.subagents, Some(task_id))
        .filter(|task| {
            task["result"].is_null()
                && text(task, "status").is_some_and(is_orchestration_v2_work_active)
        })
        .and_then(|task| text(task, "runId"));
    let Some(parent_run_id) = parent_run_id else {
        return Ok(false);
    };
    let records = get_thread_records(
        parent_thread_id.to_owned(),
        &[ProjectionRecordField::TurnItems],
        stops_of(parent_run_id),
    )
    .await?;
    Ok(!records.turn_items.is_empty())
}

/// `hasOpenAwaitedWork`. App-owned delegations continue in their own threads and report back.
fn has_open_awaited_work(projection: &ThreadRecords, provider_thread: &Value) -> bool {
    let runs = run_provider_threads(&projection.runs);
    let provider_thread_id = text(provider_thread, "id");
    let open_item = projection.turn_items.iter().any(|item| {
        if !text(item, "status").is_some_and(is_orchestration_v2_work_active) {
            return false;
        }
        if text(item, "type") == Some("subagent")
            && text(item, "origin") == Some("app_owned")
            && (!item["childThreadId"].is_null() || item.get("remoteChild").is_some())
        {
            return false;
        }
        note_turn_item(item).is_some_and(|item| {
            cancelled_turn_item_work(&item, None).is_some_and(|work| is_awaited_work(&work))
                && awaiting_provider_thread_id(&item, &runs) == provider_thread_id
        })
    });
    open_item
        || (provider_thread["ownerNodeId"].is_null()
            && roster_work(list(provider_thread, "pendingBackgroundTasks"))
                .any(|work| is_awaited_work(&work)))
}

/// `restartContinuationRun`. Settled runs require a live session so stale crash records cannot wake
/// them.
pub fn restart_continuation_run(projection: &ThreadRecords, now: i64) -> Option<&Value> {
    continuation_run(projection, now, false)
}

/// [`restart_continuation_run`] of a thread that an earlier recovery skipped, but whose session it
/// stopped for the other threads on it.
pub(crate) fn skipped_continuation_run(projection: &ThreadRecords, now: i64) -> Option<&Value> {
    continuation_run(projection, now, true)
}

fn continuation_run(
    projection: &ThreadRecords,
    now: i64,
    session_may_have_stopped: bool,
) -> Option<&Value> {
    let run = projection
        .runs
        .iter()
        .filter(|run| {
            text(run, "status") != Some("queued") && !never_started(&run_start_state(run))
        })
        .reduce(|latest, run| {
            if run_ran_after(run, latest) {
                run
            } else {
                latest
            }
        })?;
    let status = required(run, "status");
    let prepared_continuation =
        status == "starting" && run.get("restartContinuationOfRunId").is_some();
    let settled = matches!(status, "completed" | "waiting");
    if status != "running" && !prepared_continuation && !settled {
        return None;
    }
    if restart_continuation_blocked(projection, run, now, settled) {
        return None;
    }
    let live_turn_required = !prepared_continuation && !settled;
    let thread = &projection.thread;
    if thread["providerInstanceId"] != run["providerInstanceId"] {
        return None;
    }
    let provider_thread = find(&projection.provider_threads, text(run, "providerThreadId"))?;
    let native = &provider_thread["nativeThreadRef"];
    let provider_thread_status = text(provider_thread, "status");
    if provider_thread["appThreadId"] != thread["id"]
        || !provider_thread["ownerNodeId"].is_null()
        || provider_thread["providerInstanceId"] != run["providerInstanceId"]
        || text(native, "nativeId").is_none()
        || text(native, "strength") != Some("strong")
        || native["driver"] != provider_thread["driver"]
        || (live_turn_required && provider_thread_status != Some("active"))
        || matches!(provider_thread_status, Some("closed" | "archived"))
    {
        return None;
    }
    let session = find(
        &projection.provider_sessions,
        text(provider_thread, "providerSessionId"),
    )?;
    // Adapters remain ready during turns; only stopped or failed sessions rule out liveness.
    if session["providerInstanceId"] != run["providerInstanceId"]
        || session["driver"] != provider_thread["driver"]
        || (!prepared_continuation
            && !session_may_have_stopped
            && matches!(text(session, "status"), Some("stopped" | "error")))
    {
        return None;
    }
    if settled {
        return has_open_awaited_work(projection, provider_thread).then_some(run);
    }
    let has_live_turn = || {
        projection.provider_turns.iter().any(|turn| {
            turn["providerThreadId"] == provider_thread["id"]
                && turn["runAttemptId"] == run["activeAttemptId"]
                && text(turn, "status") == Some("running")
        })
    };
    (!live_turn_required || has_live_turn()).then_some(run)
}

/// Whether the settings let the project's threads go on after a restart.
pub(crate) fn continues_after_restart(settings: &ServerSettings, project_id: Option<&str>) -> bool {
    resolve_project_settings(settings, project_id, None, None)
        .settings
        .get("continueThreadsAfterServerUpdate")
        == Some(&Value::Bool(true))
}

/// The input of [`continue_restarted_run`].
#[derive(Debug, Clone, Copy)]
pub struct ContinueRestartedRunInput<'a> {
    pub thread_id: &'a str,
    pub source_run_id: &'a str,
    pub process_loss_count: Option<i64>,
    pub cause: Option<BackgroundWorkLossCause>,
}

/// What [`continue_restarted_run`] calls.
#[derive(Clone, Copy)]
pub struct RestartContinuationServices<'a> {
    pub threads: &'a dyn EffectThreads,
    pub settings: &'a dyn RunExecutionServerSettings,
    pub now: &'a Clock,
}

/// `continueRestartedRun`. Every write it makes has an id made from the source run, so running it
/// again after a cut writes nothing twice.
pub async fn continue_restarted_run(
    services: RestartContinuationServices<'_>,
    input: ContinueRestartedRunInput<'_>,
) -> Result<(), ThreadCallError> {
    continue_run(services, input).await?;
    // Declined child continuations still owe parent results; existing continuation runs settle
    // them instead.
    services
        .threads
        .recover_delegated_task(input.thread_id, Some(input.source_run_id), None)
        .await
}

async fn continue_run(
    services: RestartContinuationServices<'_>,
    input: ContinueRestartedRunInput<'_>,
) -> Result<(), ThreadCallError> {
    let ContinueRestartedRunInput {
        thread_id,
        source_run_id,
        ..
    } = input;
    let threads = services.threads;
    let Ok(settings) = services.settings.get_settings().await else {
        return Ok(());
    };
    let message_id = format!("message:restart-continuation:{source_run_id}");
    let projection = threads
        .get_thread_records(
            thread_id,
            &[
                ProjectionRecordField::Messages,
                ProjectionRecordField::Runs,
                ProjectionRecordField::ProviderTurns,
                ProjectionRecordField::Attempts,
                ProjectionRecordField::RuntimeRequests,
                ProjectionRecordField::TurnItems,
            ],
            ProjectionRecordFilter {
                message_ids: strings(&[&message_id]),
                turn_item_types: strings(&["secret_request"]),
                ..ProjectionRecordFilter::default()
            },
        )
        .await?;
    let thread = &projection.thread;
    if !continues_after_restart(&settings, text(thread, "projectId"))
        || find(&projection.messages, Some(&message_id)).is_some()
    {
        return Ok(());
    }
    let Some(source) = find(&projection.runs, Some(source_run_id)) else {
        return Ok(());
    };
    let undecodable = |error: OrchestratorError| ThreadCallError::Failed(error_cause(&error));
    let source_run = restart_background_note_run(source).map_err(undecodable)?;
    let note_source = RestartNoteSource::from_run(&source_run);
    let provider_turns: Vec<_> = projection
        .provider_turns
        .iter()
        .map(provider_turn_state)
        .collect();
    let continues = is_restart_continuation_source(&note_source, &provider_turns)
        || continuation_failed_before_prompt(&source_run, &provider_turns);
    if !continues
        || restart_continuation_blocked(
            &projection,
            source,
            (services.now)(),
            is_restart_note_source_for_turns(&note_source, &provider_turns),
        )
    {
        return Ok(());
    }
    let moved_on = projection.runs.iter().any(|run| {
        run["id"] != source["id"]
            && text(run, "status") != Some("queued")
            && !cancelled_before_start(&run_start_state(run))
            && run_ran_after(run, source)
    });
    if moved_on || thread["providerInstanceId"] != source["providerInstanceId"] {
        return Ok(());
    }
    // A turn that keeps crashing the server would otherwise restart it forever.
    let restarted_too_often = match input.process_loss_count {
        None => chain_length(&projection.runs, source) >= MAX_CONTINUATION_CHAIN,
        Some(count) => count > MAX_CONTINUATION_CHAIN,
    };
    if restarted_too_often {
        tracing::warn!(
            thread_id,
            source_run_id,
            "Not continuing a run restarted too many times in a row"
        );
        return Ok(());
    }
    if restart_stop_requested(records_of(threads), thread, source).await? {
        return Ok(());
    }
    let source_message_id = text(source, "userMessageId");
    let messages = threads
        .get_thread_records(
            thread_id,
            &[ProjectionRecordField::Messages],
            ProjectionRecordFilter {
                message_ids: Some(source_message_id.map(str::to_owned).into_iter().collect()),
                ..ProjectionRecordFilter::default()
            },
        )
        .await?
        .messages;
    if find(&messages, source_message_id).is_some_and(is_native_maintenance_command) {
        return Ok(());
    }
    let runs = projection
        .runs
        .iter()
        .map(restart_background_note_run)
        .collect::<Result<Vec<_>, _>>()
        .map_err(undecodable)?;
    let attempts: Vec<_> = projection
        .attempts
        .iter()
        .map(|attempt| Attempt {
            id: required(attempt, "id").to_owned(),
            run_id: required(attempt, "runId").to_owned(),
        })
        .collect();
    let (work, settled) = restart_continuation_note(&source_run, &runs, &provider_turns, &attempts);
    let cause = input
        .cause
        .unwrap_or(BackgroundWorkLossCause::ServerRestart);
    let prompt = if work.is_empty() {
        CONTINUE_PROMPT.to_owned()
    } else {
        let note = restart_cancelled_background_work_note(&work, cause);
        if settled {
            note
        } else {
            format!("{note}\n\n{CONTINUE_PROMPT}")
        }
    };
    let summary = if cause == BackgroundWorkLossCause::ProviderExit {
        "The agent runtime exited and stopped background work"
    } else if settled {
        "Ortres restarted and stopped background work"
    } else {
        "Ortres restarted and resumed this turn"
    };
    let dispatched = threads
        .dispatch(json!({
            "type": "message.dispatch",
            "commandId": format!("command:restart-continuation:{source_run_id}"),
            "threadId": thread_id,
            "messageId": message_id,
            "text": prompt,
            "notification": {
                "source": { "kind": "system" },
                "outcome": "updated",
                "summary": summary,
                "detail": prompt,
            },
            "attachments": [],
            "modelSelection": source["modelSelection"],
            "dispatchMode": { "type": "start_immediately" },
            "createdBy": "agent",
            "creationSource": "server",
            "restartContinuationOfRunId": source_run_id,
        }))
        .await;
    // Disabled instances, and threads above a policy ceiling, cannot resume; still run success
    // cleanup so delegated children recover without futile retries.
    match dispatched {
        Err(ThreadCallError::ProviderInstanceDisabled {
            project_id,
            instance_id,
        }) => {
            tracing::info!(
                thread_id,
                source_run_id,
                project_id,
                instance_id,
                "orchestration-v2.restart-continuation.instance-disabled"
            );
            Ok(())
        }
        Err(ThreadCallError::RuntimeModeAboveCeiling(_)) => {
            tracing::info!(
                thread_id,
                source_run_id,
                "orchestration-v2.restart-continuation.above-ceiling"
            );
            Ok(())
        }
        dispatched => dispatched,
    }
}

/// `threads.getThreadRecords`, for [`restart_stop_requested`].
fn records_of<'a>(
    threads: &'a dyn EffectThreads,
) -> impl Fn(
    String,
    &'static [ProjectionRecordField],
    ProjectionRecordFilter,
) -> BoxFuture<'a, Result<ThreadRecords, ThreadCallError>> {
    move |thread_id, fields, filter| {
        Box::pin(async move { threads.get_thread_records(&thread_id, fields, filter).await })
    }
}

/// How many continuations in a row led to `source` within the loop window.
fn chain_length(runs: &[Value], source: &Value) -> i64 {
    let ended_at = if text(source, "completedAt").is_some() {
        millis(source, "completedAt")
    } else {
        millis(source, "requestedAt")
    };
    let window_start = ended_at - CONTINUATION_LOOP_WINDOW_MS;
    let mut length = 0;
    let mut current = Some(source);
    while let Some(run) = current
        && let Some(previous) = text(run, "restartContinuationOfRunId")
        && length < MAX_CONTINUATION_CHAIN
        && millis(run, "requestedAt") >= window_start
    {
        length += 1;
        current = find(runs, Some(previous));
    }
    length
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(crate) mod tests;

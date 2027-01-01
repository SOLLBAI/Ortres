//! `emptyProjection`, `applyToProjection` and `threadShellFromProjection` of
//! `ProjectionStore.ts`, over a thread's records.
//! The records carry no `updatedAt` or `visibleTurnItems` of their own.

use std::cmp::Reverse;
use std::collections::HashSet;

use ortres_shared::date_parse::date_parse;
use ortres_store::pending_background_work::{
    PendingTurnItem, PendingWorkInput, derive_pending_background_work,
};
use ortres_store::projection_apply::{
    attribute_pending_background_tasks, is_queued_provider_thread_placeholder,
};
use ortres_store::provider_thread_payload::decode_shell_provider_thread;
use ortres_store::shell_latest_run::thread_error_summary;
use ortres_store::shell_provider_fields::{active_provider_goal, provider_instance_history};
use ortres_store::shell_turn_item::{ProviderFailure, ShellTurnItem, decode_shell_turn_item};
use ortres_store::thread_issues_guest_share::pending_guest_message_count;
use ortres_store::thread_projection::TurnItemVisibility;
use ortres_store::thread_pull_requests::{
    ChangeRequestHosts, thread_pull_requests_of, updated_thread_pull_requests,
};
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_wait::derive_blocked_on_thread_wait;
use serde_json::{Value, json};

use super::errors::OrchestratorError;
use super::helpers::{
    is_compaction_command_message, latest_root_provider_failure,
    orchestration_v2_run_work_started_at, pending_background_turn_items, usage_limit_blocked_run,
};

/// `emptyProjection`, of a `thread.created` event.
pub fn empty_projection(created: &Value) -> ThreadRecords {
    ThreadRecords {
        thread: created["payload"].clone(),
        ..ThreadRecords::default()
    }
}

/// `upsertById`, after `keep` has seen the row being replaced.
fn upsert(rows: &mut Vec<Value>, next: &Value, keep: impl FnOnce(&Value, Value) -> Value) {
    match rows.iter_mut().find(|row| row["id"] == next["id"]) {
        Some(row) => *row = keep(row, next.clone()),
        None => rows.push(next.clone()),
    }
}

fn replace(rows: &mut Vec<Value>, next: &Value) {
    upsert(rows, next, |_, next| next);
}

/// Gives `next` the stored value of a field it leaves out.
fn keep_field(current: &Value, next: &mut Value, field: &str) {
    if next.get(field).is_none()
        && let (Some(value), Some(next)) = (current.get(field), next.as_object_mut())
    {
        next.insert(field.to_owned(), value.clone());
    }
}

/// `preserveRunRecordedFields`.
fn preserve_run_recorded_fields(current: &Value, mut next: Value) -> Value {
    keep_field(current, &mut next, "delegatedCompletion");
    keep_field(current, &mut next, "restartCancelledBackgroundWork");
    // Only a submission sets the output; a lifecycle write carries it as it was when read.
    if let (Some(output), Some(next)) = (current.get("output"), next.as_object_mut()) {
        next.insert("output".to_owned(), output.clone());
    }
    next
}

fn set_run_field(runs: &mut [Value], payload: &Value, field: &str) {
    for run in runs.iter_mut().filter(|run| run["id"] == payload["runId"]) {
        if let Some(run) = run.as_object_mut() {
            match payload.get(field) {
                Some(value) => run.insert(field.to_owned(), value.clone()),
                None => run.shift_remove(field),
            };
        }
    }
}

/// `applyToProjection`. `hosts` names the pull requests a link update replaces.
pub fn apply_to_projection(
    mut projection: ThreadRecords,
    event: &Value,
    hosts: &dyn ChangeRequestHosts,
) -> ThreadRecords {
    let payload = &event["payload"];
    let event_type = event["type"].as_str().unwrap_or_default();
    match event_type {
        "thread.pull-request-link-updated" => {
            let links = updated_thread_pull_requests(hosts, &projection.thread, payload);
            projection.thread["pullRequests"] = Value::Array(links);
            return projection;
        }
        "thread.visited" | "thread.marked-unread" => {
            projection.thread = payload.clone();
            return projection;
        }
        "thread.visit-recorded" => {
            projection.thread["lastVisitedAt"] = payload["lastVisitedAt"].clone();
            if let Some(opens) = payload.get("opens") {
                projection.thread["opens"] = opens.clone();
            }
            return projection;
        }
        _ => {}
    }
    projection.thread["updatedAt"] = event["occurredAt"].clone();
    match event_type {
        "thread.created"
        | "thread.archived"
        | "thread.unarchived"
        | "thread.deleted"
        | "thread.settled"
        | "thread.unsettled"
        | "thread.snoozed"
        | "thread.unsnoozed"
        | "thread.auto-settle-set"
        | "thread.pinned"
        | "thread.unpinned"
        | "thread.pin-reordered"
        | "thread.metadata-updated"
        | "thread.runtime-mode-updated"
        | "thread.interaction-mode-updated"
        | "thread.model-selection-updated"
        | "thread.provider-switched"
        | "thread.guest-share-updated"
        | "thread.active-reordered"
        | "thread.tags-updated"
        | "thread.pull-request-synced"
        | "thread.issue-synced" => projection.thread = payload.clone(),
        "run.created" | "run.updated" => {
            upsert(&mut projection.runs, payload, preserve_run_recorded_fields);
        }
        "run.background-work-cancelled" => set_run_field(
            &mut projection.runs,
            payload,
            "restartCancelledBackgroundWork",
        ),
        "run.output-submitted" => set_run_field(&mut projection.runs, payload, "output"),
        "run-attempt.created" | "run-attempt.updated" => replace(&mut projection.attempts, payload),
        "node.updated" => replace(&mut projection.nodes, payload),
        "subagent.updated" => upsert(&mut projection.subagents, payload, |current, mut next| {
            keep_field(current, &mut next, "completionDelivery");
            next
        }),
        "provider-session.attached" | "provider-session.updated" => {
            replace(&mut projection.provider_sessions, payload);
        }
        "provider-session.detached" => projection
            .provider_sessions
            .retain(|session| session["id"] != payload["providerSessionId"]),
        "provider-thread.updated" => {
            if payload["appThreadId"] == projection.thread["id"]
                && !is_queued_provider_thread_placeholder(payload)
            {
                projection.thread["activeProviderThreadId"] = payload["id"].clone();
            }
            let previous = projection
                .provider_threads
                .iter()
                .find(|thread| thread["id"] == payload["id"]);
            let next =
                attribute_pending_background_tasks(payload.clone(), previous, event.get("runId"));
            replace(&mut projection.provider_threads, &next);
        }
        "provider-turn.updated" => upsert(
            &mut projection.provider_turns,
            payload,
            |current, mut next| {
                keep_field(current, &mut next, "tokenUsage");
                next
            },
        ),
        "runtime-request.updated" => replace(&mut projection.runtime_requests, payload),
        "message.updated" => replace(&mut projection.messages, payload),
        "turn-item.updated" => replace(&mut projection.turn_items, payload),
        "plan.updated" => replace(&mut projection.plans, payload),
        "checkpoint-scope.created" => replace(&mut projection.checkpoint_scopes, payload),
        "checkpoint.captured" => replace(&mut projection.checkpoints, payload),
        "context-handoff.updated" => replace(&mut projection.context_handoffs, payload),
        "context-transfer.created" | "context-transfer.updated" => {
            replace(&mut projection.context_transfers, payload);
        }
        _ => {}
    }
    projection
}

fn text<'a>(row: &'a Value, key: &str) -> Option<&'a str> {
    row.get(key).and_then(Value::as_str)
}

fn millis(row: &Value, key: &str) -> i64 {
    text(row, key).and_then(date_parse).unwrap_or_default()
}

fn ordinal(run: &Value) -> i64 {
    run["ordinal"].as_i64().unwrap_or_default()
}

/// `idleCompactionOf(message) !== undefined`.
fn is_idle_compaction(message: &Value) -> bool {
    is_compaction_command_message(message)
        && (message.get("idleCompaction").is_some()
            // Servers before `idleCompaction` marked their own as agent-created.
            || (message["createdBy"] == "agent" && message["creationSource"] == "server"))
}

/// `isSilentRunForShell`.
fn is_silent_run(run: &Value, projection: &ThreadRecords) -> bool {
    run["status"] != "failed"
        && projection
            .messages
            .iter()
            .any(|message| message["id"] == run["userMessageId"] && is_idle_compaction(message))
        && !projection.turn_items.iter().any(|item| {
            item["runId"] == run["id"] && item["type"] == "compaction" && item["status"] == "failed"
        })
}

/// `outlivedBeforeStart`: steering a queued message cancels its run before it starts and hands
/// the message to the earlier run, which outlives the cancellation.
fn outlived_before_start(run: &Value, runs: &[Value]) -> bool {
    if run["status"] != "cancelled" || !run["startedAt"].is_null() || run["completedAt"].is_null() {
        return false;
    }
    let cancelled_at = millis(run, "completedAt");
    runs.iter().any(|earlier| {
        ordinal(earlier) < ordinal(run)
            && earlier["status"] != "queued"
            && (earlier["completedAt"].is_null() || millis(earlier, "completedAt") >= cancelled_at)
    })
}

/// `latestUnheldRun`.
fn latest_unheld_run(runs: &[Value]) -> Option<&Value> {
    runs.iter()
        .filter(|run| {
            !(run["status"] == "queued" && run["queueHeld"] == true)
                && !outlived_before_start(run, runs)
        })
        .min_by_key(|run| Reverse(ordinal(run)))
}

/// `isInterruptibleRunForShell`.
fn is_interruptible_run(run: &Value) -> bool {
    matches!(
        text(run, "status"),
        Some("preparing" | "starting" | "running")
    )
}

/// `isActivityRunForShell`.
fn is_activity_run(run: &Value) -> bool {
    is_interruptible_run(run) || run["status"] == "waiting"
}

/// `isBackgroundWakeRunForShell`.
fn is_background_wake_run(run: &Value, projection: &ThreadRecords) -> bool {
    let Some(message) = projection
        .messages
        .iter()
        .find(|message| message["id"] == run["userMessageId"])
    else {
        return false;
    };
    let source = &message["notification"]["source"];
    message.get("delegatedCompletion").is_none()
        // Only progress wakes; a terminal one is the work reporting its end.
        && message["notification"]["outcome"] == "updated"
        // Records keep the stored form: a command source is `background_command`, and a
        // subagent one is `background_task` with `work`.
        && matches!(
            source["kind"].as_str(),
            Some("background_task" | "command" | "background_command" | "monitor")
        )
        && source["work"] != "subagent"
        // A follow-up the user steered into the wake makes the run theirs.
        && !projection
            .messages
            .iter()
            .any(|other| other["runId"] == run["id"] && other["createdBy"] == "user")
}

/// `pendingRuntimeRequestSummary`.
fn pending_runtime_request_summary(request: &Value) -> Value {
    json!({
        "id": request["id"],
        "kind": request["kind"],
        "createdAt": request["createdAt"],
        "blocking": request["responseCapability"]["type"] != "message",
    })
}

/// `secretRequestAsPendingInput`.
fn secret_request_as_pending_input(item: &Value) -> Option<Value> {
    if !matches!(text(item, "type"), Some("secret_request" | "link_request"))
        || item["nodeId"].is_null()
    {
        return None;
    }
    let created_at = item
        .get("startedAt")
        .filter(|value| !value.is_null())
        .unwrap_or(&item["updatedAt"]);
    Some(json!({
        "id": item["id"],
        "kind": "user_input",
        "createdAt": created_at,
        "blocking": true,
        "userOnly": true,
    }))
}

/// `waitsOnUser`: a secret card is answered while its agent waits in the run; a link card waits on
/// the user after its run, until the user writes in the thread again.
fn waits_on_user(item: &Value, live_run_ids: &HashSet<&str>, user_wrote_at: Option<i64>) -> bool {
    match text(item, "type") {
        Some("link_request") => {
            let asked_at = text(item, "startedAt").or_else(|| text(item, "updatedAt"));
            user_wrote_at.is_none_or(|wrote_at| {
                wrote_at <= asked_at.and_then(date_parse).unwrap_or_default()
            })
        }
        Some("secret_request") => {
            text(item, "runId").is_some_and(|run_id| live_run_ids.contains(run_id))
        }
        _ => false,
    }
}

fn provider_failure(failure: &Value) -> ProviderFailure {
    let string = |key| text(failure, key).map(str::to_owned);
    ProviderFailure {
        class: string("class").unwrap_or_default(),
        message: string("message").unwrap_or_default(),
        code: string("code"),
        retryable: failure["retryable"].as_bool(),
        reset_at: string("resetAt"),
    }
}

/// `threadShellFromProjection`. The records hold no visible turn items, so their count comes in.
pub fn thread_shell_from_projection(
    projection: &ThreadRecords,
    hosts: &dyn ChangeRequestHosts,
    visible_item_count: usize,
) -> Result<Value, OrchestratorError> {
    let thread = &projection.thread;
    let undecodable = |what: &str| OrchestratorError::Projection {
        thread_id: text(thread, "id").unwrap_or_default().to_owned(),
        cause: Some(format!("A {what} is not covered by this port.").into()),
    };
    let decode_item = |item: &Value| -> Result<ShellTurnItem, OrchestratorError> {
        decode_shell_turn_item(&item.to_string()).ok_or_else(|| undecodable("turn item"))
    };

    let provider_session = projection
        .provider_sessions
        .iter()
        .filter(|session| session["providerInstanceId"] == thread["providerInstanceId"])
        .min_by_key(|session| Reverse(millis(session, "updatedAt")));
    let session_error = provider_session.and_then(|session| text(session, "lastError"));
    // Ortres's own idle compactions stay out of the shell unless they fail.
    let runs: Vec<Value> = projection
        .runs
        .iter()
        .filter(|run| !is_silent_run(run, projection))
        .cloned()
        .collect();
    let latest_run = usage_limit_blocked_run(&runs, &projection.turn_items, session_error)
        .filter(|blocked| runs.iter().any(|run| ordinal(run) > ordinal(blocked)))
        .or_else(|| latest_unheld_run(&runs));
    let active_run = runs
        .iter()
        .filter(|run| is_interruptible_run(run))
        .min_by_key(|run| Reverse(ordinal(run)));
    let activity_run = runs
        .iter()
        .filter(|run| is_activity_run(run))
        .min_by_key(|run| Reverse(ordinal(run)));
    let live_run_ids: HashSet<&str> = runs
        .iter()
        .filter(|run| is_activity_run(run))
        .filter_map(|run| text(run, "id"))
        .collect();

    let mut pending_request = projection
        .runtime_requests
        .iter()
        .filter(|request| request["status"] == "pending")
        .min_by_key(|request| {
            (
                request["kind"] == "user_input",
                Reverse(millis(request, "createdAt")),
            )
        })
        .map(pending_runtime_request_summary);

    let mut user_messages: Vec<&Value> = projection
        .messages
        .iter()
        .filter(|message| message["role"] == "user" && !is_idle_compaction(message))
        .collect();
    user_messages.sort_by_key(|message| Reverse(millis(message, "updatedAt")));
    let user_wrote = user_messages
        .iter()
        .find(|message| message["createdBy"] == "user")
        .map(|message| &message["updatedAt"]);
    let user_wrote_at = user_wrote.and_then(Value::as_str).and_then(date_parse);

    if pending_request
        .as_ref()
        .is_none_or(|request| request["kind"] == "user_input")
    {
        let waiting_card = projection
            .turn_items
            .iter()
            .filter(|item| {
                item["status"] == "waiting" && waits_on_user(item, &live_run_ids, user_wrote_at)
            })
            .min_by_key(|item| Reverse(millis(item, "updatedAt")))
            .and_then(secret_request_as_pending_input);
        if let Some(card) = waiting_card
            && pending_request
                .as_ref()
                .is_none_or(|request| millis(&card, "createdAt") >= millis(request, "createdAt"))
        {
            pending_request = Some(card);
        }
    }

    let provider_threads = projection
        .provider_threads
        .iter()
        .map(|provider_thread| {
            decode_shell_provider_thread(&provider_thread.to_string())
                .ok_or_else(|| undecodable("provider thread"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let pending_items = pending_background_turn_items(&projection.turn_items, &runs)
        .into_iter()
        .map(|item| {
            Ok(PendingTurnItem {
                item: decode_item(item)?,
                owning_provider_instance_id: text(item, "owningProviderInstanceId")
                    .map(str::to_owned),
            })
        })
        .collect::<Result<Vec<_>, OrchestratorError>>()?;
    let active_provider_thread_id = text(thread, "activeProviderThreadId");
    let pending_background_tasks = derive_pending_background_work(&PendingWorkInput {
        latest_run_status: latest_run.and_then(|run| text(run, "status")),
        has_active_run: active_run.is_some(),
        active_provider_thread_id,
        provider_threads: &provider_threads,
        turn_items: &pending_items,
        pull_requests: thread["pullRequests"].as_array().map_or(&[], Vec::as_slice),
    });
    let running = active_run
        .filter(|run| run["status"] == "running")
        .and_then(|run| Some((text(run, "id")?, "running")));
    let running_items = match running {
        None => Vec::new(),
        Some((run_id, _)) => projection
            .turn_items
            .iter()
            // Node's check skips every other item before it reads it.
            .filter(|item| {
                text(item, "runId") == Some(run_id)
                    && matches!(text(item, "status"), Some("running" | "waiting"))
                    && matches!(
                        text(item, "type"),
                        Some(
                            "command_execution"
                                | "dynamic_tool"
                                | "subagent"
                                | "file_change"
                                | "file_search"
                                | "web_search"
                                | "compaction"
                        )
                    )
            })
            .map(decode_item)
            .collect::<Result<Vec<_>, _>>()?,
    };

    let failure = latest_run
        .and_then(|run| latest_root_provider_failure(run, &projection.turn_items))
        .map(provider_failure);
    let error = thread_error_summary(failure.as_ref(), session_error);
    let visibility = TurnItemVisibility::new(
        &projection.runs,
        &projection.attempts,
        &projection.turn_items,
    );
    let item_count = projection
        .turn_items
        .iter()
        .filter(|item| visibility.is_visible(item))
        .count();

    let field = |key: &str| thread.get(key).cloned().unwrap_or(Value::Null);
    let run_field = |run: Option<&Value>, key: &str| {
        run.and_then(|run| run.get(key))
            .cloned()
            .unwrap_or(Value::Null)
    };
    let mut shell = serde_json::Map::new();
    let mut put = |key: &str, value: Value| {
        shell.insert(key.to_owned(), value);
    };
    for key in [
        "createdBy",
        "creationSource",
        "id",
        "projectId",
        "title",
        "providerInstanceId",
        "modelSelection",
        "runtimeMode",
        "interactionMode",
        "branch",
        "worktreePath",
    ] {
        put(key, field(key));
    }
    put(
        "pullRequests",
        Value::Array(thread_pull_requests_of(hosts, thread)),
    );
    for key in [
        "linkedPullRequest",
        "branchPullRequest",
        "issues",
        "activeOrderKey",
        "historyOrigin",
        "linkOrigin",
        "delegatedFrom",
        "workflowRun",
        "agentProfileId",
    ] {
        if let Some(value) = thread.get(key) {
            put(key, value.clone());
        }
    }
    for key in ["lineage", "forkedFrom", "activeProviderThreadId"] {
        put(key, field(key));
    }
    put("latestRunId", run_field(latest_run, "id"));
    put("latestRunRequestedAt", run_field(latest_run, "requestedAt"));
    put("latestRunStartedAt", run_field(latest_run, "startedAt"));
    put("latestRunCompletedAt", run_field(latest_run, "completedAt"));
    put(
        "latestRunStopRequested",
        Value::Bool(latest_run.is_some_and(|run| {
            projection
                .turn_items
                .iter()
                .any(|item| item["runId"] == run["id"] && item["type"] == "run_interrupt_request")
        })),
    );
    put(
        "latestRunBackgroundWake",
        Value::Bool(latest_run.is_some_and(|run| is_background_wake_run(run, projection))),
    );
    put("activeRunId", run_field(active_run, "id"));
    put(
        "blockedOnThreadWait",
        Value::Bool(derive_blocked_on_thread_wait(running, &running_items)),
    );
    put("activityRunStatus", run_field(activity_run, "status"));
    put(
        "activityRunStartedAt",
        activity_run.map_or(Value::Null, orchestration_v2_run_work_started_at),
    );
    put(
        "status",
        latest_run.map_or_else(|| json!("idle"), |run| run["status"].clone()),
    );
    put("lastError", json!(error.last_error));
    put("lastErrorClass", json!(error.last_error_class));
    put("lastErrorCode", json!(error.last_error_code));
    put("usageLimitResetAt", json!(error.usage_limit_reset_at));
    put(
        "pendingRuntimeRequest",
        pending_request.unwrap_or(Value::Null),
    );
    put(
        "pendingGuestMessageCount",
        Value::from(pending_guest_message_count(thread.get("guestShare"))),
    );
    put("latestVisibleMessage", Value::Null);
    put(
        "latestUserMessageAt",
        run_field(user_messages.first().copied(), "updatedAt"),
    );
    put(
        "latestUserAuthoredMessageAt",
        user_wrote.cloned().unwrap_or(Value::Null),
    );
    put(
        "hasActionableProposedPlan",
        Value::Bool(
            projection
                .plans
                .iter()
                .any(|plan| plan["kind"] == "proposed_plan" && plan["status"] == "active"),
        ),
    );
    put(
        "pendingBackgroundTasks",
        Value::Array(pending_background_tasks),
    );
    put(
        "providerInstanceHistory",
        json!(provider_instance_history(
            text(thread, "id").unwrap_or_default(),
            &provider_threads
        )),
    );
    put(
        "goal",
        active_provider_goal(&provider_threads, active_provider_thread_id),
    );
    put("itemCount", Value::from(item_count));
    put("visibleItemCount", Value::from(visible_item_count));
    for key in [
        "createdAt",
        "updatedAt",
        "archivedAt",
        "settledOverride",
        "settledAt",
        "unsettledAt",
        "snoozedUntil",
        "snoozedAt",
        "pinnedAt",
        "autoSettleDisabledAt",
        "pinOrderKey",
        "lastVisitedAt",
        "opens",
        "titleRegeneration",
        "lastTitleRegeneration",
        "limitRecovery",
        "deletedAt",
    ] {
        put(key, field(key));
    }
    if let Some(flag) = thread.get("snoozedIndefinitely") {
        put("snoozedIndefinitely", flag.clone());
    }
    if let Some(tags) = thread["tags"].as_array()
        && !tags.is_empty()
    {
        put("tags", thread["tags"].clone());
    }
    Ok(Value::Object(shell))
}

#[cfg(test)]
mod shell_tests;

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use ortres_store::migrations::{RunMigrationsOptions, run_migration_module, run_migrations};
    use ortres_store::projection_apply::ProjectionWriter;
    use ortres_store::shell_snapshot::get_thread_shell;
    use serde_json::json;

    use super::*;

    pub(super) struct NoHosts;

    impl ChangeRequestHosts for NoHosts {
        fn parse_change_request_url(
            &self,
            _url: &str,
        ) -> Option<ortres_store::thread_pull_requests::ChangeRequestLink> {
            None
        }

        fn canonical_repository_key(&self, key: &str) -> String {
            key.to_owned()
        }

        fn has_repository_key(&self, _key: &str) -> bool {
            false
        }
    }

    fn event(event_type: &str, at: &str, payload: Value) -> Value {
        json!({ "type": event_type, "threadId": "thread", "occurredAt": at, "payload": payload })
    }

    fn applied(projection: ThreadRecords, event: Value) -> ThreadRecords {
        apply_to_projection(projection, &event, &NoHosts)
    }

    fn created() -> ThreadRecords {
        empty_projection(&event(
            "thread.created",
            "1",
            json!({ "id": "thread", "updatedAt": "1", "activeProviderThreadId": null }),
        ))
    }

    #[test]
    fn a_lifecycle_write_keeps_what_the_run_recorded() {
        let mut projection = applied(
            created(),
            event(
                "run.created",
                "2",
                json!({ "id": "run", "status": "running", "delegatedCompletion": { "n": 1 } }),
            ),
        );
        projection = applied(
            projection,
            event(
                "run.output-submitted",
                "3",
                json!({ "runId": "run", "output": "submitted" }),
            ),
        );
        projection = applied(
            projection,
            event(
                "run.updated",
                "4",
                json!({ "id": "run", "status": "completed", "output": "stale" }),
            ),
        );
        assert_eq!(
            projection.runs,
            [
                json!({ "id": "run", "status": "completed", "output": "submitted",
                "delegatedCompletion": { "n": 1 } })
            ]
        );
        assert_eq!(projection.thread["updatedAt"], "4");
    }

    #[test]
    fn only_a_provider_thread_that_has_started_becomes_active() {
        let thread = |id: &str, status: &str, tasks: Value| {
            json!({ "id": id, "appThreadId": "thread", "status": status, "firstRunOrdinal": null,
                "nativeThreadRef": null, "providerSessionId": null,
                "pendingBackgroundTasks": tasks })
        };
        let mut projection = created();
        for (run, payload) in [
            ("run:1", thread("live", "idle", json!([{ "taskId": "a" }]))),
            (
                "run:2",
                thread(
                    "live",
                    "idle",
                    json!([{ "taskId": "a" }, { "taskId": "b" }]),
                ),
            ),
            ("run:2", thread("queued", "not_loaded", json!([]))),
        ] {
            let mut update = event("provider-thread.updated", "2", payload);
            update["runId"] = json!(run);
            projection = applied(projection, update);
        }
        assert_eq!(projection.thread["activeProviderThreadId"], "live");
        assert_eq!(
            projection.provider_threads[0]["pendingBackgroundTasks"],
            json!([{ "taskId": "a", "runId": "run:1" }, { "taskId": "b", "runId": "run:2" }])
        );
    }

    #[test]
    fn a_visit_leaves_the_activity_time_alone() {
        let projection = applied(
            created(),
            event(
                "thread.visit-recorded",
                "9",
                json!({ "lastVisitedAt": "8" }),
            ),
        );
        assert_eq!(projection.thread["updatedAt"], "1");
        assert_eq!(projection.thread["lastVisitedAt"], "8");
        assert!(projection.thread.get("opens").is_none());
    }

    #[test]
    fn a_detached_session_and_a_replaced_row() {
        let mut projection = created();
        for (event_type, payload) in [
            ("provider-session.attached", json!({ "id": "one" })),
            ("provider-session.attached", json!({ "id": "two" })),
            (
                "provider-session.detached",
                json!({ "providerSessionId": "one" }),
            ),
            (
                "provider-turn.updated",
                json!({ "id": "turn", "tokenUsage": { "n": 1 } }),
            ),
            (
                "provider-turn.updated",
                json!({ "id": "turn", "status": "completed" }),
            ),
            (
                "subagent.updated",
                json!({ "id": "task", "completionDelivery": { "state": "pending" } }),
            ),
            (
                "subagent.updated",
                json!({ "id": "task", "status": "completed" }),
            ),
        ] {
            projection = applied(projection, event(event_type, "2", payload));
        }
        assert_eq!(projection.provider_sessions, [json!({ "id": "two" })]);
        assert_eq!(
            projection.provider_turns,
            [json!({ "id": "turn", "status": "completed", "tokenUsage": { "n": 1 } })]
        );
        assert_eq!(
            projection.subagents,
            [json!({ "id": "task", "status": "completed",
                "completionDelivery": { "state": "pending" } })]
        );
    }

    pub(super) fn database() -> rusqlite::Connection {
        let connection = rusqlite::Connection::open_in_memory().unwrap();
        run_migrations(
            &connection,
            RunMigrationsOptions::default(),
            &run_migration_module,
            &mut |_| {},
        )
        .unwrap();
        connection
    }

    const AT: &str = "2026-10-06T14:00:00.000Z";

    fn at(seconds: u32) -> String {
        format!("2026-10-06T14:00:{seconds:02}.000Z")
    }

    /// The events of a thread whose second run failed on its usage limit while a third waits.
    fn limited_thread() -> Vec<Value> {
        let thread = json!({
            "createdBy": "user", "creationSource": "web", "id": "thread", "projectId": "project",
            "title": "Limited", "providerInstanceId": "codex",
            "modelSelection": { "instanceId": "codex", "model": "gpt-5.4" },
            "runtimeMode": "full-access", "interactionMode": "default", "branch": null,
            "worktreePath": null, "activeProviderThreadId": null,
            "lineage": { "parentThreadId": null, "relationshipToParent": null,
                "rootThreadId": "thread" },
            "forkedFrom": null, "createdAt": AT, "updatedAt": AT, "archivedAt": null,
            "settledOverride": null, "settledAt": null, "lastVisitedAt": null, "deletedAt": null,
        });
        let run = |ordinal: u32, status: &str| {
            json!({
                "id": format!("run:{ordinal}"), "threadId": "thread", "ordinal": ordinal,
                "providerInstanceId": "codex",
                "modelSelection": { "instanceId": "codex", "model": "gpt-5.4" },
                "providerThreadId": null, "userMessageId": format!("message:{ordinal}"),
                "rootNodeId": format!("root:{ordinal}"), "activeAttemptId": null,
                "status": status, "requestedAt": at(ordinal), "startedAt": at(ordinal),
                "completedAt": at(ordinal), "checkpointId": null, "contextHandoffId": null,
            })
        };
        let message = |ordinal: u32| {
            json!({
                "id": format!("message:{ordinal}"), "threadId": "thread",
                "runId": format!("run:{ordinal}"), "nodeId": null, "createdBy": "user",
                "creationSource": "web", "role": "user", "text": "go", "attachments": [],
                "streaming": false, "createdAt": at(ordinal), "updatedAt": at(ordinal),
            })
        };
        let failure = json!({
            "id": "item:limit", "threadId": "thread", "runId": "run:2", "nodeId": "root:2",
            "providerThreadId": null, "providerTurnId": null, "nativeItemRef": null,
            "parentItemId": null, "ordinal": 1, "status": "failed", "title": null,
            "startedAt": AT, "completedAt": AT, "updatedAt": AT, "type": "error",
            "failure": { "class": "usage_limit", "message": "Limit reached", "code": null,
                "retryable": false, "resetAt": "2026-10-06T15:00:00.000Z" },
        });
        let mut held = run(3, "queued");
        held["queueHeld"] = json!(true);
        held["startedAt"] = Value::Null;
        held["completedAt"] = Value::Null;
        vec![
            event("thread.created", AT, thread),
            event("run.created", AT, run(1, "completed")),
            event("message.updated", AT, message(1)),
            event("run.created", AT, run(2, "failed")),
            event("message.updated", AT, message(2)),
            event("turn-item.updated", AT, failure),
            event("run.created", AT, held),
        ]
    }

    #[test]
    fn matches_the_shell_read_from_the_same_rows() {
        let connection = database();
        let events = limited_thread();
        let mut projection = empty_projection(&events[0]);
        for (index, event) in events.iter().enumerate() {
            let mut stored = event.clone();
            stored["id"] = json!(format!("event:{index}"));
            ProjectionWriter {
                connection: &connection,
                hosts: &NoHosts,
            }
            .apply(&stored, None)
            .unwrap();
            if index > 0 {
                projection = applied(projection, stored);
            }
        }
        let stored = get_thread_shell(&connection, "thread").flatten().unwrap();
        let visible = stored["visibleItemCount"].as_u64().unwrap();
        let shell = thread_shell_from_projection(&projection, &NoHosts, visible as usize).unwrap();
        assert_eq!(shell["latestRunId"], "run:2");
        assert_eq!(shell["lastErrorClass"], "usage_limit");
        assert_eq!(shell, stored);
    }

    #[test]
    fn a_waiting_card_and_a_silent_compaction() {
        let mut projection = empty_projection(&limited_thread()[0]);
        projection.runs = vec![json!({ "id": "run:1", "ordinal": 1, "status": "completed",
            "userMessageId": "message:1", "requestedAt": AT, "startedAt": AT,
            "completedAt": AT })];
        projection.messages = vec![
            json!({ "id": "message:1", "role": "user", "text": "/compact",
            "createdBy": "agent", "creationSource": "server", "updatedAt": AT }),
        ];
        projection.turn_items = vec![json!({ "id": "item:card", "type": "link_request",
            "nodeId": "node", "status": "waiting", "startedAt": null, "updatedAt": AT })];
        let shell = thread_shell_from_projection(&projection, &NoHosts, 0).unwrap();
        assert_eq!(shell["latestRunId"], Value::Null);
        assert_eq!(shell["status"], "idle");
        assert_eq!(shell["latestUserMessageAt"], Value::Null);
        assert_eq!(
            shell["pendingRuntimeRequest"],
            json!({ "id": "item:card", "kind": "user_input", "createdAt": AT,
                "blocking": true, "userOnly": true })
        );
    }
}

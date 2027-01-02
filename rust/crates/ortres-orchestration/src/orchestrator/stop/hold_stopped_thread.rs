use std::collections::HashSet;

use ortres_shared::date_parse::date_parse;

use crate::notification_mailbox::is_buffered_provider_notification;
use crate::orchestrator::prelude::*;

/// `command` is a `run.interrupt` or a `thread.stop`.
pub(crate) struct HoldStoppedThread<'a> {
    pub command: &'a Value,
    pub events: &'a mut Events,
    pub projection: &'a ThreadRecords,
    pub cohort_run_ids: &'a [String],
    pub now: &'a str,
}

/// The parent runs whose delegated results a Stop drops.
fn stopped_cohorts(projection: &ThreadRecords, cohort_run_ids: &[String]) -> Vec<String> {
    let delivers = projection
        .runs
        .iter()
        .filter(|run| !run["delegatedCompletion"]["delivery"].is_null())
        .filter_map(|run| text(run, "id"));
    let undelivered = projection
        .subagents
        .iter()
        .filter(|task| {
            text(task, "origin") == Some("app_owned")
                && !matches!(
                    text(&task["completionDelivery"], "state"),
                    Some("acknowledged" | "delivered" | "disposed")
                )
        })
        .filter_map(|task| text(task, "runId"));
    let mut cohorts: Vec<String> = Vec::new();
    for run_id in cohort_run_ids
        .iter()
        .map(String::as_str)
        .chain(delivers)
        .chain(undelivered)
    {
        if !cohorts.iter().any(|known| known == run_id) {
            cohorts.push(run_id.to_owned());
        }
    }
    cohorts
}

impl Orchestrator {
    /// `holdStoppedThread`.
    pub(crate) async fn hold_stopped_thread(&self, input: HoldStoppedThread<'_>) -> Dispatched {
        let HoldStoppedThread {
            command,
            events,
            projection,
            cohort_run_ids,
            now,
        } = input;
        let thread_id = required(&projection.thread, "id");
        let runs = &projection.runs;
        let recovery = self.stopped_limit_recovery(command, projection).await?;
        let thread = match recovery {
            None => projection.thread.clone(),
            Some(limit_recovery) => {
                let thread = spread(
                    &projection.thread,
                    json!({"limitRecovery": limit_recovery, "updatedAt": now}),
                );
                let event = json!({
                    "type": "thread.metadata-updated",
                    "threadId": thread_id,
                    "occurredAt": now,
                    "payload": thread,
                });
                self.emit(events, command, event);
                thread
            }
        };
        let buffered_message_ids = self.buffered_message_ids(thread_id, runs).await?;
        for run in runs {
            let status = text(run, "status");
            // A resumed queue can have a lower ordinal than a pending continuation source. Stop
            // must reach those sources even when interrupting the resumed run succeeds.
            if (status == Some("cancelled")
                || (status == Some("failed") && run.get("restartContinuationOfRunId").is_some()))
                && self
                    .awaits_restart_continuation(required(run, "id"))
                    .await
                    .map_err(map_dispatch_error(command))?
            {
                self.mark_stopped_run(MarkStoppedRun {
                    command,
                    events: &mut *events,
                    thread: &thread,
                    run,
                    now,
                })
                .await?;
            }
            if status != Some("queued") {
                continue;
            }
            if buffered_message_ids.contains(required(run, "userMessageId")) {
                let cancel = json!({
                    "type": "queued-run.cancel",
                    "commandId": command["commandId"],
                    "threadId": thread_id,
                    "runId": run["id"],
                });
                self.dispatch_queued_run_cancel(&cancel, events, Disposes::Wake)
                    .await?;
                continue;
            }
            if run["queueHeld"] == true {
                continue;
            }
            let event = json!({
                "type": "run.updated",
                "threadId": thread_id,
                "runId": run["id"],
                "providerInstanceId": run["providerInstanceId"],
                "occurredAt": now,
                "payload": spread(run, json!({"queueHeld": true})),
            });
            self.emit(events, command, event);
        }
        let pull_requests = list(&thread, "pullRequests");
        if pull_requests.iter().any(|link| link.get("watch").is_some()) {
            let ended: Vec<Value> = pull_requests
                .iter()
                .map(|link| {
                    let Some(watch) = link.get("watch").filter(|watch| !watch.is_null()) else {
                        return link.clone();
                    };
                    let stopped = spread(watch, json!({"stoppedAt": now}));
                    with_pull_request_watch(&spread(link, json!({"watch": stopped})), None)
                })
                .collect();
            let event = json!({
                "type": "thread.pull-request-synced",
                "threadId": thread_id,
                "providerInstanceId": thread["providerInstanceId"],
                "occurredAt": now,
                "payload": spread(&thread, json!({"pullRequests": ended})),
            });
            self.emit(events, command, event);
        }
        // Each disposal reads the events the ones before it wrote.
        for parent_run_id in stopped_cohorts(projection, cohort_run_ids) {
            let current = self
                .get_projection_with_pending_events(thread_id, events, None)
                .await?;
            self.dispose_delegated_completion_cohort(DisposeDelegatedCompletionCohort {
                command,
                events: &mut *events,
                projection: &current,
                parent_run_id: &parent_run_id,
                disposition: "stopped",
                now,
                cancel_queued_delivery: true,
                interrupted_wake_task_ids: None,
            });
        }
        self.close_pending_link_requests(command, events, thread_id, now)
            .await
    }

    /// The `limitRecovery` a Stop leaves, or `None` when it stays as it is. A thread that just
    /// reached its usage limit gets one that resumes nothing.
    async fn stopped_limit_recovery(
        &self,
        command: &Value,
        projection: &ThreadRecords,
    ) -> Dispatched<Option<Value>> {
        let current = &projection.thread["limitRecovery"];
        let mut reached = None;
        if let Some(latest) = latest_executed_run(&projection.runs)
            && text(latest, "status") == Some("failed")
        {
            let latest_id = required(latest, "id");
            let records = self
                .projection_store
                .get_thread_records(
                    required(&projection.thread, "id"),
                    &[ProjectionRecordField::TurnItems],
                    ProjectionRecordFilter {
                        turn_item_types: strings(&["error"]),
                        turn_item_run_ids: Some(vec![Some(latest_id.to_owned())]),
                        ..ProjectionRecordFilter::default()
                    },
                )
                .await
                .map_err(map_dispatch_error(command))?;
            if let Some(failure) = latest_root_provider_failure(latest, &records.turn_items)
                && text(failure, "class") == Some("usage_limit")
                && let Some(reset_at) = text(failure, "resetAt")
                && date_parse(reset_at).is_some()
                && (text(current, "runId") != Some(latest_id)
                    || text(current, "resetAt") != Some(reset_at))
            {
                reached = Some(json!({
                    "runId": latest_id,
                    "resetAt": reset_at,
                    "autoResume": false,
                    "snooze": false,
                }));
            }
        }
        let recovery = match &reached {
            Some(recovery) => recovery,
            None if current["autoResume"] == true => current,
            None => return Ok(None),
        };
        Ok(Some(spread(
            recovery,
            json!({"autoResume": false, "requestId": command["commandId"]}),
        )))
    }

    /// `bufferedMessageIds`: the queued messages a provider sent on its own.
    async fn buffered_message_ids(
        &self,
        thread_id: &str,
        runs: &[Value],
    ) -> Dispatched<HashSet<String>> {
        let queued_message_ids: Vec<String> = runs
            .iter()
            .filter(|run| text(run, "status") == Some("queued"))
            .map(|run| required(run, "userMessageId").to_owned())
            .collect();
        if queued_message_ids.is_empty() {
            return Ok(HashSet::new());
        }
        let records = self
            .projection_store
            .get_thread_records(
                thread_id,
                &[ProjectionRecordField::Messages],
                ProjectionRecordFilter {
                    message_ids: Some(queued_message_ids),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await
            .map_err(projection_error(thread_id))?;
        Ok(records
            .messages
            .iter()
            .filter(|message| {
                is_buffered_provider_notification(&notification_mailbox_message(message))
            })
            .map(|message| required(message, "id").to_owned())
            .collect())
    }
}

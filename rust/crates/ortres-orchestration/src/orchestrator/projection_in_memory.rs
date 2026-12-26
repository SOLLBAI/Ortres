//! `emptyProjection` and `applyToProjection` of `ProjectionStore.ts`, over a thread's records.
//! The records carry no `updatedAt` or `visibleTurnItems` of their own.

use ortres_store::projection_apply::{
    attribute_pending_background_tasks, is_queued_provider_thread_placeholder,
};
use ortres_store::thread_pull_requests::{ChangeRequestHosts, updated_thread_pull_requests};
use ortres_store::thread_records::records::ThreadRecords;
use serde_json::Value;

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

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    struct NoHosts;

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
}

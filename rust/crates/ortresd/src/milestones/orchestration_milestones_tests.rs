//! `OrchestrationMilestones.test.ts`, with the thread records it derives from written out.

use std::sync::Arc;

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::*;
use crate::milestones::milestone_hub;

const PARENT: &str = "thread:milestone-parent";
const CHILD: &str = "thread:milestone-child";
const STEP: &str = "thread:milestone-workflow-step";
const BEFORE: &str = "2026-03-01T09:59:59.999Z";
const NOW: &str = "2026-03-01T10:00:00.000Z";
const NOW_MS: i64 = 1_772_359_200_000;

fn thread(id: &str) -> Value {
    let child = id == CHILD;
    let mut thread = json!({
        "id": id,
        "projectId": "project:milestones",
        "lineage": {
            "parentThreadId": if child { json!(PARENT) } else { Value::Null },
            "relationshipToParent": if child { "subagent" } else { "root" },
        },
    });
    if id == STEP {
        thread["workflowRun"] = json!({ "runId": "workflow-run:milestones" });
    }
    thread
}

fn milestones(hub: &MilestoneHub) -> OrchestrationMilestones {
    let get_thread: GetThread = Box::new(|id| Box::pin(std::future::ready(Ok(thread(&id)))));
    OrchestrationMilestones::new(hub.clone(), get_thread, NOW_MS)
}

fn event(kind: &str, thread_id: &str, payload: Value) -> Value {
    json!({ "threadId": thread_id, "type": kind, "occurredAt": NOW, "payload": payload })
}

fn ended(thread_id: &str, run: &str, status: &str) -> Value {
    let payload = json!({
        "id": run,
        "status": status,
        "providerInstanceId": "codex",
        "startedAt": NOW,
        "completedAt": NOW,
    });
    event("run.updated", thread_id, payload)
}

fn request(status: &str) -> Value {
    let payload = json!({
        "id": "request:milestone",
        "kind": "command",
        "status": status,
        "createdAt": NOW,
        "resolvedAt": if status == "pending" { Value::Null } else { json!(NOW) },
    });
    event("runtime-request.updated", PARENT, payload)
}

fn guest_message(id: &str, status: &str) -> Value {
    json!({ "id": id, "status": status, "submittedAt": NOW })
}

fn shared(messages: Option<Vec<Value>>) -> Value {
    let mut payload = thread(PARENT);
    payload["guestShare"] = messages.map_or(
        Value::Null,
        |messages| json!({ "id": "share:milestone", "guestName": "Sam", "messages": messages }),
    );
    event("thread.guest-share-updated", PARENT, payload)
}

fn wake(created_at: &str) -> Value {
    let payload = json!({
        "id": "message:pr-wake",
        "createdAt": created_at,
        "notification": {
            "source": {
                "kind": "monitor",
                "pullRequest": {
                    "host": "github.com",
                    "repository": "me/app",
                    "number": 7,
                    "watchEnded": true,
                },
            },
            "outcome": "completed",
            "summary": "#7: checks passed",
        },
    });
    event("message.updated", PARENT, payload)
}

#[tokio::test]
async fn tells_each_thread_transition_once_with_its_lineage() {
    let hub = milestone_hub::make(Arc::new(|| NOW_MS));
    let mut feeder = milestones(&hub);
    let one = || guest_message("guest:one", "pending");
    let sent = || guest_message("guest:one", "sent");
    for event in [
        ended(PARENT, "run:parent", "completed"),
        // A later update of a settled run is not a second settlement.
        ended(PARENT, "run:parent", "completed"),
        ended(CHILD, "run:child", "failed"),
        request("pending"),
        request("resolved"),
        shared(Some(vec![one()])),
        shared(Some(vec![sent()])),
        shared(Some(vec![sent(), guest_message("guest:two", "pending")])),
        shared(None),
        wake(NOW),
        wake(NOW),
        ended(STEP, "run:step", "completed"),
    ] {
        feeder.handle(&event).await;
    }

    let filter = json!({ "includeSubagentChildren": true });
    let (events, _) = hub.recent(None, None, Some(&filter));
    let told: Vec<Value> = events
        .iter()
        .map(|event| {
            json!([
                event["id"],
                event["threadId"],
                event["parentThreadId"],
                event["isSubagentChild"],
            ])
        })
        .collect();
    let of_parent = |id: &str| json!([id, PARENT, null, false]);
    assert_eq!(
        told,
        [
            of_parent("thread.run_settled:run:parent"),
            json!(["thread.run_settled:run:child", CHILD, PARENT, true]),
            of_parent("thread.needs_input:request:milestone"),
            of_parent("thread.input_resolved:request:milestone"),
            of_parent("thread.guest_request:guest:one"),
            of_parent("thread.guest_request_resolved:guest:one"),
            of_parent("thread.guest_request:guest:two"),
            of_parent("thread.guest_request_resolved:guest:two"),
            of_parent("pr.watch_wake:message:pr-wake"),
            json!(["thread.run_settled:run:step", STEP, null, false]),
        ]
    );
    let of_run = json!({ "workflowRunIds": ["workflow-run:milestones"] });
    let (of_run, _) = hub.recent(None, None, Some(&of_run));
    assert_eq!(of_run.len(), 1);
    assert_eq!(of_run[0]["threadId"], STEP);
    assert_eq!(
        events[1],
        json!({
            "id": "thread.run_settled:run:child",
            "occurredAt": NOW,
            "projectId": "project:milestones",
            "threadId": CHILD,
            "parentThreadId": PARENT,
            "actor": { "type": "agent", "id": "codex" },
            "isSubagentChild": true,
            "type": "thread.run_settled",
            "runId": "run:child",
            "outcome": "failed",
        })
    );
    assert_eq!(events[2]["kind"], "approval");
    assert_eq!(events[2]["actor"], json!({ "type": "agent" }));
    assert_eq!(events[3]["resolution"], "resolved");
    assert_eq!(events[3]["actor"], json!({ "type": "user" }));
    let guest = json!({ "type": "guest", "id": "share:milestone", "label": "Sam" });
    assert_eq!(events[4]["actor"], guest);
    assert_eq!(events[5]["resolution"], "sent");
    assert_eq!(events[7]["resolution"], "closed");
    assert_eq!(
        events[8]["pullRequests"],
        json!([{ "host": "github.com", "repository": "me/app", "number": 7 }])
    );
    assert_eq!(events[8]["watchEnded"], true);
    assert_eq!(events[8]["summary"], "#7: checks passed");
    let (without_children, _) = hub.recent(None, None, None);
    assert!(
        without_children
            .iter()
            .all(|event| event["threadId"] != CHILD)
    );
}

#[tokio::test]
async fn tells_nothing_of_what_changed_before_it_started() {
    let hub = milestone_hub::make(Arc::new(|| NOW_MS));
    let mut feeder = milestones(&hub);
    let mut old_run = ended(PARENT, "run:old", "completed");
    old_run["payload"]["completedAt"] = json!(BEFORE);
    let mut unstarted = ended(PARENT, "run:unstarted", "cancelled");
    unstarted["payload"]["startedAt"] = Value::Null;
    let mut old_request = request("pending");
    old_request["payload"]["createdAt"] = json!(BEFORE);
    for event in [old_run, unstarted, old_request, wake(BEFORE)] {
        feeder.handle(&event).await;
    }
    assert_eq!(hub.recent(None, None, None).0, Vec::<Value>::new());
}

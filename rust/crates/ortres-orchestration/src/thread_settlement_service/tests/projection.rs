//! `ProjectionSettlement.test.ts`, against a database file.

use std::collections::BTreeSet;
use std::path::PathBuf;

use ortres_provider::provider_core::server_random_uuid::random_uuid_v4;
use ortres_shared::date_parse::date_parse;
use ortres_store::control_reads::ControlReadError;
use ortres_store::control_reads::single_records::get_thread;
use ortres_store::migrations::{RunMigrationsOptions, run_migration_module, run_migrations};
use ortres_store::projection_apply::ProjectionWriter;
use ortres_store::settlement_candidates::{
    get_settlement_candidates, get_threads_with_pull_requests,
};
use ortres_store::shell_snapshot::get_shell_snapshot;
use ortres_store::shell_thread_rows::{ShellLocation, ShellRowOptions};
use ortres_store::thread_pull_requests::{ChangeRequestHosts, ChangeRequestLink};
use ortres_store::thread_records::records::get_thread_records;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use pretty_assertions::assert_eq;
use rusqlite::Connection;
use serde_json::{Value, json};

use crate::orchestrator::projection_in_memory::thread_shell_from_projection;
use crate::thread_settlement_service::{
    AutoSettlementSettings, is_auto_settlement_candidate, is_snoozed, resolve_auto_settlement_at,
};

const NOW: &str = "2026-09-04T12:00:00.000Z";
const OLD: &str = "2026-08-25T12:00:00.000Z";
const TOMORROW: &str = "2026-09-05T12:00:00.000Z";

struct NoHosts;

impl ChangeRequestHosts for NoHosts {
    fn parse_change_request_url(&self, _url: &str) -> Option<ChangeRequestLink> {
        None
    }

    fn canonical_repository_key(&self, key: &str) -> String {
        key.to_owned()
    }

    fn has_repository_key(&self, _key: &str) -> bool {
        false
    }
}

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Store {
    connection: Connection,
    _folder: Folder,
}

fn store() -> Store {
    let folder =
        Folder(std::env::temp_dir().join(format!("ortres-settlement-{}", random_uuid_v4())));
    std::fs::create_dir(&folder.0).unwrap();
    let connection = Connection::open(folder.0.join("state.sqlite")).unwrap();
    run_migrations(
        &connection,
        RunMigrationsOptions::default(),
        &run_migration_module,
        &mut |_| {},
    )
    .unwrap();
    Store {
        connection,
        _folder: folder,
    }
}

impl Store {
    fn apply(&self, event_type: &str, thread_id: &str, occurred_at: &str, payload: Value) {
        let event = json!({
            "id": format!("event:{event_type}:{thread_id}"),
            "type": event_type,
            "threadId": thread_id,
            "occurredAt": occurred_at,
            "payload": payload,
        });
        ProjectionWriter {
            connection: &self.connection,
            hosts: &NoHosts,
        }
        .apply(&event, None)
        .unwrap();
    }

    fn create_thread(&self, name: &str, overrides: Value) -> String {
        let id = format!("thread:settlement:{name}");
        let thread = with(
            json!({
                "createdBy": "user",
                "creationSource": "web",
                "id": id,
                "projectId": "project:settlement",
                "title": name,
                "providerInstanceId": "codex",
                "modelSelection": { "instanceId": "codex", "model": "test-model" },
                "runtimeMode": "full-access",
                "interactionMode": "default",
                "branch": "feature",
                "worktreePath": null,
                "activeProviderThreadId": null,
                "lineage": {
                    "parentThreadId": null,
                    "relationshipToParent": null,
                    "rootThreadId": id,
                },
                "forkedFrom": null,
                "createdAt": OLD,
                "updatedAt": OLD,
                "archivedAt": null,
                "settledOverride": null,
                "settledAt": null,
                "lastVisitedAt": null,
                "deletedAt": null,
            }),
            overrides,
        );
        self.apply("thread.created", &id, OLD, thread);
        id
    }

    fn create_run(&self, thread_id: &str, status: &str, ordinal: u32) -> String {
        let id = format!("run:{thread_id}:{ordinal}");
        let completed = matches!(status, "completed" | "rolled_back" | "failed");
        self.apply(
            "run.created",
            thread_id,
            OLD,
            json!({
                "id": id,
                "threadId": thread_id,
                "ordinal": ordinal,
                "providerInstanceId": "codex",
                "modelSelection": { "instanceId": "codex", "model": "test-model" },
                "providerThreadId": null,
                "userMessageId": format!("message:{id}"),
                "rootNodeId": null,
                "activeAttemptId": null,
                "status": status,
                "requestedAt": OLD,
                "startedAt": if status == "queued" { Value::Null } else { json!(OLD) },
                "completedAt": if completed { json!(OLD) } else { Value::Null },
                "checkpointId": null,
                "contextHandoffId": null,
            }),
        );
        id
    }

    fn completed_run(&self, thread_id: &str) -> String {
        self.create_run(thread_id, "completed", 1)
    }

    fn create_item(&self, thread_id: &str, run_id: &str, status: &str, persistent: bool) {
        self.apply(
            "turn-item.updated",
            thread_id,
            OLD,
            json!({
                "id": format!("item:{run_id}"),
                "threadId": thread_id,
                "runId": run_id,
                "nodeId": null,
                "providerThreadId": null,
                "providerTurnId": null,
                "nativeItemRef": null,
                "parentItemId": null,
                "ordinal": 1,
                "type": "dynamic_tool",
                "status": status,
                "title": null,
                "startedAt": OLD,
                "completedAt": if status == "completed" { json!(OLD) } else { Value::Null },
                "updatedAt": OLD,
                "toolName": "background",
                "input": if persistent { json!({ "persistent": true }) } else { Value::Null },
                "output": null,
            }),
        );
    }

    fn message(&self, thread_id: &str, id: &str, by: &str, source: &str, at: &str, text: &str) {
        self.apply(
            "message.updated",
            thread_id,
            at,
            json!({
                "createdBy": by,
                "creationSource": source,
                "id": format!("message:settlement:{id}"),
                "threadId": thread_id,
                "runId": null,
                "nodeId": null,
                "role": "user",
                "text": text,
                "attachments": [],
                "streaming": false,
                "createdAt": at,
                "updatedAt": at,
            }),
        );
    }

    fn candidates(&mut self, thread_id: Option<&str>) -> Vec<Value> {
        get_settlement_candidates(&mut self.connection, thread_id).unwrap()
    }

    fn pull_request_threads(&self, thread_id: Option<&str>, include_archived: bool) -> Vec<Value> {
        get_threads_with_pull_requests(&self.connection, thread_id, include_archived).unwrap()
    }

    fn shell(&self, options: ShellRowOptions) -> Value {
        get_shell_snapshot(&self.connection, &options).unwrap()
    }
}

fn with(mut value: Value, patch: Value) -> Value {
    let Value::Object(patch) = patch else {
        panic!("a patch is an object")
    };
    value.as_object_mut().unwrap().extend(patch);
    value
}

fn ids(rows: &[Value]) -> Vec<&str> {
    rows.iter().map(|row| row["id"].as_str().unwrap()).collect()
}

fn id_set(rows: &[Value]) -> BTreeSet<&str> {
    ids(rows).into_iter().collect()
}

fn set<'a>(ids: &[&'a String]) -> BTreeSet<&'a str> {
    ids.iter().map(|id| id.as_str()).collect()
}

fn millis(row: &Value, key: &str) -> Option<i64> {
    row[key].as_str().and_then(date_parse)
}

/// The settings of the TypeScript case: inactivity settles after seven days.
fn settles_at(thread: &Value, now_ms: i64) -> Option<i64> {
    resolve_auto_settlement_at(
        thread,
        None,
        now_ms,
        AutoSettlementSettings {
            auto_settle_after_days: Some(7.0),
            auto_settle_on_merge: false,
            auto_settle_keep_pull_requests: false,
        },
    )
}

#[test]
fn sql_pending_approvals_wake_a_snoozed_question_even_with_older_creation_times() {
    let store = store();
    let thread_id = store.create_thread(
        "snoozed-question-approval",
        json!({ "snoozedAt": NOW, "snoozedUntil": TOMORROW }),
    );
    let question = json!({
        "id": "question",
        "nodeId": "node:question",
        "providerTurnId": null,
        "nativeRequestRef": null,
        "kind": "user_input",
        "status": "pending",
        "responseCapability": { "type": "message" },
        "createdAt": "2026-09-04T11:00:00.000Z",
        "resolvedAt": null,
    });
    let approval = with(
        question.clone(),
        json!({ "id": "approval", "kind": "command", "createdAt": OLD }),
    );
    let newer_approval = with(
        approval.clone(),
        json!({ "id": "newer-approval", "createdAt": "2026-08-25T13:00:00.000Z" }),
    );
    let set_request = |request: Value| {
        store.apply("runtime-request.updated", &thread_id, NOW, request);
    };
    let assert_pending = |expected: &str, snoozed: bool| {
        let snapshot = store.shell(ShellRowOptions::default());
        let shell = snapshot["threads"]
            .as_array()
            .unwrap()
            .iter()
            .find(|shell| shell["id"] == thread_id.as_str())
            .unwrap();
        let records = get_thread_records(
            &store.connection,
            &thread_id,
            &[
                ProjectionRecordField::Runs,
                ProjectionRecordField::Attempts,
                ProjectionRecordField::Nodes,
                ProjectionRecordField::Subagents,
                ProjectionRecordField::ProviderSessions,
                ProjectionRecordField::ProviderThreads,
                ProjectionRecordField::ProviderTurns,
                ProjectionRecordField::RuntimeRequests,
                ProjectionRecordField::Messages,
                ProjectionRecordField::Plans,
                ProjectionRecordField::TurnItems,
                ProjectionRecordField::CheckpointScopes,
                ProjectionRecordField::Checkpoints,
                ProjectionRecordField::ContextHandoffs,
                ProjectionRecordField::ContextTransfers,
            ],
            &ProjectionRecordFilter::default(),
        )
        .unwrap();
        let projected = thread_shell_from_projection(&records, &NoHosts, 0).unwrap();
        for candidate in [shell, &projected] {
            assert_eq!(candidate["pendingRuntimeRequest"]["id"], expected);
            assert_eq!(is_snoozed(candidate, date_parse(NOW).unwrap()), snoozed);
        }
    };
    set_request(with(
        question.clone(),
        json!({ "id": "older-question", "createdAt": OLD }),
    ));
    set_request(question.clone());
    assert_pending("question", true);

    // A request becoming pending can retain a creation time older than the snooze.
    set_request(approval.clone());
    assert_pending("approval", false);
    set_request(newer_approval.clone());
    assert_pending("newer-approval", false);
    set_request(with(
        newer_approval,
        json!({ "status": "resolved", "resolvedAt": NOW }),
    ));
    assert_pending("approval", false);
    set_request(with(
        approval,
        json!({ "status": "resolved", "resolvedAt": NOW }),
    ));
    assert_pending("question", true);
}

#[test]
fn sql_discovers_settlement_work_with_the_same_activity_and_background_semantics_as_the_shell() {
    let mut store = store();
    let idle = store.create_thread("idle", json!({}));
    let completed = store.create_thread("completed", json!({}));
    store.completed_run(&completed);
    for (name, overrides) in [
        ("archived", json!({ "archivedAt": OLD })),
        ("deleted", json!({ "deletedAt": OLD })),
        ("settled", json!({ "settledOverride": "settled" })),
        ("unsettled", json!({ "settledOverride": "active" })),
        ("pinned", json!({ "pinnedAt": OLD })),
        (
            "auto-settle-disabled",
            json!({ "autoSettleDisabledAt": OLD }),
        ),
    ] {
        let thread = store.create_thread(name, overrides);
        store.completed_run(&thread);
    }
    for status in ["preparing", "starting", "running", "waiting"] {
        let thread = store.create_thread(status, json!({}));
        store.create_run(&thread, status, 1);
    }
    let queued = store.create_thread("queued", json!({}));
    store.create_run(&queued, "queued", 1);
    let blocked = store.create_thread("blocked", json!({}));
    store.apply(
        "runtime-request.updated",
        &blocked,
        OLD,
        json!({
            "id": "request:settlement",
            "nodeId": "node:settlement",
            "providerTurnId": null,
            "nativeRequestRef": null,
            "kind": "user_input",
            "status": "pending",
            "responseCapability": { "type": "not_resumable", "reason": "Process stopped" },
            "createdAt": OLD,
            "resolvedAt": null,
        }),
    );
    let recent = store.create_thread("recent-message", json!({}));
    store.completed_run(&recent);
    store.message(&recent, "recent", "user", "web", NOW, "Next turn");
    let snoozed = store.create_thread(
        "snoozed",
        json!({ "snoozedUntil": TOMORROW, "snoozedAt": NOW }),
    );
    store.completed_run(&snoozed);
    let woke = store.create_thread(
        "woke",
        json!({ "snoozedUntil": TOMORROW, "snoozedAt": "2026-08-24T12:00:00.000Z" }),
    );
    store.create_run(&woke, "failed", 1);
    let background = store.create_thread("idle-background", json!({}));
    let run = store.completed_run(&background);
    store.create_item(&background, &run, "idle", false);
    let persistent = store.create_thread("persistent-monitor", json!({}));
    let run = store.completed_run(&persistent);
    store.create_item(&persistent, &run, "running", true);
    let rolled_back = store.create_thread("rolled-back-background", json!({}));
    let run = store.create_run(&rolled_back, "rolled_back", 1);
    store.create_item(&rolled_back, &run, "running", false);
    store.create_run(&rolled_back, "completed", 2);
    let roster = store.create_thread("provider-roster", json!({}));
    store.completed_run(&roster);
    store.apply(
        "provider-thread.updated",
        &roster,
        OLD,
        json!({
            "id": "provider-thread:settlement",
            "appThreadId": roster,
            "ownerNodeId": null,
            "driver": "codex",
            "providerInstanceId": "codex",
            "providerSessionId": null,
            "nativeThreadRef": null,
            "nativeConversationHeadRef": null,
            "status": "idle",
            "firstRunOrdinal": null,
            "lastRunOrdinal": null,
            "handoffIds": [],
            "forkedFrom": null,
            "createdAt": OLD,
            "updatedAt": OLD,
            "pendingBackgroundTasks": [{ "taskId": "running-task", "kind": "subagent" }],
        }),
    );

    let now_ms = date_parse(NOW).unwrap();
    let candidates = store.candidates(None);
    let shell = store.shell(ShellRowOptions {
        location: Some(ShellLocation::Active),
        ..ShellRowOptions::default()
    });
    let shell_threads = shell["threads"].as_array().unwrap();
    let eligible: Vec<Value> = candidates
        .iter()
        .filter(|thread| is_auto_settlement_candidate(thread, now_ms))
        .cloned()
        .collect();
    let shell_eligible: Vec<Value> = shell_threads
        .iter()
        .filter(|thread| is_auto_settlement_candidate(thread, now_ms))
        .cloned()
        .collect();
    assert_eq!(
        id_set(&eligible),
        set(&[
            &idle,
            &completed,
            &queued,
            &woke,
            &background,
            &persistent,
            &rolled_back
        ])
    );
    assert_eq!(id_set(&eligible), id_set(&shell_eligible));
    for candidate in &candidates {
        let expected = shell_threads
            .iter()
            .find(|thread| thread["id"] == candidate["id"])
            .unwrap();
        assert_eq!(
            candidate["pendingBackgroundTasks"],
            expected["pendingBackgroundTasks"]
        );
        let mut expected = expected.clone();
        expected["latestResumingMessageAt"] = candidate["latestResumingMessageAt"].clone();
        assert_eq!(settles_at(candidate, now_ms), settles_at(&expected, now_ms));
    }
    assert_eq!(
        get_thread(&store.connection, &completed).unwrap()["createdAt"],
        OLD
    );
    assert!(matches!(
        get_thread(&store.connection, "missing"),
        Err(ControlReadError::ThreadNotFound(_))
    ));
}

#[test]
fn sql_the_resuming_message_time_counts_mcp_sends_and_ignores_agent_notifications() {
    let mut store = store();
    let thread_id = store.create_thread("agent-woken", json!({}));
    store.completed_run(&thread_id);
    let written = "2026-09-04T10:00:00.000Z";
    let sent = "2026-09-04T11:00:00.000Z";
    store.message(&thread_id, "written", "user", "web", written, "written");
    store.message(&thread_id, "sent", "agent", "mcp", sent, "sent");
    store.message(
        &thread_id,
        "notification",
        "agent",
        "provider",
        NOW,
        "notification",
    );

    let candidates = store.candidates(Some(&thread_id));
    let candidate = candidates.first().unwrap();
    assert_eq!(candidate["latestUserMessageAt"], NOW);
    assert_eq!(candidate["latestResumingMessageAt"], sent);
    let snapshot = store.shell(ShellRowOptions::default());
    let shell = snapshot["threads"]
        .as_array()
        .unwrap()
        .iter()
        .find(|shell| shell["id"] == thread_id.as_str())
        .unwrap();
    assert_eq!(shell["latestUserAuthoredMessageAt"], written);
}

fn pull_request_link(number: u32) -> Value {
    json!({
        "host": "github.com",
        "repository": "owner/repository",
        "number": number,
        "url": format!("https://github.com/owner/repository/pull/{number}"),
        "source": "manual",
        "linkedAt": OLD,
        "snapshot": null,
        "stack": null,
    })
}

#[test]
fn sql_lists_only_active_threads_with_pull_request_links_oldest_first() {
    let store = store();
    store.create_thread("no-links", json!({}));
    store.create_thread("empty-links", json!({ "pullRequests": [] }));
    let archived = store.create_thread(
        "archived-link",
        json!({ "archivedAt": OLD, "pullRequests": [pull_request_link(1)] }),
    );
    let settled = store.create_thread(
        "settled-link",
        json!({
            "settledOverride": "settled",
            "settledAt": OLD,
            "updatedAt": "2026-08-23T12:00:00.000Z",
            "pullRequests": [pull_request_link(2)],
        }),
    );
    let open = store.create_thread(
        "open-link",
        json!({ "pullRequests": [pull_request_link(3), pull_request_link(4)] }),
    );

    let threads: Vec<Value> = store
        .pull_request_threads(None, false)
        .iter()
        .map(|thread| {
            json!([
                thread["id"],
                thread["settledOverride"],
                thread["pullRequests"].as_array().map(Vec::len),
            ])
        })
        .collect();
    assert_eq!(
        threads,
        [json!([settled, "settled", 1]), json!([open, null, 2])]
    );
    assert_eq!(
        ids(&store.pull_request_threads(Some(&open), false)),
        [open.as_str()]
    );
    assert_eq!(
        ids(&store.pull_request_threads(None, true)),
        [settled.as_str(), archived.as_str(), open.as_str()]
    );
}

#[test]
fn sql_an_unsettled_only_shell_read_skips_settled_threads() {
    let store = store();
    let open = store.create_thread("unsettled-open", json!({}));
    let reopened =
        store.create_thread("unsettled-reopened", json!({ "settledOverride": "active" }));
    store.create_thread(
        "unsettled-manual",
        json!({ "settledOverride": "settled", "settledAt": OLD }),
    );
    store.create_thread("unsettled-auto", json!({ "settledAt": OLD }));
    store.create_thread("unsettled-archived", json!({ "archivedAt": OLD }));

    let shell = store.shell(ShellRowOptions {
        location: Some(ShellLocation::Active),
        unsettled_only: true,
        ..ShellRowOptions::default()
    });
    assert_eq!(
        id_set(shell["threads"].as_array().unwrap()),
        set(&[&open, &reopened])
    );
    assert_eq!(shell["archivedThreads"], json!([]));
    let all = store.shell(ShellRowOptions {
        location: Some(ShellLocation::Active),
        ..ShellRowOptions::default()
    });
    assert_eq!(all["threads"].as_array().unwrap().len(), 4);
}

#[test]
fn sql_a_subagent_thread_becomes_a_candidate_once_its_parent_is_done() {
    let mut store = store();
    let parent = store.create_thread("subagent-parent", json!({}));
    let child = store.create_thread(
        "subagent-child",
        json!({ "lineage": {
            "parentThreadId": parent,
            "relationshipToParent": "subagent",
            "rootThreadId": parent,
        } }),
    );
    assert_eq!(ids(&store.candidates(None)), [parent.as_str()]);

    let parent_thread = get_thread(&store.connection, &parent).unwrap();
    for (event_type, overrides) in [
        (
            "thread.settled",
            json!({ "settledOverride": "settled", "settledAt": NOW }),
        ),
        ("thread.archived", json!({ "archivedAt": NOW })),
        ("thread.deleted", json!({ "deletedAt": NOW })),
    ] {
        let payload = with(
            with(parent_thread.clone(), overrides),
            json!({ "updatedAt": NOW }),
        );
        store.apply(event_type, &parent, NOW, payload);
        assert_eq!(ids(&store.candidates(None)), [child.as_str()]);
    }
    let orphan = store.create_thread(
        "orphan",
        json!({ "lineage": {
            "parentThreadId": "missing-parent",
            "relationshipToParent": "subagent",
            "rootThreadId": parent,
        } }),
    );
    assert_eq!(id_set(&store.candidates(None)), set(&[&child, &orphan]));
}

// The TypeScript file has no case for this; only the SQL keeps such a thread out.
#[test]
fn sql_a_waiting_link_card_keeps_a_thread_out_until_the_user_writes_after_it() {
    let mut store = store();
    let thread_id = store.create_thread("link-card", json!({}));
    let run = store.completed_run(&thread_id);
    let card_at = "2026-08-26T12:00:00.000Z";
    store.apply(
        "turn-item.updated",
        &thread_id,
        card_at,
        json!({
            "id": format!("item:link:{run}"),
            "threadId": thread_id,
            "runId": run,
            "nodeId": null,
            "providerThreadId": null,
            "providerTurnId": null,
            "nativeItemRef": null,
            "parentItemId": null,
            "ordinal": 1,
            "type": "link_request",
            "status": "waiting",
            "title": null,
            "startedAt": card_at,
            "completedAt": null,
            "updatedAt": card_at,
            "requestId": "link:1",
            "reason": "Link the other server",
        }),
    );
    assert_eq!(ids(&store.candidates(None)), Vec::<&str>::new());

    store.message(&thread_id, "before", "user", "web", OLD, "before the card");
    assert_eq!(ids(&store.candidates(None)), Vec::<&str>::new());

    store.message(&thread_id, "after", "user", "web", NOW, "never mind");
    assert_eq!(ids(&store.candidates(None)), [thread_id.as_str()]);
}

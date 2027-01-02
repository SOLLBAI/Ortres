#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use ortres_store::shell_thread_rows::{ShellLocation, ShellRowOptions};
use serde_json::{Value, json};

use crate::orchestrator::helpers::{list, spread};
use crate::orchestrator::world::{PROJECT, World, create, message, on};

fn command(command_type: &str, id: &str, fields: Value) -> Value {
    spread(&on("a", command_type, fields), json!({"commandId": id}))
}

fn settle(id: &str) -> Value {
    command("thread.settle", id, json!({}))
}

fn unsettle(id: &str, fields: Value) -> Value {
    let user = command("thread.unsettle", id, json!({"reason": "user"}));
    spread(&user, fields)
}

async fn cause(world: &World, refused: &Value) -> String {
    let refused = world.refused(refused).await;
    refused.cause().map(ToString::to_string).unwrap_or_default()
}

fn assert_includes(thread: &Value, expected: &Value) {
    for (key, value) in expected.as_object().unwrap() {
        assert_eq!(&thread[key], value, "{key}");
    }
}

async fn world() -> World {
    let world = World::new().await;
    let worktree = json!({"worktreePath": "/work/tree"});
    world.dispatch(&create("a", worktree)).await.unwrap();
    world
}

async fn run_updated(world: &World, run: &Value, changes: Value) {
    let payload = spread(run, changes);
    let event = json!({
        "type": "run.updated",
        "threadId": "a",
        "runId": run["id"],
        "payload": payload,
    });
    world.write(vec![event]).await;
}

/// "explicit settle clears snooze atomically and stays idempotent after re-snoozing".
#[tokio::test]
async fn clears_the_snooze_and_stays_idempotent() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    let created = world.iso();
    let until = "2099-07-25T09:00:00.000Z";
    let mut settled_at = Value::Null;
    for round in [1, 2] {
        let fields = json!({"snoozedUntil": until});
        let snooze = command("thread.snooze", &format!("snooze-{round}"), fields);
        world.dispatch(&snooze).await.unwrap();
        let snoozed = json!({"snoozedUntil": until, "snoozedAt": world.iso()});
        assert_includes(&world.thread("a").await, &snoozed);

        let result = world
            .dispatch(&settle(&format!("settle-{round}")))
            .await
            .unwrap();
        assert_eq!(World::event_types(&result), ["thread.settled"]);
        if settled_at.is_null() {
            settled_at = json!(world.iso());
        }
        let expected = json!({
            "settledOverride": "settled",
            "settledAt": settled_at,
            "snoozedUntil": null,
            "snoozedAt": null,
            "updatedAt": world.iso(),
        });
        assert_includes(&result.stored_events[0]["event"]["payload"], &expected);
        assert_includes(&world.thread("a").await, &expected);
        let shell = world.shell("a").await.unwrap();

        world
            .dispatch(&settle(&format!("again-{round}")))
            .await
            .unwrap();
        assert_eq!(world.shell("a").await.unwrap(), shell);
    }
    world
        .dispatch(&unsettle("unsettle", json!({})))
        .await
        .unwrap();
    let active = json!({
        "settledOverride": "active",
        "settledAt": null,
        "snoozedUntil": null,
        "snoozedAt": null,
    });
    assert_includes(&world.thread("a").await, &active);

    // Undo of a settle restores the cleared Active anchor instead of stamping a new one.
    for (id, anchor) in [("time", json!(created)), ("none", Value::Null)] {
        world
            .dispatch(&settle(&format!("before-{id}")))
            .await
            .unwrap();
        let fields = json!({"restoreUnsettledAt": anchor});
        let undo = unsettle(&format!("undo-{id}"), fields);
        world.dispatch(&undo).await.unwrap();
        assert_includes(&world.thread("a").await, &active);
        assert_eq!(world.thread("a").await["unsettledAt"], anchor);
    }
}

/// "rejects settling a thread while a run is active".
#[tokio::test]
async fn refuses_while_a_run_is_active() {
    let world = world().await;
    world.dispatch(&settle("initial")).await.unwrap();
    world.dispatch(&message("a", "1", json!({}))).await.unwrap();

    let claim = json!({"worktreePath": "/work/other", "expectedEmpty": true});
    let claim = command("thread.metadata.update", "claim", claim);
    world.refused(&claim).await;

    assert_eq!(
        cause(&world, &settle("settle")).await,
        "This thread is still running. Stop it before settling."
    );
    let thread = world.thread("a").await;
    assert_eq!(world.run("a", 1).await["status"], "starting");
    assert_eq!(thread["settledOverride"], Value::Null);
    assert_eq!(thread["settledAt"], Value::Null);
    assert!(thread["unsettledAt"].is_string());
}

/// "settling a completed turn that left $name running settles: $settles".
async fn settles_past_background_work(work: &str, settles: bool) {
    let world = world().await;
    world.dispatch(&message("a", "1", json!({}))).await.unwrap();
    let run = world.run("a", 1).await;
    let provider = world.projection("a").await["providerThreads"][0].clone();
    let now = world.iso();
    let seeded = if matches!(work, "subagent" | "delegated") {
        let delegated = work == "delegated";
        let item = json!({
            "id": "item:subagent",
            "type": "subagent",
            "threadId": "a",
            "runId": run["id"],
            "nodeId": run["rootNodeId"],
            "providerThreadId": provider["id"],
            "providerTurnId": null,
            "nativeItemRef": null,
            "parentItemId": null,
            "ordinal": 2,
            "status": "running",
            "title": "Review",
            "startedAt": now,
            "completedAt": null,
            "updatedAt": now,
            "subagentId": "node:subagent",
            "origin": if delegated { "app_owned" } else { "provider_native" },
            "driver": provider["driver"],
            "providerInstanceId": provider["providerInstanceId"],
            "childThreadId": delegated.then_some("thread:child"),
            "prompt": "Review the change",
            "result": null,
        });
        json!({"type": "turn-item.updated", "threadId": "a", "runId": run["id"], "payload": item})
    } else {
        let mut task = json!({"taskId": "background-command", "kind": "command"});
        if work == "awaited-command" {
            task["awaited"] = json!(true);
        }
        let changes = json!({"updatedAt": now, "pendingBackgroundTasks": [task]});
        let payload = spread(&provider, changes);
        json!({"type": "provider-thread.updated", "threadId": "a", "payload": payload})
    };
    let completed = json!({"status": "completed", "startedAt": now, "completedAt": now});
    let completed = json!({
        "type": "run.updated",
        "threadId": "a",
        "runId": run["id"],
        "payload": spread(&run, completed),
    });
    world.write(vec![seeded, completed]).await;

    if settles {
        world.dispatch(&settle("settle")).await.unwrap();
        assert_eq!(world.thread("a").await["settledOverride"], "settled");
    } else {
        assert_eq!(
            cause(&world, &settle("settle")).await,
            "This thread is still running background agents or commands, and settling would end them. Wait for them to finish, open the thread to stop them, or snooze it instead."
        );
        assert_eq!(world.thread("a").await["settledOverride"], Value::Null);
    }
}

#[tokio::test]
async fn refuses_past_a_native_subagent() {
    settles_past_background_work("subagent", false).await;
}

#[tokio::test]
async fn refuses_past_an_awaited_background_command() {
    settles_past_background_work("awaited-command", false).await;
}

#[tokio::test]
async fn settles_past_an_unmarked_background_command() {
    settles_past_background_work("command", true).await;
}

#[tokio::test]
async fn settles_past_a_task_delegated_to_another_thread() {
    settles_past_background_work("delegated", true).await;
}

/// The queued runs of "settles past held automatic messages but preserves a held user queue",
/// seeded because queueing a message is not ported yet.
async fn seed_queued(world: &World, ordinal: i64, id: &str, sender: Value) {
    let first = world.run("a", 1).await;
    let now = world.iso();
    let run = spread(
        &first,
        json!({
            "id": format!("run:{id}"),
            "ordinal": ordinal,
            "userMessageId": id,
            "status": "queued",
            "queueHeld": true,
            "startedAt": null,
            "completedAt": null,
        }),
    );
    let message = world.projection("a").await["messages"][0].clone();
    let message = spread(
        &message,
        json!({"id": id, "runId": run["id"], "createdAt": now}),
    );
    let message = spread(&message, sender);
    world
        .write(vec![
            json!({"type": "run.created", "threadId": "a", "runId": run["id"], "payload": run}),
            json!({"type": "message.updated", "threadId": "a", "payload": message}),
        ])
        .await;
}

#[tokio::test]
async fn settles_past_held_automatic_messages_but_keeps_a_held_user_queue() {
    let world = world().await;
    world.dispatch(&message("a", "1", json!({}))).await.unwrap();
    let notification = json!({
        "createdBy": "agent",
        "creationSource": "provider",
        "notification": {
            "source": {"kind": "background_task"},
            "outcome": "updated",
            "summary": "Background activity updated",
        },
    });
    let agent = json!({"createdBy": "agent", "creationSource": "mcp", "senderThreadId": "s"});
    let scheduled = json!({"scheduledTaskId": "schedule"});
    seed_queued(&world, 2, "notification", notification).await;
    seed_queued(&world, 3, "agent", agent.clone()).await;
    seed_queued(&world, 4, "scheduled", scheduled).await;
    let first = world.run("a", 1).await;
    let cancelled = json!({"status": "cancelled", "completedAt": world.iso()});
    run_updated(&world, &first, cancelled).await;

    let fields = json!({"expectedLatestRunId": first["id"]});
    let stale = spread(&settle("stale"), fields);
    world.refused(&stale).await;
    assert_eq!(world.thread("a").await["settledAt"], Value::Null);

    let fields = json!({"expectedLatestRunId": "run:scheduled"});
    world
        .dispatch(&spread(&settle("settle"), fields))
        .await
        .unwrap();
    assert!(world.thread("a").await["settledAt"].is_string());
    let runs = world.projection("a").await;
    assert!(
        list(&runs, "runs")
            .iter()
            .all(|run| run["status"] == "cancelled")
    );

    world
        .dispatch(&unsettle("unsettle", json!({})))
        .await
        .unwrap();
    seed_queued(&world, 5, "user-queued", json!({})).await;
    seed_queued(&world, 6, "agent-queued", agent).await;
    assert_eq!(
        cause(&world, &settle("blocked")).await,
        "This thread has a queued message. Send it or remove it from the queue before settling."
    );
    assert_eq!(world.thread("a").await["settledAt"], Value::Null);
}

/// Whether the thread is among the `(threads, archivedThreads)` of the shell snapshot.
async fn listed(world: &World, location: Option<ShellLocation>) -> (bool, bool) {
    let options = ShellRowOptions {
        location,
        ..ShellRowOptions::default()
    };
    let snapshot = world
        .orchestrator
        .get_shell_snapshot(&options)
        .await
        .unwrap();
    let has = |key: &str| {
        list(&snapshot, key)
            .iter()
            .any(|thread| thread["id"] == "a")
    };
    (has("threads"), has("archivedThreads"))
}

/// "applies lifecycle commands idempotently and emits archive/removal shell deltas", without the
/// `thread.removed` stream items, which `ShellStream.ts` builds and no Rust does yet.
#[tokio::test]
async fn applies_lifecycle_commands_idempotently() {
    let world = World::new().await;
    let creation = create("a", json!({}));
    let first = world.dispatch(&creation).await.unwrap();
    let retried = world.dispatch(&creation).await.unwrap();
    assert_eq!(retried.sequence, first.sequence);
    assert_eq!(retried.stored_events.len(), 1);

    let rename = json!({
        "title": "Renamed",
        "branch": "feature/v2",
        "worktreePath": "/work/tree",
    });
    world
        .dispatch(&command("thread.metadata.update", "rename", rename))
        .await
        .unwrap();
    let stale = json!({
        "branch": "feature/stale",
        "worktreePath": "/work/stale",
        "expectedWorktreePath": null,
    });
    world
        .refused(&command("thread.metadata.update", "stale", stale))
        .await;
    assert_eq!(world.thread("a").await["branch"], "feature/v2");
    assert_eq!(world.thread("a").await["worktreePath"], "/work/tree");

    let pull_request = json!({
        "projectId": PROJECT,
        "repository": "owner/repository",
        "number": 24,
        "url": "https://github.com/owner/repository/pull/24",
    });
    let snapshot = world.sequence("a").await;
    let sync = |id: &str, branch_link: Value, next: Value| {
        let fields = json!({
            "projectId": PROJECT,
            "snapshotSequence": snapshot,
            "expected": {
                "workspaceRoot": "/work/p",
                "branch": "feature/v2",
                "worktreePath": "/work/tree",
                "linkedPullRequest": null,
                "branchPullRequest": branch_link,
            },
            "branchPullRequest": next,
        });
        command("thread.pull-request.sync", id, fields)
    };
    let move_project =
        |root: &str| format!("UPDATE projection_projects SET workspace_root = '{root}'");
    world.sql(&move_project("/work/moved")).await;
    world
        .refused(&sync("moved", Value::Null, pull_request.clone()))
        .await;
    world.sql(&move_project("/work/p")).await;
    // An unrelated thread event during discovery must not drop the branch pull request.
    let visit = json!({"visitedAt": "2026-09-07T00:02:30.000Z"});
    world
        .dispatch(&command("thread.visit", "visit", visit))
        .await
        .unwrap();
    world
        .dispatch(&sync("sync", Value::Null, pull_request.clone()))
        .await
        .unwrap();
    assert_eq!(world.thread("a").await["branchPullRequest"], pull_request);
    world
        .refused(&sync("sync-stale", Value::Null, Value::Null))
        .await;
    let replace = sync("replacement", pull_request.clone(), pull_request.clone());
    let replace = spread(&replace, json!({"linkedPullRequest": pull_request}));
    world.refused(&replace).await;

    for (command_type, fields) in [
        (
            "thread.runtime-mode.set",
            json!({"runtimeMode": "approval-required"}),
        ),
        (
            "thread.interaction-mode.set",
            json!({"interactionMode": "plan"}),
        ),
        (
            "thread.model-selection.set",
            json!({"modelSelection": {"instanceId": "codex", "model": "gpt-5.5"}}),
        ),
        ("thread.active.reorder", json!({"orderKey": "a0"})),
    ] {
        world
            .dispatch(&on("a", command_type, fields))
            .await
            .unwrap();
    }
    assert_eq!(world.thread("a").await["activeOrderKey"], "a0");

    let untagged = world.shell("a").await.unwrap();
    world.advance(60_000);
    for (step, tag, tagged, expected) in [
        ("add", "demo", true, json!(["demo"])),
        ("retry", "demo", true, json!(["demo"])),
        ("add-other", "private", true, json!(["demo", "private"])),
        ("remove", "demo", false, json!(["private"])),
        ("remove-last", "private", false, json!([])),
    ] {
        let fields = json!({"tag": tag, "tagged": tagged});
        world
            .dispatch(&command("thread.tag.set", step, fields))
            .await
            .unwrap();
        let tags = world.shell("a").await.unwrap()["tags"].clone();
        let tags = if tags.is_null() { json!([]) } else { tags };
        assert_eq!(tags, expected, "{step}");
    }
    // Tags are not activity, so the thread keeps its place in thread lists.
    assert_eq!(
        world.shell("a").await.unwrap()["updatedAt"],
        untagged["updatedAt"]
    );

    let before = world.thread("a").await["updatedAt"].clone();
    let auto = |id: &str, snapshot_at: &Value| {
        command("thread.auto-settle", id, json!({"snapshotAt": snapshot_at}))
    };
    world
        .refused(&auto("auto-stale", &json!("2000-01-01T00:00:00.000Z")))
        .await;
    world.dispatch(&auto("auto", &before)).await.unwrap();
    assert_eq!(world.thread("a").await["settledOverride"], "settled");
    assert_eq!(world.thread("a").await["activeOrderKey"], Value::Null);
    world
        .dispatch(&unsettle("auto-unsettle", json!({})))
        .await
        .unwrap();
    let after = world.thread("a").await["updatedAt"].clone();
    world.refused(&auto("auto-overridden", &after)).await;

    world.dispatch(&settle("settle")).await.unwrap();
    assert!(world.thread("a").await["settledAt"].is_string());
    world
        .dispatch(&unsettle("unsettle", json!({})))
        .await
        .unwrap();
    let thread = world.thread("a").await;
    assert_eq!(thread["settledOverride"], "active");
    assert_eq!(thread["settledAt"], Value::Null);
    assert_eq!(
        world.shell("a").await.unwrap()["unsettledAt"],
        thread["unsettledAt"]
    );
    world.dispatch(&settle("resettle")).await.unwrap();
    world
        .dispatch(&on("a", "thread.pin", json!({})))
        .await
        .unwrap();
    let thread = world.thread("a").await;
    assert_eq!(thread["settledOverride"], "active");
    assert!(thread["unsettledAt"].is_string());

    world
        .dispatch(&on("a", "thread.archive", json!({})))
        .await
        .unwrap();
    assert_eq!(listed(&world, None).await, (false, true));
    let active = listed(&world, Some(ShellLocation::Active)).await;
    assert_eq!(active, (false, false));
    let archive = listed(&world, Some(ShellLocation::Archive)).await;
    assert_eq!(archive, (false, true));
    world
        .dispatch(&on("a", "thread.delete", json!({})))
        .await
        .unwrap();
    assert_eq!(listed(&world, None).await, (false, false));

    let thread = world.thread("a").await;
    assert_eq!(thread["title"], "Renamed");
    assert_eq!(thread["branch"], "feature/v2");
    assert_eq!(thread["worktreePath"], "/work/tree");
    assert_eq!(thread["runtimeMode"], "approval-required");
    assert_eq!(thread["interactionMode"], "plan");
    assert_eq!(thread["modelSelection"]["model"], "gpt-5.5");
    assert!(thread["archivedAt"].is_string());
    assert!(thread["deletedAt"].is_string());
}

#[tokio::test]
async fn refuses_to_settle_over_a_pending_approval() {
    let world = world().await;
    let now = world.iso();
    let request = json!({
        "id": "request:one",
        "nodeId": "node:one",
        "providerTurnId": null,
        "nativeRequestRef": null,
        "kind": "command",
        "status": "pending",
        "responseCapability": {"type": "message"},
        "createdAt": now,
        "resolvedAt": null,
    });
    let event = json!({"type": "runtime-request.updated", "threadId": "a", "payload": request});
    world.write(vec![event]).await;

    let refused = cause(&world, &settle("blocked")).await;

    assert_eq!(
        refused,
        "This thread is waiting on an approval or question. Answer it before settling."
    );
}

#[tokio::test]
async fn refusal_carries_a_reason_code_and_no_thread_id() {
    let world = world().await;
    world.dispatch(&settle("initial")).await.unwrap();
    world.dispatch(&message("a", "1", json!({}))).await.unwrap();

    let refused = world.refused(&settle("blocked")).await;
    let value = refused.to_value();

    assert_eq!(value["_tag"], "OrchestratorDispatchError");
    assert_eq!(value["cause"]["name"], "OrchestratorSettleRefusedError");
    assert_eq!(value["cause"]["reason"], "running");
    assert_eq!(
        value["cause"]["message"],
        "This thread is still running. Stop it before settling."
    );
    assert!(value.get("threadId").is_none());
    assert!(!value.to_string().contains("Thread a"));
    assert_eq!(
        crate::orchestrator::user_facing_orchestrator_error_message(&refused),
        Some("This thread is still running. Stop it before settling.".to_owned())
    );
}

#[tokio::test]
async fn refuses_to_restore_an_anchor_that_is_no_time() {
    let world = world().await;
    world.dispatch(&settle("settle")).await.unwrap();
    let restore = unsettle("restore", json!({"restoreUnsettledAt": "soon"}));

    assert_eq!(
        cause(&world, &restore).await,
        "Thread a unsettle anchor soon is not a valid time."
    );
}

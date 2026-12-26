#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use crate::orchestrator::prelude::*;
use crate::orchestrator::world::{World, create, message, on, queue};

/// `fork:<target>`: `target` continues `source` after its last stable run.
pub(crate) fn fork(source: &str, target: &str, fields: Value) -> Value {
    let command = json!({
        "type": "thread.fork",
        "createdBy": "user",
        "creationSource": "web",
        "commandId": format!("fork:{target}"),
        "sourceThreadId": source,
        "targetThreadId": target,
        "sourcePoint": {"type": "latest_stable"},
    });
    spread(&command, fields)
}

/// `fork:<target>`: `target` is a side chat beside `source`.
pub(crate) fn side_chat(source: &str, target: &str) -> Value {
    fork(source, target, json!({"sideChat": true}))
}

/// Sends `prompt` in `thread` as run `ordinal`, which ends with `status`.
pub(crate) async fn ran(world: &World, thread: &str, ordinal: i64, prompt: &str, status: &str) {
    let id = format!("{thread}-{ordinal}");
    let sent = message(thread, &id, json!({"text": prompt}));
    world.dispatch(&sent).await.unwrap();
    world.attached(thread, ordinal, json!({})).await;
    world.running(thread, ordinal).await;
    let ends_as = if status == "rolled_back" {
        "completed"
    } else {
        status
    };
    let run = world.ended(thread, ordinal, ends_as).await;
    if status == "rolled_back" {
        let event = json!({
            "type": "run.updated",
            "threadId": thread,
            "runId": run["id"],
            "payload": spread(&run, json!({"status": status})),
        });
        world.write(vec![event]).await;
    }
}

/// Thread `a` with one run that ended well.
pub(crate) async fn world_with_a_finished_run() -> World {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    ran(&world, "a", 1, "Work", "completed").await;
    world
}

/// The cause of a refused command, which gets an id of its own.
pub(crate) async fn refusal(world: &World, command: &Value) -> String {
    let id = json!({"commandId": format!("refused:{}", world.clock_millis())});
    let refused = world.refused(&spread(command, id)).await;
    assert!(
        matches!(refused, OrchestratorError::Dispatch { .. }),
        "{refused:?}"
    );
    refused.cause().unwrap().to_string()
}

/// Stores run 1 of `thread`, which asked for a worktree at `now` and has not started.
async fn setting_up(world: &World, thread: &str, now: &str, status: &str) {
    let run = json!({
        "id": format!("setup:{thread}"),
        "threadId": thread,
        "ordinal": 1,
        "providerInstanceId": "codex",
        "modelSelection": {"instanceId": "codex", "model": "gpt-5.4"},
        "providerThreadId": null,
        "userMessageId": format!("setup:{thread}"),
        "rootNodeId": null,
        "activeAttemptId": null,
        "status": status,
        "queuePosition": null,
        "requestedAt": now,
        "startedAt": null,
        "completedAt": if status == "preparing" { Value::Null } else { json!(now) },
        "checkpointId": null,
        "contextHandoffId": null,
        "workspacePreparation": {"type": "worktree", "baseRef": "main"},
    });
    let created =
        json!({"type": "run.created", "threadId": thread, "runId": run["id"], "payload": run});
    world.write(vec![created]).await;
}

/// `thread` works in the project's folder as its second run.
async fn worked_second(world: &World, thread: &str) {
    world.dispatch(&create(thread, json!({}))).await.unwrap();
    ran(world, thread, 1, "Work", "completed").await;
    let run = world.run(thread, 1).await;
    world.set_run(&run, json!({"ordinal": 2})).await;
}

#[tokio::test]
async fn a_fork_takes_the_settings_of_its_source_and_none_of_its_records() {
    let world = World::new().await;
    let settings = json!({
        "branch": "topic",
        "worktreePath": "/work/tree",
        "interactionMode": "plan",
        "runtimeMode": "auto-accept-edits",
    });
    world
        .dispatch(&create("a", settings.clone()))
        .await
        .unwrap();
    ran(&world, "a", 1, "Work", "completed").await;
    ran(&world, "a", 2, "More work", "completed").await;
    let source = world.projection("a").await;
    let result = world.dispatch(&fork("a", "b", json!({}))).await.unwrap();
    assert_eq!(
        World::event_types(&result),
        ["thread.created", "context-transfer.created"]
    );

    let forked = world.projection("b").await;
    let thread = &forked["thread"];
    for (field, value) in settings.as_object().unwrap() {
        assert_eq!(&thread[field], value, "{field}");
    }
    assert_eq!(thread["modelSelection"], source["thread"]["modelSelection"]);
    assert_eq!(thread["projectId"], source["thread"]["projectId"]);
    let latest = &source["runs"][1];
    assert_eq!(
        thread["forkedFrom"],
        json!({"type": "run", "threadId": "a", "runId": latest["id"]})
    );
    assert!(thread["activeProviderThreadId"].is_null());
    for records in ["runs", "messages", "providerThreads", "providerSessions"] {
        assert_eq!(forked[records], json!([]), "{records}");
    }
    let [transfer] = list(&forked, "contextTransfers") else {
        panic!("one transfer");
    };
    assert_eq!(transfer["status"], "pending");
    let point = &transfer["sourcePoint"];
    assert_eq!(point["runId"], latest["id"]);
    assert_eq!(point["checkpointId"], latest["checkpointId"]);
    assert!(world.effects("fork:b").await.is_empty());
    // Its source shows the transfer, and is otherwise as it was.
    let transfers = json!({"contextTransfers": [transfer]});
    assert_eq!(world.projection("a").await, spread(&source, transfers));
}

#[tokio::test]
async fn a_fork_happens_at_the_time_its_command_names() {
    let world = world_with_a_finished_run().await;
    let named = json!({"title": "Try again", "createdAt": "2026-04-30T10:00:00.000Z"});
    world.dispatch(&fork("a", "b", named)).await.unwrap();
    let forked = world.projection("b").await;
    assert_eq!(forked["thread"]["title"], "Try again");
    assert_eq!(forked["thread"]["createdAt"], "2026-04-30T10:00:00.000Z");
    assert_eq!(
        forked["contextTransfers"][0]["createdAt"],
        "2026-04-30T10:00:00.000Z"
    );
    world.dispatch(&fork("a", "c", json!({}))).await.unwrap();
    assert_eq!(world.thread("c").await["createdAt"], world.iso());
}

#[tokio::test]
async fn resolves_an_explicit_checkpoint_fork_to_its_source_run() {
    let world = world_with_a_finished_run().await;
    ran(&world, "a", 2, "Later work", "completed").await;
    let run = world.run("a", 1).await;
    let point = json!({
        "sourcePoint": {"type": "checkpoint", "checkpointId": run["checkpointId"]},
    });
    world.dispatch(&fork("a", "b", point)).await.unwrap();
    assert_eq!(
        world.shell("b").await.unwrap()["forkedFrom"],
        json!({"type": "run", "threadId": "a", "runId": run["id"]})
    );
    let missing = json!({"sourcePoint": {"type": "checkpoint", "checkpointId": "missing"}});
    assert_eq!(
        refusal(&world, &fork("a", "c", missing)).await,
        "No stable source run was found for fork source checkpoint."
    );
}

#[tokio::test]
async fn refuses_a_fork_without_a_run_to_continue() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    assert_eq!(
        refusal(&world, &fork("a", "b", json!({}))).await,
        "No stable source run was found for fork source latest_stable."
    );
    let missing = json!({"sideChat": true, "sourcePoint": {"type": "run", "runId": "missing"}});
    assert_eq!(
        refusal(&world, &fork("a", "b", missing)).await,
        "No stable source run was found for fork source run."
    );
    world.dispatch(&message("a", "1", json!({}))).await.unwrap();
    world.running("a", 1).await;
    let run_id = world.run("a", 1).await["id"].take();
    for side_chat in [false, true] {
        let point = json!({"type": "run", "runId": run_id});
        let running = json!({"sourcePoint": point, "sideChat": side_chat});
        let cause = refusal(&world, &fork("a", "b", running)).await;
        assert!(cause.contains("running"), "{cause}");
    }
    assert_eq!(world.shell("b").await, None);
    // A side chat that names no run needs none.
    world.dispatch(&side_chat("a", "b")).await.unwrap();
    assert!(world.thread("b").await["forkedFrom"].is_null());
}

/// The start of the TypeScript case "a side chat of an idle parent still starts with the framing
/// note": records that a fork cannot decode show that it does not read them.
#[tokio::test]
async fn a_fork_reads_no_checkpoints_and_no_transfers_of_its_source() {
    let world = world_with_a_finished_run().await;
    world.dispatch(&fork("a", "b", json!({}))).await.unwrap();
    ran(&world, "b", 1, "Work", "completed").await;
    for (table, column) in [
        ("checkpoints", "thread_id"),
        ("context_transfers", "target_thread_id"),
    ] {
        let table = format!("orchestration_v2_projection_{table}");
        let count = format!("SELECT CAST(count(*) AS TEXT) FROM {table} WHERE {column} = 'b'");
        assert_eq!(world.rows(&count).await, ["1"], "{table}");
        let broken = format!("UPDATE {table} SET payload_json = '{{' WHERE {column} = 'b'");
        world.sql(&broken).await;
    }
    world.dispatch(&side_chat("b", "c")).await.unwrap();
    assert_eq!(world.thread("c").await["runtimeMode"], "full-access");
}

#[tokio::test]
async fn a_side_chat_keeps_its_own_permissions_and_starts_with_the_framing_note() {
    let world = world_with_a_finished_run().await;
    world.dispatch(&side_chat("a", "side")).await.unwrap();
    let set_mode = |thread: &str, mode: &str| {
        on(
            thread,
            "thread.runtime-mode.set",
            json!({"runtimeMode": mode}),
        )
    };
    let lowered = set_mode("a", "approval-required");
    world.dispatch(&lowered).await.unwrap();
    assert_eq!(world.thread("side").await["runtimeMode"], "full-access");
    world.dispatch(&set_mode("side", "auto")).await.unwrap();
    let question = json!({
        "text": "What is the main thread doing?",
        "modelSelection": {"instanceId": "codex", "model": "side-chat-model"},
    });
    world
        .dispatch(&message("side", "ask", question))
        .await
        .unwrap();

    let started = world.projection("side").await;
    assert_eq!(started["thread"]["runtimeMode"], "auto");
    assert_eq!(world.thread("a").await["runtimeMode"], "approval-required");
    assert!(started["providerThreads"][0]["forkedFrom"].is_object());
    // The side chat does not show the parent's run, so it is no baseline.
    let mut items = list(&started, "turnItems").iter();
    assert!(!items.any(|item| item.get("modelSwitch").is_some()));
    let [handoff] = list(&started, "contextHandoffs") else {
        panic!("one handoff");
    };
    let summary = required(handoff, "summaryText");
    assert!(
        summary.starts_with("You are in a side chat beside the main thread."),
        "{summary}"
    );
    assert!(!summary.contains("Main thread activity"), "{summary}");
}

#[tokio::test]
async fn a_side_chat_of_a_busy_parent_points_history_recovery_at_the_parent() {
    let world = world_with_a_finished_run().await;
    // Its turn is not known, so the provider cannot fork its thread there.
    let stable = world.run("a", 1).await;
    world
        .set_run(&stable, json!({"activeAttemptId": null}))
        .await;
    world.dispatch(&message("a", "2", json!({}))).await.unwrap();
    world.running("a", 2).await;
    world.dispatch(&side_chat("a", "side")).await.unwrap();
    let ask = message("side", "ask", json!({}));
    world.dispatch(&ask).await.unwrap();

    let started = world.projection("side").await;
    assert_eq!(
        started["contextTransfers"][0]["resolution"]["strategy"],
        "portable_context"
    );
    let mut handoffs = list(&started, "contextHandoffs").iter();
    let handoff = handoffs
        .find(|handoff| handoff["strategy"] == "full_thread_summary")
        .unwrap();
    let coverage = required(&handoff["history"], "coverage");
    assert!(
        coverage.contains(r#"t3_thread_read({threadId:"a""#),
        "{coverage}"
    );
    assert!(!coverage.contains(r#"threadId:"side""#), "{coverage}");
    let mut items = list(&started, "turnItems").iter();
    assert!(!items.any(|item| item["type"] == "handoff"));
}

#[tokio::test]
async fn a_side_chat_waits_for_the_parents_new_worktree_also_after_its_setup_ended() {
    let world = World::new().await;
    for status in ["preparing", "failed", "interrupted"] {
        let parent = format!("a-{status}");
        world.dispatch(&create(&parent, json!({}))).await.unwrap();
        setting_up(&world, &parent, &world.iso(), status).await;
        assert_eq!(
            refusal(&world, &side_chat(&parent, "side")).await,
            format!(
                "Thread {parent} has no worktree yet. Start the side chat once its worktree is set up."
            )
        );
    }
    assert_eq!(world.shell("side").await, None);
}

#[tokio::test]
async fn a_side_chat_opens_once_a_later_run_has_worked_in_the_project_checkout() {
    let world = World::new().await;
    let earlier = world.iso();
    worked_second(&world, "a").await;
    setting_up(&world, "a", &earlier, "interrupted").await;
    world.dispatch(&side_chat("a", "side")).await.unwrap();
    assert!(world.thread("side").await["deletedAt"].is_null());

    // A retried setup that is running again, or failed again, comes after the later run.
    for status in ["preparing", "failed"] {
        let parent = format!("retried-{status}");
        worked_second(&world, &parent).await;
        setting_up(&world, &parent, &world.iso(), status).await;
        let cause = refusal(&world, &side_chat(&parent, "retried")).await;
        assert!(cause.contains("has no worktree yet"), "{status}: {cause}");
    }
}

#[tokio::test]
async fn a_side_chat_takes_no_side_chat_and_no_existing_thread() {
    let world = world_with_a_finished_run().await;
    world.dispatch(&message("a", "2", json!({}))).await.unwrap();
    world.dispatch(&side_chat("a", "side")).await.unwrap();
    let nested = world.refused(&side_chat("side", "nested")).await;
    let nested = format!("{:?}", nested.cause());
    assert!(nested.contains("side chat"), "{nested}");
    let onto = |command: Value, id: &str| spread(&command, json!({"commandId": id}));
    let existing = [
        onto(side_chat("side", "a"), "onto-parent"),
        onto(side_chat("a", "side"), "onto-existing"),
        onto(fork("a", "side", json!({})), "plain-onto-existing"),
    ];
    for command in existing {
        let refused = world.refused(&command).await;
        assert!(
            matches!(refused, OrchestratorError::ThreadAlreadyExists { .. }),
            "{refused:?}"
        );
    }
}

#[tokio::test]
async fn closing_a_side_chat_deletes_it_only_while_unused_and_a_deleted_parent_takes_no_more() {
    let world = world_with_a_finished_run().await;
    for id in ["unused", "used"] {
        world.dispatch(&side_chat("a", id)).await.unwrap();
    }
    let ask = message("used", "ask", json!({}));
    world.dispatch(&ask).await.unwrap();
    for id in ["unused", "used"] {
        let close = on(id, "thread.delete", json!({"onlyIfUnused": true}));
        world.dispatch(&close).await.unwrap();
    }
    assert!(world.thread("unused").await["deletedAt"].is_string());
    assert!(world.thread("used").await["deletedAt"].is_null());

    let delete = on("a", "thread.delete", json!({}));
    world.dispatch(&delete).await.unwrap();
    assert!(world.thread("used").await["deletedAt"].is_string());
    for command in [side_chat("a", "orphan"), fork("a", "orphan", json!({}))] {
        assert_eq!(refusal(&world, &command).await, "Thread a was deleted.");
    }
}

#[tokio::test]
async fn archiving_a_parent_stops_and_archives_its_side_chats_and_unarchiving_brings_them_back() {
    let world = world_with_a_finished_run().await;
    for id in ["busy", "first", "delegating"] {
        world.dispatch(&side_chat("a", id)).await.unwrap();
    }
    let long = message("busy", "long", json!({}));
    world.dispatch(&long).await.unwrap();
    world.attached("busy", 1, json!({})).await;
    world.running("busy", 1).await;
    let then = queue("busy", "then", json!({}));
    world.dispatch(&then).await.unwrap();
    ran(&world, "delegating", 1, "Delegate a review", "completed").await;
    let run = world.run("delegating", 1).await;
    let now = world.iso();
    let task = json!({
        "id": "task",
        "threadId": "delegating",
        "runId": run["id"],
        "parentNodeId": run["rootNodeId"],
        "origin": "app_owned",
        "createdBy": "agent",
        "driver": "codex",
        "providerInstanceId": "codex",
        "providerThreadId": null,
        "childThreadId": "delegated",
        "nativeTaskRef": null,
        "prompt": "Review the changes",
        "title": null,
        "model": null,
        "status": "running",
        "result": null,
        "startedAt": now,
        "completedAt": null,
        "updatedAt": now,
    });
    let updated = json!({"type": "subagent.updated", "threadId": "delegating", "payload": task});
    world.write(vec![updated]).await;
    let archive = |thread: &str| on(thread, "thread.archive", json!({}));
    let archived_at = async |thread: &str| world.thread(thread).await["archivedAt"].take();

    // Archiving a side chat on its own leaves its parent alone.
    world.dispatch(&archive("first")).await.unwrap();
    let first = archived_at("first").await;
    assert!(first.is_string());
    assert!(archived_at("a").await.is_null());

    world.dispatch(&archive("a")).await.unwrap();
    assert!(archived_at("a").await.is_string());
    let busy = world.projection("busy").await;
    assert!(busy["thread"]["archivedAt"].is_string());
    assert_eq!(world.run("busy", 2).await["status"], "cancelled");
    assert_eq!(busy["providerSessions"], json!([]));
    assert_eq!(archived_at("first").await, first);
    // Archive refuses a thread still waiting on delegated tasks, so the cascade leaves it active.
    assert!(archived_at("delegating").await.is_null());

    let unarchive = on("a", "thread.unarchive", json!({}));
    world.dispatch(&unarchive).await.unwrap();
    assert!(archived_at("a").await.is_null());
    assert!(archived_at("busy").await.is_null());
    assert_eq!(archived_at("first").await, first);
}

/// Both rows of the TypeScript case.
#[tokio::test]
async fn a_fresh_send_queued_behind_a_side_chats_failed_first_run() {
    for scheduled in [false, true] {
        let world = world_with_a_finished_run().await;
        world.dispatch(&side_chat("a", "side")).await.unwrap();
        let first = queue("side", "first", json!({}));
        world.dispatch(&first).await.unwrap();
        let mut fresh = queue("side", "fresh", json!({"freshContext": true}));
        if scheduled {
            fresh["scheduledTaskId"] = json!("task");
        }
        world.dispatch(&fresh).await.unwrap();
        // The first run fails before its provider forks the parent's session.
        world.ended("side", 1, "failed").await;
        let resume = on("side", "queue.resume", json!({}));
        world.dispatch(&resume).await.unwrap();
        assert_eq!(world.run("side", 2).await["status"], "starting");
        world.ended("side", 2, "completed").await;
        let next = queue("side", "next", json!({}));
        world.dispatch(&next).await.unwrap();

        let side = world.projection("side").await;
        let expected = if scheduled { "pending" } else { "superseded" };
        let transfers = list(&side, "contextTransfers").iter();
        let statuses: Vec<&Value> = transfers.map(|transfer| &transfer["status"]).collect();
        assert_eq!(statuses, [expected]);
        if !scheduled {
            // A fork still pending would give the next send a new note, with a digest of the main
            // thread.
            let next = world.run("side", 3).await;
            let mut handoffs = list(&side, "contextHandoffs").iter();
            assert!(!handoffs.any(|handoff| handoff["targetRunId"] == next["id"]));
        }
    }
}

#[tokio::test]
async fn refuses_to_fork_a_source_thread_its_user_raised() {
    let world = World::new().await;
    let supervised = json!({"runtimeMode": "approval-required", "interactionMode": "default"});
    world
        .dispatch(&create("a", supervised.clone()))
        .await
        .unwrap();
    let set_mode = |id: &str, mode: &str| {
        let fields = json!({"commandId": id, "runtimeMode": mode});
        on("a", "thread.runtime-mode.set", fields)
    };
    let raised = set_mode("raise", "full-access");
    world.dispatch(&raised).await.unwrap();
    let forked = fork(
        "a",
        "b",
        json!({"createdBy": "agent", "creationSource": "mcp"}),
    );
    let refused = world.dispatch_limited(&supervised, &forked).await;
    let Err(OrchestratorError::ThreadAboveModeLimit { thread_id, .. }) = &refused else {
        panic!("{refused:?}");
    };
    assert_eq!(thread_id, "a");
    assert_eq!(world.shell("b").await, None);

    let lowered = set_mode("lower", "approval-required");
    world.dispatch(&lowered).await.unwrap();
    let retried = world.dispatch_limited(&supervised, &forked).await;
    assert!(
        matches!(retried, Err(OrchestratorError::Dispatch { .. })),
        "{retried:?}"
    );
}

#[tokio::test]
async fn a_persisted_fork_leaves_pr_watching_with_its_parent_until_explicitly_opted_in() {
    let world = world_with_a_finished_run().await;
    let key = json!({"host": "github.com", "repository": "example/repo", "number": 1});
    let link = json!({"url": "https://github.com/example/repo/pull/1", "source": "agent"});
    let watch = |thread: &str, id: &str, fields: Value| {
        let command = on(thread, "thread.pull-request.watch", key.clone());
        spread(&spread(&command, json!({"commandId": id})), fields)
    };
    let starts = json!({"watching": true, "link": link});
    let start = watch("a", "parent-start", starts.clone());
    world.dispatch(&start).await.unwrap();
    let parent = world.shell("a").await.unwrap();
    let parent_watch = &parent["pullRequests"][0]["watch"];
    assert!(parent_watch.is_object());
    assert_eq!(list(&parent, "pendingBackgroundTasks").len(), 1);

    world
        .dispatch(&fork("a", "b", json!({"creationSource": "mcp"})))
        .await
        .unwrap();
    let forked = world.shell("b").await.unwrap();
    let mut fork_link = spread(&key, link);
    let rest = json!({"linkedAt": parent_watch["startedAt"], "snapshot": null, "stack": null});
    fork_link = spread(&fork_link, rest);
    assert_eq!(forked["pullRequests"], json!([fork_link]));
    assert_eq!(forked["pendingBackgroundTasks"], json!([]));
    assert_eq!(world.shell("a").await.unwrap(), parent);

    let wake = json!({
        "messageId": "unwanted-wake",
        "text": "A check failed",
        "notification": {
            "source": {"kind": "monitor"},
            "outcome": "updated",
            "summary": "A check failed",
        },
    });
    let stale = json!({
        "startedAt": parent_watch["startedAt"],
        "watch": parent_watch,
        "wake": wake,
    });
    let sync = on("b", "thread.pull-request-watch.sync", spread(&key, stale));
    refusal(&world, &sync).await;
    assert_eq!(world.projection("b").await["runs"], json!([]));

    world.advance(1_000);
    let opt_in = watch("b", "opt-in", starts);
    world.dispatch(&opt_in).await.unwrap();
    let watching = world.shell("b").await.unwrap();
    let own_watch = &watching["pullRequests"][0]["watch"];
    assert!(own_watch.is_object());
    assert_ne!(own_watch["startedAt"], parent_watch["startedAt"]);
    assert_eq!(list(&watching, "pendingBackgroundTasks").len(), 1);
    assert_eq!(world.shell("a").await.unwrap(), parent);

    let opt_out = watch("b", "opt-out", json!({"watching": false}));
    world.dispatch(&opt_out).await.unwrap();
    let stopped = world.shell("b").await.unwrap();
    let ended = spread(&fork_link, json!({"endedWatch": own_watch}));
    assert_eq!(stopped["pullRequests"], json!([ended]));
    assert_eq!(stopped["pendingBackgroundTasks"], json!([]));
    assert_eq!(world.shell("a").await.unwrap(), parent);
}

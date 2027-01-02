#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::{Value, json};

use crate::orchestrator::helpers::{list, spread, text};
use crate::orchestrator::stop::test_fixture::{
    asked, command_item, delegated, finished, interrupt, items, owes_continuation, provider_thread,
    queued, record, requests, run, runs, started, status, stored, task, watch, watched, working,
};
use crate::orchestrator::world::{World, create, message, on};

/// The tasks that the strip of a thread shows.
async fn waiting_tasks(world: &World, thread_id: &str) -> usize {
    let shell = world.shell(thread_id).await.unwrap();
    let tasks = list(&shell, "pendingBackgroundTasks").iter();
    tasks.filter(|task| task["kind"] == "subagent").count()
}

/// `ThreadStop`: "Stop clears an orphaned follow-up when its child is finished; its own Stop does
/// unless a run is bound (%s via %s)". The records of the parent are written after the child ended,
/// so that nothing answers the task before the stop.
async fn stops_an_orphaned_follow_up(child_state: &str, command_type: &str) {
    let world = World::new().await;
    let parent_run = finished(&world, "a").await;
    watch(&world, "a", 1).await;
    let run = started(&world, "child").await;
    let run_status = match child_state {
        "running" | "queued" | "waiting" => child_state,
        "bound" => "running",
        _ => "completed",
    };
    let now = world.iso();
    let mut ended = json!({
        "status": run_status,
        "completedAt": (run_status == "completed").then_some(&now),
    });
    if matches!(child_state, "bound" | "correlated") {
        ended["delegatedTaskId"] = json!("followup");
    }
    let child = spread(
        &world.thread("child").await,
        json!({
            "lineage": {
                "parentThreadId": "a",
                "relationshipToParent": "subagent",
                "rootThreadId": "a",
            },
            "forkedFrom": {"type": "node", "nodeId": "original"},
            "archivedAt": (child_state == "archived").then_some(&now),
        }),
    );
    world
        .write(vec![
            stored("run.updated", &spread(&run, ended)),
            stored("thread.metadata-updated", &child),
        ])
        .await;
    match child_state {
        "provider-active" => provider_thread(&world, &run, json!({"status": "active"})).await,
        "roster" => {
            let roster = json!([{"taskId": "background-task", "kind": "command"}]);
            let idle = json!({"status": "idle", "pendingBackgroundTasks": roster});
            provider_thread(&world, &run, idle).await;
        }
        "background" => {
            command_item(&world, &run, "turn:child:1").await;
        }
        "question" => {
            asked(&world, &run).await;
        }
        "restart" => owes_continuation(&world, &run).await,
        _ => {}
    }
    task(&world, &parent_run, "original", "child").await;
    let parent = world.projection("a").await;
    let answered = json!({
        "status": "completed",
        "result": "Original result",
        "completedAt": now,
        "completionDelivery": {"state": "acknowledged", "observedByRunId": null},
    });
    let done = json!({"status": "completed", "completedAt": now});
    let original = record(&parent, "subagents", "original");
    let node = record(&parent, "nodes", "original");
    let item = record(&parent, "turnItems", "item:original");
    let answered = vec![
        stored("subagent.updated", &spread(original, answered)),
        stored("node.updated", &spread(node, done.clone())),
        stored("turn-item.updated", &spread(item, done)),
    ];
    world.write(answered).await;
    let child_id = if child_state == "missing" {
        "missing"
    } else {
        "child"
    };
    task(&world, &parent_run, "followup", child_id).await;
    let child_before = world.projection("child").await;
    assert_eq!(waiting_tasks(&world, "a").await, 1);

    let fields = match command_type {
        "run.interrupt" => json!({"runId": parent_run["id"], "holdQueue": true}),
        "subagent.stop" => json!({"runId": parent_run["id"], "subagentId": "followup"}),
        _ => json!({}),
    };
    let command = on("a", command_type, fields);
    world.dispatch(&command).await.unwrap();
    let after = world.projection("a").await;
    // The Lineage stop of one subagent leaves the parent's watches alone.
    let watches = usize::from(command_type == "subagent.stop");
    assert_eq!(watched(&world, "a").await.len(), watches);
    // A task with a bound run, live or ended, keeps its settlement path.
    let bound = matches!(child_state, "bound" | "correlated");
    let ends =
        !bound && (command_type == "subagent.stop" || matches!(child_state, "idle" | "archived"));
    let expected = if ends { "cancelled" } else { "running" };
    for (records, id) in [
        ("subagents", "followup"),
        ("nodes", "followup"),
        ("turnItems", "item:followup"),
    ] {
        assert_eq!(status(&after, records, id), expected, "{records}");
    }
    let delivery = &record(&after, "subagents", "followup")["completionDelivery"]["state"];
    if command_type == "subagent.stop" && !ends {
        assert!(delivery.is_null());
    } else {
        assert_eq!(delivery, "disposed");
    }
    let original = record(&after, "subagents", "original");
    assert_eq!(original["result"], "Original result");
    assert_eq!(world.projection("child").await, child_before);
    if !ends {
        return;
    }
    assert_eq!(waiting_tasks(&world, "a").await, 0);
    let again = on("a", "thread.stop", json!({"commandId": "again"}));
    world.dispatch(&again).await.unwrap();
    let repeated = world.projection("a").await;
    assert_eq!(status(&repeated, "subagents", "followup"), "cancelled");
    for records in ["messages", "contextTransfers"] {
        assert_eq!(repeated[records], after[records]);
    }
    if command_type == "subagent.stop" {
        // A client that missed the cancel, such as one resumed from an older cache, still shows the
        // task as running. Its Stop gets the ended task back.
        let stale = spread(&command, json!({"commandId": "stale-client"}));
        let resent = world.dispatch(&stale).await.unwrap();
        let events = resent.stored_events.iter().map(|stored| &stored["event"]);
        let tasks = events.filter(|event| event["type"] == "subagent.updated");
        let statuses: Vec<&Value> = tasks.map(|event| &event["payload"]["status"]).collect();
        assert_eq!(statuses, ["cancelled"]);
    }
}

#[tokio::test]
async fn thread_stop_clears_an_orphaned_follow_up_of_an_idle_child() {
    for child_state in ["idle", "archived"] {
        stops_an_orphaned_follow_up(child_state, "thread.stop").await;
    }
}

#[tokio::test]
async fn run_interrupt_clears_an_orphaned_follow_up_of_an_idle_child() {
    stops_an_orphaned_follow_up("idle", "run.interrupt").await;
}

#[tokio::test]
async fn thread_stop_keeps_the_follow_up_of_a_child_that_may_still_answer() {
    for child_state in [
        "missing",
        "running",
        "queued",
        "waiting",
        "correlated",
        "provider-active",
        "roster",
        "background",
        "question",
        "restart",
    ] {
        stops_an_orphaned_follow_up(child_state, "thread.stop").await;
    }
}

#[tokio::test]
async fn subagent_stop_clears_a_follow_up_unless_a_run_is_bound() {
    for child_state in ["idle", "running", "bound", "correlated"] {
        stops_an_orphaned_follow_up(child_state, "subagent.stop").await;
    }
}

/// `ThreadStop`: "%s Stop ends watches, holds queues, and stops the delegated tasks under the
/// thread", up to the effect that stops them.
async fn stops_a_thread_with_delegated_tasks(command_type: &str) {
    let world = World::new().await;
    finished(&world, "a").await;
    watch(&world, "a", 1).await;
    delegated(&world, "a", "x").await;
    world
        .dispatch(&message("a", "a-2", json!({})))
        .await
        .unwrap();
    let second = world.run("a", 2).await;
    queued(&world, "a", json!({})).await;
    let fields = match command_type {
        "run.interrupt" => json!({"runId": second["id"], "holdQueue": true}),
        _ => json!({}),
    };
    let command = on("a", command_type, fields);
    world.dispatch(&command).await.unwrap();
    let expected = ["completed", "interrupted", "queued:held"];
    assert_eq!(runs(&world, "a").await, expected);
    assert!(watched(&world, "a").await.is_empty());
    let after = world.projection("a").await;
    let delivery = &record(&after, "subagents", "task:x")["completionDelivery"];
    assert_eq!(delivery["state"], "disposed");
    let command_id = text(&command, "commandId").unwrap();
    let expected = [json!({"type": "delegated-tasks.stop"})];
    assert_eq!(requests(&world, command_id).await, expected);
    // The child is stopped by that effect, not by the command.
    assert_eq!(runs(&world, "child:x").await, ["starting"]);
}

#[tokio::test]
async fn run_interrupt_ends_watches_holds_queues_and_stops_the_delegated_tasks() {
    stops_a_thread_with_delegated_tasks("run.interrupt").await;
}

#[tokio::test]
async fn thread_stop_ends_watches_holds_queues_and_stops_the_delegated_tasks() {
    stops_a_thread_with_delegated_tasks("thread.stop").await;
}

#[tokio::test]
async fn a_repeated_stop_that_changes_nothing_still_stops_the_delegated_tasks() {
    let world = World::new().await;
    let run = started(&world, "a").await;
    let done = json!({"status": "completed", "completedAt": world.iso()});
    let done = stored("run.updated", &spread(&run, done));
    world.write(vec![done]).await;
    watch(&world, "a", 1).await;
    delegated(&world, "a", "x").await;
    let stop = |id: &str| on("a", "thread.stop", json!({"commandId": id}));
    let first = world.dispatch(&stop("first")).await.unwrap();
    assert!(!first.stored_events.is_empty());
    let second = world.dispatch(&stop("second")).await.unwrap();
    assert!(second.stored_events.is_empty());
    for id in ["first", "second"] {
        let expected = [json!({"type": "delegated-tasks.stop"})];
        assert_eq!(requests(&world, id).await, expected);
    }
    let without = json!({"commandId": "third", "stopDelegatedTasks": false});
    world
        .dispatch(&on("a", "thread.stop", without))
        .await
        .unwrap();
    assert!(requests(&world, "third").await.is_empty());
}

/// With a provider turn to reach, each Stop asks that turn again. It writes its one request and the
/// run whose results it dropped anew, as Node does.
#[tokio::test]
async fn a_repeated_stop_of_work_in_the_background_asks_its_provider_again() {
    let world = World::new().await;
    let run = finished(&world, "a").await;
    delegated(&world, "a", "x").await;
    let stop = |id: &str| on("a", "thread.stop", json!({"commandId": id}));
    world.dispatch(&stop("first")).await.unwrap();
    let second = world.dispatch(&stop("second")).await.unwrap();
    let events = serde_json::to_value(&second.stored_events).unwrap();
    let events = events.as_array().unwrap().iter();
    let types: Vec<&Value> = events.map(|stored| &stored["event"]["type"]).collect();
    assert_eq!(types, ["turn-item.updated", "run.updated"]);
    let after = world.projection("a").await;
    let requested = items(&after, "run_interrupt_request");
    assert_eq!(requested.len(), 1);
    assert_eq!(requested[0]["runId"], run["id"]);
    let asked = requests(&world, "second").await;
    let types: Vec<&Value> = asked.iter().map(|request| &request["type"]).collect();
    assert_eq!(types, ["delegated-tasks.stop", "provider-turn.interrupt"]);
}

#[tokio::test]
async fn ends_an_idle_threads_watches_and_accepts_a_thread_with_nothing_to_stop() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    watch(&world, "a", 3).await;
    world
        .dispatch(&on("a", "thread.stop", json!({})))
        .await
        .unwrap();
    assert!(runs(&world, "a").await.is_empty());
    assert!(watched(&world, "a").await.is_empty());
    let again = on("a", "thread.stop", json!({"commandId": "again"}));
    let again = world.dispatch(&again).await.unwrap();
    assert!(again.stored_events.is_empty());
}

/// `ThreadStop`: "a completed watch records whether it ended through Stop (true)".
#[tokio::test]
async fn a_completed_watch_records_that_it_ended_through_stop() {
    let world = World::new().await;
    finished(&world, "a").await;
    watch(&world, "a", 7).await;
    let shell = world.shell("a").await.unwrap();
    assert_eq!(shell["latestRunStopRequested"], false);
    world
        .dispatch(&on("a", "thread.stop", json!({})))
        .await
        .unwrap();
    let shell = world.shell("a").await.unwrap();
    assert_eq!(shell["status"], "completed");
    assert!(list(&shell, "pendingBackgroundTasks").is_empty());
    assert_eq!(shell["latestRunStopRequested"], true);
    let thread = world.thread("a").await;
    let link = &list(&thread, "pullRequests")[0];
    assert!(link["watch"].is_null());
    assert!(link["endedWatch"]["stoppedAt"].is_string());
    world
        .dispatch(&message("a", "next", json!({})))
        .await
        .unwrap();
    let shell = world.shell("a").await.unwrap();
    assert_eq!(shell["latestRunStopRequested"], false);
}

/// `ThreadStop`: "thread.stop keeps a restart continuation of the stopped run from starting" and "a
/// successful %s blocks a newer restart continuation when completion timestamps tie", up to the
/// message that the mark refuses.
async fn marks_a_run_that_waits_for_its_continuation(command_type: &str) {
    let world = World::new().await;
    let first = finished(&world, "a").await;
    let resumed = queued(&world, "a", json!({})).await;
    let provider_thread_id = text(&first, "providerThreadId").unwrap();
    let source = run(&world, "a", 3, provider_thread_id, "cancelled", None).await;
    // An older message took over since.
    let starting = json!({"status": "starting", "queuePosition": null});
    let executed = json!({"startedAt": source["completedAt"]});
    let events = vec![
        stored("run.updated", &spread(&source, executed)),
        stored("run.updated", &spread(&resumed, starting)),
    ];
    world.write(events).await;
    owes_continuation(&world, &source).await;

    let fields = match command_type {
        "run.interrupt" => json!({"runId": resumed["id"], "holdQueue": true}),
        _ => json!({}),
    };
    let command = on("a", command_type, fields);
    world.dispatch(&command).await.unwrap();
    assert_eq!(
        runs(&world, "a").await,
        ["completed", "interrupted", "cancelled"]
    );
    let after = world.projection("a").await;
    let marked = items(&after, "run_interrupt_request");
    let marked: Vec<&Value> = marked.iter().map(|item| &item["runId"]).collect();
    assert_eq!(marked, [&resumed["id"], &source["id"]]);
}

#[tokio::test]
async fn thread_stop_marks_a_run_that_waits_for_its_restart_continuation() {
    marks_a_run_that_waits_for_its_continuation("thread.stop").await;
}

#[tokio::test]
async fn run_interrupt_marks_a_run_that_waits_for_its_restart_continuation() {
    marks_a_run_that_waits_for_its_continuation("run.interrupt").await;
}

/// `ThreadStop`: "thread.stop marks a turn it cannot interrupt so a late agent watch is refused",
/// up to the watch.
#[tokio::test]
async fn marks_a_turn_that_it_cannot_interrupt() {
    let world = World::new().await;
    let run = working(&world, "a").await;
    watch(&world, "a", 11).await;
    let turn = "UPDATE orchestration_v2_projection_provider_turns SET payload_json = ";
    let kept = "SELECT payload_json FROM orchestration_v2_projection_provider_turns";
    let kept = world.rows(kept).await.remove(0);
    world.sql(&format!("{turn} '{{\"obsolete\":true}}'")).await;
    let stopped = world.dispatch(&on("a", "thread.stop", json!({}))).await;
    stopped.unwrap();
    assert!(requests(&world, "thread.stop:a").await.is_empty());
    world.sql(&format!("{turn} '{kept}'")).await;
    assert_eq!(runs(&world, "a").await, ["running"]);
    assert!(watched(&world, "a").await.is_empty());
    let after = world.projection("a").await;
    let marks = items(&after, "run_interrupt_request");
    assert_eq!(marks.len(), 1);
    assert_eq!(marks[0]["runId"], run["id"]);
}

/// `ThreadStop`: "Stop ends a running run whose provider turn already completed".
#[tokio::test]
async fn ends_a_running_run_whose_provider_turn_already_completed() {
    let world = World::new().await;
    let run = working(&world, "a").await;
    let before = world.projection("a").await;
    let attempt_id = text(&run, "activeAttemptId").unwrap();
    let now = world.iso();
    let done = json!({"status": "completed", "completedAt": now});
    let attempt = spread(record(&before, "attempts", attempt_id), done.clone());
    let turn = spread(record(&before, "providerTurns", "turn:a:1"), done);
    let event =
        |event_type, payload| json!({"type": event_type, "threadId": "a", "payload": payload});
    let events = vec![
        event("run-attempt.updated", attempt),
        event("provider-turn.updated", turn),
    ];
    world.write(events).await;
    // The provider session was already released.
    provider_thread(&world, &run, json!({"providerSessionId": "session:gone"})).await;
    queued(&world, "a", json!({})).await;

    world
        .dispatch(&on("a", "thread.stop", json!({})))
        .await
        .unwrap();
    assert_eq!(runs(&world, "a").await, ["interrupted", "queued:held"]);
    let after = world.projection("a").await;
    let attempt = record(&after, "attempts", attempt_id);
    assert_eq!(attempt["status"], "completed");
    assert_eq!(attempt["completedAt"], json!(now));
    assert_eq!(items(&after, "run_interrupt_result").len(), 1);
}

/// `runtimeLayer`: "guards a scheduled usage-limit continuation against %s", for `stop`,
/// `stop-before-arm` and `stop-before-arm-mismatched-recovery`, up to what arms it again.
async fn stops_waiting_for_a_usage_limit(armed: Option<&str>) {
    let world = World::new().await;
    let reset_at = "2026-05-01T05:00:00.000Z";
    working(&world, "a").await;
    let run = world.failed("a", 1, json!({"resetAt": reset_at})).await;
    if let Some(armed_reset_at) = armed {
        let recovery = json!({
            "runId": run["id"],
            "resetAt": armed_reset_at,
            "autoResume": true,
            "snooze": false,
            "requestId": "arm",
        });
        let thread = spread(&world.thread("a").await, json!({"limitRecovery": recovery}));
        world
            .write(vec![stored("thread.metadata-updated", &thread)])
            .await;
    }
    world
        .dispatch(&on("a", "thread.stop", json!({})))
        .await
        .unwrap();
    let expected = json!({
        "runId": run["id"],
        "resetAt": reset_at,
        "autoResume": false,
        "snooze": false,
        "requestId": "thread.stop:a",
    });
    assert_eq!(world.thread("a").await["limitRecovery"], expected);
    // A second Stop finds nothing to turn off.
    let again = on("a", "thread.stop", json!({"commandId": "again"}));
    let again = world.dispatch(&again).await.unwrap();
    assert!(again.stored_events.is_empty());
}

#[tokio::test]
async fn turns_off_an_armed_usage_limit_continuation() {
    stops_waiting_for_a_usage_limit(Some("2026-05-01T05:00:00.000Z")).await;
}

#[tokio::test]
async fn a_stop_before_the_arm_keeps_a_usage_limit_from_resuming() {
    stops_waiting_for_a_usage_limit(None).await;
}

#[tokio::test]
async fn a_stop_replaces_a_recovery_of_an_older_window() {
    stops_waiting_for_a_usage_limit(Some("2026-05-01T06:00:00.000Z")).await;
}

/// A tool may be called with any JSON, whose numbers serde_json does not spell as Node does.
#[tokio::test]
async fn every_stop_reads_a_running_tool_with_numbers_of_any_size() {
    let world = World::new().await;
    let run = working(&world, "a").await;
    let input = json!([12345678901234567890_u64, 1e21, 1e-7, -0.0, 0.1]);
    let fields = json!({
        "status": "running",
        "completedAt": null,
        "providerTurnId": "turn:a:1",
        "toolName": "lookup",
        "input": input,
    });
    let item = world.item("a", 1, "dynamic_tool", fields).await;
    let stored_input = r#""input":[12345678901234567000,1e+21,1e-7,0,0.1]"#;
    let turn = json!({"providerThreadId": run["providerThreadId"], "providerTurnId": "turn:a:1"});

    let stop = on("a", "thread.stop", json!({"commandId": "stop"}));
    let interrupt_run = json!({"commandId": "interrupt", "runId": run["id"], "holdQueue": true});
    for command in [stop, on("a", "run.interrupt", interrupt_run)] {
        world.dispatch(&command).await.unwrap();
        let asked = requests(&world, text(&command, "commandId").unwrap()).await;
        let mut asked = asked.iter();
        assert!(asked.any(|request| *request == interrupt(&run["providerThreadId"], "turn:a:1")));
    }
    let forced = spread(&turn, json!({"reason": "Force stopped by user"}));
    let forced = on("a", "thread.background-work.settle", forced);
    world.dispatch(&forced).await.unwrap();
    assert_eq!(runs(&world, "a").await, ["interrupted"]);

    let after = world.projection("a").await;
    let item_id = text(&item, "id").unwrap();
    assert_eq!(status(&after, "turnItems", item_id), "interrupted");
    for query in [
        "SELECT payload_json FROM orchestration_v2_projection_turn_items
         WHERE payload_json LIKE '%\"lookup\"%'",
        "SELECT payload_json FROM orchestration_events
         WHERE payload_json LIKE '%\"lookup\"%'",
    ] {
        let rows = world.rows(query).await;
        assert!(!rows.is_empty(), "{query}");
        for row in rows {
            assert!(row.contains(stored_input), "{row}");
        }
    }
}

#[tokio::test]
async fn a_deleted_thread_has_nothing_to_stop() {
    let world = World::new().await;
    finished(&world, "a").await;
    watch(&world, "a", 1).await;
    let deleted = json!({"deletedAt": world.iso()});
    let thread = spread(&world.thread("a").await, deleted);
    world.write(vec![stored("thread.deleted", &thread)]).await;
    let stopped = world.dispatch(&on("a", "thread.stop", json!({}))).await;
    assert!(stopped.unwrap().stored_events.is_empty());
}

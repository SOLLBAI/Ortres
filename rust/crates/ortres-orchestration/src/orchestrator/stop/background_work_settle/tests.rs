#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::{Value, json};

use crate::orchestrator::helpers::{list, spread, text};
use crate::orchestrator::stop::test_fixture::{
    CODEX_SESSION, asked, command_item, delegated, finished, finished_by_claude, interrupt,
    interrupt_on, items, native, native_thread, nested, provider_thread, queued, record, requests,
    run, runs, status, stored, working,
};
use crate::orchestrator::world::{World, on};

/// What the worker sends once the provider answered, or did not answer, the interrupt of a turn.
fn settle(provider_thread_id: &Value, turn_id: &str, fields: Value) -> Value {
    let settle = json!({
        "commandId": format!("settle:{turn_id}"),
        "providerThreadId": provider_thread_id,
        "providerTurnId": turn_id,
    });
    let settle = spread(&settle, fields);
    on("a", "thread.background-work.settle", settle)
}

/// The interrupts that a command asked for, by the id of their turn.
async fn interrupts(world: &World, command_id: &str) -> Vec<Value> {
    let mut interrupts = requests(world, command_id).await;
    interrupts.retain(|request| request["type"] == "provider-turn.interrupt");
    interrupts
}

/// Settles every one of [`interrupts`].
async fn provider_stopped(world: &World, command_id: &str) {
    for request in interrupts(world, command_id).await {
        let turn_id = text(&request, "providerTurnId").unwrap();
        let command = settle(&request["providerThreadId"], turn_id, json!({}));
        world.dispatch(&command).await.unwrap();
    }
}

/// `Orchestrator.control-reads`: "settles only the stopped run's background work, once".
#[tokio::test]
async fn settles_only_the_stopped_runs_background_work_once() {
    let world = World::new().await;
    let first = finished(&world, "a").await;
    let provider_thread_id = text(&first, "providerThreadId").unwrap();
    let turn = Some("turn:a:2");
    let second = run(&world, "a", 2, provider_thread_id, "completed", turn).await;
    let first_item = command_item(&world, &first, "turn:a:1").await;
    let second_item = command_item(&world, &second, "turn:a:2").await;
    let command = settle(&first["providerThreadId"], "turn:a:1", json!({}));
    world.dispatch(&command).await.unwrap();
    let after = world.projection("a").await;
    assert_eq!(status(&after, "turnItems", &first_item), "interrupted");
    assert_eq!(status(&after, "turnItems", &second_item), "running");

    let empty = spread(&command, json!({"commandId": "again"}));
    let settled = world.dispatch(&empty).await.unwrap();
    assert!(settled.stored_events.is_empty());
    let late = spread(
        record(&after, "turnItems", &second_item),
        json!({"id": "command:late", "runId": first["id"], "providerTurnId": "turn:a:1"}),
    );
    world.write(vec![stored("turn-item.updated", &late)]).await;
    let replayed = world.dispatch(&empty).await.unwrap();
    assert!(replayed.stored_events.is_empty());
    let after = world.projection("a").await;
    for (id, expected) in [
        (first_item.as_str(), "interrupted"),
        (&second_item, "running"),
        ("command:late", "running"),
    ] {
        assert_eq!(status(&after, "turnItems", id), expected, "{id}");
    }
}

/// `ThreadStop`: "a native child Stop only settles a confirmed %s outcome and preserves its owner
/// and sibling", from the provider's answer on.
async fn settles_a_confirmed_outcome(outcome: &str) {
    let world = World::new().await;
    let (run, _) = finished_by_claude(&world).await;
    let root = native_thread(&world, "native").await;
    native(&world, &run, "reviewer", Some("native"), json!({})).await;
    native(&world, &run, "sibling", None, json!({})).await;
    let stopped_at = world.iso();
    let confirmed = json!({
        "status": outcome,
        "completedAt": stopped_at,
        "result": "Actual provider outcome",
    });
    let stopped = json!({"id": "reviewer", "stoppedAt": stopped_at, "outcome": confirmed});
    let command = settle(
        &run["providerThreadId"],
        "turn:a:1",
        json!({"subagent": stopped}),
    );
    let settled = world.dispatch(&command).await.unwrap();
    let events = settled.stored_events.iter().map(|stored| &stored["event"]);
    let mut ended: Vec<&str> = Vec::new();
    for event in events.filter(|event| event["threadId"] == "a") {
        assert_eq!(event["nodeId"], "reviewer");
        assert_eq!(event["payload"]["status"], outcome);
        assert_eq!(event["payload"]["completedAt"], json!(stopped_at));
        ended.push(text(event, "type").unwrap());
    }
    ended.sort_unstable();
    let expected = ["node.updated", "subagent.updated", "turn-item.updated"];
    assert_eq!(ended, expected);
    let after = world.projection("a").await;
    let task = record(&after, "subagents", "reviewer");
    assert_eq!(task["result"], "Actual provider outcome");
    assert_eq!(status(&after, "subagents", "sibling"), "running");
    assert_eq!(after["runs"], json!([run]));
    let child = world.projection("native").await;
    assert_eq!(status(&child, "nodes", &root), outcome);
    assert_eq!(status(&child, "providerTurns", "turn:native"), outcome);
    assert!(!record(&child, "nodes", &root)["completedAt"].is_null());

    world.advance(1000);
    let resumed = json!({
        "status": "running",
        "startedAt": world.iso(),
        "completedAt": null,
    });
    let resumed = stored("subagent.updated", &spread(task, resumed));
    world.write(vec![resumed]).await;
    let old = spread(&command, json!({"commandId": "old-stop-after-resume"}));
    let old = world.dispatch(&old).await.unwrap();
    assert!(old.stored_events.is_empty());
    let after = world.projection("a").await;
    assert_eq!(status(&after, "subagents", "reviewer"), "running");
}

#[tokio::test]
async fn a_native_child_stop_settles_a_completed_outcome() {
    settles_a_confirmed_outcome("completed").await;
}

#[tokio::test]
async fn a_native_child_stop_settles_a_failed_outcome() {
    settles_a_confirmed_outcome("failed").await;
}

#[tokio::test]
async fn a_native_child_stop_settles_a_cancelled_outcome() {
    settles_a_confirmed_outcome("cancelled").await;
}

/// The variants of `stopEarlierBackgroundWork` in `BackgroundWorkStop.integration`.
#[derive(Default)]
struct Earlier {
    /// The nested subagent has no turn item, as a member of a workflow.
    workflow_member: bool,
    /// The provider refused a newer run on the thread that still has work.
    failed_start: bool,
    /// The provider thread still reports work after the stop.
    still_works: bool,
    /// The type of the stop, with a message that waits behind the latest run.
    stop_with_queue: Option<&'static str>,
    /// An older run starts while a later one has work in the background.
    older_start: bool,
}

/// Run 1 left a dev server, run 2 a watcher and run 3 a native subagent, which has one of its own.
/// Run 4 is complete on another provider thread.
async fn stop_earlier_background_work(options: Earlier) {
    let world = World::new().await;
    let first = finished(&world, "a").await;
    let provider_thread_id = text(&first, "providerThreadId").unwrap();
    let mut left = vec![command_item(&world, &first, "turn:a:1").await];
    let other = "provider-thread:other";
    let turn = Some("turn:a:2");
    let second = if options.older_start {
        run(&world, "a", 2, other, "completed", turn).await
    } else {
        let second = run(&world, "a", 2, provider_thread_id, "completed", turn).await;
        left.push(command_item(&world, &second, "turn:a:2").await);
        second
    };
    let turn = Some("turn:a:3");
    let third = run(&world, "a", 3, provider_thread_id, "completed", turn).await;
    let reviewer = native_thread(&world, "reviewer").await;
    let tester = native_thread(&world, "tester").await;
    native(&world, &third, "review", Some("reviewer"), json!({})).await;
    left.push("item:review".to_owned());
    nested(
        &world,
        "reviewer",
        "nested",
        "tester",
        !options.workflow_member,
    )
    .await;
    if options.workflow_member {
        let projection = world.projection("tester").await;
        let member = json!({
            "id": "nested",
            "threadId": "reviewer",
            "parentNodeId": reviewer,
            "rootNodeId": reviewer,
            "kind": "subagent",
        });
        let node = spread(record(&projection, "nodes", &tester), member);
        world.write(vec![stored("node.updated", &node)]).await;
    }
    let sleep = |id: &str| json!([{"taskId": id, "description": "Wait", "kind": "command"}]);
    let projection = world.projection("a").await;
    let own = record(&projection, "providerThreads", provider_thread_id);
    let mut fields = json!({"id": other, "firstRunOrdinal": 4, "lastRunOrdinal": 4});
    if options.failed_start {
        fields["pendingBackgroundTasks"] = sleep("other-sleep");
    }
    let event = json!({
        "type": "provider-thread.updated",
        "threadId": "a",
        "payload": spread(own, fields),
    });
    world.write(vec![event]).await;
    let fourth = run(&world, "a", 4, other, "completed", Some("turn:a:4")).await;
    let mut stopped = fourth;
    if options.failed_start {
        let roster = json!({"lastRunOrdinal": 5, "pendingBackgroundTasks": sleep("sleep")});
        provider_thread(&world, &first, roster).await;
        stopped = run(&world, "a", 5, provider_thread_id, "failed", None).await;
    }
    if options.stop_with_queue.is_some() {
        let waiting = queued(&world, "a", json!({})).await;
        let held = spread(&waiting, json!({"queueHeld": true}));
        world.write(vec![stored("run.updated", &held)]).await;
    }
    if options.older_start {
        let starting = json!({"status": "starting", "startedAt": null, "completedAt": null});
        stopped = spread(&second, starting);
        world.write(vec![stored("run.updated", &stopped)]).await;
    }

    let mut fields = json!({"commandId": "stop"});
    if options.stop_with_queue != Some("thread.stop") {
        fields["runId"] = stopped["id"].clone();
        if options.stop_with_queue.is_some() {
            fields["holdQueue"] = json!(true);
        }
    }
    let command_type = options.stop_with_queue.unwrap_or("run.interrupt");
    let command = on("a", command_type, fields);
    world.dispatch(&command).await.unwrap();
    let mut expected = vec![interrupt(&first["providerThreadId"], "turn:a:3")];
    if !options.older_start && !options.failed_start {
        expected.push(interrupt(&json!(other), "turn:a:4"));
    }
    assert_eq!(interrupts(&world, "stop").await, expected);
    let session = "provider-session:provider-instance:codex:shared";
    let works = Vec::from_iter(options.still_works.then_some(provider_thread_id));
    let state = json!({"instanceId": "codex", "backgroundWork": works});
    world.sessions.set(session, &state);
    provider_stopped(&world, "stop").await;

    let after = world.projection("a").await;
    if options.older_start {
        let id = text(&second, "id").unwrap();
        assert_eq!(status(&after, "runs", id), "interrupted");
    }
    if options.stop_with_queue.is_some() {
        let last = list(&after, "runs").last().unwrap();
        assert_eq!(last["status"], "queued");
        assert_eq!(last["queueHeld"], true);
    }
    for id in &left {
        assert_eq!(status(&after, "turnItems", id), "interrupted", "{id}");
    }
    assert_eq!(status(&after, "subagents", "review"), "interrupted");
    let reviewer_thread = world.projection("reviewer").await;
    assert_eq!(status(&reviewer_thread, "nodes", &reviewer), "interrupted");
    let nested = status(&reviewer_thread, "subagents", "nested");
    assert_eq!(nested, "interrupted");
    let (records, id) = if options.workflow_member {
        ("nodes", "nested")
    } else {
        ("turnItems", "item:nested")
    };
    assert_eq!(status(&reviewer_thread, records, id), "interrupted");
    let tester_thread = world.projection("tester").await;
    assert_eq!(status(&tester_thread, "nodes", &tester), "interrupted");
    if options.failed_start {
        let own = record(&after, "providerThreads", provider_thread_id);
        let kept = if options.still_works {
            sleep("sleep")
        } else {
            json!([])
        };
        assert_eq!(own["pendingBackgroundTasks"], kept);
        let other = record(&after, "providerThreads", other);
        assert_eq!(other["pendingBackgroundTasks"], sleep("other-sleep"));
    }
}

#[tokio::test]
async fn stop_reaches_background_work_that_an_earlier_provider_thread_still_runs() {
    stop_earlier_background_work(Earlier::default()).await;
}

#[tokio::test]
async fn stop_settles_workflow_members_without_subagent_turn_items() {
    let options = Earlier {
        workflow_member: true,
        ..Earlier::default()
    };
    stop_earlier_background_work(options).await;
}

#[tokio::test]
async fn stop_clears_a_stale_roster_after_a_refused_run_takes_the_provider_thread() {
    let options = Earlier {
        failed_start: true,
        ..Earlier::default()
    };
    stop_earlier_background_work(options).await;
}

/// "Stop preserves the roster when the background work probe fails", with a probe that answers
/// that the work goes on: no session of this world fails its probe.
#[tokio::test]
async fn stop_preserves_the_roster_when_the_provider_still_works() {
    let options = Earlier {
        failed_start: true,
        still_works: true,
        ..Earlier::default()
    };
    stop_earlier_background_work(options).await;
}

#[tokio::test]
async fn both_stops_stop_background_work_when_a_later_message_is_queued() {
    for stop_type in ["thread.stop", "run.interrupt"] {
        let options = Earlier {
            stop_with_queue: Some(stop_type),
            ..Earlier::default()
        };
        stop_earlier_background_work(options).await;
    }
}

#[tokio::test]
async fn both_stops_reach_later_background_work_when_an_older_run_is_starting() {
    for stop_type in ["thread.stop", "run.interrupt"] {
        let options = Earlier {
            stop_with_queue: Some(stop_type),
            older_start: true,
            ..Earlier::default()
        };
        stop_earlier_background_work(options).await;
    }
}

/// `BackgroundWorkStop.integration`: "Stop recovers a stalled run after %s without changing a newer
/// attempt".
async fn recovers_a_stalled_run(stalled: &str) {
    let world = World::new().await;
    let run = working(&world, "a").await;
    let dev_server = command_item(&world, &run, "turn:a:1").await;
    let before = world.projection("a").await;
    let now = world.iso();
    let message = json!({
        "createdBy": "agent",
        "creationSource": "provider",
        "id": "partial-output",
        "threadId": "a",
        "runId": run["id"],
        "nodeId": run["rootNodeId"],
        "role": "assistant",
        "text": "Partial output",
        "attachments": [],
        "streaming": true,
        "createdAt": now,
        "updatedAt": now,
    });
    let item = json!({
        "id": "item:partial-output",
        "type": "assistant_message",
        "ordinal": 1_000_011,
        "messageId": "partial-output",
        "text": "Partial output",
        "streaming": true,
    });
    let mut item = spread(record(&before, "turnItems", &dev_server), item);
    item.as_object_mut().unwrap().remove("input");
    let events = vec![
        stored("message.updated", &message),
        stored("turn-item.updated", &item),
    ];
    world.write(events).await;
    let session = "provider-session:provider-instance:codex:shared";
    let terminal = stalled == "missing-session-terminal";
    let approval = asked(&world, &run).await;
    if terminal {
        world.sessions.set(session, &json!(null));
        let done = json!({"status": "completed", "completedAt": now});
        let turn = spread(record(&before, "providerTurns", "turn:a:1"), done);
        let turn = json!({"type": "provider-turn.updated", "threadId": "a", "payload": turn});
        world.write(vec![turn]).await;
    }
    if stalled == "superseded-attempt" {
        let newer = spread(&run, json!({"activeAttemptId": "attempt:newer"}));
        world.write(vec![stored("run.updated", &newer)]).await;
        let late = settle(&run["providerThreadId"], "turn:a:1", json!({}));
        let late = world.dispatch(&late).await.unwrap();
        assert!(late.stored_events.is_empty());
        assert_eq!(runs(&world, "a").await, ["running"]);
        return;
    }
    world
        .dispatch(&on("a", "thread.stop", json!({})))
        .await
        .unwrap();
    if !terminal {
        assert_eq!(runs(&world, "a").await, ["running"]);
        provider_stopped(&world, "thread.stop:a").await;
    }
    let after = world.projection("a").await;
    let turn = if terminal { "completed" } else { "interrupted" };
    for (records, id, expected) in [
        ("runs", text(&run, "id").unwrap(), "interrupted"),
        (
            "attempts",
            text(&run, "activeAttemptId").unwrap(),
            "interrupted",
        ),
        ("nodes", text(&run, "rootNodeId").unwrap(), "interrupted"),
        ("providerTurns", "turn:a:1", turn),
        ("turnItems", &dev_server, "interrupted"),
        ("turnItems", "item:partial-output", "interrupted"),
        ("runtimeRequests", &approval, "cancelled"),
        ("nodes", &format!("node:{approval}"), "interrupted"),
        ("turnItems", &format!("item:{approval}"), "interrupted"),
    ] {
        assert_eq!(status(&after, records, id), expected, "{records} {id}");
    }
    let output = record(&after, "messages", "partial-output");
    assert_eq!(output["streaming"], false);
    assert_eq!(output["text"], "Partial output");
    assert_eq!(items(&after, "run_interrupt_result").len(), 1);
    // The run keeps the checkpoint of what it changed.
    let capture = format!(
        "command:effect:checkpoint.capture:{}",
        text(&run, "id").unwrap()
    );
    let captures = requests(&world, &capture).await;
    assert_eq!(captures.len(), 1);
    assert_eq!(captures[0]["type"], "checkpoint.capture");
}

#[tokio::test]
async fn stop_recovers_a_stalled_run_whose_session_is_missing() {
    recovers_a_stalled_run("missing-session-terminal").await;
}

#[tokio::test]
async fn stop_recovers_a_stalled_run_after_a_returned_interrupt() {
    recovers_a_stalled_run("returned-interrupt").await;
}

#[tokio::test]
async fn a_late_settle_does_not_change_a_newer_attempt() {
    recovers_a_stalled_run("superseded-attempt").await;
}

/// `ThreadStop`: "Stop settles a delegated row whose finished child still records a running native
/// subagent", up to the reaction that ends the row.
#[tokio::test]
async fn stop_ends_the_native_subagent_that_a_finished_child_still_records() {
    let world = World::new().await;
    let parent_run = working(&world, "a").await;
    let child = delegated(&world, "a", "x").await;
    let child_run = world.run(&child, 1).await;
    let native_root = native_thread(&world, "native").await;
    let nested_root = native_thread(&world, "nested").await;
    native(&world, &child_run, "reviewer", Some("native"), json!({})).await;
    nested(&world, "native", "inner", "nested", false).await;
    // Its item ended, and its record did not.
    let now = world.iso();
    let done = json!({"status": "completed", "startedAt": now, "completedAt": now});
    let projection = world.projection(&child).await;
    let item = spread(
        record(&projection, "turnItems", "item:reviewer"),
        done.clone(),
    );
    let events = vec![
        stored("turn-item.updated", &item),
        stored("run.updated", &spread(&child_run, done)),
    ];
    world.write(events).await;

    let row = json!({"runId": parent_run["id"], "subagentId": "task:x"});
    let row = world
        .dispatch(&on("a", "subagent.stop", row))
        .await
        .unwrap();
    assert!(
        row.stored_events.is_empty(),
        "the child made for the task answers it"
    );
    let stop = on(&child, "thread.stop", json!({}));
    world.dispatch(&stop).await.unwrap();
    let after = world.projection(&child).await;
    assert_eq!(status(&after, "subagents", "reviewer"), "interrupted");
    let native = world.projection("native").await;
    assert_eq!(status(&native, "nodes", &native_root), "interrupted");
    assert_eq!(
        status(&native, "providerTurns", "turn:native"),
        "interrupted"
    );
    assert_eq!(status(&native, "subagents", "inner"), "interrupted");
    let nested = world.projection("nested").await;
    assert_eq!(status(&nested, "nodes", &nested_root), "interrupted");
}

/// The run completed between Stop and the provider's answer.
#[tokio::test]
async fn a_settle_after_the_run_ended_keeps_its_end() {
    let world = World::new().await;
    let run = working(&world, "a").await;
    let dev_server = command_item(&world, &run, "turn:a:1").await;
    world
        .dispatch(&on("a", "thread.stop", json!({})))
        .await
        .unwrap();
    let ended = world.ended("a", 1, "completed").await;
    provider_stopped(&world, "thread.stop:a").await;
    assert_eq!(world.run("a", 1).await, ended);
    let after = world.projection("a").await;
    assert!(items(&after, "run_interrupt_result").is_empty());
    assert_eq!(status(&after, "turnItems", &dev_server), "interrupted");
}

/// Its work in the background is not this Stop's.
#[tokio::test]
async fn a_settle_leaves_the_work_of_a_newer_turn_alone() {
    let world = World::new().await;
    let first = finished(&world, "a").await;
    let dev_server = command_item(&world, &first, "turn:a:1").await;
    let provider_thread_id = text(&first, "providerThreadId").unwrap();
    let turn = Some("turn:a:2");
    run(&world, "a", 2, provider_thread_id, "running", turn).await;
    let late = settle(&first["providerThreadId"], "turn:a:1", json!({}));
    let late = world.dispatch(&late).await.unwrap();
    assert!(late.stored_events.is_empty());
    let after = world.projection("a").await;
    assert_eq!(status(&after, "turnItems", &dev_server), "running");
}

/// Run 1 of claude and run 2 of codex are complete, on a session each, and both left a command.
struct TwoProviders {
    world: World,
    /// The session, the provider thread and the command of a run.
    claude: (String, Value, String),
    codex: (String, Value, String),
}

async fn two_providers() -> TwoProviders {
    let world = World::new().await;
    let (first, claude_session) = finished_by_claude(&world).await;
    let first_command = command_item(&world, &first, "turn:a:1").await;
    let projection = world.projection("a").await;
    let own = text(&first, "providerThreadId").unwrap();
    let codex_thread = json!({
        "id": "provider-thread:codex",
        "driver": "codex",
        "providerInstanceId": "codex",
        "providerSessionId": CODEX_SESSION,
        "nativeThreadRef": null,
        "firstRunOrdinal": 2,
        "lastRunOrdinal": 2,
    });
    let codex_thread = spread(record(&projection, "providerThreads", own), codex_thread);
    let event = json!({
        "type": "provider-thread.updated",
        "threadId": "a",
        "payload": codex_thread,
    });
    world.write(vec![event]).await;
    let alive = json!({"instanceId": "codex"});
    world.sessions.set(CODEX_SESSION, &alive);
    let turn = Some("turn:a:2");
    let second = run(&world, "a", 2, "provider-thread:codex", "completed", turn).await;
    let second_command = command_item(&world, &second, "turn:a:2").await;
    assert_ne!(claude_session, CODEX_SESSION);
    TwoProviders {
        world,
        claude: (
            claude_session,
            first["providerThreadId"].clone(),
            first_command,
        ),
        codex: (
            CODEX_SESSION.to_owned(),
            second["providerThreadId"].clone(),
            second_command,
        ),
    }
}

/// The status of the command that each provider left, claude's first.
async fn commands(two: &TwoProviders) -> [String; 2] {
    let after = two.world.projection("a").await;
    [&two.claude, &two.codex].map(|(_, _, id)| status(&after, "turnItems", id).to_owned())
}

#[tokio::test]
async fn a_stop_asks_each_provider_on_its_own_session() {
    let two = two_providers().await;
    let world = &two.world;
    let stop = on("a", "thread.stop", json!({"commandId": "stop"}));
    world.dispatch(&stop).await.unwrap();
    let expected = [
        interrupt_on(&two.claude.0, &two.claude.1, "turn:a:1"),
        interrupt_on(&two.codex.0, &two.codex.1, "turn:a:2"),
    ];
    assert_eq!(interrupts(world, "stop").await, expected);
    // Codex confirms its part. Claude is alive and still has to.
    let confirmed = settle(&two.codex.1, "turn:a:2", json!({}));
    world.dispatch(&confirmed).await.unwrap();
    assert_eq!(commands(&two).await, ["running", "interrupted"]);
}

#[tokio::test]
async fn a_stop_ends_the_work_of_another_provider_whose_session_is_dead() {
    let two = two_providers().await;
    let world = &two.world;
    world.sessions.set(&two.claude.0, &json!(null));
    let stop = on("a", "thread.stop", json!({"commandId": "stop"}));
    world.dispatch(&stop).await.unwrap();
    let expected = [interrupt_on(&two.codex.0, &two.codex.1, "turn:a:2")];
    assert_eq!(interrupts(world, "stop").await, expected);
    provider_stopped(world, "stop").await;
    assert_eq!(commands(&two).await, ["interrupted", "interrupted"]);
}

#[tokio::test]
async fn a_stop_on_a_dead_session_leaves_another_provider_to_confirm() {
    let two = two_providers().await;
    let world = &two.world;
    world.sessions.set(&two.codex.0, &json!(null));
    let stop = on("a", "thread.stop", json!({"commandId": "stop"}));
    world.dispatch(&stop).await.unwrap();
    let expected = [interrupt_on(&two.claude.0, &two.claude.1, "turn:a:1")];
    assert_eq!(interrupts(world, "stop").await, expected);
    assert_eq!(commands(&two).await, ["running", "interrupted"]);
}

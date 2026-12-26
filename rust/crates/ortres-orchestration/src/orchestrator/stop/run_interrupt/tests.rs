#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::{Value, json};

use crate::orchestrator::OrchestratorError;
use crate::orchestrator::helpers::{list, spread, text};
use crate::orchestrator::stop::test_fixture::{
    CODEX_SESSION, Fault, asked, break_session, command_item, delegated, finished, interrupt,
    items, native, native_thread, nested, queued, record, requests, runs, started, status, stored,
    task, watch, watched, working,
};
use crate::orchestrator::world::{World, create, message, on};

fn stop(run: &Value, fields: Value) -> Value {
    let stop = json!({"runId": run["id"], "holdQueue": true});
    let thread_id = text(run, "threadId").unwrap();
    on(thread_id, "run.interrupt", spread(&stop, fields))
}

/// `ThreadStop`: "%s cancels buffered wakes and preserves durable queued messages".
async fn cancels_buffered_wakes(command_type: &str) {
    let world = World::new().await;
    let active = started(&world, "a").await;
    queued(&world, "a", json!({})).await;
    let notification = json!({
        "source": {"kind": "background_task"},
        "outcome": "updated",
        "summary": "Background activity updated",
    });
    let by = |source| json!({"createdBy": "agent", "creationSource": source, "notification": notification});
    let buffered = queued(&world, "a", by("provider")).await;
    queued(&world, "a", by("server")).await;

    let command = match command_type {
        "run.interrupt" => stop(&active, json!({})),
        command_type => on("a", command_type, json!({})),
    };
    world.dispatch(&command).await.unwrap();
    let expected = ["interrupted", "queued:held", "cancelled", "queued:held"];
    assert_eq!(runs(&world, "a").await, expected);
    let stopped = world.projection("a").await;
    for (records, id) in [("attempts", "activeAttemptId"), ("nodes", "rootNodeId")] {
        let id = text(&buffered, id).unwrap();
        assert_eq!(status(&stopped, records, id), "cancelled");
    }
    let mut of_queued = list(&stopped, "turnItems").iter();
    assert!(of_queued.all(|item| item["runId"] == active["id"]));
}

#[tokio::test]
async fn run_interrupt_cancels_buffered_wakes_and_preserves_durable_queued_messages() {
    cancels_buffered_wakes("run.interrupt").await;
}

#[tokio::test]
async fn thread_stop_cancels_buffered_wakes_and_preserves_durable_queued_messages() {
    cancels_buffered_wakes("thread.stop").await;
}

/// `ThreadStop`: "Stop still stops the thread when a delegated child cannot be read".
#[tokio::test]
async fn stop_still_stops_the_thread_when_a_delegated_child_cannot_be_read() {
    let world = World::new().await;
    let run = started(&world, "a").await;
    watch(&world, "a", 1).await;
    let child = delegated(&world, "a", "x").await;
    world
        .sql(&format!(
            "UPDATE orchestration_v2_projection_runs SET payload_json = '{{\"obsolete\":true}}'
             WHERE thread_id = '{child}'"
        ))
        .await;
    world.dispatch(&stop(&run, json!({}))).await.unwrap();
    assert_eq!(runs(&world, "a").await, ["interrupted"]);
    assert!(watched(&world, "a").await.is_empty());
}

/// `Orchestrator.control-reads`: "marks a never-visited thread's first completion unread".
#[tokio::test]
async fn marks_a_never_visited_threads_first_completion_unread() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    assert_eq!(
        world.shell("a").await.unwrap()["lastVisitedAt"],
        json!(null)
    );
    world.advance(999);
    let before = world.iso();
    world.advance(1);
    let fields = json!({
        "createdBy": "agent",
        "creationSource": "mcp",
        "dispatchMode": {"type": "defer_start"},
    });
    let deferred = message("a", "1", fields);
    world.orchestrator.dispatch(&deferred).await.unwrap();
    let run = world.run("a", 1).await;
    let interrupt = on("a", "run.interrupt", json!({"runId": run["id"]}));
    world.orchestrator.dispatch(&interrupt).await.unwrap();
    world.settled().await;
    // The run ends in the dispatch's millisecond and must still be unread.
    let shell = world.shell("a").await.unwrap();
    assert_eq!(shell["lastVisitedAt"], json!(before));
    assert_eq!(shell["latestRunCompletedAt"], json!(world.iso()));
}

/// `SelectionRestart.integration`: "Stop during a restart interrupts the turn the restart could not
/// stop", up to the provider.
#[tokio::test]
async fn stop_during_a_restart_interrupts_the_turn_that_the_restart_could_not_stop() {
    let world = World::new().await;
    let run = working(&world, "a").await;
    let projection = world.projection("a").await;
    let first = record(
        &projection,
        "attempts",
        text(&run, "activeAttemptId").unwrap(),
    );
    let restart = spread(
        first,
        json!({
            "id": "attempt:restart",
            "attemptOrdinal": 2,
            "providerTurnId": null,
            "reason": "steering_restart",
            "status": "pending",
            "startedAt": null,
        }),
    );
    let restarting = json!({"status": "starting", "activeAttemptId": "attempt:restart"});
    let attempt = stored("run-attempt.created", &restart);
    let events = vec![
        spread(&attempt, json!({"threadId": "a"})),
        stored("run.updated", &spread(&run, restarting)),
    ];
    world.write(events).await;

    let command = on("a", "run.interrupt", json!({"runId": run["id"]}));
    world.dispatch(&command).await.unwrap();
    assert_eq!(runs(&world, "a").await, ["interrupted"]);
    let expected = [interrupt(&run["providerThreadId"], "turn:a:1")];
    assert_eq!(requests(&world, "run.interrupt:a").await, expected);
}

#[tokio::test]
async fn interrupting_without_a_hold_leaves_the_queue_and_the_watches_alone() {
    let world = World::new().await;
    let run = working(&world, "a").await;
    watch(&world, "a", 1).await;
    queued(&world, "a", json!({})).await;
    let command = on(
        "a",
        "run.interrupt",
        json!({"runId": run["id"], "reason": "Enough"}),
    );
    world.dispatch(&command).await.unwrap();
    // The run ends once its provider confirms.
    assert_eq!(runs(&world, "a").await, ["running", "queued"]);
    assert_eq!(watched(&world, "a").await, [1]);
    let expected = [interrupt(&run["providerThreadId"], "turn:a:1")];
    assert_eq!(requests(&world, "run.interrupt:a").await, expected);
    let projection = world.projection("a").await;
    assert_eq!(
        items(&projection, "run_interrupt_request")[0]["message"],
        "Enough"
    );
}

#[tokio::test]
async fn a_run_that_ended_or_is_not_there_is_not_interruptible() {
    let world = World::new().await;
    let run = finished(&world, "a").await;
    let sequence = world.sequence("a").await;
    for (id, run) in [
        ("ended", run),
        ("unknown", json!({"id": "run", "threadId": "a"})),
    ] {
        let command = stop(&run, json!({"commandId": id}));
        let error = world.refused(&command).await;
        let cause = std::error::Error::source(&error).unwrap().to_string();
        let run_id = text(&run, "id").unwrap();
        assert_eq!(cause, format!("Run {run_id} is not interruptible."));
        assert!(requests(&world, id).await.is_empty());
    }
    assert_eq!(world.sequence("a").await, sequence);
}

#[tokio::test]
async fn two_stops_at_once_of_a_run_that_starts_end_it_once() {
    let world = World::new().await;
    let run = started(&world, "a").await;
    queued(&world, "a", json!({})).await;
    let stops = ["first", "second"].map(|id| stop(&run, json!({"commandId": id})));
    let results = world.race(&stops).await;
    let mut stored = results.iter().map(|result| result.as_ref().ok());
    let accepted = stored.clone().flatten().count();
    assert_eq!(accepted, 1, "one of them finds the run ended");
    let ended = stored.find_map(|result| result).unwrap();
    assert!(!ended.stored_events.is_empty());
    assert_eq!(runs(&world, "a").await, ["interrupted", "queued:held"]);
    let projection = world.projection("a").await;
    assert_eq!(items(&projection, "run_interrupt_result").len(), 1);
    // Nothing starts the provider later.
    let starts = world.effects("send:a-1").await;
    assert_eq!(starts.len(), 1);
    assert_eq!(json!(starts[0].status), "cancelled");
}

#[tokio::test]
async fn two_stops_at_once_of_a_thread_that_starts_are_both_accepted() {
    let world = World::new().await;
    started(&world, "a").await;
    queued(&world, "a", json!({})).await;
    let stops = ["first", "second"].map(|id| on("a", "thread.stop", json!({"commandId": id})));
    let results = world.race(&stops).await.into_iter();
    let mut stored: Vec<usize> = results
        .map(|result| result.unwrap().stored_events.len())
        .collect();
    stored.sort_unstable();
    assert_eq!(stored[0], 0, "the later one finds nothing to stop");
    assert!(stored[1] > 0);
    assert_eq!(runs(&world, "a").await, ["interrupted", "queued:held"]);
}

#[tokio::test]
async fn two_stops_at_once_of_a_run_that_runs_both_reach_its_provider() {
    let world = World::new().await;
    let run = working(&world, "a").await;
    let stops = ["first", "second"].map(|id| on("a", "thread.stop", json!({"commandId": id})));
    for result in world.race(&stops).await {
        result.unwrap();
    }
    for id in ["first", "second"] {
        let expected = [interrupt(&run["providerThreadId"], "turn:a:1")];
        assert_eq!(requests(&world, id).await, expected);
    }
    let projection = world.projection("a").await;
    assert_eq!(items(&projection, "run_interrupt_request").len(), 1);
    assert_eq!(runs(&world, "a").await, ["running"]);
}

#[tokio::test]
async fn a_stop_sent_again_answers_its_receipt() {
    let world = World::new().await;
    let run = started(&world, "a").await;
    let command = stop(&run, json!({}));
    let first = world.dispatch(&command).await.unwrap();
    let again = world.dispatch(&command).await.unwrap();
    assert!(again.replayed);
    assert_eq!(again.sequence, first.sequence);
    assert_eq!(runs(&world, "a").await, ["interrupted"]);
}

/// The session of a running turn died, so nothing will confirm the stop.
#[tokio::test]
async fn a_run_without_a_session_ends_with_all_it_left_open() {
    let world = World::new().await;
    let run = working(&world, "a").await;
    let command = command_item(&world, &run, "turn:a:1").await;
    native_thread(&world, "native").await;
    native(&world, &run, "reviewer", Some("native"), json!({})).await;
    let request = asked(&world, &run).await;
    let session = "provider-session:provider-instance:codex:shared";
    world.sessions.set(session, &json!(null));

    world.dispatch(&stop(&run, json!({}))).await.unwrap();
    assert_eq!(runs(&world, "a").await, ["interrupted"]);
    let after = world.projection("a").await;
    for (records, id) in [
        ("turnItems", command.as_str()),
        ("turnItems", "item:reviewer"),
        ("turnItems", &format!("item:{request}")),
        ("nodes", &format!("node:{request}")),
        ("nodes", text(&run, "rootNodeId").unwrap()),
        ("nodes", "reviewer"),
        ("subagents", "reviewer"),
        ("attempts", text(&run, "activeAttemptId").unwrap()),
        ("providerTurns", "turn:a:1"),
    ] {
        assert_eq!(status(&after, records, id), "interrupted", "{records} {id}");
    }
    assert_eq!(status(&after, "runtimeRequests", &request), "cancelled");
    let child = world.projection("native").await;
    assert_eq!(status(&child, "nodes", "root:native"), "interrupted");
    assert_eq!(
        status(&child, "providerTurns", "turn:native"),
        "interrupted"
    );
}

/// A later step of the stop fails, so nothing of it is stored. `thread.stop` still stops what it
/// can.
#[tokio::test]
async fn a_stop_that_fails_halfway_stores_nothing_of_the_half() {
    let world = World::new().await;
    let run = working(&world, "a").await;
    queued(&world, "a", json!({})).await;
    native_thread(&world, "native").await;
    native(&world, &run, "reviewer", Some("native"), json!({})).await;
    let session = "provider-session:provider-instance:codex:shared";
    world.sessions.set(session, &json!(null));
    world
        .sql(
            "UPDATE orchestration_v2_projection_nodes SET payload_json = '{\"obsolete\":true}'
             WHERE thread_id = 'native'",
        )
        .await;
    let sequence = world.sequence("a").await;

    world.refused(&stop(&run, json!({}))).await;
    assert_eq!(world.sequence("a").await, sequence);
    assert!(requests(&world, "run.interrupt:a").await.is_empty());
    assert_eq!(runs(&world, "a").await, ["running", "queued"]);

    let stopped = world.dispatch(&on("a", "thread.stop", json!({}))).await;
    let events = stopped.unwrap();
    // The run keeps its status, but it is marked, and the queue does not start behind it.
    assert_eq!(
        World::event_types(&events),
        ["turn-item.updated", "run.updated"]
    );
    assert_eq!(runs(&world, "a").await, ["running", "queued:held"]);
    let after = world.projection("a").await;
    assert_eq!(items(&after, "run_interrupt_request").len(), 1);
    assert_eq!(status(&after, "subagents", "reviewer"), "running");
}

/// Run 1 is complete and run 2, a completion wake, starts with the result of its task `incoming`.
/// Its task `sibling` still works, and the wake delegated `next`. Answers the wake.
async fn completion_wake(world: &World) -> Value {
    let origin = finished(world, "a").await;
    let answered = json!({
        "status": "completed",
        "result": "child finished",
        "completedAt": world.iso(),
        "completionDelivery": {"state": "claimed", "observedByRunId": null},
    });
    for (id, fields) in [("incoming", answered), ("sibling", json!({}))] {
        let task = json!({
            "origin": "app_owned",
            "nativeTaskRef": null,
            "completionWake": "always",
        });
        let child = format!("child:{id}");
        native(world, &origin, id, Some(&child), spread(&task, fields)).await;
    }
    let completion = json!({
        "parentRunId": origin["id"],
        "generation": 1,
        "taskIds": ["incoming"],
    });
    let sent = json!({
        "createdBy": "agent",
        "creationSource": "server",
        "delegatedCompletion": completion,
    });
    let wake = queued(world, "a", sent).await;
    let delivery = json!({
        "generation": 1,
        "messageId": wake["userMessageId"],
        "taskIds": ["incoming"],
    });
    let cohort = json!({"disposition": "open", "nextGeneration": 2, "delivery": delivery});
    let starting = json!({"status": "starting", "queuePosition": null});
    let wake = spread(&wake, starting);
    let events = vec![
        stored(
            "run.updated",
            &spread(&origin, json!({"delegatedCompletion": cohort})),
        ),
        stored("run.updated", &wake),
    ];
    world.write(events).await;
    task(world, &wake, "next", "child:next").await;
    wake
}

/// The state of a task's delivery.
fn delivery<'a>(projection: &'a Value, id: &str) -> &'a Value {
    &record(projection, "subagents", id)["completionDelivery"]["state"]
}

/// `DelegatedCompletionDelivery`: "interrupting a completion wake disposes both cohorts without
/// reviving them on late results", up to the late results, and "an interrupt keeps a completion
/// wake's other siblings".
#[tokio::test]
async fn interrupting_a_completion_wake_drops_its_results_and_keeps_its_siblings() {
    let world = World::new().await;
    let wake = completion_wake(&world).await;
    let command = on("a", "run.interrupt", json!({"runId": wake["id"]}));
    world.dispatch(&command).await.unwrap();
    assert_eq!(runs(&world, "a").await, ["completed", "interrupted"]);
    let after = world.projection("a").await;
    let cohort = |ordinal: usize| &after["runs"][ordinal - 1]["delegatedCompletion"];
    assert_eq!(cohort(1)["disposition"], "open");
    assert_eq!(cohort(2)["disposition"], "stopped");
    assert_eq!(cohort(2)["delivery"], json!(null));
    assert_eq!(delivery(&after, "incoming"), "disposed");
    assert_eq!(delivery(&after, "next"), "disposed");
    assert_eq!(delivery(&after, "sibling"), &Value::Null);
    let incoming = record(&after, "subagents", "incoming");
    assert_eq!(incoming["result"], "child finished");
}

/// `DelegatedCompletionDelivery`: "Stop disposes a completion wake's other siblings".
#[tokio::test]
async fn stopping_a_completion_wake_drops_its_siblings_too() {
    let world = World::new().await;
    let wake = completion_wake(&world).await;
    world.dispatch(&stop(&wake, json!({}))).await.unwrap();
    assert_eq!(runs(&world, "a").await, ["completed", "interrupted"]);
    let after = world.projection("a").await;
    for run in list(&after, "runs") {
        assert_eq!(run["delegatedCompletion"]["disposition"], "stopped");
        assert_eq!(run["delegatedCompletion"]["delivery"], json!(null));
    }
    for id in ["incoming", "sibling", "next"] {
        assert_eq!(delivery(&after, id), "disposed", "{id}");
    }
}

/// The record of a nested subagent names a run, so only its item, which names none, leads to its
/// thread.
#[tokio::test]
async fn a_nested_subagent_ends_by_the_item_that_it_left_open() {
    let world = World::new().await;
    let run = finished(&world, "a").await;
    native_thread(&world, "native").await;
    let root = native_thread(&world, "nested").await;
    native(&world, &run, "reviewer", Some("native"), json!({})).await;
    nested(&world, "native", "inner", "nested", true).await;
    let projection = world.projection("native").await;
    let of_run = json!({"runId": run["id"]});
    let of_run = spread(record(&projection, "subagents", "inner"), of_run);
    world.write(vec![stored("subagent.updated", &of_run)]).await;
    let session = "provider-session:provider-instance:codex:shared";
    world.sessions.set(session, &json!(null));

    world.dispatch(&stop(&run, json!({}))).await.unwrap();
    let after = world.projection("native").await;
    assert_eq!(status(&after, "turnItems", "item:inner"), "interrupted");
    let thread = world.projection("nested").await;
    assert_eq!(status(&thread, "nodes", &root), "interrupted");
    // The run had ended.
    assert_eq!(runs(&world, "a").await, ["completed"]);
}

/// A session that cannot be looked up may be at work, so its run is not reported as interrupted.
#[tokio::test]
async fn a_failed_session_lookup_is_not_a_session_that_is_gone() {
    let mut world = World::new().await;
    let run = working(&world, "a").await;
    queued(&world, "a", json!({})).await;
    break_session(&mut world, CODEX_SESSION, Fault::Lookup).await;
    let sequence = world.sequence("a").await;
    let error = world.refused(&stop(&run, json!({}))).await;
    assert!(
        matches!(&error, OrchestratorError::ProviderAdapter { provider_instance_id, .. }
            if provider_instance_id == "codex"),
        "{error:?}"
    );
    assert_eq!(world.sequence("a").await, sequence);
    assert_eq!(runs(&world, "a").await, ["running", "queued"]);

    world
        .dispatch(&on("a", "thread.stop", json!({})))
        .await
        .unwrap();
    assert_eq!(runs(&world, "a").await, ["running", "queued:held"]);
    let after = world.projection("a").await;
    assert_eq!(items(&after, "run_interrupt_request").len(), 1);
    assert!(items(&after, "run_interrupt_result").is_empty());
}

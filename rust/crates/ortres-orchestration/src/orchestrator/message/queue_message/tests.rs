#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use crate::orchestrator::prelude::*;
use crate::orchestrator::world::{World, claude, codex, create, message, on, queue};

/// The records of thread `a`, as a message is judged against them.
pub(in crate::orchestrator::message) async fn records(world: &World) -> ThreadRecords {
    let (orchestrator, events) = (&world.orchestrator.orchestrator, Vec::new());
    let read = orchestrator.get_projection_with_pending_events("a", &events, None);
    read.await.unwrap()
}

/// Thread `a` on `model_selection`, with a run that has started.
pub(in crate::orchestrator::message) async fn busy(model_selection: Value) -> World {
    let world = World::new().await;
    let fields = json!({"modelSelection": model_selection});
    world.dispatch(&create("a", fields)).await.unwrap();
    world.dispatch(&message("a", "1", json!({}))).await.unwrap();
    world
}

/// [`busy`] with a turn that the provider works on.
pub(in crate::orchestrator::message) async fn working(model_selection: Value) -> World {
    let world = busy(model_selection).await;
    world.attached("a", 1, json!({})).await;
    world.running("a", 1).await;
    world
}

/// Stores a run of thread `a` with other `fields`.
pub(in crate::orchestrator::message) async fn change_run(
    world: &World,
    ordinal: i64,
    fields: Value,
) -> Value {
    let run = world.run("a", ordinal).await;
    let event = json!({
        "type": "run.updated",
        "threadId": "a",
        "runId": run["id"],
        "providerInstanceId": run["providerInstanceId"],
        "payload": spread(&run, fields),
    });
    world.write(vec![event]).await;
    world.run("a", ordinal).await
}

/// Stores thread `a` with other `fields`.
pub(in crate::orchestrator::message) async fn change_thread(world: &World, fields: Value) {
    let thread = world.thread("a").await;
    let event = json!({
        "type": "thread.metadata-updated",
        "threadId": "a",
        "payload": spread(&thread, fields),
    });
    world.write(vec![event]).await;
}

/// Stores the provider turn of run 1 of thread `a` with other `fields`.
pub(in crate::orchestrator::message) async fn change_turn(world: &World, fields: Value) {
    let projection = world.projection("a").await;
    let turn = &list(&projection, "providerTurns")[0];
    let event = json!({
        "type": "provider-turn.updated",
        "threadId": "a",
        "payload": spread(turn, fields),
    });
    world.write(vec![event]).await;
}

/// Gives the provider thread of run 1 of thread `a` a goal.
pub(in crate::orchestrator::message) async fn set_goal(world: &World, status: &str) {
    let projection = world.projection("a").await;
    let provider_thread = &list(&projection, "providerThreads")[0];
    let goal = json!({"goal": {"objective": "Ship it", "status": status}});
    let event = json!({
        "type": "provider-thread.updated",
        "threadId": "a",
        "payload": spread(provider_thread, goal),
    });
    world.write(vec![event]).await;
}

/// Makes the user's Stop reach a run of thread `a`, whose provider has not stopped yet.
pub(in crate::orchestrator::message) async fn ask_to_stop(world: &World, ordinal: i64) {
    let fields = json!({"id": format!("stop:{ordinal}"), "message": "Stopping"});
    world
        .item("a", ordinal, "run_interrupt_request", fields)
        .await;
}

/// The cause of the error that `command` ends with. The thread must stay as it was.
pub(in crate::orchestrator::message) async fn refusal(world: &World, command: &Value) -> String {
    let before = world.sequence("a").await;
    let refused = world.refused(command).await;
    assert_eq!(world.sequence("a").await, before);
    assert_eq!(refused.tag(), "OrchestratorDispatchError");
    refused.cause().unwrap().to_string()
}

/// The run that `message:<id>` waits in or was sent with.
pub(in crate::orchestrator::message) async fn run_of(world: &World, id: &str) -> Value {
    let projection = world.projection("a").await;
    let message_id = format!("message:{id}");
    let mut runs = list(&projection, "runs").iter();
    let run = runs.rfind(|run| run["userMessageId"] == message_id.as_str());
    run.unwrap_or_else(|| panic!("{message_id} has no run"))
        .clone()
}

/// The messages of the queued runs, in the order the runs start.
pub(in crate::orchestrator::message) async fn queued_messages(world: &World) -> Vec<String> {
    let projection = world.projection("a").await;
    let mut queued: Vec<&Value> = list(&projection, "runs")
        .iter()
        .filter(|run| run["status"] == "queued")
        .collect();
    queued.sort_by_key(|run| number(run, "queuePosition"));
    queued
        .iter()
        .map(|run| required(run, "userMessageId").to_owned())
        .collect()
}

/// `fields` of a message that the `source` sends on its own.
pub(in crate::orchestrator::message) fn agent(source: &str, fields: Value) -> Value {
    spread(
        &json!({"createdBy": "agent", "creationSource": source}),
        fields,
    )
}

#[tokio::test]
async fn keeps_a_linked_environments_sender_on_started_and_queued_messages() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    let linked_sender = json!({
        "environmentId": "environment-linked",
        "threadId": "linked-sending-agent",
        "title": "Linked sending agent",
    });
    let fields = agent("mcp", json!({"linkedSender": linked_sender}));
    let started = message("a", "started", fields.clone());
    world.dispatch(&started).await.unwrap();
    world.dispatch(&queue("a", "queued", fields)).await.unwrap();

    let projection = world.projection("a").await;
    for id in ["message:started", "message:queued"] {
        let message = find(list(&projection, "messages"), Some(id)).unwrap();
        assert_eq!(message["linkedSender"], linked_sender);
        assert_eq!(message.get("senderThreadId"), None);
    }
    let items = list(&projection, "turnItems");
    let prompt = items.iter().find(|item| item["type"] == "user_message");
    assert_eq!(prompt.unwrap()["linkedSender"], linked_sender);
    assert_eq!(run_of(&world, "queued").await["status"], "queued");
}

/// The part of the TypeScript case before the queue runs.
#[tokio::test]
async fn keeps_a_model_picked_ahead_of_a_queued_agent_message_that_names_none() {
    let world = busy(codex()).await;
    let picked = json!({"instanceId": "codex", "model": "gpt-5.5"});
    let pick = queue("a", "picked", json!({"modelSelection": picked}));
    world.dispatch(&pick).await.unwrap();
    let from_an_agent = queue("a", "agent", agent("mcp", json!({})));
    world.dispatch(&from_an_agent).await.unwrap();

    assert_eq!(run_of(&world, "agent").await["modelSelection"], picked);
    assert_eq!(world.thread("a").await["modelSelection"], codex());
    let projection = world.projection("a").await;
    let follows = |id: &str| {
        let message = find(list(&projection, "messages"), Some(id)).unwrap();
        message.get("followsThreadSelection").cloned()
    };
    assert_eq!(follows("message:picked"), None);
    assert_eq!(follows("message:agent"), Some(json!(true)));
}

#[tokio::test]
async fn keeps_a_buffered_provider_wake_on_its_own_provider_behind_a_queued_pick() {
    let world = busy(codex()).await;
    let picked = json!({"instanceId": "codex_alternate", "model": "gpt-5.4"});
    let pick = queue("a", "picked", json!({"modelSelection": picked}));
    world.dispatch(&pick).await.unwrap();
    let notification = json!({
        "source": {"kind": "background_task"},
        "outcome": "updated",
        "summary": "Background activity updated",
    });
    let wake = agent("provider", json!({"notification": notification}));
    world.dispatch(&queue("a", "wake", wake)).await.unwrap();

    let (active, wake) = (run_of(&world, "1").await, run_of(&world, "wake").await);
    assert_eq!(wake["modelSelection"], codex());
    assert_eq!(wake["providerThreadId"], active["providerThreadId"]);
    let picked = run_of(&world, "picked").await;
    assert_ne!(picked["providerThreadId"], active["providerThreadId"]);
}

#[tokio::test]
async fn checks_a_queued_goal_pause_against_the_model_picked_ahead_of_it() {
    let world = busy(claude()).await;
    let pick = queue("a", "picked", json!({"modelSelection": codex()}));
    world.dispatch(&pick).await.unwrap();
    // It runs after the pick, on a provider that can pause goals.
    let pause = agent("mcp", json!({"text": "/goal pause"}));
    world.dispatch(&queue("a", "pause", pause)).await.unwrap();
    // A resume stops the active run and starts before the pick, so the thread's Claude instance
    // still refuses it.
    let resume = json!({"text": "/goal resume", "deliveryIntent": "auto"});
    let resume = queue("a", "resume", agent("mcp", resume));
    assert_eq!(
        refusal(&world, &resume).await,
        "Claude goals cannot be paused or resumed. Send /goal clear to remove the goal."
    );
    assert_eq!(run_of(&world, "pause").await["modelSelection"], codex());
}

/// The part of the TypeScript case before the thread moves to another model.
#[tokio::test]
async fn starts_a_queued_scheduled_delivery_that_pinned_a_model_on_its_pin_after_the_thread_moved()
{
    let world = busy(codex()).await;
    let pinned = json!({"instanceId": "codex", "model": "gpt-5.5"});
    let fields = json!({"scheduledTaskId": "task", "modelSelection": pinned});
    let scheduled = queue("a", "scheduled", fields);
    world.dispatch(&scheduled).await.unwrap();
    let queued = run_of(&world, "scheduled").await;
    assert_eq!(queued["status"], "queued");
    assert_eq!(queued["modelSelection"], pinned);
    let projection = world.projection("a").await;
    let message = find(list(&projection, "messages"), Some("message:scheduled")).unwrap();
    assert_eq!(message["scheduledTaskId"], "task");
    assert_eq!(message.get("followsThreadSelection"), None);
}

/// The part of the TypeScript case before the thread switches provider.
#[tokio::test]
async fn starts_a_fresh_scheduled_delivery_on_a_new_provider_thread_after_a_provider_switch() {
    let world = busy(codex()).await;
    let fields = json!({"scheduledTaskId": "task", "freshContext": true});
    let scheduled = queue("a", "scheduled", fields);
    world.dispatch(&scheduled).await.unwrap();
    let queued = run_of(&world, "scheduled").await;
    assert_eq!(queued["freshContext"], true);
    // The queue reserved an unused provider thread on the original instance.
    let projection = world.projection("a").await;
    let provider_threads = list(&projection, "providerThreads");
    let reserved = find(provider_threads, text(&queued, "providerThreadId")).unwrap();
    assert_eq!(reserved["providerInstanceId"], "codex");
    assert!(reserved["firstRunOrdinal"].is_null());
    assert!(reserved["nativeThreadRef"].is_null());
    assert_ne!(
        reserved["id"],
        run_of(&world, "1").await["providerThreadId"]
    );
}

/// The part of the TypeScript case before the queue runs. A stored hold stands in for the restart
/// that holds the queue there.
#[tokio::test]
async fn starts_a_provider_wake_queued_beside_a_held_queue() {
    let world = busy(codex()).await;
    world
        .dispatch(&queue("a", "held", json!({})))
        .await
        .unwrap();
    change_run(&world, 2, json!({"queueHeld": true})).await;
    let wake = queue("a", "wake", agent("provider", json!({})));
    world.dispatch(&wake).await.unwrap();
    let continuation = queue("a", "continuation", agent("server", json!({})));
    world.dispatch(&continuation).await.unwrap();

    assert_eq!(run_of(&world, "held").await["queueHeld"], true);
    assert_eq!(run_of(&world, "wake").await.get("queueHeld"), None);
    assert_eq!(run_of(&world, "continuation").await["queueHeld"], true);

    // Stop holds a wake that arrives before the active run settles.
    ask_to_stop(&world, 1).await;
    let late = queue("a", "late", agent("provider", json!({})));
    world.dispatch(&late).await.unwrap();
    assert_eq!(run_of(&world, "late").await["queueHeld"], true);
}

/// The case where the worktree failed, without the race of its run end.
#[tokio::test]
async fn starts_the_queue_before_a_send_that_arrives_as_the_active_run_ends_worktree_failed() {
    let world = busy(codex()).await;
    let ended = json!({
        "status": "failed",
        "workspacePreparation": {"type": "worktree", "baseRef": "main"},
        "startedAt": null,
        "completedAt": world.iso(),
    });
    change_run(&world, 1, ended).await;
    let newer = queue("a", "newer", agent("server", json!({})));
    world.dispatch(&newer).await.unwrap();

    // Without a worktree it stays held instead of running in the project checkout.
    let newer = run_of(&world, "newer").await;
    assert_eq!(newer["status"], "queued");
    assert_eq!(newer["queueHeld"], true);
    let projection = world.projection("a").await;
    let node = find(list(&projection, "nodes"), text(&newer, "rootNodeId")).unwrap();
    assert!(node["checkpointScopeId"].is_null());
}

/// The part of the TypeScript case before the queued message is edited.
#[tokio::test]
async fn turns_down_a_provider_command_asked_for_a_result() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    let output_schema = json!({"type": "object"});
    let fields = json!({"text": "/goal Review the changes", "outputSchema": output_schema});
    let cause = refusal(&world, &message("a", "goal", fields)).await;
    assert!(cause.contains("cannot be asked for a result"), "{cause}");
    assert_eq!(world.projection("a").await["runs"], json!([]));

    world.dispatch(&message("a", "1", json!({}))).await.unwrap();
    let asked = queue("a", "asked", json!({"outputSchema": output_schema}));
    world.dispatch(&asked).await.unwrap();
    assert_eq!(run_of(&world, "asked").await["outputSchema"], output_schema);
}

/// Steers `message:<id>` of the user into run 1.
pub(in crate::orchestrator::message) async fn steered(world: &World, id: &str, fields: Value) {
    let mode = json!({
        "dispatchMode": {"type": "steer_active", "targetRunId": "run:thread:a:ordinal:1"},
    });
    let steer = message("a", id, spread(&mode, fields));
    world.dispatch(&steer).await.unwrap();
}

/// What the effect worker sends when the turn declined the steer `message:<id>`.
pub(in crate::orchestrator::message) async fn declined(world: &World, id: &str) -> Value {
    let effect = &world.effects(&format!("send:{id}")).await[0];
    let request = json!(effect.request);
    let fields = json!({
        "commandId": format!("command:steer-follow-up:{}", effect.id),
        "steerFollowUpOfRunId": "run:thread:a:ordinal:1",
        "steerFollowUpAfterRunOrdinal": request["steerFollowUpAfterRunOrdinal"],
        "modelSelection": request["modelSelection"],
    });
    queue("a", id, fields)
}

#[tokio::test]
async fn persists_a_declined_steer_without_blocking_the_worker_queued_model() {
    let world = working(codex()).await;
    let ahead = queue("a", "queued-model", json!({}));
    world.dispatch(&ahead).await.unwrap();
    steered(&world, "steer-earlier", json!({})).await;
    let steer_selection = json!({"instanceId": "codex", "model": "steer-model"});
    let picks = json!({"modelSelection": steer_selection});
    steered(&world, "declined", picks).await;
    let queued = queue("a", "queued-later", json!({}));
    world.dispatch(&queued).await.unwrap();
    steered(&world, "steer-later", json!({})).await;
    let queued = queue("a", "queued-last", json!({}));
    world.dispatch(&queued).await.unwrap();
    let follow_up = declined(&world, "declined").await;
    let result = world.dispatch(&follow_up).await.unwrap();

    let queued = run_of(&world, "declined").await;
    assert_eq!(queued["status"], "queued");
    assert_eq!(queued["modelSelection"], steer_selection);
    let expected = [
        "message:queued-model",
        "message:declined",
        "message:queued-later",
        "message:queued-last",
    ];
    assert_eq!(queued_messages(&world).await, expected);
    assert_eq!(
        World::event_types(&result),
        [
            "run.created",
            "run.updated",
            "run.updated",
            "run-attempt.created",
            "node.updated",
            "checkpoint-scope.created",
            "message.updated",
            "turn-item.updated",
        ]
    );
    let projection = world.projection("a").await;
    let mut items = list(&projection, "turnItems").iter();
    let item = items.find(|item| item["messageId"] == "message:declined");
    let item = item.unwrap();
    assert_eq!(item["runId"], queued["id"]);
    assert_eq!(item["inputIntent"], "queued_turn");
    assert_eq!(item["status"], "pending");

    // The other steers go between the messages sent before and after them, whichever the worker
    // hears about first.
    for id in ["steer-later", "steer-earlier"] {
        let follow_up = declined(&world, id).await;
        world.dispatch(&follow_up).await.unwrap();
    }
    let expected = [
        "message:queued-model",
        "message:steer-earlier",
        "message:declined",
        "message:queued-later",
        "message:steer-later",
        "message:queued-last",
    ];
    assert_eq!(queued_messages(&world).await, expected);
}

/// The TypeScript cases `complete`, `two-steers` and `stop-after-decline`.
#[tokio::test]
async fn persists_a_declined_steer_without_blocking_the_worker() {
    for stops in [false, true] {
        let world = working(codex()).await;
        for id in ["declined", "second"] {
            steered(&world, id, json!({})).await;
        }
        for id in ["declined", "second"] {
            let follow_up = declined(&world, id).await;
            world.dispatch(&follow_up).await.unwrap();
        }
        assert_eq!(
            queued_messages(&world).await,
            ["message:declined", "message:second"]
        );
        if stops {
            let run = json!({"runId": "run:thread:a:ordinal:1", "holdQueue": true});
            let stop = on("a", "run.interrupt", run);
            world.dispatch(&stop).await.unwrap();
            world.ended("a", 1, "interrupted").await;
            for id in ["declined", "second"] {
                let run = run_of(&world, id).await;
                assert_eq!(run["status"], "queued", "{id}");
                assert_eq!(run["queueHeld"], true, "{id}");
            }
            continue;
        }
        world.ended("a", 1, "completed").await;
        assert_eq!(run_of(&world, "declined").await["status"], "starting");
        assert_eq!(queued_messages(&world).await, ["message:second"]);
    }
}

#[tokio::test]
async fn queues_a_delegated_completion_wake_whose_steer_the_provider_declined() {
    let world = working(codex()).await;
    let run = world.run("a", 1).await;
    let task = ("task:declined-wake", "claimed", "always");
    world
        .delegated(&run, &["task:declined-wake"], &[task])
        .await;
    let fields = json!({
        "createdBy": "agent",
        "creationSource": "server",
        "delegatedCompletion": {
            "parentRunId": run["id"],
            "generation": 1,
            "taskIds": ["task:declined-wake"],
        },
    });
    let wake = queue("a", "delivery", fields.clone());
    world.dispatch(&wake).await.unwrap();
    let effects = world.effects("send:delivery").await;
    assert_eq!(json!(effects[0].request)["type"], "provider-turn.steer");
    let of_run = json!({"modelSelection": run["modelSelection"]});
    let follow_up = spread(&declined(&world, "delivery").await, spread(&fields, of_run));
    world.dispatch(&follow_up).await.unwrap();
    assert_eq!(run_of(&world, "delivery").await["status"], "queued");
    world.ended("a", 1, "completed").await;
    world.resume().await;
    assert_eq!(
        world.queue_of("a").await,
        ["1 completed", "delivery starting"]
    );
}

#[tokio::test]
async fn a_declined_steer_of_a_cancelled_run_waits_for_a_person() {
    let world = working(codex()).await;
    steered(&world, "declined", json!({})).await;
    world.ended("a", 1, "cancelled").await;
    let follow_up = declined(&world, "declined").await;
    world.dispatch(&follow_up).await.unwrap();
    let queued = run_of(&world, "declined").await;
    assert_eq!(queued["status"], "queued");
    assert_eq!(queued["queueHeld"], true);
}

#[tokio::test]
async fn refuses_to_queue_while_a_merge_back_waits() {
    let world = busy(codex()).await;
    let now = world.iso();
    let transfer = json!({
        "id": "merge",
        "type": "merge_back",
        "sourceThreadId": "b",
        "targetThreadId": "a",
        "sourcePoint": {"threadId": "b", "runId": "run:thread:b:ordinal:1"},
        "basePoint": {"threadId": "a"},
        "sourceProviderInstanceId": "codex",
        "targetProviderInstanceId": "codex",
        "targetRunId": null,
        "status": "pending",
        "resolution": null,
        "createdBy": "user",
        "error": null,
        "createdAt": now,
        "updatedAt": now,
        "consumedAt": null,
    });
    let created = json!({"type": "context-transfer.created", "threadId": "a", "payload": transfer});
    world.write(vec![created]).await;
    assert_eq!(
        refusal(&world, &queue("a", "2", json!({}))).await,
        "Thread a has a pending merge-back transfer; queued merge-back consumption is not implemented yet."
    );
}

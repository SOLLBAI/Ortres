#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use super::SteerIntoRun;
use crate::orchestrator::message::handoff::tests::with_shared_home;
use crate::orchestrator::prelude::*;
use crate::orchestrator::world::{World, claude, codex, create, message, on, queue};

const RUN: &str = "run:thread:a:ordinal:1";

/// Starts thread `a` on `model_selection`, with a run whose turn the provider works on.
async fn start(world: &World, model_selection: Value) {
    let fields = json!({"modelSelection": model_selection});
    world.dispatch(&create("a", fields)).await.unwrap();
    world.dispatch(&message("a", "1", json!({}))).await.unwrap();
    world.attached("a", 1, json!({})).await;
    world.running("a", 1).await;
}

async fn working(model_selection: Value) -> World {
    let world = World::new().await;
    start(&world, model_selection).await;
    world
}

fn steer(id: &str, fields: Value) -> Value {
    let mode = json!({"dispatchMode": {"type": "steer_active", "targetRunId": RUN}});
    message("a", id, spread(&mode, fields))
}

fn restart(id: &str, fields: Value) -> Value {
    let mode = json!({"dispatchMode": {"type": "restart_active", "targetRunId": RUN}});
    message("a", id, spread(&mode, fields))
}

/// The requests to the outbox of a command, in its order.
async fn requests(world: &World, command_id: &str) -> Vec<Value> {
    let effects = world.effects(command_id).await.into_iter();
    effects.map(|effect| json!(effect.request)).collect()
}

async fn item_of(world: &World, message_id: &str) -> Value {
    let projection = world.projection("a").await;
    let mut items = list(&projection, "turnItems").iter();
    let item = items.find(|item| item["messageId"] == message_id);
    item.unwrap().clone()
}

async fn message_of(world: &World, message_id: &str) -> Value {
    world.row("a", "messages", &json!(message_id)).await
}

/// The cause of a refused command, which gets an id of its own and must store nothing.
async fn refusal(world: &World, command: &Value) -> String {
    let id = json!({"commandId": format!("refused:{}", world.clock_millis())});
    let command = &spread(command, id);
    let before = world.projection("a").await;
    let sequence = world.sequence("a").await;
    let refused = world.refused(command).await;
    assert_eq!(world.sequence("a").await, sequence);
    assert_eq!(world.projection("a").await, before);
    assert_eq!(requests(world, command_id(command)).await, [json!(null); 0]);
    refused.cause().unwrap().to_string()
}

#[tokio::test]
async fn a_steer_joins_the_running_turn() {
    let world = working(codex()).await;
    world
        .dispatch(&queue("a", "queued", json!({})))
        .await
        .unwrap();
    let before = world.projection("a").await;
    let sent = steer("steer", json!({"modelSelection": codex()}));
    let result = world.dispatch(&sent).await.unwrap();
    assert_eq!(
        World::event_types(&result),
        ["message.updated", "turn-item.updated"]
    );
    let after = world.projection("a").await;
    for records in ["thread", "runs", "attempts", "nodes", "providerThreads"] {
        if records == "thread" {
            assert_eq!(after["thread"]["modelSelection"], codex());
        } else {
            assert_eq!(after[records], before[records], "{records}");
        }
    }

    let run = world.run("a", 1).await;
    let told = message_of(&world, "message:steer").await;
    assert_eq!(told["runId"], RUN);
    assert_eq!(told["nodeId"], run["rootNodeId"]);
    let item = item_of(&world, "message:steer").await;
    for (field, expected) in [
        ("inputIntent", json!("steer")),
        ("status", json!("completed")),
        ("runId", json!(RUN)),
        ("nodeId", run["rootNodeId"].clone()),
        ("providerThreadId", run["providerThreadId"].clone()),
        ("providerTurnId", json!("turn:a:1")),
    ] {
        assert_eq!(item[field], expected, "{field}");
    }
    let items = list(&before, "turnItems").iter();
    let last_ordinal = items.map(|item| number(item, "ordinal")).max().unwrap();
    assert!(number(&item, "ordinal") > last_ordinal);

    let provider_thread = &after["providerThreads"][0];
    assert_eq!(
        requests(&world, "send:steer").await,
        [json!({
            "type": "provider-turn.steer",
            "providerSessionId": provider_thread["providerSessionId"],
            "providerThreadId": provider_thread["id"],
            "providerTurnId": "turn:a:1",
            "messageId": "message:steer",
            "modelSelection": codex(),
            // A steer that misses its turn runs behind the message that already waits.
            "steerFollowUpAfterRunOrdinal": 2,
        })]
    );
    assert_eq!(
        world.queue_of("a").await,
        ["1 running", "queued queued"],
        "the steer is told once, and no run starts for it"
    );
}

#[tokio::test]
async fn resolves_delivery_intent_against_the_active_run_and_starts_after_it_completes() {
    let world = working(codex()).await;
    let auto = json!({"deliveryIntent": "auto"});
    world
        .dispatch(&message("a", "auto", auto.clone()))
        .await
        .unwrap();
    assert_eq!(message_of(&world, "message:auto").await["runId"], RUN);
    let requests = requests(&world, "send:auto").await;
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["type"], "provider-turn.steer");
    assert_eq!(requests[0]["steerFollowUpAfterRunOrdinal"], 1);
    world.ended("a", 1, "completed").await;
    world.dispatch(&message("a", "next", auto)).await.unwrap();
    assert_eq!(world.queue_of("a").await, ["1 completed", "next starting"]);
}

#[tokio::test]
async fn steers_a_changed_turn_scoped_selection_into_a_running_turn_the_provider_could_restart() {
    let world = working(codex()).await;
    let changed = json!({"instanceId": "codex", "model": "gpt-5.4", "options": [{"id": "fastMode", "value": true}]});
    let sent = steer("changed", json!({"modelSelection": changed}));
    let result = world.dispatch(&sent).await.unwrap();
    assert_eq!(
        World::event_types(&result),
        [
            "thread.model-selection-updated",
            "message.updated",
            "turn-item.updated",
        ]
    );
    let run = world.run("a", 1).await;
    assert_eq!(
        run["modelSelection"],
        codex(),
        "it applies on the next turn"
    );
    assert_eq!(run["status"], "running");
    assert_eq!(world.thread("a").await["modelSelection"], changed);
    assert_eq!(
        requests(&world, "send:changed").await[0]["modelSelection"],
        changed
    );
    assert!(item_of(&world, "message:changed").await["modelSwitch"].is_null());

    // The thread was moved to another provider, and the steer goes on with that of the turn.
    let elsewhere = json!({"modelSelection": claude(), "providerInstanceId": "claude"});
    world.set_thread("a", elsewhere).await;
    let back = steer("back", json!({"modelSelection": codex()}));
    let result = world.dispatch(&back).await.unwrap();
    assert_eq!(World::event_types(&result)[0], "thread.provider-switched");
    let thread = world.thread("a").await;
    assert_eq!(thread["providerInstanceId"], "codex");
    assert_eq!(thread["modelSelection"], codex());
    assert_eq!(list(&world.projection("a").await, "attempts").len(), 1);
}

#[tokio::test]
async fn refuses_a_limited_callers_steer_into_a_turn_started_before_its_thread_was_lowered() {
    let limit = json!({"runtimeMode": "approval-required", "interactionMode": "default"});
    let world = working(codex()).await;
    let lower = on(
        "a",
        "thread.runtime-mode.set",
        json!({"runtimeMode": "approval-required"}),
    );
    world.dispatch(&lower).await.unwrap();
    let sequence = world.sequence("a").await;
    let above = world
        .dispatch_limited(&limit, &steer("above", json!({})))
        .await;
    assert_eq!(
        above.unwrap_err().tag(),
        "OrchestratorThreadAboveModeLimitError"
    );
    assert_eq!(world.sequence("a").await, sequence);
    world.dispatch(&steer("own", json!({}))).await.unwrap();

    let projection = world.projection("a").await;
    let started = spread(&projection["attempts"][0], json!({"startedModes": limit}));
    let event = json!({
        "type": "run-attempt.updated",
        "threadId": "a",
        "runId": RUN,
        "payload": started,
    });
    world.write(vec![event]).await;
    let within = world
        .dispatch_limited(&limit, &steer("within", json!({})))
        .await;
    within.unwrap();
    assert_eq!(message_of(&world, "message:within").await["runId"], RUN);
}

/// The user's Stop has not reached the provider yet, so the run still reads as running.
#[tokio::test]
async fn refuses_a_steer_after_stop() {
    for provider_turn_ready in [false, true] {
        let world = working(codex()).await;
        let stop = on("a", "run.interrupt", json!({"runId": RUN}));
        world.dispatch(&stop).await.unwrap();
        let turn = world.row("a", "providerTurns", &json!("turn:a:1")).await;
        let store = async |status: &str| {
            let payload = spread(&turn, json!({"status": status}));
            let event =
                json!({"type": "provider-turn.updated", "threadId": "a", "payload": payload});
            world.write(vec![event]).await;
        };
        if !provider_turn_ready {
            store("pending").await;
        }
        let cause = refusal(&world, &steer("steer", json!({}))).await;
        assert!(
            cause.contains("is stopping and cannot be steered"),
            "{cause}"
        );
        store("running").await;
        world
            .dispatch(&restart("restart", json!({})))
            .await
            .unwrap();
        // It does not undo the stop: it runs once the stopped run has ended.
        assert_eq!(world.queue_of("a").await, ["1 running", "restart queued"]);
        world.ended("a", 1, "interrupted").await;
        assert_eq!(
            world.queue_of("a").await,
            ["1 interrupted", "restart starting"]
        );
    }
}

#[tokio::test]
async fn rejects_expanded_steering_input_before_commit() {
    let world = working(codex()).await;
    let long = "x".repeat(120_001);
    for sent in [
        steer("long", json!({"text": long})),
        restart("long", json!({"text": long})),
    ] {
        let cause = refusal(&world, &sent).await;
        assert_eq!(
            cause,
            "Message exceeds 120,000 characters after expanding quotes. Shorten it and try again."
        );
    }
}

/// The records of thread `a`, as a message is judged against them.
async fn records(world: &World) -> ThreadRecords {
    let (orchestrator, events) = (&world.orchestrator.orchestrator, Vec::new());
    let read = orchestrator.get_projection_with_pending_events("a", &events, None);
    read.await.unwrap()
}

/// Steers `command` into run 1, without the checks a message passes before. Answers what it stores
/// and asks for. `sent` has the message's `text` and `modelSelection`.
async fn steer_into_run(
    world: &World,
    records: &ThreadRecords,
    command: &Value,
    sent: &Value,
    force_restart: bool,
) -> Dispatched<(Events, Effects)> {
    let (mut events, mut effects) = (Vec::new(), Vec::new());
    let input = SteerIntoRun {
        command,
        events: &mut events,
        effects: &mut effects,
        projection: records,
        model_selection: &sent["modelSelection"],
        target_run_id: text(sent, "targetRunId").unwrap_or(RUN),
        message_id: "message:direct",
        text: required(sent, "text"),
        attachments: &[],
        context: None,
        created_by: "user",
        creation_source: "web",
        scheduled_task_id: None,
        sender_thread_id: None,
        linked_sender: None,
        idle_compaction: None,
        delegated_completion: None,
        notification: None,
        force_restart,
    };
    let orchestrator = &world.orchestrator.orchestrator;
    orchestrator.dispatch_steer_into_run(input).await?;
    Ok((events, effects))
}

/// The TypeScript case `keeps native maintenance commands out of steering and restart messages`,
/// with the runs that a steer cannot join.
#[tokio::test]
async fn names_why_a_run_takes_no_message() {
    type Change = fn(&mut ThreadRecords);
    let world = working(codex()).await;
    let command = steer("direct", json!({}));
    let unchanged: Change = |_| {};
    let separate_turn = "must run as a separate turn. Queue it or wait";
    for (sent, change, restarts, expected) in [
        (
            json!({"targetRunId": "run:gone"}),
            unchanged,
            true,
            "Target run run:gone was not found.",
        ),
        (
            json!({"text": " /COMPACT "}),
            unchanged,
            true,
            separate_turn,
        ),
        (json!({"text": "/logout"}), unchanged, true, separate_turn),
        (
            json!({"text": "/goal ship it"}),
            unchanged,
            true,
            separate_turn,
        ),
        (json!({"text": "/review"}), unchanged, false, separate_turn),
        (
            json!({}),
            |records| records.messages[0]["text"] = json!(" /Compact"),
            true,
            "Wait for context compaction to finish before steering the thread.",
        ),
        (
            json!({}),
            |records| records.messages[0]["text"] = json!("/logout"),
            true,
            "Wait for sign-out to finish before steering the thread.",
        ),
        (
            json!({}),
            |records| records.runs[0]["rootNodeId"] = Value::Null,
            true,
            "Target run run:thread:a:ordinal:1 has no root node.",
        ),
        (
            json!({}),
            |records| records.runs[0]["status"] = json!("starting"),
            true,
            "Target run run:thread:a:ordinal:1 is starting and cannot be steered.",
        ),
        (
            json!({}),
            |records| records.runs[0]["providerThreadId"] = Value::Null,
            true,
            "Provider thread null has no active provider session for steering.",
        ),
        (
            json!({}),
            |records| records.provider_threads[0]["providerSessionId"] = Value::Null,
            true,
            "has no active provider session for steering.",
        ),
        (
            json!({}),
            |records| records.provider_turns[0]["status"] = json!("completed"),
            true,
            "No running provider turn found for active run run:thread:a:ordinal:1.",
        ),
        (
            json!({}),
            |records| records.provider_threads[0]["providerSessionId"] = json!("session:gone"),
            true,
            "Provider session session:gone is not active.",
        ),
    ] {
        let mut records = records(&world).await;
        change(&mut records);
        let sent = spread(&json!({"text": "Go on", "modelSelection": codex()}), sent);
        for force_restart in [false, true] {
            let steered = steer_into_run(&world, &records, &command, &sent, force_restart).await;
            if force_restart && !restarts {
                assert_eq!(steered.unwrap().1.len(), 1, "a restart gives up the turn");
                continue;
            }
            let error = steered.unwrap_err();
            assert_eq!(error.tag(), "OrchestratorDispatchError");
            let cause = error.cause().unwrap().to_string();
            assert!(cause.contains(expected), "{expected}: {cause}");
        }
    }
}

#[tokio::test]
async fn a_restart_starts_the_run_over_with_the_new_message() {
    let world = working(codex()).await;
    world
        .dispatch(&queue("a", "queued", json!({})))
        .await
        .unwrap();
    let before = world.projection("a").await;
    let run = world.run("a", 1).await;
    // An explicit restart gives up the turn, so it takes a command too.
    let sent = restart("restart", json!({"text": "/context"}));
    world.dispatch(&sent).await.unwrap();

    let after = world.projection("a").await;
    let restarted = world.run("a", 1).await;
    for field in [
        "id",
        "startedAt",
        "requestedAt",
        "modelSelection",
        "providerThreadId",
    ] {
        assert_eq!(restarted[field], run[field], "{field}");
    }
    assert_eq!(restarted["status"], "starting");
    assert_eq!(restarted["userMessageId"], "message:restart");
    assert_eq!(
        world.queue_of("a").await,
        ["restart starting", "queued queued"]
    );
    let mut attempts = list(&after, "attempts").iter();
    let attempts: Vec<&Value> = attempts
        .by_ref()
        .filter(|attempt| attempt["runId"] == RUN)
        .collect();
    let [replaced, next] = attempts[..] else {
        panic!("two attempts: {attempts:?}");
    };
    assert_eq!(replaced["id"], run["activeAttemptId"]);
    assert_eq!(replaced["status"], "superseded");
    assert!(!replaced["completedAt"].is_null());
    assert_eq!(next["id"], restarted["activeAttemptId"]);
    assert_eq!(next["attemptOrdinal"], 2);
    assert_eq!(next["reason"], "steering_restart");
    assert_eq!(next["status"], "pending");
    let node = |id: &Value| find(list(&after, "nodes"), id.as_str()).unwrap();
    assert_eq!(node(&run["rootNodeId"])["status"], "interrupted");
    assert_eq!(node(&restarted["rootNodeId"])["status"], "pending");
    assert_eq!(after["providerThreads"], before["providerThreads"]);
    assert_eq!(after["thread"]["modelSelection"], codex());

    let item = item_of(&world, "message:restart").await;
    assert_eq!(item["nodeId"], restarted["rootNodeId"]);
    assert_eq!(item["inputIntent"], "steer");
    assert!(item["providerTurnId"].is_null());
    assert!(item["modelSwitch"].is_null());
    assert_eq!(message_of(&world, "message:1").await["runId"], RUN);
    let provider_thread = &after["providerThreads"][0];
    assert_eq!(
        requests(&world, "send:restart").await,
        [json!({
            "type": "provider-turn.restart",
            "providerSessionId": provider_thread["providerSessionId"],
            "providerThreadId": provider_thread["id"],
            "providerTurnId": "turn:a:1",
            "interruptedAttemptId": run["activeAttemptId"],
            "runId": RUN,
        })]
    );

    // Until the next turn runs, a message waits instead of joining the turn that is stopping.
    world.dispatch(&steer("early", json!({}))).await.unwrap();
    let early = world.run_of("a", "early").await;
    assert_eq!(early["status"], "queued");
    assert_eq!(early["steerWhenReadyRunId"], RUN);
}

/// A model that the running session cannot take needs a new session on the same conversation.
#[tokio::test]
async fn a_model_that_needs_a_new_session_restarts_the_turn() {
    let selection = json!({"instanceId": "codex", "model": "restart-model"});
    for send in [steer, restart] {
        let world = working(codex()).await;
        let before = world.projection("a").await;
        let sent = send("switch", json!({"modelSelection": selection}));
        world.dispatch(&sent).await.unwrap();
        let after = world.projection("a").await;
        assert_eq!(list(&after, "runs").len(), 1);
        assert_eq!(after["runs"][0]["modelSelection"], selection);
        assert_eq!(after["thread"]["modelSelection"], selection);
        assert_eq!(list(&after, "attempts").len(), 2);
        assert_eq!(
            item_of(&world, "message:switch").await["modelSwitch"],
            json!({"from": codex(), "to": selection})
        );
        let [provider_thread] = list(&after, "providerThreads") else {
            panic!("one provider thread");
        };
        let old_thread = &before["providerThreads"][0];
        for field in ["id", "nativeThreadRef"] {
            assert_eq!(provider_thread[field], old_thread[field], "{field}");
        }
        assert_eq!(provider_thread["status"], "not_loaded");
        let session_id = &provider_thread["providerSessionId"];
        assert_ne!(*session_id, old_thread["providerSessionId"]);
        let request = &requests(&world, "send:switch").await[0];
        assert_eq!(request["type"], "provider-turn.restart");
        assert_eq!(
            request["providerSessionId"],
            old_thread["providerSessionId"]
        );
        assert_eq!(
            request["sessionTransition"],
            json!({"type": "replace", "replacementProviderSessionId": session_id})
        );
        assert_eq!(after["contextHandoffs"], json!([]));
        let shows_a_stop = list(&after, "turnItems").iter().any(|item| {
            matches!(
                text(item, "type"),
                Some("run_interrupt_request" | "run_interrupt_result")
            )
        });
        assert!(!shows_a_stop, "a restart is not a Stop");
    }
}

/// The TypeScript modes `active` and `active-separate-home`, up to the start of the turn.
#[tokio::test]
async fn preserves_native_history_only_for_compatible_account_switches() {
    let alternate = json!({"instanceId": "codex_alternate", "model": "gpt-5.4"});
    for shared_home in [true, false] {
        let world = if shared_home {
            with_shared_home().await
        } else {
            World::new().await
        };
        start(&world, codex()).await;
        let before = world.projection("a").await;
        let original = &before["providerThreads"][0];
        let sent = restart("2", json!({"modelSelection": alternate}));
        world.dispatch(&sent).await.unwrap();

        let after = world.projection("a").await;
        let run = &after["runs"][0];
        assert_eq!(list(&after, "runs").len(), 1);
        assert_eq!(run["providerInstanceId"], "codex_alternate");
        assert_eq!(after["thread"]["providerInstanceId"], "codex_alternate");
        assert_eq!(
            after["attempts"][1]["providerInstanceId"],
            "codex_alternate"
        );
        let provider_threads = list(&after, "providerThreads");
        let target = find(provider_threads, text(run, "providerThreadId")).unwrap();
        assert_eq!(target["providerInstanceId"], "codex_alternate");
        assert_ne!(target["providerSessionId"], original["providerSessionId"]);
        let request = &requests(&world, "send:2").await[0];
        assert_eq!(request["providerThreadId"], original["id"]);
        assert_eq!(request["providerSessionId"], original["providerSessionId"]);
        if shared_home {
            assert_eq!(target["id"], original["id"]);
            assert_eq!(target["nativeThreadRef"], original["nativeThreadRef"]);
            assert_eq!(request["sessionTransition"]["type"], "replace");
            assert_eq!(after["contextHandoffs"], json!([]));
            assert_eq!(after["contextTransfers"], json!([]));
            assert!(run["contextHandoffId"].is_null());
            continue;
        }
        assert_ne!(target["id"], original["id"]);
        assert!(target["nativeThreadRef"].is_null());
        assert_eq!(request["sessionTransition"], json!({"type": "detach"}));
        let [handoff] = list(&after, "contextHandoffs") else {
            panic!("one handoff");
        };
        assert_eq!(run["contextHandoffId"], handoff["id"]);
        assert_eq!(target["handoffIds"], json!([handoff["id"]]));
        assert_eq!(handoff["fromProviderThreadIds"], json!([original["id"]]));
        assert_eq!(handoff["coveredRunOrdinals"], json!({"from": 1, "to": 1}));
        let [transfer] = list(&after, "contextTransfers") else {
            panic!("one transfer");
        };
        assert_eq!(transfer["type"], "provider_handoff");
        assert_eq!(transfer["status"], "consumed");
        assert_eq!(transfer["targetRunId"], RUN);
        assert_eq!(
            transfer["resolution"],
            json!({"strategy": "portable_context", "contextHandoffId": handoff["id"]})
        );
        let mut items = list(&after, "turnItems").iter();
        let divider = items.find(|item| item["type"] == "handoff").unwrap();
        assert_eq!(divider["contextHandoffId"], handoff["id"]);
        assert_eq!(divider["fromModelSelections"], json!([codex()]));
        assert_eq!(divider["fromProviderInstanceIds"], json!(["codex"]));
        assert_eq!(divider["toProviderInstanceId"], "codex_alternate");
        let sent = item_of(&world, "message:2").await;
        assert_eq!(number(&sent, "ordinal"), number(divider, "ordinal") + 1);
        // The handoff's own divider shows the switch.
        assert!(sent["modelSwitch"].is_null());
    }
}

/// A run that returns to a provider goes on in the conversation it has there.
#[tokio::test]
async fn a_restart_on_a_provider_of_an_earlier_run_reuses_its_conversation() {
    let alternate = json!({"instanceId": "codex_alternate", "model": "gpt-5.4"});
    let world = working(codex()).await;
    let first = world.ended("a", 1, "completed").await;
    let second = message("a", "2", json!({"modelSelection": alternate}));
    world.dispatch(&second).await.unwrap();
    world.attached("a", 2, json!({})).await;
    let run = world.running("a", 2).await;
    let known = world
        .row("a", "providerThreads", &first["providerThreadId"])
        .await;
    let back = json!({
        "modelSelection": codex(),
        "dispatchMode": {"type": "restart_active", "targetRunId": run["id"]},
    });
    world.dispatch(&message("a", "back", back)).await.unwrap();
    let after = world.projection("a").await;
    assert_eq!(list(&after, "providerThreads").len(), 2);
    let run = world.run("a", 2).await;
    assert_eq!(run["providerThreadId"], known["id"]);
    let target = world.row("a", "providerThreads", &known["id"]).await;
    assert_eq!(target["nativeThreadRef"], known["nativeThreadRef"]);
    assert_eq!(target["firstRunOrdinal"], known["firstRunOrdinal"]);
    assert_eq!(target["lastRunOrdinal"], 2);
    let handoff = world
        .row("a", "contextHandoffs", &run["contextHandoffId"])
        .await;
    assert_eq!(handoff["coveredRunOrdinals"], json!({"from": 1, "to": 2}));
    let handoff_ids = list(&target, "handoffIds");
    assert_eq!(handoff_ids.last(), Some(&handoff["id"]));
}

/// Claude can stop its turn but not restart it with new input.
#[tokio::test]
async fn restarts_by_stopping_the_running_turn_when_the_provider_cannot_interrupt_restart() {
    let world = working(claude()).await;
    world
        .dispatch(&queue("a", "queued", json!({})))
        .await
        .unwrap();
    world
        .dispatch(&restart("restart", json!({})))
        .await
        .unwrap();
    assert_eq!(list(&world.projection("a").await, "attempts").len(), 3);
    let requests = requests(&world, "send:restart").await;
    let types: Vec<&Value> = requests.iter().map(|request| &request["type"]).collect();
    assert_eq!(types, ["provider-turn.interrupt"]);
    world.ended("a", 1, "interrupted").await;
    assert_eq!(world.run_of("a", "restart").await["status"], "starting");
    assert_eq!(world.run_of("a", "queued").await["status"], "queued");
}

/// Stop ends the turn that a restart has not stopped yet, and the run with it.
#[tokio::test]
async fn stop_during_a_restart_interrupts_the_turn_the_restart_could_not_stop() {
    let world = working(codex()).await;
    world
        .dispatch(&restart("restart", json!({})))
        .await
        .unwrap();
    let stop = on("a", "run.interrupt", json!({"runId": RUN}));
    world.dispatch(&stop).await.unwrap();
    let requests = requests(&world, "run.interrupt:a").await;
    let turns: Vec<&Value> = requests
        .iter()
        .filter(|request| request["type"] == "provider-turn.interrupt")
        .map(|request| &request["providerTurnId"])
        .collect();
    assert_eq!(turns, ["turn:a:1"]);
}

/// Thread `a` with a run that tells the provider about the result of the task `first`, for run 1
/// that delegated it and `sibling`. Answers the run that delivers.
async fn delivering(world: &World, sibling: &str) -> Value {
    let parent = world.run("a", 1).await;
    let tasks = [
        ("first", "claimed", "always"),
        ("sibling", sibling, "always"),
    ];
    world.delegated(&parent, &["first"], &tasks).await;
    world.delivery(&parent, &["first"]).await;
    world.ended("a", 1, "completed").await;
    let run = world.run_of("a", "delivery").await;
    assert_eq!(run["status"], "starting");
    let ordinal = number(&run, "ordinal");
    world.attached("a", ordinal, json!({})).await;
    world.running("a", ordinal).await
}

/// Both rows of the TypeScript case.
#[tokio::test]
async fn settles_a_steered_completion_wake_whose_parent_run_is_before_the_last_compaction() {
    for intent_names_target in [false, true] {
        let world = working(codex()).await;
        let wake = delivering(&world, "acknowledged").await;
        let compaction = json!({"driver": "codex", "ordinal": 90_000_000});
        world
            .item("a", number(&wake, "ordinal"), "compaction", compaction)
            .await;
        let fields = if intent_names_target {
            json!({"deliveryIntent": "restart"})
        } else {
            json!({"dispatchMode": {"type": "restart_active", "targetRunId": wake["id"]}})
        };
        world.dispatch(&message("a", "logs", fields)).await.unwrap();
        assert_eq!(world.run_of("a", "logs").await["id"], wake["id"]);
        let task = world.row("a", "subagents", &json!("first")).await;
        assert_eq!(task["completionDelivery"]["state"], "delivered");
        let parent = world.run("a", 1).await;
        assert!(parent["delegatedCompletion"]["delivery"].is_null());
    }
}

/// Without the offer that follows it, which waits for its port.
#[tokio::test]
async fn reserves_the_next_completion_wake_when_a_steer_restarts_a_wake_a_sibling_finished_behind()
{
    let world = working(codex()).await;
    let wake = delivering(&world, "pending").await;
    let records = records(&world).await;
    let sent = json!({
        "text": "Also check the logs",
        "modelSelection": codex(),
        "targetRunId": wake["id"],
    });
    let command = restart("logs", json!({}));
    let restarted = steer_into_run(&world, &records, &command, &sent, true).await;
    let (events, _) = restarted.unwrap();
    let states: Vec<_> = events
        .iter()
        .filter(|event| event["type"] == "subagent.updated")
        .map(|event| {
            let task = &event["payload"];
            (required(task, "id"), &task["completionDelivery"]["state"])
        })
        .collect();
    assert_eq!(
        states,
        [
            ("first", &json!("delivered")),
            ("sibling", &json!("claimed"))
        ]
    );
    let parent = events
        .iter()
        .rfind(|event| event["type"] == "run.updated" && event["payload"]["id"] == RUN);
    let delivery = &parent.unwrap()["payload"]["delegatedCompletion"]["delivery"];
    assert_eq!(delivery["generation"], 2);
    assert_eq!(delivery["taskIds"], json!(["sibling"]));
}

/// Without the command that promotes a queued message, which waits for its port.
#[tokio::test]
async fn a_promoted_message_is_marked_as_one() {
    let world = working(codex()).await;
    let records = records(&world).await;
    let promote = json!({
        "type": "queued-message.promote-to-steer",
        "commandId": "promote",
        "threadId": "a",
        "queuedRunId": "run:queued",
        "targetRunId": RUN,
    });
    let other = json!({"instanceId": "codex", "model": "other-model"});
    let sent = json!({"text": "Queued", "modelSelection": other});
    for force_restart in [false, true] {
        let steered = steer_into_run(&world, &records, &promote, &sent, force_restart).await;
        let (events, _) = steered.unwrap();
        let item = &events.last().unwrap()["payload"];
        assert_eq!(item["inputIntent"], "promoted_queued_to_steer");
        let switch = &item["modelSwitch"];
        if force_restart {
            assert_eq!(switch["from"]["model"], "gpt-5.4");
            assert_eq!(switch["to"]["model"], "other-model");
        } else {
            assert!(switch.is_null());
        }
    }
}

/// What the effect worker sends for a steer whose turn ended before the provider read it.
async fn missed(world: &World, id: &str, fields: Value) -> Value {
    let effect = &world.effects(&format!("send:{id}")).await[0];
    let request = json!(effect.request);
    let follow_up = json!({
        "commandId": format!("command:steer-follow-up:{}", effect.id),
        "steerFollowUpAfterRunOrdinal": request["steerFollowUpAfterRunOrdinal"],
    });
    message("a", id, spread(&follow_up, fields))
}

/// How often the thread shows `message:<id>`, and the run it belongs to.
async fn shown(world: &World, id: &str) -> (usize, Value) {
    let projection = world.projection("a").await;
    let message_id = format!("message:{id}");
    let items = list(&projection, "turnItems").iter();
    let items = items
        .filter(|item| item["messageId"] == message_id.as_str() || item["type"] == "notification");
    let sent = message_of(world, &message_id).await;
    (items.count(), sent["runId"].clone())
}

/// The rows `during delivery` and `before dispatch` of the TypeScript case, for a message of the
/// user, for the result of a delegated task and for its question.
#[tokio::test]
async fn delivers_a_steer_once_when_completion_wins() {
    let by_server = json!({"createdBy": "agent", "creationSource": "server"});
    let question = json!({
        "notification": {
            "source": {"kind": "delegated_task", "taskIds": ["first"], "childThreadId": "child"},
            "outcome": "updated",
            "summary": "Delegated task has a question",
        },
    });
    let result = json!({
        "delegatedCompletion": {"parentRunId": RUN, "generation": 1, "taskIds": ["first"]},
    });
    for (fields, notice) in [
        (json!({}), false),
        (spread(&by_server, question), true),
        (spread(&by_server, result), true),
    ] {
        let world = working(codex()).await;
        if fields.get("delegatedCompletion").is_some() {
            let run = world.run("a", 1).await;
            let task = ("first", "claimed", "always");
            world.delegated(&run, &["first"], &[task]).await;
        }
        let sent = if notice {
            queue("a", "delivery", fields.clone())
        } else {
            steer("delivery", fields.clone())
        };
        world.dispatch(&sent).await.unwrap();
        assert_eq!(shown(&world, "delivery").await, (1, json!(RUN)));
        assert_eq!(world.queue_of("a").await, ["1 running"]);

        world.ended("a", 1, "completed").await;
        let mode = if notice {
            "queue_after_active"
        } else {
            "start_immediately"
        };
        let mode = json!({"dispatchMode": {"type": mode}});
        let follow_up = missed(&world, "delivery", spread(&fields, mode)).await;
        for _ in 0..2 {
            world.dispatch(&follow_up).await.unwrap();
        }
        assert_eq!(
            world.queue_of("a").await,
            ["1 completed", "delivery starting"]
        );
        let next = world.run("a", 2).await;
        assert_eq!(shown(&world, "delivery").await, (1, next["id"].clone()));
    }
}

#[tokio::test]
async fn starts_a_steer_that_missed_the_turn_in_its_place_on_the_saved_next_turn_selection() {
    let composer = json!({
        "instanceId": "codex",
        "model": "gpt-5.4",
        "options": [{"id": "fastMode", "value": false}],
    });
    for stops in [false, true] {
        let world = working(codex()).await;
        let run = world.run("a", 1).await;
        let sent = steer("steer", json!({"modelSelection": composer}));
        world.dispatch(&sent).await.unwrap();
        let later = queue("a", "queued-later", json!({}));
        world.dispatch(&later).await.unwrap();
        if stops {
            let stop = on(
                "a",
                "run.interrupt",
                json!({"runId": RUN, "holdQueue": true}),
            );
            world.dispatch(&stop).await.unwrap();
        }
        // The queue waits for the checkpoint, and the worker hears of the missed steer before it.
        let capture = world.capture_pending(&run).await;
        world.ended("a", 1, "completed").await;
        let follow_up = missed(&world, "steer", json!({})).await;
        world.dispatch(&follow_up).await.unwrap();
        assert_eq!(world.thread("a").await["modelSelection"], composer);
        world.capture_settled(&capture).await;
        world.resume().await;
        assert_eq!(
            world.queue_of("a").await,
            ["1 completed", "queued-later queued", "steer starting"],
            "stopped: {stops}"
        );
        let next = world.run_of("a", "steer").await;
        assert_eq!(next["modelSelection"], composer);
        let item = item_of(&world, "message:steer").await;
        assert_eq!(item["runId"], next["id"]);
        let projection = world.projection("a").await;
        let items = list(&projection, "turnItems").iter();
        let last_of_first = items
            .filter(|item| item["runId"] == RUN)
            .map(|item| number(item, "ordinal"))
            .max();
        assert!(Some(number(&item, "ordinal")) > last_of_first);
    }
}

/// The rows "without native steering" and "with interrupting native steering" of the TypeScript
/// case.
#[tokio::test]
async fn delivers_a_mailbox_notification_when_completion_wins_without_calm_native_steering() {
    for turns in [
        json!({"supportsActiveSteering": false}),
        json!({"activeSteeringInterruptsTools": true}),
    ] {
        let world = working(codex()).await;
        world.attached("a", 1, json!({"turns": turns})).await;
        let run = world.run("a", 1).await;
        let task = ("first", "claimed", "always");
        world.delegated(&run, &["first"], &[task]).await;
        let wake = json!({
            "createdBy": "agent",
            "creationSource": "server",
            "delegatedCompletion": {"parentRunId": RUN, "generation": 1, "taskIds": ["first"]},
        });
        let sent = queue("a", "delivery", wake);
        world.dispatch(&sent).await.unwrap();
        assert_eq!(world.queue_of("a").await, ["1 running", "delivery queued"]);
        world.ended("a", 1, "completed").await;
        world.resume().await;
        assert_eq!(
            world.queue_of("a").await,
            ["1 completed", "delivery starting"]
        );
        let next = world.run("a", 2).await;
        assert_eq!(shown(&world, "delivery").await, (1, next["id"].clone()));
    }
}

#[tokio::test]
async fn restarts_the_turn_for_an_image_when_native_steering_takes_text_only() {
    let world = working(codex()).await;
    let turns = json!({"activeSteeringAcceptsAttachments": false});
    world.attached("a", 1, json!({"turns": turns})).await;
    let before = world.run("a", 1).await;
    let image = json!({
        "type": "image",
        "id": "steer-image",
        "name": "screenshot.png",
        "mimeType": "image/png",
        "sizeBytes": 4,
    });
    let sent = steer("image", json!({"attachments": [image]}));
    world.dispatch(&sent).await.unwrap();
    let after = world.projection("a").await;
    let run = &list(&after, "runs")[0];
    assert_eq!(run["id"], before["id"]);
    assert_eq!(run["startedAt"], before["startedAt"]);
    let [replaced, next] = list(&after, "attempts") else {
        panic!("two attempts");
    };
    assert_eq!(replaced["status"], "superseded");
    let root_node = find(list(&after, "nodes"), text(run, "rootNodeId")).unwrap();
    assert_eq!(root_node["startedAt"], next["startedAt"]);
    let effects = requests(&world, "send:image").await;
    assert_eq!(effects.len(), 1);
    assert_eq!(effects[0]["type"], "provider-turn.restart");
}

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::atomic::Ordering;

use serde_json::{Value, json};

use super::handoff::QueuedHandoff;
use super::{Orchestrator, QueuedStart};
use crate::orchestrator::closure::is_defect;
use crate::orchestrator::helpers::{find, list, spread, text};
use crate::orchestrator::queue::queued::{agent, wake};
use crate::orchestrator::queue::{QueuedRunStartError, StartNextQueuedRun};
use crate::orchestrator::world::{World, WorldOptions, claude, codex, create, message, on};

fn other() -> Value {
    json!({"instanceId": "codex_alternate", "model": "gpt-5.5"})
}

/// Thread `a` with a run of `message:active` that its provider works on.
async fn working(fields: Value) -> World {
    working_in(World::new().await, fields).await
}

async fn working_in(world: World, fields: Value) -> World {
    world.dispatch(&create("a", fields)).await.unwrap();
    world
        .dispatch(&message("a", "active", json!({})))
        .await
        .unwrap();
    world.attached("a", 1, json!({})).await;
    world.running("a", 1).await;
    world
}

/// Lets the message `id` run to its end.
async fn completes(world: &World, id: &str) {
    let ordinal = world.run_of("a", id).await["ordinal"].as_i64().unwrap();
    world.running("a", ordinal).await;
    world.end("a", id, "completed").await;
}

#[tokio::test]
async fn promotes_only_one_queued_run_after_each_terminal_run() {
    let world = working(json!({})).await;
    world.queued("a", "second", json!({}), json!({})).await;
    world.queued("a", "third", json!({}), json!({})).await;
    world.end("a", "active", "completed").await;
    assert_eq!(
        world.queue_of("a").await,
        ["active completed", "second starting", "third queued"]
    );
    // Whoever asks again while a run is active starts nothing.
    world.start_next("a", StartNextQueuedRun::default()).await;
    assert_eq!(world.resume().await, 0);
    assert_eq!(world.starts().await.len(), 2);
    completes(&world, "second").await;
    assert_eq!(world.run_of("a", "third").await["status"], "starting");
    let started = [1, 2, 3].map(|ordinal| format!("run:thread:a:ordinal:{ordinal}"));
    assert_eq!(world.starts().await, started);
}

/// The end of a run, a restart and the user can all ask for the next run at once.
#[tokio::test]
async fn starts_a_queued_run_once_when_three_ask_for_it() {
    let world = working(json!({})).await;
    let queued = world.queued("a", "second", json!({}), json!({})).await;
    world.queued("a", "third", json!({}), json!({})).await;
    let active = world.run_of("a", "active").await;
    let ended = json!({
        "type": "run.updated",
        "threadId": "a",
        "runId": active["id"],
        "payload": spread(&active, json!({"status": "completed", "completedAt": world.iso()})),
    });
    let resume = on("a", "queue.resume", json!({}));
    let held = world.thread_dispatch.with_lock("a".to_owned(), async {
        world.write_unsettled(vec![ended]).await;
        world.turns().await;
    });
    let all = futures::future::join3(
        held,
        world.orchestrator.resume_queued_runs(),
        world.orchestrator.dispatch(&resume),
    );
    let ((), resumed, resume) = world.ends(all).await;
    resumed.unwrap();
    resume.unwrap();
    world.settled().await;
    assert_eq!(
        world.queue_of("a").await,
        ["active completed", "second starting", "third queued"]
    );
    let starts = world.starts().await;
    assert_eq!(starts[1..], [text(&queued, "id").unwrap()]);
}

#[tokio::test]
async fn handles_a_queued_message_after_a_provider_error_failure() {
    let world = working(json!({})).await;
    world.queued("a", "queued", json!({}), json!({})).await;
    let failure = json!({"class": "provider_error", "code": "provider_failed"});
    world.failed("a", 1, failure).await;
    assert_eq!(
        world.queue_of("a").await,
        ["active failed", "queued queued held"]
    );
    // A restart does not take the hold for an answer of the user.
    world.resume().await;
    assert_eq!(world.starts().await.len(), 1);
    world
        .dispatch(&on("a", "queue.resume", json!({})))
        .await
        .unwrap();
    assert_eq!(world.run_of("a", "queued").await["status"], "starting");
}

/// The limit ends by itself, so nothing is held.
#[tokio::test]
async fn handles_a_queued_message_after_a_usage_limit_failure() {
    let world = working(json!({})).await;
    let queued = world.queued("a", "queued", json!({}), json!({})).await;
    let failed = world.failed("a", 1, json!({})).await;
    world.resume().await;
    assert_eq!(
        world.queue_of("a").await,
        ["active failed", "queued queued"]
    );
    let projection = world.projection("a").await;
    let mut items = list(&projection, "turnItems").iter();
    assert!(!items.any(|item| item["runId"] == queued["id"]));
    let shell = world.shell("a").await.unwrap();
    assert_eq!(shell["latestRunId"], failed["id"]);
    assert_eq!(shell["status"], "failed");
    assert_eq!(shell["lastErrorClass"], "usage_limit");
}

#[tokio::test]
async fn a_validation_error_holds_nothing() {
    let world = working(json!({})).await;
    world.queued("a", "queued", json!({}), json!({})).await;
    let failure = json!({"class": "validation_error", "code": null});
    world.failed("a", 1, failure).await;
    assert_eq!(
        world.queue_of("a").await,
        ["active failed", "queued starting"]
    );
}

#[tokio::test]
async fn keeps_queued_user_selections_and_pauses_only_the_limited_provider() {
    let world = working(json!({})).await;
    let mut selection = other();
    selection["options"] = json!([{"id": "reasoningEffort", "value": "high"}]);
    let named = json!({"modelSelection": codex()});
    let limited = world.queued("a", "limited", json!({}), named).await;
    let named = json!({"modelSelection": selection});
    let available = world.queued("a", "available", json!({}), named).await;
    world.failed("a", 1, json!({})).await;
    world
        .set_thread(
            "a",
            json!({"modelSelection": selection, "providerInstanceId": "codex_alternate"}),
        )
        .await;
    world.resume().await;
    assert_eq!(world.run_of("a", "limited").await["status"], "queued");
    world
        .refused(&on("a", "queue.resume", json!({"commandId": "blocked"})))
        .await;

    world
        .set_thread(
            "a",
            json!({"modelSelection": codex(), "providerInstanceId": "codex"}),
        )
        .await;
    let cancel = on("a", "queued-run.cancel", json!({"runId": limited["id"]}));
    world.dispatch(&cancel).await.unwrap();
    let started = world.row("a", "runs", &available["id"]).await;
    assert_eq!(started["status"], "starting");
    assert_eq!(started["modelSelection"], selection);
    assert_eq!(world.thread("a").await["modelSelection"], selection);
}

/// A thread whose limited run left a message behind, after another provider answered one.
async fn limited_behind_another_provider() -> World {
    let world = working(json!({})).await;
    let named = json!({"modelSelection": codex()});
    world.queued("a", "queued", json!({}), named).await;
    let reset_at = 60 * 60 * 1000 + world.clock_millis();
    let reset_at = ortres_store::payload_scalars::format_iso_millis(reset_at);
    world.failed("a", 1, json!({"resetAt": reset_at})).await;
    let named = json!({"modelSelection": other()});
    let switch = world.queued("a", "switch", json!({}), named).await;
    let start = on("a", "queued-run.start", json!({"runId": switch["id"]}));
    world.dispatch(&start).await.unwrap();
    assert_eq!(world.run_of("a", "switch").await["status"], "starting");
    completes(&world, "switch").await;
    world.resume().await;
    assert_eq!(world.run_of("a", "queued").await["status"], "queued");
    world
}

#[tokio::test]
async fn holds_a_limited_providers_queue_through_another_providers_turn_until_the_reset_passes() {
    let world = limited_behind_another_provider().await;
    world.advance(61 * 60 * 1000);
    world.resume().await;
    let resumed = world.run_of("a", "queued").await;
    assert_eq!(resumed["status"], "starting");
    assert_eq!(resumed["modelSelection"], codex());
}

#[tokio::test]
async fn holds_a_limited_providers_queue_through_another_providers_turn_until_the_user_resumes() {
    let world = limited_behind_another_provider().await;
    world
        .dispatch(&on("a", "queue.resume", json!({})))
        .await
        .unwrap();
    let resumed = world.run_of("a", "queued").await;
    assert_eq!(resumed["status"], "starting");
    assert_eq!(resumed["modelSelection"], codex());
}

#[tokio::test]
async fn delivers_a_queued_monitor_update_after_the_conversation_moved() {
    for source in ["server", "provider"] {
        let world = working(json!({})).await;
        let mut update = wake();
        update["creationSource"] = json!(source);
        update["notification"]["source"]["kind"] = json!("monitor");
        let queued = world.queued("a", "update", update, json!({})).await;
        let stored = &world.projection("a").await["providerThreads"][0];
        let fields = json!({"id": "provider-thread:current", "updatedAt": world.iso()});
        let active = world.run_of("a", "active").await;
        let end = json!({"status": "completed", "completedAt": world.iso()});
        let events = vec![
            json!({"type": "provider-thread.updated", "threadId": "a", "payload": spread(stored, fields)}),
            json!({"type": "run.updated", "threadId": "a", "runId": active["id"], "payload": spread(&active, end)}),
        ];
        world.write(events).await;
        let expected = if source == "provider" {
            queued["providerThreadId"].clone()
        } else {
            json!("provider-thread:current")
        };
        let after = world.projection("a").await;
        let delivered = world.run_of("a", "update").await;
        assert_eq!(delivered["status"], "starting", "{source}");
        assert_eq!(delivered["modelSelection"], codex());
        assert_eq!(delivered["providerThreadId"], expected, "{source}");
        assert_eq!(after["thread"]["activeProviderThreadId"], expected);
        let row = |records: &str, id: &Value| {
            let row = find(list(&after, records), id.as_str()).unwrap();
            row.clone()
        };
        let attempt = row("attempts", &delivered["activeAttemptId"]);
        assert_eq!(attempt["providerInstanceId"], "codex");
        assert_eq!(attempt["providerThreadId"], expected);
        let root = row("nodes", &delivered["rootNodeId"]);
        assert_eq!(root["providerThreadId"], expected);
        let scope = row("checkpointScopes", &root["checkpointScopeId"]);
        assert_eq!(scope["providerThreadId"], expected);
    }
}

#[tokio::test]
async fn starts_a_queued_delegated_completion_on_a_selection_set_while_it_waited() {
    let world = working(json!({})).await;
    let active = world.run_of("a", "active").await;
    let completion = json!({"parentRunId": active["id"], "generation": 1, "taskIds": ["task"]});
    let delivery = json!({"messageId": "message:done", "generation": 1, "taskIds": ["task"]});
    let cohort = json!({"disposition": "open", "nextGeneration": 2, "delivery": delivery});
    world
        .set_run(&active, json!({"delegatedCompletion": cohort}))
        .await;
    let fields = json!({
        "createdBy": "agent",
        "creationSource": "server",
        "delegatedCompletion": completion,
    });
    world.queued("a", "done", fields, json!({})).await;
    let newer = json!({
        "instanceId": "codex",
        "model": "gpt-5.5",
        "options": [{"id": "reasoningEffort", "value": "high"}],
    });
    world
        .set_thread("a", json!({"modelSelection": newer}))
        .await;
    world.end("a", "active", "completed").await;
    let delivered = world.run_of("a", "done").await;
    assert_eq!(delivered["status"], "starting");
    assert_eq!(delivered["modelSelection"], newer);
    assert_eq!(world.thread("a").await["modelSelection"], newer);
}

#[tokio::test]
async fn keeps_a_model_picked_ahead_of_a_queued_agent_message_that_names_none() {
    let world = working(json!({})).await;
    let picked = json!({"instanceId": "codex", "model": "gpt-5.5"});
    let named = json!({"modelSelection": picked});
    world.queued("a", "picked", json!({}), named).await;
    world.queued("a", "agent", agent(), json!({})).await;
    world.end("a", "active", "completed").await;
    completes(&world, "picked").await;
    let delivered = world.run_of("a", "agent").await;
    assert_eq!(delivered["status"], "starting");
    assert_eq!(delivered["modelSelection"], picked);
    assert_eq!(world.thread("a").await["modelSelection"], picked);
}

#[tokio::test]
async fn starts_a_queued_agent_message_that_names_no_model_on_a_pick_made_while_it_waited() {
    let world = working(json!({})).await;
    world.queued("a", "agent", agent(), json!({})).await;
    let picked = json!({"instanceId": "codex", "model": "gpt-5.5"});
    world
        .set_thread("a", json!({"modelSelection": picked}))
        .await;
    world.end("a", "active", "completed").await;
    let delivered = world.run_of("a", "agent").await;
    assert_eq!(delivered["status"], "starting");
    assert_eq!(delivered["modelSelection"], picked);
    assert_eq!(world.thread("a").await["modelSelection"], picked);
}

#[tokio::test]
async fn places_held_queued_messages_after_a_continuation_that_started_first() {
    let world = working(json!({})).await;
    for id in ["first", "second"] {
        world
            .queued("a", id, json!({}), json!({"queueHeld": true}))
            .await;
    }
    world.end("a", "active", "interrupted").await;
    let continues = world.queued("a", "continue", json!({}), json!({})).await;
    let start = StartNextQueuedRun {
        queued_run_id: text(&continues, "id").map(str::to_owned),
        ..StartNextQueuedRun::default()
    };
    world.start_next("a", start).await;
    assert_eq!(
        world.queue_of("a").await,
        [
            "active interrupted",
            "first queued held",
            "second queued held",
            "continue starting"
        ]
    );
    for id in ["first", "second"] {
        let run = world.run_of("a", id).await;
        world.set_run(&run, json!({"queueHeld": false})).await;
    }
    completes(&world, "continue").await;
    completes(&world, "first").await;
    assert_eq!(
        world.queue_of("a").await,
        [
            "active interrupted",
            "continue completed",
            "first completed",
            "second starting"
        ]
    );
    let projection = world.projection("a").await;
    let mut prompts: Vec<&Value> = list(&projection, "turnItems")
        .iter()
        .filter(|item| item["type"] == "user_message")
        .collect();
    prompts.sort_by_key(|item| item["ordinal"].as_i64());
    let prompts: Vec<&str> = prompts
        .into_iter()
        .map(|item| text(item, "messageId").unwrap())
        .collect();
    assert_eq!(
        prompts,
        [
            "message:active",
            "message:continue",
            "message:first",
            "message:second"
        ]
    );
}

#[tokio::test]
async fn starts_a_provider_wake_queued_beside_a_held_queue() {
    let world = working(json!({})).await;
    let hold = json!({"queueHeld": true});
    let held = world.queued("a", "held", json!({}), hold.clone()).await;
    world.queued("a", "wake", wake(), json!({})).await;
    let server = json!({"createdBy": "agent", "creationSource": "server"});
    world.queued("a", "server", server, hold).await;
    world.end("a", "active", "completed").await;
    assert_eq!(world.run_of("a", "wake").await["status"], "starting");
    assert_eq!(world.run_of("a", "held").await, held);
    // Nobody will resume a server message, so the completed run released it behind the wake.
    let server = world.run_of("a", "server").await;
    assert_eq!(server["status"], "queued");
    assert_eq!(server["queueHeld"], false);
}

/// The provider already produced what the wake replays, so the failure must not hold it.
#[tokio::test]
async fn starts_a_provider_wake_queued_behind_a_run_that_fails_holding_the_rest() {
    let world = working(json!({})).await;
    world.queued("a", "user", json!({}), json!({})).await;
    world.queued("a", "wake", wake(), json!({})).await;
    let failure = json!({"class": "provider_error", "code": null});
    world.failed("a", 1, failure).await;
    let wake = world.run_of("a", "wake").await;
    assert_eq!(wake["status"], "starting");
    assert_ne!(wake["queueHeld"], true);
    let user = world.run_of("a", "user").await;
    assert_eq!(user["status"], "queued");
    assert_eq!(user["queueHeld"], true);
}

#[tokio::test]
async fn starts_a_wakes_work_clock_from_the_run_that_ran_before_it() {
    let world = working(json!({})).await;
    let early = world.queued("a", "early-wake", wake(), json!({})).await;
    assert_eq!(early.get("workStartedAt"), None);
    world.queued("a", "queued", json!({}), json!({})).await;
    world.queued("a", "late-wake", wake(), json!({})).await;
    let prompt = world.run_of("a", "active").await;
    world.end("a", "active", "completed").await;
    let early = world.run_of("a", "early-wake").await;
    assert_eq!(early["status"], "starting");
    assert_eq!(early["workStartedAt"], prompt["startedAt"]);
    completes(&world, "early-wake").await;
    let queued = world.run_of("a", "queued").await;
    assert_eq!(queued["status"], "starting");
    assert_eq!(queued.get("workStartedAt"), None);
    completes(&world, "queued").await;
    let queued = world.run_of("a", "queued").await;
    let late = world.run_of("a", "late-wake").await;
    assert_eq!(late["status"], "starting");
    assert_eq!(late["workStartedAt"], queued["startedAt"]);
}

#[tokio::test]
async fn preserves_queued_agent_updates_but_resets_fresh_requests() {
    for (origin, delivery) in [
        ("agent", "queued"),
        ("agent", "held-resume"),
        ("agent", "resume-before-stop-ends"),
        ("user", "queued"),
    ] {
        let world = working(json!({})).await;
        let sender = if origin == "agent" {
            spread(&agent(), json!({"senderThreadId": "sending-agent"}))
        } else {
            json!({})
        };
        let resume = on("a", "queue.resume", json!({}));
        let is_held = delivery != "queued";
        let queued = world.queued("a", "follow-up", sender, json!({})).await;
        let original = world.run_of("a", "active").await;
        if is_held {
            world.stop_requested("a", &original).await;
            world.set_run(&queued, json!({"queueHeld": true})).await;
        }
        if delivery == "resume-before-stop-ends" {
            world.dispatch(&resume).await.unwrap();
        }
        let status = if is_held { "interrupted" } else { "completed" };
        world.end("a", "active", status).await;
        if delivery == "held-resume" {
            world.advance(3 * 60 * 60 * 1000);
            assert_eq!(world.run_of("a", "follow-up").await["status"], "queued");
            world.dispatch(&resume).await.unwrap();
        }
        let follow_up = world.run_of("a", "follow-up").await;
        assert_eq!(follow_up["status"], "starting", "{origin} {delivery}");
        let expected =
            (origin == "agent" && delivery == "queued").then_some(&original["startedAt"]);
        assert_eq!(
            follow_up.get("workStartedAt"),
            expected,
            "{origin} {delivery}"
        );
    }
}

#[tokio::test]
async fn holds_a_queued_run_instead_of_starting_it_on_an_instance_the_project_turned_off() {
    let instances = json!({"codex_alternate": {"enabled": false}});
    let settings = json!({"projectSettingsOverrides": {"p": {"providerInstances": instances}}});
    let options = WorldOptions {
        settings,
        ..WorldOptions::default()
    };
    let world = working_in(World::with(options).await, json!({})).await;
    let named = json!({"modelSelection": other()});
    world.queued("a", "queued", json!({}), named).await;
    world.end("a", "active", "completed").await;
    let resume = on("a", "queue.resume", json!({}));
    world.dispatch(&resume).await.unwrap();
    // A refused resume holds the queue again instead of leaving it looking resumable.
    assert_eq!(
        world.queue_of("a").await,
        ["active completed", "queued queued held"]
    );
}

/// Without a worktree the queue would run in the project's checkout.
#[tokio::test]
async fn holds_the_queue_when_the_active_runs_worktree_failed() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    let active = message("a", "active", json!({}));
    world.dispatch(&active).await.unwrap();
    world.queued("a", "queued", json!({}), json!({})).await;
    world.queued("a", "wake", wake(), json!({})).await;
    let active = world.run_of("a", "active").await;
    let failed = json!({
        "status": "failed",
        "workspacePreparation": {"type": "worktree", "baseRef": "main"},
        "completedAt": world.iso(),
    });
    world.set_run(&active, failed).await;
    assert_eq!(
        world.queue_of("a").await,
        ["active failed", "queued queued held", "wake queued held"]
    );
}

#[tokio::test]
async fn starts_the_held_queue_in_the_project_checkout_after_a_failed_turn_whose_worktree_was_set_up()
 {
    let world = working(json!({"worktreePath": "/work/tree"})).await;
    let queued = world.queued("a", "queued", json!({}), json!({})).await;
    let failure = json!({"class": "provider_error", "code": null});
    world.failed("a", 1, failure).await;
    assert_eq!(world.run_of("a", "queued").await["queueHeld"], true);
    world.set_thread("a", json!({"worktreePath": null})).await;
    let resume = on("a", "queue.resume", json!({}));
    world.dispatch(&resume).await.unwrap();
    assert_eq!(world.run_of("a", "queued").await["status"], "starting");
    let node = world.row("a", "nodes", &queued["rootNodeId"]).await;
    let scope = world
        .row("a", "checkpointScopes", &node["checkpointScopeId"])
        .await;
    assert_eq!(scope["cwd"], "/work/p");
}

#[tokio::test]
async fn starts_an_edited_queued_run_on_the_provider_and_model_it_was_edited_to() {
    let world = working(json!({"modelSelection": claude()})).await;
    let named = json!({"modelSelection": codex()});
    let edited = world.queued("a", "edited", json!({}), named.clone()).await;
    world.queued("a", "next", json!({}), named).await;
    let selection = json!({
        "instanceId": "codex_alternate",
        "model": "changed-model",
        "options": [
            {"id": "reasoningEffort", "value": "medium"},
            {"id": "fastMode", "value": true},
        ],
    });
    let edit = json!({"modelSelection": selection, "providerInstanceId": "codex_alternate"});
    world.set_run(&edited, edit).await;
    world.end("a", "active", "completed").await;
    let after = world.projection("a").await;
    let instance_of = |id: &Value| {
        let row = find(list(&after, "providerThreads"), id.as_str()).unwrap();
        row["providerInstanceId"].clone()
    };
    let started = world.run_of("a", "edited").await;
    assert_eq!(started["status"], "starting");
    assert_eq!(started["modelSelection"], selection);
    assert_eq!(started["providerInstanceId"], "codex_alternate");
    assert_eq!(instance_of(&started["providerThreadId"]), "codex_alternate");
    let attempt = world
        .row("a", "attempts", &started["activeAttemptId"])
        .await;
    assert_eq!(attempt["providerInstanceId"], "codex_alternate");
    let next = world.run_of("a", "next").await;
    assert_eq!(instance_of(&next["providerThreadId"]), "codex");
    // It never saw what Claude did.
    let handoffs = list(&after, "contextHandoffs");
    assert_eq!(handoffs.len(), 1);
    assert_eq!(started["contextHandoffId"], handoffs[0]["id"]);
    let transfer = &after["contextTransfers"][0];
    assert_eq!(transfer["resolution"]["strategy"], "portable_context");
    assert_eq!(transfer["basePoint"], Value::Null);
}

/// A restart of the session would end a command that still runs in the background.
#[tokio::test]
async fn holds_the_queue_while_the_replaced_session_works_in_the_background() {
    let world = working(json!({})).await;
    let restart = json!({"modelSelection": {"instanceId": "codex", "model": "restart-model"}});
    let queued = world.queued("a", "queued", json!({}), restart).await;
    let projection = world.projection("a").await;
    let provider_thread = &projection["providerThreads"][0];
    let session_id = text(provider_thread, "providerSessionId").unwrap();
    let busy = json!({"instanceId": "codex", "backgroundWork": [provider_thread["id"]]});
    world.sessions.set(session_id, &busy);
    world.end("a", "active", "completed").await;
    assert_eq!(
        world.queue_of("a").await,
        ["active completed", "queued queued held"]
    );
    world
        .sessions
        .set(session_id, &json!({"instanceId": "codex"}));
    let resume = on("a", "queue.resume", json!({}));
    world.dispatch(&resume).await.unwrap();
    assert_eq!(world.run_of("a", "queued").await["status"], "starting");
    let command_id = format!(
        "command:system:start-queued:{}",
        text(&queued, "id").unwrap()
    );
    let effects = world.effects(&command_id).await;
    let effects: Vec<Value> = effects
        .into_iter()
        .map(|effect| json!(effect.request))
        .collect();
    assert_eq!(
        effects,
        [
            json!({
                "type": "provider-session.detach",
                "providerSessionId": session_id,
                "detail": "Provider or model selection changed.",
            }),
            json!({"type": "provider-turn.start", "runId": queued["id"]}),
        ]
    );
}

/// A fresh run resumes nothing, so it does not wait for the session, which stays up.
#[tokio::test]
async fn a_fresh_run_starts_beside_a_busy_session_in_a_conversation_of_its_own() {
    let world = working(json!({})).await;
    let fresh = json!({"freshContext": true});
    let queued = world.queued("a", "queued", json!({}), fresh).await;
    let projection = world.projection("a").await;
    let provider_thread = &projection["providerThreads"][0];
    let session_id = text(provider_thread, "providerSessionId").unwrap();
    let busy = json!({"instanceId": "codex", "backgroundWork": [provider_thread["id"]]});
    world.sessions.set(session_id, &busy);
    world.end("a", "active", "completed").await;
    let started = world.run_of("a", "queued").await;
    assert_eq!(started["status"], "starting");
    assert_ne!(started["providerThreadId"], provider_thread["id"]);
    let fresh_thread = world
        .row("a", "providerThreads", &started["providerThreadId"])
        .await;
    assert_eq!(fresh_thread["nativeThreadRef"], Value::Null);
    assert_eq!(started["contextHandoffId"], Value::Null);
    let after = world.projection("a").await;
    let mut items = list(&after, "turnItems").iter();
    let prompt = items.find(|item| item["runId"] == queued["id"]).unwrap();
    assert_eq!(prompt["freshContext"], true);
    let session = world.row("a", "providerSessions", &json!(session_id)).await;
    assert_eq!(session["status"], "running");
}

/// The capture reads the files that the next turn would change.
#[tokio::test]
async fn waits_for_the_checkpoint_of_the_run_that_ended() {
    let world = working(json!({})).await;
    world.queued("a", "queued", json!({}), json!({})).await;
    let active = world.run_of("a", "active").await;
    let effect_id = world.capture_pending(&active).await;
    let ended = json!({"status": "completed", "completedAt": world.iso()});
    world.set_run(&active, ended.clone()).await;
    assert_eq!(
        world.queue_of("a").await,
        ["active completed", "queued queued"]
    );
    // The capture commits, and repeats the run's update.
    world.capture_settled(&effect_id).await;
    let captured = spread(&ended, json!({"checkpointId": "checkpoint:a:1"}));
    world.set_run(&active, captured).await;
    assert_eq!(world.run_of("a", "queued").await["status"], "starting");
    assert_eq!(world.starts().await.len(), 2);
}

/// The user's message must not fail because a file could not be read for a moment.
#[tokio::test]
async fn an_unreadable_settings_file_leaves_the_run_queued() {
    let world = working(json!({})).await;
    world.queued("a", "queued", json!({}), json!({})).await;
    let hold = |held: bool| {
        let store = Ordering::SeqCst;
        world.settings.unreadable.store(held, store);
    };
    hold(true);
    world.end("a", "active", "completed").await;
    let expected = ["active completed", "queued queued"];
    assert_eq!(world.queue_of("a").await, expected);
    let sequence = world.sequence("a").await;
    assert_eq!(world.resume().await, 0);
    assert_eq!(world.sequence("a").await, sequence);
    let resume = on("a", "queue.resume", json!({"commandId": "unreadable"}));
    let error = world.refused(&resume).await;
    assert!(is_defect(&error), "{error:?}");
    assert_eq!(world.queue_of("a").await, expected);
    // Only the resume itself is stored.
    assert_eq!(world.sequence("a").await, sequence + 1);
    assert_eq!(world.starts().await.len(), 1);

    // The client sends the resume again, and its receipt does not keep the queue waiting.
    hold(false);
    let answer = world.dispatch(&resume).await.unwrap();
    assert_eq!(answer.sequence, sequence + 1);
    assert_eq!(world.run_of("a", "queued").await["status"], "starting");
}

/// A long send can hold a thread's lock for long.
#[tokio::test]
async fn starts_an_idle_threads_queued_run_while_another_threads_lock_is_busy() {
    let world = working(json!({})).await;
    world.queued("a", "queued", json!({}), json!({})).await;
    world.dispatch(&create("busy", json!({}))).await.unwrap();
    let sent = message("busy", "sent", json!({}));
    world.dispatch(&sent).await.unwrap();
    let end = async |thread_id: &str, id: &str| {
        let run = world.run_of(thread_id, id).await;
        let end = json!({"status": "completed", "completedAt": world.iso()});
        json!({
            "type": "run.updated",
            "threadId": thread_id,
            "runId": run["id"],
            "payload": spread(&run, end),
        })
    };
    let ended = vec![end("busy", "sent").await, end("a", "active").await];
    let busy = async {
        world.write_unsettled(ended).await;
        while world.orchestrator.reactions.running() > 1 {
            tokio::task::yield_now().await;
        }
        assert_eq!(world.run_of("a", "queued").await["status"], "starting");
    };
    let busy = world.thread_dispatch.with_lock("busy".to_owned(), busy);
    world.ends(busy).await;
    world.settled().await;
}

/// Lowering the thread's mode starts the queue again, so nothing is held.
#[tokio::test]
async fn a_thread_above_the_organizations_mode_waits_without_a_hold() {
    let options = WorldOptions {
        max_runtime_mode: Some("auto-accept-edits"),
        ..WorldOptions::default()
    };
    let allowed = json!({"runtimeMode": "auto-accept-edits"});
    let world = working_in(World::with(options).await, allowed.clone()).await;
    world.queued("a", "queued", json!({}), json!({})).await;
    world
        .set_thread("a", json!({"runtimeMode": "full-access"}))
        .await;
    world.end("a", "active", "completed").await;
    assert_eq!(
        world.queue_of("a").await,
        ["active completed", "queued queued"]
    );
    world.set_thread("a", allowed).await;
    world.resume().await;
    assert_eq!(world.run_of("a", "queued").await["status"], "starting");
}

/// `failQueuedRunStart` gives this error a code of its own, so nothing may wrap it on the way.
#[tokio::test]
async fn a_handoff_that_the_provider_cannot_take_keeps_its_policy_error() {
    let world = working(json!({"modelSelection": claude()})).await;
    let named = json!({"modelSelection": codex()});
    let queued = world.queued("a", "queued", json!({}), named).await;
    // Its end starts nothing while the queue is held.
    world.set_run(&queued, json!({"queueHeld": true})).await;
    world.end("a", "active", "completed").await;
    let orchestrator: &Orchestrator = &world.orchestrator.orchestrator;
    let projection = orchestrator.read_command_projection("a", None).await;
    let projection = projection.unwrap();
    let row = |rows: &'_ Vec<Value>, id: &Value| find(rows, id.as_str()).unwrap().clone();
    let (now, command) = (
        world.iso(),
        json!({"commandId": "c", "type": "message.dispatch"}),
    );
    let start = QueuedStart {
        command: &command,
        projection: &projection,
        run: &row(&projection.runs, &queued["id"]),
        message: &row(&projection.messages, &queued["userMessageId"]),
        root_node: &row(&projection.nodes, &queued["rootNodeId"]),
        attempt: &row(&projection.attempts, &queued["activeAttemptId"]),
        stored_provider_thread: &row(&projection.provider_threads, &queued["providerThreadId"]),
        stored_checkpoint_scope: None,
        ordinal: 2,
        fresh_context: false,
        context_boundary: 0,
        now: &now,
    };
    let conversation = orchestrator.queued_conversation(&start, "codex").await;
    let conversation = conversation.unwrap();
    let able = json!({"context": {
        "canConsumeHandoffSummaries": true,
        "acceptsSyntheticUserContext": true,
        "supportsDeltaHandoff": true,
        "supportsFullThreadHandoff": true,
    }});
    let handoff: QueuedHandoff<'_> = orchestrator
        .queued_handoff(&start, &conversation, &able)
        .await
        .unwrap();
    assert!(handoff.provider.is_some());
    let unable = json!({"context": {}});
    let refused = orchestrator
        .queued_handoff(&start, &conversation, &unable)
        .await;
    assert!(matches!(
        refused.err(),
        Some(QueuedRunStartError::CapabilityUnsupported(_))
    ));
}

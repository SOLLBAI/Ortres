#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::{Value, json};

use crate::effect_outbox::OrchestrationEffectRequestV2;
use crate::orchestrator::OrchestratorError;
use crate::orchestrator::delegation::tasks::{child_of, refusal, request, task_id, working};
use crate::orchestrator::helpers::list;
use crate::orchestrator::world::{World, claude, codex, message};

async fn tasks(world: &World) -> usize {
    list(&world.projection("a").await, "subagents").len()
}

#[tokio::test]
async fn a_child_takes_the_folder_of_its_parent_but_not_what_belongs_to_it() {
    let (world, run) = working().await;
    let fields = json!({
        "branch": "feature/parent",
        "worktreePath": "/work/tree",
        "pinnedAt": world.iso(),
        "snoozedAt": world.iso(),
        "snoozedUntil": "2027-01-01T00:00:00.000Z",
        "titleRenamed": true,
        "delegatedFrom": {
            "environmentId": "environment:box",
            "threadId": "far-parent",
            "title": "Far parent",
        },
    });
    world.set_thread("a", fields).await;
    let fields = json!({
        "title": "Look closely",
        "modelSelection": claude(),
        "runtimeMode": "approval-required",
        "interactionMode": "plan",
    });
    world.dispatch(&request(&run, "x", fields)).await.unwrap();

    let child = world.thread(&child_of("x")).await;
    assert_eq!(child["branch"], "feature/parent");
    assert_eq!(child["worktreePath"], "/work/tree");
    assert_eq!(child["projectId"], "p");
    assert_eq!(child["title"], "Look closely");
    let lineage = json!({
        "parentThreadId": "a",
        "relationshipToParent": "subagent",
        "rootThreadId": "a",
    });
    assert_eq!(child["lineage"], lineage);
    let origin = json!({"type": "node", "nodeId": task_id("task:x")});
    assert_eq!(child["forkedFrom"], origin);
    // Its rights and its model are the request's, not those of the thread that asks.
    assert_eq!(child["runtimeMode"], "approval-required");
    assert_eq!(child["interactionMode"], "plan");
    assert_eq!(child["modelSelection"], claude());
    assert_eq!(child["providerInstanceId"], "claude");
    for field in ["pinnedAt", "snoozedAt", "snoozedUntil"] {
        assert_eq!(child[field], Value::Null, "{field}");
    }
    assert_eq!(child["titleRenamed"], false);
    assert_eq!(child.get("delegatedFrom"), None);
}

/// The start of "starts, finishes and follows up a task without reading the parent's history". A
/// steered run: its attempt points at a provider turn that another attempt started.
#[tokio::test]
async fn a_task_hangs_in_the_turn_that_asked_for_it() {
    let (world, run) = working().await;
    let turn = world.row("a", "providerTurns", &json!("turn:a:1")).await;
    let mut turn = turn;
    turn["runAttemptId"] = Value::Null;
    world
        .write(vec![json!({
            "type": "provider-turn.updated",
            "threadId": "a",
            "runId": run["id"],
            "payload": turn,
        })])
        .await;
    let asked = request(&run, "x", json!({"completionWake": "always"}));
    world.dispatch(&asked).await.unwrap();

    let id = task_id("task:x");
    let task = world.task(&id).await;
    assert_eq!(task["status"], "running");
    assert_eq!(task["origin"], "app_owned");
    assert_eq!(task["completionWake"], "always");
    assert_eq!(task["childThreadId"], child_of("x"));
    assert_eq!(task["modelSelection"], codex());
    assert_eq!(task["title"], Value::Null);
    let node = world.row("a", "nodes", &id).await;
    assert_eq!(node["parentNodeId"], run["rootNodeId"]);
    assert_eq!(node["countsForRun"], false);
    let item = json!("turn-item:delegated-task:task%3Ax");
    let item = world.row("a", "turnItems", &item).await;
    assert_eq!(item["providerTurnId"], "turn:a:1");
    assert_eq!(item["providerThreadId"], run["providerThreadId"]);
    assert_eq!(item["subagentId"], id);
    assert_eq!(item["title"], "Do x");

    let child = world.projection(&child_of("x")).await;
    let sent = &list(&child, "messages")[0];
    assert_eq!(sent["text"], "Do x");
    assert_eq!(sent["senderThreadId"], "a");
    let spawn = &list(&child, "contextTransfers")[0];
    assert_eq!(spawn["type"], "subagent_spawn");
    assert_eq!(spawn["status"], "consumed");
    assert_eq!(spawn["targetRunId"], list(&child, "runs")[0]["id"]);
    let point = &spawn["sourcePoint"];
    assert_eq!(point["providerThreadRef"]["nativeId"], "native:a");
    assert_eq!(point["providerTurnRef"]["nativeId"], "turn:a:1");
    assert_eq!(point["turnItemId"], item["id"]);
}

#[tokio::test]
async fn the_same_request_starts_one_task() {
    let (world, run) = working().await;
    let asked = request(&run, "x", json!({}));
    let started = world.race(&[asked.clone(), asked.clone()]).await;
    assert!(started.iter().any(Result::is_ok), "{started:?}");
    world.dispatch(&asked).await.unwrap();
    assert_eq!(tasks(&world).await, 1);
    let child = world.projection(&child_of("x")).await;
    assert_eq!(list(&child, "runs").len(), 1);
    assert_eq!(list(&child, "messages").len(), 1);
    let starts = world.effects("task:x").await;
    let starts = starts.iter().filter(|effect| {
        matches!(
            effect.request,
            OrchestrationEffectRequestV2::ProviderTurnStart { .. }
        )
    });
    assert_eq!(starts.count(), 1);
    // Another request for the same work is another task.
    world
        .dispatch(&request(&run, "y", json!({})))
        .await
        .unwrap();
    assert_eq!(tasks(&world).await, 2);
}

#[tokio::test]
async fn a_task_with_a_folder_of_its_own_waits_for_it() {
    let (world, run) = working().await;
    let tree = json!({"branch": "feature/parent", "worktreePath": "/work/tree"});
    world.set_thread("a", tree).await;
    let own = json!({"workspaceStrategy": {"type": "worktree", "baseRef": "main"}});
    world.dispatch(&request(&run, "x", own)).await.unwrap();
    let child = world.thread(&child_of("x")).await;
    assert_eq!(child["branch"], Value::Null);
    assert_eq!(child["worktreePath"], Value::Null);
    assert_eq!(world.run(&child_of("x"), 1).await["status"], "preparing");
    let started: Vec<_> = world
        .effects("task:x")
        .await
        .into_iter()
        .filter(|effect| {
            matches!(
                effect.request,
                OrchestrationEffectRequestV2::ProviderTurnStart { .. }
            )
        })
        .collect();
    assert!(started.is_empty(), "{started:?}");
}

#[tokio::test]
async fn a_task_of_a_task_belongs_to_the_same_root() {
    let (world, run) = working().await;
    world
        .dispatch(&request(&run, "x", json!({})))
        .await
        .unwrap();
    let child_run = world.running(&child_of("x"), 1).await;
    let nested = request(&child_run, "y", json!({"runtimeMode": "approval-required"}));
    world.dispatch(&nested).await.unwrap();
    let grandchild = world.thread(&child_of("y")).await;
    let lineage = json!({
        "parentThreadId": child_of("x"),
        "relationshipToParent": "subagent",
        "rootThreadId": "a",
    });
    assert_eq!(grandchild["lineage"], lineage);
    assert_eq!(grandchild["runtimeMode"], "approval-required");
    assert_eq!(tasks(&world).await, 1);
}

#[tokio::test]
async fn refuses_a_run_that_cannot_wait_for_a_task() {
    let (world, run) = working().await;
    world
        .dispatch(&request(&run, "x", json!({"modelSelection": claude()})))
        .await
        .unwrap();
    let child_run = world.run(&child_of("x"), 1).await;
    let run_id = run["id"].as_str().unwrap();
    let foreign = json!({"parentNodeId": child_run["rootNodeId"]});
    assert_eq!(
        refusal(&world, &request(&run, "foreign", foreign)).await,
        format!(
            "Parent node {} is not part of active run {run_id}.",
            child_run["rootNodeId"].as_str().unwrap()
        )
    );
    let unknown = request(&run, "unknown", json!({"parentRunId": "none"}));
    assert_eq!(
        refusal(&world, &unknown).await,
        "Parent run none is not active."
    );
    let nowhere = json!({"modelSelection": {"instanceId": "nowhere", "model": "m"}});
    let error = world.refused(&request(&run, "nowhere", nowhere)).await;
    let OrchestratorError::ProviderAdapter {
        command_id,
        provider_instance_id,
        ..
    } = error
    else {
        panic!("{error}");
    };
    assert_eq!(command_id, "task:nowhere");
    assert_eq!(provider_instance_id, "nowhere");

    world.stop_requested("a", &run).await;
    assert_eq!(
        refusal(&world, &request(&run, "stopping", json!({}))).await,
        format!("Parent run {run_id} is stopping.")
    );
    assert_eq!(tasks(&world).await, 1);
    for id in ["foreign", "unknown", "nowhere", "stopping"] {
        assert!(world.effects(&format!("task:{id}")).await.is_empty());
    }
    assert_eq!(
        world
            .rows("SELECT thread_id FROM orchestration_v2_projection_threads")
            .await
            .len(),
        2
    );
}

/// The provider's own background subagent still calls tools after the turn that started it.
#[tokio::test]
async fn a_background_subagent_delegates_after_its_run_ended() {
    let (world, run) = working().await;
    let run_id = run["id"].as_str().unwrap();
    let not_active = format!("Parent run {run_id} is not active.");
    world.ended("a", 1, "completed").await;
    let alone = request(&run, "alone", json!({}));
    assert_eq!(refusal(&world, &alone).await, not_active);

    let native = json!({
        "status": "running",
        "completedAt": null,
        "subagentId": "node:native",
        "origin": "provider_native",
        "driver": "codex",
        "providerInstanceId": "codex",
        "childThreadId": null,
        "nativeItemRef": {"driver": "codex", "nativeId": "native-task", "strength": "strong"},
        "prompt": "Review",
        "title": "Review",
        "result": null,
    });
    world.item("a", 1, "subagent", native).await;
    let provider_thread = &run["providerThreadId"];
    let mut provider_thread = world.row("a", "providerThreads", provider_thread).await;
    provider_thread["pendingBackgroundTasks"] =
        json!([{"taskId": "native-task", "kind": "subagent", "description": "Review"}]);
    world
        .write(vec![json!({
            "type": "provider-thread.updated",
            "threadId": "a",
            "payload": provider_thread,
        })])
        .await;
    world
        .dispatch(&request(&run, "x", json!({"modelSelection": claude()})))
        .await
        .unwrap();
    assert_eq!(world.task(&task_id("task:x")).await["runId"], run["id"]);

    // A later run is what works now, so the ended one no longer speaks for the thread.
    world.dispatch(&message("a", "2", json!({}))).await.unwrap();
    let late = refusal(&world, &request(&run, "late", json!({}))).await;
    assert_eq!(late, not_active);
}

#[tokio::test]
async fn a_task_starts_at_the_time_that_its_request_names() {
    let (world, run) = working().await;
    let asked = request(&run, "x", json!({"createdAt": "2026-04-30T10:00:00Z"}));
    let started = world.dispatch(&asked).await.unwrap();
    let at = "2026-04-30T10:00:00.000Z";
    assert_eq!(world.task(&task_id("task:x")).await["startedAt"], at);
    assert_eq!(world.thread(&child_of("x")).await["createdAt"], at);
    assert_eq!(started.stored_events[0]["event"]["occurredAt"], at);
}

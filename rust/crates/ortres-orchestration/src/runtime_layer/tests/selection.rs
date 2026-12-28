//! The model of a queued scheduled delivery when the thread moves while it waits.

use pretty_assertions::assert_eq;

use super::provider::ALTERNATE;
use super::*;
use crate::orchestrator::world::commands::codex;

/// Thread `a` with a scheduled delivery held behind a turn that was stopped.
async fn held(fields: Value) -> World {
    let world = World::new().await;
    let tree = world.folder.directory("tree");
    world
        .dispatch(create("a", json!({"worktreePath": tree})))
        .await;
    world
        .dispatch(message("a", "active", json!({"modelSelection": codex()})))
        .await;
    let task = json!({"scheduledTaskId": "task"});
    let scheduled = queue("a", "scheduled", spread(&task, fields));
    world.dispatch(scheduled).await;
    assert_eq!(world.run_of("a", "scheduled").await["status"], "queued");
    let active = world.run_of("a", "active").await;
    let stop = json!({"runId": active["id"], "holdQueue": true});
    world.dispatch(on("a", "run.interrupt", stop)).await;
    world
}

/// Moves thread `a` to `selection`, and starts its queue again. Answers the thread's projection.
async fn resumed_on(world: &World, selection: &Value) -> Value {
    let select = json!({"modelSelection": selection});
    let select = on("a", "thread.model-selection.set", select);
    world.dispatch(select).await;
    world.dispatch(on("a", "queue.resume", json!({}))).await;
    let orchestrator = &world.runtime.orchestrator;
    orchestrator.resume_queued_runs().await.unwrap();
    assert_eq!(world.run_of("a", "scheduled").await["status"], "starting");
    world.projection("a").await
}

fn instance_of_attempt<'a>(projection: &'a Value, run: &Value) -> &'a Value {
    let attempt_id = text(run, "activeAttemptId");
    &find(list(projection, "attempts"), attempt_id).unwrap()["providerInstanceId"]
}

// apps/server/src/orchestration-v2/runtimeLayer.test.ts:10705
#[tokio::test]
async fn starts_a_queued_scheduled_delivery_on_a_selection_set_while_it_waited() {
    let effort = json!([{"id": "reasoningEffort", "value": "high"}]);
    for newer in [
        json!({"instanceId": "codex", "model": "gpt-5.5", "options": effort}),
        json!({"instanceId": ALTERNATE, "model": "gpt-5.5"}),
    ] {
        let world = held(json!({})).await;
        let queued = world.run_of("a", "scheduled").await;
        assert_eq!(queued["modelSelection"], codex());
        let after = resumed_on(&world, &newer).await;
        let delivered = world.run_of("a", "scheduled").await;
        assert_eq!(delivered["modelSelection"], newer);
        assert_eq!(
            *instance_of_attempt(&after, &delivered),
            newer["instanceId"]
        );
        assert_eq!(after["thread"]["modelSelection"], newer);
        assert_eq!(after["thread"]["providerInstanceId"], newer["instanceId"]);
    }
}

// apps/server/src/orchestration-v2/runtimeLayer.test.ts:10796
#[tokio::test]
async fn starts_a_scheduled_delivery_that_pinned_a_model_on_its_pin() {
    let pinned = json!({"instanceId": "codex", "model": "gpt-5.5"});
    let world = held(json!({"modelSelection": pinned})).await;
    let moved = json!({"instanceId": ALTERNATE, "model": "gpt-5.5"});
    let after = resumed_on(&world, &moved).await;
    let delivered = world.run_of("a", "scheduled").await;
    assert_eq!(delivered["modelSelection"], pinned);
    assert_eq!(*instance_of_attempt(&after, &delivered), "codex");
    assert_eq!(after["thread"]["modelSelection"], pinned);
}

// apps/server/src/orchestration-v2/runtimeLayer.test.ts:10887
#[tokio::test]
async fn starts_a_fresh_scheduled_delivery_on_a_new_provider_thread_after_a_switch() {
    let world = held(json!({"freshContext": true})).await;
    let reserved = world.run_of("a", "scheduled").await["providerThreadId"].clone();
    let switched = json!({"instanceId": ALTERNATE, "model": "gpt-5.5"});
    let after = resumed_on(&world, &switched).await;
    let delivered = world.run_of("a", "scheduled").await;
    assert_eq!(delivered["freshContext"], true);
    assert_ne!(delivered["providerThreadId"], reserved);
    let instance_of = |id: &Value| {
        let provider_thread = find(list(&after, "providerThreads"), id.as_str());
        provider_thread.unwrap()["providerInstanceId"].clone()
    };
    assert_eq!(instance_of(&delivered["providerThreadId"]), ALTERNATE);
    assert_eq!(instance_of(&reserved), "codex");
}

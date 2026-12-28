//! "Edit from here", from the command to the provider.

use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2RollbackTarget;
use pretty_assertions::assert_eq;

use super::*;
use crate::checkpoint_rollback_service::ROLLBACK_FAILED_MESSAGE;

fn rollback(command_id: &str, checkpoint: &Value, fields: Value) -> Value {
    let command = json!({
        "commandId": command_id,
        "checkpointId": checkpoint["id"],
        "scopeId": checkpoint["scopeId"],
    });
    on("a", "checkpoint.rollback", spread(&command, fields))
}

fn conversation_only(command_id: &str, checkpoint: &Value) -> Value {
    rollback(command_id, checkpoint, json!({"restoreFiles": false}))
}

/// The checkpoint after run `ordinal`, or the one before all runs.
async fn checkpoint(world: &World, ordinal: i64) -> Value {
    let projection = world.projection("a").await;
    let mut checkpoints = list(&projection, "checkpoints").iter();
    let of_ordinal = checkpoints.find(|checkpoint| checkpoint["ordinalWithinScope"] == ordinal);
    of_ordinal.unwrap().clone()
}

async fn sends(world: &World, id: &str) {
    world.dispatch(message("a", id, json!({}))).await;
    world.work().await;
}

// apps/server/src/orchestration-v2/runtimeLayer.test.ts:1463
#[tokio::test]
async fn projects_a_rollback_that_fails_every_attempt_and_clears_it_on_the_next_one() {
    let world = World::new().await;
    world.dispatch(create("a", json!({}))).await;
    sends(&world, "1").await;
    let start = checkpoint(&world, 0).await;
    world.provider.fails_rollback.store(true, Ordering::SeqCst);
    world.dispatch(conversation_only("rollback", &start)).await;
    for _ in 0..5 {
        world.work().await;
        world.advance(30_000);
    }
    assert_eq!(world.provider.rollbacks.lock().unwrap().len(), 5);
    assert_eq!(
        world.effect_statuses("rollback").await,
        [OrchestrationEffectStatusV2::Failed]
    );
    let failure = json!({"requestId": "rollback", "message": ROLLBACK_FAILED_MESSAGE});
    let failed = world.projection("a").await;
    assert_eq!(failed["thread"]["rollbackFailure"], failure);
    assert_eq!(world.run_statuses("a").await, ["completed"]);

    world.provider.fails_rollback.store(false, Ordering::SeqCst);
    world.dispatch(conversation_only("retry", &start)).await;
    let retried = world.projection("a").await;
    assert_eq!(retried["thread"]["rollbackFailure"], Value::Null);
    world.work().await;
    assert_eq!(world.run_statuses("a").await, ["rolled_back"]);
}

/// The rewind to before the first message, and the turns that the provider was told to forget.
async fn rewind(world: &World, command_id: &str, start: &Value) -> Vec<Value> {
    world.dispatch(conversation_only(command_id, start)).await;
    world.work().await;
    assert_eq!(
        world.effect_statuses(command_id).await,
        [OrchestrationEffectStatusV2::Succeeded]
    );
    let projection = world.projection("a").await;
    let mut runs = list(&projection, "runs").iter();
    assert!(runs.all(|run| run["status"] == "rolled_back"));
    let provider_thread = &list(&projection, "providerThreads")[0];
    assert_eq!(provider_thread["lastRunOrdinal"], Value::Null);
    let native_id = &provider_thread["nativeThreadRef"]["nativeId"];
    assert_eq!(native_id, "native:rewound");
    assert_eq!(projection["thread"]["rollbackFailure"], Value::Null);
    let rollbacks = world.provider.rollbacks.lock().unwrap();
    let asked = rollbacks.last().unwrap();
    assert!(matches!(
        asked.target,
        ProviderAdapterV2RollbackTarget::ThreadStart { .. }
    ));
    let turns = asked.provider_thread_turns.iter();
    turns.map(|turn| turn["runAttemptId"].clone()).collect()
}

// apps/server/src/orchestration-v2/runtimeLayer.test.ts:1491
#[tokio::test]
async fn repeatedly_rewinds_a_conversation_without_git() {
    let world = World::new().await;
    world.host.without_git.store(true, Ordering::SeqCst);
    let tree = world.folder.directory("tree");
    world
        .dispatch(create("a", json!({"worktreePath": tree})))
        .await;
    sends(&world, "1").await;
    sends(&world, "2").await;
    let first = world.run_of("a", "1").await;
    let second = world.run_of("a", "2").await;
    let start = checkpoint(&world, 0).await;
    let after_first = checkpoint(&world, 1).await;
    assert_eq!(after_first["runId"], first["id"]);
    for (index, checkpoint) in [&start, &after_first].into_iter().enumerate() {
        for fields in [json!({}), json!({"restoreFiles": true})] {
            let command = rollback(&format!("files:{index}:{fields}"), checkpoint, fields);
            world.refusal(command).await;
        }
    }
    assert!(world.provider.rollbacks.lock().unwrap().is_empty());

    let forgotten = rewind(&world, "rewind", &start).await;
    let attempts = [&first, &second].map(|run| run["activeAttemptId"].clone());
    assert_eq!(forgotten, attempts);
    let discarded = checkpoint(&world, 2).await;
    world
        .refusal(conversation_only("discarded", &discarded))
        .await;
    assert_eq!(world.provider.rollbacks.lock().unwrap().len(), 1);

    sends(&world, "again").await;
    let again = world.run_of("a", "again").await;
    assert!(again["ordinal"].as_i64() > second["ordinal"].as_i64());
    let forgotten = rewind(&world, "rewind-again", &start).await;
    assert_eq!(forgotten, [again["activeAttemptId"].clone()]);
    assert_eq!(world.provider.rollbacks.lock().unwrap().len(), 2);
    assert_eq!(
        world.provider.prompts(),
        ["Text of 1", "Text of 2", "Text of again"]
    );
}

fn stored_types(result: &OrchestratorV2DispatchResult) -> Vec<&str> {
    let stored = result.stored_events.iter();
    stored
        .map(|stored| text(&stored["event"], "type").unwrap())
        .collect()
}

const ACCEPTED: [&str; 2] = ["thread.metadata-updated", "checkpoint.rollback-requested"];

// apps/server/src/orchestration-v2/runtimeLayer.test.ts:1713
#[tokio::test]
async fn rejects_non_ready_rollback_targets_before_persisting_events_or_effects() {
    let world = World::new().await;
    let tree = world.folder.directory("above/tree");
    world
        .dispatch(create("a", json!({"worktreePath": tree})))
        .await;
    world.dispatch(message("a", "1", json!({}))).await;
    let projection = world.projection("a").await;
    let scope = &list(&projection, "checkpointScopes")[0];
    let target = json!({
        "id": "target",
        "threadId": "a",
        "scopeId": scope["id"],
        "runId": null,
        "nodeId": scope["nodeId"],
        "parentCheckpointId": null,
        "ordinalWithinScope": 0,
        "appRunOrdinal": null,
        "ref": "refs/target",
        "status": "ready",
        "files": [],
        "capturedAt": world.iso(),
    });
    let seed = async |status: &str| {
        let event = json!({
            "type": "checkpoint.captured",
            "threadId": "a",
            "payload": spread(&target, json!({"status": status})),
        });
        world.write(vec![event], Vec::new()).await;
    };
    for status in ["missing", "error", "stale"] {
        seed(status).await;
        assert_eq!(
            world.refusal(rollback(status, &target, json!({}))).await,
            format!("Checkpoint target is {status} and cannot be restored.")
        );
        if status == "error" {
            // A failed capture still pins the conversation.
            let command = conversation_only("error-conversation", &target);
            assert_eq!(stored_types(&world.dispatch(command).await), ACCEPTED);
        }
    }

    seed("ready").await;
    let accepted = world.dispatch(rollback("ready", &target, json!({}))).await;
    assert_eq!(stored_types(&accepted), ACCEPTED);
    let effects = world.effects("ready").await;
    let types: Vec<_> = effects
        .iter()
        .map(|effect| effect.request.type_name())
        .collect();
    assert_eq!(types, ["provider-thread.rollback"]);

    let above = world.folder.directory("above");
    let owner = create("above", json!({"worktreePath": above}));
    world.dispatch(owner).await;
    let overlap = world.refusal(rollback("overlap", &target, json!({}))).await;
    assert!(overlap.contains("isolated worktree"), "{overlap}");
    let share = on("a", "thread.metadata.update", json!({"worktreePath": null}));
    world.dispatch(share).await;
    let shared = world.refusal(rollback("shared", &target, json!({}))).await;
    assert!(shared.contains("isolated worktree"), "{shared}");
    let command = conversation_only("conversation", &target);
    assert_eq!(stored_types(&world.dispatch(command).await), ACCEPTED);

    world.dispatch(on("a", "thread.delete", json!({}))).await;
    let deleted = conversation_only("deleted", &target);
    assert_eq!(world.refusal(deleted).await, "Thread a is deleted.");
}

//! Queued and steered messages, from the command to the provider.

use pretty_assertions::assert_eq;

use super::*;

// apps/server/src/orchestration-v2/runtimeLayer.test.ts:8838
#[tokio::test]
async fn queued_messages_reach_the_provider_one_by_one_and_once() {
    let world = World::new().await;
    world.provider.hold_turns();
    world.dispatch(create("a", json!({}))).await;
    world.dispatch(message("a", "1", json!({}))).await;
    world.dispatch(queue("a", "2", json!({}))).await;
    world.work().await;
    world.dispatch(queue("a", "3", json!({}))).await;
    world.work().await;
    assert_eq!(world.provider.prompts(), ["Text of 1"]);
    assert_eq!(
        world.run_statuses("a").await,
        ["running", "queued", "queued"]
    );

    world.provider.finish();
    world.work().await;
    assert_eq!(world.provider.prompts(), ["Text of 1", "Text of 2"]);
    assert_eq!(
        world.run_statuses("a").await,
        ["completed", "running", "queued"]
    );

    world.provider.finish();
    world.work().await;
    world.provider.finish();
    world.work().await;
    let texts = ["Text of 1", "Text of 2", "Text of 3"];
    assert_eq!(world.provider.prompts(), texts);
    assert_eq!(world.run_statuses("a").await, ["completed"; 3]);
    let projection = world.projection("a").await;
    assert_eq!(
        answers(&projection),
        texts.map(|text| format!("Answer to {text}"))
    );
}

/// A client that lost the answer sends its command again.
#[tokio::test]
async fn a_message_sent_twice_reaches_the_provider_once() {
    let world = World::new().await;
    world.dispatch(create("a", json!({}))).await;
    let first = world.dispatch(message("a", "1", json!({}))).await;
    world.work().await;
    let again = world.dispatch(message("a", "1", json!({}))).await;
    world.work().await;
    assert!(again.replayed);
    assert_eq!(again.sequence, first.sequence);
    assert_eq!(world.provider.prompts(), ["Text of 1"]);
    assert_eq!(world.run_statuses("a").await, ["completed"]);
}

// apps/server/src/orchestration-v2/runtimeLayer.test.ts:1919
#[tokio::test]
async fn a_message_joins_the_running_turn_and_after_it_starts_a_turn_of_its_own() {
    let world = World::new().await;
    world.provider.hold_turns();
    world.dispatch(create("a", json!({}))).await;
    world.dispatch(message("a", "1", json!({}))).await;
    world.work().await;
    let steer = message("a", "2", json!({"deliveryIntent": "auto"}));
    world.dispatch(steer.clone()).await;
    world.dispatch(steer).await;
    world.work().await;
    assert_eq!(*world.provider.steers.lock().unwrap(), ["Text of 2"]);
    assert_eq!(world.provider.prompts(), ["Text of 1"]);
    let projection = world.projection("a").await;
    let run = world.run_of("a", "1").await;
    let steered = find(list(&projection, "messages"), Some("message:2")).unwrap();
    assert_eq!(steered["runId"], run["id"]);

    world.provider.finish();
    world.work().await;
    let next = message("a", "3", json!({"deliveryIntent": "restart"}));
    world.dispatch(next).await;
    world.work().await;
    assert_eq!(world.provider.prompts(), ["Text of 1", "Text of 3"]);
    assert_eq!(world.provider.steers.lock().unwrap().len(), 1);
    assert_eq!(world.run_statuses("a").await, ["completed", "running"]);
}

/// The turn ends between the command and the worker that delivers it.
#[tokio::test]
async fn a_message_for_a_turn_that_just_ended_gets_a_turn_of_its_own() {
    let world = World::new().await;
    world.provider.hold_turns();
    world.dispatch(create("a", json!({}))).await;
    world.dispatch(message("a", "1", json!({}))).await;
    world.work().await;
    let steer = message("a", "2", json!({"deliveryIntent": "auto"}));
    world.dispatch(steer).await;
    world.provider.finish();
    world.work().await;
    assert!(world.provider.steers.lock().unwrap().is_empty());
    assert_eq!(world.provider.prompts(), ["Text of 1", "Text of 2"]);
}

#[tokio::test]
async fn a_message_that_restarts_the_running_turn_stops_it_and_is_sent_once() {
    let world = World::new().await;
    world.provider.hold_turns();
    world.dispatch(create("a", json!({}))).await;
    world.dispatch(message("a", "1", json!({}))).await;
    world.work().await;
    let restart = message("a", "2", json!({"deliveryIntent": "restart"}));
    world.dispatch(restart).await;
    world.work().await;
    assert_eq!(world.provider.interrupted.lock().unwrap().len(), 1);
    assert!(world.provider.steers.lock().unwrap().is_empty());
    assert_eq!(world.provider.prompts(), ["Text of 1", "Text of 2"]);

    world.provider.finish();
    world.work().await;
    let projection = world.projection("a").await;
    assert_eq!(answers(&projection), ["Answer to Text of 2"]);
    let mut runs = list(&projection, "runs").iter();
    assert!(runs.all(|run| run["status"] != "running" && run["status"] != "starting"));
}

// apps/server/src/orchestration-v2/runtimeLayer.test.ts:11146
#[tokio::test]
async fn the_queue_starts_before_a_send_that_arrives_as_the_active_run_ends() {
    for worktree_failed in [false, true] {
        let world = World::new().await;
        let tree = world.folder.directory("tree");
        world
            .dispatch(create("a", json!({"worktreePath": tree})))
            .await;
        let server = json!({"createdBy": "agent", "creationSource": "server"});
        world.dispatch(message("a", "1", server.clone())).await;
        world.dispatch(queue("a", "2", server.clone())).await;
        let active = world.run_of("a", "1").await;
        assert_eq!(world.run_of("a", "2").await["status"], "queued");

        let now = world.iso();
        let mut events = Vec::new();
        let ended = if worktree_failed {
            // A failed worktree setup leaves the thread without its worktree.
            let thread = world.projection("a").await["thread"].clone();
            events.push(json!({
                "type": "thread.metadata-updated",
                "threadId": "a",
                "payload": spread(&thread, json!({"worktreePath": null})),
            }));
            json!({
                "status": "failed",
                "workspacePreparation": {"type": "worktree", "baseRef": "main"},
                "startedAt": null,
                "completedAt": now,
            })
        } else {
            json!({"status": "completed", "startedAt": now, "completedAt": now})
        };
        events.push(json!({
            "type": "run.updated",
            "threadId": "a",
            "runId": active["id"],
            "nodeId": active["rootNodeId"],
            "providerInstanceId": active["providerInstanceId"],
            "payload": spread(&active, ended),
        }));
        // The send takes the thread before the reaction to the end of the run does.
        world.store(None, events, Vec::new()).await;
        let newer = if worktree_failed {
            queue("a", "3", server)
        } else {
            message("a", "3", server)
        };
        world.dispatch(newer).await;
        assert_eq!(world.run_of("a", "3").await["status"], "queued");

        turns().await;
        let queued = world.run_of("a", "2").await;
        if worktree_failed {
            // Without a worktree the queue stays held instead of running in the project checkout.
            assert_eq!(queued["status"], "queued");
            assert_eq!(queued["queueHeld"], true);
        } else {
            assert_eq!(queued["status"], "starting");
        }
    }
}

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use futures::future::{join, join3};
use serde_json::{Value, json};

use crate::orchestrator::helpers::list;
use crate::orchestrator::world::{World, create, message, on};

/// A side chat of `parent`, as `thread.fork` stores it.
async fn side_chat(world: &World, parent: &str, id: &str) {
    let create = create(id, json!({}));
    world.dispatch(&create).await.unwrap();
    let mut thread = world.thread(id).await;
    thread["lineage"] = json!({
        "parentThreadId": parent,
        "relationshipToParent": "fork",
        "rootThreadId": parent,
        "sideChat": true,
    });
    let transfer_id = format!("context-transfer:{id}");
    let now = world.iso();
    let transfer = json!({
        "id": transfer_id,
        "type": "fork",
        "sourceThreadId": parent,
        "targetThreadId": id,
        "sourcePoint": {"threadId": parent},
        "basePoint": null,
        "sourceProviderInstanceId": "codex",
        "targetProviderInstanceId": null,
        "targetRunId": null,
        "status": "pending",
        "resolution": null,
        "createdBy": "user",
        "error": null,
        "createdAt": now,
        "updatedAt": now,
        "consumedAt": null,
    });
    world
        .write(vec![
            json!({"type": "thread.metadata-updated", "threadId": id, "payload": thread}),
            json!({"type": "context-transfer.created", "threadId": id, "payload": transfer}),
        ])
        .await;
}

/// A fork from a side chat onto its parent used to lock the side chat, then the parent: the
/// reverse of the parent delete's order.
#[tokio::test]
async fn a_parent_delete_and_a_fork_from_its_side_chat_onto_the_parent_do_not_deadlock() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    side_chat(&world, "a", "side").await;
    let fork_back = json!({
        "type": "thread.fork",
        "commandId": "fork-back",
        "sourceThreadId": "side",
        "targetThreadId": "a",
        "sourcePoint": {"type": "latest_stable"},
        "sideChat": true,
        "createdBy": "user",
        "creationSource": "web",
    });
    let delete = on("a", "thread.delete", json!({}));
    // Both wait for the parent: the delete first, the fork with every lock it takes before.
    let held = world
        .thread_dispatch
        .with_lock("a".to_owned(), world.turns());
    let commands = join3(
        held,
        world.orchestrator.dispatch(&delete),
        world.orchestrator.dispatch(&fork_back),
    );
    let ((), deleted, forked) = world.ends(commands).await;
    deleted.unwrap();
    assert!(forked.is_err());
    assert!(world.thread("a").await["deletedAt"].is_string());
    assert!(world.thread("side").await["deletedAt"].is_string());
}

#[tokio::test]
async fn a_user_message_dispatched_first_stays_run_1_when_its_lineage_read_is_slow() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    let defer = json!({"dispatchMode": {"type": "defer_start"}});
    let user = message("a", "user", defer.clone());
    // Agent messages skip the lineage read, so this one would take a free thread lock first.
    let mut agent = message("a", "agent", defer);
    agent["createdBy"] = json!("agent");
    agent["creationSource"] = json!("server");
    let results = world.race(&[user, agent]).await;
    results[0].as_ref().unwrap();
    let projection = world.projection("a").await;
    let runs = list(&projection, "runs");
    assert_eq!(runs[0]["userMessageId"], "message:user");
}

/// Commands of two threads do not wait for each other, and one of a busy thread does.
#[tokio::test]
async fn a_command_waits_only_for_its_own_thread() {
    let world = World::new().await;
    for thread_id in ["a", "b"] {
        world.dispatch(&create(thread_id, json!({}))).await.unwrap();
    }
    let visit = |id: &str| {
        let fields = json!({"visitedAt": "2026-07-24T01:00:00.000Z"});
        on(id, "thread.visit", fields)
    };
    let busy = world.thread_dispatch.with_lock("a".to_owned(), async {
        world.turns().await;
        assert_eq!(world.thread("a").await["lastVisitedAt"], Value::Null);
        world.dispatch(&visit("b")).await.unwrap();
    });
    let visit_a = visit("a");
    let ((), visited) = join(busy, world.orchestrator.dispatch(&visit_a)).await;
    visited.unwrap();
    assert!(world.thread("a").await["lastVisitedAt"].is_string());
}

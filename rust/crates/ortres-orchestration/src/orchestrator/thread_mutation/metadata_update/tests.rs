#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::{Value, json};

use crate::orchestrator::helpers::spread;
use crate::orchestrator::world::{World, create, on};

fn update(command_id: &str, fields: Value) -> Value {
    let command = on("a", "thread.metadata.update", fields);
    spread(&command, json!({"commandId": command_id}))
}

/// "keeps a thread's agent profile until metadata clears it".
#[tokio::test]
async fn keeps_the_agent_profile_until_it_is_cleared() {
    let world = World::new().await;
    let profiled = json!({"agentProfileId": "reviewer"});
    world.dispatch(&create("a", profiled)).await.unwrap();

    let rename = update("rename", json!({"title": "Renamed"}));
    world.dispatch(&rename).await.unwrap();
    assert_eq!(world.thread("a").await["agentProfileId"], "reviewer");

    let clear = update("clear", json!({"agentProfileId": null}));
    world.dispatch(&clear).await.unwrap();
    assert!(world.thread("a").await.get("agentProfileId").is_none());
}

/// "arms and clears the regeneration marker through metadata commands".
#[tokio::test]
async fn arms_and_clears_the_title_regeneration_marker() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    let arm = |id: &str| update(id, json!({"regenerateTitle": true}));

    world.dispatch(&arm("first")).await.unwrap();
    let armed = world.thread("a").await;
    assert_eq!(armed["titleRegeneration"]["requestId"], "first");
    let effects: Vec<Value> = world
        .effects("first")
        .await
        .iter()
        .map(|effect| serde_json::to_value(&effect.request).unwrap())
        .collect();
    let generate = json!({"type": "thread-title.generate", "kind": {"type": "regenerate"}});
    assert_eq!(effects, [generate]);

    let abandon = update("abandon", json!({"regenerateTitle": false}));
    world.dispatch(&abandon).await.unwrap();
    assert!(world.thread("a").await["titleRegeneration"].is_null());

    world.dispatch(&arm("second")).await.unwrap();
    let rename = update("rename", json!({"title": "Manual title"}));
    world.dispatch(&rename).await.unwrap();
    let renamed = world.thread("a").await;
    assert_eq!(renamed["title"], "Manual title");
    assert!(renamed["titleRegeneration"].is_null());
}

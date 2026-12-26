#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::{Value, json};

use crate::orchestrator::OrchestratorV2DispatchResult;
use crate::orchestrator::helpers::spread;
use crate::orchestrator::world::{World, create, on};
use ortres_store::shell_thread_rows::ShellRowOptions;

async fn visit(world: &World, id: &str, fields: Value) -> OrchestratorV2DispatchResult {
    let command = spread(
        &on("a", "thread.visit", fields),
        json!({"commandId": format!("visit:{id}")}),
    );
    world.dispatch(&command).await.unwrap()
}

#[tokio::test]
async fn carries_the_visited_watermark_through_the_shell_projection() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    let created = world.thread("a").await;
    assert_eq!(created["lastVisitedAt"], Value::Null);

    let visited_at = "2026-07-24T01:00:00.000Z";
    let first = visit(&world, "first", json!({"visitedAt": visited_at})).await;
    let visited = world.thread("a").await;
    assert_eq!(visited["lastVisitedAt"], visited_at);
    assert_eq!(visited["updatedAt"], created["updatedAt"]);
    // A visit stores read state, not a copy of the thread.
    let payload = &first.stored_events[0]["event"]["payload"];
    assert_eq!(*payload, json!({"lastVisitedAt": visited_at}));

    // A stale visit with no open changes nothing, so it stores nothing.
    let stale = visit(
        &world,
        "stale",
        json!({"visitedAt": "2026-07-24T00:30:00.000Z"}),
    )
    .await;
    assert_eq!(stale.stored_events, Vec::<Value>::new());
    assert_eq!(world.thread("a").await["lastVisitedAt"], visited_at);

    let shells = world
        .orchestrator
        .get_shell_snapshot(&ShellRowOptions::default())
        .await
        .unwrap();
    let shell = &shells["threads"][0];
    assert_eq!(shell["lastVisitedAt"], visited_at);
    assert_eq!(shell["updatedAt"], created["updatedAt"]);
}

#[tokio::test]
async fn counts_opens_on_the_server_clock_merges_quick_reopens_and_keeps_picked_queries() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    // A client clock far in the past must not move the open time.
    let visited = |fields: Value| {
        let past = json!({"visitedAt": "2000-01-01T00:00:00.000Z"});
        spread(&past, fields)
    };
    let opens = async || world.shell("a").await.unwrap()["opens"].clone();

    let open = visited(json!({"opened": true, "searchQuery": "  Upl "}));
    visit(&world, "1", open).await;
    let start = world.clock_millis();
    let first = json!({"query": "upl", "at": start});
    assert_eq!(
        opens().await,
        json!({"openedAt": start, "score": 1, "picks": [first]})
    );

    world.advance(59_000);
    let open = visited(json!({"opened": true, "searchQuery": "Uploadthing docs"}));
    visit(&world, "2", open).await;
    let second = json!({"query": "uploadthing docs", "at": start + 60_000});
    assert_eq!(
        opens().await,
        json!({"openedAt": start, "score": 1, "picks": [second, first]})
    );

    let fourteen_days = 14 * 24 * 60 * 60_000;
    world.advance(fourteen_days - 2000);
    visit(&world, "3", visited(json!({}))).await;
    visit(&world, "4", visited(json!({"opened": true}))).await;
    let later = opens().await;
    let half_lives = f64::from(14 * 24 * 60 + 1) / f64::from(14 * 24 * 60);
    let score = 1.0 + 2f64.powf(-half_lives);
    assert!(
        (later["score"].as_f64().unwrap() - score).abs() < 1e-9,
        "{later}"
    );
    assert_eq!(later["openedAt"], world.clock_millis());
    // Opening without a query keeps each pick and its time.
    assert_eq!(later["picks"], json!([second, first]));
}

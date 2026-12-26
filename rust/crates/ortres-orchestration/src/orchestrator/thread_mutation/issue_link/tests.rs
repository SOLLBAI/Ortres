#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::{Value, json};

use crate::orchestrator::helpers::{list, spread};
use crate::orchestrator::world::{PROJECT, World, create, on};

/// "links an issue, syncs its snapshot, and unlinks it".
#[tokio::test]
async fn links_an_issue_once_and_unlinks_it() {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    let key = json!({
        "tracker": "github",
        "host": "GitHub.com",
        "scope": "Pingdotgg/T3code",
        "key": "42",
    });
    let details = json!({
        "projectId": PROJECT,
        "url": "https://github.com/pingdotgg/t3code/issues/42",
        "displayKey": "#42",
        "title": "Issue links",
        "source": "manual",
    });
    let link = on("a", "thread.issue.link", spread(&key, details.clone()));
    world.dispatch(&link).await.unwrap();
    // A second link of the same issue, spelled differently, is a no-op.
    let again = json!({
        "commandId": "again",
        "host": "github.com",
        "scope": "pingdotgg/t3code",
        "title": "Issue links, renamed",
        "source": "agent",
    });
    let again = spread(&link, again);
    let result = world.dispatch(&again).await.unwrap();
    assert_eq!(World::event_types(&result), ["thread.issue-synced"]);
    let shell = world.shell("a").await.unwrap();
    let linked: Vec<Value> = list(&shell, "issues")
        .iter()
        .map(|issue| {
            json!([
                issue["host"],
                issue["scope"],
                issue["key"],
                issue["source"],
                issue["title"],
            ])
        })
        .collect();
    assert_eq!(
        linked,
        [json!([
            "github.com",
            "Pingdotgg/T3code",
            "42",
            "manual",
            "Issue links"
        ])]
    );

    let unlink = on("a", "thread.issue.unlink", key);
    world.dispatch(&unlink).await.unwrap();
    assert_eq!(world.shell("a").await.unwrap()["issues"], json!([]));
    assert_eq!(world.thread("a").await["issues"], json!([]));
}

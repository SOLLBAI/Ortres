#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::{Value, json};

use crate::orchestrator::helpers::{spread, without_checks_answer};
use crate::orchestrator::world::{PROJECT, World, create, on};

const URL: &str = "https://github.com/pingdotgg/t3code/pull/7";

fn key(number: u64) -> Value {
    json!({"host": "github.com", "repository": "pingdotgg/t3code", "number": number})
}

fn command(command_type: &str, id: &str, fields: Value) -> Value {
    let command = spread(&on("a", command_type, key(7)), json!({"commandId": id}));
    spread(&command, fields)
}

fn watch(id: &str, fields: Value) -> Value {
    let command = command("thread.pull-request.watch", id, json!({"watching": true}));
    spread(&command, fields)
}

fn agent_watch(id: &str, fields: Value) -> Value {
    let link = json!({"link": {"url": URL, "source": "agent"}});
    spread(&watch(id, link), fields)
}

fn record(id: &str, started: &Value, watch: Value) -> Value {
    let fields = json!({"startedAt": started["startedAt"], "watch": watch});
    command("thread.pull-request-watch.sync", id, fields)
}

async fn watch_of(world: &World) -> Value {
    world.shell("a").await.unwrap()["pullRequests"][0]["watch"].clone()
}

async fn world() -> World {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    world
}

fn late_wake() -> Value {
    json!({
        "messageId": "late-wake",
        "text": "Update",
        "notification": {"source": {"kind": "monitor"}, "outcome": "updated", "summary": "#7"},
    })
}

/// "starts, records, and stops a pull request watch".
#[tokio::test]
async fn starts_records_and_stops_a_watch() {
    let world = world().await;
    world
        .dispatch(&agent_watch("start", json!({})))
        .await
        .unwrap();
    let shell = world.shell("a").await.unwrap();
    assert_eq!(shell["pullRequests"][0]["source"], "agent");
    let started = watch_of(&world).await;
    assert!(started.is_object());

    let linked = spread(&key(7), json!({"projectId": PROJECT, "url": URL}));
    let relink = json!({"commandId": "relink", "linkedPullRequest": linked});
    let relink = on("a", "thread.metadata.update", relink);
    world.dispatch(&relink).await.unwrap();
    assert_eq!(watch_of(&world).await, started);

    let changes = json!({"headSha": "abc123", "failedChecks": ["lint"], "wakes": 1});
    let recorded = spread(&started, changes);
    let sync = record("record", &started, recorded.clone());
    let result = world.dispatch(&sync).await.unwrap();
    assert_eq!(
        World::event_types(&result),
        ["thread.pull-request-link-updated"]
    );
    assert_eq!(watch_of(&world).await, recorded);

    let stop = json!({"watching": false});
    let stop = command("thread.pull-request.watch", "stop", stop);
    world.dispatch(&stop).await.unwrap();
    let late = record("late", &started, spread(&recorded, json!({"wakes": 2})));
    let late = spread(&late, json!({"wake": late_wake()}));
    world.refused(&late).await;
    assert_eq!(watch_of(&world).await, Value::Null);
    assert_eq!(world.projection("a").await["messages"], json!([]));

    // A client start sends no CI state, so the link's last sync seeds it.
    let snapshot = json!({
        "state": "open",
        "title": "Watched pull request",
        "headBranch": "feature",
        "baseBranch": "main",
        "isDraft": false,
        "updatedAt": null,
        "syncedAt": "2026-10-02T12:30:00.000Z",
        "checksState": "pending",
    });
    let fields = json!({"snapshot": snapshot, "stack": null});
    let running = command("thread.pull-request-link.sync", "ci-running", fields);
    world.dispatch(&running).await.unwrap();
    world
        .dispatch(&watch("client-start", json!({})))
        .await
        .unwrap();
    assert_eq!(watch_of(&world).await["checksPending"], true);
}

/// "keeps how long a watch holds across reads until the agent changes it".
#[tokio::test]
async fn keeps_how_long_a_watch_holds_across_reads() {
    let world = world().await;
    world
        .dispatch(&agent_watch("start", json!({})))
        .await
        .unwrap();
    assert!(watch_of(&world).await.get("until").is_none());

    let merged = agent_watch("on", json!({"until": "merged"}));
    world.dispatch(&merged).await.unwrap();
    let started = watch_of(&world).await;
    assert_eq!(started["until"], "merged");

    // A read that began before the agent set it must not drop it.
    let mut before = started.clone();
    before.as_object_mut().unwrap().remove("until");
    let read = spread(
        &before,
        json!({"headSha": "abc123", "checksPending": false}),
    );
    let sync = record("record", &started, read);
    world.dispatch(&sync).await.unwrap();
    assert_eq!(watch_of(&world).await["until"], "merged");
    assert_eq!(watch_of(&world).await["headSha"], "abc123");

    world
        .dispatch(&agent_watch("again", json!({})))
        .await
        .unwrap();
    assert_eq!(watch_of(&world).await["until"], "merged");

    let checks = agent_watch("off", json!({"until": "checks"}));
    world.dispatch(&checks).await.unwrap();
    assert!(watch_of(&world).await.get("until").is_none());
    assert_eq!(watch_of(&world).await["headSha"], "abc123");

    let reopen = on("a", "thread.pull-request-watch.checks-reopen", json!({}));
    let answered = watch_of(&world).await;
    world.dispatch(&reopen).await.unwrap();
    assert_eq!(watch_of(&world).await, without_checks_answer(&answered));
}

/// "settling ends every pull request watch: %s".
async fn settling_ends_every_watch(command_type: &str) {
    let world = world().await;
    for number in [7, 8] {
        let url = format!("https://github.com/pingdotgg/t3code/pull/{number}");
        let fields = json!({"number": number, "link": {"url": url, "source": "agent"}});
        let start = watch(&format!("start-{number}"), fields);
        world.dispatch(&start).await.unwrap();
    }
    let before = world.shell("a").await.unwrap();
    let started = watch_of(&world).await;
    let fields = match command_type {
        "thread.auto-settle" => json!({"snapshotAt": before["updatedAt"]}),
        _ => json!({}),
    };
    let settle = on("a", command_type, fields);
    world.dispatch(&settle).await.unwrap();
    let mut expected = before["pullRequests"].clone();
    for link in expected.as_array_mut().unwrap() {
        let watch = link.as_object_mut().unwrap().remove("watch").unwrap();
        link["endedWatch"] = watch;
    }
    assert_eq!(world.shell("a").await.unwrap()["pullRequests"], expected);

    let late = spread(&started, json!({"headSha": "late", "wakes": 1}));
    let sync = record("late", &started, late);
    world.refused(&sync).await;
    let woken = spread(
        &sync,
        json!({"commandId": "late-wake", "wake": late_wake()}),
    );
    world.refused(&woken).await;
    let refused = world.refused(&watch("blocked", json!({}))).await;
    assert_eq!(
        refused.cause().map(ToString::to_string),
        Some("Thread a is settled or archived and cannot watch pull requests.".to_owned())
    );
    assert_eq!(world.projection("a").await["messages"], json!([]));

    let unsettle = on("a", "thread.unsettle", json!({"reason": "user"}));
    world.dispatch(&unsettle).await.unwrap();
    world.dispatch(&watch("restart", json!({}))).await.unwrap();
    assert!(watch_of(&world).await.is_object());
}

#[tokio::test]
async fn settling_ends_every_watch_by_hand() {
    settling_ends_every_watch("thread.settle").await;
}

#[tokio::test]
async fn settling_ends_every_watch_automatically() {
    settling_ends_every_watch("thread.auto-settle").await;
}

/// "archiving ends watches, and an archived thread cannot start one".
#[tokio::test]
async fn archiving_ends_watches() {
    let world = world().await;
    world
        .dispatch(&agent_watch("start", json!({})))
        .await
        .unwrap();
    assert!(watch_of(&world).await.is_object());

    let archive = on("a", "thread.archive", json!({}));
    world.dispatch(&archive).await.unwrap();
    assert_eq!(watch_of(&world).await, Value::Null);
    world.refused(&agent_watch("restart", json!({}))).await;

    let unarchive = on("a", "thread.unarchive", json!({}));
    world.dispatch(&unarchive).await.unwrap();
    assert_eq!(watch_of(&world).await, Value::Null);
}

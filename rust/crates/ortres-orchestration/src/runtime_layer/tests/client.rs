//! What a client gets of a thread, and what its commands answer.

use std::time::Duration;

use pretty_assertions::assert_eq;

use super::*;

const LIMIT: Duration = Duration::from_secs(30);

fn subscription(fields: Value) -> ThreadSubscription {
    let mut input = json!({ "threadId": "a", "requestCompletionMarker": true });
    for (key, value) in fields.as_object().unwrap() {
        input[key] = value.clone();
    }
    ThreadSubscription::read(&input).unwrap()
}

/// The items before the marker.
async fn opening(items: &mut ThreadItems) -> Vec<Value> {
    let mut opening = Vec::new();
    loop {
        let chunk = tokio::time::timeout(LIMIT, items.next()).await.unwrap();
        for item in chunk.unwrap().unwrap() {
            if item["kind"] == "synchronized" {
                return opening;
            }
            opening.push(item);
        }
    }
}

/// The live items up to the event with this sequence.
async fn live_until(items: &mut ThreadItems, last: i64) -> Vec<Value> {
    let mut live: Vec<Value> = Vec::new();
    while live.last().is_none_or(|item| sequence(item) < last) {
        let chunk = tokio::time::timeout(LIMIT, items.next()).await.unwrap();
        live.extend(chunk.unwrap().unwrap());
    }
    live
}

fn sequence(item: &Value) -> i64 {
    item["sequence"].as_i64().unwrap()
}

/// Each event once and in order, all of them after `cursor` and the last one `last`.
fn assert_once(items: &[Value], cursor: i64, last: i64) {
    let mut before = cursor;
    for item in items {
        assert_eq!(item["kind"], "event");
        assert!(sequence(item) > before, "{} after {before}", sequence(item));
        before = sequence(item);
    }
    assert_eq!(before, last);
}

impl World {
    async fn latest(&self) -> i64 {
        let snapshot = self.runtime.threads.get_thread_snapshot("a").await.unwrap();
        snapshot["snapshotSequence"].as_i64().unwrap()
    }

    async fn turn(&self, id: &str) {
        self.dispatch(message("a", id, json!({}))).await;
        self.work().await;
    }
}

#[tokio::test]
async fn a_client_gets_the_snapshot_and_then_every_event_once() {
    let world = World::new().await;
    world.dispatch(create("a", json!({}))).await;
    world.turn("1").await;
    let mut items = world.runtime.subscribe_thread(subscription(json!({})));

    let opening = opening(&mut items).await;
    assert_eq!(opening.len(), 1);
    assert_eq!(opening[0]["kind"], "snapshot");
    let cursor = opening[0]["snapshotSequence"].as_i64().unwrap();
    assert_eq!(cursor, world.latest().await);
    assert_eq!(answers(&opening[0]["projection"]), ["Answer to Text of 1"]);

    world.turn("2").await;
    let last = world.latest().await;
    let live = live_until(&mut items, last).await;
    assert_once(&live, cursor, last);
}

/// Between the subscription and its first read, nothing is lost and nothing comes twice.
#[tokio::test]
async fn a_turn_that_starts_before_the_client_reads_is_not_lost() {
    let world = World::new().await;
    world.dispatch(create("a", json!({}))).await;
    let mut items = world.runtime.subscribe_thread(subscription(json!({})));
    let opening = opening(&mut items).await;
    let cursor = opening[0]["snapshotSequence"].as_i64().unwrap();
    // The live part is opened only by the next read.
    world.turn("1").await;
    let last = world.latest().await;
    assert_once(&live_until(&mut items, last).await, cursor, last);
}

#[tokio::test]
async fn a_client_that_comes_back_gets_only_what_it_missed() {
    let world = World::new().await;
    world.dispatch(create("a", json!({}))).await;
    world.turn("1").await;
    let cursor = world.latest().await;
    let title = on("a", "thread.metadata.update", json!({ "title": "Missed" }));
    world.dispatch(title).await;
    let missed = world.latest().await;

    let input = subscription(json!({ "afterSequence": cursor }));
    let mut items = world.runtime.subscribe_thread(input);
    let replayed = opening(&mut items).await;
    assert_once(&replayed, cursor, missed);
    world.dispatch(on("a", "thread.archive", json!({}))).await;
    let last = world.latest().await;
    assert_once(&live_until(&mut items, last).await, missed, last);

    // Nothing was missed: only the marker.
    let input = subscription(json!({ "afterSequence": last }));
    let mut items = world.runtime.subscribe_thread(input);
    assert_eq!(opening(&mut items).await, Vec::<Value>::new());
}

#[tokio::test]
async fn a_cursor_that_cannot_be_followed_gets_a_snapshot() {
    let world = World::new().await;
    world.dispatch(create("a", json!({}))).await;
    let last = world.latest().await;
    // From before the thread was created, and from another database.
    for cursor in [0, last + 100] {
        let input = subscription(json!({ "afterSequence": cursor }));
        let mut items = world.runtime.subscribe_thread(input);
        let opening = opening(&mut items).await;
        assert_eq!(opening[0]["kind"], "snapshot");
        assert_eq!(opening[0]["snapshotSequence"], last);
    }
}

#[tokio::test]
async fn a_bounded_snapshot_has_what_the_client_asked_for() {
    let world = World::new().await;
    world.dispatch(create("a", json!({}))).await;
    world.turn("1").await;
    let input = subscription(json!({
        "acceptBoundedSnapshot": true,
        "acceptDedupedBodies": true,
        "acceptCompactIds": true,
    }));
    let mut items = world.runtime.subscribe_thread(input);
    let opening = opening(&mut items).await;
    let snapshot = &opening[0];
    assert_eq!(snapshot["hasMoreHistory"], false);
    assert!(snapshot.get("idTable").is_none());
    let ids = snapshot["ids"].as_array().unwrap();
    let id = snapshot["projection"]["thread"]["id"].as_u64().unwrap();
    assert_eq!(ids[usize::try_from(id).unwrap()], "a");
}

#[tokio::test]
async fn the_thread_is_viewed_while_the_client_follows_it() {
    let world = World::new().await;
    world.dispatch(create("a", json!({}))).await;
    let viewers = &world.runtime.stores.thread_viewers;
    let mut items = world.runtime.subscribe_thread(subscription(json!({})));
    opening(&mut items).await;
    assert!(viewers.is_viewed("a"));
    drop(items);
    assert!(!viewers.is_viewed("a"));
}

#[tokio::test]
async fn a_missing_thread_fails_as_in_node() {
    let world = World::new().await;
    let mut items = world.runtime.subscribe_thread(subscription(json!({})));
    let error = items.next().await.unwrap().unwrap_err();
    assert_eq!(error["_tag"], "OrchestrationV2GetThreadProjectionError");
    assert_eq!(error["threadId"], "a");
    assert_eq!(error["message"], "Failed to load orchestration V2 thread a");
    assert_eq!(error["cause"]["name"], "OrchestratorProjectionError");
    assert!(items.next().await.is_none());
}

#[test]
fn a_subscription_that_node_would_refuse_is_not_read() {
    for payload in [
        json!({}),
        json!({ "threadId": " a" }),
        json!({ "threadId": "a", "afterSequence": -1 }),
        json!({ "threadId": "a", "afterSequence": null }),
        json!({ "threadId": "a", "afterSequence": 1.5 }),
        json!({ "threadId": "a", "acceptCompactIds": "yes" }),
    ] {
        assert_eq!(ThreadSubscription::read(&payload), None, "{payload}");
    }
}

#[tokio::test]
async fn a_command_answers_its_sequence_and_runs_once() {
    let world = World::new().await;
    let runtime = &world.runtime;
    // Only the server says who made a thread.
    let made = create(
        "a",
        json!({ "createdBy": "agent", "creationSource": "mobile" }),
    );
    runtime.dispatch_client_command(made).await.unwrap();
    let send = message("a", "1", json!({}));
    let first = runtime.dispatch_client_command(send.clone()).await.unwrap();
    let again = runtime.dispatch_client_command(send).await.unwrap();
    assert_eq!(first, again);
    assert!(first["sequence"].is_i64());
    world.work().await;

    let projection = world.projection("a").await;
    assert_eq!(projection["thread"]["createdBy"], "user");
    assert_eq!(projection["thread"]["creationSource"], "mobile");
    assert_eq!(list(&projection, "runs").len(), 1);
}

#[tokio::test]
async fn a_refused_command_says_why() {
    let world = World::new().await;
    world.dispatch(create("a", json!({}))).await;
    let again = create("a", json!({ "commandId": "again" }));
    let refused = world.runtime.dispatch_client_command(again).await;
    let Err(ClientCommandError::Refused(error)) = refused else {
        panic!("{refused:?}");
    };
    let why = "Thread a already exists. Use a new thread id.";
    assert_eq!(
        error,
        json!({
            "_tag": "OrchestrationV2DispatchCommandError",
            "commandId": "again",
            "commandType": "thread.create",
            "message": why,
            "detail": why,
            "cause": { "name": "OrchestratorThreadAlreadyExistsError", "message": why },
        })
    );
}

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

#[allow(dead_code)]
mod support;

use ortres_client::connection::Connection;
use ortres_client::store::{
    ClientStore, HistoryRequest, HistoryResult, Row, ShellStatus, ThreadStatus,
};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use support::{Changes, FakeServer, HttpRequest, Socket, TOKEN, connect, recorded_items, within};

const SHELL: &str = "/api/orchestration/shell";
const THREAD: &str = "<ID:8>";
const SUBSCRIBE_SHELL: &str = "orchestration.subscribeShell";
const SUBSCRIBE_THREAD: &str = "orchestration.subscribeThread";

/// The recorded projection of the server, as its HTTP route answers it.
fn golden_shell(sequence: i64) -> Value {
    let path = format!(
        "{}/../../fixtures/golden/shell_snapshot/world_default.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let mut shell: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    shell["snapshotSequence"] = json!(sequence);
    shell["projects"] =
        json!([{"id": "<ID:2>", "workspaceRoot": "/w", "repositoryIdentity": null}]);
    shell["projectIdentities"] = json!("known");
    shell
}

fn shell_routes(request: &HttpRequest) -> Option<(u16, Value)> {
    (request.path() == SHELL).then(|| (200, golden_shell(80)))
}

async fn open(
    server: &mut FakeServer,
    changes: &Changes,
    config: Value,
) -> (Connection, ClientStore, Socket) {
    let connection = connect(&server.address, TOKEN, changes);
    let store = ClientStore::new(
        &tokio::runtime::Handle::current(),
        &connection,
        changes.callback(),
    );
    let mut socket = server.socket().await;
    socket.configure(config).await;
    (connection, store, socket)
}

fn sequence(store: &ClientStore) -> i64 {
    store
        .shell()
        .snapshot
        .as_ref()
        .map_or(-1, |shell| shell.sequence)
}

fn synchronized() -> Value {
    json!([{"kind": "synchronized"}])
}

#[tokio::test]
async fn loads_the_shell_and_applies_the_recorded_deltas_in_order() {
    let mut server = FakeServer::start(shell_routes).await;
    let changes = Changes::new();
    let (_connection, store, mut socket) = open(&mut server, &changes, json!({})).await;
    let (id, input) = socket.request(SUBSCRIBE_SHELL).await;
    assert_eq!(
        input,
        json!({"omitIdleSubagents": true, "omitOlderSettled": true, "requestCompletionMarker": true,
            "afterSequence": 80, "knownProjectIdentities": "known"})
    );
    let request = &server.requests(SHELL)[0];
    assert_eq!(
        request.target,
        "/api/orchestration/shell?omitIdleSubagents=1&omitOlderSettled=1"
    );
    assert_eq!(store.shell().status, ShellStatus::Synchronizing);
    let before = store.shell().snapshot.clone().unwrap();
    assert_eq!((before.projects.len(), before.threads.len()), (1, 6));

    let items = recorded_items("1.ndjson", 3);
    let last = items
        .iter()
        .rfind(|item| item["kind"] == "thread.updated")
        .unwrap()
        .clone();
    let deltas = items
        .iter()
        .filter(|item| item["kind"] == "thread.updated")
        .count();
    for item in items {
        socket.chunk(&id, json!([item])).await;
    }
    changes.until(|| sequence(&store) == last["sequence"]).await;
    let shell = store.shell();
    assert_eq!(shell.status, ShellStatus::Live);
    let after = shell.snapshot.as_ref().unwrap();
    assert!(deltas > 5);
    assert_eq!(after.threads.len(), 7);
    assert_eq!(after.threads.last().unwrap().value(), &last["thread"]);
    // Rows no delta touched keep their objects.
    assert!(after.threads[0].is(&before.threads[0]));
    assert!(after.projects[0].get("repositoryIdentity").is_some());
}

#[tokio::test]
async fn a_sequence_gap_reloads_the_shell() {
    let served = Arc::new(AtomicI64::new(80));
    let next = Arc::clone(&served);
    let mut server = FakeServer::start(move |request| {
        (request.path() == SHELL).then(|| (200, golden_shell(next.fetch_add(20, Ordering::SeqCst))))
    })
    .await;
    let changes = Changes::new();
    let (_connection, store, mut socket) = open(&mut server, &changes, json!({})).await;
    let (id, _) = socket.request(SUBSCRIBE_SHELL).await;
    socket.chunk(&id, synchronized()).await;
    changes
        .until(|| store.shell().status == ShellStatus::Live)
        .await;

    // A dropped socket resumes the held rows without loading them again.
    drop(socket);
    let mut socket = server.socket().await;
    socket.configure(json!({})).await;
    let (id, input) = socket.request(SUBSCRIBE_SHELL).await;
    assert_eq!(
        (&input["afterSequence"], &input["httpSnapshotFallback"]),
        (&json!(80), &json!(true))
    );
    assert_eq!(server.requests(SHELL).len(), 1);

    // The server cannot replay from there, so the rows load again and the stream restarts.
    socket
        .chunk(&id, json!([{"kind": "snapshot-required"}]))
        .await;
    let (id, input) = socket.request(SUBSCRIBE_SHELL).await;
    assert_eq!(
        (&input["afterSequence"], input.get("httpSnapshotFallback")),
        (&json!(100), None)
    );
    assert_eq!(server.requests(SHELL).len(), 2);
    socket.chunk(&id, synchronized()).await;
    changes
        .until(|| store.shell().status == ShellStatus::Live)
        .await;
    assert_eq!(sequence(&store), 100);
}

#[tokio::test]
async fn the_socket_sends_the_shell_when_http_fails() {
    let mut server =
        FakeServer::start(|request| (request.path() == SHELL).then(|| (500, json!(null)))).await;
    let changes = Changes::new();
    let (connection, store, mut socket) =
        open(&mut server, &changes, json!({"shellThreadFamilies": false})).await;
    let (id, input) = socket.request(SUBSCRIBE_SHELL).await;
    assert_eq!(input, json!({"requestCompletionMarker": true}));
    socket
        .chunk(
            &id,
            json!([{"kind": "snapshot", "snapshot": golden_shell(7)}, {"kind": "synchronized"}]),
        )
        .await;
    changes
        .until(|| store.shell().status == ShellStatus::Live)
        .await;
    assert_eq!(sequence(&store), 7);

    // Rows stay readable without a connection.
    connection.disconnect();
    changes
        .until(|| store.shell().status == ShellStatus::Cached)
        .await;
    assert_eq!(sequence(&store), 7);
}

#[tokio::test]
async fn a_failed_shell_stream_shows_an_error_and_recovers() {
    let mut server = FakeServer::start(shell_routes).await;
    let changes = Changes::new();
    let (_connection, store, mut socket) = open(&mut server, &changes, json!({})).await;
    let (id, _) = socket.request(SUBSCRIBE_SHELL).await;
    socket
        .exit(
            &id,
            json!({"_tag": "Failure", "cause": [{"_tag": "Die", "defect": "boom"}]}),
        )
        .await;
    changes.until(|| store.shell().error.is_some()).await;
    assert_eq!(
        store.shell().error.as_deref(),
        Some("Could not synchronize environment data.")
    );
    let (id, _) = socket.request(SUBSCRIBE_SHELL).await;
    socket.chunk(&id, synchronized()).await;
    changes
        .until(|| store.shell().status == ShellStatus::Live)
        .await;
    assert_eq!(store.shell().error, None);
}

fn row(id: &str, ordinal: i64, fields: Value) -> Value {
    let mut item = json!({"id": id, "threadId": THREAD, "runId": null, "ordinal": ordinal, "status": "completed", "type": "reasoning"});
    item.as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    json!({"position": 0, "visibility": "local", "sourceThreadId": THREAD, "sourceItemId": id, "item": item})
}

/// A bounded window with one row and more history before it.
fn bounded(sequence: i64) -> Value {
    let mut projection = json!({"thread": {"id": THREAD, "title": "T"}, "updatedAt": "<TIME>",
        "visibleTurnItems": [row("held", 10, json!({}))]});
    for key in [
        "runs",
        "attempts",
        "nodes",
        "subagents",
        "providerSessions",
        "providerThreads",
        "providerTurns",
        "runtimeRequests",
        "messages",
        "plans",
        "turnItems",
        "checkpointScopes",
        "checkpoints",
        "contextHandoffs",
        "contextTransfers",
    ] {
        projection[key] = json!([]);
    }
    json!({"snapshotSequence": sequence, "projection": projection, "turnItemsOmitLocalVisible": true,
        "historyCursor": "c1", "hasMoreHistory": true, "latestLocalTurnOrdinal": 10})
}

fn shown(rows: &[ortres_client::store::VisibleRow]) -> Vec<&str> {
    rows.iter().map(|row| &*row.source_item_id).collect()
}

fn thread_routes(request: &HttpRequest) -> Option<(u16, Value)> {
    let prefix = "/api/orchestration/threads/%3CID:8%3E";
    let query = request
        .target
        .split_once('?')
        .map_or("", |(_, query)| query);
    let page = |items: Value, next: Option<&str>| {
        Some((
            200,
            json!({"items": items, "nextCursor": next, "hasMoreHistory": next.is_some()}),
        ))
    };
    match request.path().strip_prefix(prefix)? {
        "/bounded" => Some((200, bounded(80))),
        "/history" if query.starts_with("cursor=c1&") => {
            page(json!([row("older", 8, json!({}))]), Some("c2"))
        }
        "/history" if query.starts_with("cursor=c2&") => {
            let start =
                json!({"type": "user_message", "messageId": "m", "inputIntent": "turn_start"});
            page(json!([row("start", 5, start)]), Some("c3"))
        }
        "/history" => Some((
            500,
            json!({"_tag": "EnvironmentInternalError", "reason": "orchestration_thread_history_failed"}),
        )),
        _ => None,
    }
}

#[tokio::test]
async fn opens_a_bounded_thread_follows_the_recording_and_pages_back() {
    let mut server =
        FakeServer::start(|request| shell_routes(request).or_else(|| thread_routes(request))).await;
    let changes = Changes::new();
    let (_connection, store, mut socket) = open(
        &mut server,
        &changes,
        json!({"threadSnapshotPagination": false}),
    )
    .await;
    changes.until(|| store.shell().snapshot.is_some()).await;
    let thread = store.open_thread(THREAD);
    let (id, input) = socket.request(SUBSCRIBE_THREAD).await;
    assert_eq!(
        input,
        json!({"threadId": THREAD, "requestCompletionMarker": true, "acceptBoundedSnapshot": true,
            "acceptDeferredWork": true, "acceptCompactTurnItems": true, "acceptCompactIds": true,
            "acceptDedupedBodies": true, "afterSequence": 80})
    );

    let items = recorded_items("1.ndjson", 30);
    let last_visit = items
        .iter()
        .rfind(|item| item["event"]["type"] == "thread.visit-recorded")
        .unwrap()
        .clone();
    let last_run = items
        .iter()
        .rfind(|item| item["event"]["type"] == "run.updated")
        .unwrap()
        .clone();
    let last_message = items
        .iter()
        .rfind(|item| item["event"]["type"] == "message.updated")
        .unwrap()
        .clone();
    let last_sequence = items
        .iter()
        .filter_map(|item| item["sequence"].as_i64())
        .max()
        .unwrap();
    // A server waits for an ack between chunks; this one does not, so it sends few.
    for batch in items.chunks(8) {
        socket.chunk(&id, json!(batch)).await;
    }
    let done = json!({"kind": "event", "sequence": last_sequence + 5,
        "event": {"type": "thread.metadata-updated", "threadId": THREAD, "occurredAt": "<TIME>", "payload": {"id": THREAD, "title": "done"}}});
    let title = || {
        thread
            .state()
            .projection
            .as_ref()
            .and_then(|held| held.thread.str("title").map(str::to_owned))
    };
    changes
        .until(|| thread.state().status == ThreadStatus::Live)
        .await;
    assert_eq!(last_visit["event"]["threadId"], THREAD);
    socket.chunk(&id, json!([done])).await;
    changes.until(|| title().as_deref() == Some("done")).await;
    let state = thread.state();
    let held = state.projection.as_ref().unwrap();
    assert_eq!(
        held.runs.last().unwrap().value(),
        &last_run["event"]["payload"]
    );
    assert_eq!(
        held.messages
            .iter()
            .rfind(|row| row.id() == last_message["event"]["payload"]["id"])
            .unwrap()
            .value(),
        &last_message["event"]["payload"]
    );
    let ordinals: Vec<i64> = held
        .visible_turn_items
        .iter()
        .map(|row| row.item.get("ordinal").unwrap().as_i64().unwrap())
        .collect();
    assert!(ordinals.len() > 5 && ordinals.is_sorted(), "{ordinals:?}");
    assert!(
        held.turn_items
            .iter()
            .all(|item| item.get("textOmitted").is_none())
    );

    // The first page holds no start of a turn, so the load goes on to the second.
    let before = held.visible_turn_items.len();
    assert_eq!(
        within(thread.load_earlier(HistoryRequest::Earlier)).await,
        HistoryResult::Loaded
    );
    let state = thread.state();
    let rows = &state.projection.as_ref().unwrap().visible_turn_items;
    assert_eq!(shown(rows)[..3], ["start", "older", "held"]);
    assert_eq!(rows.len(), before + 2);
    assert!(state.history.has_more && state.history.expanded && !state.history.loading);
    let failed = within(thread.load_earlier(HistoryRequest::Earlier)).await;
    let message =
        "The environment failed to answer this request (orchestration_thread_history_failed)."
            .to_owned();
    assert_eq!(failed, HistoryResult::Failed(message.clone()));
    assert_eq!(thread.state().history.error, Some(message));

    // Opening it again shares the live one; the last handle closes the stream.
    let again = store.open_thread(THREAD);
    assert!(Arc::ptr_eq(&again.state(), &thread.state()));
    drop((again, thread));
    assert_eq!(
        socket.next().await.unwrap(),
        json!({"_tag": "Interrupt", "requestId": id})
    );
}

#[tokio::test]
async fn a_thread_asks_for_a_snapshot_after_a_replay_it_cannot_read() {
    let mut server =
        FakeServer::start(|request| shell_routes(request).or_else(|| thread_routes(request))).await;
    let changes = Changes::new();
    let (_connection, store, mut socket) = open(
        &mut server,
        &changes,
        json!({"threadSnapshotPagination": true}),
    )
    .await;
    let thread = store.open_thread(THREAD);
    // The server pages snapshots, so a cold open skips HTTP.
    let (id, input) = socket.request(SUBSCRIBE_THREAD).await;
    assert_eq!(input.get("afterSequence"), None);
    let mut snapshot = bounded(50);
    snapshot["kind"] = json!("snapshot");
    socket
        .chunk(&id, json!([snapshot.clone(), {"kind": "synchronized"}]))
        .await;
    changes
        .until(|| thread.state().status == ThreadStatus::Live)
        .await;
    drop(socket);

    let mut socket = server.socket().await;
    socket
        .configure(json!({"threadSnapshotPagination": true}))
        .await;
    let (id, input) = socket.request(SUBSCRIBE_THREAD).await;
    assert_eq!(input["afterSequence"], 50);
    socket
        .exit(
            &id,
            json!({"_tag": "Failure", "cause": [{"_tag": "Die", "defect": "boom"}]}),
        )
        .await;
    let (id, input) = socket.request(SUBSCRIBE_THREAD).await;
    assert_eq!(input.get("afterSequence"), None);
    snapshot["snapshotSequence"] = json!(60);
    snapshot["projection"]["thread"]["title"] = json!("fresh");
    socket
        .chunk(&id, json!([snapshot, {"kind": "synchronized"}]))
        .await;
    let title = |row: &Row| row.str("title") == Some("fresh");
    changes
        .until(|| {
            thread
                .state()
                .projection
                .as_ref()
                .is_some_and(|held| title(&held.thread))
        })
        .await;

    let deleted = json!({"kind": "event", "sequence": 61, "event": {"type": "thread.deleted", "threadId": THREAD}});
    socket.chunk(&id, json!([deleted])).await;
    changes
        .until(|| thread.state().status == ThreadStatus::Deleted)
        .await;
    assert!(thread.state().projection.is_none());
}

#[tokio::test]
async fn a_missing_thread_appears_once_the_server_has_it() {
    let asked = Arc::new(AtomicI64::new(0));
    let count = Arc::clone(&asked);
    let mut server = FakeServer::start(move |request| {
        if request.path().ends_with("/bounded") && count.fetch_add(1, Ordering::SeqCst) == 0 {
            return Some((
                404,
                json!({"_tag": "EnvironmentResourceNotFoundError", "reason": "thread_not_found"}),
            ));
        }
        shell_routes(request).or_else(|| thread_routes(request))
    })
    .await;
    let changes = Changes::new();
    let (_connection, store, mut socket) = open(
        &mut server,
        &changes,
        json!({"threadSnapshotPagination": false}),
    )
    .await;
    let thread = store.open_thread(THREAD);
    changes
        .until(|| thread.state().status == ThreadStatus::Deleted)
        .await;
    let (id, _) = socket.request(SUBSCRIBE_THREAD).await;
    socket.chunk(&id, synchronized()).await;
    changes
        .until(|| thread.state().status == ThreadStatus::Live)
        .await;
}

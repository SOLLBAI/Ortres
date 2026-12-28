//! What the two servers tell each other, and Node's recorded answers of the methods that depend
//! on it (`rust/fixtures/golden/pullRequests/record-live.mjs`).

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use futures::channel::mpsc;
use ortres_protocol::{
    CallError, Client, ClientOptions, Router, ServerOptions, Session, serve_connection,
};
use pretty_assertions::assert_eq;

use super::super::super::pull_request_rpc::STREAMS;
use super::golden::{Replay, fixture, replaying};
use super::*;
use crate::methods::{is_local, may_hand_back, with_pull_requests};

type Told = mpsc::UnboundedReceiver<(String, Value)>;

/// A Node that answers each call but the ones about epochs onto the channel, too.
fn listening_node() -> (Arc<NodeCalls>, Told) {
    let node = Arc::new(NodeCalls::default());
    let mut requests = node.subscribe();
    let (tell, told) = mpsc::unbounded();
    let calls = Arc::clone(&node);
    tokio::spawn(async move {
        while let Some(Ok(batch)) = requests.next().await {
            for request in batch {
                let tag = request["tag"].as_str().unwrap().to_owned();
                let answer = if tag == "pullRequestEpochs" {
                    json!({ "instance": 1, "reads": 0, "filesViewed": 0, "everything": 0 })
                } else {
                    let _ = tell.unbounded_send((tag, request["payload"].clone()));
                    Value::Null
                };
                calls.answer(request["id"].as_u64().unwrap(), Exit::Success(answer));
            }
        }
    });
    (node, told)
}

async fn next(told: &mut Told) -> (String, Value) {
    within(told.next()).await.expect("Node was told")
}

fn state_changed() -> (String, Value) {
    let key = json!({ "host": "github.com", "repository": "acme/web", "number": 7 });
    ("pullRequestStateChanged".to_owned(), key)
}

fn cases(method: &str) -> Vec<(Value, Value)> {
    let cases: Vec<Value> = serde_json::from_str(&fixture(method, "cases.json")).unwrap();
    let answers = fixture(method, "node.ndjson");
    let answers: Vec<Value> = answers
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(cases.len(), answers.len(), "{method}");
    for (case, answer) in cases.iter().zip(&answers) {
        assert_eq!(case["name"], answer["name"], "{method}");
        assert_eq!(case["payload"], answer["payload"], "{method}");
    }
    cases.into_iter().zip(answers).collect()
}

/// An answer as the recording writes it.
fn recorded(answer: Result<Value, Failure>) -> Value {
    match answer {
        Ok(Value::Null) => json!({}),
        Ok(value) => json!({ "ok": value }),
        Err(Failure::Fail(error)) => json!({
            "err": { "_id": "Cause", "reasons": [{ "_tag": "Fail", "error": error }] },
        }),
        Err(other) => panic!("{other:?}"),
    }
}

async fn listened_server() -> (Server, Told, Arc<Mutex<Replay>>) {
    let (node, told) = listening_node();
    let replay = Arc::new(Mutex::new(Replay::default()));
    let server = server_over(
        "https://github.com/acme/web.git",
        Some(node),
        replaying(Arc::clone(&replay)),
        Asked::default(),
    )
    .await;
    (server, told, replay)
}

async fn answer(server: &Server, case: &Value) -> Result<Value, Failure> {
    let method = case["method"].as_str().unwrap();
    within(Arc::clone(&server.live).call(method, case["payload"].clone())).await
}

#[tokio::test]
async fn invalidations_answer_like_node_and_reach_its_caches_and_reactor() {
    let (server, mut told, _) = listened_server().await;
    let cases = cases("invalidate");
    assert_eq!(cases.len(), 6);
    for (case, node) in &cases {
        let name = case["name"].as_str().unwrap();
        assert_eq!(
            recorded(answer(&server, case).await),
            node["exit"],
            "{name}"
        );
        let invalidated = (
            "pullRequestsInvalidated".to_owned(),
            case["payload"].clone(),
        );
        assert_eq!(next(&mut told).await, invalidated, "{name}");
        if matches!(name, "reference" | "hostedReference") {
            assert_eq!(next(&mut told).await, state_changed(), "{name}");
        }
    }
    assert!(told.try_recv().is_err());
}

#[tokio::test]
async fn an_invalidation_drops_what_ortresd_holds() {
    let server = server().await;
    server.call("stack", json!({})).await.unwrap();
    let reference = json!({ "projectId": "p1", "repository": "acme/web", "number": 7 });
    let invalidate =
        Arc::clone(&server.live).call("pullRequests.invalidate", json!({ "reference": reference }));
    assert_eq!(within(invalidate).await, Ok(Value::Null));
    server.call("stack", json!({})).await.unwrap();
    assert_eq!(server.count("stacks?pull_request=7"), 2);
}

#[tokio::test]
async fn reported_states_answer_like_node_and_reach_its_reactor_once() {
    let (server, mut told, _) = listened_server().await;
    let cases = cases("reportState");
    assert_eq!(cases.len(), 4);
    for (case, node) in &cases {
        let name = case["name"].as_str().unwrap();
        let answer = answer(&server, case).await;
        if name == "unknownProject" {
            // Node words this failure itself.
            assert_eq!(answer, Err(hand_back()));
            continue;
        }
        assert_eq!(recorded(answer), node["exit"], "{name}");
    }
    // The open state once, then the merged one.
    assert_eq!(next(&mut told).await, state_changed());
    assert_eq!(next(&mut told).await, state_changed());
    assert!(told.try_recv().is_err());
}

#[tokio::test]
async fn files_seen_are_set_like_node_does_and_make_only_its_files_old() {
    let (server, mut told, replay) = listened_server().await;
    let exchanges: Vec<Value> =
        serde_json::from_str(&fixture("setFilesViewed", "host.json")).unwrap();
    let requests: Vec<Value> = exchanges
        .iter()
        .map(|exchange| {
            let mut request = exchange.clone();
            request.as_object_mut().unwrap().remove("answer");
            request
        })
        .collect();
    lock(&replay).recorded = exchanges;
    let cases = cases("setFilesViewed");
    assert_eq!(cases.len(), 4);
    for (case, node) in &cases {
        let name = case["name"].as_str().unwrap();
        assert_eq!(
            recorded(answer(&server, case).await),
            node["exit"],
            "{name}"
        );
        let reference = json!({
            "projectId": "p1",
            "host": "github.com",
            "repository": "acme/web",
            "number": case["payload"]["number"],
        });
        let old = json!({ "reference": reference, "filesViewedOnly": true });
        assert_eq!(
            next(&mut told).await,
            ("pullRequestsInvalidated".to_owned(), old),
            "{name}"
        );
    }
    assert_eq!(lock(&replay).asked, requests);
}

#[tokio::test]
async fn without_node_an_invalidation_and_a_report_go_back_to_it() {
    let server = server_with(
        "https://github.com/acme/web.git",
        Some(Arc::new(NodeCalls::default())),
    )
    .await;
    let reference = json!({ "projectId": "p1", "repository": "acme/web", "number": 7 });
    for (method, payload) in [
        ("pullRequests.invalidate", json!({})),
        (
            "pullRequests.reportState",
            json!({ "reference": reference, "state": "open" }),
        ),
    ] {
        let answer = within(Arc::clone(&server.live).call(method, payload)).await;
        assert_eq!(answer, Err(hand_back()), "{method}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_write_node_never_heard_of_still_wakes_readers_once() {
    let refreshes: &'static Refreshes = Box::leak(Box::default());
    let node = Arc::new(NodeCalls::default());
    let mut readers = refreshes.subscribe("pullRequests.subscribeRefreshes");
    let report = |method: &str, succeeded: bool| {
        let reference = json!({ "projectId": "p1", "repository": "acme/web", "number": 7 });
        let merges = tokio::sync::broadcast::Sender::new(1).subscribe();
        live_writes::report(method, &json!({}), reference, succeeded, merges)
    };
    let minute = Duration::from_secs(60);
    // A failed write, then files seen: neither is for the readers of a pull request.
    for (method, succeeded) in [
        ("pullRequests.comment", false),
        ("pullRequests.setFilesViewed", true),
    ] {
        live_writes::tell(&node, refreshes, report(method, succeeded)).await;
    }
    let woken = tokio::time::timeout(minute, readers.next()).await;
    assert!(woken.is_err(), "{woken:?}");

    // A refused action says that what readers hold is old.
    for (revision, (method, succeeded)) in [
        (1, ("pullRequests.comment", true)),
        (2, ("pullRequests.runAction", false)),
    ] {
        live_writes::tell(&node, refreshes, report(method, succeeded)).await;
        assert!(readers.next().now_or_never().is_none(), "{method}");
        let woken = tokio::time::timeout(minute, readers.next()).await;
        assert_eq!(woken, Ok(Some(Ok(vec![json!(revision)]))), "{method}");
        let again = tokio::time::timeout(minute, readers.next()).await;
        assert!(again.is_err(), "{again:?}");
    }
}

/// A Node that makes the reads old and raises its revision for each write it is told of.
fn raising_node(refreshes: &'static Refreshes) -> Arc<NodeCalls> {
    let node = Arc::new(NodeCalls::default());
    let mut requests = node.subscribe();
    let calls = Arc::clone(&node);
    tokio::spawn(async move {
        let mut epoch = 0;
        while let Some(Ok(batch)) = requests.next().await {
            for request in batch {
                let answer = match request["tag"].as_str().unwrap() {
                    "pullRequestEpochs" => json!({
                        "instance": 1, "counter": epoch, "reads": epoch, "filesViewed": 0,
                        "listings": epoch, "everything": 0,
                    }),
                    "pullRequestWritten" => {
                        epoch += 1;
                        let raised = json!({ "readers": "pullRequests", "revision": epoch });
                        refreshes.receive(&raised).unwrap();
                        Value::Null
                    }
                    other => panic!("{other}"),
                };
                calls.answer(request["id"].as_u64().unwrap(), Exit::Success(answer));
            }
        }
    });
    node
}

#[tokio::test]
async fn a_read_after_a_write_shows_it_and_readers_are_woken_once() {
    let refreshes: &'static Refreshes = Box::leak(Box::default());
    let asked = Asked::default();
    let (host, seen) = (fake_git_hub(Arc::clone(&asked)), Arc::clone(&asked));
    // The write turns the only layer of the stack into a draft.
    let git_hub: HttpClient = Arc::new(move |request| {
        if request.url.contains("stacks") && lock(&seen).iter().any(|asked| asked == "resolve") {
            let (name, body) = answered(&request);
            lock(&seen).push(name);
            let body = body.replace("\"draft\":false", "\"draft\":true");
            return std::future::ready(Ok(HttpResponse {
                status: 200,
                headers: HashMap::from([(
                    "content-type".to_owned(),
                    "application/json".to_owned(),
                )]),
                body: futures::stream::iter([Ok(body.into_bytes())]).boxed(),
            }))
            .boxed();
        }
        host(request)
    });
    let mut server = server_over(
        "https://github.com/acme/web.git",
        Some(raising_node(refreshes)),
        git_hub,
        asked,
    )
    .await;
    Arc::get_mut(&mut server.live).unwrap().refreshes = refreshes;
    let mut readers = refreshes.subscribe("pullRequests.subscribeRefreshes");

    let before = server.call("stack", json!({})).await.unwrap();
    assert_eq!(before["layers"][0]["isDraft"], false);
    let resolve = json!({ "threadId": "T1", "resolved": true });
    server.call("setThreadResolution", resolve).await.unwrap();
    assert_eq!(within(readers.next()).await, Some(Ok(vec![json!(1)])));
    let after = server.call("stack", json!({})).await.unwrap();
    assert_eq!(after["layers"][0]["isDraft"], true);
    assert!(readers.next().now_or_never().is_none());
}

/// A client of the public and the internal methods over two in-memory pipes.
fn client(scopes: &[&str]) -> Client {
    let scopes = Arc::new(scopes.iter().map(|scope| (*scope).to_owned()).collect());
    let router = refreshes::routes(with_pull_requests(Router::new(), &scopes, None), &REFRESHES);
    let (to_server, from_client) = mpsc::unbounded::<String>();
    let (to_client, from_server) = mpsc::unbounded::<String>();
    tokio::spawn(serve_connection(
        from_client,
        to_client,
        Arc::new(router),
        ServerOptions::default(),
    ));
    let (client, driver) = Client::connect(from_server, to_server, ClientOptions::default());
    tokio::spawn(driver);
    client
}

/// The only test that moves the server's own revisions.
#[tokio::test]
async fn the_streams_follow_node_s_revisions_as_node_s_own_do() {
    let client = client(&["orchestration:read"]);
    let refreshed = async |readers: &str, revision: &Value| {
        let payload = json!({ "readers": readers, "revision": revision });
        let taken = client.call("internal.pullRequests.refreshed", payload);
        assert_eq!(within(taken).await, Ok(Value::Null));
    };
    for (method, readers) in [
        ("subscribeRefreshes", "pullRequests"),
        ("subscribeLinkedThreadRefreshes", "linkedThreads"),
    ] {
        let (case, node) = cases(method).remove(0);
        let raised = node["exit"]["ok"]["chunks"].as_array().unwrap();
        assert_eq!(raised.len(), 20);
        // The first was raised before the client came.
        refreshed(readers, &raised[0]).await;
        let mut stream =
            client.subscribe(case["method"].as_str().unwrap(), case["payload"].clone());
        let mut chunks = vec![within(stream.next()).await.unwrap().unwrap()];
        for revision in &raised[1..] {
            refreshed(readers, revision).await;
            chunks.push(within(stream.next()).await.unwrap().unwrap());
        }
        assert_eq!(json!({ "ok": { "chunks": chunks } }), node["exit"]);

        // A restarted Node counts from the start again; its clients here do not.
        refreshed(readers, &json!(1)).await;
        let last = raised[19].as_i64().unwrap();
        assert_eq!(within(stream.next()).await, Some(Ok(json!(last + 1))));
    }
    for payload in [
        json!({ "readers": "nobody", "revision": 1 }),
        json!({ "readers": "pullRequests" }),
    ] {
        let refused = within(client.call("internal.pullRequests.refreshed", payload)).await;
        assert!(matches!(refused, Err(CallError::Die(_))));
    }
}

#[tokio::test]
async fn every_method_asks_for_its_scope() {
    let client = client(&["filesystem:read"]);
    let missing = |scope: &str| {
        let Err(Failure::Fail(error)) = crate::methods::require_scope(&[], scope) else {
            panic!("{scope}");
        };
        CallError::Fail(error)
    };
    for (method, scope) in METHODS {
        let refused = within(client.call(method, json!({}))).await;
        assert_eq!(refused, Err(missing(scope)), "{method}");
    }
    for (method, scope) in STREAMS {
        let refused = within(client.subscribe(method, json!({})).next()).await;
        assert_eq!(refused, Some(Err(missing(scope))), "{method}");
    }
}

#[test]
fn a_payload_that_is_no_object_goes_to_node() {
    let session = Session::new(Arc::new(Router::new()), Vec::new());
    for (method, _) in METHODS.iter().chain(&STREAMS) {
        let request = |payload: Value| {
            json!({
                "_tag": "Request", "id": "1", "tag": method, "payload": payload, "headers": [],
            })
        };
        assert!(is_local(&request(json!({})), &session), "{method}");
        assert!(!is_local(&request(Value::Null), &session), "{method}");
        assert!(!is_local(&request(json!([])), &session), "{method}");
        assert!(may_hand_back(method), "{method}");
    }
}

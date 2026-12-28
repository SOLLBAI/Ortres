//! The methods that write, against Node's recorded answers
//! (`rust/fixtures/golden/pullRequests/record-writes.mjs`) and for what Node is told of them.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use ortres_protocol::{CauseReason, Router, Session};
use pretty_assertions::assert_eq;
use tokio::sync::broadcast;

use super::golden::{Replay, fixture, replaying};
use super::*;

/// In the order of the recording, which one server answered from start to end.
const RECORDED: [(&str, usize); 9] = [
    ("comment", 4),
    ("updateComment", 5),
    ("update", 5),
    ("submitReview", 6),
    ("replyToThread", 4),
    ("setReaction", 4),
    ("requestReviewers", 4),
    ("setLabels", 3),
    ("runAction", 19),
];

fn cases(method: &str) -> Vec<Value> {
    serde_json::from_str(&fixture(method, "cases.json")).unwrap()
}

fn recorded(method: &str) -> Vec<Value> {
    serde_json::from_str(&fixture(method, "host.json")).unwrap()
}

async fn recorded_server(git_hub: HttpClient) -> Server {
    server_with_settings(
        "https://github.com/acme/web.git",
        None,
        git_hub,
        Asked::default(),
        json!({ "removeAgentCreditsOnMerge": true }),
    )
    .await
}

/// `observedAt` is the time of the answer.
fn without_time(mut exit: Value) -> Value {
    if let Some(at) = exit.pointer_mut("/ok/observedAt") {
        assert!(at.is_i64(), "{at}");
        *at = json!(0);
    }
    exit
}

fn told(server: &Server) -> Vec<Value> {
    lock(&server.told)
        .drain(..)
        .map(|told| serde_json::from_str(&told).unwrap())
        .collect()
}

#[tokio::test]
async fn writes_like_node_in_the_recorded_cases() {
    let replay = Arc::new(Mutex::new(Replay::default()));
    let server = recorded_server(replaying(Arc::clone(&replay))).await;
    for (method, count) in RECORDED {
        let answers = fixture(method, "node.ndjson");
        let recorded = recorded(method);
        let requests: Vec<Value> = recorded
            .iter()
            .map(|exchange| {
                let mut request = exchange.clone();
                request.as_object_mut().unwrap().remove("answer");
                request
            })
            .collect();
        *lock(&replay) = Replay {
            recorded,
            asked: Vec::new(),
        };
        let cases = cases(method);
        assert_eq!((cases.len(), answers.lines().count()), (count, count));
        for (case, line) in cases.iter().zip(answers.lines()) {
            let line: Value = serde_json::from_str(line).unwrap();
            assert_eq!(line["name"], case["name"]);
            let tag = case["method"].as_str().unwrap();
            let call = Arc::clone(&server.live).call(tag, case["payload"].clone());
            let actual = match within(call).await {
                Ok(Value::Null) => json!({}),
                Ok(value) => json!({ "ok": value }),
                Err(Failure::Fail(error)) => json!({
                    "err": { "_id": "Cause", "reasons": [{ "_tag": "Fail", "error": error }] },
                }),
                Err(other) => panic!("{tag} {}: {other:?}", case["name"]),
            };
            assert_eq!(
                without_time(actual),
                without_time(line["exit"].clone()),
                "{tag} {}",
                case["name"]
            );
            // Node hears of every write once, before its answer, with whether it succeeded.
            let told = told(&server);
            assert_eq!(told.len(), 1, "{tag} {}", case["name"]);
            assert_eq!(told[0]["number"], case["payload"]["number"]);
            assert_eq!(told[0]["host"], "github.com");
            assert_eq!(
                told[0]["succeeded"],
                json!(line["exit"].get("err").is_none())
            );
            let merged_at = match case["name"].as_str().unwrap() {
                "mergeWithSummary" | "mergeWithoutAgentCredits" => json!("2026-03-03T10:00:00Z"),
                "mergeConfirmedByReading" | "mergesStack" => json!("2026-03-02T10:00:00Z"),
                _ => Value::Null,
            };
            assert_eq!(told[0]["mergedAt"], merged_at, "{}", case["name"]);
            let stack = (method == "runAction")
                .then(|| case["payload"].get("stackNumber").is_some())
                .map_or(Value::Null, Value::Bool);
            assert_eq!(told[0]["stack"], stack, "{}", case["name"]);
        }
        assert_eq!(lock(&replay).asked, requests, "{method}");
    }
}

fn writes(request: &Value) -> bool {
    let query = request["body"]["query"].as_str();
    query.map_or(request["method"] != "GET", |query| {
        query.starts_with("mutation")
    })
}

/// GitHub may have done what it answered with an error, so a second try could do it twice.
#[tokio::test]
async fn a_write_the_host_breaks_off_is_neither_repeated_nor_handed_back() {
    for (method, _) in RECORDED {
        let mut exchanges = recorded(method);
        for exchange in &mut exchanges {
            if writes(exchange) {
                exchange["answer"] = json!({ "status": 502, "body": "Bad Gateway" });
            }
        }
        let replay = Arc::new(Mutex::new(Replay {
            recorded: exchanges,
            asked: Vec::new(),
        }));
        let server = recorded_server(replaying(Arc::clone(&replay))).await;
        // The node id of 7 is read again here, since no earlier case left it held.
        let node_id = recorded("comment")
            .into_iter()
            .find(|exchange| exchange["body"]["operationName"] == "PullRequestNodeId");
        lock(&replay).recorded.extend(node_id);
        let case = cases(method).remove(0);
        let call = Arc::clone(&server.live)
            .call(case["method"].as_str().unwrap(), case["payload"].clone());
        let Err(Failure::Fail(error)) = within(call).await else {
            panic!("{method}: expected a contract error");
        };
        assert_eq!(error["_tag"], "PullRequestOperationError", "{method}");
        let asked = lock(&replay).asked.clone();
        assert_eq!(
            asked.iter().filter(|asked| writes(asked)).count(),
            1,
            "{method}"
        );
        let told = told(&server);
        assert_eq!(told.len(), 1, "{method}");
        assert_eq!(told[0]["succeeded"], false, "{method}");
    }
}

#[tokio::test]
async fn what_ortresd_does_not_answer_goes_back_to_node_unasked() {
    let elsewhere = server_with("https://gitlab.com/acme/web.git", None).await;
    let alone = server_with(
        "https://github.com/acme/web.git",
        Some(Arc::new(NodeCalls::default())),
    )
    .await;
    let here = server().await;
    for (method, _) in RECORDED {
        let payload = cases(method).remove(0)["payload"].take();
        assert_eq!(
            elsewhere.call(method, payload.clone()).await,
            Err(hand_back())
        );
        assert_eq!(alone.call(method, payload).await, Err(hand_back()));
        // Not a pull request number, which Node refuses in its own words.
        let malformed = here.call(method, json!({ "number": "7" })).await;
        assert_eq!(malformed, Err(hand_back()), "{method}");
    }
    for (method, malformed) in [
        ("comment", json!({ "body": "" })),
        (
            "updateComment",
            json!({ "commentId": "c", "kind": "review", "body": "x" }),
        ),
        ("update", json!({ "title": " " })),
        (
            "submitReview",
            json!({ "verdict": "reject", "body": "", "comments": [] }),
        ),
        ("replyToThread", json!({ "body": "x" })),
        ("setReaction", json!({ "content": "tada", "reacted": true })),
        (
            "requestReviewers",
            json!({ "reviewers": [], "requested": true }),
        ),
        ("setLabels", json!({ "labels": [], "applied": true })),
        ("runAction", json!({ "action": "approve" })),
    ] {
        assert_eq!(
            here.call(method, malformed).await,
            Err(hand_back()),
            "{method}"
        );
    }
    for server in [&elsewhere, &alone, &here] {
        assert_eq!(lock(&server.asked).len(), 0);
        assert_eq!(lock(&server.told).len(), 0);
    }
}

#[tokio::test]
async fn a_write_needs_its_scope_and_an_object() {
    for (method, _) in RECORDED {
        let tag = format!("pullRequests.{method}");
        let request = |payload: Value| json!({ "_tag": "Request", "id": "1", "tag": tag, "payload": payload, "headers": [] });
        let answer = |scope: &str| {
            let scopes = Arc::new(vec![scope.to_owned()]);
            let router = crate::methods::with_pull_requests(Router::new(), &scopes, None);
            let request = request(json!({}));
            async move {
                let mut session = Session::new(Arc::new(router), Vec::new());
                session.handle_value(&request);
                session.next().await.encode()
            }
        };
        let refused = answer("orchestration:read").await;
        let error = &refused["exit"]["cause"][0]["error"];
        assert_eq!(error["_tag"], "EnvironmentAuthorizationError", "{refused}");
        assert_eq!(error["requiredPermission"], "source-control:write");
        let handed_back = answer("source-control:write").await;
        assert_eq!(
            handed_back["exit"]["cause"][0]["defect"]["_tag"],
            "OrtresdDefer"
        );

        let session = Session::new(Arc::new(Router::new()), Vec::new());
        assert!(crate::methods::is_local(&request(json!({})), &session));
        assert!(!crate::methods::is_local(&request(json!(null)), &session));
        assert!(!crate::methods::is_local(&request(json!([])), &session));
    }
}

#[test]
fn an_action_is_reported_with_the_merge_of_its_own_pull_request() {
    let reference = json!({
        "projectId": "p1", "host": "github.com", "repository": "acme/web", "number": 7,
    });
    let merges = broadcast::Sender::new(2);
    let report = |method: &str, input: Value, events: Vec<Value>| {
        let receiver = merges.subscribe();
        for event in events {
            merges.send(event).unwrap();
        }
        live_writes::report(method, &input, reference.clone(), true, receiver)
    };
    let merge = |number: i64| {
        json!({
            "projectId": "p1", "repository": "acme/web", "number": number,
            "mergedAt": format!("2026-01-0{number}T00:00:00Z"),
        })
    };
    let (tag, told) = report("pullRequests.comment", json!({}), Vec::new());
    assert_eq!(tag, "pullRequestWritten");
    assert_eq!(told.get("stack"), None);

    // The channel holds two, so the first is lost to the reader and the rest are still read.
    let events = vec![merge(5), merge(6), merge(7)];
    let (tag, told) = report(
        "pullRequests.runAction",
        json!({ "stackNumber": 3 }),
        events,
    );
    assert_eq!(tag, "pullRequestActed");
    assert_eq!(told["stack"], true);
    assert_eq!(told["mergedAt"], "2026-01-07T00:00:00Z");

    let (_, told) = report("pullRequests.runAction", json!({}), vec![merge(8)]);
    assert_eq!(told["stack"], false);
    assert_eq!(told.get("mergedAt"), None);
}

#[tokio::test(start_paused = true)]
async fn a_report_waits_for_a_node_that_is_away() {
    let node = Arc::new(NodeCalls::default());
    live_writes::tell(
        &node,
        &REFRESHES,
        ("pullRequestActed", json!({ "number": 7 })),
    )
    .await;
    let mut requests = node.subscribe();
    let request = requests.next().await.unwrap().unwrap().remove(0);
    assert_eq!(request["tag"], "pullRequestActed");
    assert_eq!(request["payload"], json!({ "number": 7 }));

    // Node saw this one, so a failure of its own does not send it again.
    let failure = vec![CauseReason::Die(json!("broken"))];
    node.answer(request["id"].as_u64().unwrap(), Exit::Failure(failure));
    let again = tokio::time::timeout(Duration::from_secs(60), requests.next()).await;
    assert!(again.is_err(), "{again:?}");
}

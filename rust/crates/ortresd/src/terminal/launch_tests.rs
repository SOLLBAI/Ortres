#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

//! The other side of apps/server/src/ortresd/OrtresdTerminals.test.ts.

use crate::node_calls::test_link::FakeLink as _;
use std::sync::Mutex;

use futures::StreamExt;
use ortres_protocol::Exit;

use super::*;

type Asked = Arc<Mutex<Vec<(String, Value)>>>;

/// Node, answering with `answer`; `None` leaves a request unanswered.
fn node_that(
    answer: impl Fn(&str, &Value) -> Option<Exit> + Send + 'static,
) -> (Arc<NodeCalls>, Asked) {
    let node = Arc::new(NodeCalls::default());
    let asked = Asked::default();
    let mut requests = node.subscribe();
    let (answers, log) = (Arc::downgrade(&node), asked.clone());
    tokio::spawn(async move {
        while let Some(Ok(batch)) = requests.next().await {
            for request in batch {
                let tag = request["tag"].as_str().unwrap().to_owned();
                let payload = request["payload"].clone();
                let exit = answer(&tag, &payload);
                log.lock().unwrap().push((tag, payload));
                if let (Some(node), Some(exit)) = (answers.upgrade(), exit) {
                    node.answer(request["id"].as_u64().unwrap(), exit);
                }
            }
        }
    });
    (node, asked)
}

fn env(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    let owned = |(name, value): &(&str, &str)| ((*name).to_owned(), (*value).to_owned());
    pairs.iter().map(owned).collect()
}

#[tokio::test(start_paused = true)]
async fn holds_node_s_workspace_lease_until_the_guard_goes() {
    let (node, asked) = node_that(|_, _| Some(Exit::Success(Value::Null)));
    let launch = NodeLaunch::new(node);
    let guard = launch.lease("/work/repo").await.unwrap();
    let (tag, payload) = asked.lock().unwrap()[0].clone();
    assert_eq!(tag, "vcsWriteLease");
    assert_eq!(payload["cwd"], "/work/repo");
    assert_eq!(payload["lock"], "workspace");
    assert_eq!(asked.lock().unwrap().len(), 1);
    drop(guard);
    tokio::time::sleep(Duration::from_millis(1)).await;
    let (tag, released) = asked.lock().unwrap().last().unwrap().clone();
    assert_eq!(tag, "vcsWriteRelease");
    assert_eq!(released["leaseId"], payload["leaseId"]);
}

#[tokio::test(start_paused = true)]
async fn asks_again_for_a_busy_workspace_but_not_after_a_refusal() {
    let node = Arc::new(NodeCalls::default());
    let mut requests = node.subscribe();
    let answers = node.clone();
    let asked = Arc::new(Mutex::new(0));
    let count = asked.clone();
    tokio::spawn(async move {
        while let Some(Ok(batch)) = requests.next().await {
            for request in batch {
                let id = request["id"].as_u64().unwrap();
                if request["tag"] != "vcsWriteLease" {
                    answers.answer(id, Exit::Success(Value::Null));
                    continue;
                }
                let attempt = {
                    let mut count = count.lock().unwrap();
                    *count += 1;
                    *count
                };
                if attempt == 1 {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    answers.answer(id, Exit::die("the lock stayed busy"));
                } else {
                    answers.answer(id, Exit::Success(Value::Null));
                }
            }
        }
    });
    let launch = NodeLaunch::new(node);
    assert!(launch.lease("/work/repo").await.is_ok());
    assert_eq!(*asked.lock().unwrap(), 2);

    let (refusing, _) = node_that(|_, _| Some(Exit::die("no")));
    let refused = NodeLaunch::new(refusing).lease("/work/repo").await;
    assert_eq!(
        refused.err().as_deref(),
        Some("Node gave no workspace lease for /work/repo")
    );
    let gone = NodeLaunch::new(Arc::default()).lease("/work/repo").await;
    assert!(gone.is_err());
}

#[tokio::test(start_paused = true)]
async fn provider_environments_and_their_errors_come_from_node() {
    let (node, asked) = node_that(|_, payload| {
        let answer = match payload["providerInstanceId"].as_str().unwrap() {
            "codex" => json!({ "env": { "A": "1", "HOME": "/instance" } }),
            "gone" => json!({ "error": {
                "_tag": "TerminalProviderInstanceNotFoundError", "providerInstanceId": "gone",
            } }),
            "broken" => json!({ "error": {
                "_tag": "TerminalProviderEnvironmentError", "providerInstanceId": "broken",
                "cause": { "name": "Error", "message": "no home" },
            } }),
            "odd" => json!({ "env": { "SECRET": 1 } }),
            _ => return Some(Exit::die("the terminal processes are not registered yet")),
        };
        Some(Exit::Success(answer))
    });
    let launch = NodeLaunch::new(node);
    let given = env(&[("A", "1")]);
    let resolved = launch.provider_env("codex", &given).await;
    assert_eq!(resolved.unwrap(), env(&[("A", "1"), ("HOME", "/instance")]));
    let (tag, payload) = asked.lock().unwrap()[0].clone();
    assert_eq!(tag, "terminalProviderEnvironment");
    assert_eq!(
        payload,
        json!({ "providerInstanceId": "codex", "env": { "A": "1" } })
    );

    let error = launch.provider_env("gone", &given).await.unwrap_err();
    assert_eq!(
        error.to_wire(),
        json!({ "_tag": "TerminalProviderInstanceNotFoundError", "providerInstanceId": "gone" })
    );
    let error = launch.provider_env("broken", &given).await.unwrap_err();
    assert_eq!(
        error.to_wire(),
        json!({
            "_tag": "TerminalProviderEnvironmentError", "providerInstanceId": "broken",
            "cause": { "name": "Error", "message": "no home" },
        })
    );
    for unanswered in ["odd", "other"] {
        let error = launch.provider_env(unanswered, &given).await.unwrap_err();
        let TerminalError::Unavailable(message) = error else {
            panic!("expected an unavailable environment");
        };
        assert!(!message.contains("SECRET"));
    }
}

#[tokio::test(start_paused = true)]
async fn a_lease_nobody_waits_for_any_more_is_given_back() {
    // Node never answers: its folder stays busy.
    let (node, asked) = node_that(|tag, _| (tag != "vcsWriteLease").then(|| Exit::die("no")));
    let launch = NodeLaunch::new(node);
    let waited = tokio::time::timeout(Duration::from_secs(5), launch.lease("/work/repo")).await;
    assert!(waited.is_err());
    tokio::time::sleep(Duration::from_millis(1)).await;
    let seen = asked.lock().unwrap().clone();
    let tags: Vec<&str> = seen.iter().map(|(tag, _)| tag.as_str()).collect();
    assert_eq!(tags, ["vcsWriteLease", "vcsWriteRelease"]);
    assert_eq!(seen[0].1["leaseId"], seen[1].1["leaseId"]);
    // Past the 30 s after which a busy folder is asked for again.
    tokio::time::sleep(Duration::from_secs(120)).await;
    assert_eq!(asked.lock().unwrap().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn the_port_scanner_hears_the_newest_of_each_terminal_in_order() {
    let (node, asked) = node_that(|_, _| Some(Exit::Success(Value::Null)));
    let ports = NodePorts::new(node);
    ports.register("thread-1", "term-2", &[5]);
    ports.register("thread-1", "term-1", &[7]);
    ports.unregister("thread-1", "term-2");
    ports.register("thread-1", "term-1", &[7, 8]);
    tokio::time::sleep(Duration::from_millis(1)).await;
    let ended = json!({ "threadId": "thread-1", "terminalId": "term-2" });
    let registered = json!({
        "threadId": "thread-1", "terminalId": "term-1", "processIds": [7, 8],
    });
    assert_eq!(
        *asked.lock().unwrap(),
        [(PORTS.to_owned(), ended), (PORTS.to_owned(), registered)]
    );
}

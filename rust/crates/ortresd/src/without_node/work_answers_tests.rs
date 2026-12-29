//! Against what Node answered (rust/fixtures/golden/work_without_node/node.json and
//! rust/fixtures/golden/peerLinks/node.ndjson). No test here lets ortresd run the threads.

use std::time::Duration;

use pretty_assertions::assert_eq;

use super::*;
use crate::node_calls::{NodeCallError, NodeCalls};
use crate::node_dispatch;

const NODE: &str = include_str!("../../../../fixtures/golden/work_without_node/node.json");
const LINKS: &str = include_str!("../../../../fixtures/golden/peerLinks/node.ndjson");
const LONG: Duration = Duration::from_secs(30);

/// Fails every request with `code`, or never answers.
fn failing(code: Option<&'static str>) -> HttpClient {
    Arc::new(move |_| match code {
        Some(code) => std::future::ready(Err(code.to_owned())).boxed(),
        None => std::future::pending().boxed(),
    })
}

fn node(secrets: ServerSecretStore) -> NodeCalls {
    let node = NodeCalls::default();
    node.answer_here(answer_here(Inputs {
        tables: Arc::default(),
        secrets: Arc::new(secrets),
        secrets_dir: PathBuf::new(),
        http: failing(Some("ECONNREFUSED")),
    }));
    node
}

#[tokio::test]
async fn reads_the_origin_of_the_hooks_as_node_does() {
    let recorded: Value = serde_json::from_str(NODE).unwrap();
    for case in recorded["origins"].as_array().unwrap() {
        let secrets = ServerSecretStore::in_memory();
        for (name, value) in [
            (RELAY_URL_SECRET, &case["relayUrl"]),
            (CLOUD_ENDPOINT_RUNTIME_CONFIG, &case["config"]),
        ] {
            if let Some(value) = value.as_str() {
                secrets.set(name, value.as_bytes()).unwrap();
            }
        }
        let node = node(secrets);
        let answer = node.call("scheduledTaskWebhookOrigin", json!({}), LONG);
        assert_eq!(answer.await, Ok(case["answer"].clone()), "{}", case["name"]);
    }
}

/// The address and the failure of a recorded link.
fn recorded_failure(name: &str) -> (String, Value) {
    let mut lines = LINKS
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap());
    let line = lines.find(|line| line["name"] == name).unwrap();
    let error = &line["exit"]["err"]["reasons"][0]["error"];
    let failure = json!({ "reason": error["reason"], "message": error["message"] });
    (line["payload"]["url"].as_str().unwrap().to_owned(), failure)
}

#[tokio::test(start_paused = true)]
async fn tells_why_a_machine_was_not_reached_as_node_does() {
    for (name, code) in [
        ("link.refused", Some("ECONNREFUSED")),
        ("link.unknownHost", Some("ENOTFOUND")),
        ("link.selfSigned", Some("DEPTH_ZERO_SELF_SIGNED_CERT")),
        ("link.silent", None),
    ] {
        let (origin, failure) = recorded_failure(name);
        let answer = probe_failure(failing(code), json!({ "origin": origin }));
        assert_eq!(answer.await, Ok(failure), "{name}");
    }
    // No code of Node's: the caller keeps its own words.
    for code in ["", "bad port"] {
        let origin = json!({ "origin": "https://box.example" });
        let answer = probe_failure(failing(Some(code)), origin);
        assert_eq!(answer.await, Ok(Value::Null), "{code}");
    }
}

#[tokio::test]
async fn leaves_what_needs_the_threads_unanswered_until_they_run() {
    let node = node(ServerSecretStore::in_memory());
    for tag in [
        "scheduledTaskReady",
        "scheduledTaskProjectFolder",
        "scheduledTaskConsumeSecret",
        project_clone_node::CREATE,
        project_clone_node::DONE,
        node_dispatch::TAG,
    ] {
        let answer = node.call(tag, json!({ "op": "ready", "projectId": "p" }), LONG);
        assert_eq!(answer.await, Err(NodeCallError::NotConnected), "{tag}");
    }
}

#[tokio::test]
async fn refuses_to_run_a_workflow_and_goes_on_without_one() {
    let node = node(ServerSecretStore::in_memory());
    let call = |tag: &'static str, payload: Value| {
        let node = &node;
        async move { node.call(tag, payload, LONG).await.unwrap() }
    };
    let load = call("workflowLoad", json!({ "module": "/w/a.ts", "load": 1 })).await;
    assert!(load["error"]["cause"].as_str().unwrap().contains("Node"));
    assert_eq!(
        call("workflowBuild", json!({ "definitions": [] })).await,
        Value::Null
    );
    assert_eq!(call("workflowClose", json!({})).await, Value::Null);
    let hooks = call("workflowCall", json!({ "method": "hooks", "args": {} })).await;
    assert_eq!(hooks, json!({ "value": [] }));
    for method in ["start", "signal", "answer", "resume", "cancel", "sweep"] {
        let refused = call("workflowCall", json!({ "method": method, "args": {} })).await;
        assert_eq!(refused["error"]["_tag"], "WorkflowInputError", "{method}");
    }
}

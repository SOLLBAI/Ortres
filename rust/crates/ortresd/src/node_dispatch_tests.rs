#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use crate::node_calls::test_link::FakeLink as _;
use std::sync::Arc;

use futures::StreamExt;
use ortres_protocol::{Exit, Failure};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::*;

/// Sends one command and has "Node" answer it with `exit`; `None` drops Node instead.
async fn answered(exit: Option<Exit>) -> Result<Value, NodeRefusal> {
    let node = Arc::new(NodeCalls::default());
    let mut requests = node.subscribe();
    let answer = async {
        let request = requests.next().await.expect("request").expect("chunk");
        assert_eq!(request[0]["tag"], TAG);
        assert_eq!(
            request[0]["payload"],
            json!({ "op": "projectCreate", "input": 1 })
        );
        match exit {
            Some(exit) => node.answer(request[0]["id"].as_u64().expect("id"), exit),
            None => drop(requests),
        }
    };
    let (sent, ()) = tokio::join!(dispatch(&node, "projectCreate", json!(1)), answer);
    sent
}

#[tokio::test]
async fn a_refusal_carries_nodes_error_and_is_settled() {
    let ok = answered(Some(Exit::Success(json!({ "ok": { "sequence": 4 } })))).await;
    assert_eq!(ok, Ok(json!({ "sequence": 4 })));

    let error = json!({ "error": {
        "message": "Workspace /a already belongs to project p.",
        "defect": { "name": "ProjectConflictError" },
        "conflictingProjectId": "p",
    } });
    let refused = answered(Some(Exit::Success(error))).await.unwrap_err();
    assert_eq!(refused.conflicting_project_id.as_deref(), Some("p"));
    assert_eq!(*refused.defect, json!({ "name": "ProjectConflictError" }));
    assert!(!refused.outcome_unknown);
}

#[tokio::test]
async fn a_node_that_goes_away_leaves_the_outcome_unknown() {
    let gone = answered(None).await.unwrap_err();
    assert!(gone.outcome_unknown);

    let never_sent = dispatch(&NodeCalls::default(), "projectCreate", json!(1)).await;
    assert!(!never_sent.unwrap_err().outcome_unknown);
}

#[tokio::test]
async fn without_node_a_method_hands_back_before_it_writes() {
    let handed_back = ready(&NodeCalls::default()).await;
    assert!(
        matches!(handed_back, Err(Failure::Die(_))),
        "{handed_back:?}"
    );
}

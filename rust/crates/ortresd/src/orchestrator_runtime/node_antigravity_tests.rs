use crate::node_calls::test_link::FakeLink as _;
use std::sync::Arc;

use futures::StreamExt as _;
use ortres_protocol::message::Exit;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::NodeSessions;

fn sessions() -> NodeSessions {
    NodeSessions {
        node: Arc::default(),
        instance_id: "agy".to_owned(),
    }
}

/// Runs `task` while Node gives `answer` to its one request, and returns that request.
async fn answered<T>(
    sessions: &NodeSessions,
    task: impl Future<Output = T>,
    answer: Value,
) -> (T, Value) {
    let mut requests = sessions.node.subscribe();
    let answering = async {
        let request = requests.next().await.unwrap().unwrap().remove(0);
        let id = request["id"].as_u64().unwrap();
        sessions.node.answer(id, Exit::Success(answer));
        assert_eq!(request["tag"], "orchestrationAntigravity");
        request["payload"].clone()
    };
    tokio::join!(task, answering)
}

#[tokio::test]
async fn node_says_whether_a_process_may_start() {
    let sessions = sessions();
    let refusal = json!({ "operation": "startProcess", "detail": "Sign-in is in progress." });
    let (refused, asked) = answered(&sessions, sessions.refusal(), refusal).await;
    let refused = refused.unwrap();
    assert_eq!(refused.0, "startProcess");
    assert_eq!(refused.1, "Sign-in is in progress.");
    assert_eq!(
        asked,
        json!({ "op": "processRefusal", "instanceId": "agy" })
    );

    let (refused, _) = answered(&sessions, sessions.refusal(), Value::Null).await;
    assert!(refused.is_none());
    // An answer that says nothing is no permission.
    let (refused, _) = answered(&sessions, sessions.refusal(), json!({})).await;
    assert!(refused.unwrap().1.contains("did not say whether"));
}

#[tokio::test]
async fn node_hears_what_a_session_reports() {
    let sessions = sessions();
    for (mut event, heard) in [
        (
            json!({ "_tag": "ConfigOptionsUpdated", "configOptions": [{ "id": "model" }] }),
            json!({
                "op": "configOptions",
                "instanceId": "agy",
                "configOptions": [{ "id": "model" }],
            }),
        ),
        (
            json!({ "_tag": "AvailableCommandsUpdated", "availableCommands": [{ "name": "goal" }] }),
            json!({
                "op": "availableCommands",
                "instanceId": "agy",
                "commands": [{ "name": "goal" }],
                "cwd": "/work",
            }),
        ),
    ] {
        let told = sessions.session_event(&mut event, "/work".to_owned());
        assert_eq!(answered(&sessions, told, Value::Null).await.1, heard);
    }
}

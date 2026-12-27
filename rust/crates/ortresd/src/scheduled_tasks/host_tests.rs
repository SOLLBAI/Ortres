#![allow(clippy::expect_used)]
use super::*;
use crate::owned_tables::testing::{HEAD, tables_expecting};
use ortres_forge::node_calls::ChunkStream;
use pretty_assertions::assert_eq;

/// Node's subscription, answering each request with what `answer` makes of it.
fn node_answering(answer: impl Fn(&str, &Value) -> Value + Send + 'static) -> Arc<NodeCalls> {
    let node = Arc::new(NodeCalls::default());
    let mut requests: ChunkStream = node.subscribe();
    let answers = Arc::clone(&node);
    tokio::spawn(async move {
        while let Some(Ok(batch)) = requests.next().await {
            for request in batch {
                let value = answer(
                    request["tag"].as_str().unwrap_or_default(),
                    &request["payload"],
                );
                let id = request["id"].as_u64().unwrap_or_default();
                answers.answer(id, ortres_protocol::Exit::Success(value));
            }
        }
    });
    node
}

fn inputs(node: Arc<NodeCalls>) -> NodeInputs {
    let connection = rusqlite::Connection::open_in_memory().expect("database");
    NodeInputs {
        node,
        sql: SqlClient::new(connection),
    }
}

fn send(fresh_context: bool) -> ThreadManagementSendInput {
    ThreadManagementSendInput {
        project_id: "p".to_owned(),
        command_id: "c".to_owned(),
        thread_id: "t".to_owned(),
        message_id: "m".to_owned(),
        scheduled_task_id: Some("s".to_owned()),
        sender_thread_id: None,
        linked_sender: None,
        text: "Do it".to_owned(),
        attachments: Vec::new(),
        model_selection: None,
        mode: ortres_orchestration::thread_management_service::ThreadManagementSendMode::Queue,
        fresh_context,
        output_schema: None,
        created_by: "user".to_owned(),
        creation_source: "web".to_owned(),
    }
}

#[tokio::test]
async fn a_send_takes_node_s_refusal_as_node_words_it() {
    let inputs = inputs(node_answering(|tag, payload| {
        assert_eq!(tag, "orchestrationDispatch");
        assert_eq!(payload["op"], "scheduledTaskSend");
        match payload["input"].get("freshContext") {
            Some(_) => json!({ "ok": { "error": "gone", "notFound": true } }),
            None => json!({ "ok": {} }),
        }
    }));
    assert_eq!(inputs.send_to_thread(send(false)).await, Ok(()));
    assert_eq!(
        inputs.send_to_thread(send(true)).await,
        Err(SendFailure::ThreadNotFound("gone".to_owned()))
    );
}

#[tokio::test]
async fn a_secret_node_refuses_is_its_message() {
    let inputs = inputs(node_answering(|_, payload| {
        if payload["ref"] == "known" {
            json!({ "secret": "s3cret" })
        } else {
            json!({ "error": "used" })
        }
    }));
    assert_eq!(inputs.consume("known", "p").await, Ok("s3cret".to_owned()));
    assert_eq!(inputs.consume("other", "p").await, Err("used".to_owned()));
}

#[tokio::test]
async fn leaves_a_newer_database_to_node() {
    let tables = tables_expecting(HEAD - 1);
    let host = Host {
        hosted: OnceCell::const_new(),
    };
    let refused = host
        .activate(&tables.owned, Arc::default(), &json!({}))
        .await;
    assert_eq!(
        refused,
        Err(Failure::Die(
            json!({ "_tag": "OrtresdDefer", "reason": "db" })
        ))
    );
    assert!(host.get().is_none());
}

#[test]
fn reads_the_webhook_request_node_sends() {
    let request = webhook_request(&json!({
        "hookId": "h", "token": "t", "method": "POST", "path": "/api/hooks/h",
        "query": "a=1", "headers": { "content-type": "text/plain" },
        "body": "aGk", "bodyText": "hi", "relayDeliveryId": "d",
    }))
    .expect("request");
    assert_eq!(request.body, b"hi");
    assert_eq!(request.relay_delivery_id.as_deref(), Some("d"));
    assert_eq!(request.received_at, None);
}

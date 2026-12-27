#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use futures::StreamExt;
use ortres_protocol::Exit;
use pretty_assertions::assert_eq;

use super::*;
use crate::owned_tables::testing::tables;

/// Asks for a share while a stand-in for Node answers the hostname and the command.
async fn create_with(
    settings: Value,
    hostname: Value,
    command_answer: Value,
) -> (Result<Value, Failure>, Vec<String>) {
    let tables = tables();
    let secrets = tempfile::tempdir().expect("dir");
    let node = Arc::new(NodeCalls::default());
    let mut requests = node.subscribe();
    let sources = Sources {
        node: Arc::clone(&node),
        db: tables.store(),
        read_settings: Arc::new(move || Some(settings.clone())),
        secrets_dir: secrets.path().to_path_buf(),
    };
    let mut asked = Vec::new();
    let dispatcher = async {
        while let Some(request) = requests.next().await {
            let request = request.expect("request").remove(0);
            let op = request["payload"]["op"].as_str().expect("op").to_owned();
            let answer = match op.as_str() {
                "connectHostname" => json!({ "ok": hostname }),
                _ => command_answer.clone(),
            };
            asked.push(op);
            node.answer(request["id"].as_u64().expect("id"), Exit::Success(answer));
        }
        std::future::pending::<()>().await;
    };
    let answer = tokio::select! {
        answer = create(sources, "thread-1".to_owned()) => answer,
        () = dispatcher => panic!("the dispatcher does not end"),
    };
    (answer, asked)
}

fn refused(reason: &str) -> Result<Value, Failure> {
    Err(Failure::Fail(
        json!({ "_tag": "GuestShareCreateError", "reason": reason }),
    ))
}

#[tokio::test]
async fn nothing_is_written_while_sharing_is_off_or_connect_is_down() {
    let on = json!({ "guestSharingEnabled": true });
    let ok = json!({ "ok": null });
    let (answer, asked) = create_with(json!({}), json!("host.example"), ok.clone()).await;
    assert_eq!(answer, refused("disabled"));
    assert_eq!(asked, ["connectHostname"]);

    let (answer, asked) = create_with(on, Value::Null, ok).await;
    assert_eq!(answer, refused("connect_unavailable"));
    assert_eq!(asked, ["connectHostname"]);
}

#[tokio::test]
async fn a_command_node_refuses_is_an_unavailable_thread() {
    let on = json!({ "guestSharingEnabled": true });
    let error = json!({ "error": { "message": "No.", "defect": {} } });
    let (answer, asked) = create_with(on, json!("host.example"), error).await;
    assert_eq!(answer, refused("thread_unavailable"));
    assert_eq!(asked, ["connectHostname", "guestShareOpen"]);
}

/// Node's answers with sharing off, then on without a Connect tunnel.
#[tokio::test]
async fn refuses_as_node_was_recorded_to() {
    let recorded = include_str!("../../../../fixtures/golden/guestShare.create/node.ndjson");
    let mut answered = 0;
    for line in recorded.lines() {
        let case: Value = serde_json::from_str(line).unwrap();
        let settings = json!({ "guestSharingEnabled": case["name"] != "create.disabled" });
        let (answer, _asked) = create_with(settings, Value::Null, json!({ "ok": null })).await;
        let expected = case["exit"]["err"]["reasons"][0]["error"].clone();
        assert_eq!(answer, Err(Failure::Fail(expected)), "{line}");
        answered += 1;
    }
    assert_eq!(answered, 2);
}

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use crate::node_calls::test_link::FakeLink as _;
use futures::StreamExt;
use ortres_protocol::Exit;
use pretty_assertions::assert_eq;

use super::*;
use crate::owned_tables::testing::{TestTables, tables};

/// Asks for a share while a stand-in for Node answers the hostname and the command.
async fn create_with(
    settings: Value,
    hostname: Value,
    command_answer: Value,
) -> (Result<Value, Failure>, Vec<String>) {
    let secrets = tempfile::tempdir().expect("dir");
    let on_command = |_: &Value| command_answer.clone();
    create_on(&tables(), secrets.path(), settings, hostname, on_command).await
}

/// `create_with` over these tables and secrets, with "Node" doing `on_command` with the command.
async fn create_on(
    tables: &TestTables,
    secrets_dir: &std::path::Path,
    settings: Value,
    hostname: Value,
    on_command: impl Fn(&Value) -> Value,
) -> (Result<Value, Failure>, Vec<String>) {
    let node = Arc::new(NodeCalls::default());
    let mut requests = node.subscribe();
    let sources = Sources {
        node: Arc::clone(&node),
        db: tables.store(),
        read_settings: Arc::new(move || Some(settings.clone())),
        secrets_dir: secrets_dir.to_path_buf(),
    };
    let mut asked = Vec::new();
    let dispatcher = async {
        while let Some(request) = requests.next().await {
            let request = request.expect("request").remove(0);
            let op = request["payload"]["op"].as_str().expect("op").to_owned();
            let answer = match op.as_str() {
                "connectHostname" => json!({ "ok": hostname }),
                _ => on_command(&request["payload"]["input"]),
            };
            asked.push(op);
            node.answer(request["id"].as_u64().expect("id"), Exit::Success(answer));
        }
        std::future::pending::<()>().await;
    };
    let answer = tokio::select! {
        answer = create(sources, "tl".to_owned()) => answer,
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

/// Tables holding thread `tl`, as recorded from Node.
fn tables_with_a_thread() -> TestTables {
    let tables = tables();
    let node = tables.node();
    for script in [
        include_str!("../../../../fixtures/golden/shell_snapshot/schema.sql"),
        include_str!("../../../../fixtures/golden/thread_projection/timeline.sql"),
    ] {
        node.execute_batch(script).unwrap();
    }
    tables
}

#[tokio::test]
async fn a_share_node_wrote_is_answered_with_its_signed_link() {
    let on = json!({ "guestSharingEnabled": true });
    for another in [false, true] {
        let tables = tables_with_a_thread();
        let secrets = tempfile::tempdir().expect("dir");
        let written = std::sync::Mutex::new(Value::Null);
        // "Node" records the share on the thread, as its projection does.
        let on_command = |command: &Value| {
            let id = match another {
                true => json!("another-share"),
                false => command["shareId"].clone(),
            };
            let share = json!({
                "id": id,
                "host": command["host"],
                "expiresAt": command["expiresAt"],
                "createdAt": "2026-12-27T00:00:00.000Z",
                "guestName": null,
                "messages": [],
            });
            tables
                .node()
                .execute(
                    "UPDATE orchestration_v2_projection_threads
                       SET payload_json = json_set(payload_json, '$.guestShare', json(?1))
                     WHERE thread_id = 'tl'",
                    [share.to_string()],
                )
                .unwrap();
            *written.lock().unwrap() = share;
            json!({ "ok": { "sequence": 1 } })
        };
        let (answer, _asked) = create_on(
            &tables,
            secrets.path(),
            on.clone(),
            json!("host.example"),
            on_command,
        )
        .await;
        if another {
            assert_eq!(answer, refused("changed"));
            continue;
        }
        let share = written.into_inner().unwrap();
        let store = Arc::new(ServerSecretStore::open(secrets.path()).unwrap());
        let signer = guest_share_signer(move |name, bytes| store.get_or_create_random(name, bytes));
        let invite = sign_invite(&signer, share["id"].as_str().unwrap()).unwrap();
        let url = format!("https://host.example/guest#{invite}");
        assert_eq!(answer, Ok(json!({ "url": url, "share": share })));
    }
}

/// The key, share id and invite are from `GuestShareService.create` of the Node server, run in
/// its test layer; the key is the secret it made there.
#[test]
fn signs_an_invite_as_node_does() {
    let key: Vec<u8> = (0..64)
        .step_by(2)
        .map(|at| {
            let pair =
                &"3485293629db42156be3c018d7f8df93de7e6959480e72fcc255d9ce13290100"[at..at + 2];
            u8::from_str_radix(pair, 16).unwrap()
        })
        .collect();
    let signer = guest_share_signer(move |_, _| Ok(key.clone()));
    assert_eq!(
        sign_invite(&signer, "h2AjA5PENTRJcGhn-6fvwg").unwrap(),
        "h2AjA5PENTRJcGhn-6fvwg.6JY6e6T3qRv1wSJ5I_DYeg"
    );
}

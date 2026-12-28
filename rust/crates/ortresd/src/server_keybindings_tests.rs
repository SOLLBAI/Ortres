#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use ortres_protocol::Session;
use pretty_assertions::assert_eq;

use super::*;
use crate::methods::{is_local, may_hand_back};
use crate::shared_file_turn::tests::FakeNode;
use crate::vcs_write::WRITE_RELEASE;

struct Files(tempfile::TempDir);

impl Files {
    fn new(contents: Option<&str>) -> Self {
        let files = Self(tempfile::tempdir().unwrap());
        if let Some(contents) = contents {
            std::fs::write(files.path(), contents).unwrap();
        }
        files
    }

    fn path(&self) -> PathBuf {
        self.0.path().join("keybindings.json")
    }

    fn read(&self) -> Option<String> {
        std::fs::read_to_string(self.path()).ok()
    }
}

/// The wire form of an answer, with the path of the file replaced.
fn exit_json(answer: Result<Value, Failure>, path: &Path) -> Value {
    let mut exit = match answer {
        Ok(value) => json!({ "_tag": "Success", "value": value }),
        Err(Failure::Fail(error)) => {
            json!({ "_tag": "Failure", "cause": [{ "_tag": "Fail", "error": error }] })
        }
        Err(Failure::Die(defect)) => panic!("{defect}"),
    };
    if let Some(config_path) = exit.pointer_mut("/cause/0/error/configPath") {
        assert_eq!(*config_path, json!(path.to_string_lossy()));
        *config_path = json!("<config>");
    }
    exit
}

#[tokio::test]
async fn changes_the_file_and_answers_as_node_does() {
    let cases: Vec<Value> = serde_json::from_str(include_str!(
        "../../../fixtures/golden/server.keybindings/cases.json"
    ))
    .unwrap();
    let recorded: Vec<Value> =
        include_str!("../../../fixtures/golden/server.keybindings/node.ndjson")
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
    assert_eq!(cases.len(), recorded.len());
    let node = FakeNode::new();
    for (case, recorded) in cases.iter().zip(&recorded) {
        assert_eq!(case["name"], recorded["name"]);
        let files = Files::new(case["file"].as_str());
        let tag = case["method"].as_str().unwrap();
        assert!(is_valid_input(tag, &case["payload"]), "{}", case["name"]);
        let answer = answer(tag, Arc::clone(&node.calls), files.path(), &case["payload"]).await;
        let ours = json!({
            "name": case["name"],
            "exit": exit_json(answer, &files.path()),
            "file": files.read(),
        });
        // As text, so that the order of the keys counts.
        assert_eq!(ours.to_string(), recorded.to_string());
    }
}

#[tokio::test]
async fn hands_back_a_file_it_cannot_answer_for_and_leaves_it_alone() {
    let node = FakeNode::new();
    let payload = json!({ "key": "mod+shift+y", "command": "chat.new" });
    for contents in [
        "{}",
        "[{",
        r#"[{ "key": "mod+x", "command": "from.a.newer.build" }]"#,
        "[1.5]",
        r#"[{ "key": "mod+", "command": "chat.new", "note": { "b": 1, "1": 2 } }]"#,
    ] {
        for tag in [UPSERT_KEYBINDING, REMOVE_KEYBINDING] {
            let files = Files::new(Some(contents));
            let answer = answer(tag, Arc::clone(&node.calls), files.path(), &payload).await;
            assert_eq!(answer, Err(unsupported()), "{tag} {contents}");
            assert_eq!(files.read().as_deref(), Some(contents));
        }
    }
    assert!(node.keybindings.try_lock().is_ok());
}

#[tokio::test]
async fn writes_only_while_it_holds_nodes_lock() {
    let mut node = FakeNode::new();
    let payload = json!({ "key": "mod+shift+y", "command": "thread.stop" });
    let files = Files::new(Some("[]"));
    let nodes_write = Arc::clone(&node.keybindings).lock_owned().await;
    let calls = Arc::clone(&node.calls);
    let mut changing = Box::pin(answer(UPSERT_KEYBINDING, calls, files.path(), &payload));
    tokio::select! {
        _ = &mut changing => panic!("wrote during Node's write"),
        () = node.saw("vcsWriteLease keybindings") => {}
    }
    assert_eq!(files.read().as_deref(), Some("[]"));
    drop(nodes_write);
    changing.await.unwrap();
    // Node has told its subscribers by the time it answers this.
    node.saw(WRITE_RELEASE).await;
    let saved = files.read();
    assert!(
        saved
            .as_ref()
            .is_some_and(|text| text.contains("thread.stop"))
    );

    node.refuse(true);
    let refused = answer(
        REMOVE_KEYBINDING,
        Arc::clone(&node.calls),
        files.path(),
        &payload,
    )
    .await;
    assert_eq!(refused, Err(hand_back_because(HandBack::Lease)));
    assert_eq!(files.read(), saved);

    let change = Change::read(REMOVE_KEYBINDING, &payload).unwrap();
    let lapsed: StillHeld = Arc::new(|| false);
    assert_eq!(
        apply(&change, &files.path(), &lapsed),
        Err(hand_back_because(HandBack::Lease))
    );
    assert_eq!(files.read(), saved);
}

#[test]
fn takes_only_what_node_decodes() {
    let session = Session::new(Arc::new(Router::new()), Vec::new());
    let taken = |tag: &str, payload: Value| {
        let request =
            json!({ "_tag": "Request", "id": "1", "tag": tag, "payload": payload, "headers": [] });
        is_local(&request, &session)
    };
    for tag in [UPSERT_KEYBINDING, REMOVE_KEYBINDING] {
        assert!(may_hand_back(tag));
        assert!(taken(
            tag,
            json!({ "key": " k ", "command": "chat.new", "when": " a " })
        ));
        assert!(taken(
            tag,
            json!({ "key": "k", "command": "script.a-1.run" })
        ));
        for payload in [
            json!(null),
            json!({ "command": "chat.new" }),
            json!({ "key": " ", "command": "chat.new" }),
            json!({ "key": "k".repeat(65), "command": "chat.new" }),
            json!({ "key": "k", "command": "chat.nope" }),
            json!({ "key": "k", "command": "script.run" }),
            json!({ "key": "k", "command": "script..run" }),
            json!({ "key": "k", "command": "chat.new", "when": null }),
            json!({ "key": "k", "command": "chat.new", "when": "" }),
        ] {
            assert!(!taken(tag, payload.clone()), "{tag} {payload}");
        }
    }
    let replacing = |replace: Value| {
        taken(
            UPSERT_KEYBINDING,
            json!({ "key": "k", "command": "chat.new", "replace": replace }),
        )
    };
    assert!(replacing(json!({ "key": "j", "command": "chat.new" })));
    assert!(!replacing(json!(null)));
    assert!(!replacing(json!({ "key": "j" })));
}

#[tokio::test]
async fn asks_for_the_scope_node_asks_for() {
    let node = FakeNode::new();
    let files = Files::new(Some("[]"));
    let call = |scope: &str, tag: &'static str| {
        let settings = files.path().with_file_name("settings.json");
        let router = routes(Router::new(), &[scope.to_owned()], &node.calls, &settings);
        async move {
            let mut session = Session::new(Arc::new(router), Vec::new());
            session.handle_value(&json!({
                "_tag": "Request", "id": "1", "tag": tag, "headers": [],
                "payload": { "key": "esc", "command": "thread.stop" },
            }));
            session.next().await.encode()["exit"].clone()
        }
    };
    for tag in [UPSERT_KEYBINDING, REMOVE_KEYBINDING] {
        assert_eq!(crate::rpc_scopes::required_scope(tag), Some(SCOPE));
        let refused = call("orchestration:operate", tag).await;
        let error = &refused["cause"][0]["error"];
        assert_eq!(error["_tag"], "EnvironmentAuthorizationError", "{refused}");
        assert_eq!(error["requiredPermission"], SCOPE);
        assert_eq!(files.read().as_deref(), Some("[]"));
    }
    let saved = call(SCOPE, UPSERT_KEYBINDING).await;
    assert_eq!(saved["_tag"], "Success", "{saved}");
    assert_ne!(files.read().as_deref(), Some("[]"));
}

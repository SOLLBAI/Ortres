use std::sync::Arc;

use ortres_protocol::{Router, Session};
use pretty_assertions::assert_eq;

use super::*;

const GOLDEN: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../fixtures/golden/assets.persistChatAttachments/node.ndjson"
);

fn is_local(payload: Value) -> bool {
    let session = Session::new(Arc::new(Router::new()), Vec::new());
    crate::methods::is_local(
        &json!({ "_tag": "Request", "id": "1", "tag": "assets.persistChatAttachments", "payload": payload, "headers": [] }),
        &session,
    )
}

fn state_dir() -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("attachments")).unwrap();
    let state_dir = root.path().to_path_buf();
    (root, state_dir)
}

fn listing(state_dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(state_dir.join("attachments"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn image(name: &str) -> Value {
    json!({
        "type": "image",
        "name": name,
        "mimeType": "image/png",
        "sizeBytes": 3,
        "dataUrl": "data:image/png;base64,AP/+",
    })
}

fn payload(attachments: Vec<Value>) -> Value {
    json!({ "threadId": "thread", "messageId": "message", "attachments": attachments })
}

#[tokio::test]
async fn answers_the_recorded_cases_like_node() {
    let mut answered = 0;
    let mut handed_back = 0;
    for line in std::fs::read_to_string(GOLDEN).unwrap().lines() {
        let case: Value = serde_json::from_str(line).unwrap();
        let name = case["name"].as_str().unwrap();
        let (_root, state_dir) = state_dir();
        assert!(is_local(case["payload"].clone()), "{name}");
        let result = answer(case["payload"].clone(), state_dir.clone()).await;
        if let Some(expected) = case["exit"].get("ok") {
            assert_eq!(result, Ok(expected.clone()), "{name}");
            let uploads = case["payload"]["attachments"].as_array().unwrap();
            assert_eq!(listing(&state_dir).len(), uploads.len(), "{name}");
            answered += 1;
        } else {
            // Node says what is wrong, so nothing may be written first.
            assert_eq!(result, Err(hand_back_because(HandBack::Gate)), "{name}");
            assert_eq!(listing(&state_dir), Vec::<String>::new(), "{name}");
            handed_back += 1;
        }
    }
    assert_eq!((answered, handed_back), (4, 3));
}

#[tokio::test]
async fn writes_the_bytes_under_the_returned_id() {
    let (_root, state_dir) = state_dir();
    let result = answer(payload(vec![image("a.png")]), state_dir.clone())
        .await
        .unwrap();
    let id = result["attachments"][0]["id"].as_str().unwrap();
    let file = state_dir.join("attachments").join(format!("{id}.png"));
    assert_eq!(std::fs::read(file).unwrap(), [0x00, 0xff, 0xfe]);
    assert_eq!(
        answer(payload(vec![image("a.png")]), state_dir.clone()).await,
        Ok(result)
    );
    assert_eq!(listing(&state_dir).len(), 1);
}

#[tokio::test]
async fn one_refused_attachment_writes_none() {
    let (_root, state_dir) = state_dir();
    let mut wrong = image("b.png");
    wrong["sizeBytes"] = json!(4);
    let result = answer(payload(vec![image("a.png"), wrong]), state_dir.clone()).await;
    assert_eq!(result, Err(hand_back_because(HandBack::Gate)));
    assert_eq!(listing(&state_dir), Vec::<String>::new());
}

#[tokio::test]
async fn a_failed_write_is_answered_like_node() {
    let root = tempfile::tempdir().unwrap();
    let result = answer(payload(vec![image("a.png")]), root.path().to_path_buf()).await;
    assert_eq!(
        result,
        Err(Failure::Fail(json!({
            "_tag": "PersistChatAttachmentsError",
            "message": "Could not persist attachment a.png.",
        })))
    );
}

#[test]
fn inputs_node_would_refuse_or_rewrite_go_to_node() {
    assert!(is_local(payload(vec![image("a.png")])));
    for (key, value) in [
        ("type", json!("file")),
        ("name", json!(" a.png")),
        ("name", json!("folder/a.png")),
        ("name", json!("a".repeat(256))),
        ("mimeType", json!("text/plain")),
        ("sizeBytes", json!(10 * 1024 * 1024 + 1)),
        ("dataUrl", json!("")),
        ("id", json!("../a")),
        ("id", Value::Null),
        ("source", json!({ "kind": "snap-shot" })),
    ] {
        let mut attachment = image("a.png");
        attachment[key] = value;
        assert!(!is_local(payload(vec![attachment])), "{key}");
    }
    assert!(!is_local(payload(vec![image("a.png"); 101])));
    assert!(!is_local(
        json!({ "threadId": " thread", "messageId": "message", "attachments": [] })
    ));
}

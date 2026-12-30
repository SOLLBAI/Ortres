//! `attachments.delete`: `deletePendingAttachment` in
//! `apps/server/src/assets/AttachmentUpload.ts`.
//!
//! Only `pending-…` uploads are deleted. An attachment a thread claimed has that thread's
//! segment in its id and is left alone, with the same empty answer.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use ortres_protocol::Failure;
use serde_json::{Value, json};

use crate::assets::attachment_upload::{
    delete_pending_attachment, parse_thread_segment_from_attachment_id,
    resolve_attachment_cleanup_path, resolve_attachment_path_by_id,
};
use crate::methods::{HandBack, hand_back_because};

const ATTACHMENT_ID_MAX_LENGTH: usize = 256;

/// `AttachmentDeleteInput`, limited to the characters of a real attachment id. An id with a
/// separator, dot or anything else that could name another path goes to Node.
pub fn is_valid_input(payload: &Value) -> bool {
    payload
        .get("attachmentId")
        .and_then(Value::as_str)
        .is_some_and(is_valid_id)
}

fn is_valid_id(id: &str) -> bool {
    (1..=ATTACHMENT_ID_MAX_LENGTH).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

/// Executes `attachment.cleanup` on ids already checked for references by the worker.
pub fn cleanup_effect(attachments_dir: &Path, attachment_ids: &[Value]) -> Result<Value, Failure> {
    let attachments_dir = attachments_dir
        .to_str()
        .ok_or_else(|| hand_back_because(HandBack::Io))?;
    let ids = attachment_ids
        .iter()
        .map(|id| {
            id.as_str()
                .filter(|id| is_valid_id(id))
                .ok_or_else(|| hand_back_because(HandBack::Gate))
        })
        .collect::<Result<Vec<_>, _>>()?;
    match std::fs::symlink_metadata(attachments_dir) {
        Ok(metadata) if metadata.is_dir() => {}
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Value::Null),
        _ => return Err(hand_back_because(HandBack::Io)),
    }
    let mut files = Vec::new();
    for id in ids {
        let Some(path) = resolve_attachment_cleanup_path(attachments_dir, id) else {
            continue;
        };
        let extracted_text = format!("{path}.txt");
        for file in [path, extracted_text] {
            match std::fs::symlink_metadata(&file) {
                Ok(metadata) if metadata.is_file() && !metadata.permissions().readonly() => {
                    files.push((id, file))
                }
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                _ => return Err(hand_back_because(HandBack::Io)),
            }
        }
    }
    for (id, file) in files {
        if let Err(error) = std::fs::remove_file(file)
            && error.kind() != ErrorKind::NotFound
        {
            return Err(Failure::Fail(
                json!({"attachmentId": id, "message": error.to_string()}),
            ));
        }
    }
    Ok(Value::Null)
}

/// Deletes the upload and its extracted text. Deleting is idempotent, so a file Rust may not
/// remove the way Node does (a link, or one still there afterwards) goes to Node. `is_alone` is
/// whether there is no Node.
pub async fn answer(payload: &Value, state_dir: PathBuf, is_alone: bool) -> Result<Value, Failure> {
    if !is_valid_input(payload) {
        return Err(hand_back_because(HandBack::Gate));
    }
    let attachment_id = payload["attachmentId"].as_str().unwrap_or_default();
    if parse_thread_segment_from_attachment_id(attachment_id).as_deref() != Some("pending") {
        return Ok(Value::Null);
    }
    // `attachmentsDir` in apps/server/src/config.ts.
    let attachments_dir = state_dir.join("attachments");
    let attachments_dir = attachments_dir.to_string_lossy();
    let Some(path) = resolve_attachment_path_by_id(&attachments_dir, attachment_id) else {
        return Ok(Value::Null);
    };
    if is_alone {
        // Node does not say either when a file stays.
        delete_pending_attachment(attachment_id, &attachments_dir).await;
        return Ok(Value::Null);
    }
    for path in [path.clone(), format!("{path}.txt")] {
        match tokio::fs::symlink_metadata(&path).await {
            Ok(metadata) if metadata.is_file() && !metadata.permissions().readonly() => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(hand_back_because(HandBack::Io)),
        }
    }
    delete_pending_attachment(attachment_id, &attachments_dir).await;
    if tokio::fs::symlink_metadata(&path).await.is_ok() {
        return Err(hand_back_because(HandBack::Io));
    }
    Ok(Value::Null)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use ortres_protocol::{Router, Session};
    use pretty_assertions::assert_eq;
    use serde_json::json;
    use std::path::Path;
    use std::sync::Arc;

    const UUID: &str = "00000000-0000-4000-8000-0000000000dd";

    fn is_local(payload: Value) -> bool {
        let session = Session::new(Arc::new(Router::new()), Vec::new());
        crate::methods::is_local(
            &json!({ "_tag": "Request", "id": "1", "tag": "attachments.delete", "payload": payload, "headers": [] }),
            &session,
        )
    }

    fn state_with(files: &[&str]) -> (tempfile::TempDir, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let attachments = root.path().join("attachments");
        std::fs::create_dir_all(&attachments).unwrap();
        for file in files {
            std::fs::write(attachments.join(file), b"pixels").unwrap();
        }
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

    async fn delete(state_dir: &Path, id: &str) -> Result<Value, Failure> {
        answer(
            &json!({ "attachmentId": id }),
            state_dir.to_path_buf(),
            false,
        )
        .await
    }

    #[test]
    fn takes_only_plain_attachment_ids() {
        for id in [
            format!("pending-{UUID}"),
            format!("pending-{UUID}-pdf"),
            format!("Thread_1-{UUID}"),
            "nonsense".to_string(),
            "a".repeat(256),
        ] {
            assert!(is_local(json!({ "attachmentId": id })), "{id}");
        }
        for payload in [
            json!(null),
            json!({}),
            json!({ "attachmentId": 1 }),
            json!({ "attachmentId": "" }),
            json!({ "attachmentId": "a".repeat(257) }),
            json!({ "attachmentId": format!(" pending-{UUID}") }),
            json!({ "attachmentId": format!("../pending-{UUID}") }),
            json!({ "attachmentId": format!("..\\pending-{UUID}") }),
            json!({ "attachmentId": format!("/pending-{UUID}") }),
            json!({ "attachmentId": format!("C:pending-{UUID}") }),
            json!({ "attachmentId": format!("pending-{UUID}.png") }),
            json!({ "attachmentId": format!("pending-{UUID}\u{0}") }),
        ] {
            assert!(!is_local(payload.clone()), "{payload}");
        }
        assert!(crate::methods::may_hand_back("attachments.delete"));
    }

    #[tokio::test]
    async fn deletes_only_the_pending_upload_and_its_text() {
        let image = format!("pending-{UUID}.png");
        let file = format!("pending-{UUID}-pdf.pdf");
        let text = format!("{file}.txt");
        let claimed = format!("thread-1-{UUID}.png");
        let (_root, state_dir) = state_with(&[&image, &file, &text, &claimed]);
        let outside = state_dir.join(&image);
        std::fs::write(&outside, b"outside").unwrap();

        assert_eq!(
            delete(&state_dir, &format!("pending-{UUID}-pdf")).await,
            Ok(Value::Null)
        );
        assert_eq!(listing(&state_dir), [image.clone(), claimed.clone()]);
        for id in [
            format!("pending-{UUID}"),
            format!("pending-{UUID}"),
            format!("thread-1-{UUID}"),
            "nonsense".to_string(),
        ] {
            assert_eq!(delete(&state_dir, &id).await, Ok(Value::Null), "{id}");
        }
        assert_eq!(listing(&state_dir), [claimed]);
        assert!(outside.exists());
    }

    #[tokio::test]
    async fn never_deletes_through_an_id_that_names_another_path() {
        let (_root, state_dir) = state_with(&[]);
        let outside = state_dir.join(format!("pending-{UUID}.png"));
        std::fs::write(&outside, b"outside").unwrap();
        assert_eq!(
            delete(&state_dir, &format!("../pending-{UUID}")).await,
            Err(hand_back_because(HandBack::Gate))
        );
        assert!(outside.exists());
    }

    #[tokio::test]
    async fn answers_for_a_file_that_stays_when_there_is_no_node() {
        let (_root, state_dir) = state_with(&[]);
        let id = format!("pending-{UUID}");
        let directory = state_dir.join("attachments").join(format!("{id}.png"));
        std::fs::create_dir_all(&directory).unwrap();
        let payload = json!({ "attachmentId": id });
        assert_eq!(answer(&payload, state_dir, true).await, Ok(Value::Null));
        assert!(directory.exists());
    }

    #[tokio::test]
    async fn leaves_a_directory_to_node() {
        let (_root, state_dir) = state_with(&[]);
        let directory = format!("pending-{UUID}.png");
        std::fs::create_dir(state_dir.join("attachments").join(&directory)).unwrap();
        assert_eq!(
            delete(&state_dir, &format!("pending-{UUID}")).await,
            Err(hand_back_because(HandBack::Io))
        );
        assert_eq!(listing(&state_dir), [directory]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn leaves_a_symlink_and_its_target_to_node() {
        let (_root, state_dir) = state_with(&[]);
        let target = state_dir.join("outside.png");
        std::fs::write(&target, b"outside").unwrap();
        let link = format!("pending-{UUID}.png");
        std::os::unix::fs::symlink(&target, state_dir.join("attachments").join(&link)).unwrap();
        assert_eq!(
            delete(&state_dir, &format!("pending-{UUID}")).await,
            Err(hand_back_because(HandBack::Io))
        );
        assert_eq!(listing(&state_dir), [link]);
        assert!(target.exists());
    }

    /// Node's recorded answers, and the folder it left. `tree.json` is
    /// `{"before": [file names], "after": [file names]}` of the attachments folder around the
    /// whole run.
    #[tokio::test]
    async fn matches_node_on_the_recorded_cases() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/golden/attachments.delete");
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();
        let cases: Vec<Value> = serde_json::from_str(&read("cases.json")).unwrap();
        let tree: Value = serde_json::from_str(&read("tree.json")).unwrap();
        let expected: Vec<Value> = read("node.ndjson")
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert!(!cases.is_empty());
        assert_eq!(cases.len(), expected.len(), "golden cases");
        let names = |key: &str| -> Vec<String> {
            let mut names: Vec<String> = serde_json::from_value(tree[key].clone()).unwrap();
            names.sort();
            names
        };
        let before = names("before");
        let (_root, state_dir) = state_with(&before.iter().map(String::as_str).collect::<Vec<_>>());
        for (case, want) in cases.iter().zip(&expected) {
            assert_eq!(case["name"], want["name"]);
            assert!(is_local(case["payload"].clone()), "{}", case["name"]);
            assert_eq!(
                answer(&case["payload"], state_dir.clone(), false).await,
                Ok(Value::Null),
                "{}",
                case["name"]
            );
            // The recorder writes a void result as an `exit` without `ok`.
            assert_eq!(want["exit"], json!({}), "{}", case["name"]);
        }
        assert_eq!(listing(&state_dir), names("after"));
    }
}

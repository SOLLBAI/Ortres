//! `attachments.createUploadUrl`: `issueAttachmentUploadUrl` in
//! `apps/server/src/assets/AttachmentUpload.ts`.
//!
//! The URL carries everything Node needs to accept the upload: its claims, signed with the
//! `asset-access-signing-key` secret. Node keeps no table of issued URLs, so one signed here
//! is as good as Node's own.

use std::path::{Path, PathBuf};

use ortres_fs::collation::alone;
use ortres_protocol::Failure;
use serde_json::{Value, json};

use crate::assets::attachment_upload::{
    AttachmentCreateUploadUrlInput, AttachmentUploadType, issue_attachment_upload_url,
};
use crate::methods::{HandBack, hand_back_because, is_untrimmed};

/// `PROVIDER_SEND_TURN_SUPPORTED_IMAGE_MIME_TYPES` in packages/contracts/src/chatAttachment.ts.
const IMAGE_MIME_TYPES: [&str; 4] = ["image/gif", "image/jpeg", "image/png", "image/webp"];
/// `PROVIDER_SEND_TURN_MAX_IMAGE_BYTES`.
const MAX_IMAGE_BYTES: u64 = 10 * 1024 * 1024;
/// `PROVIDER_SEND_TURN_MAX_FILE_BYTES`.
const MAX_FILE_BYTES: u64 = 50 * 1024 * 1024;
const NAME_MAX_LENGTH: usize = 255;
const MIME_TYPE_MAX_LENGTH: usize = 100;

/// `<secretsDir>/asset-access-signing-key.bin` (`AssetSigner.ts`, `ServerSecretStore.ts`).
const SIGNING_KEY_FILE: &str = "asset-access-signing-key.bin";

/// `AttachmentCreateUploadUrlInput`; anything it would reject or rewrite goes to Node.
pub fn is_valid_input(payload: &Value) -> bool {
    parse_input(payload, alone()).is_some()
}

/// `is_alone` is whether there is no Node for the names and types that it might read differently.
fn parse_input(payload: &Value, is_alone: bool) -> Option<AttachmentCreateUploadUrlInput> {
    let kind = match payload.get("type") {
        None => None,
        Some(kind) => Some(match kind.as_str()? {
            "image" => AttachmentUploadType::Image,
            "file" => AttachmentUploadType::File,
            _ => return None,
        }),
    };
    let name = payload.get("name")?.as_str()?;
    let mime_type = payload.get("mimeType")?.as_str()?;
    let size_bytes = payload.get("sizeBytes")?.as_u64()?;
    // Node reads the extension with the host's path rules, which differ from Rust's
    // once the name has a separator or a drive colon.
    let has_path = name.contains('/') || (cfg!(windows) && name.contains(['\\', ':']));
    let valid_name = !name.is_empty()
        && is_untrimmed(name)
        && name.encode_utf16().count() <= NAME_MAX_LENGTH
        && (is_alone || !has_path);
    let (valid_mime_type, max_bytes) = if kind == Some(AttachmentUploadType::File) {
        // ASCII only: JavaScript and Rust trim different characters around the `;`.
        let valid = !mime_type.is_empty()
            && (is_alone || mime_type.is_ascii())
            && is_untrimmed(mime_type)
            && mime_type.encode_utf16().count() <= MIME_TYPE_MAX_LENGTH;
        (valid, MAX_FILE_BYTES)
    } else {
        (IMAGE_MIME_TYPES.contains(&mime_type), MAX_IMAGE_BYTES)
    };
    (valid_name && valid_mime_type && (1..=max_bytes).contains(&size_bytes)).then(|| {
        AttachmentCreateUploadUrlInput {
            r#type: kind,
            name: name.to_string(),
            mime_type: mime_type.to_string(),
            size_bytes,
        }
    })
}

/// Issues the URL. Without a readable signing key the request goes to Node: Node keeps the
/// key it loaded in memory, so a key created here could be one it does not verify with.
pub async fn answer(
    payload: Value,
    state_dir: PathBuf,
    secrets_dir: PathBuf,
) -> Result<Value, Failure> {
    tokio::task::spawn_blocking(move || {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .and_then(|elapsed| u64::try_from(elapsed.as_millis()).ok())
            .ok_or_else(|| hand_back_because(HandBack::Other))?;
        issue(&payload, &state_dir, &secrets_dir, now_ms)
    })
    .await
    .map_err(|join| Failure::Die(json!(join.to_string())))?
}

fn issue(
    payload: &Value,
    state_dir: &Path,
    secrets_dir: &Path,
    now_ms: u64,
) -> Result<Value, Failure> {
    let input = parse_input(payload, alone()).ok_or_else(|| hand_back_because(HandBack::Gate))?;
    let signer = std::fs::read(secrets_dir.join(SIGNING_KEY_FILE))
        .ok()
        .and_then(|key| crate::payload_signer::from_secret(&key))
        .ok_or_else(|| hand_back_because(HandBack::Io))?;
    // `attachmentsDir` in apps/server/src/config.ts.
    let attachments_dir = state_dir.join("attachments");
    let issued =
        issue_attachment_upload_url(&input, &attachments_dir.to_string_lossy(), now_ms, &signer)
            .map_err(|_| hand_back_because(HandBack::Io))?;
    Ok(json!({
        "attachmentId": issued.attachment_id,
        "relativeUrl": issued.relative_url,
        "expiresAt": issued.expires_at,
    }))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::assets::attachment_upload::{
        ATTACHMENT_UPLOAD_ROUTE_PREFIX, validate_attachment_upload_token,
    };
    use ortres_protocol::{Router, Session};
    use pretty_assertions::assert_eq;
    use std::sync::Arc;

    const NOW_MS: u64 = 1_800_000_000_000;
    const KEY: [u8; 32] = [7; 32];

    fn home() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let state_dir = root.path().join("userdata");
        let secrets_dir = state_dir.join("secrets");
        std::fs::create_dir_all(state_dir.join("attachments")).unwrap();
        std::fs::create_dir_all(&secrets_dir).unwrap();
        std::fs::write(secrets_dir.join(SIGNING_KEY_FILE), KEY).unwrap();
        (root, state_dir, secrets_dir)
    }

    fn is_local(payload: Value) -> bool {
        let session = Session::new(Arc::new(Router::new()), Vec::new());
        crate::methods::is_local(
            &json!({ "_tag": "Request", "id": "1", "tag": "attachments.createUploadUrl", "payload": payload, "headers": [] }),
            &session,
        )
    }

    /// Splits the URL into the claims text and signature, and replaces what is random or the
    /// clock: the id's UUID and the expiry. Every other byte stays, key order included.
    fn normalize(answer: &Value) -> Value {
        let id = answer["attachmentId"].as_str().unwrap();
        let uuid = &id["pending-".len().."pending-".len() + 36];
        assert!(uuid::Uuid::parse_str(uuid).is_ok(), "{id}");
        let expires_at = answer["expiresAt"].as_u64().unwrap().to_string();
        let token = answer["relativeUrl"]
            .as_str()
            .unwrap()
            .strip_prefix(&format!("{ATTACHMENT_UPLOAD_ROUTE_PREFIX}/"))
            .unwrap();
        let (claims, signature) = token.split_once('.').unwrap();
        assert_eq!(signature.len(), 43);
        let claims = crate::auth_utils::base64_url_decode_utf8(claims).unwrap();
        let mut rest = answer.clone();
        let fields = rest.as_object_mut().unwrap();
        fields.insert("attachmentId".into(), json!(id.replace(uuid, "<UUID>")));
        fields.insert("expiresAt".into(), json!("<EXPIRES>"));
        fields.insert(
            "relativeUrl".into(),
            json!(
                claims
                    .replace(uuid, "<UUID>")
                    .replace(&expires_at, "<EXPIRES>")
            ),
        );
        rest
    }

    #[test]
    fn takes_only_inputs_node_accepts_unchanged() {
        let image = json!({ "name": "a.png", "mimeType": "image/png", "sizeBytes": 6 });
        let file = json!({ "type": "file", "name": "a.pdf", "mimeType": "application/pdf", "sizeBytes": 6 });
        let with = |base: &Value, key: &str, value: Value| {
            let mut payload = base.clone();
            payload[key] = value;
            payload
        };
        for payload in [
            image.clone(),
            file.clone(),
            with(&image, "type", json!("image")),
            with(&image, "sizeBytes", json!(MAX_IMAGE_BYTES)),
            with(&file, "sizeBytes", json!(MAX_FILE_BYTES)),
            with(&image, "extra", json!(1)),
            with(&image, "name", json!("é".repeat(255))),
        ] {
            assert!(is_local(payload.clone()), "{payload}");
        }
        for payload in [
            json!(null),
            json!({}),
            with(&image, "type", json!(null)),
            with(&image, "type", json!("video")),
            with(&image, "mimeType", json!("image/svg+xml")),
            with(&image, "sizeBytes", json!(0)),
            with(&image, "sizeBytes", json!(1.5)),
            with(&image, "sizeBytes", json!("6")),
            with(&image, "sizeBytes", json!(MAX_IMAGE_BYTES + 1)),
            with(&file, "sizeBytes", json!(MAX_FILE_BYTES + 1)),
            with(&image, "name", json!("")),
            with(&image, "name", json!(" a.png")),
            with(&image, "name", json!("a".repeat(256))),
            with(&file, "name", json!("../a.pdf")),
            with(&file, "mimeType", json!("")),
            with(&file, "mimeType", json!("a/b ")),
            with(&file, "mimeType", json!("image/svg+xml\u{85};x")),
            with(&file, "mimeType", json!("a".repeat(101))),
        ] {
            assert!(!is_local(payload.clone()), "{payload}");
        }
        for name in ["..\\a.pdf", "10:30.pdf"] {
            let payload = with(&file, "name", json!(name));
            assert_eq!(is_local(payload), !cfg!(windows), "{name}");
        }
        assert!(crate::methods::may_hand_back("attachments.createUploadUrl"));
    }

    #[test]
    fn takes_every_name_and_type_that_node_does_without_it() {
        let (_root, state_dir, _) = home();
        let signer = crate::payload_signer::from_secret(&KEY).unwrap();
        let recorded = include_str!("../../../fixtures/golden/folder_refusals/node.json");
        let recorded: Value = serde_json::from_str(recorded).unwrap();
        let mut compared = 0;
        for case in recorded.as_array().unwrap() {
            if case["tag"] != "attachments.createUploadUrl" {
                continue;
            }
            let input = parse_input(&case["payload"], true).unwrap();
            let directory = state_dir.join("attachments");
            let directory = directory.to_string_lossy();
            let issued = issue_attachment_upload_url(&input, &directory, NOW_MS, &signer).unwrap();
            let suffix = &issued.attachment_id["pending-".len() + 36..];
            assert_eq!(suffix, case["exit"]["value"]["attachmentId"], "{case}");
            compared += 1;
        }
        assert_eq!(compared, 10);
    }

    #[test]
    fn signs_claims_with_the_servers_key() {
        let (_root, state_dir, secrets_dir) = home();
        let payload = json!({ "type": "file", "name": "Diagram", "mimeType": "image/svg+xml", "sizeBytes": 41 });
        let answer = issue(&payload, &state_dir, &secrets_dir, NOW_MS).unwrap();
        assert_eq!(answer["expiresAt"], json!(NOW_MS + 600_000));
        let token = answer["relativeUrl"]
            .as_str()
            .unwrap()
            .strip_prefix("/api/attachments/upload/")
            .unwrap();
        let signer = crate::payload_signer::from_secret(&KEY).unwrap();
        let claims = validate_attachment_upload_token(token, &signer, NOW_MS).unwrap();
        assert_eq!(json!(claims.attachment_id), answer["attachmentId"]);
        assert_eq!(
            normalize(&answer),
            json!({
                "attachmentId": "pending-<UUID>-svg",
                "relativeUrl": r#"{"version":1,"kind":"attachment-upload","type":"file","attachmentId":"pending-<UUID>-svg","name":"Diagram.svg","mimeType":"image/svg+xml","sizeBytes":41,"expiresAt":<EXPIRES>}"#,
                "expiresAt": "<EXPIRES>",
            })
        );
    }

    #[test]
    fn leaves_a_missing_or_empty_signing_key_to_node() {
        let (_root, state_dir, secrets_dir) = home();
        let payload = json!({ "name": "a.png", "mimeType": "image/png", "sizeBytes": 6 });
        let key = secrets_dir.join(SIGNING_KEY_FILE);
        std::fs::write(&key, b"").unwrap();
        assert_eq!(
            issue(&payload, &state_dir, &secrets_dir, NOW_MS),
            Err(hand_back_because(HandBack::Io))
        );
        assert_eq!(std::fs::read(&key).unwrap(), b"");
        std::fs::remove_file(&key).unwrap();
        assert_eq!(
            issue(&payload, &state_dir, &secrets_dir, NOW_MS),
            Err(hand_back_because(HandBack::Io))
        );
        assert!(!key.exists());
    }

    /// Node's recorded answers.
    #[test]
    fn matches_node_on_the_recorded_cases() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/golden/attachments.createUploadUrl");
        let cases: Vec<Value> =
            serde_json::from_str(&std::fs::read_to_string(dir.join("cases.json")).unwrap())
                .unwrap();
        let golden = std::fs::read_to_string(dir.join("node.ndjson")).unwrap();
        let expected: Vec<Value> = golden
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert!(!cases.is_empty());
        assert_eq!(cases.len(), expected.len(), "golden cases");
        let (_root, state_dir, secrets_dir) = home();
        for (case, want) in cases.iter().zip(&expected) {
            assert_eq!(case["name"], want["name"]);
            assert!(is_local(case["payload"].clone()), "{}", case["name"]);
            let answer = issue(&case["payload"], &state_dir, &secrets_dir, NOW_MS).unwrap();
            assert_eq!(
                normalize(&answer),
                normalize(&want["exit"]["ok"]),
                "{}",
                case["name"]
            );
        }
    }
}

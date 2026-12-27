//! `assets.persistChatAttachments`: `persistChatAttachments` in `apps/server/src/ws.ts`.
//!
//! The id comes from the thread, the message and the bytes, so a repeat writes the same file
//! again. Anything Node would refuse goes to Node before a file is written, for Node's own
//! error.

use std::path::{Path, PathBuf};

use ortres_protocol::Failure;
use ortres_shared::image::infer_image_extension;
use ortres_store::attachment_segment::to_safe_thread_attachment_segment;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::image_mime::parse_base64_data_url;
use crate::methods::{HandBack, hand_back_because, is_untrimmed};
use crate::payload_signer::base64url_decode;

/// `PROVIDER_SEND_TURN_MAX_ATTACHMENTS` in packages/contracts/src/chatAttachment.ts. The schema
/// does not limit the count here, so a longer list is left to Node.
const MAX_ATTACHMENTS: usize = 100;
/// `PROVIDER_SEND_TURN_MAX_IMAGE_BYTES`.
const MAX_IMAGE_BYTES: u64 = 10 * 1024 * 1024;
/// `PROVIDER_SEND_TURN_MAX_IMAGE_DATA_URL_CHARS`.
const MAX_DATA_URL_CHARS: usize = 14_000_000;
const NAME_MAX_LENGTH: usize = 255;
const MIME_TYPE_MAX_LENGTH: usize = 100;
/// `CHAT_ATTACHMENT_ID_MAX_CHARS`.
const ID_MAX_LENGTH: usize = 128;

struct Upload<'a> {
    name: &'a str,
    mime_type: &'a str,
    size_bytes: u64,
    data_url: &'a str,
}

struct Input<'a> {
    thread_id: &'a str,
    message_id: &'a str,
    uploads: Vec<Upload<'a>>,
}

struct Planned {
    path: PathBuf,
    bytes: Vec<u8>,
    name: String,
    attachment: Value,
}

fn trimmed_text(value: &Value, max_length: usize) -> Option<&str> {
    value.as_str().filter(|text| {
        !text.is_empty()
            && is_untrimmed(text)
            && (text.len() <= max_length || text.encode_utf16().count() <= max_length)
    })
}

fn read_upload(value: &Value) -> Option<Upload<'_>> {
    let attachment = value.as_object()?;
    // `source` has a schema of its own that Node checks.
    if attachment.get("type")?.as_str()? != "image" || attachment.contains_key("source") {
        return None;
    }
    if let Some(id) = attachment.get("id") {
        let id = trimmed_text(id, ID_MAX_LENGTH)?;
        if !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            return None;
        }
    }
    let name = trimmed_text(attachment.get("name")?, NAME_MAX_LENGTH)?;
    let mime_type = trimmed_text(attachment.get("mimeType")?, MIME_TYPE_MAX_LENGTH)?;
    // Node reads the extension with the host's path rules, which differ from Rust's once the
    // name has a separator or a drive colon.
    if name.contains(['/', '\\', ':'])
        || !mime_type.is_ascii()
        || !mime_type
            .get(..6)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("image/"))
    {
        return None;
    }
    Some(Upload {
        name,
        mime_type,
        size_bytes: attachment
            .get("sizeBytes")?
            .as_u64()
            .filter(|size| *size <= MAX_IMAGE_BYTES)?,
        data_url: trimmed_text(attachment.get("dataUrl")?, MAX_DATA_URL_CHARS)?,
    })
}

fn read_input(payload: &Value) -> Option<Input<'_>> {
    let id = |key| trimmed_text(payload.get(key)?, usize::MAX);
    let attachments = payload.get("attachments")?.as_array()?;
    if attachments.len() > MAX_ATTACHMENTS {
        return None;
    }
    Some(Input {
        thread_id: id("threadId")?,
        message_id: id("messageId")?,
        uploads: attachments.iter().map(read_upload).collect::<Option<_>>()?,
    })
}

/// `PersistChatAttachmentsInput` without a `source`; anything it would reject or rewrite goes
/// to Node.
pub fn is_valid_input(payload: &Value) -> bool {
    read_input(payload).is_some()
}

/// `createDeterministicAttachmentId` of `chatAttachmentStableKey`.
fn attachment_id(thread_id: &str, message_id: &str, index: usize, bytes: &[u8]) -> Option<String> {
    let segment = to_safe_thread_attachment_segment(thread_id)?;
    let stable_key = format!(
        "{message_id}:{index}:{}",
        hex::encode(Sha256::digest(bytes))
    );
    let hash = hex::encode(Sha256::digest(
        json!([thread_id, stable_key]).to_string().as_bytes(),
    ));
    Some(format!(
        "{segment}-{}-{}-{}-{}-{}",
        hash.get(..8)?,
        hash.get(8..12)?,
        hash.get(12..16)?,
        hash.get(16..20)?,
        hash.get(20..32)?
    ))
}

/// Every file and its answer, or `None` when Node would refuse one of them.
fn plan(payload: &Value, attachments_dir: &Path) -> Option<Vec<Planned>> {
    let input = read_input(payload)?;
    input
        .uploads
        .iter()
        .enumerate()
        .map(|(index, upload)| {
            let (mime_type, base64) = parse_base64_data_url(upload.data_url)?;
            if mime_type != upload.mime_type.to_ascii_lowercase() {
                return None;
            }
            let bytes = base64url_decode(&base64.replace('+', "-").replace('/', "_"))?;
            if bytes.len() as u64 != upload.size_bytes {
                return None;
            }
            let id = attachment_id(input.thread_id, input.message_id, index, &bytes)?;
            let extension = infer_image_extension(upload.mime_type, Some(upload.name));
            Some(Planned {
                path: attachments_dir.join(format!("{id}{extension}")),
                bytes,
                name: upload.name.to_owned(),
                attachment: json!({
                    "type": "image",
                    "id": id,
                    "name": upload.name,
                    "mimeType": upload.mime_type,
                    "sizeBytes": upload.size_bytes,
                }),
            })
        })
        .collect()
}

fn persist(payload: &Value, state_dir: &Path) -> Result<Value, Failure> {
    let planned = plan(payload, &state_dir.join("attachments"))
        .ok_or_else(|| hand_back_because(HandBack::Gate))?;
    let mut attachments = Vec::with_capacity(planned.len());
    for file in planned {
        if std::fs::write(&file.path, &file.bytes).is_err() {
            return Err(Failure::Fail(json!({
                "_tag": "PersistChatAttachmentsError",
                "message": format!("Could not persist attachment {}.", file.name),
            })));
        }
        attachments.push(file.attachment);
    }
    Ok(json!({ "attachments": attachments }))
}

/// Decoding, hashing and writing run off the runtime thread, and run to the end once started.
pub async fn answer(payload: Value, state_dir: PathBuf) -> Result<Value, Failure> {
    tokio::task::spawn_blocking(move || persist(&payload, &state_dir))
        .await
        .map_err(|join| Failure::Die(json!(join.to_string())))?
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "assets_persist_chat_attachments_tests.rs"]
mod tests;

//! `claimPreviewRecording` from `apps/server/src/mcp/toolkits/preview/handlers.ts`: a recording that
//! the browser uploaded becomes an attachment of the caller's thread.

use std::io;
use std::path::Path;

use ortres_store::attachment_segment::to_safe_thread_attachment_segment;
use serde_json::{Map, Value};

use super::handlers::{Refused, picked};
use crate::assets::attachment_upload::parse_attachment_file_extension;
use crate::mcp::preview_automation_broker::{
    PreviewAutomationError, PreviewAutomationErrorTag as Tag,
};

/// `PROVIDER_SEND_TURN_MAX_FILE_BYTES`.
const MAX_FILE_BYTES: u64 = 50 * 1024 * 1024;
const TEXT_FIELDS: [&str; 5] = ["id", "tabId", "path", "mimeType", "createdAt"];

/// The part of `pending-<uuid>-<extension>` that stays, `<uuid>-<extension>`, and the extension.
fn parse_pending(attachment_id: &str) -> Option<(&str, String)> {
    let extension = parse_attachment_file_extension(attachment_id)?;
    let kept = attachment_id.strip_prefix("pending-")?;
    let uuid = kept.strip_suffix(extension.as_str())?.strip_suffix('-')?;
    let canonical = uuid.len() == 36 && uuid == uuid.to_ascii_lowercase();
    canonical.then_some((kept, extension))
}

async fn is_recording(path: &Path, size: u64) -> io::Result<bool> {
    let metadata = tokio::fs::metadata(path).await?;
    let fits = (1..=MAX_FILE_BYTES).contains(&size);
    Ok(metadata.is_file() && metadata.len() == size && fits)
}

async fn moved(pending: &Path, claimed: &Path, size: u64) -> io::Result<bool> {
    let taken = match is_recording(pending, size).await {
        Ok(true) => tokio::fs::rename(pending, claimed).await.map(|()| true),
        other => other,
    };
    match taken {
        // An earlier call claimed it.
        Err(error) if error.kind() == io::ErrorKind::NotFound => is_recording(claimed, size).await,
        other => other,
    }
}

pub(super) async fn claim(
    state_dir: &Path,
    thread_id: &str,
    response: &Value,
) -> Result<Map<String, Value>, Refused> {
    let refused = |tag| Refused::from(PreviewAutomationError::bare(tag, thread_id.to_owned()));
    let transfer = || refused(Tag::PreviewAutomationRecordingTransferError);
    let size = response.get("sizeBytes").and_then(Value::as_f64);
    let size = size
        .filter(|size| size.fract() == 0.0)
        .ok_or_else(transfer)?;
    let typed = TEXT_FIELDS
        .iter()
        .all(|field| response.get(*field).is_some_and(Value::is_string));
    let uploaded = match response.get("uploadedAttachmentId") {
        None => "",
        Some(uploaded) => uploaded.as_str().ok_or_else(transfer)?,
    };
    if !typed {
        return Err(transfer());
    }
    if uploaded.is_empty() {
        return Err(refused(
            Tag::PreviewAutomationRecordingDesktopUpdateRequiredError,
        ));
    }
    let (kept, extension) = parse_pending(uploaded).ok_or_else(transfer)?;
    let segment = to_safe_thread_attachment_segment(thread_id).ok_or_else(transfer)?;
    let id = format!("{segment}-{kept}");
    let attachments = state_dir.join("attachments");
    let claimed = attachments.join(format!("{id}.{extension}"));
    let pending = attachments.join(format!("{uploaded}.{extension}"));
    // A negative size becomes 0, which no recording has.
    match moved(&pending, &claimed, size as u64).await {
        Ok(true) => {}
        Ok(false) => return Err(transfer()),
        Err(error) => {
            tracing::warn!(%error, "a preview recording could not be claimed");
            return Err(transfer());
        }
    }
    let fields = ["id", "tabId", "path", "mimeType", "sizeBytes", "createdAt"];
    let mut artifact = picked(response, &fields).map_err(|_| transfer())?;
    artifact.insert("id".to_owned(), id.into());
    let path = claimed.to_string_lossy().into_owned();
    artifact.insert("path".to_owned(), path.into());
    Ok(artifact)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    const UUID: &str = "5d0b4a3e-8c1f-4a52-9d37-2f6c7e1b9a04";

    fn artifact(uploaded: &Value) -> Value {
        json!({
            "id": "recording-1",
            "tabId": "tab_1",
            "path": "/browser/recording.webm",
            "mimeType": "video/webm",
            "sizeBytes": 5,
            "createdAt": "2026-05-01T00:00:00.000Z",
            "uploadedAttachmentId": uploaded,
        })
    }

    #[tokio::test]
    async fn a_pending_recording_becomes_the_threads_once() {
        let state = tempfile::tempdir().unwrap();
        let attachments = state.path().join("attachments");
        std::fs::create_dir(&attachments).unwrap();
        let pending = attachments.join(format!("pending-{UUID}-webm.webm"));
        std::fs::write(&pending, b"video").unwrap();
        let response = artifact(&json!(format!("pending-{UUID}-webm")));

        let claimed = claim(state.path(), "thread-1", &response).await.unwrap();
        let id = format!("thread-1-{UUID}-webm");
        let path = attachments.join(format!("{id}.webm"));
        assert_eq!(
            Value::Object(claimed.clone()),
            json!({
                "id": id,
                "tabId": "tab_1",
                "path": path.to_str().unwrap(),
                "mimeType": "video/webm",
                "sizeBytes": 5,
                "createdAt": "2026-05-01T00:00:00.000Z",
            })
        );
        assert!(!pending.exists());
        assert_eq!(std::fs::read(&path).unwrap(), b"video");
        let again = claim(state.path(), "thread-1", &response).await.unwrap();
        assert_eq!(again, claimed);

        std::fs::write(&path, b"other video").unwrap();
        let changed = claim(state.path(), "thread-1", &response).await;
        assert!(changed.is_err());
    }

    #[tokio::test]
    async fn another_answer_is_no_recording() {
        let state = tempfile::tempdir().unwrap();
        let failed = async |response: Value| {
            let refused = claim(state.path(), "thread-1", &response).await;
            refused.unwrap_err().encoded["_tag"].clone()
        };
        let mut old = artifact(&Value::Null);
        old.as_object_mut()
            .unwrap()
            .shift_remove("uploadedAttachmentId");
        assert_eq!(
            failed(old).await,
            "PreviewAutomationRecordingDesktopUpdateRequiredError"
        );
        for uploaded in [
            json!(null),
            json!(format!("pending-{UUID}")),
            json!(format!("thread-2-{UUID}-webm")),
            json!(format!("pending-{}-webm", UUID.to_uppercase())),
            json!(format!("pending-{UUID}-webm")),
        ] {
            assert_eq!(
                failed(artifact(&uploaded)).await,
                "PreviewAutomationRecordingTransferError",
                "{uploaded}"
            );
        }
        assert_eq!(
            failed(Value::Null).await,
            "PreviewAutomationRecordingTransferError"
        );
    }
}

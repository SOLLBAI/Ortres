//! `GuestShareService.submit`: a guest's files become the thread's attachments, so a message can
//! wait longer than the day the pending-upload sweep allows. Send uses them as they are; dismissing
//! the message or ending the share deletes them.

use std::sync::Arc;

use ortres_fs::metadata::namespaced_path;
use serde_json::json;
use tokio::io::AsyncReadExt;
use uuid::Uuid;

use super::access::TokenKind;
use super::{GuestShareAccessError, GuestShareService, command_id};
use crate::guest_attachments::{
    GUEST_UPLOAD_HEADER_BYTES, GuestAttachmentKind, GuestUpload, GuestUploadRejection,
    InspectedGuestUpload, classify_guest_uploads,
};
use crate::mcp_apps::mcp_app_snapshot::create_attachment_id;
use crate::provider::document_text::DocumentText;
use crate::provider::user_input_attachments::{
    ChatAttachment, attachment_file_extension, resolve_attachment_path,
};

/// `GuestSubmitRequest`, decoded.
pub struct GuestSubmitRequest {
    pub share_id: String,
    pub text: String,
}

/// The size and first bytes of a regular file; a pipe or a device could keep the read waiting.
pub(super) async fn inspect_file(path: &str) -> std::io::Result<(u64, Vec<u8>)> {
    let path = namespaced_path(path);
    if !tokio::fs::metadata(&path).await?.is_file() {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    let file = tokio::fs::File::open(path).await?;
    let size = file.metadata().await?.len();
    let mut header = Vec::with_capacity(GUEST_UPLOAD_HEADER_BYTES);
    file.take(GUEST_UPLOAD_HEADER_BYTES as u64)
        .read_to_end(&mut header)
        .await?;
    Ok((size, header))
}

/// The files of a message that is not recorded yet. They are deleted with it.
#[derive(Default)]
struct StoredUploads {
    attachments: Vec<ChatAttachment>,
    paths: Vec<String>,
}

impl StoredUploads {
    fn keep(mut self) {
        self.paths.clear();
    }
}

impl Drop for StoredUploads {
    fn drop(&mut self) {
        for path in &self.paths {
            let _ = std::fs::remove_file(path);
            let _ = std::fs::remove_file(format!("{path}.txt"));
        }
    }
}

impl From<GuestUploadRejection> for GuestShareAccessError {
    fn from(rejection: GuestUploadRejection) -> Self {
        match rejection {
            GuestUploadRejection::TooManyFiles => Self::TooManyFiles,
            GuestUploadRejection::TooLarge => Self::TooLarge,
            GuestUploadRejection::UnsupportedFile => Self::UnsupportedFile,
        }
    }
}

/// `storeUploads`.
async fn store_uploads(
    thread_id: &str,
    uploads: Vec<GuestUpload>,
    attachments_dir: &str,
    documents: &DocumentText,
) -> Result<StoredUploads, GuestShareAccessError> {
    let mut inspected = Vec::with_capacity(uploads.len());
    for upload in &uploads {
        let file = inspect_file(&upload.path).await;
        let (size_bytes, header) = file.map_err(|_| GuestShareAccessError::Rejected)?;
        inspected.push(InspectedGuestUpload {
            name: upload.name.clone(),
            content_type: upload.content_type.clone(),
            size_bytes,
            header,
        });
    }
    let drafts = classify_guest_uploads(&inspected)?;
    let mut stored = StoredUploads::default();
    for (draft, upload) in drafts.into_iter().zip(&uploads) {
        let extension = match draft.kind {
            GuestAttachmentKind::File => Some(attachment_file_extension(&draft.name)),
            GuestAttachmentKind::Image => None,
        };
        let id = create_attachment_id(thread_id, extension.as_deref());
        let attachment = ChatAttachment {
            attachment_type: draft.kind.as_str().to_owned(),
            id: id.ok_or(GuestShareAccessError::Rejected)?,
            name: draft.name,
            mime_type: draft.mime_type,
            size_bytes: draft.size_bytes,
            source: None,
        };
        let path = resolve_attachment_path(attachments_dir, &attachment);
        let path = path.ok_or(GuestShareAccessError::Rejected)?;
        // Before the copy, which can leave a part of the file when it fails.
        stored.paths.push(path.clone());
        let copied = async {
            tokio::fs::create_dir_all(attachments_dir).await?;
            tokio::fs::copy(&upload.path, &path).await
        };
        copied.await.map_err(|_| GuestShareAccessError::Rejected)?;
        documents.ensure(&path).await;
        stored.attachments.push(attachment);
    }
    Ok(stored)
}

impl GuestShareService {
    /// `submit`: stores the guest's files as the thread's attachments and records the message with
    /// them.
    pub async fn submit(
        &self,
        session: &str,
        request: GuestSubmitRequest,
        uploads: Vec<GuestUpload>,
    ) -> Result<(), GuestShareAccessError> {
        let shared = self.access.authorize(session, TokenKind::Session).await?;
        if request.share_id != shared.share_id {
            return Err(GuestShareAccessError::StalePage);
        }
        if request.text.is_empty() && uploads.is_empty() {
            return Err(GuestShareAccessError::Empty);
        }
        let access = Arc::clone(&self.access);
        let documents = self.documents.clone();
        let attachments_dir = self.attachments_dir.clone();
        // A guest who leaves must not stop this between a recorded message and keeping its files.
        let submission = tokio::spawn(async move {
            let thread_id = &shared.thread_id;
            let stored = store_uploads(thread_id, uploads, &attachments_dir, &documents).await?;
            let mut command = json!({
                "type": "thread.guest-message.submit",
                "commandId": command_id("submit"),
                "threadId": thread_id,
                "shareId": shared.share_id,
                "guestMessageId": Uuid::new_v4().to_string(),
                "text": request.text,
            });
            if !stored.attachments.is_empty() {
                command["attachments"] = json!(stored.attachments);
            }
            access.dispatch(&command).await?;
            stored.keep();
            Ok::<_, GuestShareAccessError>(())
        });
        submission
            .await
            .unwrap_or(Err(GuestShareAccessError::Rejected))
    }
}

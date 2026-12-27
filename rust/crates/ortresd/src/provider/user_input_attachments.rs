#![allow(dead_code)]

//! Port of `apps/server/src/provider/userInputAttachments.ts` (69 lines).
//!
//! Declarations: `UserInputAttachmentError`, `quoteReference`,
//! `appendUserInputAttachmentPaths`. Depends on the `DocumentText` port (#2050)
//! and the `attachmentStore` path helpers (#1281, #1280).

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::image_mime::infer_image_extension;
use crate::provider::document_text::DocumentText;

/// `UserInputAttachmentError` (`Schema.TaggedError`): `operation`, `issue`, optional `cause`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserInputAttachmentError {
    pub operation: String,
    pub issue: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
}

impl std::fmt::Display for UserInputAttachmentError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.issue)
    }
}

impl std::error::Error for UserInputAttachmentError {}

/// `quoteReference = Schema.encodeSync(Schema.fromJsonString(Schema.String))`:
/// the JSON string encoding of `value` (quotes/escapes included).
fn quote_reference(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

/// `ChatImageAttachment` / `ChatFileAttachment` / `ChatUnknownAttachment`
/// (`@ortres/contracts`). Not yet generated into `ortres-types`, so the fields
/// this port reads are modelled locally; `source` is preserved untouched.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatAttachment {
    #[serde(rename = "type")]
    pub attachment_type: String,
    pub id: String,
    pub name: String,
    #[serde(rename = "mimeType")]
    pub mime_type: String,
    #[serde(rename = "sizeBytes")]
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Value>,
}

/// `UserInputAttachments`: question id -> attachments.
pub type UserInputAttachments = BTreeMap<String, Vec<ChatAttachment>>;

/// `ProviderUserInputAnswers`: question id -> unknown answer value.
pub type ProviderUserInputAnswers = BTreeMap<String, Value>;

/// `attachmentFileExtension` from `attachmentStore.ts`: the lowercased
/// extension of `file_name` when it matches `/^\.[a-z0-9]{1,10}$/`, else `.bin`.
pub(crate) fn attachment_file_extension(file_name: &str) -> String {
    let extension = Path::new(file_name)
        .extension()
        .map(|ext| format!(".{}", ext.to_string_lossy().to_lowercase()))
        .unwrap_or_default();
    if extension == ".part"
        || extension.len() < 2
        || extension.len() > 11
        || !extension[1..]
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    {
        return ".bin".to_string();
    }
    extension
}

/// `attachmentRelativePath` from `attachmentStore.ts`.
fn attachment_relative_path(attachment: &ChatAttachment) -> Option<String> {
    match attachment.attachment_type.as_str() {
        "image" => Some(format!(
            "{}{}",
            attachment.id,
            infer_image_extension(&attachment.mime_type, Some(&attachment.name))
        )),
        "file" => Some(format!(
            "{}{}",
            attachment.id,
            attachment_file_extension(&attachment.name)
        )),
        _ => None,
    }
}

/// `normalizeAttachmentRelativePath` from `attachmentPaths.ts`.
fn normalize_attachment_relative_path(raw_relative_path: &str) -> Option<String> {
    let with_forward_slashes = raw_relative_path.replace('\\', "/");
    let normalized = normalize_posix_path(&with_forward_slashes);
    let stripped = normalized.trim_start_matches('/');
    if stripped.is_empty() || stripped.starts_with("..") || stripped.contains('\0') {
        return None;
    }
    Some(stripped.replace('\\', "/"))
}

fn normalize_posix_path(path: &str) -> String {
    let is_absolute = path.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if matches!(parts.last(), Some(&"..")) || parts.is_empty() {
                    if !is_absolute {
                        parts.push("..");
                    }
                } else {
                    parts.pop();
                }
            }
            other => parts.push(other),
        }
    }
    let joined = parts.join("/");
    if is_absolute {
        format!("/{joined}")
    } else if joined.is_empty() {
        ".".to_string()
    } else {
        joined
    }
}

fn normalize_components(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

fn resolve_node_path(input: &str) -> PathBuf {
    let path = Path::new(input);
    if path.is_absolute() {
        normalize_components(path)
    } else {
        let base = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        normalize_components(&base.join(path))
    }
}

/// `resolveAttachmentRelativePath` from `attachmentPaths.ts`.
fn resolve_attachment_relative_path(attachments_dir: &str, relative_path: &str) -> Option<String> {
    let normalized_relative_path = normalize_attachment_relative_path(relative_path)?;
    let attachments_root = resolve_node_path(attachments_dir);
    let file_path = normalize_components(&attachments_root.join(&normalized_relative_path));
    if file_path != attachments_root && file_path.starts_with(&attachments_root) {
        Some(file_path.to_string_lossy().into_owned())
    } else {
        None
    }
}

/// `resolveAttachmentPath` from `attachmentStore.ts`.
pub(crate) fn resolve_attachment_path(
    attachments_dir: &str,
    attachment: &ChatAttachment,
) -> Option<String> {
    let relative_path = attachment_relative_path(attachment)?;
    resolve_attachment_relative_path(attachments_dir, &relative_path)
}

/// Keep provider answer protocols unchanged; paths refer to files on the provider's server.
pub async fn append_user_input_attachment_paths(
    answers: ProviderUserInputAnswers,
    attachments_by_question_id: Option<&UserInputAttachments>,
    attachments_dir: &str,
    documents: &DocumentText,
) -> Result<ProviderUserInputAnswers, UserInputAttachmentError> {
    let mut answers: BTreeMap<String, Value> = answers;
    for (question_id, attachments) in attachments_by_question_id.unwrap_or(&EMPTY_ATTACHMENTS) {
        if attachments.is_empty() {
            continue;
        }
        let mut references: Vec<String> = Vec::new();
        for attachment in attachments {
            let path = resolve_attachment_path(attachments_dir, attachment);
            let unavailable = |cause: Option<String>| UserInputAttachmentError {
                operation: "respondToUserInput".to_string(),
                issue: format!(
                    "Attachment '{}' is no longer available. Attach it again.",
                    attachment.name
                ),
                cause,
            };
            let Some(path) = path else {
                return Err(unavailable(None));
            };
            match tokio::fs::try_exists(&path).await {
                Ok(true) => {}
                Ok(false) => return Err(unavailable(None)),
                Err(cause) => {
                    return Err(UserInputAttachmentError {
                        operation: "respondToUserInput".to_string(),
                        issue: format!("Could not access attachment '{}'.", attachment.name),
                        cause: Some(cause.to_string()),
                    });
                }
            }
            let extracted = documents.ensure(&path).await;
            let mut reference = format!(
                "Attached {} {}: {}",
                attachment.attachment_type,
                quote_reference(&attachment.name),
                quote_reference(&path)
            );
            if let Some(extracted) = extracted {
                reference.push_str(&format!(
                    " (text extracted to: {})",
                    quote_reference(&extracted)
                ));
            }
            references.push(reference);
        }
        let text = references.join("\n");
        let answer = answers.get(question_id).cloned();
        let next = match answer {
            Some(Value::Array(items)) => {
                let mut items = items;
                items.push(Value::String(text));
                Value::Array(items)
            }
            Some(Value::String(existing)) if !existing.is_empty() => {
                Value::String(format!("{existing}\n\n{text}"))
            }
            _ => Value::String(text),
        };
        answers.insert(question_id.clone(), next);
    }
    Ok(answers)
}

static EMPTY_ATTACHMENTS: UserInputAttachments = BTreeMap::new();

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn attachment(id: &str, name: &str) -> ChatAttachment {
        ChatAttachment {
            attachment_type: "file".to_string(),
            id: id.to_string(),
            name: name.to_string(),
            mime_type: "text/plain".to_string(),
            size_bytes: 4,
            source: None,
        }
    }

    fn notebook_attachment() -> ChatAttachment {
        ChatAttachment {
            attachment_type: "file".to_string(),
            id: "thread-1-00000000-0000-4000-8000-0000000000aa-ipynb".to_string(),
            name: "survey.ipynb".to_string(),
            mime_type: "application/x-ipynb+json".to_string(),
            size_bytes: 4,
            source: None,
        }
    }

    // Port of TS case "extracts notebook cells and outputs once and keeps both readable paths"
    // (answer-path assertions only; DocumentText extraction itself is covered by #2050).
    #[tokio::test]
    async fn keeps_both_readable_paths_for_an_extracted_notebook() {
        let directory = tempfile::tempdir().expect("tempdir");
        let attachments_dir = directory.path().to_string_lossy().into_owned();
        let file = notebook_attachment();
        let path = resolve_attachment_path(&attachments_dir, &file).expect("attachment path");
        let notebook = serde_json::json!({
            "cells": [
                { "cell_type": "markdown", "source": ["# Survey\n", "Vessel: Larkspur"] },
                { "cell_type": "code", "source": ["print(43 * 7)"], "outputs": [
                    { "output_type": "stream", "name": "stdout", "text": "\u{1b}[32m301\u{1b}[0m\n" },
                ] },
            ],
        })
        .to_string();
        std::fs::write(&path, &notebook).expect("notebook");

        let documents = crate::provider::document_text::make();
        let mut by_question = BTreeMap::new();
        by_question.insert("q".to_string(), vec![file.clone()]);
        let answers = append_user_input_attachment_paths(
            BTreeMap::from([("q".to_string(), json!("Read this"))]),
            Some(&by_question),
            &attachments_dir,
            &documents,
        )
        .await
        .expect("answers");
        let answer = answers["q"].as_str().expect("answer text");
        assert!(answer.contains(&format!(
            "text extracted to: {}",
            quote_reference(&format!("{path}.txt"))
        )));
        assert_eq!(
            std::fs::read_to_string(&path).expect("original kept"),
            notebook
        );
    }

    // Port of TS case "preserves corrupt documents, PDFs and unknown binaries without an extracted path".
    #[tokio::test]
    async fn preserves_corrupt_documents_without_an_extracted_path() {
        let directory = tempfile::tempdir().expect("tempdir");
        let attachments_dir = directory.path().to_string_lossy().into_owned();
        let documents = crate::provider::document_text::make_failing();
        for extension in ["docx", "ipynb", "zip", "pdf"] {
            let file = attachment(
                &format!("thread-1-00000000-0000-4000-8000-0000000000aa-{extension}"),
                &format!("broken.{extension}"),
            );
            let path = resolve_attachment_path(&attachments_dir, &file).expect("attachment path");
            std::fs::write(&path, "invalid document").expect("broken");
            let mut by_question = BTreeMap::new();
            by_question.insert("q".to_string(), vec![file]);
            let answers = append_user_input_attachment_paths(
                BTreeMap::new(),
                Some(&by_question),
                &attachments_dir,
                &documents,
            )
            .await
            .expect("answers");
            let answer = answers["q"].as_str().expect("answer text");
            assert!(answer.contains(&quote_reference(&path)), "{answer}");
            assert!(!answer.contains("text extracted"), "{answer}");
            assert!(!std::path::Path::new(&format!("{path}.txt")).exists());
            assert_eq!(
                std::fs::read_to_string(&path).expect("original kept"),
                "invalid document"
            );
        }
    }

    #[tokio::test]
    async fn appends_references_to_string_and_array_answers() {
        let directory = tempfile::tempdir().expect("tempdir");
        let attachments_dir = directory.path().to_string_lossy().into_owned();
        let file = attachment(
            "thread-1-00000000-0000-4000-8000-0000000000aa-txt",
            "spec \"final\".txt",
        );
        let path = resolve_attachment_path(&attachments_dir, &file).expect("attachment path");
        std::fs::write(&path, "data").expect("file");
        let documents = crate::provider::document_text::make();
        let mut by_question = BTreeMap::new();
        by_question.insert("q".to_string(), vec![file]);
        let expected_reference = format!(
            "Attached file {}: {}",
            quote_reference("spec \"final\".txt"),
            quote_reference(&path)
        );

        let answers = append_user_input_attachment_paths(
            BTreeMap::from([("q".to_string(), json!("Read this"))]),
            Some(&by_question),
            &attachments_dir,
            &documents,
        )
        .await
        .expect("answers");
        assert_eq!(
            answers["q"].as_str().expect("text"),
            format!("Read this\n\n{expected_reference}")
        );

        let answers = append_user_input_attachment_paths(
            BTreeMap::from([("q".to_string(), json!(["chips"]))]),
            Some(&by_question),
            &attachments_dir,
            &documents,
        )
        .await
        .expect("answers");
        assert_eq!(answers["q"], json!(["chips", expected_reference]));

        let answers = append_user_input_attachment_paths(
            BTreeMap::from([("q".to_string(), json!(""))]),
            Some(&by_question),
            &attachments_dir,
            &documents,
        )
        .await
        .expect("answers");
        assert_eq!(answers["q"].as_str().expect("text"), expected_reference);
    }

    #[tokio::test]
    async fn missing_attachment_is_no_longer_available() {
        let directory = tempfile::tempdir().expect("tempdir");
        let attachments_dir = directory.path().to_string_lossy().into_owned();
        let file = attachment(
            "thread-1-00000000-0000-4000-8000-0000000000aa-txt",
            "gone.txt",
        );
        let documents = crate::provider::document_text::make();
        let mut by_question = BTreeMap::new();
        by_question.insert("q".to_string(), vec![file]);
        let err = append_user_input_attachment_paths(
            BTreeMap::new(),
            Some(&by_question),
            &attachments_dir,
            &documents,
        )
        .await
        .expect_err("missing attachment");
        assert_eq!(err.operation, "respondToUserInput");
        assert_eq!(
            err.issue,
            "Attachment 'gone.txt' is no longer available. Attach it again."
        );
        assert_eq!(err.cause, None);
    }

    #[tokio::test]
    async fn empty_attachment_lists_leave_answers_unchanged() {
        let directory = tempfile::tempdir().expect("tempdir");
        let attachments_dir = directory.path().to_string_lossy().into_owned();
        let documents = crate::provider::document_text::make();
        let mut by_question: UserInputAttachments = BTreeMap::new();
        by_question.insert("q".to_string(), Vec::new());
        let answers = append_user_input_attachment_paths(
            BTreeMap::from([("q".to_string(), json!("kept"))]),
            Some(&by_question),
            &attachments_dir,
            &documents,
        )
        .await
        .expect("answers");
        assert_eq!(answers["q"], json!("kept"));

        let answers = append_user_input_attachment_paths(
            BTreeMap::from([("q".to_string(), json!("kept"))]),
            None,
            &attachments_dir,
            &documents,
        )
        .await
        .expect("answers");
        assert_eq!(answers["q"], json!("kept"));
    }

    #[test]
    fn quote_reference_is_json_string_encoding() {
        assert_eq!(
            quote_reference("spec \"final\".txt"),
            "\"spec \\\"final\\\".txt\""
        );
        assert_eq!(quote_reference("/tmp/a.txt"), "\"/tmp/a.txt\"");
    }
}

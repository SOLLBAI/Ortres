//! The files that clients send with a message, an answer or a launch. Clients upload them to Node,
//! which also extracts the text of a document then. ortresd has an extractor for notebooks only, so
//! Node answers a request with a document whose text is missing. Without Node such a document is
//! sent as one whose text cannot be extracted: the message names its file alone.

use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_orchestration::attachment_claims::{
    ChatAttachment, ClaimFsDeps, ServerConfigLike, resolve_attachment_path,
};
use ortres_orchestration::runtime_layer::named_attachments;
use ortres_orchestration::thread_launch_service::ThreadLaunchService;
use ortres_orchestration::thread_management_service::ThreadManagement;
use ortres_orchestration::thread_message_intake::{
    AnswerAttachmentPaths, ThreadMessageIntake, ThreadMessageIntakeServices, layer,
};
use serde::Deserialize as _;
use serde_json::{Value, json};

use crate::provider::document_text::{DocumentText, EXTENSIONS, stored_only, without_node};
use crate::provider::user_input_attachments::{
    UserInputAttachments, append_user_input_attachment_paths,
};

pub struct ClientFiles {
    pub intake: ThreadMessageIntake,
    attachments_dir: String,
    is_alone: bool,
}

/// Whether a document at `path` waits for its text.
fn lacks_text(path: &str) -> bool {
    let extension = path.rsplit('.').next().unwrap_or_default();
    EXTENSIONS.contains(extension.to_lowercase().as_str())
        && !std::path::Path::new(&format!("{path}.txt")).exists()
}

fn has_texts(attachments_dir: &str, payload: &Value) -> bool {
    let mut paths = named_attachments(payload)
        .into_iter()
        .filter_map(|attachment| ChatAttachment::deserialize(attachment).ok())
        .filter_map(|attachment| resolve_attachment_path(attachments_dir, &attachment));
    paths.all(|path| !lacks_text(&path))
}

impl ClientFiles {
    /// Whether ortresd can answer a request with these documents.
    pub fn has_texts(&self, payload: &Value) -> bool {
        self.is_alone || has_texts(&self.attachments_dir, payload)
    }
}

struct AnswerPaths(DocumentText);

impl AnswerAttachmentPaths for AnswerPaths {
    fn append_user_input_attachment_paths<'a>(
        &'a self,
        mut answers: Value,
        attachments_by_question_id: &'a [(String, Vec<ChatAttachment>)],
        attachments_dir: &'a str,
    ) -> BoxFuture<'a, Result<Value, String>> {
        async move {
            let unreadable = |error: serde_json::Error| error.to_string();
            let by_question = attachments_by_question_id.iter().map(|(id, attachments)| {
                Ok((id.clone(), serde_json::from_value(json!(attachments))?))
            });
            let by_question: Result<UserInputAttachments, serde_json::Error> =
                by_question.collect();
            let by_question = by_question.map_err(unreadable)?;
            let read = serde_json::from_value(answers.clone()).map_err(unreadable)?;
            let files = Some(&by_question);
            let named = append_user_input_attachment_paths(read, files, attachments_dir, &self.0);
            let named = named.await.map_err(|error| error.issue)?;
            // The answers keep their order.
            for (question_id, answer) in named {
                answers[question_id] = answer;
            }
            Ok(answers)
        }
        .boxed()
    }
}

fn claim_files() -> ClaimFsDeps {
    let failed = |error: std::io::Error| error.to_string();
    ClaimFsDeps {
        stat: Arc::new(move |path| {
            async move {
                let metadata = tokio::fs::metadata(path).await.map_err(failed)?;
                i64::try_from(metadata.len()).map_err(|error| error.to_string())
            }
            .boxed()
        }),
        copy_file: Arc::new(move |from, to| {
            async move { tokio::fs::copy(from, to).await.map(drop).map_err(failed) }.boxed()
        }),
        remove: Arc::new(move |path| {
            async move { tokio::fs::remove_file(path).await.map_err(failed) }.boxed()
        }),
        exists: Arc::new(|path| {
            let path = path.to_owned();
            async move { tokio::fs::try_exists(path).await.unwrap_or(false) }.boxed()
        }),
    }
}

pub fn make(
    threads: Arc<ThreadManagement>,
    launches: Arc<ThreadLaunchService>,
    attachments_dir: String,
    is_alone: bool,
) -> ClientFiles {
    let documents = if is_alone {
        without_node()
    } else {
        stored_only()
    };
    let intake = layer(ThreadMessageIntakeServices {
        threads,
        launches,
        answer_paths: Arc::new(AnswerPaths(documents.clone())),
        config: ServerConfigLike {
            attachments_dir: attachments_dir.clone(),
        },
        fs: Arc::new(claim_files()),
        ensure_extracted: Arc::new(move |path| {
            let documents = documents.clone();
            async move { documents.ensure(&path).await }.boxed()
        }),
    });
    ClientFiles {
        intake,
        attachments_dir,
        is_alone,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn document(id: &str) -> Value {
        json!({ "type": "file", "id": id, "name": "a.ipynb", "mimeType": "text/plain",
            "sizeBytes": 1 })
    }

    #[test]
    fn a_document_waits_for_its_text() {
        let folder = tempfile::tempdir().unwrap();
        let dir = folder.path().to_str().unwrap();
        let command = json!({ "attachments": [document("a")] });
        let answer = json!({ "attachmentsByQuestionId": { "q": [document("a")] } });
        assert!(!has_texts(dir, &command));
        assert!(!has_texts(dir, &answer));
        std::fs::write(folder.path().join("a.ipynb.txt"), "Text").unwrap();
        assert!(has_texts(dir, &command));
        assert!(has_texts(dir, &answer));
        let mut notes = document("b");
        notes["name"] = json!("b.txt");
        assert!(has_texts(dir, &json!({ "attachments": [notes] })));
    }

    #[tokio::test]
    async fn an_answer_names_its_files_and_keeps_its_order() {
        let folder = tempfile::tempdir().unwrap();
        let dir = folder.path().to_str().unwrap();
        let path = folder.path().join("a.ipynb");
        std::fs::write(&path, "1").unwrap();
        std::fs::write(folder.path().join("a.ipynb.txt"), "Text").unwrap();
        let file: ChatAttachment = serde_json::from_value(document("a")).unwrap();
        let named = |question: &str| vec![(question.to_owned(), vec![file.clone()])];

        let answers = json!({ "z": "Yes", "a": ["One"] });
        let by_question = named("a");
        let paths = AnswerPaths(stored_only());
        let answered = paths
            .append_user_input_attachment_paths(answers, &by_question, dir)
            .await
            .unwrap();
        assert_eq!(answered["z"], "Yes");
        assert_eq!(answered["a"][0], "One");
        let text = answered["a"][1].as_str().unwrap();
        assert!(text.starts_with("Attached file \"a.ipynb\": "), "{text}");
        assert!(text.contains("(text extracted to: "), "{text}");

        std::fs::remove_file(path).unwrap();
        let refused = paths
            .append_user_input_attachment_paths(json!({}), &by_question, dir)
            .await;
        let gone = "Attachment 'a.ipynb' is no longer available. Attach it again.";
        assert_eq!(refused, Err(gone.to_owned()));
    }
}

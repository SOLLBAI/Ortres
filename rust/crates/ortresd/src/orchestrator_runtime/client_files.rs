//! The files that clients send with a message, an answer or a launch. ortresd has a text extractor
//! for notebooks only: any other document is sent as one whose text cannot be extracted, so the
//! message names its file alone.

use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_orchestration::attachment_claims::{ChatAttachment, ClaimFsDeps, ServerConfigLike};
use ortres_orchestration::thread_launch_service::ThreadLaunchService;
use ortres_orchestration::thread_management_service::ThreadManagement;
use ortres_orchestration::thread_message_intake::{
    AnswerAttachmentPaths, ThreadMessageIntake, ThreadMessageIntakeServices, layer,
};
use serde_json::{Value, json};

use crate::provider::document_text::{DocumentText, without_node};
use crate::provider::user_input_attachments::{
    UserInputAttachments, append_user_input_attachment_paths,
};

pub struct ClientFiles {
    pub intake: ThreadMessageIntake,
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
) -> ClientFiles {
    let documents = without_node();
    let intake = layer(ThreadMessageIntakeServices {
        threads,
        launches,
        answer_paths: Arc::new(AnswerPaths(documents.clone())),
        config: ServerConfigLike { attachments_dir },
        fs: Arc::new(claim_files()),
        ensure_extracted: Arc::new(move |path| {
            let documents = documents.clone();
            async move { documents.ensure(&path).await }.boxed()
        }),
    });
    ClientFiles { intake }
}

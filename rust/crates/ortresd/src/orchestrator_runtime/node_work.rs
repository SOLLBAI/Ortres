#![allow(dead_code)]

//! What a turn has Node do: write a thread's title with one of its providers, and refresh what it
//! keeps of a checkout and its pull requests (apps/server/src/ortresd/OrtresdThreadTitles.ts).

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use ortres_orchestration::run_finalization_service::RunFinalizationCaches;
use ortres_orchestration::thread_title_regeneration_service::TitleGeneration;
use ortres_provider::provider_core::server_text_generation_operations::{
    PromptAttachmentWithId, ThreadTitleGenerationResult, ThreadTitlePromptInput,
};
use ortres_provider::provider_core::server_text_generation_utils::TextGenerationError;
use ortres_provider::provider_options::ModelSelection;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::node_calls::NodeCalls;

const TITLE: &str = "orchestrationTitle";
const REFRESH_ENTRIES: &str = "refreshWorkspaceEntries";
const REFRESH_PULL_REQUESTS: &str = "orchestrationTurnEnded";
/// The model has its own, shorter limit.
const TITLE_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const REFRESH_TIMEOUT: Duration = Duration::from_secs(45);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Title {
    title: String,
    needs_refinement: Option<bool>,
}

#[derive(Deserialize)]
struct Refused {
    detail: String,
}

/// Node answers with one of them.
#[derive(Deserialize)]
struct Answer {
    value: Option<Title>,
    error: Option<Refused>,
}

fn failed(detail: String) -> TextGenerationError {
    TextGenerationError {
        operation: "generateThreadTitle".to_owned(),
        detail,
        cause: None,
    }
}

fn attachment(attachment: &PromptAttachmentWithId) -> Value {
    let is_image = attachment
        .mime_type
        .to_ascii_lowercase()
        .starts_with("image/");
    json!({
        "type": if is_image { "image" } else { "file" },
        "id": attachment.id,
        "name": attachment.name,
        "mimeType": attachment.mime_type,
        "sizeBytes": attachment.size_bytes,
    })
}

/// Without the members that are `None`.
fn title_request(
    cwd: &str,
    model_selection: &ModelSelection,
    project_id: &str,
    input: ThreadTitlePromptInput,
) -> Value {
    let fork = input.fork_source;
    let mut request = json!({
        "cwd": cwd,
        "modelSelection": model_selection,
        "projectId": project_id,
        "message": input.message,
        "linkedContext": input.linked_context,
        "projectTitle": input.project_title,
        "previousTitle": input.previous_title,
        "forkSource": fork.map(|fork| json!({ "title": fork.title, "history": fork.history })),
        "attachments": input.attachments.map(|all| all.iter().map(attachment).collect::<Vec<_>>()),
        "instructions": input.instructions,
    });
    if let Some(members) = request.as_object_mut() {
        members.retain(|_, value| !value.is_null());
    }
    request
}

pub struct NodeTitles(pub Arc<NodeCalls>);

impl TitleGeneration for NodeTitles {
    fn generate_thread_title<'a>(
        &'a self,
        cwd: &'a str,
        model_selection: &'a ModelSelection,
        project_id: &'a str,
        input: ThreadTitlePromptInput,
    ) -> BoxFuture<'a, Result<ThreadTitleGenerationResult, TextGenerationError>> {
        let request = title_request(cwd, model_selection, project_id, input);
        Box::pin(async move {
            let answer = self.0.call(TITLE, request, TITLE_TIMEOUT).await;
            let answer = answer.map_err(|_| failed("The server did not answer.".to_owned()))?;
            let unreadable = || failed("The server's answer cannot be read.".to_owned());
            let answer: Answer = serde_json::from_value(answer).map_err(|_| unreadable())?;
            if let Some(refused) = answer.error {
                return Err(failed(refused.detail));
            }
            let title = answer.value.ok_or_else(unreadable)?;
            Ok(ThreadTitleGenerationResult {
                title: title.title,
                needs_refinement: title.needs_refinement,
            })
        })
    }
}

pub struct NodeCaches(pub Arc<NodeCalls>);

impl NodeCaches {
    /// Only a cache: what is not refreshed now is read again later.
    async fn refresh(&self, tag: &str, request: Value) {
        if self.0.call(tag, request, REFRESH_TIMEOUT).await.is_err() {
            tracing::warn!(tag, "Node did not refresh its caches after a turn.");
        }
    }
}

impl RunFinalizationCaches for NodeCaches {
    fn refresh<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(Self::refresh(self, REFRESH_ENTRIES, json!({ "cwd": cwd })))
    }

    fn refresh_after_turn<'a>(&'a self, project_id: &'a str) -> BoxFuture<'a, ()> {
        let request = json!({ "projectId": project_id });
        Box::pin(Self::refresh(self, REFRESH_PULL_REQUESTS, request))
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use futures::StreamExt as _;
    use ortres_protocol::message::Exit;
    use pretty_assertions::assert_eq;

    use super::*;

    async fn title(
        answer: Value,
    ) -> (
        Result<ThreadTitleGenerationResult, TextGenerationError>,
        Value,
    ) {
        let node = Arc::<NodeCalls>::default();
        let mut requests = node.subscribe();
        let titles = NodeTitles(Arc::clone(&node));
        let selection = ModelSelection {
            instance_id: "replay".to_owned(),
            model: "multi-turn".to_owned(),
            options: None,
        };
        let input = ThreadTitlePromptInput {
            linked_context: None,
            message: "Fix the login page".to_owned(),
            project_title: None,
            previous_title: None,
            fork_source: None,
            attachments: None,
            instructions: None,
        };
        tokio::join!(
            titles.generate_thread_title("/work", &selection, "project-1", input),
            async {
                let request = requests.next().await.unwrap().unwrap().remove(0);
                node.answer(request["id"].as_u64().unwrap(), Exit::Success(answer));
                request["payload"].clone()
            }
        )
    }

    #[tokio::test]
    async fn takes_nodes_title_or_its_reason() {
        let (made, request) = title(json!({ "value": { "title": "Fix login" } })).await;
        assert_eq!(made.unwrap().title, "Fix login");
        assert_eq!(
            request,
            json!({
                "cwd": "/work",
                "modelSelection": { "instanceId": "replay", "model": "multi-turn" },
                "projectId": "project-1",
                "message": "Fix the login page",
            })
        );
        let (refused, _) = title(json!({ "error": { "detail": "No model" } })).await;
        assert_eq!(refused.unwrap_err().detail, "No model");
        assert!(title(json!({})).await.0.is_err());
    }
}

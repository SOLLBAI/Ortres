#![allow(dead_code)]

//! Port of `apps/server/src/orchestration-v2/ThreadTitleRegenerationService.ts`: writes a thread's
//! title from its first message, or again from its conversation.

use std::collections::HashSet;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use ortres_provider::provider_core::server_text_generation_operations::{
    PromptAttachmentWithId, ThreadTitleGenerationResult, ThreadTitleMessage,
    format_thread_title_context,
};
use ortres_provider::provider_core::server_text_generation_prompts::prompt_from_message_input::{
    ThreadTitleForkSource, ThreadTitlePromptInput,
};
use ortres_provider::provider_core::server_text_generation_utils::TextGenerationError;
use ortres_shared::assistant_citations::assistant_citations_to_plain_text;
use ortres_shared::composer_context_references::is_attachment_only_bootstrap_prompt;
use ortres_shared::js_text::js_trim;
use ortres_shared::project_settings::resolve_project_settings;
use ortres_shared::server_settings::ModelSelection;
use ortres_store::control_reads::ControlReadError;
use ortres_store::payload_scalars::iso_millis;
use ortres_store::project_store::{ProjectRow, ProjectStoreV2Error, get_project};
use ortres_store::thread_projection_fork::fork_inherited_run_ordinals;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::{Value, json};

use crate::event_sink::write_effect::WriteCause;
use crate::orchestrator::OrchestratorError;
use crate::provider_session_manager::ProviderSessionClock;
use crate::run_execution_service::RunExecutionServerSettings;
use crate::sql_client::SqlClient;
use crate::thread_management_inputs::{ThreadDispatch, ThreadRecordReads};
use crate::thread_management_service::ThreadManagementFailure;

const MAX_FAILURE_MESSAGE_LENGTH: usize = 300;

/// `ProjectStoreV2.get`.
pub trait TitleProjects: Send + Sync {
    fn get<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<ProjectRow>, ProjectStoreV2Error>>;
}

impl TitleProjects for SqlClient {
    fn get<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<ProjectRow>, ProjectStoreV2Error>> {
        Box::pin(self.read(move |connection| get_project(connection, project_id, false)))
    }
}

/// `TextGeneration.generateThreadTitle`.
pub trait TitleGeneration: Send + Sync {
    fn generate_thread_title<'a>(
        &'a self,
        cwd: &'a str,
        model_selection: &'a ModelSelection,
        project_id: &'a str,
        input: ThreadTitlePromptInput,
    ) -> BoxFuture<'a, Result<ThreadTitleGenerationResult, TextGenerationError>>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TitleRegenerationKind {
    Initial { message_id: String },
    Regenerate,
}

/// `Outcome`, and the `stale` that `execute` adds.
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Renamed(String),
    Unchanged,
    Failed(String),
    Stale,
}

/// What an attempt fails with. Only a text generation's detail is shown to the user.
#[derive(Debug)]
enum AttemptError {
    TextGeneration(TextGenerationError),
    Other(WriteCause),
}

impl fmt::Display for AttemptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TextGeneration(error) => f.write_str(&error.message()),
            Self::Other(error) => error.fmt(f),
        }
    }
}

impl<E: std::error::Error + Send + Sync + 'static> From<E> for AttemptError {
    fn from(error: E) -> Self {
        Self::Other(error.into())
    }
}

/// `failureMessage`.
fn failure_message(error: &AttemptError) -> String {
    let detail = match error {
        AttemptError::TextGeneration(error) => error
            .detail
            .split('\n')
            .map(js_trim)
            .rfind(|line| !line.is_empty()),
        AttemptError::Other(_) => None,
    };
    let Some(detail) = detail else {
        return "Title generation failed.".to_owned();
    };
    if detail.encode_utf16().count() <= MAX_FAILURE_MESSAGE_LENGTH {
        return detail.to_owned();
    }
    let mut units = 0;
    let mut kept: String = detail
        .chars()
        .take_while(|letter| {
            units += letter.len_utf16();
            units < MAX_FAILURE_MESSAGE_LENGTH
        })
        .collect();
    kept.push('…');
    kept
}

/// The message and attachments that a title is written from.
#[derive(Default)]
pub struct TitleContext {
    pub message: String,
    pub attachments: Vec<Value>,
}

fn attachments_of(message: &Value) -> &[Value] {
    message["attachments"].as_array().map_or(&[], Vec::as_slice)
}

/// `formatThreadTitleContext` over stored messages.
pub fn title_context(messages: &[&Value]) -> TitleContext {
    let text = |value: &Value, key: &str| value[key].as_str().unwrap_or_default().to_owned();
    let formatted: Vec<_> = messages
        .iter()
        .map(|message| ThreadTitleMessage {
            role: text(message, "role"),
            text: text(message, "text"),
            attachments: Some(
                attachments_of(message)
                    .iter()
                    .map(|attachment| PromptAttachmentWithId {
                        id: text(attachment, "id"),
                        name: text(attachment, "name"),
                        mime_type: text(attachment, "mimeType"),
                        size_bytes: attachment["sizeBytes"].as_i64().unwrap_or_default(),
                    })
                    .collect(),
            ),
        })
        .collect();
    let (message, chosen) = format_thread_title_context(
        &formatted,
        &assistant_citations_to_plain_text,
        &is_attachment_only_bootstrap_prompt,
    );
    let stored = |id: &str| {
        let mut all = messages.iter().flat_map(|message| attachments_of(message));
        all.find(|attachment| attachment["id"] == id).cloned()
    };
    TitleContext {
        message,
        attachments: chosen
            .iter()
            .filter_map(|attachment| stored(&attachment.id))
            .collect(),
    }
}

fn is_streaming(message: &Value) -> bool {
    message["streaming"] == true
}

fn roles(roles: &[&str]) -> Option<Vec<String>> {
    Some(roles.iter().map(|&role| role.to_owned()).collect())
}

/// `isProjectionStoreThreadNotFoundError(error.cause)`.
fn thread_is_gone(error: &OrchestratorError) -> bool {
    let OrchestratorError::Projection {
        cause: Some(cause), ..
    } = error
    else {
        return false;
    };
    matches!(
        cause.downcast_ref::<ControlReadError>(),
        Some(ControlReadError::ThreadNotFound(_))
    )
}

async fn folder_exists(path: String) -> bool {
    let exists = tokio::task::spawn_blocking(move || std::path::Path::new(&path).exists());
    exists.await.unwrap_or(false)
}

pub struct ThreadTitleRegenerationServices {
    pub thread_records: Arc<dyn ThreadRecordReads>,
    pub thread_dispatch: Arc<dyn ThreadDispatch>,
    pub projects: Arc<dyn TitleProjects>,
    pub server_settings: Arc<dyn RunExecutionServerSettings>,
    pub text_generation: Arc<dyn TitleGeneration>,
    pub clock: Arc<dyn ProviderSessionClock>,
}

/// `ThreadTitleRegenerationService`.
pub struct ThreadTitleRegenerationService {
    services: ThreadTitleRegenerationServices,
}

/// `make`.
pub fn layer(services: ThreadTitleRegenerationServices) -> ThreadTitleRegenerationService {
    ThreadTitleRegenerationService { services }
}

impl ThreadTitleRegenerationService {
    /// `complete`.
    async fn complete(
        &self,
        thread_id: &str,
        request_id: &str,
        kind: &TitleRegenerationKind,
        outcome: Outcome,
    ) -> Result<(), ThreadManagementFailure> {
        let (status, title, message) = match outcome {
            Outcome::Renamed(title) => ("renamed", Some(title), None),
            Outcome::Unchanged => ("unchanged", None, None),
            Outcome::Failed(message) => ("failed", None, Some(message)),
            Outcome::Stale => return Ok(()),
        };
        let mut command = json!({
            "type": "thread.title.regeneration.complete",
            "commandId": format!("{request_id}:title-complete"),
            "threadId": thread_id,
            "requestId": request_id,
        });
        if let Some(title) = title {
            command["title"] = json!(title);
        }
        if *kind == TitleRegenerationKind::Regenerate {
            command["outcome"] = json!({ "status": status });
            if let Some(message) = message {
                command["outcome"]["message"] = json!(message);
            }
        }
        self.services.thread_dispatch.dispatch(&command).await?;
        Ok(())
    }

    /// `messagesThroughRun`: the source thread, and its messages up to the run.
    async fn messages_through_run(
        &self,
        thread_id: &str,
        run_id: &str,
        fork_created_at: &Value,
    ) -> Result<Option<(Value, Vec<Value>)>, OrchestratorError> {
        let source = self
            .services
            .thread_records
            .get_thread_records(
                thread_id,
                &[ProjectionRecordField::Messages, ProjectionRecordField::Runs],
                ProjectionRecordFilter {
                    message_roles: roles(&["user", "assistant"]),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await?;
        let ordinals = fork_created_at
            .as_str()
            .and_then(iso_millis)
            .and_then(|created_at| fork_inherited_run_ordinals(&source.runs, created_at))
            .ok_or_else(|| OrchestratorError::Projection {
                thread_id: thread_id.to_owned(),
                cause: Some("A stored run has no readable date.".into()),
            })?;
        let Some(&fork_ordinal) = ordinals.get(run_id) else {
            return Ok(None);
        };
        let imported = source.thread["historyOrigin"] == "v1_import";
        let inherited = |message: &Value| match message["runId"].as_str() {
            _ if is_streaming(message) => false,
            None => imported,
            Some(run_id) => ordinals
                .get(run_id)
                .is_some_and(|ordinal| *ordinal <= fork_ordinal),
        };
        let messages = source.messages.iter().filter(|message| inherited(message));
        let messages = messages.cloned().collect();
        Ok(Some((source.thread, messages)))
    }

    /// `forkSource`. A fork starts with no messages of its own, so its subject lives in the history
    /// it inherited.
    async fn fork_source(
        &self,
        thread: &Value,
    ) -> Result<Option<ThreadTitleForkSource>, OrchestratorError> {
        let mut title: Option<String> = None;
        let mut history: Vec<Vec<Value>> = Vec::new();
        let mut current = thread.clone();
        let mut seen = HashSet::from([thread["id"].as_str().unwrap_or_default().to_owned()]);
        while current["forkedFrom"]["type"] == "run" && current["lineage"]["sideChat"] != true {
            let forked_from = &current["forkedFrom"];
            let (Some(thread_id), Some(run_id)) = (
                forked_from["threadId"].as_str(),
                forked_from["runId"].as_str(),
            ) else {
                break;
            };
            if !seen.insert(thread_id.to_owned()) {
                break;
            }
            let source = self
                .messages_through_run(thread_id, run_id, &current["createdAt"])
                .await?;
            let Some((source, messages)) = source else {
                break;
            };
            history.push(messages);
            title = title.or_else(|| source["title"].as_str().map(str::to_owned));
            current = source;
        }
        let messages: Vec<&Value> = history.iter().rev().flatten().collect();
        let history = title_context(&messages).message;
        Ok(title
            .filter(|_| !history.is_empty())
            .map(|title| ThreadTitleForkSource { title, history }))
    }

    async fn attempt(
        &self,
        thread_id: &str,
        request_id: &str,
        kind: &TitleRegenerationKind,
    ) -> Result<Outcome, AttemptError> {
        let services = &self.services;
        let filter = match kind {
            TitleRegenerationKind::Initial { message_id } => ProjectionRecordFilter {
                message_ids: Some(vec![message_id.clone()]),
                ..ProjectionRecordFilter::default()
            },
            TitleRegenerationKind::Regenerate => ProjectionRecordFilter {
                message_roles: roles(&["user", "assistant"]),
                ..ProjectionRecordFilter::default()
            },
        };
        let projection = services
            .thread_records
            .get_thread_records(thread_id, &[ProjectionRecordField::Messages], filter)
            .await?;
        let thread = &projection.thread;
        if thread["titleRegeneration"]["requestId"] != request_id {
            return Ok(Outcome::Stale);
        }
        let project_id = thread["projectId"].as_str().unwrap_or_default();
        let Some(project) = services.projects.get(project_id).await? else {
            let message = "This thread's project no longer exists.";
            return Ok(Outcome::Failed(message.to_owned()));
        };
        let mut settled = projection
            .messages
            .iter()
            .filter(|message| !is_streaming(message));
        let context = match kind {
            TitleRegenerationKind::Initial { message_id } => settled
                .find(|message| message["id"] == message_id.as_str())
                .map(|message| {
                    let text = message["text"].as_str().unwrap_or_default();
                    TitleContext {
                        message: if is_attachment_only_bootstrap_prompt(text) {
                            String::new()
                        } else {
                            text.to_owned()
                        },
                        attachments: attachments_of(message).to_vec(),
                    }
                })
                .unwrap_or_default(),
            TitleRegenerationKind::Regenerate => title_context(&settled.collect::<Vec<_>>()),
        };
        let inherited = match self.fork_source(thread).await {
            Ok(inherited) => inherited,
            // A deleted source should not cost the fork its title.
            Err(error) if thread_is_gone(&error) => None,
            Err(error) => return Err(error.into()),
        };
        if context.message.is_empty() && context.attachments.is_empty() && inherited.is_none() {
            let message = "This thread has no messages to title yet.";
            return Ok(Outcome::Failed(message.to_owned()));
        }
        let settings = services.server_settings.get_settings().await;
        let settings = settings.map_err(|error| AttemptError::Other(error.to_string().into()))?;
        let settings = resolve_project_settings(&settings, Some(project_id), None, None).settings;
        let selection = settings.get("textGenerationModelSelection");
        let selection: ModelSelection =
            serde_json::from_value(selection.cloned().unwrap_or_default())?;
        // Storage cleanup removes worktrees but keeps the path; CLIs cannot spawn in a missing cwd.
        let cwd = match thread["worktreePath"].as_str() {
            Some(path) if folder_exists(path.to_owned()).await => path,
            _ => &project.workspace_root,
        };
        let title = thread["title"].as_str().unwrap_or_default();
        let regenerate = *kind == TitleRegenerationKind::Regenerate;
        let input = ThreadTitlePromptInput {
            linked_context: None,
            message: context.message,
            project_title: Some(project.title.clone()),
            previous_title: regenerate.then(|| title.to_owned()),
            fork_source: inherited,
            attachments: Some(context.attachments),
            instructions: settings
                .get("threadTitleInstructions")
                .and_then(Value::as_str)
                .map(str::to_owned),
        };
        let generated = services
            .text_generation
            .generate_thread_title(cwd, &selection, project_id, input)
            .await
            .map_err(AttemptError::TextGeneration)?
            .title;
        let trimmed = js_trim(&generated);
        if trimmed == "New thread" || (regenerate && trimmed == js_trim(title)) {
            return Ok(Outcome::Unchanged);
        }
        Ok(Outcome::Renamed(generated))
    }

    /// `execute`.
    pub async fn execute(
        &self,
        thread_id: &str,
        request_id: &str,
        kind: &TitleRegenerationKind,
    ) -> Result<(), ThreadManagementFailure> {
        // `Schedule.exponential("2 seconds")`, twice, and only for a first title.
        let delays: &[u64] = match kind {
            TitleRegenerationKind::Initial { .. } => &[2, 4],
            TitleRegenerationKind::Regenerate => &[],
        };
        let mut delays = delays.iter();
        let outcome = loop {
            let error = match self.attempt(thread_id, request_id, kind).await {
                Ok(outcome) => break outcome,
                Err(error) => error,
            };
            if let Some(&seconds) = delays.next() {
                let delay = Duration::from_secs(seconds);
                self.services.clock.sleep(delay).await;
                continue;
            }
            tracing::warn!(thread_id, request_id, cause = %error, "Thread title generation failed");
            break Outcome::Failed(failure_message(&error));
        };
        self.complete(thread_id, request_id, kind, outcome).await
    }
}

#[cfg(test)]
#[path = "thread_title_regeneration_service_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;

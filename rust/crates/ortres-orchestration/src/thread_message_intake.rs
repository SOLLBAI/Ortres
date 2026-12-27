#![allow(dead_code)]

//! Port of `apps/server/src/orchestration-v2/ThreadMessageIntake.ts`: gives the files of a message
//! to its thread before the message is dispatched, and takes the copies back when it is refused.

use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::fmt;
use std::sync::Arc;

use futures::future::BoxFuture;
use ortres_provider::tool_output::PROVIDER_SEND_TURN_MAX_IMAGE_BYTES;
use ortres_shared::composer_context_references::remap_composer_context_attachments;
use ortres_store::thread_projection_window::{SnapshotWindowOptions, ThreadSnapshotWindow};
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::{Map, Value, json};

use crate::attachment_claims::{
    AttachmentClaimError, ChatAttachment, ClaimFsDeps, EnsureExtractedFn, ServerConfigLike,
    attachment_is_pending_upload, claim_pending_attachments, release_claimed_attachments,
    resolve_attachment_path, validate_attachment_limits,
};
use crate::command_policy::{MessageInput, is_provider_sign_out_prompt};
use crate::event_sink::write_effect::WriteCause;
use crate::orchestrator::{OrchestratorError, OrchestratorV2DispatchResult};
use crate::thread_management_inputs::{ThreadDispatch, ThreadRecordReads};
use crate::thread_management_service::{
    ThreadManagement, ThreadManagementFailure, ThreadManagementSendInput,
    ThreadManagementSendResult,
};

/// `AuthProvidersManageScope`.
const PROVIDERS_MANAGE_SCOPE: &str = "providers:manage";

/// The rest of `ThreadManagementService` that a message needs.
pub trait MessageIntakeThreads: ThreadRecordReads + ThreadDispatch {
    /// `hasReceipt`.
    fn has_receipt<'a>(&'a self, command_id: &'a str) -> BoxFuture<'a, bool>;

    /// `sendToThread`.
    fn send_to_thread<'a>(
        &'a self,
        input: &'a ThreadManagementSendInput,
    ) -> BoxFuture<'a, Result<ThreadManagementSendResult, ThreadManagementFailure>>;

    /// `getMessagesById`.
    fn get_messages_by_id<'a>(
        &'a self,
        thread_id: &'a str,
        message_ids: &'a [String],
    ) -> BoxFuture<'a, Result<HashMap<String, Value>, OrchestratorError>>;

    /// `getThreadSnapshotWindow`.
    fn get_thread_snapshot_window<'a>(
        &'a self,
        thread_id: &'a str,
        options: &'a SnapshotWindowOptions,
    ) -> BoxFuture<'a, Result<ThreadSnapshotWindow, OrchestratorError>>;
}

impl MessageIntakeThreads for ThreadManagement {
    fn has_receipt<'a>(&'a self, command_id: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(Self::has_receipt(self, command_id))
    }

    fn send_to_thread<'a>(
        &'a self,
        input: &'a ThreadManagementSendInput,
    ) -> BoxFuture<'a, Result<ThreadManagementSendResult, ThreadManagementFailure>> {
        Box::pin(Self::send_to_thread(self, input))
    }

    fn get_messages_by_id<'a>(
        &'a self,
        thread_id: &'a str,
        message_ids: &'a [String],
    ) -> BoxFuture<'a, Result<HashMap<String, Value>, OrchestratorError>> {
        Box::pin(Self::get_messages_by_id(self, thread_id, message_ids))
    }

    fn get_thread_snapshot_window<'a>(
        &'a self,
        thread_id: &'a str,
        options: &'a SnapshotWindowOptions,
    ) -> BoxFuture<'a, Result<ThreadSnapshotWindow, OrchestratorError>> {
        Box::pin(Self::get_thread_snapshot_window(self, thread_id, options))
    }
}

/// `appendUserInputAttachmentPaths`. It fails with the `issue` of its error.
pub trait AnswerAttachmentPaths: Send + Sync {
    fn append_user_input_attachment_paths<'a>(
        &'a self,
        answers: Value,
        attachments_by_question_id: &'a [(String, Vec<ChatAttachment>)],
        attachments_dir: &'a str,
    ) -> BoxFuture<'a, Result<Value, String>>;
}

/// `ThreadLaunchService.launch` of a `ThreadLaunchInput`.
pub trait ThreadLaunches: Send + Sync {
    fn launch<'a>(
        &'a self,
        input: &'a Value,
    ) -> BoxFuture<'a, Result<ThreadLaunchResult, ThreadLaunchFailure>>;
}

/// `ThreadLaunchResult`.
#[derive(Debug, Clone, PartialEq)]
pub struct ThreadLaunchResult {
    pub thread_id: String,
    pub projection: Value,
    pub resumed: bool,
    pub sequence: Option<i64>,
}

#[derive(Debug)]
pub enum ThreadLaunchFailure {
    /// `ThreadLaunchError`.
    Launch {
        operation: &'static str,
        command_id: String,
        project_id: String,
        thread_id: Option<String>,
        cause: WriteCause,
    },
    /// `ThreadManagementProviderInstanceDisabledError`.
    ProviderInstanceDisabled(WriteCause),
}

/// What a message is refused with.
#[derive(Debug)]
pub enum ThreadMessageIntakeError {
    Claim(AttachmentClaimError),
    /// `EnvironmentAuthorizationError`: the scope that the caller lacks.
    MissingScope(&'static str),
    Dispatch(ThreadManagementFailure),
    Launch(ThreadLaunchFailure),
}

impl ThreadMessageIntakeError {
    /// The `_tag` of the TypeScript class.
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Claim(error) => error.tag(),
            Self::MissingScope(_) => "EnvironmentAuthorizationError",
            Self::Dispatch(error) => error.tag(),
            Self::Launch(ThreadLaunchFailure::Launch { .. }) => "ThreadLaunchError",
            Self::Launch(ThreadLaunchFailure::ProviderInstanceDisabled(_)) => {
                "ThreadManagementProviderInstanceDisabledError"
            }
        }
    }
}

impl fmt::Display for ThreadMessageIntakeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Claim(error) => error.fmt(f),
            Self::MissingScope(scope) => write!(
                f,
                "The authenticated token is missing required scope: {scope}."
            ),
            Self::Dispatch(error) => error.fmt(f),
            Self::Launch(ThreadLaunchFailure::Launch {
                operation,
                command_id,
                ..
            }) => write!(f, "Thread launch {command_id} failed during {operation}."),
            Self::Launch(ThreadLaunchFailure::ProviderInstanceDisabled(error)) => error.fmt(f),
        }
    }
}

impl Error for ThreadMessageIntakeError {}

impl From<AttachmentClaimError> for ThreadMessageIntakeError {
    fn from(error: AttachmentClaimError) -> Self {
        Self::Claim(error)
    }
}

impl From<ThreadManagementFailure> for ThreadMessageIntakeError {
    fn from(error: ThreadManagementFailure) -> Self {
        Self::Dispatch(error)
    }
}

impl From<OrchestratorError> for ThreadMessageIntakeError {
    fn from(error: OrchestratorError) -> Self {
        Self::Dispatch(error.into())
    }
}

/// `dispatchWasNotAccepted`. These failures precede `commitCommand`; generic dispatch errors can
/// follow commits and remain ambiguous.
fn dispatch_was_not_accepted(tag: &str) -> bool {
    matches!(
        tag,
        "OrchestratorCommandRejectedError"
            | "OrchestratorThreadAlreadyExistsError"
            | "OrchestratorProjectionError"
            | "OrchestratorProviderAdapterError"
            | "OrchestratorCommandPreviouslyRejectedError"
            | "OrchestratorCommandIdConflictError"
            | "OrchestratorSubagentThreadReadOnlyError"
            | "OrchestratorThreadAboveModeLimitError"
            | "OrchestratorProviderSelectionBusyError"
            | "OrchestratorRuntimeModeAboveCeilingError"
            | "ThreadManagementProviderInstanceDisabledError"
            | "ThreadManagementWorktreeRestoreError"
    )
}

/// Whether a failed launch surely left no message behind.
fn launch_was_not_accepted(failure: &ThreadLaunchFailure) -> bool {
    let ThreadLaunchFailure::Launch {
        operation, cause, ..
    } = failure
    else {
        return true;
    };
    let cause_tag = cause
        .downcast_ref::<ThreadManagementFailure>()
        .map(ThreadManagementFailure::tag)
        .or_else(|| {
            cause
                .downcast_ref::<OrchestratorError>()
                .map(OrchestratorError::tag)
        });
    match *operation {
        // Project and receipt reads precede the dispatch.
        "resolve-project" | "read-receipt" => true,
        // Projection errors under create-thread can occur after the message commit.
        "create-thread" => cause_tag.is_some_and(|tag| {
            tag != "OrchestratorProjectionError" && dispatch_was_not_accepted(tag)
        }),
        "dispatch-message" => cause_tag.is_some_and(dispatch_was_not_accepted),
        _ => false,
    }
}

fn decode(attachments: &Value) -> Result<Vec<ChatAttachment>, AttachmentClaimError> {
    if attachments.is_null() {
        return Ok(Vec::new());
    }
    let invalid = |cause: String| AttachmentClaimError::with_cause("Invalid attachments.", cause);
    let decoded: Vec<ChatAttachment> =
        serde_json::from_value(attachments.clone()).map_err(|cause| invalid(cause.to_string()))?;
    // The limit of the `ChatImageAttachment` schema.
    let limit = i64::try_from(PROVIDER_SEND_TURN_MAX_IMAGE_BYTES).unwrap_or(i64::MAX);
    if let Some(image) = decoded
        .iter()
        .find(|image| image.attachment_type == "image" && image.size_bytes > limit)
    {
        return Err(invalid(format!(
            "Expected sizeBytes of at most {limit}, got {}.",
            image.size_bytes
        )));
    }
    Ok(decoded)
}

fn encode(attachments: &[ChatAttachment]) -> Vec<Value> {
    attachments
        .iter()
        .map(|attachment| json!(attachment))
        .collect()
}

/// The attachments in `lists`, each an array or absent.
fn flattened<'a>(lists: impl Iterator<Item = &'a Value>) -> Vec<&'a Value> {
    lists.filter_map(Value::as_array).flatten().collect()
}

/// `{ ...message, attachments, context }`, for a message and its claimed files.
fn with_claimed_attachments(message: &Value, claimed: &[ChatAttachment]) -> Value {
    let before = message["attachments"].as_array();
    let before = before.map_or(&[][..], Vec::as_slice);
    let after = encode(claimed);
    let mut next = message.clone();
    if message["context"].is_object() {
        next["context"] = remap_composer_context_attachments(&message["context"], before, &after);
    }
    next["attachments"] = Value::Array(after);
    next
}

/// Copies made for a thread that nothing refers to yet. Dropped, it takes them back.
struct Claims {
    fs: Arc<ClaimFsDeps>,
    paths: Vec<String>,
}

impl Claims {
    fn none(fs: &Arc<ClaimFsDeps>) -> Self {
        Self {
            fs: Arc::clone(fs),
            paths: Vec::new(),
        }
    }

    /// The dispatch is under way, and may be accepted even when its caller goes away.
    fn hand_over(mut self) -> Vec<String> {
        std::mem::take(&mut self.paths)
    }
}

impl Drop for Claims {
    fn drop(&mut self) {
        let paths = std::mem::take(&mut self.paths);
        if paths.is_empty() {
            return;
        }
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let fs = Arc::clone(&self.fs);
            runtime.spawn(async move { release_claimed_attachments(&fs, &paths).await });
        }
    }
}

pub struct ThreadMessageIntakeServices {
    pub threads: Arc<dyn MessageIntakeThreads>,
    pub launches: Arc<dyn ThreadLaunches>,
    pub answer_paths: Arc<dyn AnswerAttachmentPaths>,
    pub config: ServerConfigLike,
    pub fs: Arc<ClaimFsDeps>,
    /// `DocumentText.ensure`.
    pub ensure_extracted: EnsureExtractedFn,
}

pub struct ThreadMessageIntake {
    services: ThreadMessageIntakeServices,
}

pub fn layer(services: ThreadMessageIntakeServices) -> ThreadMessageIntake {
    ThreadMessageIntake { services }
}

impl ThreadMessageIntake {
    /// `releaseClaimedAttachments`, which ends even when its caller goes away.
    async fn release(&self, paths: Vec<String>) {
        if paths.is_empty() {
            return;
        }
        let fs = Arc::clone(&self.services.fs);
        let release = async move { release_claimed_attachments(&fs, &paths).await };
        let _ = tokio::spawn(release).await;
    }

    /// `releaseUnusedClaims`.
    async fn release_unused(&self, claimed: Vec<String>, accepted: &[&Value]) {
        if claimed.is_empty() {
            return;
        }
        let retained: HashSet<String> = accepted
            .iter()
            .filter_map(|&attachment| serde_json::from_value(attachment.clone()).ok())
            .filter_map(|attachment| {
                resolve_attachment_path(&self.services.config.attachments_dir, &attachment)
            })
            .flat_map(|path| [format!("{path}.txt"), path])
            .collect();
        let unused = claimed.into_iter().filter(|path| !retained.contains(path));
        self.release(unused.collect()).await;
    }

    /// `claimPendingAttachments`. It runs to its end even when its caller goes away, so that no
    /// copy is left without an owner.
    async fn claim(
        &self,
        thread_id: &str,
        attachments: Vec<ChatAttachment>,
    ) -> Result<(Vec<ChatAttachment>, Claims), AttachmentClaimError> {
        let config = self.services.config.clone();
        let fs = Arc::clone(&self.services.fs);
        let ensure_extracted = Arc::clone(&self.services.ensure_extracted);
        let thread_id = thread_id.to_owned();
        let claiming = tokio::spawn(async move {
            let claimed = claim_pending_attachments(
                &config,
                &fs,
                &ensure_extracted,
                &thread_id,
                &attachments,
            )
            .await?;
            let claims = Claims {
                fs,
                paths: claimed.claimed_paths,
            };
            Ok((claimed.attachments, claims))
        });
        claiming.await.unwrap_or_else(|cause| {
            let message = "Failed to claim the attachments for this thread.";
            Err(AttachmentClaimError::with_cause(message, cause.to_string()))
        })
    }

    /// Dispatches a command whose files were claimed. `accepted` finds the attachments that the
    /// answer refers to, or nothing when it leaves the delivery ambiguous.
    async fn dispatch_claimed(
        &self,
        command: &Value,
        claims: Claims,
        accepted: impl Fn(&[Value]) -> Option<Vec<&Value>>,
    ) -> Result<OrchestratorV2DispatchResult, ThreadMessageIntakeError> {
        let claimed = claims.hand_over();
        match self.services.threads.dispatch(command).await {
            Ok(result) => {
                if let Some(accepted) = accepted(&result.stored_events) {
                    self.release_unused(claimed, &accepted).await;
                }
                Ok(result)
            }
            Err(error) => {
                if dispatch_was_not_accepted(error.tag()) {
                    self.release(claimed).await;
                }
                Err(error.into())
            }
        }
    }

    /// `withGuestAttachments`. A guest message goes out with the files the guest attached, never
    /// ones a client names. They are already the thread's attachments. A message no longer waiting
    /// gets none; the orchestrator then refuses or replays the send.
    async fn with_guest_attachments(
        &self,
        mut command: Value,
    ) -> Result<Value, AttachmentClaimError> {
        let Some(guest_message_id) = command.get("guestMessageId").cloned() else {
            return Ok(command);
        };
        // Only the thread record is needed; the window keeps the read small.
        let options = SnapshotWindowOptions {
            row_limit: 1,
            ..SnapshotWindowOptions::default()
        };
        let thread_id = command["threadId"].as_str().unwrap_or_default();
        let window = self
            .services
            .threads
            .get_thread_snapshot_window(thread_id, &options)
            .await
            .map_err(|cause| {
                let message = "Failed to read the guest message.";
                AttachmentClaimError::with_cause(message, cause.to_string())
            })?;
        let messages = window.projection["thread"]["guestShare"]["messages"].as_array();
        let message = messages.into_iter().flatten().find(|candidate| {
            candidate["id"] == guest_message_id && candidate["status"] == "pending"
        });
        let attachments = message.and_then(|message| message.get("attachments"));
        command["attachments"] = attachments.cloned().unwrap_or_else(|| json!([]));
        Ok(command)
    }

    /// `withQueuedAttachmentsOnSignOutText`, for a caller without `providers:manage`. An edit that
    /// omits `attachments` keeps the queued ones, so `/logout` signs out only when the queued
    /// message has none. The edit goes on with the files read here, so an edit racing this one
    /// cannot strip them afterwards.
    pub async fn with_queued_attachments_on_sign_out_text(
        &self,
        mut command: Value,
    ) -> Result<Value, ThreadMessageIntakeError> {
        let threads = &self.services.threads;
        let text = |key: &str| command[key].as_str().unwrap_or_default().to_owned();
        let prompt = MessageInput {
            text: text("text"),
            attachments: Vec::new(),
        };
        if command.get("attachments").is_some() || !is_provider_sign_out_prompt(&prompt) {
            return Ok(command);
        }
        // A retry of an accepted edit replays its receipt, even after its run left the queue.
        if threads.has_receipt(&text("commandId")).await {
            return Ok(command);
        }
        let thread_id = text("threadId");
        let run_id = text("runId");
        let filter = ProjectionRecordFilter {
            run_ids: Some(vec![run_id.clone()]),
            ..ProjectionRecordFilter::default()
        };
        let records = threads
            .get_thread_records(&thread_id, &[ProjectionRecordField::Runs], filter)
            .await?;
        let mut runs = records.runs.iter();
        let queued = runs.find(|run| run["id"] == run_id.as_str() && run["status"] == "queued");
        let mut attachments = Value::Null;
        if let Some(message_id) = queued.and_then(|run| run["userMessageId"].as_str()) {
            let mut messages = threads
                .get_messages_by_id(&thread_id, &[message_id.to_owned()])
                .await?;
            if let Some(message) = messages.get_mut(message_id) {
                attachments = message["attachments"].take();
            }
        }
        if attachments.as_array().is_none_or(Vec::is_empty) {
            return Err(ThreadMessageIntakeError::MissingScope(
                PROVIDERS_MANAGE_SCOPE,
            ));
        }
        command["attachments"] = attachments;
        Ok(command)
    }

    /// The files of an answer, given to its thread, and the answers that name them.
    async fn prepare_answer(
        &self,
        command: &Value,
        incoming: Vec<(String, Vec<ChatAttachment>)>,
    ) -> Result<(Value, Claims), AttachmentClaimError> {
        let thread_id = command["threadId"].as_str().unwrap_or_default();
        let mut claims = Claims::none(&self.services.fs);
        let mut by_question = Vec::with_capacity(incoming.len());
        for (question_id, attachments) in incoming {
            let (attachments, claimed) = self.claim(thread_id, attachments).await?;
            claims.paths.extend(claimed.hand_over());
            by_question.push((question_id, attachments));
        }
        // An answer by message carries its files as message attachments, not paths in its text.
        let filter = ProjectionRecordFilter {
            runtime_request_statuses: Some(vec!["pending".to_owned()]),
            ..ProjectionRecordFilter::default()
        };
        let records = self
            .services
            .threads
            .get_thread_records(thread_id, &[ProjectionRecordField::RuntimeRequests], filter)
            .await
            .map_err(|cause| {
                let message = "Failed to read the question.";
                AttachmentClaimError::with_cause(message, cause.to_string())
            })?;
        let mut requests = records.runtime_requests.iter();
        let answers_by_message = requests
            .find(|request| request["id"] == command["requestId"])
            .is_some_and(|request| request["responseCapability"]["type"] == "message");
        let mut answers = command.get("answers").cloned().unwrap_or_else(|| json!({}));
        if !answers_by_message {
            let attachments_dir = &self.services.config.attachments_dir;
            answers = self
                .services
                .answer_paths
                .append_user_input_attachment_paths(answers, &by_question, attachments_dir)
                .await
                .map_err(AttachmentClaimError::new)?;
        }
        let by_question: Map<String, Value> = by_question
            .into_iter()
            .map(|(question_id, attachments)| (question_id, Value::Array(encode(&attachments))))
            .collect();
        let mut prepared = command.clone();
        prepared["answers"] = answers;
        prepared["attachmentsByQuestionId"] = Value::Object(by_question);
        Ok((prepared, claims))
    }

    async fn respond(
        &self,
        command: &Value,
        incoming: &Map<String, Value>,
    ) -> Result<OrchestratorV2DispatchResult, ThreadMessageIntakeError> {
        let incoming = incoming
            .iter()
            .map(|(question_id, attachments)| Ok((question_id.clone(), decode(attachments)?)))
            .collect::<Result<Vec<_>, AttachmentClaimError>>()?;
        let all: Vec<_> = incoming
            .iter()
            .flat_map(|(_, attachments)| attachments.clone())
            .collect();
        validate_attachment_limits(&all)?;
        let (prepared, claims) = self.prepare_answer(command, incoming).await?;
        // Replayed receipts refer to the first answer; this attempt's unused copies go only with a
        // resolved item. A missing questionAnswer means no accepted attachments; a missing
        // resolution leaves the delivery ambiguous.
        self.dispatch_claimed(&prepared, claims, |events| {
            let answered: Vec<&Value> = events
                .iter()
                .map(|stored| &stored["event"])
                .filter(|event| event["type"] == "turn-item.updated")
                .map(|event| &event["payload"])
                .filter(|item| {
                    item["type"] == "user_input_request"
                        && item["requestId"] == command["requestId"]
                })
                .collect();
            if answered.is_empty() {
                return None;
            }
            let by_question = answered
                .iter()
                .filter_map(|item| item["questionAnswer"]["attachmentsByQuestionId"].as_object());
            Some(flattened(by_question.flat_map(Map::values)))
        })
        .await
    }

    /// Refuses an edit that keeps a file another client's edit dropped and deleted, which a stale
    /// view can do.
    async fn check_kept_files(
        &self,
        attachments: &[ChatAttachment],
    ) -> Result<(), AttachmentClaimError> {
        for attachment in attachments {
            if attachment_is_pending_upload(attachment) {
                continue;
            }
            let path = resolve_attachment_path(&self.services.config.attachments_dir, attachment);
            if let Some(path) = path
                && !(self.services.fs.exists)(&path).await
            {
                return Err(AttachmentClaimError::new(format!(
                    "Attachment '{}' cannot be sent: attachment not found.",
                    attachment.name
                )));
            }
        }
        Ok(())
    }

    /// `dispatchCommand`. `manages_providers` is whether the caller holds `providers:manage`. RPC
    /// authorization has already checked every command whose payload shows a provider sign-out; a
    /// queued edit that keeps its attachments is the one case decided here.
    pub async fn dispatch_command(
        &self,
        incoming: Value,
        manages_providers: bool,
    ) -> Result<OrchestratorV2DispatchResult, ThreadMessageIntakeError> {
        let threads = &self.services.threads;
        let command_type = incoming["type"].as_str().unwrap_or_default().to_owned();
        let is_edit = command_type == "queued-run.edit";
        let is_message = command_type == "message.dispatch";
        let command = if is_message {
            self.with_guest_attachments(incoming).await?
        } else if is_edit && !manages_providers {
            self.with_queued_attachments_on_sign_out_text(incoming)
                .await?
        } else {
            incoming
        };
        if command_type == "runtime-request.respond"
            && let Some(by_question) = command["attachmentsByQuestionId"].as_object()
        {
            return self.respond(&command, by_question).await;
        }
        if !is_message && !(is_edit && command.get("attachments").is_some()) {
            return Ok(threads.dispatch(&command).await?);
        }
        let attachments = decode(&command["attachments"])?;
        let command_id = command["commandId"].as_str().unwrap_or_default();
        // An accepted edit's retry replays its receipt even if a later cleanup removed its files.
        if is_edit && !threads.has_receipt(command_id).await {
            self.check_kept_files(&attachments).await?;
        }
        let thread_id = command["threadId"].as_str().unwrap_or_default();
        let (claimed, claims) = self.claim(thread_id, attachments).await?;
        let command = with_claimed_attachments(&command, &claimed);
        self.dispatch_claimed(&command, claims, |events| {
            let messages = events
                .iter()
                .map(|stored| &stored["event"])
                .filter(|event| event["type"] == "message.updated");
            Some(flattened(
                messages.map(|event| &event["payload"]["attachments"]),
            ))
        })
        .await
    }

    /// `sendToThread`.
    pub async fn send_to_thread(
        &self,
        input: &ThreadManagementSendInput,
    ) -> Result<ThreadManagementSendResult, ThreadMessageIntakeError> {
        let attachments = decode(&Value::Array(input.attachments.clone()))?;
        let (attachments, claims) = self.claim(&input.thread_id, attachments).await?;
        let input = ThreadManagementSendInput {
            attachments: encode(&attachments),
            ..input.clone()
        };
        let claimed = claims.hand_over();
        match self.services.threads.send_to_thread(&input).await {
            Ok(result) => {
                let accepted = flattened(std::iter::once(&result.message["attachments"]));
                self.release_unused(claimed, &accepted).await;
                Ok(result)
            }
            Err(error) => {
                if dispatch_was_not_accepted(error.tag()) {
                    self.release(claimed).await;
                }
                Err(error.into())
            }
        }
    }

    /// `launchThread`.
    pub async fn launch_thread(
        &self,
        input: &Value,
    ) -> Result<ThreadLaunchResult, ThreadMessageIntakeError> {
        let launches = &self.services.launches;
        let initial = &input["initialMessage"];
        let attachments = decode(&initial["attachments"])?;
        validate_attachment_limits(&attachments)?;
        if !attachments.iter().any(attachment_is_pending_upload) {
            let launched = launches.launch(input).await;
            return launched.map_err(ThreadMessageIntakeError::Launch);
        }
        let Some(thread_id) = input["threadId"].as_str() else {
            let message = "Uploaded attachments need a thread id at launch.";
            return Err(AttachmentClaimError::new(message).into());
        };
        let (claimed, claims) = self.claim(thread_id, attachments).await?;
        let mut claimed_input = input.clone();
        claimed_input["initialMessage"] = with_claimed_attachments(initial, &claimed);
        let claimed = claims.hand_over();
        match launches.launch(&claimed_input).await {
            Ok(result) => {
                let messages = result.projection["messages"].as_array();
                let messages = messages.into_iter().flatten();
                let accepted = flattened(messages.map(|message| &message["attachments"]));
                self.release_unused(claimed, &accepted).await;
                Ok(result)
            }
            Err(failure) => {
                if launch_was_not_accepted(&failure) {
                    self.release(claimed).await;
                }
                Err(ThreadMessageIntakeError::Launch(failure))
            }
        }
    }
}

#[cfg(test)]
#[path = "thread_message_intake_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(crate) mod tests;

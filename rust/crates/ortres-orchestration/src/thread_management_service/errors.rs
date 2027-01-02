//! The error classes of `ThreadManagementService.ts`, and the two of `packages/contracts` that Stop
//! and Force stop answer with.

use std::error::Error;
use std::fmt;

use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_store::control_reads::{ControlReadError, ReadCause};
use ortres_store::errors::sqlite_error_cause;
use serde_json::{Map, Value, json};

use super::ThreadManagementSendMode;
use crate::event_sink::write_effect::WriteCause;
use crate::orchestrator::closure::is_defect;
use crate::orchestrator::{OrchestratorError, SettleRefused};
use crate::provider_commit_batch::BoxError;
use crate::provider_session_manager::ProviderSessionManagerV2Error;

/// `ThreadManagementError`: one variant per error class, named without `ThreadManagement…Error`.
#[derive(Debug)]
pub enum ThreadManagementError {
    ThreadNotFound {
        project_id: String,
        thread_id: String,
    },
    RunNotFound {
        thread_id: String,
        run_id: String,
    },
    ThreadArchived {
        thread_id: String,
    },
    NoSteerableRun {
        thread_id: String,
        mode: ThreadManagementSendMode,
    },
    RunOutputRejected {
        thread_id: String,
        /// One of a few fixed sentences. What a submission got wrong is in `cause`.
        problem: String,
        cause: Option<WriteCause>,
    },
    ThreadNotInterruptible {
        thread_id: String,
        run_id: String,
    },
    ProjectionLoad {
        project_id: String,
        thread_id: String,
        cause: WriteCause,
    },
    ProjectThreadsList {
        project_id: Option<String>,
        cause: WriteCause,
    },
    DurableRunProjection {
        thread_id: String,
        message_id: String,
    },
    ProviderInstanceDisabled {
        project_id: String,
        instance_id: String,
    },
    WorktreeRestore {
        thread_id: String,
        cause: WriteCause,
    },
}

impl ThreadManagementError {
    /// The `_tag` of the TypeScript class.
    pub fn tag(&self) -> &'static str {
        match self {
            Self::ThreadNotFound { .. } => "ThreadManagementThreadNotFoundError",
            Self::RunNotFound { .. } => "ThreadManagementRunNotFoundError",
            Self::ThreadArchived { .. } => "ThreadManagementThreadArchivedError",
            Self::NoSteerableRun { .. } => "ThreadManagementNoSteerableRunError",
            Self::RunOutputRejected { .. } => "ThreadManagementRunOutputRejectedError",
            Self::ThreadNotInterruptible { .. } => "ThreadManagementThreadNotInterruptibleError",
            Self::ProjectionLoad { .. } => "ThreadManagementProjectionLoadError",
            Self::ProjectThreadsList { .. } => "ThreadManagementProjectThreadsListError",
            Self::DurableRunProjection { .. } => "ThreadManagementDurableRunProjectionError",
            Self::ProviderInstanceDisabled { .. } => {
                "ThreadManagementProviderInstanceDisabledError"
            }
            Self::WorktreeRestore { .. } => "ThreadManagementWorktreeRestoreError",
        }
    }

    /// As the schema of its class encodes it.
    pub fn to_value(&self) -> Value {
        let mut fields = match self {
            Self::ThreadNotFound {
                project_id,
                thread_id,
            }
            | Self::ProjectionLoad {
                project_id,
                thread_id,
                ..
            } => json!({ "projectId": project_id, "threadId": thread_id }),
            Self::RunNotFound { thread_id, run_id }
            | Self::ThreadNotInterruptible { thread_id, run_id } => {
                json!({ "threadId": thread_id, "runId": run_id })
            }
            Self::ThreadArchived { thread_id } | Self::WorktreeRestore { thread_id, .. } => {
                json!({ "threadId": thread_id })
            }
            Self::NoSteerableRun { thread_id, mode } => json!({
                "threadId": thread_id,
                "mode": match mode {
                    ThreadManagementSendMode::Restart => "restart",
                    _ => "steer",
                },
            }),
            Self::RunOutputRejected {
                thread_id, problem, ..
            } => json!({ "threadId": thread_id, "problem": problem }),
            Self::ProjectThreadsList { project_id, .. } => match project_id {
                Some(project_id) => json!({ "projectId": project_id }),
                None => json!({}),
            },
            Self::DurableRunProjection {
                thread_id,
                message_id,
            } => json!({ "threadId": thread_id, "messageId": message_id }),
            Self::ProviderInstanceDisabled {
                project_id,
                instance_id,
            } => json!({ "projectId": project_id, "instanceId": instance_id }),
        };
        fields["_tag"] = json!(self.tag());
        encoded(fields, self.cause())
    }

    pub fn cause(&self) -> Option<&WriteCause> {
        match self {
            Self::RunOutputRejected { cause, .. } => cause.as_ref(),
            Self::ProjectionLoad { cause, .. }
            | Self::ProjectThreadsList { cause, .. }
            | Self::WorktreeRestore { cause, .. } => Some(cause),
            _ => None,
        }
    }
}

impl fmt::Display for ThreadManagementError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ThreadNotFound {
                project_id,
                thread_id,
            } => write!(
                f,
                "Thread {thread_id} was not found in project {project_id}."
            ),
            Self::RunNotFound { thread_id, run_id } => {
                write!(f, "Run {run_id} does not belong to thread {thread_id}.")
            }
            Self::ThreadArchived { thread_id } => write!(
                f,
                "Thread {thread_id} is archived and cannot receive messages."
            ),
            Self::NoSteerableRun { thread_id, mode } => {
                let done = if *mode == ThreadManagementSendMode::Steer {
                    "steered"
                } else {
                    "restarted"
                };
                write!(
                    f,
                    "Thread {thread_id} has no running turn that can be {done}."
                )
            }
            Self::RunOutputRejected { problem, .. } => f.write_str(problem),
            Self::ThreadNotInterruptible { run_id, .. } => {
                write!(f, "Run {run_id} is not currently interruptible.")
            }
            Self::ProjectionLoad {
                project_id,
                thread_id,
                ..
            } => write!(
                f,
                "Unable to load thread {thread_id} in project {project_id}."
            ),
            Self::ProjectThreadsList {
                project_id: None, ..
            } => f.write_str("Unable to list threads."),
            Self::ProjectThreadsList {
                project_id: Some(project_id),
                ..
            } => write!(f, "Unable to list threads in project {project_id}."),
            Self::DurableRunProjection {
                thread_id,
                message_id,
            } => write!(
                f,
                "Message {message_id} was accepted on thread {thread_id} without a durable run projection."
            ),
            Self::ProviderInstanceDisabled {
                project_id,
                instance_id,
            } => write!(
                f,
                "Provider instance \"{instance_id}\" is disabled for project {project_id}."
            ),
            Self::WorktreeRestore { thread_id, cause } => write!(
                f,
                "Couldn't recreate the missing workspace of thread {thread_id}, so the message was not sent. {cause}"
            ),
        }
    }
}

impl Error for ThreadManagementError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        source(self.cause())
    }
}

/// `ThreadManagementFailure`, and what an effect dies of.
#[derive(Debug)]
pub enum ThreadManagementFailure {
    Management(ThreadManagementError),
    Orchestrator(OrchestratorError),
    /// `Effect.orDie`: the server settings could not be read.
    Defect(BoxError),
}

impl ThreadManagementFailure {
    /// The `_tag` of the TypeScript class. A defect has none.
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Management(error) => error.tag(),
            Self::Orchestrator(error) => error.tag(),
            Self::Defect(_) => "",
        }
    }

    /// As `ThreadManagementFailure` encodes it. `None` for a defect.
    pub fn to_value(&self) -> Option<Value> {
        match self {
            _ if self.is_defect() => None,
            Self::Management(error) => Some(error.to_value()),
            Self::Orchestrator(error) => Some(error.to_value()),
            Self::Defect(_) => None,
        }
    }

    /// Whether `Effect.catch` leaves it alone.
    pub(crate) fn is_defect(&self) -> bool {
        match self {
            Self::Management(_) => false,
            Self::Orchestrator(error) => is_defect(error),
            Self::Defect(_) => true,
        }
    }
}

impl From<ThreadManagementError> for ThreadManagementFailure {
    fn from(error: ThreadManagementError) -> Self {
        Self::Management(error)
    }
}

impl From<OrchestratorError> for ThreadManagementFailure {
    fn from(error: OrchestratorError) -> Self {
        Self::Orchestrator(error)
    }
}

impl fmt::Display for ThreadManagementFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Management(error) => error.fmt(f),
            Self::Orchestrator(error) => error.fmt(f),
            Self::Defect(error) => error.fmt(f),
        }
    }
}

impl Error for ThreadManagementFailure {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Management(error) => error.source(),
            Self::Orchestrator(error) => error.source(),
            Self::Defect(error) => error.source(),
        }
    }
}

/// What `getThreadTranscript` fails with.
#[derive(Debug)]
pub enum ThreadTranscriptError {
    Orchestrator(OrchestratorError),
    /// `ThreadTranscriptTooLargeError`.
    TooLarge {
        thread_id: String,
    },
}

impl From<OrchestratorError> for ThreadTranscriptError {
    fn from(error: OrchestratorError) -> Self {
        Self::Orchestrator(error)
    }
}

impl fmt::Display for ThreadTranscriptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Orchestrator(error) => error.fmt(f),
            Self::TooLarge { .. } => {
                f.write_str("The thread transcript exceeds the file attachment limit.")
            }
        }
    }
}

impl Error for ThreadTranscriptError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Orchestrator(error) => error.source(),
            Self::TooLarge { .. } => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundWaitReason {
    Unsupported,
    Unavailable,
    Failed,
    Unmatched,
}

impl BackgroundWaitReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unsupported => "unsupported",
            Self::Unavailable => "unavailable",
            Self::Failed => "failed",
            Self::Unmatched => "unmatched",
        }
    }
}

/// `ThreadManagementBackgroundWaitError`.
#[derive(Debug)]
pub struct ThreadManagementBackgroundWaitError {
    pub thread_id: String,
    pub reason: BackgroundWaitReason,
    pub cause: Option<WriteCause>,
}

impl fmt::Display for ThreadManagementBackgroundWaitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.reason {
            BackgroundWaitReason::Unsupported => {
                "This provider cannot mark background work as awaited."
            }
            BackgroundWaitReason::Unavailable => "This thread has no live provider session.",
            BackgroundWaitReason::Failed => "Failed to update the awaited background work.",
            BackgroundWaitReason::Unmatched => {
                "None of these IDs is running background work on this thread, so this request registers no wait for them. If the task already finished, read its output now. Otherwise pass the task ID of a background command or Monitor you started. Subagent, Agent tool, and delegate_task IDs don't go here."
            }
        })
    }
}

impl Error for ThreadManagementBackgroundWaitError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        source(self.cause.as_ref())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopWorkflowReason {
    NotRunning,
    Unsupported,
    Unavailable,
    StopFailed,
}

impl StopWorkflowReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotRunning => "not-running",
            Self::Unsupported => "unsupported",
            Self::Unavailable => "unavailable",
            Self::StopFailed => "stop-failed",
        }
    }
}

/// `OrchestrationV2StopWorkflowError`.
#[derive(Debug)]
pub struct StopWorkflowError {
    pub thread_id: String,
    pub subagent_id: String,
    pub reason: StopWorkflowReason,
    pub cause: Option<WriteCause>,
}

impl StopWorkflowError {
    /// As the contract encodes it.
    pub fn to_value(&self) -> Value {
        encoded(
            json!({
                "_tag": "OrchestrationV2StopWorkflowError",
                "threadId": self.thread_id,
                "subagentId": self.subagent_id,
                "reason": self.reason.as_str(),
            }),
            self.cause.as_ref(),
        )
    }
}

impl fmt::Display for StopWorkflowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.reason {
            StopWorkflowReason::NotRunning => "This workflow is no longer running.",
            StopWorkflowReason::Unsupported => "This provider cannot stop a workflow.",
            StopWorkflowReason::Unavailable => "This workflow has no live provider task.",
            StopWorkflowReason::StopFailed => "Failed to stop the workflow.",
        })
    }
}

impl Error for StopWorkflowError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        source(self.cause.as_ref())
    }
}

/// `OrchestrationV2ForceStopThreadError`.
#[derive(Debug)]
pub struct ForceStopThreadError {
    pub thread_id: String,
    /// The reason `superseded`: a newer run started since the user asked; nothing was stopped.
    pub superseded: bool,
    pub cause: Option<WriteCause>,
}

impl ForceStopThreadError {
    pub(super) fn failed(thread_id: &str, cause: impl Into<WriteCause>) -> Self {
        Self {
            thread_id: thread_id.to_owned(),
            superseded: false,
            cause: Some(cause.into()),
        }
    }

    /// As the contract encodes it.
    pub fn to_value(&self) -> Value {
        let mut fields = json!({
            "_tag": "OrchestrationV2ForceStopThreadError",
            "threadId": self.thread_id,
        });
        if self.superseded {
            fields["reason"] = json!("superseded");
        }
        encoded(fields, self.cause.as_ref())
    }
}

impl fmt::Display for ForceStopThreadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.superseded {
            "A new turn started, so nothing was force stopped."
        } else {
            "Failed to force stop the agent."
        })
    }
}

impl Error for ForceStopThreadError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        source(self.cause.as_ref())
    }
}

/// `Cause.TimeoutError` of an `Effect.timeout`.
#[derive(Debug)]
pub(super) struct TimeoutError {
    /// `Duration.format` of the limit.
    pub after: &'static str,
}

impl fmt::Display for TimeoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Operation timed out after '{}'", self.after)
    }
}

impl Error for TimeoutError {}

fn source(cause: Option<&WriteCause>) -> Option<&(dyn Error + 'static)> {
    cause.map(|cause| cause.as_ref() as &(dyn Error + 'static))
}

pub(crate) fn encoded(mut fields: Value, cause: Option<&WriteCause>) -> Value {
    if let Some(cause) = cause {
        fields["cause"] = defect(cause.as_ref());
    }
    fields
}

/// Whether an error is only a text made into a box, whose type the standard library hides. Such an
/// error prints itself for debugging as the quoted text.
fn is_text(error: &(dyn Error + 'static)) -> bool {
    error.source().is_none() && format!("{error:?}") == format!("{:?}", error.to_string())
}

/// `Schema.Defect` of an error: its name, message and cause. A text stays a text, as the causes in
/// the TypeScript services are.
pub(crate) fn defect(error: &(dyn Error + 'static)) -> Value {
    if let Some(error) = error.downcast_ref::<SettleRefused>() {
        return error.to_value();
    }
    if is_text(error) {
        return json!(error.to_string());
    }
    let name = if let Some(error) = error.downcast_ref::<OrchestratorError>() {
        error.tag()
    } else if let Some(error) = error.downcast_ref::<ThreadManagementError>() {
        error.tag()
    } else if let Some(failure) = error.downcast_ref::<ThreadManagementFailure>()
        && !failure.is_defect()
    {
        failure.tag()
    } else if let Some(error) = error.downcast_ref::<ProviderSessionManagerV2Error>() {
        error.tag()
    } else if let Some(error) = error.downcast_ref::<ProviderAdapterV2Error>() {
        error.tag()
    } else if let Some(error) = error.downcast_ref::<ControlReadError>() {
        match error {
            ControlReadError::ThreadNotFound(_) => "ProjectionStoreThreadNotFoundError",
            ControlReadError::Read(_) => "ProjectionStoreReadError",
        }
    } else if error.is::<TimeoutError>() {
        "TimeoutError"
    } else {
        "Error"
    };
    let mut fields = Map::new();
    fields.insert("name".to_owned(), json!(name));
    fields.insert("message".to_owned(), json!(error.to_string()));
    if let Some(cause) = error
        .source()
        .map(defect)
        .or_else(|| failed_statement(error))
    {
        fields.insert("cause".to_owned(), cause);
    }
    Value::Object(fields)
}

/// SQLite's own error under a failed read, without the `SqlError` that Effect puts around it.
fn failed_statement(error: &(dyn Error + 'static)) -> Option<Value> {
    let ControlReadError::Read(error) = error.downcast_ref()? else {
        return None;
    };
    let ReadCause::Sql(cause) = &error.cause else {
        return None;
    };
    Some(json!({ "name": "Error", "message": sqlite_error_cause(cause)["message"] }))
}

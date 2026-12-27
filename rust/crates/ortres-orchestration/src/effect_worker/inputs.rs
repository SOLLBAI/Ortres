//! What the effects call outside this module, as small traits named after the TypeScript methods.

use std::error::Error;

use futures::future::BoxFuture;
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::{Value, json};

use crate::checkpoint_capture_service::CaptureExecuteInput;
use crate::checkpoint_rollback_service::service::{CheckpointRollbackServiceV2, RollbackCause};
use crate::checkpoint_rollback_service::{CheckpointRollbackExecutionError, RollbackInput};
use crate::run_execution_service::RunExecutionCause;
use crate::run_finalization_service::{RunFinalizationError, RunFinalizationService};

/// What a call of `ThreadManagementService` fails with, as far as an effect tells it apart.
#[derive(Debug, Clone, PartialEq)]
pub enum ThreadCallError {
    /// `ThreadManagementProviderInstanceDisabledError`
    ProviderInstanceDisabled {
        project_id: String,
        instance_id: String,
    },
    /// `OrchestratorRuntimeModeAboveCeilingError`
    RuntimeModeAboveCeiling(RunExecutionCause),
    Failed(RunExecutionCause),
}

impl From<ThreadCallError> for RunExecutionCause {
    fn from(error: ThreadCallError) -> Self {
        match error {
            ThreadCallError::ProviderInstanceDisabled {
                project_id,
                instance_id,
            } => Self(json!({
                "_tag": "ThreadManagementProviderInstanceDisabledError",
                "message": format!(
                    "Provider instance \"{instance_id}\" is disabled for project {project_id}."
                ),
                "projectId": project_id,
                "instanceId": instance_id,
            })),
            ThreadCallError::RuntimeModeAboveCeiling(cause) | ThreadCallError::Failed(cause) => {
                cause
            }
        }
    }
}

/// An error and its sources as the `cause` of another.
pub(crate) fn error_cause(error: &(dyn Error + 'static)) -> RunExecutionCause {
    if let Some(cause) = error.downcast_ref::<RunExecutionCause>() {
        return cause.clone();
    }
    let message = error.to_string();
    match error.source() {
        // An error that declares no message is told by its source.
        Some(source) if message.is_empty() => error_cause(source),
        Some(source) => {
            RunExecutionCause(json!({ "message": message, "cause": error_cause(source).0 }))
        }
        None => RunExecutionCause(json!({ "message": message })),
    }
}

/// The calls of `ThreadManagementService` that effects make.
pub trait EffectThreads: Send + Sync {
    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, ThreadCallError>>;

    fn dispatch(&self, command: Value) -> BoxFuture<'_, Result<(), ThreadCallError>>;

    fn recover_delegated_task<'a>(
        &'a self,
        thread_id: &'a str,
        source_run_id: Option<&'a str>,
        completed_run_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), ThreadCallError>>;

    fn stop_delegated_tasks<'a>(
        &'a self,
        thread_id: &'a str,
        command_id: &'a str,
        reason: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), ThreadCallError>>;
}

/// The input of `ProviderTurnStartServiceV2.start`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartRunInput {
    pub thread_id: String,
    pub run_id: String,
    pub will_retry: bool,
}

/// The attempt that a failed start was for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartedAttempt {
    pub attempt_id: String,
    pub root_node_id: String,
}

/// How a `start` ends that did not succeed.
#[derive(Debug, Clone, PartialEq)]
pub enum StartRunExit {
    /// `Cause.hasInterruptsOnly`: nothing may settle the run.
    Interrupted,
    Failed {
        cause: RunExecutionCause,
        /// `None` when the failure cannot name the attempt, such as a failed read.
        attempt: Option<StartedAttempt>,
    },
}

/// The input of `ProviderTurnStartServiceV2.failStartingRun`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailStartingRunInput {
    pub thread_id: String,
    pub run_id: String,
    pub attempt: StartedAttempt,
}

#[derive(Debug, Clone, PartialEq)]
pub enum FailStartingRunError {
    /// `ProviderTurnStartRunStateMissingError`
    RunStateMissing(RunExecutionCause),
    Failed(RunExecutionCause),
}

/// `ProviderTurnStartServiceV2`.
pub trait EffectTurnStarts: Send + Sync {
    fn start(&self, input: StartRunInput) -> BoxFuture<'_, Result<(), StartRunExit>>;

    fn fail_starting_run(
        &self,
        input: FailStartingRunInput,
    ) -> BoxFuture<'_, Result<(), FailStartingRunError>>;
}

pub type RollbackFailure = CheckpointRollbackExecutionError<RollbackCause>;

/// `CheckpointRollbackServiceV2`.
pub trait EffectRollbacks: Send + Sync {
    fn execute(&self, input: RollbackInput) -> BoxFuture<'_, Result<(), RollbackFailure>>;
}

impl EffectRollbacks for CheckpointRollbackServiceV2 {
    fn execute(&self, input: RollbackInput) -> BoxFuture<'_, Result<(), RollbackFailure>> {
        Box::pin(async move { Self::execute(self, &input).await })
    }
}

/// `RunFinalizationService`.
pub trait EffectRunFinalization: Send + Sync {
    fn finalize(
        &self,
        input: CaptureExecuteInput,
    ) -> BoxFuture<'_, Result<(), RunFinalizationError>>;
}

impl EffectRunFinalization for RunFinalizationService {
    fn finalize(
        &self,
        input: CaptureExecuteInput,
    ) -> BoxFuture<'_, Result<(), RunFinalizationError>> {
        Box::pin(async move { Self::finalize(self, &input).await })
    }
}

/// `deleteNativeThread` of a provider adapter.
pub trait EffectNativeThreads: Send + Sync {
    /// Answers `Ok` for an adapter that has no such method.
    fn delete_native_thread<'a>(
        &'a self,
        provider_instance_id: &'a str,
        native_thread_id: &'a str,
    ) -> BoxFuture<'a, Result<(), RunExecutionCause>>;
}

/// `ProjectionStoreV2.getThreadAttachmentIds`.
pub trait EffectAttachments: Send + Sync {
    /// With `includeShownByLiveFork`.
    fn get_thread_attachment_ids<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Vec<String>, RunExecutionCause>>;
}

/// `ThreadTitleRegenerationService`.
pub trait EffectThreadTitles: Send + Sync {
    fn execute<'a>(
        &'a self,
        thread_id: &'a str,
        request_id: &'a str,
        kind: &'a Value,
    ) -> BoxFuture<'a, Result<(), RunExecutionCause>>;
}

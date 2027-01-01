#![allow(dead_code)]

//! Port of `apps/server/src/orchestration-v2/ThreadManagementService.ts`: what the RPC methods, the
//! MCP tools and the scheduled tasks call to read, message, wait for and stop a thread.
//!
//! Work that outlives its caller (a settle after the run, the teardown of a session) runs in the
//! layer scope of [`ThreadManagementService`] and ends when that is dropped.

use std::ops::Deref;
use std::sync::Arc;
use std::time::Duration;

use ortres_shared::agent_scope::AgentScopeShape;
use ortres_store::thread_pull_requests::ChangeRequestHosts;
use ortres_store::thread_records::records::ThreadRecords;
use serde_json::{Value, json};
use tokio::sync::Semaphore;

use crate::orchestrator::prelude::{spread, text};
use crate::orchestrator::{OrchestratorV2, OrchestratorV2DispatchResult, OutputSchemas};
use crate::provider_session_manager::fibers::FiberScope;
use crate::provider_session_manager::{ProviderSessionClock, ProviderSessionManagerV2Shape};
use crate::run_execution_service::RunExecutionServerSettings;
use crate::thread_command_executor::ThreadCommandExecutor;

mod background_work;
mod delegated_tasks;
mod dispatch;
pub(crate) mod errors;
mod force_stop;
mod inputs;
mod interrupt;
mod pass_through;
mod reads;
mod run_output;
mod runs;
mod send;
mod settle;
mod wait;

#[cfg(test)]
pub(crate) mod tests;

pub use background_work::{
    AwaitBackgroundTasksInput, AwaitedBackgroundTasks, StopWorkflowInput, awaited_background_tasks,
    awaiting_provider_thread,
};
pub use delegated_tasks::StopDelegatedTasksInput;
pub use errors::{
    BackgroundWaitReason, ForceStopThreadError, StopWorkflowError, StopWorkflowReason,
    ThreadManagementBackgroundWaitError, ThreadManagementError, ThreadManagementFailure,
    ThreadTranscriptError,
};
pub use force_stop::{ForceStopOutcome, ForceStopThreadResult};
pub use inputs::{
    LegacyTranscripts, ThreadCommandReceipts, ThreadManagementOrchestrator, ThreadWorktreeRestore,
};
pub use interrupt::{ThreadManagementInterruptInput, ThreadManagementInterruptResult};
pub use reads::ProjectThread;
pub use runs::{is_active_run, is_terminal_run_status, latest_active_run, latest_run};
pub use send::{SendDelivery, ThreadManagementSendInput, ThreadManagementSendResult};
pub use settle::{ArchiveThreadResult, SettleAfterRunInput, SettleThreadInput, SettleThreadResult};
pub use wait::{ThreadManagementWaitInput, ThreadManagementWaitResult};

/// `ThreadManagementSendMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadManagementSendMode {
    Auto,
    Queue,
    Steer,
    Restart,
}

/// `ThreadManagementProvenance`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadManagementProvenance {
    pub created_by: String,
    pub creation_source: String,
}

/// `withCreationProvenance`.
pub fn with_creation_provenance(
    mut command: Value,
    provenance: &ThreadManagementProvenance,
) -> Value {
    match text(&command, "type") {
        Some("thread.create") => {
            // Only the server stamps a link's origin or folds in a first message, so a client
            // cannot.
            if let Some(fields) = command.as_object_mut() {
                for server_only in [
                    "linkOrigin",
                    "delegatedFrom",
                    "initialMessage",
                    "workflowRun",
                ] {
                    fields.shift_remove(server_only);
                }
            }
        }
        Some(
            "message.dispatch" | "thread.fork" | "thread.merge_back" | "delegated_task.request",
        ) => {}
        _ => return command,
    }
    spread(
        &command,
        json!({
            "createdBy": provenance.created_by,
            "creationSource": provenance.creation_source,
        }),
    )
}

/// What `make` closes over.
pub struct ThreadManagementServices<O> {
    pub orchestrator: Arc<O>,
    /// The locks that the orchestrator's `dispatch` takes too.
    pub thread_dispatch: Arc<ThreadCommandExecutor>,
    pub sessions: Arc<dyn ProviderSessionManagerV2Shape>,
    pub agent_scope: Arc<dyn AgentScopeShape>,
    pub legacy_importer: Arc<dyn LegacyTranscripts>,
    pub server_settings: Arc<dyn RunExecutionServerSettings>,
    pub receipts: Arc<dyn ThreadCommandReceipts>,
    pub worktree_restore: Arc<dyn ThreadWorktreeRestore>,
    pub output_schemas: Arc<dyn OutputSchemas>,
    pub change_request_hosts: Arc<dyn ChangeRequestHosts + Send + Sync>,
    pub clock: Arc<dyn ProviderSessionClock>,
    /// `projectTurnItemForDetail` of `WireProjection.ts`.
    pub project_turn_item_for_detail: Arc<dyn Fn(Value) -> Value + Send + Sync>,
}

/// The part of the service that needs no layer scope. Work in that scope holds this, so it keeps
/// no reference to the scope it runs in.
pub struct ThreadManagement<O = OrchestratorV2> {
    services: ThreadManagementServices<O>,
    /// Full-thread exports can otherwise hold every SQLite reader and stall ordinary thread opens.
    transcript_export_permits: Semaphore,
}

/// `ThreadManagementService`.
pub struct ThreadManagementService<O = OrchestratorV2> {
    management: Arc<ThreadManagement<O>>,
    layer_scope: FiberScope,
}

/// `make`.
pub fn layer<O: ThreadManagementOrchestrator>(
    services: ThreadManagementServices<O>,
) -> ThreadManagementService<O> {
    ThreadManagementService {
        management: Arc::new(ThreadManagement {
            services,
            transcript_export_permits: Semaphore::new(2),
        }),
        layer_scope: FiberScope::new(),
    }
}

impl<O> ThreadManagementService<O> {
    /// For a worker that outlives a borrow. It holds the service's calls, not its lifetime.
    pub fn management(&self) -> Arc<ThreadManagement<O>> {
        Arc::clone(&self.management)
    }
}

impl<O> Deref for ThreadManagementService<O> {
    type Target = ThreadManagement<O>;

    fn deref(&self) -> &Self::Target {
        &self.management
    }
}

impl<O> ThreadManagement<O> {
    /// `Effect.timeoutOption`: `None` when the time ran out, which drops the work.
    async fn within<T>(&self, limit: Duration, work: impl Future<Output = T>) -> Option<T> {
        tokio::select! {
            biased;
            done = work => Some(done),
            () = self.services.clock.sleep(limit) => None,
        }
    }
}

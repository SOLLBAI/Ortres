#![allow(dead_code)]

//! The members of `ThreadManagementService.ts`, `Orchestrator.ts` and `ProviderSessionManager.ts`
//! that the requests of a thread's cards and MCP apps read and write through.

use std::sync::Arc;

use futures::FutureExt;
use futures::future::BoxFuture;
use ortres_orchestration::orchestrator::{
    OrchestratorError, OrchestratorV2, OrchestratorV2DispatchResult,
};
use ortres_orchestration::provider_session_manager::{
    ProviderSessionManagerV2Result, ProviderSessionManagerV2Shape,
};
use ortres_orchestration::thread_management_service::{
    self, ThreadManagementFailure, ThreadManagementService,
};
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2SessionRuntime;
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::Value;

/// `ThreadManagementService`.
pub trait ThreadManagement: Send + Sync {
    /// `getThreadRecords`. The records are in their encoded form.
    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, OrchestratorError>>;

    fn dispatch<'a>(
        &'a self,
        command: &'a Value,
    ) -> BoxFuture<'a, Result<OrchestratorV2DispatchResult, ThreadManagementFailure>>;
}

impl ThreadManagement for ThreadManagementService {
    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, OrchestratorError>> {
        let management: &thread_management_service::ThreadManagement = self;
        management
            .get_thread_records(thread_id, fields, filter)
            .boxed()
    }

    fn dispatch<'a>(
        &'a self,
        command: &'a Value,
    ) -> BoxFuture<'a, Result<OrchestratorV2DispatchResult, ThreadManagementFailure>> {
        let management: &thread_management_service::ThreadManagement = self;
        management.dispatch(command).boxed()
    }
}

/// `OrchestratorV2.getTurnItem`.
pub trait ThreadTurnItems: Send + Sync {
    fn get_turn_item<'a>(
        &'a self,
        thread_id: &'a str,
        item_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, OrchestratorError>>;
}

impl ThreadTurnItems for OrchestratorV2 {
    fn get_turn_item<'a>(
        &'a self,
        thread_id: &'a str,
        item_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, OrchestratorError>> {
        OrchestratorV2::get_turn_item(self, thread_id, item_id).boxed()
    }
}

pub type LiveProviderSession =
    ProviderSessionManagerV2Result<Option<Arc<dyn ProviderAdapterV2SessionRuntime>>>;

/// `ProviderSessionManagerV2.get`: a session that runs, without starting one.
pub trait LiveProviderSessions: Send + Sync {
    fn get(&self, provider_session_id: &str) -> BoxFuture<'static, LiveProviderSession>;
}

impl<T: ProviderSessionManagerV2Shape + ?Sized> LiveProviderSessions for T {
    fn get(&self, provider_session_id: &str) -> BoxFuture<'static, LiveProviderSession> {
        ProviderSessionManagerV2Shape::get(self, provider_session_id)
    }
}

/// `isTerminalRunStatus` of `ThreadManagementService.ts`.
pub fn is_terminal_run_status(status: &str) -> bool {
    matches!(
        status,
        "completed" | "failed" | "cancelled" | "interrupted" | "rolled_back"
    )
}

/// `latestActiveRun` of `ThreadManagementService.ts`.
pub fn latest_active_run(runs: &[Value]) -> Option<&Value> {
    runs.iter()
        .filter(|run| {
            matches!(
                run.get("status").and_then(Value::as_str),
                Some("preparing" | "starting" | "running" | "waiting")
            )
        })
        .max_by_key(|run| run.get("ordinal").and_then(Value::as_i64))
}

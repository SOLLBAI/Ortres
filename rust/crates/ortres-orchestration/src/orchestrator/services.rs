//! The services `makeOrchestrator` takes in.

use std::sync::Arc;

use futures::future::BoxFuture;
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2SessionRuntime;
use ortres_provider::provider_core::server_provider_continuation_requests::ProviderContinuationRequests;
use ortres_store::thread_attachment_ids::RenderItem;
use ortres_store::thread_pull_requests::ChangeRequestHosts;
use serde_json::Value;

use super::ids::OrchestratorIds;
use crate::context_handoff_service::ContextHandoffServiceV2;
use crate::event_sink::sql_context::SqlEventSink;
use crate::event_sink::write_effect::WriteCause;
use crate::provider_adapter_registry::ProviderAdapterRegistryV2;
use crate::provider_session_manager::{ProviderSessionClock, ProviderSessionManagerV2Shape};
use crate::run_execution_service::RunExecutionServerSettings;
use crate::run_output::OutputRejection;
use crate::runtime_policy::{ManagedRuntimeCeiling, RuntimePolicyV2};
use crate::sql_client::SqlClient;
use crate::thread_command_executor::ThreadCommandExecutor;
use crate::thread_find::ThreadFind;

/// A live provider session: its capabilities, and what it answers about its background work.
pub type LiveSession = Arc<dyn ProviderAdapterV2SessionRuntime>;

/// `ProviderSessionManagerV2`, the member the orchestrator uses.
pub trait LiveSessions: Send + Sync {
    fn get(
        &self,
        provider_session_id: &str,
    ) -> BoxFuture<'static, Result<Option<LiveSession>, WriteCause>>;
}

impl LiveSessions for Arc<dyn ProviderSessionManagerV2Shape> {
    fn get(
        &self,
        provider_session_id: &str,
    ) -> BoxFuture<'static, Result<Option<LiveSession>, WriteCause>> {
        let session = ProviderSessionManagerV2Shape::get(self.as_ref(), provider_session_id);
        Box::pin(async move { session.await.map_err(WriteCause::from) })
    }
}

/// `TaskFolderStore`, the member the orchestrator uses.
pub trait TaskFolders: Send + Sync {
    /// The `TaskFolder` that contains a worktree.
    fn find_containing<'a>(
        &'a self,
        worktree_path: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, WriteCause>>;
}

/// The schema half of `runOutput.ts`, which `effect/JsonSchema` does in Node.
pub trait OutputSchemas: Send + Sync {
    /// `compile`: whether the schema is a usable JSON Schema.
    fn compile(&self, schema: &Value) -> bool;
    /// `checkOutput`: the value in `json`, when it fits the schema.
    fn check_output(&self, schema: &Value, json: &str) -> Result<Value, OutputRejection>;
}

/// The attachment ids the rendered items of a thread show.
pub type RenderAttachmentIds = Arc<dyn Fn(&str, &[RenderItem]) -> Vec<String> + Send + Sync>;

#[derive(Clone)]
pub struct OrchestratorServices {
    /// The database that `event_sink` writes.
    pub sql: SqlClient,
    pub event_sink: Arc<SqlEventSink>,
    pub id_allocator: Arc<dyn OrchestratorIds>,
    pub thread_dispatch: Arc<ThreadCommandExecutor>,
    pub provider_adapters: Arc<dyn ProviderAdapterRegistryV2>,
    pub provider_sessions: Arc<dyn LiveSessions>,
    pub context_handoff_service: Arc<dyn ContextHandoffServiceV2>,
    pub runtime_policy: Arc<dyn RuntimePolicyV2>,
    pub server_settings: Arc<dyn RunExecutionServerSettings>,
    /// `serverSettings.managedPolicy`, which is fixed for the server's life.
    pub managed_policy: Option<ManagedRuntimeCeiling>,
    pub task_folder_store: Arc<dyn TaskFolders>,
    pub continuation_requests: ProviderContinuationRequests,
    pub output_schemas: Arc<dyn OutputSchemas>,
    pub change_request_hosts: Arc<dyn ChangeRequestHosts + Send + Sync>,
    pub clock: Arc<dyn ProviderSessionClock>,
    pub render_attachment_ids: RenderAttachmentIds,
    /// Its connection may be one that only reads.
    pub thread_find: ThreadFind,
    /// `process.cwd()`.
    pub cwd: String,
}

//! What `layerWithOptions` reads from its environment. Each trait holds the methods the manager
//! uses of the TypeScript service it names.

use std::collections::HashSet;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2SessionRuntime;
use ortres_provider::server_mcp_provider_sessions::McpProviderSessions;
use ortres_provider::server_mcp_session::McpProviderSessionConfig;
use ortres_shared::agent_scope::AgentScopeShape;
use serde_json::Value;

use crate::command_output_hub::CommandOutputHub;
use crate::event_sink::EventSinkWriteError;
use crate::event_sink::sql_context::SqlEventSink;
use crate::event_sink::write_effect::{
    ConditionalWriteResult, WriteIfUnchangedInput, WriteWithEffectsInput,
};
use crate::provider_adapter_registry::ProviderAdapterRegistryV2;
use crate::provider_commit_batch::BoxError;
use crate::provider_event_ingestor::ProviderEventIngestorV2Shape;
use crate::run_execution_service::RunExecutionServerSettings;
use crate::session_admission::HostMemory;
use crate::sql_client::{Clock, SqlClient};

type Written<'a, T> = BoxFuture<'a, Result<T, EventSinkWriteError>>;

/// `EventSinkV2`.
pub trait ProviderSessionEventSink: Send + Sync {
    fn write(&self, events: Vec<Value>) -> Written<'_, Vec<Value>>;
    fn write_with_effects(&self, input: WriteWithEffectsInput) -> Written<'_, Vec<Value>>;
    fn write_if_provider_thread_unchanged(
        &self,
        input: WriteIfUnchangedInput,
    ) -> Written<'_, ConditionalWriteResult>;
    fn write_if_turn_item_unchanged(
        &self,
        input: WriteIfUnchangedInput,
    ) -> Written<'_, ConditionalWriteResult>;
    fn write_if_subagent_unchanged(
        &self,
        input: WriteIfUnchangedInput,
    ) -> Written<'_, ConditionalWriteResult>;
}

impl ProviderSessionEventSink for SqlEventSink {
    fn write(&self, events: Vec<Value>) -> Written<'_, Vec<Value>> {
        Box::pin(SqlEventSink::write(
            self,
            WriteWithEffectsInput {
                events,
                ..WriteWithEffectsInput::default()
            },
        ))
    }

    fn write_with_effects(&self, input: WriteWithEffectsInput) -> Written<'_, Vec<Value>> {
        Box::pin(SqlEventSink::write_with_effects(self, input))
    }

    fn write_if_provider_thread_unchanged(
        &self,
        input: WriteIfUnchangedInput,
    ) -> Written<'_, ConditionalWriteResult> {
        Box::pin(SqlEventSink::write_if_provider_thread_unchanged(
            self, input,
        ))
    }

    fn write_if_turn_item_unchanged(
        &self,
        input: WriteIfUnchangedInput,
    ) -> Written<'_, ConditionalWriteResult> {
        Box::pin(SqlEventSink::write_if_turn_item_unchanged(self, input))
    }

    fn write_if_subagent_unchanged(
        &self,
        input: WriteIfUnchangedInput,
    ) -> Written<'_, ConditionalWriteResult> {
        Box::pin(SqlEventSink::write_if_subagent_unchanged(self, input))
    }
}

/// `FileSystem.stat`.
pub trait ProviderSessionFileSystem: Send + Sync {
    /// `stat(path).type === "Directory"`.
    fn is_directory(&self, path: &str) -> BoxFuture<'static, io::Result<bool>>;
}

/// The host's file system. A stat can hang on a network drive, so it runs on a blocking thread.
#[derive(Debug, Clone, Copy, Default)]
pub struct HostFileSystem;

impl ProviderSessionFileSystem for HostFileSystem {
    fn is_directory(&self, path: &str) -> BoxFuture<'static, io::Result<bool>> {
        let path = path.to_owned();
        Box::pin(async move {
            let stat = tokio::task::spawn_blocking(move || std::fs::metadata(path));
            Ok(stat.await.map_err(io::Error::other)??.is_dir())
        })
    }
}

/// `Clock` and `Effect.sleep`.
pub trait ProviderSessionClock: Send + Sync {
    /// In epoch milliseconds.
    fn now(&self) -> i64;
    fn sleep(&self, duration: Duration) -> BoxFuture<'static, ()>;
}

/// The runtime's timers, with the wall clock the other services share.
pub struct RuntimeClock(pub Clock);

impl ProviderSessionClock for RuntimeClock {
    fn now(&self) -> i64 {
        (self.0)()
    }

    fn sleep(&self, duration: Duration) -> BoxFuture<'static, ()> {
        Box::pin(tokio::time::sleep(duration))
    }
}

/// `McpSessionRegistry.PinnedInferenceServer`. `config` holds the server's API key, so this has no
/// `Debug`.
#[derive(Clone, PartialEq)]
pub struct PinnedInferenceServer {
    pub id: String,
    pub config: Value,
}

/// What `McpSessionRegistry.resolveInference` answers. `pinned` holds the server's API key, so this
/// has no `Debug`.
#[derive(Clone, PartialEq)]
pub struct InferenceCaller {
    pub server_id: String,
    pub pinned: Value,
}

/// What `McpSessionRegistry.resolve` answers of a thread's credential. A credential of an outside
/// client has no thread and resolves to `None`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedMcpCredential {
    pub thread_id: String,
    pub provider_instance_id: String,
    pub subagent: bool,
    /// `McpCapability` names.
    pub capabilities: HashSet<String>,
}

/// The input of `McpSessionRegistry.issue`.
#[derive(Clone)]
pub struct IssueMcpCredentialInput {
    pub thread_id: String,
    pub provider_instance_id: String,
    pub browser_tools_available: bool,
    /// `McpCapability` names.
    pub capabilities: HashSet<String>,
    pub subagent: bool,
    pub inference_server: Option<PinnedInferenceServer>,
}

/// `McpSessionRegistry`.
pub trait ProviderSessionMcpRegistry: Send + Sync {
    fn issue(&self, input: IssueMcpCredentialInput) -> BoxFuture<'_, McpProviderSessionConfig>;
    fn resolve<'a>(&'a self, raw_token: &'a str) -> BoxFuture<'a, Option<ResolvedMcpCredential>>;
    fn resolve_inference<'a>(
        &'a self,
        raw_token: &'a str,
    ) -> BoxFuture<'a, Option<InferenceCaller>>;
    fn revoke_provider_session<'a>(&'a self, provider_session_id: &'a str) -> BoxFuture<'a, ()>;
    fn revoke_thread<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, ()>;
}

/// `ProjectService`.
pub trait ProviderSessionProjects: Send + Sync {
    fn get_by_id<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, BoxError>>;
}

/// `TeamWorkspaceService`.
pub trait ProviderSessionTeams: Send + Sync {
    /// `get({ projectId })`, then whether `parseTeamDocument` reads a document from its state in
    /// which `memberForThread` finds the thread.
    fn is_member<'a>(
        &'a self,
        project_id: &'a str,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<bool, BoxError>>;
}

/// `HostResources`.
pub trait ProviderSessionHostResources: Send + Sync {
    fn read(&self) -> BoxFuture<'_, Result<HostMemory, BoxError>>;
}

/// What `ProviderAdapterV2.openSession` returns.
pub type OpenedSession = Result<Arc<dyn ProviderAdapterV2SessionRuntime>, ProviderAdapterV2Error>;

/// `ProviderInstallationGate`.
pub trait ProviderSessionInstallationGate: Send + Sync {
    /// Dropping the returned future drops `effect`.
    fn execute(
        &self,
        instance_id: &str,
        effect: BoxFuture<'static, OpenedSession>,
    ) -> BoxFuture<'static, OpenedSession>;
}

/// What `layerWithOptions` reads from its environment. The optional ones are its
/// `Effect.serviceOption`s.
#[derive(Clone)]
pub struct ProviderSessionManagerV2Services {
    pub registry: Arc<dyn ProviderAdapterRegistryV2>,
    pub file_system: Arc<dyn ProviderSessionFileSystem>,
    pub mcp_session_registry: Arc<dyn ProviderSessionMcpRegistry>,
    /// `InferenceServerRegistry.routesAlike`.
    pub routes_alike: fn(&Value, &Value) -> bool,
    pub mcp_sessions: McpProviderSessions,
    pub server_settings: Option<Arc<dyn RunExecutionServerSettings>>,
    pub project_service: Option<Arc<dyn ProviderSessionProjects>>,
    pub team_workspaces: Option<Arc<dyn ProviderSessionTeams>>,
    pub event_sink: Arc<dyn ProviderSessionEventSink>,
    pub command_output: Arc<CommandOutputHub>,
    pub provider_event_ingestor: Arc<dyn ProviderEventIngestorV2Shape>,
    /// `ProjectionStoreV2`.
    pub projection_store: SqlClient,
    pub agent_scope: Arc<dyn AgentScopeShape>,
    pub installation_gate: Arc<dyn ProviderSessionInstallationGate>,
    pub host_resources: Option<Arc<dyn ProviderSessionHostResources>>,
    pub clock: Arc<dyn ProviderSessionClock>,
}

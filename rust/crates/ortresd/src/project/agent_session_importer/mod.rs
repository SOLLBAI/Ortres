#![allow(dead_code)]

//! Port of `apps/server/src/project/AgentSessionImporter.ts`.

mod events;
pub mod inputs;
pub mod native_history;
pub mod recent_threads;
#[cfg(test)]
mod tests;

use std::error::Error;
use std::fmt;
use std::sync::Arc;

use ortres_orchestration::dispatch_mode_limit::RuntimeMode;
use ortres_orchestration::provider_adapter_registry::ProviderAdapterRegistryV2;
use ortres_orchestration::sql_client::{Clock, SqlClient};
use ortres_orchestration::thread_command_executor::ThreadCommandExecutor;

use super::project_service::ServerSettingsService;
use inputs::{
    AgentSessionScanError, AgentSessionScanner, ImportEventSink, ImportProjects, ImportThreads,
};

pub type BoxError = Box<dyn Error + Send + Sync>;

const IMPORT_EVENT_PREFIX: &str = "agent-session-import:v2";

/// `AgentSessionImportInput`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentSessionImportInput {
    pub project_id: String,
    pub expected_workspace_root: Option<String>,
}

/// `AgentSessionImportResult`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AgentSessionImportResult {
    pub imported_count: usize,
    pub skipped_count: usize,
}

/// What `importRecentAgentThreads` fails with.
#[derive(Debug)]
pub enum AgentSessionImportError {
    ProjectNotFound { project_id: String },
    ProjectChanged { project_id: String },
    Scan(AgentSessionScanError),
}

impl From<AgentSessionScanError> for AgentSessionImportError {
    fn from(error: AgentSessionScanError) -> Self {
        Self::Scan(error)
    }
}

impl fmt::Display for AgentSessionImportError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ProjectNotFound { project_id } => {
                write!(formatter, "Project '{project_id}' does not exist.")
            }
            Self::ProjectChanged { project_id } => write!(
                formatter,
                "Project '{project_id}' changed directories. Scan for projects again before importing history."
            ),
            Self::Scan(error) => error.fmt(formatter),
        }
    }
}

impl Error for AgentSessionImportError {}

/// What `importRecentAgentThreads` takes from the context of `make`.
pub struct AgentSessionImporter {
    pub scanner: Arc<dyn AgentSessionScanner>,
    pub threads: Arc<dyn ImportThreads>,
    pub projects: Arc<dyn ImportProjects>,
    pub event_sink: Arc<dyn ImportEventSink>,
    /// Holds `provider_session_runtime`; the database `event_sink` writes to.
    pub sql: SqlClient,
    pub settings: Arc<dyn ServerSettingsService>,
    /// `managedPolicy.limits.maxRuntimeMode`.
    pub ceiling: Option<RuntimeMode>,
}

/// What `importNativeHistory` takes from the context of `make`. An ACP import needs only this one.
pub struct NativeHistoryImporter {
    pub threads: Arc<dyn ImportThreads>,
    pub event_sink: Arc<dyn ImportEventSink>,
    pub registry: Arc<dyn ProviderAdapterRegistryV2>,
    pub thread_commands: Arc<ThreadCommandExecutor>,
    /// `Clock.currentTimeMillis`.
    pub now: Clock,
}

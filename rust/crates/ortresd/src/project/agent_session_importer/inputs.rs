//! The services the importer goes through.

use std::error::Error;
use std::fmt;
use std::sync::Arc;

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use ortres_orchestration::event_sink::EventSinkWriteError;
use ortres_orchestration::event_sink::sql_context::SqlEventSink;
use ortres_orchestration::event_sink::write_effect::WriteWithEffectsInput;
use ortres_orchestration::orchestrator::{OrchestratorError, OrchestratorV2};
use ortres_store::provider_session_runtime::AgentSessionImportSource;
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::Value;

use super::BoxError;

/// The role of a `HistoryMessage`. A transcript has no `Reasoning`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryRole {
    User,
    Assistant,
    Reasoning,
}

impl HistoryRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::Reasoning => "reasoning",
        }
    }
}

/// `HistoryMessage`, and `AgentSessionThreadMessage` of the scanner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryMessage {
    pub role: HistoryRole,
    pub text: String,
    /// What `DateTime.formatIso` writes.
    pub created_at: String,
}

/// `AgentSessionThread`. Its times are what `DateTime.formatIso` writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentSessionThread {
    /// `claudeAgent`, `codex` or `pi`.
    pub source: String,
    pub provider_instance_id: String,
    pub provider_session_id: String,
    pub title: String,
    pub model: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub messages: Vec<HistoryMessage>,
    pub omitted_message_count: usize,
}

/// The root's linked worktree a session ran in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionWorktree {
    pub path: String,
    pub branch: Option<String>,
}

/// `AgentSessionRecentThread`.
#[derive(Debug, Clone, PartialEq)]
pub enum AgentSessionRecentThread {
    Importable {
        thread: Box<AgentSessionThread>,
        source: AgentSessionImportSource,
        /// `None` when the session ran in the root.
        worktree: Option<SessionWorktree>,
    },
    AlreadyImported {
        source: AgentSessionImportSource,
    },
    Duplicate {
        source: AgentSessionImportSource,
    },
    Skipped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanOperation {
    ReadSettings,
    ReadProjects,
}

impl ScanOperation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadSettings => "read-settings",
            Self::ReadProjects => "read-projects",
        }
    }
}

#[derive(Debug)]
pub struct AgentSessionScanError {
    pub operation: ScanOperation,
    pub cause: BoxError,
}

impl fmt::Display for AgentSessionScanError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "Failed to scan agent sessions during {}.",
            self.operation.as_str()
        )
    }
}

impl Error for AgentSessionScanError {}

/// `AgentSessionScanner`.
pub trait AgentSessionScanner: Send + Sync {
    /// `recentThreads`.
    fn recent_threads(
        &self,
        workspace_root: String,
        completed_sources: Vec<AgentSessionImportSource>,
    ) -> BoxStream<'static, Result<AgentSessionRecentThread, AgentSessionScanError>>;
}

/// `ProjectService`.
pub trait ImportProjects: Send + Sync {
    /// `getById`, with the project as JSON.
    fn get_by_id<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, BoxError>>;
}

/// `OrchestratorV2`.
pub trait ImportThreads: Send + Sync {
    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
    ) -> BoxFuture<'a, Result<ThreadRecords, OrchestratorError>>;
}

impl ImportThreads for Arc<OrchestratorV2> {
    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
    ) -> BoxFuture<'a, Result<ThreadRecords, OrchestratorError>> {
        let filter = ProjectionRecordFilter::default();
        Box::pin(OrchestratorV2::get_thread_records(
            self, thread_id, fields, filter,
        ))
    }
}

/// `EventSinkV2`.
pub trait ImportEventSink: Send + Sync {
    /// `write`: the events it stored, none when another thread owns the native session.
    fn write(
        &self,
        input: WriteWithEffectsInput,
    ) -> BoxFuture<'_, Result<Vec<Value>, EventSinkWriteError>>;
}

impl ImportEventSink for SqlEventSink {
    fn write(
        &self,
        input: WriteWithEffectsInput,
    ) -> BoxFuture<'_, Result<Vec<Value>, EventSinkWriteError>> {
        Box::pin(SqlEventSink::write(self, input))
    }
}

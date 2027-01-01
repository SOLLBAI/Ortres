//! `importRecentAgentThreads`.

use std::collections::HashSet;
use std::error::Error;
use std::fmt;

use futures::StreamExt;
use ortres_orchestration::dispatch_mode_limit::{RuntimeMode, is_runtime_mode_above};
use ortres_orchestration::event_sink::EventSinkWriteError;
use ortres_orchestration::event_sink::write_effect::{
    NativeThreadRef, UnlessNativeThreadOwned, WriteWithEffectsInput,
};
use ortres_orchestration::orchestrator::OrchestratorError;
use ortres_paths::normalize_project_path_for_comparison;
use ortres_provider::provider_core::server_id_allocator::{allocate, derive};
use ortres_shared::js_text::js_trim;
use ortres_shared::project_settings::resolve_project_settings;
use ortres_shared::server_settings::{DEFAULT_MODEL, default_model_by_provider};
use ortres_store::control_reads::ControlReadError;
use ortres_store::errors::describe_sql_cause;
use ortres_store::provider_session_runtime::{
    self, AgentSessionImportSource, OnConflict, ProviderSessionRuntime,
    ProviderSessionRuntimeUpsertOptions, RecordImportedTranscriptInput,
};
use ortres_store::thread_records::ProjectionRecordField;
use serde_json::{Value, json};

use super::events::ImportedThread;
use super::inputs::{
    AgentSessionRecentThread, AgentSessionScanError, AgentSessionThread, HistoryMessage,
    ScanOperation, SessionWorktree,
};
use super::{
    AgentSessionImportError, AgentSessionImportInput, AgentSessionImportResult,
    AgentSessionImporter, BoxError,
};
use crate::provider::codex_managed_token_broker::is_provider_instance_id;
use crate::storage_cleanup::DELETED_THREAD_TITLE;
use crate::storage_cleanup::records::purge_deleted_thread_content_for;

const RUNTIME_MODES: [RuntimeMode; 4] = [
    RuntimeMode::ApprovalRequired,
    RuntimeMode::AutoAcceptEdits,
    RuntimeMode::Auto,
    RuntimeMode::FullAccess,
];

/// `CLAUDE_SESSION_ID_PATTERN`.
fn is_claude_session_id(id: &str) -> bool {
    let groups: Vec<&[u8]> = id.split('-').map(str::as_bytes).collect();
    let hex = groups
        .iter()
        .all(|group| group.iter().all(u8::is_ascii_hexdigit));
    let [first, second, version, variant, last] = groups[..] else {
        return false;
    };
    hex && (first.len(), second.len(), last.len()) == (8, 4, 12)
        && matches!(version, [b'1'..=b'8', _, _, _])
        && matches!(variant, [b'8' | b'9' | b'a' | b'b' | b'A' | b'B', _, _, _])
}

/// Why one session is skipped.
#[derive(Debug)]
enum SessionImportError {
    Unresumable {
        source: String,
        provider_session_id: String,
    },
    ProjectConflict {
        thread_id: String,
        expected_project_id: String,
        actual_project_id: String,
    },
    ThreadModified {
        thread_id: String,
    },
}

impl fmt::Display for SessionImportError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unresumable {
                source,
                provider_session_id,
            } => write!(
                formatter,
                "Session '{provider_session_id}' from '{source}' cannot be resumed."
            ),
            Self::ProjectConflict {
                thread_id,
                expected_project_id,
                actual_project_id,
            } => write!(
                formatter,
                "Imported thread '{thread_id}' belongs to project '{actual_project_id}', not '{expected_project_id}'."
            ),
            Self::ThreadModified { thread_id } => write!(
                formatter,
                "Imported thread '{thread_id}' already contains non-imported activity."
            ),
        }
    }
}

impl Error for SessionImportError {}

/// What became of an importable session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Import {
    Added,
    /// The thread already held exactly these messages.
    Recorded,
    /// Another thread owns the native session.
    Owned,
    /// The transcript changed after its import.
    Changed,
}

/// `decodeImportedTranscriptPayload(payload).importedTranscripts`; `None` for a payload that does
/// not decode.
pub fn decode_imported_transcript_payload(
    payload: &Value,
) -> Option<Vec<AgentSessionImportSource>> {
    let payload = payload.as_object()?;
    if payload.get("cwd").is_some_and(|cwd| !cwd.is_string()) {
        return None;
    }
    let Some(sources) = payload.get("importedTranscripts") else {
        return Some(Vec::new());
    };
    sources
        .as_array()?
        .iter()
        .map(decode_import_source)
        .collect()
}

fn decode_import_source(value: &Value) -> Option<AgentSessionImportSource> {
    let nullable = ["mtimeMs", "inode", "birthtimeMs"];
    if !nullable.iter().all(|key| value.get(key).is_some()) {
        return None;
    }
    let mut source: AgentSessionImportSource = serde_json::from_value(value.clone()).ok()?;
    for text in [
        &mut source.provider_instance_id,
        &mut source.provider_session_id,
        &mut source.file_path,
    ] {
        *text = js_trim(text).to_owned();
    }
    let decodes = matches!(source.provider.as_str(), "claudeAgent" | "codex" | "pi")
        && is_provider_instance_id(&source.provider_instance_id)
        && !source.provider_session_id.is_empty()
        && !source.file_path.is_empty()
        && matches!(
            source.inode,
            None | Some(Value::String(_) | Value::Number(_))
        );
    decodes.then_some(source)
}

fn scan_error<E: Into<BoxError>>(operation: ScanOperation) -> impl Fn(E) -> AgentSessionScanError {
    move |cause| AgentSessionScanError {
        operation,
        cause: cause.into(),
    }
}

/// What SQLite said under a failed write, which itself only counts its events. The rest of the cause
/// stays out of the log: it can quote a message.
pub(super) fn failed_statement(cause: &BoxError) -> Option<String> {
    let write = cause.downcast_ref::<EventSinkWriteError>()?;
    describe_sql_cause(write.cause.as_ref()?)
}

fn is_missing_thread(error: &OrchestratorError) -> bool {
    let cause = error
        .cause()
        .and_then(|cause| cause.downcast_ref::<ControlReadError>());
    matches!(cause, Some(ControlReadError::ThreadNotFound(_)))
}

fn holds_exactly(stored: &[Value], messages: &[HistoryMessage]) -> bool {
    stored.len() == messages.len()
        && stored.iter().zip(messages).all(|(stored, message)| {
            stored["role"] == message.role.as_str() && stored["text"] == message.text.as_str()
        })
}

/// One importable session on its way into a project.
struct Session<'a> {
    project_id: &'a str,
    workspace_root: &'a str,
    runtime_mode: RuntimeMode,
    thread_id: &'a str,
    thread: &'a AgentSessionThread,
    source: &'a AgentSessionImportSource,
    worktree: Option<&'a SessionWorktree>,
}

impl Session<'_> {
    /// Pi resumes by session file path; its session UUID only names the thread.
    fn native_thread_id(&self) -> &str {
        if self.thread.source == "pi" {
            &self.source.file_path
        } else {
            &self.thread.provider_session_id
        }
    }

    fn runtime(&self) -> ProviderSessionRuntime {
        let thread = self.thread;
        let cwd = self.worktree.map_or(self.workspace_root, |tree| &tree.path);
        ProviderSessionRuntime {
            thread_id: self.thread_id.to_owned(),
            provider_name: thread.source.clone(),
            provider_instance_id: Some(thread.provider_instance_id.clone()),
            adapter_key: thread.source.clone(),
            runtime_mode: self.runtime_mode.as_str().to_owned(),
            status: "stopped".to_owned(),
            last_seen_at: thread.updated_at.clone(),
            resume_cursor: Some(if thread.source == "claudeAgent" {
                json!({ "threadId": self.thread_id, "resume": thread.provider_session_id })
            } else {
                json!({ "threadId": self.native_thread_id() })
            }),
            runtime_payload: Some(json!({ "cwd": cwd })),
        }
    }
}

/// The root of the project, which has to be there and where the client expects it.
pub fn check_project<'a>(
    project: Option<&'a Value>,
    input: &AgentSessionImportInput,
) -> Result<&'a str, AgentSessionImportError> {
    let project_id = || input.project_id.clone();
    let project = project.ok_or_else(|| AgentSessionImportError::ProjectNotFound {
        project_id: project_id(),
    })?;
    let workspace_root = project["workspaceRoot"].as_str().unwrap_or_default();
    if let Some(expected) = &input.expected_workspace_root
        && normalize_project_path_for_comparison(workspace_root)
            != normalize_project_path_for_comparison(expected)
    {
        return Err(AgentSessionImportError::ProjectChanged {
            project_id: project_id(),
        });
    }
    Ok(workspace_root)
}

impl AgentSessionImporter {
    /// `importRecentAgentThreads`: imports what the scanner finds for the project. A session that
    /// cannot be imported is logged and counted as skipped.
    pub async fn import_recent_agent_threads(
        &self,
        input: &AgentSessionImportInput,
    ) -> Result<AgentSessionImportResult, AgentSessionImportError> {
        let project_id = input.project_id.as_str();
        let project = self.projects.get_by_id(project_id).await;
        let project = project.map_err(scan_error(ScanOperation::ReadProjects))?;
        let workspace_root = check_project(project.as_ref(), input)?;
        let runtime_mode = self.imported_runtime_mode(project_id).await?;
        let completed_sources = self.completed_sources(project_id).await?;

        let mut outcomes = self
            .scanner
            .recent_threads(workspace_root.to_owned(), completed_sources);
        let mut imported_thread_ids = HashSet::new();
        let mut result = AgentSessionImportResult::default();
        while let Some(outcome) = outcomes.next().await {
            let (thread, source, worktree) = match outcome? {
                AgentSessionRecentThread::Skipped => {
                    result.skipped_count += 1;
                    continue;
                }
                AgentSessionRecentThread::AlreadyImported { source } => {
                    imported_thread_ids.insert(import_thread_id(&source));
                    continue;
                }
                AgentSessionRecentThread::Duplicate { source } => {
                    let thread_id = import_thread_id(&source);
                    if imported_thread_ids.contains(&thread_id) {
                        // The next scan offers a transcript again that could not be recorded.
                        let _ = self.record_imported_transcript(&thread_id, &source).await;
                    }
                    continue;
                }
                AgentSessionRecentThread::Importable {
                    thread,
                    source,
                    worktree,
                } => (thread, source, worktree),
            };
            let thread_id = import_thread_id(&source);
            let session = Session {
                project_id,
                workspace_root,
                runtime_mode,
                thread_id: &thread_id,
                thread: &thread,
                source: &source,
                worktree: worktree.as_ref(),
            };
            match self.import_session(&session).await {
                Ok(Import::Added) => {
                    imported_thread_ids.insert(thread_id);
                    result.imported_count += 1;
                }
                Ok(Import::Recorded) => {
                    imported_thread_ids.insert(thread_id);
                }
                Ok(Import::Owned) => {}
                Ok(Import::Changed) => result.skipped_count += 1,
                Err(cause) => {
                    tracing::warn!(
                        provider = thread.source,
                        session_id = thread.provider_session_id,
                        cause = %cause,
                        detail = failed_statement(&cause),
                        "Could not import an agent session"
                    );
                    result.skipped_count += 1;
                }
            }
        }
        Ok(result)
    }

    /// Imports run in full access, except under a policy ceiling: then in the project's default,
    /// which the policy keeps under it, so imported threads never sit above the ceiling.
    async fn imported_runtime_mode(
        &self,
        project_id: &str,
    ) -> Result<RuntimeMode, AgentSessionScanError> {
        let Some(ceiling) = self.ceiling else {
            return Ok(RuntimeMode::FullAccess);
        };
        let settings = self.settings.get_settings().await;
        let settings = settings
            .map_err(|cause| cause.to_string())
            .map_err(scan_error(ScanOperation::ReadSettings))?;
        let Value::Object(settings) = settings else {
            return Ok(ceiling);
        };
        // The project's own legacy fields do not name a runtime mode.
        let resolved = resolve_project_settings(&settings, Some(project_id), None, None).settings;
        let mode = resolved.get("defaultRuntimeMode").and_then(Value::as_str);
        let mode = RUNTIME_MODES
            .into_iter()
            .find(|known| Some(known.as_str()) == mode)
            .unwrap_or(RuntimeMode::FullAccess);
        Ok(if is_runtime_mode_above(mode, Some(ceiling)) {
            ceiling
        } else {
            mode
        })
    }

    /// The transcripts the project's threads hold already. The thread's project owns its
    /// transcripts: a linked worktree import records the worktree as cwd.
    async fn completed_sources(
        &self,
        project_id: &str,
    ) -> Result<Vec<AgentSessionImportSource>, AgentSessionScanError> {
        let runtimes = self.sql.read(|connection| {
            provider_session_runtime::make(connection).list(false, |skipped| {
                tracing::warn!(
                    thread_id = skipped.thread_id,
                    error = skipped.error,
                    "provider.session.runtime.row-skipped"
                );
            })
        });
        let runtimes = runtimes.await;
        let mut completed = Vec::new();
        for runtime in runtimes.map_err(scan_error(ScanOperation::ReadProjects))? {
            let payload = runtime.runtime_payload.as_ref();
            let Some(imported) = payload
                .and_then(decode_imported_transcript_payload)
                .filter(|imported| !imported.is_empty())
            else {
                continue;
            };
            match self
                .threads
                .get_thread_records(&runtime.thread_id, &[])
                .await
            {
                Ok(records)
                    if records.thread["projectId"] == project_id
                        && records.thread["deletedAt"].is_null() =>
                {
                    completed.extend(imported);
                }
                Ok(_) => {}
                Err(error) if is_missing_thread(&error) => {}
                Err(error) => return Err(scan_error(ScanOperation::ReadProjects)(error)),
            }
        }
        Ok(completed)
    }

    async fn import_session(&self, session: &Session<'_>) -> Result<Import, BoxError> {
        let Session {
            thread_id, thread, ..
        } = *session;
        if thread.source == "claudeAgent" && !is_claude_session_id(&thread.provider_session_id) {
            return Err(Box::new(SessionImportError::Unresumable {
                source: thread.source.clone(),
                provider_session_id: thread.provider_session_id.clone(),
            }));
        }
        let fields = [ProjectionRecordField::Messages];
        let existing = self
            .threads
            .get_thread_records(thread_id, &fields)
            .await
            .ok();
        if let Some(existing) = &existing {
            let actual_project_id = existing.thread["projectId"].as_str().unwrap_or_default();
            if actual_project_id != session.project_id {
                return Err(Box::new(SessionImportError::ProjectConflict {
                    thread_id: thread_id.to_owned(),
                    expected_project_id: session.project_id.to_owned(),
                    actual_project_id: actual_project_id.to_owned(),
                }));
            }
            if existing.thread["historyOrigin"] != "v1_import" {
                return Err(Box::new(SessionImportError::ThreadModified {
                    thread_id: thread_id.to_owned(),
                }));
            }
            if existing.thread["deletedAt"].is_null() {
                // A transcript can change after the import, so record it only when the thread
                // already holds exactly its messages.
                if !holds_exactly(&existing.messages, &thread.messages) {
                    return Ok(Import::Changed);
                }
                self.persist(session).await?;
                return Ok(Import::Recorded);
            }
            if self.has_pending_teardown(thread_id).await? {
                return Ok(Import::Changed);
            }
            purge_deleted_thread_content_for(&self.sql, thread_id)
                .await
                .map_err(|error| std::io::Error::other(error.to_string()))?;
            let kept = self.threads.get_thread_records(thread_id, &fields).await?;
            if kept.thread["deletedAt"].is_null() || kept.thread["title"] != DELETED_THREAD_TITLE {
                return Ok(Import::Changed);
            }
        }

        let native_thread_id = session.native_thread_id();
        let provider_thread_id = derive::provider_thread(
            &thread.source,
            Some(&thread.provider_instance_id),
            native_thread_id,
        );
        let default_model = || default_model_by_provider(&thread.source).unwrap_or(DEFAULT_MODEL);
        let mut events = ImportedThread {
            thread_id,
            project_id: session.project_id,
            provider_thread_id: &provider_thread_id,
            native_thread_id,
            model: thread.model.as_deref().unwrap_or_else(default_model),
            runtime_mode: session.runtime_mode.as_str(),
            thread,
            worktree: session.worktree,
        }
        .events();
        if existing.is_some() {
            for event in &mut events {
                event["id"] = json!(allocate::event(allocate::EventInput {
                    thread_id: Some(thread_id),
                    ..allocate::EventInput::default()
                }));
            }
        }
        let write = self.event_sink.write(WriteWithEffectsInput {
            unless_native_thread_owned: Some(UnlessNativeThreadOwned {
                driver: thread.source.clone(),
                provider_instance_id: thread.provider_instance_id.clone(),
                app_thread_id: Some(thread_id.to_owned()),
                native_thread_ref: Some(NativeThreadRef {
                    native_id: Some(native_thread_id.to_owned()),
                }),
            }),
            events,
            ..WriteWithEffectsInput::default()
        });
        if write.await?.is_empty() {
            return Ok(Import::Owned);
        }
        self.persist(session).await?;
        Ok(Import::Added)
    }

    async fn has_pending_teardown(&self, thread_id: &str) -> Result<bool, BoxError> {
        let pending = self
            .sql
            .read(|connection| {
                connection.query_row(
                    "SELECT EXISTS (
                       SELECT 1 FROM orchestration_v2_effect_outbox
                       WHERE thread_id = ?1 AND status IN ('pending', 'running')
                     )",
                    [thread_id],
                    |row| row.get::<_, bool>(0),
                )
            })
            .await?;
        Ok(pending)
    }

    /// Lets the thread resume the session, then records its transcript as imported.
    async fn persist(&self, session: &Session<'_>) -> Result<(), BoxError> {
        let runtime = session.runtime();
        let options = ProviderSessionRuntimeUpsertOptions {
            on_conflict: OnConflict::Ignore,
        };
        self.sql
            .run(|connection| provider_session_runtime::make(connection).upsert(&runtime, options))
            .await?;
        self.record_imported_transcript(session.thread_id, session.source)
            .await
    }

    async fn record_imported_transcript(
        &self,
        thread_id: &str,
        source: &AgentSessionImportSource,
    ) -> Result<(), BoxError> {
        let input = RecordImportedTranscriptInput {
            thread_id: thread_id.to_owned(),
            source: source.clone(),
        };
        self.sql
            .run(|connection| {
                provider_session_runtime::make(connection).record_imported_transcript(&input)
            })
            .await
    }
}

fn import_thread_id(source: &AgentSessionImportSource) -> String {
    format!(
        "import:{}:{}",
        source.provider_instance_id, source.provider_session_id
    )
}

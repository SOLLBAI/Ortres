//! The importer on the project service's database, with its scanner and projects faked.

use std::sync::{Arc, Mutex};

use ortres_orchestration::dispatch_mode_limit::RuntimeMode;
use ortres_orchestration::event_sink::write_effect::WriteWithEffectsInput;
use ortres_orchestration::provider_adapter_registry::ProviderAdapterRegistryV2;
use ortres_orchestration::sql_client::SqlClient;
use ortres_orchestration::thread_command_executor::{self, ThreadCommandExecutor};
use ortres_provider::provider_core::server_id_allocator::derive;
use ortres_store::control_reads::{ControlReadError, single_records};
use ortres_store::payload_scalars::iso_millis;
use ortres_store::provider_session_runtime::{
    self, AgentSessionImportSource, GetProviderSessionRuntimeInput, ProviderSessionRuntime,
};
use ortres_store::thread_records::records::{ThreadRecords, get_thread_records};
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::{Value, json};

use super::super::inputs::{
    AgentSessionRecentThread, AgentSessionThread, HistoryMessage, HistoryRole, SessionWorktree,
};
use super::super::{
    AgentSessionImportError, AgentSessionImportInput, AgentSessionImportResult,
    AgentSessionImporter, NativeHistoryImporter,
};
use super::fakes::{FakeScanner, Gate, NoAdapters, Projects, Sink, Threads};
use crate::project::project_service::ServerSettingsService;
use crate::project::project_service::test_fixture::Fixture;

pub const PROJECT_ID: &str = "agent-session-import-project";
pub const ROOT: &str = "/workspace/project";
pub const TIMESTAMP: &str = "2026-09-01T10:00:00.000Z";

/// An instance and its model.
pub type Selection = (&'static str, &'static str);
pub const CODEX: Selection = ("codex", "gpt-6-luna");
pub const CLAUDE: Selection = ("claudeAgent", "claude-sonnet-4-6");
pub const PI: Selection = ("pi", "default");

/// An `Importable` outcome a test can still change.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub source: AgentSessionImportSource,
    pub thread: AgentSessionThread,
    pub worktree: Option<SessionWorktree>,
}

impl Candidate {
    pub fn importable(&self) -> AgentSessionRecentThread {
        AgentSessionRecentThread::Importable {
            thread: Box::new(self.thread.clone()),
            source: self.source.clone(),
            worktree: self.worktree.clone(),
        }
    }
}

pub fn message(role: HistoryRole, text: &str) -> HistoryMessage {
    HistoryMessage {
        role,
        text: text.to_owned(),
        created_at: TIMESTAMP.to_owned(),
    }
}

pub fn candidate((instance, model): Selection, session_id: &str, provider: &str) -> Candidate {
    Candidate {
        source: AgentSessionImportSource {
            provider: provider.to_owned(),
            provider_instance_id: instance.to_owned(),
            provider_session_id: session_id.to_owned(),
            file_path: format!("/tmp/{instance}/{session_id}.jsonl"),
            size: 100,
            mtime_ms: Some(2.0),
            device: 3.0,
            inode: Some(json!(4)),
            birthtime_ms: Some(1.0),
        },
        thread: AgentSessionThread {
            source: provider.to_owned(),
            provider_instance_id: instance.to_owned(),
            provider_session_id: session_id.to_owned(),
            title: "Imported thread".to_owned(),
            model: Some(model.to_owned()),
            created_at: TIMESTAMP.to_owned(),
            updated_at: TIMESTAMP.to_owned(),
            messages: vec![
                message(HistoryRole::User, "Fix it"),
                message(HistoryRole::Assistant, "Fixed"),
            ],
            omitted_message_count: 0,
        },
        worktree: None,
    }
}

/// Pi threads are owned by their session file path, not the session UUID.
pub fn native_id(candidate: &Candidate) -> &str {
    if candidate.source.provider == "pi" {
        &candidate.source.file_path
    } else {
        &candidate.source.provider_session_id
    }
}

pub fn import_id(candidate: &Candidate) -> String {
    format!(
        "import:{}:{}",
        candidate.source.provider_instance_id, candidate.source.provider_session_id
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lifecycle {
    Active,
    Archived,
    Deleted,
}

/// A thread that already owns the candidate's native session.
pub async fn seed_owner(fixture: &Fixture, source: &Candidate, lifecycle: Lifecycle) -> String {
    let instance = &source.source.provider_instance_id;
    let session = &source.source.provider_session_id;
    let driver = &source.source.provider;
    let native = native_id(source);
    let thread_id = format!("owner:{instance}:{session}");
    let provider_thread_id = derive::provider_thread(driver, None, native);
    let at = |held: bool| {
        if held { json!(TIMESTAMP) } else { Value::Null }
    };
    let thread = json!({
        "createdBy": "user",
        "creationSource": "web",
        "id": thread_id,
        "projectId": PROJECT_ID,
        "title": "Native thread",
        "providerInstanceId": instance,
        "modelSelection": { "instanceId": instance, "model": source.thread.model },
        "runtimeMode": "full-access",
        "interactionMode": "default",
        "branch": null,
        "worktreePath": null,
        "activeProviderThreadId": provider_thread_id,
        "lineage": {
            "parentThreadId": null,
            "relationshipToParent": null,
            "rootThreadId": thread_id,
        },
        "forkedFrom": null,
        "createdAt": TIMESTAMP,
        "updatedAt": TIMESTAMP,
        "archivedAt": at(lifecycle == Lifecycle::Archived),
        "deletedAt": at(lifecycle == Lifecycle::Deleted),
        "settledOverride": null,
        "settledAt": null,
        "lastVisitedAt": null,
    });
    let provider_thread = json!({
        "id": provider_thread_id,
        "driver": driver,
        "providerInstanceId": instance,
        "providerSessionId": null,
        "appThreadId": thread_id,
        "ownerNodeId": null,
        "nativeThreadRef": { "driver": driver, "nativeId": native, "strength": "strong" },
        "nativeConversationHeadRef": null,
        "status": "idle",
        "firstRunOrdinal": 1,
        "lastRunOrdinal": 1,
        "handoffIds": [],
        "forkedFrom": null,
        "pendingBackgroundTasks": [],
        "createdAt": TIMESTAMP,
        "updatedAt": TIMESTAMP,
    });
    write(
        fixture,
        vec![
            event(&thread_id, "created", "thread.created", thread),
            event(
                &thread_id,
                "provider",
                "provider-thread.updated",
                provider_thread,
            ),
        ],
    )
    .await;
    thread_id
}

pub fn event(thread_id: &str, suffix: &str, event_type: &str, payload: Value) -> Value {
    json!({
        "id": format!("{thread_id}:{suffix}"),
        "type": event_type,
        "threadId": thread_id,
        "occurredAt": TIMESTAMP,
        "payload": payload,
    })
}

pub async fn write(fixture: &Fixture, events: Vec<Value>) {
    fixture
        .sink
        .write(WriteWithEffectsInput {
            events,
            ..Default::default()
        })
        .await
        .unwrap();
}

pub async fn read_records(
    sql: &SqlClient,
    thread_id: &str,
    fields: &[ProjectionRecordField],
) -> Result<ThreadRecords, ControlReadError> {
    sql.run(|connection| {
        get_thread_records(
            connection,
            thread_id,
            fields,
            &ProjectionRecordFilter::default(),
        )
    })
    .await
}

pub async fn records(
    fixture: &Fixture,
    thread_id: &str,
    fields: &[ProjectionRecordField],
) -> ThreadRecords {
    read_records(&fixture.deps.sql, thread_id, fields)
        .await
        .unwrap()
}

pub async fn message_texts(fixture: &Fixture, thread_id: &str) -> Vec<String> {
    let records = records(fixture, thread_id, &[ProjectionRecordField::Messages]).await;
    (records.messages.iter())
        .map(|message| message["text"].as_str().unwrap().to_owned())
        .collect()
}

pub async fn thread(fixture: &Fixture, thread_id: &str) -> Result<Value, ControlReadError> {
    fixture
        .deps
        .sql
        .run(|connection| single_records::get_thread(connection, thread_id))
        .await
}

pub async fn assert_no_thread(fixture: &Fixture, thread_id: &str) {
    let found = thread(fixture, thread_id).await;
    assert!(
        matches!(found, Err(ControlReadError::ThreadNotFound(_))),
        "{found:?}"
    );
}

pub async fn events(fixture: &Fixture, thread_id: &str) -> Vec<Vec<Value>> {
    fixture
        .rows(&format!(
            "SELECT sequence, event_id, event_type, payload_json FROM orchestration_events
             WHERE stream_id = '{thread_id}' ORDER BY sequence"
        ))
        .await
}

pub async fn runtime(fixture: &Fixture, thread_id: &str) -> Option<ProviderSessionRuntime> {
    let input = GetProviderSessionRuntimeInput {
        thread_id: thread_id.to_owned(),
    };
    fixture
        .deps
        .sql
        .run(|connection| provider_session_runtime::make(connection).get_by_thread_id(&input))
        .await
        .unwrap()
}

pub async fn runtimes(fixture: &Fixture) -> Vec<ProviderSessionRuntime> {
    fixture
        .deps
        .sql
        .run(|connection| provider_session_runtime::make(connection).list(false, |_| {}))
        .await
        .unwrap()
}

pub struct Parts {
    pub scanner: Arc<FakeScanner>,
    pub gate: Option<Arc<Gate>>,
    pub registry: Arc<dyn ProviderAdapterRegistryV2>,
    pub thread_commands: Arc<ThreadCommandExecutor>,
    pub ceiling: Option<RuntimeMode>,
    pub project_root: Option<String>,
}

impl Parts {
    pub fn new(outcomes: Vec<AgentSessionRecentThread>) -> Self {
        Self {
            scanner: FakeScanner::of(outcomes),
            gate: None,
            registry: Arc::new(NoAdapters),
            thread_commands: Arc::new(thread_command_executor::layer()),
            ceiling: None,
            project_root: Some(ROOT.to_owned()),
        }
    }
}

pub struct Import {
    pub importer: Arc<AgentSessionImporter>,
    pub history: Arc<NativeHistoryImporter>,
    published: Arc<Mutex<Vec<Value>>>,
}

impl Import {
    pub fn new(fixture: &Fixture, parts: Parts) -> Self {
        let published = Arc::new(Mutex::new(Vec::new()));
        let millis = iso_millis(TIMESTAMP).unwrap();
        let threads = Arc::new(Threads(fixture.deps.sql.clone()));
        let event_sink = Arc::new(Sink {
            sink: Arc::clone(&fixture.sink),
            gate: parts.gate,
            published: Arc::clone(&published),
        });
        let history = NativeHistoryImporter {
            threads: threads.clone(),
            event_sink: event_sink.clone(),
            registry: parts.registry,
            thread_commands: parts.thread_commands,
            now: Arc::new(move || millis),
        };
        let importer = AgentSessionImporter {
            scanner: parts.scanner,
            threads,
            projects: Arc::new(Projects(parts.project_root)),
            event_sink,
            sql: fixture.deps.sql.clone(),
            settings: Arc::clone(&fixture.settings) as Arc<dyn ServerSettingsService>,
            ceiling: parts.ceiling,
        };
        Self {
            importer: Arc::new(importer),
            history: Arc::new(history),
            published,
        }
    }

    pub fn of(fixture: &Fixture, outcomes: Vec<AgentSessionRecentThread>) -> Self {
        Self::new(fixture, Parts::new(outcomes))
    }

    pub async fn run(&self) -> Result<AgentSessionImportResult, AgentSessionImportError> {
        self.importer
            .import_recent_agent_threads(&AgentSessionImportInput {
                project_id: PROJECT_ID.to_owned(),
                expected_workspace_root: None,
            })
            .await
    }

    pub async fn imported(&self) -> AgentSessionImportResult {
        self.run().await.unwrap()
    }

    pub fn published(&self) -> Vec<Value> {
        self.published.lock().unwrap().clone()
    }
}

pub fn counts(imported_count: usize, skipped_count: usize) -> AgentSessionImportResult {
    AgentSessionImportResult {
        imported_count,
        skipped_count,
    }
}

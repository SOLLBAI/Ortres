//! What stands in for the services the importer goes through.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use futures::stream::{self, BoxStream, StreamExt};
use ortres_orchestration::event_sink::EventSinkWriteError;
use ortres_orchestration::event_sink::sql_context::SqlEventSink;
use ortres_orchestration::event_sink::write_effect::WriteWithEffectsInput;
use ortres_orchestration::orchestrator::OrchestratorError;
use ortres_orchestration::provider_adapter_registry::{
    ProviderAdapterRegistryV2, ProviderAdapterRegistryV2Error,
};
use ortres_orchestration::sql_client::SqlClient;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::{
    ProviderAdapterV2EnsureThreadInput, ProviderAdapterV2InterruptInput,
    ProviderAdapterV2OpenSessionInput, ProviderAdapterV2RuntimeRequestResponseInput,
    ProviderAdapterV2SteerInput, ProviderAdapterV2TurnInput,
};
use ortres_provider::provider_core::server_provider_adapter::*;
use ortres_store::provider_session_runtime::AgentSessionImportSource;
use ortres_store::thread_records::ProjectionRecordField;
use ortres_store::thread_records::records::ThreadRecords;
use serde_json::{Value, json};
use tokio::sync::{Notify, watch};

use super::super::BoxError;
use super::super::inputs::{
    AgentSessionRecentThread, AgentSessionScanError, AgentSessionScanner, ImportEventSink,
    ImportProjects, ImportThreads,
};
use super::fixture::{TIMESTAMP, read_records};

type Scan = Box<dyn Fn(&[AgentSessionImportSource]) -> Vec<AgentSessionRecentThread> + Send + Sync>;

pub struct FakeScanner {
    scan: Scan,
    pub completed: Mutex<Vec<Vec<AgentSessionImportSource>>>,
}

impl FakeScanner {
    pub fn new(
        scan: impl Fn(&[AgentSessionImportSource]) -> Vec<AgentSessionRecentThread>
        + Send
        + Sync
        + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            scan: Box::new(scan),
            completed: Mutex::default(),
        })
    }

    pub fn of(outcomes: Vec<AgentSessionRecentThread>) -> Arc<Self> {
        Self::new(move |_| outcomes.clone())
    }
}

impl AgentSessionScanner for FakeScanner {
    fn recent_threads(
        &self,
        _workspace_root: String,
        completed_sources: Vec<AgentSessionImportSource>,
    ) -> BoxStream<'static, Result<AgentSessionRecentThread, AgentSessionScanError>> {
        let outcomes = (self.scan)(&completed_sources);
        self.completed.lock().unwrap().push(completed_sources);
        stream::iter(outcomes.into_iter().map(Ok)).boxed()
    }
}

pub struct Threads(pub SqlClient);

impl ImportThreads for Threads {
    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
    ) -> BoxFuture<'a, Result<ThreadRecords, OrchestratorError>> {
        Box::pin(async move {
            read_records(&self.0, thread_id, fields)
                .await
                .map_err(|error| OrchestratorError::Projection {
                    thread_id: thread_id.to_owned(),
                    cause: Some(Box::new(error)),
                })
        })
    }
}

/// `beforeTransaction`: holds every write until [`Gate::open`].
pub struct Gate {
    pub entered: Notify,
    open: watch::Sender<bool>,
}

impl Gate {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            entered: Notify::new(),
            open: watch::Sender::new(false),
        })
    }

    pub fn open(&self) {
        self.open.send_replace(true);
    }

    async fn pass(&self) {
        self.entered.notify_one();
        let mut open = self.open.subscribe();
        open.wait_for(|open| *open).await.map(drop).unwrap();
    }
}

pub struct Sink {
    pub sink: Arc<SqlEventSink>,
    pub gate: Option<Arc<Gate>>,
    pub published: Arc<Mutex<Vec<Value>>>,
}

impl ImportEventSink for Sink {
    fn write(
        &self,
        input: WriteWithEffectsInput,
    ) -> BoxFuture<'_, Result<Vec<Value>, EventSinkWriteError>> {
        Box::pin(async move {
            if let Some(gate) = &self.gate {
                gate.pass().await;
            }
            let stored = self.sink.write(input).await?;
            self.published
                .lock()
                .unwrap()
                .extend(stored.iter().cloned());
            Ok(stored)
        })
    }
}

/// Answers every id with one project at this root, or with none.
pub struct Projects(pub Option<String>);

impl ImportProjects for Projects {
    fn get_by_id<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, BoxError>> {
        let project = self.0.as_ref().map(|root| {
            json!({
                "id": project_id,
                "title": "Project",
                "workspaceRoot": root,
                "defaultModelSelection": null,
                "scripts": [],
                "createdAt": TIMESTAMP,
                "updatedAt": TIMESTAMP,
                "deletedAt": null,
            })
        });
        Box::pin(async move { Ok(project) })
    }
}

/// A registry for a test that opens no provider.
pub struct NoAdapters;

impl ProviderAdapterRegistryV2 for NoAdapters {
    fn get(
        &self,
        _instance_id: &str,
    ) -> BoxFuture<'static, Result<Arc<dyn ProviderAdapterV2>, ProviderAdapterRegistryV2Error>>
    {
        panic!("not used")
    }

    fn list(&self) -> BoxFuture<'static, Vec<String>> {
        panic!("not used")
    }
}

pub type Answer<T> = BoxFuture<'static, Result<T, ProviderAdapterV2Error>>;
pub type Session = Arc<dyn ProviderAdapterV2SessionRuntime>;
type Open = Box<dyn Fn(ProviderAdapterV2OpenSessionInput) -> Answer<Session> + Send + Sync>;
pub type Read = Box<dyn Fn(Value) -> Answer<ProviderAdapterV2ThreadSnapshot> + Send + Sync>;

/// A registry with one adapter for every instance.
pub struct Adapters {
    pub resolved: Mutex<Vec<String>>,
    adapter: Arc<Adapter>,
}

impl Adapters {
    pub fn new(
        open: impl Fn(ProviderAdapterV2OpenSessionInput) -> Answer<Session> + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            resolved: Mutex::default(),
            adapter: Arc::new(Adapter(Box::new(open))),
        })
    }
}

impl ProviderAdapterRegistryV2 for Adapters {
    fn get(
        &self,
        instance_id: &str,
    ) -> BoxFuture<'static, Result<Arc<dyn ProviderAdapterV2>, ProviderAdapterRegistryV2Error>>
    {
        self.resolved.lock().unwrap().push(instance_id.to_owned());
        let adapter = Arc::clone(&self.adapter) as Arc<dyn ProviderAdapterV2>;
        Box::pin(async move { Ok(adapter) })
    }

    fn list(&self) -> BoxFuture<'static, Vec<String>> {
        panic!("not used")
    }
}

struct Adapter(Open);

impl ProviderAdapterV2 for Adapter {
    fn instance_id(&self) -> &str {
        panic!("not used")
    }

    fn driver(&self) -> &str {
        panic!("not used")
    }

    fn get_capabilities(&self) -> Answer<OrchestrationV2ProviderCapabilities> {
        panic!("not used")
    }

    fn plan_selection_transition(
        &self,
        _input: ProviderSelectionTransitionInput,
    ) -> Answer<ProviderSelectionTransitionPlan> {
        panic!("not used")
    }

    fn open_session(&self, input: ProviderAdapterV2OpenSessionInput) -> Answer<Session> {
        (self.0)(input)
    }
}

/// A session that only reads snapshots.
pub struct Snapshots {
    pub read: Read,
    pub closed: Arc<AtomicBool>,
}

impl ProviderAdapterV2SessionRuntime for Snapshots {
    /// Closed only for a caller that waits for it.
    fn close(&self) -> Option<BoxFuture<'static, ()>> {
        let closed = Arc::clone(&self.closed);
        Some(Box::pin(async move {
            tokio::task::yield_now().await;
            closed.store(true, Ordering::SeqCst);
        }))
    }

    fn instance_id(&self) -> &str {
        panic!("not used")
    }

    fn driver(&self) -> &str {
        panic!("not used")
    }

    fn provider_session_id(&self) -> &str {
        panic!("not used")
    }

    fn provider_session(&self) -> &OrchestrationV2ProviderSession {
        panic!("not used")
    }

    fn events(&self) -> ProviderAdapterV2EventStream {
        panic!("not used")
    }

    fn ensure_thread(
        &self,
        _input: ProviderAdapterV2EnsureThreadInput,
    ) -> Answer<OrchestrationV2ProviderThread> {
        panic!("not used")
    }

    fn resume_thread(
        &self,
        _input: ProviderAdapterV2ResumeThreadInput,
    ) -> Answer<OrchestrationV2ProviderThread> {
        panic!("not used")
    }

    fn start_turn(&self, _input: ProviderAdapterV2TurnInput) -> Answer<()> {
        panic!("not used")
    }

    fn steer_turn(&self, _input: ProviderAdapterV2SteerInput) -> Answer<()> {
        panic!("not used")
    }

    fn interrupt_turn(&self, _input: ProviderAdapterV2InterruptInput) -> Answer<()> {
        panic!("not used")
    }

    fn respond_to_runtime_request(
        &self,
        _input: ProviderAdapterV2RuntimeRequestResponseInput,
    ) -> Answer<()> {
        panic!("not used")
    }

    fn read_thread_snapshot(
        &self,
        input: ProviderAdapterV2ReadThreadSnapshotInput,
    ) -> Answer<ProviderAdapterV2ThreadSnapshot> {
        (self.read)(input.provider_thread)
    }

    fn rollback_thread(
        &self,
        _input: ProviderAdapterV2RollbackThreadInput,
    ) -> Answer<ProviderAdapterV2ThreadSnapshot> {
        panic!("not used")
    }

    fn fork_thread(
        &self,
        _input: ProviderAdapterV2ForkThreadInput,
    ) -> Answer<OrchestrationV2ProviderThread> {
        panic!("not used")
    }
}

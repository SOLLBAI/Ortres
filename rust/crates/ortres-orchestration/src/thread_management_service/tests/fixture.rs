//! `Layer.mock` of what the service takes in: a member that a test does not give panics.

use std::collections::HashMap;
use std::fmt::Debug;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use futures::stream::{self, BoxStream, StreamExt};
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::{
    ProviderAdapterV2EnsureThreadInput, ProviderAdapterV2InterruptInput,
    ProviderAdapterV2RuntimeRequestResponseInput, ProviderAdapterV2SteerInput,
    ProviderAdapterV2TurnInput,
};
use ortres_provider::provider_core::server_provider_adapter::*;
use ortres_shared::agent_scope::{AgentScopeCommand, AgentScopeShape};
use ortres_store::active_threads::ActiveThread;
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::task::{JoinHandle, yield_now};

use crate::event_sink::stream::{StreamEvent, StreamInput};
use crate::event_sink::test_fixture::database;
use crate::event_sink::write_effect::WriteCause;
use crate::legacy_legacy_v1_thread_importer::LegacyV1ThreadImportError;
use crate::orchestrator::prelude::text;
use crate::orchestrator::world::World as OrchestratorWorld;
use crate::orchestrator::world::clock::WorldClock;
use crate::orchestrator::world::services::{WorldHosts, WorldOutputSchemas, WorldSettings};
use crate::orchestrator::{OrchestratorError, OrchestratorV2DispatchResult, OutputSchemas};
use crate::provider_session_manager::{
    DetachProviderSessionInput, ForgetLoadedProviderThreadInput, OpenProviderSessionInput,
    ProviderSessionManagerV2Result, ProviderSessionManagerV2Shape, ReleaseProviderSessionInput,
    ReleaseUnlessBusyInput,
};
use crate::sql_client::SqlClient;
use crate::thread_command_executor;
use crate::thread_management_service::{
    LegacyTranscripts, ThreadManagement, ThreadManagementOrchestrator, ThreadManagementService,
    ThreadManagementServices, ThreadWorktreeRestore, layer,
};

type Reply<T> = Result<T, OrchestratorError>;
type Runtime = Arc<dyn ProviderAdapterV2SessionRuntime>;
type Dispatch =
    dyn Fn(&FakeOrchestrator, &Value) -> Reply<OrchestratorV2DispatchResult> + Send + Sync;
type Snapshot = dyn Fn(&str) -> BoxFuture<'static, Reply<Value>> + Send + Sync;

/// The array of a test's value, as rows.
pub fn rows(value: Value) -> Vec<Value> {
    let Value::Array(rows) = value else {
        panic!("not a list of rows: {value}")
    };
    rows
}

/// The records of a test's thread, keyed as TypeScript names them.
pub fn records(mut fields: Value) -> ThreadRecords {
    let mut take = |key: &str| match fields.get_mut(key) {
        Some(found) => rows(found.take()),
        None => Vec::new(),
    };
    ThreadRecords {
        runs: take("runs"),
        messages: take("messages"),
        turn_items: take("turnItems"),
        subagents: take("subagents"),
        provider_threads: take("providerThreads"),
        provider_turns: take("providerTurns"),
        runtime_requests: take("runtimeRequests"),
        thread: fields["thread"].take(),
        ..ThreadRecords::default()
    }
}

/// The queue that a test feeds the subscribers of one event type from. The others stay silent.
pub struct FakeEvents {
    /// `None` answers every type from the queue.
    pub event_type: Option<&'static str>,
    feed: UnboundedSender<StreamEvent>,
    queue: Mutex<Option<UnboundedReceiver<StreamEvent>>>,
    pub subscribed: Arc<Notify>,
}

impl FakeEvents {
    pub fn of(event_type: Option<&'static str>) -> Self {
        let (feed, queue) = unbounded_channel();
        Self {
            event_type,
            feed,
            queue: Mutex::new(Some(queue)),
            subscribed: Arc::default(),
        }
    }

    pub fn offer(&self, event_type: &str, payload: Value) {
        let event = json!({ "sequence": 1, "event": { "type": event_type, "payload": payload } });
        self.feed.send(Arc::new(event)).unwrap();
    }
}

pub struct FakeOrchestrator {
    pub threads: Mutex<HashMap<String, ThreadRecords>>,
    pub dispatch: Box<Dispatch>,
    /// The commands that `dispatch` accepted.
    pub dispatched: Mutex<Vec<Value>>,
    pub sequence: Box<dyn Fn() -> f64 + Send + Sync>,
    /// The run whose continuation is pending.
    pub pending_continuation: Mutex<Option<String>>,
    pub declined: Notify,
    pub result_pending: AtomicBool,
    pub events: FakeEvents,
    pub shell: Option<Value>,
    pub snapshot: Box<Snapshot>,
    pub active_threads: Vec<ActiveThread>,
    /// Thread ids passed to `get_thread_records`, in order.
    pub records_read: Mutex<Vec<String>>,
}

impl Default for FakeOrchestrator {
    fn default() -> Self {
        Self {
            threads: Mutex::default(),
            dispatch: Box::new(|_, _| Ok(accepted())),
            dispatched: Mutex::default(),
            sequence: Box::new(|| 0.0),
            pending_continuation: Mutex::default(),
            declined: Notify::new(),
            result_pending: AtomicBool::new(false),
            events: FakeEvents::of(Some("no event")),
            shell: None,
            snapshot: Box::new(|_| panic!("getThreadSnapshot is not mocked")),
            active_threads: Vec::new(),
            records_read: Mutex::default(),
        }
    }
}

pub fn accepted() -> OrchestratorV2DispatchResult {
    OrchestratorV2DispatchResult {
        sequence: 1,
        ..OrchestratorV2DispatchResult::default()
    }
}

impl FakeOrchestrator {
    pub fn with_thread(self, records: ThreadRecords) -> Self {
        let id = text(&records.thread, "id").unwrap().to_owned();
        self.threads.lock().unwrap().insert(id, records);
        self
    }

    /// Changes the records of the test's only thread.
    pub fn change(&self, change: impl FnOnce(&mut ThreadRecords)) {
        let mut threads = self.threads.lock().unwrap();
        assert_eq!(threads.len(), 1);
        change(threads.values_mut().next().unwrap());
    }

    /// The types of the accepted commands.
    pub fn dispatched_types(&self) -> Vec<String> {
        let dispatched = self.dispatched.lock().unwrap();
        let types = dispatched
            .iter()
            .map(|command| text(command, "type").unwrap());
        types.map(str::to_owned).collect()
    }
}

fn now<T: Send + 'static>(value: T) -> BoxFuture<'static, T> {
    Box::pin(async move { value })
}

impl ThreadManagementOrchestrator for FakeOrchestrator {
    fn dispatch<'a>(
        &'a self,
        command: &'a Value,
    ) -> BoxFuture<'a, Reply<OrchestratorV2DispatchResult>> {
        Box::pin(async move {
            let answer = (self.dispatch)(self, command)?;
            self.dispatched.lock().unwrap().push(command.clone());
            Ok(answer)
        })
    }

    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        _fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Reply<ThreadRecords>> {
        self.records_read.lock().unwrap().push(thread_id.to_owned());
        let has = |wanted: &Option<Vec<String>>, value: Option<&str>| {
            wanted
                .as_ref()
                .is_none_or(|wanted| wanted.iter().any(|wanted| Some(wanted.as_str()) == value))
        };
        let found = self.threads.lock().unwrap().get(thread_id).cloned();
        let read = found.map(|mut records| {
            records.messages.retain(|message| {
                has(&filter.message_ids, text(message, "id"))
                    && has(&filter.message_run_ids, text(message, "runId"))
                    && has(&filter.message_roles, text(message, "role"))
            });
            records
        });
        now(read.ok_or_else(|| OrchestratorError::Projection {
            thread_id: thread_id.to_owned(),
            cause: None,
        }))
    }

    fn list_children_with_active_work<'a>(
        &'a self,
        thread_ids: &'a [String],
    ) -> BoxFuture<'a, Reply<Vec<String>>> {
        fn active_branch(
            threads: &HashMap<String, ThreadRecords>,
            thread_id: &str,
            seen: &mut std::collections::HashSet<String>,
        ) -> bool {
            if !seen.insert(thread_id.to_owned()) {
                return false;
            }
            let Some(records) = threads.get(thread_id) else {
                return false;
            };
            if super::super::delegated_tasks::records_have_active_work(records) {
                return true;
            }
            records
                .subagents
                .iter()
                .filter_map(|task| text(task, "childThreadId"))
                .any(|child| active_branch(threads, child, seen))
        }
        let active = {
            let threads = self.threads.lock().unwrap();
            thread_ids
                .iter()
                .filter(|thread_id| {
                    active_branch(&threads, thread_id, &mut std::collections::HashSet::new())
                })
                .cloned()
                .collect()
        };
        now(Ok(active))
    }

    fn get_thread_event_sequence<'a>(&'a self, _thread_id: &'a str) -> BoxFuture<'a, Reply<f64>> {
        now(Ok((self.sequence)()))
    }

    fn get_thread_shell<'a>(&'a self, _thread_id: &'a str) -> BoxFuture<'a, Reply<Option<Value>>> {
        now(Ok(self.shell.clone()))
    }

    fn get_thread_snapshot<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, Reply<Value>> {
        (self.snapshot)(thread_id)
    }

    fn get_transcript_byte_floor<'a>(
        &'a self,
        _thread_id: &'a str,
        _limit: i64,
    ) -> BoxFuture<'a, Reply<i64>> {
        now(Ok(0))
    }

    fn list_active_threads<'a>(
        &'a self,
        _project_id: Option<&'a str>,
    ) -> BoxFuture<'a, Reply<Vec<ActiveThread>>> {
        now(Ok(self.active_threads.clone()))
    }

    fn list_active_thread_statuses<'a>(
        &'a self,
        _project_id: Option<&'a str>,
    ) -> BoxFuture<'a, Reply<Vec<(String, String)>>> {
        now(Ok(Vec::new()))
    }

    fn restart_continuation_pending<'a>(&'a self, run_id: &'a str) -> BoxFuture<'a, bool> {
        now(self.pending_continuation.lock().unwrap().as_deref() == Some(run_id))
    }

    fn await_restart_continuation<'a>(&'a self, _run_id: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(self.declined.notified())
    }

    fn delegated_task_result_pending<'a>(
        &'a self,
        _thread_id: &'a str,
    ) -> BoxFuture<'a, Reply<bool>> {
        now(Ok(self.result_pending.load(Ordering::SeqCst)))
    }

    fn stream_stored_events_from(
        &self,
        input: StreamInput,
    ) -> BoxStream<'static, Reply<StreamEvent>> {
        let of_the_queue = self.events.event_type;
        if of_the_queue.is_some() && of_the_queue != input.event_type.as_deref() {
            return stream::pending().boxed();
        }
        let subscribed = Arc::clone(&self.events.subscribed);
        let mut queue = self.events.queue.lock().unwrap().take().unwrap();
        stream::once(async move {
            subscribed.notify_one();
            stream::poll_fn(move |context| queue.poll_recv(context)).map(Ok)
        })
        .flatten()
        .boxed()
    }
}

pub struct FakeRuntime {
    /// Whether it has `stopTask` and `awaitBackgroundTasks`.
    pub supports_tasks: bool,
    pub stop_hangs: bool,
    /// The running background tasks.
    pub running: Vec<&'static str>,
    /// Per call its provider thread, and the task or whether it is awaited.
    pub calls: Mutex<Vec<(Value, Value)>>,
}

impl Default for FakeRuntime {
    fn default() -> Self {
        Self {
            supports_tasks: true,
            stop_hangs: false,
            running: Vec::new(),
            calls: Mutex::default(),
        }
    }
}

type Answer<T> = BoxFuture<'static, Result<T, ProviderAdapterV2Error>>;

fn unused<T>(member: &str) -> T {
    panic!("{member} is not mocked")
}

impl ProviderAdapterV2SessionRuntime for FakeRuntime {
    fn instance_id(&self) -> &str {
        "claudeAgent"
    }

    fn driver(&self) -> &str {
        "claudeAgent"
    }

    fn provider_session_id(&self) -> &str {
        unused("providerSessionId")
    }

    fn provider_session(&self) -> OrchestrationV2ProviderSession {
        unused("providerSession")
    }

    fn events(&self) -> ProviderAdapterV2EventStream {
        unused("events")
    }

    fn stop_task(&self, input: ProviderAdapterV2StopTaskInput) -> Option<Answer<()>> {
        self.supports_tasks.then(|| {
            let call = (input.provider_thread["id"].clone(), json!(input.task_id));
            self.calls.lock().unwrap().push(call);
            if self.stop_hangs {
                Box::pin(futures::future::pending())
            } else {
                now(Ok(()))
            }
        })
    }

    fn await_background_tasks(
        &self,
        input: ProviderAdapterV2AwaitBackgroundTasksInput,
    ) -> Option<Answer<ProviderAdapterV2AwaitBackgroundTasksResult>> {
        self.supports_tasks.then(|| {
            let call = (input.provider_thread["id"].clone(), json!(input.awaited));
            self.calls.lock().unwrap().push(call);
            let mut matched = input.task_ids;
            matched.retain(|task_id| self.running.contains(&task_id.as_str()));
            now(Ok(ProviderAdapterV2AwaitBackgroundTasksResult { matched })) as Answer<_>
        })
    }

    fn ensure_thread(
        &self,
        _input: ProviderAdapterV2EnsureThreadInput,
    ) -> Answer<OrchestrationV2ProviderThread> {
        unused("ensureThread")
    }

    fn resume_thread(
        &self,
        _input: ProviderAdapterV2ResumeThreadInput,
    ) -> Answer<OrchestrationV2ProviderThread> {
        unused("resumeThread")
    }

    fn start_turn(&self, _input: ProviderAdapterV2TurnInput) -> Answer<()> {
        unused("startTurn")
    }

    fn steer_turn(&self, _input: ProviderAdapterV2SteerInput) -> Answer<()> {
        unused("steerTurn")
    }

    fn interrupt_turn(&self, _input: ProviderAdapterV2InterruptInput) -> Answer<()> {
        unused("interruptTurn")
    }

    fn respond_to_runtime_request(
        &self,
        _input: ProviderAdapterV2RuntimeRequestResponseInput,
    ) -> Answer<()> {
        unused("respondToRuntimeRequest")
    }

    fn read_thread_snapshot(
        &self,
        _input: ProviderAdapterV2ReadThreadSnapshotInput,
    ) -> Answer<ProviderAdapterV2ThreadSnapshot> {
        unused("readThreadSnapshot")
    }

    fn rollback_thread(
        &self,
        _input: ProviderAdapterV2RollbackThreadInput,
    ) -> Answer<ProviderAdapterV2ThreadSnapshot> {
        unused("rollbackThread")
    }

    fn fork_thread(
        &self,
        _input: ProviderAdapterV2ForkThreadInput,
    ) -> Answer<OrchestrationV2ProviderThread> {
        unused("forkThread")
    }
}

#[derive(Default)]
pub struct FakeSessions {
    /// What `get` answers.
    pub runtime: Option<Arc<FakeRuntime>>,
    /// What `otherWorkingThreads` answers.
    pub others: Vec<String>,
    /// What `releaseUnlessBusy` answers. It hangs without one.
    pub released: Option<bool>,
    pub teardowns: Arc<Mutex<Vec<&'static str>>>,
    pub detached: Arc<Notify>,
    /// Told when a release that hangs is dropped.
    pub release_dropped: Arc<AtomicBool>,
}

struct OnDrop(Arc<AtomicBool>);

impl Drop for OnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

impl ProviderSessionManagerV2Shape for FakeSessions {
    fn get(
        &self,
        _provider_session_id: &str,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<Option<Runtime>>> {
        let runtime = self.runtime.clone().map(|runtime| runtime as Runtime);
        now(Ok(runtime))
    }

    fn is_live(&self, _provider_session_id: &str) -> bool {
        true
    }

    fn detach(
        &self,
        _input: DetachProviderSessionInput,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<()>> {
        let (teardowns, detached) = (Arc::clone(&self.teardowns), Arc::clone(&self.detached));
        Box::pin(async move {
            teardowns.lock().unwrap().push("detach");
            detached.notify_one();
            Ok(())
        })
    }

    fn release_unless_busy(
        &self,
        _input: ReleaseUnlessBusyInput,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<bool>> {
        let (teardowns, released) = (Arc::clone(&self.teardowns), self.released);
        let dropped = OnDrop(Arc::clone(&self.release_dropped));
        Box::pin(async move {
            teardowns.lock().unwrap().push("release");
            let _dropped = dropped;
            match released {
                Some(released) => Ok(released),
                None => futures::future::pending().await,
            }
        })
    }

    fn other_working_threads(
        &self,
        _provider_session_id: &str,
        _thread_id: &str,
    ) -> BoxFuture<'static, Vec<String>> {
        now(self.others.clone())
    }

    fn shutdown(&self) -> BoxFuture<'static, ()> {
        unused("shutdown")
    }

    fn open(
        &self,
        _input: OpenProviderSessionInput,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<Runtime>> {
        unused("open")
    }

    fn close(
        &self,
        _provider_session_id: &str,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<()>> {
        unused("close")
    }

    fn close_instance(
        &self,
        _instance_id: &str,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<()>> {
        unused("closeInstance")
    }

    fn release(
        &self,
        _input: ReleaseProviderSessionInput,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<()>> {
        unused("release")
    }

    fn forget_loaded_provider_thread(&self, _input: ForgetLoadedProviderThreadInput) {
        unused("forgetLoadedProviderThread")
    }

    fn subscribe_prompt_suggestion(&self, _thread_id: &str) -> BoxStream<'static, Option<Value>> {
        unused("subscribePromptSuggestion")
    }
}

/// `AgentScope.defaultValue()` with another `kill`.
#[derive(Default)]
pub struct FakeAgentScope {
    pub kills: bool,
    pub asked: AtomicBool,
}

impl AgentScopeShape for FakeAgentScope {
    fn wrap(
        &self,
        _command: String,
        _args: Vec<String>,
        _name: String,
        _thread_id: Option<String>,
        _env: Option<HashMap<String, String>>,
        _survives_restart: Option<bool>,
        _shared: Option<bool>,
    ) -> BoxFuture<'static, AgentScopeCommand> {
        unused("wrap")
    }

    fn oom_killed(&self, _thread_id: String) -> BoxFuture<'static, bool> {
        unused("oomKilled")
    }

    fn stop(&self, _unit: String) -> BoxFuture<'static, ()> {
        unused("stop")
    }

    fn kill(&self, _thread_id: String) -> BoxFuture<'static, bool> {
        self.asked.store(true, Ordering::SeqCst);
        now(self.kills)
    }

    fn clear(&self, _thread_id: String) -> BoxFuture<'static, ()> {
        unused("clear")
    }
}

struct NoLegacyTranscripts;

impl LegacyTranscripts for NoLegacyTranscripts {
    fn ensure_transcript<'a>(
        &'a self,
        _thread_id: &'a str,
    ) -> BoxFuture<'a, Result<(), LegacyV1ThreadImportError>> {
        now(Ok(()))
    }
}

struct FakeWorktreeRestore {
    fails: bool,
}

impl ThreadWorktreeRestore for FakeWorktreeRestore {
    fn restore<'a>(&'a self, _thread: &'a Value) -> BoxFuture<'a, Result<(), WriteCause>> {
        let failure = "branch_checked_out_in_worktree";
        now(if self.fails {
            Err(failure.into())
        } else {
            Ok(())
        })
    }
}

/// The service on the orchestrator of a test world.
pub(crate) fn over_world(
    world: &OrchestratorWorld,
    output_schemas: Arc<dyn OutputSchemas>,
) -> ThreadManagementService {
    layer(ThreadManagementServices {
        orchestrator: Arc::clone(&world.orchestrator),
        thread_dispatch: Arc::clone(&world.thread_dispatch),
        sessions: Arc::new(FakeSessions::default()),
        agent_scope: Arc::new(FakeAgentScope::default()),
        legacy_importer: Arc::new(NoLegacyTranscripts),
        server_settings: Arc::clone(&world.settings) as _,
        receipts: Arc::new(world.sql.clone()),
        worktree_restore: Arc::new(FakeWorktreeRestore { fails: false }),
        output_schemas,
        change_request_hosts: Arc::new(WorldHosts),
        clock: Arc::clone(&world.clock) as _,
        project_turn_item_for_detail: Arc::new(|item| item),
    })
}

/// What [`crate::thread_message_intake`] takes of the service.
pub(crate) fn management_of(threads: &ThreadManagementService) -> Arc<ThreadManagement> {
    Arc::clone(&threads.management)
}

#[derive(Default)]
pub struct Setup {
    pub orchestrator: FakeOrchestrator,
    pub sessions: FakeSessions,
    pub agent_scope: Arc<FakeAgentScope>,
    pub settings: Value,
    pub worktree_restore_fails: bool,
}

pub type Threads = Arc<ThreadManagementService<FakeOrchestrator>>;

pub struct World {
    pub threads: Threads,
    pub clock: Arc<WorldClock>,
    pub receipts: SqlClient,
}

impl Setup {
    pub fn build(self) -> World {
        let settings = WorldSettings::default();
        if let Value::Object(values) = self.settings {
            *settings.values.lock().unwrap() = values;
        }
        let clock = Arc::new(WorldClock::default());
        let receipts = SqlClient::new(database());
        let threads = Arc::new(layer(ThreadManagementServices {
            orchestrator: Arc::new(self.orchestrator),
            thread_dispatch: Arc::new(thread_command_executor::layer()),
            sessions: Arc::new(self.sessions),
            agent_scope: self.agent_scope,
            legacy_importer: Arc::new(NoLegacyTranscripts),
            server_settings: Arc::new(settings),
            receipts: Arc::new(receipts.clone()),
            worktree_restore: Arc::new(FakeWorktreeRestore {
                fails: self.worktree_restore_fails,
            }),
            output_schemas: Arc::new(WorldOutputSchemas),
            change_request_hosts: Arc::new(WorldHosts),
            clock: Arc::clone(&clock) as _,
            project_turn_item_for_detail: Arc::new(|item| item),
        }));
        World {
            threads,
            clock,
            receipts,
        }
    }
}

/// The service over one orchestrator, with nothing else given.
pub fn over(orchestrator: FakeOrchestrator) -> World {
    Setup {
        orchestrator,
        ..Setup::default()
    }
    .build()
}

/// Until `task` gives the signal. One that returned early fails here instead of hanging.
pub async fn signalled<T: Debug>(signal: &Notify, task: &mut JoinHandle<T>) {
    tokio::select! {
        biased;
        () = signal.notified() => {}
        early = task => panic!("it returned early: {early:?}"),
    }
}

/// Lets every task go on until it waits for the test or the clock.
pub async fn turns() {
    for _ in 0..50 {
        yield_now().await;
    }
}

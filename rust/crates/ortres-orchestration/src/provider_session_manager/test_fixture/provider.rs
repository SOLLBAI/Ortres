//! `makeProviderAdapter`: a provider that records what the manager does with it.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream;
use ortres_provider::adapter_event::ProviderAdapterV2Event;
use ortres_provider::provider_acp::server_adapter::can_report_background_work::LiveValue;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::{
    ProviderAdapterV2EnsureThreadInput, ProviderAdapterV2InterruptInput,
    ProviderAdapterV2OpenSessionInput, ProviderAdapterV2ResumeTurnInput,
    ProviderAdapterV2RuntimeRequestResponseInput, ProviderAdapterV2SteerInput,
    ProviderAdapterV2TurnInput,
};
use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2, ProviderAdapterV2EventStream, ProviderAdapterV2ForkThreadInput,
    ProviderAdapterV2HasPendingBackgroundWorkForThreadOptions,
    ProviderAdapterV2ReadThreadSnapshotInput, ProviderAdapterV2ResumeThreadInput,
    ProviderAdapterV2RollbackThreadInput, ProviderAdapterV2SessionRuntime,
    ProviderAdapterV2ThreadSnapshot, ProviderAdapterV2UnloadThreadInput,
};
use ortres_provider::provider_options::ModelSelection;
use ortres_provider::server_mcp_provider_sessions::McpProviderSessions;
use ortres_provider::server_mcp_session::McpProviderSessionConfig;
use ortres_store::payload_scalars::format_iso_millis;
use serde_json::{Value, json};

use super::{
    AdapterResult, DRIVER, INSTANCE, LayerTest, Queue, TestClock, codex_capabilities, cwd,
};

type Answer<T> = BoxFuture<'static, AdapterResult<T>>;

/// The provider's side of a session's event stream.
#[derive(Clone, Default)]
pub(in super::super) struct EventQueue(Queue<Option<ProviderAdapterV2Event>>);

impl EventQueue {
    /// `Queue.offer` of an event as the wire writes it.
    pub(in super::super) fn offer(&self, event: Value) {
        self.0.offer(Some(serde_json::from_value(event).unwrap()));
    }

    /// `Queue.end`
    pub(in super::super) fn end(&self) {
        self.0.offer(None);
    }
}

/// `TestProviderRuntimeState`
#[derive(Clone, Default)]
pub(in super::super) struct TestProviderRuntimeState {
    pub(in super::super) open_count: usize,
    pub(in super::super) close_count: usize,
    pub(in super::super) interrupt_count: usize,
    pub(in super::super) resume_count: usize,
    pub(in super::super) unloaded_native_thread_ids: Vec<String>,
    pub(in super::super) event_queues: HashMap<String, EventQueue>,
}

pub(in super::super) struct FakeProvider {
    options: LayerTest,
    clock: Arc<TestClock>,
    mcp_sessions: McpProviderSessions,
    state: Mutex<TestProviderRuntimeState>,
    mcp_configs: Mutex<Vec<Option<McpProviderSessionConfig>>>,
    /// Folders the shared process already serves, as the real pool tracks them.
    shared_directories: Mutex<HashSet<String>>,
    /// `close`, `unload:<native id>` and `archive:<native id>`.
    pub(in super::super) unloads: Queue<String>,
    /// The sessions whose event streams were let go.
    pub(in super::super) event_streams_ended: Queue<String>,
}

impl FakeProvider {
    pub(super) fn new(
        options: LayerTest,
        clock: Arc<TestClock>,
        mcp_sessions: McpProviderSessions,
    ) -> Arc<Self> {
        Arc::new(Self {
            options,
            clock,
            mcp_sessions,
            state: Mutex::default(),
            mcp_configs: Mutex::default(),
            shared_directories: Mutex::default(),
            unloads: Queue::default(),
            event_streams_ended: Queue::default(),
        })
    }

    pub(super) fn adapter(self: &Arc<Self>) -> Arc<dyn ProviderAdapterV2> {
        Arc::new(FakeAdapter(Arc::clone(self)))
    }

    pub(in super::super) fn state(&self) -> TestProviderRuntimeState {
        self.changed().clone()
    }

    fn changed(&self) -> MutexGuard<'_, TestProviderRuntimeState> {
        self.state.lock().unwrap()
    }

    /// The MCP configuration that each open found.
    pub(in super::super) fn mcp_configs(&self) -> Vec<Option<McpProviderSessionConfig>> {
        self.mcp_configs.lock().unwrap().clone()
    }

    fn read_mcp_config(&self, thread_id: &str) {
        let config = self.mcp_sessions.read(thread_id);
        self.mcp_configs.lock().unwrap().push(config);
    }

    async fn open(
        self: Arc<Self>,
        input: ProviderAdapterV2OpenSessionInput,
    ) -> AdapterResult<Arc<dyn ProviderAdapterV2SessionRuntime>> {
        let options = &self.options;
        let mut scope = None;
        if options.spawn_before_open {
            scope = Some(SessionScope::new(&self));
            self.read_mcp_config(&input.thread_id);
        }
        if let Some(before_open) = &options.before_open {
            before_open(input.clone()).await;
        }
        if !options.spawn_before_open {
            self.read_mcp_config(&input.thread_id);
        }
        let now = format_iso_millis(self.clock.now());
        let cwd = input.runtime_policy.cwd.clone().unwrap_or_else(cwd);
        let mut session = json!({
            "id": input.provider_session_id,
            "driver": DRIVER,
            "providerInstanceId": INSTANCE,
            "status": "ready",
            "cwd": super::cwd(),
            "model": "gpt-5.4",
            "capabilities": options.capabilities.clone().unwrap_or_else(codex_capabilities),
            "createdAt": now,
            "updatedAt": now,
            "lastError": null,
        });
        if let Some(extension_statuses) = &options.extension_statuses {
            session["extensionStatuses"] = extension_statuses.clone();
        }
        let events = EventQueue::default();
        {
            let mut state = self.changed();
            state.open_count += 1;
            (state.event_queues).insert(input.provider_session_id.clone(), events.clone());
        }
        let mut scope = scope.unwrap_or_else(|| SessionScope::new(&self));
        if options.shared_process_key.is_some() {
            self.shared_directories.lock().unwrap().insert(cwd.clone());
            scope.shared_directory = Some(cwd);
        }
        Ok(Arc::new(FakeSession {
            provider: Arc::clone(&self),
            id: input.provider_session_id,
            session: Arc::new(Mutex::new(session)),
            seen: LiveValue::new(),
            events,
            scope: Arc::new(scope),
        }))
    }
}

/// The provider process of a session. It ends when the session closes or is dropped.
struct SessionScope {
    provider: Arc<FakeProvider>,
    shared_directory: Option<String>,
    ended: AtomicBool,
}

impl SessionScope {
    fn new(provider: &Arc<FakeProvider>) -> Self {
        Self {
            provider: Arc::clone(provider),
            shared_directory: None,
            ended: AtomicBool::new(false),
        }
    }

    fn end(&self) {
        if self.ended.swap(true, Ordering::SeqCst) {
            return;
        }
        if let Some(directory) = &self.shared_directory {
            (self.provider.shared_directories.lock().unwrap()).remove(directory);
        }
        self.provider.changed().close_count += 1;
        self.provider.unloads.offer("close".to_owned());
    }
}

impl Drop for SessionScope {
    fn drop(&mut self) {
        self.end();
    }
}

struct FakeAdapter(Arc<FakeProvider>);

impl ProviderAdapterV2 for FakeAdapter {
    fn instance_id(&self) -> &str {
        INSTANCE
    }

    fn driver(&self) -> &str {
        DRIVER
    }

    fn supports_shared_processes(&self) -> Option<bool> {
        Some(self.0.options.shared_process_key.is_some())
    }

    fn get_capabilities(&self) -> Answer<Value> {
        let capabilities = self.0.options.capabilities.clone();
        Box::pin(async move { Ok(capabilities.unwrap_or_else(codex_capabilities)) })
    }

    fn plan_selection_transition(&self, _input: Value) -> Answer<Value> {
        Box::pin(async { Ok(json!({ "type": "apply_on_next_turn" })) })
    }

    fn open_session(
        &self,
        input: ProviderAdapterV2OpenSessionInput,
    ) -> Answer<Arc<dyn ProviderAdapterV2SessionRuntime>> {
        Box::pin(Arc::clone(&self.0).open(input))
    }
}

struct FakeSession {
    provider: Arc<FakeProvider>,
    id: String,
    session: Arc<Mutex<Value>>,
    seen: LiveValue<Value>,
    events: EventQueue,
    scope: Arc<SessionScope>,
}

/// `Stream.ensuring` of the event stream.
struct StreamEnd(Arc<FakeProvider>, String);

impl Drop for StreamEnd {
    fn drop(&mut self) {
        self.0.event_streams_ended.offer(self.1.clone());
    }
}

fn unimplemented<T: Send + 'static>(name: &str) -> Answer<T> {
    let detail = format!("{name} unused in test");
    Box::pin(async move {
        Err(ProviderAdapterV2Error::Protocol {
            driver: DRIVER.to_owned(),
            detail,
            reason: None,
            payload: None,
            cause: None,
        })
    })
}

impl FakeSession {
    fn turn(&self) -> Answer<()> {
        match &self.provider.options.start_turn {
            Some(start_turn) => start_turn(),
            None => Box::pin(async { Ok(()) }),
        }
    }
}

impl ProviderAdapterV2SessionRuntime for FakeSession {
    fn instance_id(&self) -> &str {
        INSTANCE
    }

    fn driver(&self) -> &str {
        DRIVER
    }

    fn provider_session_id(&self) -> &str {
        &self.id
    }

    fn provider_session(&self) -> Value {
        self.session.lock().unwrap().clone()
    }

    fn shared_process_key(&self) -> Option<&str> {
        self.provider.options.shared_process_key
    }

    fn will_share_process_with(&self, cwd: &str) -> Option<bool> {
        self.provider.options.shared_process_key?;
        Some(
            !self
                .provider
                .shared_directories
                .lock()
                .unwrap()
                .contains(cwd),
        )
    }

    fn events(&self) -> ProviderAdapterV2EventStream {
        if self.provider.options.fail_event_stream {
            let error = ProviderAdapterV2Error::EventStream {
                driver: DRIVER.to_owned(),
                provider_session_id: self.id.clone(),
                detached_thread_id: None,
                raised_by_t3: None,
                cause: Some(Box::new(json!("process exited"))),
            };
            return stream::iter([Err(error)]).boxed();
        }
        let (events, session) = (self.events.clone(), Arc::clone(&self.session));
        let end = StreamEnd(Arc::clone(&self.provider), self.id.clone());
        stream::unfold(
            (events, session, end),
            |(events, session, end)| async move {
                let event = events.0.next().await?;
                if let ProviderAdapterV2Event::ProviderSessionUpdated(updated) = &event {
                    session
                        .lock()
                        .unwrap()
                        .clone_from(&updated.provider_session);
                }
                Some((Ok(event), (events, session, end)))
            },
        )
        .boxed()
    }

    fn close(&self) -> Option<BoxFuture<'static, ()>> {
        let scope = Arc::clone(&self.scope);
        Some(Box::pin(async move {
            if let Some(reached) = &scope.provider.options.hang_session_scope_close {
                reached.open();
                std::future::pending::<()>().await;
            }
            if let Some(before_close) = &scope.provider.options.before_close {
                before_close().await;
            }
            scope.end();
        }))
    }

    fn has_pending_background_work(&self) -> Option<BoxFuture<'static, bool>> {
        let pending = self.provider.options.has_pending_background_work.as_ref();
        pending.map(|pending| pending())
    }

    fn has_pending_background_work_for_thread(
        &self,
        _provider_thread: Value,
        _options: Option<ProviderAdapterV2HasPendingBackgroundWorkForThreadOptions>,
    ) -> Option<BoxFuture<'static, bool>> {
        let options = &self.provider.options;
        let pending = options.has_pending_background_work_for_thread.as_ref();
        pending.map(|pending| pending())
    }

    fn background_tasks_end_with_process(&self) -> Option<bool> {
        (!self.provider.options.background_tasks_outlive_process).then_some(true)
    }

    fn normalize_thread_load_model_selection(
        &self,
        selection: ModelSelection,
    ) -> Option<ModelSelection> {
        let normalize = self.provider.options.normalize_thread_load_model_selection;
        normalize.map(|normalize| normalize(selection))
    }

    fn ensure_thread(&self, _input: ProviderAdapterV2EnsureThreadInput) -> Answer<Value> {
        unimplemented("ensureThread")
    }

    fn resume_thread(&self, input: ProviderAdapterV2ResumeThreadInput) -> Answer<Value> {
        let provider = Arc::clone(&self.provider);
        Box::pin(async move {
            provider.changed().resume_count += 1;
            Ok(input.provider_thread)
        })
    }

    fn start_turn(&self, _input: ProviderAdapterV2TurnInput) -> Answer<()> {
        self.turn()
    }

    fn resume_turn(&self, _input: ProviderAdapterV2ResumeTurnInput) -> Option<Answer<()>> {
        Some(self.turn())
    }

    fn compact_thread(&self, _input: ProviderAdapterV2TurnInput) -> Option<Answer<()>> {
        Some(self.turn())
    }

    fn steer_turn(&self, _input: ProviderAdapterV2SteerInput) -> Answer<()> {
        Box::pin(async { Ok(()) })
    }

    fn interrupt_turn(&self, _input: ProviderAdapterV2InterruptInput) -> Answer<()> {
        let provider = Arc::clone(&self.provider);
        Box::pin(async move {
            provider.changed().interrupt_count += 1;
            if let Some(interrupt_turn) = &provider.options.interrupt_turn {
                interrupt_turn().await;
            }
            Ok(())
        })
    }

    fn unload_thread(&self, input: ProviderAdapterV2UnloadThreadInput) -> Option<Answer<()>> {
        let provider = Arc::clone(&self.provider);
        Some(Box::pin(async move {
            if let Some(before_unload) = &provider.options.before_unload {
                before_unload().await;
            }
            let native_id = &input.provider_thread["nativeThreadRef"]["nativeId"];
            let native_id = native_id.as_str().unwrap_or_default().to_owned();
            let archives = input.archive == Some(true);
            let kind = if archives { "archive" } else { "unload" };
            provider.unloads.offer(format!("{kind}:{native_id}"));
            provider
                .changed()
                .unloaded_native_thread_ids
                .push(native_id);
            match &provider.options.archive {
                Some(archive) if archives => archive().await,
                _ => Ok(()),
            }
        }))
    }

    fn respond_to_runtime_request(
        &self,
        _input: ProviderAdapterV2RuntimeRequestResponseInput,
    ) -> Answer<()> {
        Box::pin(async { Ok(()) })
    }

    fn read_thread_snapshot(
        &self,
        _input: ProviderAdapterV2ReadThreadSnapshotInput,
    ) -> Answer<ProviderAdapterV2ThreadSnapshot> {
        unimplemented("readThreadSnapshot")
    }

    fn rollback_thread(
        &self,
        _input: ProviderAdapterV2RollbackThreadInput,
    ) -> Answer<ProviderAdapterV2ThreadSnapshot> {
        unimplemented("rollbackThread")
    }

    fn fork_thread(&self, _input: ProviderAdapterV2ForkThreadInput) -> Answer<Value> {
        unimplemented("forkThread")
    }
}

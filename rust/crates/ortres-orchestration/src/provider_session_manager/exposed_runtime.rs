//! `decorateRuntime`: the runtime that `open` and `get` hand out. It keeps the session's activity,
//! attachments and loads up to date around the adapter's own calls.

use std::sync::Arc;

use futures::future::BoxFuture;
use futures::stream;
use ortres_provider::provider_acp::server_adapter::can_report_background_work::LiveValue;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::{
    ProviderAdapterV2EnsureThreadInput, ProviderAdapterV2InterruptInput,
    ProviderAdapterV2ResumeTurnInput, ProviderAdapterV2RuntimeRequestResponseInput,
    ProviderAdapterV2SteerInput, ProviderAdapterV2TurnInput,
};
use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2ApplyModelSelectionInput, ProviderAdapterV2ApplyThreadTitleInput,
    ProviderAdapterV2AwaitBackgroundTasksInput, ProviderAdapterV2AwaitBackgroundTasksResult,
    ProviderAdapterV2EventStream, ProviderAdapterV2EventSubscription,
    ProviderAdapterV2ForkThreadInput, ProviderAdapterV2HasPendingBackgroundWorkForThreadOptions,
    ProviderAdapterV2InjectHistoryInput, ProviderAdapterV2McpApps, ProviderAdapterV2McpSignIn,
    ProviderAdapterV2ReadThreadSnapshotInput, ProviderAdapterV2ResumeThreadInput,
    ProviderAdapterV2RollbackThreadInput, ProviderAdapterV2SessionRuntime,
    ProviderAdapterV2StopSubagentInput, ProviderAdapterV2StopTaskInput,
    ProviderAdapterV2SubagentOutcome, ProviderAdapterV2ThreadSnapshot,
    ProviderAdapterV2UnloadThreadInput,
};
use ortres_provider::provider_options::ModelSelection;
use serde_json::Value;

use super::PROVIDER_INTERRUPT_TIMEOUT_MS;
use super::event_subscribers::EventSubscribers;
use super::fibers::{Interrupt, Stopped};
use super::live_sessions::SessionRuntime;
use super::manager::Manager;
use super::thread_attachment::{BusyTurnInput, adapter_error};

type Answer<T> = BoxFuture<'static, Result<T, ProviderAdapterV2Error>>;

/// The runtime of `decorateRuntime`. Callers keep it past the session's release; its calls then
/// fail with `SessionStopped`.
pub(super) struct ExposedRuntime {
    manager: Arc<Manager>,
    runtime: Arc<SessionRuntime>,
    event_subscribers: Arc<EventSubscribers>,
    provider_session: LiveValue<Value>,
    shared_process_key: LiveValue<String>,
}

impl ExposedRuntime {
    pub(super) fn new(
        manager: &Arc<Manager>,
        runtime: &Arc<SessionRuntime>,
        event_subscribers: &Arc<EventSubscribers>,
    ) -> Arc<Self> {
        Arc::new(Self {
            manager: Arc::clone(manager),
            runtime: Arc::clone(runtime),
            event_subscribers: Arc::clone(event_subscribers),
            provider_session: LiveValue::new(),
            shared_process_key: LiveValue::new(),
        })
    }

    fn stopped(&self) -> ProviderAdapterV2Error {
        ProviderAdapterV2Error::SessionStopped {
            driver: self.runtime.driver.clone(),
        }
    }

    fn call<T: Send + 'static>(
        &self,
        ask: impl FnOnce(&dyn ProviderAdapterV2SessionRuntime) -> Answer<T>,
    ) -> Answer<T> {
        call(&self.runtime, ask)
    }

    /// A call an adapter may lack.
    fn call_optional<T: Send + 'static>(
        &self,
        ask: impl FnOnce(&dyn ProviderAdapterV2SessionRuntime) -> Option<Answer<T>>,
    ) -> Option<Answer<T>> {
        match self.runtime.with(ask) {
            Some(answer) => answer,
            None => {
                let error = self.stopped();
                Some(Box::pin(async move { Err(error) }))
            }
        }
    }

    /// A call that counts as activity of the session.
    fn touch_then<T: Send + 'static>(
        &self,
        ask: impl FnOnce(&dyn ProviderAdapterV2SessionRuntime) -> Answer<T> + Send + 'static,
    ) -> Answer<T> {
        let manager = Arc::clone(&self.manager);
        let runtime = Arc::clone(&self.runtime);
        Box::pin(async move {
            manager.touch_activity(&runtime.provider_session_id, false);
            call(&runtime, ask).await
        })
    }

    /// Loads a provider thread as owned work, since the attach it starts with cleans up.
    fn load<F>(
        &self,
        load: impl FnOnce(Arc<Manager>, Arc<SessionRuntime>, Interrupt) -> F + Send + 'static,
    ) -> Answer<Value>
    where
        F: Future<Output = Result<Value, Stopped<ProviderAdapterV2Error>>> + Send + 'static,
    {
        let manager = Arc::clone(&self.manager);
        let runtime = Arc::clone(&self.runtime);
        (self.manager.owned).run(move |interrupt| async move {
            load(manager, runtime, interrupt)
                .await
                .map_err(adapter_error)
        })
    }

    /// `busyTurn` around a call an adapter may lack.
    fn busy_turn_optional(
        &self,
        input: BusyTurnInput,
        run: impl Fn(&dyn ProviderAdapterV2SessionRuntime) -> Option<Answer<()>> + Send + 'static,
    ) -> Option<Answer<()>> {
        // Only asks whether the adapter has the call: its future does nothing before it is polled.
        if self.runtime.with(|runtime| run(runtime).is_none()) == Some(true) {
            return None;
        }
        let stopped = self.stopped();
        Some(
            (self.manager).busy_turn(&self.runtime, input, move |runtime| {
                match runtime.with(|runtime| run(runtime)).flatten() {
                    Some(answer) => answer,
                    None => Box::pin(async move { Err(stopped) }),
                }
            }),
        )
    }
}

pub(super) fn call<T: Send + 'static>(
    runtime: &SessionRuntime,
    ask: impl FnOnce(&dyn ProviderAdapterV2SessionRuntime) -> Answer<T>,
) -> Answer<T> {
    match runtime.with(ask) {
        Some(answer) => answer,
        None => {
            let driver = runtime.driver.clone();
            Box::pin(async move { Err(ProviderAdapterV2Error::SessionStopped { driver }) })
        }
    }
}

fn busy_turn_input(input: &ProviderAdapterV2TurnInput) -> BusyTurnInput {
    BusyTurnInput {
        thread_id: input.thread_id.clone(),
        provider_thread: input.provider_thread.clone(),
        run_ordinal: input.run_ordinal,
        run_id: input.run_id.clone(),
    }
}

impl ProviderAdapterV2SessionRuntime for ExposedRuntime {
    fn instance_id(&self) -> &str {
        &self.runtime.instance_id
    }

    fn driver(&self) -> &str {
        &self.runtime.driver
    }

    fn provider_session_id(&self) -> &str {
        &self.runtime.provider_session_id
    }

    /// Read live: Pi replaces its session snapshot as metadata changes.
    fn provider_session(&self) -> Value {
        self.runtime.provider_session()
    }

    fn can_resume_after_restart(&self) -> Option<bool> {
        (self
            .runtime
            .with(|runtime| runtime.can_resume_after_restart()))
        .flatten()
    }

    fn shared_process_key(&self) -> Option<&str> {
        let current = self.runtime.shared_process_key()?;
        Some(self.shared_process_key.read(&current))
    }

    fn will_share_process_with(&self, cwd: &str) -> Option<bool> {
        (self
            .runtime
            .with(|runtime| runtime.will_share_process_with(cwd)))
        .flatten()
    }

    fn events(&self) -> ProviderAdapterV2EventStream {
        let subscribers = Arc::clone(&self.event_subscribers);
        Box::pin(stream::StreamExt::flatten(stream::once(async move {
            subscribers.subscribe().events
        })))
    }

    fn subscribe_events(&self) -> Option<Answer<ProviderAdapterV2EventSubscription>> {
        let subscribers = Arc::clone(&self.event_subscribers);
        Some(Box::pin(async move { Ok(subscribers.subscribe()) }))
    }

    fn has_pending_background_work(&self) -> Option<BoxFuture<'static, bool>> {
        (self
            .runtime
            .with(|runtime| runtime.has_pending_background_work()))
        .flatten()
    }

    fn has_pending_background_work_for_thread(
        &self,
        provider_thread: Value,
        options: Option<ProviderAdapterV2HasPendingBackgroundWorkForThreadOptions>,
    ) -> Option<BoxFuture<'static, bool>> {
        let pending = self.runtime.with(|runtime| {
            runtime.has_pending_background_work_for_thread(provider_thread, options)
        });
        pending.flatten()
    }

    fn background_tasks_end_with_process(&self) -> Option<bool> {
        (self
            .runtime
            .with(|runtime| runtime.background_tasks_end_with_process()))
        .flatten()
    }

    fn get_model_context_window(
        &self,
        model_selection: &ModelSelection,
        cwd: Option<&str>,
    ) -> Option<u64> {
        let window =
            (self.runtime).with(|runtime| runtime.get_model_context_window(model_selection, cwd));
        window.flatten()
    }

    fn can_reuse_context_usage(
        &self,
        previous: &ModelSelection,
        next: &ModelSelection,
    ) -> Option<bool> {
        (self
            .runtime
            .with(|runtime| runtime.can_reuse_context_usage(previous, next)))
        .flatten()
    }

    fn normalize_thread_load_model_selection(
        &self,
        selection: ModelSelection,
    ) -> Option<ModelSelection> {
        let normalized =
            (self.runtime).with(|runtime| runtime.normalize_thread_load_model_selection(selection));
        normalized.flatten()
    }

    fn ensure_thread(&self, input: ProviderAdapterV2EnsureThreadInput) -> Answer<Value> {
        self.load(move |manager, runtime, interrupt| {
            manager.ensure_thread(runtime, input, interrupt)
        })
    }

    fn resume_thread(&self, input: ProviderAdapterV2ResumeThreadInput) -> Answer<Value> {
        let app_thread_id = input.provider_thread["appThreadId"].as_str();
        if input.thread_id.is_none() && app_thread_id.is_none() {
            return self.call(|runtime| runtime.resume_thread(input));
        }
        self.load(move |manager, runtime, interrupt| {
            manager.resume_thread(runtime, input, interrupt)
        })
    }

    fn inject_history(&self, input: ProviderAdapterV2InjectHistoryInput) -> Option<Answer<bool>> {
        self.call_optional(|runtime| runtime.inject_history(input))
    }

    fn start_turn(&self, input: ProviderAdapterV2TurnInput) -> Answer<()> {
        let thread_id = input.thread_id.clone();
        let busy = busy_turn_input(&input);
        let manager = Arc::clone(&self.manager);
        let runtime = Arc::clone(&self.runtime);
        let started = manager.busy_turn(&runtime, busy, |runtime| {
            call(runtime, |runtime| runtime.start_turn(input))
        });
        Box::pin(async move {
            manager.clear_prompt_suggestion(&thread_id).await;
            started.await
        })
    }

    fn resume_turn(&self, input: ProviderAdapterV2ResumeTurnInput) -> Option<Answer<()>> {
        let busy = BusyTurnInput {
            thread_id: input.thread_id.clone(),
            provider_thread: input.provider_thread.clone(),
            run_ordinal: input.run_ordinal,
            run_id: input.run_id.clone(),
        };
        self.busy_turn_optional(busy, move |runtime| runtime.resume_turn(input.clone()))
    }

    fn compact_thread(&self, input: ProviderAdapterV2TurnInput) -> Option<Answer<()>> {
        let busy = busy_turn_input(&input);
        self.busy_turn_optional(busy, move |runtime| runtime.compact_thread(input.clone()))
    }

    fn steer_turn(&self, input: ProviderAdapterV2SteerInput) -> Answer<()> {
        self.touch_then(|runtime| runtime.steer_turn(input))
    }

    fn apply_model_selection(
        &self,
        input: ProviderAdapterV2ApplyModelSelectionInput,
    ) -> Option<Answer<()>> {
        self.call_optional(|runtime| runtime.apply_model_selection(input))
    }

    fn apply_thread_title(
        &self,
        input: ProviderAdapterV2ApplyThreadTitleInput,
    ) -> Option<Answer<()>> {
        self.call_optional(|runtime| runtime.apply_thread_title(input))
    }

    fn stop_task(&self, input: ProviderAdapterV2StopTaskInput) -> Option<Answer<()>> {
        self.call_optional(|runtime| runtime.stop_task(input))
    }

    fn await_background_tasks(
        &self,
        input: ProviderAdapterV2AwaitBackgroundTasksInput,
    ) -> Option<Answer<ProviderAdapterV2AwaitBackgroundTasksResult>> {
        self.call_optional(|runtime| runtime.await_background_tasks(input))
    }

    /// A provider starved of memory can stop answering, so no caller may wait on it unbounded.
    fn interrupt_turn(&self, input: ProviderAdapterV2InterruptInput) -> Answer<()> {
        let timeout = ProviderAdapterV2Error::InterruptTimeout {
            driver: self.runtime.driver.clone(),
            provider_thread_id: (input.provider_thread["id"].as_str())
                .unwrap_or_default()
                .to_owned(),
            provider_turn_id: input.provider_turn_id.clone(),
            timeout_ms: PROVIDER_INTERRUPT_TIMEOUT_MS as f64,
        };
        let manager = Arc::clone(&self.manager);
        let interrupted = self.touch_then(|runtime| runtime.interrupt_turn(input));
        Box::pin(async move {
            let interrupted = manager.within(PROVIDER_INTERRUPT_TIMEOUT_MS, interrupted);
            interrupted.await.unwrap_or(Err(timeout))
        })
    }

    fn stop_subagent(
        &self,
        input: ProviderAdapterV2StopSubagentInput,
    ) -> Option<Answer<Option<ProviderAdapterV2SubagentOutcome>>> {
        self.call_optional(|runtime| runtime.stop_subagent(input))
    }

    fn unload_thread(&self, input: ProviderAdapterV2UnloadThreadInput) -> Option<Answer<()>> {
        self.call_optional(|runtime| runtime.unload_thread(input))
    }

    fn respond_to_runtime_request(
        &self,
        input: ProviderAdapterV2RuntimeRequestResponseInput,
    ) -> Answer<()> {
        self.touch_then(|runtime| runtime.respond_to_runtime_request(input))
    }

    fn read_thread_snapshot(
        &self,
        input: ProviderAdapterV2ReadThreadSnapshotInput,
    ) -> Answer<ProviderAdapterV2ThreadSnapshot> {
        self.call(|runtime| runtime.read_thread_snapshot(input))
    }

    fn mcp_apps(&self) -> Option<Arc<dyn ProviderAdapterV2McpApps>> {
        (self.runtime.with(|runtime| runtime.mcp_apps())).flatten()
    }

    fn mcp_sign_in(&self) -> Option<Arc<dyn ProviderAdapterV2McpSignIn>> {
        (self.runtime.with(|runtime| runtime.mcp_sign_in())).flatten()
    }

    fn rollback_thread(
        &self,
        input: ProviderAdapterV2RollbackThreadInput,
    ) -> Answer<ProviderAdapterV2ThreadSnapshot> {
        self.call(|runtime| runtime.rollback_thread(input))
    }

    fn fork_thread(&self, input: ProviderAdapterV2ForkThreadInput) -> Answer<Value> {
        self.load(move |manager, runtime, interrupt| manager.fork_thread(runtime, input, interrupt))
    }
}

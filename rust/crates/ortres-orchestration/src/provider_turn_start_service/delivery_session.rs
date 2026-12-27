//! `makeDeliverySession`: the provider session, whose first turn also delivers pending context.

use std::sync::{Arc, Mutex, PoisonError};

use futures::future::BoxFuture;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::{
    ProviderAdapterV2EnsureThreadInput, ProviderAdapterV2InterruptInput,
    ProviderAdapterV2ResumeTurnInput, ProviderAdapterV2RuntimeRequestResponseInput,
    ProviderAdapterV2SteerInput, ProviderAdapterV2TurnInput, resume_turn_input,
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

use crate::orchestrator::closure::required;

pub(super) type Answer<T> = BoxFuture<'static, Result<T, ProviderAdapterV2Error>>;

/// `startWithHandoffs`; the second argument is `compact`.
pub(super) type StartWithHandoffs =
    Box<dyn FnOnce(ProviderAdapterV2TurnInput, bool) -> Answer<()> + Send>;

type Pending = Arc<Mutex<Option<StartWithHandoffs>>>;

/// The context goes out with the first turn that starts, whether or not that start succeeds. Taking
/// it also frees the records it holds, since the session lives on in the run.
pub(super) struct DeliverySession {
    session: Arc<dyn ProviderAdapterV2SessionRuntime>,
    deliver: Pending,
}

fn take(deliver: &Pending) -> Option<StartWithHandoffs> {
    (deliver.lock().unwrap_or_else(PoisonError::into_inner)).take()
}

impl DeliverySession {
    pub(super) fn new(
        session: Arc<dyn ProviderAdapterV2SessionRuntime>,
        start_with_handoffs: StartWithHandoffs,
    ) -> Self {
        Self {
            session,
            deliver: Arc::new(Mutex::new(Some(start_with_handoffs))),
        }
    }

    fn delivered(&self) -> bool {
        (self.deliver.lock().unwrap_or_else(PoisonError::into_inner)).is_none()
    }

    fn start(&self, input: ProviderAdapterV2TurnInput, compact: bool) -> Answer<()> {
        let session = Arc::clone(&self.session);
        let deliver = Arc::clone(&self.deliver);
        Box::pin(async move {
            if let Some(deliver) = take(&deliver) {
                return deliver(input, compact).await;
            }
            if compact && let Some(compacted) = session.compact_thread(input.clone()) {
                return compacted.await;
            }
            session.start_turn(input).await
        })
    }
}

impl ProviderAdapterV2SessionRuntime for DeliverySession {
    fn start_turn(&self, input: ProviderAdapterV2TurnInput) -> Answer<()> {
        self.start(input, false)
    }

    /// Pending context can prompt a resume, so even a session without native resume takes one.
    fn resume_turn(&self, input: ProviderAdapterV2ResumeTurnInput) -> Option<Answer<()>> {
        // Only asks whether the adapter has the call: its future does nothing before it is polled.
        if self.delivered() && self.session.resume_turn(input.clone()).is_none() {
            let driver = self.driver().to_owned();
            let provider_thread_id = required(&input.provider_thread, "id").to_owned();
            let unsupported = ProviderAdapterV2Error::ResumeUnsupported {
                driver: driver.clone(),
                provider_thread_id: provider_thread_id.clone(),
            };
            let error = ProviderAdapterV2Error::TurnStart {
                driver,
                thread_id: input.thread_id,
                provider_thread_id,
                run_id: input.run_id,
                cause: Some(Box::new(unsupported.to_cause())),
                refused_before_prompt: None,
            };
            return Some(Box::pin(async move { Err(error) }));
        }
        Some(self.start(resume_turn_input(input), false))
    }

    fn compact_thread(&self, input: ProviderAdapterV2TurnInput) -> Option<Answer<()>> {
        self.session.compact_thread(input.clone()).map(drop)?;
        Some(self.start(input, true))
    }

    fn instance_id(&self) -> &str {
        self.session.instance_id()
    }

    fn driver(&self) -> &str {
        self.session.driver()
    }

    fn provider_session_id(&self) -> &str {
        self.session.provider_session_id()
    }

    fn provider_session(&self) -> &Value {
        self.session.provider_session()
    }

    fn can_resume_after_restart(&self) -> Option<bool> {
        self.session.can_resume_after_restart()
    }

    fn shared_process_key(&self) -> Option<&str> {
        self.session.shared_process_key()
    }

    fn will_share_process_with(&self, cwd: &str) -> Option<bool> {
        self.session.will_share_process_with(cwd)
    }

    fn close(&self) -> Option<BoxFuture<'static, ()>> {
        self.session.close()
    }

    fn events(&self) -> ProviderAdapterV2EventStream {
        self.session.events()
    }

    fn subscribe_events(&self) -> Option<Answer<ProviderAdapterV2EventSubscription>> {
        self.session.subscribe_events()
    }

    fn has_pending_background_work(&self) -> Option<BoxFuture<'static, bool>> {
        self.session.has_pending_background_work()
    }

    fn has_pending_background_work_for_thread(
        &self,
        provider_thread: Value,
        options: Option<ProviderAdapterV2HasPendingBackgroundWorkForThreadOptions>,
    ) -> Option<BoxFuture<'static, bool>> {
        (self.session).has_pending_background_work_for_thread(provider_thread, options)
    }

    fn background_tasks_end_with_process(&self) -> Option<bool> {
        self.session.background_tasks_end_with_process()
    }

    fn get_model_context_window(
        &self,
        model_selection: &ModelSelection,
        cwd: Option<&str>,
    ) -> Option<u64> {
        self.session.get_model_context_window(model_selection, cwd)
    }

    fn can_reuse_context_usage(
        &self,
        previous: &ModelSelection,
        next: &ModelSelection,
    ) -> Option<bool> {
        self.session.can_reuse_context_usage(previous, next)
    }

    fn normalize_thread_load_model_selection(
        &self,
        selection: ModelSelection,
    ) -> Option<ModelSelection> {
        (self.session).normalize_thread_load_model_selection(selection)
    }

    fn ensure_thread(&self, input: ProviderAdapterV2EnsureThreadInput) -> Answer<Value> {
        self.session.ensure_thread(input)
    }

    fn resume_thread(&self, input: ProviderAdapterV2ResumeThreadInput) -> Answer<Value> {
        self.session.resume_thread(input)
    }

    fn inject_history(&self, input: ProviderAdapterV2InjectHistoryInput) -> Option<Answer<bool>> {
        self.session.inject_history(input)
    }

    fn steer_turn(&self, input: ProviderAdapterV2SteerInput) -> Answer<()> {
        self.session.steer_turn(input)
    }

    fn apply_model_selection(
        &self,
        input: ProviderAdapterV2ApplyModelSelectionInput,
    ) -> Option<Answer<()>> {
        self.session.apply_model_selection(input)
    }

    fn apply_thread_title(
        &self,
        input: ProviderAdapterV2ApplyThreadTitleInput,
    ) -> Option<Answer<()>> {
        self.session.apply_thread_title(input)
    }

    fn stop_task(&self, input: ProviderAdapterV2StopTaskInput) -> Option<Answer<()>> {
        self.session.stop_task(input)
    }

    fn await_background_tasks(
        &self,
        input: ProviderAdapterV2AwaitBackgroundTasksInput,
    ) -> Option<Answer<ProviderAdapterV2AwaitBackgroundTasksResult>> {
        self.session.await_background_tasks(input)
    }

    fn interrupt_turn(&self, input: ProviderAdapterV2InterruptInput) -> Answer<()> {
        self.session.interrupt_turn(input)
    }

    fn stop_subagent(
        &self,
        input: ProviderAdapterV2StopSubagentInput,
    ) -> Option<Answer<Option<ProviderAdapterV2SubagentOutcome>>> {
        self.session.stop_subagent(input)
    }

    fn unload_thread(&self, input: ProviderAdapterV2UnloadThreadInput) -> Option<Answer<()>> {
        self.session.unload_thread(input)
    }

    fn respond_to_runtime_request(
        &self,
        input: ProviderAdapterV2RuntimeRequestResponseInput,
    ) -> Answer<()> {
        self.session.respond_to_runtime_request(input)
    }

    fn read_thread_snapshot(
        &self,
        input: ProviderAdapterV2ReadThreadSnapshotInput,
    ) -> Answer<ProviderAdapterV2ThreadSnapshot> {
        self.session.read_thread_snapshot(input)
    }

    fn mcp_apps(&self) -> Option<Arc<dyn ProviderAdapterV2McpApps>> {
        self.session.mcp_apps()
    }

    fn mcp_sign_in(&self) -> Option<Arc<dyn ProviderAdapterV2McpSignIn>> {
        self.session.mcp_sign_in()
    }

    fn rollback_thread(
        &self,
        input: ProviderAdapterV2RollbackThreadInput,
    ) -> Answer<ProviderAdapterV2ThreadSnapshot> {
        self.session.rollback_thread(input)
    }

    fn fork_thread(&self, input: ProviderAdapterV2ForkThreadInput) -> Answer<Value> {
        self.session.fork_thread(input)
    }
}

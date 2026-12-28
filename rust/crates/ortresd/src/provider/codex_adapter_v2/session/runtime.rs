//! The adapter and its session as the orchestrator uses them.

use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::{BoxFuture, ready};
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::{
    ProviderAdapterV2EnsureThreadInput, ProviderAdapterV2InterruptInput,
    ProviderAdapterV2OpenSessionInput, ProviderAdapterV2ResumeTurnInput,
    ProviderAdapterV2RuntimeRequestResponseInput, ProviderAdapterV2SteerInput,
    ProviderAdapterV2TurnInput,
};
use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2, ProviderAdapterV2ApplyModelSelectionInput,
    ProviderAdapterV2ApplyThreadTitleInput, ProviderAdapterV2EventStream,
    ProviderAdapterV2ForkThreadInput, ProviderAdapterV2HasPendingBackgroundWorkForThreadOptions,
    ProviderAdapterV2InjectHistoryInput, ProviderAdapterV2McpApps, ProviderAdapterV2McpSignIn,
    ProviderAdapterV2ReadThreadSnapshotInput, ProviderAdapterV2ResumeThreadInput,
    ProviderAdapterV2RollbackThreadInput, ProviderAdapterV2SessionRuntime,
    ProviderAdapterV2ThreadSnapshot, ProviderAdapterV2UnloadThreadInput,
    ProviderSelectionTransitionInput, ProviderSelectionTransitionPlan,
};
use ortres_provider::provider_options::ModelSelection;
use serde_json::Value;

use super::super::{CODEX_PROVIDER, CodexAdapterV2};
use super::{CodexSession, protocol_error};

type Answer<T> = BoxFuture<'static, Result<T, ProviderAdapterV2Error>>;

impl ProviderAdapterV2 for CodexAdapterV2 {
    fn instance_id(&self) -> &str {
        &self.options.instance_id
    }

    fn driver(&self) -> &str {
        CODEX_PROVIDER
    }

    fn checks_version_at_handshake(&self) -> Option<bool> {
        Some(CodexAdapterV2::checks_version_at_handshake(self))
    }

    fn get_capabilities(&self) -> Answer<Value> {
        ready(Ok(self.capabilities().clone())).boxed()
    }

    fn plan_selection_transition(
        &self,
        _: ProviderSelectionTransitionInput,
    ) -> Answer<ProviderSelectionTransitionPlan> {
        let plan = serde_json::to_value(CodexAdapterV2::plan_selection_transition(self));
        ready(plan.map_err(|error| protocol_error(error.to_string()))).boxed()
    }

    fn open_session(
        &self,
        input: ProviderAdapterV2OpenSessionInput,
    ) -> Answer<Arc<dyn ProviderAdapterV2SessionRuntime>> {
        let adapter = self.clone();
        async move {
            let session = CodexAdapterV2::open_session(&adapter, input).await?;
            Ok(Arc::new(CodexSessionRuntime(session)) as Arc<dyn ProviderAdapterV2SessionRuntime>)
        }
        .boxed()
    }

    fn delete_native_thread(&self, native_thread_id: String) -> Option<Answer<()>> {
        let delete = self.delete_native_thread.as_ref()?;
        Some(delete(native_thread_id))
    }
}

/// A session behind `ProviderAdapterV2SessionRuntime`, whose calls outlive the borrow of it.
/// Nothing a call does begins before its future is awaited.
pub struct CodexSessionRuntime(pub Arc<CodexSession>);

impl ProviderAdapterV2SessionRuntime for CodexSessionRuntime {
    fn instance_id(&self) -> &str {
        self.0.instance_id()
    }

    fn driver(&self) -> &str {
        CODEX_PROVIDER
    }

    fn provider_session_id(&self) -> &str {
        self.0.provider_session_id()
    }

    fn provider_session(&self) -> Value {
        self.0.provider_session()
    }

    fn events(&self) -> ProviderAdapterV2EventStream {
        self.0.events()
    }

    fn close(&self) -> Option<BoxFuture<'static, ()>> {
        let session = Arc::clone(&self.0);
        Some(async move { session.close().await }.boxed())
    }

    fn has_pending_background_work(&self) -> Option<BoxFuture<'static, bool>> {
        let session = Arc::clone(&self.0);
        Some(async move { session.has_pending_background_work() }.boxed())
    }

    fn has_pending_background_work_for_thread(
        &self,
        provider_thread: Value,
        _: Option<ProviderAdapterV2HasPendingBackgroundWorkForThreadOptions>,
    ) -> Option<BoxFuture<'static, bool>> {
        let session = Arc::clone(&self.0);
        Some(
            async move { session.has_pending_background_work_for_thread(&provider_thread) }.boxed(),
        )
    }

    /// Exec sessions, background terminals and subagents all live in the app-server process.
    fn background_tasks_end_with_process(&self) -> Option<bool> {
        Some(true)
    }

    fn can_reuse_context_usage(
        &self,
        previous: &ModelSelection,
        next: &ModelSelection,
    ) -> Option<bool> {
        Some(self.0.can_reuse_context_usage(previous, next))
    }

    fn normalize_thread_load_model_selection(
        &self,
        selection: ModelSelection,
    ) -> Option<ModelSelection> {
        Some(self.0.normalize_thread_load_model_selection(selection))
    }

    fn ensure_thread(&self, input: ProviderAdapterV2EnsureThreadInput) -> Answer<Value> {
        let session = Arc::clone(&self.0);
        async move { session.ensure_thread(input).await }.boxed()
    }

    fn resume_thread(&self, input: ProviderAdapterV2ResumeThreadInput) -> Answer<Value> {
        let session = Arc::clone(&self.0);
        async move { session.resume_thread(input).await }.boxed()
    }

    fn inject_history(&self, input: ProviderAdapterV2InjectHistoryInput) -> Option<Answer<bool>> {
        let session = Arc::clone(&self.0);
        Some(async move { session.inject_history(input).await }.boxed())
    }

    fn start_turn(&self, input: ProviderAdapterV2TurnInput) -> Answer<()> {
        let session = Arc::clone(&self.0);
        async move { session.start_turn(input).await }.boxed()
    }

    fn resume_turn(&self, input: ProviderAdapterV2ResumeTurnInput) -> Option<Answer<()>> {
        let session = Arc::clone(&self.0);
        Some(async move { session.resume_turn(input).await }.boxed())
    }

    fn compact_thread(&self, input: ProviderAdapterV2TurnInput) -> Option<Answer<()>> {
        let session = Arc::clone(&self.0);
        Some(async move { session.compact_thread(input).await }.boxed())
    }

    fn steer_turn(&self, input: ProviderAdapterV2SteerInput) -> Answer<()> {
        let session = Arc::clone(&self.0);
        async move { session.steer_turn(input).await }.boxed()
    }

    fn apply_model_selection(
        &self,
        input: ProviderAdapterV2ApplyModelSelectionInput,
    ) -> Option<Answer<()>> {
        let session = Arc::clone(&self.0);
        let apply = async move {
            session.apply_model_selection(input).await;
            Ok(())
        };
        Some(apply.boxed())
    }

    fn apply_thread_title(
        &self,
        input: ProviderAdapterV2ApplyThreadTitleInput,
    ) -> Option<Answer<()>> {
        let session = Arc::clone(&self.0);
        let apply = async move {
            session.apply_thread_title(input).await;
            Ok(())
        };
        Some(apply.boxed())
    }

    fn interrupt_turn(&self, input: ProviderAdapterV2InterruptInput) -> Answer<()> {
        let session = Arc::clone(&self.0);
        async move { session.interrupt_turn(input).await }.boxed()
    }

    fn unload_thread(&self, input: ProviderAdapterV2UnloadThreadInput) -> Option<Answer<()>> {
        let session = Arc::clone(&self.0);
        Some(async move { session.unload_thread(input).await }.boxed())
    }

    fn respond_to_runtime_request(
        &self,
        input: ProviderAdapterV2RuntimeRequestResponseInput,
    ) -> Answer<()> {
        let session = Arc::clone(&self.0);
        async move { session.respond_to_runtime_request(input).await }.boxed()
    }

    fn read_thread_snapshot(
        &self,
        input: ProviderAdapterV2ReadThreadSnapshotInput,
    ) -> Answer<ProviderAdapterV2ThreadSnapshot> {
        let session = Arc::clone(&self.0);
        async move { session.read_thread_snapshot(input).await }.boxed()
    }

    fn mcp_apps(&self) -> Option<Arc<dyn ProviderAdapterV2McpApps>> {
        Some(self.0.mcp())
    }

    fn mcp_sign_in(&self) -> Option<Arc<dyn ProviderAdapterV2McpSignIn>> {
        Some(self.0.mcp())
    }

    fn rollback_thread(
        &self,
        input: ProviderAdapterV2RollbackThreadInput,
    ) -> Answer<ProviderAdapterV2ThreadSnapshot> {
        let session = Arc::clone(&self.0);
        async move { session.rollback_thread(input).await }.boxed()
    }

    fn fork_thread(&self, input: ProviderAdapterV2ForkThreadInput) -> Answer<Value> {
        let session = Arc::clone(&self.0);
        async move { session.fork_thread(input).await }.boxed()
    }
}

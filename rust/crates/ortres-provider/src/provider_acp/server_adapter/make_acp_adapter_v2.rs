#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! Port of `makeAcpAdapterV2` in `packages/provider-acp/src/server/adapter.ts`: the adapter and
//! `openSession`, which joins the parts of this folder.

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::{Value, json};

use super::acp_completed_turn_should_terminalize_tool::{
    AcpMcpContextReader, AcpSharedProcessPoolArgs, acp_shared_process_pool_args, read_capabilities,
};
use super::acp_mcp_call_launcher::{AcpMcpContext, write_acp_mcp_call_launcher};
use super::acp_model_selection_error::{AcpCause, AcpModelSelectionError};
use super::acp_runtime::AcpSharedProcessPoolRef;
use super::acp_session::{
    AcpIdAllocator, AcpSession, AcpSessionFlavor, AcpSessionHost, AcpSessionInput,
    AcpSessionOptions, T3AcpInstructionState,
};
use super::acp_session_parts::{AcpAdapterParts, AcpSessionConfigureError};
use super::acp_session_scope::AcpScope;
use super::can_report_background_work::AcpSessionRuntime;
use super::prompt_inactivity_paused::acp_error_value;
use crate::provider_acp::server_client_terminals::AcpClientTerminalsServices;
use crate::provider_adapter_error::ProviderAdapterV2Error;
use crate::provider_adapter_input::ProviderAdapterV2OpenSessionInput;
use crate::provider_core::selection_transition::acp_selection_transition;
use crate::provider_core::server_provider_adapter::{
    OrchestrationV2ProviderCapabilities, ProviderAdapterV2, ProviderAdapterV2SessionRuntime,
    ProviderSelectionTransitionInput, ProviderSelectionTransitionPlan,
};
use crate::provider_core::server_provider_host::ProviderHostPaths;
use crate::server_acp_session_router::AcpError;
use crate::server_mcp_provider_sessions::McpProviderSessions;
use crate::server_native_acp_mcp_bridge::resolve_native_acp_mcp_bridge;

/// The services `makeAcpAdapterV2` reads from its Effect context.
#[derive(Clone)]
pub struct AcpAdapterV2Services {
    /// The clock, logs, random ids and attachment paths. The adapter answers `read_mcp_context`
    /// and `read_capabilities` itself.
    pub host: Arc<dyn AcpSessionHost>,
    /// `host.paths`.
    pub paths: ProviderHostPaths,
    pub id_allocator: Arc<dyn AcpIdAllocator>,
    pub mcp_sessions: McpProviderSessions,
    pub client_terminals: AcpClientTerminalsServices,
    /// `AcpSessionRuntime.makeSharedProcessPool` (#1202).
    pub make_shared_process_pool:
        Arc<dyn Fn(AcpSharedProcessPoolArgs) -> AcpSharedProcessPoolRef + Send + Sync>,
}

/// The adapter's own `readMcpContext` and `readCapabilities` in front of the given host.
struct AdapterHost {
    inner: Arc<dyn AcpSessionHost>,
    mcp_context: Arc<AcpMcpContextReader>,
    flavor: Arc<AcpSessionFlavor>,
}

impl AcpSessionHost for AdapterHost {
    fn now_ms(&self) -> i64 {
        self.inner.now_ms()
    }
    fn sleep(&self, duration: Duration) -> BoxFuture<'static, ()> {
        self.inner.sleep(duration)
    }
    fn random_uuid(&self) -> String {
        self.inner.random_uuid()
    }
    fn cwd(&self) -> String {
        self.inner.cwd()
    }
    fn href(&self, url: &str) -> Option<String> {
        self.inner.href(url)
    }
    fn log_info(&self, message: &str, annotations: Value) {
        self.inner.log_info(message, annotations);
    }
    fn log_warning(&self, message: &str, annotations: Value) {
        self.inner.log_warning(message, annotations);
    }
    fn log_error(&self, message: &str, annotations: Value) {
        self.inner.log_error(message, annotations);
    }
    fn t3_acp_prompt_with_instructions(
        &self,
        prompt: &str,
        state: T3AcpInstructionState,
        previous_state: Option<T3AcpInstructionState>,
        user_request_first: bool,
    ) -> String {
        self.inner.t3_acp_prompt_with_instructions(
            prompt,
            state,
            previous_state,
            user_request_first,
        )
    }
    fn resolve_attachment_path(&self, attachment: &Value) -> Option<String> {
        self.inner.resolve_attachment_path(attachment)
    }
    fn resolve_extracted_text_path(&self, path: &str) -> Option<String> {
        self.inner.resolve_extracted_text_path(path)
    }
    fn read_mcp_context(&self, thread_id: Option<String>) -> BoxFuture<'static, AcpMcpContext> {
        let reader = Arc::clone(&self.mcp_context);
        Box::pin(async move { reader.read_mcp_context(thread_id.as_deref()).await })
    }
    fn read_capabilities(&self) -> BoxFuture<'static, Value> {
        let flavor = Arc::clone(&self.flavor);
        Box::pin(async move {
            read_capabilities(&flavor.capabilities, flavor.supports_native_goals.as_ref()).await
        })
    }
}

/// What `makeAcpAdapterV2` returns.
pub struct AcpAdapterV2 {
    options: AcpSessionOptions,
    host: Arc<dyn AcpSessionHost>,
    services: AcpAdapterV2Services,
    shared_processes: Option<AcpSharedProcessPoolRef>,
}

/// `makeAcpAdapterV2`.
pub async fn make_acp_adapter_v2(
    options: AcpSessionOptions,
    services: AcpAdapterV2Services,
) -> AcpAdapterV2 {
    let flavor = Arc::clone(&options.flavor);
    let mcp_context = AcpMcpContextReader {
        self_invocation: options.self_invocation.clone(),
        mcp_over_http: flavor.mcp_over_http,
        defer_mcp_tools: flavor.defer_mcp_tools,
        supports_multiple_sessions_per_process: flavor.supports_multiple_sessions_per_process,
        call_launcher: write_acp_mcp_call_launcher(&services.paths.state_dir, cfg!(windows)).await,
        native_bridge: resolve_native_acp_mcp_bridge(),
        base_dir: services.paths.base_dir.clone(),
        mcp_sessions: services.mcp_sessions.clone(),
    };
    let shared_processes = acp_shared_process_pool_args(
        &options.instance_id,
        flavor.supports_multiple_sessions_per_process,
        flavor.shared_process_needs_distinct_directories,
    )
    .map(|args| (services.make_shared_process_pool)(args));
    AcpAdapterV2 {
        host: Arc::new(AdapterHost {
            inner: Arc::clone(&services.host),
            mcp_context: Arc::new(mcp_context),
            flavor,
        }),
        options,
        services,
        shared_processes,
    }
}

/// Every session reads the adapter's one `options` object.
fn share_options(options: &AcpSessionOptions) -> AcpSessionOptions {
    AcpSessionOptions {
        instance_id: options.instance_id.clone(),
        flavor: Arc::clone(&options.flavor),
        self_invocation: options.self_invocation.clone(),
        client_terminals: options.client_terminals.clone(),
        native_logging: options.native_logging.clone(),
        continuation_requests: options.continuation_requests.clone(),
        test_hooks: options.test_hooks.clone(),
    }
}

/// Closes the scope of a session that never opened; TypeScript's caller closes it.
struct CloseUnlessOpened(Option<AcpScope>);

impl CloseUnlessOpened {
    fn opened(mut self) {
        drop(self.0.take());
    }
}

impl Drop for CloseUnlessOpened {
    fn drop(&mut self) {
        if let (Some(scope), Ok(runtime)) = (self.0.take(), tokio::runtime::Handle::try_current()) {
            runtime.spawn(async move { scope.close().await });
        }
    }
}

async fn open_acp_session(
    input: AcpSessionInput,
) -> Result<Arc<dyn ProviderAdapterV2SessionRuntime>, AcpSessionConfigureError> {
    let session = AcpSession::open(input).await;
    session.add_runtime_scope_finalizer().await;
    let unset_option_defaults = session.initial_start().await?;
    session.open_provider_session(unset_option_defaults).await?;
    session.add_session_finalizer().await;
    Ok(Arc::new(AcpSessionRuntime::new(session)))
}

impl AcpAdapterV2 {
    /// `openSession` in a scope that the caller closes, also when this fails.
    pub fn open_session_in(
        &self,
        input: ProviderAdapterV2OpenSessionInput,
        session_scope: AcpScope,
    ) -> BoxFuture<'static, Result<Arc<dyn ProviderAdapterV2SessionRuntime>, ProviderAdapterV2Error>>
    {
        let options = share_options(&self.options);
        let host = Arc::clone(&self.host);
        let services = self.services.clone();
        let shared_processes = self.shared_processes.clone();
        Box::pin(async move {
            let flavor = Arc::clone(&options.flavor);
            let provider_session_id = input.provider_session_id.clone();
            let mcp_context = host.read_mcp_context(Some(input.thread_id.clone())).await;
            open_acp_session(AcpSessionInput {
                options,
                input,
                initial_process_environment: mcp_context.process_environment,
                host,
                id_allocator: services.id_allocator,
                mcp_sessions: services.mcp_sessions,
                shared_processes,
                client_terminals_services: services.client_terminals,
                parts: Arc::new(AcpAdapterParts),
                session_scope,
            })
            .await
            .map_err(|error| {
                // Unwrapped, so that `requiresSignIn` still finds the error it knows.
                let cause: &AcpCause = match &error {
                    AcpSessionConfigureError::Acp(error) => error,
                    AcpSessionConfigureError::ModelSelection(error) => error,
                };
                let open_cause = open_cause(&error);
                let requires_sign_in = flavor
                    .requires_sign_in
                    .as_ref()
                    .is_some_and(|requires| requires(cause));
                ProviderAdapterV2Error::OpenSession {
                    driver: flavor.driver.clone(),
                    provider_session_id,
                    requires_sign_in: requires_sign_in.then_some(true),
                    cause: Some(Box::new(open_cause)),
                }
            })
        })
    }
}

/// The `cause` of a failed open, which `knownProviderFailureMessage` reads.
fn open_cause(error: &AcpSessionConfigureError) -> Value {
    match error {
        AcpSessionConfigureError::Acp(error) => acp_error_value(error),
        AcpSessionConfigureError::ModelSelection(error) => json!({
            "_tag": AcpModelSelectionError::TAG,
            "message": error.to_string(),
            "model": error.model,
            "cause": match error.cause.downcast_ref::<AcpError>() {
                Some(cause) => acp_error_value(cause),
                None => json!({ "message": error.cause.to_string() }),
            },
        }),
    }
}

impl ProviderAdapterV2 for AcpAdapterV2 {
    fn instance_id(&self) -> &str {
        &self.options.instance_id
    }

    fn driver(&self) -> &str {
        &self.options.flavor.driver
    }

    fn supports_shared_processes(&self) -> Option<bool> {
        Some(self.shared_processes.is_some())
    }

    fn checks_version_at_handshake(&self) -> Option<bool> {
        Some(self.options.flavor.checks_version_at_handshake)
    }

    fn get_capabilities(
        &self,
    ) -> BoxFuture<'static, Result<OrchestrationV2ProviderCapabilities, ProviderAdapterV2Error>>
    {
        let capabilities = self.host.read_capabilities();
        Box::pin(async move { Ok(capabilities.await) })
    }

    fn plan_selection_transition(
        &self,
        input: ProviderSelectionTransitionInput,
    ) -> BoxFuture<'static, Result<ProviderSelectionTransitionPlan, ProviderAdapterV2Error>> {
        let plan = serde_json::from_value(input)
            .map(acp_selection_transition)
            .and_then(serde_json::to_value)
            .map_err(|error| ProviderAdapterV2Error::Protocol {
                driver: self.driver().to_owned(),
                detail: error.to_string(),
                reason: None,
                payload: None,
                cause: None,
            });
        Box::pin(std::future::ready(plan))
    }

    fn open_session(
        &self,
        input: ProviderAdapterV2OpenSessionInput,
    ) -> BoxFuture<'static, Result<Arc<dyn ProviderAdapterV2SessionRuntime>, ProviderAdapterV2Error>>
    {
        let session_scope = AcpScope::make();
        let unopened = CloseUnlessOpened(Some(session_scope.clone()));
        let opening = self.open_session_in(input, session_scope);
        Box::pin(async move {
            let session = opening.await?;
            unopened.opened();
            Ok(session)
        })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    //! The TypeScript cases that need the whole adapter. A scripted runtime stands in for the
    //! agent process those cases start, so what they assert about the wire is asserted here about
    //! the runtime's calls.

    use std::any::Any;
    use std::collections::VecDeque;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    use futures::stream::BoxStream;
    use futures::{FutureExt, StreamExt};
    use pretty_assertions::assert_eq;

    use super::super::acp_model_selection_error::{AcpEffect, AcpPromptOutcomeFailure};
    use super::super::acp_negotiated_flag::{
        AcpAdapterV2SubagentUpdate, AcpAdapterV2TestHooks, AcpNegotiatedFlag,
        AcpSubagentUpdateStatus, acp_provider_capabilities_v2,
    };
    use super::super::acp_runtime::{AcpRuntimeRef, AcpSharedProcessPool};
    use super::super::acp_session_scope::lock;
    use super::super::acp_session_test_support::{
        RecordingRuntime, ScriptedPrompt, TestHost, TestIds, open_session_input, turn_input,
    };
    use super::super::node_status::{AcpDeferred, PromptOutcomeCheck};
    use super::super::{AcpAdapterV2RuntimeInput, AcpMcpServer};
    use super::*;
    use crate::acp_session_config::AcpSessionModeState;
    use crate::acp_tool_call::AcpToolCallStatus;
    use crate::provider_acp_registry::server_probe::acp_registry_probe_result::AcpSessionRuntimeStartResult;
    use crate::provider_adapter_input::*;
    use crate::provider_core::server_provider_adapter::{
        ProviderAdapterV2ReadThreadSnapshotInput, ProviderAdapterV2RollbackTarget,
        ProviderAdapterV2RollbackThreadInput,
    };
    use crate::server_acp_session_runtime::AcpProcessGroupTerminationError;
    use crate::server_mcp_provider_sessions::make as make_mcp_sessions;
    use crate::server_mcp_session::McpProviderSessionConfig;
    use ortres_shared::node_runtime::SelfInvocation;

    mod background;
    mod grok;
    mod instructions;
    mod messages;
    mod session_config;
    mod session_lifecycle;
    mod steering;

    type Started = Result<AcpSessionRuntimeStartResult, AcpError>;
    type Terminated = Option<Result<(), AcpProcessGroupTerminationError>>;
    type Input = AcpAdapterV2RuntimeInput<AcpSharedProcessPoolRef>;
    type Prepare = Arc<dyn Fn(&RecordingRuntime, usize) + Send + Sync>;

    const MINUTE: Duration = Duration::from_secs(60);

    /// `makeRuntime` that starts scripted agents.
    #[derive(Default)]
    struct Agents {
        natives: Mutex<Vec<Arc<RecordingRuntime>>>,
        inputs: Mutex<Vec<Input>>,
    }

    impl Agents {
        fn native(&self, index: usize) -> Arc<RecordingRuntime> {
            Arc::clone(&lock(&self.natives)[index])
        }

        fn count(&self) -> usize {
            lock(&self.natives).len()
        }

        /// The names of every runtime's calls that carry arguments, such as `prompt`.
        fn sent(&self) -> Vec<&'static str> {
            lock(&self.natives)
                .iter()
                .flat_map(|native| {
                    lock(&native.sent)
                        .iter()
                        .map(|(name, _)| *name)
                        .collect::<Vec<_>>()
                })
                .collect()
        }

        fn prompts(&self) -> Vec<Value> {
            lock(&self.natives)
                .iter()
                .flat_map(|native| {
                    lock(&native.sent)
                        .iter()
                        .filter(|(name, _)| *name == "prompt")
                        .map(|(_, payload)| payload.clone())
                        .collect::<Vec<_>>()
                })
                .collect()
        }

        /// The agent process of the `index`th runtime exits.
        async fn exit(&self, index: usize) {
            let on_termination = Arc::clone(&lock(&self.inputs)[index].on_termination);
            on_termination(exited()).await;
            self.native(index).exited.succeed(());
        }
    }

    fn exited() -> AcpError {
        AcpError::transport("Injected unexpected writer termination", "test")
    }

    fn started(session_id: &str) -> AcpSessionRuntimeStartResult {
        AcpSessionRuntimeStartResult {
            session_id: session_id.to_owned(),
            initialize_result: json!({
                "protocolVersion": 1,
                "agentCapabilities": {
                    "loadSession": true,
                    "sessionCapabilities": { "resume": {}, "close": {} },
                },
            }),
            session_setup_result: json!({}),
        }
    }

    fn answer(answer: Result<Value, AcpError>) -> ScriptedPrompt {
        ScriptedPrompt {
            updates: vec![],
            permission: None,
            gate: None,
            answer,
            outlives_exit: false,
        }
    }

    fn ended() -> Result<Value, AcpError> {
        Ok(json!({ "stopReason": "end_turn" }))
    }

    /// The `session/update` params of `update`.
    fn in_session(update: Value) -> Value {
        json!({ "sessionId": "mock-session-1", "update": update })
    }

    fn message(text: &str) -> Value {
        in_session(json!({
            "sessionUpdate": "agent_message_chunk",
            "content": { "type": "text", "text": text },
        }))
    }

    /// `T3_ACP_HANG_PROMPT_FOREVER`.
    fn hanging() -> ScriptedPrompt {
        ScriptedPrompt {
            gate: Some(AcpDeferred::new()),
            ..answer(ended())
        }
    }

    fn internal_error(text: &str) -> AcpError {
        AcpError {
            code: -32603,
            ..AcpError::invalid_params(text)
        }
    }

    fn tracked_tool(update: &str, status: &str) -> Value {
        json!({
            "sessionId": "mock-session-1",
            "update": {
                "sessionUpdate": update,
                "toolCallId": "tracked-tool-call",
                "title": "Tracked",
                "kind": "execute",
                "status": status,
            },
        })
    }

    /// `T3_ACP_EMIT_TRACKED_TOOL_CALL_KIND_THEN_HANG`.
    fn tool_then_hang() -> ScriptedPrompt {
        ScriptedPrompt {
            updates: vec![tracked_tool("tool_call_update", "pending")],
            ..hanging()
        }
    }

    fn play(native: &RecordingRuntime, prompt: ScriptedPrompt) {
        lock(&native.prompts).push_back(prompt);
    }

    /// Answers that come after the ones a test queued.
    fn serve(native: &RecordingRuntime, session_id: &str) {
        for _ in 0..200 {
            let calls = &native.calls;
            calls.queue::<Started>("start", Ok(started(session_id)));
            calls.queue::<Started>("load_session", Ok(started(session_id)));
            calls.queue::<Started>("resume_session", Ok(started(session_id)));
            calls.queue::<Option<AcpSessionModeState>>("get_mode_state", None);
            calls.queue::<Vec<Value>>("get_config_options", vec![]);
            calls.queue::<Option<String>>("shared_process_key", None);
            calls.queue::<Result<Value, AcpError>>("close_session", Ok(json!({})));
            calls.queue::<Result<(), AcpError>>("cancel", Ok(()));
            calls.queue::<Terminated>("terminate_process_group", Some(Ok(())));
            play(
                native,
                ScriptedPrompt {
                    updates: vec![message("Done.")],
                    ..answer(ended())
                },
            );
        }
    }

    struct Harness {
        adapter: AcpAdapterV2,
        host: Arc<TestHost>,
        agents: Arc<Agents>,
        mcp_sessions: McpProviderSessions,
        state_dir: tempfile::TempDir,
    }

    /// `prepare` gets each new runtime and its number, counted from 1.
    async fn adapter(
        configure: impl FnOnce(&mut AcpSessionFlavor),
        prepare: impl Fn(&RecordingRuntime, usize) + Send + Sync + 'static,
    ) -> Harness {
        adapter_with(configure, prepare, |_| {}).await
    }

    async fn adapter_with(
        configure: impl FnOnce(&mut AcpSessionFlavor),
        prepare: impl Fn(&RecordingRuntime, usize) + Send + Sync + 'static,
        adjust: impl FnOnce(&mut AcpSessionOptions),
    ) -> Harness {
        let agents = Arc::new(Agents::default());
        let prepare: Prepare = Arc::new(prepare);
        let make = Arc::clone(&agents);
        let mut flavor = AcpSessionFlavor::new(
            "test".to_owned(),
            acp_provider_capabilities_v2(),
            Arc::new(move |input: Input| {
                let native = Arc::new(RecordingRuntime::default());
                lock(&native.on_outgoing_response).clone_from(&input.on_outgoing_response);
                let mut natives = lock(&make.natives);
                natives.push(Arc::clone(&native));
                prepare(&native, natives.len());
                serve(&native, "mock-session-1");
                lock(&make.inputs).push(input);
                let native: AcpRuntimeRef = native;
                Box::pin(std::future::ready(Ok(native)))
            }),
        );
        configure(&mut flavor);
        let mut options = AcpSessionOptions {
            instance_id: "instance".to_owned(),
            flavor: Arc::new(flavor),
            self_invocation: SelfInvocation {
                command: "t3".to_owned(),
                entrypoint: None,
            },
            client_terminals: None,
            native_logging: None,
            continuation_requests: None,
            test_hooks: None,
        };
        adjust(&mut options);
        let host = Arc::new(TestHost::default());
        let mcp_sessions = make_mcp_sessions();
        let state_dir = tempfile::tempdir().unwrap();
        let path = state_dir.path().to_string_lossy().into_owned();
        let adapter = make_acp_adapter_v2(
            options,
            AcpAdapterV2Services {
                host: host.clone(),
                paths: ProviderHostPaths {
                    cwd: path.clone(),
                    base_dir: path.clone(),
                    state_dir: path.clone(),
                    provider_status_cache_dir: path.clone(),
                    attachments_dir: path,
                },
                id_allocator: Arc::new(TestIds),
                mcp_sessions: mcp_sessions.clone(),
                client_terminals: AcpClientTerminalsServices::live(),
                make_shared_process_pool: Arc::new(|args| Arc::new(Pool(args))),
            },
        )
        .await;
        Harness {
            adapter,
            host,
            agents,
            mcp_sessions,
            state_dir,
        }
    }

    struct Pool(AcpSharedProcessPoolArgs);

    impl AcpSharedProcessPool for Pool {
        fn can_join(&self, _key: &str, _cwd: &str) -> bool {
            false
        }
    }

    type Events = BoxStream<
        'static,
        Result<crate::adapter_event::ProviderAdapterV2Event, ProviderAdapterV2Error>,
    >;

    struct Open {
        runtime: Arc<dyn ProviderAdapterV2SessionRuntime>,
        events: Events,
        thread: Value,
        host: Arc<TestHost>,
        agents: Arc<Agents>,
        approval_required: bool,
    }

    fn open_input(resume: Option<&str>) -> ProviderAdapterV2OpenSessionInput {
        ProviderAdapterV2OpenSessionInput {
            initial_native_thread_id: resume.map(str::to_owned),
            ..open_session_input()
        }
    }

    fn ensure(existing: Option<Value>, force: bool) -> ProviderAdapterV2EnsureThreadInput {
        let input = turn_input();
        ProviderAdapterV2EnsureThreadInput {
            thread_id: "thread".to_owned(),
            title: None,
            model_selection: input.model_selection,
            runtime_policy: input.runtime_policy,
            provider_session_id: None,
            existing_provider_thread: existing,
            force_new_native_thread: force.then_some(true),
        }
    }

    /// Fails a test that would hang.
    async fn soon<T>(future: impl Future<Output = T>) -> T {
        tokio::time::timeout(Duration::from_secs(20), future)
            .await
            .expect("the session did not get there")
    }

    /// Lets tasks go on until they wait. Not enough before `advance` when a spawned step reads
    /// files, as loading a session does: the disk decides when it goes on. See
    /// [`Open::sleeps_for`].
    async fn settle() {
        for _ in 0..200 {
            tokio::task::yield_now().await;
        }
    }

    impl Harness {
        async fn open(&self, resume: Option<&str>) -> Open {
            let runtime = soon(self.adapter.open_session(open_input(resume)))
                .await
                .unwrap();
            let events = runtime.events();
            let thread = soon(runtime.ensure_thread(ensure(None, false)))
                .await
                .unwrap();
            Open {
                runtime,
                events,
                thread,
                host: Arc::clone(&self.host),
                agents: Arc::clone(&self.agents),
                approval_required: false,
            }
        }
    }

    /// `makePromptInactivityHarness`.
    async fn inactivity(
        configure: impl FnOnce(&mut AcpSessionFlavor),
        prepare: impl Fn(&RecordingRuntime, usize) + Send + Sync + 'static,
    ) -> Open {
        adapter(
            |flavor| {
                flavor.prompt_inactivity_timeout = Some(15 * MINUTE);
                configure(flavor);
            },
            prepare,
        )
        .await
        .open(None)
        .await
    }

    impl Open {
        async fn start_in(
            &self,
            thread: &Value,
            ordinal: u64,
        ) -> Result<(), ProviderAdapterV2Error> {
            let mut input = json!(turn_input());
            input["providerThread"] = thread.clone();
            input["runOrdinal"] = json!(ordinal);
            input["providerTurnOrdinal"] = json!(ordinal);
            if self.approval_required {
                input["runtimePolicy"]["runtimeMode"] = json!("approval-required");
            }
            soon(
                self.runtime
                    .start_turn(serde_json::from_value(input).unwrap()),
            )
            .await
        }

        async fn start(&self, ordinal: u64) {
            self.start_in(&self.thread, ordinal).await.unwrap();
        }

        /// The input of a turn, for a test to change.
        fn turn_json(&self, ordinal: u64) -> Value {
            let mut input = json!(turn_input());
            input["providerThread"] = self.thread.clone();
            input["runOrdinal"] = json!(ordinal);
            input["providerTurnOrdinal"] = json!(ordinal);
            input
        }

        async fn start_json(&self, input: Value) {
            let input = serde_json::from_value(input).unwrap();
            soon(self.runtime.start_turn(input)).await.unwrap();
        }

        /// The events of a whole turn that sends `text`.
        async fn run_text(&mut self, ordinal: u64, text: &str) -> Vec<Value> {
            let mut input = self.turn_json(ordinal);
            input["message"]["text"] = json!(text);
            self.start_json(input).await;
            self.until(|event| event["type"] == "turn.terminal").await
        }

        /// A turn still running makes the next start fail, without waiting on time.
        async fn next_turn_rejected(&self, ordinal: u64) -> bool {
            self.start_in(&self.thread, ordinal).await.is_err()
        }

        /// `TestClock.adjust`: every sleeper on the way wakes at its own time. One long jump would
        /// look like a computer that slept.
        async fn advance(&self, duration: Duration) {
            let mut left = duration;
            settle().await;
            while !left.is_zero() {
                let step = self.host.next_wake().map_or(left, |wake| wake.min(left));
                self.host.advance(step);
                left -= step;
                settle().await;
            }
        }

        /// Waits until the session has begun to sleep for `duration`.
        async fn sleeps_for(&self, duration: Duration) {
            soon(async {
                while !lock(&self.host.sleeps).contains(&duration) {
                    tokio::task::yield_now().await;
                }
            })
            .await;
        }

        async fn next(&mut self) -> Value {
            let event = soon(self.events.next()).await.unwrap().unwrap();
            serde_json::to_value(event).unwrap()
        }

        async fn until(&mut self, matches: impl Fn(&Value) -> bool) -> Vec<Value> {
            let mut seen = Vec::new();
            loop {
                seen.push(self.next().await);
                if seen.last().is_some_and(&matches) {
                    return seen;
                }
            }
        }

        async fn terminal(&mut self) -> Value {
            self.until(|event| event["type"] == "turn.terminal")
                .await
                .pop()
                .unwrap()
        }

        async fn emit_update(&self, notification: Value) {
            let native = self.agents.native(self.agents.count() - 1);
            native.update_handler().unwrap()(notification)
                .await
                .unwrap();
        }

        fn interrupt(&self, turn_id: &str, restart: bool) -> ProviderAdapterV2InterruptInput {
            ProviderAdapterV2InterruptInput {
                provider_thread: self.thread.clone(),
                provider_turn_id: turn_id.to_owned(),
                request_runtime_restart: restart.then_some(true),
            }
        }
    }

    fn native_id(thread: &Value) -> &str {
        thread["nativeThreadRef"]["nativeId"].as_str().unwrap()
    }

    fn tool_statuses(events: &[Value]) -> Vec<Value> {
        events
            .iter()
            .filter(|event| is_tracked_tool(event))
            .map(|event| event["turnItem"]["status"].clone())
            .collect()
    }

    fn is_tracked_tool(event: &Value) -> bool {
        event["type"] == "turn_item.updated"
            && event["turnItem"]["nativeItemRef"]["nativeId"] == "tracked-tool-call"
    }

    fn rollback(thread: Value) -> ProviderAdapterV2RollbackThreadInput {
        ProviderAdapterV2RollbackThreadInput {
            provider_thread: thread,
            target: ProviderAdapterV2RollbackTarget::ThreadStart {
                checkpoint_id: "checkpoint".to_owned(),
                app_run_ordinal: 0,
            },
            provider_thread_turns: vec![],
        }
    }

    #[tokio::test]
    async fn describes_the_adapter() {
        let harness = adapter(|_| {}, |_, _| {}).await;
        let adapter = &harness.adapter;
        assert_eq!(
            (adapter.instance_id(), adapter.driver()),
            ("instance", "test")
        );
        assert_eq!(adapter.supports_shared_processes(), Some(false));
        assert_eq!(adapter.checks_version_at_handshake(), Some(false));
        assert_eq!(
            adapter.get_capabilities().await.unwrap(),
            acp_provider_capabilities_v2()
        );
        let transition = |model: &str| {
            adapter.plan_selection_transition(json!({
                "current": { "instanceId": "instance", "model": "a" },
                "target": { "instanceId": "instance", "model": model },
                "sessionCapabilities": {},
            }))
        };
        assert_eq!(
            transition("a").await.unwrap(),
            json!({ "type": "apply_on_next_turn" })
        );
        assert_eq!(transition("b").await.unwrap()["type"], "reject");
        assert!(adapter.plan_selection_transition(json!({})).await.is_err());
        let launcher = harness
            .state_dir
            .path()
            .join("acp")
            .join("acp-mcp-call.cmd");
        assert_eq!(launcher.exists(), cfg!(windows));
    }

    #[tokio::test]
    async fn sessions_of_a_shared_process_agent_get_one_pool() {
        let harness = adapter(
            |flavor| {
                flavor.supports_multiple_sessions_per_process = true;
                flavor.shared_process_needs_distinct_directories = Some(true);
            },
            |_, _| {},
        )
        .await;
        assert_eq!(harness.adapter.supports_shared_processes(), Some(true));
        let _open = harness.open(None).await;
        let pool: Arc<dyn Any + Send + Sync> = lock(&harness.agents.inputs)[0]
            .shared_processes
            .clone()
            .unwrap();
        let pool = pool
            .downcast::<Pool>()
            .unwrap_or_else(|_| panic!("another pool"));
        assert!(pool.0.isolate_directories && pool.0.name.contains("instance"));
    }

    #[tokio::test]
    async fn a_session_that_cannot_open_is_closed_and_may_need_a_sign_in() {
        for signed_out in [true, false] {
            let harness = adapter(
                |flavor| {
                    flavor.requires_sign_in = Some(Arc::new(move |cause| {
                        signed_out
                            && cause
                                .downcast_ref::<AcpError>()
                                .is_some_and(|error| error.error_message == "no")
                    }));
                },
                |native, _| {
                    native
                        .calls
                        .queue::<Started>("start", Err(AcpError::invalid_params("no")));
                },
            )
            .await;
            let opened = harness.adapter.open_session(open_input(None)).await;
            assert_eq!(
                opened.err(),
                Some(ProviderAdapterV2Error::OpenSession {
                    driver: "test".to_owned(),
                    provider_session_id: "provider-session".to_owned(),
                    requires_sign_in: signed_out.then_some(true),
                    cause: Some(Box::new(acp_error_value(&AcpError::invalid_params("no")))),
                })
            );
            settle().await;
            assert!(harness.agents.native(0).calls.calls().contains(&"dispose"));
        }
    }

    fn outcome(
        failure: &Value,
        disposition: &str,
        resume_with: Option<&str>,
    ) -> AcpPromptOutcomeFailure {
        AcpPromptOutcomeFailure {
            failure: serde_json::from_value(failure.clone()).unwrap(),
            thread_disposition: serde_json::from_value(json!(disposition)).unwrap(),
            resume_with: resume_with.map(str::to_owned),
        }
    }

    fn prompt_text(payload: &Value) -> String {
        let texts: Vec<_> = payload["prompt"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|block| block["text"].as_str())
            .collect();
        texts.join("\n")
    }

    // 1246
    #[tokio::test]
    async fn reports_per_turn_usage_unavailable_on_a_continuation_turn_that_never_prompts() {
        let harness = adapter_with(
            |flavor| {
                flavor.reports_per_turn_prompt_usage = true;
                flavor.enable_post_settle_continuation = Some(AcpNegotiatedFlag::Fixed(true));
            },
            |native, _| {
                for (input, output) in [(60, 15), (130, 30)] {
                    play(
                        native,
                        answer(Ok(json!({
                            "stopReason": "end_turn",
                            "usage": {
                                "inputTokens": input,
                                "outputTokens": output,
                                "totalTokens": input + output,
                            },
                        }))),
                    );
                }
            },
            |options| {
                options.continuation_requests =
                    Some(Arc::new(|_| Box::pin(std::future::ready(()))));
            },
        )
        .await;
        let mut open = harness.open(None).await;
        let complete = |input: u64, output: u64| {
            json!({
                "usageScope": "main_agent",
                "usageStatus": "complete",
                "hasSubagents": false,
                "inputTokens": input,
                "outputTokens": output,
            })
        };
        let unavailable = json!({
            "usageScope": "main_agent",
            "usageStatus": "unavailable",
            "hasSubagents": false,
        });
        for (ordinal, expected) in [
            (1, complete(60, 15)),
            (2, unavailable),
            (3, complete(130, 30)),
        ] {
            let mut input = json!(turn_input());
            input["providerThread"] = open.thread.clone();
            input["runOrdinal"] = json!(ordinal);
            input["providerTurnOrdinal"] = json!(ordinal);
            if ordinal == 2 {
                input["message"]["createdBy"] = json!("agent");
                input["message"]["creationSource"] = json!("provider");
                input["message"]["text"] = json!("Background task completed.");
            }
            soon(
                open.runtime
                    .start_turn(serde_json::from_value(input).unwrap()),
            )
            .await
            .unwrap();
            settle().await;
            if ordinal == 2 {
                open.advance(MINUTE).await;
            }
            let events = open.until(|event| event["type"] == "turn.terminal").await;
            let completed = events
                .iter()
                .find(|event| {
                    event["type"] == "provider_turn.updated"
                        && event["providerTurn"]["status"] == "completed"
                })
                .unwrap();
            assert_eq!(completed["providerTurn"]["turnTokenUsage"], expected);
        }
        assert_eq!(open.agents.prompts().len(), 2);
    }

    // 1365
    #[tokio::test]
    async fn fails_an_end_turn_the_outcome_check_rejects_and_restarts_before_the_next_turn() {
        let quota = json!({
            "class": "usage_limit",
            "message": "Quota reached.",
            "code": "RESOURCE_EXHAUSTED",
            "retryable": true,
            "resetAt": "2030-01-01T00:00:00.000Z",
        });
        let poisoned = json!({
            "class": "provider_error",
            "message": "Saved history is unusable.",
            "code": "INVALID_THINKING_SIGNATURE",
            "retryable": true,
        });
        let checking = AcpDeferred::new();
        let release = AcpDeferred::new();
        let watched = Arc::new(Mutex::new(Vec::<String>::new()));
        let watch: Arc<dyn Fn(String) -> PromptOutcomeCheck + Send + Sync> = {
            let (watched, quota, poisoned) =
                (Arc::clone(&watched), quota.clone(), poisoned.clone());
            let (checking, release) = (checking.clone(), release.clone());
            Arc::new(move |session_id| {
                let mut watched = lock(&watched);
                watched.push(session_id);
                let count = watched.len();
                let (quota, poisoned) = (quota.clone(), poisoned.clone());
                let (checking, release) = (checking.clone(), release.clone());
                Arc::new(move |_, _| {
                    let outcome = match count {
                        1 => Some(outcome(&quota, "reusable", None)),
                        2 => None,
                        _ => Some(outcome(&poisoned, "broken", None)),
                    };
                    let (checking, release) = (checking.clone(), release.clone());
                    Box::pin(async move {
                        if count == 4 {
                            checking.succeed(());
                            release.wait().await;
                        }
                        outcome
                    })
                })
            })
        };
        let harness = adapter(
            |flavor| {
                flavor.watch_prompt_outcome = Some(Arc::new(move |session_id| {
                    Box::pin(std::future::ready(watch(session_id)))
                }));
            },
            |_, _| {},
        )
        .await;
        let mut open = harness.open(None).await;
        open.start(1).await;
        let failed = open.terminal().await;
        assert_eq!(
            (&failed["status"], &failed["failure"]),
            (&json!("failed"), &quota)
        );
        open.start(2).await;
        assert_eq!(open.terminal().await["status"], "completed");
        assert_eq!(
            open.agents.count(),
            2,
            "the next turn runs on a fresh runtime"
        );
        // The fresh runtime has no record of what reached the agent, so it sends the notes again.
        let resent = prompt_text(&open.agents.prompts()[1]);
        assert!(resent.contains("<runtime_info>") && resent.contains("[instructions]"));
        assert_eq!(*lock(&watched), ["mock-session-1", "mock-session-1"]);

        // Poisoned native history marks the thread broken; its error row is never resumed.
        open.start(3).await;
        let events = open.until(|event| event["type"] == "turn.terminal").await;
        let broken = events.last().unwrap();
        assert_eq!(
            (&broken["failure"], &broken["threadDisposition"]),
            (&poisoned, &json!("broken"))
        );
        let thread = events
            .iter()
            .rfind(|event| event["type"] == "provider_thread.updated")
            .unwrap();
        assert_eq!(thread["providerThread"]["status"], "error");
        let mut unusable = open.thread.clone();
        unusable["status"] = json!("error");
        let resume = serde_json::from_value(json!({ "providerThread": unusable })).unwrap();
        assert!(matches!(
            open.runtime.resume_thread(resume).await,
            Err(ProviderAdapterV2Error::ResumeThread { .. })
        ));

        open.start(4).await;
        soon(checking.wait()).await;
        let turn_id = failed["providerTurnId"]
            .as_str()
            .unwrap()
            .replace(":turn:1", ":turn:4");
        let stop = tokio::spawn(open.runtime.interrupt_turn(open.interrupt(&turn_id, false)));
        settle().await;
        let native = open.agents.native(open.agents.count() - 1);
        assert!(native.calls.calls().contains(&"cancel"));
        release.succeed(());
        let interrupted = open.terminal().await;
        soon(stop).await.unwrap().unwrap();
        assert_eq!(
            (&interrupted["status"], &interrupted["threadDisposition"]),
            (&json!("interrupted"), &json!("broken"))
        );
    }

    // 1541
    #[tokio::test]
    async fn resends_a_resumable_outcome_failures_prompt_once_before_failing_the_turn() {
        let not_found = json!({
            "class": "provider_error",
            "message": "Requested entity was not found.",
            "code": "NOT_FOUND",
            "retryable": true,
        });
        // Checks 1, 3 and 4 fail: turn 1 resumes and completes, turn 2 fails after one resume.
        let checks = Mutex::new(0);
        let failure = not_found.clone();
        let harness = adapter(
            |flavor| {
                flavor.steers_with_prompt = Some(Arc::new(|_| true));
                flavor.watch_prompt_outcome = Some(Arc::new(move |_| {
                    let mut checks = lock(&checks);
                    *checks += 1;
                    let fails = *checks != 2;
                    let failure = failure.clone();
                    let check: PromptOutcomeCheck = Arc::new(move |_, _| {
                        let outcome =
                            fails.then(|| outcome(&failure, "reusable", Some("continue")));
                        Box::pin(std::future::ready(outcome))
                    });
                    Box::pin(std::future::ready(check))
                }));
            },
            |_, _| {},
        )
        .await;
        let mut open = harness.open(None).await;
        open.start(1).await;
        let resumed = open.until(|event| event["type"] == "turn.terminal").await;
        assert_eq!(resumed.last().unwrap()["status"], "completed");
        let texts =
            |open: &Open| -> Vec<_> { open.agents.prompts().iter().map(prompt_text).collect() };
        assert_eq!(texts(&open)[1..], ["continue"]);
        let titles: Vec<_> = resumed
            .iter()
            .map(|event| &event["turnItem"])
            .filter(|item| item["type"] == "error" && !item["retry"].is_null())
            .map(|item| item["title"].clone())
            .collect();
        assert_eq!(
            titles,
            [json!("Provider retry"), json!("Provider recovered")]
        );

        open.start(2).await;
        let failed = open.terminal().await;
        assert_eq!(
            (&failed["status"], &failed["failure"]),
            (&json!("failed"), &not_found)
        );
        assert_eq!(texts(&open)[3..], ["continue"], "a turn resumes only once");
    }

    const FIRST_TURN: &str = "turn:provider-instance:instance:mock-session-1:turn:1";

    fn usage_answer() -> ScriptedPrompt {
        answer(Ok(json!({
            "stopReason": "end_turn",
            "usage": { "inputTokens": 60, "outputTokens": 15, "totalTokens": 75 },
        })))
    }

    fn no_usage() -> Value {
        json!({ "usageScope": "main_agent", "usageStatus": "unavailable", "hasSubagents": false })
    }

    /// The `turnTokenUsage` of the last turn update that has one.
    fn turn_usage(events: &[Value]) -> Value {
        events
            .iter()
            .rfind(|event| {
                event["type"] == "provider_turn.updated"
                    && !event["providerTurn"]["turnTokenUsage"].is_null()
            })
            .unwrap()["providerTurn"]["turnTokenUsage"]
            .clone()
    }

    fn signal(event: &AcpDeferred) -> AcpEffect<()> {
        let event = event.clone();
        Arc::new(move || {
            event.succeed(());
            Box::pin(std::future::ready(()))
        })
    }

    // 1652
    #[tokio::test]
    async fn retains_returned_usage_when_stop_finalizes_before_the_prompt_callback() {
        let (settled, release) = (AcpDeferred::new(), AcpDeferred::new());
        let hook: AcpEffect<()> = {
            let (settled, release) = (settled.clone(), release.clone());
            Arc::new(move || {
                let (settled, release) = (settled.clone(), release.clone());
                Box::pin(async move {
                    settled.succeed(());
                    release.wait().await;
                })
            })
        };
        let harness = adapter_with(
            |flavor| {
                flavor.reports_per_turn_prompt_usage = true;
                flavor.preserve_runtime_on_settled_interrupt = true;
            },
            |native, _| play(native, usage_answer()),
            |options| {
                options.test_hooks = Some(AcpAdapterV2TestHooks {
                    after_prompt_wire_settled: Some(hook),
                    ..AcpAdapterV2TestHooks::default()
                });
            },
        )
        .await;
        let mut open = harness.open(None).await;
        open.start(1).await;
        soon(settled.wait()).await;
        soon(
            open.runtime
                .interrupt_turn(open.interrupt(FIRST_TURN, false)),
        )
        .await
        .unwrap();
        let events = open.until(|event| event["type"] == "turn.terminal").await;
        assert_eq!(
            turn_usage(&events),
            json!({
                "usageScope": "main_agent",
                "usageStatus": "partial",
                "hasSubagents": false,
                "inputTokens": 60,
                "outputTokens": 15,
            })
        );
        release.succeed(());
    }

    // 1742
    #[tokio::test]
    async fn drops_a_late_prompt_response_that_lands_after_the_turn_finalized() {
        let (gate, settled) = (AcpDeferred::new(), AcpDeferred::new());
        let late = gate.clone();
        let harness = adapter_with(
            |flavor| {
                flavor.reports_per_turn_prompt_usage = true;
                flavor.terminate_runtime_process_group_on_interrupt = true;
            },
            move |native, _| {
                play(
                    native,
                    ScriptedPrompt {
                        gate: Some(late.clone()),
                        outlives_exit: true,
                        ..usage_answer()
                    },
                );
            },
            |options| {
                options.test_hooks = Some(AcpAdapterV2TestHooks {
                    after_prompt_wire_settled: Some(signal(&settled)),
                    ..AcpAdapterV2TestHooks::default()
                });
            },
        )
        .await;
        let mut open = harness.open(None).await;
        open.start(1).await;
        settle().await;
        // Force stop finalizes the turn without waiting for the gated prompt response.
        soon(
            open.runtime
                .interrupt_turn(open.interrupt(FIRST_TURN, true)),
        )
        .await
        .unwrap();
        let events = open.until(|event| event["type"] == "turn.terminal").await;
        assert_eq!(turn_usage(&events), no_usage());
        // The response lands now; the finalized turn must not adopt its counters.
        gate.succeed(());
        soon(settled.wait()).await;
        settle().await;
        let later: Vec<_> = std::iter::from_fn(|| open.events.next().now_or_never())
            .map(|event| serde_json::to_value(event.unwrap().unwrap()).unwrap())
            .collect();
        assert!(later.iter().all(|event| {
            let usage = &event["providerTurn"]["turnTokenUsage"];
            usage.is_null() || *usage == no_usage()
        }));
    }

    // 1868
    #[tokio::test]
    async fn keeps_usage_unavailable_for_undeclared_agents_even_when_they_report_usage() {
        let harness = adapter(
            |_| {},
            |native, _| {
                play(native, usage_answer());
                play(native, usage_answer());
            },
        )
        .await;
        let mut open = harness.open(None).await;
        for ordinal in [1, 2] {
            open.start(ordinal).await;
            let events = open.until(|event| event["type"] == "turn.terminal").await;
            assert_eq!(turn_usage(&events), no_usage());
        }
    }

    fn subagent_update(
        id: &str,
        status: AcpSubagentUpdateStatus,
        result: Option<&str>,
    ) -> AcpAdapterV2SubagentUpdate {
        AcpAdapterV2SubagentUpdate {
            native_task_id: id.to_owned(),
            prompt: "background subagent".to_owned(),
            title: Some("background subagent".to_owned()),
            model: None,
            status,
            child_session_id: None,
            result: result.map(str::to_owned),
            suppress_normal_tool: true,
        }
    }

    fn tool_update(session_id: &str, id: &str, status: &str) -> Value {
        json!({
            "sessionId": session_id,
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": id,
                "title": "Terminal",
                "kind": "execute",
                "status": status,
                "rawInput": { "command": ["long-running-tool"] },
            },
        })
    }

    // 1936
    #[tokio::test]
    async fn fails_the_turn_on_an_acp_v2_idle_error_and_accepts_the_next_prompt() {
        let child = "mock-child-session-idle-error";
        for (error, message, code) in [
            (
                json!({ "code": -32000, "message": "Missing Authentication header" }),
                "Missing Authentication header",
                json!("-32000"),
            ),
            (Value::Null, "Provider turn failed.", Value::Null),
        ] {
            // The runtime turns an ACP v2 idle error into the prompt's answer.
            let mut idle = json!({ "stopReason": "error" });
            if !error.is_null() {
                idle["error"] = error;
            }
            let harness = adapter(
                |flavor| {
                    flavor.extract_background_task_id = Some(Arc::new(|tool| {
                        (tool.tool_call_id == "monitor").then(|| "idle-error-monitor".to_owned())
                    }));
                    flavor.extract_subagent_update = Some(Arc::new(move |tool| {
                        (tool.tool_call_id == "subagent").then(|| AcpAdapterV2SubagentUpdate {
                            child_session_id: Some(child.to_owned()),
                            ..subagent_update(
                                "task-idle-error",
                                if tool.status == Some(AcpToolCallStatus::Completed) {
                                    AcpSubagentUpdateStatus::Completed
                                } else {
                                    AcpSubagentUpdateStatus::Running
                                },
                                None,
                            )
                        })
                    }));
                },
                move |native, _| {
                    play(
                        native,
                        ScriptedPrompt {
                            updates: vec![
                                tool_update("mock-session-1", "tool", "in_progress"),
                                tool_update("mock-session-1", "monitor", "in_progress"),
                                tool_update("mock-session-1", "subagent", "in_progress"),
                                tool_update(child, "child-tool", "in_progress"),
                            ],
                            ..answer(Ok(idle.clone()))
                        },
                    );
                },
            )
            .await;
            let mut open = harness.open(None).await;
            open.start(1).await;
            let events = open.until(|event| event["type"] == "turn.terminal").await;
            let failed = events.last().unwrap();
            assert_eq!(
                (&failed["status"], &failed["childTurnsContinue"]),
                (&json!("failed"), &json!(true))
            );
            assert_eq!(
                failed["failure"],
                json!({
                    "class": "provider_error",
                    "message": message,
                    "code": code,
                    "retryable": null,
                })
            );
            let items = |id: &str| -> Vec<Value> {
                events
                    .iter()
                    .filter(|event| {
                        event["type"] == "turn_item.updated"
                            && event["turnItem"]["nativeItemRef"]["nativeId"] == id
                    })
                    .map(|event| event["turnItem"].clone())
                    .collect()
            };
            let statuses = |id: &str| -> Vec<Value> {
                items(id)
                    .iter()
                    .map(|item| item["status"].clone())
                    .collect()
            };
            let tool = statuses("tool");
            assert!(tool.contains(&json!("running")) && tool.last() == Some(&json!("failed")));
            assert_eq!(statuses("monitor"), [json!("running")]);
            let child_items = items("task-idle-error:tool:child-tool");
            assert_eq!(
                statuses("task-idle-error:tool:child-tool"),
                [json!("running")]
            );
            assert!(child_items.iter().all(|item| item["threadId"] != "thread"));
            assert!(items("child-tool").is_empty());

            open.emit_update(tool_update("mock-session-1", "subagent", "completed"))
                .await;
            open.until(|event| {
                event["type"] == "subagent.updated" && event["subagent"]["status"] == "completed"
            })
            .await;
            open.start(2).await;
            assert_eq!(open.terminal().await["status"], "completed");
        }
    }

    // 7606
    #[tokio::test]
    async fn resends_the_notes_after_rollback_when_the_replaced_runtimes_prompt_settles_late() {
        let (gate, callback_done) = (AcpDeferred::new(), AcpDeferred::new());
        let late = gate.clone();
        let harness = adapter_with(
            |flavor| flavor.follow_agent_work_state = true,
            move |native, ordinal| {
                let mut setup = started("mock-session-1");
                setup.initialize_result["protocolVersion"] = json!(2);
                for method in ["start", "load_session", "resume_session"] {
                    native.calls.queue::<Started>(method, Ok(setup.clone()));
                }
                if ordinal == 1 {
                    play(
                        native,
                        ScriptedPrompt {
                            gate: Some(late.clone()),
                            outlives_exit: true,
                            ..answer(ended())
                        },
                    );
                }
            },
            |options| {
                options.continuation_requests =
                    Some(Arc::new(|_| Box::pin(std::future::ready(()))));
                options.test_hooks = Some(AcpAdapterV2TestHooks {
                    after_prompt_callback: Some(signal(&callback_done)),
                    ..AcpAdapterV2TestHooks::default()
                });
            },
        )
        .await;
        let mut open = harness.open(None).await;
        open.start(1).await;
        settle().await;
        // The agent goes idle while its prompt RPC is still open, which ends the turn.
        for update in [
            json!({
                "sessionUpdate": "user_message_chunk",
                "content": { "type": "text", "text": "echo" },
            }),
            json!({ "sessionUpdate": "state_update", "state": "idle", "stopReason": "end_turn" }),
        ] {
            open.emit_update(json!({ "sessionId": "mock-session-1", "update": update }))
                .await;
        }
        open.terminal().await;
        let rolled_back = soon(open.runtime.rollback_thread(rollback(open.thread.clone())))
            .await
            .unwrap();
        // The replaced runtime's prompt settles late; it must not record what it delivered.
        gate.succeed(());
        soon(callback_done.wait()).await;
        open.start_in(&rolled_back.provider_thread, 2)
            .await
            .unwrap();
        settle().await;
        let resent = prompt_text(&open.agents.prompts()[1]);
        assert!(resent.contains("[instructions]") && resent.contains("<runtime_info>"));
    }

    type HeldResponse = (AcpDeferred, AcpDeferred);

    /// Every answer to the agent waits: the first deferred tells it was written, the second
    /// lets the transport acknowledge it.
    fn hold_responses(native: &RecordingRuntime) -> HeldResponse {
        let (written, release) = (AcpDeferred::new(), AcpDeferred::new());
        let mut responded = lock(&native.on_outgoing_response);
        let inner = responded.take().unwrap();
        let held = (written.clone(), release.clone());
        *responded = Some(Arc::new(move |request_id| {
            let (written, release) = held.clone();
            let inner = Arc::clone(&inner);
            Box::pin(async move {
                written.succeed(());
                release.wait().await;
                inner(request_id).await;
            })
        }));
        (written, release)
    }

    fn accept(pending: &Value) -> ProviderAdapterV2RuntimeRequestResponseInput {
        ProviderAdapterV2RuntimeRequestResponseInput {
            request_id: pending["runtimeRequest"]["id"].as_str().unwrap().to_owned(),
            decision: Some(ProviderApprovalDecision::Accept),
            feedback: None,
            answers: None,
        }
    }

    // 8757
    #[tokio::test]
    async fn keeps_hard_teardown_excluded_until_a_permission_response_is_enqueued() {
        let harness = adapter(
            |flavor| flavor.terminate_runtime_process_group_on_interrupt = true,
            |native, _| play(native, asks_permission()),
        )
        .await;
        let mut open = harness.open(None).await;
        open.approval_required = true;
        let (written, release) = hold_responses(&open.agents.native(0));
        open.start(1).await;
        let pending = open.until(is_pending_request).await.pop().unwrap();
        let turn_id = pending["runtimeRequest"]["providerTurnId"]
            .as_str()
            .unwrap();
        let responding = tokio::spawn(open.runtime.respond_to_runtime_request(accept(&pending)));
        soon(written.wait()).await;
        let stopping = tokio::spawn(open.runtime.interrupt_turn(open.interrupt(turn_id, true)));
        settle().await;
        assert!(!responding.is_finished() && !stopping.is_finished());
        release.succeed(());
        soon(responding).await.unwrap().unwrap();
        soon(stopping).await.unwrap().unwrap();
    }

    // 9160
    #[tokio::test]
    async fn fails_a_held_native_response_acknowledgement_before_normal_session_close() {
        let lifecycle = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&lifecycle);
        let harness = adapter_with(
            |_| {},
            |native, _| play(native, asks_permission()),
            |options| {
                options.test_hooks = Some(AcpAdapterV2TestHooks {
                    on_native_response_lifecycle: Some(Arc::new(move |event| {
                        lock(&seen).push(event.event_type);
                        Box::pin(std::future::ready(()))
                    })),
                    ..AcpAdapterV2TestHooks::default()
                });
            },
        )
        .await;
        let mut open = harness.open(None).await;
        open.approval_required = true;
        let (written, _release) = hold_responses(&open.agents.native(0));
        open.start(1).await;
        let pending = open.until(is_pending_request).await.pop().unwrap();
        let responding = tokio::spawn(open.runtime.respond_to_runtime_request(accept(&pending)));
        soon(written.wait()).await;
        drop(open);
        assert!(matches!(
            soon(responding).await.unwrap(),
            Err(ProviderAdapterV2Error::RuntimeRequestResponse { .. })
        ));
        let lifecycle = lock(&lifecycle);
        assert!(lifecycle.contains(&"removed") && lifecycle.contains(&"failed"));
    }

    fn hard_stop(flavor: &mut AcpSessionFlavor) {
        flavor.restart_runtime_after_interrupt = true;
        flavor.terminate_runtime_process_group_on_interrupt = true;
    }

    /// A runtime that does not own its process group.
    fn without_teardown(native: &RecordingRuntime, _: usize) {
        play(native, hanging());
        native
            .calls
            .queue::<Terminated>("terminate_process_group", None);
    }

    fn is_poisoned(started: Result<(), ProviderAdapterV2Error>) -> bool {
        matches!(
            started,
            Err(ProviderAdapterV2Error::TurnStart { cause: Some(cause), .. })
                if cause["message"].as_str().unwrap().contains("session is poisoned")
        )
    }

    // 10469 and 12321
    #[tokio::test]
    async fn poisons_the_session_when_required_hard_teardown_is_unavailable() {
        for steers in [true, false] {
            let harness = adapter(
                |flavor| {
                    hard_stop(flavor);
                    flavor.restart_runtime_on_every_interrupt = steers;
                    flavor.preserve_runtime_on_settled_interrupt = steers;
                },
                without_teardown,
            )
            .await;
            let open = harness.open(None).await;
            open.start(1).await;
            settle().await;
            assert!(matches!(
                soon(
                    open.runtime
                        .interrupt_turn(open.interrupt(FIRST_TURN, !steers))
                )
                .await,
                Err(ProviderAdapterV2Error::Interrupt { .. })
            ));
            assert!(is_poisoned(open.start_in(&open.thread, 2).await));
            let resume = serde_json::from_value(json!({ "providerThread": open.thread })).unwrap();
            assert!(matches!(
                soon(open.runtime.resume_thread(resume)).await,
                Err(ProviderAdapterV2Error::ResumeThread { .. })
            ));
        }
    }

    // 12401 and 12505
    #[tokio::test]
    async fn holds_the_next_start_behind_hard_teardown_even_when_stop_is_abandoned() {
        for abandons in [false, true] {
            let gate = AcpDeferred::new();
            let teardown = gate.clone();
            let harness = adapter(
                |flavor| {
                    hard_stop(flavor);
                    flavor.interrupt_prompt_on_cancel = Some(true);
                },
                move |native, ordinal| {
                    if ordinal == 1 {
                        play(native, hanging());
                        *lock(&native.teardown_gate) = Some(teardown.clone());
                    }
                },
            )
            .await;
            let open = harness.open(None).await;
            open.start(1).await;
            settle().await;
            let stopping = tokio::spawn(
                open.runtime
                    .interrupt_turn(open.interrupt(FIRST_TURN, true)),
            );
            settle().await;
            let native = open.agents.native(0);
            assert!(native.calls.calls().contains(&"terminate_process_group"));
            if abandons {
                stopping.abort();
            }
            let mut starting = Box::pin(open.start_in(&open.thread, 2));
            for _ in 0..50 {
                assert!(starting.as_mut().now_or_never().is_none());
                tokio::task::yield_now().await;
            }
            assert_eq!(open.agents.count(), 1);
            assert_eq!(open.agents.prompts().len(), 1);

            gate.succeed(());
            soon(starting).await.unwrap();
            if !abandons {
                soon(stopping).await.unwrap().unwrap();
            }
            settle().await;
            assert_eq!(open.agents.count(), 2);
            let sent = open.agents.sent();
            let reloads = ["load_session", "resume_session"];
            assert_eq!(sent.iter().filter(|name| reloads.contains(name)).count(), 1);
            assert_eq!(open.agents.prompts().len(), 2);
        }
    }

    /// `T3_ACP_EMIT_GENERIC_TOOL_PLACEHOLDERS`.
    fn generic_tool() -> ScriptedPrompt {
        ScriptedPrompt {
            updates: ["pending", "in_progress", "completed"]
                .map(|status| tool_update("mock-session-1", "tool-call-generic-1", status))
                .into(),
            ..answer(ended())
        }
    }

    fn subagent_items(events: &[Value]) -> Vec<Value> {
        events
            .iter()
            .filter(|event| {
                event["type"] == "turn_item.updated" && event["turnItem"]["type"] == "subagent"
            })
            .map(|event| event["turnItem"].clone())
            .collect()
    }

    // 10311 and 12592
    #[tokio::test]
    async fn a_settled_steer_carries_a_subagent_that_a_direct_stop_ends() {
        for steers in [true, false] {
            let completes = Arc::new(AtomicBool::new(false));
            let phase = Arc::clone(&completes);
            let settled = AcpDeferred::new();
            let harness = adapter_with(
                |flavor| {
                    flavor.defer_finalize_for_background_work =
                        Some(AcpNegotiatedFlag::Fixed(true));
                    flavor.restart_runtime_after_interrupt = true;
                    flavor.restart_runtime_on_every_interrupt = steers;
                    flavor.terminate_runtime_process_group_on_interrupt = steers;
                    flavor.preserve_runtime_on_settled_interrupt = steers;
                    flavor.extract_subagent_update = Some(Arc::new(move |tool| {
                        let (status, result) = if phase.load(Ordering::SeqCst) {
                            (AcpSubagentUpdateStatus::Completed, Some("SUB_DONE"))
                        } else {
                            (AcpSubagentUpdateStatus::Running, None)
                        };
                        // A finishing report names no prompt or title, so it cannot create one.
                        let reported = subagent_update("task-generic-1", status, result);
                        (tool.tool_call_id == "tool-call-generic-1").then(|| match result {
                            Some(_) => AcpAdapterV2SubagentUpdate {
                                prompt: String::new(),
                                title: None,
                                ..reported
                            },
                            None => reported,
                        })
                    }));
                },
                |native, _| {
                    play(native, generic_tool());
                    play(native, generic_tool());
                },
                |options| {
                    options.test_hooks = Some(AcpAdapterV2TestHooks {
                        after_prompt_settled_with_background_work: Some(signal(&settled)),
                        ..AcpAdapterV2TestHooks::default()
                    });
                },
            )
            .await;
            let mut open = harness.open(None).await;
            open.start(1).await;
            soon(settled.wait()).await;
            soon(
                open.runtime
                    .interrupt_turn(open.interrupt(FIRST_TURN, !steers)),
            )
            .await
            .unwrap();
            let events = open.until(|event| event["type"] == "turn.terminal").await;
            assert_eq!(events.last().unwrap()["status"], "interrupted");
            let first = subagent_items(&events).pop().unwrap();
            if steers {
                assert!(!open.agents.native(0).calls.calls().contains(&"cancel"));
            } else {
                assert_eq!(first["status"], "interrupted");
            }

            completes.store(true, Ordering::SeqCst);
            open.start(2).await;
            settle().await;
            let events = open.until(|event| event["type"] == "turn.terminal").await;
            assert_eq!(events.last().unwrap()["status"], "completed");
            let carried = subagent_items(&events);
            if steers {
                let carried = carried.iter().rfind(|item| item["id"] == first["id"]);
                assert_eq!(carried.unwrap()["status"], "completed");
                assert_eq!(open.agents.count(), 1);
            } else {
                assert!(carried.iter().all(|item| item["status"] != "completed"));
            }
        }
    }

    // 5328
    #[tokio::test]
    async fn loads_the_persisted_acp_session_during_startup_without_creating_a_throwaway_session() {
        let harness = adapter(
            |_| {},
            |native, _| {
                native
                    .calls
                    .queue::<Started>("start", Ok(started("persisted-session")));
                lock(&native.replay).push(json!({
                    "sessionId": "persisted-session",
                    "update": {
                        "sessionUpdate": "user_message_chunk",
                        "content": { "type": "text", "text": "replay" },
                    },
                }));
            },
        )
        .await;
        let mut open = harness.open(Some("persisted-session")).await;
        assert_eq!(native_id(&open.thread), "persisted-session");
        assert_eq!(open.thread["nativeMetadata"], Value::Null);
        assert_eq!(
            lock(&open.agents.inputs)[0].resume_session_id.as_deref(),
            Some("persisted-session")
        );
        let loaded = open
            .runtime
            .read_thread_snapshot(ProviderAdapterV2ReadThreadSnapshotInput {
                provider_thread: open.thread.clone(),
            })
            .await
            .unwrap();
        let messages: Vec<_> = loaded
            .messages
            .iter()
            .map(|message| (message["role"].clone(), message["text"].clone()))
            .collect();
        assert_eq!(messages, [(json!("user"), json!("replay"))]);

        let resume = serde_json::from_value(json!({ "providerThread": open.thread })).unwrap();
        open.runtime.resume_thread(resume).await.unwrap();
        assert!(open.agents.sent().is_empty());
        open.start(1).await;
        assert_eq!(
            open.terminal().await["providerTurnId"],
            "turn:persisted-session:turn:1"
        );
    }

    // 5717
    #[tokio::test]
    async fn creates_a_fresh_acp_identity_when_recovering_an_exhausted_target() {
        let harness = adapter(
            |_| {},
            |native, ordinal| {
                let id = format!("mock-recovery-session-{ordinal}");
                native.calls.queue::<Started>("start", Ok(started(&id)));
            },
        )
        .await;
        let mut open = harness.open(None).await;
        open.start(1).await;
        open.terminal().await;
        let mut exhausted = open.thread.clone();
        exhausted["nativeThreadRef"] = Value::Null;
        let replacement = soon(open.runtime.ensure_thread(ensure(Some(exhausted), true)))
            .await
            .unwrap();
        assert_eq!(native_id(&open.thread), "mock-recovery-session-1");
        assert_eq!(native_id(&replacement), "mock-recovery-session-2");
        assert_eq!(replacement["id"], open.thread["id"]);
        assert_eq!(replacement["nativeMetadata"]["itemIdentityVersion"], 2);
        open.start_in(&replacement, 2).await.unwrap();
        assert_eq!(open.terminal().await["status"], "completed");
        let resumes: Vec<_> = lock(&open.agents.inputs)
            .iter()
            .map(|input| input.resume_session_id.clone())
            .collect();
        assert_eq!(resumes, [None, None]);
    }

    // 5807
    #[tokio::test]
    async fn preserves_new_session_fallback_when_an_eager_acp_session_load_is_stale() {
        let harness = adapter(
            |_| {},
            |native, ordinal| {
                if ordinal == 1 {
                    let stale = AcpError {
                        method: Some("session/resume".to_owned()),
                        ..AcpError::invalid_params("stale")
                    };
                    native.calls.queue::<Started>("start", Err(stale));
                }
            },
        )
        .await;
        let mut open = harness.open(Some("stale-session")).await;
        let resumes: Vec<_> = lock(&open.agents.inputs)
            .iter()
            .map(|input| input.resume_session_id.clone())
            .collect();
        assert_eq!(resumes, [Some("stale-session".to_owned()), None]);

        let mut stale = open.thread.clone();
        stale["nativeMetadata"] = Value::Null;
        stale["nativeThreadRef"]["nativeId"] = json!("stale-session");
        let resume = serde_json::from_value(json!({ "providerThread": stale })).unwrap();
        assert!(matches!(
            open.runtime.resume_thread(resume).await,
            Err(ProviderAdapterV2Error::ResumeThread { .. })
        ));
        assert!(open.agents.sent().is_empty());
        let preserved = open
            .runtime
            .ensure_thread(ensure(None, false))
            .await
            .unwrap();
        assert_ne!(native_id(&preserved), "stale-session");
        assert_eq!(preserved["nativeMetadata"]["itemIdentityVersion"], 2);
        open.start_in(&preserved, 1).await.unwrap();
        let turn_id = open.terminal().await["providerTurnId"].clone();
        assert!(turn_id.as_str().unwrap().ends_with("mock-session-1:turn:1"));
    }

    // 2972
    #[tokio::test]
    async fn does_not_mark_a_start_whose_session_failed_to_reopen_as_refused_before_its_prompt() {
        let harness = adapter(
            |_| {},
            |native, _| {
                for method in ["load_session", "resume_session"] {
                    native
                        .calls
                        .queue::<Started>(method, Err(AcpError::invalid_params("lost")));
                }
            },
        )
        .await;
        let open = harness.open(None).await;
        let mut lost = open.thread.clone();
        lost["nativeThreadRef"]["nativeId"] = json!("lost-session");
        let error = open.start_in(&lost, 1).await.unwrap_err();
        let ProviderAdapterV2Error::TurnStart {
            refused_before_prompt,
            cause: Some(cause),
            ..
        } = error
        else {
            panic!("another error: {error}");
        };
        assert_ne!(refused_before_prompt, Some(true));
        assert_eq!(cause["message"], "lost");
        let sent = open.agents.sent();
        assert!(sent.contains(&"load_session") || sent.contains(&"resume_session"));
        assert!(!sent.contains(&"prompt"));
    }

    // 5905
    #[tokio::test]
    async fn replaces_an_unexpectedly_terminated_acp_runtime_before_the_next_turn() {
        let harness = adapter(|_| {}, |_, _| {}).await;
        let mut open = harness.open(None).await;
        assert_eq!(open.agents.count(), 1);
        open.agents.exit(0).await;
        open.start(1).await;
        let events = open.until(|event| event["type"] == "turn.terminal").await;
        assert_eq!(open.agents.count(), 2);
        let startup: Vec<Value> = events
            .iter()
            .filter_map(|event| match event["type"].as_str() {
                Some("provider_session.updated") => {
                    Some(event["providerSession"]["startupPhase"].clone())
                }
                Some("provider_turn.updated") if event["providerTurn"]["status"] == "running" => {
                    Some(json!("turn running"))
                }
                _ => None,
            })
            .take(3)
            .collect();
        assert_eq!(
            startup,
            [json!("resume"), Value::Null, json!("turn running")]
        );
    }

    fn hangs_first(native: &RecordingRuntime, ordinal: usize) {
        if ordinal == 1 {
            play(native, hanging());
        }
    }

    fn thought(session_id: &str) -> Value {
        json!({
            "sessionId": session_id,
            "update": {
                "sessionUpdate": "agent_thought_chunk",
                "content": { "type": "text", "text": "Still working." },
            },
        })
    }

    // 5991
    #[tokio::test]
    async fn fails_a_prompt_its_agent_leaves_silent_past_the_inactivity_timeout() {
        let mut open = inactivity(|_| {}, hangs_first).await;
        open.start(1).await;
        open.advance(10 * MINUTE).await;
        open.emit_update(thought("mock-session-1")).await;
        open.advance(5 * MINUTE).await;
        // Neither another session's progress nor this session's metadata extends this turn.
        open.emit_update(thought("foreign-session")).await;
        open.emit_update(json!({
            "sessionId": "mock-session-1",
            "update": { "sessionUpdate": "available_commands_update", "availableCommands": [] },
        }))
        .await;
        open.advance(10 * MINUTE - Duration::from_millis(1)).await;
        assert!(open.next_turn_rejected(2).await);

        open.advance(Duration::from_millis(1)).await;
        open.start(2).await;
        let silent = open.terminal().await;
        assert_eq!(silent["status"], "failed");
        assert!(
            silent["failure"]["message"]
                .as_str()
                .unwrap()
                .contains("15 minutes")
        );
        assert_eq!(open.terminal().await["status"], "completed");
        assert_eq!(open.agents.count(), 2);
    }

    // 6027. 6055 has no Rust case: there the outcome check dies, and an outcome check here returns
    // `Option<AcpPromptOutcomeFailure>`, which has no such answer.
    #[tokio::test]
    async fn fails_a_silent_prompt_with_the_failure_its_outcome_check_recorded() {
        let bad_gateway = json!({
            "class": "provider_error",
            "message": "Bad Gateway: Failed to connect to backend API",
            "code": "502 Bad Gateway",
            "retryable": true,
        });
        let recorded = bad_gateway.clone();
        let check: PromptOutcomeCheck = Arc::new(move |_, retired| {
            let failure = retired.then(|| AcpPromptOutcomeFailure {
                failure: serde_json::from_value(recorded.clone()).unwrap(),
                thread_disposition: serde_json::from_value(json!("reusable")).unwrap(),
                resume_with: None,
            });
            Box::pin(std::future::ready(failure))
        });
        let mut open = inactivity(
            |flavor| {
                flavor.watch_prompt_outcome = Some(Arc::new(move |_| {
                    Box::pin(std::future::ready(Arc::clone(&check)))
                }));
            },
            hangs_first,
        )
        .await;
        open.start(1).await;
        open.advance(15 * MINUTE).await;
        let silent = open.terminal().await;
        assert_eq!(silent["status"], "failed");
        assert_eq!(silent["failure"], bad_gateway);
    }

    // 6070
    #[tokio::test]
    async fn does_not_count_host_sleep_as_prompt_inactivity() {
        for (timer_counts_sleep, asleep) in [(true, 120), (true, 9), (false, 120)] {
            let mut open = inactivity(|_| {}, hangs_first).await;
            open.start(1).await;
            open.advance(5 * MINUTE).await;
            open.emit_update(thought("mock-session-1")).await;
            settle().await;
            if timer_counts_sleep {
                open.host.advance(asleep * MINUTE);
            } else {
                open.host.jump_wall_clock(asleep * MINUTE);
            }
            open.advance(15 * MINUTE - Duration::from_millis(1)).await;
            assert!(open.next_turn_rejected(2).await);
            open.advance(2 * MINUTE).await;
            open.start(2).await;
            assert_eq!(open.terminal().await["status"], "failed");
            assert_eq!(open.terminal().await["status"], "completed");
        }
    }

    impl Open {
        async fn start_noted(&self, ordinal: u64, text: &str, note: &str) {
            let mut input = json!(turn_input());
            input["providerThread"] = self.thread.clone();
            input["runOrdinal"] = json!(ordinal);
            input["providerTurnOrdinal"] = json!(ordinal);
            input["message"]["text"] = json!(text);
            input["appContext"] = json!([{ "key": "mcp_app_item-1", "text": note }]);
            soon(
                self.runtime
                    .start_turn(serde_json::from_value(input).unwrap()),
            )
            .await
            .unwrap();
        }

        /// The prompt the turn sent and how the turn ended.
        async fn run_noted(&mut self, ordinal: u64, text: &str, note: &str) -> (String, Value) {
            self.start_noted(ordinal, text, note).await;
            let terminal = self.terminal().await;
            let prompt = prompt_text(self.agents.prompts().last().unwrap());
            (prompt, terminal["status"].clone())
        }
    }

    // 13141
    #[tokio::test]
    async fn sends_an_image_to_an_agent_without_image_prompts_as_a_file_path() {
        let harness = adapter(|_| {}, |_, _| {}).await;
        let mut open = harness.open(None).await;
        let path = harness.state_dir.path().join("screenshot.png");
        std::fs::write(&path, [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]).unwrap();
        let path = path.to_string_lossy().into_owned();
        let mut input = json!(turn_input());
        input["providerThread"] = open.thread.clone();
        input["message"]["text"] = json!("What is in this screenshot?");
        input["message"]["attachments"] = json!([{
            "type": "image",
            "id": "screenshot-1",
            "name": "screenshot.png",
            "mimeType": "image/png",
            "sizeBytes": 8,
            "path": path,
        }]);
        soon(
            open.runtime
                .start_turn(serde_json::from_value(input).unwrap()),
        )
        .await
        .unwrap();
        assert_eq!(open.terminal().await["status"], "completed");
        let sent = open.agents.prompts().remove(0);
        let blocks = sent["prompt"].as_array().unwrap();
        assert!(blocks.iter().all(|block| block["type"] == "text"));
        assert!(prompt_text(&sent).contains(&format!(
            "[Attached image \"screenshot.png\" is saved at: {path}]"
        )));
    }

    // 12854
    #[tokio::test]
    async fn delivers_app_context_once_and_resends_it_when_the_agent_may_have_lost_it() {
        let (first, second) = (AcpDeferred::new(), AcpDeferred::new());
        let gates = [first.clone(), second.clone()];
        let harness = adapter(
            |flavor| flavor.restart_runtime_after_interrupt = true,
            move |native, ordinal| {
                if ordinal > 1 {
                    return;
                }
                let held = |gate: &AcpDeferred, stop_reason: &str| ScriptedPrompt {
                    gate: Some(gate.clone()),
                    ..answer(Ok(json!({ "stopReason": stop_reason })))
                };
                play(native, answer(Ok(json!({ "stopReason": "refusal" }))));
                play(native, held(&gates[0], "end_turn"));
                for _ in 0..7 {
                    play(native, answer(ended()));
                }
                play(native, held(&gates[1], "cancelled"));
            },
        )
        .await;
        let mut open = harness.open(None).await;
        let tag = |note: &str| format!("<external_mcp_app_item-1>{note}</external_mcp_app_item-1>");
        let (created, updated) = ("Created Jira issue PROJ-42", "Updated Jira issue PROJ-43");

        let (prompt, _) = open.run_noted(1, "Refused attempt", created).await;
        assert!(prompt.contains(&tag(created)));

        open.start_noted(2, "Interrupted attempt", created).await;
        settle().await;
        assert!(prompt_text(open.agents.prompts().last().unwrap()).contains(&tag(created)));
        let stopping = tokio::spawn(open.runtime.interrupt_turn(open.interrupt(
            "turn:provider-instance:instance:mock-session-1:turn:2",
            false,
        )));
        settle().await;
        first.succeed(());
        soon(stopping).await.unwrap().unwrap();
        open.terminal().await;

        for (ordinal, text, note, delivers) in [
            (3, "  /repro-skill", created, false),
            (4, "What did the app report?", created, true),
            (5, "Follow up", created, false),
            (6, "Updated check", updated, true),
            (7, "Second follow up", updated, false),
        ] {
            let (prompt, status) = open.run_noted(ordinal, text, note).await;
            assert_eq!(status, "completed");
            assert_eq!(prompt.contains(&tag(note)), delivers, "{text}");
            assert_eq!(
                prompt.contains("external_mcp_app_item-1"),
                delivers,
                "{text}"
            );
        }

        open.emit_update(json!({
            "sessionId": "mock-session-1",
            "update": {
                "sessionUpdate": "compaction_update",
                "compactionId": "compact-app-context",
                "status": "completed",
            },
        }))
        .await;
        let (prompt, _) = open.run_noted(8, "After compaction", updated).await;
        assert!(prompt.contains(&tag(updated)));
        let (prompt, _) = open.run_noted(9, "Already resent", updated).await;
        assert!(!prompt.contains("external_mcp_app_item-1"));

        open.start_noted(10, "Trigger restart", updated).await;
        settle().await;
        let stopping = tokio::spawn(open.runtime.interrupt_turn(open.interrupt(
            "turn:provider-instance:instance:mock-session-1:turn:10",
            true,
        )));
        settle().await;
        second.succeed(());
        soon(stopping).await.unwrap().unwrap();
        open.terminal().await;
        let (prompt, _) = open.run_noted(11, "After runtime restart", updated).await;
        assert!(open.agents.count() > 1);
        assert!(prompt.contains(&tag(updated)));
    }

    // 6128
    #[tokio::test]
    async fn holds_the_inactivity_timeout_while_a_tool_runs_and_restarts_it_when_the_tool_ends() {
        let mut open = inactivity(
            |_| {},
            |native, ordinal| {
                if ordinal == 1 {
                    play(native, tool_then_hang());
                }
            },
        )
        .await;
        open.start(1).await;
        open.until(is_tracked_tool).await;
        open.advance(60 * MINUTE).await;
        assert!(open.next_turn_rejected(2).await);
        open.emit_update(tracked_tool("tool_call_update", "completed"))
            .await;
        open.advance(15 * MINUTE - Duration::from_millis(1)).await;
        assert!(open.next_turn_rejected(2).await);
        open.advance(Duration::from_millis(1)).await;
        open.start(2).await;
        assert_eq!(open.terminal().await["status"], "failed");
        assert_eq!(open.terminal().await["status"], "completed");
    }

    const BUSY: &str = "Agent is already processing. Use steer() or followUp() to queue messages, or wait for completion.";
    const REFUSED: &str = "Internal error: OpenCode service failure";

    // 6166
    #[tokio::test]
    async fn delivers_a_follow_up_the_agent_rejects_while_it_is_still_processing() {
        let mut open = inactivity(
            |_| {},
            |native, _| {
                play(native, answer(ended()));
                play(native, answer(Err(internal_error(BUSY))));
            },
        )
        .await;
        open.start(1).await;
        assert_eq!(open.terminal().await["status"], "completed");
        open.start(2).await;
        open.advance(MINUTE).await;
        assert_eq!(open.terminal().await["status"], "completed");
        assert_eq!(open.agents.prompts().len(), 3);
    }

    // 6202
    #[tokio::test]
    async fn sends_no_more_prompts_once_a_follow_up_waiting_on_a_busy_agent_is_stopped() {
        let mut open = inactivity(
            |_| {},
            |native, _| {
                play(native, answer(ended()));
                for _ in 0..5 {
                    play(native, answer(Err(internal_error(BUSY))));
                }
            },
        )
        .await;
        open.start(1).await;
        let first = open.terminal().await["providerTurnId"].clone();
        open.start(2).await;
        settle().await;
        let second = first.as_str().unwrap().replace(":turn:1", ":turn:2");
        let stop = tokio::spawn(open.runtime.interrupt_turn(open.interrupt(&second, false)));
        open.advance(Duration::from_secs(1)).await;
        assert_eq!(open.terminal().await["status"], "interrupted");
        soon(stop).await.unwrap().unwrap();
        assert_eq!(open.agents.prompts().len(), 2);
    }

    // 6250
    #[tokio::test]
    async fn resends_a_prompt_the_agent_refused_with_an_internal_error_before_starting() {
        let mut open = inactivity(
            |_| {},
            |native, _| play(native, answer(Err(internal_error(REFUSED)))),
        )
        .await;
        open.start(1).await;
        open.advance(Duration::from_secs(2)).await;
        assert_eq!(open.terminal().await["status"], "completed");
        assert_eq!(open.agents.prompts().len(), 2);
    }

    // 6282
    #[tokio::test]
    async fn fails_the_turn_when_the_agent_keeps_refusing_the_prompt() {
        let mut open = inactivity(
            |_| {},
            |native, _| {
                for _ in 0..5 {
                    play(native, answer(Err(internal_error(REFUSED))));
                }
            },
        )
        .await;
        open.start(1).await;
        for _ in 0..3 {
            open.advance(Duration::from_secs(20)).await;
        }
        assert_eq!(open.terminal().await["status"], "failed");
        assert_eq!(open.agents.prompts().len(), 3);
    }

    fn asks_permission() -> ScriptedPrompt {
        let tool = json!({
            "toolCallId": "tool-call-1",
            "title": "Terminal",
            "kind": "execute",
            "status": "pending",
        });
        let mut update = tool.clone();
        update["sessionUpdate"] = json!("tool_call");
        ScriptedPrompt {
            updates: vec![json!({ "sessionId": "mock-session-1", "update": update })],
            permission: Some(json!({
                "sessionId": "mock-session-1",
                "toolCall": tool,
                "options": [
                    { "optionId": "allow-once", "name": "Allow once", "kind": "allow_once" },
                    { "optionId": "reject-once", "name": "Reject", "kind": "reject_once" },
                ],
            })),
            ..answer(ended())
        }
    }

    fn is_pending_request(event: &Value) -> bool {
        event["type"] == "runtime_request.updated" && event["runtimeRequest"]["status"] == "pending"
    }

    // 6311
    #[tokio::test]
    async fn holds_the_inactivity_timeout_while_the_agent_waits_on_an_approval() {
        let mut open = inactivity(|_| {}, |native, _| play(native, asks_permission())).await;
        open.approval_required = true;
        open.start(1).await;
        let pending = open.until(is_pending_request).await.pop().unwrap();
        // Only the request is left open, so it alone holds the deadline.
        open.emit_update(json!({
            "sessionId": "mock-session-1",
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "tool-call-1",
                "status": "completed",
            },
        }))
        .await;
        open.advance(60 * MINUTE).await;
        assert!(open.next_turn_rejected(2).await);
        let response = ProviderAdapterV2RuntimeRequestResponseInput {
            request_id: pending["runtimeRequest"]["id"].as_str().unwrap().to_owned(),
            decision: Some(ProviderApprovalDecision::Accept),
            feedback: None,
            answers: None,
        };
        soon(open.runtime.respond_to_runtime_request(response))
            .await
            .unwrap();
        assert_eq!(open.terminal().await["status"], "completed");
        assert_eq!(open.agents.count(), 1);
    }

    // 6352
    #[tokio::test]
    async fn fails_a_running_prompt_once_when_its_agent_process_exits() {
        let mut open = inactivity(
            |_| {},
            |native, ordinal| match ordinal {
                1 => play(
                    native,
                    ScriptedPrompt {
                        answer: Err(exited()),
                        ..asks_permission()
                    },
                ),
                2 => play(native, hanging()),
                _ => {}
            },
        )
        .await;
        open.approval_required = true;
        open.start(1).await;
        // The dying agent leaves an approval unanswered.
        open.until(is_pending_request).await;
        open.agents.exit(0).await;
        let exited = open.terminal().await;
        assert_eq!(exited["status"], "failed");

        // The replacement's silent prompt still times out.
        open.start(2).await;
        open.advance(15 * MINUTE).await;
        open.start(3).await;
        let silent = open.terminal().await;
        assert_eq!(silent["status"], "failed");
        assert_ne!(silent["providerTurnId"], exited["providerTurnId"]);
        assert_eq!(open.terminal().await["status"], "completed");
        assert_eq!(open.agents.count(), 3);
    }

    /// Force stop kills the agent and then interrupts the turn. As in Node, whichever comes first
    /// names the end of the turn.
    #[tokio::test]
    async fn ends_a_killed_turn_once_by_what_comes_first() {
        for (exit_first, expected) in [(true, "failed"), (false, "interrupted")] {
            let exit = AcpDeferred::new();
            let gate = exit.clone();
            let harness = adapter(
                |flavor| flavor.terminate_runtime_process_group_on_interrupt = true,
                move |native, _| {
                    play(
                        native,
                        ScriptedPrompt {
                            gate: Some(gate.clone()),
                            outlives_exit: true,
                            answer: Err(exited()),
                            ..usage_answer()
                        },
                    );
                },
            )
            .await;
            let mut open = harness.open(None).await;
            open.start(1).await;
            settle().await;
            let interrupt = open.interrupt(FIRST_TURN, true);
            let mut ends = Vec::new();
            if exit_first {
                exit.succeed(());
                ends.push(open.terminal().await);
                soon(open.runtime.interrupt_turn(interrupt)).await.unwrap();
            } else {
                soon(open.runtime.interrupt_turn(interrupt)).await.unwrap();
                ends.push(open.terminal().await);
                exit.succeed(());
            }
            settle().await;
            ends.extend(
                std::iter::from_fn(|| open.events.next().now_or_never())
                    .map(|event| serde_json::to_value(event.unwrap().unwrap()).unwrap())
                    .filter(|event| event["type"] == "turn.terminal"),
            );
            let statuses: Vec<_> = ends.iter().map(|end| &end["status"]).collect();
            assert_eq!(statuses, [expected]);
        }
    }

    // 6388
    #[tokio::test]
    async fn ends_an_open_tool_call_when_its_prompt_fails_or_its_agent_exits() {
        for (exits, follows) in [(true, false), (false, false), (true, true), (false, true)] {
            let harness = adapter_with(
                |flavor| {
                    flavor.prompt_inactivity_timeout = Some(15 * MINUTE);
                    flavor.follow_agent_work_state = follows;
                },
                move |native, ordinal| {
                    if ordinal == 1 {
                        let gate = exits.then(AcpDeferred::new);
                        play(
                            native,
                            ScriptedPrompt {
                                gate,
                                answer: Err(internal_error("Mock prompt failure")),
                                ..tool_then_hang()
                            },
                        );
                    }
                },
                |options| {
                    options.continuation_requests =
                        Some(Arc::new(|_| Box::pin(std::future::ready(()))));
                },
            )
            .await;
            let mut open = harness.open(None).await;
            open.start(1).await;
            let mut events = open.until(is_tracked_tool).await;
            if exits {
                open.agents.exit(0).await;
            }
            events.extend(open.until(|event| event["type"] == "turn.terminal").await);
            assert_eq!(tool_statuses(&events).last(), Some(&json!("failed")));
            assert_eq!(events.last().unwrap()["status"], "failed");
        }
    }

    // 6438
    #[tokio::test]
    async fn ends_a_running_tool_call_when_its_session_closes_mid_prompt() {
        let mut open = inactivity(|_| {}, |native, _| play(native, tool_then_hang())).await;
        open.start(1).await;
        open.until(is_tracked_tool).await;
        let Open {
            runtime,
            mut events,
            ..
        } = open;
        drop(runtime);
        let ended = ["completed", "failed", "interrupted", "cancelled"];
        soon(async {
            loop {
                let event = serde_json::to_value(events.next().await.unwrap().unwrap()).unwrap();
                let status = event["turnItem"]["status"].as_str().unwrap_or_default();
                if is_tracked_tool(&event) && ended.contains(&status) {
                    break;
                }
            }
        })
        .await;
    }

    // 7427, without its count of session events
    #[tokio::test]
    async fn replaces_the_acp_session_and_clears_conversation_state_on_rollback() {
        let gate = AcpDeferred::new();
        let first = Mutex::new(VecDeque::from([gate.clone()]));
        let harness = adapter(
            |_| {},
            move |native, _| {
                if let Some(gate) = lock(&first).pop_front() {
                    play(
                        native,
                        ScriptedPrompt {
                            gate: Some(gate),
                            ..answer(ended())
                        },
                    );
                }
            },
        )
        .await;
        harness.mcp_sessions.set(mcp_session(
            "rollback-target",
            "http://127.0.0.1:43124/mcp",
            "Bearer rollback-target-token",
        ));
        let mut open = harness.open(None).await;
        assert_eq!(
            open.runtime.provider_session()["capabilities"]["threads"]["canRollbackThread"],
            true
        );
        open.start(1).await;
        let active = open
            .runtime
            .rollback_thread(rollback(open.thread.clone()))
            .await;
        assert!(matches!(
            active,
            Err(ProviderAdapterV2Error::RollbackThread { .. })
        ));
        gate.succeed(());
        open.terminal().await;

        let mut target = open.thread.clone();
        target["appThreadId"] = json!("rollback-target");
        let rolled_back = soon(open.runtime.rollback_thread(rollback(target)))
            .await
            .unwrap();
        let thread = rolled_back.provider_thread;
        assert_eq!(native_id(&thread), "mock-session-1");
        {
            let inputs = lock(&open.agents.inputs);
            let environment = inputs[1].process_environment.as_ref().unwrap();
            assert_eq!(
                environment["T3_ACP_MCP_AUTHORIZATION"],
                "Bearer rollback-target-token"
            );
            assert_eq!(environment["ORTRES_THREAD_ID"], "rollback-target");
            assert_eq!(
                server_variable(&inputs[1].mcp_servers[0], "T3_ACP_MCP_AUTHORIZATION"),
                "Bearer rollback-target-token"
            );
        }
        let snapshot = open
            .runtime
            .read_thread_snapshot(ProviderAdapterV2ReadThreadSnapshotInput {
                provider_thread: thread.clone(),
            })
            .await
            .unwrap();
        assert_eq!(snapshot.messages, Vec::<Value>::new());
        open.start_in(&thread, 2).await.unwrap();
        assert_eq!(open.terminal().await["status"], "completed");
        let prompts = open.agents.prompts();
        assert_eq!(prompts.len(), 2);
        // The agent reuses its session id, so only the rollback reset resends these notes.
        let last = prompts[1]["prompt"].as_array().unwrap().last().unwrap();
        assert!(last["text"].as_str().unwrap().contains("<runtime_info>"));
    }

    fn mcp_session(thread: &str, endpoint: &str, authorization: &str) -> McpProviderSessionConfig {
        McpProviderSessionConfig {
            environment_id: "environment".to_owned(),
            thread_id: thread.to_owned(),
            provider_session_id: "mcp-session".to_owned(),
            provider_instance_id: "instance".to_owned(),
            project_id: None,
            agent_profile_id: None,
            endpoint: endpoint.to_owned(),
            authorization_header: authorization.to_owned(),
            browser_tools_available: false,
            capabilities: None,
            agent_device_environment: None,
            inference_gateway: None,
            has_pending_wake: None,
        }
    }

    fn server_variable(server: &AcpMcpServer, name: &str) -> Value {
        let server = json!(server);
        server["env"]
            .as_array()
            .unwrap()
            .iter()
            .find(|variable| variable["name"] == name)
            .unwrap()["value"]
            .clone()
    }

    // 9258
    #[tokio::test]
    async fn treats_a_second_hard_stop_as_success_when_the_turn_is_already_gone() {
        let harness = adapter(
            |flavor| {
                flavor.interrupt_prompt_on_cancel = Some(false);
                flavor.restart_runtime_after_interrupt = true;
                flavor.terminate_runtime_process_group_on_interrupt = true;
            },
            |native, _| play(native, hanging()),
        )
        .await;
        let mut open = harness.open(None).await;
        open.start(1).await;
        let running = open
            .until(|event| {
                event["type"] == "provider_turn.updated"
                    && event["providerTurn"]["status"] == "running"
            })
            .await
            .pop()
            .unwrap();
        let turn_id = running["providerTurn"]["id"].as_str().unwrap().to_owned();
        settle().await;
        assert_eq!(open.agents.prompts().len(), 1);
        for _ in 0..2 {
            soon(open.runtime.interrupt_turn(open.interrupt(&turn_id, true)))
                .await
                .unwrap();
        }
        let terminal = open.terminal().await;
        assert_eq!(
            (&terminal["status"], &terminal["providerTurnId"]),
            (&json!("interrupted"), &json!(turn_id))
        );
    }
}

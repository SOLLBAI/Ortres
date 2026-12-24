#![allow(dead_code, clippy::result_large_err, clippy::type_complexity)]

//! Port of `apps/server/src/orchestration-v2/Adapters/AntigravityAdapterV2.ts`: Antigravity's
//! flavor of the ACP adapter. It lives here because what it wires together is in this binary.

use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use futures::FutureExt;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use ortres_provider::acp_session_config::AcpSessionModeState;
use ortres_provider::acp_tool_call::{AcpToolCallState, AcpToolCallStatus};
use ortres_provider::antigravity_questions::{
    antigravity_approval_options, extract_antigravity_user_input_question,
    make_antigravity_user_input_response,
};
use ortres_provider::antigravity_session_repairs::{
    AntigravityReadRepair, AntigravityUpdateStepsPlans, antigravity_command_outlives_prompt,
    antigravity_tool_outlives_prompt,
};
use ortres_provider::provider_acp::server_adapter::acp_model_selection_error::{
    AcpAdapterV2Flavor, AcpCause, AcpClientFileSystem, AcpExtractedPermissionQuestion,
    AcpPostSettleCommandHold, AcpTask,
};
use ortres_provider::provider_acp::server_adapter::acp_negotiated_flag::{
    AcpAdapterV2SubagentUpdate, AcpNegotiatedFlag, AcpSubagentUpdateStatus,
    acp_provider_capabilities_v2,
};
use ortres_provider::provider_acp::server_adapter::acp_runtime::{
    AcpNotificationHandler, AcpPromptOptions, AcpRequestHandler, AcpRuntime, AcpRuntimeRef,
    AcpSessionActivationOptions, AcpSessionRuntimeEvent, AcpSetConfigOptionOptions,
    AcpSharedProcessPoolRef,
};
use ortres_provider::provider_acp::server_adapter::acp_session::{
    AcpSessionFlavor, AcpSessionOptions,
};
use ortres_provider::provider_acp::server_adapter::make_acp_adapter_v2::{
    AcpAdapterV2, AcpAdapterV2Services, make_acp_adapter_v2,
};
use ortres_provider::provider_acp::server_adapter::node_status::PromptOutcomeCheck;
use ortres_provider::provider_acp::server_adapter::{
    AcpAdapterV2NativeLogging, AcpAdapterV2RuntimeInput, AcpCallback,
};
use ortres_provider::provider_acp_registry::server_probe::acp_registry_probe_result::AcpSessionRuntimeStartResult;
use ortres_provider::provider_adapter_input::{ProviderAdapterV2RuntimePolicy, RuntimeMode};
use ortres_provider::provider_core::server_provider_continuation_requests::ProviderContinuationRequest;
use ortres_provider::provider_core::server_runtime_instructions::PULL_REQUEST_LINKING_INSTRUCTIONS;
use ortres_provider::provider_options::OptionValue;
use ortres_provider::server_acp_session_router::AcpError;
use ortres_provider::server_acp_session_runtime::AcpProcessGroupTerminationError;
use ortres_shared::js_text::js_trim;
use ortres_shared::node_runtime::SelfInvocation;
use ortres_shared::server_settings::ANTIGRAVITY_DEFAULT_MODEL;
use serde_json::{Value, json};

use crate::antigravity_auth_support::{
    AcpErrorSurface, AcpRequestError, AcpTransportError, is_antigravity_sign_in_required_error,
};
use crate::antigravity_callback::ProviderSetupError;
use crate::antigravity_child_work::{
    ANTIGRAVITY_SUBAGENT_BATCH_TITLE, antigravity_subagent_launches,
    describe_antigravity_subagent_launches, find_detached_invoke_record,
};
use crate::provider::acp::antigravity_acp_support::image_mime_types::{
    AntigravityPromptInput, LocalPromptFiles, build_antigravity_prompt,
};
use crate::provider::acp::antigravity_acp_support::{
    AcpRuntimePolicy, AntigravityModelRuntime, antigravity_appends_system_prompt,
    antigravity_permission_disposition, antigravity_permission_mode,
    antigravity_runtime_mode_for_session_mode, antigravity_steers_with_prompt,
    apply_antigravity_acp_model_selection,
};
use crate::provider::acp::antigravity_client_files::read_antigravity_client_text_file;
use crate::provider::user_input_attachments::ChatAttachment;

pub const ANTIGRAVITY_PROVIDER: &str = "antigravity";

/// `AntigravityProviderCapabilitiesV2`.
pub fn antigravity_provider_capabilities_v2() -> Value {
    let mut capabilities = acp_provider_capabilities_v2();
    capabilities["sessions"]["supportsModelSwitchInSession"] = json!(true);
    capabilities["sessions"]["supportsRuntimeModeSwitchInSession"] = json!(true);
    capabilities["tools"]["supportsMcpTools"] = json!(true);
    capabilities["subagents"]["supportsSubagents"] = json!(true);
    capabilities
}

/// `AntigravityAdapterV2RuntimeInput`, with what `makeRuntime` adds to it. Thread variables
/// reach the driver in `input.process_environment`.
pub struct AntigravityAdapterV2RuntimeInput {
    pub input: AcpAdapterV2RuntimeInput<AcpSharedProcessPoolRef>,
    pub client_file_reads: bool,
    pub session_system_prompt_append: &'static str,
}

/// `AcpError | ProviderSetupError` of the options' `makeRuntime`.
#[derive(Debug, Clone, PartialEq)]
pub enum AntigravityRuntimeError {
    Acp(AcpError),
    Setup(ProviderSetupError),
}

pub type MadeRuntime = Result<AcpRuntimeRef, AntigravityRuntimeError>;
pub type MakeAntigravityRuntime = AcpTask<AntigravityAdapterV2RuntimeInput, MadeRuntime>;
/// `withProcess(stop, task)`.
pub type WithProcess = Arc<
    dyn Fn(
            Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>,
            BoxFuture<'static, MadeRuntime>,
        ) -> BoxFuture<'static, Result<MadeRuntime, ProviderSetupError>>
        + Send
        + Sync,
>;

/// `AntigravityAdapterV2Options` with `AntigravityFlavorServices`. The protocol helpers and the
/// turn-outcome watcher that have no Rust port are members named after them.
#[derive(Clone)]
pub struct AntigravityAdapterV2Options {
    pub instance_id: String,
    pub self_invocation: SelfInvocation,
    pub make_runtime: MakeAntigravityRuntime,
    pub with_process: WithProcess,
    pub default_model: Arc<dyn Fn() -> BoxFuture<'static, Option<String>> + Send + Sync>,
    pub supports_native_goals: Option<Arc<dyn Fn() -> BoxFuture<'static, bool> + Send + Sync>>,
    /// `(started, cwd)`.
    pub on_session_started: Option<
        Arc<dyn Fn(AcpSessionRuntimeStartResult, String) -> BoxFuture<'static, ()> + Send + Sync>,
    >,
    pub on_session_event:
        Option<Arc<dyn Fn(Value, String) -> BoxFuture<'static, ()> + Send + Sync>>,
    pub native_logging: Option<Arc<dyn Fn(&str) -> AcpAdapterV2NativeLogging + Send + Sync>>,
    pub continuation_requests: Option<AcpCallback<ProviderContinuationRequest>>,
    /// The agent's GEMINI_HOME. Its session logs show turns that ended on an upstream error.
    pub profile_directory: Option<String>,
    /// `host.paths.attachmentsDir`.
    pub attachments_dir: String,
    pub classify_antigravity_subagent_tool_call:
        Arc<dyn Fn(&AcpToolCallState) -> Option<&'static str> + Send + Sync>,
    pub antigravity_subagent_output: Arc<dyn Fn(&AcpToolCallState) -> Option<String> + Send + Sync>,
    pub normalize_antigravity_tool_call:
        Arc<dyn Fn(&AcpToolCallState) -> AcpToolCallState + Send + Sync>,
    /// `(profileDirectory, sessionId)`.
    pub watch_antigravity_prompt_outcome: AcpTask<(String, String), PromptOutcomeCheck>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn error_surface(error: &AcpError) -> AcpErrorSurface {
    match error.error_tag {
        "AcpRequestError" => AcpErrorSurface::Request(AcpRequestError {
            code: error.code,
            error_message: error.error_message.clone(),
        }),
        "AcpTransportError" => AcpErrorSurface::Transport(AcpTransportError {
            detail: error.error_message.clone(),
        }),
        _ => AcpErrorSurface::Other(json!(error.error_message)),
    }
}

fn request_error(code: i64, error_message: String, data: Option<Value>) -> AcpError {
    AcpError {
        error_tag: "AcpRequestError",
        code,
        error_message,
        data,
        method: None,
        operation: None,
        cause: None,
    }
}

fn acp_error(error: AcpErrorSurface) -> AcpError {
    match error {
        AcpErrorSurface::Request(error) => request_error(error.code, error.error_message, None),
        AcpErrorSurface::Transport(error) => {
            AcpError::transport(&error.detail, error.detail.clone())
        }
        AcpErrorSurface::Other(value) => {
            let detail = value.to_string();
            AcpError::transport(&detail, detail.clone())
        }
    }
}

fn setup_failure(error: ProviderSetupError) -> AcpError {
    AcpError::transport(&error.detail, error.detail.clone())
}

/// The state one runtime's session-update handler keeps across updates.
#[derive(Default)]
struct Repairs {
    reads: Mutex<AntigravityReadRepair>,
    plans: Mutex<AntigravityUpdateStepsPlans>,
    /// Served reads are reported from the read handler, so they take turns with agent updates.
    updates: tokio::sync::Mutex<()>,
    project_update: Mutex<Option<AcpNotificationHandler>>,
}

/// The runtime `makeRuntime` returns: `{ ...runtime, handleReadTextFile, prompt,
/// handleSessionUpdate, start }`.
struct AntigravityRuntime {
    inner: AcpRuntimeRef,
    repairs: Arc<Repairs>,
    cwd: String,
    options: AntigravityAdapterV2Options,
}

macro_rules! forward_handlers {
    ($($handler:ident $method:ident,)+) => {
        $(
            fn $method(&self, handler: $handler) -> BoxFuture<'static, ()> {
                self.inner.$method(handler)
            }
        )+
    };
}

impl AcpRuntime for AntigravityRuntime {
    forward_handlers!(
        AcpRequestHandler handle_request_permission,
        AcpRequestHandler handle_elicitation,
        AcpRequestHandler handle_mcp_connect,
        AcpRequestHandler handle_mcp_message,
        AcpRequestHandler handle_mcp_disconnect,
        AcpNotificationHandler handle_mcp_notification,
        AcpRequestHandler handle_write_text_file,
        AcpRequestHandler handle_create_terminal,
        AcpRequestHandler handle_terminal_output,
        AcpRequestHandler handle_terminal_wait_for_exit,
        AcpRequestHandler handle_terminal_kill,
        AcpRequestHandler handle_terminal_release,
    );

    fn handle_ext_request(
        &self,
        method: &str,
        handler: AcpRequestHandler,
    ) -> BoxFuture<'static, ()> {
        self.inner.handle_ext_request(method, handler)
    }

    fn handle_ext_notification(
        &self,
        method: &str,
        handler: AcpNotificationHandler,
    ) -> BoxFuture<'static, ()> {
        self.inner.handle_ext_notification(method, handler)
    }

    fn handle_read_text_file(&self, handler: AcpRequestHandler) -> BoxFuture<'static, ()> {
        let repairs = Arc::clone(&self.repairs);
        self.inner
            .handle_read_text_file(Arc::new(move |request, context| {
                let path = request
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let answered = handler(request, context);
                let repairs = Arc::clone(&repairs);
                async move {
                    let answer = answered.await;
                    let served = lock(&repairs.reads).attempted(&path, answer.is_ok());
                    let project = lock(&repairs.project_update).clone();
                    if let (Some(served), Some(project)) = (served, project) {
                        let _permit = repairs.updates.lock().await;
                        let _ = project(json!({
                            "sessionId": served.session_id,
                            "update": {
                                "sessionUpdate": "tool_call_update",
                                "toolCallId": served.tool_call_id,
                                "status": "completed",
                            },
                        }))
                        .await;
                    }
                    answer
                }
                .boxed()
            }))
    }

    fn handle_session_update(&self, handler: AcpNotificationHandler) -> BoxFuture<'static, ()> {
        *lock(&self.repairs.project_update) = Some(Arc::clone(&handler));
        let repairs = Arc::clone(&self.repairs);
        self.inner
            .handle_session_update(Arc::new(move |notification| {
                let repaired = lock(&repairs.reads).repair(&notification);
                let update = lock(&repairs.plans).apply(&repaired);
                let repairs = Arc::clone(&repairs);
                let handler = Arc::clone(&handler);
                async move {
                    let Some(update) = update else {
                        return Ok(());
                    };
                    let _permit = repairs.updates.lock().await;
                    handler(update).await
                }
                .boxed()
            }))
    }

    fn initialize(&self) -> BoxFuture<'static, Result<Value, AcpError>> {
        self.inner.initialize()
    }

    fn start(&self) -> BoxFuture<'static, Result<AcpSessionRuntimeStartResult, AcpError>> {
        let started = self.inner.start();
        let on_session_started = self.options.on_session_started.clone();
        let cwd = self.cwd.clone();
        async move {
            let started = started.await?;
            if let Some(on_session_started) = on_session_started {
                on_session_started(started.clone(), cwd).await;
            }
            Ok(started)
        }
        .boxed()
    }

    fn shared_process_key(&self) -> Option<String> {
        self.inner.shared_process_key()
    }

    fn get_events(&self) -> BoxStream<'static, AcpSessionRuntimeEvent> {
        self.inner.get_events()
    }

    fn drain_events(&self) -> BoxFuture<'static, ()> {
        self.inner.drain_events()
    }

    fn get_mode_state(&self) -> BoxFuture<'static, Option<AcpSessionModeState>> {
        self.inner.get_mode_state()
    }

    fn get_config_options(&self) -> BoxFuture<'static, Vec<Value>> {
        self.inner.get_config_options()
    }

    fn config_option_changes(&self) -> BoxStream<'static, Vec<Value>> {
        self.inner.config_option_changes()
    }

    fn request(&self, method: &str, params: Value) -> BoxFuture<'static, Result<Value, AcpError>> {
        self.inner.request(method, params)
    }

    fn load_session(
        &self,
        session_id: &str,
        options: AcpSessionActivationOptions,
    ) -> BoxFuture<'static, Result<AcpSessionRuntimeStartResult, AcpError>> {
        self.inner.load_session(session_id, options)
    }

    fn resume_session(
        &self,
        session_id: &str,
        options: AcpSessionActivationOptions,
    ) -> BoxFuture<'static, Result<AcpSessionRuntimeStartResult, AcpError>> {
        self.inner.resume_session(session_id, options)
    }

    fn fork_session(
        &self,
        session_id: &str,
        options: AcpSessionActivationOptions,
        meta: Option<Value>,
    ) -> BoxFuture<'static, Result<AcpSessionRuntimeStartResult, AcpError>> {
        self.inner.fork_session(session_id, options, meta)
    }

    fn close_session(&self) -> BoxFuture<'static, Result<Value, AcpError>> {
        self.inner.close_session()
    }

    fn prompt(
        &self,
        payload: Value,
        options: AcpPromptOptions,
    ) -> BoxFuture<'static, Result<Value, AcpError>> {
        lock(&self.repairs.reads).reset();
        self.inner.prompt(payload, options)
    }

    fn cancel(&self) -> BoxFuture<'static, Result<(), AcpError>> {
        self.inner.cancel()
    }

    fn terminate_process_group(
        &self,
    ) -> Option<BoxFuture<'static, Result<(), AcpProcessGroupTerminationError>>> {
        self.inner.terminate_process_group()
    }

    fn set_mode(&self, mode_id: &str) -> BoxFuture<'static, Result<Value, AcpError>> {
        self.inner.set_mode(mode_id)
    }

    fn set_session_model(
        &self,
        model_id: &str,
        meta: Option<Value>,
    ) -> BoxFuture<'static, Result<Value, AcpError>> {
        self.inner.set_session_model(model_id, meta)
    }

    fn set_model(&self, model: &str) -> BoxFuture<'static, Result<(), AcpError>> {
        self.inner.set_model(model)
    }

    fn set_config_option(
        &self,
        config_id: &str,
        value: OptionValue,
        options: AcpSetConfigOptionOptions,
    ) -> BoxFuture<'static, Result<Value, AcpError>> {
        self.inner.set_config_option(config_id, value, options)
    }

    fn dispose(&self) -> BoxFuture<'static, ()> {
        self.inner.dispose()
    }
}

/// The adapter's runtime as a model selection uses it; keeps the agent's own error.
struct ModelRuntime {
    runtime: AcpRuntimeRef,
    failed: Mutex<Option<AcpError>>,
}

impl ModelRuntime {
    async fn write(
        &self,
        config_id: &str,
        value: &str,
        allow_unlisted_value: bool,
    ) -> Result<(), AcpErrorSurface> {
        self.runtime
            .set_config_option(
                config_id,
                OptionValue::String(value.to_owned()),
                AcpSetConfigOptionOptions {
                    allow_unlisted_value,
                    ..AcpSetConfigOptionOptions::default()
                },
            )
            .await
            .map(|_| ())
            .map_err(|error| self.keep(error))
    }

    fn keep(&self, error: AcpError) -> AcpErrorSurface {
        let surface = error_surface(&error);
        *lock(&self.failed) = Some(error);
        surface
    }
}

impl AntigravityModelRuntime for ModelRuntime {
    fn get_config_options(&self) -> BoxFuture<'_, Vec<Value>> {
        self.runtime.get_config_options()
    }

    fn set_model<'a>(&'a self, model: &'a str) -> BoxFuture<'a, Result<(), AcpErrorSurface>> {
        async move {
            self.runtime
                .set_model(model)
                .await
                .map_err(|error| self.keep(error))
        }
        .boxed()
    }

    fn set_config_option<'a>(
        &'a self,
        config_id: &'a str,
        value: &'a str,
        allow_unlisted_value: bool,
    ) -> BoxFuture<'a, Result<(), AcpErrorSurface>> {
        self.write(config_id, value, allow_unlisted_value).boxed()
    }
}

async fn apply_model_selection(
    runtime: AcpRuntimeRef,
    model: String,
    default_model: Option<String>,
) -> Result<Option<String>, AcpError> {
    let runtime = ModelRuntime {
        runtime,
        failed: Mutex::default(),
    };
    let model = (model != ANTIGRAVITY_DEFAULT_MODEL).then_some(model);
    apply_antigravity_acp_model_selection(
        &runtime,
        model.as_deref(),
        default_model.as_deref(),
        |cause| {
            lock(&runtime.failed)
                .take()
                .unwrap_or_else(|| acp_error(cause))
        },
    )
    .await
}

/// `extractAntigravitySubagentUpdate`. Native subagent tools report no child session ids, so
/// children stay read-only. Only permission prompts carry the launch; `NativeChildWorkQuery`
/// matches their ids by this text.
fn extract_antigravity_subagent_update(
    options: &AntigravityAdapterV2Options,
    tool_call: &AcpToolCallState,
) -> Option<AcpAdapterV2SubagentUpdate> {
    if (options.classify_antigravity_subagent_tool_call)(tool_call) != Some("subagent") {
        return None;
    }
    let status = match tool_call.status {
        Some(AcpToolCallStatus::Failed) => AcpSubagentUpdateStatus::Failed,
        Some(AcpToolCallStatus::Pending) => AcpSubagentUpdateStatus::Pending,
        _ => AcpSubagentUpdateStatus::Running,
    };
    let launch = tool_call
        .data
        .get("rawInput")
        .and_then(antigravity_subagent_launches)
        .map(|launches| describe_antigravity_subagent_launches(&launches));
    let (title, prompt) = match launch {
        Some((title, prompt)) => (Some(title), Some(prompt)),
        None => (None, None),
    };
    let output = || (options.antigravity_subagent_output)(tool_call);
    Some(AcpAdapterV2SubagentUpdate {
        native_task_id: tool_call.tool_call_id.clone(),
        prompt: prompt
            .or_else(output)
            .or_else(|| tool_call.detail.clone())
            .or_else(|| tool_call.title.clone())
            .unwrap_or_else(|| ANTIGRAVITY_SUBAGENT_BATCH_TITLE.to_owned()),
        title: Some(title.unwrap_or_else(|| ANTIGRAVITY_SUBAGENT_BATCH_TITLE.to_owned())),
        model: None,
        status,
        child_session_id: None,
        result: (status == AcpSubagentUpdateStatus::Failed)
            .then(output)
            .flatten(),
        suppress_normal_tool: false,
    })
}

fn runtime_mode_name(mode: RuntimeMode) -> &'static str {
    match mode {
        RuntimeMode::ApprovalRequired => "approval-required",
        RuntimeMode::AutoAcceptEdits => "auto-accept-edits",
        RuntimeMode::Auto => "auto",
        RuntimeMode::FullAccess => "full-access",
    }
}

fn runtime_mode(name: &str) -> Option<RuntimeMode> {
    [
        RuntimeMode::ApprovalRequired,
        RuntimeMode::AutoAcceptEdits,
        RuntimeMode::Auto,
        RuntimeMode::FullAccess,
    ]
    .into_iter()
    .find(|mode| runtime_mode_name(*mode) == name)
}

fn permission_policy(policy: &ProviderAdapterV2RuntimePolicy) -> AcpRuntimePolicy {
    AcpRuntimePolicy {
        runtime_mode: runtime_mode_name(policy.runtime_mode).to_owned(),
        cwd: policy.cwd.clone(),
        approval_policy: policy.approval_policy.clone(),
        sandbox_policy: policy.sandbox_policy.clone(),
        // Without a workspace the policy only knows fewer writable roots.
        workspace: policy
            .workspace
            .as_ref()
            .and_then(|workspace| serde_json::to_value(workspace).ok()),
    }
}

async fn make_runtime(
    options: AntigravityAdapterV2Options,
    input: AcpAdapterV2RuntimeInput<AcpSharedProcessPoolRef>,
) -> Result<AcpRuntimeRef, AcpError> {
    let cwd = input.cwd.clone();
    let made: Arc<OnceLock<AcpRuntimeRef>> = Arc::default();
    let stop = {
        let made = Arc::clone(&made);
        Arc::new(move || match made.get() {
            Some(runtime) => runtime.dispose(),
            None => async {}.boxed(),
        }) as Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>
    };
    let task = (options.make_runtime)(AntigravityAdapterV2RuntimeInput {
        input,
        client_file_reads: true,
        session_system_prompt_append: PULL_REQUEST_LINKING_INSTRUCTIONS,
    });
    let runtime = (options.with_process)(stop, task)
        .await
        .map_err(setup_failure)?
        .map_err(|error| match error {
            AntigravityRuntimeError::Acp(error) => error,
            AntigravityRuntimeError::Setup(error) => setup_failure(error),
        })?;
    let _ = made.set(Arc::clone(&runtime));
    Ok(Arc::new(AntigravityRuntime {
        inner: runtime,
        repairs: Arc::default(),
        cwd,
        options,
    }))
}

async fn attachment_prompt(
    text: String,
    attachments: Vec<Value>,
    resolve: Arc<dyn Fn(&Value) -> Option<String> + Send + Sync>,
    prompt_capabilities: Option<Value>,
) -> Result<Vec<Value>, AcpError> {
    let attachments = attachments
        .into_iter()
        .map(serde_json::from_value)
        .collect::<Result<Vec<ChatAttachment>, _>>()
        .map_err(|error| AcpError::transport("Invalid attachment.", error.to_string()))?;
    let resolve_attachment_path = move |attachment: &ChatAttachment| {
        serde_json::to_value(attachment)
            .ok()
            .and_then(|value| resolve(&value))
    };
    let mut blocks = build_antigravity_prompt(
        &LocalPromptFiles,
        AntigravityPromptInput {
            input: Some(&text),
            attachments: &attachments,
            resolve_attachment_path: &resolve_attachment_path,
            prompt_capabilities: prompt_capabilities.as_ref(),
        },
    )
    .await
    .map_err(acp_error)?;
    if !js_trim(&text).is_empty() && !blocks.is_empty() {
        blocks.remove(0);
    }
    Ok(blocks)
}

/// `makeAntigravityAcpAdapterFlavor`.
pub fn make_antigravity_acp_adapter_flavor(
    options: AntigravityAdapterV2Options,
) -> AcpSessionFlavor {
    let make: AcpTask<
        AcpAdapterV2RuntimeInput<AcpSharedProcessPoolRef>,
        Result<AcpRuntimeRef, AcpError>,
    > = {
        let options = options.clone();
        Arc::new(move |input| make_runtime(options.clone(), input).boxed())
    };
    let mut flavor = AcpAdapterV2Flavor::new(
        ANTIGRAVITY_PROVIDER.to_owned(),
        antigravity_provider_capabilities_v2(),
        make,
    );
    flavor.runtime_harness = Some("Antigravity".to_owned());
    flavor.supports_native_goals = Some(
        options
            .supports_native_goals
            .clone()
            .unwrap_or_else(|| Arc::new(|| async { false }.boxed())),
    );
    // Agents that advertise HTTP MCP skip the stdio bridge process; others keep stdio.
    flavor.mcp_over_http = Some(true);
    flavor.session_carries_pull_request_linking = Some(Arc::new(antigravity_appends_system_prompt));
    flavor.build_attachment_prompt = Some(Arc::new(|input| {
        attachment_prompt(
            input.text,
            input.attachments,
            input.resolve_attachment_path,
            input.prompt_capabilities,
        )
        .boxed()
    }));
    // Loading history replays tool calls; resume avoids replay.
    flavor.subagents_idle_on_turn_completion = true;
    // A finished background command or timer wakes the agent with no prompt open: it streams a
    // reply and asks for permissions, and no prompt response ever ends that reply.
    flavor.enable_post_settle_continuation = Some(AcpNegotiatedFlag::Fixed(true));
    flavor.defer_finalize_for_background_work = Some(AcpNegotiatedFlag::Fixed(true));
    flavor.wake_on_detached_request = true;
    flavor.reply_ends_with_usage_update = true;
    flavor.tool_outlives_prompt = Some(Arc::new(antigravity_tool_outlives_prompt));
    // agy sometimes loses the terminal update or wake for a background command, which would
    // hold the turn in Working forever. 30 minutes still leaves long commands room.
    flavor.post_settle_command_hold = Some(AcpPostSettleCommandHold {
        timeout: Duration::from_secs(30 * 60),
        is_command: Arc::new(antigravity_command_outlives_prompt),
    });
    // session/cancel ends the agent's running commands, so only Stop sends it once the prompt
    // has ended. A message sent while a command runs leaves the command alone.
    flavor.preserve_runtime_on_settled_interrupt = true;
    // `agy acp` reads a prompt sent mid-turn as a steer; cancel-and-restart killed its
    // subagents.
    flavor.steers_with_prompt = Some(Arc::new(antigravity_steers_with_prompt));
    flavor.on_session_event = options.on_session_event.clone();
    let default_model = Arc::clone(&options.default_model);
    flavor.apply_model_selection = Some(Arc::new(move |input| {
        let default_model = default_model();
        async move {
            apply_model_selection(
                input.runtime,
                input.model_selection.model,
                default_model.await,
            )
            .await
        }
        .boxed()
    }));
    flavor.session_mode_for_policy = Some(Arc::new(|policy: &ProviderAdapterV2RuntimePolicy| {
        antigravity_permission_mode(runtime_mode_name(policy.runtime_mode)).map(str::to_owned)
    }));
    flavor.runtime_mode_for_session_mode = Some(Arc::new(|mode_id: &str| {
        antigravity_runtime_mode_for_session_mode(mode_id).and_then(runtime_mode)
    }));
    let attachments_dir = options.attachments_dir.clone();
    flavor.client_file_system = Some(AcpClientFileSystem {
        read_text_file: Arc::new(move |request, cwd| {
            let allowed_roots: Vec<String> =
                cwd.into_iter().chain([attachments_dir.clone()]).collect();
            async move {
                read_antigravity_client_text_file(&allowed_roots, &request).map_err(|error| {
                    request_error(
                        error.get("code").and_then(Value::as_i64).unwrap_or(-32603),
                        error
                            .get("errorMessage")
                            .or_else(|| error.get("message"))
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        error.get("data").cloned(),
                    )
                })
            }
            .boxed()
        }),
        write_text_file: None,
    });
    flavor.permission_disposition = Some(Arc::new(
        |policy: &ProviderAdapterV2RuntimePolicy, request: &Value| {
            antigravity_permission_disposition(&permission_policy(policy), request)
        },
    ));
    flavor.approval_options = Some(Arc::new(antigravity_approval_options));
    flavor.extract_permission_question = Some(Arc::new(|request: &Value| {
        let question = extract_antigravity_user_input_question(request)?;
        let request = request.clone();
        Some(AcpExtractedPermissionQuestion {
            question,
            respond: Box::new(move |answers| {
                make_antigravity_user_input_response(&request, answers)
            }),
        })
    }));
    let normalize = Arc::clone(&options.normalize_antigravity_tool_call);
    flavor.normalize_tool_call = Some(Arc::new(move |tool_call: &AcpToolCallState| {
        normalize(tool_call)
    }));
    let subagents = options.clone();
    flavor.extract_subagent_update = Some(Arc::new(move |tool_call: &AcpToolCallState| {
        extract_antigravity_subagent_update(&subagents, tool_call)
    }));
    flavor.supports_image_prompts = true;
    flavor.compact_via_advertised_command = true;
    flavor.requires_sign_in = Some(Arc::new(|cause: &AcpCause| {
        cause
            .downcast_ref::<AcpError>()
            .is_some_and(|error| is_antigravity_sign_in_required_error(&error_surface(error)))
    }));
    flavor.checks_version_at_handshake = true;
    // Antigravity can leave a prompt open without updates; long tools and approvals pause this.
    flavor.prompt_inactivity_timeout = Some(Duration::from_secs(15 * 60));
    flavor.reports_per_turn_prompt_usage = true;
    flavor.gemini_prompt_usage = true;
    if let Some(profile) = options.profile_directory.clone() {
        let watch = Arc::clone(&options.watch_antigravity_prompt_outcome);
        let directory = profile.clone();
        flavor.watch_prompt_outcome = Some(Arc::new(move |session_id| {
            watch((directory.clone(), session_id))
        }));
        let directory = profile.clone();
        flavor.subagents_outliving_prompt = Some(Arc::new(move |session_id, native_task_ids| {
            let directory = directory.clone();
            async move {
                find_detached_invoke_record::read_antigravity_children_at_work(
                    &directory,
                    &session_id,
                    &native_task_ids,
                )
                .await
            }
            .boxed()
        }));
        flavor.has_pending_reply = Some(Arc::new(move |session_id| {
            let directory = profile.clone();
            async move {
                find_detached_invoke_record::read_antigravity_pending_reply(&directory, &session_id)
                    .await
            }
            .boxed()
        }));
    }
    flavor
}

/// `makeAntigravityAdapterV2`.
pub async fn make_antigravity_adapter_v2(
    options: AntigravityAdapterV2Options,
    services: AcpAdapterV2Services,
) -> AcpAdapterV2 {
    let instance_id = options.instance_id.clone();
    let self_invocation = options.self_invocation.clone();
    let native_logging = options.native_logging.clone();
    let continuation_requests = options.continuation_requests.clone();
    make_acp_adapter_v2(
        AcpSessionOptions {
            instance_id,
            flavor: Arc::new(make_antigravity_acp_adapter_flavor(options)),
            self_invocation,
            client_terminals: None,
            native_logging,
            continuation_requests,
            test_hooks: None,
        },
        services,
    )
    .await
}

#[cfg(test)]
mod adapter_tests;

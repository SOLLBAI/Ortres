#![allow(clippy::result_large_err, clippy::type_complexity)]

//! `ProviderAdapterV2` and `ProviderAdapterV2SessionRuntime` of the ACP Registry adapters as
//! methods of the internal socket. Node opens `internal.acpRegistry.connect` first. That stream
//! carries what this process needs of Node, and its end stops every session of the connection.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use futures::future::{BoxFuture, ready};
use futures::{FutureExt as _, StreamExt as _, stream};
use ortres_protocol::server::ChunkStream;
use ortres_protocol::{Failure, Router};
use ortres_provider::provider_acp::server_adapter::acp_session_scope::lock;
use ortres_provider::provider_acp::server_native_logging::NativeEventWrite;
use ortres_provider::provider_acp_registry::server_acp_registry_runtime_coordinator::{
    AcpRegistryRuntimeCoordinator, make as make_runtime_coordinator,
};
use ortres_provider::provider_acp_registry::server_acp_registry_support::AcpRegistryError;
use ortres_provider::provider_acp_registry::server_acp_registry_support::with_cline_thinking::ResolvedAcpRegistryAgent;
use ortres_provider::provider_acp_registry::server_probe::acp_registry_probe_result::AcpRegistryCatalog;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::{
    ProviderAdapterV2OpenSessionInput, ProviderAdapterV2TurnInput,
};
use ortres_provider::provider_core::server_driver::ProviderDriverCreateInput;
use ortres_provider::provider_core::server_id_allocator::layer_with_legacy_subagent_threads;
use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2 as _, ProviderAdapterV2AwaitBackgroundTasksInput,
    ProviderAdapterV2HasPendingBackgroundWorkForThreadOptions, ProviderAdapterV2SessionRuntime,
};
use ortres_provider::provider_core::server_provider_continuation_requests::{
    DispatchExit, ProviderContinuationRequest,
};
use ortres_provider::provider_core::server_provider_host::ProviderHostPaths;
use ortres_provider::provider_options::ModelSelection;
use ortres_provider::server_acp_session_runtime::spawn::AcpProcessHost;
use ortres_provider::server_mcp_provider_sessions::{
    HtmlRenderReference, McpProviderSessions, PageInput, make as make_mcp_sessions,
};
use ortres_provider::server_mcp_session::{InferenceGatewayCredential, McpProviderSessionConfig};
use ortres_provider::settings::AcpRegistrySettings;
use ortres_shared::node_runtime::SelfInvocation;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;

use crate::acp_registry_host::{
    AcpRegistryHost, AcpRegistryHostInput, AcpRegistryInstance, AcpRegistrySession,
};

#[path = "acp_registry_sign_in.rs"]
pub(crate) mod sign_in;

const PREFIX: &str = "internal.acpRegistry.";
const CONNECT: &str = "internal.acpRegistry.connect";
const EVENTS: &str = "internal.acpRegistry.events";
const DISPATCH_CONTINUATION: &str = "internal.acpRegistry.dispatchContinuation";
const SIGN_IN: &str = "internal.acpRegistry.signIn";
const METHODS: [&str; 43] = [
    // The answers to what `connect` asks, and the services Node changes.
    "resolved",
    "continuationDispatched",
    "clearContinuation",
    "continuationRunEndedWithoutStarting",
    "releaseContinuation",
    "setMcpSession",
    "clearMcpSession",
    "recordHtmlRender",
    "takeHtmlRender",
    "toolResultEpoch",
    "recordToolResult",
    "acceptUrlAuthentication",
    "signInRespond",
    "signInStop",
    // `ProviderAdapterV2`.
    "getCapabilities",
    "planSelectionTransition",
    "openSession",
    "closeSession",
    // `ProviderAdapterV2SessionRuntime`.
    "readSession",
    "willShareProcessWith",
    "hasPendingBackgroundWork",
    "hasPendingBackgroundWorkForThread",
    "getModelContextWindow",
    "canReuseContextUsage",
    "normalizeThreadLoadModelSelection",
    "ensureThread",
    "resumeThread",
    "injectHistory",
    "startTurn",
    "resumeTurn",
    "compactThread",
    "steerTurn",
    "applyModelSelection",
    "applyThreadTitle",
    "stopTask",
    "awaitBackgroundTasks",
    "interruptTurn",
    "stopSubagent",
    "unloadThread",
    "respondToRuntimeRequest",
    "readThreadSnapshot",
    "rollbackThread",
    "forkThread",
];
/// The optional members of Node's interface that no ACP session has.
const UNSUPPORTED: [&str; 14] = [
    "subscribeEvents",
    "hasPendingBackgroundWorkForThread",
    "canReuseContextUsage",
    "normalizeThreadLoadModelSelection",
    "injectHistory",
    "resumeTurn",
    "applyModelSelection",
    "applyThreadTitle",
    "stopTask",
    "stopSubagent",
    "unloadThread",
    "mcpApps",
    "mcpSignIn",
    "deleteNativeThread",
];

type Requests = mpsc::UnboundedSender<Value>;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ConnectPaths {
    pub(crate) cwd: String,
    pub(crate) base_dir: String,
    pub(crate) state_dir: String,
    pub(crate) provider_status_cache_dir: String,
    pub(crate) attachments_dir: String,
}

#[derive(Deserialize)]
pub(crate) struct ConnectSelfInvocation {
    command: String,
    #[serde(default)]
    entrypoint: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ConnectPayload {
    pub(crate) paths: ConnectPaths,
    pub(crate) self_invocation: ConnectSelfInvocation,
    /// Subagent threads stored before short ids, which keep their stored id.
    pub(crate) legacy_subagent_thread_ids: HashSet<String>,
    /// Whether Node logs native events.
    pub(crate) native_events: bool,
}

impl From<ConnectPaths> for ProviderHostPaths {
    fn from(paths: ConnectPaths) -> Self {
        Self {
            cwd: paths.cwd,
            base_dir: paths.base_dir,
            state_dir: paths.state_dir,
            provider_status_cache_dir: paths.provider_status_cache_dir,
            attachments_dir: paths.attachments_dir,
        }
    }
}

impl From<ConnectSelfInvocation> for SelfInvocation {
    fn from(invocation: ConnectSelfInvocation) -> Self {
        Self {
            command: invocation.command,
            entrypoint: invocation.entrypoint,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InstancePayload {
    instance_id: String,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    accent_color: Option<String>,
    #[serde(default)]
    environment: Vec<Value>,
    enabled: bool,
    config: AcpRegistrySettings,
    #[serde(default)]
    inference_server_id: Option<String>,
}

#[derive(Deserialize)]
struct AdapterPayload {
    instance: InstancePayload,
}

#[derive(Deserialize)]
struct AdapterInputPayload<Input> {
    instance: InstancePayload,
    input: Input,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionPayload {
    provider_session_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ThreadPayload {
    thread_id: String,
}

#[derive(Deserialize)]
struct IdPayload {
    id: u64,
}

#[derive(Deserialize)]
struct ResolvedPayload {
    id: u64,
    #[serde(default)]
    agent: Option<ResolvedAcpRegistryAgent>,
    #[serde(default)]
    error: Option<ResolveError>,
}

#[derive(Deserialize)]
struct ResolveError {
    reason: String,
    detail: String,
}

#[derive(Deserialize)]
struct DispatchedPayload {
    id: u64,
    #[serde(default)]
    value: Value,
    /// Why the dispatch failed.
    #[serde(default)]
    error: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GatewayPayload {
    server_id: String,
    base_url: String,
    token: String,
}

/// `McpProviderSessionConfig` without `hasPendingWake`, which no ACP session reads.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct McpSessionPayload {
    environment_id: String,
    thread_id: String,
    provider_session_id: String,
    provider_instance_id: String,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    agent_profile_id: Option<String>,
    endpoint: String,
    authorization_header: String,
    browser_tools_available: bool,
    #[serde(default)]
    capabilities: Option<HashSet<String>>,
    #[serde(default)]
    agent_device_environment: Option<HashMap<String, String>>,
    #[serde(default)]
    inference_gateway: Option<GatewayPayload>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HtmlReferencePayload {
    attachment_id: String,
    title: String,
    height: f64,
    #[serde(default)]
    heights: Option<Vec<(f64, f64)>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HtmlRenderPayload {
    thread_id: String,
    html: String,
    #[serde(default)]
    path: Option<String>,
    title: String,
    height: f64,
    reference: HtmlReferencePayload,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TakeHtmlRenderPayload {
    thread_id: String,
    reference: HtmlReferencePayload,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToolResultPayload {
    thread_id: String,
    tool_name: String,
    input: Value,
    output: Value,
    #[serde(default)]
    provider_session_id: Option<String>,
    #[serde(default)]
    epoch: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ThreadWorkInput {
    provider_thread: Value,
    #[serde(default)]
    options: Option<ProviderAdapterV2HasPendingBackgroundWorkForThreadOptions>,
}

#[derive(Deserialize)]
struct CwdInput {
    cwd: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ContextWindowInput {
    model_selection: ModelSelection,
    #[serde(default)]
    cwd: Option<String>,
}

#[derive(Deserialize)]
struct ContextUsageInput {
    previous: ModelSelection,
    next: ModelSelection,
}

impl From<HtmlReferencePayload> for HtmlRenderReference {
    fn from(reference: HtmlReferencePayload) -> Self {
        Self {
            attachment_id: reference.attachment_id,
            title: reference.title,
            height: reference.height,
            heights: reference.heights,
        }
    }
}

struct Continuation {
    request: ProviderContinuationRequest,
    /// Ends the dispatch that Node runs now.
    dispatched: Option<oneshot::Sender<DispatchExit>>,
}

/// What this process asked of Node and has no answer to. Sessions hold it, so it must not hold
/// the host.
struct Asked {
    requests: Requests,
    next_id: AtomicU64,
    resolving: Mutex<HashMap<u64, oneshot::Sender<ResolvedPayload>>>,
    continuations: Mutex<HashMap<u64, Continuation>>,
}

struct ForgetResolve<'a>(&'a Asked, u64);

impl Drop for ForgetResolve<'_> {
    fn drop(&mut self) {
        lock(&self.0.resolving).remove(&self.1);
    }
}

impl Asked {
    fn id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Nobody reads after `connect` ended, and then the sessions stop too.
    fn send(&self, request: Value) {
        let _ = self.requests.send(request);
    }

    fn offer(&self, request: ProviderContinuationRequest) {
        let id = self.id();
        let mut sent = json!({
            "_tag": "ContinuationRequest",
            "id": id,
            "threadId": request.thread_id,
            "providerThreadId": request.provider_thread_id,
            "driver": request.driver,
            "detail": request.detail,
            "dispatchIfCurrent": request.dispatch_if_current.is_some(),
            "clearIfCurrent": request.clear_if_current.is_some(),
            "onRunEndedWithoutStarting": request.on_run_ended_without_starting.is_some(),
        });
        let optional = [
            ("notification", request.notification.clone()),
            (
                "delegatedCompletion",
                request.delegated_completion.as_ref().map(|completion| {
                    json!({
                        "parentRunId": completion.parent_run_id,
                        "generation": completion.generation,
                        "messageId": completion.message_id,
                    })
                }),
            ),
            (
                "delivery",
                request.delivery.map(|delivery| json!(delivery.as_str())),
            ),
            (
                "messageId",
                request.message_id.as_ref().map(|message| json!(message)),
            ),
        ];
        if let Some(fields) = sent.as_object_mut() {
            for (name, value) in optional {
                if let Some(value) = value {
                    fields.insert(name.to_owned(), value);
                }
            }
        }
        let continuation = Continuation {
            request,
            dispatched: None,
        };
        lock(&self.continuations).insert(id, continuation);
        self.send(sent);
    }

    fn continuation(&self, id: u64) -> Result<ProviderContinuationRequest, Failure> {
        lock(&self.continuations)
            .get(&id)
            .map(|continuation| continuation.request.clone())
            .ok_or_else(|| Failure::Die(json!(format!("No continuation request {id}"))))
    }

    /// `sign_in_id` lets Node keep what it makes for the agent as long as that sign-in.
    async fn ask(
        &self,
        sign_in_id: Option<&str>,
        settings: &AcpRegistrySettings,
        cwd: &str,
        environment: &HashMap<String, String>,
    ) -> Result<ResolvedAcpRegistryAgent, AcpRegistryError> {
        let id = self.id();
        let (answer, resolved) = oneshot::channel();
        lock(&self.resolving).insert(id, answer);
        let _forget = ForgetResolve(self, id);
        let mut request = json!({
            "_tag": "Resolve",
            "id": id,
            "settings": settings,
            "cwd": cwd,
            "environment": environment,
        });
        if let Some(sign_in_id) = sign_in_id {
            request["signInId"] = json!(sign_in_id);
        }
        self.send(request);
        match resolved.await {
            Ok(ResolvedPayload {
                agent: Some(agent), ..
            }) => Ok(agent),
            Ok(ResolvedPayload {
                error: Some(error), ..
            }) => Err(AcpRegistryError {
                reason: error.reason,
                detail: error.detail,
            }),
            _ => Err(AcpRegistryError {
                reason: "runner_unavailable".to_owned(),
                detail: "The server did not resolve the ACP agent.".to_owned(),
            }),
        }
    }
}

impl AcpRegistryCatalog for Asked {
    fn resolve<'a>(
        &'a self,
        settings: &'a AcpRegistrySettings,
        cwd: &'a str,
        environment: &'a HashMap<String, String>,
    ) -> BoxFuture<'a, Result<ResolvedAcpRegistryAgent, AcpRegistryError>> {
        self.ask(None, settings, cwd, environment).boxed()
    }
}

/// Sends what the agents of an instance publish: their commands, options and sign-in links.
pub(crate) fn watch_instance(
    coordinator: &AcpRegistryRuntimeCoordinator,
    instance_id: &str,
    watches: &mut JoinSet<()>,
    send: impl Fn(Value) + Clone + Send + Sync + 'static,
) {
    let publish = |tag: &'static str, name: &'static str| {
        let (send, id) = (send.clone(), instance_id.to_owned());
        move |value: Value| {
            let mut update = Map::new();
            update.insert("_tag".to_owned(), json!(tag));
            update.insert("instanceId".to_owned(), json!(id));
            update.insert(name.to_owned(), value);
            send(Value::Object(update));
            ready(())
        }
    };
    let (commands_of, id) = (coordinator.clone(), instance_id.to_owned());
    let commands = publish("AvailableCommands", "commands");
    watches.spawn(async move { commands_of.watch_available_commands(&id, commands).await });
    let (configuration_of, id) = (coordinator.clone(), instance_id.to_owned());
    let configuration = publish("LiveConfiguration", "configuration");
    watches.spawn(async move {
        configuration_of
            .watch_live_configuration(&id, configuration)
            .await;
    });
    let (action_of, id) = (coordinator.clone(), instance_id.to_owned());
    let action = publish("UrlAuthAction", "action");
    watches.spawn(async move {
        action_of
            .watch_url_auth_action(&id, move |update: Option<Value>| {
                action(update.unwrap_or_default())
            })
            .await;
    });
}

/// One `connect`: the adapters and sessions that live as long as its stream.
struct Connection {
    host: AcpRegistryHost,
    asked: Arc<Asked>,
    mcp_sessions: McpProviderSessions,
    coordinator: AcpRegistryRuntimeCoordinator,
    /// Starts the agents that sign in.
    process: AcpProcessHost,
    sign_ins: sign_in::SignIns,
    /// The provider instances whose published commands, options and sign-in links Node gets.
    watched: Mutex<(HashSet<String>, JoinSet<()>)>,
}

impl Connection {
    fn new(payload: ConnectPayload, process: AcpProcessHost, requests: Requests) -> Self {
        let asked = Arc::new(Asked {
            requests: requests.clone(),
            next_id: AtomicU64::new(1),
            resolving: Mutex::default(),
            continuations: Mutex::default(),
        });
        let mcp_sessions = make_mcp_sessions();
        let coordinator = make_runtime_coordinator();
        let native_events: Option<NativeEventWrite> = payload.native_events.then(|| {
            let write: NativeEventWrite = Arc::new(move |event, thread_id| {
                let _ = requests.send(json!({
                    "_tag": "NativeEvent",
                    "event": event,
                    "threadId": thread_id,
                }));
                ready(Ok(())).boxed()
            });
            write
        });
        let offers = Arc::clone(&asked);
        let sign_in_process = process.clone();
        let host = AcpRegistryHost::new(AcpRegistryHostInput {
            paths: payload.paths.into(),
            id_allocator: layer_with_legacy_subagent_threads(payload.legacy_subagent_thread_ids),
            mcp_sessions: mcp_sessions.clone(),
            continuation_requests: Arc::new(move |request| {
                offers.offer(request);
                ready(()).boxed()
            }),
            catalog: asked.clone(),
            runtime_coordinator: coordinator.clone(),
            native_events,
            self_invocation: payload.self_invocation.into(),
            process,
        });
        Self {
            host,
            asked,
            mcp_sessions,
            coordinator,
            process: sign_in_process,
            sign_ins: sign_in::make_sign_ins(),
            watched: Mutex::default(),
        }
    }

    fn instance(&self, payload: InstancePayload) -> AcpRegistryInstance {
        self.watch(&payload.instance_id);
        ProviderDriverCreateInput {
            instance_id: payload.instance_id,
            display_name: payload.display_name,
            accent_color: payload.accent_color,
            environment: payload.environment,
            enabled: payload.enabled,
            config: payload.config,
            inference_server_id: payload.inference_server_id,
        }
    }

    fn watch(&self, instance_id: &str) {
        let mut watched = lock(&self.watched);
        if !watched.0.insert(instance_id.to_owned()) {
            return;
        }
        let requests = self.asked.requests.clone();
        watch_instance(
            &self.coordinator,
            instance_id,
            &mut watched.1,
            move |update| {
                let _ = requests.send(update);
            },
        );
    }

    fn session(&self, payload: &Value) -> Result<AcpRegistrySession, Failure> {
        let id = payload["providerSessionId"].as_str().unwrap_or_default();
        self.host.session(id).ok_or_else(|| failure(&no_session()))
    }

    async fn call(&self, method: &str, mut payload: Value) -> Result<Value, Failure> {
        match method {
            "resolved" => {
                let resolved: ResolvedPayload = decode(method, payload)?;
                if let Some(waiting) = lock(&self.asked.resolving).remove(&resolved.id) {
                    let _ = waiting.send(resolved);
                }
                Ok(Value::Null)
            }
            "continuationDispatched" => {
                let answer: DispatchedPayload = decode(method, payload)?;
                let waiting = lock(&self.asked.continuations)
                    .get_mut(&answer.id)
                    .and_then(|continuation| continuation.dispatched.take());
                if let Some(waiting) = waiting {
                    let _ = waiting.send(match answer.error {
                        None => Ok(answer.value),
                        Some(error) => Err(dispatch_error(&error)),
                    });
                }
                Ok(Value::Null)
            }
            "clearContinuation" => {
                let IdPayload { id } = decode(method, payload)?;
                if let Some(clear) = self.asked.continuation(id)?.clear_if_current {
                    clear().await;
                }
                Ok(Value::Null)
            }
            "continuationRunEndedWithoutStarting" => {
                let IdPayload { id } = decode(method, payload)?;
                if let Some(ended) = self.asked.continuation(id)?.on_run_ended_without_starting {
                    ended().await;
                }
                Ok(Value::Null)
            }
            "releaseContinuation" => {
                let IdPayload { id } = decode(method, payload)?;
                lock(&self.asked.continuations).remove(&id);
                Ok(Value::Null)
            }
            "setMcpSession" => {
                let session: McpSessionPayload = decode(method, payload)?;
                self.mcp_sessions.set(McpProviderSessionConfig {
                    environment_id: session.environment_id,
                    thread_id: session.thread_id,
                    provider_session_id: session.provider_session_id,
                    provider_instance_id: session.provider_instance_id,
                    project_id: session.project_id,
                    agent_profile_id: session.agent_profile_id,
                    endpoint: session.endpoint,
                    authorization_header: session.authorization_header,
                    browser_tools_available: session.browser_tools_available,
                    capabilities: session.capabilities,
                    agent_device_environment: session.agent_device_environment,
                    inference_gateway: session.inference_gateway.map(|gateway| {
                        InferenceGatewayCredential {
                            server_id: gateway.server_id,
                            base_url: gateway.base_url,
                            token: gateway.token,
                        }
                    }),
                    has_pending_wake: None,
                });
                Ok(Value::Null)
            }
            "clearMcpSession" => {
                let ThreadPayload { thread_id } = decode(method, payload)?;
                self.mcp_sessions.clear(&thread_id);
                Ok(Value::Null)
            }
            "recordHtmlRender" => {
                let render: HtmlRenderPayload = decode(method, payload)?;
                self.mcp_sessions.record_html_render(
                    &render.thread_id,
                    &render.html,
                    render.path.as_deref(),
                    &render.title,
                    render.height,
                    render.reference.into(),
                );
                Ok(Value::Null)
            }
            // Node takes back the page of a publish that was interrupted.
            "takeHtmlRender" => {
                let taken: TakeHtmlRenderPayload = decode(method, payload)?;
                let reference = taken.reference.into();
                self.mcp_sessions.take_html_render(
                    &taken.thread_id,
                    &PageInput::default(),
                    Some(&reference),
                );
                Ok(Value::Null)
            }
            "toolResultEpoch" => {
                let ThreadPayload { thread_id } = decode(method, payload)?;
                Ok(json!(self.mcp_sessions.tool_result_epoch(&thread_id)))
            }
            "recordToolResult" => {
                let result: ToolResultPayload = decode(method, payload)?;
                self.mcp_sessions.record_tool_result(
                    &result.thread_id,
                    &result.tool_name,
                    &result.input,
                    &result.output,
                    result.provider_session_id.as_deref(),
                    result.epoch,
                );
                Ok(Value::Null)
            }
            "acceptUrlAuthentication" => Ok(json!(
                self.coordinator.accept_url_authentication(&payload).await
            )),
            "signInRespond" => sign_in::respond(&self.sign_ins, payload).await,
            "signInStop" => sign_in::stop(&self.sign_ins, payload).await,
            "getCapabilities" => {
                let AdapterPayload { instance } = decode(method, payload)?;
                let adapter = self.host.adapter(&self.instance(instance)).await;
                let capabilities = answer(adapter.get_capabilities()).await?;
                Ok(json!({
                    "capabilities": capabilities,
                    "supportsSharedProcesses": adapter.supports_shared_processes(),
                    "checksVersionAtHandshake": adapter.checks_version_at_handshake(),
                    "unsupportedMethods": UNSUPPORTED,
                }))
            }
            "planSelectionTransition" => {
                let AdapterInputPayload { instance, input } = decode(method, payload)?;
                let adapter = self.host.adapter(&self.instance(instance)).await;
                answer(adapter.plan_selection_transition(input)).await
            }
            "openSession" => {
                let AdapterInputPayload::<ProviderAdapterV2OpenSessionInput> { instance, input } =
                    decode(method, payload)?;
                let instance = self.instance(instance);
                let opened = self.host.open_session(&instance, input).await;
                let session = opened.map_err(|error| failure(&error))?;
                Ok(read_session(&*session))
            }
            "closeSession" => {
                let session: SessionPayload = decode(method, payload)?;
                let closed = self.host.close_session(&session.provider_session_id).await;
                Ok(json!(closed))
            }
            _ => {
                let session = self.session(&payload)?;
                let input = payload.get_mut("input").map(Value::take);
                call_session(&session, method, input.unwrap_or_default()).await
            }
        }
    }
}

fn dispatch_error(error: &str) -> Arc<dyn std::error::Error + Send + Sync> {
    Arc::new(std::io::Error::other(error))
}

/// The members of a session that Node reads without a call.
fn read_session(session: &dyn ProviderAdapterV2SessionRuntime) -> Value {
    // Node treats a session without these methods differently from one that answers no.
    let no_tasks = ProviderAdapterV2AwaitBackgroundTasksInput {
        provider_thread: Value::Null,
        task_ids: Vec::new(),
        awaited: false,
    };
    json!({
        "instanceId": session.instance_id(),
        "driver": session.driver(),
        "providerSessionId": session.provider_session_id(),
        "providerSession": session.provider_session(),
        "canResumeAfterRestart": session.can_resume_after_restart(),
        "sharedProcessKey": session.shared_process_key(),
        "backgroundTasksEndWithProcess": session.background_tasks_end_with_process(),
        "hasPendingBackgroundWork": session.has_pending_background_work().is_some(),
        "awaitsBackgroundTasks": session.await_background_tasks(no_tasks).is_some(),
    })
}

async fn call_session(
    session: &AcpRegistrySession,
    method: &str,
    input: Value,
) -> Result<Value, Failure> {
    let unsupported = || Failure::Die(json!(format!("ACP sessions do not support {method}")));
    match method {
        "readSession" => Ok(read_session(&**session)),
        "willShareProcessWith" => {
            let CwdInput { cwd } = decode(method, input)?;
            Ok(json!(session.will_share_process_with(&cwd)))
        }
        // `null` where Node's session has no such probe.
        "hasPendingBackgroundWork" => Ok(match session.has_pending_background_work() {
            Some(pending) => json!(pending.await),
            None => Value::Null,
        }),
        "hasPendingBackgroundWorkForThread" => {
            let ThreadWorkInput {
                provider_thread,
                options,
            } = decode(method, input)?;
            let pending = session
                .has_pending_background_work_for_thread(provider_thread, options)
                .ok_or_else(unsupported)?;
            Ok(json!(pending.await))
        }
        "getModelContextWindow" => {
            let input: ContextWindowInput = decode(method, input)?;
            let window =
                session.get_model_context_window(&input.model_selection, input.cwd.as_deref());
            Ok(json!(window))
        }
        "canReuseContextUsage" => {
            let ContextUsageInput { previous, next } = decode(method, input)?;
            let reuse = session.can_reuse_context_usage(&previous, &next);
            Ok(json!(reuse.ok_or_else(unsupported)?))
        }
        "normalizeThreadLoadModelSelection" => {
            let normalized = session.normalize_thread_load_model_selection(decode(method, input)?);
            Ok(json!(normalized.ok_or_else(unsupported)?))
        }
        "ensureThread" => answer(session.ensure_thread(decode(method, input)?)).await,
        "resumeThread" => answer(session.resume_thread(decode(method, input)?)).await,
        "injectHistory" => {
            let injected = session.inject_history(decode(method, input)?);
            answer(injected.ok_or_else(unsupported)?).await
        }
        "startTurn" => answer(session.start_turn(decode(method, input)?)).await,
        "resumeTurn" => {
            let resumed = session.resume_turn(decode(method, input)?);
            answer(resumed.ok_or_else(unsupported)?).await
        }
        "compactThread" => {
            let input: ProviderAdapterV2TurnInput = decode(method, input)?;
            let thread_id = input.provider_thread["id"].as_str().unwrap_or_default();
            // Whether an agent compacts depends on the commands it offers at the moment.
            let refused = ProviderAdapterV2Error::CompactionUnsupported {
                driver: session.driver().to_owned(),
                provider_thread_id: thread_id.to_owned(),
            };
            let compacted = session.compact_thread(input);
            answer(compacted.ok_or_else(|| failure(&refused))?).await
        }
        "steerTurn" => answer(session.steer_turn(decode(method, input)?)).await,
        "applyModelSelection" => {
            let applied = session.apply_model_selection(decode(method, input)?);
            answer(applied.ok_or_else(unsupported)?).await
        }
        "applyThreadTitle" => {
            let applied = session.apply_thread_title(decode(method, input)?);
            answer(applied.ok_or_else(unsupported)?).await
        }
        "stopTask" => {
            let stopped = session.stop_task(decode(method, input)?);
            answer(stopped.ok_or_else(unsupported)?).await
        }
        // `null` where Node's session has no such method.
        "awaitBackgroundTasks" => match session.await_background_tasks(decode(method, input)?) {
            Some(matched) => answer(matched).await,
            None => Ok(Value::Null),
        },
        "interruptTurn" => answer(session.interrupt_turn(decode(method, input)?)).await,
        "stopSubagent" => {
            let stopped = session.stop_subagent(decode(method, input)?);
            answer(stopped.ok_or_else(unsupported)?).await
        }
        "unloadThread" => {
            let unloaded = session.unload_thread(decode(method, input)?);
            answer(unloaded.ok_or_else(unsupported)?).await
        }
        "respondToRuntimeRequest" => {
            answer(session.respond_to_runtime_request(decode(method, input)?)).await
        }
        "readThreadSnapshot" => answer(session.read_thread_snapshot(decode(method, input)?)).await,
        "rollbackThread" => answer(session.rollback_thread(decode(method, input)?)).await,
        "forkThread" => answer(session.fork_thread(decode(method, input)?)).await,
        _ => Err(unsupported()),
    }
}

fn decode<T: DeserializeOwned>(method: &str, payload: Value) -> Result<T, Failure> {
    // The reason may quote a value, and payloads carry tokens and environments.
    serde_json::from_value(payload)
        .map_err(|_| Failure::Die(json!(format!("Invalid payload for {PREFIX}{method}"))))
}

fn failure(error: &ProviderAdapterV2Error) -> Failure {
    match serde_json::to_value(error) {
        Ok(error) => Failure::Fail(error),
        Err(_) => Failure::Die(json!(error.to_string())),
    }
}

fn no_session() -> ProviderAdapterV2Error {
    use ortres_provider::provider_acp_registry::server_adapter::acp_registry_adapter::ACP_REGISTRY_PROVIDER;
    ProviderAdapterV2Error::SessionStopped {
        driver: ACP_REGISTRY_PROVIDER.to_owned(),
    }
}

async fn answer<T: Serialize>(
    result: BoxFuture<'static, Result<T, ProviderAdapterV2Error>>,
) -> Result<Value, Failure> {
    let value = result.await.map_err(|error| failure(&error))?;
    serde_json::to_value(value).map_err(|error| Failure::Die(json!(error.to_string())))
}

fn failed(failure: Failure) -> ChunkStream {
    stream::once(ready(Err(failure))).boxed()
}

type Current = Arc<Mutex<Option<Arc<Connection>>>>;

fn connected(current: &Current) -> Result<Arc<Connection>, Failure> {
    lock(current)
        .clone()
        .ok_or_else(|| Failure::Die(json!(format!("{CONNECT} is not open"))))
}

/// Held by the `connect` stream. Calls that still run cannot keep the sessions alive.
struct Disconnect {
    current: Current,
    connection: Arc<Connection>,
}

impl Drop for Disconnect {
    fn drop(&mut self) {
        self.connection.host.stop();
        let ended = lock(&self.current).take();
        drop(ended);
    }
}

fn connect(current: &Current, process: AcpProcessHost, payload: Value) -> ChunkStream {
    let payload = match decode("connect", payload) {
        Ok(payload) => payload,
        Err(failure) => return failed(failure),
    };
    let (requests, asked) = mpsc::unbounded_channel();
    let disconnect = {
        let mut held = lock(current);
        if held.is_some() {
            return failed(Failure::Die(json!(format!("{CONNECT} is already open"))));
        }
        let connection = Arc::new(Connection::new(payload, process, requests));
        *held = Some(Arc::clone(&connection));
        Disconnect {
            current: Arc::clone(current),
            connection,
        }
    };
    let ready_now = stream::once(ready(Ok(vec![json!({ "_tag": "Connected" })])));
    ready_now
        .chain(stream::unfold(
            (asked, disconnect),
            |(mut asked, disconnect)| async move {
                let request = asked.recv().await?;
                Some((Ok(vec![request]), (asked, disconnect)))
            },
        ))
        .boxed()
}

fn events(current: &Current, payload: Value) -> ChunkStream {
    let opened = connected(current).and_then(|connection| {
        let session: SessionPayload = decode("events", payload)?;
        connection
            .host
            .events(&session.provider_session_id)
            .ok_or_else(|| failure(&no_session()))
    });
    match opened {
        Err(failure) => failed(failure),
        Ok(events) => events
            .map(|event| {
                let event = event.map_err(|error| failure(&error))?;
                let event = serde_json::to_value(event);
                let event = event.map_err(|error| Failure::Die(json!(error.to_string())))?;
                Ok(vec![event])
            })
            .boxed(),
    }
}

/// `dispatchIfCurrent` with the effect run by Node: one value when the request is current, after
/// which Node dispatches and calls `continuationDispatched`. The stream ends with the adapter's
/// hold on the request, and without a value when the request is stale.
fn dispatch_continuation(current: &Current, payload: Value) -> ChunkStream {
    let found = connected(current).and_then(|connection| {
        let IdPayload { id } = decode("dispatchContinuation", payload)?;
        let request = connection.asked.continuation(id)?;
        Ok((Arc::clone(&connection.asked), id, request))
    });
    let (asked, id, request) = match found {
        Ok(found) => found,
        Err(failure) => return failed(failure),
    };
    let Some(dispatch_if_current) = request.dispatch_if_current else {
        return failed(Failure::Die(json!(format!(
            "Continuation request {id} is always current"
        ))));
    };
    let (started, starts) = mpsc::channel::<Value>(1);
    let effect = async move {
        let (dispatched, exit) = oneshot::channel();
        if let Some(continuation) = lock(&asked.continuations).get_mut(&id) {
            continuation.dispatched = Some(dispatched);
        }
        let _ = started.send(json!({ "_tag": "Current" })).await;
        exit.await
            .unwrap_or_else(|_| Err(dispatch_error("The server did not finish the dispatch.")))
    };
    let running = dispatch_if_current(Box::pin(effect));
    // The dispatch is polled beside the values it sends, so it ends when Node drops the stream.
    stream::unfold(
        (starts, Some(running)),
        |(mut starts, mut running)| async move {
            if let Some(dispatch) = running.as_mut() {
                tokio::select! {
                    biased;
                    started = starts.recv() => {
                        if let Some(started) = started {
                            return Some((Ok(vec![started]), (starts, running)));
                        }
                    }
                    _ = dispatch => return None,
                }
                if let Some(dispatch) = running {
                    dispatch.await;
                }
            }
            None
        },
    )
    .boxed()
}

/// Ends every sign-in of this process and waits until their agents are gone.
pub async fn close_sign_ins() {
    sign_in::close_all().await;
}

/// Adds the methods to the router of one socket. `process` gives the services that start agents.
pub fn routes(router: Router, process: fn() -> AcpProcessHost) -> Router {
    let current = Current::default();
    let (connecting, reading, dispatching, signing_in) = (
        Arc::clone(&current),
        Arc::clone(&current),
        Arc::clone(&current),
        Arc::clone(&current),
    );
    let router = METHODS.iter().fold(router, |router, method| {
        let current = Arc::clone(&current);
        router.unary(&format!("{PREFIX}{method}"), move |payload, _| {
            let connection = connected(&current);
            async move { connection?.call(method, payload).await }.boxed()
        })
    });
    router
        .stream(CONNECT, move |payload, _| {
            connect(&connecting, process(), payload)
        })
        .stream(EVENTS, move |payload, _| events(&reading, payload))
        .stream(DISPATCH_CONTINUATION, move |payload, _| {
            dispatch_continuation(&dispatching, payload)
        })
        .stream(SIGN_IN, move |payload, _| match connected(&signing_in) {
            Ok(connection) => sign_in::sign_in(connection, payload),
            Err(failure) => failed(failure),
        })
}

#[cfg(test)]
#[path = "acp_registry_routes_tests.rs"]
mod tests;

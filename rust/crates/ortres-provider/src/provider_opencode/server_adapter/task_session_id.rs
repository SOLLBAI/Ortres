#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! Port of `packages/provider-opencode/src/server/adapter.ts` lines 911–1364 (part 4): thread and
//! error helpers, and `makeOpenCodeAdapterV2` up to where `openSession` has its server, its client
//! and its MCP servers. The session itself is opened by [`OpenCodeAdapterServices::open_session`].

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::FutureExt;
use futures::future::{BoxFuture, Shared};
use futures::stream::BoxStream;
use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::active_open_code_turn::{
    OPENCODE_FLAVOR, OpenCodeAdapterV2Options, OpenCodeFlavor, OpenCodeLogWarning,
    OpenCodeProtocolLogger, OpenCodeProtocolLoggerInput, date_time_from_epoch,
    make_open_code_protocol_logger, record_string,
};
use super::sdk_response_for_raw_log::started_metadata;
use super::{OPEN_CODE_PROVIDER_CAPABILITIES_V2, OpenCodeMessageClock, TerminalTurnStatus};
use crate::provider_adapter_error::ProviderAdapterV2Error;
use crate::provider_adapter_input::ProviderAdapterV2OpenSessionInput;
use crate::provider_core::selection_transition::turn_scoped_selection_transition;
use crate::provider_core::server_compatibility::{
    BrokenVersionDetailInput, ProviderCompatibilityLookup, broken_version_detail,
};
use crate::provider_core::server_id_allocator::IdAllocatorV2;
use crate::provider_core::server_library_assets::{LibraryMcpServer, read_library_mcp_selection};
use crate::provider_core::server_mcp_scope::MarketplaceMcpSessionScope;
use crate::provider_core::server_provider_adapter::{
    OrchestrationV2ProviderCapabilities, ProviderAdapterV2, ProviderAdapterV2SessionRuntime,
    ProviderSelectionTransitionInput, ProviderSelectionTransitionPlan,
};
use crate::provider_core::server_provider_auth_flow::ProviderSetupError;
use crate::provider_core::server_provider_continuation_requests::ProviderContinuationRequests;
use crate::provider_failure::encode_uri_component;
use crate::provider_opencode::server_gateway::{
    OpenCodeGatewaySource, ThreadOfSessionFn, UnmanagedOpenCodeGatewaySource,
};
use crate::provider_opencode::server_mcp_server_name::t3_mcp_server_name;
use crate::provider_opencode::server_open_code_runtime::OpenCodeRuntimeError;
use crate::provider_opencode::server_open_code_runtime::resolve_open_code_variant::{
    CreateOpenCodeSdkClientInput, OpenCodeRuntime, OpenCodeServerProcess as RunningServerProcess,
    StartOpenCodeServerProcessInput,
};
use crate::provider_opencode::server_open_code_runtime::squashed::ConnectToOpenCodeServerInput;
use crate::provider_opencode::server_open_code_runtime_inventory::SdkCallFn;
use crate::provider_opencode::server_open_code_server_owner::{
    OpenCodeServerOwner, OpenCodeServerOwnerInput, OpenCodeServerProcess, TreeError,
};
use crate::provider_opencode::server_provider_error_message::readable_provider_error_message;
use crate::runtime_instructions::{
    t3_code_device_tool_instructions, t3_code_orchestration_instructions,
};
use crate::server_mcp_provider_sessions::McpProviderSessions;
use crate::server_mcp_session::McpProviderSessionConfig;

/// `taskSessionId`.
pub fn task_session_id(part: &Value) -> Option<String> {
    record_string(started_metadata(part), &["sessionId", "sessionID"])
}

/// `idAllocator.derive.providerThread`.
pub fn open_code_provider_thread_id(driver: &str, native_thread_id: &str) -> String {
    format!(
        "provider-thread:provider:{}:native-thread:{}",
        encode_uri_component(driver),
        encode_uri_component(native_thread_id)
    )
}

/// The input of `makeProviderThread`.
#[derive(Debug, Clone)]
pub struct MakeProviderThreadInput<'a> {
    pub driver: &'a str,
    pub provider_instance_id: &'a str,
    pub provider_session_id: Option<&'a str>,
    pub app_thread_id: Option<&'a str>,
    pub owner_node_id: Option<&'a str>,
    /// The SDK's `Session`.
    pub native_session: &'a Value,
    pub forked_from: Option<Value>,
    pub now: &'a str,
}

/// `makeProviderThread`.
pub fn make_provider_thread(input: MakeProviderThreadInput<'_>) -> Value {
    let native_id = input.native_session["id"].as_str().unwrap_or_default();
    let time = &input.native_session["time"];
    json!({
        "id": open_code_provider_thread_id(input.driver, native_id),
        "driver": input.driver,
        "providerInstanceId": input.provider_instance_id,
        "providerSessionId": input.provider_session_id,
        "appThreadId": input.app_thread_id,
        "ownerNodeId": input.owner_node_id,
        "nativeThreadRef": make_provider_ref(input.driver, native_id, "strong"),
        "nativeConversationHeadRef": null,
        "status": "idle",
        "firstRunOrdinal": null,
        "lastRunOrdinal": null,
        "handoffIds": [],
        "forkedFrom": input.forked_from,
        "createdAt": date_time_from_epoch(time.get("created"), input.now),
        "updatedAt": date_time_from_epoch(time.get("updated"), input.now),
    })
}

/// `makeProviderRef`; `strength` is `"strong"` or `"weak"`.
pub fn make_provider_ref(driver: &str, native_id: &str, strength: &str) -> Value {
    json!({ "driver": driver, "nativeId": native_id, "strength": strength })
}

/// `openCodeErrorMessage` of a `session.error` event.
pub fn open_code_error_message(name: &str, event: &Value) -> String {
    let Some(error) = event["properties"].get("error") else {
        return format!("{name} session failed without an error payload.");
    };
    let data = &error["data"];
    readable_provider_error_message(
        record_string(data, &["message"]).as_deref(),
        data["statusCode"].as_f64(),
        record_string(data, &["responseBody"]).as_deref(),
    )
    .unwrap_or_else(|| error["name"].as_str().unwrap_or_default().to_owned())
}

/// `terminalStatusForError` of a `session.error` event; `interrupted` is the turn's.
pub fn terminal_status_for_error(event: &Value, interrupted: bool) -> TerminalTurnStatus {
    if interrupted || is_message_aborted_error(event) {
        TerminalTurnStatus::Interrupted
    } else {
        TerminalTurnStatus::Failed
    }
}

/// `sessionWorkEventSessionId`: the session of an event of one session's work; other events update
/// adapter bookkeeping and are never held.
pub fn session_work_event_session_id(event: &Value) -> Option<String> {
    let properties = &event["properties"];
    let session_id = match event["type"].as_str()? {
        "message.part.updated" => &properties["part"]["sessionID"],
        "message.updated" | "message.part.delta" | "todo.updated" | "session.compacted"
        | "session.status" | "session.idle" | "session.error" | "permission.asked"
        | "question.asked" => &properties["sessionID"],
        _ => return None,
    };
    session_id.as_str().map(str::to_owned)
}

/// `isMessageAbortedError` of a `session.error` event.
pub fn is_message_aborted_error(event: &Value) -> bool {
    event["properties"]["error"]["name"] == "MessageAbortedError"
}

/// `OPENCODE_UNSENT_REQUEST_CODES`: Node's fetch reports these when the connection failed before
/// the request was sent.
const OPENCODE_UNSENT_REQUEST_CODES: [&str; 6] = [
    "ECONNREFUSED",
    "ENOTFOUND",
    "EAI_AGAIN",
    "EHOSTUNREACH",
    "ENETUNREACH",
    "UND_ERR_CONNECT_TIMEOUT",
];

/// `isOpenCodePromptRejected`. Only an HTTP error reply (the SDK puts its status on `cause`) or an
/// unsent request proves OpenCode did not take a prompt; a reset or timeout after sending is
/// ambiguous.
pub fn is_open_code_prompt_rejected(error: &OpenCodeRuntimeError) -> bool {
    let Some(reason) = error
        .cause_value
        .as_ref()
        .and_then(|cause| cause.get("cause"))
    else {
        return false;
    };
    reason["status"].is_number()
        || reason["code"]
            .as_str()
            .is_some_and(|code| OPENCODE_UNSENT_REQUEST_CODES.contains(&code))
}

/// `isOpenCodeNotFound`.
pub fn is_open_code_not_found(error: &OpenCodeRuntimeError) -> bool {
    let mut queue: Vec<&Value> = error.cause_value.as_deref().into_iter().collect();
    // The TS limit of 32 counts the error itself.
    for step in 0..31 {
        let Some(node) = queue.get(step).copied() else {
            return false;
        };
        let statuses = [
            &node["status"],
            &node["statusCode"],
            &node["response"]["status"],
        ];
        let mut statuses = statuses
            .iter()
            .filter_map(|status| status.as_f64())
            .peekable();
        if statuses.peek().is_some() {
            if statuses.any(|status| status == 404.0) {
                return true;
            }
            continue;
        }
        if node["name"]
            .as_str()
            .is_some_and(|name| name.to_lowercase() == "notfounderror")
        {
            return true;
        }
        queue.extend(
            ["cause", "body", "error", "data"]
                .iter()
                .filter_map(|key| node.get(key)),
        );
    }
    false
}

/// `unwrapData`.
pub fn unwrap_data(operation: &str, mut response: Value) -> Result<Value, OpenCodeRuntimeError> {
    response.get_mut("data").map(Value::take).ok_or_else(|| {
        OpenCodeRuntimeError::new(
            operation,
            format!("OpenCode {operation} returned no response payload."),
        )
    })
}

/// `t3OrchestrationSystemPrompt` (`packages/provider-core/src/server/orchestrationInstructions.ts`),
/// empty where TS has `undefined`.
pub fn t3_orchestration_system_prompt(has_t3_mcp: bool, has_device_tools: bool) -> String {
    if !has_t3_mcp {
        return String::new();
    }
    let instructions = t3_code_orchestration_instructions();
    if has_device_tools {
        format!("{instructions}\n{}\n", t3_code_device_tool_instructions())
    } else {
        instructions
    }
}

/// The native event stream: `client.event.subscribe`.
pub type OpenCodeSubscribeFn = Arc<
    dyn Fn() -> BoxFuture<
            'static,
            Result<BoxStream<'static, Result<Value, OpenCodeRuntimeError>>, OpenCodeRuntimeError>,
        > + Send
        + Sync,
>;

/// A `ProviderHost` path lookup.
pub type ResolvePathFn<T> = Arc<dyn Fn(&T) -> Option<String> + Send + Sync>;

/// The parts of `ProviderHost` the adapter reads.
#[derive(Clone)]
pub struct OpenCodeProviderHost {
    pub cwd: String,
    pub base_dir: String,
    pub compatibility: Arc<ProviderCompatibilityLookup>,
    pub resolve_attachment_path: ResolvePathFn<Value>,
    pub resolve_extracted_text_path: Option<ResolvePathFn<str>>,
}

/// What `openSession` has set up when it builds the session: TS line 1312.
pub struct OpenCodeSessionContext {
    pub options: Arc<OpenCodeAdapterV2Options>,
    pub flavor: OpenCodeFlavor,
    pub input: ProviderAdapterV2OpenSessionInput,
    pub cwd: String,
    pub client: SdkCallFn,
    pub subscribe: OpenCodeSubscribeFn,
    pub url: String,
    pub server_password: Option<String>,
    pub external: bool,
    /// One shared `serve` hosts every thread; each client names its own directory.
    pub shared: bool,
    /// Resolves when the server process ends; `None` for an external server.
    pub exit_code: Option<BoxFuture<'static, i64>>,
    pub shared_process_key: String,
    /// Empty without T3's MCP server.
    pub orchestration_system_prompt: String,
    pub mcp_server_name: Option<String>,
    pub message_id_clock: Arc<Mutex<OpenCodeMessageClock>>,
    pub host: OpenCodeProviderHost,
    pub id_allocator: Arc<IdAllocatorV2>,
    pub continuation_requests: ProviderContinuationRequests,
    pub log_protocol_event: OpenCodeProtocolLogger,
    pub log_warning: OpenCodeLogWarning,
    /// In registration order; the session runs them last to first after its own.
    pub finalizers: Vec<BoxFuture<'static, ()>>,
}

/// An opened session, and the T3 thread each of its native sessions belongs to.
pub struct OpenedOpenCodeSession {
    pub runtime: Arc<dyn ProviderAdapterV2SessionRuntime>,
    pub app_thread_id_of: ThreadOfSessionFn,
}

pub type OpenOpenCodeSessionFn = Arc<
    dyn Fn(
            OpenCodeSessionContext,
        ) -> BoxFuture<'static, Result<OpenedOpenCodeSession, OpenCodeRuntimeError>>
        + Send
        + Sync,
>;

/// The services `makeOpenCodeAdapterV2` takes from its context (`OpenCodeAdapterV2DriverEnv`).
#[derive(Clone)]
pub struct OpenCodeAdapterServices {
    pub runtime: Arc<OpenCodeRuntime>,
    pub id_allocator: Arc<IdAllocatorV2>,
    pub host: OpenCodeProviderHost,
    pub mcp_sessions: McpProviderSessions,
    pub continuation_requests: ProviderContinuationRequests,
    /// The event stream of the client `createOpenCodeSdkClient` makes for the same input.
    pub create_subscribe:
        Arc<dyn Fn(&CreateOpenCodeSdkClientInput) -> OpenCodeSubscribeFn + Send + Sync>,
    pub open_session: OpenOpenCodeSessionFn,
    pub log_warning: OpenCodeLogWarning,
}

/// Why `openSession` failed; TS keeps it as the `cause` of `ProviderAdapterOpenSessionError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenCodeOpenSessionError {
    Runtime(OpenCodeRuntimeError),
    Setup(ProviderSetupError),
}

impl OpenCodeOpenSessionError {
    /// The error as the `cause` of a `ProviderAdapterOpenSessionError`: its fields and `message`.
    pub fn to_cause(&self) -> Value {
        let mut cause = match self {
            Self::Runtime(error) => json!({
                "_tag": error.tag,
                "operation": error.operation,
                "detail": error.detail,
                "message": "",
            }),
            Self::Setup(error) => json!({
                "_tag": "ProviderSetupError",
                "instanceId": error.instance_id,
                "operation": error.operation,
                "detail": error.detail,
                "message": error.to_string(),
            }),
        };
        if let Self::Setup(error) = self
            && let Some(inner) = &error.cause
        {
            cause["cause"] = (**inner).clone();
        }
        if let Self::Runtime(error) = self {
            if let Some(reason) = &error.reason {
                cause["reason"] = json!(reason);
            }
            if let Some(text) = &error.cause {
                cause["cause"] = json!(text);
            }
        }
        cause
    }
}

impl std::fmt::Display for OpenCodeOpenSessionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Runtime(error) => error.fmt(formatter),
            Self::Setup(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for OpenCodeOpenSessionError {}

impl From<OpenCodeRuntimeError> for OpenCodeOpenSessionError {
    fn from(error: OpenCodeRuntimeError) -> Self {
        Self::Runtime(error)
    }
}

type Finalizer = Shared<BoxFuture<'static, ()>>;

/// The finalizers of a session scope that is still opening. Dropped before the session owns
/// them, it runs them.
#[derive(Default)]
struct OpeningScope {
    finalizers: Vec<Finalizer>,
}

impl OpeningScope {
    fn add(&mut self, finalizer: impl Future<Output = ()> + Send + 'static) {
        self.finalizers.push(finalizer.boxed().shared());
    }

    fn take(&mut self) -> Vec<Finalizer> {
        std::mem::take(&mut self.finalizers)
    }
}

async fn run_finalizers(finalizers: Vec<Finalizer>) {
    for finalizer in finalizers.into_iter().rev() {
        finalizer.await;
    }
}

impl Drop for OpeningScope {
    fn drop(&mut self) {
        let finalizers = self.take();
        if !finalizers.is_empty()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn(run_finalizers(finalizers));
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

type RunningServers = Arc<Mutex<HashMap<String, Arc<RunningServerProcess>>>>;

/// `OpenCodeServerOwner.make` over a real [`OpenCodeRuntime`].
pub fn make_open_code_server_owner(
    runtime: Arc<OpenCodeRuntime>,
    input: OpenCodeServerOwnerInput,
) -> OpenCodeServerOwner {
    // The owner passes a process around by its values; its url is unique while it runs.
    let servers = RunningServers::default();
    let (started, exiting, checked) = (servers.clone(), servers.clone(), servers.clone());
    OpenCodeServerOwner::make(
        input,
        Arc::new(
            move |binary_path, directory, server_password, environment, _verify| {
                let (runtime, started) = (Arc::clone(&runtime), Arc::clone(&started));
                Box::pin(async move {
                    let server = runtime
                        .start_open_code_server_process(&StartOpenCodeServerProcessInput {
                            binary_path,
                            directory,
                            server_password,
                            environment,
                            ..StartOpenCodeServerProcessInput::default()
                        })
                        .await?;
                    let process = OpenCodeServerProcess {
                        url: server.url.clone(),
                        server_password: server.server_password.clone(),
                        version: server.version.clone(),
                    };
                    lock(&started).insert(process.url.clone(), Arc::new(server));
                    Ok(process)
                })
            },
        ),
        Arc::new(move |process| {
            let server = lock(&exiting).get(&process.url).cloned();
            Box::pin(async move {
                match server {
                    Some(server) => server.exit_code().await,
                    None => 0,
                }
            })
        }),
        Arc::new(move |process| {
            let server = lock(&checked).get(&process.url).cloned();
            Box::pin(async move {
                match server {
                    Some(server) => server.is_running().await,
                    None => false,
                }
            })
        }),
        Arc::new(move |process| {
            let server = lock(&servers).remove(&process.url);
            Box::pin(async move {
                if let Some(server) = server {
                    server.close().await;
                }
            })
        }),
    )
}

/// `OpenCodeServerConnection` as the session uses it.
struct SessionServer {
    url: String,
    server_password: Option<String>,
    version: String,
    external: bool,
    exit_code: Option<BoxFuture<'static, i64>>,
}

/// `borrowServer`: holds the pooled server until the scope closes, which releases the borrow last.
async fn borrow_server(
    owner: Arc<OpenCodeServerOwner>,
    scope: &mut OpeningScope,
) -> Result<SessionServer, OpenCodeRuntimeError> {
    let (lend, lent) = oneshot::channel();
    let (stop, stopped) = oneshot::channel::<()>();
    let is_lent = Arc::new(AtomicBool::new(false));
    let (lender, lent_flag) = (Arc::clone(&owner), Arc::clone(&is_lent));
    let borrow = tokio::spawn(async move {
        lender
            .with_server(|server| async move {
                lent_flag.store(true, Ordering::SeqCst);
                if lend.send(server).is_ok() {
                    let _ = stopped.await;
                }
                Ok::<(), ()>(())
            })
            .await
    })
    .map(|joined| match joined {
        Ok(Err(TreeError::Runtime(error))) => Some(error),
        _ => None,
    });
    let borrow = borrow.boxed().shared();
    let ended = borrow.clone();
    scope.add(async move {
        drop(stop);
        // A start in progress goes on by itself, and its idle server is closed after the TTL.
        if is_lent.load(Ordering::SeqCst) {
            ended.await;
        }
    });
    let Ok(server) = lent.await else {
        let error = borrow.await;
        return Err(error.unwrap_or_else(|| {
            OpenCodeRuntimeError::new(
                "OpenCodeServerOwner.withServer",
                "The OpenCode server could not be borrowed.",
            )
        }));
    };
    Ok(SessionServer {
        exit_code: Some(owner.exit_code(&server)),
        url: server.url,
        server_password: server.server_password,
        version: server.version,
        external: false,
    })
}

const MCP_DISCONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Ends a server's use of an MCP server; a failure is only logged.
async fn disconnect_mcp_server(client: SdkCallFn, name: String, log_warning: OpenCodeLogWarning) {
    let disconnect = client("mcp.disconnect", Some(json!({ "name": name })));
    let failure = match tokio::time::timeout(MCP_DISCONNECT_TIMEOUT, disconnect).await {
        Ok(Ok(_)) => return,
        Ok(Err(error)) => error.detail,
        Err(elapsed) => elapsed.to_string(),
    };
    log_warning(
        "OpenCode mcp.disconnect failed.",
        json!({ "name": name, "cause": failure }),
    );
}

/// The `config` of a library server's `mcp.add`.
fn library_server_config(server: &LibraryMcpServer) -> Value {
    if server.transport == "stdio" {
        let mut command = vec![server.command.clone().unwrap_or_default()];
        command.extend(server.args.iter().cloned());
        let mut config = json!({ "type": "local", "command": command });
        if let Some(env) = &server.env {
            config["environment"] = json!(env);
        }
        return config;
    }
    let mut config = json!({
        "type": "remote",
        "url": server.url.as_deref().unwrap_or_default(),
    });
    if let Some(headers) = &server.headers {
        config["headers"] = json!(headers);
    }
    config["oauth"] = json!(false);
    config
}

/// A session may close while its gateway attribution is still being made.
enum Attribution {
    Pending,
    Active(Box<dyn FnOnce() + Send>),
    Ended,
}

struct Adapter {
    options: Arc<OpenCodeAdapterV2Options>,
    flavor: OpenCodeFlavor,
    services: OpenCodeAdapterServices,
    gateway: Arc<dyn OpenCodeGatewaySource>,
    server_password: Option<String>,
    /// A configured server is the user's; otherwise sessions share one pooled `serve` (with the
    /// instance's credential, not a thread's) instead of starting a ~1 GB process each.
    server_owner: Option<Arc<OpenCodeServerOwner>>,
    /// This adapter made `server_owner` itself.
    owns_server_owner: bool,
    message_id_clock: Arc<Mutex<OpenCodeMessageClock>>,
    /// Live sessions per shared library MCP server, keyed by server URL, folder and name. Threads
    /// in one folder share these servers by name, so a session may only disconnect one when the
    /// last user closes.
    library_server_users: Arc<Mutex<HashMap<String, usize>>>,
}

/// The adapter `makeOpenCodeAdapterV2` makes.
#[derive(Clone)]
pub struct OpenCodeAdapterV2 {
    adapter: Arc<Adapter>,
}

/// `makeOpenCodeAdapterV2`.
pub fn make_open_code_adapter_v2(
    options: OpenCodeAdapterV2Options,
    services: OpenCodeAdapterServices,
) -> OpenCodeAdapterV2 {
    let gateway = options
        .gateway
        .clone()
        .unwrap_or_else(|| Arc::new(UnmanagedOpenCodeGatewaySource));
    // `settingsSecretLiteral`: a reference that is not resolved is no password.
    let server_password = options
        .settings
        .server_password
        .as_str()
        .filter(|password| !password.is_empty())
        .map(str::to_owned);
    let external = !ortres_shared::js_text::js_trim(&options.settings.server_url).is_empty();
    let owns_server_owner = !external && options.server_owner.is_none();
    let server_owner = if external {
        None
    } else {
        Some(options.server_owner.clone().unwrap_or_else(|| {
            let (prepare, key) = (Arc::clone(&gateway), Arc::clone(&gateway));
            Arc::new(make_open_code_server_owner(
                Arc::clone(&services.runtime),
                OpenCodeServerOwnerInput {
                    binary_path: options.settings.binary_path.clone(),
                    directory: services.host.cwd.clone(),
                    server_password: server_password.clone(),
                    environment: Some(options.environment.clone()),
                    prepare_environment: Some(Arc::new(move |environment| {
                        prepare.for_process(environment)
                    })),
                    environment_key: Some(Arc::new(move || key.process_key())),
                    verify: None,
                },
            ))
        }))
    };
    OpenCodeAdapterV2 {
        adapter: Arc::new(Adapter {
            flavor: options.flavor.clone().unwrap_or(OPENCODE_FLAVOR),
            options: Arc::new(options),
            services,
            gateway,
            server_password,
            server_owner,
            owns_server_owner,
            message_id_clock: Arc::default(),
            library_server_users: Arc::default(),
        }),
    }
}

impl OpenCodeAdapterV2 {
    /// The end of the scope the adapter was made in: stops a server pool of its own.
    pub async fn close(&self) {
        if self.adapter.owns_server_owner
            && let Some(owner) = &self.adapter.server_owner
        {
            owner.close_owner().await;
        }
    }

    /// `openSession`, before its errors are wrapped.
    pub async fn open_open_code_session(
        &self,
        input: ProviderAdapterV2OpenSessionInput,
    ) -> Result<Arc<dyn ProviderAdapterV2SessionRuntime>, OpenCodeOpenSessionError> {
        let mut scope = OpeningScope::default();
        let opened = self.adapter.open_session(input, &mut scope).await;
        let finalizers = scope.take();
        if opened.is_err() {
            // On its own task, so a dropped caller cannot leave the scope half closed.
            let _ = tokio::spawn(run_finalizers(finalizers)).await;
        }
        opened
    }
}

impl Adapter {
    async fn open_session(
        &self,
        input: ProviderAdapterV2OpenSessionInput,
        scope: &mut OpeningScope,
    ) -> Result<Arc<dyn ProviderAdapterV2SessionRuntime>, OpenCodeOpenSessionError> {
        let mut context = self.session_context(input, scope).await?;
        let shared = context.shared;
        let attribution = Arc::new(Mutex::new(Attribution::Pending));
        if shared {
            let attribution = Arc::clone(&attribution);
            scope.add(async move {
                let ended = std::mem::replace(&mut *lock(&attribution), Attribution::Ended);
                if let Attribution::Active(release) = ended {
                    release();
                }
            });
        }
        context.finalizers = scope
            .finalizers
            .iter()
            .map(|finalizer| finalizer.clone().boxed())
            .collect();
        let opened = (self.services.open_session)(context).await?;
        if shared {
            // The shared server runs on the instance's gateway credential; requests name their
            // session.
            let release = self
                .gateway
                .attribute_sessions(opened.app_thread_id_of)
                .await;
            let mut attribution = lock(&attribution);
            if matches!(*attribution, Attribution::Ended) {
                drop(attribution);
                release();
            } else {
                *attribution = Attribution::Active(release);
            }
        }
        Ok(opened.runtime)
    }

    async fn connect(
        &self,
        cwd: &str,
        mcp_session: Option<&McpProviderSessionConfig>,
        scope: &mut OpeningScope,
    ) -> Result<SessionServer, OpenCodeRuntimeError> {
        if let Some(owner) = &self.server_owner {
            return borrow_server(Arc::clone(owner), scope).await;
        }
        let environment = self
            .gateway
            .for_session(self.options.environment.clone(), mcp_session.cloned())
            .await;
        let connection = self
            .services
            .runtime
            .connect_to_open_code_server(&ConnectToOpenCodeServerInput {
                binary_path: self.options.settings.binary_path.clone(),
                directory: cwd.to_owned(),
                server_url: Some(self.options.settings.server_url.clone()),
                server_password: self.server_password.clone(),
                environment: Some(environment),
                ..ConnectToOpenCodeServerInput::default()
            })
            .await?;
        let exit_code = connection.server.map(|server| {
            let server = Arc::new(server);
            let running = Arc::clone(&server);
            scope.add(async move { server.close().await });
            async move { running.exit_code().await }.boxed()
        });
        Ok(SessionServer {
            url: connection.url,
            server_password: connection.server_password,
            version: connection.version,
            external: connection.external,
            exit_code,
        })
    }

    async fn session_context(
        &self,
        input: ProviderAdapterV2OpenSessionInput,
        scope: &mut OpeningScope,
    ) -> Result<OpenCodeSessionContext, OpenCodeOpenSessionError> {
        let services = &self.services;
        let driver = self.flavor.text.driver;
        let instance_id = &self.options.instance_id;
        let cwd = input
            .runtime_policy
            .cwd
            .clone()
            .unwrap_or_else(|| services.host.cwd.clone());
        let mcp_session = services.mcp_sessions.read(&input.thread_id);
        let shared = self.server_owner.is_some();
        let server = self.connect(&cwd, mcp_session.as_ref(), scope).await?;
        let broken = broken_version_detail(BrokenVersionDetailInput {
            name: self.flavor.text.name.to_owned(),
            advisory: (services.host.compatibility)(driver, &server.version),
            version: server.version,
            action: None,
        });
        if let Some(detail) = broken {
            return Err(OpenCodeOpenSessionError::Setup(ProviderSetupError {
                instance_id: instance_id.clone(),
                operation: "runtime".to_owned(),
                detail,
                cause: None,
            }));
        }
        let client_input = CreateOpenCodeSdkClientInput {
            base_url: server.url.clone(),
            directory: cwd.clone(),
            server_password: server.server_password.clone(),
        };
        let client = services.runtime.create_open_code_sdk_client(&client_input);

        let t3_mcp = mcp_session.as_ref().filter(|_| !server.external);
        let has_device_tools = t3_mcp
            .and_then(|session| session.capabilities.as_ref())
            .is_some_and(|capabilities| capabilities.contains("device"));
        let mut mcp_server_name = None;
        if let Some(session) = t3_mcp {
            // Named per thread: threads sharing a server and directory share its MCP servers.
            let name = t3_mcp_server_name(&input.thread_id);
            client(
                "mcp.add",
                Some(json!({
                    "name": name,
                    "config": {
                        "type": "remote",
                        "url": session.endpoint,
                        "headers": { "Authorization": session.authorization_header },
                        "oauth": false,
                    },
                })),
            )
            .await?;
            // The shared server outlives this session; 1.x has no remove, so disconnect drops its
            // tools.
            if shared {
                scope.add(disconnect_mcp_server(
                    Arc::clone(&client),
                    name.clone(),
                    Arc::clone(&services.log_warning),
                ));
            }
            mcp_server_name = Some(name);
        }
        self.add_library_servers(
            &client,
            &server.url,
            &cwd,
            mcp_session.as_ref(),
            mcp_server_name.as_deref(),
            scope,
        )
        .await;

        let log_protocol_event = make_open_code_protocol_logger(OpenCodeProtocolLoggerInput {
            driver: Some(driver.to_owned()),
            native_event_logger: self.options.native_event_logger.clone(),
            provider_instance_id: instance_id.clone(),
            provider_session_id: input.provider_session_id.clone(),
            thread_id: input.thread_id.clone(),
            log_warning: Arc::clone(&services.log_warning),
        });
        Ok(OpenCodeSessionContext {
            options: Arc::clone(&self.options),
            flavor: self.flavor.clone(),
            input,
            cwd,
            client,
            subscribe: (services.create_subscribe)(&client_input),
            url: server.url,
            server_password: server.server_password,
            external: server.external,
            shared,
            exit_code: server.exit_code,
            shared_process_key: format!("{driver}:{instance_id}:serve"),
            orchestration_system_prompt: t3_orchestration_system_prompt(
                mcp_server_name.is_some(),
                has_device_tools,
            ),
            mcp_server_name,
            message_id_clock: Arc::clone(&self.message_id_clock),
            id_allocator: Arc::clone(&services.id_allocator),
            host: services.host.clone(),
            continuation_requests: services.continuation_requests.clone(),
            log_protocol_event,
            log_warning: Arc::clone(&services.log_warning),
            finalizers: Vec::new(),
        })
    }

    /// `readLibraryServers`.
    async fn read_library_servers(
        &self,
        mcp_session: Option<&McpProviderSessionConfig>,
    ) -> Vec<LibraryMcpServer> {
        let scope = mcp_session.map(|session| MarketplaceMcpSessionScope {
            project_id: session.project_id.clone(),
            provider_instance_id: Some(session.provider_instance_id.clone()),
            agent_profile_id: session.agent_profile_id.clone(),
        });
        read_library_mcp_selection(&self.services.host.base_dir, scope.as_ref())
            .await
            .servers
    }

    /// The shared library reaches every OpenCode session too, scoped to this server process.
    async fn add_library_servers(
        &self,
        client: &SdkCallFn,
        url: &str,
        cwd: &str,
        mcp_session: Option<&McpProviderSessionConfig>,
        mcp_server_name: Option<&str>,
        scope: &mut OpeningScope,
    ) {
        for server in self.read_library_servers(mcp_session).await {
            if server.name == "t3-code" || Some(server.name.as_str()) == mcp_server_name {
                continue;
            }
            let input = json!({ "name": server.name, "config": library_server_config(&server) });
            if let Err(error) = client("mcp.add", Some(input)).await {
                (self.services.log_warning)(
                    "OpenCode mcp.add failed.",
                    json!({ "name": server.name, "cause": error.detail }),
                );
            }
            if self.server_owner.is_none() {
                continue;
            }
            let key = format!("{url}\n{cwd}\n{}", server.name);
            *lock(&self.library_server_users)
                .entry(key.clone())
                .or_default() += 1;
            let users = Arc::clone(&self.library_server_users);
            let client = Arc::clone(client);
            let log_warning = Arc::clone(&self.services.log_warning);
            scope.add(async move {
                if release_library_server(&users, &key) {
                    disconnect_mcp_server(client, server.name, log_warning).await;
                }
            });
        }
    }
}

/// Ends one use of a library server; true when it was the last.
fn release_library_server(users: &Mutex<HashMap<String, usize>>, key: &str) -> bool {
    let mut users = lock(users);
    match users.get_mut(key) {
        Some(count) if *count > 1 => {
            *count -= 1;
            false
        }
        _ => {
            users.remove(key);
            true
        }
    }
}

impl ProviderAdapterV2 for OpenCodeAdapterV2 {
    fn instance_id(&self) -> &str {
        &self.adapter.options.instance_id
    }

    fn driver(&self) -> &str {
        self.adapter.flavor.text.driver
    }

    fn checks_version_at_handshake(&self) -> Option<bool> {
        Some(true)
    }

    fn get_capabilities(
        &self,
    ) -> BoxFuture<'static, Result<OrchestrationV2ProviderCapabilities, ProviderAdapterV2Error>>
    {
        Box::pin(async { Ok(OPEN_CODE_PROVIDER_CAPABILITIES_V2.clone()) })
    }

    fn plan_selection_transition(
        &self,
        _input: ProviderSelectionTransitionInput,
    ) -> BoxFuture<'static, Result<ProviderSelectionTransitionPlan, ProviderAdapterV2Error>> {
        let driver = self.driver().to_owned();
        Box::pin(async move {
            serde_json::to_value(turn_scoped_selection_transition()).map_err(|error| {
                super::active_open_code_turn::protocol_error(&driver, error.to_string(), None)
            })
        })
    }

    fn open_session(
        &self,
        input: ProviderAdapterV2OpenSessionInput,
    ) -> BoxFuture<'static, Result<Arc<dyn ProviderAdapterV2SessionRuntime>, ProviderAdapterV2Error>>
    {
        let adapter = self.clone();
        Box::pin(async move {
            let provider_session_id = input.provider_session_id.clone();
            adapter
                .open_open_code_session(input)
                .await
                .map_err(|error| ProviderAdapterV2Error::OpenSession {
                    driver: adapter.driver().to_owned(),
                    provider_session_id,
                    requires_sign_in: None,
                    cause: Some(Box::new(error.to_cause())),
                })
        })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::collections::HashSet;

    use futures::StreamExt;
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::provider_adapter_input::{
        ProviderAdapterV2EnsureThreadInput, ProviderAdapterV2InterruptInput,
        ProviderAdapterV2RuntimePolicy, ProviderAdapterV2RuntimeRequestResponseInput,
        ProviderAdapterV2SteerInput, ProviderAdapterV2TurnInput, ProviderInteractionMode,
        RuntimeMode,
    };
    use crate::provider_core::server_compatibility::CompatibilityAdvisory;
    use crate::provider_core::server_provider_adapter::*;
    use crate::provider_core::server_provider_continuation_requests;
    use crate::provider_opencode::server_open_code_runtime::resolve_open_code_variant::tests::{
        FakeSpawner, ready_script, runtime,
    };
    use crate::provider_opencode::server_open_code_runtime_environment::ProcessEnv;
    use crate::provider_opencode::server_v2_open_code2_client::basic_authorization;
    use crate::provider_opencode::settings::OpenCodeSettings;
    use crate::provider_options::ModelSelection;
    use crate::server_mcp_provider_sessions;

    #[test]
    fn a_provider_thread_is_named_after_its_native_session() {
        let native = json!({ "id": "ses a/1", "time": { "created": 0, "updated": 1000 } });
        let input = MakeProviderThreadInput {
            driver: "opencode",
            provider_instance_id: "work",
            provider_session_id: Some("session"),
            app_thread_id: None,
            owner_node_id: Some("node"),
            native_session: &native,
            forked_from: None,
            now: "2026-01-01T00:00:00.000Z",
        };
        assert_eq!(
            make_provider_thread(input.clone()),
            json!({
                "id": "provider-thread:provider:opencode:native-thread:ses%20a%2F1",
                "driver": "opencode",
                "providerInstanceId": "work",
                "providerSessionId": "session",
                "appThreadId": null,
                "ownerNodeId": "node",
                "nativeThreadRef": {
                    "driver": "opencode",
                    "nativeId": "ses a/1",
                    "strength": "strong",
                },
                "nativeConversationHeadRef": null,
                "status": "idle",
                "firstRunOrdinal": null,
                "lastRunOrdinal": null,
                "handoffIds": [],
                "forkedFrom": null,
                "createdAt": "1970-01-01T00:00:00.000Z",
                "updatedAt": "1970-01-01T00:00:01.000Z",
            })
        );
        let undated = json!({ "id": "ses", "time": {} });
        let thread = make_provider_thread(MakeProviderThreadInput {
            native_session: &undated,
            ..input
        });
        assert_eq!(thread["createdAt"], "2026-01-01T00:00:00.000Z");
    }

    #[test]
    fn reads_the_session_an_event_is_work_of() {
        let id = |event: Value| session_work_event_session_id(&event);
        for kind in [
            "message.updated",
            "message.part.delta",
            "todo.updated",
            "session.compacted",
            "session.status",
            "session.idle",
            "session.error",
            "permission.asked",
            "question.asked",
        ] {
            let event = json!({ "type": kind, "properties": { "sessionID": "ses" } });
            assert_eq!(id(event).as_deref(), Some("ses"), "{kind}");
        }
        let part = json!({ "part": { "sessionID": "ses" } });
        assert_eq!(
            id(json!({ "type": "message.part.updated", "properties": part })).as_deref(),
            Some("ses")
        );
        for event in [
            json!({ "type": "session.updated", "properties": { "sessionID": "ses" } }),
            json!({ "type": "session.error", "properties": {} }),
        ] {
            assert_eq!(id(event), None);
        }
        let task =
            json!({ "state": { "status": "running", "metadata": { "sessionID": "child" } } });
        assert_eq!(task_session_id(&task).as_deref(), Some("child"));
        let pending = json!({ "state": { "status": "pending", "metadata": { "sessionId": "x" } } });
        assert_eq!(task_session_id(&pending), None);
    }

    #[test]
    fn a_session_error_names_its_message_and_ends_the_turn() {
        let event =
            |properties: Value| json!({ "type": "session.error", "properties": properties });
        let none = event(json!({}));
        assert_eq!(
            open_code_error_message("OpenCode", &none),
            "OpenCode session failed without an error payload."
        );
        let api = event(json!({ "error": { "name": "APIError", "data": { "message": "no" } } }));
        assert_eq!(open_code_error_message("OpenCode", &api), "no");
        let aborted = event(json!({ "error": { "name": "MessageAbortedError", "data": {} } }));
        assert_eq!(
            open_code_error_message("OpenCode", &aborted),
            "MessageAbortedError"
        );
        for (event, interrupted, expected) in [
            (&api, false, TerminalTurnStatus::Failed),
            (&api, true, TerminalTurnStatus::Interrupted),
            (&aborted, false, TerminalTurnStatus::Interrupted),
            (&none, false, TerminalTurnStatus::Failed),
        ] {
            assert_eq!(terminal_status_for_error(event, interrupted), expected);
        }
    }

    #[test]
    fn only_a_reply_or_an_unsent_request_rejects_a_prompt() {
        let error = |cause: Option<Value>| {
            OpenCodeRuntimeError::new("session.promptAsync", "x").with_cause_value(cause)
        };
        for (cause, rejected, not_found) in [
            (None, false, false),
            (Some(json!({ "cause": { "status": 404 } })), true, true),
            (Some(json!({ "cause": { "status": 500 } })), true, false),
            (
                Some(json!({ "cause": { "code": "ECONNREFUSED" } })),
                true,
                false,
            ),
            (
                Some(json!({ "cause": { "code": "ECONNRESET" } })),
                false,
                false,
            ),
            (
                Some(json!({ "cause": { "data": { "name": "NotFoundError" } } })),
                false,
                true,
            ),
            // A status other than 404 settles that branch, whatever is below it.
            (
                Some(json!({ "cause": { "status": 400, "body": { "name": "NotFoundError" } } })),
                true,
                false,
            ),
            (Some(json!({ "response": { "status": 404 } })), false, true),
        ] {
            let error = error(cause.clone());
            assert_eq!(is_open_code_prompt_rejected(&error), rejected, "{cause:?}");
            assert_eq!(is_open_code_not_found(&error), not_found, "{cause:?}");
        }
        assert_eq!(
            unwrap_data("session.get", json!({ "data": { "id": 1 } })).unwrap(),
            json!({ "id": 1 })
        );
        assert_eq!(
            unwrap_data("session.get", json!({})).unwrap_err().detail,
            "OpenCode session.get returned no response payload."
        );
    }

    struct OpenedRuntime;

    impl ProviderAdapterV2SessionRuntime for OpenedRuntime {
        fn instance_id(&self) -> &str {
            "opencode"
        }
        fn driver(&self) -> &str {
            "opencode"
        }
        fn provider_session_id(&self) -> &str {
            "session"
        }
        fn provider_session(&self) -> OrchestrationV2ProviderSession {
            Value::Null
        }
        fn events(&self) -> ProviderAdapterV2EventStream {
            futures::stream::empty().boxed()
        }
        fn ensure_thread(
            &self,
            _input: ProviderAdapterV2EnsureThreadInput,
        ) -> BoxFuture<'static, Result<OrchestrationV2ProviderThread, ProviderAdapterV2Error>>
        {
            panic!("not used")
        }
        fn resume_thread(
            &self,
            _input: ProviderAdapterV2ResumeThreadInput,
        ) -> BoxFuture<'static, Result<OrchestrationV2ProviderThread, ProviderAdapterV2Error>>
        {
            panic!("not used")
        }
        fn start_turn(
            &self,
            _input: ProviderAdapterV2TurnInput,
        ) -> BoxFuture<'static, Result<(), ProviderAdapterV2Error>> {
            panic!("not used")
        }
        fn steer_turn(
            &self,
            _input: ProviderAdapterV2SteerInput,
        ) -> BoxFuture<'static, Result<(), ProviderAdapterV2Error>> {
            panic!("not used")
        }
        fn interrupt_turn(
            &self,
            _input: ProviderAdapterV2InterruptInput,
        ) -> BoxFuture<'static, Result<(), ProviderAdapterV2Error>> {
            panic!("not used")
        }
        fn respond_to_runtime_request(
            &self,
            _input: ProviderAdapterV2RuntimeRequestResponseInput,
        ) -> BoxFuture<'static, Result<(), ProviderAdapterV2Error>> {
            panic!("not used")
        }
        fn read_thread_snapshot(
            &self,
            _input: ProviderAdapterV2ReadThreadSnapshotInput,
        ) -> BoxFuture<'static, Result<ProviderAdapterV2ThreadSnapshot, ProviderAdapterV2Error>>
        {
            panic!("not used")
        }
        fn rollback_thread(
            &self,
            _input: ProviderAdapterV2RollbackThreadInput,
        ) -> BoxFuture<'static, Result<ProviderAdapterV2ThreadSnapshot, ProviderAdapterV2Error>>
        {
            panic!("not used")
        }
        fn fork_thread(
            &self,
            _input: ProviderAdapterV2ForkThreadInput,
        ) -> BoxFuture<'static, Result<OrchestrationV2ProviderThread, ProviderAdapterV2Error>>
        {
            panic!("not used")
        }
    }

    /// An unmanaged gateway that counts the live session attributions.
    #[derive(Default)]
    struct CountingGateway {
        attributed: Arc<Mutex<Vec<Option<String>>>>,
    }

    impl OpenCodeGatewaySource for CountingGateway {
        fn resolution(
            &self,
        ) -> BoxFuture<
            'static,
            Option<crate::provider_opencode::server_gateway::ManagedServerResolution>,
        > {
            UnmanagedOpenCodeGatewaySource.resolution()
        }
        fn for_process(
            &self,
            environment: ProcessEnv,
        ) -> BoxFuture<'static, crate::provider_opencode::server_gateway::ProcessGateway> {
            UnmanagedOpenCodeGatewaySource.for_process(environment)
        }
        fn process_key(&self) -> BoxFuture<'static, String> {
            UnmanagedOpenCodeGatewaySource.process_key()
        }
        fn for_session(
            &self,
            environment: ProcessEnv,
            mcp_session: Option<McpProviderSessionConfig>,
        ) -> BoxFuture<'static, ProcessEnv> {
            UnmanagedOpenCodeGatewaySource.for_session(environment, mcp_session)
        }
        fn attribute_sessions(
            &self,
            thread_of: ThreadOfSessionFn,
        ) -> BoxFuture<'static, Box<dyn FnOnce() + Send>> {
            let attributed = Arc::clone(&self.attributed);
            lock(&attributed).push(thread_of("ses"));
            let release: Box<dyn FnOnce() + Send> = Box::new(move || {
                lock(&attributed).pop();
            });
            Box::pin(async move { release })
        }
    }

    type Calls = Arc<Mutex<Vec<(&'static str, Option<Value>)>>>;

    struct Harness {
        adapter: OpenCodeAdapterV2,
        spawner: Arc<FakeSpawner>,
        /// The MCP calls of every client.
        calls: Calls,
        /// The `Authorization` header of every client.
        authorized: Arc<Mutex<Vec<Option<String>>>>,
        opened: Arc<Mutex<Vec<OpenCodeSessionContext>>>,
        mcp_sessions: McpProviderSessions,
        attributed: Arc<Mutex<Vec<Option<String>>>>,
        warnings: Arc<Mutex<Vec<String>>>,
        base_dir: tempfile::TempDir,
    }

    #[derive(Default)]
    struct HarnessOptions {
        server_url: &'static str,
        server_password: &'static str,
        environment: ProcessEnv,
        broken: bool,
        fails_to_open: bool,
        fails_mcp: bool,
    }

    fn harness(options: HarnessOptions) -> Harness {
        let (mut runtime, spawner, _) = runtime("linux", vec![ready_script()]);
        let calls = Calls::default();
        let authorized = Arc::<Mutex<Vec<Option<String>>>>::default();
        let (recorded, headers) = (Arc::clone(&calls), Arc::clone(&authorized));
        let fails_mcp = options.fails_mcp;
        runtime.create_opencode_client = Arc::new(move |config| {
            let authorization = config
                .headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("authorization"));
            lock(&headers).push(authorization.map(|(_, value)| value.clone()));
            let recorded = Arc::clone(&recorded);
            Arc::new(move |operation, input| {
                let is_mcp = operation.starts_with("mcp.");
                if is_mcp {
                    lock(&recorded).push((operation, input));
                }
                Box::pin(async move {
                    if is_mcp && fails_mcp {
                        return Err(OpenCodeRuntimeError::new(operation, "down"));
                    }
                    Ok(json!({ "data": { "healthy": true, "version": "1.14.19" } }))
                })
            })
        });
        let base_dir = tempfile::tempdir().unwrap();
        let opened = Arc::<Mutex<Vec<OpenCodeSessionContext>>>::default();
        let warnings = Arc::<Mutex<Vec<String>>>::default();
        let mcp_sessions = server_mcp_provider_sessions::layer();
        let gateway = CountingGateway::default();
        let attributed = Arc::clone(&gateway.attributed);
        let (contexts, warned) = (Arc::clone(&opened), Arc::clone(&warnings));
        let (broken, fails_to_open) = (options.broken, options.fails_to_open);
        let services = OpenCodeAdapterServices {
            id_allocator: Arc::default(),
            runtime: Arc::new(runtime),
            host: OpenCodeProviderHost {
                cwd: "/host".to_owned(),
                base_dir: base_dir.path().to_string_lossy().into_owned(),
                compatibility: Arc::new(move |_, _| {
                    broken.then(|| CompatibilityAdvisory {
                        status: "broken".to_owned(),
                        recommended_version: None,
                        recommended_range: Some(">=2.0.18".to_owned()),
                    })
                }),
                resolve_attachment_path: Arc::new(|_| None),
                resolve_extracted_text_path: None,
            },
            mcp_sessions: mcp_sessions.clone(),
            continuation_requests: server_provider_continuation_requests::layer(),
            create_subscribe: Arc::new(|_| {
                Arc::new(|| Box::pin(async { Ok(futures::stream::pending().boxed()) }))
            }),
            open_session: Arc::new(move |context| {
                lock(&contexts).push(context);
                Box::pin(async move {
                    if fails_to_open {
                        return Err(OpenCodeRuntimeError::new("event.subscribe", "down"));
                    }
                    Ok(OpenedOpenCodeSession {
                        runtime: Arc::new(OpenedRuntime),
                        app_thread_id_of: Arc::new(|id| Some(format!("thread of {id}"))),
                    })
                })
            }),
            log_warning: Arc::new(move |message, _| lock(&warned).push(message.to_owned())),
        };
        let adapter = make_open_code_adapter_v2(
            OpenCodeAdapterV2Options {
                instance_id: "opencode".to_owned(),
                settings: OpenCodeSettings {
                    server_url: options.server_url.to_owned(),
                    server_password: json!(options.server_password),
                    ..OpenCodeSettings::default()
                },
                environment: options.environment,
                gateway: Some(Arc::new(gateway)),
                server_owner: None,
                native_event_logger: None,
                flavor: None,
            },
            services,
        );
        Harness {
            adapter,
            spawner,
            calls,
            authorized,
            opened,
            mcp_sessions,
            attributed,
            warnings,
            base_dir,
        }
    }

    fn open_input(thread_id: &str) -> ProviderAdapterV2OpenSessionInput {
        ProviderAdapterV2OpenSessionInput {
            thread_id: thread_id.to_owned(),
            provider_session_id: format!("{thread_id}-session"),
            model_selection: ModelSelection {
                instance_id: "opencode".to_owned(),
                model: "openai/gpt-5".to_owned(),
                options: None,
            },
            runtime_policy: ProviderAdapterV2RuntimePolicy {
                runtime_mode: RuntimeMode::FullAccess,
                interaction_mode: ProviderInteractionMode::Default,
                cwd: Some("/work".to_owned()),
                approval_policy: None,
                sandbox_policy: None,
                max_runtime_mode: None,
                workspace: None,
            },
            prompt_suggestions: None,
            resume_from_session: None,
            initial_native_thread_id: None,
            initial_provider_item_identity_version: None,
        }
    }

    fn mcp_session(thread_id: &str) -> McpProviderSessionConfig {
        McpProviderSessionConfig {
            environment_id: "environment".to_owned(),
            thread_id: thread_id.to_owned(),
            provider_session_id: format!("{thread_id}-session"),
            provider_instance_id: "opencode".to_owned(),
            project_id: None,
            agent_profile_id: None,
            endpoint: "http://127.0.0.1:43123/mcp".to_owned(),
            authorization_header: "Bearer synthetic".to_owned(),
            browser_tools_available: true,
            capabilities: Some(HashSet::new()),
            agent_device_environment: None,
            inference_gateway: None,
            has_pending_wake: None,
        }
    }

    /// What the session does when its scope closes.
    async fn close(context: OpenCodeSessionContext) {
        for finalizer in context.finalizers.into_iter().rev() {
            finalizer.await;
        }
    }

    impl Harness {
        async fn open(&self, thread_id: &str) -> OpenCodeSessionContext {
            self.adapter
                .open_open_code_session(open_input(thread_id))
                .await
                .map(drop)
                .unwrap();
            lock(&self.opened).pop().unwrap()
        }

        async fn borrowers(&self) -> u64 {
            let owner = self.adapter.adapter.server_owner.as_ref().unwrap();
            owner.borrower_count().await
        }

        fn disconnected(&self) -> Vec<Value> {
            lock(&self.calls)
                .iter()
                .filter(|(operation, _)| *operation == "mcp.disconnect")
                .map(|(_, input)| input.clone().unwrap()["name"].clone())
                .collect()
        }
    }

    // adapter.test.ts:5353, up to where the session is built.
    #[tokio::test]
    async fn connects_an_authenticated_open_code_session() {
        let external = harness(HarnessOptions {
            server_url: "http://127.0.0.1:9",
            server_password: "settings-password",
            ..HarnessOptions::default()
        });
        let context = external.open("thread").await;
        assert_eq!(context.url, "http://127.0.0.1:9");
        assert_eq!(context.cwd, "/work");
        assert!(context.external && !context.shared && context.exit_code.is_none());
        assert!(lock(&external.spawner.spawned).is_empty());
        assert!(lock(&external.attributed).is_empty());
        assert_eq!(
            lock(&external.authorized).last().unwrap(),
            &Some(basic_authorization("settings-password"))
        );

        let managed = harness(HarnessOptions {
            environment: ProcessEnv::from([(
                "OPENCODE_SERVER_PASSWORD".to_owned(),
                Some("environment-password".to_owned()),
            )]),
            ..HarnessOptions::default()
        });
        let context = managed.open("thread").await;
        assert!(!context.external && context.shared && context.exit_code.is_some());
        assert_eq!(context.shared_process_key, "opencode:opencode:serve");
        assert_eq!(
            lock(&managed.authorized).last().unwrap(),
            &Some(basic_authorization("environment-password"))
        );
        managed.adapter.close().await;
    }

    // adapter.test.ts:5483
    #[tokio::test]
    async fn refuses_a_session_on_a_server_version_the_policy_rates_broken() {
        let harness = harness(HarnessOptions {
            broken: true,
            ..HarnessOptions::default()
        });
        let opened = harness.adapter.open_open_code_session(open_input("thread"));
        let cause = opened.await.map(drop).unwrap_err().to_cause();
        assert_eq!(cause["_tag"], "ProviderSetupError");
        assert_eq!(cause["instanceId"], "opencode");
        let message = cause["message"].as_str().unwrap();
        assert!(
            message.contains("OpenCode 1.14.19 does not work"),
            "{message}"
        );
        assert!(lock(&harness.opened).is_empty());
        assert_eq!(harness.borrowers().await, 0);
        harness.adapter.close().await;
    }

    #[tokio::test]
    async fn threads_share_one_server_and_only_the_last_drops_a_library_server() {
        let harness = harness(HarnessOptions::default());
        let library = harness.base_dir.path().join("library");
        std::fs::create_dir_all(&library).unwrap();
        let servers = json!({ "mcpServers": {
            "t3-code": { "command": "ignored" },
            "memory": { "command": "npx", "args": ["memory"], "env": { "A": "b" } },
            "search": { "url": "https://search.example/mcp", "headers": { "X": "y" } },
        } });
        std::fs::write(library.join("mcp.json"), servers.to_string()).unwrap();
        for thread_id in ["one", "two"] {
            harness.mcp_sessions.set(mcp_session(thread_id));
        }

        let one = harness.open("one").await;
        let name = t3_mcp_server_name("one");
        assert_eq!(one.mcp_server_name.as_ref(), Some(&name));
        assert_eq!(
            one.orchestration_system_prompt,
            t3_code_orchestration_instructions()
        );
        assert_eq!(
            lock(&harness.calls).clone(),
            [
                json!({ "name": name, "config": {
                    "type": "remote",
                    "url": "http://127.0.0.1:43123/mcp",
                    "headers": { "Authorization": "Bearer synthetic" },
                    "oauth": false,
                } }),
                json!({ "name": "memory", "config": {
                    "type": "local",
                    "command": ["npx", "memory"],
                    "environment": { "A": "b" },
                } }),
                json!({ "name": "search", "config": {
                    "type": "remote",
                    "url": "https://search.example/mcp",
                    "headers": { "X": "y" },
                    "oauth": false,
                } }),
            ]
            .map(|input| ("mcp.add", Some(input)))
        );
        let two = harness.open("two").await;
        assert_eq!(lock(&harness.spawner.spawned).len(), 1);
        assert_eq!(harness.borrowers().await, 2);
        assert_eq!(
            *lock(&harness.attributed),
            [
                Some("thread of ses".to_owned()),
                Some("thread of ses".to_owned())
            ]
        );

        close(one).await;
        assert_eq!(harness.disconnected(), [json!(name)]);
        assert_eq!(harness.borrowers().await, 1);
        close(two).await;
        assert_eq!(
            harness.disconnected()[1..],
            [
                json!("search"),
                json!("memory"),
                json!(t3_mcp_server_name("two"))
            ]
        );
        assert_eq!(harness.borrowers().await, 0);
        assert!(lock(&harness.attributed).is_empty());
        assert!(lock(&harness.spawner.kills).is_empty());
        harness.adapter.close().await;
        assert!(!lock(&harness.spawner.kills).is_empty());
    }

    #[tokio::test]
    async fn a_failed_open_gives_back_what_it_took() {
        let failing = harness(HarnessOptions {
            fails_to_open: true,
            ..HarnessOptions::default()
        });
        failing.mcp_sessions.set(mcp_session("thread"));
        let opened = failing.adapter.open_session(open_input("thread")).await;
        let error = opened.map(drop).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Failed to open opencode provider session thread-session."
        );
        let cause = &json!(error)["cause"];
        assert_eq!(cause["_tag"], "OpenCodeRuntimeError");
        assert_eq!(cause["operation"], "event.subscribe");
        assert_eq!(cause["message"], "");
        assert_eq!(
            failing.disconnected(),
            [json!(t3_mcp_server_name("thread"))]
        );
        assert_eq!(failing.borrowers().await, 0);
        failing.adapter.close().await;

        // T3's own MCP server is required.
        let no_mcp = harness(HarnessOptions {
            fails_mcp: true,
            ..HarnessOptions::default()
        });
        no_mcp.mcp_sessions.set(mcp_session("thread"));
        let opened = no_mcp.adapter.open_open_code_session(open_input("thread"));
        assert!(matches!(
            opened.await.map(drop),
            Err(OpenCodeOpenSessionError::Runtime(error)) if error.operation == "mcp.add"
        ));
        assert!(lock(&no_mcp.warnings).is_empty());
        assert_eq!(no_mcp.borrowers().await, 0);
        no_mcp.adapter.close().await;
    }

    #[test]
    fn the_adapter_plans_model_changes_for_the_next_turn() {
        let harness = harness(HarnessOptions::default());
        let adapter = &harness.adapter;
        assert_eq!(
            (adapter.instance_id(), adapter.driver()),
            ("opencode", "opencode")
        );
        assert_eq!(adapter.checks_version_at_handshake(), Some(true));
        let plan = adapter
            .plan_selection_transition(Value::Null)
            .now_or_never();
        assert_eq!(
            plan.unwrap().unwrap(),
            json!({ "type": "apply_on_next_turn" })
        );
    }
}

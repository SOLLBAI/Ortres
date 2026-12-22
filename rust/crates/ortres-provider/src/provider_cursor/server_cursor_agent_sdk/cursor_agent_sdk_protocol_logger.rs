#![allow(dead_code)]

//! Port of `packages/provider-cursor/src/server/CursorAgentSdk.ts` lines 354–1131 (part 2): the
//! protocol logger, the SDK hooks and the runner.
//!
//! `@cursor/sdk` is a JavaScript library, so the calls the runner makes on it are traits here.
//! Its rejections are JSON values shaped like the thrown error (`name`, `message`, `code`,
//! `status`, `cause`), as in `server_cursor_sdk`. Part 1 models the session and run with
//! already-settled futures, so the live ones are defined here.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};

use futures::future::BoxFuture;
use serde_json::{Map, Value, json};
use tokio::sync::{Mutex as AsyncMutex, OnceCell, mpsc};

use super::{
    CURSOR_AGENT_SDK_PROTOCOL, CURSOR_PROVIDER, CursorAgentSdkOpenInput, CursorAgentSdkRunnerError,
    CursorAgentSdkSendInput, CursorBackgroundShellEvent, CursorContextUsage,
    decode_cursor_checkpoint,
};

/// A promise the SDK returns.
pub type SdkFuture<T> = BoxFuture<'static, Result<T, Value>>;

/// `CursorAgentSdkProtocolLogger`.
pub type CursorAgentSdkProtocolLogger = Arc<dyn Fn(Value) -> BoxFuture<'static, ()> + Send + Sync>;

/// `EventNdjsonLogger.write(event, threadId)`.
pub type EventNdjsonWriteFn =
    Arc<dyn Fn(Value, String) -> BoxFuture<'static, Result<(), String>> + Send + Sync>;

/// `CursorLocalStore`; it is a `DisposableCursorLocalStore` when it has every member of one.
pub trait CursorLocalStore: Send + Sync {
    /// `member in store`; for `dispose`, also that it is a function.
    fn has_member(&self, member: &str) -> bool;
    fn set_persist_run_events(&self, persist_run_events: bool);
    fn dispose(&self) -> SdkFuture<()>;
}

pub type CursorLocalStoreRef = Arc<dyn CursorLocalStore>;

/// `AgentOptions`. `local.store` is an object, so it travels beside the JSON.
#[derive(Clone)]
pub struct AgentOptions {
    pub options: Value,
    pub store: Option<CursorLocalStoreRef>,
}

/// The options of `Agent.listRuns`, `Agent.cancelRun` and `Agent.messages.list`; `runtime` is
/// always `"local"`.
#[derive(Clone, Default)]
pub struct RunOptions {
    pub cwd: Option<String>,
    pub store: Option<CursorLocalStoreRef>,
    pub cursor: Option<String>,
}

/// The options of `createAgentPlatform`.
#[derive(Clone, Default)]
pub struct AgentPlatformOptions {
    pub workspace_ref: Option<String>,
    pub local_store: Option<CursorLocalStoreRef>,
}

/// One page of runs: `{ items, nextCursor? }`.
#[derive(Debug, Clone, Default)]
pub struct RunPage {
    pub items: Vec<Value>,
    pub next_cursor: Option<String>,
}

/// `SendOptions.onDelta`.
pub type OnDeltaFn = Arc<dyn Fn(Value) -> BoxFuture<'static, ()> + Send + Sync>;

/// What `prewarmLocalWorkspace` resolves to.
pub type ReleaseFn = Box<dyn FnOnce() -> SdkFuture<()> + Send>;

/// `blobStore.getBlob(undefined, id)`; `None` when the result is not a `Uint8Array`.
pub type GetBlobFn = Arc<dyn Fn(Vec<u8>) -> SdkFuture<Option<Vec<u8>>> + Send + Sync>;

/// The `@cursor/sdk` module.
pub trait CursorSdkModule: Send + Sync {
    fn agent_create(&self, options: AgentOptions) -> SdkFuture<Arc<dyn CursorAgent>>;
    fn agent_resume(
        &self,
        agent_id: Option<String>,
        options: AgentOptions,
    ) -> SdkFuture<Arc<dyn CursorAgent>>;
    fn agent_list_runs(&self, agent_id: &str, options: RunOptions) -> SdkFuture<RunPage>;
    fn agent_cancel_run(&self, run_id: &str, options: RunOptions) -> SdkFuture<()>;
    fn agent_messages_list(&self, agent_id: &str, options: RunOptions) -> SdkFuture<Vec<Value>>;
    fn create_agent_platform(
        &self,
        options: AgentPlatformOptions,
    ) -> SdkFuture<Arc<dyn CursorAgentPlatform>>;
}

/// What `createAgentPlatform` resolves to, with the calls made on its `store` and
/// `checkpointStore`.
pub trait CursorAgentPlatform: Send + Sync {
    fn prewarm_local_workspace(&self, options: Value) -> SdkFuture<ReleaseFn>;
    fn resume_agent(
        &self,
        agent_id: Option<String>,
        options: AgentOptions,
    ) -> SdkFuture<Arc<dyn CursorAgent>>;
    fn list_runs(&self, agent_id: &str, cursor: Option<String>) -> SdkFuture<RunPage>;
    fn cancel_run(&self, run_id: &str) -> SdkFuture<()>;
    fn get_agent_messages(&self, agent_id: &str) -> SdkFuture<Vec<Value>>;
    fn store_get_run(&self, agent_id: &str, run_id: &str) -> SdkFuture<Option<Value>>;
    fn store_list_runs(&self, agent_id: &str, cursor: Option<String>) -> SdkFuture<RunPage>;
    fn checkpoint_load_latest(&self, agent_id: &str) -> SdkFuture<Value>;
    /// `checkpointStore.getBlobStore(agentId)`; `None` when it has no `getBlob` function.
    fn checkpoint_get_blob_store(&self, agent_id: &str) -> SdkFuture<Option<GetBlobFn>>;
    /// `checkpointStore.saveCheckpoint(agentId, { toBinary: () => bytes })`.
    fn checkpoint_save(&self, agent_id: &str, bytes: Vec<u8>) -> SdkFuture<()>;
}

/// An open SDK agent.
pub trait CursorAgent: Send + Sync {
    fn agent_id(&self) -> String;
    fn summarize(&self) -> SdkFuture<Arc<dyn CursorSdkRun>>;
    fn send(
        &self,
        message: Value,
        options: Option<Value>,
        on_delta: OnDeltaFn,
    ) -> SdkFuture<Arc<dyn CursorSdkRun>>;
    /// `None` when this agent has no `resume`.
    fn resume(
        &self,
        options: Option<Value>,
        on_delta: OnDeltaFn,
    ) -> Option<SdkFuture<Arc<dyn CursorSdkRun>>>;
    fn close(&self) -> Result<(), Value>;
}

/// The SDK's `Run`.
pub trait CursorSdkRun: Send + Sync {
    fn id(&self) -> String;
    fn agent_id(&self) -> String;
    fn wait(&self) -> SdkFuture<Value>;
    fn cancel(&self) -> SdkFuture<()>;
    /// `None` when this run has no `steer`.
    fn steer(&self, text: String) -> Option<SdkFuture<Value>>;
}

pub type LoadCursorSdkFn = Arc<dyn Fn() -> Result<Arc<dyn CursorSdkModule>, Value> + Send + Sync>;
pub type OpenSqliteStoreFn =
    Arc<dyn Fn(String) -> SdkFuture<Option<CursorLocalStoreRef>> + Send + Sync>;

/// The `CursorSdk` service: `load`, and `loadSqlite().SqliteLocalAgentStore.open({ workspaceRef })`.
#[derive(Clone)]
pub struct CursorSdkLoaders {
    pub load: LoadCursorSdkFn,
    pub open_sqlite_local_agent_store: OpenSqliteStoreFn,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// `new Error(message)`.
fn js_error(message: impl Into<String>) -> Value {
    json!({ "name": "Error", "message": message.into() })
}

/// `runnerError`. Part 1 keeps the cause as text, so its code and status go into that text the
/// way `sdkErrorReason` words them.
fn runner_error(cause: &Value, method: &str) -> CursorAgentSdkRunnerError {
    let text = |key: &str| cause.get(key).and_then(Value::as_str);
    if text("_tag") == Some("CursorAgentSdkRunnerError") {
        return CursorAgentSdkRunnerError::new(
            text("method").unwrap_or(method),
            text("cause").unwrap_or_default(),
        );
    }
    let Some(message) = text("message") else {
        return CursorAgentSdkRunnerError::new(
            method,
            cause
                .as_str()
                .map_or_else(|| cause.to_string(), str::to_owned),
        );
    };
    let shape = super::SdkErrorShape {
        message: Some(message.to_owned()),
        code: text("code").map(str::to_owned),
        status: cause.get("status").and_then(Value::as_i64),
        name: text("name").map(str::to_owned),
    };
    CursorAgentSdkRunnerError::new(
        method,
        super::sdk_error_reason_detailed(&shape).unwrap_or_default(),
    )
}

/// `isActiveRunConflict`.
fn is_active_run_conflict(cause: &Value) -> bool {
    cause
        .get("message")
        .and_then(Value::as_str)
        .is_some_and(|message| {
            message
                .to_ascii_lowercase()
                .contains("already has active run")
        })
}

/// `isCursorCancellationError`. JSON cannot hold a cycle, so the TS `seen` set is not needed.
pub fn is_cursor_cancellation_error(cause: &Value) -> bool {
    std::iter::successors(Some(cause), |current| current.get("cause"))
        .any(|current| current.get("name").and_then(Value::as_str) == Some("AbortError"))
}

fn sorted_keys(value: &Value) -> Vec<String> {
    let mut keys: Vec<String> = value
        .as_object()
        .map(|object| object.keys().cloned().collect())
        .unwrap_or_default();
    keys.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    keys
}

/// Copies `from[key]` to `to[name]` when it is set.
fn copy(from: &Value, key: &str, to: &mut Map<String, Value>, name: &str) {
    if let Some(value) = from.get(key) {
        to.insert(name.to_owned(), value.clone());
    }
}

/// Records only that `from[key]` is set.
fn flag(from: &Value, key: &str, to: &mut Map<String, Value>, name: &str) {
    if from.get(key).is_some() {
        to.insert(name.to_owned(), Value::Bool(true));
    }
}

/// `loggedCursorAgentOptions`, as JSON: part 1 types `model` as a string, but it is an object.
pub fn logged_cursor_agent_options(options: &Value) -> Value {
    let mut logged = Map::new();
    copy(options, "model", &mut logged, "model");
    flag(options, "name", &mut logged, "hasName");
    copy(options, "mode", &mut logged, "mode");
    if let Some(local) = options.get("local") {
        let mut logged_local = Map::new();
        flag(local, "cwd", &mut logged_local, "hasCwd");
        copy(local, "autoReview", &mut logged_local, "autoReview");
        copy(local, "settingSources", &mut logged_local, "settingSources");
        if let Some(sandbox) = local.get("sandboxOptions") {
            copy(sandbox, "enabled", &mut logged_local, "sandboxEnabled");
        }
        copy(
            local,
            "enableAgentRetries",
            &mut logged_local,
            "enableAgentRetries",
        );
        flag(local, "customTools", &mut logged_local, "hasCustomTools");
        logged.insert("local".to_owned(), Value::Object(logged_local));
    }
    if let Some(agents) = options.get("agents") {
        logged.insert("agents".to_owned(), json!(sorted_keys(agents)));
    }
    Value::Object(logged)
}

/// `loggedCursorSendOptions`, as JSON.
pub fn logged_cursor_send_options(options: Option<&Value>) -> Value {
    let mut logged = Map::new();
    let Some(options) = options else {
        return Value::Object(logged);
    };
    copy(options, "model", &mut logged, "model");
    copy(options, "mode", &mut logged, "mode");
    if let Some(mcp_servers) = options.get("mcpServers") {
        logged.insert("hasMcpServers".to_owned(), Value::Bool(true));
        logged.insert("mcpServerNames".to_owned(), json!(sorted_keys(mcp_servers)));
    }
    if let Some(local) = options.get("local") {
        let mut logged_local = Map::new();
        copy(local, "force", &mut logged_local, "force");
        flag(local, "customTools", &mut logged_local, "hasCustomTools");
        logged.insert("local".to_owned(), Value::Object(logged_local));
    }
    copy(options, "idempotencyKey", &mut logged, "idempotencyKey");
    Value::Object(logged)
}

/// `makeCursorAgentSdkProtocolLogger`.
pub fn make_cursor_agent_sdk_protocol_logger(
    native_event_logger: Option<EventNdjsonWriteFn>,
    thread_id: String,
    provider_session_id: String,
) -> Option<CursorAgentSdkProtocolLogger> {
    let native_event_logger = native_event_logger?;
    Some(Arc::new(move |event| {
        let written = native_event_logger(
            json!({
                "provider": CURSOR_PROVIDER,
                "protocol": CURSOR_AGENT_SDK_PROTOCOL,
                "kind": "protocol",
                "providerSessionId": provider_session_id,
                "event": event,
            }),
            thread_id.clone(),
        );
        Box::pin(async move {
            let _ = written.await;
        })
    }))
}

/// `isDisposableCursorLocalStore`.
fn is_disposable_cursor_local_store(value: &dyn CursorLocalStore) -> bool {
    ["agents", "runs", "checkpoints", "runEvents", "dispose"]
        .iter()
        .all(|member| value.has_member(member))
}

/// What a background shell reports when it ends.
#[derive(Debug, Clone, Default)]
pub struct CursorBackgroundShellCompletion {
    pub code: Value,
    pub aborted: Value,
    pub output_path: Value,
}

pub type OnCompleteFn = Box<dyn FnOnce(CursorBackgroundShellCompletion) + Send>;

/// `CursorBackgroundShell`, flattened: `id`, `pid`, `abort` and `on_complete` are `shell`'s.
pub struct CursorBackgroundShell {
    pub conversation_id: Value,
    pub command: Value,
    pub id: Value,
    pub pid: Value,
    pub abort: Arc<dyn Fn() + Send + Sync>,
    pub on_complete: Box<dyn FnOnce(OnCompleteFn) + Send>,
}

type StartupPhaseListener = Arc<dyn Fn(&str) + Send + Sync>;

tokio::task_local! {
    /// `startupPhaseListener`: the hook is global, so async context finds the send.
    static STARTUP_PHASE_LISTENER: StartupPhaseListener;
}

/// `STARTUP_PHASE_HOOK` (`Symbol.for("@cursor/sdk.startupPhase")`). The SDK names no step while it
/// prepares a run, which can take minutes, so it calls this as it enters each one.
pub fn startup_phase_hook(phase: &str) {
    let listener = STARTUP_PHASE_LISTENER.try_with(Arc::clone);
    if let Ok(listener) = listener {
        listener(phase);
    }
}

/// `listeningForStartupPhases`.
async fn listening_for_startup_phases<A>(
    listener: StartupPhaseListener,
    start: impl Future<Output = A>,
) -> A {
    STARTUP_PHASE_LISTENER.scope(listener, start).await
}

type BackgroundShellListener = Arc<dyn Fn(CursorBackgroundShellEvent) + Send + Sync>;

static BACKGROUND_SHELL_LISTENERS: LazyLock<Mutex<HashMap<String, BackgroundShellListener>>> =
    LazyLock::new(Mutex::default);

/// `BACKGROUND_SHELL_HOOK` (`Symbol.for("@cursor/sdk.backgroundShell")`). The SDK kills an agent's
/// background shells when its run ends and reports their exit to no one, so it offers each new one
/// here; `true` keeps it past the run.
pub fn background_shell_hook(background: CursorBackgroundShell) -> bool {
    let notify = background
        .conversation_id
        .as_str()
        .and_then(|agent_id| lock(&BACKGROUND_SHELL_LISTENERS).get(agent_id).cloned());
    let Some(notify) = notify else {
        return false;
    };
    let id = background
        .id
        .as_str()
        .map_or_else(|| background.id.to_string(), str::to_owned);
    let pid = background.pid.as_i64();
    let command = background.command.as_str().unwrap_or_default().to_owned();
    notify(CursorBackgroundShellEvent::Started {
        id: id.clone(),
        pid,
        command: command.clone(),
        stop: background.abort,
    });
    (background.on_complete)(Box::new(move |completion| {
        notify(CursorBackgroundShellEvent::Ended {
            id,
            pid,
            command,
            stopped: completion.aborted == Value::Bool(true),
            exit_code: completion.code.as_i64(),
            output_path: completion.output_path.as_str().map(str::to_owned),
        });
    }));
    true
}

/// `listenForBackgroundShells`.
fn listen_for_background_shells(agent_id: String, listener: BackgroundShellListener) {
    lock(&BACKGROUND_SHELL_LISTENERS).insert(agent_id, listener);
}

/// Hands items to `handler` one at a time, in order. Ends once the returned sender is dropped.
fn in_order<T: Send + 'static>(
    handler: Arc<dyn Fn(T) -> BoxFuture<'static, ()> + Send + Sync>,
) -> mpsc::UnboundedSender<T> {
    let (sender, mut receiver) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Some(item) = receiver.recv().await {
            handler(item).await;
        }
    });
    sender
}

struct WorkspaceStoreLease {
    store: CursorLocalStoreRef,
    users: usize,
}

type WorkspaceStores = Arc<AsyncMutex<HashMap<String, WorkspaceStoreLease>>>;

/// One session's use of a workspace store. Dropping it unreleased releases it in the background.
struct OwnedStore {
    stores: WorkspaceStores,
    workspace_ref: String,
    store: CursorLocalStoreRef,
    released: AtomicBool,
}

impl OwnedStore {
    /// `disposeOwnedStore`: the first call releases, later ones do nothing.
    fn dispose(&self) -> BoxFuture<'static, ()> {
        if self.released.swap(true, Ordering::SeqCst) {
            return Box::pin(async {});
        }
        Box::pin(release_workspace_store(
            Arc::clone(&self.stores),
            self.workspace_ref.clone(),
        ))
    }
}

impl Drop for OwnedStore {
    fn drop(&mut self) {
        let disposal = self.dispose();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(disposal);
        }
    }
}

/// `releaseWorkspaceStore`.
async fn release_workspace_store(stores: WorkspaceStores, workspace_ref: String) {
    let mut stores = stores.lock().await;
    let Some(lease) = stores.get_mut(&workspace_ref) else {
        return;
    };
    lease.users -= 1;
    if lease.users > 0 {
        return;
    }
    if let Some(lease) = stores.remove(&workspace_ref) {
        let _ = lease.store.dispose().await;
    }
}

pub type ProtocolLoggerForFn =
    Arc<dyn Fn(&CursorAgentSdkOpenInput) -> Option<CursorAgentSdkProtocolLogger> + Send + Sync>;

/// The live `CursorAgentSdkRunner`. `assertComplete` always succeeds here, so it has no method.
pub struct CursorAgentSdkRunner {
    sdk: CursorSdkLoaders,
    protocol_logger_for: ProtocolLoggerForFn,
    sandbox_support_primed: OnceCell<()>,
    /// One SqliteLocalAgentStore per workspace, ref-counted so concurrent sessions share a single
    /// index.db handle and the last one to close frees it.
    workspace_stores: WorkspaceStores,
}

/// `makeCursorAgentSdkRunner`.
pub fn make_cursor_agent_sdk_runner(
    sdk: CursorSdkLoaders,
    protocol_logger_for: ProtocolLoggerForFn,
) -> CursorAgentSdkRunner {
    CursorAgentSdkRunner {
        sdk,
        protocol_logger_for,
        sandbox_support_primed: OnceCell::new(),
        workspace_stores: WorkspaceStores::default(),
    }
}

/// `layer`.
pub fn layer(
    sdk: CursorSdkLoaders,
    native_event_logger: Option<EventNdjsonWriteFn>,
) -> CursorAgentSdkRunner {
    make_cursor_agent_sdk_runner(
        sdk,
        Arc::new(move |input| {
            make_cursor_agent_sdk_protocol_logger(
                native_event_logger.clone(),
                input.thread_id.clone(),
                input.provider_session_id.clone(),
            )
        }),
    )
}

#[derive(Clone)]
struct ProtocolLog(Option<CursorAgentSdkProtocolLogger>);

impl ProtocolLog {
    async fn write(&self, direction: &str, payload: Value) {
        if let Some(logger) = &self.0 {
            logger(json!({ "direction": direction, "stage": "decoded", "payload": payload })).await;
        }
    }
}

impl CursorAgentSdkRunner {
    /// `primeCursorSandboxSupport`: runs with cursorsandbox before any Full access run, because
    /// the SDK caches sandbox support per process.
    async fn prime_cursor_sandbox_support(&self, options: &Value) {
        self.sandbox_support_primed
            .get_or_init(|| async {
                let _ = self.prewarm_local_workspace(options).await;
            })
            .await;
    }

    async fn prewarm_local_workspace(&self, options: &Value) -> Result<(), Value> {
        let cwd = options
            .get("local")
            .and_then(|local| local.get("cwd"))
            .and_then(Value::as_str);
        let sdk = (self.sdk.load)()?;
        let platform = sdk
            .create_agent_platform(AgentPlatformOptions {
                workspace_ref: cwd.map(str::to_owned),
                local_store: None,
            })
            .await?;
        let mut local = Map::new();
        if let Some(cwd) = cwd {
            local.insert("cwd".to_owned(), json!(cwd));
        }
        local.insert("settingSources".to_owned(), json!([]));
        local.insert("sandboxOptions".to_owned(), json!({ "enabled": true }));
        let mut prewarm = Map::new();
        copy(options, "apiKey", &mut prewarm, "apiKey");
        prewarm.insert("local".to_owned(), Value::Object(local));
        let release = platform
            .prewarm_local_workspace(Value::Object(prewarm))
            .await?;
        release().await
    }

    /// `acquireWorkspaceStore`.
    async fn acquire_workspace_store(
        &self,
        workspace_ref: &str,
        method: &str,
    ) -> Result<Option<OwnedStore>, CursorAgentSdkRunnerError> {
        let mut stores = self.workspace_stores.lock().await;
        let store = if let Some(existing) = stores.get_mut(workspace_ref) {
            existing.users += 1;
            Arc::clone(&existing.store)
        } else {
            let opened = (self.sdk.open_sqlite_local_agent_store)(workspace_ref.to_owned())
                .await
                .map_err(|cause| runner_error(&cause, method))?
                .filter(|candidate| is_disposable_cursor_local_store(candidate.as_ref()));
            let Some(opened) = opened else {
                return Ok(None);
            };
            // The server persists its own event log and does not tail SDK run events.
            opened.set_persist_run_events(false);
            stores.insert(
                workspace_ref.to_owned(),
                WorkspaceStoreLease {
                    store: Arc::clone(&opened),
                    users: 1,
                },
            );
            opened
        };
        Ok(Some(OwnedStore {
            stores: Arc::clone(&self.workspace_stores),
            workspace_ref: workspace_ref.to_owned(),
            store,
            released: AtomicBool::new(false),
        }))
    }

    /// `open`. `store` is `input.options.local.store`.
    pub async fn open(
        &self,
        input: &CursorAgentSdkOpenInput,
        store: Option<CursorLocalStoreRef>,
    ) -> Result<CursorAgentSdkSession, CursorAgentSdkRunnerError> {
        let method = format!("agent.{}", input.operation);
        let sdk = (self.sdk.load)().map_err(|cause| runner_error(&cause, &method))?;
        let local = input.options.get("local");
        let sandbox_enabled = local
            .and_then(|local| local.get("sandboxOptions"))
            .and_then(|sandbox| sandbox.get("enabled"));
        if sandbox_enabled == Some(&Value::Bool(false)) {
            self.prime_cursor_sandbox_support(&input.options).await;
        }
        let log = ProtocolLog((self.protocol_logger_for)(input));

        let mut opening = Map::new();
        opening.insert("type".to_owned(), json!("agent.open"));
        opening.insert("operation".to_owned(), json!(input.operation));
        if let Some(agent_id) = &input.agent_id {
            opening.insert("agentId".to_owned(), json!(agent_id));
        }
        opening.insert(
            "options".to_owned(),
            logged_cursor_agent_options(&input.options),
        );
        log.write("outgoing", Value::Object(opening)).await;

        // Cursor uses cwd for both execution and store lookup; a moved thread keeps its original
        // store.
        let raw_cwd = local.and_then(|local| local.get("cwd"));
        let cwd = raw_cwd
            .and_then(|cwd| cwd.as_str().or_else(|| cwd.get(0).and_then(Value::as_str)))
            .map(str::to_owned);
        let resuming = input.operation == "resume";
        let store_cwd = input.store_cwd.as_ref().filter(|_| resuming);
        let owned_store = match store_cwd.or(cwd.as_ref()) {
            Some(workspace) if store.is_none() => {
                self.acquire_workspace_store(workspace, &method).await?
            }
            _ => None,
        };
        let effective_store = owned_store
            .as_ref()
            .map(|owned| Arc::clone(&owned.store))
            .or(store);

        let moved_from = store_cwd
            .filter(|store_cwd| raw_cwd.and_then(Value::as_str) != Some(store_cwd.as_str()));
        let opened = open_agent(&sdk, input, &method, moved_from, effective_store.clone()).await;
        let (store_platform, agent) = match opened {
            Ok(opened) => opened,
            Err(error) => {
                if let Some(owned) = &owned_store {
                    owned.dispose().await;
                }
                return Err(error);
            }
        };
        let agent_id = agent.agent_id();
        log.write(
            "incoming",
            json!({ "type": "agent.opened", "agentId": agent_id }),
        )
        .await;

        Ok(CursorAgentSdkSession {
            agent_id,
            sdk,
            agent,
            store_platform,
            log,
            run_options: RunOptions {
                cwd,
                store: effective_store,
                cursor: None,
            },
            owned_store: owned_store.map(Arc::new),
            shell_listener: Mutex::new(None),
            abandoned_run_recovery_available: AtomicBool::new(resuming),
        })
    }
}

type OpenedAgent = (Option<Arc<dyn CursorAgentPlatform>>, Arc<dyn CursorAgent>);

/// Opens the agent; one resumed after its thread moved goes through a platform on `moved_from`.
async fn open_agent(
    sdk: &Arc<dyn CursorSdkModule>,
    input: &CursorAgentSdkOpenInput,
    method: &str,
    moved_from: Option<&String>,
    store: Option<CursorLocalStoreRef>,
) -> Result<OpenedAgent, CursorAgentSdkRunnerError> {
    let options = AgentOptions {
        options: input.options.clone(),
        store: store.clone(),
    };
    let failed = |cause: Value| runner_error(&cause, method);
    let Some(store_cwd) = moved_from else {
        let agent = if input.operation == "create" {
            sdk.agent_create(options)
        } else {
            sdk.agent_resume(input.agent_id.clone(), options)
        };
        return Ok((None, agent.await.map_err(failed)?));
    };
    let platform = sdk
        .create_agent_platform(AgentPlatformOptions {
            workspace_ref: Some(store_cwd.clone()),
            local_store: store,
        })
        .await
        .map_err(failed)?;
    let agent = platform
        .resume_agent(input.agent_id.clone(), options)
        .await
        .map_err(failed)?;
    Ok((Some(platform), agent))
}

/// `CursorAgentSdkSendInput.onDelta`; an error fails the run's `wait`.
pub type SendOnDeltaFn = Arc<dyn Fn(Value) -> BoxFuture<'static, Result<(), Value>> + Send + Sync>;
pub type OnBackgroundShellFn =
    Arc<dyn Fn(CursorBackgroundShellEvent) -> BoxFuture<'static, ()> + Send + Sync>;
pub type OnStartupPhaseFn = Arc<dyn Fn(String) -> BoxFuture<'static, ()> + Send + Sync>;

/// The callbacks of `CursorAgentSdkSendInput`, which part 1 leaves out.
#[derive(Clone, Default)]
pub struct CursorAgentSdkSendCallbacks {
    pub on_delta: Option<SendOnDeltaFn>,
    pub on_background_shell: Option<OnBackgroundShellFn>,
    pub on_startup_phase: Option<OnStartupPhaseFn>,
}

/// The live `CursorAgentSdkSession`.
pub struct CursorAgentSdkSession {
    pub agent_id: String,
    sdk: Arc<dyn CursorSdkModule>,
    agent: Arc<dyn CursorAgent>,
    store_platform: Option<Arc<dyn CursorAgentPlatform>>,
    log: ProtocolLog,
    run_options: RunOptions,
    owned_store: Option<Arc<OwnedStore>>,
    shell_listener: Mutex<Option<BackgroundShellListener>>,
    abandoned_run_recovery_available: AtomicBool,
}

/// Delivers a run's updates one at a time, holding those that arrive before the run is known.
struct UpdateDispatch {
    log: ProtocolLog,
    on_delta: Option<SendOnDeltaFn>,
    /// `None` once `callbacksReady`.
    pending: Mutex<Option<Vec<Value>>>,
    chain: AsyncMutex<CallbackChain>,
}

/// `callbackChain`, with the run id and `callbackFailure`.
#[derive(Default)]
struct CallbackChain {
    run_id: String,
    failure: Option<Value>,
}

impl UpdateDispatch {
    async fn receive(&self, update: Value) {
        let update = {
            let mut pending = lock(&self.pending);
            match pending.as_mut() {
                Some(pending) => {
                    pending.push(update);
                    return;
                }
                None => update,
            }
        };
        let mut chain = self.chain.lock().await;
        self.dispatch(&mut chain, update).await;
    }

    async fn dispatch(&self, chain: &mut CallbackChain, update: Value) {
        if chain.failure.is_some() {
            return;
        }
        self.log
            .write(
                "incoming",
                json!({ "type": "interaction.update", "runId": chain.run_id, "update": update }),
            )
            .await;
        if let Some(on_delta) = &self.on_delta
            && let Err(cause) = on_delta(update).await
        {
            chain.failure = Some(cause);
        }
    }

    /// The chain stays held while the early updates go out, so later ones queue behind them.
    async fn ready(&self, run_id: String) {
        let mut chain = self.chain.lock().await;
        chain.run_id = run_id;
        let pending = lock(&self.pending).take().unwrap_or_default();
        for update in pending {
            self.dispatch(&mut chain, update).await;
        }
    }
}

impl CursorAgentSdkSession {
    /// `startSdkRun`.
    async fn start_sdk_run(
        &self,
        input: &CursorAgentSdkSendInput,
        updates: &Arc<UpdateDispatch>,
    ) -> Result<Arc<dyn CursorSdkRun>, Value> {
        if input.summarize == Some(true) {
            return self.agent.summarize().await;
        }
        let updates = Arc::clone(updates);
        let on_delta: OnDeltaFn = Arc::new(move |update| {
            let updates = Arc::clone(&updates);
            Box::pin(async move { updates.receive(update).await })
        });
        let options = input.options.clone();
        if input.resume != Some(true) {
            let run = self.agent.send(input.message.clone(), options, on_delta);
            return run.await;
        }
        match self.agent.resume(options, on_delta) {
            Some(run) => run.await,
            None => Err(js_error("This Cursor SDK agent cannot resume.")),
        }
    }

    /// `startRun`.
    async fn start_run(
        &self,
        input: &CursorAgentSdkSendInput,
        updates: &Arc<UpdateDispatch>,
        phases: Option<&mpsc::UnboundedSender<String>>,
    ) -> Result<Arc<dyn CursorSdkRun>, Value> {
        let started = self.start_sdk_run(input, updates);
        let Some(phases) = phases.cloned() else {
            return started.await;
        };
        let listener: StartupPhaseListener = Arc::new(move |phase| {
            let _ = phases.send(phase.to_owned());
        });
        listening_for_startup_phases(listener, started).await
    }

    /// Cancels the run an earlier process left active. `false` when there is none.
    async fn cancel_abandoned_run(&self) -> Result<bool, CursorAgentSdkRunnerError> {
        // Local stores list runs oldest first, so the active run is on the last page and every
        // page has to be read to reach it.
        let mut active_run: Option<Value> = None;
        let mut cursor: Option<String> = None;
        loop {
            let page = match &self.store_platform {
                None => self.sdk.agent_list_runs(
                    &self.agent_id,
                    RunOptions {
                        cursor,
                        ..self.run_options.clone()
                    },
                ),
                Some(platform) => platform.list_runs(&self.agent_id, cursor),
            }
            .await
            .map_err(|cause| runner_error(&cause, "agent.listRuns"))?;
            let running = page.items.into_iter().rfind(|candidate| {
                candidate.get("status").and_then(Value::as_str) == Some("running")
            });
            active_run = running.or(active_run);
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        let Some(active_run) = active_run else {
            return Ok(false);
        };
        let run_id = active_run
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        self.log
            .write("outgoing", json!({ "type": "run.cancel", "runId": run_id }))
            .await;
        match &self.store_platform {
            None => self.sdk.agent_cancel_run(run_id, self.run_options.clone()),
            Some(platform) => platform.cancel_run(run_id),
        }
        .await
        .map_err(|cause| runner_error(&cause, "agent.cancelRun"))?;
        Ok(true)
    }

    /// `send`.
    pub async fn send(
        &self,
        input: &CursorAgentSdkSendInput,
        callbacks: CursorAgentSdkSendCallbacks,
    ) -> Result<CursorAgentSdkRun, CursorAgentSdkRunnerError> {
        let resuming = input.resume == Some(true);
        let options = logged_cursor_send_options(input.options.as_ref());
        let payload = if resuming {
            json!({ "type": "run.resume", "options": options })
        } else {
            json!({ "type": "run.start", "message": input.message, "options": options })
        };
        self.log.write("outgoing", payload).await;

        if let Some(on_background_shell) = callbacks.on_background_shell {
            let delivered = in_order(on_background_shell);
            let listener: BackgroundShellListener = Arc::new(move |event| {
                let _ = delivered.send(event);
            });
            *lock(&self.shell_listener) = Some(Arc::clone(&listener));
            listen_for_background_shells(self.agent_id.clone(), listener);
        }

        let updates = Arc::new(UpdateDispatch {
            log: self.log.clone(),
            on_delta: callbacks.on_delta,
            pending: Mutex::new(Some(Vec::new())),
            chain: AsyncMutex::default(),
        });
        let phases = callbacks.on_startup_phase.map(in_order);
        let method = if resuming { "run.resume" } else { "run.start" };
        let mut started = self.start_run(input, &updates, phases.as_ref()).await;
        let conflict = started.as_ref().err().is_some_and(is_active_run_conflict);
        let recovery = &self.abandoned_run_recovery_available;
        if conflict && recovery.swap(false, Ordering::SeqCst) && self.cancel_abandoned_run().await?
        {
            started = self.start_run(input, &updates, phases.as_ref()).await;
        }
        let run = started.map_err(|cause| runner_error(&cause, method))?;
        recovery.store(false, Ordering::SeqCst);
        let run_id = run.id();
        let agent_id = run.agent_id();
        self.log
            .write(
                "incoming",
                json!({ "type": "run.started", "runId": run_id, "agentId": agent_id }),
            )
            .await;
        updates.ready(run_id.clone()).await;

        Ok(CursorAgentSdkRun {
            run_id,
            agent_id,
            run,
            updates,
            log: self.log.clone(),
            _owned_store: self.owned_store.clone(),
        })
    }

    /// `listMessages`.
    pub async fn list_messages(&self) -> Result<Vec<Value>, CursorAgentSdkRunnerError> {
        self.log
            .write(
                "outgoing",
                json!({ "type": "agent.messages.list", "agentId": self.agent_id }),
            )
            .await;
        let messages = match &self.store_platform {
            None => self
                .sdk
                .agent_messages_list(&self.agent_id, self.run_options.clone()),
            Some(platform) => platform.get_agent_messages(&self.agent_id),
        }
        .await
        .map_err(|cause| runner_error(&cause, "agent.messages.list"))?;
        self.log
            .write(
                "incoming",
                json!({
                    "type": "agent.messages",
                    "agentId": self.agent_id,
                    "messages": messages,
                }),
            )
            .await;
        Ok(messages)
    }

    /// `storeView`.
    async fn store_view(&self) -> Result<Arc<dyn CursorAgentPlatform>, Value> {
        if let Some(platform) = &self.store_platform {
            return Ok(Arc::clone(platform));
        }
        self.sdk
            .create_agent_platform(AgentPlatformOptions {
                workspace_ref: self.run_options.cwd.clone(),
                local_store: self.run_options.store.clone(),
            })
            .await
    }

    async fn load_latest_checkpoint(&self) -> Result<Value, Value> {
        let platform = self.store_view().await?;
        platform.checkpoint_load_latest(&self.agent_id).await
    }

    /// `readContextUsage`.
    pub async fn read_context_usage(
        &self,
    ) -> Result<Option<CursorContextUsage>, CursorAgentSdkRunnerError> {
        let checkpoint = self
            .load_latest_checkpoint()
            .await
            .map_err(|cause| runner_error(&cause, "agent.checkpoint.load"))?;
        Ok(decode_cursor_checkpoint(&checkpoint)
            .map(|checkpoint| checkpoint.token_details)
            // An unset protobuf message reads as zeros; a negative count does not decode.
            .filter(|usage| usage.max_tokens > 0 && usage.used_tokens >= 0)
            .map(|usage| CursorContextUsage {
                used_tokens: usage.used_tokens,
                max_tokens: usage.max_tokens,
            }))
    }

    async fn list_store_runs(
        &self,
        platform: &Arc<dyn CursorAgentPlatform>,
    ) -> Result<Vec<Value>, Value> {
        let mut runs = Vec::new();
        let mut cursor = None;
        loop {
            let page = platform.store_list_runs(&self.agent_id, cursor).await?;
            runs.extend(page.items);
            cursor = page.next_cursor;
            if cursor.is_none() {
                return Ok(runs);
            }
        }
    }

    async fn store_run(&self, run_id: Option<&str>) -> Result<Option<Value>, Value> {
        let platform = self.store_view().await?;
        match run_id {
            Some(run_id) => platform.store_get_run(&self.agent_id, run_id).await,
            // The last of the highest turn numbers.
            None => Ok(self
                .list_store_runs(&platform)
                .await?
                .into_iter()
                .max_by_key(turn_number)),
        }
    }

    /// `runCheckpointed`.
    pub async fn run_checkpointed(
        &self,
        run_id: Option<&str>,
    ) -> Result<bool, CursorAgentSdkRunnerError> {
        let run = self
            .store_run(run_id)
            .await
            .map_err(|cause| runner_error(&cause, "agent.run.get"))?;
        Ok(run.is_some_and(|run| {
            let checkpoint = blob_id(&run, "latestCheckpointRef");
            checkpoint.is_some() && checkpoint != blob_id(&run, "startCheckpointRef")
        }))
    }

    /// `rewindAfterRun`.
    pub async fn rewind_after_run(&self, run_id: &str) -> Result<(), CursorAgentSdkRunnerError> {
        self.log
            .write(
                "outgoing",
                json!({ "type": "agent.rewind", "agentId": self.agent_id, "afterRunId": run_id }),
            )
            .await;
        self.rewind(run_id)
            .await
            .map_err(|cause| runner_error(&cause, "agent.rewind"))
    }

    async fn rewind(&self, run_id: &str) -> Result<(), Value> {
        let agent_id = &self.agent_id;
        let platform = self.store_view().await?;
        let runs = self.list_store_runs(&platform).await?;
        let kept = runs
            .iter()
            .find(|candidate| run_id_of(candidate) == run_id)
            .map(turn_number)
            .ok_or_else(|| js_error(format!("Cursor agent {agent_id} has no run {run_id}.")))?;
        let Some(unwound) = runs
            .iter()
            .filter(|candidate| turn_number(candidate) > kept)
            .min_by_key(|candidate| turn_number(candidate))
        else {
            return Ok(());
        };
        let anchor = blob_id(unwound, "startCheckpointRef").ok_or_else(|| {
            js_error(format!(
                "Cursor run {} has no starting checkpoint.",
                run_id_of(unwound)
            ))
        })?;
        let get_blob = platform
            .checkpoint_get_blob_store(agent_id)
            .await?
            .ok_or_else(|| js_error("Cursor's checkpoint store cannot read blobs."))?;
        let bytes = get_blob(bytes_from_hex(anchor))
            .await?
            .ok_or_else(|| js_error(format!("Cursor checkpoint {anchor} is missing.")))?;
        // Checkpoints are content-addressed, so re-saving the anchor's bytes moves the agent's
        // head back to that exact root, like cursor-agent's latestRootBlobId reset.
        platform.checkpoint_save(agent_id, bytes).await
    }

    /// `close`.
    pub async fn close(&self) -> Result<(), CursorAgentSdkRunnerError> {
        self.log
            .write(
                "outgoing",
                json!({ "type": "agent.close", "agentId": self.agent_id }),
            )
            .await;
        self.stop_listening_for_background_shells();
        let closed = self
            .agent
            .close()
            .map_err(|cause| runner_error(&cause, "agent.close"));
        if let Some(owned) = &self.owned_store {
            owned.dispose().await;
        }
        closed
    }

    fn stop_listening_for_background_shells(&self) {
        let mut listeners = lock(&BACKGROUND_SHELL_LISTENERS);
        let own = lock(&self.shell_listener);
        // A resumed session may already listen for this agent.
        if let (Some(current), Some(own)) = (listeners.get(&self.agent_id), own.as_ref())
            && Arc::ptr_eq(current, own)
        {
            listeners.remove(&self.agent_id);
        }
    }
}

fn turn_number(run: &Value) -> i64 {
    run.get("turnNumber")
        .and_then(Value::as_i64)
        .unwrap_or_default()
}

fn run_id_of(run: &Value) -> &str {
    run.get("runId").and_then(Value::as_str).unwrap_or_default()
}

fn blob_id<'a>(run: &'a Value, reference: &str) -> Option<&'a str> {
    run.get(reference)?.get("blobId")?.as_str()
}

/// `Buffer.from(text, "hex")`: stops at the first pair that is not hex.
fn bytes_from_hex(text: &str) -> Vec<u8> {
    text.as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map_while(|[high, low]| {
            let high = char::from(*high).to_digit(16)?;
            let low = char::from(*low).to_digit(16)?;
            u8::try_from(high * 16 + low).ok()
        })
        .collect()
}

/// The live `CursorAgentSdkRun`.
pub struct CursorAgentSdkRun {
    pub run_id: String,
    pub agent_id: String,
    run: Arc<dyn CursorSdkRun>,
    updates: Arc<UpdateDispatch>,
    log: ProtocolLog,
    /// Keeps a dropped session from releasing the store under a live run.
    _owned_store: Option<Arc<OwnedStore>>,
}

impl CursorAgentSdkRun {
    async fn wait_for_callbacks(&self) -> Result<Value, Value> {
        let result = self.run.wait().await?;
        let chain = self.updates.chain.lock().await;
        chain.failure.clone().map_or(Ok(result), Err)
    }

    /// `wait`.
    pub async fn wait(&self) -> Result<Value, CursorAgentSdkRunnerError> {
        let result = self
            .wait_for_callbacks()
            .await
            .map_err(|cause| runner_error(&cause, "run.wait"))?;
        self.log
            .write(
                "incoming",
                json!({ "type": "run.completed", "result": result }),
            )
            .await;
        Ok(result)
    }

    /// `steer`.
    pub async fn steer(&self, text: &str) -> Result<Value, CursorAgentSdkRunnerError> {
        self.log
            .write(
                "outgoing",
                json!({ "type": "run.steer", "runId": self.run_id, "text": text }),
            )
            .await;
        let outcome = match self.run.steer(text.to_owned()) {
            Some(outcome) => outcome
                .await
                .map_err(|cause| runner_error(&cause, "run.steer"))?,
            None => json!("revert_to_followup"),
        };
        self.log
            .write(
                "incoming",
                json!({ "type": "run.steered", "runId": self.run_id, "outcome": outcome }),
            )
            .await;
        Ok(outcome)
    }

    /// `cancel`.
    pub async fn cancel(&self) -> Result<(), CursorAgentSdkRunnerError> {
        self.log
            .write(
                "outgoing",
                json!({ "type": "run.cancel", "runId": self.run_id }),
            )
            .await;
        match self.run.cancel().await {
            Err(cause) if !is_cursor_cancellation_error(&cause) => {
                Err(runner_error(&cause, "run.cancel"))
            }
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::atomic::AtomicUsize;

    use futures::FutureExt;
    use pretty_assertions::assert_eq;
    use tokio::sync::Notify;

    use super::*;

    const AGENT_ID: &str = "agent-cursor-agent-sdk-test";

    type ListCall = (String, Option<String>, Option<String>);

    /// An in-memory `@cursor/sdk`: the mock of the TS test, plus the platform store and
    /// content-addressed checkpoints its first two cases take from the real package.
    #[derive(Default)]
    struct FakeSdk {
        agent_id: String,
        stored_runs: Mutex<Vec<Value>>,
        operations: Mutex<Vec<String>>,
        list_calls: Mutex<Vec<ListCall>>,
        cancel_calls: Mutex<Vec<(String, Option<String>)>>,
        created: Mutex<Vec<AgentOptions>>,
        create_failures: Mutex<VecDeque<Value>>,
        steers: Mutex<Vec<String>>,
        steer_failures: Mutex<VecDeque<Value>>,
        cancel_failure: Mutex<Option<Value>>,
        without_steer: AtomicBool,
        startup_phase: Mutex<Option<String>>,
        platforms: Mutex<Vec<Option<String>>>,
        head: Mutex<String>,
        blobs: Mutex<HashMap<Vec<u8>, String>>,
    }

    #[derive(Clone)]
    struct Fake(Arc<FakeSdk>);

    fn ok<T: Send + 'static>(value: T) -> SdkFuture<T> {
        async move { Ok(value) }.boxed()
    }

    impl Fake {
        fn agent(&self) -> SdkFuture<Arc<dyn CursorAgent>> {
            ok(Arc::new(self.clone()))
        }
    }

    impl CursorSdkModule for Fake {
        fn agent_create(&self, options: AgentOptions) -> SdkFuture<Arc<dyn CursorAgent>> {
            lock(&self.0.created).push(options);
            let failure = lock(&self.0.create_failures).pop_front();
            match failure {
                Some(failure) => async { Err(failure) }.boxed(),
                None => self.agent(),
            }
        }
        fn agent_resume(
            &self,
            _: Option<String>,
            _: AgentOptions,
        ) -> SdkFuture<Arc<dyn CursorAgent>> {
            self.agent()
        }
        fn agent_list_runs(&self, agent_id: &str, options: RunOptions) -> SdkFuture<RunPage> {
            lock(&self.0.operations).push("agent.listRuns".to_owned());
            // The SDK's opaque cursor pagination with its default page size of 50.
            let offset: usize = options
                .cursor
                .as_ref()
                .map_or(0, |cursor| cursor.parse().unwrap());
            lock(&self.0.list_calls).push((agent_id.to_owned(), options.cwd, options.cursor));
            let runs = lock(&self.0.stored_runs);
            let end = offset + 50;
            ok(RunPage {
                items: runs.iter().skip(offset).take(50).cloned().collect(),
                next_cursor: (end < runs.len()).then(|| end.to_string()),
            })
        }
        fn agent_cancel_run(&self, run_id: &str, options: RunOptions) -> SdkFuture<()> {
            lock(&self.0.operations).push("agent.cancelRun".to_owned());
            lock(&self.0.cancel_calls).push((run_id.to_owned(), options.cwd));
            for run in lock(&self.0.stored_runs).iter_mut() {
                if run["id"] == run_id {
                    run["status"] = json!("cancelled");
                }
            }
            ok(())
        }
        fn agent_messages_list(&self, _: &str, _: RunOptions) -> SdkFuture<Vec<Value>> {
            ok(Vec::new())
        }
        fn create_agent_platform(
            &self,
            options: AgentPlatformOptions,
        ) -> SdkFuture<Arc<dyn CursorAgentPlatform>> {
            lock(&self.0.platforms).push(options.workspace_ref);
            ok(Arc::new(self.clone()))
        }
    }

    impl CursorAgentPlatform for Fake {
        fn prewarm_local_workspace(&self, options: Value) -> SdkFuture<ReleaseFn> {
            lock(&self.0.operations).push(format!("prewarm {options}"));
            let fake = self.clone();
            let release: ReleaseFn = Box::new(move || {
                lock(&fake.0.operations).push("release".to_owned());
                ok(())
            });
            ok(release)
        }
        fn resume_agent(
            &self,
            _: Option<String>,
            _: AgentOptions,
        ) -> SdkFuture<Arc<dyn CursorAgent>> {
            self.agent()
        }
        fn list_runs(&self, _: &str, _: Option<String>) -> SdkFuture<RunPage> {
            ok(RunPage::default())
        }
        fn cancel_run(&self, _: &str) -> SdkFuture<()> {
            ok(())
        }
        fn get_agent_messages(&self, _: &str) -> SdkFuture<Vec<Value>> {
            ok(Vec::new())
        }
        fn store_get_run(&self, _: &str, run_id: &str) -> SdkFuture<Option<Value>> {
            let runs = lock(&self.0.stored_runs);
            ok(runs.iter().find(|run| run["runId"] == run_id).cloned())
        }
        fn store_list_runs(&self, _: &str, _: Option<String>) -> SdkFuture<RunPage> {
            ok(RunPage {
                items: lock(&self.0.stored_runs).clone(),
                next_cursor: None,
            })
        }
        fn checkpoint_load_latest(&self, _: &str) -> SdkFuture<Value> {
            ok(Value::Null)
        }
        fn checkpoint_get_blob_store(&self, _: &str) -> SdkFuture<Option<GetBlobFn>> {
            let fake = self.clone();
            let get_blob: GetBlobFn = Arc::new(move |id| {
                let state = lock(&fake.0.blobs).get(&id).cloned();
                ok(state.map(String::into_bytes))
            });
            ok(Some(get_blob))
        }
        fn checkpoint_save(&self, _: &str, bytes: Vec<u8>) -> SdkFuture<()> {
            *lock(&self.0.head) = String::from_utf8(bytes).unwrap();
            ok(())
        }
    }

    impl CursorAgent for Fake {
        fn agent_id(&self) -> String {
            self.0.agent_id.clone()
        }
        fn summarize(&self) -> SdkFuture<Arc<dyn CursorSdkRun>> {
            ok(Arc::new(self.clone()))
        }
        fn send(
            &self,
            _message: Value,
            _options: Option<Value>,
            on_delta: OnDeltaFn,
        ) -> SdkFuture<Arc<dyn CursorSdkRun>> {
            let fake = self.clone();
            async move {
                tokio::task::yield_now().await;
                let phase = lock(&fake.0.startup_phase).take();
                if let Some(phase) = phase {
                    startup_phase_hook(&phase);
                }
                lock(&fake.0.operations).push("run.start".to_owned());
                let active = lock(&fake.0.stored_runs)
                    .iter()
                    .any(|run| run["status"] == "running");
                if active {
                    return Err(js_error(format!("Agent {AGENT_ID} already has active run")));
                }
                on_delta(json!({ "type": "assistant-message-chunk", "text": "hello" })).await;
                let run: Arc<dyn CursorSdkRun> = Arc::new(fake);
                Ok(run)
            }
            .boxed()
        }
        fn resume(
            &self,
            _: Option<Value>,
            _: OnDeltaFn,
        ) -> Option<SdkFuture<Arc<dyn CursorSdkRun>>> {
            None
        }
        fn close(&self) -> Result<(), Value> {
            Ok(())
        }
    }

    impl CursorSdkRun for Fake {
        fn id(&self) -> String {
            "run-cursor-agent-sdk-test".to_owned()
        }
        fn agent_id(&self) -> String {
            self.0.agent_id.clone()
        }
        fn wait(&self) -> SdkFuture<Value> {
            ok(json!({ "status": "finished", "result": "ok" }))
        }
        fn cancel(&self) -> SdkFuture<()> {
            let failure = lock(&self.0.cancel_failure).clone();
            async move { failure.map_or(Ok(()), Err) }.boxed()
        }
        fn steer(&self, text: String) -> Option<SdkFuture<Value>> {
            if self.0.without_steer.load(Ordering::SeqCst) {
                return None;
            }
            lock(&self.0.steers).push(text);
            let failure = lock(&self.0.steer_failures).pop_front();
            Some(async move { failure.map_or(Ok(json!("complete_delivered")), Err) }.boxed())
        }
    }

    #[derive(Default)]
    struct FakeStore {
        persist_run_events: AtomicBool,
        disposals: AtomicUsize,
        missing: Option<&'static str>,
    }

    impl CursorLocalStore for FakeStore {
        fn has_member(&self, member: &str) -> bool {
            self.missing != Some(member)
        }
        fn set_persist_run_events(&self, persist_run_events: bool) {
            self.persist_run_events
                .store(persist_run_events, Ordering::SeqCst);
        }
        fn dispose(&self) -> SdkFuture<()> {
            self.disposals.fetch_add(1, Ordering::SeqCst);
            ok(())
        }
    }

    fn fake(agent_id: &str) -> Fake {
        Fake(Arc::new(FakeSdk {
            agent_id: agent_id.to_owned(),
            ..FakeSdk::default()
        }))
    }

    type OpenedStores = Arc<Mutex<Vec<String>>>;

    fn loaders(fake: &Fake, stores: Vec<Arc<FakeStore>>) -> (CursorSdkLoaders, OpenedStores) {
        let module = fake.clone();
        let stores = Mutex::new(VecDeque::from(stores));
        let opened = OpenedStores::default();
        let calls = Arc::clone(&opened);
        let loaders = CursorSdkLoaders {
            load: Arc::new(move || Ok(Arc::new(module.clone()))),
            open_sqlite_local_agent_store: Arc::new(move |workspace_ref| {
                lock(&calls).push(workspace_ref);
                let store = lock(&stores).pop_front();
                ok(store.map(|store| store as CursorLocalStoreRef))
            }),
        };
        (loaders, opened)
    }

    fn runner(fake: &Fake) -> CursorAgentSdkRunner {
        layer(loaders(fake, Vec::new()).0, None)
    }

    fn open_input(operation: &str, options: Value) -> CursorAgentSdkOpenInput {
        CursorAgentSdkOpenInput {
            operation: operation.to_owned(),
            agent_id: (operation == "resume").then(|| AGENT_ID.to_owned()),
            store_cwd: None,
            options,
            thread_id: "thread".to_owned(),
            provider_session_id: "provider-session".to_owned(),
        }
    }

    fn message(text: &str) -> CursorAgentSdkSendInput {
        CursorAgentSdkSendInput {
            message: json!(text),
            options: None,
            summarize: None,
            resume: None,
        }
    }

    // The TS case uses the real JsonlLocalAgentStore; the fake holds the same run records.
    #[tokio::test]
    async fn resumes_from_the_original_store_after_the_working_directory_changes() {
        let sdk = fake("agent-moved");
        *lock(&sdk.0.stored_runs) = vec![json!({ "runId": "run-1", "turnNumber": 1 })];
        let input = CursorAgentSdkOpenInput {
            agent_id: Some("agent-moved".to_owned()),
            store_cwd: Some("/w/checkout".to_owned()),
            ..open_input(
                "resume",
                json!({ "apiKey": "synthetic-cursor-key", "local": { "cwd": "/w/worktree" } }),
            )
        };
        let session = runner(&sdk)
            .open(&input, Some(Arc::new(FakeStore::default())))
            .await
            .unwrap();
        assert_eq!(session.agent_id, "agent-moved");
        assert_eq!(
            *lock(&sdk.0.platforms),
            vec![Some("/w/checkout".to_owned())]
        );
        assert_eq!(session.list_messages().await.unwrap(), Vec::<Value>::new());
        assert_eq!(session.read_context_usage().await.unwrap(), None);

        assert!(!session.run_checkpointed(None).await.unwrap());
        lock(&sdk.0.stored_runs)[0]["latestCheckpointRef"] = json!({ "blobId": "checkpoint-1" });
        assert!(session.run_checkpointed(None).await.unwrap());
        // A follow-up run starts from its predecessor's checkpoint.
        lock(&sdk.0.stored_runs).push(json!({
            "runId": "run-2",
            "turnNumber": 2,
            "startCheckpointRef": { "blobId": "checkpoint-1" },
            "latestCheckpointRef": { "blobId": "checkpoint-1" },
        }));
        assert!(!session.run_checkpointed(None).await.unwrap());
        assert!(session.run_checkpointed(Some("run-1")).await.unwrap());
        assert!(!session.run_checkpointed(Some("run-2")).await.unwrap());
        session.close().await.unwrap();
    }

    #[tokio::test]
    async fn rewinds_the_agent_to_the_state_its_first_unwound_run_started_from() {
        let sdk = fake("agent-rewind");
        *lock(&sdk.0.head) = "after third".to_owned();
        lock(&sdk.0.blobs).insert(vec![0xa1], "after first".to_owned());
        lock(&sdk.0.blobs).insert(vec![0xa2], "after second".to_owned());
        *lock(&sdk.0.stored_runs) = vec![
            json!({ "runId": "first", "turnNumber": 1 }),
            json!({ "runId": "third", "turnNumber": 3, "startCheckpointRef": { "blobId": "a2" } }),
            json!({ "runId": "second", "turnNumber": 2, "startCheckpointRef": { "blobId": "a1" } }),
        ];
        let session = runner(&sdk)
            .open(&open_input("resume", json!({})), None)
            .await
            .unwrap();
        session.rewind_after_run("third").await.unwrap();
        assert_eq!(*lock(&sdk.0.head), "after third");
        session.rewind_after_run("first").await.unwrap();
        assert_eq!(*lock(&sdk.0.head), "after first");
        let error = session.rewind_after_run("gone").await.unwrap_err();
        assert_eq!(error.method, "agent.rewind");
        assert_eq!(error.cause, "Cursor agent agent-rewind has no run gone.");
    }

    #[tokio::test]
    async fn constructs_without_loading_and_reports_first_use_load_failures_as_runner_errors() {
        let loads = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&loads);
        let runner = make_cursor_agent_sdk_runner(
            CursorSdkLoaders {
                load: Arc::new(move || {
                    counted.fetch_add(1, Ordering::SeqCst);
                    Err(js_error("missing SDK chunk"))
                }),
                open_sqlite_local_agent_store: Arc::new(|_| {
                    async { Err(js_error("unused SQLite")) }.boxed()
                }),
            },
            Arc::new(|_| None),
        );
        assert_eq!(loads.load(Ordering::SeqCst), 0);
        let opened = runner.open(&open_input("create", json!({})), None).await;
        assert_eq!(
            opened.err().unwrap(),
            CursorAgentSdkRunnerError::new("agent.create", "missing SDK chunk")
        );
        assert_eq!(loads.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn retries_a_resumed_send_after_cancelling_its_abandoned_local_run() {
        let sdk = fake(AGENT_ID);
        let mut runs: Vec<Value> = (0..50)
            .map(|index| {
                let status = if index == 0 { "cancelled" } else { "finished" };
                json!({ "id": format!("run-terminal-{index}"), "status": status })
            })
            .collect();
        runs.push(json!({ "id": "run-stale", "status": "running" }));
        *lock(&sdk.0.stored_runs) = runs;
        let options =
            json!({ "model": { "id": "default" }, "mode": "agent", "local": { "cwd": "/w" } });
        let session = runner(&sdk)
            .open(&open_input("resume", options), None)
            .await
            .unwrap();
        assert!(lock(&sdk.0.operations).is_empty());
        let run = session
            .send(&message("continue"), CursorAgentSdkSendCallbacks::default())
            .await
            .unwrap();
        run.wait().await.unwrap();
        assert_eq!(
            *lock(&sdk.0.operations),
            vec![
                "run.start",
                "agent.listRuns",
                "agent.listRuns",
                "agent.cancelRun",
                "run.start",
            ]
        );
        let cwd = Some("/w".to_owned());
        assert_eq!(
            *lock(&sdk.0.list_calls),
            vec![
                (AGENT_ID.to_owned(), cwd.clone(), None),
                (AGENT_ID.to_owned(), cwd.clone(), Some("50".to_owned())),
            ]
        );
        assert_eq!(
            *lock(&sdk.0.cancel_calls),
            vec![("run-stale".to_owned(), cwd)]
        );
    }

    #[tokio::test]
    async fn reports_the_sdks_startup_phases_only_to_the_send_that_is_starting() {
        let sdk = fake(AGENT_ID);
        *lock(&sdk.0.startup_phase) = Some("plugins".to_owned());
        let session = runner(&sdk)
            .open(&open_input("create", json!({})), None)
            .await
            .unwrap();
        let phases = Arc::new(Mutex::new(Vec::new()));
        let reported = Arc::new(Notify::new());
        let (seen, notify) = (Arc::clone(&phases), Arc::clone(&reported));
        let callbacks = CursorAgentSdkSendCallbacks {
            on_startup_phase: Some(Arc::new(move |phase| {
                lock(&seen).push(phase);
                notify.notify_one();
                async {}.boxed()
            })),
            ..CursorAgentSdkSendCallbacks::default()
        };
        let run = session.send(&message("start"), callbacks).await.unwrap();
        reported.notified().await;
        startup_phase_hook("mcp");
        run.wait().await.unwrap();
        assert_eq!(*lock(&phases), vec!["plugins".to_owned()]);
    }

    type Completer = Arc<Mutex<Option<OnCompleteFn>>>;

    fn start_shell(conversation_id: &str, id: i64) -> (bool, Arc<AtomicUsize>, Completer) {
        let aborts = Arc::new(AtomicUsize::new(0));
        let completer = Completer::default();
        let (counted, listener) = (Arc::clone(&aborts), Arc::clone(&completer));
        let kept = background_shell_hook(CursorBackgroundShell {
            conversation_id: json!(conversation_id),
            command: json!("sleep 60"),
            id: json!(id),
            pid: json!(id + 1),
            abort: Arc::new(move || {
                counted.fetch_add(1, Ordering::SeqCst);
            }),
            on_complete: Box::new(move |complete| *lock(&listener) = Some(complete)),
        });
        (kept, aborts, completer)
    }

    fn complete_shell(completer: &Completer, completion: CursorBackgroundShellCompletion) {
        let complete = lock(completer).take().unwrap();
        complete(completion);
    }

    #[tokio::test]
    async fn keeps_an_agents_background_shells_and_reports_each_start_and_end_in_order() {
        // Its own id: the listeners are process-wide and tests run in parallel.
        let agent_id = "agent-background-shells";
        let session = runner(&fake(agent_id))
            .open(&open_input("create", json!({})), None)
            .await
            .unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let stops = Arc::new(Mutex::new(Vec::new()));
        let reported = Arc::new(Notify::new());
        let (seen, stop_list) = (Arc::clone(&events), Arc::clone(&stops));
        let notify = Arc::clone(&reported);
        let on_background_shell: OnBackgroundShellFn = Arc::new(move |event| {
            match event {
                CursorBackgroundShellEvent::Started {
                    id,
                    pid,
                    command,
                    stop,
                } => {
                    lock(&stop_list).push(stop);
                    lock(&seen).push(json!(["started", id, pid, command]));
                }
                CursorBackgroundShellEvent::Ended {
                    id,
                    pid,
                    command,
                    stopped,
                    exit_code,
                    output_path,
                } => {
                    lock(&seen).push(json!([
                        "ended",
                        id,
                        pid,
                        command,
                        stopped,
                        exit_code,
                        output_path
                    ]));
                    if !stopped {
                        notify.notify_one();
                    }
                }
            }
            async {}.boxed()
        });
        let callbacks = CursorAgentSdkSendCallbacks {
            on_background_shell: Some(on_background_shell),
            ..CursorAgentSdkSendCallbacks::default()
        };
        let run = session.send(&message("watch it"), callbacks).await.unwrap();
        run.wait().await.unwrap();

        let (killed_kept, killed_aborts, killed) = start_shell(agent_id, 10);
        let (finished_kept, _, finished) = start_shell(agent_id, 20);
        let (foreign_kept, _, _) = start_shell("agent-someone-else", 30);
        complete_shell(
            &killed,
            CursorBackgroundShellCompletion {
                aborted: json!(true),
                ..CursorBackgroundShellCompletion::default()
            },
        );
        complete_shell(
            &finished,
            CursorBackgroundShellCompletion {
                code: json!(3),
                aborted: json!(false),
                output_path: json!("/terminals/20.txt"),
            },
        );
        reported.notified().await;
        let stop = Arc::clone(&lock(&stops)[0]);
        stop();

        assert_eq!(
            [killed_kept, finished_kept, foreign_kept],
            [true, true, false]
        );
        assert_eq!(killed_aborts.load(Ordering::SeqCst), 1);
        assert_eq!(
            *lock(&events),
            vec![
                json!(["started", "10", 11, "sleep 60"]),
                json!(["started", "20", 21, "sleep 60"]),
                json!(["ended", "10", 11, "sleep 60", true, null, null]),
                json!(["ended", "20", 21, "sleep 60", false, 3, "/terminals/20.txt"]),
            ]
        );
        session.close().await.unwrap();
        assert!(!start_shell(agent_id, 40).0);
    }

    #[tokio::test]
    async fn forwards_run_steer_and_reports_a_missing_method_as_a_follow_up() {
        let sdk = fake(AGENT_ID);
        let session = runner(&sdk)
            .open(&open_input("create", json!({})), None)
            .await
            .unwrap();
        let run = session
            .send(&message("continue"), CursorAgentSdkSendCallbacks::default())
            .await
            .unwrap();
        assert_eq!(run.steer("keep going").await.unwrap(), "complete_delivered");
        assert_eq!(*lock(&sdk.0.steers), vec!["keep going".to_owned()]);
        lock(&sdk.0.steer_failures).push_back(js_error("steer transport failed"));
        assert_eq!(run.steer("again").await.unwrap_err().method, "run.steer");

        sdk.0.without_steer.store(true, Ordering::SeqCst);
        let plain = session
            .send(&message("plain"), CursorAgentSdkSendCallbacks::default())
            .await
            .unwrap();
        assert_eq!(plain.steer("later").await.unwrap(), "revert_to_followup");
    }

    #[tokio::test]
    async fn ref_counts_one_disposable_sqlite_store_with_run_event_persistence_disabled() {
        let sdk = fake(AGENT_ID);
        let store = Arc::new(FakeStore {
            persist_run_events: AtomicBool::new(true),
            ..FakeStore::default()
        });
        let failing = Arc::new(FakeStore::default());
        let (loaders, opened) = loaders(&sdk, vec![Arc::clone(&store), Arc::clone(&failing)]);
        let runner = layer(loaders, None);
        let input = |cwd: &str| open_input("create", json!({ "local": { "cwd": cwd } }));
        let shared = input("/workspace/cursor-store-test");
        let session = runner.open(&shared, None).await.unwrap();
        let peer = runner.open(&shared, None).await.unwrap();
        assert_eq!(
            *lock(&opened),
            vec!["/workspace/cursor-store-test".to_owned()]
        );
        let passed: Vec<CursorLocalStoreRef> = lock(&sdk.0.created)
            .iter()
            .map(|options| options.store.clone().unwrap())
            .collect();
        assert!(Arc::ptr_eq(&passed[0], &passed[1]));
        assert!(!store.persist_run_events.load(Ordering::SeqCst));
        assert_eq!(store.disposals.load(Ordering::SeqCst), 0);

        // Closing one session keeps the shared store alive; a repeated close does not
        // double-release.
        session.close().await.unwrap();
        session.close().await.unwrap();
        assert_eq!(store.disposals.load(Ordering::SeqCst), 0);
        peer.close().await.unwrap();
        assert_eq!(store.disposals.load(Ordering::SeqCst), 1);

        lock(&sdk.0.create_failures).push_back(js_error("boom"));
        let failed = runner
            .open(&input("/workspace/cursor-store-fail"), None)
            .await;
        assert_eq!(failed.err().unwrap().cause, "boom");
        assert_eq!(failing.disposals.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn logs_the_protocol_and_primes_the_sandbox_once() {
        let sdk = fake(AGENT_ID);
        let written = Arc::new(Mutex::new(Vec::new()));
        let events = Arc::clone(&written);
        let runner = layer(
            loaders(&sdk, Vec::new()).0,
            Some(Arc::new(move |event, thread_id| {
                lock(&events).push((event, thread_id));
                async { Err("ignored".to_owned()) }.boxed()
            })),
        );
        let input = open_input(
            "create",
            json!({
                "apiKey": "key",
                "name": "secret name",
                "local": { "sandboxOptions": { "enabled": false } },
            }),
        );
        let session = runner.open(&input, None).await.unwrap();
        runner.open(&input, None).await.unwrap();
        assert_eq!(
            *lock(&sdk.0.operations),
            vec![
                r#"prewarm {"apiKey":"key","local":{"settingSources":[],"sandboxOptions":{"enabled":true}}}"#,
                "release",
            ]
        );
        assert_eq!(
            lock(&written)[0],
            (
                json!({
                    "provider": "cursor",
                    "protocol": "cursor-agent-sdk.local",
                    "kind": "protocol",
                    "providerSessionId": "provider-session",
                    "event": {
                        "direction": "outgoing",
                        "stage": "decoded",
                        "payload": {
                            "type": "agent.open",
                            "operation": "create",
                            "options": { "hasName": true, "local": { "sandboxEnabled": false } },
                        },
                    },
                }),
                "thread".to_owned(),
            )
        );

        // An update that arrives before the run is known is logged with its run id.
        let callbacks = CursorAgentSdkSendCallbacks {
            on_delta: Some(Arc::new(|_| async { Err(js_error("sink")) }.boxed())),
            ..CursorAgentSdkSendCallbacks::default()
        };
        let run = session.send(&message("go"), callbacks).await.unwrap();
        let payloads: Vec<Value> = lock(&written)
            .iter()
            .rev()
            .take(3)
            .map(|(event, _)| event["event"]["payload"].clone())
            .collect();
        assert_eq!(payloads[0]["type"], "interaction.update");
        assert_eq!(payloads[0]["runId"], "run-cursor-agent-sdk-test");
        assert_eq!(payloads[1]["type"], "run.started");
        assert_eq!(payloads[2]["type"], "run.start");
        assert_eq!(
            run.wait().await.unwrap_err(),
            CursorAgentSdkRunnerError::new("run.wait", "sink")
        );

        *lock(&sdk.0.cancel_failure) = Some(json!({ "cause": { "name": "AbortError" } }));
        run.cancel().await.unwrap();
        *lock(&sdk.0.cancel_failure) = Some(js_error("offline"));
        assert_eq!(run.cancel().await.unwrap_err().method, "run.cancel");
        let resumed = CursorAgentSdkSendInput {
            resume: Some(true),
            ..message("")
        };
        let resumed = session
            .send(&resumed, CursorAgentSdkSendCallbacks::default())
            .await;
        assert_eq!(
            resumed.err().unwrap(),
            CursorAgentSdkRunnerError::new("run.resume", "This Cursor SDK agent cannot resume.")
        );
    }

    #[test]
    fn logged_send_options_hide_their_values() {
        assert_eq!(logged_cursor_send_options(None), json!({}));
        assert_eq!(
            logged_cursor_send_options(Some(&json!({
                "mode": "agent",
                "mcpServers": { "b": { "headers": "secret" }, "a": {} },
                "local": { "force": true, "customTools": {} },
                "idempotencyKey": "k",
            }))),
            json!({
                "mode": "agent",
                "hasMcpServers": true,
                "mcpServerNames": ["a", "b"],
                "local": { "force": true, "hasCustomTools": true },
                "idempotencyKey": "k",
            })
        );
    }

    #[test]
    fn a_store_missing_a_member_is_not_disposable() {
        assert!(is_disposable_cursor_local_store(&FakeStore::default()));
        assert!(!is_disposable_cursor_local_store(&FakeStore {
            missing: Some("runEvents"),
            ..FakeStore::default()
        }));
    }
}

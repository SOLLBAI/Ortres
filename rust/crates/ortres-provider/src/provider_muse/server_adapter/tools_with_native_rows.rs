#![allow(dead_code)]

//! Port of `packages/provider-muse/src/server/adapter.ts` lines 307–789 (part 2): the adapter, the
//! session state every part shares, its event sink, and the helpers that publish turn items.
//!
//! The TS closures become methods of [`MuseSession`]. Its mutable variables live in
//! [`MuseSessionState`] behind a plain mutex that is never held across an await, so the methods
//! that take `&mut MuseSessionState` are atomic, as synchronous TS is. `event_permit` still
//! serializes the few event steps that do await.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::StreamExt;
use futures::future::BoxFuture;
use ortres_shared::agent_scope::AgentScopeShape;
use ortres_shared::orchestration_timing::format_duration;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::{OnceCell, mpsc};
use tokio::task::AbortHandle;

use super::launch_host::MuseScopeUnit;
use super::muse_schema::{MuseSchema, decode_muse};
use super::snapshot::MuseSessionRuntime;
use super::{
    ActiveTurn, ChildContext, MUSE_PROVIDER, MUSE_PROVIDER_CAPABILITIES_V2, MuseAdapterV2Options,
    MuseCommandOptions, MuseHost, MuseRequestResponse, MuseRetryRow, MuseRpcError, PendingRequest,
    background_task_id, native_ref,
};
use crate::adapter_event::{
    AppThreadCreated, MessageUpdated, NodeUpdated, OrchestrationV2ProviderFailureClass,
    ProviderAdapterV2Event, ProviderSessionUpdated, ProviderThreadUpdated, ProviderTurnUpdated,
    RuntimeRequestUpdated, SubagentUpdated, TurnItemUpdated,
};
use crate::claude_result_failure::iso_from_epoch_ms;
use crate::provider_adapter_error::ProviderAdapterV2Error;
use crate::provider_adapter_input::{ProviderAdapterV2OpenSessionInput, ProviderInteractionMode};
use crate::provider_core::selection_transition::turn_scoped_selection_transition;
use crate::provider_core::server_provider_adapter::{
    OrchestrationV2ProviderCapabilities, ProviderAdapterV2, ProviderAdapterV2EventStream,
    ProviderAdapterV2SessionRuntime, ProviderSelectionTransitionInput,
    ProviderSelectionTransitionPlan,
};
use crate::provider_core::server_subagent_projection::{
    ConversationRole, MakeSubagentChildThreadInput, MakeSubagentConversationArtifactsInput,
    SubagentThreadTitleInput, make_subagent_child_thread, make_subagent_conversation_artifacts,
    subagent_thread_title,
};
use crate::provider_failure::{
    ProviderRetryTurnItemInput, RetryTurnItemStatus, encode_uri_component,
    make_provider_retry_turn_item, turn_item_from_provider_item,
};
use crate::provider_failure_text::{ProviderFailureInput, make_provider_failure};
use crate::provider_muse::server_usage_limits::MuseSubscriptionUsage;
use crate::provider_options::ModelSelection;
use crate::server_item_presentation::muse_item_status;
use crate::server_mcp_provider_sessions::McpProviderSessions;
use crate::server_notification::BackgroundWorkReport;
use crate::server_sdk::muse_verbatim_path;

/// `MUSE_DEFAULT_MODEL` (`packages/contracts/src/model.ts`).
pub const MUSE_DEFAULT_MODEL: &str = "default";

/// The default of `requestTimeoutMs`.
const REQUEST_TIMEOUT_MS: u64 = 30_000;

/// How long session teardown waits for a scoped host's SDK shutdown.
pub const SDK_CLOSE_TIMEOUT: Duration = Duration::from_secs(13);

/// A `ProviderHost` path lookup.
pub type ResolvePathFn<T> = Arc<dyn Fn(&T) -> Option<String> + Send + Sync>;

/// The parts of `ProviderHost` the adapter reads.
#[derive(Clone)]
pub struct MuseProviderHost {
    pub cwd: String,
    pub base_dir: String,
    pub resolve_attachment_path: ResolvePathFn<Value>,
    pub resolve_extracted_text_path: Option<ResolvePathFn<str>>,
}

/// `NodeFSP.realpath`; `None` when it fails.
pub type MuseRealpathFn = Arc<dyn Fn(String) -> BoxFuture<'static, Option<String>> + Send + Sync>;

/// The services `makeMuseAdapterV2` takes from its context.
#[derive(Clone)]
pub struct MuseAdapterServices {
    pub provider_host: MuseProviderHost,
    pub mcp_sessions: McpProviderSessions,
    pub agent_scope: Arc<dyn AgentScopeShape>,
    /// `HostProcess.Platform`.
    pub platform: String,
    pub realpath: MuseRealpathFn,
    pub sdk_close_timeout: Duration,
    /// `Clock.currentTimeMillis` when a turn ends.
    pub now_ms: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl MuseAdapterServices {
    pub fn new(
        provider_host: MuseProviderHost,
        mcp_sessions: McpProviderSessions,
        agent_scope: Arc<dyn AgentScopeShape>,
    ) -> Self {
        let platform = match std::env::consts::OS {
            "windows" => "win32",
            "macos" => "darwin",
            other => other,
        };
        Self {
            provider_host,
            mcp_sessions,
            agent_scope,
            platform: platform.to_owned(),
            realpath: Arc::new(|path| Box::pin(node_realpath(path))),
            sdk_close_timeout: SDK_CLOSE_TIMEOUT,
            now_ms: Arc::new(now_ms),
        }
    }

    /// `museCanonicalPath`.
    pub async fn canonical_path(&self, path: &str) -> String {
        (self.realpath)(path.to_owned())
            .await
            .unwrap_or_else(|| path.to_owned())
    }

    /// `museWorkspaceRoot`.
    pub async fn workspace_root(&self, path: &str) -> String {
        if self.platform != "win32" {
            return self.canonical_path(path).await;
        }
        let canonical = (self.realpath)(path.to_owned())
            .await
            .unwrap_or_else(|| path.replace('/', "\\"));
        muse_verbatim_path(&canonical)
    }
}

/// Rust canonicalizes to a verbatim path on Windows, which cmd.exe cannot start in; Node does not.
async fn node_realpath(path: String) -> Option<String> {
    let real = tokio::fs::canonicalize(path).await.ok()?;
    let real = real.to_string_lossy();
    Some(if let Some(share) = real.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{share}")
    } else {
        real.strip_prefix(r"\\?\").unwrap_or(&real).to_owned()
    })
}

/// `idAllocator` (`packages/provider-core/src/server/IdAllocator.ts`), the ids this adapter uses.
pub mod id_allocator {
    use super::*;

    fn join_id(prefix: &str, parts: &[&str]) -> String {
        let mut id = prefix.to_owned();
        for part in parts {
            id.push(':');
            id.push_str(&encode_uri_component(part));
        }
        id
    }

    pub fn turn_item(native_item_id: &str) -> String {
        turn_item_from_provider_item(MUSE_PROVIDER, native_item_id)
    }

    pub fn node(native_item_id: &str) -> String {
        join_id(
            "node",
            &["provider", MUSE_PROVIDER, "native-item", native_item_id],
        )
    }

    pub fn message(native_item_id: &str) -> String {
        join_id(
            "message",
            &["provider", MUSE_PROVIDER, "native-item", native_item_id],
        )
    }

    pub fn provider_turn(native_turn_id: &str) -> String {
        join_id(
            "provider-turn",
            &["provider", MUSE_PROVIDER, "native-turn", native_turn_id],
        )
    }

    fn native_thread(prefix: &str, instance_id: &str, native_thread_id: &str) -> String {
        join_id(
            prefix,
            &[
                "provider",
                MUSE_PROVIDER,
                "provider-instance",
                instance_id,
                "native-thread",
                native_thread_id,
            ],
        )
    }

    pub fn provider_thread(instance_id: &str, native_thread_id: &str) -> String {
        native_thread("provider-thread", instance_id, native_thread_id)
    }

    pub fn subagent_thread(instance_id: &str, native_thread_id: &str) -> String {
        let legacy = native_thread("thread", instance_id, native_thread_id);
        let digest: String = Sha256::digest(legacy.as_bytes())
            .iter()
            .take(8)
            .map(|byte| format!("{byte:02x}"))
            .collect();
        format!("thread:subagent:{digest}")
    }

    pub fn approval_node(request_id: &str) -> String {
        join_id("node", &["runtime-request", request_id])
    }

    pub fn approval_turn_item(request_id: &str) -> String {
        join_id("turn-item", &["runtime-request", request_id])
    }

    pub fn allocate_runtime_request(
        provider_turn_id: Option<&str>,
        native_request_id: &str,
    ) -> String {
        let mut parts = vec!["provider", MUSE_PROVIDER];
        if let Some(provider_turn_id) = provider_turn_id {
            parts.extend(["provider-turn", provider_turn_id]);
        }
        let uuid = uuid::Uuid::new_v4().to_string();
        parts.extend(["native-request", native_request_id, &uuid]);
        join_id("runtime-request", &parts)
    }

    pub fn allocate_plan(thread_id: &str, run_id: &str) -> String {
        let uuid = uuid::Uuid::new_v4().to_string();
        join_id(
            "plan",
            &[
                "thread",
                thread_id,
                "provider",
                MUSE_PROVIDER,
                "run",
                run_id,
                &uuid,
            ],
        )
    }
}

pub fn protocol_error(detail: impl Into<String>, payload: Option<Value>) -> ProviderAdapterV2Error {
    ProviderAdapterV2Error::Protocol {
        driver: MUSE_PROVIDER.to_owned(),
        detail: detail.into(),
        reason: None,
        payload: payload.map(Box::new),
        cause: None,
    }
}

/// `decode`.
pub fn decode(schema: &MuseSchema, data: &Value) -> Result<Value, ProviderAdapterV2Error> {
    decode_muse(schema, data)
        .ok_or_else(|| protocol_error("Invalid Muse protocol response", Some(data.clone())))
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as i64)
}

pub fn now_iso() -> String {
    iso_from_epoch_ms(now_ms())
}

pub fn str_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// A string field that JavaScript would treat as truthy.
pub fn non_empty_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    str_field(value, key).filter(|text| !text.is_empty())
}

pub fn id_of(value: &Value) -> &str {
    str_field(value, "id").unwrap_or_default()
}

pub fn native_id_of<'a>(value: &'a Value, reference: &str) -> Option<&'a str> {
    value
        .get(reference)
        .and_then(|reference| str_field(reference, "nativeId"))
}

/// `{ ...base, ...patch }`.
pub fn spread(base: &Value, patch: Value) -> Value {
    let mut merged = base.as_object().cloned().unwrap_or_default();
    if let Value::Object(patch) = patch {
        merged.extend(patch);
    }
    Value::Object(merged)
}

/// `Duration.format`.
fn format_timeout(ms: u64) -> String {
    let parts: Vec<String> = [
        (ms / 86_400_000, "d"),
        (ms / 3_600_000 % 24, "h"),
        (ms / 60_000 % 60, "m"),
        (ms / 1000 % 60, "s"),
        (ms % 1000, "ms"),
    ]
    .into_iter()
    .filter(|(amount, _)| *amount > 0)
    .map(|(amount, unit)| format!("{amount}{unit}"))
    .collect();
    if parts.is_empty() {
        "0".to_owned()
    } else {
        parts.join(" ")
    }
}

/// The message of Effect's `TimeoutError`.
pub fn timeout_message(ms: u64) -> String {
    format!("Operation timed out after '{}'", format_timeout(ms))
}

/// `events`: the session's one event queue.
pub struct MuseEventSink {
    sender: Mutex<Option<EventSender>>,
    receiver: Arc<tokio::sync::Mutex<EventReceiver>>,
}

type EventSender = mpsc::UnboundedSender<Result<ProviderAdapterV2Event, ProviderAdapterV2Error>>;
type EventReceiver =
    mpsc::UnboundedReceiver<Result<ProviderAdapterV2Event, ProviderAdapterV2Error>>;

impl MuseEventSink {
    fn new() -> Self {
        let (sender, receiver) = mpsc::unbounded_channel();
        Self {
            sender: Mutex::new(Some(sender)),
            receiver: Arc::new(tokio::sync::Mutex::new(receiver)),
        }
    }

    fn sender(&self) -> MutexGuard<'_, Option<EventSender>> {
        self.sender.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `emit`. Dropped once the queue ended.
    pub fn emit(&self, event: ProviderAdapterV2Event) {
        if let Some(sender) = self.sender().as_ref() {
            let _ = sender.send(Ok(event));
        }
    }

    /// `Queue.fail`: the stream fails after the events already in it.
    pub fn fail(&self, error: ProviderAdapterV2Error) {
        if let Some(sender) = self.sender().take() {
            let _ = sender.send(Err(error));
        }
    }

    /// `Queue.end` and `Queue.shutdown`.
    pub fn end(&self) {
        self.sender().take();
    }

    /// `Stream.fromQueue`: several streams share the one queue.
    pub fn stream(&self) -> ProviderAdapterV2EventStream {
        futures::stream::unfold(Arc::clone(&self.receiver), |receiver| async move {
            let event = receiver.lock().await.recv().await?;
            Some((event, receiver))
        })
        .boxed()
    }

    pub fn session(&self, provider_session: Value) {
        self.emit(ProviderAdapterV2Event::ProviderSessionUpdated(
            ProviderSessionUpdated {
                driver: MUSE_PROVIDER.to_owned(),
                provider_session,
            },
        ));
    }

    pub fn thread(&self, provider_thread: Value) {
        self.emit(ProviderAdapterV2Event::ProviderThreadUpdated(
            ProviderThreadUpdated {
                driver: MUSE_PROVIDER.to_owned(),
                provider_thread,
                pending_background_work: None,
                session_scoped: None,
                retained_native_turn_ids: None,
            },
        ));
    }

    pub fn turn(&self, thread_id: Option<&str>, provider_turn: Value) {
        self.emit(ProviderAdapterV2Event::ProviderTurnUpdated(
            ProviderTurnUpdated {
                driver: MUSE_PROVIDER.to_owned(),
                thread_id: thread_id.map(str::to_owned),
                provider_turn,
                retained_runtime_request_ids: None,
            },
        ));
    }

    pub fn node(&self, node: Value) {
        self.emit(ProviderAdapterV2Event::NodeUpdated(NodeUpdated {
            driver: MUSE_PROVIDER.to_owned(),
            node,
        }));
    }

    pub fn subagent(&self, subagent: Value) {
        self.emit(ProviderAdapterV2Event::SubagentUpdated(SubagentUpdated {
            driver: MUSE_PROVIDER.to_owned(),
            subagent,
        }));
    }

    pub fn message(&self, message: Value) {
        self.emit(ProviderAdapterV2Event::MessageUpdated(MessageUpdated {
            driver: MUSE_PROVIDER.to_owned(),
            message,
        }));
    }

    pub fn turn_item(&self, turn_item: Value) {
        self.emit(ProviderAdapterV2Event::TurnItemUpdated(TurnItemUpdated {
            driver: MUSE_PROVIDER.to_owned(),
            turn_item,
            session_scoped: None,
        }));
    }

    pub fn runtime_request(&self, thread_id: &str, runtime_request: Value) {
        self.emit(ProviderAdapterV2Event::RuntimeRequestUpdated(
            RuntimeRequestUpdated {
                driver: MUSE_PROVIDER.to_owned(),
                thread_id: Some(thread_id.to_owned()),
                runtime_request,
            },
        ));
    }
}

/// `Inbox`.
pub enum MuseInbox {
    Notification {
        method: String,
        params: Value,
        epoch: u64,
    },
    /// The message of the `Error` the TS sends.
    Failure {
        cause: String,
        epoch: u64,
    },
    Flush {
        turn: TurnKey,
    },
}

/// Names one `ActiveTurn` for the life of the session (object identity in the TS).
pub type TurnKey = u64;

/// A Muse turn that started on its own, held until its continuation or the next turn takes it.
#[derive(Debug, Clone)]
pub struct MuseWake {
    pub id: u64,
    pub native_id: String,
    pub events: Vec<(String, Value)>,
}

/// The mutable variables of `openSession`.
pub struct MuseSessionState {
    pub session: Value,
    pub host: Option<Arc<dyn MuseHost>>,
    pub host_epoch: u64,
    pub closed: bool,
    pub broken: bool,
    /// Only idle host failures can be retried on this runtime.
    pub relaunchable: bool,
    pub native_session_id: Option<String>,
    pub thread: Option<Value>,
    /// The active turn and those that still own a background child.
    pub turns: HashMap<TurnKey, ActiveTurn>,
    pub active: Option<TurnKey>,
    pub last_provider_turn: Option<Value>,
    pub latest_subscription_usage: Option<MuseSubscriptionUsage>,
    /// ISO timestamps.
    pub agent_ended_at: HashMap<String, String>,
    /// In arrival order; an updated request keeps its place.
    pub pending: Vec<PendingRequest>,
    pub seen_terminals: HashSet<String>,
    /// Item id and owning turn, in start order.
    pub observed_children: Vec<(String, TurnKey)>,
    pub children_by_item_id: HashMap<String, ChildContext>,
    pub agent_titles: HashMap<String, String>,
    pub finished_background: Vec<BackgroundWorkReport>,
    pub wake: Option<MuseWake>,
    next_id: u64,
}

impl MuseSessionState {
    fn new(session: Value) -> Self {
        Self {
            session,
            host: None,
            host_epoch: 0,
            closed: false,
            broken: false,
            relaunchable: false,
            native_session_id: None,
            thread: None,
            turns: HashMap::new(),
            active: None,
            last_provider_turn: None,
            latest_subscription_usage: None,
            agent_ended_at: HashMap::new(),
            pending: Vec::new(),
            seen_terminals: HashSet::new(),
            observed_children: Vec::new(),
            children_by_item_id: HashMap::new(),
            agent_titles: HashMap::new(),
            finished_background: Vec::new(),
            wake: None,
            next_id: 0,
        }
    }

    /// Fresh number standing in for a new object's identity.
    pub fn next_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    pub fn active_turn(&self) -> Option<&ActiveTurn> {
        self.turns.get(&self.active?)
    }

    pub fn active_turn_mut(&mut self) -> Option<&mut ActiveTurn> {
        self.turns.get_mut(&self.active?)
    }

    pub fn observed_owner(&self, item_id: &str) -> Option<TurnKey> {
        self.observed_children
            .iter()
            .find(|(id, _)| id == item_id)
            .map(|(_, owner)| *owner)
    }

    /// Adds a turn, forgetting ended ones nothing refers to anymore.
    pub fn insert_turn(&mut self, turn: ActiveTurn) -> TurnKey {
        let key = self.next_id();
        let active = self.active;
        let observed = &self.observed_children;
        self.turns.retain(|key, _| {
            active == Some(*key) || observed.iter().any(|(_, owner)| owner == key)
        });
        self.turns.insert(key, turn);
        key
    }
}

/// A scope finalizer of `openSession`.
pub enum MuseFinalizer {
    /// Settles the session's work and ends its queues.
    Settle,
    ReleaseHost {
        host: Arc<dyn MuseHost>,
        scoped: bool,
    },
    StopScope(Arc<MuseScopeUnit>),
}

/// The session's Effect scope: finalizers run last-added first, then the tasks are stopped.
#[derive(Default)]
pub struct MuseScope {
    pub finalizers: Vec<MuseFinalizer>,
    pub tasks: Vec<AbortHandle>,
    pub closed: bool,
}

/// What the closures of `openSession` share.
pub struct MuseSession {
    pub options: MuseAdapterV2Options,
    pub services: MuseAdapterServices,
    pub input: ProviderAdapterV2OpenSessionInput,
    pub cwd: String,
    pub workspace_root: String,
    pub events: MuseEventSink,
    pub inbox: mpsc::UnboundedSender<MuseInbox>,
    pub commands: tokio::sync::Mutex<()>,
    pub event_permit: tokio::sync::Mutex<()>,
    pub closing: OnceCell<()>,
    state: Mutex<MuseSessionState>,
    scope: Mutex<MuseScope>,
}

/// `makeMuseAdapterV2`'s adapter.
pub struct MuseAdapterV2 {
    options: MuseAdapterV2Options,
    services: MuseAdapterServices,
}

pub fn make_muse_adapter_v2(
    options: MuseAdapterV2Options,
    services: MuseAdapterServices,
) -> MuseAdapterV2 {
    MuseAdapterV2 { options, services }
}

async fn open_session(
    options: MuseAdapterV2Options,
    services: MuseAdapterServices,
    input: ProviderAdapterV2OpenSessionInput,
) -> Result<Arc<MuseSessionRuntime>, ProviderAdapterV2Error> {
    if !options.settings.enabled {
        return Err(protocol_error("Muse Code is disabled", None));
    }
    if input.runtime_policy.interaction_mode == ProviderInteractionMode::Plan {
        return Err(protocol_error(
            "Muse Code does not support dedicated Plan mode",
            None,
        ));
    }
    // Native realpath also corrects filesystem case, which Muse validates.
    let requested_cwd = input
        .runtime_policy
        .cwd
        .clone()
        .unwrap_or_else(|| services.provider_host.cwd.clone());
    let cwd = services.canonical_path(&requested_cwd).await;
    let workspace_root = services.workspace_root(&cwd).await;
    let now = now_iso();
    let session = json!({
        "id": input.provider_session_id,
        "driver": MUSE_PROVIDER,
        "providerInstanceId": options.instance_id,
        "status": "ready",
        "cwd": cwd,
        "model": input.model_selection.model,
        "capabilities": *MUSE_PROVIDER_CAPABILITIES_V2,
        "createdAt": now,
        "updatedAt": now,
        "lastError": null,
    });
    let (inbox, received) = mpsc::unbounded_channel();
    let session = Arc::new(MuseSession {
        options,
        services,
        input,
        cwd,
        workspace_root,
        events: MuseEventSink::new(),
        inbox,
        commands: tokio::sync::Mutex::new(()),
        event_permit: tokio::sync::Mutex::new(()),
        closing: OnceCell::new(),
        state: Mutex::new(MuseSessionState::new(session)),
        scope: Mutex::new(MuseScope::default()),
    });
    // Dropping the runtime closes the session, so an abandoned open cleans up too.
    let runtime = Arc::new(MuseSessionRuntime::new(Arc::clone(&session)));
    session.spawn(Arc::clone(&session).run_inbox(received));
    let launched = session.launch_host().await;
    session.add_finalizer(MuseFinalizer::Settle).await;
    if let Err(error) = launched {
        runtime.close().await;
        return Err(error);
    }
    Ok(runtime)
}

impl MuseAdapterV2 {
    /// `openSession`, with the concrete runtime: `close` is the TS scope's end.
    pub fn open_muse_session(
        &self,
        input: ProviderAdapterV2OpenSessionInput,
    ) -> BoxFuture<'static, Result<Arc<MuseSessionRuntime>, ProviderAdapterV2Error>> {
        Box::pin(open_session(
            self.options.clone(),
            self.services.clone(),
            input,
        ))
    }
}

impl ProviderAdapterV2 for MuseAdapterV2 {
    fn instance_id(&self) -> &str {
        &self.options.instance_id
    }

    fn driver(&self) -> &str {
        MUSE_PROVIDER
    }

    fn get_capabilities(
        &self,
    ) -> BoxFuture<'static, Result<OrchestrationV2ProviderCapabilities, ProviderAdapterV2Error>>
    {
        Box::pin(async { Ok(MUSE_PROVIDER_CAPABILITIES_V2.clone()) })
    }

    fn plan_selection_transition(
        &self,
        _input: ProviderSelectionTransitionInput,
    ) -> BoxFuture<'static, Result<ProviderSelectionTransitionPlan, ProviderAdapterV2Error>> {
        Box::pin(async {
            serde_json::to_value(turn_scoped_selection_transition())
                .map_err(|error| protocol_error(error.to_string(), None))
        })
    }

    fn open_session(
        &self,
        input: ProviderAdapterV2OpenSessionInput,
    ) -> BoxFuture<'static, Result<Arc<dyn ProviderAdapterV2SessionRuntime>, ProviderAdapterV2Error>>
    {
        let opening = self.open_muse_session(input);
        Box::pin(async move {
            let runtime: Arc<dyn ProviderAdapterV2SessionRuntime> = opening.await?;
            Ok(runtime)
        })
    }
}

/// `baseItem`'s result.
#[derive(Debug, Clone)]
pub struct MuseBaseItem {
    pub id: String,
    pub node_id: String,
    pub thread_id: String,
    pub run_id: String,
    pub provider_thread_id: String,
    pub provider_turn_id: String,
    pub native_item_ref: Value,
    pub ordinal: u64,
    pub started_at: String,
    pub updated_at: String,
}

impl MuseBaseItem {
    /// `{ ...base, ...fields }`.
    pub fn turn_item(&self, fields: Value) -> Value {
        let base = json!({
            "id": self.id,
            "nodeId": self.node_id,
            "threadId": self.thread_id,
            "runId": self.run_id,
            "providerThreadId": self.provider_thread_id,
            "providerTurnId": self.provider_turn_id,
            "nativeItemRef": self.native_item_ref,
            "parentItemId": null,
            "ordinal": self.ordinal,
            "startedAt": self.started_at,
            "updatedAt": self.updated_at,
        });
        spread(&base, fields)
    }

    /// The execution node of this item.
    pub fn node(
        &self,
        parent_node_id: &str,
        root_node_id: &str,
        kind: &str,
        status: &str,
        native_item_ref: &Value,
        completed_at: Option<&str>,
    ) -> Value {
        json!({
            "id": self.node_id,
            "threadId": self.thread_id,
            "runId": self.run_id,
            "parentNodeId": parent_node_id,
            "rootNodeId": root_node_id,
            "kind": kind,
            "status": status,
            "countsForRun": false,
            "providerThreadId": self.provider_thread_id,
            "providerTurnId": self.provider_turn_id,
            "nativeItemRef": native_item_ref,
            "runtimeRequestId": null,
            "checkpointScopeId": null,
            "startedAt": self.started_at,
            "completedAt": completed_at,
        })
    }
}

/// Whether an item status is an end state.
pub fn is_settled(status: &str) -> bool {
    status != "running" && status != "pending"
}

/// `itemStatus`.
pub fn item_status(item: &Value) -> &'static str {
    let status = muse_item_status(item);
    if status == "running"
        && str_field(item, "kind") == Some("subagent")
        && str_field(item, "controlStatus") == Some("resultReady")
    {
        "completed"
    } else {
        status
    }
}

impl MuseSession {
    pub fn state(&self) -> MutexGuard<'_, MuseSessionState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn scope(&self) -> MutexGuard<'_, MuseScope> {
        self.scope.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `Effect.forkIn(scope)`.
    pub fn spawn(&self, task: impl Future<Output = ()> + Send + 'static) {
        let mut scope = self.scope();
        if scope.closed {
            return;
        }
        scope.tasks.retain(|task| !task.is_finished());
        scope.tasks.push(tokio::spawn(task).abort_handle());
    }

    /// `resolveModel`.
    pub async fn resolve_model(&self, selection: &ModelSelection) -> Option<String> {
        if selection.model != MUSE_DEFAULT_MODEL {
            return Some(selection.model.clone());
        }
        self.model_catalog()
            .await
            .iter()
            .find(|model| {
                model.get("isDefault").and_then(Value::as_bool) == Some(true)
                    && model.get("isCustom").and_then(Value::as_bool) != Some(true)
            })
            .and_then(|model| str_field(model, "slug"))
            .map(str::to_owned)
    }

    pub async fn model_catalog(&self) -> Vec<Value> {
        match &self.options.model_catalog {
            Some(catalog) => catalog().await,
            None => Vec::new(),
        }
    }

    pub fn request_timeout_ms(&self) -> u64 {
        self.options
            .request_timeout_ms
            .unwrap_or(REQUEST_TIMEOUT_MS)
    }

    /// `request` with `command` true.
    pub async fn command(
        self: &Arc<Self>,
        method: &str,
        params: Value,
        command_id: Option<&str>,
    ) -> Result<Value, ProviderAdapterV2Error> {
        let options = MuseCommandOptions {
            max_attempts: (method != "turn/start").then_some(1),
            command_id: command_id.map(str::to_owned),
        };
        self.request(method, params, Some(options)).await
    }

    /// `request`; a plain request has no command options.
    pub async fn request(
        self: &Arc<Self>,
        method: &str,
        params: Value,
        command: Option<MuseCommandOptions>,
    ) -> Result<Value, ProviderAdapterV2Error> {
        let (host, session_id) = {
            let state = self.state();
            (state.host.clone(), state.native_session_id.clone())
        };
        let Some(host) = host else {
            return Err(protocol_error(format!("Muse {method} failed"), None));
        };
        let base = match session_id {
            Some(session_id) if !session_id.is_empty() => json!({ "sessionId": session_id }),
            _ => json!({}),
        };
        let params = spread(&base, params);
        let answer = match command {
            Some(options) => host.command(method, params, options),
            None => host.request(method, params),
        };
        let timeout_ms = self.request_timeout_ms();
        match tokio::time::timeout(Duration::from_millis(timeout_ms), answer).await {
            Ok(answer) => answer.map_err(|cause| rpc_error(method, &cause)),
            Err(_) => {
                let cause = timeout_message(timeout_ms);
                let _permit = self.event_permit.lock().await;
                self.fail_host(&mut self.state(), &MuseFailure::Message(cause.clone()));
                Err(protocol_error(
                    format!("Muse {method} timed out; its host was closed"),
                    Some(json!(cause)),
                ))
            }
        }
    }

    /// `updateSession`. `lastError` is the thread banner, so it gets the failure item's bounded,
    /// redacted text.
    pub fn update_session(
        &self,
        state: &mut MuseSessionState,
        status: &str,
        last_error: Option<&str>,
    ) {
        let last_error = last_error.map(|message| {
            make_provider_failure(&ProviderFailureInput {
                cause: None,
                message: Some(message),
                code: None,
                class: None,
                retryable: None,
                reset_at: None,
            })
            .message
        });
        state.session = spread(
            &state.session,
            json!({ "status": status, "lastError": last_error, "updatedAt": now_iso() }),
        );
        self.events.session(state.session.clone());
    }

    /// `reportStartupPhase`.
    pub fn report_startup_phase(&self, state: &mut MuseSessionState, phase: Option<&str>) {
        if str_field(&state.session, "startupPhase") == phase {
            return;
        }
        if let Some(session) = state.session.as_object_mut() {
            session.shift_remove("startupPhase");
            if let Some(phase) = phase {
                session.insert("startupPhase".to_owned(), json!(phase));
            }
            session.insert("updatedAt".to_owned(), json!(now_iso()));
        }
        self.events.session(state.session.clone());
    }

    /// `updateThread`.
    pub fn update_thread(&self, state: &mut MuseSessionState, patch: Value) {
        let Some(thread) = &state.thread else {
            return;
        };
        let thread = spread(&spread(thread, patch), json!({ "updatedAt": now_iso() }));
        state.thread = Some(thread.clone());
        self.events.thread(thread);
    }

    /// `itemIdentity`.
    pub fn item_identity(&self, turn: &ActiveTurn, native_id: &str) -> String {
        format!(
            "{}:{}:{}:{native_id}",
            self.options.instance_id,
            id_of(&turn.input.provider_thread),
            turn.native_id
        )
    }

    /// `baseItem`.
    pub fn base_item(&self, turn: &mut ActiveTurn, native_id: &str, time: &str) -> MuseBaseItem {
        let ordinal = match turn.ordinals.get(native_id) {
            Some(ordinal) => *ordinal,
            None => {
                let ordinal = turn.next_ordinal;
                turn.next_ordinal += 1;
                turn.ordinals.insert(native_id.to_owned(), ordinal);
                ordinal
            }
        };
        let started_at = turn
            .started
            .entry(native_id.to_owned())
            .or_insert_with(|| time.to_owned())
            .clone();
        let identity = self.item_identity(turn, native_id);
        MuseBaseItem {
            id: id_allocator::turn_item(&identity),
            node_id: id_allocator::node(&identity),
            thread_id: turn.input.thread_id.clone(),
            run_id: turn.input.run_id.clone(),
            provider_thread_id: id_of(&turn.input.provider_thread).to_owned(),
            provider_turn_id: id_of(&turn.provider_turn).to_owned(),
            native_item_ref: native_ref(native_id),
            ordinal,
            started_at,
            updated_at: time.to_owned(),
        }
    }

    /// `emitRetry`.
    pub fn emit_retry(
        &self,
        turn: &mut ActiveTurn,
        row: &MuseRetryRow,
        status: RetryTurnItemStatus,
    ) {
        let time = now_iso();
        let base = self.base_item(turn, &row.native_id, &time);
        // Clients show only the failure message, so a waiting row carries its delay.
        let message = if status == RetryTurnItemStatus::Running {
            format!(
                "{}. Retrying in {}.",
                row.cause,
                format_duration(row.retry.retry_delay_ms.unwrap_or(0) as f64)
            )
        } else {
            row.cause.clone()
        };
        let failure = make_provider_failure(&ProviderFailureInput {
            cause: None,
            message: Some(&message),
            code: row.code.as_deref(),
            class: Some(OrchestrationV2ProviderFailureClass::ProviderError),
            retryable: Some(true),
            reset_at: None,
        });
        self.events
            .turn_item(make_provider_retry_turn_item(&ProviderRetryTurnItemInput {
                // The shared helper keys one row per turn; a long Muse turn can retry several times.
                id: Some(&base.id),
                driver: MUSE_PROVIDER,
                thread_id: &base.thread_id,
                run_id: Some(&base.run_id),
                node_id: Some(&turn.input.root_node_id),
                provider_thread_id: &base.provider_thread_id,
                provider_turn_id: &base.provider_turn_id,
                item_ordinal: base.ordinal,
                failure: &failure,
                retry: &row.retry,
                status,
                started_at: &base.started_at,
                updated_at: &time,
            }));
    }

    /// `settleRetries`. Muse sends no recovered event, so model output or the turn's end closes
    /// open retry rows.
    pub fn settle_retries(&self, turn: &mut ActiveTurn, status: RetryTurnItemStatus) {
        for index in 0..turn.retries.len() {
            if !turn.retries[index].running {
                continue;
            }
            turn.retries[index].running = false;
            let row = turn.retries[index].clone();
            self.emit_retry(turn, &row, status);
        }
    }

    /// `childItemIdentity`.
    fn child_item_identity(&self, context: &ChildContext, native_id: &str) -> String {
        format!(
            "{}:child:{}:{native_id}",
            self.options.instance_id, context.child_session_id
        )
    }

    /// `publishChildRoot`.
    fn publish_child_root(&self, context: &mut ChildContext, status: &str, time: &str) {
        context.status = status.to_owned();
        self.events.node(json!({
            "id": context.root_node_id,
            "threadId": context.child_thread_id,
            "runId": null,
            "parentNodeId": null,
            "rootNodeId": context.root_node_id,
            "kind": "root_turn",
            "status": status,
            "countsForRun": false,
            "providerThreadId": null,
            "providerTurnId": null,
            "nativeItemRef": native_ref(&context.child_session_id),
            "runtimeRequestId": null,
            "checkpointScopeId": null,
            "startedAt": context.app_thread.get("createdAt"),
            "completedAt": is_settled(status).then_some(time),
        }));
    }

    /// `publishChildMessage`: the prompt from the user side, the result from the assistant's.
    fn publish_child_message(
        &self,
        context: &ChildContext,
        role: ConversationRole,
        text: &str,
        time: &str,
    ) {
        let (suffix, ordinal) = match role {
            ConversationRole::User => ("prompt", 1),
            ConversationRole::Assistant => ("result", 2),
        };
        let identity = self.child_item_identity(context, suffix);
        let artifacts =
            make_subagent_conversation_artifacts(&MakeSubagentConversationArtifactsInput {
                message_id: id_allocator::message(&identity),
                sender_thread_id: (role == ConversationRole::User)
                    .then(|| context.parent_thread_id.clone()),
                turn_item_id: id_allocator::turn_item(&identity),
                thread_id: context.child_thread_id.clone(),
                root_node_id: context.root_node_id.clone(),
                provider_thread_id: None,
                provider_turn_id: None,
                native_item_ref: Some(native_ref(&context.child_session_id)),
                role,
                text: text.to_owned(),
                workflow_script: None,
                ordinal,
                now: json!(time),
            });
        self.events.message(artifacts.message);
        self.events.turn_item(artifacts.turn_item);
    }

    /// `ensureChildContext`, for an item without a context yet.
    #[allow(clippy::too_many_arguments)]
    fn ensure_child_context(
        &self,
        turn: &ActiveTurn,
        item: &Value,
        parent_node_id: &str,
        title: &str,
        prompt: &str,
        status: &str,
        time: &str,
    ) -> Option<ChildContext> {
        let child_session_id = non_empty_field(item, "childSessionId")?;
        let child_thread_id =
            id_allocator::subagent_thread(&self.options.instance_id, child_session_id);
        let app_thread = make_subagent_child_thread(&MakeSubagentChildThreadInput {
            parent_thread: turn.input.app_thread.clone(),
            child_thread_id: child_thread_id.clone(),
            parent_node_id: parent_node_id.to_owned(),
            active_provider_thread_id: None,
            provider_instance_id: self.options.instance_id.clone(),
            model_selection: serde_json::to_value(&turn.input.model_selection)
                .unwrap_or(Value::Null),
            title: title.to_owned(),
            now: json!(time),
            created_by: json!("agent"),
            creation_source: json!("provider"),
        });
        let mut context = ChildContext {
            child_session_id: child_session_id.to_owned(),
            child_thread_id,
            app_thread: app_thread.clone(),
            root_node_id: id_allocator::node(&format!(
                "{}:child:{child_session_id}:thread-root",
                self.options.instance_id
            )),
            parent_thread_id: turn.input.thread_id.clone(),
            status: status.to_owned(),
            result: None,
        };
        self.events
            .emit(ProviderAdapterV2Event::AppThreadCreated(AppThreadCreated {
                driver: MUSE_PROVIDER.to_owned(),
                app_thread,
                create_only: None,
            }));
        self.publish_child_root(&mut context, status, time);
        if !prompt.is_empty() {
            self.publish_child_message(&context, ConversationRole::User, prompt, time);
        }
        Some(context)
    }

    /// `publishNativeSubagent`.
    pub fn publish_native_subagent(
        &self,
        state: &mut MuseSessionState,
        key: TurnKey,
        item: &Value,
        base: &MuseBaseItem,
        status: &str,
        time: &str,
    ) {
        let Some(turn) = state.turns.get(&key) else {
            return;
        };
        let item_id = str_field(item, "itemId").unwrap_or_default();
        let prompt = str_field(item, "objective")
            .or_else(|| str_field(item, "fallbackText"))
            .unwrap_or_default();
        let settled = is_settled(status);
        let end_key = format!("subagent:{item_id}");
        let completed_at = if settled {
            Some(
                state
                    .agent_ended_at
                    .entry(end_key.clone())
                    .or_insert_with(|| time.to_owned())
                    .clone(),
            )
        } else {
            state.agent_ended_at.remove(&end_key);
            None
        };
        let ordinal = state.children_by_item_id.len() as i64 + 1;
        let title = state
            .agent_titles
            .entry(end_key)
            .or_insert_with(|| {
                subagent_thread_title(&SubagentThreadTitleInput {
                    parent_title: str_field(&turn.input.app_thread, "title")
                        .unwrap_or_default()
                        .to_owned(),
                    title: str_field(item, "role").map(str::to_owned),
                    prompt: prompt.to_owned(),
                    ordinal,
                })
            })
            .clone();
        let mut context = state.children_by_item_id.remove(item_id).or_else(|| {
            self.ensure_child_context(turn, item, &base.node_id, &title, prompt, status, time)
        });
        let result = item
            .get("result")
            .and_then(|result| str_field(result, "text").or_else(|| str_field(result, "summary")))
            .or_else(|| {
                (status == "failed")
                    .then(|| str_field(item, "failureReason"))
                    .flatten()
            });
        let native_task_ref = native_ref(background_task_id(item));
        let child_thread_id = context
            .as_ref()
            .map(|context| context.child_thread_id.clone());
        let root_node_id = &turn.input.root_node_id;
        self.events.subagent(json!({
            "id": base.node_id,
            "threadId": base.thread_id,
            "runId": base.run_id,
            "parentNodeId": root_node_id,
            "origin": "provider_native",
            "createdBy": "agent",
            "driver": MUSE_PROVIDER,
            "providerInstanceId": self.options.instance_id,
            "providerThreadId": base.provider_thread_id,
            "childThreadId": child_thread_id,
            "nativeTaskRef": native_task_ref,
            "prompt": prompt,
            "title": title,
            "model": null,
            "status": status,
            "result": result,
            "startedAt": base.started_at,
            "completedAt": completed_at,
            "updatedAt": time,
        }));
        self.events.node(base.node(
            root_node_id,
            root_node_id,
            "subagent",
            status,
            &native_task_ref,
            completed_at.as_deref(),
        ));
        self.events.turn_item(base.turn_item(json!({
            "nativeItemRef": native_task_ref,
            "type": "subagent",
            "status": status,
            "title": title,
            "completedAt": completed_at,
            "subagentId": base.node_id,
            "origin": "provider_native",
            "driver": MUSE_PROVIDER,
            "providerInstanceId": self.options.instance_id,
            "childThreadId": child_thread_id,
            "prompt": prompt,
            "result": result,
        })));
        if let Some(context) = &mut context {
            if context.status != status {
                self.publish_child_root(context, status, time);
            }
            if settled
                && let Some(result) = result
                && !result.trim().is_empty()
                && context.result.as_deref() != Some(result)
            {
                context.result = Some(result.to_owned());
                self.publish_child_message(context, ConversationRole::Assistant, result, time);
            }
        }
        if let Some(context) = context {
            state
                .children_by_item_id
                .insert(item_id.to_owned(), context);
        }
    }

    /// Records or clears an entry's answer, unless a later update replaced the entry.
    pub fn set_response(
        &self,
        request_id: &str,
        revision: u64,
        response: Option<MuseRequestResponse>,
    ) {
        if let Some(entry) = self
            .state()
            .pending
            .iter_mut()
            .find(|entry| id_of(&entry.request) == request_id && entry.revision == revision)
        {
            entry.response = response;
        }
    }
}

/// What `failHost` is called with.
#[derive(Debug, Clone)]
pub enum MuseFailure {
    Adapter(ProviderAdapterV2Error),
    /// The message of an `Error`.
    Message(String),
}

fn rpc_error(method: &str, cause: &MuseRpcError) -> ProviderAdapterV2Error {
    let detail = if cause.message.is_empty() {
        format!("Muse {method} failed")
    } else {
        format!("Muse {method} failed: {}", cause.message)
    };
    let mut payload = Map::new();
    payload.insert("message".to_owned(), json!(cause.message));
    if let Some(code) = cause.code {
        payload.insert("code".to_owned(), json!(code));
    }
    if let Some(kind) = &cause.kind {
        payload.insert("kind".to_owned(), json!(kind));
    }
    protocol_error(detail, Some(Value::Object(payload)))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn ids_match_the_id_allocator() {
        assert_eq!(
            id_allocator::node("a:b"),
            "node:provider:muse:native-item:a%3Ab"
        );
        assert_eq!(
            id_allocator::provider_thread("muse_work", "native 1"),
            "provider-thread:provider:muse:provider-instance:muse_work:native-thread:native%201"
        );
        let subagent = id_allocator::subagent_thread("muse_work", "child");
        assert_eq!(subagent.len(), "thread:subagent:".len() + 16);
    }

    #[test]
    fn timeouts_read_like_effect_durations() {
        assert_eq!(timeout_message(30_000), "Operation timed out after '30s'");
        assert_eq!(
            timeout_message(61_500),
            "Operation timed out after '1m 1s 500ms'"
        );
    }

    #[test]
    fn a_scoped_host_gets_thirteen_seconds_to_close() {
        assert_eq!(SDK_CLOSE_TIMEOUT, Duration::from_millis(13_000));
    }
}

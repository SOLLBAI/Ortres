#![allow(dead_code)]
#![allow(
    clippy::result_large_err,
    reason = "the adapter's error type is shared by every provider and carries the TypeScript fields"
)]

//! Port of `packages/provider-opencode/src/server/v2/adapter.ts` lines 1–315 (part 1, #2601): the
//! capabilities, the state every part shares, and the session its closures become methods of.
//!
//! Objects TypeScript compares with `===` are `Arc`s, compared with `Arc::ptr_eq`. Each keeps what
//! changes behind its own short lock. No such lock is held while another is taken or across an
//! `.await`; [`OpenCode2Session::lock`] is what orders whole operations.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::future::BoxFuture;
use ortres_shared::keyed_lock::{self, KeyedLock};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::watch;
use tokio::task::{AbortHandle, JoinHandle};

use crate::adapter_event::{
    OrchestrationV2ProviderFailure, OrchestrationV2ProviderRetry, ProviderAdapterV2Event,
};
use crate::claude_result_failure::iso_from_epoch_ms;
use crate::provider_adapter_error::ProviderAdapterV2Error;
use crate::provider_adapter_input::{
    ProviderAdapterV2OpenSessionInput, ProviderAdapterV2RuntimePolicy,
};
use crate::provider_core::server_id_allocator::IdAllocatorV2;
use crate::provider_core::server_provider_continuation_requests::ProviderContinuationRequests;
use crate::provider_opencode::server_adapter::abort_descendants::{
    OpenCodeEventSink, lock, runtime_error_cause,
};
use crate::provider_opencode::server_adapter::active_open_code_turn::OpenCodeLogWarning;
use crate::provider_opencode::server_adapter::task_session_id::OpenCodeProviderHost;
use crate::provider_opencode::server_open_code_runtime::OpenCodeRuntimeError;
use crate::provider_opencode::server_v2_open_code2_client::{
    ClientErrorCause, HttpClientError, OpenCode2EventError, OpenCode2ImageError,
    OpenCode2StreamEvent, OpenCodeClient, OpenCodeClientError,
};
use crate::provider_opencode::server_v2_open_code2_server::OpenCode2Connection;
use crate::provider_options::ModelSelection;
use crate::server_mcp_provider_sessions::McpProviderSessions;
use crate::server_notification::BackgroundWorkReport;

pub mod claude_usage_limit;
mod mark_before;
pub mod replaying;
pub mod shell;
mod snapshots;
mod state;
pub mod stop_shell;
mod take_reports;
pub mod turn_item;
pub mod wake;
mod window;

pub use crate::provider_opencode::server_adapter::OPENCODE_PROVIDER;

/// `NativeGoal`, without its `null`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeGoal {
    pub objective: String,
    /// `"active"`, `"paused"` or `"complete"`.
    pub status: String,
    pub rounds: i64,
    pub reason: Option<String>,
}

/// `decodeGoal`: `Ok(None)` is OpenCode's `null`, no goal.
pub fn decode_goal(value: &Value) -> Result<Option<NativeGoal>, OpenCode2Failure> {
    if value.is_null() {
        return Ok(None);
    }
    let decode = || {
        let status = value["status"].as_str()?;
        let rounds = value["rounds"].as_f64()?;
        let reason = match value.get("reason") {
            None => None,
            Some(reason) => Some(reason.as_str()?.to_owned()),
        };
        let objective = value["objective"].as_str()?;
        let valid = !objective.is_empty()
            && ["active", "paused", "complete"].contains(&status)
            && rounds.fract() == 0.0
            && (0.0..=9_007_199_254_740_991.0).contains(&rounds);
        valid.then(|| NativeGoal {
            objective: objective.to_owned(),
            status: status.to_owned(),
            rounds: rounds as i64,
            reason,
        })
    };
    decode().map(Some).ok_or(OpenCode2Failure::Schema)
}

/// An item of `NativeTodoList`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct NativeTodo {
    pub content: String,
    pub status: NativeTodoStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NativeTodoStatus {
    Pending,
    InProgress,
    Completed,
    Cancelled,
}

/// `isNativeTodoList`, giving its `todos`.
pub fn native_todo_list(metadata: Option<&Value>) -> Option<Vec<NativeTodo>> {
    Vec::deserialize(metadata?.get("todos")?).ok()
}

/// `OpenCode2ProviderCapabilities`.
pub static OPEN_CODE2_PROVIDER_CAPABILITIES: LazyLock<Value> = LazyLock::new(|| {
    json!({
        "sessions": {
            "supportsMultipleProviderThreadsPerSession": true,
            "supportsModelSwitchInSession": true,
            "supportsProviderSwitchingViaHandoff": true,
            "supportsRuntimeModeSwitchInSession": true,
            "pendingRequestsSurviveRestart": false,
        },
        "threads": {
            "canCreateEmptyThread": true,
            "canReadThreadSnapshot": true,
            "canRollbackThread": true,
            "canForkThread": true,
            "canForkFromTurn": true,
            "canForkFromSubagentThread": false,
            "exposesNativeThreadId": true,
        },
        "turns": {
            "exposesNativeTurnId": false,
            "emitsTurnStarted": true,
            "emitsTurnCompleted": true,
            "supportsInterrupt": true,
            "supportsNativeResume": true,
            "supportsActiveSteering": true,
            "supportsSteeringByInterruptRestart": true,
            "supportsQueuedMessages": true,
            "terminalStatusQuality": "strong",
        },
        "streaming": {
            "streamsAssistantText": true,
            "streamsReasoning": true,
            "streamsToolOutput": false,
            "streamsPlanText": false,
            "emitsMessageCompleted": true,
        },
        "tools": {
            "exposesToolItemIds": true,
            "emitsToolStarted": true,
            "emitsToolCompleted": true,
            "emitsToolOutput": true,
            "supportsMcpTools": false,
            "supportsDynamicToolCallbacks": false,
            "supportsBackgroundWait": true,
        },
        "approvals": {
            "supportsCommandApproval": true,
            "supportsFileReadApproval": true,
            "supportsFileChangeApproval": true,
            "supportsApplyPatchApproval": true,
            "approvalsHaveNativeRequestIds": true,
            "approvalCallbacksAreLiveOnly": true,
            "approvalsCanOriginateFromSubagents": true,
        },
        "planning": {
            "emitsPlanUpdated": true,
            "emitsTodoList": true,
            "emitsProposedPlan": false,
            "supportsStructuredQuestions": true,
            "planDeltasHaveItemIds": false,
        },
        "subagents": {
            "supportsSubagents": true,
            "exposesSubagentThreadIds": true,
            "emitsSubagentLifecycle": true,
            "canWaitForSubagents": true,
            "canCloseSubagents": false,
            "canForkSubagentThread": false,
        },
        "context": {
            "acceptsSystemContext": false,
            "acceptsDeveloperContext": false,
            "acceptsSyntheticUserContext": true,
            "canGenerateSummaries": false,
            "canConsumeHandoffSummaries": true,
            "supportsDeltaHandoff": true,
            "supportsFullThreadHandoff": true,
            "maxRecommendedHandoffChars": null,
        },
        "checkpointing": {
            "appCanCheckpointFilesystem": true,
            "supportsNestedCheckpointScopes": true,
            "providerCanRollbackConversation": true,
            "providerRollbackReturnsSnapshot": true,
            "providerCanReadConversationSnapshot": true,
        },
        "identity": {
            "nativeThreadIds": "strong",
            "nativeTurnIds": "weak",
            "nativeItemIds": "strong",
            "nativeRequestIds": "strong",
        },
        "runtimePolicy": { "enforcement": "native" },
    })
});

/// A JavaScript `Map` with string keys: entries keep the place they were first set at.
#[derive(Debug, Clone)]
pub struct OrderedMap<V>(Vec<(String, V)>);

impl<V> Default for OrderedMap<V> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<V> OrderedMap<V> {
    pub fn get(&self, key: &str) -> Option<&V> {
        self.0
            .iter()
            .find(|(known, _)| known == key)
            .map(|(_, value)| value)
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut V> {
        self.0
            .iter_mut()
            .find(|(known, _)| known == key)
            .map(|(_, value)| value)
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    pub fn insert(&mut self, key: impl Into<String>, value: V) {
        let key = key.into();
        match self.get_mut(&key) {
            Some(known) => *known = value,
            None => self.0.push((key, value)),
        }
    }

    pub fn remove(&mut self, key: &str) -> Option<V> {
        let index = self.0.iter().position(|(known, _)| known == key)?;
        Some(self.0.remove(index).1)
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = (&str, &V)> {
        self.0.iter().map(|(key, value)| (key.as_str(), value))
    }

    pub fn keys(&self) -> impl DoubleEndedIterator<Item = &str> {
        self.0.iter().map(|(key, _)| key.as_str())
    }

    pub fn values(&self) -> impl DoubleEndedIterator<Item = &V> {
        self.0.iter().map(|(_, value)| value)
    }

    pub fn values_mut(&mut self) -> impl DoubleEndedIterator<Item = &mut V> {
        self.0.iter_mut().map(|(_, value)| value)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }
}

/// `Tokens`, of a `session.step.ended` event.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct Tokens {
    pub input: f64,
    pub output: f64,
    pub reasoning: f64,
    pub cache: CacheTokens,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct CacheTokens {
    pub read: f64,
    pub write: f64,
}

/// `Permission.Rule`; `effect` is `"allow"`, `"ask"` or `"deny"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    pub action: String,
    pub resource: String,
    pub effect: String,
}

/// `Model.Ref`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelRef {
    #[serde(rename = "providerID")]
    pub provider_id: String,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
}

/// `TurnOwner`.
#[derive(Debug, Clone)]
pub struct TurnOwner {
    pub app_thread: Value,
    pub thread_id: String,
    pub run_id: Option<String>,
    pub run_ordinal: u64,
    pub root_node_id: String,
    pub model_selection: ModelSelection,
    /// `runtimePolicy.cwd`.
    pub cwd: Option<String>,
}

/// `{ name, input }`; `input` is an object.
#[derive(Debug, Clone, PartialEq)]
pub struct Tool {
    pub name: String,
    pub input: Value,
}

/// `OpenBlock["block"]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockRef {
    pub assistant_message_id: String,
    pub ordinal: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockKind {
    Text,
    Reasoning,
}

impl BlockKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Reasoning => "reasoning",
        }
    }
}

/// `OpenBlock`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenBlock {
    pub block: BlockRef,
    pub kind: BlockKind,
    pub started_at: String,
    pub text: String,
}

/// The states a tool, a shell and a compaction can show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkStatus {
    Running,
    Completed,
    Failed,
    Interrupted,
}

impl WorkStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Interrupted => "interrupted",
        }
    }
}

/// `TurnTerminal`.
#[derive(Debug, Clone, PartialEq)]
pub enum TurnTerminal {
    Completed,
    Interrupted,
    Failed(OrchestrationV2ProviderFailure),
}

impl TurnTerminal {
    pub fn status(&self) -> WorkStatus {
        match self {
            Self::Completed => WorkStatus::Completed,
            Self::Interrupted => WorkStatus::Interrupted,
            Self::Failed(_) => WorkStatus::Failed,
        }
    }

    pub fn failure(&self) -> Option<&OrchestrationV2ProviderFailure> {
        match self {
            Self::Failed(failure) => Some(failure),
            Self::Completed | Self::Interrupted => None,
        }
    }
}

/// `ActiveTurn["usage"]`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct TurnUsage {
    pub input: f64,
    pub cached: f64,
    pub cache_write: f64,
    pub output: f64,
    pub reasoning: f64,
}

/// `ActiveTurn["compaction"]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compaction {
    pub native_id: String,
    pub started_at: String,
}

/// `ActiveTurn["retry"]`.
#[derive(Debug, Clone, PartialEq)]
pub struct TurnRetry {
    pub retry: OrchestrationV2ProviderRetry,
    pub failure: OrchestrationV2ProviderFailure,
    pub started_at: String,
}

/// `ActiveTurn`.
pub struct ActiveTurn {
    pub input: TurnOwner,
    /// Scopes child tool IDs, because model-generated IDs can repeat parent IDs.
    pub scope: String,
    pub fields: Mutex<ActiveTurnFields>,
}

/// What changes in an `ActiveTurn`.
pub struct ActiveTurnFields {
    pub provider_turn: Value,
    pub texts: OrderedMap<OpenBlock>,
    /// The last assistant text this turn completed.
    pub answer: Option<String>,
    /// The completed text no tool has followed yet, which ends the turn unless a steer lands.
    pub closing_text: Option<OpenBlock>,
    pub tools: OrderedMap<Tool>,
    pub started_at: HashMap<String, String>,
    pub ordinals: HashMap<String, u64>,
    pub next_ordinal: u64,
    pub usage: TurnUsage,
    /// Steps OpenCode started; a step that ends without tokens leaves the total partial.
    pub started_steps: u64,
    /// A reconnect dropped events, so steps may have ended unseen.
    pub missed_events: bool,
    pub steps: u64,
    /// Each model once, in the order they were first seen.
    pub models: Vec<String>,
    pub last_step: Option<Tokens>,
    /// `Some(None)` is `null`: the session was empty before this turn.
    pub before: Option<Option<String>>,
    pub compaction: Option<Compaction>,
    pub compactions: u64,
    pub todo_plan_id: Option<String>,
    pub retry: Option<TurnRetry>,
    pub interrupted: bool,
    pub unsent: bool,
    /// Each inbox ID once, in the order they were sent.
    pub steers: Vec<String>,
    pub settled_inbox: HashSet<String>,
    /// Reconnects replay finished tools, so each nested `html_render` and `send_to_user` takes its
    /// record only once.
    pub taken_pages: HashSet<String>,
    pub taken_sent_messages: HashMap<String, Option<String>>,
    pub held_end: Option<TurnTerminal>,
    pub awaiting_start: bool,
    pub used_subagents: bool,
}

impl ActiveTurn {
    pub fn fields(&self) -> MutexGuard<'_, ActiveTurnFields> {
        lock(&self.fields)
    }

    /// `turn.providerTurn.id`.
    pub fn provider_turn_id(&self) -> String {
        text_at(&self.fields().provider_turn, "id")
    }
}

/// `OrchestrationV2Subagent["status"]`, the values a call takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallStatus {
    Running,
    Completed,
    Failed,
    Interrupted,
    Cancelled,
}

impl CallStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Interrupted => "interrupted",
            Self::Cancelled => "cancelled",
        }
    }

    /// `isOrchestrationV2WorkActive`.
    pub fn is_active(self) -> bool {
        self == Self::Running
    }
}

impl From<&TurnTerminal> for CallStatus {
    fn from(terminal: &TurnTerminal) -> Self {
        match terminal {
            TurnTerminal::Completed => Self::Completed,
            TurnTerminal::Interrupted => Self::Interrupted,
            TurnTerminal::Failed(_) => Self::Failed,
        }
    }
}

/// `SubagentCall`.
pub struct SubagentCall {
    pub tool_id: String,
    pub native_id: String,
    pub state: Arc<ThreadState>,
    pub turn: Arc<ActiveTurn>,
    pub ordinal: u64,
    pub started_at: String,
    pub fields: Mutex<SubagentCallFields>,
}

/// What changes in a `SubagentCall`.
#[derive(Clone)]
pub struct SubagentCallFields {
    pub prompt: String,
    pub title: Option<String>,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub background: bool,
    /// The child's turn this call prompted or steered; unset until that turn starts.
    pub run: Option<u64>,
    /// That turn's last text once it ended, which OpenCode sends as the run's report.
    pub answer: Option<String>,
    pub child: Option<Arc<ThreadState>>,
    pub status: CallStatus,
    pub result: Option<String>,
    pub completed_at: Option<String>,
}

impl SubagentCall {
    pub fn fields(&self) -> MutexGuard<'_, SubagentCallFields> {
        lock(&self.fields)
    }
}

/// How a held shell launch ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShellEnd {
    pub status: WorkStatus,
    pub exit: Option<i64>,
}

/// `Wake`.
pub struct Wake {
    pub message_id: Option<String>,
    pub reports: Vec<BackgroundWorkReport>,
    pub detail: Option<String>,
    pub after: Option<String>,
    pub first: Option<String>,
    pub fields: Mutex<WakeFields>,
}

/// What changes in a `Wake`.
#[derive(Default)]
pub struct WakeFields {
    pub events: Vec<OpenCode2StreamEvent>,
    pub running: bool,
    pub dropped: bool,
    /// In the order they were created, which is the order they are stopped in.
    pub children: Vec<String>,
    pub awaited: HashSet<String>,
    /// Held shell launches whose end report arrived first; the report already cleared their
    /// status.
    pub ended: HashMap<String, ShellEnd>,
}

impl Wake {
    pub fn fields(&self) -> MutexGuard<'_, WakeFields> {
        lock(&self.fields)
    }
}

/// An image job's native status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageJobStatus {
    Running,
    Completed,
    Error,
    Cancelled,
}

/// An entry of `ThreadState["imageJobs"]`.
#[derive(Clone)]
pub struct ImageJob {
    pub turn: Arc<ActiveTurn>,
    pub tool_id: String,
    pub tool: Tool,
    pub previewed: bool,
    pub path: String,
    pub model: String,
    pub status: ImageJobStatus,
}

/// `ThreadState["subagent"]`.
#[derive(Clone)]
pub struct ThreadSubagent {
    pub call: Arc<SubagentCall>,
    pub app_thread: Value,
    pub turns: u64,
    pub prompt: Option<String>,
    pub queued: Option<String>,
}

/// An entry of `ThreadState["reports"]`.
#[derive(Debug, Clone)]
pub struct DeliveredReport {
    pub inbox_id: String,
    pub child_id: String,
    pub report: BackgroundWorkReport,
    pub text: String,
}

/// An entry of `ThreadState["externalPrompts"]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalPrompt {
    pub text: String,
    pub leads: bool,
}

/// `ThreadState["mcp"]`. The credential is a secret, so this has no `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct ThreadMcp {
    pub name: String,
    pub directory: String,
    pub credential: String,
}

/// `ThreadState`.
pub struct ThreadState {
    pub session_id: String,
    pub fields: Mutex<ThreadFields>,
}

/// What changes in a `ThreadState`.
pub struct ThreadFields {
    pub provider_thread: Value,
    pub published_background_work: Option<bool>,
    pub session_scoped_background: bool,
    pub image_jobs: OrderedMap<ImageJob>,
    pub goal_revision: u64,
    pub goal_fresh: bool,
    pub goal_refreshing: bool,
    pub active: Option<Arc<ActiveTurn>>,
    pub model: Option<ModelRef>,
    /// Locally ended but possibly live; consume its next execution end without settling a new turn.
    pub unsettled: bool,
    /// A late first start belongs to the failed prompt; only a subsequent start proves a lost end.
    pub unsettled_started: bool,
    /// Execution starts seen; lets a check that awaited OpenCode notice a run that began meanwhile.
    pub starts: u64,
    pub directory: String,
    pub agent: String,
    pub title: Option<String>,
    pub rules: Option<Vec<Rule>>,
    pub policy: ProviderAdapterV2RuntimePolicy,
    pub grants: Vec<Rule>,
    pub calls: OrderedMap<Arc<SubagentCall>>,
    pub subagent: Option<ThreadSubagent>,
    pub wakes: Vec<Arc<Wake>>,
    pub reports: OrderedMap<DeliveredReport>,
    pub stopped_children: HashSet<String>,
    /// Each inbox ID once, in the order they were stranded.
    pub stranded_steers: Vec<String>,
    /// Prompts other clients queued while no T3 turn ran, shown once delivered; `leads` the next
    /// wake if no report preceded it.
    pub external_prompts: OrderedMap<ExternalPrompt>,
    pub mcp: Option<ThreadMcp>,
    pub instructions: Option<String>,
}

impl ThreadState {
    pub fn fields(&self) -> MutexGuard<'_, ThreadFields> {
        lock(&self.fields)
    }

    /// `state.active`.
    pub fn active(&self) -> Option<Arc<ActiveTurn>> {
        self.fields().active.clone()
    }

    /// `state.active === turn`.
    pub fn is_active(&self, turn: &Arc<ActiveTurn>) -> bool {
        self.active()
            .is_some_and(|active| Arc::ptr_eq(&active, turn))
    }

    /// `state.subagent?.call.state`.
    pub fn parent(&self) -> Option<Arc<ThreadState>> {
        let fields = self.fields();
        Some(Arc::clone(&fields.subagent.as_ref()?.call.state))
    }

    /// `state.providerThread.id`.
    pub fn provider_thread_id(&self) -> String {
        text_at(&self.fields().provider_thread, "id")
    }

    /// `state.providerThread.appThreadId`.
    pub fn app_thread_id(&self) -> Option<String> {
        let fields = self.fields();
        fields.provider_thread["appThreadId"]
            .as_str()
            .map(str::to_owned)
    }

    pub fn has_active_goal(&self) -> bool {
        self.fields().provider_thread["goal"]["status"] == "active"
    }
}

/// `PendingRequest["native"]`.
#[derive(Debug, Clone, PartialEq)]
pub enum PendingNative {
    Permission {
        id: String,
        action: String,
        resources: Vec<String>,
        save: Vec<String>,
    },
    Form {
        id: String,
        form: Value,
    },
}

impl PendingNative {
    pub fn id(&self) -> &str {
        match self {
            Self::Permission { id, .. } | Self::Form { id, .. } => id,
        }
    }
}

/// `PendingRequest`.
pub struct PendingRequest {
    pub request: Value,
    pub item: Value,
    pub node: Value,
    pub state: Arc<ThreadState>,
    pub turn: Arc<ActiveTurn>,
    pub session_id: String,
    pub answering: AtomicBool,
    pub native: PendingNative,
}

/// The turn and tool call that launched a shell.
#[derive(Clone)]
pub struct ShellLaunch {
    pub turn: Arc<ActiveTurn>,
    pub tool_id: String,
    pub tool: Tool,
}

/// An entry of `shells`.
pub struct TrackedShell {
    pub state: Arc<ThreadState>,
    /// `None` for a shell recovered without its turn.
    pub launch: Option<ShellLaunch>,
    pub command: String,
    pub recovered_run_id: Option<String>,
    pub fields: Mutex<TrackedShellFields>,
}

/// What changes in an entry of `shells`.
#[derive(Debug, Clone, Default)]
pub struct TrackedShellFields {
    pub running: bool,
    pub awaited: bool,
    pub stopping: bool,
    pub output: String,
    /// In bytes, as OpenCode counts them.
    pub cursor: u64,
    pub started_at: Option<String>,
    pub published: bool,
}

impl TrackedShell {
    pub fn fields(&self) -> MutexGuard<'_, TrackedShellFields> {
        lock(&self.fields)
    }
}

/// What a call of this adapter can fail with before it becomes the adapter's own error.
#[derive(Debug, Clone)]
pub enum OpenCode2Failure {
    Adapter(ProviderAdapterV2Error),
    Client(OpenCodeClientError),
    Http(HttpClientError),
    Events(OpenCode2EventError),
    Image(OpenCode2ImageError),
    Runtime(OpenCodeRuntimeError),
    /// `Schema.SchemaError`, of a value this adapter decodes itself.
    Schema,
    /// `OpenCode2ServerExitedError`.
    ServerExited,
    /// `Cause.TimeoutError`.
    Timeout,
}

macro_rules! failure_from {
    ($($variant:ident: $error:ty),+ $(,)?) => {
        $(impl From<$error> for OpenCode2Failure {
            fn from(error: $error) -> Self {
                Self::$variant(error)
            }
        })+
    };
}

failure_from! {
    Adapter: ProviderAdapterV2Error,
    Client: OpenCodeClientError,
    Http: HttpClientError,
    Events: OpenCode2EventError,
    Image: OpenCode2ImageError,
    Runtime: OpenCodeRuntimeError,
}

impl From<ClientErrorCause> for OpenCode2Failure {
    fn from(error: ClientErrorCause) -> Self {
        match error {
            ClientErrorCause::Http(error) => Self::Http(error),
            ClientErrorCause::Schema(_) => Self::Schema,
        }
    }
}

impl From<tokio::time::error::Elapsed> for OpenCode2Failure {
    fn from(_: tokio::time::error::Elapsed) -> Self {
        Self::Timeout
    }
}

impl OpenCode2Failure {
    /// The error's `_tag`.
    pub fn tag(&self) -> String {
        let tag = match self {
            Self::Adapter(error) => return text_at(&error.to_cause(), "_tag"),
            Self::Client(OpenCodeClientError::Declared { tag, .. }) => tag,
            Self::Client(OpenCodeClientError::Client(_)) => "ClientError",
            Self::Http(_) | Self::Events(OpenCode2EventError::Http(_)) => "HttpClientError",
            Self::Events(OpenCode2EventError::Retry { .. }) => "Retry",
            Self::Events(OpenCode2EventError::EventTooLarge) => "SseError",
            Self::Events(OpenCode2EventError::Silent(_)) => "OpenCode2SilentStreamError",
            Self::Image(_) => "OpenCode2ImageError",
            Self::Runtime(_) => "OpenCodeRuntimeError",
            Self::Schema => "SchemaError",
            Self::ServerExited => "OpenCode2ServerExitedError",
            Self::Timeout => "TimeoutError",
        };
        tag.to_owned()
    }

    /// This failure as the `cause` of another error.
    pub fn to_cause(&self) -> Value {
        let message = match self {
            Self::Adapter(error) => return error.to_cause(),
            Self::Runtime(error) => return runtime_error_cause(error),
            Self::Client(error) => error.to_string(),
            Self::Http(error) => error.to_string(),
            Self::Events(error) => error.to_string(),
            Self::Image(error) => error.to_string(),
            Self::Schema | Self::ServerExited => String::new(),
            Self::Timeout => "Operation timed out".to_owned(),
        };
        json!({ "_tag": self.tag(), "message": message })
    }
}

/// How long the session waits for OpenCode. [`Default`] gives the constants of `adapter.ts`.
#[derive(Debug, Clone, Copy)]
pub struct OpenCode2Timeouts {
    /// `INTERRUPT_TIMEOUT`.
    pub interrupt: Duration,
    /// `SUBSCRIPTION_TIMEOUT` of a reconnect.
    pub subscription: Duration,
    /// `RECONNECT_DELAY`.
    pub reconnect_delay: Duration,
    /// `RECONCILE_TIMEOUT`.
    pub reconcile: Duration,
    /// `RECONNECT_WAIT`.
    pub reconnect_wait: Duration,
    /// `INVENTORY_TIMEOUT`.
    pub inventory: Duration,
    /// `MCP_TOOL_RELOAD_SETTLE`.
    pub mcp_tool_reload_settle: Duration,
    /// `ACTIVE_CHECK_TIMEOUT`.
    pub active_check: Duration,
    /// `REQUEST_REPLY_TIMEOUT`.
    pub request_reply: Duration,
    /// Between two reads of an agent list that is still empty.
    pub agent_list_retry: Duration,
}

/// `fileSystem.stat`: the size of a file.
pub type FileStat = Arc<dyn Fn(PathBuf) -> BoxFuture<'static, std::io::Result<u64>> + Send + Sync>;

/// The `stat` of the local disk.
pub fn file_stat() -> FileStat {
    Arc::new(|path| Box::pin(async move { Ok(tokio::fs::metadata(path).await?.len()) }))
}

/// The services and values `openSession` closes over.
pub struct OpenCode2SessionContext {
    pub instance_id: String,
    pub input: ProviderAdapterV2OpenSessionInput,
    pub connection: OpenCode2Connection,
    pub host: OpenCodeProviderHost,
    pub mcp_sessions: McpProviderSessions,
    pub continuation_requests: ProviderContinuationRequests,
    pub id_allocator: Arc<IdAllocatorV2>,
    pub log_warning: OpenCodeLogWarning,
    pub log_info: OpenCodeLogWarning,
    pub stat: FileStat,
    pub timeouts: OpenCode2Timeouts,
}

/// The maps and variables of `openSession`.
pub struct SessionState {
    /// Replaced when the session reconnects.
    pub connection: OpenCode2Connection,
    /// `session`: the `OrchestrationV2ProviderSession`.
    pub session: Value,
    /// Input limits by directory, then by model slug: project config changes them, and this
    /// runtime serves all threads of the instance.
    pub context_windows: HashMap<String, HashMap<String, u64>>,
    pub model_variants: HashMap<String, HashMap<String, HashSet<String>>>,
    /// The path rules of each agent, by directory.
    pub agent_rules: HashMap<String, HashMap<String, Vec<Rule>>>,
    pub threads: OrderedMap<Arc<ThreadState>>,
    pub child_owners: HashMap<String, Arc<ThreadState>>,
    /// The `data` of `session.created` events, by child session.
    pub announced: OrderedMap<Value>,
    pub strays: OrderedMap<Arc<ThreadState>>,
    pub busy: HashSet<String>,
    pub pending: OrderedMap<Arc<PendingRequest>>,
    pub clearing: HashMap<String, watch::Sender<bool>>,
    pub staged_reverts: HashSet<String>,
    /// `Shell.Info` by shell.
    pub shell_info: OrderedMap<Value>,
    pub shells: OrderedMap<Arc<TrackedShell>>,
    pub replaying: Option<Arc<Wake>>,
    pub stream_failure: Option<String>,
    pub tasks: Vec<AbortHandle>,
    /// The session's scope ended; nothing starts any more.
    pub closed: bool,
}

/// What the closures of `openSession` share.
pub struct OpenCode2Session {
    pub instance_id: String,
    pub input: ProviderAdapterV2OpenSessionInput,
    pub host: OpenCodeProviderHost,
    pub mcp_sessions: McpProviderSessions,
    pub continuation_requests: ProviderContinuationRequests,
    pub id_allocator: Arc<IdAllocatorV2>,
    pub log_warning: OpenCodeLogWarning,
    pub log_info: OpenCodeLogWarning,
    pub stat: FileStat,
    pub timeouts: OpenCode2Timeouts,
    pub events: OpenCodeEventSink,
    /// `lock`: orders native events with the operations that change turns.
    pub lock: tokio::sync::Mutex<()>,
    pub session_gates: KeyedLock<String>,
    /// `reconnected`: replaced with a fresh one by each reconnect.
    pub reconnected: Mutex<watch::Sender<bool>>,
    state: Mutex<SessionState>,
}

impl OpenCode2Session {
    pub fn new(context: OpenCode2SessionContext) -> Arc<Self> {
        let session = context.new_provider_session();
        Arc::new(Self {
            instance_id: context.instance_id,
            input: context.input,
            host: context.host,
            mcp_sessions: context.mcp_sessions,
            continuation_requests: context.continuation_requests,
            id_allocator: context.id_allocator,
            log_warning: context.log_warning,
            log_info: context.log_info,
            stat: context.stat,
            timeouts: context.timeouts,
            events: OpenCodeEventSink::new(OPENCODE_PROVIDER),
            lock: tokio::sync::Mutex::new(()),
            session_gates: keyed_lock::make(),
            reconnected: Mutex::new(watch::Sender::new(false)),
            state: Mutex::new(SessionState {
                connection: context.connection,
                session,
                context_windows: HashMap::new(),
                model_variants: HashMap::new(),
                agent_rules: HashMap::new(),
                threads: OrderedMap::default(),
                child_owners: HashMap::new(),
                announced: OrderedMap::default(),
                strays: OrderedMap::default(),
                busy: HashSet::new(),
                pending: OrderedMap::default(),
                clearing: HashMap::new(),
                staged_reverts: HashSet::new(),
                shell_info: OrderedMap::default(),
                shells: OrderedMap::default(),
                replaying: None,
                stream_failure: None,
                tasks: Vec::new(),
                closed: false,
            }),
        })
    }

    pub fn state(&self) -> MutexGuard<'_, SessionState> {
        lock(&self.state)
    }

    pub fn connection(&self) -> OpenCode2Connection {
        self.state().connection.clone()
    }

    pub fn client(&self) -> OpenCodeClient {
        self.state().connection.api.client.clone()
    }

    pub fn thread(&self, session_id: &str) -> Option<Arc<ThreadState>> {
        self.state().threads.get(session_id).cloned()
    }

    /// `threads.values()`.
    pub fn threads(&self) -> Vec<Arc<ThreadState>> {
        self.state().threads.values().cloned().collect()
    }

    pub fn shell(&self, id: &str) -> Option<Arc<TrackedShell>> {
        self.state().shells.get(id).cloned()
    }

    /// `[...shells]`.
    pub fn shells(&self) -> Vec<(String, Arc<TrackedShell>)> {
        let state = self.state();
        let shells = state.shells.iter();
        shells
            .map(|(id, shell)| (id.to_owned(), Arc::clone(shell)))
            .collect()
    }

    /// `pending.values()`.
    pub fn pending(&self) -> Vec<Arc<PendingRequest>> {
        self.state().pending.values().cloned().collect()
    }

    /// `emit`.
    pub fn emit(&self, event: ProviderAdapterV2Event) {
        self.events.emit(event);
    }

    /// `Effect.forkIn(sessionScope)`; nothing starts once the session closed.
    pub fn spawn<T: Send + 'static>(
        &self,
        task: impl Future<Output = T> + Send + 'static,
    ) -> Option<JoinHandle<T>> {
        let mut state = self.state();
        if state.closed {
            return None;
        }
        state.tasks.retain(|task| !task.is_finished());
        let handle = tokio::spawn(task);
        state.tasks.push(handle.abort_handle());
        Some(handle)
    }

    pub fn log_warning(&self, message: &str, annotations: Value) {
        (self.log_warning)(message, annotations);
    }

    /// A warning with the failure's tag alone: OpenCode's own text can quote a credential.
    pub fn log_failure(&self, message: &str, failure: &OpenCode2Failure) {
        self.log_warning(
            message,
            json!({ "threadId": self.input.thread_id, "errorTag": failure.tag() }),
        );
    }

    /// `Effect.ignore({ log: true })`.
    pub fn log_ignored<T>(&self, message: &str, result: Result<T, OpenCode2Failure>) {
        if let Err(failure) = result {
            self.log_failure(message, &failure);
        }
    }

    /// Ends the session's tasks and unlinks its threads and calls, which hold each other.
    pub fn release(&self) {
        let (tasks, threads) = {
            let mut state = self.state();
            state.closed = true;
            state.shells.clear();
            state.pending.clear();
            state.strays.clear();
            state.child_owners.clear();
            state.replaying = None;
            (
                std::mem::take(&mut state.tasks),
                std::mem::take(&mut state.threads),
            )
        };
        for task in tasks {
            task.abort();
        }
        for thread in threads.values() {
            let unlinked = {
                let mut fields = thread.fields();
                fields.image_jobs.clear();
                (
                    fields.subagent.take(),
                    fields.active.take(),
                    std::mem::take(&mut fields.calls),
                )
            };
            drop(unlinked);
        }
    }
}

/// `Effect.timeout`.
pub async fn within<T, E: Into<OpenCode2Failure>>(
    limit: Duration,
    call: impl Future<Output = Result<T, E>>,
) -> Result<T, OpenCode2Failure> {
    tokio::time::timeout(limit, call).await?.map_err(Into::into)
}

pub fn epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as i64)
}

/// `DateTime.now`, as the ISO text the events carry.
pub fn now_iso() -> String {
    iso_from_epoch_ms(epoch_ms())
}

/// A string field, empty when it is missing.
pub fn text_at(value: &Value, key: &str) -> String {
    value[key].as_str().unwrap_or_default().to_owned()
}

/// A number as JavaScript writes it: without a fraction when it has none.
pub fn js_number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_991.0 {
        json!(value as i64)
    } else {
        json!(value)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod recovery_tests;
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod replay_support;
#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod test_support;
#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod turn_tests;
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod work_tests;

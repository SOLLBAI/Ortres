#![allow(dead_code)]
// `ProviderAdapterV2Error` is part of the adapter contract and is over the limit.
#![allow(clippy::result_large_err)]
//! Port of `apps/server/src/orchestration-v2/ProviderSessionManager.ts`: owns the live provider
//! sessions. It opens them, lets several threads share one, hands their events to runs, and
//! releases them when they are idle, stopped or broken.
//!
//! Sessions, threads, turn items and events are contract JSON, as the event sink takes them. The
//! functions of the TypeScript closure are methods of [`manager::Manager`], split over the files
//! below. `live_sessions.rs` holds the shared state, and `manager.rs` says which lock guards what.

use std::sync::{Arc, LazyLock};

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use ortres_provider::adapter_event::ProviderAdapterV2Event;
use ortres_provider::provider_adapter_input::ProviderAdapterV2RuntimePolicy;
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2SessionRuntime;
use ortres_provider::provider_options::ModelSelection;
use ortres_provider::server_harness_memory_limit::js_number;
use ortres_shared::js_text::js_trim;
use ortres_shared::orchestration_timing::is_orchestration_v2_work_active;
use serde_json::{Value, json};

mod admission;
mod detach;
pub(crate) mod errors;
mod event_pump;
mod event_subscribers;
mod exposed_runtime;
pub(crate) mod fibers;
mod idle_release;
mod inputs;
mod linked_environments;
mod live_sessions;
mod manager;
mod mcp_credentials;
mod open;
mod prompt_suggestions;
mod release_entry;
mod release_records;
mod released_work;
mod remove_live_entry;
mod retry_stalls;
mod thread_attachment;
mod thread_loading;
mod thread_unload;

pub use errors::{
    Cause, ORCHESTRATION_V2_WORKSPACE_MISSING_FAILURE_CODE, ProviderSessionManagerV2Error,
    ProviderWorkspaceMissingError,
};
pub use inputs::{
    HostFileSystem, InferenceCaller, IssueMcpCredentialInput, OpenedSession, PinnedInferenceServer,
    ProviderSessionClock, ProviderSessionEventSink, ProviderSessionFileSystem,
    ProviderSessionHostResources, ProviderSessionInstallationGate,
    ProviderSessionManagerV2Services, ProviderSessionMcpRegistry, ProviderSessionProjects,
    ProviderSessionTeams, ResolvedMcpCredential, RuntimeClock,
};
pub use manager::{ProviderSessionManagerV2, layer_with_options};

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(crate) mod test_fixture;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;

const DEFAULT_IDLE_TIMEOUT_MS: i64 = 2 * 60 * 1000;
/// Without native resume, a released session comes back as a summary of the thread, so it stays a
/// little longer; memory pressure releases it right away.
const NO_NATIVE_RESUME_IDLE_TIMEOUT_MS: i64 = 5 * 60 * 1000;
/// A team member waits between tasks while its manager plans, often past the default. Releasing it
/// made each next task reload the session first (3-18 s each, queued behind other members' loads
/// in a shared agent process). Memory pressure still releases it right away.
const TEAM_MEMBER_IDLE_TIMEOUT_MS: i64 = 20 * 60 * 1000;
/// A started process shows up in the host's free memory only after a few seconds.
const ADMISSION_RESERVATION_HOLD_MS: i64 = 10 * 1000;
/// Waiters recheck host memory this often, since memory frees without a session event.
const ADMISSION_RECHECK_MS: i64 = 15 * 1000;
/// Past this a queued open starts anyway: a busy session waiting on the queued one must not
/// deadlock.
const ADMISSION_MEMORY_MAX_WAIT_MS: i64 = 5 * 60 * 1000;
const HOST_MEMORY_SAMPLE_MS: i64 = 5 * 1000;
/// A session opened or active this recently is about to start its turn, so admission keeps it.
const EVICTION_GRACE_MS: i64 = 60 * 1000;
const DEFAULT_MAX_IDLE_PIN_MS: i64 = 4 * 60 * 60 * 1000;
const RELEASE_SCOPE_CLOSE_TIMEOUT_MS: i64 = 30 * 1000;
/// Past adapters' own 10 s stop fallbacks, so they settle first when the provider answers at all.
pub const PROVIDER_INTERRUPT_TIMEOUT_MS: i64 = 15 * 1000;
const UNLOAD_THREAD_TIMEOUT_MS: i64 = 10 * 1000;
/// `PROVIDER_RETRY_STALL_TIMEOUT`. Providers can announce a retry and never resume. Longer than any
/// adapter's own stall handling.
const PROVIDER_RETRY_STALL_TIMEOUT_MS: i64 = 15 * 60 * 1000;
/// Suggestions outlive their sessions, so keep only the most recently updated threads.
const MAX_PROMPT_SUGGESTIONS: usize = 256;
const WORKING_RUN_STATUSES: [&str; 4] = ["preparing", "starting", "running", "waiting"];

/// Tool calls that only a live provider process can end.
const RELEASED_TOOL_CALL_TYPES: [&str; 2] = ["command_execution", "dynamic_tool"];
const LOST_WORK_ITEM_TYPES: [&str; 3] = ["command_execution", "dynamic_tool", "subagent"];
const LOST_TURN_ITEM_STATUSES: [&str; 3] = ["interrupted", "failed", "cancelled"];
const ACTIVE_TURN_ITEM_STATUSES: [&str; 3] = ["pending", "running", "waiting"];

/// `positiveEnvInt`: operators tune these from the environment; a malformed value keeps the
/// default.
fn positive_env_int(raw: Option<&str>) -> Option<i64> {
    let raw = js_trim(raw?);
    if raw.is_empty() {
        return None;
    }
    let value = js_number(raw)?;
    (value.is_finite() && value > 0.0).then_some(value.floor() as i64)
}

fn env_int(name: &str) -> Option<i64> {
    positive_env_int(std::env::var(name).ok().as_deref())
}

static ENV_IDLE_TIMEOUT_MS: LazyLock<Option<i64>> =
    LazyLock::new(|| env_int("T3_PROVIDER_IDLE_TIMEOUT_MS"));
static ENV_MAX_LIVE_SESSIONS: LazyLock<Option<i64>> =
    LazyLock::new(|| env_int("T3_PROVIDER_MAX_LIVE_SESSIONS"));

/// The input of [`provider_idle_timeout_ms`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ProviderIdleTimeoutInput {
    /// The operator's setting (option or T3_PROVIDER_IDLE_TIMEOUT_MS); it wins when set.
    pub configured_ms: Option<i64>,
    pub supports_native_resume: bool,
    /// The session runs a member of an agent team.
    pub team_member: bool,
}

/// `providerIdleTimeoutMs`: how long an idle provider session stays loaded before it is released.
pub fn provider_idle_timeout_ms(input: ProviderIdleTimeoutInput) -> i64 {
    let base = if input.supports_native_resume {
        DEFAULT_IDLE_TIMEOUT_MS
    } else {
        NO_NATIVE_RESUME_IDLE_TIMEOUT_MS
    };
    let unset = if input.team_member {
        base.max(TEAM_MEMBER_IDLE_TIMEOUT_MS)
    } else {
        base
    };
    input.configured_ms.unwrap_or(unset).max(1)
}

fn busy_turn_prefix(provider_thread_id: &str) -> String {
    format!("{provider_thread_id}#")
}

fn busy_turn_key(provider_thread_id: &str, run_ordinal: u64) -> String {
    format!("{provider_thread_id}#{run_ordinal}")
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OwnBusyTurns {
    provider_thread_ids: Vec<String>,
    through_run_ordinal: u64,
}

fn is_own_busy_turn(turn_key: &str, own: &OwnBusyTurns) -> bool {
    own.provider_thread_ids.iter().any(|id| {
        (turn_key.strip_prefix(&busy_turn_prefix(id)))
            .and_then(|ordinal| ordinal.parse::<u64>().ok())
            .is_some_and(|ordinal| ordinal <= own.through_run_ordinal)
    })
}

/// `delegatedTaskWillWake`: true while a delegated task's result still wakes the thread. Matches
/// `planDelegatedCompletionDelivery`.
pub fn delegated_task_will_wake(thread: &Value, runs: &[Value], subagents: &[Value]) -> bool {
    thread["archivedAt"].is_null()
        && thread["deletedAt"].is_null()
        && subagents.iter().any(|task| {
            let Some(run) = runs.iter().find(|run| run["id"] == task["runId"]) else {
                return false;
            };
            let disposition = &run["delegatedCompletion"]["disposition"];
            let delivery = task["completionDelivery"]["state"].as_str();
            task["origin"] == "app_owned"
                && (task["status"].as_str()).is_some_and(is_orchestration_v2_work_active)
                && (disposition.is_null() || disposition == "open")
                && !matches!(delivery, Some("acknowledged" | "delivered" | "disposed"))
        })
}

/// `ProviderSessionReleaseReason`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderSessionReleaseReason {
    IdleTimeout,
    RuntimeError,
    ManualShutdown,
    ServerShutdown,
}

impl ProviderSessionReleaseReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::IdleTimeout => "idle_timeout",
            Self::RuntimeError => "runtime_error",
            Self::ManualShutdown => "manual_shutdown",
            Self::ServerShutdown => "server_shutdown",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        [
            Self::IdleTimeout,
            Self::RuntimeError,
            Self::ManualShutdown,
            Self::ServerShutdown,
        ]
        .into_iter()
        .find(|reason| reason.as_str() == text)
    }
}

/// `releaseStatusFor`
fn release_status_for(reason: ProviderSessionReleaseReason) -> &'static str {
    match reason {
        ProviderSessionReleaseReason::RuntimeError => "error",
        _ => "stopped",
    }
}

/// `releasedRuntimeRequestStatusFor`
fn released_runtime_request_status_for(reason: ProviderSessionReleaseReason) -> &'static str {
    match reason {
        ProviderSessionReleaseReason::ManualShutdown
        | ProviderSessionReleaseReason::ServerShutdown => "cancelled",
        _ => "expired",
    }
}

/// `sessionScopedArtifactThreadId`: the thread of an event that the session, not a run, owns.
fn session_scoped_artifact_thread_id(event: &ProviderAdapterV2Event) -> Option<&str> {
    let (thread_id, session_owns) = match event {
        ProviderAdapterV2Event::ProviderThreadUpdated(event) => (
            event.provider_thread["appThreadId"].as_str(),
            event.session_scoped == Some(true),
        ),
        ProviderAdapterV2Event::RuntimeRequestUpdated(event) => (
            event.thread_id.as_deref(),
            event.runtime_request["providerTurnId"].is_null(),
        ),
        ProviderAdapterV2Event::NodeUpdated(event) => (
            event.node["threadId"].as_str(),
            event.node["runId"].is_null() && !event.node["runtimeRequestId"].is_null(),
        ),
        ProviderAdapterV2Event::TurnItemUpdated(event) => (
            event.turn_item["threadId"].as_str(),
            match event.turn_item["type"].as_str() {
                Some("command_execution" | "system_notice") => event.session_scoped == Some(true),
                Some("approval_request" | "user_input_request") => {
                    event.turn_item["runId"].is_null()
                }
                _ => false,
            },
        ),
        _ => return None,
    };
    thread_id.filter(|_| session_owns)
}

/// `providerThreadRuntimeKey`
fn provider_thread_runtime_key(provider_thread: &Value) -> String {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    match &provider_thread["nativeThreadRef"] {
        Value::Null => text(&provider_thread["id"]),
        native => format!("{}:{}", text(&native["driver"]), text(&native["nativeId"])),
    }
}

/// `isLoadKeyFor`
fn is_load_key_for(load_key: Option<&str>, provider_thread: &Value) -> bool {
    let Some(load_key) = load_key else {
        return true;
    };
    let loaded: Value = serde_json::from_str(load_key).unwrap_or_default();
    loaded["providerThread"] == provider_thread_runtime_key(provider_thread).as_str()
}

/// `providerThreadLoadKey`. The adapter's `normalizeThreadLoadModelSelection` applies while its
/// session is live.
fn provider_thread_load_key(
    runtime: &live_sessions::SessionRuntime,
    provider_thread: &Value,
    model_selection: Option<&ModelSelection>,
    runtime_policy: Option<&ProviderAdapterV2RuntimePolicy>,
) -> String {
    let model_selection = model_selection.map(|selection| {
        runtime
            .with(|runtime| runtime.normalize_thread_load_model_selection(selection.clone()))
            .flatten()
            .unwrap_or_else(|| selection.clone())
    });
    json!({
        "providerThread": provider_thread_runtime_key(provider_thread),
        "modelSelection": model_selection,
        "runtimePolicy": runtime_policy,
    })
    .to_string()
}

/// `ProviderSessionManagerV2LayerOptions`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ProviderSessionManagerV2LayerOptions {
    pub idle_timeout_ms: Option<i64>,
    pub max_idle_pin_ms: Option<i64>,
    /// Live harness processes allowed at once (a shared process counts once); 0 or unset is no cap.
    pub max_live_sessions: Option<i64>,
    pub configure_mcp: Option<bool>,
    /// The server has no browser for agents, whatever the settings allow. Not in Node.
    pub without_browser: bool,
}

/// An `Effect.Effect<void>` that may run once.
pub type OnWaitingForCapacity = Box<dyn FnOnce() -> BoxFuture<'static, ()> + Send + Sync>;

/// The input of `open`.
pub struct OpenProviderSessionInput {
    pub thread_id: String,
    pub provider_session_id: String,
    pub model_selection: ModelSelection,
    pub runtime_policy: ProviderAdapterV2RuntimePolicy,
    pub resume_from_session: Option<Value>,
    pub initial_native_thread_id: Option<String>,
    pub initial_provider_item_identity_version: Option<u8>,
    /// Runs once if the open has to wait for memory or the process cap before starting a harness.
    pub on_waiting_for_capacity: Option<OnWaitingForCapacity>,
}

/// The input of `release`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseProviderSessionInput {
    pub provider_session_id: String,
    pub reason: ProviderSessionReleaseReason,
    pub detail: Option<String>,
}

/// The input of `detach`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DetachProviderSessionInput {
    pub provider_session_id: String,
    pub thread_id: String,
    pub detail: Option<String>,
    pub revoke_mcp_credential: Option<bool>,
}

/// An `Effect.Effect<boolean>`: asked again when the session changed meanwhile.
pub type KeepIf = Arc<dyn Fn() -> BoxFuture<'static, bool> + Send + Sync>;

/// The input of `releaseUnlessBusy`.
#[derive(Clone)]
pub struct ReleaseUnlessBusyInput {
    pub provider_session_id: String,
    pub own_provider_thread_ids: Vec<String>,
    pub through_run_ordinal: u64,
    /// Keeps the session when it answers true, checked atomically with the removal.
    pub keep_if: Option<KeepIf>,
    pub reason: ProviderSessionReleaseReason,
    pub detail: Option<String>,
}

/// The input of `forgetLoadedProviderThread`.
#[derive(Debug, Clone, PartialEq)]
pub struct ForgetLoadedProviderThreadInput {
    pub provider_session_id: String,
    pub thread_id: String,
    pub provider_thread: Value,
    pub model_selection: ModelSelection,
    pub runtime_policy: ProviderAdapterV2RuntimePolicy,
}

pub type ProviderSessionManagerV2Result<T> = Result<T, ProviderSessionManagerV2Error>;

/// `ProviderSessionManagerV2Shape`. Dropping a returned future interrupts its work. A release that
/// began goes on to its end, and an `open` first undoes what it did.
pub trait ProviderSessionManagerV2Shape: Send + Sync {
    fn shutdown(&self) -> BoxFuture<'static, ()>;
    /// The answered runtime does not keep the session alive: once it is released, its calls fail.
    fn open(
        &self,
        input: OpenProviderSessionInput,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<Arc<dyn ProviderAdapterV2SessionRuntime>>>;
    fn get(
        &self,
        provider_session_id: &str,
    ) -> BoxFuture<
        'static,
        ProviderSessionManagerV2Result<Option<Arc<dyn ProviderAdapterV2SessionRuntime>>>,
    >;
    fn is_live(&self, provider_session_id: &str) -> bool;
    fn close(
        &self,
        provider_session_id: &str,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<()>>;
    fn close_instance(
        &self,
        instance_id: &str,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<()>>;
    fn release(
        &self,
        input: ReleaseProviderSessionInput,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<()>>;
    fn detach(
        &self,
        input: DetachProviderSessionInput,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<()>>;
    /// Releases the session unless, at the moment of removal, a turn is busy on it other than one
    /// of `own_provider_thread_ids` from a run up to `through_run_ordinal`. Checked atomically with
    /// turn starts. Answers whether it was released.
    fn release_unless_busy(
        &self,
        input: ReleaseUnlessBusyInput,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<bool>>;
    /// Other threads with a run or background work on this session's shared process; empty when it
    /// serves one thread.
    fn other_working_threads(
        &self,
        provider_session_id: &str,
        thread_id: &str,
    ) -> BoxFuture<'static, Vec<String>>;
    /// Forgets that the thread has this provider thread loaded, so its next resume reaches the
    /// adapter. Leaves the attachment, idle unload and MCP credential alone, unlike detach.
    fn forget_loaded_provider_thread(&self, input: ForgetLoadedProviderThreadInput);
    /// The thread's latest predicted next prompt, then each replacement; `None` while it has none.
    fn subscribe_prompt_suggestion(&self, thread_id: &str) -> BoxStream<'static, Option<Value>>;
}

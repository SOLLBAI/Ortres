//! `RunExecutionService.ts` lines 340–675: which run a provider event belongs to, the errors, and
//! what `startRootRun` takes.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::Arc;

use futures::future::BoxFuture;
use ortres_provider::adapter_event::ThreadDisposition;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::{
    ProviderAdapterV2RuntimePolicy, ProviderAdapterV2TurnMessage,
};
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2SessionRuntime;
use ortres_provider::provider_options::ModelSelection;
use ortres_shared::orchestration_timing::is_orchestration_v2_work_active;
use ortres_store::control_reads::{ControlReadError, ProjectionStoreV2Error, ReadCause};
use ortres_store::errors::sqlite_error_cause;
use serde_json::{Value, json};

use super::run_baseline_input::RunBaseline;
use super::{
    InheritedBackgroundTurnItemRoute, ProviderEventRouteIdentity, ProviderEventRoutingState,
    RunDomainEvent, UnsettledWork, field, is_background_capable_turn_item_type,
    is_settled_turn_item_status, status,
};
use crate::event_sink::EventSinkWriteError;
use crate::provider_commit_batch::BoxError;
use crate::provider_event_ingestor::ProviderEventIngestorV2Error;
use crate::provider_event_ingestor::normalize::{read_error, text, with, write_error};
use crate::turn_item_position_store::TurnItemPositionStoreError;

/// The events that end tool calls no process can finish any more.
pub(super) fn interrupt_lost_tool_calls(
    run: &Value,
    tool_calls: &[Value],
    completed_at: &str,
    allocate_event_id: &dyn Fn() -> String,
) -> Vec<Value> {
    (tool_calls.iter())
        .map(|tool_call| {
            RunDomainEvent {
                event_type: "turn-item.updated",
                thread_id: field(tool_call, "threadId"),
                run_id: text(tool_call, "runId").or_else(|| text(run, "id")),
                node_id: text(tool_call, "nodeId"),
                driver: None,
                provider_instance_id: &run["providerInstanceId"],
                occurred_at: completed_at,
                payload: with(
                    tool_call.clone(),
                    [
                        ("status", json!("interrupted")),
                        ("completedAt", json!(completed_at)),
                        ("updatedAt", json!(completed_at)),
                    ],
                ),
            }
            .with_id(allocate_event_id())
        })
        .collect()
}

pub(super) fn final_provider_thread_status(disposition: ThreadDisposition) -> &'static str {
    match disposition {
        ThreadDisposition::Broken => "error",
        ThreadDisposition::Reusable => "idle",
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ProviderEventRoutingInput<'a> {
    pub identity: &'a ProviderEventRouteIdentity,
    pub inherited_background_turn_items: &'a [InheritedBackgroundTurnItemRoute],
    pub provider_turn_id: Option<&'a str>,
    pub related_thread_ids: &'a [String],
    pub related_provider_thread_ids: &'a [String],
}

pub fn make_provider_event_routing_state(
    input: ProviderEventRoutingInput<'_>,
) -> ProviderEventRoutingState {
    let identity = input.identity;
    ProviderEventRoutingState {
        owned_thread_ids: std::iter::once(&identity.thread_id)
            .chain(input.related_thread_ids)
            .cloned()
            .collect(),
        root_turn_ended: false,
        workflow_member_parents: HashMap::new(),
        owned_provider_thread_ids: std::iter::once(&identity.provider_thread_id)
            .chain(input.related_provider_thread_ids)
            .cloned()
            .collect(),
        owned_provider_turns: (input.provider_turn_id.iter())
            .map(|id| ((*id).to_owned(), identity.provider_thread_id.clone()))
            .collect(),
        inherited_background_turn_items: (input.inherited_background_turn_items.iter())
            .map(|item| (item.id.clone(), item.run_id.clone()))
            .collect(),
        root_provider_turn_id: input.provider_turn_id.map(str::to_owned),
    }
}

/// Whether the run owns the event, and the routing state from here on.
pub fn route_provider_event<'a>(
    event: &Value,
    input: &ProviderEventRouteIdentity,
    state: &'a ProviderEventRoutingState,
) -> (bool, Cow<'a, ProviderEventRoutingState>) {
    let owns_thread = |id: Option<&str>| id.is_some_and(|id| state.owned_thread_ids.contains(id));
    let owns_child_thread =
        |id: Option<&str>| id != Some(input.thread_id.as_str()) && owns_thread(id);
    let owns_run = |id: Option<&str>| id == Some(input.run_id.as_str());
    // ACP plan ids are session-scoped, so a turn can update a plan an earlier turn of this
    // thread reported. Only an active root turn adopts those rows, never a lingering run.
    let adopts_earlier_plan =
        |id: Option<&str>| id == Some(input.thread_id.as_str()) && !state.root_turn_ended;
    let unchanged = Cow::Borrowed(state);
    let add_provider_thread = |id: &str| {
        if state.owned_provider_thread_ids.contains(id) {
            return Cow::Borrowed(state);
        }
        let mut next = state.clone();
        next.owned_provider_thread_ids.insert(id.to_owned());
        Cow::Owned(next)
    };

    match field(event, "type") {
        "app_thread.created" => {
            let thread_id = text(&event["appThread"], "id");
            if thread_id == Some(input.thread_id.as_str()) {
                return (true, unchanged);
            }
            let lineage = &event["appThread"]["lineage"];
            let parent_thread_id = text(lineage, "parentThreadId");
            let (Some(thread_id), true) = (
                thread_id,
                text(lineage, "relationshipToParent") == Some("subagent")
                    && owns_thread(parent_thread_id),
            ) else {
                return (false, unchanged);
            };
            let member_parent = state.workflow_member_parents.get(thread_id);
            if state.root_turn_ended && member_parent.map(String::as_str) != parent_thread_id {
                return (false, unchanged);
            }
            let mut next = state.clone();
            next.owned_thread_ids.insert(thread_id.to_owned());
            (true, Cow::Owned(next))
        }
        "thread_model_selection.updated" => (
            text(event, "threadId") == Some(input.thread_id.as_str()),
            unchanged,
        ),
        "provider_thread.updated" => {
            let provider_thread = &event["providerThread"];
            let id = field(provider_thread, "id");
            if state.owned_provider_thread_ids.contains(id)
                || owns_thread(text(provider_thread, "appThreadId"))
            {
                (true, add_provider_thread(id))
            } else {
                (false, unchanged)
            }
        }
        "provider_turn.updated" => {
            let provider_turn = &event["providerTurn"];
            let id = field(provider_turn, "id");
            let provider_thread_id = field(provider_turn, "providerThreadId");
            let is_root = text(provider_turn, "runAttemptId") == Some(input.attempt_id.as_str());
            let belongs = is_root
                || (provider_thread_id != input.provider_thread_id
                    && state.owned_provider_thread_ids.contains(provider_thread_id))
                || state.owned_provider_turns.contains_key(id)
                || owns_child_thread(text(event, "threadId"));
            if !belongs {
                return (false, unchanged);
            }
            let owner = state.owned_provider_turns.get(id);
            let known = owner.map(String::as_str) == Some(provider_thread_id)
                && (!is_root || state.root_provider_turn_id.as_deref() == Some(id));
            if known {
                return (true, unchanged);
            }
            let mut next = state.clone();
            (next.owned_provider_turns).insert(id.to_owned(), provider_thread_id.to_owned());
            if is_root {
                next.root_provider_turn_id = Some(id.to_owned());
            }
            (true, Cow::Owned(next))
        }
        "node.updated" => {
            let node = &event["node"];
            let thread_id = text(node, "threadId");
            let belongs = owns_run(text(node, "runId"))
                || owns_child_thread(thread_id)
                || (matches!(field(node, "kind"), "todo_list" | "plan")
                    && adopts_earlier_plan(thread_id));
            match text(node, "providerThreadId") {
                Some(id) if belongs => (true, add_provider_thread(id)),
                _ => (belongs, unchanged),
            }
        }
        "subagent.updated" => route_subagent(&event["subagent"], input, state),
        "message.updated" => {
            let message = &event["message"];
            let belongs =
                owns_run(text(message, "runId")) || owns_child_thread(text(message, "threadId"));
            (belongs, unchanged)
        }
        "steer.updated" => (owns_run(text(event, "runId")), unchanged),
        "turn_item.updated" => {
            let turn_item = &event["turnItem"];
            let id = field(turn_item, "id");
            let thread_id = text(turn_item, "threadId");
            let run_id = text(turn_item, "runId");
            let item_type = field(turn_item, "type");
            if owns_run(run_id)
                || owns_child_thread(thread_id)
                || (matches!(item_type, "todo_list" | "proposed_plan")
                    && adopts_earlier_plan(thread_id))
            {
                return (true, unchanged);
            }
            let inherited_run_id = state.inherited_background_turn_items.get(id);
            let is_inherited_background_item = thread_id == Some(input.thread_id.as_str())
                && run_id.is_some()
                && run_id == inherited_run_id.map(String::as_str)
                && is_background_capable_turn_item_type(item_type);
            if !is_inherited_background_item {
                return (false, unchanged);
            }
            if !is_settled_turn_item_status(status(turn_item)) {
                return (true, unchanged);
            }
            let mut next = state.clone();
            next.inherited_background_turn_items.remove(id);
            (true, Cow::Owned(next))
        }
        "plan.updated" => {
            let plan = &event["plan"];
            let thread_id = text(plan, "threadId");
            let belongs = owns_run(text(plan, "runId"))
                || owns_child_thread(thread_id)
                || adopts_earlier_plan(thread_id);
            (belongs, unchanged)
        }
        "runtime_request.updated" => {
            let belongs = owns_child_thread(text(event, "threadId"))
                || text(&event["runtimeRequest"], "providerTurnId")
                    .is_some_and(|id| state.owned_provider_turns.contains_key(id));
            (belongs, unchanged)
        }
        "background_work.updated" => {
            let provider_turn_id = field(event, "providerTurnId");
            let belongs = state.owned_provider_turns.contains_key(provider_turn_id);
            (belongs, unchanged)
        }
        "turn.terminal" => {
            if text(event, "providerTurnId") != state.root_provider_turn_id.as_deref() {
                return (false, unchanged);
            }
            let mut next = state.clone();
            next.root_turn_ended = true;
            (true, Cow::Owned(next))
        }
        // `provider_session.updated`, `background_work.lost`, `command_output.delta` and
        // `prompt_suggestion.updated`: the session manager handles these itself; runs never see
        // them.
        _ => (false, unchanged),
    }
}

fn route_subagent<'a>(
    subagent: &Value,
    input: &ProviderEventRouteIdentity,
    state: &'a ProviderEventRoutingState,
) -> (bool, Cow<'a, ProviderEventRoutingState>) {
    let owns_child_thread =
        |id: &str| id != input.thread_id.as_str() && state.owned_thread_ids.contains(id);
    let run_id = text(subagent, "runId");
    let owns_run = run_id == Some(input.run_id.as_str());
    let child_thread_id = text(subagent, "childThreadId");
    let is_provider_native = text(subagent, "origin") == Some("provider_native");
    if is_provider_native
        && text(subagent, "threadId") == Some(input.thread_id.as_str())
        && run_id.is_some()
        && !owns_run
        && let Some(moved) = child_thread_id.filter(|id| owns_child_thread(id))
    {
        let mut next = state.clone();
        next.owned_thread_ids.remove(moved);
        if let Some(id) = text(subagent, "providerThreadId") {
            next.owned_provider_thread_ids.remove(id);
            next.owned_provider_turns.retain(|_, thread| thread != id);
        }
        return (false, Cow::Owned(next));
    }
    let belongs = owns_run || owns_child_thread(field(subagent, "threadId"));
    // Resumes reattribute child threads to the live run, which may not have observed their creation.
    let adopted = match child_thread_id {
        Some(id)
            if owns_run
                && !state.root_turn_ended
                && is_orchestration_v2_work_active(status(subagent))
                && is_provider_native
                && !state.owned_thread_ids.contains(id) =>
        {
            let mut next = state.clone();
            next.owned_thread_ids.insert(id.to_owned());
            Cow::Owned(next)
        }
        _ => Cow::Borrowed(state),
    };
    let (true, Some(agents), Some(coordinator_thread_id)) = (
        owns_run,
        subagent["workflow"]["agents"].as_array(),
        child_thread_id,
    ) else {
        return (belongs, adopted);
    };
    let mut next = adopted.into_owned();
    for member_thread_id in agents
        .iter()
        .filter_map(|member| text(member, "childThreadId"))
    {
        (next.workflow_member_parents).insert(
            member_thread_id.to_owned(),
            coordinator_thread_id.to_owned(),
        );
    }
    (true, Cow::Owned(next))
}

/// Why a step failed, as the JSON error graph that `knownProviderFailureMessage` and
/// `userFacingDatabaseErrorMessage` read.
#[derive(Clone, PartialEq)]
pub struct RunExecutionCause(pub Value);

/// The sink reports SQLite's own failure; `databaseErrorMessage` looks for the `SqlError` that Effect
/// puts around it.
pub(crate) fn with_sql_errors(mut value: Value) -> Value {
    if let Some(cause) = value.get_mut("cause") {
        *cause = with_sql_errors(cause.take());
    }
    if value.get("errcode").is_some() && value.get("_tag").is_none() {
        return json!({ "_tag": "SqlError", "cause": value });
    }
    value
}

impl RunExecutionCause {
    fn tagged(tag: &str, message: impl fmt::Display, cause: Option<Value>) -> Self {
        let mut value = json!({ "_tag": tag, "message": message.to_string() });
        if let Some(cause) = cause {
            value["cause"] = cause;
        }
        Self(value)
    }
}

/// SQLite primary result codes a later write can pass: busy, locked, out of memory, read-only,
/// I/O, full and cannot open. Extended codes keep the primary code in their low byte.
const STORAGE_UNAVAILABLE_CODES: [i64; 7] = [5, 6, 7, 8, 10, 13, 14];
const STORAGE_UNAVAILABLE_MESSAGES: [&str; 7] = [
    "SQLITE_BUSY",
    "SQLITE_LOCKED",
    "SQLITE_NOMEM",
    "SQLITE_READONLY",
    "SQLITE_IOERR",
    "SQLITE_FULL",
    "SQLITE_CANTOPEN",
];

/// A failure that leaves storage unavailable, not one that rejects the write itself.
pub(super) fn is_storage_unavailable(cause: &RunExecutionCause) -> bool {
    let mut seen = HashSet::new();
    let mut value = Some(&cause.0);
    while let Some(current) = value {
        if !seen.insert(current as *const Value as usize) {
            break;
        }
        let code = current
            .get("errcode")
            .and_then(Value::as_i64)
            .map(|code| code & 0xff);
        if code.is_some_and(|code| STORAGE_UNAVAILABLE_CODES.contains(&code)) {
            return true;
        }
        if current
            .get("reason")
            .and_then(|reason| text(reason, "_tag"))
            == Some("LockTimeoutError")
        {
            return true;
        }
        if let Some(message) = text(current, "message")
            && STORAGE_UNAVAILABLE_MESSAGES
                .iter()
                .any(|marker| message.contains(*marker))
        {
            return true;
        }
        value = current.get("cause");
    }
    false
}

impl fmt::Display for RunExecutionCause {
    /// The messages down the chain. A cause can also carry a provider's payload, which stays out of
    /// logs.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut next = Some(&self.0);
        let mut separator = "";
        while let Some(link) = next {
            let message = text(link, "message").or(link.as_str());
            if let Some(message) = message.or_else(|| text(link, "_tag")) {
                write!(formatter, "{separator}{message}")?;
                separator = " Caused by: ";
            }
            next = link.get("cause");
        }
        Ok(())
    }
}

impl fmt::Debug for RunExecutionCause {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "RunExecutionCause({self})")
    }
}

impl std::error::Error for RunExecutionCause {}

impl From<EventSinkWriteError> for RunExecutionCause {
    fn from(error: EventSinkWriteError) -> Self {
        Self(with_sql_errors(write_error(error)))
    }
}

impl From<ProviderEventIngestorV2Error> for RunExecutionCause {
    fn from(error: ProviderEventIngestorV2Error) -> Self {
        let message = json!(error.message());
        let fields = serde_json::to_value(&error).unwrap_or_default();
        Self(with_sql_errors(with(fields, [("message", message)])))
    }
}

impl From<ProviderAdapterV2Error> for RunExecutionCause {
    fn from(error: ProviderAdapterV2Error) -> Self {
        Self(error.to_cause())
    }
}

impl From<TurnItemPositionStoreError> for RunExecutionCause {
    fn from(error: TurnItemPositionStoreError) -> Self {
        let cause = error.cause.as_ref().map(|cause| json!(cause));
        Self::tagged("TurnItemPositionStoreError", &error, cause)
    }
}

impl From<ProjectionStoreV2Error> for RunExecutionCause {
    fn from(error: ProjectionStoreV2Error) -> Self {
        let sql = |cause: &rusqlite::Error| with_sql_errors(sqlite_error_cause(cause));
        match error {
            ProjectionStoreV2Error::Setup(error) => {
                let cause = error.cause.as_ref().map(sql);
                Self::tagged("ProjectionStoreSetupError", &error, cause)
            }
            ProjectionStoreV2Error::ApplyEvent(error) => {
                Self::tagged("ProjectionStoreApplyEventError", &error, None)
            }
            ProjectionStoreV2Error::ThreadNotFound(error) => {
                Self(read_error(ControlReadError::ThreadNotFound(error)))
            }
            ProjectionStoreV2Error::Read(error) => {
                let cause = match &error.cause {
                    ReadCause::Sql(cause) => sql(cause),
                    cause => json!({ "message": cause.to_string() }),
                };
                let error = read_error(ControlReadError::Read(error));
                Self(with(error, [("cause", cause)]))
            }
        }
    }
}

impl From<BoxError> for RunExecutionCause {
    fn from(error: BoxError) -> Self {
        if let Some(cause) = error.downcast_ref::<Self>() {
            return cause.clone();
        }
        if let Some(error) = error.downcast_ref::<ProviderAdapterV2Error>() {
            return error.clone().into();
        }
        Self(json!({ "message": error.to_string() }))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RunExecutionStartError {
    pub command_id: String,
    pub run_id: String,
    pub cause: Option<RunExecutionCause>,
}

impl RunExecutionStartError {
    pub const TAG: &'static str = "RunExecutionStartError";
}

impl fmt::Display for RunExecutionStartError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "Failed to start orchestration V2 run execution {}.",
            self.run_id
        )
    }
}

impl std::error::Error for RunExecutionStartError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.cause.as_ref()?)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RunExecutionIngestError {
    pub run_id: String,
    pub cause: Option<RunExecutionCause>,
}

impl RunExecutionIngestError {
    pub const TAG: &'static str = "RunExecutionIngestError";

    /// `isProviderEventStreamError`, for this error's direct cause.
    pub(super) fn provider_event_stream_error(&self) -> Option<&Value> {
        let RunExecutionCause(cause) = self.cause.as_ref()?;
        (text(cause, "_tag") == Some("ProviderAdapterEventStreamError")).then_some(cause)
    }
}

impl fmt::Display for RunExecutionIngestError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "Failed while ingesting orchestration V2 run execution {}.",
            self.run_id
        )
    }
}

impl std::error::Error for RunExecutionIngestError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.cause.as_ref()?)
    }
}

impl From<RunExecutionIngestError> for RunExecutionCause {
    fn from(error: RunExecutionIngestError) -> Self {
        let message = error.to_string();
        let cause = error.cause.map(|RunExecutionCause(cause)| cause);
        let Self(value) = Self::tagged(RunExecutionIngestError::TAG, message, cause);
        Self(with(value, [("runId", json!(error.run_id))]))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum RunExecutionServiceV2Error {
    Start(RunExecutionStartError),
    Ingest(RunExecutionIngestError),
}

impl fmt::Display for RunExecutionServiceV2Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Start(error) => error.fmt(formatter),
            Self::Ingest(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for RunExecutionServiceV2Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Start(error) => error.source(),
            Self::Ingest(error) => error.source(),
        }
    }
}

/// A read the caller of `startRootRun` lends it; each call reads anew.
pub type Load<T> = Arc<dyn Fn() -> BoxFuture<'static, T> + Send + Sync>;

pub struct RunExecutionServiceV2StartRootRunInput {
    pub command_id: String,
    pub app_thread: Value,
    pub provider_session_id: String,
    pub session: Arc<dyn ProviderAdapterV2SessionRuntime>,
    pub run: Value,
    pub root_node: Value,
    pub checkpoint_scope: Value,
    pub provider_thread: Value,
    pub attempt: Value,
    pub attempt_id: String,
    /// Waits for a baseline started with `fork_baseline`; without it the run captures one itself.
    pub baseline: Option<RunBaseline>,
    pub provider_turn_ordinal: u64,
    pub native_thread_has_turns: Option<bool>,
    pub resume: Option<bool>,
    pub load_inherited_background_turn_items:
        Option<Load<Result<Vec<InheritedBackgroundTurnItemRoute>, BoxError>>>,
    pub related_thread_ids: Vec<String>,
    pub related_provider_thread_ids: Vec<String>,
    pub should_start_provider_turn: Option<Load<Result<bool, ProjectionStoreV2Error>>>,
    pub should_finalize_run: Option<Load<Result<bool, ProjectionStoreV2Error>>>,
    pub has_unpaired_run_interrupt_request: Option<Load<bool>>,
    pub load_run_interrupt_reason: Option<Load<Option<String>>>,
    pub has_workspace_moved: Option<Load<bool>>,
    /// Restores inline context handoffs if the provider drops this turn's prompt before persisting
    /// it.
    pub load_dropped_inline_handoffs: Option<Load<Vec<Value>>>,
    pub load_unsettled_work: Option<LoadUnsettledWork>,
    pub message: ProviderAdapterV2TurnMessage,
    pub model_selection: ModelSelection,
    pub runtime_policy: ProviderAdapterV2RuntimePolicy,
}

/// Stored rows of a thread's unsettled work, from the thread id and node ids. Work a dead runtime
/// left is ended from these, since Stop may have settled it after the snapshots this run holds.
pub type LoadUnsettledWork = Arc<
    dyn Fn(String, Vec<String>) -> BoxFuture<'static, Result<UnsettledWork, ProjectionStoreV2Error>>
        + Send
        + Sync,
>;

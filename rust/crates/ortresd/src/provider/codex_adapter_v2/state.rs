//! What a Codex session knows, and the events it makes of the app-server's notifications.
//!
//! The TypeScript keeps this in `Ref`s and serializes the handlers with
//! `turnTerminalizationPermit`. Here one lock holds all of it and no handler waits while holding
//! it, so a turn's events leave in one piece without a permit.

mod failures;
mod goals;
mod items;
mod requests;
mod stops;
mod subagents;
mod turns;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use jiff::tz::TimeZone;
use ortres_provider::adapter_event::{
    MessageUpdated, NodeUpdated, ProviderAdapterV2Event, ProviderSessionUpdated, TurnItemUpdated,
    TurnTerminal,
};
use ortres_provider::codex_approvals::PatchChangeKind;
use ortres_provider::codex_items::{codex_native_item_ref, map_codex_turn_status};
use ortres_provider::codex_turn_usage::{CodexThreadTokenUsage, CodexTurnTokenUsageState};
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::{
    ProviderAdapterV2AppContextEntry, ProviderAdapterV2RuntimePolicy, ProviderAdapterV2TurnInput,
};
use ortres_provider::provider_core::server_id_allocator::{IdAllocatorV2, derive};
use ortres_provider::provider_core::server_provider_continuation_requests::ProviderContinuationRequests;
use ortres_provider::text_delta_coalescer::{ProviderTextDeltaCoalescer, ProviderTextDeltaUpdate};
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, watch};
use tokio::task::AbortHandle;

use super::params::{codex_provider_turn_token_usage, native_thread_id_of};
use super::{CODEX_PROVIDER, CodexAdapterV2Options, codex_timestamp, now_iso};
pub(super) use failures::CapacityFailure;
use failures::{CapacityContinuation, LimitedItem, NextAttempt, NoticedFailure, ProviderRetry};
use goals::Goals;
pub(super) use goals::{GoalHold, provider_goal};
use items::ImageWork;
pub(super) use items::{McpAppCapture, patch_change_kind};
pub(super) use requests::{Allowance, Approval, McpSignIn};
use requests::{PendingRequest, SessionApprovals};
pub(super) use stops::Terminal;
use subagents::{PendingChildTurn, Subagent, ThreadSelection};
pub(super) use turns::{Signal, TurnContext};

/// `CODEX_ASSISTANT_DELTA_FLUSH_INTERVAL_MS`.
const DELTA_FLUSH_INTERVAL_MS: u64 = 50;
/// `CODEX_PLAN_DELTA_FLUSH_INTERVAL_MS`.
const PLAN_DELTA_FLUSH_INTERVAL_MS: u64 = 400;

pub(super) type EventResult = Result<ProviderAdapterV2Event, ProviderAdapterV2Error>;

/// What the state needs from Codex. Handlers of notifications hold back the answers of Codex, so a
/// task of its own does each.
pub(super) enum Chore {
    /// A child began a turn after its parent was stopped.
    InterruptLateChild {
        native_thread_id: String,
        native_turn_id: String,
    },
    ReadChildModel {
        native_thread_id: String,
    },
    /// A held run ends unless Codex continues it.
    ExpireGoalHold {
        native_thread_id: String,
        hold_id: u64,
    },
    /// A delegated task will wake the thread, so its goal rests until then.
    PauseGoalForWake {
        native_thread_id: String,
        hold: Box<GoalHold>,
    },
    StopOrphanGoalTurn {
        native_thread_id: String,
        native_turn_id: String,
    },
    /// A turn completed while its commands ran.
    SettleExitedCommands {
        native_thread_id: String,
        native_turn_id: String,
    },
    /// Codex drops the client's context when it compacts a thread.
    RestoreContext {
        native_thread_id: String,
        context: Value,
    },
    /// Codex still tries again by itself when the retry budget ends.
    FailStalledRetry {
        native_thread_id: String,
        native_turn_id: String,
        retry_id: u64,
        after: Duration,
    },
    RetryAtCapacity {
        failure: Box<CapacityFailure>,
        after: Duration,
    },
    /// A usage limit ended a run and nothing said yet when it resets.
    ReadUsageReset {
        context: Arc<TurnContext>,
        terminal: Box<TurnTerminal>,
    },
    SamplePromptSuggestion {
        context: Arc<TurnContext>,
    },
}

impl Chore {
    /// How long the chore waits before it begins.
    pub fn delay(&self) -> Option<Duration> {
        match self {
            Self::FailStalledRetry { after, .. } | Self::RetryAtCapacity { after, .. } => {
                Some(*after)
            }
            _ => None,
        }
    }
}

/// Where events go; `None` once the stream has failed or closed.
struct Events(Option<mpsc::UnboundedSender<EventResult>>);

impl Events {
    fn emit(&self, event: ProviderAdapterV2Event) {
        if let Some(events) = &self.0 {
            let _ = events.send(Ok(event));
        }
    }

    /// A native item's node, then its turn item.
    fn emit_item(&self, (node, turn_item): (Value, Value)) {
        self.emit(node_updated(node));
        self.emit(turn_item_updated(turn_item));
    }
}

/// `ActiveCodexTurnContext`, with what the TypeScript keeps per turn in maps of the session.
struct ActiveTurn {
    context: Arc<TurnContext>,
    message_phases: HashMap<String, String>,
    async_message_ids: HashSet<String>,
    /// `fileChangeKindsByItem`.
    file_change_kinds: HashMap<String, Vec<(String, PatchChangeKind)>>,
    running_compactions: Vec<String>,
    /// The native items that run, by id and in the order they started.
    running_web_searches: Map<String, Value>,
    running_commands: Map<String, Value>,
    running_tools: Map<String, Value>,
    /// `pendingMcpAppCaptures`: each tool call and the task that captures its app.
    mcp_app_captures: Vec<(String, Value, AbortHandle)>,
    images: ImageWork,
    plan_ids: HashMap<String, String>,
    hook_stop_reason: Option<String>,
    /// The commands that ended with their native thread; other tools can keep the turn after it.
    closed_command_ids: HashSet<String>,
    /// `unknownOutcomeCommandItemsByTurn`: commands shown as cancelled whose result may still come.
    unknown_outcome_command_ids: HashSet<String>,
    /// `offeredContinuationItemsByTurn`.
    offered_command_ids: HashSet<String>,
    /// `recoveredProviderRetries`.
    recovered_retries: u64,
    /// `latestProviderFailure`: what Codex said ends the turn.
    latest_failure: Option<NoticedFailure>,
    /// The turn's entry in `providerRetries`.
    retry: Option<ProviderRetry>,
    /// `capacityRetryAttempt`.
    capacity_attempts: u64,
    capacity_pending: Option<NextAttempt>,
    applied_service_tier: Option<String>,
}

impl ActiveTurn {
    fn new(context: Arc<TurnContext>) -> Self {
        Self {
            context,
            message_phases: HashMap::new(),
            async_message_ids: HashSet::new(),
            file_change_kinds: HashMap::new(),
            running_compactions: Vec::new(),
            running_web_searches: Map::new(),
            running_commands: Map::new(),
            running_tools: Map::new(),
            mcp_app_captures: Vec::new(),
            images: ImageWork::default(),
            plan_ids: HashMap::new(),
            hook_stop_reason: None,
            closed_command_ids: HashSet::new(),
            unknown_outcome_command_ids: HashSet::new(),
            offered_command_ids: HashSet::new(),
            recovered_retries: 0,
            latest_failure: None,
            retry: None,
            capacity_attempts: 0,
            capacity_pending: None,
            applied_service_tier: None,
        }
    }

    /// `buildAgentMessageArtifacts`.
    fn agent_message(&mut self, item_id: &str, text: &str, completed: bool) -> AgentMessage {
        let updated_at = now_iso();
        let status = if completed { "completed" } else { "running" };
        let message_id = derive::message_from_provider_item(CODEX_PROVIDER, item_id);
        let (node, mut turn_item) = self.context.item(
            item_id,
            "assistant_message",
            (status, status),
            completed,
            &updated_at,
        );
        let message = json!({
            "createdBy": "agent",
            "creationSource": "provider",
            "id": message_id,
            "threadId": self.context.thread_id,
            "runId": self.context.run_id,
            "nodeId": node["id"],
            "role": "assistant",
            "text": text,
            "attachments": [],
            "streaming": !completed,
            "createdAt": node["startedAt"],
            "updatedAt": updated_at,
        });
        turn_item["type"] = json!("assistant_message");
        if let Some(phase) = self.message_phases.get(item_id) {
            turn_item["phase"] = json!(phase);
        }
        if self.async_message_ids.contains(item_id) {
            turn_item["delivery"] = json!("async");
        }
        turn_item["messageId"] = json!(message_id);
        turn_item["text"] = json!(text);
        turn_item["streaming"] = json!(!completed);
        AgentMessage {
            node,
            message,
            turn_item,
        }
    }
}

struct AgentMessage {
    node: Value,
    message: Value,
    turn_item: Value,
}

impl AgentMessage {
    fn emit(self, events: &Events, completed: bool) {
        events.emit(node_updated(self.node));
        if completed {
            events.emit(ProviderAdapterV2Event::MessageUpdated(MessageUpdated {
                driver: CODEX_PROVIDER.to_owned(),
                message: self.message,
            }));
        }
        events.emit(turn_item_updated(self.turn_item));
    }
}

/// One summary or content part of a reasoning item, which streams on its own.
struct ReasoningPart {
    /// The native item id the part's own records use.
    key: String,
    turn_id: String,
    native_item_id: String,
    stream: &'static str,
    index: usize,
}

fn node_updated(node: Value) -> ProviderAdapterV2Event {
    ProviderAdapterV2Event::NodeUpdated(NodeUpdated {
        driver: CODEX_PROVIDER.to_owned(),
        node,
    })
}

fn turn_item_updated(turn_item: Value) -> ProviderAdapterV2Event {
    ProviderAdapterV2Event::TurnItemUpdated(TurnItemUpdated {
        driver: CODEX_PROVIDER.to_owned(),
        turn_item,
        session_scoped: None,
    })
}

fn text_of<'a>(payload: &'a Value, field: &str) -> Option<&'a str> {
    payload[field].as_str()
}

/// A Codex client that never says `phase` sends its final answers without one.
fn is_final_answer(item: &Value) -> bool {
    matches!(text_of(item, "phase"), None | Some("final_answer"))
}

/// The turns whose items still project, by native turn id. A turn is in one of the maps at most.
#[derive(Default)]
struct Turns {
    active: HashMap<String, ActiveTurn>,
    /// `settledTurns`: completed turns whose background work still runs.
    settled: HashMap<String, ActiveTurn>,
}

impl Turns {
    fn get_mut(&mut self, native_turn_id: &str) -> Option<&mut ActiveTurn> {
        match self.settled.get_mut(native_turn_id) {
            Some(turn) => Some(turn),
            None => self.active.get_mut(native_turn_id),
        }
    }

    fn all(&self) -> impl Iterator<Item = &ActiveTurn> {
        self.active.values().chain(self.settled.values())
    }
}

pub(super) struct State {
    events: Events,
    chores: mpsc::UnboundedSender<Chore>,
    id_allocator: IdAllocatorV2,
    /// Takes the wakes of idle threads; `None` when nobody handles them.
    continuations: Option<ProviderContinuationRequests>,
    /// The session's record without its startup phase.
    session: Value,
    pub retired: bool,
    pub initialized: bool,
    /// After a timeout the session is retiring; waiters must not re-send to the hung app-server.
    pub initialize_timeout: Option<ProviderAdapterV2Error>,

    app_thread_by_native_thread: HashMap<String, String>,
    /// The MCP servers each native thread still starts, oldest thread first.
    starting_mcp_servers: Vec<(String, HashSet<String>)>,
    resuming_threads: Vec<String>,
    /// The phase and the app thread it describes.
    reported_startup_phase: Option<(&'static str, String)>,

    /// The turns `turn/start` was sent for and that Codex has not named yet, by native thread.
    pending_root_turns: HashMap<String, Arc<ProviderAdapterV2TurnInput>>,
    turns: Turns,
    goals: Goals,
    terminalized_non_completed: HashSet<String>,
    usage_by_thread: HashMap<String, CodexTurnTokenUsageState>,
    /// `rateLimitSnapshot`.
    rate_limits: Option<Value>,
    /// The zone Codex writes times in.
    time_zone: TimeZone,
    /// `limitedTurnItems`, by provider thread.
    limited_items: HashMap<String, LimitedItem>,
    /// Provider turns whose stalled 429 awaits the account's allowance before classification.
    quota_checks: HashSet<String>,
    last_retry_id: u64,
    /// `capacityContinuations`, by native thread.
    capacity_continuations: HashMap<String, CapacityContinuation>,
    /// `subagentSelections`: what every native thread runs with, as far as Codex said.
    thread_selections: HashMap<String, ThreadSelection>,
    /// A reroute names one turn; until new settings arrive, the thread's model is unknown.
    rerouted_turn_models: HashMap<String, String>,
    rerouted_threads: HashSet<String>,

    /// `subagentThreads`, by native thread.
    subagents: HashMap<String, Subagent>,
    pending_child_turns: HashMap<String, Vec<PendingChildTurn>>,
    /// `nextProviderTurnOrdinals`, by a child's native thread.
    last_turn_ordinals: HashMap<String, u64>,
    /// `interruptingNativeTurns`: the turns a Stop is under way for.
    interrupting: HashSet<String>,
    turn_waiters: HashMap<String, Signal>,
    /// The commands of turns that a Stop ended, until it has stopped them too.
    stopped_commands: HashMap<String, Map<String, Value>>,
    /// `deferredRootTerminals`, oldest first.
    deferred_terminals: Vec<(Arc<TurnContext>, TurnTerminal)>,
    /// `userStoppedCommandItemIds`: commands the user is stopping without stopping the turn.
    user_stopped_commands: HashSet<String>,
    /// `additionalContextByThread`: the app context each native thread was sent.
    additional_context: HashMap<String, Value>,
    threads_awaiting_context: HashSet<String>,

    agent_message_deltas: ProviderTextDeltaCoalescer,
    reasoning_deltas: ProviderTextDeltaCoalescer,
    reasoning_parts: Vec<ReasoningPart>,
    plan_deltas: ProviderTextDeltaCoalescer,
    /// The final answers a turn has started and not completed, oldest first.
    final_answer_item_ids: HashMap<String, Vec<String>>,
    completed_final_answer_texts: HashMap<String, HashSet<String>>,

    /// Set to true by `thread/closed` after this connection unsubscribes from the native thread.
    thread_closings: HashMap<String, watch::Sender<bool>>,
    pub applied_thread_names: HashMap<String, String>,

    /// `mcpStartupFailures`: each native thread's failed servers and what to say of them, until a
    /// turn can show it.
    mcp_startup_failures: HashMap<String, Map<String, Value>>,
    /// `mcpSignIns`, by server name.
    mcp_sign_ins: HashMap<String, Arc<McpSignIn>>,
    /// `pendingRuntimeRequests`: what Codex waits for the user to answer.
    pending_requests: HashMap<String, PendingRequest>,
    /// What the user allowed for the session, by native thread.
    session_approvals: HashMap<String, SessionApprovals>,
}

impl State {
    pub fn new(
        events: mpsc::UnboundedSender<EventResult>,
        chores: mpsc::UnboundedSender<Chore>,
        options: &CodexAdapterV2Options,
        time_zone: TimeZone,
        session: Value,
    ) -> Self {
        Self {
            events: Events(Some(events)),
            chores,
            id_allocator: options.id_allocator.clone(),
            continuations: options.continuation_requests.clone(),
            session,
            retired: false,
            initialized: false,
            initialize_timeout: None,
            app_thread_by_native_thread: HashMap::new(),
            starting_mcp_servers: Vec::new(),
            resuming_threads: Vec::new(),
            reported_startup_phase: None,
            pending_root_turns: HashMap::new(),
            turns: Turns::default(),
            goals: Goals::default(),
            terminalized_non_completed: HashSet::new(),
            usage_by_thread: HashMap::new(),
            rate_limits: None,
            time_zone,
            limited_items: HashMap::new(),
            quota_checks: HashSet::new(),
            last_retry_id: 0,
            capacity_continuations: HashMap::new(),
            thread_selections: HashMap::new(),
            subagents: HashMap::new(),
            pending_child_turns: HashMap::new(),
            last_turn_ordinals: HashMap::new(),
            interrupting: HashSet::new(),
            turn_waiters: HashMap::new(),
            stopped_commands: HashMap::new(),
            deferred_terminals: Vec::new(),
            user_stopped_commands: HashSet::new(),
            additional_context: HashMap::new(),
            threads_awaiting_context: HashSet::new(),
            rerouted_turn_models: HashMap::new(),
            rerouted_threads: HashSet::new(),
            agent_message_deltas: ProviderTextDeltaCoalescer::new(DELTA_FLUSH_INTERVAL_MS),
            reasoning_deltas: ProviderTextDeltaCoalescer::new(DELTA_FLUSH_INTERVAL_MS),
            reasoning_parts: Vec::new(),
            plan_deltas: ProviderTextDeltaCoalescer::new(PLAN_DELTA_FLUSH_INTERVAL_MS),
            final_answer_item_ids: HashMap::new(),
            completed_final_answer_texts: HashMap::new(),
            thread_closings: HashMap::new(),
            applied_thread_names: HashMap::new(),
            mcp_startup_failures: HashMap::new(),
            mcp_sign_ins: HashMap::new(),
            pending_requests: HashMap::new(),
            session_approvals: HashMap::new(),
        }
    }

    fn emit(&self, event: ProviderAdapterV2Event) {
        self.events.emit(event);
    }

    fn chore(&self, chore: Chore) {
        let _ = self.chores.send(chore);
    }

    /// `Queue.fail`: readers take what is buffered before they see the failure.
    pub fn fail_events(&mut self, error: ProviderAdapterV2Error) {
        if let Some(events) = self.events.0.take() {
            let _ = events.send(Err(error));
        }
    }

    /// The session closed: no more events, and nobody waits for an answer any more.
    pub fn close(&mut self) {
        self.events.0 = None;
        self.pending_requests.clear();
    }

    // Startup phases.

    /// `currentStartupPhase`. Every Codex thread shares this session, so a phase names the one
    /// thread it describes.
    fn current_startup_phase(&self) -> Option<(&'static str, String)> {
        if let Some(resuming) = self.resuming_threads.last() {
            return Some(("resume", resuming.clone()));
        }
        self.starting_mcp_servers
            .iter()
            .rev()
            .find_map(|(native_thread_id, _)| {
                self.app_thread_by_native_thread.get(native_thread_id)
            })
            .map(|thread_id| ("mcp", thread_id.clone()))
    }

    /// `withStartupPhase(session)`.
    pub fn provider_session(&self) -> Value {
        let mut session = self.session.clone();
        if let Some((phase, thread_id)) = &self.reported_startup_phase {
            session["startupPhase"] = json!(phase);
            session["startupPhaseThreadId"] = json!(thread_id);
        }
        session
    }

    fn report_startup_phase(&mut self) {
        let next = self.current_startup_phase();
        if next == self.reported_startup_phase {
            return;
        }
        self.reported_startup_phase = next;
        let mut provider_session = self.provider_session();
        provider_session["updatedAt"] = json!(now_iso());
        self.emit(ProviderAdapterV2Event::ProviderSessionUpdated(
            ProviderSessionUpdated {
                driver: CODEX_PROVIDER.to_owned(),
                provider_session,
            },
        ));
    }

    pub fn set_app_thread(&mut self, native_thread_id: &str, app_thread_id: &str) {
        self.app_thread_by_native_thread
            .insert(native_thread_id.to_owned(), app_thread_id.to_owned());
    }

    /// A thread `thread/start` made.
    pub fn thread_started(&mut self, native_thread_id: &str, app_thread_id: &str) {
        self.set_app_thread(native_thread_id, app_thread_id);
        self.report_startup_phase();
    }

    /// A thread can reach its first turn without `ensureThread` or `resumeThread`, like a fork.
    pub fn ensure_app_thread(&mut self, native_thread_id: &str, app_thread_id: &str) {
        if !self
            .app_thread_by_native_thread
            .contains_key(native_thread_id)
        {
            self.thread_started(native_thread_id, app_thread_id);
        }
    }

    pub fn resume_started(&mut self, app_thread_id: &str) {
        if !self.resuming_threads.iter().any(|id| id == app_thread_id) {
            self.resuming_threads.push(app_thread_id.to_owned());
        }
        self.report_startup_phase();
    }

    pub fn resume_ended(&mut self, app_thread_id: &str) {
        self.resuming_threads.retain(|id| id != app_thread_id);
        self.report_startup_phase();
    }

    fn forget_starting_servers(&mut self, native_thread_id: &str) -> bool {
        let before = self.starting_mcp_servers.len();
        self.starting_mcp_servers
            .retain(|(id, _)| id != native_thread_id);
        self.starting_mcp_servers.len() != before
    }

    /// `mcpServer/startupStatus/updated`. Once a turn opens Codex may answer without its servers,
    /// so only a thread still starting counts them.
    pub fn mcp_startup_status(&mut self, payload: &Value) {
        let (Some(native_thread_id), Some(name)) =
            (text_of(payload, "threadId"), text_of(payload, "name"))
        else {
            return;
        };
        let known = self
            .starting_mcp_servers
            .iter()
            .position(|(id, _)| id == native_thread_id);
        let mut starting = known.map_or_else(HashSet::new, |index| {
            self.starting_mcp_servers[index].1.clone()
        });
        if payload["status"] == "starting" {
            starting.insert(name.to_owned());
        } else {
            starting.remove(name);
        }
        let open_turn = self.active_turn_of(native_thread_id);
        if starting.is_empty() || open_turn.is_some() {
            self.forget_starting_servers(native_thread_id);
        } else if let Some(index) = known {
            self.starting_mcp_servers[index].1 = starting;
        } else {
            self.starting_mcp_servers
                .push((native_thread_id.to_owned(), starting));
        }
        self.report_startup_phase();
        self.note_mcp_startup_failure(native_thread_id, name, payload);
        if let Some(turn_id) = open_turn {
            self.emit_mcp_startup_failures(&turn_id);
        }
    }

    // Native threads.

    /// Codex emits `thread/closed` once it has unloaded a thread. A resume may already wait on the
    /// pending entry; replacing it would strand that wait.
    pub fn expect_thread_closed(&mut self, native_thread_id: &str) {
        self.thread_closings
            .entry(native_thread_id.to_owned())
            .or_insert_with(|| watch::Sender::new(false));
    }

    pub fn thread_closing(&self, native_thread_id: &str) -> Option<watch::Receiver<bool>> {
        self.thread_closings
            .get(native_thread_id)
            .map(watch::Sender::subscribe)
    }

    /// `thread/closed`.
    pub fn thread_closed(&mut self, payload: &Value) {
        if let Some(closing) =
            text_of(payload, "threadId").and_then(|id| self.thread_closings.remove(id))
        {
            closing.send_replace(true);
        }
        if let Some(native_thread_id) = text_of(payload, "threadId") {
            self.settle_closed_thread(native_thread_id);
        }
    }

    /// `thread/settings/updated`.
    pub fn thread_settings(&mut self, payload: &Value) {
        let Some(native_thread_id) = text_of(payload, "threadId") else {
            return;
        };
        self.rerouted_threads.remove(native_thread_id);
        let settings = &payload["threadSettings"];
        self.update_selection(
            native_thread_id,
            text_of(settings, "model"),
            settings.get("effort"),
            settings.get("serviceTier"),
        );
    }

    /// `model/rerouted`.
    pub fn model_rerouted(&mut self, payload: &Value) {
        let (Some(native_thread_id), Some(turn_id), Some(model)) = (
            text_of(payload, "threadId"),
            text_of(payload, "turnId"),
            text_of(payload, "toModel"),
        ) else {
            return;
        };
        self.rerouted_turn_models
            .insert(turn_id.to_owned(), model.to_owned());
        self.rerouted_threads.insert(native_thread_id.to_owned());
        self.update_selection(native_thread_id, Some(model), None, None);
    }

    /// `reportedTurnModel`.
    fn reported_turn_model(&mut self, native_thread_id: &str, turn_id: &str) -> Option<String> {
        if let Some(rerouted) = self.rerouted_turn_models.remove(turn_id) {
            return Some(rerouted);
        }
        if self.rerouted_threads.contains(native_thread_id) {
            return None;
        }
        self.thread_selections
            .get(native_thread_id)
            .map(|selection| selection.model.clone())
    }

    // The app context that `turn/start` carries.

    pub fn set_additional_context(&mut self, native_thread_id: &str, context: Option<&Value>) {
        match context {
            Some(context) => self
                .additional_context
                .insert(native_thread_id.to_owned(), context.clone()),
            None => self.additional_context.remove(native_thread_id),
        };
    }

    /// The notes among `notes` that the thread has not been sent in this form.
    pub fn unsent_notes<'a>(
        &self,
        native_thread_id: &str,
        notes: &'a [ProviderAdapterV2AppContextEntry],
    ) -> Vec<&'a ProviderAdapterV2AppContextEntry> {
        let sent = self.additional_context.get(native_thread_id);
        notes
            .iter()
            .filter(|note| {
                sent.and_then(|sent| sent[&note.key]["value"].as_str()) != Some(note.text.as_str())
            })
            .collect()
    }

    pub fn notes_sent(
        &mut self,
        native_thread_id: &str,
        notes: &[&ProviderAdapterV2AppContextEntry],
    ) {
        if notes.is_empty() {
            return;
        }
        let sent = self
            .additional_context
            .entry(native_thread_id.to_owned())
            .or_insert_with(|| json!({}));
        for note in notes {
            sent[&note.key] = json!({ "kind": "untrusted", "value": note.text });
        }
    }

    /// Forgets what the thread's turns used, which a rollback takes back.
    pub fn forget_usage(&mut self, native_thread_id: &str) {
        self.usage_by_thread.remove(native_thread_id);
    }

    // Turns.

    pub fn is_active(&self, native_turn_id: &str) -> bool {
        self.turns.active.contains_key(native_turn_id)
    }

    /// Whether the turn's items still project: it runs, or its background work does.
    pub fn knows_turn(&self, native_turn_id: &str) -> bool {
        self.is_active(native_turn_id) || self.turns.settled.contains_key(native_turn_id)
    }

    /// The native id of an active turn.
    pub fn native_turn_of(&self, provider_turn_id: &str) -> Option<String> {
        let mut turns = self.turns.active.values();
        turns
            .find(|turn| turn.context.provider_turn_id == provider_turn_id)
            .map(|turn| turn.context.native_turn_id.clone())
    }

    /// The app thread of an active turn's input.
    pub fn app_thread_of(&self, native_turn_id: &str) -> Option<String> {
        let turn = self.turns.active.get(native_turn_id)?;
        Some(turn.context.input.thread_id.clone())
    }

    /// The policy an active turn runs under.
    pub fn runtime_policy(&self, native_turn_id: &str) -> Option<&ProviderAdapterV2RuntimePolicy> {
        let turn = self.turns.active.get(native_turn_id)?;
        Some(&turn.context.input.runtime_policy)
    }

    /// What an active turn's running file change does to each file.
    pub fn file_change_kinds(
        &self,
        native_turn_id: &str,
        native_item_id: &str,
    ) -> Vec<(String, PatchChangeKind)> {
        self.turns
            .active
            .get(native_turn_id)
            .and_then(|turn| turn.file_change_kinds.get(native_item_id))
            .cloned()
            .unwrap_or_default()
    }

    /// `findActiveTurnByNativeThreadId`.
    pub fn active_turn_of(&self, native_thread_id: &str) -> Option<String> {
        self.turns
            .active
            .values()
            .filter(|turn| turn.context.native_thread_id() == Some(native_thread_id))
            .min_by(|left, right| left.context.started_at.cmp(&right.context.started_at))
            .map(|turn| turn.context.native_turn_id.clone())
    }

    /// The run attempt of every turn that still projects, by native turn id.
    pub fn attempts(&self) -> HashMap<String, String> {
        self.turns
            .settled
            .iter()
            .chain(&self.turns.active)
            .map(|(id, turn)| (id.clone(), turn.context.input.attempt_id.clone()))
            .collect()
    }

    pub fn set_pending_root_turn(
        &mut self,
        native_thread_id: &str,
        input: Arc<ProviderAdapterV2TurnInput>,
    ) {
        self.pending_root_turns
            .insert(native_thread_id.to_owned(), input);
    }

    pub fn has_pending_root_turn(&self, native_thread_id: &str) -> bool {
        self.pending_root_turns.contains_key(native_thread_id)
    }

    /// Removes the pending turn when it is still `input`; false when Codex already named it, or
    /// another turn took its place.
    pub fn take_pending_root_turn(
        &mut self,
        native_thread_id: &str,
        input: &Arc<ProviderAdapterV2TurnInput>,
    ) -> bool {
        let pending = self
            .pending_root_turns
            .get(native_thread_id)
            .is_some_and(|pending| Arc::ptr_eq(pending, input));
        if pending {
            self.pending_root_turns.remove(native_thread_id);
        }
        pending
    }

    /// `registerRootTurn`. A `queued` turn has been accepted and does not run yet.
    pub fn register_root_turn(
        &mut self,
        input: Arc<ProviderAdapterV2TurnInput>,
        native_turn_id: &str,
        started_at: String,
        queued: bool,
    ) {
        if self.is_active(native_turn_id) {
            return;
        }
        if let Some(native_thread_id) = native_thread_id_of(&input.provider_thread)
            && self.forget_starting_servers(native_thread_id)
        {
            self.report_startup_phase();
        }
        let continuation = native_thread_id_of(&input.provider_thread)
            .and_then(|native_thread_id| self.capacity_continuations.remove(native_thread_id));
        let context = Arc::new(TurnContext::of_root(
            input,
            native_turn_id,
            started_at,
            self.continuations.is_some(),
            queued.then(Signal::new),
        ));
        self.begin_turn(&context);
        self.turns.active.insert(
            native_turn_id.to_owned(),
            ActiveTurn::new(Arc::clone(&context)),
        );
        self.limited_items.remove(context.provider_thread_id());
        if let Some(continuation) = continuation {
            self.adopt_capacity_retry(continuation, native_turn_id);
        }
        self.emit(context.updated(context.record("running", None)));
        self.remember_root_thread(&context.provider_thread);
        self.emit_mcp_startup_failures(native_turn_id);
    }

    /// `beginTurnTokenUsage` and `endSessionApprovalsOnModeChange`.
    fn begin_turn(&mut self, context: &TurnContext) {
        let Some(native_thread_id) = context.native_thread_id() else {
            return;
        };
        let native_turn_id = &context.native_turn_id;
        let usage = self
            .usage_by_thread
            .entry(native_thread_id.to_owned())
            .or_default();
        if usage.active_turn_id.as_ref() != Some(native_turn_id) {
            usage.by_turn_id.clear();
            usage.active_turn_id = Some(native_turn_id.clone());
            usage.accumulator(native_turn_id);
        }
        self.end_session_approvals_on_mode_change(
            native_thread_id,
            context.input.runtime_policy.runtime_mode,
        );
    }

    /// `turn/started`. It can come before the answer to `turn/start`.
    pub fn turn_started(&mut self, payload: &Value) {
        let turn = &payload["turn"];
        let (Some(native_thread_id), Some(native_turn_id)) =
            (text_of(payload, "threadId"), text_of(turn, "id"))
        else {
            return;
        };
        if let Some(turn) = self.turns.active.get(native_turn_id) {
            if let Some(start) = &turn.context.native_start {
                start.set();
            }
            return;
        }
        let started_at = &turn["startedAt"];
        match self.pending_root_turns.remove(native_thread_id) {
            Some(input) => {
                self.register_root_turn(input, native_turn_id, codex_timestamp(started_at), false);
            }
            None => self.unrequested_turn_started(native_thread_id, native_turn_id, started_at),
        }
    }

    /// The usage accumulation of `thread/tokenUsage/updated`, which counts even without a turn.
    pub fn accumulate_token_usage(&mut self, payload: &Value) {
        let (Some(native_thread_id), Some(turn_id)) =
            (text_of(payload, "threadId"), text_of(payload, "turnId"))
        else {
            return;
        };
        if let Ok(usage) =
            serde_json::from_value::<CodexThreadTokenUsage>(payload["tokenUsage"].clone())
        {
            self.usage_by_thread
                .entry(native_thread_id.to_owned())
                .or_default()
                .accumulate(turn_id, &usage);
        }
    }

    /// The event of `thread/tokenUsage/updated`.
    pub fn token_usage_updated(&mut self, turn_id: &str, token_usage: &Value) {
        let Some(turn) = self.turns.active.get(turn_id) else {
            return;
        };
        let mut record = turn.context.record("running", None);
        record["tokenUsage"] = codex_provider_turn_token_usage(token_usage, &now_iso());
        self.emit(turn.context.updated(record));
    }

    /// `turn/completed`. `waits_for_wake` says whether a delegated task will wake the thread, for a
    /// turn that is held for a goal.
    pub fn turn_completed(&mut self, payload: &Value, waits_for_wake: bool) {
        let native_turn = &payload["turn"];
        if let Some(native_thread_id) = text_of(payload, "threadId")
            && self.threads_awaiting_context.remove(native_thread_id)
            && let Some(context) = self.additional_context.get(native_thread_id)
        {
            self.chore(Chore::RestoreContext {
                native_thread_id: native_thread_id.to_owned(),
                context: context.clone(),
            });
        }
        let Some(turn_id) = text_of(native_turn, "id").filter(|id| self.is_active(id)) else {
            return;
        };
        let Some(status) = text_of(native_turn, "status").and_then(map_codex_turn_status) else {
            return;
        };
        let stopped = status == "completed" && self.interrupting.contains(turn_id);
        let completed_at = codex_timestamp(&native_turn["completedAt"]);
        let error = &native_turn["error"];
        if status == "failed" && self.retry_at_capacity(turn_id, &completed_at, error) {
            return;
        }
        self.finalize_turn(
            turn_id,
            if stopped { "interrupted" } else { status },
            &completed_at,
            error,
            waits_for_wake,
            false,
        );
    }

    /// `finalizeCodexTurn`. With `continue_run` the turn ends and its run goes on in another.
    fn finalize_turn(
        &mut self,
        turn_id: &str,
        status: &str,
        completed_at: &str,
        error: &Value,
        waits_for_wake: bool,
        continue_run: bool,
    ) {
        if status != "completed"
            && !continue_run
            && let Some(turn) = self.turns.active.get(turn_id)
        {
            let run = self.run_turns(&turn.context);
            self.terminalized_non_completed
                .extend(run.iter().map(|turn| turn.native_turn_id.clone()));
        }
        let holds_for_goal = status == "completed" && self.holds_for_goal(turn_id);
        for update in self.agent_message_deltas.flush_turn(turn_id) {
            self.emit_agent_message(&update);
        }
        for update in self.reasoning_deltas.flush_turn(turn_id) {
            self.emit_reasoning(&update);
        }
        for update in self.plan_deltas.flush_turn(turn_id) {
            self.emit_proposed_plan(&update);
        }
        self.reasoning_parts.retain(|part| part.turn_id != turn_id);

        let Some(mut turn) = self.turns.active.remove(turn_id) else {
            return;
        };
        turn.file_change_kinds.clear();
        let retry = turn.retry.take();
        if let Some(retry) = &retry
            && !continue_run
        {
            self.end_retry(&turn, retry, status, completed_at);
        }
        turn.settle_compactions(&self.events, status, completed_at);
        turn.settle_images(&self.events, status == "completed");
        let context = Arc::clone(&turn.context);
        let native_thread_id = context.native_thread_id().unwrap_or_default().to_owned();
        let model = self.reported_turn_model(&native_thread_id, turn_id);
        let usage = self
            .usage_by_thread
            .entry(native_thread_id.clone())
            .or_default()
            .complete(turn_id, status == "completed", model.as_deref());
        let mut record = context.record(status, Some(completed_at));
        record["turnTokenUsage"] = json!(usage);
        if let Some(model) = model {
            record["model"] = json!(model);
        }
        let held_record = if holds_for_goal {
            Some(record)
        } else {
            self.emit(context.updated(record));
            None
        };
        self.settle_child_turn(&context, status, completed_at);
        let running_commands = turn.running_commands.clone();
        turn.settle_tools(&self.events, status, completed_at);
        let ends_run = context.subagent.is_none() && !continue_run;
        // A held goal samples once its run settles.
        let suggests = ends_run && status == "completed" && held_record.is_none();
        if ends_run {
            let terminal = self.root_terminal(&turn, status, completed_at, error, retry.as_ref());
            match (terminal, held_record) {
                (TurnTerminal::Settled(terminal), Some(record)) => {
                    self.hold_run(&context, terminal, record, waits_for_wake);
                }
                (terminal, _) => self.end_root(&context, terminal),
            }
        }
        if suggests {
            self.chore(Chore::SamplePromptSuggestion {
                context: Arc::clone(&context),
            });
        }
        if !continue_run && let Some(next) = &turn.capacity_pending {
            next.settle(None);
        }
        if status == "completed" && turn.has_retained_work() {
            self.turns.settled.insert(turn_id.to_owned(), turn);
            if !running_commands.is_empty() {
                self.chore(Chore::SettleExitedCommands {
                    native_thread_id,
                    native_turn_id: turn_id.to_owned(),
                });
            }
        } else {
            if self.interrupting.contains(turn_id) && !running_commands.is_empty() {
                self.stopped_commands
                    .insert(turn_id.to_owned(), running_commands);
            }
            self.forget_turn(turn_id);
        }
        if let Some(start) = &context.native_start {
            start.set();
        }
        if let Some(waiter) = self.turn_waiters.get(turn_id) {
            waiter.set();
        }
        self.flush_deferred_terminals();
    }

    fn forget_turn(&mut self, turn_id: &str) {
        self.turns.settled.remove(turn_id);
        self.completed_final_answer_texts.remove(turn_id);
        self.final_answer_item_ids.remove(turn_id);
    }

    /// `releaseSettledTurnIfIdle`.
    fn release_settled_turn_if_idle(&mut self, turn_id: &str) {
        // A command of unknown outcome is no pending work, but its result still needs the turn.
        if self.turns.settled.get(turn_id).is_some_and(|turn| {
            !turn.has_retained_work() && turn.unknown_outcome_command_ids.is_empty()
        }) {
            self.forget_turn(turn_id);
        }
    }

    /// `hasPendingBackgroundWork`.
    pub fn has_pending_background_work(&self) -> bool {
        self.turns
            .all()
            .any(|turn| turn.has_retained_work() || !turn.running_tools.is_empty())
            || !self.stopped_commands.is_empty()
            || self
                .subagents
                .values()
                .any(|subagent| subagent.task["status"] == "running")
    }

    /// `hasPendingBackgroundWorkForThread`.
    pub fn has_pending_background_work_for(&self, provider_thread_id: &Value) -> bool {
        let roots: Vec<Arc<TurnContext>> = self
            .turns
            .all()
            .filter(|turn| turn.context.provider_thread["id"] == *provider_thread_id)
            .map(|turn| Arc::clone(&turn.context))
            .collect();
        self.turns.all().any(|turn| {
            let context = &turn.context;
            let child_runs = context.subagent.is_some() && self.is_active(&context.native_turn_id);
            (child_runs || turn.has_retained_work()) && self.in_lineage(&roots, context)
        })
    }

    // Items.

    fn note_agent_message(&mut self, turn_id: &str, item_id: &str, item: &Value) {
        if let Some(turn) = self.turns.active.get_mut(turn_id) {
            if let Some(phase) = text_of(item, "phase") {
                turn.message_phases
                    .insert(item_id.to_owned(), phase.to_owned());
            }
            if item["delivery"] == "async" {
                turn.async_message_ids.insert(item_id.to_owned());
            }
        }
        if is_final_answer(item) {
            let ids = self
                .final_answer_item_ids
                .entry(turn_id.to_owned())
                .or_default();
            if !ids.iter().any(|id| id == item_id) {
                ids.push(item_id.to_owned());
            }
        }
    }

    /// `item/agentMessage/delta`.
    pub fn agent_message_delta(&mut self, now_ms: u64, payload: &Value) {
        if let (Some(turn_id), Some(item_id), Some(delta)) = (
            text_of(payload, "turnId"),
            text_of(payload, "itemId"),
            text_of(payload, "delta"),
        ) {
            self.recovered(turn_id);
            self.agent_message_deltas
                .append(now_ms, turn_id, item_id, delta);
        }
    }

    /// The `emit` of `agentMessageDeltas`: Codex can send one final answer as several items, so
    /// only the first streams and a repeated text is dropped.
    fn emit_agent_message(&mut self, update: &ProviderTextDeltaUpdate) {
        let Some(turn) = self.turns.active.get_mut(&update.turn_id) else {
            return;
        };
        let final_answer = self
            .final_answer_item_ids
            .get(&update.turn_id)
            .filter(|ids| ids.contains(&update.item_id));
        if let Some(ids) = final_answer {
            let completed_texts = self
                .completed_final_answer_texts
                .get(&update.turn_id)
                .filter(|texts| !texts.is_empty());
            let dropped = if update.completed {
                completed_texts
                    .is_some_and(|texts| update.text.is_empty() || texts.contains(&update.text))
            } else {
                completed_texts.is_some() || ids.first() != Some(&update.item_id)
            };
            if dropped {
                return;
            }
        }
        let final_answer = final_answer.is_some();
        let artifacts = turn.agent_message(&update.item_id, &update.text, update.completed);
        artifacts.emit(&self.events, update.completed);
        if final_answer && update.completed {
            turn.images.answer = Some((update.item_id.clone(), update.text.clone()));
            self.completed_final_answer_texts
                .entry(update.turn_id.clone())
                .or_default()
                .insert(update.text.clone());
        }
    }

    /// `reasoningPartKey`.
    fn reasoning_part_key(
        &mut self,
        turn_id: &str,
        native_item_id: &str,
        stream: &'static str,
        index: usize,
    ) -> String {
        let key = json!([turn_id, native_item_id, stream, index]).to_string();
        if !self.reasoning_parts.iter().any(|part| part.key == key) {
            self.reasoning_parts.push(ReasoningPart {
                key: key.clone(),
                turn_id: turn_id.to_owned(),
                native_item_id: native_item_id.to_owned(),
                stream,
                index,
            });
        }
        key
    }

    /// `appendReasoning`: `item/reasoning/summaryTextDelta` and `item/reasoning/textDelta`.
    pub fn reasoning_delta(&mut self, now_ms: u64, payload: &Value, stream: &'static str) {
        let index = payload[if stream == "summary" {
            "summaryIndex"
        } else {
            "contentIndex"
        }]
        .as_u64()
        .and_then(|index| usize::try_from(index).ok());
        let (Some(turn_id), Some(item_id), Some(delta), Some(index)) = (
            text_of(payload, "turnId"),
            text_of(payload, "itemId"),
            text_of(payload, "delta"),
            index,
        ) else {
            return;
        };
        if delta.is_empty() || !self.is_active(turn_id) {
            return;
        }
        self.recovered(turn_id);
        let key = self.reasoning_part_key(turn_id, item_id, stream, index);
        // Reserve positions before delayed flushes so later tools stay after them.
        if let Some(turn) = self.turns.active.get_mut(turn_id) {
            turn.context.position(&key, None);
        }
        self.reasoning_deltas.append(now_ms, turn_id, &key, delta);
    }

    /// `completeReasoning`.
    fn complete_reasoning(&mut self, turn_id: &str, item_id: &str, item: &Value) {
        for stream in ["summary", "content"] {
            for index in 0..item[stream].as_array().map_or(0, Vec::len) {
                self.reasoning_part_key(turn_id, item_id, stream, index);
            }
        }
        let parts: Vec<(String, &'static str, usize)> = self
            .reasoning_parts
            .iter()
            .filter(|part| part.turn_id == turn_id && part.native_item_id == item_id)
            .map(|part| (part.key.clone(), part.stream, part.index))
            .collect();
        for (key, stream, index) in parts {
            let final_text = item[stream][index].as_str().filter(|text| !text.is_empty());
            let (update, _) = self
                .reasoning_deltas
                .complete(turn_id, &key, final_text, false);
            if let Some(update) = update {
                self.emit_reasoning(&update);
            }
            self.reasoning_parts.retain(|part| part.key != key);
        }
    }

    /// The `emit` of `reasoningDeltas`.
    fn emit_reasoning(&mut self, update: &ProviderTextDeltaUpdate) {
        let Some(part) = self
            .reasoning_parts
            .iter()
            .find(|part| part.key == update.item_id)
        else {
            return;
        };
        let native_item_ref = codex_native_item_ref(&part.native_item_id);
        let Some(turn) = self.turns.active.get_mut(&update.turn_id) else {
            return;
        };
        let AgentMessage {
            mut node,
            mut turn_item,
            ..
        } = turn.agent_message(&update.item_id, &update.text, update.completed);
        node["kind"] = json!("reasoning");
        turn_item["type"] = json!("reasoning");
        if let Some(fields) = turn_item.as_object_mut() {
            fields.shift_remove("messageId");
        }
        let interrupted = self.terminalized_non_completed.contains(&update.turn_id);
        for record in [&mut node, &mut turn_item] {
            record["nativeItemRef"] = native_item_ref.clone();
            if interrupted {
                record["status"] = json!("interrupted");
            }
        }
        self.emit(node_updated(node));
        self.emit(turn_item_updated(turn_item));
    }

    /// When the next flush of streamed text is due.
    pub fn next_flush_ms(&self) -> Option<u64> {
        [
            &self.agent_message_deltas,
            &self.reasoning_deltas,
            &self.plan_deltas,
        ]
        .into_iter()
        .filter_map(ProviderTextDeltaCoalescer::flush_due_at_ms)
        .min()
    }

    pub fn flush_text(&mut self, now_ms: u64) {
        for update in self.agent_message_deltas.flush_due(now_ms) {
            self.emit_agent_message(&update);
        }
        for update in self.reasoning_deltas.flush_due(now_ms) {
            self.emit_reasoning(&update);
        }
        for update in self.plan_deltas.flush_due(now_ms) {
            self.emit_proposed_plan(&update);
        }
    }
}

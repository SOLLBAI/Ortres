//! The root-turn part of the Claude session runtime (`makeClaudeAdapterV2` in
//! `apps/server/src/orchestration-v2/Adapters/ClaudeAdapterV2.ts`).
//!
//! One [`ClaudeSessionRuntime`] holds the state the TS adapter keeps per session for the turn it
//! runs: the active turn, its items and ordinals, the attachment budget and applied title per
//! native session, goals, and context-window bookkeeping. It takes the adapter's inputs
//! (`startTurn`, `interruptTurn`, the CLI's SDK messages, the query's exit) and queues the
//! `ProviderAdapterV2Event`s the TS adapter emits for them, in the same order and with the same
//! content. It does no I/O: the caller owns the CLI (P66, `claude_query_runner.rs`), offers the
//! prompt, sends the interrupt control request and drains [`ClaudeSessionRuntime::take_events`].
//!
//! Ported, and checked against event lists recorded from the TS adapter (see
//! `rust/fixtures/claude_session_runtime/README.md`):
//! - `startTurn` for a user prompt: `provider_turn.updated` (running), then the attachment budget's
//!   `provider_thread.updated`, with `withAdapterNativeMetadata` and the applied session title;
//! - root assistant snapshots: thinking blocks as completed `reasoning` items, the pre-tool update
//!   some models write as thinking, text as assistant node/message/item, executed model, native
//!   message cursor, context usage (`emitContextUsage`), rate-limit and sign-in evidence;
//! - root tool calls (`ensureToolCallStarted`, `buildToolCallArtifacts`, `settleToolCall`) for
//!   command, file-change, web-search and dynamic tools;
//! - informational notices, goals (`trackClaudeGoal`), prompt suggestions, session-clearing init;
//! - `result`: fallback reply text, usage-limit and sign-in failures, `finalizeActiveTurn` with
//!   `normalizeClaudeTurnTokenUsage`, the provider thread and `turn.terminal`;
//! - `interruptTurn` and the query's exit (`finalizeActiveTurnAfterQueryExit`): interrupted, or
//!   failed with the CLI's exit status.
//! - `canUseTool` approvals and `AskUserQuestion` (`claude_session_runtime_requests.rs`): P58's
//!   plan, the request's node, runtime request and turn item, `respondToRuntimeRequest` and
//!   `cancelWithdrawnRequest`.
//! - root `stream_event` frames (`claude_session_runtime_stream.rs`): `message_start` and
//!   `message_delta` usage (with the prompt cache's expiry), streamed thinking and text through the
//!   P50 coalescers with their timed flushes, snapshots that complete streamed blocks, the
//!   completed or cut-off streams at the turn's end, and the `connecting` startup phase.
//! - prompt-echo gating (`claude_session_runtime_echo.rs`): root frames held until the CLI echoes
//!   the prompt's uuid, results of other turns dropped, `command_lifecycle` acknowledgements, and
//!   a prompt that completes without a turn.
//! - plan projections (`claude_session_runtime_plans.rs`): a root `TodoWrite` list and
//!   `ExitPlanMode`'s proposed plan, superseding the thread's previous plan of that kind.
//! - provider retries (`claude_session_runtime_retry.rs`): `api_retry` items, recovery, and the
//!   retry a failed turn carries.
//! - steers (`claude_session_runtime_steers.rs`): `steerTurn`, acceptance by echo or prompt
//!   lifecycle, steering aborts, results held for an unread steer, and steers settled with the
//!   turn.
//! - the bypass-downgrade notice of a Full access turn run with approval checks.
//! - the stall budgets (`claude_session_runtime_watch.rs`): an unanswered request or a retry
//!   that outlasts `PROVIDER_RETRY_BUDGET_MS` stops the turn and fails it.
//! - subagents (`claude_session_runtime_subagents.rs`): `Agent` launches, `task_*` frames,
//!   frames with a `parent_tool_use_id` projected into the subagent's child thread (held until
//!   the subagent is known), subagent models and results, and subagents that end with their
//!   process.
//! - compaction (`claude_session_runtime_compaction.rs`): the `compaction` item from
//!   `status: compacting` to its result status and `compact_boundary`, context usage after it,
//!   `conversation_reset`, `/compact`'s synthetic reply, and a usage-limited `/compact`.
//! - wake buffers and continuation turns (`claude_session_runtime_wake.rs`): frames of a turn
//!   Claude runs on its own are buffered, a continuation is requested
//!   ([`ClaudeSessionRuntime::take_continuation_requests`]), and the continuation turn replays
//!   them.
//! - the usage-limit notice of a blocked `rate_limit_event`.
//!
//! - background work (`claude_session_runtime_background.rs`): the roster of opaque tasks, Monitors,
//!   scheduled wakeups, and the reports a wake owes the agent.
//! - workflow members (`claude_session_runtime_workflow.rs`): child threads projected from progress
//!   snapshots and the members' transcripts.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::Path;

use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::adapter_event::{
    FailedTurnStatus, MessageUpdated, NodeUpdated, OrchestrationV2ProviderFailure,
    OrchestrationV2ProviderFailureClass, PromptSuggestionUpdated, ProviderAdapterV2Event,
    ProviderThreadUpdated, ProviderTurnUpdated, SettledTurnStatus, ThreadDisposition,
    TurnItemUpdated, TurnTerminal, TurnTerminalFailed, TurnTerminalSettled,
};
use crate::antigravity_edit_patch::{
    StructuredPatchHunk, format_patch_between, structured_patch_hunks,
};
use crate::claude_message_text::{
    GoalChange, ProviderGoal, assistant_text_from_sdk_message, claude_writes_updates_as_thinking,
    is_claude_goal_acknowledgement, next_claude_goal, normalize_claude_result_text,
    normalize_claude_session_title, result_text_from_sdk_message,
};
use crate::claude_plan_steps::{
    ClaudeTaskList, claude_focus_requested_pane_plugin, claude_todo_steps,
};
use crate::claude_query_options::{
    ClaudeRuntimeQueryPolicy, permission_mode_for_claude_runtime_policy,
};
use crate::claude_result::{
    ClaudePromptEchoMode, ClaudeTerminalStatus, claude_rewritten_version,
    is_claude_task_notification_origin_result, terminal_status_from_result,
};
use crate::claude_result_failure::{
    claude_usage_limit_reset_at, is_claude_credits_required_result, iso_from_epoch_ms,
    provider_failure_from_result,
};
use crate::claude_subagent_text::claude_command_output_text;
use crate::claude_tool_input::{
    ClaudeNativeToolInput, ClaudeToolClassification, ClaudeToolItemType,
    classify_claude_native_tool, command_input_from_claude_tool, file_name_from_claude_tool,
    first_string_input_field,
};
use crate::claude_tool_result::{
    ClaudeNativeToolOutput, claude_native_tool_output_text, claude_native_tool_output_value,
    claude_tool_non_execution_kind, claude_tool_result_entries_from_message,
    claude_tool_use_blocks_from_assistant_message, is_claude_tool_result_error,
    parent_tool_use_id_from_sdk_message, tool_name_from_claude_tool_result,
    web_search_patterns_from_claude_tool, web_search_results_from_claude_output,
};
use crate::claude_turn_usage::{
    ClaudeLedgerUsage, ClaudeModelLedger, ClaudeTurnObservations, RuntimeTurnState,
    add_claude_ledger_usage, claude_ledger_delta, claude_model_ledger,
    claude_reported_context_windows, normalize_claude_turn_token_usage,
};
use crate::mcp_tool_presentation::{McpToolPresentationInput, mcp_tool_presentation};
use crate::provider_failure::{RetryTurnItemStatus, encode_uri_component};
use crate::provider_failure_text::{ProviderFailureInput, make_provider_failure};
use crate::text_delta_coalescer::{ProviderTextDeltaCoalescer, ProviderTextDeltaUpdate};
use crate::tool_activity::dynamic_tool_title;
use crate::tool_activity_presentation::{format_read_tool_label, format_search_tool_label};
use crate::tool_activity_types::McpToolPresentation;

/// `CLAUDE_PROVIDER`.
pub const CLAUDE_PROVIDER: &str = "claudeAgent";

/// `CLAUDE_QUERY_ENDED_BEFORE_TURN_DETAIL`.
pub const CLAUDE_QUERY_ENDED_BEFORE_TURN_DETAIL: &str =
    "Claude provider query ended before the turn could start.";

const WEB_FETCH_SNIPPET_MAX_CHARS: usize = 8_000;
const CLAUDE_AUTO_COMPACT_RESERVE_TOKENS: i64 = 33_000;
const CLAUDE_SYNTHETIC_MODEL: &str = "<synthetic>";
const CLAUDE_USAGE_LIMIT_HINT: &str =
    "Claude usage limit reached. Send the message again once the limit resets.";

/// What the runtime needs from the adapter around it.
pub trait ClaudeSessionHost {
    /// `DateTime.now`, in milliseconds since 1970.
    fn now_ms(&mut self) -> i64;
    /// `scopedLimitNames.overageIncluded`: the account's name for the models its 7-day
    /// overage-included limit covers, when known.
    fn overage_included_limit_name(&self) -> Option<String> {
        None
    }
    /// `resolveClaudeCatalogContextWindowTokens(modelCatalog, modelSelection)`.
    fn catalog_context_window(&self, model_selection: &Value) -> Option<u64>;
    /// `compileClaudeModelSelection(modelSelection, modelCatalog).apiModelId`.
    fn api_model_id(&self, model_selection: &Value) -> String;
    /// `resolveClaudeReportedModelSlug(modelCatalog, reported)`.
    fn reported_model_slug(&self, reported: &str) -> String;
    /// `new URL(url).href`, or `None` when the URL does not parse (MCP tool icons).
    fn href(&self, url: &str) -> Option<String>;
    /// `randomUuidV4`, for the ids `IdAllocator` allocates (runtime requests).
    fn random_uuid(&mut self) -> String;
    /// `resolveClaudeModelSlug(modelCatalog, slugOrAlias)` (`canonicalClaudeSubagentModel`).
    fn model_slug(&self, slug_or_alias: &str) -> String;
    /// Whether the catalog's `effort` option of `model` offers `effort`
    /// (`claudeSubagentModelSelection`).
    fn offers_effort(&self, model: &str, effort: &str) -> bool;
    /// `readSubagentTranscriptEffort`: the effort Claude recorded in the subagent's transcript
    /// (`<config>/projects/*/<native thread>/subagents/agent-<task>.jsonl`), if it can be read.
    /// `completed` subagents may still be flushing their first reply.
    fn subagent_transcript_effort(
        &mut self,
        cwd: Option<&str>,
        native_thread_id: &str,
        task_id: &str,
        completed: bool,
    ) -> Option<String>;
    /// `readClaudeTaskList`: the task list Claude Code persists for the native session, if it can
    /// be read.
    fn read_task_list(
        &mut self,
        cwd: Option<&str>,
        native_thread_id: &str,
    ) -> Option<ClaudeTaskList>;
    /// Whether the transcript of a completed subagent exists but holds no reply yet: Claude may
    /// still be flushing it (`readSubagentTranscriptEffort`'s retry).
    fn subagent_transcript_awaits_reply(
        &mut self,
        _cwd: Option<&str>,
        _native_thread_id: &str,
        _task_id: &str,
    ) -> bool {
        false
    }
    /// `readWorkflowAgentTranscript`: the complete lines a workflow member's transcript gained
    /// since `cursor`, if it can be read.
    fn read_workflow_transcript(
        &mut self,
        _transcript_dir: &str,
        _agent_id: &str,
        _cursor: &ClaudeTranscriptCursor,
        _metadata: &ClaudeTranscriptMetadata,
    ) -> Option<ClaudeTranscriptRead> {
        None
    }
    /// `customClaudeApiEndpointHost` of the base URL Claude Code uses in `cwd`.
    fn custom_api_endpoint_host(&self, _cwd: Option<&str>) -> Option<String> {
        None
    }
}

/// The parts of the turn's `ClaudeRuntimeQueryPolicy` the session reads
/// (`claude_runtime_query_policy_for_runtime_policy`, computed by whoever builds the query
/// options; `From<&ClaudeRuntimeQueryPolicy>` takes them).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClaudeTurnQueryPolicy {
    /// `permissionMode`.
    pub permission_mode: String,
    /// `installPermissionCallback`.
    pub install_permission_callback: bool,
}

impl From<&ClaudeRuntimeQueryPolicy> for ClaudeTurnQueryPolicy {
    fn from(policy: &ClaudeRuntimeQueryPolicy) -> Self {
        Self {
            permission_mode: policy.permission_mode.to_owned(),
            install_permission_callback: policy.install_permission_callback,
        }
    }
}

/// The bytes and pages the turn's prompt reserved from the native session's attachment budget
/// (`reserveClaudePdfBudget` plus what `makeClaudeUserMessageWithAttachments` and
/// `withClaudeAppContext` added). Building the prompt is the caller's job.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClaudePromptReservation {
    pub bytes: u64,
    pub pages: u64,
}

impl ClaudePromptReservation {
    /// The reservation of a plain-text prompt with no attachments, skills or app context:
    /// `Buffer.byteLength(encodeClaudeJson(text))`.
    pub fn plain_text(text: &str) -> Self {
        Self {
            bytes: u64::try_from(js_json_string(text).len()).unwrap_or(u64::MAX),
            pages: 0,
        }
    }
}

/// The input of [`ClaudeSessionRuntime::start_turn`].
#[derive(Debug, Clone)]
pub struct ClaudeTurnStart {
    /// `ProviderAdapterV2TurnInput`, as orchestration sent it.
    pub input: Value,
    pub prompt: ClaudePromptReservation,
    /// The turn's query policy (`context.queryPolicy`).
    pub query_policy: ClaudeTurnQueryPolicy,
    /// The outcome of `renameSession(appThread.title)` when
    /// [`ClaudeSessionRuntime::session_title_needs_rename`] asked for one; `None` otherwise.
    pub session_title_renamed: Option<bool>,
    /// The uuid the caller drew (`random.uuidV4()`) for the prompt's SDK user message. The turn
    /// holds root output until the CLI echoes it (prompt-echo gating); `None` gates nothing.
    pub prompt_uuid: Option<String>,
}

/// How the CLI's message stream ended (`finalizeActiveTurnAfterQueryExit`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ClaudeQueryExit {
    /// `Cause.squash(cause)`, as the JSON `makeProviderFailure` reads; `None` for a clean end.
    pub cause: Option<Value>,
    /// `claudeProcessExitFailure(cause)`: `(message, code)`, see
    /// `ClaudeSessionError::process_exit_failure`.
    pub process_exit: Option<(String, String)>,
}

/// `ProviderAdapterProtocolError`s the runtime raises.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ClaudeSessionRuntimeError {
    #[error("{detail}")]
    Protocol {
        detail: String,
        reason: Option<&'static str>,
    },
    #[error("{0}")]
    InvalidInput(String),
    /// A part of the TS adapter this runtime does not port yet.
    #[error("not ported yet: {0}")]
    Unsupported(&'static str),
}

fn protocol(detail: String) -> ClaudeSessionRuntimeError {
    ClaudeSessionRuntimeError::Protocol {
        detail,
        reason: None,
    }
}

/// `makeClaudeAttachmentBudget` (pending reservations are committed at once here).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct AttachmentBudget {
    pages: u64,
    bytes: u64,
}

/// The live query the session's turns run on (`ClaudeLiveQueryContext`).
#[derive(Debug, Clone)]
struct LiveQuery {
    /// Tells queries apart (`liveQuery` identity in TS).
    id: u64,
    native_thread_id: String,
    stopping: bool,
    last_turn: Option<String>,
    model_ledger: Option<ClaudeModelLedger>,
    /// `permissionMode`: the opened mode, then what `init` and `status` frames report.
    permission_mode: Option<String>,
    /// The query policy of the last turn started on this query.
    query_policy: Option<ClaudeTurnQueryPolicy>,
    /// `context.input.runtimePolicy` of the last turn started on this query.
    input_runtime_policy: Option<Value>,
    /// `promptEchoMode`: how this CLI echoes prompt uuids, learned from its first echo.
    prompt_echo_mode: ClaudePromptEchoMode,
    /// `claudeCodeVersion`, from the process's first `init`.
    claude_code_version: Option<String>,
    /// `subagentsFromEarlierProcesses`, by generation: running subagents another process ran.
    earlier_subagents: HashSet<u64>,
}

#[derive(Debug, Clone)]
struct ToolCall {
    native_item_id: String,
    tool_name: String,
    /// The app thread, run and root node the call belongs to: the turn's, or a subagent's child
    /// thread (no run) for calls a subagent made (`ActiveClaudeToolCall`).
    thread_id: String,
    run_id: Option<String>,
    root_node_id: String,
    classification: ClaudeToolClassification,
    input: ClaudeNativeToolInput,
    ordinal: u64,
    started_at: i64,
    presentation: Option<McpToolPresentation>,
}

#[derive(Debug, Clone)]
struct ReasoningBlock {
    started_at: i64,
    ordinal: u64,
    text: String,
}

#[derive(Debug, Clone)]
struct LastThinking {
    message_id: String,
    item_id: String,
    text: String,
    follows_thinking: bool,
}

#[derive(Debug, Clone)]
struct StreamUsage {
    message_id: String,
    usage: Option<Value>,
    /// `requestedAt`: set by `message_start`, which marks the request start.
    requested_at: Option<i64>,
}

/// A streamed assistant text block (`assistant.streamItems`).
#[derive(Debug, Clone)]
struct StreamItem {
    item_id: String,
    started_at: i64,
    /// `"completed"`, or `"interrupted"` once the turn cut it off.
    status: &'static str,
    /// The completed text, once its block stopped.
    text: Option<String>,
}

#[derive(Debug, Clone)]
struct AssistantRateLimit {
    limit_type: Option<String>,
    reset_at: Option<String>,
}

/// `ActiveClaudeTurnContext`, for the parts ported here.
#[derive(Debug, Clone)]
struct TurnContext {
    thread_id: String,
    run_id: String,
    run_ordinal: u64,
    root_node_id: String,
    attempt_id: String,
    provider_thread: Value,
    provider_thread_id: String,
    model_selection: Value,
    cwd: Option<String>,
    native_thread_id: String,
    native_turn_id: String,
    provider_turn_id: String,
    provider_turn_ordinal: u64,
    started_at: i64,
    native_message_cursor: Option<String>,
    executed_model: Option<String>,
    item_ordinals: HashMap<String, u64>,
    // assistant
    fallback_text: String,
    fallback_native_item_id: String,
    emitted_native_item_ids: HashSet<String>,
    snapshot_text_block_index: HashMap<String, u64>,
    notice_texts: HashSet<String>,
    // reasoning
    reasoning_snapshots: HashSet<String>,
    snapshot_thinking_block_index: HashMap<String, u64>,
    reasoning_blocks: HashMap<String, ReasoningBlock>,
    last_thinking: Option<LastThinking>,
    stream_usage: Option<StreamUsage>,
    /// `reasoning.messageId`: the streamed message's id, from `message_start`.
    stream_message_id: Option<String>,
    /// `reasoning.streamBlocks` / `assistant.streamBlocks`: stream block index to item id.
    reasoning_stream_blocks: HashMap<u64, String>,
    assistant_stream_blocks: HashMap<u64, String>,
    /// `reasoning.nextBlockIndex` / `assistant.nextBlockIndex`, by message id.
    reasoning_next_block_index: HashMap<String, u64>,
    assistant_next_block_index: HashMap<String, u64>,
    /// Insertion-ordered `assistant.streamItems`.
    stream_items: Vec<StreamItem>,
    compaction_tokens: Option<u64>,
    /// Insertion-ordered, like the JS `Map`.
    tool_calls: Vec<ToolCall>,
    announced_usage_limits: HashSet<String>,
    authentication_failure_message: Option<String>,
    rejected_rate_limit_types: BTreeSet<String>,
    /// Insertion-ordered `rateLimitResetTimes`.
    rate_limit_reset_times: Vec<(String, Option<String>)>,
    latest_assistant_rate_limit: Option<AssistantRateLimit>,
    /// First-seen order, no duplicates.
    root_models: Vec<String>,
    continuation: bool,
    /// `context.input.runtimePolicy`.
    input_runtime_policy: Option<Value>,
    query_policy: ClaudeTurnQueryPolicy,
    /// Prompt-echo gating (`claude_session_runtime_echo.rs`).
    echo: echo::PromptEcho,
    /// `planIds`: plan ids by projection item id.
    plan_ids: HashMap<String, String>,
    /// `assistant.lastReply`: the root reply the latest assistant frame carried.
    last_reply: Option<LastReply>,
    /// `assistant.earlierFallbackText`: fallback text of results a steer superseded.
    earlier_fallback_text: String,
    /// Steers (`claude_session_runtime_steers.rs`).
    steers: steers::TurnSteers,
    /// The turn's entry of `providerRetries`.
    provider_retry: Option<retry::ProviderRetryState>,
    /// `unansweredRequestSince`: when the CLI last reported a request nothing answered yet.
    unanswered_request_since: Option<i64>,
    /// `retryBudgetFailure`: the failure a stalled turn settles with once stopped.
    retry_budget_failure: Option<OrchestrationV2ProviderFailure>,
    /// `context.input.appThread`, which subagent child threads inherit.
    app_thread: Value,
    /// The task ids of `subagentsByTaskId`, in insertion order.
    subagent_task_ids: Vec<String>,
    /// `subagentsByToolUseId`: task ids by launching tool use.
    subagent_tool_use_ids: HashMap<String, String>,
    /// `ignoredTaskIds`: tasks that are not subagents.
    ignored_task_ids: HashSet<String>,
    /// The `compaction` item of a compaction still running, or completed by its status and
    /// waiting for its boundary.
    compaction: Option<Value>,
    /// `compactionFailure`: set while the latest compaction status reports a failure, with
    /// Claude's error text when it sent one.
    compaction_failure: Option<Option<String>>,
    /// `nativeSessionTitle`: what a `session_title_changed` frame reported; a `/rename` result
    /// applies it to the thread.
    native_session_title: Option<String>,
    /// Whether the turn's prompt is `/compact` (`isCompactionCommandMessage`).
    compact_prompt: bool,
    /// `nativeWakeStarted`: a continuation turn saw a root frame of its wake.
    native_wake_started: bool,
    /// `appContextOffered`: the app context the native session holds once this turn completes.
    app_context_offered: Option<session::ClaudeAppContext>,
    /// `autoCompactWindow`.
    auto_compact_window: String,
}

impl TurnContext {
    fn resolve_item_ordinal(&mut self, native_item_id: &str) -> u64 {
        if let Some(existing) = self.item_ordinals.get(native_item_id) {
            return *existing;
        }
        let next = u64::try_from(self.item_ordinals.len()).unwrap_or(u64::MAX);
        let ordinal = self
            .provider_turn_ordinal
            .saturating_mul(100)
            .saturating_add(next)
            .saturating_add(1);
        self.item_ordinals
            .insert(native_item_id.to_owned(), ordinal);
        ordinal
    }

    fn tool_call(&self, native_item_id: &str) -> Option<&ToolCall> {
        self.tool_calls
            .iter()
            .find(|call| call.native_item_id == native_item_id)
    }
}

/// `assistant.lastReply`.
#[derive(Debug, Clone)]
pub(super) struct LastReply {
    pub(super) native_item_id: String,
    pub(super) text: String,
    pub(super) started_at: i64,
}

/// A completed turn a later `prompt_suggestion` may belong to (`settledTurnByNativeThread`).
#[derive(Debug, Clone)]
struct SettledTurn {
    thread_id: String,
    run_id: String,
    continuation: bool,
    /// The settled turn's context, for subagent frames that arrive after it.
    context: Box<TurnContext>,
}

/// The session runtime. See the module documentation.
pub struct ClaudeSessionRuntime<H: ClaudeSessionHost> {
    host: H,
    provider_session_id: String,
    claude_config_dir: Option<String>,
    events: Vec<ProviderAdapterV2Event>,
    active: Option<TurnContext>,
    query: Option<LiveQuery>,
    interrupted_turns: BTreeSet<String>,
    last_provider_thread: HashMap<String, Value>,
    budgets: HashMap<String, AttachmentBudget>,
    applied_titles: HashMap<String, String>,
    goals: HashMap<String, Option<ProviderGoal>>,
    goal_checked_turns: HashSet<String>,
    cleared_native_sessions: HashMap<String, String>,
    settled_turns: HashMap<String, SettledTurn>,
    /// Adapter-wide in TS (`reportedContextWindows`).
    reported_context_windows: BTreeMap<String, u64>,
    reasoning_deltas: ProviderTextDeltaCoalescer,
    assistant_deltas: ProviderTextDeltaCoalescer,
    /// The session record (`providerSession(...)` in `openSession`), for startup-phase updates.
    provider_session: Option<Value>,
    /// `reportedStartupPhase`.
    reported_startup_phase: Option<String>,
    /// `connectingTurn`: the provider turn whose first API request is still unanswered.
    connecting_turn: Option<String>,
    /// `requestedTurns`: provider turns that already reported their first request.
    requested_turns: HashSet<String>,
    /// `pendingRuntimeRequests`, oldest first.
    pending_requests: Vec<requests::PendingRuntimeRequest>,
    /// Permission requests waiting for a turn to open before they can show their card.
    held_permissions: Vec<requests::HeldPermissionRequest>,
    /// MCP elicitations waiting for a turn to open before they can show their card.
    held_elicitations: Vec<requests::HeldElicitation>,
    /// Answers for held requests that resolved at once when their turn opened.
    deferred_answers: Vec<requests::ClaudeRequestAnswer>,
    /// `mcpElicitationSessionGrants`.
    elicitation_grants: HashSet<String>,
    /// `latestPlanByKind`, keyed `<threadId>:<kind>`.
    latest_plan_by_kind: HashMap<String, Value>,
    /// `heldProposedPlansByToolUseId`.
    held_proposed_plans: HashMap<String, String>,
    /// `taskListsByNativeThread`; `None` for a store that could not be read.
    task_lists: HashMap<String, Option<ClaudeTaskList>>,
    /// The apps of finished MCP tool calls whose result is still to be handled.
    mcp_apps: HashMap<String, Value>,
    /// MCP servers whose sign-in the next result announces.
    mcp_sign_ins: Vec<String>,
    blocked_by_pane: bool,
    /// `announcedBypassDowngrades`: app threads already told, oldest first (at most 1000).
    announced_bypass_downgrades: VecDeque<String>,
    next_query_id: u64,
    /// The prompt-echo mode each query learned, for steers of a query that has ended.
    query_echo_modes: HashMap<u64, ClaudePromptEchoMode>,
    /// `steeredTurns`.
    steered_turns: HashSet<String>,
    /// Subagents (`claude_session_runtime_subagents.rs`).
    subagents: subagents::SessionSubagents,
    /// The context of the turn finalized last (a closed query's `lastTurn`).
    last_finalized: Option<Box<TurnContext>>,
    /// The attachment budget committed when a compaction started (`budget.compacting`).
    compacting_budgets: HashMap<String, AttachmentBudget>,
    wakes: wake::SessionWakes,
    /// `deliveredAppContext`: app context in each native session's history, until it compacts.
    delivered_app_context: HashMap<String, session::ClaudeAppContext>,
    /// The auto-compact window of the next turn.
    auto_compact_window: String,
    background: background::SessionBackground,
    /// The arrival time of the frame handled now, when the caller waited before it.
    frame_time: Option<i64>,
    output_tails: Vec<ClaudeTaskOutputTail>,
}

impl<H: ClaudeSessionHost> ClaudeSessionRuntime<H> {
    /// `provider_session_id` is the session's id (`session.id`); `claude_config_dir` is the
    /// instance's `CLAUDE_CONFIG_DIR`, which the sign-in failure names.
    pub fn new(host: H, provider_session_id: String, claude_config_dir: Option<String>) -> Self {
        Self {
            host,
            provider_session_id,
            claude_config_dir,
            events: Vec::new(),
            active: None,
            query: None,
            interrupted_turns: BTreeSet::new(),
            last_provider_thread: HashMap::new(),
            budgets: HashMap::new(),
            applied_titles: HashMap::new(),
            goals: HashMap::new(),
            goal_checked_turns: HashSet::new(),
            cleared_native_sessions: HashMap::new(),
            settled_turns: HashMap::new(),
            reported_context_windows: BTreeMap::new(),
            reasoning_deltas: ProviderTextDeltaCoalescer::new(50),
            assistant_deltas: ProviderTextDeltaCoalescer::new(50),
            provider_session: None,
            reported_startup_phase: None,
            connecting_turn: None,
            requested_turns: HashSet::new(),
            pending_requests: Vec::new(),
            held_permissions: Vec::new(),
            held_elicitations: Vec::new(),
            deferred_answers: Vec::new(),
            elicitation_grants: HashSet::new(),
            latest_plan_by_kind: HashMap::new(),
            held_proposed_plans: HashMap::new(),
            task_lists: HashMap::new(),
            mcp_apps: HashMap::new(),
            mcp_sign_ins: Vec::new(),
            blocked_by_pane: false,
            announced_bypass_downgrades: VecDeque::new(),
            next_query_id: 0,
            query_echo_modes: HashMap::new(),
            steered_turns: HashSet::new(),
            subagents: subagents::SessionSubagents::default(),
            last_finalized: None,
            compacting_budgets: HashMap::new(),
            wakes: wake::SessionWakes::default(),
            delivered_app_context: HashMap::new(),
            auto_compact_window: String::new(),
            background: background::SessionBackground::default(),
            frame_time: None,
            output_tails: Vec::new(),
        }
    }

    pub fn host(&self) -> &H {
        &self.host
    }

    pub fn host_mut(&mut self) -> &mut H {
        &mut self.host
    }

    /// The events queued since the last call, in emission order.
    pub fn take_events(&mut self) -> Vec<ProviderAdapterV2Event> {
        std::mem::take(&mut self.events)
    }

    /// The provider turn id of the active turn, if any.
    pub fn active_provider_turn_id(&self) -> Option<&str> {
        self.active
            .as_ref()
            .map(|context| context.provider_turn_id.as_str())
    }

    /// A query was opened for `native_thread_id` (`openQuery`) with the query options'
    /// `permission_mode`. It replaces any earlier one, which the caller settled.
    pub fn open_query(&mut self, native_thread_id: &str, permission_mode: Option<&str>) {
        self.reset_background_state(native_thread_id, Some("active"), false);
        self.next_query_id += 1;
        let id = self.next_query_id;
        self.query_echo_modes
            .insert(id, ClaudePromptEchoMode::Unknown);
        self.query = Some(LiveQuery {
            id,
            native_thread_id: native_thread_id.to_owned(),
            stopping: false,
            last_turn: None,
            // A fresh process starts an empty ledger, so its first result is all growth.
            model_ledger: Some(ClaudeModelLedger::new()),
            permission_mode: permission_mode.map(str::to_owned),
            query_policy: None,
            input_runtime_policy: None,
            prompt_echo_mode: ClaudePromptEchoMode::Unknown,
            claude_code_version: None,
            earlier_subagents: self
                .subagents
                .iter()
                .filter(|(_, subagent)| subagent.status() == "running")
                .map(|(_, subagent)| subagent.generation)
                .collect(),
        });
    }

    /// Whether `startTurn` would rename the native session to `title` (`applySessionTitle`).
    pub fn session_title_needs_rename(&self, native_thread_id: &str, title: &str) -> bool {
        self.applied_titles
            .get(native_thread_id)
            .is_none_or(|applied| applied != title)
    }

    // -----------------------------------------------------------------------------------------
    // Emission
    // -----------------------------------------------------------------------------------------

    fn now(&mut self) -> i64 {
        self.frame_time.unwrap_or_else(|| self.host.now_ms())
    }

    /// `withAdapterNativeMetadata`.
    fn with_adapter_native_metadata(
        &self,
        provider_thread: &Value,
        native_thread_id: &str,
    ) -> Value {
        let budget = self.budgets.get(native_thread_id);
        let applied = self.applied_titles.get(native_thread_id);
        let recorded_title = provider_thread
            .get("nativeMetadata")
            .and_then(|metadata| metadata.get("title"));
        if budget.is_none() && applied.is_none() && recorded_title.is_none() {
            return provider_thread.clone();
        }
        let mut metadata = provider_thread
            .get("nativeMetadata")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        if let Some(budget) = budget {
            metadata.insert(
                "claudeAttachmentBudget".to_owned(),
                json!({ "bytesUsed": budget.bytes, "pagesUsed": budget.pages }),
            );
        }
        if let Some(applied) = applied {
            metadata.insert(
                "title".to_owned(),
                normalize_claude_session_title(Some(applied)).map_or(Value::Null, Value::String),
            );
        } else if recorded_title.is_some() {
            metadata.insert("title".to_owned(), Value::Null);
        }
        let mut thread = provider_thread.clone();
        if let Some(object) = thread.as_object_mut() {
            object.insert("nativeMetadata".to_owned(), Value::Object(metadata));
        }
        thread
    }

    /// `emitProviderEvent` for `provider_thread.updated`.
    fn emit_provider_thread(
        &mut self,
        provider_thread: Value,
        pending_background_work: Option<bool>,
    ) {
        let native_thread_id = native_thread_id_of(&provider_thread).unwrap_or_default();
        let mut thread = self.with_adapter_native_metadata(&provider_thread, &native_thread_id);
        if let Some(native_session_id) = self.cleared_native_sessions.get(&native_thread_id)
            && let Some(object) = thread.as_object_mut()
        {
            object.insert(
                "nativeThreadRef".to_owned(),
                json!({ "driver": CLAUDE_PROVIDER, "nativeId": native_session_id, "strength": "strong" }),
            );
            object.insert("nativeConversationHeadRef".to_owned(), Value::Null);
        }
        self.events
            .push(ProviderAdapterV2Event::ProviderThreadUpdated(
                ProviderThreadUpdated {
                    driver: CLAUDE_PROVIDER.to_owned(),
                    provider_thread: thread,
                    pending_background_work,
                    session_scoped: None,
                    retained_native_turn_ids: None,
                },
            ));
    }

    fn emit_turn_item(&mut self, turn_item: Value) {
        self.events
            .push(ProviderAdapterV2Event::TurnItemUpdated(TurnItemUpdated {
                driver: CLAUDE_PROVIDER.to_owned(),
                turn_item,
                session_scoped: None,
            }));
    }

    fn emit_node(&mut self, node: Value) {
        self.events
            .push(ProviderAdapterV2Event::NodeUpdated(NodeUpdated {
                driver: CLAUDE_PROVIDER.to_owned(),
                node,
            }));
    }

    fn emit_provider_turn(&mut self, thread_id: Option<String>, provider_turn: Value) {
        self.events
            .push(ProviderAdapterV2Event::ProviderTurnUpdated(
                ProviderTurnUpdated {
                    driver: CLAUDE_PROVIDER.to_owned(),
                    thread_id,
                    provider_turn,
                    retained_runtime_request_ids: None,
                },
            ));
    }

    /// `rememberProviderThread`.
    fn remember_provider_thread(&mut self, provider_thread: &Value) {
        let Some(native_thread_id) = native_thread_id_of(provider_thread) else {
            return;
        };
        let enriched = self.with_adapter_native_metadata(provider_thread, &native_thread_id);
        self.last_provider_thread.insert(native_thread_id, enriched);
    }

    /// `persistAttachmentBudget`.
    fn persist_attachment_budget(&mut self, native_thread_id: &str) {
        let Some(provider_thread) = self.last_provider_thread.get(native_thread_id).cloned() else {
            return;
        };
        let active = self
            .active
            .as_ref()
            .is_some_and(|context| context.native_thread_id == native_thread_id);
        let now = self.now();
        let mut thread = provider_thread;
        if let Some(object) = thread.as_object_mut() {
            if active {
                object.insert("status".to_owned(), json!("active"));
            }
            object.insert("updatedAt".to_owned(), json!(iso(now)));
        }
        self.emit_provider_thread(thread, None);
    }

    // -----------------------------------------------------------------------------------------
    // startTurn
    // -----------------------------------------------------------------------------------------

    /// `startTurn`. The caller opened the query ([`Self::open_query`]) and offers the prompt once
    /// this returns. A continuation turn (a provider-created message) offers no prompt: it replays
    /// the wake buffer as its output, and can settle before this returns.
    pub fn start_turn(&mut self, start: ClaudeTurnStart) -> Result<(), ClaudeSessionRuntimeError> {
        let input = start.input;
        let started_at = self.now();
        let native_thread_id = self.prepare_turn(&input)?;
        let provider_thread = input
            .get("providerThread")
            .cloned()
            .ok_or_else(|| ClaudeSessionRuntimeError::InvalidInput("providerThread".into()))?;
        let provider_thread_id = required_str(&provider_thread, "id")?;
        let continuation = is_claude_provider_continuation_turn(&input);
        let resume = input.get("resume") == Some(&Value::Bool(true));
        let attempt_id = required_str(&input, "attemptId")?;
        let native_turn_id = format!("turn:{attempt_id}");
        let provider_turn_id = derive_id(&[
            "provider-turn",
            "provider",
            CLAUDE_PROVIDER,
            "native-turn",
            &native_turn_id,
        ]);
        // applySessionTitle
        if let Some(title) = input
            .get("appThread")
            .and_then(|thread| thread.get("title"))
            .and_then(Value::as_str)
            && self.session_title_needs_rename(&native_thread_id, title)
        {
            if start.session_title_renamed == Some(true) {
                self.applied_titles
                    .insert(native_thread_id.clone(), title.to_owned());
            } else {
                self.applied_titles.remove(&native_thread_id);
            }
            if let Some(remembered) = self.last_provider_thread.get(&native_thread_id).cloned() {
                self.remember_provider_thread(&remembered);
            }
        }

        let query_policy = start.query_policy;
        let input_runtime_policy = input.get("runtimePolicy").cloned();
        if let Some(query) = self.query.as_mut() {
            query.query_policy = Some(query_policy.clone());
            query.input_runtime_policy = input_runtime_policy.clone();
        }
        let mut context = TurnContext {
            thread_id: required_str(&input, "threadId")?,
            run_id: required_str(&input, "runId")?,
            run_ordinal: required_u64(&input, "runOrdinal")?,
            root_node_id: required_str(&input, "rootNodeId")?,
            attempt_id,
            provider_thread_id,
            model_selection: input.get("modelSelection").cloned().unwrap_or(Value::Null),
            cwd: input
                .get("runtimePolicy")
                .and_then(|policy| policy.get("cwd"))
                .and_then(Value::as_str)
                .map(str::to_owned),
            provider_thread,
            native_thread_id: native_thread_id.clone(),
            fallback_native_item_id: format!("assistant:{}", required_str(&input, "runId")?),
            native_turn_id,
            provider_turn_id,
            provider_turn_ordinal: required_u64(&input, "providerTurnOrdinal")?,
            started_at,
            native_message_cursor: None,
            executed_model: None,
            item_ordinals: HashMap::new(),
            fallback_text: String::new(),
            emitted_native_item_ids: HashSet::new(),
            snapshot_text_block_index: HashMap::new(),
            notice_texts: HashSet::new(),
            reasoning_snapshots: HashSet::new(),
            snapshot_thinking_block_index: HashMap::new(),
            reasoning_blocks: HashMap::new(),
            last_thinking: None,
            stream_usage: None,
            stream_message_id: None,
            reasoning_stream_blocks: HashMap::new(),
            assistant_stream_blocks: HashMap::new(),
            reasoning_next_block_index: HashMap::new(),
            assistant_next_block_index: HashMap::new(),
            stream_items: Vec::new(),
            compaction_tokens: None,
            tool_calls: Vec::new(),
            announced_usage_limits: HashSet::new(),
            authentication_failure_message: None,
            rejected_rate_limit_types: BTreeSet::new(),
            rate_limit_reset_times: Vec::new(),
            latest_assistant_rate_limit: None,
            root_models: Vec::new(),
            continuation,
            input_runtime_policy,
            query_policy,
            // A continuation offers no prompt, and a resumed turn's prompt was already recorded:
            // there is no echo to wait for.
            echo: echo::PromptEcho::new(
                if continuation {
                    None
                } else {
                    start.prompt_uuid
                },
                continuation || resume,
            ),
            plan_ids: HashMap::new(),
            provider_retry: None,
            unanswered_request_since: None,
            retry_budget_failure: None,
            last_reply: None,
            earlier_fallback_text: String::new(),
            steers: steers::TurnSteers::default(),
            app_thread: input.get("appThread").cloned().unwrap_or(Value::Null),
            subagent_task_ids: Vec::new(),
            subagent_tool_use_ids: HashMap::new(),
            ignored_task_ids: HashSet::new(),
            compaction: None,
            compaction_failure: None,
            native_session_title: None,
            compact_prompt: compaction::is_compaction_command_message(input.get("message")),
            native_wake_started: false,
            app_context_offered: None,
            auto_compact_window: self.auto_compact_window.clone(),
        };

        // attachTurn
        let attached = match &mut self.query {
            Some(query) if query.native_thread_id == native_thread_id && !query.stopping => {
                query.last_turn = Some(context.provider_turn_id.clone());
                true
            }
            _ => false,
        };
        if !attached {
            return Err(protocol(CLAUDE_QUERY_ENDED_BEFORE_TURN_DETAIL.to_owned()));
        }
        let requested_mode = input
            .get("runtimePolicy")
            .and_then(permission_mode_for_claude_runtime_policy);
        if !continuation
            && requested_mode == Some("bypassPermissions")
            && context.query_policy.permission_mode != "bypassPermissions"
            && !self
                .announced_bypass_downgrades
                .contains(&context.thread_id)
        {
            self.announced_bypass_downgrades
                .push_back(context.thread_id.clone());
            if self.announced_bypass_downgrades.len() > 1000 {
                self.announced_bypass_downgrades.pop_front();
            }
            self.emit_bypass_downgrade_notice(&mut context);
        }
        let running = provider_turn_payload(&context, "running", None);
        self.remember_turn_route(
            &native_thread_id,
            &context.thread_id,
            &context.provider_thread_id,
        );
        self.active = Some(context);
        self.emit_provider_turn(None, running);
        if continuation || resume {
            // Transcript reads suspend replay; the buffer is applied before later frames.
            self.drain_wake_buffer(&native_thread_id, resume);
        }
        // A permission request that arrived while no turn was open shows in the turn that opened now.
        self.process_held_permissions(&native_thread_id);
        self.process_held_elicitations(&native_thread_id);
        if continuation {
            // No prompt is offered; the reservation's scope still persists the budget.
            self.persist_attachment_budget(&native_thread_id);
            return Ok(());
        }
        if self
            .active
            .as_ref()
            .is_none_or(|context| context.native_thread_id != native_thread_id)
        {
            // The buffer settled the resumed turn; its prompt is not offered.
            self.persist_attachment_budget(&native_thread_id);
            return Ok(());
        }
        self.background.start_user_turn(&native_thread_id);
        // offer: the reservation is committed, then the reservation's scope persists the budget.
        if let Some(budget) = self.budgets.get_mut(&native_thread_id) {
            budget.bytes = budget.bytes.saturating_add(start.prompt.bytes);
            budget.pages = budget.pages.saturating_add(start.prompt.pages);
        }
        self.persist_attachment_budget(&native_thread_id);
        Ok(())
    }

    // -----------------------------------------------------------------------------------------
    // interruptTurn and the query's exit
    // -----------------------------------------------------------------------------------------

    /// `interruptTurn` for the active turn. On `Ok`, the caller sends the SDK interrupt control
    /// request, closes the query, and reports its end with [`Self::query_exited`], which settles
    /// the turn as `interrupted`. A restart request without an active turn has none to interrupt:
    /// the caller closes the thread's query and calls [`Self::reset_idle_thread`].
    pub fn interrupt_turn(&mut self, input: &Value) -> Result<(), ClaudeSessionRuntimeError> {
        let provider_thread_id = input
            .get("providerThread")
            .and_then(|thread| thread.get("id"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let provider_turn_id = required_str(input, "providerTurnId")?;
        if self.query.is_none() {
            return Err(protocol(format!(
                "Claude provider thread {provider_thread_id} has no live query."
            )));
        }
        if self.active_provider_turn_id() != Some(provider_turn_id.as_str()) {
            return Err(protocol(format!(
                "Claude provider turn {provider_turn_id} is not the active turn."
            )));
        }
        self.interrupted_turns.insert(provider_turn_id);
        Ok(())
    }

    /// Forgets the wakes and background work of a native thread no process runs any more.
    pub fn reset_idle_thread(&mut self, native_thread_id: &str) {
        self.clear_wake_state(native_thread_id);
        self.reset_background_state(native_thread_id, Some("idle"), false);
    }

    /// The query's message stream ended (`finalizeActiveTurnAfterQueryExit`).
    pub fn query_exited(&mut self, exit: ClaudeQueryExit) {
        if self.query.is_none() {
            return;
        }
        if self.holds_frames_for_echo() {
            self.release_held_root_frames();
        }
        self.withdraw_requests();
        self.mcp_apps.clear();
        let Some(query) = self.query.take() else {
            return;
        };
        let Some(last_turn) = query.last_turn else {
            return;
        };
        let interrupted = query.stopping || self.interrupted_turns.contains(&last_turn);
        let closing = self.closing_subagents(&query.native_thread_id, |subagent| {
            !query.earlier_subagents.contains(&subagent.generation)
        });
        if self.active_provider_turn_id() == Some(last_turn.as_str()) {
            let failure = if interrupted {
                None
            } else {
                let (message, code) = match &exit.process_exit {
                    Some((message, code)) => (Some(message.as_str()), Some(code.as_str())),
                    None => (None, None),
                };
                Some(make_provider_failure(&ProviderFailureInput {
                    cause: exit.cause.as_ref(),
                    message,
                    code,
                    class: Some(OrchestrationV2ProviderFailureClass::TransportError),
                    retryable: None,
                    reset_at: None,
                }))
            };
            let completed_at = self.now();
            self.finalize_active_turn(
                if interrupted {
                    RuntimeTurnState::Interrupted
                } else {
                    RuntimeTurnState::Failed
                },
                completed_at,
                failure,
                None,
            );
        } else {
            self.reset_background_state(&query.native_thread_id, None, !interrupted);
        }
        // The closed query's subagents end with it.
        if let Some(mut context) = self
            .last_finalized
            .as_deref()
            .filter(|context| context.provider_turn_id == last_turn)
            .cloned()
        {
            self.end_subagents_of_closed_query(&mut context, &closing, interrupted);
            self.restore_settled_turn(context.clone());
            self.last_finalized = Some(Box::new(context));
        }
        self.interrupted_turns.remove(&last_turn);
        if let Some(settled) = self
            .settled_turns
            .get(&query.native_thread_id)
            .map(|settled| settled.context.as_ref().clone())
        {
            self.end_subagent_calls_of_closed_query(
                &settled,
                if query.stopping {
                    "interrupted"
                } else {
                    "failed"
                },
            );
        }
    }

    // -----------------------------------------------------------------------------------------
    // SDK messages
    // -----------------------------------------------------------------------------------------

    /// One SDK message from the CLI: the read loop's bookkeeping, then `handleSdkMessage`.
    pub fn handle_message(&mut self, message: &Value) {
        let Some(query) = &mut self.query else {
            return;
        };
        let message_type = str_field(message, "type");
        let subtype = str_field(message, "subtype");
        if message_type == Some("system")
            && subtype == Some("init")
            && let Some(session_id) = str_field(message, "session_id")
            && !session_id.is_empty()
            && session_id != query.native_thread_id
        {
            self.cleared_native_sessions
                .insert(query.native_thread_id.clone(), session_id.to_owned());
        }
        if message_type == Some("system")
            && matches!(subtype, Some("init" | "status"))
            && let Some(mode) = str_field(message, "permissionMode")
        {
            query.permission_mode = Some(mode.to_owned());
        }
        if message_type == Some("system")
            && subtype == Some("init")
            && query.claude_code_version.is_none()
        {
            query.claude_code_version =
                str_field(message, "claude_code_version").map(str::to_owned);
        }
        let mut reports_new_context_window = false;
        let mut result_ledger_usage = None;
        if message_type == Some("result") {
            let model_usage = message.get("modelUsage").cloned().unwrap_or(Value::Null);
            let ledger = claude_model_ledger(&model_usage);
            let growth = claude_ledger_delta(query.model_ledger.as_ref(), ledger.as_ref());
            result_ledger_usage = growth;
            query.model_ledger = if growth.is_none() && query.model_ledger.is_some() {
                None
            } else {
                ledger
            };
            for (model, window) in claude_reported_context_windows(&model_usage) {
                if self.reported_context_windows.get(&model) == Some(&window) {
                    continue;
                }
                self.reported_context_windows.insert(model, window);
                reports_new_context_window = true;
            }
        }
        self.handle_gated_message(message, reports_new_context_window, result_ledger_usage);
    }

    /// `handleRoutedSdkMessage`: frames held for a subagent are handled once its `task_*`
    /// frame names it, around the frame itself.
    pub(super) fn handle_routed(
        &mut self,
        message: &Value,
        reports_new_context_window: bool,
        result_ledger_usage: Option<ClaudeLedgerUsage>,
    ) {
        let task_started = str_field(message, "type") == Some("system")
            && str_field(message, "subtype") == Some("task_started");
        if !task_started {
            for frame in self.take_releasable_subagent_frames(message) {
                self.handle_frame(&frame, false, None, true);
            }
        }
        self.handle_frame(
            message,
            reports_new_context_window,
            result_ledger_usage,
            false,
        );
        for frame in self.take_releasable_subagent_frames(message) {
            self.handle_frame(&frame, false, None, true);
        }
    }

    /// `handleSdkMessageFrame`. `replayed` frames were held for their subagent.
    fn handle_frame(
        &mut self,
        message: &Value,
        reports_new_context_window: bool,
        result_ledger_usage: Option<ClaudeLedgerUsage>,
        replayed: bool,
    ) {
        let Some(native_thread_id) = self
            .query
            .as_ref()
            .map(|query| query.native_thread_id.clone())
        else {
            return;
        };
        let message_type = str_field(message, "type").unwrap_or_default();
        if message_type == "prompt_suggestion" {
            self.handle_prompt_suggestion(&native_thread_id, message);
            return;
        }
        self.track_background_frame(&native_thread_id, message);
        // Update before routing because the idle wake gate reads this.
        self.note_nested_subagent_task(message);
        if message_type == "rate_limit_event" {
            self.handle_rate_limit_event(message);
            return;
        }
        if self.active.is_some()
            && let Some(plugin) = claude_focus_requested_pane_plugin(message)
        {
            self.fail_focused_pane(&plugin);
            return;
        }
        let (mut context, active) = match self.active.take() {
            Some(context) => (context, true),
            None => match self.take_settled_turn_for_subagent_frame(&native_thread_id, message) {
                Some(context) => (context, false),
                None => {
                    self.handle_frame_without_turn(&native_thread_id, message);
                    return;
                }
            },
        };
        let is_result =
            self.handle_frame_in(&mut context, active, &native_thread_id, message, replayed);
        if !active {
            self.restore_settled_turn(context);
            return;
        }
        self.active = Some(context);
        if is_result {
            self.handle_result(message, reports_new_context_window, result_ledger_usage);
        }
    }

    /// The body of `handleSdkMessageFrame` for a turn's context: the active turn's, or the
    /// settled turn a late subagent frame belongs to. Returns `true` for a result the active
    /// turn settles with.
    fn handle_frame_in(
        &mut self,
        context: &mut TurnContext,
        active: bool,
        native_thread_id: &str,
        message: &Value,
        replayed: bool,
    ) -> bool {
        let message_type = str_field(message, "type").unwrap_or_default();
        let subtype = str_field(message, "subtype");
        if active {
            self.track_request_lifecycle(context, message);
        }
        self.track_goal(native_thread_id, context, message);

        if message_type == "stream_event"
            && str_field(message, "parent_tool_use_id").is_none_or(str::is_empty)
        {
            self.handle_stream_event(context, message);
            return false;
        }
        let is_root_assistant = message_type == "assistant"
            && message.get("parent_tool_use_id").is_none_or(Value::is_null);
        let mut snapshot_text = stream::SnapshotText::default();
        if is_root_assistant {
            snapshot_text = self.apply_assistant_snapshot(context, message);
            if !replayed {
                self.apply_root_assistant_evidence(context, message);
            }
        }
        if self.apply_compaction_frame(context, message) {
            return false;
        }
        if message_type == "system"
            && (subtype == Some("model_refusal_fallback")
                || (subtype == Some("informational")
                    && str_field(message, "level") != Some("info")))
        {
            self.handle_notice(context, message);
            return false;
        }
        if message_type == "system" && subtype == Some("api_retry") {
            self.handle_api_retry(context, message);
            return false;
        }
        if message_type == "assistant"
            && !replayed
            && message
                .get("message")
                .and_then(|inner| inner.get("model"))
                .and_then(Value::as_str)
                != Some(CLAUDE_SYNTHETIC_MODEL)
        {
            self.complete_provider_retry(context);
        }
        if is_root_assistant && !replayed {
            self.apply_assistant_usage(context, message);
        }
        if self.apply_subagent_frame_start(context, message, replayed) {
            return false;
        }
        self.apply_native_rename(context, native_thread_id, message);
        self.start_tool_calls(context, message);
        self.settle_tool_results(context, message);
        if self.apply_subagent_assistant_output(context, message) {
            return false;
        }

        let assistant_text = assistant_text_from_sdk_message(message);
        if is_claude_goal_acknowledgement(message) {
            if let Some(text) = &assistant_text {
                context
                    .notice_texts
                    .insert(normalize_claude_result_text(&text.text));
            }
            return false;
        }
        // Claude Code echoes /compact's stdout ("Not enough messages to compact.") as a synthetic
        // assistant message. The compaction item reports that outcome; it is not a reply.
        if message_type == "assistant"
            && message.get("local_command_source").is_some()
            && context.compact_prompt
        {
            return false;
        }
        if let Some(text) = assistant_text
            && !text.text.is_empty()
        {
            let reply = if snapshot_text.streamed_reply.is_some() {
                snapshot_text.unstreamed.concat()
            } else {
                text.text
            };
            if !reply.is_empty()
                && let Some(started_at) =
                    self.emit_assistant_text_artifacts(context, &text.native_item_id, &reply)
            {
                context.last_reply = Some(LastReply {
                    native_item_id: text.native_item_id.clone(),
                    text: reply,
                    started_at,
                });
            }
            return false;
        }
        if message_type == "result"
            && is_claude_task_notification_origin_result(message)
            && !context.continuation
            && number_field(message, "num_turns") == Some(0.0)
        {
            return false;
        }
        if is_claude_task_notification_origin_result(message) && !context.continuation {
            self.background.take_wake_reports(native_thread_id);
        }
        let result_text = if message_type == "result"
            && ((subtype == Some("success") && message.get("is_error") == Some(&Value::Bool(true)))
                || terminal_status_from_result(message, None) == ClaudeTerminalStatus::Failed)
        {
            None
        } else {
            result_text_from_sdk_message(message)
        };
        if !(message_type == "result"
            && subtype == Some("success")
            && str_field(message, "local_command") == Some("compact"))
            && context.emitted_native_item_ids.is_empty()
            && context.fallback_text.is_empty()
            && let Some(result_text) = result_text
            && !result_text.text.is_empty()
            && !context.notice_texts.contains(&result_text.text)
            && !context
                .notice_texts
                .contains(&normalize_claude_result_text(&result_text.text))
        {
            context.fallback_text = result_text.text;
            context.fallback_native_item_id = result_text.native_item_id;
        }
        active && message_type == "result"
    }

    fn handle_prompt_suggestion(&mut self, native_thread_id: &str, message: &Value) {
        let text = message
            .get("suggestion")
            .and_then(Value::as_str)
            .map(js_trim)
            .unwrap_or_default();
        let Some(settled) = self.settled_turns.get(native_thread_id) else {
            return;
        };
        if settled.continuation || text.is_empty() || self.active.is_some() {
            return;
        }
        let event = ProviderAdapterV2Event::PromptSuggestionUpdated(PromptSuggestionUpdated {
            driver: CLAUDE_PROVIDER.to_owned(),
            thread_id: settled.thread_id.clone(),
            run_id: settled.run_id.clone(),
            text: text.to_owned(),
        });
        self.events.push(event);
    }

    fn handle_rate_limit_event(&mut self, message: &Value) {
        let Some(info) = message
            .get("rate_limit_info")
            .filter(|info| is_truthy(info))
        else {
            return;
        };
        let Some(context) = self.active.as_mut() else {
            if let Some(native_thread_id) = self
                .query
                .as_ref()
                .map(|query| query.native_thread_id.clone())
            {
                self.buffer_wake_message(&native_thread_id, message);
            }
            return;
        };
        let overage_allowed = overage_allowed(info);
        let status = str_field(info, "status");
        let non_resetting = is_claude_non_resetting_rate_limit(info);
        let blocked = status == Some("rejected") && !overage_allowed && !non_resetting;
        let limit_type = info
            .get("rateLimitType")
            .filter(|value| !value.is_null())
            .map_or_else(|| "unknown".to_owned(), js_string);
        if blocked {
            context.rejected_rate_limit_types.insert(limit_type.clone());
            let reset_at =
                claude_usage_limit_reset_at(info.get("resetsAt").unwrap_or(&Value::Null));
            match context
                .rate_limit_reset_times
                .iter_mut()
                .find(|(kind, _)| *kind == limit_type)
            {
                Some(entry) => entry.1 = reset_at,
                None => context
                    .rate_limit_reset_times
                    .push((limit_type.clone(), reset_at)),
            }
            let limit_key = format!(
                "{limit_type}:{}",
                info.get("resetsAt")
                    .filter(|value| !value.is_null())
                    .map_or_else(|| "unknown".to_owned(), js_string)
            );
            // Claude Code names the window or overage state of a plan limit. Without either, the
            // frame can be a credits error or a brief API limit, and neither pauses the turn.
            let plan_limit =
                info.get("rateLimitType").is_some() || info.get("overageStatus").is_some();
            if plan_limit && context.announced_usage_limits.insert(limit_key.clone()) {
                let now = self.host.now_ms();
                let names = self.host.overage_included_limit_name();
                let notice = describe_claude_usage_limit(info, now, names.as_deref());
                let native_item_id =
                    format!("usage-limit:{}:{limit_key}", context.provider_turn_id);
                let ordinal = context.resolve_item_ordinal(&native_item_id);
                let item = json!({
                    "id": derive_id(&["turn-item", "provider", CLAUDE_PROVIDER, "native-item", &native_item_id]),
                    "threadId": context.thread_id,
                    "runId": context.run_id,
                    "nodeId": context.root_node_id,
                    "providerThreadId": context.provider_thread_id,
                    "providerTurnId": context.provider_turn_id,
                    "nativeItemRef": native_ref(&native_item_id, "weak"),
                    "parentItemId": null,
                    "ordinal": ordinal,
                    "type": "system_notice",
                    "status": "completed",
                    "title": notice,
                    "message": notice,
                    "startedAt": iso(now),
                    "completedAt": iso(now),
                    "updatedAt": iso(now),
                });
                self.emit_turn_item(item);
            }
        } else if matches!(status, Some("allowed" | "allowed_warning")) || overage_allowed {
            context.rejected_rate_limit_types.remove(&limit_type);
            context
                .rate_limit_reset_times
                .retain(|(kind, _)| *kind != limit_type);
        }
    }

    /// `trackClaudeGoal`.
    fn track_goal(&mut self, native_thread_id: &str, context: &TurnContext, message: &Value) {
        let current = self.goals.get(native_thread_id).cloned().flatten();
        if current.as_ref().is_some_and(|goal| goal.status == "active")
            && str_field(message, "type") == Some("assistant")
            && message.get("parent_tool_use_id").is_none_or(Value::is_null)
            && message
                .get("message")
                .and_then(|inner| inner.get("model"))
                .and_then(Value::as_str)
                != Some(CLAUDE_SYNTHETIC_MODEL)
        {
            self.goal_checked_turns
                .insert(context.provider_turn_id.clone());
        }
        let next = match next_claude_goal(current.as_ref(), message) {
            GoalChange::Unchanged => return,
            GoalChange::Cleared => None,
            GoalChange::Set(goal) => Some(goal),
        };
        if next == current {
            return;
        }
        self.goals.insert(native_thread_id.to_owned(), next.clone());
        let Some(provider_thread) = self.last_provider_thread.get(native_thread_id).cloned() else {
            return;
        };
        let now = self.now();
        let mut updated = provider_thread;
        if let Some(object) = updated.as_object_mut() {
            object.insert("goal".to_owned(), goal_json(next.as_ref()));
            object.insert("updatedAt".to_owned(), json!(iso(now)));
        }
        self.remember_provider_thread(&updated);
        self.emit_provider_thread(updated, None);
    }

    /// The snapshot pass over a root assistant message's blocks: thinking blocks, and the
    /// pre-tool update some models write as thinking.
    fn apply_assistant_snapshot(
        &mut self,
        context: &mut TurnContext,
        message: &Value,
    ) -> stream::SnapshotText {
        let mut snapshot_text = stream::SnapshotText::default();
        let uuid = str_field(message, "uuid").unwrap_or_default().to_owned();
        if !context.reasoning_snapshots.insert(uuid.clone()) {
            return snapshot_text;
        }
        let message_id = message
            .get("message")
            .and_then(|inner| inner.get("id"))
            .map(js_string)
            .unwrap_or_default();
        let model = message
            .get("message")
            .and_then(|inner| inner.get("model"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let blocks = message
            .get("message")
            .and_then(|inner| inner.get("content"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for block in &blocks {
            let block_type = str_field(block, "type");
            if block_type == Some("text") {
                self.snapshot_text_block(context, &message_id, block, &mut snapshot_text);
            }
            if block_type != Some("thinking") {
                let update = context.last_thinking.take();
                if block_type == Some("tool_use")
                    && let Some(update) = update
                    && !js_trim(&update.text).is_empty()
                    && update.message_id == message_id
                    && update.follows_thinking
                    && claude_writes_updates_as_thinking(&model)
                {
                    self.emit_assistant_text_artifacts(context, &update.item_id, &update.text);
                }
                continue;
            }
            let index_slot = context
                .snapshot_thinking_block_index
                .entry(message_id.clone())
                .or_insert(0);
            let index = *index_slot;
            *index_slot += 1;
            let item_id = format!("{message_id}:thinking:{index}");
            self.ensure_reasoning_block(context, &item_id);
            let thinking = block
                .get("thinking")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let final_text = if thinking.is_empty() {
                context
                    .reasoning_blocks
                    .get(&item_id)
                    .map(|block| block.text.clone())
                    .filter(|text| !text.is_empty())
            } else {
                Some(thinking.to_owned())
            };
            let (update, completed_text) = self.reasoning_deltas.complete(
                &context.native_turn_id,
                &item_id,
                final_text.as_deref(),
                false,
            );
            if let Some(update) = update {
                self.emit_reasoning_update(context, &update);
            }
            let follows_thinking = context
                .last_thinking
                .as_ref()
                .is_some_and(|previous| previous.message_id == message_id);
            context.last_thinking = Some(LastThinking {
                message_id: message_id.clone(),
                item_id,
                text: completed_text,
                follows_thinking,
            });
        }
        // A repeated snapshot frame must not re-emit streamed text under its uuid.
        if snapshot_text.streamed_reply.is_some() && snapshot_text.unstreamed.concat().is_empty() {
            context.emitted_native_item_ids.insert(uuid);
        }
        snapshot_text
    }

    /// Root assistant evidence (`input.replayed !== true`): models, cursor, rate limit, sign-in.
    fn apply_root_assistant_evidence(&mut self, context: &mut TurnContext, message: &Value) {
        let model = message
            .get("message")
            .and_then(|inner| inner.get("model"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !model.is_empty() && model != CLAUDE_SYNTHETIC_MODEL {
            if !context.root_models.iter().any(|known| known == model) {
                context.root_models.push(model.to_owned());
            }
            context.executed_model = Some(self.host.reported_model_slug(model));
        }
        context.native_message_cursor = str_field(message, "uuid").map(str::to_owned);
        let error = str_field(message, "error");
        context.latest_assistant_rate_limit =
            (error == Some("rate_limit")).then_some(AssistantRateLimit {
                limit_type: None,
                reset_at: None,
            });
        if error == Some("rate_limit")
            && let Some(info) = blocked_assistant_rate_limit(message)
        {
            if is_claude_non_resetting_rate_limit(info) {
                context.latest_assistant_rate_limit = None;
            } else if !overage_allowed(info) {
                context.latest_assistant_rate_limit = Some(AssistantRateLimit {
                    limit_type: Some(
                        str_field(info, "rateLimitType")
                            .unwrap_or("unknown")
                            .to_owned(),
                    ),
                    reset_at: claude_usage_limit_reset_at(
                        info.get("resetsAt").unwrap_or(&Value::Null),
                    ),
                });
            }
        }
        if error == Some("authentication_failed") {
            context.authentication_failure_message = Some(claude_signed_out_message(
                self.claude_config_dir.as_deref(),
                &resolve_cwd(context.cwd.as_deref()),
            ));
        }
    }

    /// The assistant usage half of `handleSdkMessageFrame` (context usage from snapshots).
    fn apply_assistant_usage(&mut self, context: &mut TurnContext, message: &Value) {
        let inner = message.get("message").unwrap_or(&Value::Null);
        let model = inner.get("model").and_then(Value::as_str);
        let Some(snapshot_usage) = inner.get("usage").filter(|usage| !usage.is_null()) else {
            return;
        };
        if model == Some(CLAUDE_SYNTHETIC_MODEL) {
            return;
        }
        let message_id = inner.get("id").map(js_string).unwrap_or_default();
        match &mut context.stream_usage {
            Some(stream) if stream.message_id == message_id => {
                let replace = stream
                    .usage
                    .as_ref()
                    .is_some_and(|usage| claude_message_input_tokens(usage) == 0)
                    && claude_message_input_tokens(snapshot_usage) > 0;
                if replace {
                    let mut merged = snapshot_usage.clone();
                    let output = optional_usage_count(snapshot_usage.get("output_tokens"))
                        .unwrap_or(0)
                        .max(
                            stream
                                .usage
                                .as_ref()
                                .and_then(|usage| optional_usage_count(usage.get("output_tokens")))
                                .unwrap_or(0),
                        );
                    if let Some(object) = merged.as_object_mut() {
                        object.insert("output_tokens".to_owned(), json!(output));
                    }
                    stream.usage = Some(merged.clone());
                    self.emit_context_usage(context, ContextUsage::Message(&merged));
                }
            }
            _ => {
                context.stream_usage = Some(StreamUsage {
                    message_id,
                    usage: Some(snapshot_usage.clone()),
                    requested_at: None,
                });
                self.emit_context_usage(context, ContextUsage::Message(snapshot_usage));
            }
        }
    }

    /// The notice of a Full access turn that runs with approval checks because bypass
    /// permissions could not be confirmed.
    fn emit_bypass_downgrade_notice(&mut self, context: &mut TurnContext) {
        let native_item_id = format!("bypass-policy-downgrade:{}", context.provider_turn_id);
        let notice = "T3 could not confirm Claude bypass permissions here, so Full access is running with approval checks.";
        let ordinal = context.resolve_item_ordinal(&native_item_id);
        let started_at = iso(context.started_at);
        let item = json!({
            "id": derive_id(&["turn-item", "provider", CLAUDE_PROVIDER, "native-item", &native_item_id]),
            "threadId": context.thread_id,
            "runId": context.run_id,
            "nodeId": context.root_node_id,
            "providerThreadId": context.provider_thread_id,
            "providerTurnId": context.provider_turn_id,
            "nativeItemRef": native_ref(&native_item_id, "weak"),
            "parentItemId": null,
            "ordinal": ordinal,
            "type": "system_notice",
            "status": "completed",
            "title": notice,
            "message": notice,
            "startedAt": started_at,
            "completedAt": started_at,
            "updatedAt": started_at,
        });
        self.emit_turn_item(item);
    }

    fn handle_notice(&mut self, context: &mut TurnContext, message: &Value) {
        let content = message.get("content").map(js_string).unwrap_or_default();
        context.notice_texts.insert(content.clone());
        if str_field(message, "subtype") == Some("informational")
            && str_field(message, "level") == Some("notice")
            && content.starts_with("Stop says: ")
            && message.get("prevent_continuation") != Some(&Value::Bool(true))
        {
            return;
        }
        let now = self.now();
        let native_item_id = str_field(message, "uuid").unwrap_or_default().to_owned();
        let ordinal = context.resolve_item_ordinal(&native_item_id);
        let item = json!({
            "id": derive_id(&["turn-item", "provider", CLAUDE_PROVIDER, "native-item", &native_item_id]),
            "threadId": context.thread_id,
            "runId": context.run_id,
            "nodeId": context.root_node_id,
            "providerThreadId": context.provider_thread_id,
            "providerTurnId": context.provider_turn_id,
            "nativeItemRef": native_ref(&native_item_id, "strong"),
            "parentItemId": null,
            "ordinal": ordinal,
            "type": "system_notice",
            "status": "completed",
            "title": content,
            "message": content,
            "startedAt": iso(now),
            "completedAt": iso(now),
            "updatedAt": iso(now),
        });
        self.emit_turn_item(item);
    }

    fn start_tool_calls(&mut self, context: &mut TurnContext, message: &Value) {
        let presentations = self.tool_presentations(message);
        let parent = parent_tool_use_id_from_sdk_message(message);
        for tool_use in claude_tool_use_blocks_from_assistant_message(message) {
            let id = str_field(&tool_use, "id").unwrap_or_default().to_owned();
            let name = str_field(&tool_use, "name").unwrap_or_default().to_owned();
            let input =
                ClaudeNativeToolInput::from_value(tool_use.get("input").unwrap_or(&Value::Null));
            if name == "Agent" {
                // Agent calls project as subagents once their task starts.
                self.remember_subagent_launch(context, &id, &input, parent.as_deref());
                continue;
            }
            if name == "TodoWrite" && parent.is_none() {
                let steps = claude_todo_steps(&plans::native_tool_input_json(&input));
                self.emit_plan_projection(context, &id, plans::PlanProjection::TodoList(steps));
            }
            let presentation = presentations
                .get(&id)
                .cloned()
                .unwrap_or_else(|| self.named_tool_presentation(&name));
            self.ensure_tool_call_started(
                context,
                &id,
                &name,
                input,
                parent.as_deref(),
                Some(presentation),
            );
            if let Some(markdown) = self.held_proposed_plans.remove(&id) {
                self.emit_plan_projection(
                    context,
                    &id,
                    plans::PlanProjection::ProposedPlan(markdown),
                );
            }
        }
    }

    /// The presentation of a tool the CLI sent only the name of.
    fn named_tool_presentation(&self, name: &str) -> McpToolPresentation {
        let tool_name = json!(strip_claude_ai_mcp_prefix(name));
        mcp_tool_presentation(
            McpToolPresentationInput {
                tool_name: Some(&tool_name),
                ..McpToolPresentationInput::default()
            },
            &|url| self.host.href(url),
        )
    }

    /// `claudeToolPresentationsFromAssistantMessage`.
    fn tool_presentations(&self, message: &Value) -> HashMap<String, McpToolPresentation> {
        let mut presentations = HashMap::new();
        if str_field(message, "type") != Some("assistant") {
            return presentations;
        }
        let Some(meta) = message.get("tool_use_meta").and_then(Value::as_array) else {
            return presentations;
        };
        let names: HashMap<String, String> = claude_tool_use_blocks_from_assistant_message(message)
            .iter()
            .map(|tool| {
                (
                    str_field(tool, "id").unwrap_or_default().to_owned(),
                    strip_claude_ai_mcp_prefix(str_field(tool, "name").unwrap_or_default()),
                )
            })
            .collect();
        for entry in meta {
            if !entry.is_object() {
                continue;
            }
            let Some(id) = crate::mcp_tool_presentation::normalize_mcp_text(entry.get("id"), 512)
            else {
                continue;
            };
            let tool_name = names.get(&id).map(|name| json!(name));
            let presentation = mcp_tool_presentation(
                McpToolPresentationInput {
                    tool_name: tool_name.as_ref(),
                    title: entry.get("display_name"),
                    server_display_name: entry.get("server_display_name"),
                    icon_url: entry.get("icon_url"),
                    ..McpToolPresentationInput::default()
                },
                &|url| self.host.href(url),
            );
            presentations.insert(id, presentation);
        }
        presentations
    }

    /// `findToolCall`: a call of the turn, or one a subagent made.
    fn find_tool_call(&self, context: &TurnContext, native_item_id: &str) -> Option<ToolCall> {
        context
            .tool_call(native_item_id)
            .or_else(|| self.subagents.find_tool_call(native_item_id))
            .cloned()
    }

    /// Writes `call` back to its registry (`toolCallsFor`).
    fn replace_tool_call(&mut self, context: &mut TurnContext, call: ToolCall) {
        let registry = if call.run_id.is_none() {
            &mut self.subagents.tool_calls
        } else {
            &mut context.tool_calls
        };
        if let Some(known) = registry
            .iter_mut()
            .find(|known| known.native_item_id == call.native_item_id)
        {
            *known = call;
        }
    }

    /// `ensureToolCallStarted`. A call whose `parent_tool_use_id` names a known subagent starts
    /// in that subagent's child thread.
    fn ensure_tool_call_started(
        &mut self,
        context: &mut TurnContext,
        native_item_id: &str,
        tool_name: &str,
        tool_input: ClaudeNativeToolInput,
        parent_tool_use_id: Option<&str>,
        presentation: Option<McpToolPresentation>,
    ) {
        if let Some(mut existing) = self.find_tool_call(context, native_item_id) {
            // Permission callbacks can start calls before assistant frames provide their display
            // name and icon.
            let Some(presentation) = presentation else {
                return;
            };
            if existing.presentation.is_some() {
                return;
            }
            existing.presentation = Some(presentation);
            self.replace_tool_call(context, existing.clone());
            let updated_at = self.now();
            let (node, item) = build_tool_call_artifacts(
                Some(context),
                &existing,
                &ClaudeNativeToolOutput::None,
                "running",
                updated_at,
                None,
            );
            self.emit_node(node);
            self.emit_turn_item(item);
            return;
        }
        let subagent = parent_tool_use_id
            .and_then(|parent| self.resolve_subagent_by_tool_use_id(context, parent));
        let started_at = self.now();
        let call = ToolCall {
            native_item_id: native_item_id.to_owned(),
            tool_name: tool_name.to_owned(),
            thread_id: context.thread_id.clone(),
            run_id: Some(context.run_id.clone()),
            root_node_id: context.root_node_id.clone(),
            classification: classify_claude_native_tool(tool_name),
            input: tool_input,
            ordinal: 0,
            started_at,
            presentation,
        };
        if let Some(task_id) = subagent {
            self.start_subagent_tool_call(context, &task_id, call);
            return;
        }
        let call = ToolCall {
            ordinal: context.resolve_item_ordinal(native_item_id),
            ..call
        };
        context.tool_calls.push(call.clone());
        let (node, item) = build_tool_call_artifacts(
            Some(context),
            &call,
            &ClaudeNativeToolOutput::None,
            "running",
            started_at,
            None,
        );
        self.emit_node(node);
        self.emit_turn_item(item);
    }

    fn settle_tool_results(&mut self, context: &mut TurnContext, message: &Value) {
        let parent = parent_tool_use_id_from_sdk_message(message);
        for entry in claude_tool_result_entries_from_message(message) {
            let tool_use_id = str_field(&entry.tool_result, "tool_use_id")
                .unwrap_or_default()
                .to_owned();
            // A foreground fork's stream opens with a placeholder result for its own launch call.
            if parent.as_deref() == Some(tool_use_id.as_str()) {
                continue;
            }
            if self.apply_subagent_tool_result(context, &entry.tool_result, &entry.output) {
                continue;
            }
            if self.find_tool_call(context, &tool_use_id).is_none() {
                self.ensure_tool_call_started(
                    context,
                    &tool_use_id,
                    tool_name_from_claude_tool_result(&entry.tool_result),
                    ClaudeNativeToolInput::Record(Map::new()),
                    parent.as_deref(),
                    None,
                );
            }
            let Some(call) = self.find_tool_call(context, &tool_use_id) else {
                continue;
            };
            let shown = match self.mcp_apps.remove(&tool_use_id) {
                Some(value) => ClaudeNativeToolOutput::StructuredToolUseResult {
                    value,
                    fallback_value: None,
                },
                None if call.tool_name.starts_with("mcp__") => {
                    mcp::without_forged_mcp_app(&entry.output)
                }
                None => entry.output.clone(),
            };
            let completed_at = self.now();
            let non_execution = claude_tool_non_execution_kind(message, &tool_use_id);
            let stopped = non_execution.as_deref() == Some("user-rejected")
                && self.interrupted_turns.contains(&context.provider_turn_id);
            let status = tool_result_status(
                non_execution.as_deref(),
                is_claude_tool_result_error(&entry.tool_result),
                stopped,
            );
            let (node, item) = build_tool_call_artifacts(
                Some(context),
                &call,
                &shown,
                status,
                completed_at,
                non_execution.as_deref(),
            );
            self.emit_node(node);
            self.emit_turn_item(item);
            if call.run_id.is_none() {
                self.subagents
                    .tool_calls
                    .retain(|known| known.native_item_id != tool_use_id);
            } else {
                context
                    .tool_calls
                    .retain(|known| known.native_item_id != tool_use_id);
            }
            if non_execution.is_none() && !is_claude_tool_result_error(&entry.tool_result) {
                self.apply_task_tool(context, &call, &entry.output);
            }
        }
    }

    /// `ensureReasoningBlock`.
    fn ensure_reasoning_block(&mut self, context: &mut TurnContext, item_id: &str) {
        if context.reasoning_blocks.contains_key(item_id) {
            return;
        }
        let started_at = self.now();
        let ordinal = context.resolve_item_ordinal(item_id);
        context.reasoning_blocks.insert(
            item_id.to_owned(),
            ReasoningBlock {
                started_at,
                ordinal,
                text: String::new(),
            },
        );
    }

    /// The reasoning coalescer's `emit`.
    fn emit_reasoning_update(
        &mut self,
        context: &mut TurnContext,
        update: &ProviderTextDeltaUpdate,
    ) {
        if context.native_turn_id != update.turn_id || update.text.is_empty() {
            return;
        }
        let Some(block) = context.reasoning_blocks.get_mut(&update.item_id) else {
            return;
        };
        block.text = update.text.clone();
        let (started_at, ordinal) = (block.started_at, block.ordinal);
        let now = self.now();
        let item = json!({
            "id": derive_id(&["turn-item", "provider", CLAUDE_PROVIDER, "native-item", &update.item_id]),
            "threadId": context.thread_id,
            "runId": context.run_id,
            "nodeId": context.root_node_id,
            "providerThreadId": context.provider_thread_id,
            "providerTurnId": context.provider_turn_id,
            "nativeItemRef": native_ref(&update.item_id, "strong"),
            "parentItemId": null,
            "ordinal": ordinal,
            "type": "reasoning",
            "title": "Thinking",
            "text": update.text,
            "streaming": !update.completed,
            "status": if update.completed { "completed" } else { "running" },
            "startedAt": iso(started_at),
            "completedAt": if update.completed { json!(iso(now)) } else { Value::Null },
            "updatedAt": iso(now),
        });
        self.emit_turn_item(item);
    }

    /// `emitAssistantTextArtifacts`.
    fn emit_assistant_text_artifacts(
        &mut self,
        context: &mut TurnContext,
        native_item_id: &str,
        text: &str,
    ) -> Option<i64> {
        if !context
            .emitted_native_item_ids
            .insert(native_item_id.to_owned())
        {
            return None;
        }
        let now = self.now();
        self.publish_assistant_artifacts(context, native_item_id, text, now, now);
        Some(now)
    }

    /// `publishAssistantArtifacts` / `buildAssistantArtifacts` for a completed reply.
    fn publish_assistant_artifacts(
        &mut self,
        context: &mut TurnContext,
        native_item_id: &str,
        text: &str,
        started_at: i64,
        completed_at: i64,
    ) {
        self.publish_assistant_artifacts_with(
            context,
            native_item_id,
            text,
            "completed",
            started_at,
            completed_at,
            None,
            false,
        );
    }

    /// `publishAssistantArtifacts` with a `status` (`running` while it streams), the
    /// `createdAt` a streamed message keeps across updates, and `finalAnswer` (the
    /// `final_answer` phase of a reply held for a steer).
    #[allow(clippy::too_many_arguments)]
    fn publish_assistant_artifacts_with(
        &mut self,
        context: &mut TurnContext,
        native_item_id: &str,
        text: &str,
        status: &str,
        started_at: i64,
        completed_at: i64,
        created_at: Option<i64>,
        final_answer: bool,
    ) {
        let streaming = status == "running";
        let ended_at = if streaming {
            Value::Null
        } else {
            json!(iso(completed_at))
        };
        let ordinal = context.resolve_item_ordinal(native_item_id);
        let node_id = derive_id(&[
            "node",
            "provider",
            CLAUDE_PROVIDER,
            "native-item",
            native_item_id,
        ]);
        let message_id = derive_id(&[
            "message",
            "provider",
            CLAUDE_PROVIDER,
            "native-item",
            native_item_id,
        ]);
        let turn_item_id = derive_id(&[
            "turn-item",
            "provider",
            CLAUDE_PROVIDER,
            "native-item",
            native_item_id,
        ]);
        let node = json!({
            "id": node_id,
            "threadId": context.thread_id,
            "runId": context.run_id,
            "parentNodeId": context.root_node_id,
            "rootNodeId": context.root_node_id,
            "kind": "assistant_message",
            "status": status,
            "countsForRun": false,
            "providerThreadId": context.provider_thread_id,
            "providerTurnId": context.provider_turn_id,
            "nativeItemRef": native_ref(native_item_id, "strong"),
            "runtimeRequestId": null,
            "checkpointScopeId": null,
            "startedAt": iso(started_at),
            "completedAt": ended_at,
        });
        let message = json!({
            "createdBy": "agent",
            "creationSource": "provider",
            "id": message_id,
            "threadId": context.thread_id,
            "runId": context.run_id,
            "nodeId": node_id,
            "role": "assistant",
            "text": text,
            "attachments": [],
            "streaming": streaming,
            "createdAt": iso(created_at.unwrap_or(completed_at)),
            "updatedAt": iso(completed_at),
        });
        let mut item = json!({
            "id": turn_item_id,
            "threadId": context.thread_id,
            "runId": context.run_id,
            "nodeId": node_id,
            "providerThreadId": context.provider_thread_id,
            "providerTurnId": context.provider_turn_id,
            "nativeItemRef": native_ref(native_item_id, "strong"),
            "parentItemId": null,
            "ordinal": ordinal,
            "status": status,
            "title": null,
            "startedAt": iso(started_at),
            "completedAt": ended_at,
            "updatedAt": iso(completed_at),
            "type": "assistant_message",
            "messageId": message_id,
            "text": text,
            "streaming": streaming,
        });
        if final_answer && let Some(object) = item.as_object_mut() {
            object.insert("phase".to_owned(), json!("final_answer"));
        }
        self.emit_node(node);
        self.events
            .push(ProviderAdapterV2Event::MessageUpdated(MessageUpdated {
                driver: CLAUDE_PROVIDER.to_owned(),
                message,
            }));
        self.emit_turn_item(item);
    }

    /// `emitContextUsage`.
    fn emit_context_usage(&mut self, context: &mut TurnContext, usage: ContextUsage<'_>) {
        let now = self.now();
        let max_tokens = self.context_window(&context.model_selection);
        let auto_compact_window = context.auto_compact_window.as_str();
        let token_usage = match usage {
            ContextUsage::Tokens(tokens) => {
                let mut object = Map::new();
                object.insert("usedTokens".to_owned(), json!(tokens));
                object.insert("maxTokens".to_owned(), json!(max_tokens));
                if let Some(threshold) =
                    claude_auto_compact_threshold(auto_compact_window, max_tokens)
                {
                    object.insert("autoCompactThreshold".to_owned(), json!(threshold));
                }
                object.insert("updatedAt".to_owned(), json!(iso(now)));
                Value::Object(object)
            }
            ContextUsage::Message(usage) => {
                let requested_at = context
                    .stream_usage
                    .as_ref()
                    .and_then(|stream| stream.requested_at);
                let token_usage = claude_provider_turn_token_usage(
                    usage,
                    max_tokens,
                    &iso(now),
                    auto_compact_window,
                    requested_at,
                );
                if token_usage
                    .get("inputTokens")
                    .and_then(Value::as_u64)
                    .is_some_and(|input| input == 0)
                {
                    return;
                }
                context.compaction_tokens = None;
                token_usage
            }
        };
        let mut provider_turn = json!({
            "id": context.provider_turn_id,
            "providerThreadId": context.provider_thread_id,
            "nodeId": context.root_node_id,
            "runAttemptId": context.attempt_id,
            "nativeTurnRef": native_ref(&context.native_turn_id, "strong"),
            "ordinal": context.provider_turn_ordinal,
            "status": "running",
            "startedAt": iso(context.started_at),
            "completedAt": null,
            "tokenUsage": token_usage,
        });
        if let (Some(model), Some(object)) =
            (&context.executed_model, provider_turn.as_object_mut())
        {
            object.insert("model".to_owned(), json!(model));
        }
        self.emit_provider_turn(Some(context.thread_id.clone()), provider_turn);
    }

    fn rewritten_version_hint(&self, message: &Value, cwd: Option<&str>) -> Option<String> {
        let version = self.query.as_ref()?.claude_code_version.as_deref()?;
        let reported = claude_rewritten_version(message, Some(version))?;
        let endpoint = self.host.custom_api_endpoint_host(cwd)?;
        Some(format!(
            "The custom API endpoint {endpoint} reported Claude Code {reported}, but this session runs Claude Code {version}. Running claude update will not fix this; the endpoint or a proxy behind it rewrote the version."
        ))
    }

    /// `claudeContextWindow`.
    fn context_window(&self, model_selection: &Value) -> Option<u64> {
        self.host
            .catalog_context_window(model_selection)
            .or_else(|| {
                self.reported_context_windows
                    .get(&self.host.api_model_id(model_selection))
                    .copied()
            })
    }

    /// The `result` branch of `handleSdkMessageFrame`.
    fn handle_result(
        &mut self,
        message: &Value,
        reports_new_context_window: bool,
        result_ledger_usage: Option<ClaudeLedgerUsage>,
    ) {
        let Some(mut context) = self.active.take() else {
            return;
        };
        self.emit_mcp_sign_ins(&mut context);
        if reports_new_context_window {
            let usage = context
                .stream_usage
                .as_ref()
                .and_then(|stream| stream.usage.clone());
            match (usage, context.compaction_tokens) {
                (Some(usage), _) => {
                    self.emit_context_usage(&mut context, ContextUsage::Message(&usage))
                }
                (None, Some(tokens)) => {
                    self.emit_context_usage(&mut context, ContextUsage::Tokens(tokens))
                }
                (None, None) => {}
            }
        }
        let completed_at = self.now();
        let interrupted = self.interrupted_turns.contains(&context.provider_turn_id);
        if self.handle_steering_abort(
            &mut context,
            message,
            interrupted,
            completed_at,
            result_ledger_usage,
        ) {
            self.active = Some(context);
            return;
        }
        self.apply_transcript_models(&mut context);
        if !context.continuation {
            let native_thread_id = context.native_thread_id.clone();
            self.mark_absorbed_wake(&native_thread_id);
        }
        let subtype = str_field(message, "subtype");
        let api_error_status = message.get("api_error_status").and_then(Value::as_f64);
        let terminal_reason = str_field(message, "terminal_reason");
        let credits_required = is_claude_credits_required_result(message);
        let usage_limited = !credits_required
            && context.authentication_failure_message.is_none()
            && (!context.rejected_rate_limit_types.is_empty()
                || context.latest_assistant_rate_limit.is_some())
            && (subtype != Some("success")
                || api_error_status.is_none_or(|status| status == 429.0))
            && terminal_reason
                .is_none_or(|reason| reason == "api_error" || reason == "blocking_limit");
        let permission_denied = subtype == Some("success") && api_error_status == Some(403.0);
        let show_result_text =
            permission_denied || (credits_required && subtype == Some("success"));
        let failure_hint: Option<String> = if show_result_text {
            message
                .get("result")
                .and_then(Value::as_str)
                .map(str::to_owned)
        } else {
            context
                .authentication_failure_message
                .clone()
                .or_else(|| usage_limited.then(|| CLAUDE_USAGE_LIMIT_HINT.to_owned()))
                .or_else(|| self.rewritten_version_hint(message, context.cwd.as_deref()))
        };
        // Usage-limited /compact reports success; fail it so queued messages wait for the limit
        // to clear.
        let limited_compaction = if usage_limited
            && subtype == Some("success")
            && str_field(message, "local_command") == Some("compact")
        {
            context.compaction_failure.clone()
        } else {
            None
        };
        let compaction_limited = limited_compaction.is_some();
        let result_failure = if interrupted {
            None
        } else if let Some(compaction_error) = limited_compaction {
            Some(make_provider_failure(&ProviderFailureInput {
                cause: None,
                message: compaction_error.as_deref().or(failure_hint.as_deref()),
                code: Some("compaction_failed"),
                class: Some(OrchestrationV2ProviderFailureClass::UsageLimit),
                retryable: None,
                reset_at: None,
            }))
        } else {
            // A gateway's relative reset counts from when the result arrived.
            provider_failure_from_result(
                message,
                self.wakes.replayed_result_arrival.unwrap_or(completed_at),
                failure_hint.as_deref(),
                usage_limited,
            )
        };
        let result_reset_at = result_failure
            .as_ref()
            .filter(|failure| failure.class == OrchestrationV2ProviderFailureClass::UsageLimit)
            .and_then(|failure| failure.reset_at.clone().flatten());
        let mut reset_times: Vec<Option<String>> = context
            .rate_limit_reset_times
            .iter()
            .filter(|(kind, time)| {
                !(kind == "unknown" && time.is_none() && result_reset_at.is_some())
            })
            .map(|(_, time)| time.clone())
            .collect();
        if let Some(limit) = &context.latest_assistant_rate_limit
            && let Some(kind) = &limit.limit_type
            && !context
                .rate_limit_reset_times
                .iter()
                .any(|(known, _)| known == kind)
        {
            reset_times.push(limit.reset_at.clone());
        }
        if result_reset_at.is_some() {
            reset_times.push(result_reset_at);
        }
        let reset_at = if !reset_times.is_empty() && reset_times.iter().all(Option::is_some) {
            reset_times
                .into_iter()
                .flatten()
                .fold(
                    String::new(),
                    |latest, time| if time > latest { time } else { latest },
                )
                .into()
        } else {
            None
        };
        let terminal_failure = result_failure.map(|failure| {
            if failure.class == OrchestrationV2ProviderFailureClass::UsageLimit {
                OrchestrationV2ProviderFailure {
                    // `{ ...resultFailure, resetAt }`: written even when unknown (`null`).
                    reset_at: Some(reset_at.clone()),
                    ..failure
                }
            } else {
                failure
            }
        });
        let status = if interrupted {
            RuntimeTurnState::Interrupted
        } else if compaction_limited {
            RuntimeTurnState::Failed
        } else {
            match terminal_status_from_result(message, failure_hint.as_deref()) {
                ClaudeTerminalStatus::Completed => RuntimeTurnState::Completed,
                ClaudeTerminalStatus::Failed => RuntimeTurnState::Failed,
                ClaudeTerminalStatus::Interrupted => RuntimeTurnState::Interrupted,
                ClaudeTerminalStatus::Cancelled => RuntimeTurnState::Cancelled,
            }
        };
        if status == RuntimeTurnState::Completed
            && terminal_failure.is_none()
            && self.hold_result_for_steers(&mut context, message, completed_at, result_ledger_usage)
        {
            self.active = Some(context);
            return;
        }
        self.active = Some(context);
        self.finalize_active_turn(
            status,
            completed_at,
            terminal_failure,
            Some((message, result_ledger_usage)),
        );
    }

    /// `finalizeActiveTurn`.
    fn finalize_active_turn(
        &mut self,
        status: RuntimeTurnState,
        completed_at: i64,
        failure: Option<OrchestrationV2ProviderFailure>,
        result: Option<(&Value, Option<ClaudeLedgerUsage>)>,
    ) {
        let Some(mut context) = self.active.take() else {
            return;
        };
        // A turn stopped by a stall budget settles as failed with the stall's failure.
        let (status, failure) = match (status, context.retry_budget_failure.take()) {
            (RuntimeTurnState::Interrupted, Some(stall)) => (RuntimeTurnState::Failed, Some(stall)),
            (status, _) => (status, failure),
        };
        self.finish_streams(&mut context, status == RuntimeTurnState::Completed);
        if status == RuntimeTurnState::Completed
            && let Some(offered) = context.app_context_offered.clone()
        {
            self.delivered_app_context
                .insert(context.native_thread_id.clone(), offered);
        }
        let dropped_steers = self.settle_dropped_steers(&mut context, status);
        self.end_running_compaction(
            &mut context,
            status,
            result.map(|(message, _)| message),
            completed_at,
        );
        if status != RuntimeTurnState::Completed {
            self.stop_workflow_subagents(&mut context, status == RuntimeTurnState::Failed);
        }
        let ending_status = match status {
            RuntimeTurnState::Completed => "failed",
            RuntimeTurnState::Failed => "failed",
            RuntimeTurnState::Interrupted => "interrupted",
            RuntimeTurnState::Cancelled => "cancelled",
        };
        // Calls of subagents that keep running past this turn stay open.
        let running_child_threads =
            self.running_child_thread_ids(&context, status == RuntimeTurnState::Completed);
        let (ending_subagent_calls, kept): (Vec<ToolCall>, Vec<ToolCall>) =
            std::mem::take(&mut self.subagents.tool_calls)
                .into_iter()
                .partition(|call| !running_child_threads.contains(&call.thread_id));
        self.subagents.tool_calls = kept;
        let mut ending: Vec<ToolCall> = std::mem::take(&mut context.tool_calls);
        ending.extend(ending_subagent_calls);
        for call in &ending {
            let (node, item) = build_tool_call_artifacts(
                Some(&context),
                call,
                &ClaudeNativeToolOutput::None,
                ending_status,
                completed_at,
                None,
            );
            self.emit_node(node);
            self.emit_turn_item(item);
        }
        let fallback_text =
            steers::join_fallback_text(&context.earlier_fallback_text, &context.fallback_text);
        if context.emitted_native_item_ids.is_empty() && !fallback_text.is_empty() {
            let native_item_id = context.fallback_native_item_id.clone();
            let text = fallback_text;
            let started_at = context.started_at;
            self.publish_assistant_artifacts(
                &mut context,
                &native_item_id,
                &text,
                started_at,
                completed_at,
            );
        }
        let provider_retry = context.provider_retry.take();
        if let Some(state) = &provider_retry
            && status != RuntimeTurnState::Failed
        {
            let item_status = match status {
                RuntimeTurnState::Completed => RetryTurnItemStatus::Completed,
                RuntimeTurnState::Interrupted => RetryTurnItemStatus::Interrupted,
                _ => RetryTurnItemStatus::Cancelled,
            };
            let item = retry::retry_turn_item(&context, state, item_status, completed_at);
            self.emit_turn_item(item);
        }
        if status == RuntimeTurnState::Interrupted {
            self.emit_unread_steer_notices(&mut context, &dropped_steers, completed_at);
        }
        let status_name = runtime_state_name(status);
        let failure_item_ordinal = (status == RuntimeTurnState::Failed).then(|| {
            context.resolve_item_ordinal(&format!("terminal-failure:{}", context.provider_turn_id))
        });
        let mut provider_turn = provider_turn_payload(&context, status_name, Some(completed_at));
        let ledger =
            result.map(|(_, growth)| add_claude_ledger_usage(context.steers.ledger_usage, growth));
        let token_usage = normalize_claude_turn_token_usage(
            result.map(|(message, _)| message),
            !context.subagent_task_ids.is_empty() || !context.subagent_tool_use_ids.is_empty(),
            status,
            &context.steers.segment_usage,
            &ClaudeTurnObservations {
                root_models: Some(context.root_models.clone()),
                ledger: ledger.flatten(),
            },
        );
        if let Some(object) = provider_turn.as_object_mut() {
            object.insert(
                "turnTokenUsage".to_owned(),
                serde_json::to_value(&token_usage).unwrap_or(Value::Null),
            );
        }
        self.emit_provider_turn(None, provider_turn);

        // The roster and provider thread.
        let native_thread_id = native_thread_id_of(&context.provider_thread);
        // Background tasks outlive a failed turn while the process that ran it stays open.
        let process_keeps_tasks = status == RuntimeTurnState::Failed
            && self.query.as_ref().is_some_and(|query| {
                !query.stopping && query.last_turn.as_ref() == Some(&context.provider_turn_id)
            });
        if let Some(id) = &native_thread_id
            && status != RuntimeTurnState::Completed
            && !process_keeps_tasks
        {
            // Stop cancels Claude's wakeup and an exited process loses it; a failed turn on a live
            // process leaves it pending.
            let cancels_wakeup = status != RuntimeTurnState::Failed || self.query.is_none();
            self.clear_background_of_ended_turn(id, cancels_wakeup);
        }
        let (pending_background_tasks, owes_wake) = native_thread_id
            .as_deref()
            .map(|id| self.published_background_tasks(id))
            .unwrap_or_default();
        let clear_conversation_head = (status == RuntimeTurnState::Completed
            || context.native_message_cursor.is_some())
            && context
                .provider_thread
                .get("nativeConversationHeadRef")
                .is_some_and(|head| !head.is_null());
        let goal = native_thread_id
            .as_ref()
            .and_then(|id| self.goals.get(id).cloned());
        let goal_checked = self.goal_checked_turns.remove(&context.provider_turn_id);
        let terminal_reason = result.and_then(|(message, _)| str_field(message, "terminal_reason"));
        if let (Some(id), Some(Some(goal))) = (&native_thread_id, &goal)
            && goal.status == "active"
            && goal_checked
            && status == RuntimeTurnState::Completed
            && terminal_reason.is_none_or(|reason| reason == "completed")
            && !self.background_work_defers_goal(id)
        {
            let completed = ProviderGoal {
                objective: goal.objective.clone(),
                status: "complete".to_owned(),
                tokens_used: None,
                token_budget: None,
                time_used_seconds: None,
                checks: goal.checks,
                last_check: None,
            };
            self.goals.insert(id.clone(), Some(completed));
        }
        let mut provider_thread = context.provider_thread.clone();
        if let Some(object) = provider_thread.as_object_mut() {
            object.insert(
                "providerSessionId".to_owned(),
                json!(self.provider_session_id),
            );
            if clear_conversation_head {
                object.insert("nativeConversationHeadRef".to_owned(), Value::Null);
            }
            if let Some(id) = &native_thread_id
                && let Some(goal) = self.goals.get(id)
            {
                object.insert("goal".to_owned(), goal_json(goal.as_ref()));
            }
            if object.get("firstRunOrdinal").is_none_or(Value::is_null) {
                object.insert("firstRunOrdinal".to_owned(), json!(context.run_ordinal));
            }
            object.insert("lastRunOrdinal".to_owned(), json!(context.run_ordinal));
            object.insert(
                "pendingBackgroundTasks".to_owned(),
                Value::Array(pending_background_tasks),
            );
            object.insert(
                "status".to_owned(),
                json!(if status == RuntimeTurnState::Completed {
                    "active"
                } else {
                    "idle"
                }),
            );
            object.insert("updatedAt".to_owned(), json!(iso(completed_at)));
        }
        self.remember_provider_thread(&provider_thread);
        self.emit_provider_thread(provider_thread, Some(owes_wake));

        let terminal = match failure_item_ordinal {
            Some(failure_item_ordinal) => TurnTerminal::Failed(TurnTerminalFailed {
                driver: CLAUDE_PROVIDER.to_owned(),
                provider_thread_id: context.provider_thread_id.clone(),
                provider_turn_id: context.provider_turn_id.clone(),
                run_ordinal: context.run_ordinal,
                failure_item_ordinal,
                failure_item_id: None,
                status: FailedTurnStatus::Failed,
                failure: failure.unwrap_or_else(|| {
                    make_provider_failure(&ProviderFailureInput {
                        cause: None,
                        message: None,
                        code: None,
                        class: Some(OrchestrationV2ProviderFailureClass::ProviderError),
                        retryable: None,
                        reset_at: None,
                    })
                }),
                retry: provider_retry.as_ref().map(|state| state.retry),
                retry_started_at: provider_retry.as_ref().map(|state| iso(state.started_at)),
                thread_disposition: ThreadDisposition::Reusable,
                prompt_dropped: None,
                child_turns_continue: None,
                retained_runtime_request_ids: None,
            }),
            None => TurnTerminal::Settled(TurnTerminalSettled {
                driver: CLAUDE_PROVIDER.to_owned(),
                provider_thread_id: context.provider_thread_id.clone(),
                provider_turn_id: context.provider_turn_id.clone(),
                run_ordinal: context.run_ordinal,
                status: match status {
                    RuntimeTurnState::Interrupted => SettledTurnStatus::Interrupted,
                    RuntimeTurnState::Cancelled => SettledTurnStatus::Cancelled,
                    _ => SettledTurnStatus::Completed,
                },
                failure: None,
                reason: None,
                thread_disposition: ThreadDisposition::Reusable,
                prompt_dropped: None,
                retained_runtime_request_ids: None,
            }),
        };
        self.events
            .push(ProviderAdapterV2Event::TurnTerminal(terminal));

        if status == RuntimeTurnState::Completed {
            self.settled_turns.insert(
                context.native_thread_id.clone(),
                SettledTurn {
                    thread_id: context.thread_id.clone(),
                    run_id: context.run_id.clone(),
                    continuation: context.continuation,
                    context: Box::new(context.clone()),
                },
            );
        } else {
            self.settled_turns.remove(&context.native_thread_id);
        }
        self.interrupted_turns.remove(&context.provider_turn_id);
        self.last_finalized = Some(Box::new(context));
    }
}

enum ContextUsage<'a> {
    Message(&'a Value),
    Tokens(u64),
}

// ---------------------------------------------------------------------------------------------
// Pure helpers
// ---------------------------------------------------------------------------------------------

/// `IdAllocator`'s `joinId`: the prefix, then each part URI-encoded, joined with `:`.
fn derive_id(parts: &[&str]) -> String {
    let mut iter = parts.iter();
    let mut id = iter
        .next()
        .map(|prefix| (*prefix).to_owned())
        .unwrap_or_default();
    for part in iter {
        id.push(':');
        id.push_str(&encode_uri_component(part));
    }
    id
}

fn native_ref(native_id: &str, strength: &str) -> Value {
    json!({ "driver": CLAUDE_PROVIDER, "nativeId": native_id, "strength": strength })
}

fn iso(ms: i64) -> String {
    iso_from_epoch_ms(ms)
}

fn str_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn number_field(value: &Value, key: &str) -> Option<f64> {
    value.get(key).and_then(Value::as_f64)
}

fn required_str(value: &Value, key: &str) -> Result<String, ClaudeSessionRuntimeError> {
    str_field(value, key)
        .map(str::to_owned)
        .ok_or_else(|| ClaudeSessionRuntimeError::InvalidInput(key.to_owned()))
}

fn required_u64(value: &Value, key: &str) -> Result<u64, ClaudeSessionRuntimeError> {
    value
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| ClaudeSessionRuntimeError::InvalidInput(key.to_owned()))
}

fn native_thread_id_of(provider_thread: &Value) -> Option<String> {
    provider_thread
        .get("nativeThreadRef")
        .and_then(|reference| reference.get("nativeId"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

/// `CLAUDE_USAGE_LIMIT_MAX_WAIT_MS`: resets further away than this are not counted down.
const CLAUDE_USAGE_LIMIT_MAX_WAIT_MS: f64 = 30.0 * 24.0 * 60.0 * 60.0 * 1000.0;

/// `describeClaudeUsageLimit`.
fn describe_claude_usage_limit(
    info: &Value,
    now_ms: i64,
    overage_included_name: Option<&str>,
) -> String {
    let limit_type = str_field(info, "rateLimitType");
    let label = match (limit_type, overage_included_name) {
        (Some("seven_day_overage_included"), Some(name)) if !name.is_empty() => {
            Some(format!("7-day {name}"))
        }
        (Some(kind), _) => match kind {
            "five_hour" => Some("5-hour"),
            "seven_day" => Some("7-day"),
            "seven_day_opus" => Some("7-day Opus"),
            "seven_day_sonnet" => Some("7-day Sonnet"),
            "seven_day_overage_included" => Some("7-day model"),
            "overage" => Some("overage"),
            _ => None,
        }
        .map(str::to_owned),
        (None, _) => None,
    };
    let wait = info
        .get("resetsAt")
        .and_then(Value::as_f64)
        .map(|resets_at| resets_at * 1000.0 - now_ms as f64)
        .filter(|wait| *wait > 0.0 && *wait <= CLAUDE_USAGE_LIMIT_MAX_WAIT_MS)
        .map(format_claude_usage_limit_wait);
    format!(
        "Claude usage limit reached. This turn is paused until the {}limit resets{}.",
        label.map(|label| format!("{label} ")).unwrap_or_default(),
        wait.map(|wait| format!(" in {wait}")).unwrap_or_default(),
    )
}

/// `formatClaudeUsageLimitWait`.
fn format_claude_usage_limit_wait(wait_ms: f64) -> String {
    let total_minutes = (wait_ms / 60_000.0).ceil() as u64;
    let hours = total_minutes / 60;
    let minutes = total_minutes % 60;
    if hours == 0 {
        format!("{total_minutes}m")
    } else if minutes == 0 {
        format!("{hours}h")
    } else {
        format!("{hours}h {minutes}m")
    }
}

/// `isClaudeProviderContinuationTurn`.
pub fn is_claude_provider_continuation_turn(input: &Value) -> bool {
    let message = input.get("message");
    message.and_then(|message| str_field(message, "createdBy")) == Some("agent")
        && message.and_then(|message| str_field(message, "creationSource")) == Some("provider")
}

fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// JavaScript `String(value)` for the scalar values the frames carry.
fn js_string(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "null".to_owned(),
        other => other.to_string(),
    }
}

fn is_js_whitespace(character: char) -> bool {
    matches!(
        character,
        '\u{0009}'..='\u{000d}'
            | '\u{0020}'
            | '\u{00a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

fn js_trim(value: &str) -> &str {
    value.trim_matches(is_js_whitespace)
}

/// `JSON.stringify` of a string.
fn js_json_string(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_default()
}

fn strip_claude_ai_mcp_prefix(name: &str) -> String {
    match name.strip_prefix("mcp__claude_ai_") {
        Some(rest) => format!("mcp__{rest}"),
        None => name.to_owned(),
    }
}

fn overage_allowed(info: &Value) -> bool {
    matches!(
        str_field(info, "overageStatus"),
        Some("allowed" | "allowed_warning")
    ) || info.get("isUsingOverage") == Some(&Value::Bool(true))
        || info.get("overageInUse") == Some(&Value::Bool(true))
}

/// A rejected frame that a settings change, not waiting, resolves.
fn is_claude_non_resetting_rate_limit(info: &Value) -> bool {
    if str_field(info, "errorCode") == Some("credits_required") {
        return true;
    }
    if str_field(info, "rateLimitType") != Some("overage") {
        return false;
    }
    str_field(info, "overageDisabledReason").is_some_and(|reason| {
        reason == "overage_not_provisioned"
            || reason == "no_limits_configured"
            || reason.ends_with("_disabled")
            || reason.ends_with("_zero_credit_limit")
    })
}

/// `isClaudeBlockedAssistantRateLimit`: the `rate_limit_info` of a blocked assistant response.
fn blocked_assistant_rate_limit(message: &Value) -> Option<&Value> {
    let info = message.get("api_error_params")?.get("rate_limit_info")?;
    if !info.is_object() || str_field(info, "status") != Some("rejected") {
        return None;
    }
    let optional_string = |key: &str| info.get(key).is_none_or(Value::is_string);
    let optional_bool = |key: &str| info.get(key).is_none_or(Value::is_boolean);
    (optional_string("overageStatus")
        && optional_string("errorCode")
        && optional_string("overageDisabledReason")
        && optional_bool("isUsingOverage")
        && optional_bool("overageInUse"))
    .then_some(info)
}

/// `claudeSignedOutMessage` (`apps/server/src/provider/Drivers/ClaudeHome.ts`).
pub fn claude_signed_out_message(config_dir: Option<&str>, cwd: &str) -> String {
    let configuration = match config_dir {
        Some(config_dir) => format!(
            " from {}, with CLAUDE_CONFIG_DIR set to {}",
            js_json_string(cwd),
            js_json_string(config_dir)
        ),
        None => String::new(),
    };
    format!(
        "Claude could not authenticate. For subscription login, run `claude auth login` on this environment's machine{configuration}, then start a new thread. For API-key authentication, check this instance's configured credentials."
    )
}

/// `path.resolve(cwd ?? ".")`.
fn resolve_cwd(cwd: Option<&str>) -> String {
    let cwd = cwd.unwrap_or(".");
    std::path::absolute(Path::new(cwd))
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|_| cwd.to_owned())
}

fn goal_json(goal: Option<&ProviderGoal>) -> Value {
    goal.and_then(|goal| serde_json::to_value(goal).ok())
        .unwrap_or(Value::Null)
}

fn runtime_state_name(status: RuntimeTurnState) -> &'static str {
    match status {
        RuntimeTurnState::Completed => "completed",
        RuntimeTurnState::Failed => "failed",
        RuntimeTurnState::Interrupted => "interrupted",
        RuntimeTurnState::Cancelled => "cancelled",
    }
}

/// `providerTurnPayload`.
fn provider_turn_payload(context: &TurnContext, status: &str, completed_at: Option<i64>) -> Value {
    let mut payload = json!({
        "id": context.provider_turn_id,
        "providerThreadId": context.provider_thread_id,
        "nodeId": context.root_node_id,
        "runAttemptId": context.attempt_id,
        "nativeTurnRef": native_ref(
            context
                .native_message_cursor
                .as_deref()
                .unwrap_or(&context.native_turn_id),
            "weak",
        ),
        "ordinal": context.provider_turn_ordinal,
        "status": status,
        "startedAt": iso(context.started_at),
        "completedAt": completed_at.map(iso),
    });
    if let (Some(model), Some(object)) = (&context.executed_model, payload.as_object_mut()) {
        object.insert("model".to_owned(), json!(model));
    }
    payload
}

/// `optionalClaudeUsageTokenCount`.
fn optional_usage_count(value: Option<&Value>) -> Option<u64> {
    let number = value?.as_f64()?;
    (number.is_finite() && number >= 0.0).then(|| number.round() as u64)
}

/// `claudeMessageInputTokens`.
fn claude_message_input_tokens(usage: &Value) -> u64 {
    optional_usage_count(usage.get("input_tokens"))
        .unwrap_or(0)
        .saturating_add(optional_usage_count(usage.get("cache_creation_input_tokens")).unwrap_or(0))
        .saturating_add(optional_usage_count(usage.get("cache_read_input_tokens")).unwrap_or(0))
}

/// `claudePromptCacheTtlMs`.
fn claude_prompt_cache_ttl_ms(cache_creation: Option<&Value>) -> Option<u64> {
    let cache_creation = cache_creation.filter(|value| is_truthy(value))?;
    let count = |key: &str| {
        cache_creation
            .get(key)
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
    };
    if count("ephemeral_1h_input_tokens") > 0.0 {
        Some(60 * 60_000)
    } else if count("ephemeral_5m_input_tokens") > 0.0 {
        Some(5 * 60_000)
    } else {
        None
    }
}

/// `claudeAutoCompactThreshold`.
fn claude_auto_compact_threshold(
    auto_compact_window: &str,
    max_tokens: Option<u64>,
) -> Option<i64> {
    let trimmed = js_trim(auto_compact_window);
    let window: f64 = if trimmed.is_empty() {
        0.0
    } else {
        trimmed.parse().unwrap_or(f64::NAN)
    };
    let below_max = max_tokens.is_none_or(|max| window < max as f64);
    (window > 0.0 && below_max).then(|| window as i64 - CLAUDE_AUTO_COMPACT_RESERVE_TOKENS)
}

/// `claudeProviderTurnTokenUsage`, without a request time (no `promptCacheExpiresAt`).
fn claude_provider_turn_token_usage(
    usage: &Value,
    max_tokens: Option<u64>,
    updated_at: &str,
    auto_compact_window: &str,
    requested_at: Option<i64>,
) -> Value {
    let sample = usage
        .get("iterations")
        .and_then(Value::as_array)
        .and_then(|iterations| {
            iterations
                .iter()
                .rev()
                .find(|iteration| str_field(iteration, "type") == Some("message"))
        })
        .unwrap_or(usage);
    let input_tokens = claude_message_input_tokens(sample);
    let output_tokens = optional_usage_count(sample.get("output_tokens")).unwrap_or(0);
    let cached_input_tokens =
        optional_usage_count(sample.get("cache_read_input_tokens")).unwrap_or(0);
    let mut object = Map::new();
    object.insert(
        "usedTokens".to_owned(),
        json!(input_tokens.saturating_add(output_tokens)),
    );
    object.insert("maxTokens".to_owned(), json!(max_tokens));
    object.insert("inputTokens".to_owned(), json!(input_tokens));
    object.insert("cachedInputTokens".to_owned(), json!(cached_input_tokens));
    object.insert("outputTokens".to_owned(), json!(output_tokens));
    object.insert("reasoningOutputTokens".to_owned(), json!(0));
    let ttl = claude_prompt_cache_ttl_ms(usage.get("cache_creation"));
    if let Some(ttl) = ttl {
        object.insert("promptCacheTtlMs".to_owned(), json!(ttl));
    }
    if let Some(threshold) = claude_auto_compact_threshold(auto_compact_window, max_tokens) {
        object.insert("autoCompactThreshold".to_owned(), json!(threshold));
    }
    // The cache lifetime starts with the request, not when its response ends.
    if let (Some(ttl), Some(requested_at)) = (ttl, requested_at) {
        let expires_at = requested_at.saturating_add(i64::try_from(ttl).unwrap_or(i64::MAX));
        object.insert("promptCacheExpiresAt".to_owned(), json!(iso(expires_at)));
    }
    object.insert("updatedAt".to_owned(), json!(updated_at));
    Value::Object(object)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClaudeFileEditResult {
    #[serde(default)]
    r#type: Option<String>,
    file_path: String,
    #[serde(default)]
    content: Option<String>,
    structured_patch: Vec<ClaudeFileEditHunk>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClaudeFileEditHunk {
    old_start: i64,
    old_lines: i64,
    new_start: i64,
    new_lines: i64,
    lines: Vec<String>,
}

/// `claudeFileChangeText`: a file edit result as a patch, and any other output as it is.
fn claude_file_change_text(output: &ClaudeNativeToolOutput) -> String {
    let edit = match output {
        ClaudeNativeToolOutput::StructuredToolUseResult { value, .. } => {
            ClaudeFileEditResult::deserialize(value).ok()
        }
        _ => None,
    };
    let Some(edit) = edit else {
        return claude_native_tool_output_text(output);
    };
    let created = edit
        .content
        .filter(|_| edit.structured_patch.is_empty() && edit.r#type.as_deref() == Some("create"));
    let (old_path, hunks) = match created {
        Some(content) => (
            "/dev/null",
            structured_patch_hunks("", &content, 4, None).unwrap_or_default(),
        ),
        None => (
            edit.file_path.as_str(),
            edit.structured_patch
                .into_iter()
                .map(|hunk| StructuredPatchHunk {
                    old_start: hunk.old_start,
                    old_lines: hunk.old_lines,
                    new_start: hunk.new_start,
                    new_lines: hunk.new_lines,
                    lines: hunk.lines,
                })
                .collect(),
        ),
    };
    if hunks.is_empty() {
        String::new()
    } else {
        format_patch_between(old_path, &edit.file_path, &hunks)
    }
}

/// `isWorkspaceImagePreviewPath` (`packages/shared/src/mediaPreview.ts`).
fn is_workspace_image_preview_path(path: &str) -> bool {
    const EXTENSIONS: [&str; 13] = [
        ".avif", ".bmp", ".gif", ".ico", ".heic", ".heif", ".jpeg", ".jpg", ".png", ".svg", ".tif",
        ".tiff", ".webp",
    ];
    let literal = path.to_lowercase();
    EXTENSIONS
        .iter()
        .any(|extension| literal.ends_with(extension))
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `withoutTrailingHighSurrogate(text.slice(0, max))`: whole characters only.
fn utf16_prefix(text: &str, max_units: usize) -> &str {
    let mut units = 0;
    let mut end = 0;
    for (index, character) in text.char_indices() {
        let width = character.len_utf16();
        if units + width > max_units {
            break;
        }
        units += width;
        end = index + character.len_utf8();
    }
    &text[..end]
}

/// The status a tool result settles its call with. `stopped`: the call was denied by a Stop.
fn tool_result_status(non_execution: Option<&str>, is_error: bool, stopped: bool) -> &'static str {
    match non_execution {
        Some("cancelled") => "cancelled",
        Some("interrupted") => "interrupted",
        _ if !is_error => "completed",
        _ if stopped => "interrupted",
        _ => "failed",
    }
}

/// `buildToolCallArtifacts`. Without a `context` the call belongs to no turn.
fn build_tool_call_artifacts(
    context: Option<&TurnContext>,
    call: &ToolCall,
    output: &ClaudeNativeToolOutput,
    status: &str,
    updated_at: i64,
    tool_non_execution_kind: Option<&str>,
) -> (Value, Value) {
    let completed_at = if status == "running" {
        Value::Null
    } else {
        json!(iso(updated_at))
    };
    let node_id = derive_id(&[
        "node",
        "provider",
        CLAUDE_PROVIDER,
        "native-item",
        &call.native_item_id,
    ]);
    let turn_item_id = derive_id(&[
        "turn-item",
        "provider",
        CLAUDE_PROVIDER,
        "native-item",
        &call.native_item_id,
    ]);
    // A subagent's calls belong to no run, so to no provider turn either.
    let (provider_thread_id, provider_turn_id) = match (&call.run_id, context) {
        (Some(_), Some(context)) => (
            json!(context.provider_thread_id),
            json!(context.provider_turn_id),
        ),
        _ => (Value::Null, Value::Null),
    };
    let node = json!({
        "id": node_id,
        "threadId": call.thread_id,
        "runId": call.run_id,
        "parentNodeId": call.root_node_id,
        "rootNodeId": call.root_node_id,
        "kind": "tool_call",
        "status": status,
        "countsForRun": false,
        "providerThreadId": provider_thread_id,
        "providerTurnId": provider_turn_id,
        "nativeItemRef": native_ref(&call.native_item_id, "strong"),
        "runtimeRequestId": null,
        "checkpointScopeId": null,
        "startedAt": iso(call.started_at),
        "completedAt": completed_at,
    });
    let normalized = call.classification.normalized_name.as_str();
    let read_path = if matches!(normalized, "read" | "read file") {
        first_string_input_field(&call.input, &["file_path", "path"])
            .map(|path| js_trim(&path).to_owned())
    } else {
        None
    };
    let native_input = call.input.value();
    let search_title = if matches!(normalized, "grep" | "glob" | "ls") {
        format_search_tool_label(native_input.as_object())
    } else {
        None
    };
    let title = match &read_path {
        Some(path) => Some(format_read_tool_label(path, 0)),
        None => search_title
            .or_else(|| dynamic_tool_title(Some(&call.tool_name), Some(&native_input), None))
            .or_else(|| call.presentation.as_ref().and_then(|p| p.title.clone())),
    };
    let mut item = Map::new();
    if let Some(kind) = tool_non_execution_kind {
        item.insert("toolNonExecutionKind".to_owned(), json!(kind));
    }
    item.insert("id".to_owned(), json!(turn_item_id));
    item.insert("threadId".to_owned(), json!(call.thread_id));
    item.insert("runId".to_owned(), json!(call.run_id));
    item.insert("nodeId".to_owned(), json!(node_id));
    item.insert("providerThreadId".to_owned(), provider_thread_id);
    item.insert("providerTurnId".to_owned(), provider_turn_id);
    item.insert(
        "nativeItemRef".to_owned(),
        native_ref(&call.native_item_id, "strong"),
    );
    item.insert("parentItemId".to_owned(), Value::Null);
    item.insert("ordinal".to_owned(), json!(call.ordinal));
    item.insert("status".to_owned(), json!(status));
    item.insert("title".to_owned(), json!(title));
    item.insert("startedAt".to_owned(), json!(iso(call.started_at)));
    item.insert("completedAt".to_owned(), completed_at);
    item.insert("updatedAt".to_owned(), json!(iso(updated_at)));
    let viewed_image_path = read_path.as_ref().filter(|path| {
        utf16_len(path) <= 4096
            && !path.contains(['\r', '\n'])
            && is_workspace_image_preview_path(path)
    });
    let output_value = claude_native_tool_output_value(output);
    match call.classification.item_type {
        ClaudeToolItemType::CommandExecution => {
            let output_text = claude_command_output_text(output);
            item.insert("type".to_owned(), json!("command_execution"));
            item.insert(
                "input".to_owned(),
                json!(command_input_from_claude_tool(&call.tool_name, &call.input)),
            );
            if !output_text.is_empty() {
                item.insert("output".to_owned(), json!(output_text));
            }
        }
        ClaudeToolItemType::FileChange => {
            let output_text = claude_file_change_text(output);
            item.insert("type".to_owned(), json!("file_change"));
            item.insert(
                "fileName".to_owned(),
                json!(file_name_from_claude_tool(&call.tool_name, &call.input)),
            );
            if !output_text.is_empty() {
                item.insert("diffStr".to_owned(), json!(output_text));
            }
        }
        ClaudeToolItemType::WebSearch => {
            let output_text = claude_native_tool_output_text(output);
            let patterns = web_search_patterns_from_claude_tool(&call.input, output);
            let results = web_search_results_from_claude_output(output);
            let fetch_url =
                first_string_input_field(&call.input, &["url"]).map(|url| js_trim(&url).to_owned());
            item.insert("type".to_owned(), json!("web_search"));
            if !patterns.is_empty() {
                item.insert("patterns".to_owned(), json!(patterns));
            }
            if !results.is_empty() {
                item.insert("results".to_owned(), Value::Array(results));
            } else if normalized == "webfetch" && !js_trim(&output_text).is_empty() {
                let mut result = Map::new();
                if let Some(url) = fetch_url {
                    result.insert("url".to_owned(), json!(url));
                }
                result.insert(
                    "snippet".to_owned(),
                    json!(utf16_prefix(&output_text, WEB_FETCH_SNIPPET_MAX_CHARS)),
                );
                item.insert("results".to_owned(), json!([Value::Object(result)]));
            }
        }
        ClaudeToolItemType::DynamicTool => {
            item.insert("type".to_owned(), json!("dynamic_tool"));
            if let Some(presentation) = &call.presentation {
                if let Some(icon) = &presentation.tool_icon
                    && let Ok(icon) = serde_json::to_value(icon)
                {
                    item.insert("toolIcon".to_owned(), icon);
                }
                if let Some(source) = &presentation.tool_source
                    && let Ok(source) = serde_json::to_value(source)
                {
                    item.insert("toolSource".to_owned(), source);
                }
            }
            item.insert("toolName".to_owned(), json!(call.tool_name));
            if let Some(path) = viewed_image_path {
                item.insert("viewedImagePath".to_owned(), json!(path));
            }
            if !matches!(&call.input, ClaudeNativeToolInput::NonRecord(Value::Null)) {
                item.insert("input".to_owned(), native_input.clone());
            }
            if let Some(value) = output_value {
                item.insert("output".to_owned(), value);
            }
        }
    }
    (node, Value::Object(item))
}

#[path = "claude_session_runtime_background.rs"]
mod background;
#[path = "claude_session_runtime_callbacks.rs"]
mod callbacks;
#[path = "claude_session_runtime_compaction.rs"]
mod compaction;
#[path = "claude_session_runtime_echo.rs"]
mod echo;
#[path = "claude_session_runtime_mcp.rs"]
mod mcp;
#[path = "claude_session_runtime_plans.rs"]
mod plans;
#[path = "claude_session_runtime_requests.rs"]
mod requests;
#[path = "claude_session_runtime_retry.rs"]
mod retry;
#[path = "claude_session_runtime_session.rs"]
mod session;
#[path = "claude_session_runtime_steers.rs"]
mod steers;
#[path = "claude_session_runtime_stream.rs"]
mod stream;
#[path = "claude_session_runtime_subagents.rs"]
mod subagents;
#[path = "claude_session_runtime_wake.rs"]
mod wake;
#[path = "claude_session_runtime_watch.rs"]
mod watch;
#[path = "claude_session_runtime_workflow.rs"]
mod workflow;
pub use compaction::is_compaction_command_message;
pub use mcp::ClaudeMcpToolResult;
pub use requests::{ClaudeRequestAnswer, ClaudeToolPermissionOutcome};
pub use session::ClaudeAppContext;
pub use steers::ClaudeSteerStart;
pub use subagents::{
    ClaudeSubagentLookups, ClaudeSubagentOutcome, ClaudeSubagentStop, ClaudeTaskOutputTail,
};
pub use wake::ClaudeContinuationRequest;
pub use watch::{CLAUDE_STOP_CONFIRM_TIMEOUT_MS, ClaudeStallKind, ClaudeStalledTurn};
pub use workflow::{ClaudeTranscriptCursor, ClaudeTranscriptMetadata, ClaudeTranscriptRead};

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
#[path = "claude_session_runtime_tests.rs"]
mod tests;

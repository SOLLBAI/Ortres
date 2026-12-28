#![allow(dead_code, clippy::type_complexity)]

//! Port of `packages/provider-acp/src/server/adapter.ts` lines 1712–2055.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use ortres_shared::js_text::{is_js_space, js_trim, js_trim_start};
use serde_json::Value;
use tokio::sync::watch;

use super::acp_completed_turn_should_terminalize_tool::AcpSubagentRef;
use super::acp_model_selection_error::AcpSessionConfigValue;
use super::acp_model_selection_error::{
    AcpBackgroundToolMutation, AcpPromptOutcomeFailure, AcpRead,
};
use super::{AcpBackgroundTaskStatus, AcpPromptTurn};
use crate::acp_content::acp_content_block_display_text;
use crate::acp_session_update::{AcpParsedSessionEvent, parse_session_update_event};
use crate::acp_tool_call::{AcpToolCallState, AcpToolCallStatus};
use crate::adapter_event::{OrchestrationV2ProviderFailure, OrchestrationV2ProviderRetry};
use crate::provider_adapter_error::ProviderAdapterV2Error;
use crate::provider_adapter_input::{
    OrchestrationV2Actor, OrchestrationV2CreationSource, ProviderAdapterV2TurnInput,
    ProviderAdapterV2TurnMessage, ProviderApprovalDecision,
};

/// `Deferred`: completed once; every waiter sees the value. Clones share it.
#[derive(Clone)]
pub struct AcpDeferred<T: Clone = ()>(Arc<watch::Sender<Option<T>>>);

impl<T: Clone> AcpDeferred<T> {
    pub fn new() -> Self {
        Self(Arc::new(watch::Sender::new(None)))
    }

    /// `Deferred.succeed`: `false` when it was already completed.
    pub fn succeed(&self, value: T) -> bool {
        self.0.send_if_modified(|current| {
            let first = current.is_none();
            if first {
                *current = Some(value);
            }
            first
        })
    }

    /// `Deferred.isDone`.
    pub fn is_done(&self) -> bool {
        self.0.borrow().is_some()
    }

    pub fn poll(&self) -> Option<T> {
        self.0.borrow().clone()
    }

    /// `Deferred.await`.
    pub async fn wait(&self) -> T {
        let mut receiver = self.0.subscribe();
        loop {
            if let Some(value) = receiver.borrow_and_update().clone() {
                return value;
            }
            // The sender lives in `self`, so this cannot fail while we wait.
            if receiver.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    }
}

impl<T: Clone> Default for AcpDeferred<T> {
    fn default() -> Self {
        Self::new()
    }
}

/// A JS `Map` with string keys: iteration follows first insertion.
#[derive(Debug, Clone, PartialEq)]
pub struct AcpOrderedMap<V>(Vec<(String, V)>);

impl<V> Default for AcpOrderedMap<V> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<V> AcpOrderedMap<V> {
    pub fn get(&self, key: &str) -> Option<&V> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut V> {
        self.0.iter_mut().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    /// Replacing a key keeps its place.
    pub fn insert(&mut self, key: String, value: V) {
        match self.get_mut(&key) {
            Some(current) => *current = value,
            None => self.0.push((key, value)),
        }
    }

    pub fn remove(&mut self, key: &str) -> Option<V> {
        let index = self.0.iter().position(|(k, _)| k == key)?;
        Some(self.0.remove(index).1)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &V)> {
        self.0.iter().map(|(k, v)| (k.as_str(), v))
    }

    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(|(k, _)| k.as_str())
    }

    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.0.iter().map(|(_, v)| v)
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

/// `ActiveTextSegment`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveTextSegment {
    pub native_item_id: String,
    pub started_at: String,
    pub source_message_id: Option<String>,
    pub text: String,
    /// The running node and first text have been emitted.
    pub emitted: bool,
    /// Text changed since the last emission; a delayed flush is scheduled.
    pub dirty: bool,
}

/// TS holds one segment object from both `current` and `closedNamedSegments`.
pub type AcpTextSegmentRef = Arc<Mutex<ActiveTextSegment>>;

/// `ActiveTextStream`.
#[derive(Debug, Clone, Default)]
pub struct ActiveTextStream {
    pub current: Option<AcpTextSegmentRef>,
    pub next_segment: u64,
    pub closed_named_segments: AcpOrderedMap<AcpTextSegmentRef>,
}

/// `AcpNativeBuildConfiguration`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AcpNativeBuildConfiguration {
    pub mode_id: Option<String>,
    pub config_options: Vec<AcpSessionConfigValue>,
}

/// A tool of a turn: the tool call plus its `backgroundCommandTaskId`.
#[derive(Debug, Clone, PartialEq)]
pub struct AcpTurnTool {
    pub call: AcpToolCallState,
    pub background_command_task_id: Option<String>,
}

/// The `Pick<ActiveAcpTurn, "tools" | "toolUpdatesSkipped" | "toolStartedAt">` a turn and each
/// subagent keep.
#[derive(Debug, Clone, Default)]
pub struct AcpToolState {
    pub tools: AcpOrderedMap<AcpTurnTool>,
    pub tool_updates_skipped: HashMap<String, u32>,
    pub tool_started_at: HashMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpActiveProviderRetry {
    pub failure: OrchestrationV2ProviderFailure,
    pub retry: OrchestrationV2ProviderRetry,
    pub started_at: String,
    pub item_ordinal: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpBackgroundCommandStatus {
    Completed,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpBackgroundCommandResult {
    pub status: AcpBackgroundCommandStatus,
    pub output: Option<String>,
}

/// `ActiveAcpTurn["plans"].origin`: the turn that first reported the plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpPlanOrigin {
    pub run_id: String,
    pub root_node_id: String,
    pub provider_thread_id: String,
    pub provider_turn_id: String,
    pub native_item_id: String,
    pub ordinal: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AcpActivePlan {
    pub id: String,
    pub started_at: String,
    pub origin: AcpPlanOrigin,
    /// `OrchestrationV2PlanArtifact`.
    pub latest: Option<Value>,
}

/// Shared by the turns of one session.
pub type AcpPlans = Arc<Mutex<AcpOrderedMap<AcpActivePlan>>>;

/// `finalizedStatus` / `promptSettledStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpTurnEndStatus {
    Completed,
    Interrupted,
    Failed,
    Cancelled,
}

impl AcpTurnEndStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Interrupted => "interrupted",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

/// A turn referenced from several places.
pub type AcpTurnRef = Arc<Mutex<ActiveAcpTurn>>;

/// `ActiveAcpTurn`.
pub struct ActiveAcpTurn {
    pub input: ProviderAdapterV2TurnInput,
    pub provider_turn_id: String,
    pub native_thread_id: String,
    pub native_turn_id: String,
    pub started_at: String,
    pub completed: AcpDeferred,
    pub item_ordinals: HashMap<String, u64>,
    /// `ContentBlock` values.
    pub outgoing_prompt: Option<Vec<Value>>,
    /// Two offers are the same only when `Arc::ptr_eq`.
    pub app_context_offered: Option<Arc<HashMap<String, String>>>,
    pub app_context_committed_sequence: HashMap<String, u64>,
    pub app_context_sequence: u64,
    pub consumed_prompt_message_id: Option<String>,
    pub user: ActiveTextStream,
    pub assistant: ActiveTextStream,
    pub reasoning: ActiveTextStream,
    pub provider_retry: Option<AcpActiveProviderRetry>,
    /// `ThreadTokenUsageSnapshot`.
    pub context_usage: Option<Value>,
    /// `OrchestrationV2ProviderThreadNativeMetadata`.
    pub native_metadata: Option<Value>,
    /// `tools`, `toolUpdatesSkipped` and `toolStartedAt`.
    pub tool_state: AcpToolState,
    /// Keyed by `${toolCallId}\0${tool}\0${inputHash}`, as are the three sets below.
    pub claimed_tool_results: HashMap<String, Value>,
    pub drained_tool_result_keys: HashSet<String>,
    pub blocked_input_recovery_keys: HashSet<String>,
    pub attempted_input_recovery_keys: HashSet<String>,
    pub stopped_tool_call_ids: HashSet<String>,
    pub subagents: AcpOrderedMap<AcpSubagentRef>,
    pub subagents_by_session_id: AcpOrderedMap<AcpSubagentRef>,
    /// `SessionNotification` values.
    pub pending_subagent_notifications: AcpOrderedMap<Vec<Value>>,
    pub tool_call_ids_by_background_task_id: HashMap<String, String>,
    /// Command ACKs register `None`.
    pub background_commands: AcpOrderedMap<Option<AcpBackgroundCommandResult>>,
    pub persistent_background_task_ids: HashSet<String>,
    pub awaiting_background_hydration: HashSet<String>,
    pub pending_injected_report: HashSet<String>,
    pub early_injected_report_observed: bool,
    pub plans: AcpPlans,
    pub interrupted: bool,
    pub finalized: bool,
    pub finalized_status: Option<AcpTurnEndStatus>,
    pub prompt_settled: bool,
    pub prompt_settled_status: Option<AcpTurnEndStatus>,
    pub work_accepted: bool,
    pub prompt_wire_settled: AcpDeferred,
    pub prompt_dispatched: AcpDeferred,
    pub foreground_idle: AcpDeferred,
    pub prompt_sequence: u64,
    pub outcome_resumed: bool,
    /// Epoch milliseconds, as are the other clock fields.
    pub prompt_sent_at: Option<i64>,
    pub prompt_started: AcpDeferred,
    /// ACP `Usage`.
    pub prompt_usage: Option<Value>,
    pub background_finalize_generation: u64,
    pub reply_open: bool,
    pub native_prompt_id: Option<String>,
    pub last_progress_at: i64,
    pub last_agent_update_at: Option<i64>,
    pub inactivity_watchdog: Option<tokio::task::JoinHandle<()>>,
}

impl AcpPromptTurn for Mutex<ActiveAcpTurn> {
    fn interrupted(&self) -> bool {
        self.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .interrupted
    }

    fn finalized(&self) -> bool {
        self.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .finalized
    }

    fn last_agent_update_at(&self) -> Option<i64> {
        self.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .last_agent_update_at
    }
}

pub const PROMPT_OUTCOME_CHECK_TIMEOUT: Duration = Duration::from_secs(5);

/// `PromptOutcomeCheck`: `(PromptResponse, retired)`.
pub type PromptOutcomeCheck =
    Arc<dyn Fn(Value, bool) -> BoxFuture<'static, Option<AcpPromptOutcomeFailure>> + Send + Sync>;

/// `AcpRuntimeTeardownState`; the errors are `ProviderAdapterProtocolError`.
#[derive(Clone, Default)]
pub enum AcpRuntimeTeardownState {
    #[default]
    Idle,
    InProgress {
        completed: AcpDeferred<Result<(), ProviderAdapterV2Error>>,
    },
    Failed {
        error: ProviderAdapterV2Error,
    },
}

/// `toolStatus`'s result, and `ProjectedToolStatus` with `Interrupted`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpProjectedToolStatus {
    Pending,
    Running,
    Waiting,
    Completed,
    Failed,
    Interrupted,
}

impl AcpProjectedToolStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Waiting => "waiting",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Interrupted => "interrupted",
        }
    }
}

/// `toolStatus`.
pub fn tool_status(status: Option<AcpToolCallStatus>) -> AcpProjectedToolStatus {
    match status {
        Some(AcpToolCallStatus::Completed) => AcpProjectedToolStatus::Completed,
        Some(AcpToolCallStatus::Failed) => AcpProjectedToolStatus::Failed,
        Some(AcpToolCallStatus::Pending) => AcpProjectedToolStatus::Pending,
        Some(AcpToolCallStatus::RequiresAction) => AcpProjectedToolStatus::Waiting,
        Some(AcpToolCallStatus::InProgress) | None => AcpProjectedToolStatus::Running,
    }
}

/// Some agents answer Stop's `session/cancel` by failing the tools and subagents that were running
/// (Kiro: "Tool execution was cancelled by the user."). After Stop, a failure is shown as the
/// interruption it was.
pub fn stopped_tool_status(
    interrupted: bool,
    tool: &AcpToolCallState,
) -> Option<AcpProjectedToolStatus> {
    (interrupted && tool.status == Some(AcpToolCallStatus::Failed))
        .then_some(AcpProjectedToolStatus::Interrupted)
}

/// `nodeStatus`: an `OrchestrationV2ExecutionNode["status"]`.
pub fn node_status(status: AcpProjectedToolStatus) -> &'static str {
    match status {
        AcpProjectedToolStatus::Pending => "running",
        other => other.as_str(),
    }
}

/// `completedAtForStatus`.
pub fn completed_at_for_status(status: AcpProjectedToolStatus, now: &str) -> Option<String> {
    matches!(
        status,
        AcpProjectedToolStatus::Completed
            | AcpProjectedToolStatus::Failed
            | AcpProjectedToolStatus::Interrupted
    )
    .then(|| now.to_owned())
}

/// Copilot advertises URL ids such as `https://agentclientprotocol.com/protocol/session-modes#plan`.
pub fn is_acp_plan_mode_id(id: &str) -> bool {
    let name = id.rsplit('#').next().unwrap_or(id);
    name == "plan" || name == "architect"
}

/// `selectPermissionOptionId`; `request` is a `RequestPermissionRequest`. `decision` is never
/// `Cancel`.
pub fn select_permission_option_id(
    request: &Value,
    decision: ProviderApprovalDecision,
) -> Option<String> {
    let option_id_of_kind = |kind: &str| {
        request
            .get("options")?
            .as_array()?
            .iter()
            .find(|option| option.get("kind").is_some_and(|value| value == kind))?
            .get("optionId")?
            .as_str()
            .map(str::to_owned)
    };
    match decision {
        // Agents may offer only allow_once, and answering "cancelled" would stop the turn the user
        // approved.
        ProviderApprovalDecision::AcceptForSession => {
            option_id_of_kind("allow_always").or_else(|| option_id_of_kind("allow_once"))
        }
        ProviderApprovalDecision::Accept => option_id_of_kind("allow_once"),
        _ => option_id_of_kind("reject_once"),
    }
}

/// Prefer allow-once; allow-always can persist beyond the session.
pub fn select_auto_approved_permission_option(request: &Value) -> Option<String> {
    select_permission_option_id(request, ProviderApprovalDecision::Accept).or_else(|| {
        select_permission_option_id(request, ProviderApprovalDecision::AcceptForSession)
    })
}

fn session_update(notification: &Value) -> &Value {
    notification.get("update").unwrap_or(&Value::Null)
}

fn update_kind(update: &Value) -> Option<&str> {
    update.get("sessionUpdate").and_then(Value::as_str)
}

fn has_display_text(content: &Value) -> bool {
    acp_content_block_display_text(content).is_some_and(|text| !text.is_empty())
}

/// `acpRootSessionUpdateIngestsOutput`; `notification` is a `SessionNotification`.
pub fn acp_root_session_update_ingests_output(notification: &Value) -> bool {
    let update = session_update(notification);
    let content = update.get("content");
    match update_kind(update) {
        Some("agent_message_chunk" | "agent_thought_chunk") => {
            content.is_some_and(has_display_text)
        }
        Some("agent_message" | "agent_thought") => content
            .and_then(Value::as_array)
            .is_some_and(|content| content.iter().any(has_display_text)),
        Some(
            "tool_call"
            | "tool_call_update"
            | "plan"
            | "plan_update"
            | "plan_removed"
            | "compaction_update"
            | "compaction_summary_chunk",
        ) => parse_session_update_event(notification)
            .events
            .iter()
            .any(|event| {
                matches!(
                    event,
                    AcpParsedSessionEvent::ToolCallUpdated { .. }
                        | AcpParsedSessionEvent::PlanUpdated { .. }
                )
            }),
        _ => false,
    }
}

/// `prefix` without regard to ASCII case.
fn strip_word<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &text[prefix.len()..])
}

/// Monitor wakes arrive as their own chunk led by a tagged `<monitor-event task_id=…>`; bare
/// mentions are content.
pub fn acp_is_monitor_chatter(text: &str) -> bool {
    let text = js_trim_start(text);
    if let Some(rest) = strip_word(text, "<monitor-event") {
        return rest.starts_with(is_js_space);
    }
    let ended = || {
        let rest = strip_word(text, "Monitor")?;
        let id = js_trim_start(rest);
        if id.len() == rest.len() {
            return None;
        }
        let id = id.strip_prefix(['"', '\'']).unwrap_or(id);
        let digits = id
            .find(|c: char| !(c.is_ascii_hexdigit() || c == '-'))
            .unwrap_or(id.len());
        if digits < 8 {
            return None;
        }
        let rest = &id[digits..];
        let rest = rest.strip_prefix(['"', '\'']).unwrap_or(rest);
        let word = js_trim_start(rest);
        if word.len() == rest.len() {
            return None;
        }
        strip_word(word, "ended")
    };
    ended().is_some()
}

/// `acpPostSettleWakeEvidence`, with the flavor's `extractBackgroundToolMutation`.
pub fn acp_post_settle_wake_evidence(
    notification: &Value,
    extract_background_tool_mutation: Option<&AcpRead<str, Vec<AcpBackgroundToolMutation>>>,
) -> bool {
    if !acp_root_session_update_ingests_output(notification) {
        return false;
    }
    let update = session_update(notification);
    let kind = update_kind(update);
    if !matches!(kind, Some("user_message_chunk" | "agent_message_chunk")) {
        return true;
    }
    let Some(content) = update.get("content") else {
        return true;
    };
    if content.get("type").is_none_or(|value| value != "text") {
        return true;
    }
    let text = content.get("text").and_then(Value::as_str).unwrap_or("");
    if extract_background_tool_mutation.is_some_and(|extract| !extract(text).is_empty()) {
        return false;
    }
    if kind == Some("agent_message_chunk") && js_trim(text).is_empty() {
        return false;
    }
    !acp_is_monitor_chatter(text)
}

/// Still-running tool updates can outlast the quiet window; they must not offer completion wakes.
pub fn acp_post_settle_continuation_offer_evidence(
    notification: &Value,
    extract_background_tool_mutation: Option<&AcpRead<str, Vec<AcpBackgroundToolMutation>>>,
    normalize_tool_call: Option<&AcpRead<AcpToolCallState, AcpToolCallState>>,
) -> bool {
    if !acp_post_settle_wake_evidence(notification, extract_background_tool_mutation) {
        return false;
    }
    let update = session_update(notification);
    match update_kind(update) {
        Some("agent_message_chunk") => update
            .get("content")
            .and_then(acp_content_block_display_text)
            .is_some_and(|text| !js_trim(&text).is_empty()),
        Some("tool_call" | "tool_call_update") => parse_session_update_event(notification)
            .events
            .iter()
            .any(|event| {
                let AcpParsedSessionEvent::ToolCallUpdated { tool_call, .. } = event else {
                    return false;
                };
                // Grok monitor start ACKs say completed while the task is still running.
                let status = match normalize_tool_call {
                    Some(normalize) => normalize(tool_call).status,
                    None => tool_call.status,
                };
                matches!(
                    status,
                    Some(AcpToolCallStatus::Completed | AcpToolCallStatus::Failed)
                )
            }),
        _ => false,
    }
}

/// `acpPostSettleWakeShouldBuffer`.
pub fn acp_post_settle_wake_should_buffer(
    notification: &Value,
    background_work_running: bool,
) -> bool {
    !background_work_running
        || !matches!(
            update_kind(session_update(notification)),
            Some("agent_message_chunk" | "agent_thought_chunk")
        )
}

/// An app-owned wake (a delegated child finishing) is injected by the orchestrator, not typed by
/// the user. It reports on a sibling child and says nothing about this session's own pending wake
/// frames, so it must not discard them the way a real user turn does.
pub fn acp_is_app_owned_wake_turn(message: &ProviderAdapterV2TurnMessage) -> bool {
    message.created_by == OrchestrationV2Actor::Agent
        && message.creation_source == OrchestrationV2CreationSource::Server
}

/// `acpIsProviderContinuationMessage`.
pub fn acp_is_provider_continuation_message(message: &ProviderAdapterV2TurnMessage) -> bool {
    message.created_by == OrchestrationV2Actor::Agent
        && message.creation_source == OrchestrationV2CreationSource::Provider
}

/// `acpCarryoverTerminalShouldClearContinuation`.
pub fn acp_carryover_terminal_should_clear_continuation(
    continuation_offered: bool,
    wake_buffer_length: usize,
) -> bool {
    !continuation_offered && wake_buffer_length == 0
}

/// `acpTurnStartShouldPreserveContinuation`.
pub fn acp_turn_start_should_preserve_continuation(
    continuation_requested: bool,
    is_continuation_turn: bool,
    wake_buffer_length: usize,
) -> bool {
    !is_continuation_turn && continuation_requested && wake_buffer_length > 0
}

/// `acpPostSettleMonitorPromptShouldSuppress`, from the mutation's status.
pub fn acp_post_settle_monitor_prompt_should_suppress(
    mutation_status: Option<AcpBackgroundTaskStatus>,
) -> bool {
    mutation_status == Some(AcpBackgroundTaskStatus::Running)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;
    use crate::xai_tool_calls::normalize_xai_acp_tool_call_state;

    fn chunk(kind: &str, text: &str) -> Value {
        json!({
            "sessionId": "s",
            "update": {"sessionUpdate": kind, "content": {"type": "text", "text": text}},
        })
    }

    // AcpAdapterV2.test.ts:13740
    #[test]
    fn does_not_offer_on_a_normalized_monitor_start_ack() {
        let ack = json!({
            "sessionId": "session-wake-offer",
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "call-monitor",
                "title": "Tool",
                "status": "completed",
                "kind": "other",
                "content": [],
                "locations": [],
                "rawInput": {"variant": "Monitor", "description": "stream test"},
                "rawOutput": {
                    "type": "Monitor",
                    "taskId": "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
                    "timeoutMs": 60000,
                },
            },
        });
        assert!(acp_post_settle_continuation_offer_evidence(
            &ack, None, None
        ));
        let normalize: AcpRead<AcpToolCallState, AcpToolCallState> =
            Arc::new(normalize_xai_acp_tool_call_state);
        assert!(!acp_post_settle_continuation_offer_evidence(
            &ack,
            None,
            Some(&normalize)
        ));
    }

    // AcpAdapterV2.test.ts:13766
    #[test]
    fn offers_on_a_reply_that_only_mentions_monitor_markup() {
        let offers = |text: &str| {
            acp_post_settle_continuation_offer_evidence(
                &chunk("agent_message_chunk", text),
                None,
                None,
            )
        };
        assert!(offers("<monitor-event> tags wrap it"));
        assert!(!offers(
            "<monitor-event task_id=\"019f44a5-87d1-7640-8e35-6a4667ffc873\">line</monitor-event>"
        ));
        assert!(!offers(" monitor '019f44a5-87d1' ENDED"));
        assert!(!offers("  "));
    }

    #[test]
    fn a_task_end_notice_is_not_wake_evidence() {
        let notice = chunk(
            "user_message_chunk",
            "Monitor \"task-monitor-b\" ended: [monitor ended: exit 0]",
        );
        let extract: AcpRead<str, Vec<AcpBackgroundToolMutation>> = Arc::new(|text: &str| {
            if text.contains("Monitor \"task-monitor-b\" ended") {
                vec![AcpBackgroundToolMutation {
                    task_id: "task-monitor-b".to_owned(),
                    status: AcpBackgroundTaskStatus::Completed,
                    append_output: String::new(),
                }]
            } else {
                Vec::new()
            }
        });
        assert!(!acp_post_settle_wake_evidence(&notice, Some(&extract)));
    }

    #[test]
    fn buffers_text_only_without_background_work() {
        let text = chunk("agent_message_chunk", "a");
        assert!(acp_post_settle_wake_should_buffer(&text, false));
        assert!(!acp_post_settle_wake_should_buffer(&text, true));
        assert!(acp_post_settle_wake_should_buffer(
            &chunk("tool_call", "a"),
            true
        ));
    }

    #[test]
    fn projects_tool_statuses() {
        assert_eq!(tool_status(None), AcpProjectedToolStatus::Running);
        assert_eq!(
            node_status(tool_status(Some(AcpToolCallStatus::Pending))),
            "running"
        );
        assert_eq!(
            node_status(tool_status(Some(AcpToolCallStatus::RequiresAction))),
            "waiting"
        );
        assert_eq!(
            completed_at_for_status(AcpProjectedToolStatus::Waiting, "now"),
            None
        );
        assert_eq!(
            completed_at_for_status(AcpProjectedToolStatus::Interrupted, "now"),
            Some("now".to_owned())
        );
        assert!(is_acp_plan_mode_id("https://a.test/session-modes#plan"));
        assert!(is_acp_plan_mode_id("architect"));
        assert!(!is_acp_plan_mode_id("plan#build"));
    }

    #[test]
    fn picks_permission_options() {
        let request = json!({"options": [
            {"kind": "allow_once", "optionId": "once"},
            {"kind": "reject_once", "optionId": "no"},
        ]});
        let pick = |decision| select_permission_option_id(&request, decision);
        assert_eq!(
            pick(ProviderApprovalDecision::AcceptForSession).as_deref(),
            Some("once")
        );
        assert_eq!(
            pick(ProviderApprovalDecision::Decline).as_deref(),
            Some("no")
        );
        assert_eq!(
            select_auto_approved_permission_option(&request).as_deref(),
            Some("once")
        );
        let always = json!({"options": [{"kind": "allow_always", "optionId": "a"}]});
        assert_eq!(
            select_auto_approved_permission_option(&always).as_deref(),
            Some("a")
        );
    }

    #[test]
    fn keeps_continuations_for_the_wake_buffer() {
        assert!(acp_carryover_terminal_should_clear_continuation(false, 0));
        assert!(!acp_carryover_terminal_should_clear_continuation(true, 0));
        assert!(acp_turn_start_should_preserve_continuation(true, false, 1));
        assert!(!acp_turn_start_should_preserve_continuation(true, true, 1));
        assert!(acp_post_settle_monitor_prompt_should_suppress(Some(
            AcpBackgroundTaskStatus::Running
        )));
        assert!(!acp_post_settle_monitor_prompt_should_suppress(None));
    }

    #[tokio::test]
    async fn a_deferred_completes_once_for_every_waiter() {
        let deferred = AcpDeferred::<u8>::new();
        let waiter = deferred.clone();
        let (seen, ()) = tokio::join!(waiter.wait(), async {
            assert!(deferred.succeed(1));
        });
        assert_eq!(seen, 1);
        assert!(!deferred.succeed(2));
        assert_eq!(deferred.wait().await, 1);
    }

    #[test]
    fn an_ordered_map_keeps_insertion_order() {
        let mut map = AcpOrderedMap::default();
        map.insert("b".to_owned(), 1);
        map.insert("a".to_owned(), 2);
        map.insert("b".to_owned(), 3);
        assert_eq!(map.keys().collect::<Vec<_>>(), ["b", "a"]);
        assert_eq!(map.remove("b"), Some(3));
        assert_eq!(map.len(), 1);
    }
}

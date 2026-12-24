#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! Port of `packages/provider-acp/src/server/adapter.ts` lines 1–331 (part 1): the prompt resend
//! rules and the types the adapter's other parts share.
//!
//! `AcpSessionRuntime`, `AcpSharedProcessPool` and the `effect-acp` schema types have no Rust port
//! yet. The first two are type parameters here, and the schema values stay decoded JSON.

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::time::Duration;

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::provider_adapter_input::ProviderAdapterV2RuntimePolicy;
use crate::provider_core::server_app_context::AppContextEntry;
use crate::provider_options::ModelSelection;
use crate::server_acp_session_router::{AcpError, AcpRequestContext};
use crate::server_notification::BackgroundWork;

pub const ACP_PROTOCOL: &str = "acp.ndjson-jsonrpc";

/// Grok summaries can trail hydrated tools by over two seconds; shorter waits split the wake.
pub const ACP_DEFERRED_FINALIZE_DEBOUNCE: Duration = Duration::from_millis(3000);
/// A model can stay silent this long before the first token of a reply the agent started itself.
pub const ACP_OPEN_REPLY_QUIET_LIMIT: Duration = Duration::from_secs(2 * 60);
pub const ACP_BUSY_PROMPT_RETRY_INTERVAL: Duration = Duration::from_secs(1);
/// Agents such as omp advertise a loaded session's commands shortly after answering session/load.
pub const ACP_LOADED_COMMANDS_WAIT: Duration = Duration::from_secs(2);
pub const ACP_PROMPT_INACTIVITY_SLICE_MILLIS: i64 = 60_000;
pub const ACP_HOST_SLEEP_TOLERANCE_MILLIS: i64 = 10_000;

/// pi-agent-core agents (oh-my-pi) end a turn while background work runs and reject prompts until
/// it finishes; the prompt is resent rather than failing the turn.
pub fn is_agent_busy_prompt_error(error: &AcpError) -> bool {
    error.tag() == "AcpRequestError"
        && error
            .error_message
            .starts_with("Agent is already processing")
}

/// `mergeAcpAppContext`.
pub fn merge_acp_app_context(
    base: Option<&HashMap<String, String>>,
    entries: &[AppContextEntry],
) -> HashMap<String, String> {
    let mut merged = base.cloned().unwrap_or_default();
    for entry in entries {
        merged.insert(entry.key.clone(), entry.text.clone());
    }
    merged
}

/// Kilo (an OpenCode fork) sometimes refuses `session/prompt` with a bare -32603 "OpenCode service
/// failure" before it starts any work, and the same prompt goes through moments later. Nothing ran,
/// so a few spaced resends are safe; a refusal after the agent made progress still fails the turn.
pub const ACP_REFUSED_PROMPT_RESEND_DELAYS: [Duration; 2] =
    [Duration::from_secs(2), Duration::from_secs(5)];

/// Only Kilo's own refusal: other -32603 answers are real prompt failures and still fail the turn.
pub fn is_refused_prompt_error(error: &AcpError) -> bool {
    error.tag() == "AcpRequestError"
        && error.code == -32603
        && error.error_message.contains("OpenCode service failure")
}

/// The live turn `sendPromptWhenIdle` watches.
pub trait AcpPromptTurn {
    fn interrupted(&self) -> bool;
    fn finalized(&self) -> bool;
    /// Epoch milliseconds.
    fn last_agent_update_at(&self) -> Option<i64>;
}

/// `sendPromptWhenIdle`. `now` and `sleep` are the clock that also dates the turn's updates.
pub async fn send_prompt_when_idle<A, F, S>(
    turn: &(impl AcpPromptTurn + ?Sized),
    mut prompt: impl FnMut() -> F,
    superseded: impl Fn() -> bool,
    now: impl Fn() -> i64,
    sleep: impl Fn(Duration) -> S,
) -> Result<A, AcpError>
where
    F: Future<Output = Result<A, AcpError>>,
    S: Future<Output = ()>,
{
    // A Stop or a prompt-steer can land during the wait, so both are rechecked before each resend.
    let stopped = || turn.interrupted() || turn.finalized() || superseded();
    let mut refused_resends = 0;
    loop {
        let sent_at = now();
        let error = match prompt().await {
            Ok(result) => return Ok(result),
            Err(error) => error,
        };
        if stopped() {
            return Err(error);
        }
        let delay = if is_agent_busy_prompt_error(&error) {
            ACP_BUSY_PROMPT_RETRY_INTERVAL
        } else if is_refused_prompt_error(&error) {
            let progressed = turn
                .last_agent_update_at()
                .is_some_and(|updated_at| updated_at >= sent_at);
            match ACP_REFUSED_PROMPT_RESEND_DELAYS.get(refused_resends) {
                Some(delay) if !progressed => {
                    refused_resends += 1;
                    eprintln!(
                        "ACP agent refused the prompt before starting; resending attempt={refused_resends}"
                    );
                    *delay
                }
                _ => return Err(error),
            }
        } else {
            return Err(error);
        };
        sleep(delay).await;
        if stopped() {
            return Err(error);
        }
    }
}

/// `pendingAcpTextFlushes`: pending flushes approximate the open text streams across this process.
/// First chunks and segment-close events go out immediately; later chunks coalesce into full-text
/// snapshots, which avoids quadratic output.
pub static PENDING_ACP_TEXT_FLUSHES: AtomicUsize = AtomicUsize::new(0);

/// Subagent messages are stored as finished, so they skip the server's paragraph throttle and every
/// snapshot is persisted. Match that throttle's 400 ms cadence.
pub const ACP_SUBAGENT_TEXT_FLUSH_INTERVAL: Duration = Duration::from_millis(400);

/// Output of the running prompt. Session metadata and unknown updates do not reset its timeout.
pub const ACP_PROMPT_ACTIVITY_UPDATES: [&str; 14] = [
    "agent_message",
    "agent_message_chunk",
    "agent_thought",
    "agent_thought_chunk",
    "tool_call",
    "tool_call_update",
    "tool_call_content_chunk",
    "terminal_output_chunk",
    "terminal_update",
    "plan",
    "plan_update",
    "plan_removed",
    "compaction_update",
    "compaction_summary_chunk",
];

/// `EffectAcpSchema.McpServer`.
pub type AcpMcpServer = Value;

/// `AcpSessionRuntimeOptions["clientInfo"]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpClientInfo {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub version: String,
}

/// `AcpSessionRequestLogEvent["status"]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AcpSessionRequestStatus {
    Started,
    Succeeded,
    Failed,
}

/// `AcpSessionRequestLogEvent`.
#[derive(Debug, Clone, PartialEq)]
pub struct AcpSessionRequestLogEvent {
    pub method: String,
    pub payload: Value,
    pub status: AcpSessionRequestStatus,
    pub result: Option<Value>,
    pub cause: Option<AcpError>,
}

/// `EffectAcpProtocol.AcpProtocolLogEvent`; `direction` is `incoming` or `outgoing` and `stage` is
/// `raw`, `decoded` or `decode_failed`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AcpProtocolLogEvent {
    pub direction: &'static str,
    pub stage: &'static str,
    pub payload: Value,
}

/// A callback that returns an effect which cannot fail.
pub type AcpCallback<Input> = Arc<dyn Fn(Input) -> BoxFuture<'static, ()> + Send + Sync>;

/// `AcpSessionRuntimeOptions["protocolLogging"]`.
#[derive(Clone, Default)]
pub struct AcpProtocolLogging {
    pub log_incoming: Option<bool>,
    pub log_outgoing: Option<bool>,
    pub logger: Option<AcpCallback<AcpProtocolLogEvent>>,
}

/// `AcpSessionRuntimeOptions["sessionMeta"]`: the session `_meta` for an initialize result.
pub type AcpSessionMetaFn = Arc<dyn Fn(&Value) -> Option<Map<String, Value>> + Send + Sync>;

pub struct AcpOutgoingResponseFailure {
    pub request_id: String,
    pub error: AcpError,
}

pub struct AcpIncomingRequest {
    pub request_id: String,
    pub method: String,
    pub payload: Value,
}

/// `AcpAdapterV2RuntimeInput`; `Pool` is `AcpSharedProcessPool`.
#[derive(Clone)]
pub struct AcpAdapterV2RuntimeInput<Pool> {
    pub cwd: String,
    pub runtime_policy: ProviderAdapterV2RuntimePolicy,
    /// The selection the new runtime starts from, so launch flags are per spawn, not per adapter.
    pub model_selection: ModelSelection,
    pub extra_roots: Option<Vec<String>>,
    pub mcp_servers: Vec<AcpMcpServer>,
    pub acp_mcp_servers: Option<Vec<AcpMcpServer>>,
    pub http_mcp_servers: Option<Vec<AcpMcpServer>>,
    pub process_environment: Option<HashMap<String, String>>,
    /// Set when sessions share agent processes; the runtime factory passes it to the runtime.
    pub shared_processes: Option<Pool>,
    pub resume_session_id: Option<String>,
    pub interrupt_prompt_on_cancel: Option<bool>,
    pub session_meta: Option<AcpSessionMetaFn>,
    /// `InitializeRequest["clientCapabilities"]`.
    pub client_capabilities: Option<Value>,
    pub client_info: AcpClientInfo,
    pub request_logger: Option<AcpCallback<AcpSessionRequestLogEvent>>,
    pub protocol_logging: AcpProtocolLogging,
    pub on_termination: AcpCallback<AcpError>,
    pub on_outgoing_response_failure: Option<AcpCallback<AcpOutgoingResponseFailure>>,
    /// Receives the request id.
    pub on_outgoing_response: Option<AcpCallback<String>>,
    pub on_incoming_request: Option<AcpCallback<AcpIncomingRequest>>,
    /// The `AgentScopeThreadId` service `makeRuntime` runs with.
    pub agent_scope_thread_id: Option<String>,
}

/// `AcpAdapterV2NativeLogging`.
#[derive(Clone, Default)]
pub struct AcpAdapterV2NativeLogging {
    pub request_logger: Option<AcpCallback<AcpSessionRequestLogEvent>>,
    pub protocol_logging: Option<AcpProtocolLogging>,
}

/// `AcpAdapterV2UserInputRequest`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpAdapterV2UserInputRequest {
    pub native_item_id: String,
    pub native_request_id: String,
    /// `OrchestrationV2UserInputQuestion` values.
    pub questions: Vec<Value>,
}

/// The input of `reportProviderRetry`.
#[derive(Debug, Clone, PartialEq)]
pub struct AcpProviderRetryReport {
    pub session_id: String,
    /// `OrchestrationV2ProviderFailure`.
    pub failure: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpSubagentStatus {
    Completed,
    Failed,
    Cancelled,
}

/// The input of `finishSubagent`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpSubagentNotice {
    pub session_id: String,
    pub child_session_id: String,
    pub status: AcpSubagentStatus,
    pub result: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpBackgroundTaskStatus {
    Running,
    Completed,
    Failed,
}

/// The input of `applyBackgroundTaskMutation`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpBackgroundTaskMutation {
    pub session_id: String,
    pub task_id: String,
    pub status: AcpBackgroundTaskStatus,
    pub output: Option<String>,
    pub report: Option<BackgroundWork>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpForegroundState {
    Running,
    Idle,
}

/// The input of `reportForegroundWork`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpForegroundWorkNotice {
    pub session_id: String,
    pub state: AcpForegroundState,
}

/// What `requestUserInput` resolves to.
pub struct AcpUserInputResponse {
    pub acknowledge_native_response: BoxFuture<'static, Result<(), AcpError>>,
    /// `ProviderUserInputAnswers`.
    pub answers: Option<Map<String, Value>>,
}

pub type AcpRequestUserInputFn = Arc<
    dyn Fn(
            AcpAdapterV2UserInputRequest,
            AcpRequestContext,
        ) -> BoxFuture<'static, Result<AcpUserInputResponse, AcpError>>
        + Send
        + Sync,
>;

/// `AcpAdapterV2ExtensionContext`; `Runtime` is the `AcpSessionRuntime` service.
#[derive(Clone)]
pub struct AcpAdapterV2ExtensionContext<Runtime> {
    pub runtime: Runtime,
    pub report_provider_retry: AcpCallback<AcpProviderRetryReport>,
    pub finish_subagent: AcpCallback<AcpSubagentNotice>,
    pub apply_background_task_mutation: AcpCallback<AcpBackgroundTaskMutation>,
    /// For compactions reported outside ACP `compaction_update`. Receives the session id.
    pub mark_session_compacted: AcpCallback<String>,
    /// For agents that hold `session/prompt` past their foreground work on ACP v1. An idle settles
    /// the run only after a `running` report during it, so an earlier prompt's idle cannot.
    pub report_foreground_work: AcpCallback<AcpForegroundWorkNotice>,
    pub request_user_input: AcpRequestUserInputFn,
    /// Receives the plan's Markdown.
    pub capture_proposed_plan: AcpCallback<String>,
    pub last_proposed_plan_markdown:
        Arc<dyn Fn() -> BoxFuture<'static, Option<String>> + Send + Sync>,
}

pub mod acp_completed_turn_should_terminalize_tool;
pub mod acp_driver_services;
pub mod acp_mcp_call_launcher;
pub mod acp_model_selection_error;
pub mod acp_negotiated_flag;
pub mod acp_runtime;
pub mod acp_session;
pub mod acp_session_parts;
pub mod acp_session_runtime_options;
pub mod acp_session_scope;
pub mod acp_session_test_support;
pub mod acp_wire_test_support;
pub mod active_context;
pub mod apply_finalized_active_turn_subagent_terminal;
pub mod can_report_background_work;
pub mod close_agent_request;
pub mod command_exit_code;
pub mod compact_tool_output;
pub mod created_at;
pub mod emit_notice;
pub mod emit_parts_test_support;
pub mod make_acp_adapter_v2;
pub mod make_runtime_mcp_bridge;
pub mod mark_pending_injected_report;
pub mod native_child;
pub mod node_status;
pub mod prompt_inactivity_paused;
pub mod publish_text_segment;
pub mod read_modes;
pub mod start_turn_unlocked;
pub mod update_carryover_subagent_status;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::future::ready;

    use pretty_assertions::assert_eq;

    use super::*;

    #[derive(Default)]
    struct Turn {
        interrupted: Cell<bool>,
        finalized: Cell<bool>,
        updated_at: Cell<Option<i64>>,
    }

    impl AcpPromptTurn for Turn {
        fn interrupted(&self) -> bool {
            self.interrupted.get()
        }
        fn finalized(&self) -> bool {
            self.finalized.get()
        }
        fn last_agent_update_at(&self) -> Option<i64> {
            self.updated_at.get()
        }
    }

    fn error(code: i64, message: &str) -> AcpError {
        AcpError {
            code,
            error_message: message.to_owned(),
            ..AcpError::invalid_params("")
        }
    }

    fn busy() -> AcpError {
        error(-32000, "Agent is already processing a prompt")
    }

    fn refused() -> AcpError {
        error(-32603, "Internal error: OpenCode service failure")
    }

    /// Sends against `answers`, running `during_sleep` in each wait. Returns the waits in seconds.
    async fn send(
        turn: &Turn,
        answers: Vec<Result<u8, AcpError>>,
        during_sleep: impl Fn(),
    ) -> (Result<u8, AcpError>, Vec<u64>) {
        let answers = RefCell::new(answers.into_iter());
        let waits = RefCell::new(Vec::new());
        let result = send_prompt_when_idle(
            turn,
            || ready(answers.borrow_mut().next().unwrap()),
            || false,
            || 1_000,
            |delay| {
                waits.borrow_mut().push(delay.as_secs());
                during_sleep();
                ready(())
            },
        )
        .await;
        (result, waits.into_inner())
    }

    #[tokio::test]
    async fn resends_while_the_agent_is_busy() {
        let answers = vec![Err(busy()), Err(busy()), Err(busy()), Ok(7)];
        let (result, waits) = send(&Turn::default(), answers, || {}).await;
        assert_eq!((result, waits), (Ok(7), vec![1, 1, 1]));
    }

    #[tokio::test]
    async fn resends_a_refused_prompt_twice_and_busy_waits_do_not_use_an_attempt() {
        let answers = vec![Err(refused()), Err(busy()), Err(refused()), Err(refused())];
        let (result, waits) = send(&Turn::default(), answers, || {}).await;
        assert_eq!((result, waits), (Err(refused()), vec![2, 1, 5]));
    }

    #[tokio::test]
    async fn fails_a_refusal_after_the_agent_made_progress() {
        let turn = Turn::default();
        turn.updated_at.set(Some(1_000));
        let (result, waits) = send(&turn, vec![Err(refused())], || {}).await;
        assert_eq!((result, waits), (Err(refused()), vec![]));

        turn.updated_at.set(Some(999));
        let (result, waits) = send(&turn, vec![Err(refused()), Ok(1)], || {}).await;
        assert_eq!((result, waits), (Ok(1), vec![2]));
    }

    #[tokio::test]
    async fn a_stop_ends_the_resends() {
        let turn = Turn::default();
        let (result, waits) = send(&turn, vec![Err(busy())], || turn.interrupted.set(true)).await;
        assert_eq!((result, waits), (Err(busy()), vec![1]));

        let turn = Turn::default();
        turn.finalized.set(true);
        let (result, waits) = send(&turn, vec![Err(busy())], || {}).await;
        assert_eq!((result, waits), (Err(busy()), vec![]));
    }

    #[tokio::test]
    async fn a_superseding_prompt_ends_the_resends() {
        let superseded = Cell::new(false);
        let sends = Cell::new(0);
        let result: Result<u8, AcpError> = send_prompt_when_idle(
            &Turn::default(),
            || {
                sends.set(sends.get() + 1);
                ready(Err(busy()))
            },
            || superseded.get(),
            || 1_000,
            |_| {
                superseded.set(true);
                ready(())
            },
        )
        .await;
        assert_eq!((result, sends.get()), (Err(busy()), 1));
    }

    #[tokio::test]
    async fn other_failures_are_not_resent() {
        let failure = error(-32603, "Internal error");
        let (result, waits) = send(&Turn::default(), vec![Err(failure.clone())], || {}).await;
        assert_eq!((result, waits), (Err(failure), vec![]));
        assert!(!is_refused_prompt_error(&error(
            -32000,
            "OpenCode service failure"
        )));
    }

    #[test]
    fn merges_app_context_by_key() {
        let entry = |key: &str, text: &str| AppContextEntry {
            key: key.to_owned(),
            text: text.to_owned(),
            trusted: None,
        };
        let base = merge_acp_app_context(None, &[entry("a", "1"), entry("b", "2")]);
        let merged = merge_acp_app_context(Some(&base), &[entry("b", "3")]);
        assert_eq!(merged.get("a").map(String::as_str), Some("1"));
        assert_eq!(merged.get("b").map(String::as_str), Some("3"));
        assert_eq!(base.get("b").map(String::as_str), Some("2"));
    }
}

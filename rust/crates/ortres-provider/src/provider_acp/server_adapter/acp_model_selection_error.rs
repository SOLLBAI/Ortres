#![allow(dead_code, clippy::type_complexity)]

//! Port of `packages/provider-acp/src/server/adapter.ts` lines 332–786: the model-selection error,
//! the prompt usage math and the flavor. The flavor's callbacks are boxed closures; an absent
//! optional callback is `None`.

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::{Map, Value};

use super::acp_negotiated_flag::{
    AcpAdapterV2SubagentUpdate, AcpNegotiatedFlag, AcpSubagentSessionEvent,
};
use super::node_status::PromptOutcomeCheck;
use super::{
    AcpAdapterV2ExtensionContext, AcpAdapterV2RuntimeInput, AcpBackgroundTaskStatus, AcpCallback,
    AcpSubagentStatus,
};
use crate::acp_session_config::AcpSessionModeState;
use crate::acp_tool_call::AcpToolCallState;
use crate::adapter_event::{OrchestrationV2ProviderFailure, ThreadDisposition};
use crate::provider_acp_registry::server_probe::acp_registry_probe_result::AcpSessionRuntimeStartResult;
use crate::provider_adapter_error::ProviderAdapterV2Error;
use crate::provider_adapter_input::{
    ProviderAdapterV2RuntimePolicy, ProviderAdapterV2TurnInput, RuntimeMode,
};
use crate::provider_options::ModelSelection;
use crate::server_acp_session_router::AcpError;
use crate::server_client_policy::AcpPermissionDisposition;
use crate::turn_token_usage::{TurnTokenUsage, UsageScope, UsageStatus};

/// A thrown value the TS callbacks receive as `unknown`.
pub type AcpCause = dyn std::error::Error + 'static;

/// An effect without input.
pub type AcpEffect<Output> = Arc<dyn Fn() -> BoxFuture<'static, Output> + Send + Sync>;
/// A pure callback over one borrowed value.
pub type AcpRead<Input, Output> = Arc<dyn Fn(&Input) -> Output + Send + Sync>;
/// An effect of one owned value.
pub type AcpTask<Input, Output> = Arc<dyn Fn(Input) -> BoxFuture<'static, Output> + Send + Sync>;

pub struct AcpAttachmentPromptInput {
    pub text: String,
    /// `ChatAttachment` values.
    pub attachments: Vec<Value>,
    pub resolve_attachment_path: Arc<dyn Fn(&Value) -> Option<String> + Send + Sync>,
    /// `AgentCapabilities["promptCapabilities"]`.
    pub prompt_capabilities: Option<Value>,
}

pub struct AcpUrlElicitation {
    pub elicitation_id: String,
    pub url: String,
    pub message: String,
}

pub struct AcpExtractedElicitationForm {
    /// `OrchestrationV2UserInputQuestion` values.
    pub questions: Vec<Value>,
    /// Answers to a `CreateElicitationResponse`.
    pub respond: Box<dyn Fn(&Map<String, Value>) -> Value + Send + Sync>,
}

pub struct AcpExtractedPermissionQuestion {
    /// `OrchestrationV2UserInputQuestion`.
    pub question: Value,
    /// Answers to a `RequestPermissionResponse`.
    pub respond: Box<dyn Fn(&Map<String, Value>) -> Option<Value> + Send + Sync>,
}

pub struct AcpClientFileSystem {
    /// `(ReadTextFileRequest, cwd, extraRoots)`: `extraRoots` are the folders the active policy
    /// grants besides `cwd`.
    pub read_text_file: Arc<
        dyn Fn(Value, Option<String>, Vec<String>) -> BoxFuture<'static, Result<Value, AcpError>>
            + Send
            + Sync,
    >,
    pub write_text_file: Option<
        Arc<
            dyn Fn(Value, Option<String>) -> BoxFuture<'static, Result<Value, AcpError>>
                + Send
                + Sync,
        >,
    >,
}

pub struct AcpApplyModelSelectionInput<Runtime> {
    pub runtime: Runtime,
    pub start_result: AcpSessionRuntimeStartResult,
    pub model_selection: ModelSelection,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpSessionConfigValue {
    pub id: String,
    pub value: String,
}

pub struct AcpSteerSendInput<Runtime> {
    pub runtime: Runtime,
    pub session_id: String,
    pub text: String,
    /// `ContentBlock` values.
    pub images: Vec<Value>,
}

pub struct AcpSteering<Runtime> {
    /// Resolves to the agent's id for the queued message, when it has one.
    pub send: AcpTask<AcpSteerSendInput<Runtime>, Result<Option<String>, AcpError>>,
    pub injected_steer_id: Option<AcpRead<Value, Option<String>>>,
}

pub struct AcpForkFromTurn {
    /// Reads the `initialize` result.
    pub supported: AcpRead<Value, bool>,
    /// Reads a `SessionNotification`.
    pub native_turn_id: AcpRead<Value, Option<String>>,
    /// The `session/fork` `_meta` for a native turn id.
    pub fork_meta: AcpRead<str, Value>,
}

pub struct AcpCompactSession<Runtime> {
    pub supported: AcpRead<Value, bool>,
    /// `(runtime, sessionId)`.
    pub compact:
        Arc<dyn Fn(Runtime, String) -> BoxFuture<'static, Result<(), AcpError>> + Send + Sync>,
}

/// One entry of `extractBackgroundToolMutation` / `extractBackgroundTaskCompletion`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpBackgroundToolMutation {
    pub task_id: String,
    pub status: AcpBackgroundTaskStatus,
    pub append_output: String,
}

/// `status` is only ever `Completed` or `Failed`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpSubagentEndNotice {
    pub child_session_id: String,
    pub status: AcpSubagentStatus,
}

pub struct AcpPostSettleCommandHold {
    pub timeout: Duration,
    pub is_command: AcpRead<AcpToolCallState, bool>,
}

pub struct AcpCancelAfterPromptStarts {
    /// Reads a `SessionUpdate`.
    pub is_start: AcpRead<Value, bool>,
    pub bound: Duration,
}

/// `AcpPromptOutcomeFailure`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpPromptOutcomeFailure {
    pub failure: OrchestrationV2ProviderFailure,
    pub thread_disposition: ThreadDisposition,
    /// The native session can carry on: the turn resends this prompt once before failing.
    pub resume_with: Option<String>,
}

/// `AcpAdapterV2Flavor`. `Runtime` is the `AcpSessionRuntime` service, `Pool` is
/// `AcpSharedProcessPool`.
pub struct AcpAdapterV2Flavor<Runtime, Pool = ()> {
    pub build_attachment_prompt:
        Option<AcpTask<AcpAttachmentPromptInput, Result<Vec<Value>, AcpError>>>,
    pub user_request_before_instructions: bool,
    pub prompt_failure: Option<AcpRead<AcpCause, OrchestrationV2ProviderFailure>>,
    pub checks_version_at_handshake: bool,
    /// Receives the session id.
    pub watch_prompt_outcome: Option<AcpTask<String, PromptOutcomeCheck>>,
    pub requires_sign_in: Option<AcpRead<AcpCause, bool>>,
    pub rewrite_user_text: Option<
        Arc<dyn Fn(String, ProviderAdapterV2TurnInput) -> BoxFuture<'static, String> + Send + Sync>,
    >,
    pub driver: String,
    /// `OrchestrationV2ProviderCapabilities`.
    pub capabilities: Value,
    pub supports_native_goals: Option<AcpEffect<bool>>,
    pub client_capabilities_meta: Option<Value>,
    pub mcp_over_http: Option<bool>,
    pub defer_mcp_tools: Option<bool>,
    /// One update in, the updates to handle out.
    pub normalize_session_update: Option<Arc<dyn Fn(Value) -> Vec<Value> + Send + Sync>>,
    pub ignore_session_update: Option<AcpRead<Value, bool>>,
    pub on_available_commands_update: Option<AcpCallback<Vec<Value>>>,
    pub on_session_configuration_update: Option<
        Arc<
            dyn Fn(Vec<Value>, Option<AcpSessionModeState>, Option<Value>) -> BoxFuture<'static, ()>
                + Send
                + Sync,
        >,
    >,
    pub on_url_elicitation: Option<AcpTask<AcpUrlElicitation, bool>>,
    pub extract_elicitation_form: Option<AcpRead<Value, Option<AcpExtractedElicitationForm>>>,
    /// Wraps the startup effect, which resolves to whether the runtime started; the caller passes
    /// its result out through a channel.
    pub with_runtime_startup: Option<AcpTask<BoxFuture<'static, bool>, ()>>,
    pub supports_multiple_sessions_per_process: bool,
    /// On unless `Some(false)`.
    pub shared_process_needs_distinct_directories: Option<bool>,
    pub make_runtime: AcpTask<AcpAdapterV2RuntimeInput<Pool>, Result<Runtime, AcpError>>,
    pub custom_models: Option<Vec<String>>,
    pub always_set_model: bool,
    /// `ProviderOptionSelection` values.
    pub unset_option_defaults: Option<AcpEffect<Vec<Value>>>,
    pub resolve_model_id: Option<AcpRead<ModelSelection, Option<String>>>,
    /// `(previous, next)`.
    pub selection_requires_runtime_restart:
        Option<Arc<dyn Fn(&ModelSelection, &ModelSelection) -> bool + Send + Sync>>,
    pub model_option_arrives_late: bool,
    pub get_model_context_window: Option<
        Arc<dyn Fn(&ModelSelection, &AcpSessionRuntimeStartResult) -> Option<u64> + Send + Sync>,
    >,
    pub apply_model_selection:
        Option<AcpTask<AcpApplyModelSelectionInput<Runtime>, Result<Option<String>, AcpError>>>,
    pub owned_model_option_ids: Option<Vec<String>>,
    pub lock_session_mode_to_policy: bool,
    pub session_mode_for_policy: Option<AcpRead<ProviderAdapterV2RuntimePolicy, Option<String>>>,
    pub session_config_for_policy:
        Option<AcpRead<ProviderAdapterV2RuntimePolicy, Vec<AcpSessionConfigValue>>>,
    pub runtime_mode_for_session_mode: Option<AcpRead<str, Option<RuntimeMode>>>,
    pub client_file_system: Option<AcpClientFileSystem>,
    pub extract_permission_question: Option<AcpRead<Value, Option<AcpExtractedPermissionQuestion>>>,
    pub permission_disposition: Option<
        Arc<
            dyn Fn(&ProviderAdapterV2RuntimePolicy, &Value) -> AcpPermissionDisposition
                + Send
                + Sync,
        >,
    >,
    /// `ProviderApprovalOption` values.
    pub approval_options: Option<AcpRead<Value, Vec<Value>>>,
    /// `PermissionOption` values.
    pub answerable_permission_options: Option<AcpRead<Value, Vec<Value>>>,
    /// `(AcpSessionRuntimeEvent, cwd)`.
    pub on_session_event:
        Option<Arc<dyn Fn(Value, String) -> BoxFuture<'static, ()> + Send + Sync>>,
    pub subagents_idle_on_turn_completion: bool,
    /// `(sessionId, nativeTaskIds)` to the ids that still run.
    pub subagents_outliving_prompt:
        Option<Arc<dyn Fn(String, Vec<String>) -> BoxFuture<'static, Vec<String>> + Send + Sync>>,
    pub supports_compaction: bool,
    pub compact_via_advertised_command: bool,
    pub steering: Option<AcpSteering<Runtime>>,
    /// Reads the `initialize` result.
    pub steers_with_prompt: Option<AcpRead<Value, bool>>,
    pub fork_from_turn: Option<AcpForkFromTurn>,
    pub compact_session: Option<AcpCompactSession<Runtime>>,
    pub runtime_harness: Option<String>,
    pub register_extensions:
        Option<AcpTask<AcpAdapterV2ExtensionContext<Runtime>, Result<(), AcpError>>>,
    pub extract_subagent_session_event: Option<AcpRead<Value, Option<AcpSubagentSessionEvent>>>,
    pub extract_subagent_update:
        Option<AcpRead<AcpToolCallState, Option<AcpAdapterV2SubagentUpdate>>>,
    pub is_provisional_subagent_tool: Option<AcpRead<AcpToolCallState, bool>>,
    pub normalize_tool_call: Option<AcpRead<AcpToolCallState, AcpToolCallState>>,
    pub is_cancelled_tool_call: Option<AcpRead<Value, bool>>,
    pub extract_proposed_plan_markdown: Option<AcpRead<AcpToolCallState, Option<String>>>,
    pub extract_background_task_id: Option<AcpRead<AcpToolCallState, Option<String>>>,
    pub is_background_command_tool: Option<AcpRead<AcpToolCallState, bool>>,
    pub extract_background_tool_mutation: Option<AcpRead<str, Vec<AcpBackgroundToolMutation>>>,
    pub extract_subagent_end_notice: Option<AcpRead<str, Option<AcpSubagentEndNotice>>>,
    pub extract_background_task_completion:
        Option<AcpRead<AcpToolCallState, Vec<AcpBackgroundToolMutation>>>,
    pub is_persistent_background_tool: Option<AcpRead<AcpToolCallState, bool>>,
    pub tool_outlives_prompt: Option<AcpRead<AcpToolCallState, bool>>,
    pub post_settle_command_hold: Option<AcpPostSettleCommandHold>,
    pub is_provider_wake_notification: Option<AcpRead<Value, bool>>,
    pub defer_finalize_for_background_work: Option<AcpNegotiatedFlag>,
    pub reply_ends_with_usage_update: bool,
    /// Receives the session id.
    pub has_pending_reply: Option<AcpTask<String, bool>>,
    pub assert_complete: Option<AcpEffect<Result<(), AcpError>>>,
    pub interrupt_prompt_on_cancel: Option<bool>,
    pub cancel_after_prompt_starts: Option<AcpCancelAfterPromptStarts>,
    pub reports_per_turn_prompt_usage: bool,
    pub gemini_prompt_usage: bool,
    pub prompt_inactivity_timeout: Option<Duration>,
    pub restart_runtime_after_interrupt: bool,
    pub restart_runtime_after_prompt_error: Option<AcpRead<AcpCause, bool>>,
    pub observe_prompt_error: Option<Arc<dyn Fn(&AcpCause, Option<&ModelSelection>) + Send + Sync>>,
    pub restart_runtime_on_every_interrupt: bool,
    pub terminate_runtime_process_group_on_interrupt: bool,
    pub preserve_runtime_on_settled_interrupt: bool,
    pub enable_post_settle_continuation: Option<AcpNegotiatedFlag>,
    pub wake_on_detached_request: bool,
    pub follow_agent_work_state: bool,
    pub supports_image_prompts: bool,
    /// Reads the `initialize` result.
    pub session_carries_pull_request_linking: Option<AcpRead<Value, bool>>,
}

impl<Runtime, Pool> AcpAdapterV2Flavor<Runtime, Pool> {
    /// The required members; every optional one starts absent.
    pub fn new(
        driver: String,
        capabilities: Value,
        make_runtime: AcpTask<AcpAdapterV2RuntimeInput<Pool>, Result<Runtime, AcpError>>,
    ) -> Self {
        Self {
            build_attachment_prompt: None,
            user_request_before_instructions: false,
            prompt_failure: None,
            checks_version_at_handshake: false,
            watch_prompt_outcome: None,
            requires_sign_in: None,
            rewrite_user_text: None,
            driver,
            capabilities,
            supports_native_goals: None,
            client_capabilities_meta: None,
            mcp_over_http: None,
            defer_mcp_tools: None,
            normalize_session_update: None,
            ignore_session_update: None,
            on_available_commands_update: None,
            on_session_configuration_update: None,
            on_url_elicitation: None,
            extract_elicitation_form: None,
            with_runtime_startup: None,
            supports_multiple_sessions_per_process: false,
            shared_process_needs_distinct_directories: None,
            make_runtime,
            custom_models: None,
            always_set_model: false,
            unset_option_defaults: None,
            resolve_model_id: None,
            selection_requires_runtime_restart: None,
            model_option_arrives_late: false,
            get_model_context_window: None,
            apply_model_selection: None,
            owned_model_option_ids: None,
            lock_session_mode_to_policy: false,
            session_mode_for_policy: None,
            session_config_for_policy: None,
            runtime_mode_for_session_mode: None,
            client_file_system: None,
            extract_permission_question: None,
            permission_disposition: None,
            approval_options: None,
            answerable_permission_options: None,
            on_session_event: None,
            subagents_idle_on_turn_completion: false,
            subagents_outliving_prompt: None,
            supports_compaction: false,
            compact_via_advertised_command: false,
            steering: None,
            steers_with_prompt: None,
            fork_from_turn: None,
            compact_session: None,
            runtime_harness: None,
            register_extensions: None,
            extract_subagent_session_event: None,
            extract_subagent_update: None,
            is_provisional_subagent_tool: None,
            normalize_tool_call: None,
            is_cancelled_tool_call: None,
            extract_proposed_plan_markdown: None,
            extract_background_task_id: None,
            is_background_command_tool: None,
            extract_background_tool_mutation: None,
            extract_subagent_end_notice: None,
            extract_background_task_completion: None,
            is_persistent_background_tool: None,
            tool_outlives_prompt: None,
            post_settle_command_hold: None,
            is_provider_wake_notification: None,
            defer_finalize_for_background_work: None,
            reply_ends_with_usage_update: false,
            has_pending_reply: None,
            assert_complete: None,
            interrupt_prompt_on_cancel: None,
            cancel_after_prompt_starts: None,
            reports_per_turn_prompt_usage: false,
            gemini_prompt_usage: false,
            prompt_inactivity_timeout: None,
            restart_runtime_after_interrupt: false,
            restart_runtime_after_prompt_error: None,
            observe_prompt_error: None,
            restart_runtime_on_every_interrupt: false,
            terminate_runtime_process_group_on_interrupt: false,
            preserve_runtime_on_settled_interrupt: false,
            enable_post_settle_continuation: None,
            wake_on_detached_request: false,
            follow_agent_work_state: false,
            supports_image_prompts: false,
            session_carries_pull_request_linking: None,
        }
    }
}

/// Raised when an agent does not accept the session's model selection: the session's model option
/// does not offer it, or the agent answers the write with invalid params. `makeProviderFailure`
/// shows the message to the user; the agent's reply stays on `cause`.
#[derive(Debug, thiserror::Error)]
#[error(
    "The agent did not accept the model \"{model}\". Choose another model for this provider, then retry."
)]
pub struct AcpModelSelectionError {
    pub model: String,
    #[source]
    pub cause: Box<dyn std::error::Error + Send + Sync>,
}

impl AcpModelSelectionError {
    pub const TAG: &str = "AcpModelSelectionError";
}

/// `isAcpModelSelectionError`.
pub fn is_acp_model_selection_error(cause: &AcpCause) -> bool {
    cause.is::<AcpModelSelectionError>()
}

/// `isProviderCompactionUnsupportedError`.
pub fn is_provider_compaction_unsupported_error(cause: &AcpCause) -> bool {
    matches!(
        cause.downcast_ref::<ProviderAdapterV2Error>(),
        Some(ProviderAdapterV2Error::CompactionUnsupported { .. })
    )
}

/// Turn-start refusals that leave the session usable. Other start failures, such as a session that
/// cannot be reopened or a setup step that fails, can mean the agent lost the session, so the
/// server keeps its recovery for them.
pub fn refused_with_session_intact(cause: &AcpCause) -> bool {
    is_acp_model_selection_error(cause) || is_provider_compaction_unsupported_error(cause)
}

fn count(usage: &Value, key: &str) -> Option<f64> {
    usage.get(key).and_then(Value::as_f64)
}

/// A JS number as `JSON.stringify` keeps it: whole values without a fraction.
fn json_number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 {
        Value::from(value as i64)
    } else {
        Value::from(value)
    }
}

/// A prompt-steered turn spans several prompts, each reporting its own usage. `total` and `usage`
/// are ACP `Usage` objects.
pub fn add_acp_usage(total: Option<&Value>, usage: Option<&Value>) -> Option<Value> {
    let Some(usage) = usage.filter(|usage| !usage.is_null()) else {
        return total.cloned();
    };
    let Some(total) = total else {
        return Some(usage.clone());
    };
    let mut sum = Map::new();
    for key in ["totalTokens", "inputTokens", "outputTokens"] {
        let value = count(total, key).unwrap_or(0.0) + count(usage, key).unwrap_or(0.0);
        sum.insert(key.to_owned(), json_number(value));
    }
    for key in ["thoughtTokens", "cachedReadTokens", "cachedWriteTokens"] {
        let (left, right) = (count(total, key), count(usage, key));
        if left.is_some() || right.is_some() {
            let value = left.unwrap_or(0.0) + right.unwrap_or(0.0);
            sum.insert(key.to_owned(), json_number(value));
        }
    }
    Some(Value::Object(sum))
}

/// Maps one per-turn usage sample (flavors with `reports_per_turn_prompt_usage`) directly onto
/// `TurnTokenUsage`: the response's counters already cover exactly this prompt.
pub fn acp_per_turn_prompt_usage(
    usage: Option<&Value>,
    has_subagents: bool,
    terminal_status: &str,
    gemini_usage: bool,
) -> TurnTokenUsage {
    let mut result = TurnTokenUsage {
        usage_scope: UsageScope::MainAgent,
        cached_input_tokens: None,
        cache_creation_tokens: None,
        reasoning_tokens: None,
        has_subagents,
        models: None,
        local_command: None,
        other_usage: None,
        usage_status: UsageStatus::Unavailable,
        input_tokens: None,
        output_tokens: None,
    };
    let Some(usage) = usage.filter(|usage| !usage.is_null()) else {
        return result;
    };
    let tokens = |key: &str| {
        count(usage, key).map(|value| {
            // ACP token counts are non-negative integers.
            value.max(0.0) as u64
        })
    };
    let cached_read = tokens("cachedReadTokens");
    let mut input_tokens = tokens("inputTokens").unwrap_or(0);
    if gemini_usage {
        input_tokens = input_tokens.saturating_add(cached_read.unwrap_or(0));
    }
    let output_tokens = tokens("outputTokens").unwrap_or(0);
    // Input includes cache read + write and reasoning is a subset of output, so clamp counters
    // that exceed their parent. Cache writes are capped at whatever cache reads leave of input.
    result.cached_input_tokens = cached_read.map(|value| value.min(input_tokens));
    result.cache_creation_tokens = tokens("cachedWriteTokens").map(|value| {
        value.min(input_tokens.saturating_sub(result.cached_input_tokens.unwrap_or(0)))
    });
    result.reasoning_tokens = tokens("thoughtTokens").map(|value| value.min(output_tokens));
    result.usage_status = if terminal_status == "completed" {
        UsageStatus::Complete
    } else {
        UsageStatus::Partial
    };
    result.input_tokens = Some(input_tokens);
    result.output_tokens = Some(output_tokens);
    result
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn usage(sample: Value, subagents: bool, status: &str, gemini: bool) -> Value {
        let mapped = acp_per_turn_prompt_usage(Some(&sample), subagents, status, gemini);
        serde_json::to_value(mapped).unwrap()
    }

    #[test]
    fn maps_a_per_turn_sample_straight_onto_turn_token_usage() {
        let sample = json!({
            "inputTokens": 2453, "outputTokens": 4, "totalTokens": 2457,
            "cachedReadTokens": 512, "cachedWriteTokens": 32, "thoughtTokens": 3,
        });
        assert_eq!(
            usage(sample, false, "completed", false),
            json!({
                "usageScope": "main_agent", "usageStatus": "complete", "hasSubagents": false,
                "inputTokens": 2453, "outputTokens": 4, "cachedInputTokens": 512,
                "cacheCreationTokens": 32, "reasoningTokens": 3,
            })
        );
        // Antigravity 1.5+: inputTokens excludes cached reads.
        let sample = json!({
            "inputTokens": 2181, "outputTokens": 23, "totalTokens": 14323,
            "cachedReadTokens": 12119, "cachedWriteTokens": 0, "thoughtTokens": 19,
        });
        assert_eq!(
            usage(sample, false, "completed", true),
            json!({
                "usageScope": "main_agent", "usageStatus": "complete", "hasSubagents": false,
                "inputTokens": 14300, "outputTokens": 23, "cachedInputTokens": 12119,
                "cacheCreationTokens": 0, "reasoningTokens": 19,
            })
        );
    }

    #[test]
    fn clamps_subsets_that_exceed_their_parents_and_drops_unset_counters() {
        let sample = json!({
            "inputTokens": 100, "outputTokens": 10, "totalTokens": 110,
            "cachedReadTokens": 150, "cachedWriteTokens": 120, "thoughtTokens": 30,
        });
        assert_eq!(
            usage(sample, false, "completed", false),
            json!({
                "usageScope": "main_agent", "usageStatus": "complete", "hasSubagents": false,
                "inputTokens": 100, "outputTokens": 10, "cachedInputTokens": 100,
                "cacheCreationTokens": 0, "reasoningTokens": 10,
            })
        );
        let sample = json!({"inputTokens": 100, "outputTokens": 10, "totalTokens": 110});
        assert_eq!(
            usage(sample, false, "completed", false),
            json!({
                "usageScope": "main_agent", "usageStatus": "complete", "hasSubagents": false,
                "inputTokens": 100, "outputTokens": 10,
            })
        );
    }

    #[test]
    fn caps_cache_writes_at_the_input_left_over_after_cache_reads() {
        let sample = json!({
            "inputTokens": 100, "outputTokens": 10, "totalTokens": 110,
            "cachedReadTokens": 80, "cachedWriteTokens": 80,
        });
        assert_eq!(
            usage(sample, false, "completed", false),
            json!({
                "usageScope": "main_agent", "usageStatus": "complete", "hasSubagents": false,
                "inputTokens": 100, "outputTokens": 10, "cachedInputTokens": 80,
                "cacheCreationTokens": 20,
            })
        );
    }

    #[test]
    fn marks_usage_partial_on_a_non_completed_terminal_and_missing_usage_unavailable() {
        let sample = json!({"inputTokens": 100, "outputTokens": 10, "totalTokens": 110});
        assert_eq!(
            usage(sample, true, "interrupted", false),
            json!({
                "usageScope": "main_agent", "usageStatus": "partial", "hasSubagents": true,
                "inputTokens": 100, "outputTokens": 10,
            })
        );
        let missing = acp_per_turn_prompt_usage(None, false, "completed", false);
        assert_eq!(
            serde_json::to_value(missing).unwrap(),
            json!({
                "usageScope": "main_agent", "usageStatus": "unavailable", "hasSubagents": false,
            })
        );
    }

    #[test]
    fn adds_usage_across_prompts() {
        let first = json!({
            "totalTokens": 10, "inputTokens": 7, "outputTokens": 3, "thoughtTokens": 1,
            "cachedReadTokens": null,
        });
        let second = json!({"totalTokens": 5, "inputTokens": 4, "outputTokens": 1});
        assert_eq!(add_acp_usage(None, None), None);
        assert_eq!(
            add_acp_usage(Some(&first), Some(&Value::Null)),
            Some(first.clone())
        );
        assert_eq!(add_acp_usage(None, Some(&first)), Some(first.clone()));
        let sum = add_acp_usage(Some(&first), Some(&second)).unwrap();
        assert_eq!(
            serde_json::to_string(&sum).unwrap(),
            r#"{"totalTokens":15,"inputTokens":11,"outputTokens":4,"thoughtTokens":1}"#
        );
    }

    #[test]
    fn model_and_compaction_refusals_keep_the_session() {
        let rejected = AcpModelSelectionError {
            model: "gpt-9".to_owned(),
            cause: Box::new(AcpError::invalid_params("no")),
        };
        assert_eq!(
            rejected.to_string(),
            "The agent did not accept the model \"gpt-9\". Choose another model for this provider, then retry."
        );
        assert!(refused_with_session_intact(&rejected));
        let unsupported = ProviderAdapterV2Error::CompactionUnsupported {
            driver: "kiro".to_owned(),
            provider_thread_id: "thread".to_owned(),
        };
        assert!(refused_with_session_intact(&unsupported));
        assert!(!refused_with_session_intact(&AcpError::invalid_params(
            "no"
        )));
    }
}

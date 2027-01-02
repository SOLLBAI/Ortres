#![allow(dead_code)]

//! Port of `packages/provider-cursor/src/server/CursorAgentSdk.ts` lines 1–353 (part 1 of 4).
//!
//! Shared constants, runner error, usage-limit/reason helpers, checkpoint
//! decoding, and the session/run/log types: `CURSOR_AGENT_SDK_PROTOCOL`,
//! `CURSOR_PROVIDER`, `CursorAgentSdkRunnerError`, `cursorSdkFailureMessage`,
//! `CURSOR_USAGE_LIMIT_CODE`, `isCursorUsageLimitError`, `GENERIC_SDK_ERROR_CODES`,
//! `sdkErrorReason`, `isCursorAgentSdkRunnerError`, `CursorAgentSdkOpenInput`,
//! `CursorAgentSdkSendInput`, `CursorBackgroundShellRef`,
//! `CursorBackgroundShellEvent`, `CursorAgentSdkRun`, `CursorContextUsage`,
//! `CursorCheckpoint`, `decodeCursorCheckpoint`, `CursorAgentSdkSession`,
//! `CursorAgentSdkTextGenerateInput`, `CursorAgentSdkRunner`,
//! `CursorAgentSdkLoggedAgentOptions`, `CursorAgentSdkLoggedSendOptions`,
//! `CursorAgentSdkProtocolLogEvent`. Depends on the `CursorSdk` (#2091) and
//! `ProviderEventLoggers` (#2083) ports; the remaining declarations
//! (lines 354–1131) belong to parts 2–4.
//!
//! The `@cursor/sdk` and contracts types are not generated into
//! `ortres-types` yet, so the fields this part reads/returns are modelled
//! locally with exact JSON field names. The services are traits, so the out-of-process
//! runner and test doubles are interchangeable.

pub mod cursor_agent_sdk_protocol_logger;

use std::sync::Arc;

use cursor_agent_sdk_protocol_logger::CursorAgentSdkSendCallbacks;
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const CURSOR_AGENT_SDK_PROTOCOL: &str = "cursor-agent-sdk.local";

/// `CURSOR_PROVIDER = ProviderDriverKind.make("cursor")`.
pub const CURSOR_PROVIDER: &str = "cursor";

/// `CursorAgentSdkRunnerError` (`Schema.TaggedError`): `method` + `cause`.
#[derive(Debug, Clone, PartialEq)]
pub struct CursorAgentSdkRunnerError {
    pub method: String,
    pub cause: String,
    /// The thrown value behind `cause` (name, SDK kind, code, status, nested causes), when the
    /// runner has it.
    pub cause_value: Option<Value>,
}

impl std::fmt::Display for CursorAgentSdkRunnerError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for CursorAgentSdkRunnerError {}

impl CursorAgentSdkRunnerError {
    pub fn new(method: &str, cause: impl Into<String>) -> Self {
        Self {
            method: method.to_string(),
            cause: cause.into(),
            cause_value: None,
        }
    }

    pub fn message(&self) -> String {
        format!("Cursor Agent SDK {} failed.", self.method)
    }
}

pub fn cursor_sdk_failure_message(error: &CursorAgentSdkRunnerError) -> String {
    match sdk_error_reason(Some(&error.cause)) {
        None => error.message(),
        Some(reason) => format!("Cursor Agent SDK {} failed: {}", error.method, reason),
    }
}

// The SDK maps backend details to codes like PRO_USER_USAGE_LIMIT or RATE_LIMITED, without a status.
pub const CURSOR_USAGE_LIMIT_CODE: &str = r"^\w*_usage_limit$";

fn is_usage_limit_code(code: &str) -> bool {
    let lowered = code.to_lowercase();
    lowered.strip_suffix("_usage_limit").is_some_and(|prefix| {
        !prefix.is_empty()
            && prefix
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

fn is_rate_limit_code(code: &str) -> bool {
    let lowered = code.to_lowercase();
    if matches!(
        lowered.as_str(),
        "resource_exhausted" | "rate_limited" | "rate_limited_changeable"
    ) {
        return true;
    }
    ["_rate_limit_exceeded", "_rate_limit"]
        .iter()
        .any(|suffix| {
            lowered.strip_suffix(suffix).is_some_and(|prefix| {
                !prefix.is_empty()
                    && prefix
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_')
            })
        })
}

fn is_usage_limit_message(message: &str) -> bool {
    let lowered = message.to_lowercase();
    [
        "usage limit reached",
        "usage limit exceeded",
        "hit your usage limit",
        "out of usage",
        "usage limits",
        "increase limits for faster responses",
    ]
    .iter()
    .any(|phrase| lowered.contains(phrase))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorLimitKind {
    Usage,
    Rate,
}

pub const CURSOR_RATE_LIMIT_MESSAGE: &str = "The model provider is rate-limiting or temporarily out of capacity. Please try again in a moment.";

/// An SDK error object shape (fields inspected by the helpers).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SdkErrorShape {
    pub message: Option<String>,
    pub code: Option<String>,
    pub status: Option<i64>,
    pub name: Option<String>,
}

impl From<&Value> for SdkErrorShape {
    fn from(error: &Value) -> Self {
        let text = |key: &str| error.get(key).and_then(Value::as_str).map(str::to_owned);
        Self {
            message: text("message"),
            code: text("code"),
            status: error.get("status").and_then(Value::as_i64),
            name: text("name"),
        }
    }
}

pub fn is_cursor_agent_sdk_runner_error(error: Option<&CursorAgentSdkRunnerError>) -> bool {
    error.is_some()
}

fn kind_of(error: &SdkErrorShape) -> Option<CursorLimitKind> {
    if error.code.as_deref().is_some_and(is_usage_limit_code)
        || error.message.as_deref().is_some_and(is_usage_limit_message)
    {
        return Some(CursorLimitKind::Usage);
    }
    if error.name.as_deref() == Some("RateLimitError")
        || error.status == Some(429)
        || error.code.as_deref().is_some_and(is_rate_limit_code)
    {
        return Some(CursorLimitKind::Rate);
    }
    None
}

pub fn cursor_limit_kind(
    cause: Option<&CursorAgentSdkRunnerError>,
    error: Option<&SdkErrorShape>,
) -> Option<CursorLimitKind> {
    let thrown = cause
        .and_then(|cause| cause.cause_value.as_ref())
        .map(SdkErrorShape::from);
    kind_of(error.or(thrown.as_ref())?)
}

pub fn is_cursor_usage_limit_error(
    cause: Option<&CursorAgentSdkRunnerError>,
    error: Option<&SdkErrorShape>,
) -> bool {
    cursor_limit_kind(cause, error) == Some(CursorLimitKind::Usage)
}

pub fn is_cursor_rate_limit_error(
    cause: Option<&CursorAgentSdkRunnerError>,
    error: Option<&SdkErrorShape>,
) -> bool {
    cursor_limit_kind(cause, error) == Some(CursorLimitKind::Rate)
}

pub const GENERIC_SDK_ERROR_CODES: [&str; 3] = ["", "error", "unknown"];

/// `sdkErrorReason` (not exported in TS; kept private-shape for the message builder).
pub fn sdk_error_reason(cause_message: Option<&str>) -> Option<String> {
    let message = cause_message?.trim();
    if message.is_empty() {
        return None;
    }
    Some(message.to_string())
}

pub(crate) fn sdk_error_reason_detailed(error: &SdkErrorShape) -> Option<String> {
    let message = error.message.as_deref()?.trim();
    if message.is_empty() {
        return None;
    }
    let mut details: Vec<String> = Vec::new();
    if let Some(code) = error.code.as_deref()
        && !GENERIC_SDK_ERROR_CODES.contains(&code)
        && !message.contains(code)
    {
        details.push(code.to_string());
    }
    if let Some(status) = error.status {
        details.push(format!("HTTP {status}"));
    }
    if details.is_empty() {
        Some(message.to_string())
    } else {
        Some(format!("{} ({})", message, details.join(", ")))
    }
}

/// `CursorAgentSdkOpenInput`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CursorAgentSdkOpenInput {
    pub operation: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(rename = "storeCwd", default, skip_serializing_if = "Option::is_none")]
    pub store_cwd: Option<String>,
    pub options: Value,
    #[serde(rename = "threadId")]
    pub thread_id: String,
    #[serde(rename = "providerSessionId")]
    pub provider_session_id: String,
}

/// `CursorAgentSdkSendInput<Error>` (generic over the onDelta error).
#[derive(Debug, Clone, PartialEq)]
pub struct CursorAgentSdkSendInput {
    pub message: Value,
    pub options: Option<Value>,
    pub summarize: Option<bool>,
    pub resume: Option<bool>,
}

/// `CursorBackgroundShellRef` (internal to the TS file).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CursorBackgroundShellRef {
    /// The shell id Cursor gave the agent.
    pub id: String,
    pub pid: Option<i64>,
    pub command: String,
}

/// `CursorBackgroundShellEvent`.
#[derive(Clone)]
pub enum CursorBackgroundShellEvent {
    Started {
        id: String,
        pid: Option<i64>,
        command: String,
        stop: Arc<dyn Fn() + Send + Sync>,
    },
    Ended {
        id: String,
        pid: Option<i64>,
        command: String,
        /// Killed by the agent or by `stop`, rather than exiting by itself.
        stopped: bool,
        exit_code: Option<i64>,
        /// The file Cursor logs the shell's output to.
        output_path: Option<String>,
    },
}

/// The result of an SDK call; dropping it interrupts the call.
pub type CursorSdkCall<T> = BoxFuture<'static, Result<T, CursorAgentSdkRunnerError>>;

/// `CursorAgentSdkRun`.
pub trait CursorAgentSdkRun: Send + Sync {
    fn run_id(&self) -> String;
    fn agent_id(&self) -> String;
    /// The `RunResult`. Every waiter gets it.
    fn wait(&self) -> CursorSdkCall<Value>;
    fn cancel(&self) -> CursorSdkCall<()>;
    /// The `SteerAckOutcome`. Absent on test doubles that never steer. The live runner always
    /// sets it.
    fn steer(&self, _text: String) -> Option<CursorSdkCall<Value>> {
        None
    }
}

/// `CursorContextUsage`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CursorContextUsage {
    #[serde(rename = "usedTokens")]
    pub used_tokens: i64,
    #[serde(rename = "maxTokens")]
    pub max_tokens: i64,
}

/// `CursorCheckpoint` (`Schema.Struct`, lines 147–149).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CursorCheckpoint {
    #[serde(rename = "tokenDetails")]
    pub token_details: TokenDetails,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenDetails {
    #[serde(rename = "usedTokens")]
    pub used_tokens: i64,
    #[serde(rename = "maxTokens")]
    pub max_tokens: i64,
}

/// `decodeCursorCheckpoint` (`Schema.decodeUnknownOption(CursorCheckpoint)`).
pub fn decode_cursor_checkpoint(value: &Value) -> Option<CursorCheckpoint> {
    serde_json::from_value(value.clone()).ok()
}

/// `CursorAgentSdkSession`. The members TypeScript marks optional return `None` when absent.
pub trait CursorAgentSdkSession: Send + Sync {
    fn agent_id(&self) -> String;
    fn send(
        &self,
        input: CursorAgentSdkSendInput,
        callbacks: CursorAgentSdkSendCallbacks,
    ) -> CursorSdkCall<Arc<dyn CursorAgentSdkRun>>;
    fn list_messages(&self) -> CursorSdkCall<Vec<Value>>;
    /// Context fill at the latest checkpoint, if Cursor saved one. Absent on test doubles.
    fn read_context_usage(&self) -> Option<CursorSdkCall<Option<CursorContextUsage>>> {
        None
    }
    /// Whether a run (the latest when omitted) saved a checkpoint of its own. Cursor keeps a
    /// stopped run only from its first checkpoint on; before that the conversation lacks the
    /// run's request.
    fn run_checkpointed(&self, _run_id: Option<String>) -> Option<CursorSdkCall<bool>> {
        None
    }
    /// Rewinds the conversation to just before the run after `run_id`, as `cursor-agent` /rewind
    /// does. The open agent keeps its old conversation in memory, so reopen it before the next
    /// send.
    fn rewind_after_run(&self, _run_id: String) -> Option<CursorSdkCall<()>> {
        None
    }
    /// False once an out-of-process worker has terminated or started closing; absent on
    /// in-process sessions.
    fn is_alive(&self) -> Option<bool> {
        None
    }
    fn close(&self) -> CursorSdkCall<()>;
}

/// `CursorAgentSdkTextGenerateInput`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CursorAgentSdkTextGenerateInput {
    pub prompt: String,
    #[serde(rename = "apiKey")]
    pub api_key: String,
    /// The SDK's `ModelSelection`.
    pub model: Value,
    pub cwd: String,
    #[serde(rename = "stateRoot")]
    pub state_root: String,
}

/// `CursorAgentSdkRunner` (`Context.Service`).
pub trait CursorAgentSdkRunner: Send + Sync {
    fn open(&self, input: CursorAgentSdkOpenInput)
    -> CursorSdkCall<Arc<dyn CursorAgentSdkSession>>;
    fn assert_complete(&self) -> CursorSdkCall<()>;
    /// The `RunResult`. Absent on in-process test doubles; the out-of-process runner provides it.
    fn text_generate(
        &self,
        _input: CursorAgentSdkTextGenerateInput,
    ) -> Option<CursorSdkCall<Value>> {
        None
    }
}

/// `CursorAgentSdkLoggedAgentOptions`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CursorAgentSdkLoggedAgentOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(rename = "hasName", default, skip_serializing_if = "Option::is_none")]
    pub has_name: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local: Option<LoggedAgentLocalOptions>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agents: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct LoggedAgentLocalOptions {
    #[serde(rename = "hasCwd", default, skip_serializing_if = "Option::is_none")]
    pub has_cwd: Option<bool>,
    #[serde(
        rename = "autoReview",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub auto_review: Option<bool>,
    #[serde(
        rename = "settingSources",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub setting_sources: Option<Value>,
    #[serde(
        rename = "sandboxEnabled",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub sandbox_enabled: Option<bool>,
    #[serde(
        rename = "enableAgentRetries",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub enable_agent_retries: Option<bool>,
    #[serde(
        rename = "hasCustomTools",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub has_custom_tools: Option<bool>,
}

/// `CursorAgentSdkLoggedSendOptions`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CursorAgentSdkLoggedSendOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(
        rename = "hasMcpServers",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub has_mcp_servers: Option<bool>,
    #[serde(
        rename = "mcpServerNames",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub mcp_server_names: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local: Option<LoggedSendLocalOptions>,
    #[serde(
        rename = "idempotencyKey",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct LoggedSendLocalOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub force: Option<bool>,
    #[serde(
        rename = "hasCustomTools",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub has_custom_tools: Option<bool>,
}

/// `CursorAgentSdkProtocolLogEvent` (discriminated by `payload.type`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum CursorAgentSdkProtocolLogEvent {
    #[serde(rename = "agent.open")]
    AgentOpen {
        direction: String,
        stage: String,
        operation: String,
        #[serde(rename = "agentId", default, skip_serializing_if = "Option::is_none")]
        agent_id: Option<String>,
        options: CursorAgentSdkLoggedAgentOptions,
    },
    #[serde(rename = "agent.opened")]
    AgentOpened {
        direction: String,
        stage: String,
        #[serde(rename = "agentId")]
        agent_id: String,
    },
    #[serde(rename = "run.start")]
    RunStart {
        direction: String,
        stage: String,
        message: Value,
        options: CursorAgentSdkLoggedSendOptions,
    },
    #[serde(rename = "run.resume")]
    RunResume {
        direction: String,
        stage: String,
        options: CursorAgentSdkLoggedSendOptions,
    },
    #[serde(rename = "run.started")]
    RunStarted {
        direction: String,
        stage: String,
        #[serde(rename = "runId")]
        run_id: String,
        #[serde(rename = "agentId")]
        agent_id: String,
    },
    #[serde(rename = "interaction.update")]
    InteractionUpdate {
        direction: String,
        stage: String,
        #[serde(rename = "runId")]
        run_id: String,
        update: Value,
    },
    #[serde(rename = "run.completed")]
    RunCompleted {
        direction: String,
        stage: String,
        result: Value,
    },
    #[serde(rename = "run.steer")]
    RunSteer {
        direction: String,
        stage: String,
        #[serde(rename = "runId")]
        run_id: String,
        text: String,
    },
    #[serde(rename = "run.steered")]
    RunSteered {
        direction: String,
        stage: String,
        #[serde(rename = "runId")]
        run_id: String,
        outcome: Value,
    },
    #[serde(rename = "run.cancel")]
    RunCancel {
        direction: String,
        stage: String,
        #[serde(rename = "runId")]
        run_id: String,
    },
    #[serde(rename = "agent.messages.list")]
    AgentMessagesList {
        direction: String,
        stage: String,
        #[serde(rename = "agentId")]
        agent_id: String,
    },
    #[serde(rename = "agent.rewind")]
    AgentRewind {
        direction: String,
        stage: String,
        #[serde(rename = "agentId")]
        agent_id: String,
        #[serde(rename = "afterRunId")]
        after_run_id: String,
    },
    #[serde(rename = "agent.messages")]
    AgentMessages {
        direction: String,
        stage: String,
        #[serde(rename = "agentId")]
        agent_id: String,
        messages: Vec<Value>,
    },
    #[serde(rename = "agent.close")]
    AgentClose {
        direction: String,
        stage: String,
        #[serde(rename = "agentId")]
        agent_id: String,
    },
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    // TS: error reason / usage-limit branches (part-1 helpers)
    #[test]
    fn runner_error_messages_follow_the_ts_shape() {
        let error = CursorAgentSdkRunnerError::new("run.start", "boom");
        assert_eq!(error.message(), "Cursor Agent SDK run.start failed.");
        assert_eq!(
            cursor_sdk_failure_message(&error),
            "Cursor Agent SDK run.start failed: boom"
        );
        let blank = CursorAgentSdkRunnerError::new("run.start", "  ");
        assert_eq!(cursor_sdk_failure_message(&blank), blank.message());
        assert!(is_cursor_agent_sdk_runner_error(Some(&error)));
        assert!(!is_cursor_agent_sdk_runner_error(None));
    }

    #[test]
    fn usage_limit_detection_matches_the_code_pattern() {
        for code in ["PRO_USER_USAGE_LIMIT", "quota_usage_limit"] {
            assert!(is_usage_limit_code(code), "{code}");
        }
        for code in [
            "",
            "error",
            "unknown",
            "rate_limit",
            "usage_limit",
            "resource_exhausted",
            "rate_limited",
            "rate_limited_changeable",
            "quota_rate_limit",
            "quota_rate_limit_exceeded",
            "auth_failed",
        ] {
            assert!(!is_usage_limit_code(code), "{code}");
        }
        let shape =
            |message: Option<&str>, code: Option<&str>, name: Option<&str>, status| SdkErrorShape {
                message: message.map(str::to_owned),
                code: code.map(str::to_owned),
                name: name.map(str::to_owned),
                status,
            };
        assert!(is_cursor_usage_limit_error(
            None,
            Some(&shape(None, Some("PRO_USER_USAGE_LIMIT"), None, None)),
        ));
        assert!(is_cursor_usage_limit_error(
            None,
            Some(&shape(
                Some("Weekly usage limit reached. It resets in 5 days."),
                Some("USAGE_PRICING_REQUIRED"),
                None,
                None,
            )),
        ));
        assert!(!is_cursor_usage_limit_error(
            None,
            Some(&shape(
                Some("Claude Opus 5.5 is not included in your weekly usage"),
                Some("USAGE_PRICING_REQUIRED"),
                None,
                None,
            )),
        ));
        assert!(is_cursor_rate_limit_error(
            None,
            Some(&shape(None, None, Some("RateLimitError"), None)),
        ));
        assert!(is_cursor_rate_limit_error(
            None,
            Some(&shape(None, None, None, Some(429))),
        ));
        assert!(is_cursor_rate_limit_error(
            None,
            Some(&shape(None, Some("RESOURCE_EXHAUSTED"), None, None)),
        ));
        assert!(!is_cursor_usage_limit_error(
            None,
            Some(&shape(None, None, Some("RateLimitError"), None)),
        ));
        assert!(!is_cursor_usage_limit_error(
            None,
            Some(&shape(None, None, None, Some(429))),
        ));
        assert!(!is_cursor_usage_limit_error(
            None,
            Some(&SdkErrorShape::default())
        ));
        assert!(!is_cursor_usage_limit_error(None, None));
        assert!(!is_cursor_rate_limit_error(None, None));
    }

    #[test]
    fn sdk_error_reason_joins_code_and_status_details() {
        let shaped = SdkErrorShape {
            message: Some("Quota exceeded".to_string()),
            code: Some("PRO_USER_USAGE_LIMIT".to_string()),
            status: Some(429),
            name: None,
        };
        assert_eq!(
            sdk_error_reason_detailed(&shaped).as_deref(),
            Some("Quota exceeded (PRO_USER_USAGE_LIMIT, HTTP 429)")
        );
        let generic = SdkErrorShape {
            message: Some("failed".to_string()),
            code: Some("error".to_string()),
            status: None,
            name: None,
        };
        assert_eq!(
            sdk_error_reason_detailed(&generic).as_deref(),
            Some("failed")
        );
        let in_message = SdkErrorShape {
            message: Some("error PRO_USER_USAGE_LIMIT here".to_string()),
            code: Some("PRO_USER_USAGE_LIMIT".to_string()),
            status: None,
            name: None,
        };
        assert_eq!(
            sdk_error_reason_detailed(&in_message).as_deref(),
            Some("error PRO_USER_USAGE_LIMIT here")
        );
        assert_eq!(sdk_error_reason_detailed(&SdkErrorShape::default()), None);
        assert_eq!(
            sdk_error_reason(Some("  padded  ")).as_deref(),
            Some("padded")
        );
    }

    #[test]
    fn checkpoint_decoding_requires_non_negative_tokens() {
        let checkpoint = decode_cursor_checkpoint(&serde_json::json!({
            "tokenDetails": { "usedTokens": 10, "maxTokens": 200 },
        }))
        .expect("checkpoint");
        assert_eq!(checkpoint.token_details.used_tokens, 10);
        assert_eq!(checkpoint.token_details.max_tokens, 200);
        assert_eq!(
            decode_cursor_checkpoint(&serde_json::json!({ "other": 1 })),
            None
        );
        assert_eq!(decode_cursor_checkpoint(&serde_json::json!(null)), None);
    }

    #[test]
    fn protocol_constants_and_log_event_kinds() {
        assert_eq!(CURSOR_AGENT_SDK_PROTOCOL, "cursor-agent-sdk.local");
        assert_eq!(CURSOR_PROVIDER, "cursor");
        let event: CursorAgentSdkProtocolLogEvent = serde_json::from_str(
            r#"{"type":"agent.open","direction":"outgoing","stage":"decoded","operation":"create","options":{"model":"gpt-5","hasName":true}}"#,
        )
        .expect("event");
        assert!(matches!(
            event,
            CursorAgentSdkProtocolLogEvent::AgentOpen { .. }
        ));
        let started: CursorAgentSdkProtocolLogEvent = serde_json::from_str(
            r#"{"type":"run.started","direction":"incoming","stage":"decoded","runId":"r1","agentId":"a1"}"#,
        )
        .expect("event");
        assert!(matches!(
            started,
            CursorAgentSdkProtocolLogEvent::RunStarted { .. }
        ));
    }
}

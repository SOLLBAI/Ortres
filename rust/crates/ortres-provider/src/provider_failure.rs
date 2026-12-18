use serde_json::Value;

use crate::adapter_event::{
    OrchestrationV2ProviderFailure, OrchestrationV2ProviderFailureClass,
    OrchestrationV2ProviderRetry,
};

pub const MAX_PROVIDER_FAILURE_MESSAGE_LENGTH: usize = 4_096;
pub const PROVIDER_RETRY_BUDGET_MS: u64 = 10 * 60 * 1000;
pub const CONTEXT_HANDOFF_BUDGET_MESSAGE: &str = "The request leaves too little context for a provider handoff. Shorten the request or use a larger-context model; the current request has not been truncated.";
pub const CONTEXT_HANDOFF_BACKGROUND_WORK_MESSAGE: &str = "The target provider still has background work running. Wait for it to finish or stop it before retrying the handoff.";

const GENERIC_GUIDANCE: &str =
    "Check the server logs for the provider's output, then retry the turn.";
const PERMISSION_GUIDANCE: &str = "It was denied access to a file or folder (EPERM). On macOS, allow Ortres under System Settings > Privacy & Security > Files and Folders, or move the project out of Desktop, Documents, or Downloads, then retry the turn.";
const MEMORY_GUIDANCE: &str = "It used more memory than its limit, so it was stopped with every session it was running. Retry the turn, or raise or remove T3_HARNESS_MEMORY_LIMIT_BYTES.";

#[derive(Debug, Clone, Copy)]
struct FailureCategory {
    summary: &'static str,
    guidance: &'static str,
}

fn category_for(tag: &str) -> Option<FailureCategory> {
    match tag {
        "ProviderAdapterTurnStartError" => Some(FailureCategory {
            summary: "The provider could not start this turn",
            guidance: "Retry the turn; if it keeps failing, check the provider setup and server logs.",
        }),
        "ProviderAdapterEventStreamError" => Some(FailureCategory {
            summary: "The provider event stream closed unexpectedly",
            guidance: "Retry the turn; if it keeps failing, check the provider and server logs.",
        }),
        "ProviderAdapterOpenSessionError" => Some(FailureCategory {
            summary: "The provider session could not be opened",
            guidance: "Check that the provider is installed and signed in, then retry the turn.",
        }),
        "ProviderAdapterResumeThreadError" => Some(FailureCategory {
            summary: "The provider conversation could not be resumed",
            guidance: "Retry the turn; if it keeps failing, check the provider and server logs.",
        }),
        _ => None,
    }
}

fn reason_for(reason: &str) -> Option<&'static str> {
    match reason {
        "previous_turn_active" => Some("the previous turn is still running"),
        "attachment_unreadable" => Some("an attachment could not be read"),
        _ => None,
    }
}

/// `curatedCauseMessages`' result.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CuratedCauseMessages {
    pub known: Option<String>,
    pub category: Option<String>,
}

fn category_message(
    category: Option<FailureCategory>,
    reason: Option<&'static str>,
) -> Option<String> {
    let category = category?;
    Some(match reason {
        Some(reason) => format!("{}: {}. {}", category.summary, reason, category.guidance),
        None => format!("{}. {}", category.summary, category.guidance),
    })
}

fn split_lines(text: &str) -> impl Iterator<Item = &str> {
    text.split(['\n', '\r', '\u{2028}', '\u{2029}'])
}

fn has_memory_limit(text: &str) -> bool {
    for piece in split_lines(text) {
        let Some(start) = piece.find("t3-memory-limit: ") else {
            continue;
        };
        let Some(after_start) = piece.get(start + "t3-memory-limit: ".len()..) else {
            continue;
        };
        let Some(reached) = after_start.find(" reached its ") else {
            continue;
        };
        let Some(after_reached) = after_start.get(reached + " reached its ".len()..) else {
            continue;
        };
        if after_reached.contains(" limit") {
            return true;
        }
    }
    false
}

fn is_ascii_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn has_eperm_word(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut search = 0;
    while let Some(relative) = text.get(search..).and_then(|rest| rest.find("EPERM")) {
        let index = search + relative;
        let before = index == 0
            || bytes
                .get(index - 1)
                .is_some_and(|byte| !is_ascii_word_byte(*byte));
        let after_index = index + "EPERM".len();
        let after = after_index >= bytes.len()
            || bytes
                .get(after_index)
                .is_some_and(|byte| !is_ascii_word_byte(*byte));
        if before && after {
            return true;
        }
        search = index + 1;
    }
    false
}

pub fn provider_process_exit_guidance(output: Option<&Value>) -> &'static str {
    let Some(Value::String(text)) = output else {
        return GENERIC_GUIDANCE;
    };
    if has_memory_limit(text) {
        return MEMORY_GUIDANCE;
    }
    if text.contains("Operation not permitted") || has_eperm_word(text) {
        return PERMISSION_GUIDANCE;
    }
    GENERIC_GUIDANCE
}

fn string_field(value: Option<&Value>, key: &str) -> Option<String> {
    let object = value?.as_object()?;
    object.get(key)?.as_str().map(str::to_string)
}

fn process_exit_status(link: &Value) -> String {
    if let Some(signal) = link.get("signal").and_then(Value::as_str)
        && is_sig_signal(signal)
    {
        return format!(" after signal {signal}");
    }
    match link.get("code").and_then(Value::as_number) {
        Some(number) => {
            if let Some(code) = number.as_i64() {
                format!(" with code {code}")
            } else if let Some(code) = number.as_u64() {
                format!(" with code {code}")
            } else if let Some(code) = number.as_f64() {
                if code.is_finite() && code.fract() == 0.0 && code.abs() <= 9_007_199_254_740_991.0
                {
                    format!(" with code {code:.0}")
                } else {
                    String::new()
                }
            } else {
                String::new()
            }
        }
        None => String::new(),
    }
}

fn is_sig_signal(signal: &str) -> bool {
    let Some(rest) = signal.strip_prefix("SIG") else {
        return false;
    };
    (1..=16).contains(&rest.len())
        && rest
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
}

fn is_codex_goal_validation(message: &str) -> bool {
    if message == "goal objective must not be empty" {
        return true;
    }
    let Some(rest) = message.strip_prefix("goal objective must be at most ") else {
        return false;
    };
    let Some(digits) = rest.strip_suffix(" characters") else {
        return false;
    };
    (1..=6).contains(&digits.len()) && digits.bytes().all(|byte| byte.is_ascii_digit())
}

fn codex_access_requirement(rejection: &str) -> Option<(&str, &str)> {
    let prefix = "invalid value for `";
    let mut search = 0;
    while let Some(relative) = rejection.get(search..).and_then(|rest| rest.find(prefix)) {
        let index = search + relative;
        let after_prefix = index + prefix.len();
        let rest = rejection.get(after_prefix..)?;
        let policy = if rest.starts_with("approval_policy") {
            "approval_policy"
        } else if rest.starts_with("sandbox_mode") {
            "sandbox_mode"
        } else {
            search = index + 1;
            continue;
        };
        let after_policy = after_prefix + policy.len();
        if !rejection
            .get(after_policy..)
            .is_some_and(|rest| rest.starts_with("`: `"))
        {
            search = index + 1;
            continue;
        }
        let value_start = after_policy + 4;
        let rest = rejection.get(value_start..)?;
        let letters_len = rest
            .bytes()
            .take_while(|byte| byte.is_ascii_alphabetic())
            .count();
        if !(1..=32).contains(&letters_len) {
            search = index + 1;
            continue;
        }
        let value_end = value_start + letters_len;
        if rejection
            .get(value_end..)
            .is_some_and(|rest| rest.starts_with("` is not in the allowed set "))
            && let Some(value) = rejection.get(value_start..value_end)
        {
            return Some((policy, value));
        }
        search = index + 1;
    }
    None
}

pub fn curated_cause_messages(cause: Option<&Value>) -> CuratedCauseMessages {
    let mut category: Option<FailureCategory> = None;
    let mut reason: Option<&'static str> = None;
    let mut current = cause;

    for _ in 0..16 {
        let Some(link) = current else {
            break;
        };
        if link.is_null() {
            break;
        }
        if !link.is_object() && !link.is_array() {
            break;
        }
        let tag = link.get("_tag").and_then(Value::as_str);
        match tag {
            Some("ContextHandoffBudgetError") => {
                return CuratedCauseMessages {
                    known: Some(CONTEXT_HANDOFF_BUDGET_MESSAGE.to_string()),
                    category: category_message(category, reason),
                };
            }
            Some("ContextHandoffBackgroundWorkError") => {
                return CuratedCauseMessages {
                    known: Some(CONTEXT_HANDOFF_BACKGROUND_WORK_MESSAGE.to_string()),
                    category: category_message(category, reason),
                };
            }
            Some(
                "AcpModelSelectionError"
                | "ClaudeBackgroundWorkBlocksQueryReplacementError"
                | "ClaudeAppendSystemPromptFileError"
                | "ClaudeAppendSystemPromptMissingValueError"
                | "ClaudeSettingsLaunchArgError"
                | "ClaudeMcpRegistrationTimeoutError"
                | "ClaudeCodeRootRefusalError"
                | "ClaudeCodeStartupExitError"
                | "ClaudeConversationNotFoundError"
                | "CursorModelUnavailableError"
                | "CodexGoalObjectiveTooLongError"
                | "CodexAppServerUnresponsiveError"
                | "CodexAppServerRetiredError"
                | "ProviderSetupError"
                | "ProviderAdapterThreadInUseError"
                | "ProviderCompactionUnsupportedError",
            ) => {
                return CuratedCauseMessages {
                    known: string_field(Some(link), "message"),
                    category: category_message(category, reason),
                };
            }
            Some("CodexAppServerRequestError") => {
                let rejection = string_field(Some(link), "message");
                if link.get("method").and_then(Value::as_str) == Some("thread/goal/set")
                    && let Some(rejection) = rejection.as_deref()
                    && is_codex_goal_validation(rejection)
                {
                    return CuratedCauseMessages {
                        known: Some(format!("Codex rejected the goal: {rejection}.")),
                        category: category_message(category, reason),
                    };
                }
                if let Some(rejection) = rejection.as_deref()
                    && let Some((policy, value)) = codex_access_requirement(rejection)
                {
                    return CuratedCauseMessages {
                        known: Some(format!(
                            "Codex's managed requirements do not allow `{policy}` `{value}`, which this thread's access mode uses. Switch the thread to an access mode the policy allows."
                        )),
                        category: category_message(category, reason),
                    };
                }
            }
            Some("AcpProcessExitedError" | "CodexAppServerProcessExitedError") => {
                let exit = format!("provider process exited{}", process_exit_status(link));
                let stage = match category {
                    Some(category) => format!("{}: the {exit}", category.summary),
                    None => format!("The {exit}"),
                };
                let guidance = provider_process_exit_guidance(link.get("stderr"));
                return CuratedCauseMessages {
                    known: Some(format!("{stage}. {guidance}")),
                    category: category_message(category, reason),
                };
            }
            Some("AcpRequestError") => {
                if link.get("code").and_then(Value::as_f64) == Some(-32000.0) {
                    return CuratedCauseMessages {
                        known: Some(
                            "The provider needs you to sign in. Sign in from its provider settings or with its own CLI or app, then retry the turn."
                                .to_string(),
                        ),
                        category: category_message(category, reason),
                    };
                }
            }
            Some("ContextHandoffDeliveryUncertainError") => {
                return CuratedCauseMessages {
                    known: Some(
                        "T3 could not confirm whether conversation history reached the provider. Retry the turn to recover the session."
                            .to_string(),
                    ),
                    category: category_message(category, reason),
                };
            }
            Some("ProviderAdapterProtocolError") => {
                if category.is_some()
                    && reason.is_none()
                    && let Some(typed_reason) = link.get("reason").and_then(Value::as_str)
                    && let Some(message) = reason_for(typed_reason)
                {
                    reason = Some(message);
                }
            }
            _ => {}
        }

        if let Some(tag) = tag
            && let Some(next_category) = category_for(tag)
        {
            category = Some(next_category);
            reason = None;
        }
        current = link.get("cause");
    }

    CuratedCauseMessages {
        known: None,
        category: category_message(category, reason),
    }
}

pub fn known_provider_failure_message(cause: Option<&Value>) -> Option<String> {
    curated_cause_messages(cause).known
}

fn is_uri_component_unreserved(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
        )
}

/// JavaScript `encodeURIComponent`.
pub fn encode_uri_component(value: &str) -> String {
    let mut encoded = String::new();
    for &byte in value.as_bytes() {
        if is_uri_component_unreserved(byte) {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// `IdAllocator.derive.turnItemFromProviderItem`.
pub fn turn_item_from_provider_item(driver: &str, native_item_id: &str) -> String {
    format!(
        "turn-item:provider:{}:native-item:{}",
        encode_uri_component(driver),
        encode_uri_component(native_item_id)
    )
}

fn failure_json(failure: &OrchestrationV2ProviderFailure) -> Value {
    serde_json::to_value(failure).unwrap_or(Value::Null)
}

fn retry_json(retry: &OrchestrationV2ProviderRetry) -> Value {
    serde_json::to_value(retry).unwrap_or(Value::Null)
}

fn failure_title(failure: &OrchestrationV2ProviderFailure) -> &'static str {
    if failure.class == OrchestrationV2ProviderFailureClass::UsageLimit {
        "Usage limit reached"
    } else {
        "Provider error"
    }
}

fn default_turn_item_id(driver: &str, provider_turn_id: &str) -> String {
    turn_item_from_provider_item(driver, &format!("terminal-failure:{provider_turn_id}"))
}

/// Input of `makeProviderFailureTurnItem`. Times are already ISO strings
/// (`"2026-06-22T12:05:00.000Z"`).
#[derive(Debug, Clone)]
pub struct ProviderFailureTurnItemInput<'a> {
    pub id: Option<&'a str>,
    pub driver: &'a str,
    pub thread_id: &'a str,
    pub run_id: Option<&'a str>,
    pub node_id: Option<&'a str>,
    pub provider_thread_id: &'a str,
    pub provider_turn_id: &'a str,
    pub item_ordinal: u64,
    pub failure: &'a OrchestrationV2ProviderFailure,
    pub retry: Option<&'a OrchestrationV2ProviderRetry>,
    pub retry_started_at: Option<&'a str>,
    pub occurred_at: &'a str,
}

/// `status` of `makeProviderRetryTurnItem`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryTurnItemStatus {
    Running,
    Completed,
    Failed,
    Interrupted,
    Cancelled,
}

impl RetryTurnItemStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Interrupted => "interrupted",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ProviderRetryTurnItemInput<'a> {
    pub id: Option<&'a str>,
    pub driver: &'a str,
    pub thread_id: &'a str,
    pub run_id: Option<&'a str>,
    pub node_id: Option<&'a str>,
    pub provider_thread_id: &'a str,
    pub provider_turn_id: &'a str,
    pub item_ordinal: u64,
    pub failure: &'a OrchestrationV2ProviderFailure,
    pub retry: &'a OrchestrationV2ProviderRetry,
    pub status: RetryTurnItemStatus,
    pub started_at: &'a str,
    pub updated_at: &'a str,
}

/// The `error` turn item as JSON, keys in `OrchestrationV2TurnItem` order.
pub fn make_provider_failure_turn_item(input: &ProviderFailureTurnItemInput<'_>) -> Value {
    let id = match input.id {
        Some(id) => id.to_string(),
        None => default_turn_item_id(input.driver, input.provider_turn_id),
    };
    let started_at = input.retry_started_at.unwrap_or(input.occurred_at);
    let mut value = serde_json::json!({
        "id": id,
        "threadId": input.thread_id,
        "runId": input.run_id,
        "nodeId": input.node_id,
        "providerThreadId": input.provider_thread_id,
        "providerTurnId": input.provider_turn_id,
        "nativeItemRef": Value::Null,
        "parentItemId": Value::Null,
        "ordinal": input.item_ordinal,
        "status": "failed",
        "title": failure_title(input.failure),
        "startedAt": started_at,
        "completedAt": input.occurred_at,
        "updatedAt": input.occurred_at,
        "type": "error",
        "failure": failure_json(input.failure),
    });
    if let Some(retry) = input.retry
        && let Some(object) = value.as_object_mut()
    {
        object.insert("retry".to_string(), retry_json(retry));
    }
    value
}

pub fn make_provider_retry_turn_item(input: &ProviderRetryTurnItemInput<'_>) -> Value {
    let id = match input.id {
        Some(id) => id.to_string(),
        None => default_turn_item_id(input.driver, input.provider_turn_id),
    };
    let title = match input.status {
        RetryTurnItemStatus::Running => "Provider retry",
        RetryTurnItemStatus::Completed => "Provider recovered",
        RetryTurnItemStatus::Failed => failure_title(input.failure),
        RetryTurnItemStatus::Interrupted | RetryTurnItemStatus::Cancelled => {
            "Provider retry stopped"
        }
    };
    let completed_at = match input.status {
        RetryTurnItemStatus::Running => Value::Null,
        _ => Value::String(input.updated_at.to_string()),
    };
    serde_json::json!({
        "id": id,
        "threadId": input.thread_id,
        "runId": input.run_id,
        "nodeId": input.node_id,
        "providerThreadId": input.provider_thread_id,
        "providerTurnId": input.provider_turn_id,
        "nativeItemRef": Value::Null,
        "parentItemId": Value::Null,
        "ordinal": input.item_ordinal,
        "status": input.status.as_str(),
        "title": title,
        "startedAt": input.started_at,
        "completedAt": completed_at,
        "updatedAt": input.updated_at,
        "type": "error",
        "failure": failure_json(input.failure),
        "retry": retry_json(input.retry),
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    const GENERIC: &str = "Check the server logs for the provider's output, then retry the turn.";
    const EPERM_G: &str = "It was denied access to a file or folder (EPERM). On macOS, allow Ortres under System Settings > Privacy & Security > Files and Folders, or move the project out of Desktop, Documents, or Downloads, then retry the turn.";
    const MEM_G: &str = "It used more memory than its limit, so it was stopped with every session it was running. Retry the turn, or raise or remove T3_HARNESS_MEMORY_LIMIT_BYTES.";

    #[test]
    fn exit_guidance() {
        assert_eq!(
            provider_process_exit_guidance(Some(&json!(
                "t3-memory-limit: harness 4242 reached its 8.0 GiB limit (8600000000 bytes); process tree killed"
            ))),
            MEM_G
        );
        assert_eq!(
            provider_process_exit_guidance(Some(&json!(
                "Error: Operation not permitted (os error 1)"
            ))),
            EPERM_G
        );
        assert_eq!(
            provider_process_exit_guidance(Some(&json!("open EPERM x"))),
            EPERM_G
        );
        assert_eq!(
            provider_process_exit_guidance(Some(&json!("EPERMISSION"))),
            GENERIC
        );
        assert_eq!(provider_process_exit_guidance(Some(&json!(42))), GENERIC);
        assert_eq!(provider_process_exit_guidance(None), GENERIC);
    }

    #[test]
    fn session_open_process_exit_status() {
        let cases: Vec<(Value, &str)> = vec![
            (json!({"signal": "SIGILL"}), " after signal SIGILL"),
            (json!({"code": 134}), " with code 134"),
            (json!({}), ""),
            (json!({"signal": "SIGILL Bearer x"}), ""),
            (json!({"code": 1.5}), ""),
            (json!({"signal": "sigill", "code": 2}), " with code 2"),
        ];
        for (exit, suffix) in cases {
            let mut exited = exit.as_object().expect("exit object").clone();
            exited.insert("_tag".to_string(), json!("AcpProcessExitedError"));
            exited.insert("stderr".to_string(), json!("x"));
            let cause = json!({
                "_tag": "ProviderSessionOpenError",
                "cause": {
                    "_tag": "ProviderAdapterOpenSessionError",
                    "cause": Value::Object(exited)
                }
            });
            assert_eq!(
                known_provider_failure_message(Some(&cause)),
                Some(format!(
                    "The provider session could not be opened: the provider process exited{suffix}. {GENERIC}"
                ))
            );
        }
    }

    #[test]
    fn codex_process_exit_with_eperm_stderr() {
        let cause = json!({
            "_tag": "CodexAppServerProcessExitedError",
            "code": 1,
            "stderr": "Error: Operation not permitted"
        });
        assert_eq!(
            known_provider_failure_message(Some(&cause)),
            Some(format!(
                "The provider process exited with code 1. {EPERM_G}"
            ))
        );
    }

    #[test]
    fn sign_in_request_error() {
        assert_eq!(
            known_provider_failure_message(Some(&json!({
                "_tag": "ProviderAdapterOpenSessionError",
                "cause": {"_tag": "AcpRequestError", "code": -32000}
            }))),
            Some(
                "The provider needs you to sign in. Sign in from its provider settings or with its own CLI or app, then retry the turn."
                    .to_string()
            )
        );
        assert_eq!(
            known_provider_failure_message(Some(
                &json!({"_tag": "AcpRequestError", "code": -32603})
            )),
            None
        );
    }

    #[test]
    fn known_t3_errors() {
        assert_eq!(
            known_provider_failure_message(Some(&json!({
                "_tag": "ProviderAdapterTurnStartError",
                "cause": {"_tag": "ContextHandoffBudgetError"}
            }))),
            Some(CONTEXT_HANDOFF_BUDGET_MESSAGE.to_string())
        );
        assert_eq!(
            known_provider_failure_message(Some(&json!({
                "_tag": "ContextHandoffBackgroundWorkError"
            }))),
            Some(CONTEXT_HANDOFF_BACKGROUND_WORK_MESSAGE.to_string())
        );
        assert_eq!(
            known_provider_failure_message(Some(&json!({
                "_tag": "ProviderAdapterEventStreamError",
                "cause": {
                    "_tag": "CodexAppServerUnresponsiveError",
                    "message": "Codex app-server did not answer turn/start within 2 minutes."
                }
            }))),
            Some("Codex app-server did not answer turn/start within 2 minutes.".to_string())
        );
        assert_eq!(
            known_provider_failure_message(Some(
                &json!({"_tag": "ProviderSetupError", "message": 42})
            )),
            None
        );
        assert_eq!(
            known_provider_failure_message(Some(&json!({
                "_tag": "ContextHandoffDeliveryUncertainError"
            }))),
            Some(
                "T3 could not confirm whether conversation history reached the provider. Retry the turn to recover the session."
                    .to_string()
            )
        );
    }

    #[test]
    fn codex_request_errors() {
        assert_eq!(
            known_provider_failure_message(Some(&json!({
                "_tag": "ProviderAdapterTurnStartError",
                "cause": {
                    "_tag": "CodexAppServerRequestError",
                    "method": "thread/goal/set",
                    "message": "goal objective must be at most 4000 characters"
                }
            }))),
            Some(
                "Codex rejected the goal: goal objective must be at most 4000 characters."
                    .to_string()
            )
        );
        assert_eq!(
            known_provider_failure_message(Some(&json!({
                "_tag": "CodexAppServerRequestError",
                "method": "thread/goal/set",
                "message": "goal objective must not be empty"
            }))),
            Some("Codex rejected the goal: goal objective must not be empty.".to_string())
        );
        assert_eq!(
            known_provider_failure_message(Some(&json!({
                "_tag": "ProviderAdapterTurnStartError",
                "cause": {
                    "_tag": "CodexAppServerRequestError",
                    "method": "turn/start",
                    "code": -32600,
                    "message": "invalid thread settings override: invalid value for `sandbox_mode`: `DangerFullAccess` is not in the allowed set [ReadOnly, WorkspaceWrite] (set by /etc/codex/requirements.toml)"
                }
            }))),
            Some(
                "Codex's managed requirements do not allow `sandbox_mode` `DangerFullAccess`, which this thread's access mode uses. Switch the thread to an access mode the policy allows."
                    .to_string()
            )
        );
        assert_eq!(
            known_provider_failure_message(Some(&json!({
                "_tag": "CodexAppServerRequestError",
                "method": "turn/start",
                "message": "goal objective must be at most 4000 characters"
            }))),
            None
        );
    }

    #[test]
    fn categories() {
        let cases: Vec<(Value, Option<&str>)> = vec![
            (
                json!({
                    "_tag": "ProviderAdapterTurnStartError",
                    "cause": {"_tag": "ProviderAdapterProtocolError", "reason": "previous_turn_active"}
                }),
                Some(
                    "The provider could not start this turn: the previous turn is still running. Retry the turn; if it keeps failing, check the provider setup and server logs.",
                ),
            ),
            (
                json!({
                    "_tag": "ProviderAdapterTurnStartError",
                    "cause": {
                        "_tag": "ProviderAdapterProtocolError",
                        "reason": "previous_turn_active",
                        "cause": {"_tag": "ProviderAdapterOpenSessionError"}
                    }
                }),
                Some(
                    "The provider session could not be opened. Check that the provider is installed and signed in, then retry the turn.",
                ),
            ),
            (
                json!({"_tag": "ProviderAdapterProtocolError", "reason": "previous_turn_active"}),
                None,
            ),
            (
                json!({
                    "_tag": "ProviderAdapterResumeThreadError",
                    "cause": {"_tag": "ProviderAdapterProtocolError", "reason": "constructor"}
                }),
                Some(
                    "The provider conversation could not be resumed. Retry the turn; if it keeps failing, check the provider and server logs.",
                ),
            ),
            (
                json!({
                    "_tag": "ProviderAdapterEventStreamError",
                    "cause": {"message": "Session rejected"}
                }),
                Some(
                    "The provider event stream closed unexpectedly. Retry the turn; if it keeps failing, check the provider and server logs.",
                ),
            ),
            (
                json!({
                    "_tag": "ProviderAdapterTurnStartError",
                    "cause": {
                        "_tag": "ProviderAdapterProtocolError",
                        "reason": "previous_turn_active",
                        "cause": {"_tag": "ProviderAdapterEventStreamError"}
                    }
                }),
                Some(
                    "The provider event stream closed unexpectedly. Retry the turn; if it keeps failing, check the provider and server logs.",
                ),
            ),
        ];
        for (cause, expected) in cases {
            let messages = curated_cause_messages(Some(&cause));
            assert_eq!(messages.known, None);
            assert_eq!(messages.category.as_deref(), expected, "cause: {cause:?}");
        }
        for cause in [
            json!("Session expired."),
            json!({"message": "Session expired."}),
        ] {
            assert_eq!(
                curated_cause_messages(Some(&cause)),
                CuratedCauseMessages::default()
            );
        }
    }

    #[test]
    fn known_wins_and_stage_uses_outer_category() {
        assert_eq!(
            known_provider_failure_message(Some(&json!({
                "_tag": "ProviderAdapterTurnStartError",
                "cause": {
                    "_tag": "ProviderAdapterProtocolError",
                    "reason": "attachment_unreadable",
                    "cause": {"_tag": "AcpProcessExitedError", "code": 3}
                }
            }))),
            Some(format!(
                "The provider could not start this turn: the provider process exited with code 3. {GENERIC}"
            ))
        );
        assert_eq!(
            known_provider_failure_message(Some(&json!({
                "_tag": "ProviderAdapterTurnStartError",
                "cause": {
                    "_tag": "ProviderAdapterProtocolError",
                    "reason": "previous_turn_active",
                    "cause": {"_tag": "ClaudeConversationNotFoundError", "message": "Conversation gone."}
                }
            }))),
            Some("Conversation gone.".to_string())
        );
    }

    #[test]
    fn depth_limit_sixteen_links() {
        let mut cause = json!({"_tag": "ContextHandoffBudgetError"});
        for _ in 0..15 {
            cause = json!({"cause": cause});
        }
        assert_eq!(
            known_provider_failure_message(Some(&cause)),
            Some(CONTEXT_HANDOFF_BUDGET_MESSAGE.to_string())
        );
        cause = json!({"cause": cause});
        assert_eq!(known_provider_failure_message(Some(&cause)), None);
    }

    #[test]
    fn ids_and_uri_encoding() {
        assert_eq!(
            turn_item_from_provider_item("codex", "terminal-failure:provider-turn:a b/ü"),
            "turn-item:provider:codex:native-item:terminal-failure%3Aprovider-turn%3Aa%20b%2F%C3%BC"
        );
        assert_eq!(encode_uri_component("A-z_.!~*'()"), "A-z_.!~*'()");
    }

    #[test]
    fn failure_turn_items() {
        let failure = OrchestrationV2ProviderFailure {
            class: OrchestrationV2ProviderFailureClass::Unknown,
            message: "Provider failed".to_string(),
            code: None,
            retryable: None,
            reset_at: None,
        };
        let item = make_provider_failure_turn_item(&ProviderFailureTurnItemInput {
            id: None,
            driver: "codex",
            thread_id: "thread:f",
            run_id: Some("run:f"),
            node_id: Some("node:f"),
            provider_thread_id: "provider-thread:f",
            provider_turn_id: "provider-turn:a b/ü",
            item_ordinal: 101,
            failure: &failure,
            retry: None,
            retry_started_at: None,
            occurred_at: "2026-06-22T12:05:00.000Z",
        });
        assert_eq!(
            serde_json::to_string(&item).unwrap(),
            r#"{"id":"turn-item:provider:codex:native-item:terminal-failure%3Aprovider-turn%3Aa%20b%2F%C3%BC","threadId":"thread:f","runId":"run:f","nodeId":"node:f","providerThreadId":"provider-thread:f","providerTurnId":"provider-turn:a b/ü","nativeItemRef":null,"parentItemId":null,"ordinal":101,"status":"failed","title":"Provider error","startedAt":"2026-06-22T12:05:00.000Z","completedAt":"2026-06-22T12:05:00.000Z","updatedAt":"2026-06-22T12:05:00.000Z","type":"error","failure":{"class":"unknown","message":"Provider failed","code":null,"retryable":null}}"#
        );

        let usage_failure = OrchestrationV2ProviderFailure {
            class: OrchestrationV2ProviderFailureClass::UsageLimit,
            message: "limit".to_string(),
            code: None,
            retryable: None,
            reset_at: Some(Some("2026-06-23T00:00:00.000Z".to_string())),
        };
        let retry = OrchestrationV2ProviderRetry {
            attempt: 2,
            max_attempts: None,
            retry_delay_ms: Some(500),
        };
        let item = make_provider_failure_turn_item(&ProviderFailureTurnItemInput {
            id: Some("turn-item:custom"),
            driver: "codex",
            thread_id: "thread:f",
            run_id: None,
            node_id: None,
            provider_thread_id: "provider-thread:f",
            provider_turn_id: "pt",
            item_ordinal: 101,
            failure: &usage_failure,
            retry: Some(&retry),
            retry_started_at: Some("2026-06-22T12:00:00.000Z"),
            occurred_at: "2026-06-22T12:05:00.000Z",
        });
        assert_eq!(
            serde_json::to_string(&item).unwrap(),
            r#"{"id":"turn-item:custom","threadId":"thread:f","runId":null,"nodeId":null,"providerThreadId":"provider-thread:f","providerTurnId":"pt","nativeItemRef":null,"parentItemId":null,"ordinal":101,"status":"failed","title":"Usage limit reached","startedAt":"2026-06-22T12:00:00.000Z","completedAt":"2026-06-22T12:05:00.000Z","updatedAt":"2026-06-22T12:05:00.000Z","type":"error","failure":{"class":"usage_limit","message":"limit","code":null,"retryable":null,"resetAt":"2026-06-23T00:00:00.000Z"},"retry":{"attempt":2,"maxAttempts":null,"retryDelayMs":500}}"#
        );
    }

    #[test]
    fn retry_turn_items() {
        let failure = OrchestrationV2ProviderFailure {
            class: OrchestrationV2ProviderFailureClass::Unknown,
            message: "Provider failed".to_string(),
            code: None,
            retryable: None,
            reset_at: None,
        };
        let retry = OrchestrationV2ProviderRetry {
            attempt: 1,
            max_attempts: Some(5),
            retry_delay_ms: None,
        };
        let item = |status: RetryTurnItemStatus, failure: &OrchestrationV2ProviderFailure| {
            make_provider_retry_turn_item(&ProviderRetryTurnItemInput {
                id: None,
                driver: "codex",
                thread_id: "thread:f",
                run_id: Some("run:f"),
                node_id: Some("node:f"),
                provider_thread_id: "provider-thread:f",
                provider_turn_id: "pt",
                item_ordinal: 101,
                failure,
                retry: &retry,
                status,
                started_at: "2026-06-22T12:00:00.000Z",
                updated_at: "2026-06-22T12:05:00.000Z",
            })
        };
        let expected = |status: &str, title: &str, completed: &str| {
            format!(
                r#"{{"id":"turn-item:provider:codex:native-item:terminal-failure%3Apt","threadId":"thread:f","runId":"run:f","nodeId":"node:f","providerThreadId":"provider-thread:f","providerTurnId":"pt","nativeItemRef":null,"parentItemId":null,"ordinal":101,"status":"{status}","title":"{title}","startedAt":"2026-06-22T12:00:00.000Z","completedAt":{completed},"updatedAt":"2026-06-22T12:05:00.000Z","type":"error","failure":{{"class":"unknown","message":"Provider failed","code":null,"retryable":null}},"retry":{{"attempt":1,"maxAttempts":5,"retryDelayMs":null}}}}"#
            )
        };
        assert_eq!(
            serde_json::to_string(&item(RetryTurnItemStatus::Running, &failure)).unwrap(),
            expected("running", "Provider retry", "null")
        );
        assert_eq!(
            serde_json::to_string(&item(RetryTurnItemStatus::Completed, &failure)).unwrap(),
            expected(
                "completed",
                "Provider recovered",
                "\"2026-06-22T12:05:00.000Z\""
            )
        );
        assert_eq!(
            serde_json::to_string(&item(RetryTurnItemStatus::Failed, &failure)).unwrap(),
            expected("failed", "Provider error", "\"2026-06-22T12:05:00.000Z\"")
        );
        assert_eq!(
            serde_json::to_string(&item(RetryTurnItemStatus::Interrupted, &failure)).unwrap(),
            expected(
                "interrupted",
                "Provider retry stopped",
                "\"2026-06-22T12:05:00.000Z\""
            )
        );
        assert_eq!(
            serde_json::to_string(&item(RetryTurnItemStatus::Cancelled, &failure)).unwrap(),
            expected(
                "cancelled",
                "Provider retry stopped",
                "\"2026-06-22T12:05:00.000Z\""
            )
        );
        let usage_failure = OrchestrationV2ProviderFailure {
            class: OrchestrationV2ProviderFailureClass::UsageLimit,
            message: "l".to_string(),
            code: None,
            retryable: None,
            reset_at: None,
        };
        assert_eq!(
            item(RetryTurnItemStatus::Failed, &usage_failure)["title"],
            "Usage limit reached"
        );
        assert_eq!(MAX_PROVIDER_FAILURE_MESSAGE_LENGTH, 4096);
        assert_eq!(PROVIDER_RETRY_BUDGET_MS, 600_000);
    }
}

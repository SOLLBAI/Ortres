use serde::Serialize;
use serde_json::Value;

use crate::adapter_event::{OrchestrationV2ProviderFailure, OrchestrationV2ProviderFailureClass};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryProgress {
    pub attempt: u32,
    pub max_attempts: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexManagedError {
    pub message: String,
    pub code: String,
    pub usage_limit: bool,
}

fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\u{9}'..='\u{d}'
            | '\u{20}'
            | '\u{a0}'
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

fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn parse_u32_run(run: &[char]) -> Option<u32> {
    let mut value: u32 = 0;
    for &c in run {
        let digit = u32::from(c) - u32::from('0');
        value = value.checked_mul(10)?.checked_add(digit)?;
    }
    Some(value)
}

/// `parseCodexRetryProgress`: the leftmost `\b(\d+)\s*\/\s*(\d+)\b`; range/overflow failures return None.
pub fn parse_codex_retry_progress(message: &str) -> Option<RetryProgress> {
    let chars: Vec<char> = message.chars().collect();
    let mut index = 0usize;
    while index < chars.len() {
        if !chars[index].is_ascii_digit() {
            index += 1;
            continue;
        }
        if index > 0 && is_word_char(chars[index - 1]) {
            index += 1;
            continue;
        }
        let first_start = index;
        let mut cursor = index;
        while cursor < chars.len() && chars[cursor].is_ascii_digit() {
            cursor += 1;
        }
        let first_end = cursor;
        while cursor < chars.len() && is_js_space(chars[cursor]) {
            cursor += 1;
        }
        if cursor >= chars.len() || chars[cursor] != '/' {
            index = first_start + 1;
            continue;
        }
        cursor += 1;
        while cursor < chars.len() && is_js_space(chars[cursor]) {
            cursor += 1;
        }
        let second_start = cursor;
        while cursor < chars.len() && chars[cursor].is_ascii_digit() {
            cursor += 1;
        }
        if cursor == second_start {
            index = first_start + 1;
            continue;
        }
        if cursor < chars.len() && is_word_char(chars[cursor]) {
            index = first_start + 1;
            continue;
        }
        let attempt = parse_u32_run(&chars[first_start..first_end])?;
        let max_attempts = parse_u32_run(&chars[second_start..cursor])?;
        if attempt < 1 || max_attempts < 1 {
            return None;
        }
        return Some(RetryProgress {
            attempt,
            max_attempts,
        });
    }
    None
}

/// `codexErrorInfoCode`.
pub fn codex_error_info_code(error_info: Option<&Value>) -> Option<String> {
    match error_info? {
        Value::String(code) => Some(code.clone()),
        Value::Object(object) => object.keys().next().cloned(),
        _ => None,
    }
}

fn http_status_number(value: &Value) -> Option<u16> {
    let number = value.as_number()?;
    if let Some(value) = number.as_u64() {
        return u16::try_from(value).ok();
    }
    if let Some(value) = number.as_i64() {
        return u16::try_from(value).ok();
    }
    let value = number.as_f64()?;
    if value.is_finite() && value.fract() == 0.0 && (0.0..=65535.0).contains(&value) {
        Some(value as u16)
    } else {
        None
    }
}

/// `codexExhaustionHttpStatus`.
pub fn codex_exhaustion_http_status(error_info: Option<&Value>) -> Option<u16> {
    let object = error_info?.as_object()?;
    let detail = object.get("responseTooManyFailedAttempts")?;
    let status = detail.get("httpStatusCode")?;
    http_status_number(status)
}

/// `codexErrorHttpStatus`.
pub fn codex_error_http_status(error_info: Option<&Value>) -> Option<u16> {
    let object = error_info?.as_object()?;
    let detail = object.values().next()?;
    http_status_number(detail.get("httpStatusCode")?)
}

/// `codexUsageLimitError`.
pub fn codex_usage_limit_error(code: Option<&str>, error_info: Option<&Value>) -> bool {
    code == Some("usageLimitExceeded")
        || code == Some("rateLimitExceeded")
        || codex_exhaustion_http_status(error_info) == Some(429)
}

/// `codexTerminalFailureClass`.
pub fn codex_terminal_failure_class(
    error_info: Option<&Value>,
    code: Option<&str>,
) -> OrchestrationV2ProviderFailureClass {
    if codex_usage_limit_error(code, error_info) {
        return OrchestrationV2ProviderFailureClass::UsageLimit;
    }
    if let Some(object) = error_info.and_then(Value::as_object) {
        let transport = [
            "responseStreamDisconnected",
            "responseStreamConnectionFailed",
            "httpConnectionFailed",
        ]
        .iter()
        .find_map(|key| object.get(*key));
        if let Some(transport) = transport {
            let status = transport.get("httpStatusCode");
            if status.is_none_or(Value::is_null) {
                return OrchestrationV2ProviderFailureClass::TransportError;
            }
        }
    }
    OrchestrationV2ProviderFailureClass::ProviderError
}

/// `codexTerminalErrorNeedsEvidence`.
pub fn codex_terminal_error_needs_evidence(error_info: Option<&Value>, code: Option<&str>) -> bool {
    code == Some("other")
        || (code == Some("responseTooManyFailedAttempts")
            && codex_exhaustion_http_status(error_info).is_none())
}

const INVALID_ENCRYPTED_CONTENT: &str = "Codex could not verify this session's encrypted conversation history. Send another message to continue in a fresh session with the visible conversation history.";
const V2_USER_NOT_ELIGIBLE: &str = "ChatGPT sharing is unavailable for this account or workspace. Use another provider or check its sharing policy.";
const USAGE_LIMIT_EXCEEDED: &str = "Your ChatGPT usage limit was reached. Check ChatGPT Usage settings for your available allowance.";
const WORKPLACE_USAGE_LIMIT: &str = "You reached your workspace's limit for using ChatGPT in other apps. Ask your workspace admin to increase it.";
const USAGE_UNAVAILABLE: &str = "ChatGPT usage is temporarily unavailable. Try again shortly.";
const UNSUPPORTED_CAPABILITY: &str = "Codex used a feature that ChatGPT sharing does not support. Use another provider for this request.";
const CLIENT_NOT_ENABLED: &str = "This app is not enabled for this ChatGPT connection. Use your existing CLI or another provider.";
const ROUTE_NOT_SUPPORTED: &str = "ChatGPT does not support this request route.";
const INVALID_USER: &str = "ChatGPT could not validate this connection. Check the selected account and sharing permissions.";
const USER_UNAVAILABLE: &str = "ChatGPT is temporarily unavailable. Try again shortly.";
const CHATPASS_SCOPE_NOT_AUTHORIZED: &str = "This ChatGPT grant does not authorize the request. Check the connection's sharing permissions.";
const CHATPASS_INVALID_CONTEXT: &str =
    "ChatGPT could not authorize this connection. Check the client and sharing permissions.";

fn failure_message(code: &str) -> Option<&'static str> {
    match code {
        "invalid_encrypted_content" => Some(INVALID_ENCRYPTED_CONTENT),
        "subscription_sharing_v2_user_not_eligible" | "subscription_sharing_user_not_eligible" => {
            Some(V2_USER_NOT_ELIGIBLE)
        }
        "subscription_sharing_usage_limit_exceeded" => Some(USAGE_LIMIT_EXCEEDED),
        "subscription_sharing_workplace_individual_usage_limit_exceeded" => {
            Some(WORKPLACE_USAGE_LIMIT)
        }
        "subscription_sharing_usage_unavailable" => Some(USAGE_UNAVAILABLE),
        "subscription_sharing_unsupported_capability" => Some(UNSUPPORTED_CAPABILITY),
        "subscription_sharing_v2_client_not_enabled" => Some(CLIENT_NOT_ENABLED),
        "subscription_sharing_v2_route_not_supported"
        | "subscription_sharing_route_not_supported" => Some(ROUTE_NOT_SUPPORTED),
        "subscription_sharing_v2_invalid_user" | "subscription_sharing_invalid_user" => {
            Some(INVALID_USER)
        }
        "subscription_sharing_v2_user_unavailable" | "subscription_sharing_user_unavailable" => {
            Some(USER_UNAVAILABLE)
        }
        "chatpass_v2_scope_not_authorized" => Some(CHATPASS_SCOPE_NOT_AUTHORIZED),
        "chatpass_v2_invalid_authorization_context" => Some(CHATPASS_INVALID_CONTEXT),
        _ => None,
    }
}

fn managed_code(code: &str) -> Option<&'static str> {
    const CODES: [&str; 16] = [
        "invalid_encrypted_content",
        "subscription_sharing_v2_user_not_eligible",
        "subscription_sharing_usage_limit_exceeded",
        "subscription_sharing_workplace_individual_usage_limit_exceeded",
        "subscription_sharing_usage_unavailable",
        "subscription_sharing_unsupported_capability",
        "subscription_sharing_v2_client_not_enabled",
        "subscription_sharing_v2_route_not_supported",
        "subscription_sharing_v2_invalid_user",
        "subscription_sharing_v2_user_unavailable",
        "subscription_sharing_user_not_eligible",
        "subscription_sharing_route_not_supported",
        "subscription_sharing_invalid_user",
        "subscription_sharing_user_unavailable",
        "chatpass_v2_scope_not_authorized",
        "chatpass_v2_invalid_authorization_context",
    ];
    failure_message(code)?;
    CODES.into_iter().find(|candidate| *candidate == code)
}

/// `unwrapError`.
fn unwrap_error(value: &Value) -> Value {
    let unwrapped = if let Value::String(text) = value {
        match serde_json::from_str::<Value>(text) {
            Ok(parsed) => parsed,
            Err(_) => return value.clone(),
        }
    } else {
        value.clone()
    };
    if let Value::Object(object) = &unwrapped
        && let Some(inner) = object.get("error")
    {
        return inner.clone();
    }
    unwrapped
}

/// `sharingCode`: the managed code on an error value, if any.
fn sharing_code(value: &Value) -> Option<&'static str> {
    let error = unwrap_error(value);
    let code_value = match &error {
        Value::Object(object) => object.get("code").cloned().unwrap_or(error.clone()),
        _ => error.clone(),
    };
    let code = code_value.as_str()?;
    managed_code(code)
}

/// `classifyCodexManagedError`.
pub fn classify_codex_managed_error(value: &Value) -> Option<CodexManagedError> {
    let error = unwrap_error(value);
    let messages: Vec<String> = match &error {
        Value::String(message) => vec![message.clone()],
        Value::Object(object) => ["message", "additionalDetails"]
            .iter()
            .filter_map(|key| object.get(*key).and_then(Value::as_str).map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    };
    let code: &'static str = match sharing_code(&error) {
        Some(code) => code,
        None => match messages
            .iter()
            .find_map(|message| sharing_code(&Value::String(message.clone())))
        {
            Some(code) => code,
            None => {
                if messages.iter().any(|message| {
                    message.contains("has reached their Subscription Sharing usage limit")
                }) {
                    "subscription_sharing_usage_limit_exceeded"
                } else {
                    return None;
                }
            }
        },
    };
    let mut message = failure_message(code)?.to_owned();
    let text = messages.join(" ");
    if code == "subscription_sharing_unsupported_capability" {
        if text.contains("tool 'namespace'") {
            message = "Codex sent a tool namespace that ChatGPT sharing does not support. Use another provider for this request.".to_owned();
        } else if text.contains("additional_tools") {
            message = "Codex sent an input item that ChatGPT sharing does not support. Use another provider for this request.".to_owned();
        }
    }
    let usage_limit = code == "subscription_sharing_usage_limit_exceeded"
        || code == "subscription_sharing_workplace_individual_usage_limit_exceeded";
    Some(CodexManagedError {
        message,
        code: code.to_owned(),
        usage_limit,
    })
}

/// `withCodexManagedFailure`.
pub fn with_codex_managed_failure(
    failure: &OrchestrationV2ProviderFailure,
    native_error: &Value,
) -> OrchestrationV2ProviderFailure {
    match classify_codex_managed_error(native_error) {
        None => failure.clone(),
        Some(managed) => {
            let mut next = failure.clone();
            next.message = managed.message;
            next.code = Some(managed.code);
            if managed.usage_limit {
                next.class = OrchestrationV2ProviderFailureClass::UsageLimit;
            }
            next
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    #[test]
    fn parses_retry_progress_from_the_message() {
        let cases: &[(&str, Option<(u32, u32)>)] = &[
            ("Reconnecting... 2/5", Some((2, 5))),
            ("retry 0/5", None),
            ("3 / 10 attempts", Some((3, 10))),
            ("a12/5", None),
            ("1/5b", None),
            ("x 7/ 9", Some((7, 9))),
            ("no numbers", None),
            ("1/0", None),
            ("08/09", Some((8, 9))),
            ("attempt 4\u{a0}/\u{2000}5", Some((4, 5))),
        ];
        for (message, expected) in cases {
            assert_eq!(
                parse_codex_retry_progress(message).map(|p| (p.attempt, p.max_attempts)),
                *expected,
                "{message:?}"
            );
        }
    }

    #[test]
    fn reads_error_info_codes_statuses_and_class() {
        type ErrorInfoCase = (
            Option<Value>,
            Option<&'static str>,
            Option<u16>,
            Option<u16>,
            OrchestrationV2ProviderFailureClass,
            bool,
            bool,
        );
        let cases: Vec<ErrorInfoCase> = vec![
            (
                Some(json!("usageLimitExceeded")),
                Some("usageLimitExceeded"),
                None,
                None,
                OrchestrationV2ProviderFailureClass::UsageLimit,
                false,
                true,
            ),
            (
                Some(json!("other")),
                Some("other"),
                None,
                None,
                OrchestrationV2ProviderFailureClass::ProviderError,
                true,
                false,
            ),
            (
                Some(Value::Null),
                None,
                None,
                None,
                OrchestrationV2ProviderFailureClass::ProviderError,
                false,
                false,
            ),
            (
                None,
                None,
                None,
                None,
                OrchestrationV2ProviderFailureClass::ProviderError,
                false,
                false,
            ),
            (
                Some(json!({})),
                None,
                None,
                None,
                OrchestrationV2ProviderFailureClass::ProviderError,
                false,
                false,
            ),
            (
                Some(json!({"responseTooManyFailedAttempts": {"httpStatusCode": 429}})),
                Some("responseTooManyFailedAttempts"),
                Some(429),
                Some(429),
                OrchestrationV2ProviderFailureClass::UsageLimit,
                false,
                true,
            ),
            (
                Some(json!({"responseTooManyFailedAttempts": {"httpStatusCode": 500}})),
                Some("responseTooManyFailedAttempts"),
                Some(500),
                Some(500),
                OrchestrationV2ProviderFailureClass::ProviderError,
                false,
                false,
            ),
            (
                Some(json!({"responseTooManyFailedAttempts": {}})),
                Some("responseTooManyFailedAttempts"),
                None,
                None,
                OrchestrationV2ProviderFailureClass::ProviderError,
                true,
                false,
            ),
            (
                Some(json!({"responseTooManyFailedAttempts": {"httpStatusCode": null}})),
                Some("responseTooManyFailedAttempts"),
                None,
                None,
                OrchestrationV2ProviderFailureClass::ProviderError,
                true,
                false,
            ),
            (
                Some(json!({"responseStreamDisconnected": {}})),
                Some("responseStreamDisconnected"),
                None,
                None,
                OrchestrationV2ProviderFailureClass::TransportError,
                false,
                false,
            ),
            (
                Some(json!({"responseStreamDisconnected": {"httpStatusCode": 502}})),
                Some("responseStreamDisconnected"),
                None,
                Some(502),
                OrchestrationV2ProviderFailureClass::ProviderError,
                false,
                false,
            ),
            (
                Some(json!({"responseStreamConnectionFailed": {"httpStatusCode": null}})),
                Some("responseStreamConnectionFailed"),
                None,
                None,
                OrchestrationV2ProviderFailureClass::TransportError,
                false,
                false,
            ),
            (
                Some(json!({"httpConnectionFailed": {}})),
                Some("httpConnectionFailed"),
                None,
                None,
                OrchestrationV2ProviderFailureClass::TransportError,
                false,
                false,
            ),
            (
                Some(json!({"activeTurnNotSteerable": {"turnKind": "review"}})),
                Some("activeTurnNotSteerable"),
                None,
                None,
                OrchestrationV2ProviderFailureClass::ProviderError,
                false,
                false,
            ),
            (
                Some(json!("rateLimitExceeded")),
                Some("rateLimitExceeded"),
                None,
                None,
                OrchestrationV2ProviderFailureClass::UsageLimit,
                false,
                true,
            ),
            (
                Some(json!("contextWindowExceeded")),
                Some("contextWindowExceeded"),
                None,
                None,
                OrchestrationV2ProviderFailureClass::ProviderError,
                false,
                false,
            ),
        ];
        for (
            error_info,
            expected_code,
            expected_exhaustion,
            expected_http,
            expected_class,
            expected_needs,
            expected_usage,
        ) in cases
        {
            let code = codex_error_info_code(error_info.as_ref());
            assert_eq!(code.as_deref(), expected_code);
            assert_eq!(
                codex_exhaustion_http_status(error_info.as_ref()),
                expected_exhaustion
            );
            assert_eq!(codex_error_http_status(error_info.as_ref()), expected_http);
            assert_eq!(
                codex_terminal_failure_class(error_info.as_ref(), code.as_deref()),
                expected_class
            );
            assert_eq!(
                codex_terminal_error_needs_evidence(error_info.as_ref(), code.as_deref()),
                expected_needs
            );
            assert_eq!(
                codex_usage_limit_error(code.as_deref(), error_info.as_ref()),
                expected_usage
            );
        }
    }

    #[test]
    fn classifies_managed_errors() {
        let cases = [
            (
                json!("subscription_sharing_usage_limit_exceeded"),
                Some(
                    r#"{"message":"Your ChatGPT usage limit was reached. Check ChatGPT Usage settings for your available allowance.","code":"subscription_sharing_usage_limit_exceeded","usageLimit":true}"#,
                ),
            ),
            (
                json!(
                    "{\"error\":{\"code\":\"subscription_sharing_v2_invalid_user\",\"message\":\"x\"}}"
                ),
                Some(
                    r#"{"message":"ChatGPT could not validate this connection. Check the selected account and sharing permissions.","code":"subscription_sharing_v2_invalid_user","usageLimit":false}"#,
                ),
            ),
            (
                json!({"error":{"code":"nope","message":"subscription_sharing_user_unavailable"}}),
                Some(
                    r#"{"message":"ChatGPT is temporarily unavailable. Try again shortly.","code":"subscription_sharing_user_unavailable","usageLimit":false}"#,
                ),
            ),
            (
                json!({"message":"x","additionalDetails":"{\"error\":{\"code\":\"invalid_encrypted_content\"}}"}),
                Some(
                    r#"{"message":"Codex could not verify this session's encrypted conversation history. Send another message to continue in a fresh session with the visible conversation history.","code":"invalid_encrypted_content","usageLimit":false}"#,
                ),
            ),
            (
                json!({"message":"User u has reached their Subscription Sharing usage limit for today"}),
                Some(
                    r#"{"message":"Your ChatGPT usage limit was reached. Check ChatGPT Usage settings for your available allowance.","code":"subscription_sharing_usage_limit_exceeded","usageLimit":true}"#,
                ),
            ),
            (
                json!({"code":"subscription_sharing_unsupported_capability","message":"unsupported tool 'namespace' here"}),
                Some(
                    r#"{"message":"Codex sent a tool namespace that ChatGPT sharing does not support. Use another provider for this request.","code":"subscription_sharing_unsupported_capability","usageLimit":false}"#,
                ),
            ),
            (
                json!({"code":"subscription_sharing_unsupported_capability","additionalDetails":"field additional_tools"}),
                Some(
                    r#"{"message":"Codex sent an input item that ChatGPT sharing does not support. Use another provider for this request.","code":"subscription_sharing_unsupported_capability","usageLimit":false}"#,
                ),
            ),
            (
                json!({"code":"subscription_sharing_unsupported_capability"}),
                Some(
                    r#"{"message":"Codex used a feature that ChatGPT sharing does not support. Use another provider for this request.","code":"subscription_sharing_unsupported_capability","usageLimit":false}"#,
                ),
            ),
            (
                json!({"error":"chatpass_v2_scope_not_authorized"}),
                Some(
                    r#"{"message":"This ChatGPT grant does not authorize the request. Check the connection's sharing permissions.","code":"chatpass_v2_scope_not_authorized","usageLimit":false}"#,
                ),
            ),
            (
                json!("\"subscription_sharing_workplace_individual_usage_limit_exceeded\""),
                Some(
                    r#"{"message":"You reached your workspace's limit for using ChatGPT in other apps. Ask your workspace admin to increase it.","code":"subscription_sharing_workplace_individual_usage_limit_exceeded","usageLimit":true}"#,
                ),
            ),
        ];
        for (value, expected) in cases {
            let actual = classify_codex_managed_error(&value)
                .map(|managed| serde_json::to_string(&managed).unwrap());
            assert_eq!(actual.as_deref(), expected, "{value}");
        }

        for value in [
            json!("plain text"),
            Value::Null,
            json!(5),
            json!("toString"),
            json!({"code":"__proto__"}),
            json!(["subscription_sharing_usage_unavailable"]),
            json!("{bad json"),
        ] {
            assert_eq!(classify_codex_managed_error(&value), None, "{value}");
        }
    }

    #[test]
    fn replaces_generic_failure_fields_with_managed_error() {
        let base = OrchestrationV2ProviderFailure {
            class: OrchestrationV2ProviderFailureClass::ProviderError,
            message: "Codex failed".to_owned(),
            code: Some("other".to_owned()),
            retryable: Some(false),
            reset_at: None,
        };
        let usage_limit =
            with_codex_managed_failure(&base, &json!("subscription_sharing_usage_limit_exceeded"));
        assert_eq!(
            serde_json::to_string(&usage_limit).unwrap(),
            r#"{"class":"usage_limit","message":"Your ChatGPT usage limit was reached. Check ChatGPT Usage settings for your available allowance.","code":"subscription_sharing_usage_limit_exceeded","retryable":false}"#
        );

        let encrypted = with_codex_managed_failure(&base, &json!("invalid_encrypted_content"));
        assert_eq!(
            encrypted.class,
            OrchestrationV2ProviderFailureClass::ProviderError
        );
        assert_eq!(encrypted.code.as_deref(), Some("invalid_encrypted_content"));
        assert_eq!(
            encrypted.message,
            "Codex could not verify this session's encrypted conversation history. Send another message to continue in a fresh session with the visible conversation history."
        );
        assert_eq!(encrypted.retryable, Some(false));
        assert_eq!(encrypted.reset_at, None);

        assert_eq!(with_codex_managed_failure(&base, &json!("nothing")), base);
    }
}

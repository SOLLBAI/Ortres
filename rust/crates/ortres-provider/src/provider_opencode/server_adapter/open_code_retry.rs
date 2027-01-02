//! OpenCode retry status and usage-limit failure helpers shared by the v1 server adapter.

use std::time::{SystemTime, UNIX_EPOCH};

use ortres_shared::js_text::js_trim_end;
use serde_json::Value;

use crate::adapter_event::{
    OrchestrationV2ProviderFailure, OrchestrationV2ProviderFailureClass,
    OrchestrationV2ProviderRetry,
};
use crate::provider_failure_text::{ProviderFailureInput, make_provider_failure};
use crate::provider_opencode::server_provider_error_message::readable_provider_error_message;

/// What a turn remembers while OpenCode retries it. `started_at` survives across attempts so the
/// retry item does not jump while one retry sequence is still going.
#[derive(Debug, Clone)]
pub struct ActiveOpenCodeRetry {
    pub retry: OrchestrationV2ProviderRetry,
    pub failure: OrchestrationV2ProviderFailure,
    pub started_at: String,
}

/// `isUsageLimitMessage`: provider wording that says a usage window or budget is spent.
pub fn is_usage_limit_message(message: &str) -> bool {
    let lower = message.to_lowercase();
    [
        "usage limit",
        "rate limit",
        "too many requests",
        "quota exceeded",
        "insufficient_quota",
        "free messages",
        "session limit",
        "credit balance",
        "hit your limit",
        "out of extra usage",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

/// `explicitResetAt`: `Resets at <ISO time>` at the end of a message, with a UTC or offset time.
pub fn explicit_reset_at(message: &str) -> Option<String> {
    let trimmed = js_trim_end(message);
    let trimmed = trimmed
        .strip_suffix('.')
        .map(js_trim_end)
        .unwrap_or(trimmed);
    let lower = trimmed.to_ascii_lowercase();
    let marker = "resets at ";
    let mut end = lower.len();
    while let Some(index) = lower[..end].rfind(marker) {
        let bounded = index == 0
            || trimmed[..index]
                .chars()
                .next_back()
                .is_none_or(|previous| !(previous.is_ascii_alphanumeric() || previous == '_'));
        if bounded {
            let candidate = &trimmed[index + marker.len()..];
            if is_reset_timestamp(candidate) {
                return Some(candidate.to_owned());
            }
        }
        if index == 0 {
            break;
        }
        end = index;
    }
    None
}

/// `\d{4}-\d\d-\d\dT[\d:.]+(?:Z|[+-]\d\d:\d\d)`.
fn is_reset_timestamp(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() < 20 {
        return false;
    }
    let date_ok = bytes[..10]
        .iter()
        .enumerate()
        .all(|(index, byte)| match index {
            4 | 7 => *byte == b'-',
            _ => byte.is_ascii_digit(),
        });
    if !date_ok || bytes[10] != b'T' {
        return false;
    }
    let (clock, valid_zone) = if let Some(clock) = text[11..].strip_suffix('Z') {
        (clock, true)
    } else if bytes.len() >= 6 {
        let zone_start = bytes.len() - 6;
        if !text.is_char_boundary(zone_start) {
            return false;
        }
        let zone = &bytes[zone_start..];
        let zone_ok = matches!(zone[0], b'+' | b'-')
            && zone[1].is_ascii_digit()
            && zone[2].is_ascii_digit()
            && zone[3] == b':'
            && zone[4].is_ascii_digit()
            && zone[5].is_ascii_digit();
        (&text[11..zone_start], zone_ok)
    } else {
        ("", false)
    };
    valid_zone
        && !clock.is_empty()
        && clock
            .chars()
            .all(|character| character.is_ascii_digit() || character == ':' || character == '.')
}

/// `withRetryResetAt`: an attempt that only says "rate limit exceeded" keeps the window from the
/// attempt before it.
pub fn with_retry_reset_at(
    failure: &OrchestrationV2ProviderFailure,
    retry_failure: Option<&OrchestrationV2ProviderFailure>,
) -> OrchestrationV2ProviderFailure {
    if failure.reset_at.is_some() {
        return failure.clone();
    }
    let Some(Some(reset_at)) = retry_failure.and_then(|retry| retry.reset_at.as_ref()) else {
        return failure.clone();
    };
    let mut failure = failure.clone();
    failure.reset_at = Some(Some(reset_at.clone()));
    failure
}

/// `openCodeRetryFailure`: a `session.status` `retry` as a failure and the wait before the next
/// attempt.
pub fn open_code_retry_failure(
    status: &Value,
    now_ms: i64,
) -> (OrchestrationV2ProviderFailure, u64) {
    let raw_message = status["message"].as_str();
    let message = readable_provider_error_message(raw_message, None, None);
    let reason = status["action"]["reason"].as_str();
    let usage_limit = matches!(reason, Some("account_rate_limit" | "free_tier_limit"))
        || is_usage_limit_message(message.as_deref().unwrap_or(""));
    // OpenCode may use retry-after-ms for next and retry-after for the reset message.
    let next = status["next"]
        .as_f64()
        .filter(|next| next.is_finite())
        .unwrap_or(now_ms as f64);
    let reset_at = if usage_limit {
        explicit_reset_at(message.as_deref().unwrap_or(""))
    } else {
        None
    };
    let failure = make_provider_failure(&ProviderFailureInput {
        cause: None,
        message: message.as_deref(),
        code: reason,
        class: Some(if usage_limit {
            OrchestrationV2ProviderFailureClass::UsageLimit
        } else {
            OrchestrationV2ProviderFailureClass::ProviderError
        }),
        retryable: Some(true),
        reset_at: reset_at.as_deref(),
    });
    let retry_delay_ms = (next - now_ms as f64).trunc().max(0.0) as u64;
    (failure, retry_delay_ms)
}

/// `Number.isFinite(status.attempt) ? Math.max(1, Math.trunc(status.attempt)) : 1`.
pub fn retry_attempt(status: &Value) -> u64 {
    match status["attempt"]
        .as_f64()
        .filter(|attempt| attempt.is_finite())
    {
        Some(attempt) => attempt.trunc().max(1.0) as u64,
        None => 1,
    }
}

pub fn now_epoch_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as i64)
}

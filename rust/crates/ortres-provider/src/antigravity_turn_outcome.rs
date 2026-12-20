use crate::adapter_event::{
    OrchestrationV2ProviderFailure, OrchestrationV2ProviderFailureClass, ThreadDisposition,
};
use crate::provider_failure_text::{ProviderFailureInput, make_provider_failure};

pub const ERROR_STEP_TYPE: i64 = 17;
pub const PLANNER_RESPONSE_STEP_TYPE: i64 = 15;
pub const MAX_ERROR_PAYLOAD_BYTES: usize = 16_384;

/// `LastStep`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastStep {
    pub step_type: i64,
    pub payload: Option<Vec<u8>>,
    pub reached_model: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AntigravityTurnFailure {
    pub failure: OrchestrationV2ProviderFailure,
    pub thread_disposition: ThreadDisposition,
    pub resume_with: Option<String>,
}

const UNITS: [&str; 8] = ["ns", "us", "\u{00b5}s", "\u{03bc}s", "ms", "h", "m", "s"];

fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{000b}' | '\u{000c}' | '\r' | ' ' | '\u{00a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

fn is_cc(c: char) -> bool {
    matches!(c as u32, 0x00..=0x1f | 0x7f..=0x9f)
}

fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_space)
}

fn boundary_before(chars: &[char], index: usize) -> bool {
    index == 0 || chars.get(index - 1).is_some_and(|c| !is_word_char(*c))
}

fn starts_with(chars: &[char], pos: usize, literal: &str) -> bool {
    for (index, expected) in literal.chars().enumerate() {
        if chars.get(pos + index) != Some(&expected) {
            return false;
        }
    }
    true
}

fn digit_run_end(chars: &[char], mut pos: usize) -> usize {
    while chars.get(pos).is_some_and(|c| c.is_ascii_digit()) {
        pos += 1;
    }
    pos
}

fn has_three_digits(chars: &[char], pos: usize) -> bool {
    (pos..pos.saturating_add(3)).all(|index| chars.get(index).is_some_and(|c| c.is_ascii_digit()))
}

fn is_error_message_start(chars: &[char], pos: usize) -> bool {
    if !starts_with(chars, pos, "Error ") {
        return false;
    }
    let digits = pos + 6;
    has_three_digits(chars, digits) && starts_with(chars, digits + 3, ", Message: ")
}

fn parse_api_error(chars: &[char]) -> Option<(String, String, String)> {
    let length = chars.len();
    for start in 0..length {
        if !is_error_message_start(chars, start) {
            continue;
        }
        let message_start = start + 6 + 3 + ", Message: ".chars().count();
        let mut position = message_start;
        while position <= length {
            if starts_with(chars, position, ", Status: ") || is_error_message_start(chars, position)
            {
                break;
            }
            if position == length {
                break;
            }
            position += 1;
        }
        if position == message_start || !starts_with(chars, position, ", Status: ") {
            continue;
        }
        let status_start = position + ", Status: ".chars().count();
        let mut cursor = status_start;
        let status: String = if chars
            .get(cursor)
            .is_some_and(|c| c.is_ascii_uppercase() || *c == '_')
        {
            let begin = cursor;
            while chars
                .get(cursor)
                .is_some_and(|c| c.is_ascii_uppercase() || *c == '_')
            {
                cursor += 1;
            }
            chars.get(begin..cursor).unwrap_or(&[]).iter().collect()
        } else if has_three_digits(chars, cursor) {
            let begin = cursor;
            cursor += 3;
            while chars.get(cursor).is_some_and(|c| *c != ',' && *c != '\n') {
                cursor += 1;
            }
            chars.get(begin..cursor).unwrap_or(&[]).iter().collect()
        } else {
            continue;
        };
        let http_status: String = chars
            .get(start + 6..start + 9)
            .unwrap_or(&[])
            .iter()
            .collect();
        let message: String = chars
            .get(message_start..position)
            .unwrap_or(&[])
            .iter()
            .collect();
        return Some((http_status, message, status));
    }
    None
}

fn is_status_name_char(c: char) -> bool {
    c.is_ascii_uppercase() || c == '_'
}

fn parse_status_error(chars: &[char]) -> Option<(String, String, String)> {
    let length = chars.len();
    for start in 0..length {
        if start > 0
            && chars
                .get(start - 1)
                .is_some_and(|c| is_status_name_char(*c))
        {
            continue;
        }
        if !chars.get(start).is_some_and(|c| is_status_name_char(*c)) {
            continue;
        }
        let mut cursor = start;
        while chars.get(cursor).is_some_and(|c| is_status_name_char(*c)) {
            cursor += 1;
        }
        let name: String = chars.get(start..cursor).unwrap_or(&[]).iter().collect();
        if !starts_with(chars, cursor, " (code ") {
            continue;
        }
        let http_start = cursor + " (code ".chars().count();
        if !has_three_digits(chars, http_start) {
            continue;
        }
        let after_http = http_start + 3;
        if !starts_with(chars, after_http, "): ") {
            continue;
        }
        let message_start = after_http + "): ".chars().count();
        let mut message_end = message_start;
        while chars.get(message_end).is_some_and(|c| !is_cc(*c)) {
            message_end += 1;
        }
        if message_end == message_start {
            continue;
        }
        let http_status: String = chars
            .get(http_start..after_http)
            .unwrap_or(&[])
            .iter()
            .collect();
        let message: String = chars
            .get(message_start..message_end)
            .unwrap_or(&[])
            .iter()
            .collect();
        return Some((http_status, message, name));
    }
    None
}

fn has_quota_exhausted(chars: &[char]) -> bool {
    let needle = "reason:QUOTA_EXHAUSTED";
    let needle_len = needle.chars().count();
    for start in 0..chars.len() {
        if boundary_before(chars, start)
            && starts_with(chars, start, needle)
            && chars
                .get(start + needle_len)
                .is_none_or(|c| !is_word_char(*c))
        {
            return true;
        }
    }
    false
}

fn has_invalid_thinking_signature(chars: &[char]) -> bool {
    let length = chars.len();
    for start in 0..length {
        if !boundary_before(chars, start) || !starts_with(chars, start, "messages.") {
            continue;
        }
        let mut cursor = start + "messages.".chars().count();
        let first_digits = cursor;
        while chars.get(cursor).is_some_and(|c| c.is_ascii_digit()) {
            cursor += 1;
        }
        if cursor == first_digits || !starts_with(chars, cursor, ".content.") {
            continue;
        }
        cursor += ".content.".chars().count();
        let second_digits = cursor;
        while chars.get(cursor).is_some_and(|c| c.is_ascii_digit()) {
            cursor += 1;
        }
        if cursor == second_digits {
            continue;
        }
        if starts_with(chars, cursor, ".thinking.signature: Field required")
            || starts_with(chars, cursor, ": Invalid `signature` in `thinking` block")
        {
            return true;
        }
    }
    false
}

fn unit_at(chars: &[char], pos: usize, unit: &str) -> Option<usize> {
    if starts_with(chars, pos, unit) {
        Some(pos + unit.chars().count())
    } else {
        None
    }
}

fn part_ends(chars: &[char], pos: usize) -> Vec<usize> {
    let int_end = digit_run_end(chars, pos);
    let mut ends = Vec::new();
    if int_end == pos {
        return ends;
    }
    let int_length = int_end - pos;
    for int_len in (1..=int_length).rev() {
        let int_pos = pos + int_len;
        if chars.get(int_pos) == Some(&'.') {
            let frac_end = digit_run_end(chars, int_pos + 1);
            if frac_end > int_pos + 1 {
                let frac_length = frac_end - (int_pos + 1);
                for frac_len in (1..=frac_length).rev() {
                    let amount_end = int_pos + 1 + frac_len;
                    for unit in UNITS {
                        if let Some(unit_end) = unit_at(chars, amount_end, unit) {
                            ends.push(unit_end);
                        }
                    }
                }
            }
        }
        for unit in UNITS {
            if let Some(unit_end) = unit_at(chars, int_pos, unit) {
                ends.push(unit_end);
            }
        }
    }
    ends
}

struct DurationFrame {
    candidates: Vec<usize>,
    next: usize,
    pending_check: Option<usize>,
}

fn duration_end<F: Fn(usize) -> bool>(chars: &[char], pos: usize, check: &F) -> Option<usize> {
    let candidates = part_ends(chars, pos);
    if candidates.is_empty() {
        return None;
    }
    let mut stack = vec![DurationFrame {
        candidates,
        next: 0,
        pending_check: None,
    }];
    loop {
        let top = stack.last_mut()?;
        if let Some(end) = top.pending_check.take()
            && check(end)
        {
            return Some(end);
        }
        if top.next < top.candidates.len() {
            let end = top.candidates[top.next];
            top.next += 1;
            top.pending_check = Some(end);
            let child = part_ends(chars, end);
            if !child.is_empty() {
                stack.push(DurationFrame {
                    candidates: child,
                    next: 0,
                    pending_check: None,
                });
            }
        } else {
            stack.pop();
        }
    }
}

fn find_duration_after<F: Fn(usize) -> bool>(
    chars: &[char],
    literal: &str,
    check: &F,
) -> Option<(usize, usize)> {
    let literal_len = literal.chars().count();
    for start in 0..chars.len() {
        if boundary_before(chars, start) && starts_with(chars, start, literal) {
            let value_start = start + literal_len;
            if let Some(end) = duration_end(chars, value_start, check) {
                return Some((value_start, end));
            }
        }
    }
    None
}

fn reset_delay_check(chars: &[char], end: usize) -> bool {
    chars.get(end).is_some_and(|c| is_js_space(*c) || *c == ']')
}

fn resets_in_check(chars: &[char], end: usize) -> bool {
    let next_not_word = chars.get(end).is_none_or(|c| !is_word_char(*c));
    let not_dot_digit =
        !(chars.get(end) == Some(&'.') && chars.get(end + 1).is_some_and(|c| c.is_ascii_digit()));
    next_not_word && not_dot_digit
}

fn find_timestamp(chars: &[char]) -> Option<String> {
    let literal = "quotaResetTimeStamp:";
    let literal_len = literal.chars().count();
    for start in 0..chars.len() {
        if boundary_before(chars, start) && starts_with(chars, start, literal) {
            let value_start = start + literal_len;
            let mut end = value_start;
            while chars
                .get(end)
                .is_some_and(|c| !is_js_space(*c) && *c != ']')
            {
                end += 1;
            }
            if end > value_start {
                return Some(chars.get(value_start..end).unwrap_or(&[]).iter().collect());
            }
        }
    }
    None
}

fn unit_milliseconds(unit: &str) -> f64 {
    match unit {
        "ns" => 1e-6,
        "us" | "\u{00b5}s" | "\u{03bc}s" => 1e-3,
        "ms" => 1.0,
        "s" => 1_000.0,
        "m" => 60_000.0,
        "h" => 3_600_000.0,
        _ => 0.0,
    }
}

fn parse_delay_ms(chars: &[char]) -> f64 {
    let mut total = 0.0;
    let mut pos = 0usize;
    while pos < chars.len() {
        let number_start = pos;
        let int_end = digit_run_end(chars, pos);
        if int_end == pos {
            break;
        }
        let mut number_end = int_end;
        if chars.get(int_end) == Some(&'.') {
            let frac_end = digit_run_end(chars, int_end + 1);
            if frac_end > int_end + 1 {
                number_end = frac_end;
            }
        }
        let amount_text: String = chars
            .get(number_start..number_end)
            .unwrap_or(&[])
            .iter()
            .collect();
        let Ok(amount) = amount_text.parse::<f64>() else {
            break;
        };
        let mut matched_unit = None;
        for unit in UNITS {
            if let Some(unit_end) = unit_at(chars, number_end, unit) {
                matched_unit = Some((unit, unit_end));
                break;
            }
        }
        let Some((unit, unit_end)) = matched_unit else {
            break;
        };
        total += amount * unit_milliseconds(unit);
        pos = unit_end;
    }
    total
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    year += i64::from(month <= 2);
    (year, month as u32, day as u32)
}

fn format_iso_millis(millis: i64) -> String {
    let days = millis.div_euclid(86_400_000);
    let time_ms = millis.rem_euclid(86_400_000);
    let (year, month, day) = civil_from_days(days);
    let hour = time_ms / 3_600_000;
    let minute = (time_ms % 3_600_000) / 60_000;
    let second = (time_ms % 60_000) / 1_000;
    let ms = time_ms % 1_000;
    let year_text = if (0..=9_999).contains(&year) {
        format!("{year:04}")
    } else {
        let sign = if year < 0 { '-' } else { '+' };
        format!("{sign}{:06}", year.unsigned_abs())
    };
    format!("{year_text}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{ms:03}Z")
}

/// `NATIVE_SESSION_ID`: `/^[\w-]+$/`.
pub fn is_native_session_id(value: &str) -> bool {
    !value.is_empty() && value.chars().all(|c| is_word_char(c) || c == '-')
}

/// `resetAtFrom`. `now_ms` is Unix milliseconds (`None` = Node's `undefined`).
pub fn reset_at_from(text: &str, now_ms: Option<i64>) -> Option<String> {
    let chars: Vec<char> = text.chars().collect();
    if let Some(timestamp) = find_timestamp(&chars) {
        let failure = make_provider_failure(&ProviderFailureInput {
            class: Some(OrchestrationV2ProviderFailureClass::UsageLimit),
            reset_at: Some(&timestamp),
            ..ProviderFailureInput::default()
        });
        if matches!(failure.reset_at, Some(Some(_))) {
            return Some(timestamp);
        }
    }
    let reset_delay = |end: usize| reset_delay_check(&chars, end);
    let resets_in = |end: usize| resets_in_check(&chars, end);
    let delay_range = find_duration_after(&chars, "quotaResetDelay:", &reset_delay)
        .or_else(|| find_duration_after(&chars, "retryDelay:", &reset_delay))
        .or_else(|| find_duration_after(&chars, "Resets in ", &resets_in))?;
    let now_ms = now_ms?;
    let delay_ms = parse_delay_ms(chars.get(delay_range.0..delay_range.1).unwrap_or(&[]));
    if !delay_ms.is_finite() || delay_ms <= 0.0 {
        return None;
    }
    let truncated_ms = (now_ms as f64 + delay_ms).trunc();
    const MIN_JS_DATE_MS: f64 = -8_640_000_000_000_000.0;
    const MAX_JS_DATE_MS: f64 = 8_640_000_000_000_000.0;
    if !truncated_ms.is_finite() || truncated_ms < MIN_JS_DATE_MS || truncated_ms > MAX_JS_DATE_MS {
        return None;
    }
    let target_ms = truncated_ms as i64;
    Some(format_iso_millis(target_ms))
}

fn reusable(
    failure: OrchestrationV2ProviderFailure,
    resume_with: Option<String>,
) -> AntigravityTurnFailure {
    AntigravityTurnFailure {
        failure,
        thread_disposition: ThreadDisposition::Reusable,
        resume_with,
    }
}

/// `turnFailure`. `stop_reason` is the ACP `stopReason` string.
pub fn turn_failure(
    stop_reason: &str,
    step: Option<&LastStep>,
    now_ms: Option<i64>,
) -> Option<AntigravityTurnFailure> {
    let error_text = if step.is_some_and(|s| s.step_type == ERROR_STEP_TYPE) {
        let payload = step.and_then(|s| s.payload.as_deref()).unwrap_or(&[]);
        let decoded = String::from_utf8_lossy(payload);
        let stripped = decoded.strip_prefix('\u{feff}').unwrap_or(&decoded);
        Some(stripped.to_string())
    } else {
        None
    };
    if error_text.is_none() && stop_reason != "refusal" {
        return None;
    }
    let text = error_text.as_deref().unwrap_or("");
    let chars: Vec<char> = text.chars().collect();
    let api = parse_api_error(&chars).or_else(|| parse_status_error(&chars));
    if stop_reason == "refusal" || has_quota_exhausted(&chars) {
        let reset_at = reset_at_from(text, now_ms);
        let code = api
            .as_ref()
            .map(|(_, _, status)| status.as_str())
            .unwrap_or("QUOTA_EXHAUSTED");
        let failure = make_provider_failure(&ProviderFailureInput {
            class: Some(OrchestrationV2ProviderFailureClass::UsageLimit),
            message: Some("You have reached your Antigravity quota for this period."),
            code: Some(code),
            retryable: Some(true),
            reset_at: reset_at.as_deref(),
            ..ProviderFailureInput::default()
        });
        return Some(reusable(failure, None));
    }
    if has_invalid_thinking_signature(&chars) {
        let failure = make_provider_failure(&ProviderFailureInput {
            class: Some(OrchestrationV2ProviderFailureClass::ProviderError),
            message: Some(
                "Antigravity's saved conversation can no longer be sent to the model. The next message starts a fresh Antigravity session with this thread's context.",
            ),
            code: Some("INVALID_THINKING_SIGNATURE"),
            retryable: Some(true),
            ..ProviderFailureInput::default()
        });
        return Some(AntigravityTurnFailure {
            failure,
            thread_disposition: ThreadDisposition::Broken,
            resume_with: None,
        });
    }
    let Some((http_status, message, status)) = api else {
        let failure = make_provider_failure(&ProviderFailureInput {
            class: Some(OrchestrationV2ProviderFailureClass::ProviderError),
            message: Some("Antigravity stopped this turn because of an error."),
            ..ProviderFailureInput::default()
        });
        return Some(reusable(failure, None));
    };
    let rate_limited = http_status == "429" || status == "RESOURCE_EXHAUSTED";
    let transient_not_found = http_status == "404" && step.is_some_and(|s| s.reached_model);
    let retryable = rate_limited
        || transient_not_found
        || http_status.parse::<u32>().is_ok_and(|value| value >= 500);
    let reset_at = reset_at_from(text, now_ms);
    let failure = make_provider_failure(&ProviderFailureInput {
        class: Some(if rate_limited {
            OrchestrationV2ProviderFailureClass::UsageLimit
        } else {
            OrchestrationV2ProviderFailureClass::ProviderError
        }),
        message: Some(js_trim(&message)),
        code: Some(&status),
        retryable: Some(retryable),
        reset_at: reset_at.as_deref(),
        ..ProviderFailureInput::default()
    });
    let resume_with = if transient_not_found {
        Some("continue".to_string())
    } else {
        None
    };
    Some(reusable(failure, resume_with))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    const NOW: i64 = 1_794_182_400_000;

    const FALLBACK: &str = r#"{"class":"provider_error","message":"Antigravity stopped this turn because of an error.","code":null,"retryable":null}"#;
    const INVALID_SIGNATURE: &str = r#"{"class":"provider_error","message":"Antigravity's saved conversation can no longer be sent to the model. The next message starts a fresh Antigravity session with this thread's context.","code":"INVALID_THINKING_SIGNATURE","retryable":true}"#;
    const QUOTA_PERIOD: &str = r#"{"class":"usage_limit","message":"You have reached your Antigravity quota for this period.","code":"QUOTA_EXHAUSTED","retryable":true}"#;

    fn err(text: &str) -> LastStep {
        LastStep {
            step_type: ERROR_STEP_TYPE,
            payload: Some(text.as_bytes().to_vec()),
            reached_model: false,
        }
    }

    fn err_reached(text: &str) -> LastStep {
        LastStep {
            step_type: ERROR_STEP_TYPE,
            payload: Some(text.as_bytes().to_vec()),
            reached_model: true,
        }
    }

    fn disposition(result: &AntigravityTurnFailure) -> &'static str {
        match result.thread_disposition {
            ThreadDisposition::Reusable => {
                if result.resume_with.as_deref() == Some("continue") {
                    "R+c"
                } else {
                    "R"
                }
            }
            ThreadDisposition::Broken => "B",
        }
    }

    fn check(
        stop_reason: &str,
        step: Option<&LastStep>,
        now_ms: Option<i64>,
        expected_json: &str,
        expected_disposition: &str,
    ) {
        let result = turn_failure(stop_reason, step, now_ms).expect("expected a failure");
        assert_eq!(
            serde_json::to_string(&result.failure).unwrap(),
            expected_json
        );
        assert_eq!(disposition(&result), expected_disposition);
        if expected_disposition != "R+c" {
            assert_eq!(result.resume_with, None);
        } else {
            assert_eq!(result.resume_with.as_deref(), Some("continue"));
        }
    }

    #[test]
    fn turn_failure_table() {
        assert!(turn_failure("end_turn", None, Some(NOW)).is_none());
        check("refusal", None, Some(NOW), QUOTA_PERIOD, "R");
        assert!(
            turn_failure(
                "end_turn",
                Some(&LastStep {
                    step_type: PLANNER_RESPONSE_STEP_TYPE,
                    payload: Some(b"x".to_vec()),
                    reached_model: false,
                }),
                Some(NOW),
            )
            .is_none()
        );
        check(
            "end_turn",
            Some(&err(
                "Error 429, Message: Quota exhausted for test model., Status: RESOURCE_EXHAUSTED, Details: [map[@type:type.googleapis.com/google.rpc.RetryInfo retryDelay:42s] map[@type:type.googleapis.com/google.rpc.ErrorInfo domain:googleapis.com metadata:map[quotaResetDelay:3600s quotaResetTimeStamp:soon] reason:QUOTA_EXHAUSTED]]",
            )),
            Some(NOW),
            r#"{"class":"usage_limit","message":"You have reached your Antigravity quota for this period.","code":"RESOURCE_EXHAUSTED","retryable":true,"resetAt":"2026-11-09T01:00:00.000Z"}"#,
            "R",
        );
        check(
            "end_turn",
            Some(&err(
                "Error 429, Message: Resource has been exhausted (e.g. check quota)., Status: RESOURCE_EXHAUSTED, Details: [map[@type:type.googleapis.com/google.rpc.ErrorInfo domain:cloudcode-pa.googleapis.com reason:RATE_LIMIT_EXCEEDED] map[@type:type.googleapis.com/google.rpc.RetryInfo retryDelay:42s]]",
            )),
            Some(NOW),
            r#"{"class":"usage_limit","message":"Resource has been exhausted (e.g. check quota).","code":"RESOURCE_EXHAUSTED","retryable":true,"resetAt":"2026-11-09T00:00:42.000Z"}"#,
            "R",
        );
        check(
            "end_turn",
            Some(&err(
                "Error 429, Message: Quota exhausted for test model., Status: RESOURCE_EXHAUSTED, Details: [map[@type:type.googleapis.com/google.rpc.ErrorInfo domain:googleapis.com metadata:map[quotaResetDelay:3600s quotaResetTimeStamp:2026-11-09T01:05:00Z] reason:QUOTA_EXHAUSTED]]",
            )),
            Some(NOW),
            r#"{"class":"usage_limit","message":"You have reached your Antigravity quota for this period.","code":"RESOURCE_EXHAUSTED","retryable":true,"resetAt":"2026-11-09T01:05:00.000Z"}"#,
            "R",
        );
        check(
            "end_turn",
            Some(&err(
                "Error 400, Message: Request contains an invalid argument., Status: INVALID_ARGUMENT, Details: []",
            )),
            Some(NOW),
            r#"{"class":"provider_error","message":"Request contains an invalid argument.","code":"INVALID_ARGUMENT","retryable":false}"#,
            "R",
        );
        check(
            "end_turn",
            Some(&err(
                "Error 502, Message: Bad Gateway: Failed to connect to backend API, Status: 502 Bad Gateway, Details: []",
            )),
            Some(NOW),
            r#"{"class":"provider_error","message":"Bad Gateway: Failed to connect to backend API","code":"502 Bad Gateway","retryable":true}"#,
            "R",
        );
        check(
            "end_turn",
            Some(&err(
                r#"Error 400, Message: {"type":"error","error":{"type":"invalid_request_error","message":"messages.1.content.0.thinking.signature: Field required"},"request_id":"req_vrtx_test"}, Status: INVALID_ARGUMENT, Details: []"#,
            )),
            Some(NOW),
            INVALID_SIGNATURE,
            "B",
        );
        check(
            "end_turn",
            Some(&err(
                r#"Error 400, Message: {"type":"error","error":{"type":"invalid_request_error","message":"messages.3.content.0: Invalid `signature` in `thinking` block"}}, Status: INVALID_ARGUMENT, Details: []"#,
            )),
            Some(NOW),
            INVALID_SIGNATURE,
            "B",
        );
        check(
            "end_turn",
            Some(&err(
                "Error 404, Message: Requested entity was not found., Status: NOT_FOUND, Details: []",
            )),
            Some(NOW),
            r#"{"class":"provider_error","message":"Requested entity was not found.","code":"NOT_FOUND","retryable":false}"#,
            "R",
        );
        let not_found_reached = r#"{"class":"provider_error","message":"Requested entity was not found.","code":"NOT_FOUND","retryable":true}"#;
        check(
            "end_turn",
            Some(&err_reached(
                "Error 404, Message: Requested entity was not found., Status: NOT_FOUND, Details: []",
            )),
            Some(NOW),
            not_found_reached,
            "R+c",
        );
        check(
            "end_turn",
            Some(&err_reached(
                "NOT_FOUND (code 404): Requested entity was not found.\u{1a}\u{80}\u{1}HTTP 404 Not Found\n\n{\"error\":{\"code\":404}}",
            )),
            Some(NOW),
            not_found_reached,
            "R+c",
        );
        check(
            "end_turn",
            Some(&err(
                "RESOURCE_EXHAUSTED (code 429): Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 4m42s.",
            )),
            Some(NOW),
            r#"{"class":"usage_limit","message":"Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 4m42s.","code":"RESOURCE_EXHAUSTED","retryable":true,"resetAt":"2026-11-09T00:04:42.000Z"}"#,
            "R",
        );
        check(
            "end_turn",
            Some(&err(
                "RESOURCE_EXHAUSTED (code 429): Individual quota reached. Resets in 4m42s.",
            )),
            None,
            r#"{"class":"usage_limit","message":"Individual quota reached. Resets in 4m42s.","code":"RESOURCE_EXHAUSTED","retryable":true}"#,
            "R",
        );
        check(
            "end_turn",
            Some(&err("panic: something broke\ngoroutine 1")),
            Some(NOW),
            FALLBACK,
            "R",
        );
        check("end_turn", Some(&err("")), Some(NOW), FALLBACK, "R");
        check(
            "refusal",
            Some(&err(
                "Error 500, Message: oops, Status: INTERNAL, Details: []",
            )),
            Some(NOW),
            r#"{"class":"usage_limit","message":"You have reached your Antigravity quota for this period.","code":"INTERNAL","retryable":true}"#,
            "R",
        );
        check(
            "end_turn",
            Some(&err("xRESOURCE_EXHAUSTED (code 429): msg")),
            Some(NOW),
            r#"{"class":"usage_limit","message":"msg","code":"RESOURCE_EXHAUSTED","retryable":true}"#,
            "R",
        );
        check(
            "end_turn",
            Some(&err(
                "Error 503, Message: first, Status: UNAVAILABLE, then Error 429, Message: second, Status: RESOURCE_EXHAUSTED",
            )),
            Some(NOW),
            r#"{"class":"provider_error","message":"first","code":"UNAVAILABLE","retryable":true}"#,
            "R",
        );
        check(
            "end_turn",
            Some(&err(
                "Error 429, Message: slow down, Status: RESOURCE_EXHAUSTED, Details: [retryDelay:1.5s]",
            )),
            Some(NOW),
            r#"{"class":"usage_limit","message":"slow down","code":"RESOURCE_EXHAUSTED","retryable":true,"resetAt":"2026-11-09T00:00:01.500Z"}"#,
            "R",
        );
        check(
            "end_turn",
            Some(&err(
                "Error 429, Message: slow, Status: RESOURCE_EXHAUSTED quotaResetDelay:1h2m3.5s]",
            )),
            Some(NOW),
            r#"{"class":"usage_limit","message":"slow","code":"RESOURCE_EXHAUSTED","retryable":true,"resetAt":"2026-11-09T01:02:03.500Z"}"#,
            "R",
        );
        check(
            "end_turn",
            Some(&err(
                "Error 429, Message: slow, Status: RESOURCE_EXHAUSTED quotaResetDelay:250ms quotaResetTimeStamp:2026-11-09T02:00:00+01:00]",
            )),
            Some(NOW),
            r#"{"class":"usage_limit","message":"slow","code":"RESOURCE_EXHAUSTED","retryable":true,"resetAt":"2026-11-09T01:00:00.000Z"}"#,
            "R",
        );
        check(
            "end_turn",
            Some(&err(
                "Error 429, Message: slow, Status: RESOURCE_EXHAUSTED retryDelay:500\u{00b5}s ",
            )),
            Some(NOW),
            r#"{"class":"usage_limit","message":"slow","code":"RESOURCE_EXHAUSTED","retryable":true,"resetAt":"2026-11-09T00:00:00.000Z"}"#,
            "R",
        );
        check(
            "end_turn",
            Some(&err(
                "Error 429, Message: slow, Status: RESOURCE_EXHAUSTED retryDelay:42sx",
            )),
            Some(NOW),
            r#"{"class":"usage_limit","message":"slow","code":"RESOURCE_EXHAUSTED","retryable":true}"#,
            "R",
        );
        check(
            "end_turn",
            Some(&err("RESOURCE_EXHAUSTED (code 429): Resets in 4m42s.5")),
            Some(NOW),
            r#"{"class":"usage_limit","message":"Resets in 4m42s.5","code":"RESOURCE_EXHAUSTED","retryable":true}"#,
            "R",
        );
        check(
            "end_turn",
            Some(&err("RESOURCE_EXHAUSTED (code 429): Resets in 3s, ok")),
            Some(NOW),
            r#"{"class":"usage_limit","message":"Resets in 3s, ok","code":"RESOURCE_EXHAUSTED","retryable":true,"resetAt":"2026-11-09T00:00:03.000Z"}"#,
            "R",
        );
        check(
            "end_turn",
            Some(&err(
                "Error 429, Message: multi\nline, Status: RESOURCE_EXHAUSTED",
            )),
            Some(NOW),
            r#"{"class":"usage_limit","message":"multi\nline","code":"RESOURCE_EXHAUSTED","retryable":true}"#,
            "R",
        );
        check(
            "end_turn",
            Some(&err("Error 429, Message: a, Status: , Status: X")),
            Some(NOW),
            FALLBACK,
            "R",
        );
        check(
            "end_turn",
            Some(&err("RESOURCE_EXHAUSTED (code 429): tab\there\u{7}bell")),
            Some(NOW),
            r#"{"class":"usage_limit","message":"tab","code":"RESOURCE_EXHAUSTED","retryable":true}"#,
            "R",
        );
        check(
            "end_turn",
            Some(&err("reason:QUOTA_EXHAUSTED")),
            Some(NOW),
            QUOTA_PERIOD,
            "R",
        );
        check(
            "end_turn",
            Some(&err("reason:QUOTA_EXHAUSTEDX")),
            Some(NOW),
            FALLBACK,
            "R",
        );
        check(
            "end_turn",
            Some(&err(
                "messages.12.content.3.thinking.signature: Field required",
            )),
            Some(NOW),
            INVALID_SIGNATURE,
            "B",
        );
        check(
            "end_turn",
            Some(&err(
                "Xmessages.1.content.0: Invalid `signature` in `thinking` block",
            )),
            Some(NOW),
            FALLBACK,
            "R",
        );
    }

    #[test]
    fn reset_at_from_table() {
        for (text, expected) in [
            (
                "quotaResetTimeStamp:2026-11-09T01:05:00Z]",
                Some("2026-11-09T01:05:00Z"),
            ),
            ("quotaResetTimeStamp:June 22, 2026", None),
            (
                "quotaResetTimeStamp:2026-11-09 retryDelay:5s ",
                Some("2026-11-09"),
            ),
            (
                "xquotaResetTimeStamp:2026-11-09T01:05:00Z retryDelay:5s ",
                Some("2026-11-09T00:00:05.000Z"),
            ),
            ("quotaResetDelay:5ms ", Some("2026-11-09T00:00:00.005Z")),
            ("quotaResetDelay:1.25m]", Some("2026-11-09T00:01:15.000Z")),
            ("retryDelay:100ns ", Some("2026-11-09T00:00:00.000Z")),
            ("retryDelay:1000000ns ", Some("2026-11-09T00:00:00.001Z")),
            ("retryDelay:2\u{03bc}s ", Some("2026-11-09T00:00:00.000Z")),
            ("Resets in 2h.", Some("2026-11-09T02:00:00.000Z")),
            ("Resets in 2h5", None),
            ("Resets in 1.5h", Some("2026-11-09T01:30:00.000Z")),
            ("retryDelay:0s ", None),
            ("quotaResetDelay:5s", None),
            ("retryDelay:5s\n", Some("2026-11-09T00:00:05.000Z")),
            ("quotaResetDelay:1m5ms]", Some("2026-11-09T00:01:00.005Z")),
            ("Resets in 7ms.", Some("2026-11-09T00:00:00.007Z")),
        ] {
            assert_eq!(
                reset_at_from(text, Some(NOW)).as_deref(),
                expected,
                "{text}"
            );
        }
        assert_eq!(reset_at_from("retryDelay:5s ", None), None);
        assert_eq!(
            reset_at_from("quotaResetTimeStamp:2026-11-09T01:05:00Z ", None).as_deref(),
            Some("2026-11-09T01:05:00Z")
        );
    }

    #[test]
    fn long_multipart_duration_and_unrepresentable_delays() {
        let duration = "1s".repeat(8_000);
        let text = format!("retryDelay:{duration} ");
        assert!(text.len() <= MAX_ERROR_PAYLOAD_BYTES);
        assert_eq!(
            reset_at_from(&text, Some(NOW)).as_deref(),
            Some("2026-11-09T02:13:20.000Z")
        );
        for delay in [
            "retryDelay:3000000000000h ".to_string(),
            format!("retryDelay:{}h ", "9".repeat(400)),
        ] {
            assert_eq!(reset_at_from(&delay, Some(NOW)), None, "{delay}");
        }
        assert_eq!(reset_at_from("retryDelay:1s ", Some(i64::MAX)), None);
    }

    #[test]
    fn javascript_date_range_bounds() {
        assert_eq!(
            reset_at_from("retryDelay:8640000000000000ms ", Some(0)).as_deref(),
            Some("+275760-09-13T00:00:00.000Z")
        );
        assert_eq!(
            reset_at_from("retryDelay:8640000000000001ms ", Some(0)),
            None
        );
        assert_eq!(
            reset_at_from("retryDelay:1ms ", Some(-8_640_000_000_000_001)).as_deref(),
            Some("-271821-04-20T00:00:00.000Z")
        );
        assert_eq!(
            reset_at_from("retryDelay:1ms ", Some(-8_640_000_000_000_002)),
            None
        );
    }

    #[test]
    fn native_session_id() {
        assert!(is_native_session_id("abc-123_X"));
        assert!(!is_native_session_id("a.b"));
        assert!(!is_native_session_id(""));
        assert!(!is_native_session_id("\u{00fc}"));
    }
}

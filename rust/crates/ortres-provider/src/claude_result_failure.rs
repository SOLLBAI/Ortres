use serde_json::Value;

use crate::adapter_event::{OrchestrationV2ProviderFailure, OrchestrationV2ProviderFailureClass};
use crate::claude_result::{is_overloaded_result, result_user_facing_error, terminal_result_error};
use crate::provider_failure_text::{ProviderFailureInput, make_provider_failure};

const RATE_LIMIT_MESSAGE: &str = "Claude API rate limit reached. Try again later.";
const CREDITS_REQUIRED_MESSAGE: &str = "Claude requires usage credits for the 1M context window. Turn on usage credits or switch to the 200K context window and start a new thread.";
const CREDITS_MODEL_MESSAGE: &str = "Claude requires usage credits for this model. Turn on usage credits or switch to another model and start a new thread.";
const OVERLOADED_MESSAGE: &str = "Claude API is overloaded (529). Try again shortly.";
const RESET_AFTER_PREFIX: &str = "(reset after ";
const CLIPROXY_PREFIX: &str = "API Error: Request rejected (429) \u{b7} All credentials for model ";
const GATEWAY_PREFIX: &str = "API Error: 503 [";
const GATEWAY_SUFFIX: &str =
    "] [429]: {\"type\":\"error\",\"error\":{\"type\":\"rate_limit_error\",";

/// `Date.prototype.toISOString` for a whole number of milliseconds since 1970 (UTC),
/// e.g. `"2026-06-22T12:00:00.000Z"`; years above 9999 are written `+YYYYYY` (six digits).
pub fn iso_from_epoch_ms(ms: i64) -> String {
    let days = ms.div_euclid(86_400_000);
    let time_ms = ms.rem_euclid(86_400_000);
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(month <= 2);
    let year_text = if (0..=9999).contains(&year) {
        format!("{year:04}")
    } else {
        let sign = if year < 0 { '-' } else { '+' };
        format!("{sign}{:06}", year.unsigned_abs())
    };
    let hour = time_ms / 3_600_000;
    let minute = (time_ms % 3_600_000) / 60_000;
    let second = (time_ms % 60_000) / 1000;
    let millis = time_ms % 1000;
    format!("{year_text}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

/// `resets_at` is the raw JSON value (seconds since 1970).
pub fn claude_usage_limit_reset_at(resets_at: &Value) -> Option<String> {
    let seconds = resets_at.as_f64()?;
    let ms = seconds * 1000.0;
    if !ms.is_finite() || ms <= 0.0 || ms >= 8.64e15 {
        return None;
    }
    // JS `Date` truncates fractional milliseconds; the range was checked above.
    Some(iso_from_epoch_ms(ms.trunc() as i64))
}

fn string_field<'a>(message: &'a Value, key: &str) -> Option<&'a str> {
    message.get(key).and_then(Value::as_str)
}

fn reason(message: &Value) -> Option<&str> {
    string_field(message, "terminal_reason")
}

fn is_success(message: &Value) -> bool {
    string_field(message, "subtype") == Some("success")
}

fn is_error_true(message: &Value) -> bool {
    message.get("is_error") == Some(&Value::Bool(true))
}

fn api_error_status(message: &Value) -> Option<f64> {
    message.get("api_error_status").and_then(Value::as_f64)
}

fn js_is_space(c: char) -> bool {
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

fn js_trim(text: &str) -> &str {
    text.trim_matches(js_is_space)
}

fn truncate_utf16(text: &str, max_units: usize) -> String {
    let mut out = String::new();
    let mut units = 0usize;
    for c in text.chars() {
        let width = c.len_utf16();
        if units + width > max_units {
            break;
        }
        out.push(c);
        units += width;
    }
    out
}

fn js_array_join_part(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => number.to_string(),
        Value::Array(_) | Value::Object(_) => "[object Object]".to_owned(),
    }
}

fn errors_joined(message: &Value) -> String {
    let errors = message
        .get("errors")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    errors
        .iter()
        .map(js_array_join_part)
        .collect::<Vec<_>>()
        .join("\n")
}

fn js_number_text(value: f64) -> String {
    if value.is_nan() {
        return "NaN".to_owned();
    }
    if value == 0.0 {
        return "0".to_owned();
    }
    if value.is_infinite() {
        return if value < 0.0 {
            "-Infinity".to_owned()
        } else {
            "Infinity".to_owned()
        };
    }
    if value < 0.0 {
        return format!("-{}", js_number_text(-value));
    }
    let (digits, n) = shortest_decimal(value);
    format_js_number(&digits, n)
}

const DECIMAL_BASE: u64 = 1_000_000_000;

struct DecimalInt {
    limbs: Vec<u32>,
}

impl DecimalInt {
    fn from_u64(value: u64) -> Self {
        let mut limbs = Vec::new();
        let mut rest = value;
        while rest > 0 {
            limbs.push((rest % DECIMAL_BASE) as u32);
            rest /= DECIMAL_BASE;
        }
        if limbs.is_empty() {
            limbs.push(0);
        }
        Self { limbs }
    }

    fn multiply_small(&mut self, factor: u32) {
        let mut carry = 0u64;
        for limb in &mut self.limbs {
            let product = u64::from(*limb) * u64::from(factor) + carry;
            *limb = (product % DECIMAL_BASE) as u32;
            carry = product / DECIMAL_BASE;
        }
        while carry > 0 {
            self.limbs.push((carry % DECIMAL_BASE) as u32);
            carry /= DECIMAL_BASE;
        }
    }

    fn to_decimal_string(&self) -> String {
        let mut text = String::new();
        if let Some((highest, rest)) = self.limbs.split_last() {
            text.push_str(&highest.to_string());
            for limb in rest.iter().rev() {
                text.push_str(&format!("{limb:09}"));
            }
        }
        text
    }
}

fn round_trips(digits: &str, n: i32, k: usize, bits: u64) -> bool {
    format!("{digits}e{}", n - k as i32)
        .parse::<f64>()
        .is_ok_and(|parsed| parsed.to_bits() == bits)
}

fn next_digits(floor: &[u8], k: usize) -> (Vec<u8>, i32) {
    let mut digits = floor.to_vec();
    let mut carry = true;
    for byte in digits.iter_mut().rev() {
        if !carry {
            break;
        }
        if *byte == b'9' {
            *byte = b'0';
        } else {
            *byte += 1;
            carry = false;
        }
    }
    if carry {
        digits.clear();
        digits.push(b'1');
        digits.resize(k, b'0');
        (digits, 1)
    } else {
        (digits, 0)
    }
}

/// ECMAScript `Number::toString` digits: the shortest decimal that parses back to `value`,
/// choosing the closest one and ties with an even last digit.
fn shortest_decimal(value: f64) -> (String, i32) {
    let bits = value.to_bits();
    let exponent_bits = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & ((1u64 << 52) - 1);
    let (mantissa, exponent) = if exponent_bits == 0 {
        (fraction, -1074)
    } else {
        ((1u64 << 52) | fraction, exponent_bits - 1075)
    };
    let mut integer = DecimalInt::from_u64(mantissa);
    let scale = if exponent >= 0 {
        for _ in 0..exponent {
            integer.multiply_small(2);
        }
        0
    } else {
        for _ in 0..(-exponent) {
            integer.multiply_small(5);
        }
        -exponent
    };
    let exact = integer.to_decimal_string();
    let base_n = exact.len() as i32 - scale;
    let bytes = exact.as_bytes();
    for k in 1..=17usize {
        let mut floor: Vec<u8> = bytes.iter().take(k).copied().collect();
        while floor.len() < k {
            floor.push(b'0');
        }
        let floor_text = String::from_utf8(floor.clone()).unwrap_or_default();
        let floor_ok = round_trips(&floor_text, base_n, k, bits);
        let (ceil, carry) = next_digits(&floor, k);
        let ceil_text = String::from_utf8(ceil).unwrap_or_default();
        let ceil_n = base_n + carry;
        let ceil_ok = round_trips(&ceil_text, ceil_n, k, bits);
        if !floor_ok && !ceil_ok {
            continue;
        }
        if !ceil_ok {
            return (floor_text, base_n);
        }
        if !floor_ok {
            return (ceil_text, ceil_n);
        }
        let more_digits = bytes
            .get(k + 1..)
            .is_some_and(|rest| rest.iter().any(|&byte| byte != b'0'));
        let prefer_ceil = match bytes.get(k).copied() {
            Some(b'6'..=b'9') => true,
            Some(b'5') => more_digits || floor.last().is_some_and(|&last| (last - b'0') % 2 == 1),
            _ => false,
        };
        return if prefer_ceil {
            (ceil_text, ceil_n)
        } else {
            (floor_text, base_n)
        };
    }
    (exact, base_n)
}

fn format_js_number(digits: &str, n: i32) -> String {
    let k = digits.len() as i32;
    if k <= n && n <= 21 {
        let zeros = "0".repeat((n - k) as usize);
        format!("{digits}{zeros}")
    } else if 0 < n && n <= 21 {
        let (head, tail) = digits.split_at(n as usize);
        format!("{head}.{tail}")
    } else if -6 < n && n <= 0 {
        let zeros = "0".repeat((-n) as usize);
        format!("0.{zeros}{digits}")
    } else {
        let exp_text = if n > 0 {
            format!("+{}", n - 1)
        } else {
            format!("{}", n - 1)
        };
        if k == 1 {
            format!("{digits}e{exp_text}")
        } else {
            let (head, tail) = digits.split_at(1);
            format!("{head}.{tail}e{exp_text}")
        }
    }
}

fn js_trunc_text(value: f64) -> String {
    let truncated = value.trunc();
    if truncated == 0.0 {
        "0".to_owned()
    } else {
        js_number_text(truncated)
    }
}

type ResetAfter = (Option<f64>, Option<f64>, Option<f64>);

fn take_group(text: &str, start: usize, letter: u8, trailing_space: bool) -> (Option<f64>, usize) {
    let bytes = text.as_bytes();
    let mut end = start;
    while bytes.get(end).is_some_and(u8::is_ascii_digit) {
        end += 1;
    }
    if end == start || bytes.get(end) != Some(&letter) {
        return (None, start);
    }
    let value = text
        .get(start..end)
        .and_then(|digits| digits.parse::<f64>().ok());
    let mut next = end + 1;
    if trailing_space && bytes.get(next) == Some(&b' ') {
        next += 1;
    }
    (value, next)
}

fn parse_reset_after(text: &str, start: usize) -> Option<(ResetAfter, usize)> {
    let rest = text.get(start..)?;
    if !rest.starts_with(RESET_AFTER_PREFIX) {
        return None;
    }
    let mut at = start + RESET_AFTER_PREFIX.len();
    let (hours, after_hours) = take_group(text, at, b'h', true);
    at = after_hours;
    let (minutes, after_minutes) = take_group(text, at, b'm', true);
    at = after_minutes;
    let (seconds, after_seconds) = take_group(text, at, b's', false);
    at = after_seconds;
    if text.as_bytes().get(at) != Some(&b')') {
        return None;
    }
    Some(((hours, minutes, seconds), at + 1))
}

fn parse_gateway_503(result: &str) -> Option<ResetAfter> {
    let rest = result.strip_prefix(GATEWAY_PREFIX)?;
    let bytes = rest.as_bytes();
    let mut end = 0usize;
    while end < bytes.len() {
        let byte = bytes[end];
        if byte == b']' || byte == b'\r' || byte == b'\n' {
            break;
        }
        end += 1;
    }
    if end == 0 || bytes.get(end) != Some(&b']') {
        return None;
    }
    let after_prefix = rest.get(end..)?.strip_prefix(GATEWAY_SUFFIX)?;
    let line = after_prefix.split(['\r', '\n']).next().unwrap_or_default();
    let positions = line
        .match_indices("} (reset after ")
        .map(|(pos, _)| pos)
        .collect::<Vec<_>>();
    for pos in positions.into_iter().rev() {
        if let Some((groups, _)) = parse_reset_after(line, pos + 2) {
            return Some(groups);
        }
    }
    None
}

fn take_model(rest: &str) -> Option<&str> {
    let mut end = rest.len();
    for (index, c) in rest.char_indices() {
        if js_is_space(c) || c == '(' || c == ')' {
            end = index;
            break;
        }
    }
    if end == 0 { None } else { rest.get(end..) }
}

fn parse_cliproxy_a(result: &str) -> Option<ResetAfter> {
    let after_model = take_model(result.strip_prefix(CLIPROXY_PREFIX)?)?;
    let clause = after_model.strip_prefix(" are cooling down ")?;
    parse_reset_after(clause, 0).map(|(groups, _)| groups)
}

fn parse_cliproxy_b(result: &str) -> Option<ResetAfter> {
    let after_model = take_model(result.strip_prefix(CLIPROXY_PREFIX)?)?;
    let rest = after_model.strip_prefix(" are cooling down (last error: ")?;
    let positions = rest
        .match_indices(") (reset after ")
        .map(|(pos, _)| pos)
        .collect::<Vec<_>>();
    for pos in positions.into_iter().rev() {
        if let Some((groups, end)) = parse_reset_after(rest, pos + 2)
            && end == rest.len()
        {
            return Some(groups);
        }
    }
    None
}

fn parse_plain(result: &str) -> Option<ResetAfter> {
    for (pos, _) in result.match_indices(RESET_AFTER_PREFIX) {
        if let Some((groups, _)) = parse_reset_after(result, pos) {
            return Some(groups);
        }
    }
    None
}

fn gateway_cooldown_reset_at(groups: Option<ResetAfter>, received_at_ms: i64) -> Option<String> {
    let (hours, minutes, seconds) = groups?;
    let total =
        hours.unwrap_or(0.0) * 3600.0 + minutes.unwrap_or(0.0) * 60.0 + seconds.unwrap_or(0.0);
    let reset = received_at_ms as f64 + total * 1000.0;
    if total > 0.0 && reset < 8.64e15 {
        // JS Date truncates fractional milliseconds; the range was checked above.
        Some(iso_from_epoch_ms(reset.trunc() as i64))
    } else {
        None
    }
}

fn strip_prefix_ignore_ascii_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| text.get(prefix.len()..))
        .flatten()
}

fn starts_with_credits_phrase(text: &str, phrase: &str) -> bool {
    let Some(rest) = strip_prefix_ignore_ascii_case(text, phrase) else {
        return false;
    };
    rest.chars()
        .next()
        .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'))
}

fn is_credits_required_text(text: &str) -> bool {
    let trimmed = js_trim(text);
    let without_api_error =
        strip_prefix_ignore_ascii_case(trimmed, "API Error:").map_or(trimmed, js_trim);
    let without_rejection =
        strip_prefix_ignore_ascii_case(without_api_error, "Request rejected (429) \u{b7} ")
            .map_or(without_api_error, js_trim);
    starts_with_credits_phrase(without_api_error, "Usage credits required for 1M context")
        || starts_with_credits_phrase(
            without_rejection,
            "Usage credits are required for long context requests",
        )
}

/// Claude Code reports a prompt that needs usage credits as an API 429. Waiting does not grant
/// them: the user must turn them on or use a smaller context window.
fn credits_required_message(message: &Value) -> Option<&'static str> {
    if is_success(message) {
        if !is_error_true(message) {
            return None;
        }
        let result = string_field(message, "result").unwrap_or("");
        if is_credits_required_text(result) {
            Some(CREDITS_REQUIRED_MESSAGE)
        } else {
            (string_field(message, "api_error") == Some("model_requires_usage_credits"))
                .then_some(CREDITS_MODEL_MESSAGE)
        }
    } else {
        message
            .get("errors")
            .and_then(Value::as_array)
            .and_then(|errors| {
                errors
                    .iter()
                    .filter_map(Value::as_str)
                    .find(|error| is_credits_required_text(error))
            })
            .map(|_| CREDITS_REQUIRED_MESSAGE)
    }
}

pub fn is_claude_credits_required_result(message: &Value) -> bool {
    credits_required_message(message).is_some()
}

/// `received_at_ms`: when the message arrived, milliseconds since 1970.
pub fn provider_failure_from_result(
    message: &Value,
    received_at_ms: i64,
    failure_hint: Option<&str>,
    usage_limited: bool,
) -> Option<OrchestrationV2ProviderFailure> {
    let success = is_success(message);
    let result = string_field(message, "result").unwrap_or("");
    let terminal_reason = reason(message);
    let status = api_error_status(message);
    let credits_message = credits_required_message(message);
    let credits_required = credits_message.is_some();

    if failure_hint.is_none()
        && success
        && is_error_true(message)
        && terminal_reason == Some("api_error")
        && status == Some(503.0)
        && let Some(reset) = gateway_cooldown_reset_at(parse_gateway_503(result), received_at_ms)
    {
        return Some(make_provider_failure(&ProviderFailureInput {
            message: Some(RATE_LIMIT_MESSAGE),
            code: Some("api_error_429"),
            class: Some(OrchestrationV2ProviderFailureClass::UsageLimit),
            retryable: Some(true),
            reset_at: Some(&reset),
            ..ProviderFailureInput::default()
        }));
    }

    let class = if !credits_required && ((success && status == Some(429.0)) || usage_limited) {
        OrchestrationV2ProviderFailureClass::UsageLimit
    } else {
        OrchestrationV2ProviderFailureClass::ProviderError
    };
    let listed = result_user_facing_error(message);
    let api_message = if success
        && terminal_reason == Some("api_error")
        && js_trim(result).starts_with("API Error:")
    {
        let made = make_provider_failure(&ProviderFailureInput {
            message: Some(result),
            ..ProviderFailureInput::default()
        });
        Some(truncate_utf16(&made.message, 500))
    } else {
        None
    };
    let structured = if let Some(credits_message) = credits_message {
        Some(credits_message.to_owned())
    } else if is_overloaded_result(message) {
        Some(OVERLOADED_MESSAGE.to_owned())
    } else if success && status == Some(429.0) {
        Some(RATE_LIMIT_MESSAGE.to_owned())
    } else {
        terminal_result_error(terminal_reason, failure_hint.or(api_message.as_deref()))
    };
    if !success {
        let code = string_field(message, "subtype");
        let text = if let Some(credits_message) = credits_message {
            credits_message.to_owned()
        } else {
            listed
                .or(structured)
                .unwrap_or_else(|| errors_joined(message))
        };
        return Some(make_provider_failure(&ProviderFailureInput {
            message: Some(&text),
            code,
            class: Some(class),
            ..ProviderFailureInput::default()
        }));
    }
    if !is_error_true(message) && structured.is_none() {
        return None;
    }
    let reset_at = if !credits_required && status == Some(429.0) && result.starts_with("API Error:")
    {
        let groups = if result.starts_with(CLIPROXY_PREFIX) {
            parse_cliproxy_a(result).or_else(|| parse_cliproxy_b(result))
        } else {
            parse_plain(result)
        };
        gateway_cooldown_reset_at(groups, received_at_ms)
    } else {
        None
    };
    let code = match status {
        None => terminal_reason.unwrap_or("sdk_result_error").to_owned(),
        Some(value) => format!("api_error_{}", js_number_text(value)),
    };
    let retryable = if !credits_required && (status == Some(429.0) || status == Some(529.0)) {
        Some(true)
    } else {
        None
    };
    let text = if let Some(credits_message) = credits_message {
        credits_message.to_owned()
    } else {
        listed
            .or(structured)
            .or_else(|| failure_hint.map(str::to_owned))
            .unwrap_or_else(|| result.to_owned())
    };
    Some(make_provider_failure(&ProviderFailureInput {
        message: Some(&text),
        code: Some(&code),
        class: Some(class),
        retryable,
        reset_at: reset_at.as_deref(),
        ..ProviderFailureInput::default()
    }))
}

pub fn provider_failure_from_api_retry(message: &Value) -> OrchestrationV2ProviderFailure {
    let error = string_field(message, "error").unwrap_or("");
    let status = message.get("error_status").and_then(Value::as_f64);
    let text = format!("Claude API {}.", error.replace('_', " "));
    let code = match status {
        None => error.to_owned(),
        Some(value) => format!("api_error_{}", js_trunc_text(value)),
    };
    let class = if status == Some(429.0) {
        OrchestrationV2ProviderFailureClass::UsageLimit
    } else if status.is_none() {
        OrchestrationV2ProviderFailureClass::TransportError
    } else {
        OrchestrationV2ProviderFailureClass::ProviderError
    };
    make_provider_failure(&ProviderFailureInput {
        message: Some(&text),
        code: Some(&code),
        class: Some(class),
        retryable: Some(true),
        ..ProviderFailureInput::default()
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    const RECEIVED_AT_MS: i64 = 1_782_129_600_000;

    fn merge(base: &mut Value, extra: Value) {
        if let (Some(target), Some(source)) = (base.as_object_mut(), extra.as_object()) {
            for (key, value) in source {
                target.insert(key.clone(), value.clone());
            }
        }
    }

    fn ok(extra: Value) -> Value {
        let mut base = json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "result": "done",
            "num_turns": 1,
        });
        merge(&mut base, extra);
        base
    }

    fn err(extra: Value) -> Value {
        let mut base = json!({
            "type": "result",
            "subtype": "error_during_execution",
            "is_error": true,
            "errors": [],
            "num_turns": 1,
        });
        merge(&mut base, extra);
        base
    }

    fn json_of(failure: Option<OrchestrationV2ProviderFailure>) -> Option<String> {
        failure.map(|failure| serde_json::to_string(&failure).expect("serialize failure"))
    }

    fn check_result(message: Value, hint: Option<&str>, expected: Option<&str>) {
        let actual = json_of(provider_failure_from_result(
            &message,
            RECEIVED_AT_MS,
            hint,
            false,
        ));
        assert_eq!(actual.as_deref(), expected);
    }

    #[test]
    fn result_table_matches_node() {
        check_result(ok(json!({})), None, None);
        check_result(
            err(json!({"terminal_reason": "aborted_streaming", "errors": ["boom"]})),
            None,
            Some(
                r#"{"class":"provider_error","message":"boom","code":"error_during_execution","retryable":null}"#,
            ),
        );
        check_result(
            ok(json!({"api_error_status": 529})),
            None,
            Some(
                r#"{"class":"provider_error","message":"Claude API is overloaded (529). Try again shortly.","code":"api_error_529","retryable":true}"#,
            ),
        );
        check_result(
            ok(json!({"api_error_status": 429, "is_error": true, "result": "API Error: 429 {}"})),
            None,
            Some(
                r#"{"class":"usage_limit","message":"Claude API rate limit reached. Try again later.","code":"api_error_429","retryable":true}"#,
            ),
        );
        check_result(
            ok(
                json!({"terminal_reason": "api_error", "is_error": true, "result": "API Error: 500 Internal"}),
            ),
            None,
            Some(
                r#"{"class":"provider_error","message":"API Error: 500 Internal","code":"api_error","retryable":null}"#,
            ),
        );
        check_result(
            ok(
                json!({"terminal_reason": "api_error", "is_error": true, "result": "API Error: 500 Internal"}),
            ),
            Some("Hinted failure"),
            Some(
                r#"{"class":"provider_error","message":"Hinted failure","code":"api_error","retryable":null}"#,
            ),
        );
        check_result(
            ok(json!({"terminal_reason": "blocking_limit"})),
            None,
            Some(
                r#"{"class":"provider_error","message":"Claude stopped: the prompt exceeds the model's context window. Run /compact or start a new thread.","code":"blocking_limit","retryable":null}"#,
            ),
        );
        check_result(
            ok(json!({"is_error": true})),
            Some("hint"),
            Some(
                r#"{"class":"provider_error","message":"hint","code":"sdk_result_error","retryable":null}"#,
            ),
        );
        check_result(
            ok(json!({"is_error": true, "result": "weird"})),
            None,
            Some(
                r#"{"class":"provider_error","message":"weird","code":"sdk_result_error","retryable":null}"#,
            ),
        );
        check_result(ok(json!({"terminal_reason": "completed"})), None, None);
        check_result(
            err(json!({"errors": ["x", "Cancelled"]})),
            None,
            Some(
                r#"{"class":"provider_error","message":"x","code":"error_during_execution","retryable":null}"#,
            ),
        );
        check_result(
            err(json!({"errors": ["[ede_diagnostic] internal"], "subtype": "error_max_turns"})),
            None,
            Some(
                r#"{"class":"provider_error","message":"[ede_diagnostic] internal","code":"error_max_turns","retryable":null}"#,
            ),
        );
        check_result(
            err(json!({"errors": [], "terminal_reason": "budget_exhausted"})),
            None,
            Some(
                r#"{"class":"provider_error","message":"Claude stopped: the turn's token budget was exhausted.","code":"error_during_execution","retryable":null}"#,
            ),
        );
        check_result(
            ok(
                json!({"terminal_reason": "model_error", "is_error": true, "result": "API Error: 400 bad"}),
            ),
            None,
            Some(
                r#"{"class":"provider_error","message":"Claude stopped: the model returned an error.","code":"model_error","retryable":null}"#,
            ),
        );
    }

    #[test]
    fn usage_limited_flag_forces_usage_limit_class() {
        let first = json_of(provider_failure_from_result(
            &ok(json!({"api_error_status": 429, "is_error": true, "result": "limit"})),
            RECEIVED_AT_MS,
            None,
            true,
        ));
        assert_eq!(
            first.as_deref(),
            Some(
                r#"{"class":"usage_limit","message":"Claude API rate limit reached. Try again later.","code":"api_error_429","retryable":true}"#
            )
        );
        let second = json_of(provider_failure_from_result(
            &err(json!({"errors": ["usage"]})),
            RECEIVED_AT_MS,
            None,
            true,
        ));
        assert_eq!(
            second.as_deref(),
            Some(
                r#"{"class":"usage_limit","message":"usage","code":"error_during_execution","retryable":null}"#
            )
        );
    }

    #[test]
    fn credits_required_is_a_provider_error_without_a_reset() {
        let wordings = [
            "API Error: Usage credits required for 1M context \u{b7} turn on usage credits at https://claude.ai/settings/usage?from=cc_cli_limit_message (they take effect in a new session)",
            "API Error: Request rejected (429) \u{b7} Usage credits are required for long context requests. (retry after 2s)",
        ];
        for wording in wordings {
            let message = ok(json!({
                "is_error": true,
                "api_error_status": 429,
                "terminal_reason": "api_error",
                "result": wording,
            }));
            assert!(is_claude_credits_required_result(&message));
            let failure = provider_failure_from_result(&message, RECEIVED_AT_MS, None, true)
                .expect("failure");
            assert_eq!(
                failure.class,
                OrchestrationV2ProviderFailureClass::ProviderError
            );
            assert_eq!(failure.message, CREDITS_REQUIRED_MESSAGE);
            assert_eq!(failure.code.as_deref(), Some("api_error_429"));
            assert_eq!(failure.retryable, None);
            assert_eq!(failure.reset_at, None);
        }
        let model = ok(json!({
            "is_error": true,
            "api_error_status": 429,
            "terminal_reason": "api_error",
            "api_error": "model_requires_usage_credits",
            "result": "Fable 5.2 requires usage credits.",
        }));
        let failure =
            provider_failure_from_result(&model, RECEIVED_AT_MS, None, false).expect("failure");
        assert_eq!(
            failure.class,
            OrchestrationV2ProviderFailureClass::ProviderError
        );
        assert_eq!(failure.message, CREDITS_MODEL_MESSAGE);
        assert_eq!(failure.retryable, None);
        assert_eq!(failure.reset_at, None);
        let plain = ok(json!({
            "is_error": true,
            "api_error_status": 429,
            "terminal_reason": "api_error",
            "result": "API Error: 429 too many requests (reset after 10m)",
        }));
        assert!(!is_claude_credits_required_result(&plain));
    }

    #[test]
    fn gateway_503_with_reset_after() {
        let gateway = "API Error: 503 [gw-1] [429]: {\"type\":\"error\",\"error\":{\"type\":\"rate_limit_error\",\"message\":\"slow\"}} (reset after 1h 2m 3s)";
        let message = ok(json!({
            "terminal_reason": "api_error",
            "is_error": true,
            "api_error_status": 503,
            "result": gateway,
        }));
        check_result(
            message.clone(),
            None,
            Some(
                r#"{"class":"usage_limit","message":"Claude API rate limit reached. Try again later.","code":"api_error_429","retryable":true,"resetAt":"2026-06-22T13:02:03.000Z"}"#,
            ),
        );
        check_result(
            message,
            Some("hint"),
            Some(
                r#"{"class":"provider_error","message":"hint","code":"api_error_503","retryable":null}"#,
            ),
        );
        let without_reset = gateway.replace("(reset after 1h 2m 3s)", "(reset after )");
        check_result(
            ok(json!({
                "terminal_reason": "api_error",
                "is_error": true,
                "api_error_status": 503,
                "result": without_reset,
            })),
            None,
            Some(
                r#"{"class":"provider_error","message":"API Error: 503 [gw-1] [429]: {\"type\":\"error\",\"error\":{\"type\":\"rate_limit_error\",\"message\":\"slow\"}} (reset after )","code":"api_error_503","retryable":null}"#,
            ),
        );
    }

    #[test]
    fn rate_limit_resets_from_result_text() {
        let cases = [
            (
                "API Error: Request rejected (429) \u{b7} All credentials for model claude-x are cooling down (reset after 45s)",
                Some("2026-06-22T12:00:45.000Z"),
            ),
            (
                "API Error: Request rejected (429) \u{b7} All credentials for model claude-x are cooling down (last error: upstream (reset after 9h)) (reset after 2m)",
                Some("2026-06-22T12:02:00.000Z"),
            ),
            (
                "API Error: 429 too many requests (reset after 10m 5s) trailing",
                Some("2026-06-22T12:10:05.000Z"),
            ),
            (
                "API Error: Request rejected (429) \u{b7} All credentials for model claude-x are cooling down (last error: boom)",
                None,
            ),
            ("429 plain (reset after 5s)", None),
        ];
        for (result, reset_at) in cases {
            let actual = json_of(provider_failure_from_result(
                &ok(json!({
                    "is_error": true,
                    "api_error_status": 429,
                    "result": result,
                })),
                RECEIVED_AT_MS,
                None,
                false,
            ));
            let expected = match reset_at {
                Some(reset_at) => format!(
                    r#"{{"class":"usage_limit","message":"Claude API rate limit reached. Try again later.","code":"api_error_429","retryable":true,"resetAt":"{reset_at}"}}"#
                ),
                None => r#"{"class":"usage_limit","message":"Claude API rate limit reached. Try again later.","code":"api_error_429","retryable":true}"#.to_owned(),
            };
            assert_eq!(actual.as_deref(), Some(expected.as_str()));
        }
    }

    #[test]
    fn long_api_error_is_cut_to_500_utf16_units() {
        let result = format!(
            "API Error: {} sk-ant-api03-secretsecretsecretsecret",
            "x".repeat(600)
        );
        let actual = json_of(provider_failure_from_result(
            &ok(json!({
                "terminal_reason": "api_error",
                "is_error": true,
                "result": result,
            })),
            RECEIVED_AT_MS,
            None,
            false,
        ))
        .expect("failure");
        let expected_message = format!("API Error: {}", "x".repeat(489));
        let expected = format!(
            r#"{{"class":"provider_error","message":"{expected_message}","code":"api_error","retryable":null}}"#
        );
        assert_eq!(actual, expected);
    }

    #[test]
    fn api_retry_messages() {
        let first = provider_failure_from_api_retry(&json!({
            "type": "system",
            "subtype": "api_retry",
            "error": "rate_limit",
            "error_status": 429,
        }));
        assert_eq!(
            serde_json::to_string(&first).expect("serialize failure"),
            r#"{"class":"usage_limit","message":"Claude API rate limit.","code":"api_error_429","retryable":true}"#
        );
        let second = provider_failure_from_api_retry(&json!({
            "error": "server_error",
            "error_status": 500.7,
        }));
        assert_eq!(
            serde_json::to_string(&second).expect("serialize failure"),
            r#"{"class":"provider_error","message":"Claude API server error.","code":"api_error_500","retryable":true}"#
        );
        let third = provider_failure_from_api_retry(&json!({
            "error": "connection_error",
            "error_status": null,
        }));
        assert_eq!(
            serde_json::to_string(&third).expect("serialize failure"),
            r#"{"class":"transport_error","message":"Claude API connection error.","code":"connection_error","retryable":true}"#
        );
    }

    #[test]
    fn huge_statuses_format_like_javascript() {
        let result = json_of(provider_failure_from_result(
            &ok(json!({"is_error": true, "api_error_status": 1e21})),
            RECEIVED_AT_MS,
            None,
            false,
        ));
        assert_eq!(
            result.as_deref(),
            Some(
                r#"{"class":"provider_error","message":"done","code":"api_error_1e+21","retryable":null}"#
            )
        );
        let retry = provider_failure_from_api_retry(&json!({
            "error": "server_error",
            "error_status": 1e21,
        }));
        assert_eq!(
            serde_json::to_string(&retry).expect("serialize failure"),
            r#"{"class":"provider_error","message":"Claude API server error.","code":"api_error_1e+21","retryable":true}"#
        );
    }

    #[test]
    fn shortest_decimal_ties_format_like_javascript() {
        let result = json_of(provider_failure_from_result(
            &ok(json!({"is_error": true, "api_error_status": 2f64.powi(-25)})),
            RECEIVED_AT_MS,
            None,
            false,
        ));
        assert_eq!(
            result.as_deref(),
            Some(
                r#"{"class":"provider_error","message":"done","code":"api_error_2.9802322387695312e-8","retryable":null}"#
            )
        );
        let retry = provider_failure_from_api_retry(&json!({
            "error": "server_error",
            "error_status": 2f64.powi(-25),
        }));
        assert_eq!(
            serde_json::to_string(&retry).expect("serialize failure"),
            r#"{"class":"provider_error","message":"Claude API server error.","code":"api_error_0","retryable":true}"#
        );
    }

    #[test]
    fn number_text_matches_javascript() {
        assert_eq!(js_number_text(1e21), "1e+21");
        assert_eq!(js_number_text(1e20), "100000000000000000000");
        assert_eq!(js_number_text(-1e21), "-1e+21");
        assert_eq!(js_number_text(1e-6), "0.000001");
        assert_eq!(js_number_text(1e-7), "1e-7");
        assert_eq!(js_number_text(500.7), "500.7");
        assert_eq!(js_number_text(0.1 + 0.2), "0.30000000000000004");
        assert_eq!(js_number_text(0.0), "0");
        assert_eq!(js_number_text(2f64.powi(-25)), "2.9802322387695312e-8");
        assert_eq!(js_number_text(2f64.powi(-24)), "5.960464477539063e-8");
        assert_eq!(js_number_text(2f64.powi(-30)), "9.313225746154785e-10");
        assert_eq!(js_number_text(2f64.powi(53)), "9007199254740992");
        assert_eq!(js_number_text(2f64.powi(60)), "1152921504606847000");
        assert_eq!(js_number_text(1e23), "1e+23");
        assert_eq!(
            js_number_text(1.2345678901234567e-10),
            "1.2345678901234568e-10"
        );
        assert_eq!(js_number_text(123456789.12345679), "123456789.12345679");
        assert_eq!(js_number_text(5e-324), "5e-324");
        assert_eq!(js_number_text(1e-323), "1e-323");
        assert_eq!(
            js_number_text(1.7976931348623157e308),
            "1.7976931348623157e+308"
        );
    }

    #[test]
    fn usage_limit_reset_at_values() {
        assert_eq!(
            claude_usage_limit_reset_at(&json!(1_782_129_600i64)).as_deref(),
            Some("2026-06-22T12:00:00.000Z")
        );
        assert_eq!(claude_usage_limit_reset_at(&json!(0)), None);
        assert_eq!(claude_usage_limit_reset_at(&json!(-5)), None);
        assert_eq!(claude_usage_limit_reset_at(&json!("1782129600")), None);
        assert_eq!(claude_usage_limit_reset_at(&json!(8.64e12)), None);
        assert_eq!(
            claude_usage_limit_reset_at(&json!(8_639_999_999_999i64)).as_deref(),
            Some("+275760-09-12T23:59:59.000Z")
        );
        assert_eq!(
            claude_usage_limit_reset_at(&json!(1.5)).as_deref(),
            Some("1970-01-01T00:00:01.500Z")
        );
        assert_eq!(
            claude_usage_limit_reset_at(&json!(1.0005)).as_deref(),
            Some("1970-01-01T00:00:01.000Z")
        );
        assert_eq!(
            claude_usage_limit_reset_at(&json!(253_402_300_800i64)).as_deref(),
            Some("+010000-01-01T00:00:00.000Z")
        );
    }
}

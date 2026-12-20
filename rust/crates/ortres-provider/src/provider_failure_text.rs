use serde_json::Value;

use crate::adapter_event::{OrchestrationV2ProviderFailure, OrchestrationV2ProviderFailureClass};
use crate::provider_failure::{MAX_PROVIDER_FAILURE_MESSAGE_LENGTH, curated_cause_messages};

pub const DEFAULT_PROVIDER_FAILURE_MESSAGE: &str = "Provider turn failed.";
pub const REQUEST_TOO_LARGE_MESSAGE: &str = "This thread's request is too large for the provider (HTTP 413), so retrying fails the same way. Start a fresh session with /clear, or continue in a new thread.";

const MAX_PROVIDER_FAILURE_CODE_LENGTH: usize = 128;
const CREDENTIAL_WORDS: [&str; 8] = [
    "token",
    "apikey",
    "api_key",
    "api-key",
    "authorization",
    "credential",
    "password",
    "secret",
];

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

fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_space)
}

fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn is_key_char(c: char) -> bool {
    is_word_char(c) || c == '-'
}

fn char_at(text: &str, index: usize) -> Option<char> {
    text.get(index..).and_then(|rest| rest.chars().next())
}

fn prev_char(text: &str, index: usize) -> Option<char> {
    text.get(..index).and_then(|rest| rest.chars().next_back())
}

fn next_char_is_word(text: &str, index: usize) -> bool {
    char_at(text, index).is_some_and(is_word_char)
}

fn starts_with_ci(text: &str, index: usize, needle: &str) -> bool {
    text.as_bytes()
        .get(index..index.saturating_add(needle.len()))
        .is_some_and(|bytes| bytes.eq_ignore_ascii_case(needle.as_bytes()))
}

fn boundary_before(text: &str, index: usize) -> bool {
    index == 0 || prev_char(text, index).is_some_and(|c| !is_word_char(c))
}

fn skip_js_spaces(text: &str, mut index: usize) -> usize {
    while let Some(c) = char_at(text, index) {
        if !is_js_space(c) {
            break;
        }
        index += c.len_utf8();
    }
    index
}

fn ends_with_credential_word(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    CREDENTIAL_WORDS.iter().any(|word| lower.ends_with(word))
}

fn replace_unsafe_control_characters(value: &str) -> String {
    let mut result = String::with_capacity(value.len());
    for character in value.chars() {
        let code = character as u32;
        if code <= 0x08
            || (0x0b..=0x0c).contains(&code)
            || (0x0e..=0x1f).contains(&code)
            || code == 0x7f
        {
            result.push(' ');
        } else {
            result.push(character);
        }
    }
    result
}

fn has_trailing_punctuation(character: char) -> bool {
    matches!(character, ')' | ',' | '.' | ';' | '!' | '?')
}

fn redact_url(matched: &str) -> String {
    let trailing_start = matched
        .char_indices()
        .rev()
        .take_while(|(_, character)| has_trailing_punctuation(*character))
        .last()
        .map_or(matched.len(), |(index, _)| index);
    let trailing = matched.get(trailing_start..).unwrap_or("");
    let candidate = matched.get(..trailing_start).unwrap_or("");

    let scheme_len = if starts_with_ci(candidate, 0, "https://") {
        8
    } else if starts_with_ci(candidate, 0, "http://") {
        7
    } else {
        return "[REDACTED_URL]".to_string();
    };
    let scheme = if scheme_len == 8 { "https" } else { "http" };
    let Some(rest) = candidate.get(scheme_len..) else {
        return "[REDACTED_URL]".to_string();
    };
    let rest = rest.trim_start_matches(['/', '\\']);

    let authority_end = rest.find(['/', '\\', '?', '#']).unwrap_or(rest.len());
    let mut authority = rest.get(..authority_end).unwrap_or("");
    let after_authority = rest.get(authority_end..).unwrap_or("");
    let path_end = after_authority
        .find(['?', '#'])
        .unwrap_or(after_authority.len());
    let raw_path = after_authority.get(..path_end).unwrap_or("");

    if let Some(at) = authority.rfind('@') {
        authority = authority.get(at + 1..).unwrap_or("");
    }
    let (host_part, port_part) = match authority.find(':') {
        Some(colon) => (
            authority.get(..colon).unwrap_or(""),
            Some(authority.get(colon + 1..).unwrap_or("")),
        ),
        None => (authority, None),
    };

    let mut port: Option<u32> = None;
    if let Some(port_text) = port_part
        && !port_text.is_empty()
    {
        if !port_text.bytes().all(|byte| byte.is_ascii_digit()) {
            return "[REDACTED_URL]".to_string();
        }
        let mut value: u32 = 0;
        for byte in port_text.bytes() {
            let Some(next) = value
                .checked_mul(10)
                .and_then(|v| v.checked_add(u32::from(byte - b'0')))
            else {
                return "[REDACTED_URL]".to_string();
            };
            value = next;
        }
        if value > 65535 {
            return "[REDACTED_URL]".to_string();
        }
        let default_port = (scheme == "http" && value == 80) || (scheme == "https" && value == 443);
        if !default_port {
            port = Some(value);
        }
    }

    if host_part.is_empty()
        || !host_part
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_' | b'~'))
    {
        return "[REDACTED_URL]".to_string();
    }
    let host = host_part.to_ascii_lowercase();
    let last_label = host.split('.').rfind(|label| !label.is_empty());
    if let Some(last_label) = last_label {
        let looks_numeric = last_label.bytes().all(|byte| byte.is_ascii_digit())
            || last_label.starts_with("0x")
            || last_label.starts_with("0X");
        if looks_numeric {
            let parts: Vec<&str> = host.split('.').collect();
            let valid_ipv4 = parts.len() == 4
                && parts.iter().all(|part| {
                    !part.is_empty()
                        && part.bytes().all(|byte| byte.is_ascii_digit())
                        && !(part.len() > 1 && part.starts_with('0'))
                        && part.parse::<u16>().is_ok_and(|value| value <= 255)
                });
            if !valid_ipv4 {
                return "[REDACTED_URL]".to_string();
            }
        }
    }

    let path = if raw_path.is_empty() {
        "/".to_string()
    } else {
        normalize_url_path(&raw_path.replace('\\', "/"))
    };
    let mut result = format!("{scheme}://{host}");
    if let Some(port) = port {
        result.push_str(&format!(":{port}"));
    }
    result.push_str(&path);
    result.push_str(trailing);
    result
}

fn normalize_url_path(path: &str) -> String {
    let segments: Vec<&str> = path.split('/').collect();
    let last_index = segments.len().saturating_sub(1);
    let mut output: Vec<&str> = Vec::new();
    for (index, segment) in segments.iter().enumerate() {
        let is_single = segment.eq_ignore_ascii_case(".") || segment.eq_ignore_ascii_case("%2e");
        let is_double = segment.eq_ignore_ascii_case("..")
            || segment.eq_ignore_ascii_case(".%2e")
            || segment.eq_ignore_ascii_case("%2e.")
            || segment.eq_ignore_ascii_case("%2e%2e");
        let is_last = index == last_index;
        if is_double {
            if output.len() > 1 {
                output.pop();
            }
            if is_last {
                output.push("");
            }
        } else if is_single {
            if is_last {
                output.push("");
            }
        } else {
            output.push(segment);
        }
    }
    let joined = output.join("/");
    let mut encoded = String::new();
    for character in joined.chars() {
        let code = character as u32;
        if code > 0x7e || matches!(character, '`' | '{' | '}' | '^') {
            let mut buffer = [0u8; 4];
            for byte in character.encode_utf8(&mut buffer).as_bytes() {
                encoded.push_str(&format!("%{byte:02X}"));
            }
        } else {
            encoded.push(character);
        }
    }
    encoded
}

fn find_url_match(text: &str, search_from: usize) -> Option<(usize, usize, String)> {
    let mut index = search_from;
    while index < text.len() {
        if boundary_before(text, index) {
            let matched_len = if starts_with_ci(text, index, "https://") {
                8
            } else if starts_with_ci(text, index, "http://") {
                7
            } else {
                0
            };
            if matched_len > 0 {
                let mut end = index + matched_len;
                let mut consumed = 0;
                while let Some(c) = char_at(text, end) {
                    if is_js_space(c) || matches!(c, '<' | '>' | '"' | '\'') {
                        break;
                    }
                    end += c.len_utf8();
                    consumed += 1;
                }
                if consumed > 0 {
                    let replacement = redact_url(text.get(index..end).unwrap_or(""));
                    return Some((index, end, replacement));
                }
            }
        }
        let Some(c) = char_at(text, index) else {
            break;
        };
        index += c.len_utf8();
    }
    None
}

fn redact_urls(text: &str) -> String {
    let mut result = String::new();
    let mut position = 0;
    while let Some((start, end, replacement)) = find_url_match(text, position) {
        if let Some(prefix) = text.get(position..start) {
            result.push_str(prefix);
        }
        result.push_str(&replacement);
        position = end;
    }
    if let Some(rest) = text.get(position..) {
        result.push_str(rest);
    }
    result
}

fn find_bearer_match(text: &str, search_from: usize) -> Option<(usize, usize, String)> {
    let mut index = search_from;
    while index < text.len() {
        if boundary_before(text, index) {
            let word_len = if starts_with_ci(text, index, "Bearer") {
                Some(6)
            } else if starts_with_ci(text, index, "Basic") {
                Some(5)
            } else {
                None
            };
            if let Some(word_len) = word_len {
                let after_word = index + word_len;
                let after_spaces = skip_js_spaces(text, after_word);
                if after_spaces > after_word {
                    let mut value_end = after_spaces;
                    let mut consumed = 0;
                    while let Some(c) = char_at(text, value_end) {
                        if is_js_space(c) || c == ',' || c == ';' {
                            break;
                        }
                        value_end += c.len_utf8();
                        consumed += 1;
                    }
                    if consumed > 0 {
                        let word = text.get(index..after_word).unwrap_or("");
                        return Some((index, value_end, format!("{word} [REDACTED]")));
                    }
                }
            }
        }
        let Some(c) = char_at(text, index) else {
            break;
        };
        index += c.len_utf8();
    }
    None
}

fn redact_bearer(text: &str) -> String {
    let mut result = String::new();
    let mut position = 0;
    while let Some((start, end, replacement)) = find_bearer_match(text, position) {
        if let Some(prefix) = text.get(position..start) {
            result.push_str(prefix);
        }
        result.push_str(&replacement);
        position = end;
    }
    if let Some(rest) = text.get(position..) {
        result.push_str(rest);
    }
    result
}

fn find_quoted_key_match(text: &str, search_from: usize) -> Option<(usize, usize, String)> {
    let mut index = search_from;
    while index < text.len() {
        let Some(open_quote) = char_at(text, index) else {
            break;
        };
        if open_quote == '"' || open_quote == '\'' {
            let key_start = index + 1;
            let mut key_end = key_start;
            while let Some(c) = char_at(text, key_end) {
                if !is_key_char(c) {
                    break;
                }
                key_end += c.len_utf8();
            }
            let key = text.get(key_start..key_end).unwrap_or("");
            let closing_key = char_at(text, key_end);
            if (closing_key == Some('"') || closing_key == Some('\''))
                && ends_with_credential_word(key)
            {
                let mut position = skip_js_spaces(text, key_end + 1);
                if char_at(text, position) == Some(':') {
                    position = skip_js_spaces(text, position + 1);
                    if let Some(value_quote) = char_at(text, position)
                        && (value_quote == '"' || value_quote == '\'')
                    {
                        let value_start = position + value_quote.len_utf8();
                        let mut closing = None;
                        let mut scan = value_start;
                        while let Some(c) = char_at(text, scan) {
                            if c == '"' || c == '\'' {
                                closing = Some(scan);
                                break;
                            }
                            scan += c.len_utf8();
                        }
                        if let Some(closing) = closing {
                            let prefix = text.get(index..value_start).unwrap_or("");
                            let closing_quote = text.get(closing..closing + 1).unwrap_or("");
                            return Some((
                                index,
                                closing + 1,
                                format!("{prefix}[REDACTED]{closing_quote}"),
                            ));
                        }
                    }
                }
            }
        }
        index += open_quote.len_utf8();
    }
    None
}

fn redact_quoted_keys(text: &str) -> String {
    let mut result = String::new();
    let mut position = 0;
    while let Some((start, end, replacement)) = find_quoted_key_match(text, position) {
        if let Some(prefix) = text.get(position..start) {
            result.push_str(prefix);
        }
        result.push_str(&replacement);
        position = end;
    }
    if let Some(rest) = text.get(position..) {
        result.push_str(rest);
    }
    result
}

fn find_unquoted_key_match(text: &str, search_from: usize) -> Option<(usize, usize, String)> {
    let mut index = search_from;
    while index < text.len() {
        let Some(first_char) = char_at(text, index) else {
            break;
        };
        let previous_is_key = prev_char(text, index).is_some_and(is_key_char);
        if previous_is_key || !is_key_char(first_char) {
            index += first_char.len_utf8();
            continue;
        }
        let mut key_end = index;
        while let Some(c) = char_at(text, key_end) {
            if !is_key_char(c) {
                break;
            }
            key_end += c.len_utf8();
        }
        let key = text.get(index..key_end).unwrap_or("");
        if !ends_with_credential_word(key) {
            index += first_char.len_utf8();
            continue;
        }
        let mut position = skip_js_spaces(text, key_end);
        match char_at(text, position) {
            Some(':') | Some('=') => position += 1,
            _ => {
                index += first_char.len_utf8();
                continue;
            }
        }
        let value_start = skip_js_spaces(text, position);
        let Some(value_first) = char_at(text, value_start) else {
            index += first_char.len_utf8();
            continue;
        };
        let value_end = if value_first == '"' || value_first == '\'' {
            let opening = value_first;
            let mut scan = value_start + opening.len_utf8();
            let mut closing = None;
            while let Some(c) = char_at(text, scan) {
                if c == opening {
                    closing = Some(scan + c.len_utf8());
                    break;
                }
                scan += c.len_utf8();
            }
            match closing {
                Some(end) => end,
                None => {
                    let mut end = value_start + opening.len_utf8();
                    while let Some(c) = char_at(text, end) {
                        if is_js_space(c) || c == ',' || c == ';' {
                            break;
                        }
                        end += c.len_utf8();
                    }
                    end
                }
            }
        } else {
            if is_js_space(value_first) || value_first == ',' || value_first == ';' {
                index += first_char.len_utf8();
                continue;
            }
            let mut end = value_start;
            while let Some(c) = char_at(text, end) {
                if is_js_space(c) || c == ',' || c == ';' {
                    break;
                }
                end += c.len_utf8();
            }
            end
        };
        let prefix = text.get(index..value_start).unwrap_or("");
        return Some((index, value_end, format!("{prefix}[REDACTED]")));
    }
    None
}

fn redact_unquoted_keys(text: &str) -> String {
    let mut result = String::new();
    let mut position = 0;
    while let Some((start, end, replacement)) = find_unquoted_key_match(text, position) {
        if let Some(prefix) = text.get(position..start) {
            result.push_str(prefix);
        }
        result.push_str(&replacement);
        position = end;
    }
    if let Some(rest) = text.get(position..) {
        result.push_str(rest);
    }
    result
}

fn is_sk_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

fn find_sk_match(text: &str, search_from: usize) -> Option<(usize, usize)> {
    let mut index = search_from;
    while index < text.len() {
        if boundary_before(text, index)
            && text
                .get(index..)
                .is_some_and(|rest| rest.starts_with("sk-"))
        {
            let base = index + 3;
            let mut run_end = base;
            while let Some(c) = char_at(text, run_end) {
                if !is_sk_char(c) {
                    break;
                }
                run_end += c.len_utf8();
            }
            if run_end - base >= 16 {
                let mut end = run_end;
                while end - base >= 16 {
                    let prev_word = prev_char(text, end).is_some_and(is_word_char);
                    let next_word = next_char_is_word(text, end);
                    if prev_word != next_word {
                        return Some((index, end));
                    }
                    let Some(c) = prev_char(text, end) else {
                        break;
                    };
                    end -= c.len_utf8();
                }
            }
        }
        let Some(c) = char_at(text, index) else {
            break;
        };
        index += c.len_utf8();
    }
    None
}

fn redact_sk_keys(text: &str) -> String {
    let mut result = String::new();
    let mut position = 0;
    while let Some((start, end)) = find_sk_match(text, position) {
        if let Some(prefix) = text.get(position..start) {
            result.push_str(prefix);
        }
        result.push_str("[REDACTED]");
        position = end;
    }
    if let Some(rest) = text.get(position..) {
        result.push_str(rest);
    }
    result
}

/// `redactProviderFailureText`.
pub fn redact_provider_failure_text(value: &str) -> String {
    let step1 = replace_unsafe_control_characters(value);
    let step2 = redact_urls(&step1);
    let step3 = redact_bearer(&step2);
    let step4 = redact_quoted_keys(&step3);
    let step5 = redact_unquoted_keys(&step4);
    let step6 = redact_sk_keys(&step5);
    js_trim(&step6).to_string()
}

/// `boundedText`: redact, then cut to at most `max_length` UTF-16 code units (counting the `…`).
pub fn bounded_text(value: &str, max_length: usize) -> String {
    let redacted = redact_provider_failure_text(value);
    let length: usize = redacted.chars().map(char::len_utf16).sum();
    if length <= max_length {
        return redacted;
    }
    let budget = max_length.saturating_sub(1);
    let mut used = 0usize;
    let mut end = 0usize;
    for (index, character) in redacted.char_indices() {
        let width = character.len_utf16();
        if used + width > budget {
            break;
        }
        used += width;
        end = index + character.len_utf8();
    }
    let prefix = redacted.get(..end).unwrap_or("");
    format!("{prefix}\u{2026}")
}

fn starts_with_413(text: &str, index: usize) -> bool {
    text.get(index..)
        .is_some_and(|rest| rest.starts_with("413"))
        && !next_char_is_word(text, index + 3)
}

fn status_form_matches(message: &str) -> bool {
    let start = skip_js_spaces(message, 0);
    if starts_with_413(message, start) {
        return true;
    }
    for prefix in ["API Error", "Error", "HTTP", "status"] {
        if starts_with_ci(message, start, prefix) {
            let mut index = start + prefix.len();
            index = skip_js_spaces(message, index);
            if char_at(message, index) == Some(':') {
                index += 1;
                index = skip_js_spaces(message, index);
            }
            if starts_with_413(message, index) {
                return true;
            }
        }
    }
    false
}

fn reason_form_matches(message: &str) -> bool {
    for phrase in [
        "Request Entity Too Large",
        "Payload Too Large",
        "Content Too Large",
    ] {
        let mut search = 0;
        while let Some(relative) = message.get(search..).and_then(|rest| rest.find(phrase)) {
            let index = search + relative;
            if boundary_before(message, index) && !next_char_is_word(message, index + phrase.len())
            {
                return true;
            }
            search = index + 1;
        }
    }
    false
}

/// `REQUEST_TOO_LARGE_STATUS.test(message) || REQUEST_TOO_LARGE_REASON.test(message)`.
pub fn is_request_too_large(message: &str) -> bool {
    status_form_matches(message) || reason_form_matches(message)
}

/// Input of `makeProviderFailure`. `code: None` means `null` or absent (Node treats them alike).
#[derive(Debug, Clone, Default)]
pub struct ProviderFailureInput<'a> {
    pub cause: Option<&'a Value>,
    pub message: Option<&'a str>,
    pub code: Option<&'a str>,
    pub class: Option<OrchestrationV2ProviderFailureClass>,
    pub retryable: Option<bool>,
    pub reset_at: Option<&'a str>,
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = i64::from((153 * mp + 2) / 5 + day - 1);
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn format_iso_millis(millis: i64) -> String {
    let days = millis.div_euclid(86_400_000);
    let time_ms = millis.rem_euclid(86_400_000);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    y += i64::from(m <= 2);
    let year = y;
    let month = m as u32;
    let day = d as u32;
    let hour = (time_ms / 3_600_000) as u32;
    let minute = ((time_ms % 3_600_000) / 60_000) as u32;
    let second = ((time_ms % 60_000) / 1000) as u32;
    let ms = (time_ms % 1000) as u32;
    let year_str = if (0..=9999).contains(&year) {
        format!("{year:04}")
    } else {
        let sign = if year < 0 { '-' } else { '+' };
        let abs = year.unsigned_abs();
        format!("{sign}{abs:06}")
    };
    format!("{year_str}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{ms:03}Z")
}

fn parse_digits(bytes: &[u8], start: usize, length: usize) -> Option<u32> {
    let slice = bytes.get(start..start.checked_add(length)?)?;
    let mut value = 0u32;
    for &byte in slice {
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value * 10 + u32::from(byte - b'0');
    }
    Some(value)
}

fn parse_reset_at(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    if bytes.len() < 10 {
        return None;
    }
    let year = i64::from(parse_digits(bytes, 0, 4)?);
    if bytes.get(4) != Some(&b'-') {
        return None;
    }
    let month = parse_digits(bytes, 5, 2)?;
    if bytes.get(7) != Some(&b'-') {
        return None;
    }
    let day = parse_digits(bytes, 8, 2)?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let mut index = 10usize;
    let mut hour = 0u32;
    let mut minute = 0u32;
    let mut second = 0u32;
    let mut millis = 0u32;
    let mut offset_minutes = 0i64;
    if index < bytes.len() {
        match bytes.get(index).copied() {
            Some(b'T') | Some(b't') | Some(b' ') => index += 1,
            _ => return None,
        }
        hour = parse_digits(bytes, index, 2)?;
        if bytes.get(index + 2) != Some(&b':') {
            return None;
        }
        minute = parse_digits(bytes, index + 3, 2)?;
        index += 5;
        if bytes.get(index) == Some(&b':') {
            second = parse_digits(bytes, index + 1, 2)?;
            index += 3;
        }
        if bytes.get(index) == Some(&b'.') {
            index += 1;
            let digits_start = index;
            while bytes.get(index).is_some_and(|byte| byte.is_ascii_digit()) {
                index += 1;
            }
            let digits = bytes.get(digits_start..index)?;
            if digits.is_empty() {
                return None;
            }
            let mut value = 0u32;
            for position in 0..3 {
                let digit = digits
                    .get(position)
                    .map_or(0, |byte| u32::from(byte - b'0'));
                value = value * 10 + digit;
            }
            millis = value;
        }
        match bytes.get(index).copied() {
            Some(b'Z') | Some(b'z') => {
                index += 1;
                if index != bytes.len() {
                    return None;
                }
            }
            Some(sign @ (b'+' | b'-')) => {
                index += 1;
                let offset_hour = parse_digits(bytes, index, 2)?;
                if bytes.get(index + 2) != Some(&b':') {
                    return None;
                }
                let offset_minute = parse_digits(bytes, index + 3, 2)?;
                index += 5;
                if index != bytes.len() || offset_hour > 23 || offset_minute > 59 {
                    return None;
                }
                let total = i64::from(offset_hour * 60 + offset_minute);
                offset_minutes = if sign == b'+' { total } else { -total };
            }
            _ => return None,
        }
        if hour > 23 || minute > 59 || second > 59 {
            return None;
        }
    }
    let days = days_from_civil(year, month, 1) + i64::from(day - 1);
    let local_ms = days * 86_400_000
        + i64::from(hour * 3600 + minute * 60 + second) * 1000
        + i64::from(millis);
    let utc_ms = local_ms - offset_minutes * 60_000;
    Some(format_iso_millis(utc_ms))
}

pub fn make_provider_failure(input: &ProviderFailureInput<'_>) -> OrchestrationV2ProviderFailure {
    let curated = curated_cause_messages(input.cause);
    let too_large = input.message.is_some_and(is_request_too_large);
    let raw: String = if too_large {
        REQUEST_TOO_LARGE_MESSAGE.to_string()
    } else if let Some(message) = input.message {
        message.to_string()
    } else if let Some(known) = curated.known {
        known
    } else if let Some(category) = curated.category {
        category
    } else {
        DEFAULT_PROVIDER_FAILURE_MESSAGE.to_string()
    };
    let bounded = bounded_text(&raw, MAX_PROVIDER_FAILURE_MESSAGE_LENGTH);
    let message = if bounded.is_empty() {
        DEFAULT_PROVIDER_FAILURE_MESSAGE.to_string()
    } else {
        bounded
    };
    let cause_code = input
        .cause
        .and_then(|cause| cause.get("code"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let raw_code = input.code.map(str::to_string).or(cause_code);
    let code = raw_code.and_then(|raw| {
        let bounded = bounded_text(&raw, MAX_PROVIDER_FAILURE_CODE_LENGTH);
        if bounded.is_empty() {
            None
        } else {
            Some(bounded)
        }
    });
    let class = input
        .class
        .unwrap_or(OrchestrationV2ProviderFailureClass::Unknown);
    let retryable = if too_large {
        Some(false)
    } else {
        input.retryable
    };
    let reset_at = if class == OrchestrationV2ProviderFailureClass::UsageLimit {
        input.reset_at.and_then(parse_reset_at)
    } else {
        None
    };
    OrchestrationV2ProviderFailure {
        class,
        message,
        code,
        retryable,
        reset_at: reset_at.map(Some),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::adapter_event::OrchestrationV2ProviderFailureClass as Class;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    fn redact(message: &str) -> String {
        make_provider_failure(&ProviderFailureInput {
            message: Some(message),
            ..ProviderFailureInput::default()
        })
        .message
    }

    fn json_of(input: ProviderFailureInput<'_>) -> String {
        serde_json::to_string(&make_provider_failure(&input)).expect("serialize failure")
    }

    #[test]
    fn credentials_and_url_secrets() {
        let failure = make_provider_failure(&ProviderFailureInput {
            message: Some(
                "request failed: Authorization: Bearer bearer-secret https://user:pass@example.test/path?access_token=url-secret#fragment {\"token\":\"json-secret\"} api_key=key-secret sk-abcdefghijklmnop",
            ),
            code: Some("provider_rejected"),
            class: Some(Class::ProviderError),
            ..ProviderFailureInput::default()
        });
        assert_eq!(
            serde_json::to_string(&failure).unwrap(),
            r#"{"class":"provider_error","message":"request failed: Authorization: [REDACTED] [REDACTED] https://example.test/path {\"token\":\"[REDACTED]\"} api_key=[REDACTED] [REDACTED]","code":"provider_rejected","retryable":null}"#
        );
    }

    #[test]
    fn credential_word_keys() {
        let failure = make_provider_failure(&ProviderFailureInput {
            code: Some("{\"refresh_token\":\"code value\"}"),
            message: Some(
                "oauth refresh failed: client_secret=client-value refresh_token=refresh-value {\"client_secret\":\"json-value\"} clientSecret: camel-value X-Auth-Token: header-value max_tokens=4096",
            ),
            ..ProviderFailureInput::default()
        });
        assert_eq!(
            serde_json::to_string(&failure).unwrap(),
            r#"{"class":"unknown","message":"oauth refresh failed: client_secret=[REDACTED] refresh_token=[REDACTED] {\"client_secret\":\"[REDACTED]\"} clientSecret: [REDACTED] X-Auth-Token: [REDACTED] max_tokens=4096","code":"{\"refresh_token\":\"[REDACTED]\"}","retryable":null}"#
        );
    }

    #[test]
    fn request_too_large() {
        for message in [
            "413 <html>\n<head><title>413 Request Entity Too Large</title></head>",
            "unexpected status 413 Payload Too Large: request body exceeds the limit",
            "API Error: 413 {\"type\":\"error\"}",
            "  status: 413 nope",
            "HTTP413 x",
        ] {
            let failure = make_provider_failure(&ProviderFailureInput {
                message: Some(message),
                retryable: Some(true),
                ..ProviderFailureInput::default()
            });
            assert_eq!(failure.message, REQUEST_TOO_LARGE_MESSAGE);
            assert_eq!(failure.retryable, Some(false));
        }
        for message in [
            "Request too large for gpt-4o on tokens per min (TPM): Limit 30000, Requested 41300.",
            "Rate limited after 413 requests.",
        ] {
            let failure = make_provider_failure(&ProviderFailureInput {
                message: Some(message),
                retryable: Some(true),
                ..ProviderFailureInput::default()
            });
            assert_eq!(failure.message, message);
            assert_eq!(failure.retryable, Some(true));
        }
    }

    #[test]
    fn url_redaction() {
        assert_eq!(
            redact("see https://Example.TEST:443/a/./b/../c?q=1#h, then (https://x.test/p)."),
            "see https://example.test/a/c, then (https://x.test/p)."
        );
        let table: &[(&str, &str)] = &[
            (
                "http://127.0.0.1:8080/v1/messages; retry",
                "u http://127.0.0.1:8080/v1/messages; retry",
            ),
            ("HTTPS://user@host.test", "u https://host.test/"),
            ("http://a.test:80/x", "u http://a.test/x"),
            ("https://a.test:80/x", "u https://a.test:80/x"),
            ("http://a.test:/x", "u http://a.test/x"),
            ("http://a.test:080/", "u http://a.test/"),
            ("http://a.test:99999/", "u [REDACTED_URL]"),
            ("http://a.test:8a/", "u [REDACTED_URL]"),
            ("http://a.test/a\\b", "u http://a.test/a/b"),
            ("http://a.test?q", "u http://a.test/"),
            ("http://a.test#h", "u http://a.test/"),
            ("http://a.test/./a/%2e%2E/b/..", "u http://a.test/b/.."),
            ("http://a.test/a/b/.", "u http://a.test/a/b/."),
            ("http://A_b.Test./p", "u http://a_b.test./p"),
            ("http://1.2.3.4/", "u http://1.2.3.4/"),
            ("http://a.1/", "u [REDACTED_URL]"),
            ("http://u:p@h@x.test/", "u http://x.test/"),
            ("http:///x.test/", "u http://x.test/"),
            ("http://a~b.test/", "u http://a~b.test/"),
            ("https://x.test/p)).", "u https://x.test/p))."),
            ("Xhttp://x.test/", "u Xhttp://x.test/"),
            ("_http://x.test/", "u _http://x.test/"),
            ("-http://x.test/q?", "u -http://x.test/q?"),
            ("HtTpS://X.TEST/A?b", "u https://x.test/A"),
        ];
        for (url, expected) in table {
            assert_eq!(redact(&format!("u {url}")), *expected, "url: {url}");
        }
        assert_eq!(
            redact("url https://example.test/a%20b/ü?x"),
            "url https://example.test/a%20b/%C3%BC"
        );
        assert_eq!(redact("bad http://exa mple"), "bad http://exa/ mple");
        assert_eq!(redact("bad http://[::1"), "bad [REDACTED_URL]");
        assert_eq!(
            redact(r#"u http://a.test/{x}`|^"#),
            r#"u http://a.test/%7Bx%7D%60|%5E"#
        );
        for url in [
            "http://ex%41.test/",
            "http://bü.test/",
            "http://[::1]/",
            "http://1.2.3/",
            "http://01.2.3.4/",
            "http://0x7f.1/",
        ] {
            assert_eq!(redact(&format!("u {url}")), "u [REDACTED_URL]", "{url}");
        }
    }

    #[test]
    fn key_and_token_rules() {
        let cases: &[(&str, &str)] = &[
            (
                "xBearer tok and BEARER   tok2,rest bearer",
                "xBearer tok and BEARER [REDACTED],rest bearer",
            ),
            ("password=\"abc def", "password=[REDACTED] def"),
            (
                "'api-key' : 'v1' and \"Access-Token\":\"v2\"",
                "'api-key' : '[REDACTED]' and \"Access-Token\":\"[REDACTED]\"",
            ),
            ("\"token':\"v3' end", "\"token':\"[REDACTED]' end"),
            (
                "a-token=1 _secret:2 my.password=3 TOKEN = \u{a0}v4;x",
                "a-token=[REDACTED] _secret:[REDACTED] my.password=[REDACTED] TOKEN = \u{a0}[REDACTED];x",
            ),
            ("Token:\n value5 next", "Token:\n [REDACTED] next"),
            ("tokens=6 tokenx=7 token-x=8", "tokens=6 tokenx=7 token-x=8"),
            (
                "authorization: Basic abc",
                "authorization: [REDACTED] [REDACTED]",
            ),
            (
                "sk-aaaaaaaaaaaaaaaa- end sk-bbbbbbbbbbbbbbbb_ zsk-cccccccccccccccccc",
                "[REDACTED]- end [REDACTED] zsk-cccccccccccccccccc",
            ),
            (
                "credential='q r' Secret=\"s t\" passwd=no",
                "credential=[REDACTED] Secret=[REDACTED] passwd=no",
            ),
            (
                "{\"api_key\":\"\"} {\"x-token\" : \"y\"}",
                "{\"api_key\":\"[REDACTED]\"} {\"x-token\" : \"[REDACTED]\"}",
            ),
            (
                "password: 'p w' token=\"a b\" secret=xyz, next",
                "password: [REDACTED] token=[REDACTED] secret=[REDACTED], next",
            ),
            (
                "my-api-key=abc xapikey=nope Basic dXNlcjpwYXNz;",
                "my-api-key=[REDACTED] xapikey=[REDACTED] Basic [REDACTED];",
            ),
            (
                "line1\u{1}\u{7}tab\tnl\ncr\r\u{7f}end   ",
                "line1  tab\tnl\ncr\r end",
            ),
            (
                "sk-1234567890abcdef sk-short sk-1234567890abcdeX-y",
                "[REDACTED] sk-short [REDACTED]",
            ),
        ];
        for (input, expected) in cases {
            assert_eq!(redact(input), *expected, "input: {input:?}");
        }
    }

    #[test]
    fn length_bounds_message() {
        let long = format!("{}🚀tail", "a".repeat(4094));
        let result = redact(&long);
        let utf16_len: usize = result.chars().map(char::len_utf16).sum();
        assert_eq!(utf16_len, 4095);
        assert!(result.ends_with('\u{2026}'));
        assert_eq!(result, format!("{}\u{2026}", "a".repeat(4094)));
        assert_eq!(
            redact(&"b".repeat(5000)),
            format!("{}\u{2026}", "b".repeat(4095))
        );
        assert_eq!(redact("   "), "Provider turn failed.");
    }

    #[test]
    fn bounds_code() {
        let with_code = |code: Option<&str>, cause: Option<&Value>| {
            let failure = make_provider_failure(&ProviderFailureInput {
                message: Some("x"),
                code,
                cause,
                ..ProviderFailureInput::default()
            });
            failure.code
        };
        assert_eq!(with_code(Some("   "), None), None);
        assert_eq!(
            with_code(Some(&"c".repeat(200)), None),
            Some(format!("{}…", "c".repeat(127)))
        );
        let cause_reset = json!({"code": "ECONNRESET"});
        assert_eq!(
            with_code(None, Some(&cause_reset)),
            Some("ECONNRESET".to_string())
        );
        let cause_number = json!({"code": 5});
        assert_eq!(with_code(None, Some(&cause_number)), None);
        let cause_y = json!({"code": "Y"});
        assert_eq!(with_code(None, Some(&cause_y)), Some("Y".to_string()));
    }

    #[test]
    fn reset_at_formatting() {
        let with_reset = |reset_at: Option<&str>, class: Class| {
            let failure = make_provider_failure(&ProviderFailureInput {
                message: Some("limit"),
                class: Some(class),
                reset_at,
                ..ProviderFailureInput::default()
            });
            serde_json::to_string(&failure).unwrap()
        };
        assert_eq!(
            with_reset(Some("2026-06-22T12:00:00Z"), Class::UsageLimit),
            r#"{"class":"usage_limit","message":"limit","code":null,"retryable":null,"resetAt":"2026-06-22T12:00:00.000Z"}"#
        );
        assert_eq!(
            with_reset(Some("not a date"), Class::UsageLimit),
            r#"{"class":"usage_limit","message":"limit","code":null,"retryable":null}"#
        );
        assert_eq!(
            with_reset(Some("2026-06-22T12:00:00Z"), Class::ProviderError),
            r#"{"class":"provider_error","message":"limit","code":null,"retryable":null}"#
        );
        assert_eq!(
            with_reset(Some("2026-06-22T12:00:00.5+02:00"), Class::UsageLimit),
            r#"{"class":"usage_limit","message":"limit","code":null,"retryable":null,"resetAt":"2026-06-22T10:00:00.500Z"}"#
        );
        assert_eq!(
            with_reset(None, Class::UsageLimit),
            r#"{"class":"usage_limit","message":"limit","code":null,"retryable":null}"#
        );

        let reset_at = |text: &str| {
            make_provider_failure(&ProviderFailureInput {
                message: Some("limit"),
                class: Some(Class::UsageLimit),
                reset_at: Some(text),
                ..ProviderFailureInput::default()
            })
            .reset_at
            .flatten()
        };
        for (input, expected) in [
            (
                "2026-06-22T12:00:00.1234Z",
                Some("2026-06-22T12:00:00.123Z"),
            ),
            (
                "2026-06-22T23:30:00-01:00",
                Some("2026-06-23T00:30:00.000Z"),
            ),
            (
                "2026-12-31T23:59:59.999-00:30",
                Some("2027-01-01T00:29:59.999Z"),
            ),
            ("2026-06-22", Some("2026-06-22T00:00:00.000Z")),
            ("2026-06-22T12:00Z", Some("2026-06-22T12:00:00.000Z")),
            ("2026-02-30T00:00:00Z", Some("2026-03-02T00:00:00.000Z")),
            ("2026-06-22 12:00:00Z", Some("2026-06-22T12:00:00.000Z")),
            ("2026-06-22t12:00:00z", Some("2026-06-22T12:00:00.000Z")),
            ("2026-06-22T25:00:00Z", None),
            ("1782129600", None),
            ("June 22, 2026 12:00 UTC", None),
        ] {
            assert_eq!(reset_at(input).as_deref(), expected, "input: {input}");
        }
    }

    #[test]
    fn causes_not_arbitrary_text() {
        let cause = json!({
            "_tag": "ProviderAdapterEventStreamError",
            "cause": {
                "message": "Session rejected: Bearer nested-secret https://user:pass@example.test/path?token=secret"
            }
        });
        assert_eq!(
            make_provider_failure(&ProviderFailureInput {
                cause: Some(&cause),
                ..ProviderFailureInput::default()
            })
            .message,
            "The provider event stream closed unexpectedly. Retry the turn; if it keeps failing, check the provider and server logs."
        );
        let cause = json!({
            "payload": {"authorization": "Bearer nested-secret"},
            "stack": "private provider stack"
        });
        assert_eq!(
            json_of(ProviderFailureInput {
                cause: Some(&cause),
                class: Some(Class::TransportError),
                ..ProviderFailureInput::default()
            }),
            r#"{"class":"transport_error","message":"Provider turn failed.","code":null,"retryable":null}"#
        );
        assert_eq!(
            json_of(ProviderFailureInput::default()),
            r#"{"class":"unknown","message":"Provider turn failed.","code":null,"retryable":null}"#
        );
        let cause = json!({"message": "Session expired."});
        assert_eq!(
            make_provider_failure(&ProviderFailureInput {
                cause: Some(&cause),
                message: Some("Provider connection closed."),
                ..ProviderFailureInput::default()
            })
            .message,
            "Provider connection closed."
        );
    }
}

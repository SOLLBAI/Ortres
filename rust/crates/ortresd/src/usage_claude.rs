#![allow(dead_code)]
//! Claude Code's transcript usage lines (`apps/server/src/provider/Drivers/claudeUsage.ts`,
//! `parseClaudeLine`), with `tokenCount` and `parseTimestampMs` from
//! `packages/provider-core/src/server/usage.ts`.
//!
//! `None` means Rust cannot tell what Node reads from the line, so the summary that needs it
//! stays with Node: JSON that `serde_json` rejects but `JSON.parse` reads (numbers out of `f64`
//! range, nesting over 128 levels; any `\uD800`-`\uDFFF` escape, since a lone one cannot be
//! held in a Rust string), a timestamp in any form other than
//! `toISOString`'s (`Date.parse` reads many, some in local time), and token counts above
//! `Number.MAX_SAFE_INTEGER`.

use serde_json::{Map, Value};

use crate::usage_pricing::{UsageSpeed, UsageTokenTotals};
use crate::usage_records::UsageRecord;

/// `CLAUDE_SYNTHETIC_MODEL`: Claude Code's placeholder for messages that never reached the API.
pub const CLAUDE_SYNTHETIC_MODEL: &str = "<synthetic>";

/// `claudeUsageFormat.usageMarkers`: lines without it are skipped before parsing.
pub const USAGE_MARKER: &str = "\"usage\"";

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// `tokenCount`: a positive finite number, truncated; anything else is 0.
pub(crate) fn token_count(value: Option<&Value>) -> Option<u64> {
    let Some(number) = value.and_then(Value::as_f64) else {
        return Some(0);
    };
    if !number.is_finite() || number <= 0.0 {
        return Some(0);
    }
    let truncated = number.trunc();
    // Above this a JS number and a u64 part ways.
    (truncated <= MAX_SAFE_INTEGER).then_some(truncated as u64)
}

/// `parseTimestampMs`: `Some(None)` for a non-string (Node's `null`), `None` for a string Rust
/// does not parse the way `Date.parse` does.
pub(crate) fn timestamp_ms(value: Option<&Value>) -> Option<Option<i64>> {
    match value {
        Some(Value::String(text)) => crate::iso::parse(text).map(Some),
        _ => Some(None),
    }
}

fn string<'a>(record: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    record.get(key).and_then(Value::as_str)
}

fn totals(usage: &Map<String, Value>) -> Option<UsageTokenTotals> {
    Some(UsageTokenTotals {
        uncached_input_tokens: token_count(usage.get("input_tokens"))?,
        cached_input_tokens: token_count(usage.get("cache_read_input_tokens"))?,
        cache_creation_tokens: token_count(usage.get("cache_creation_input_tokens"))?,
        output_tokens: token_count(usage.get("output_tokens"))?,
        // Anthropic folds thinking tokens into output and does not break them out.
        reasoning_tokens: 0,
    })
}

/// `cacheCreation1h`: the 1-hour part of the cache writes, when positive.
fn cache_creation_1h(usage: &Map<String, Value>) -> Option<Option<u64>> {
    let Some(Value::Object(split)) = usage.get("cache_creation") else {
        return Some(None);
    };
    let tokens = token_count(split.get("ephemeral_1h_input_tokens"))?;
    Some((tokens > 0).then_some(tokens))
}

/// Whether a `serde_json` error is one `JSON.parse` would not raise.
fn rejects_what_node_reads(error: &serde_json::Error) -> bool {
    let message = error.to_string();
    message.contains("number out of range")
        || message.contains("surrogate")
        || message.contains("recursion limit")
}

/// Whether `line` escapes a UTF-16 surrogate (`\uD800`-`\uDFFF`). `JSON.parse` keeps a lone one,
/// which a Rust string cannot hold, so any such line is left to Node.
fn escapes_a_surrogate(line: &str) -> bool {
    line.as_bytes().windows(4).any(|window| {
        window[0] == b'\\'
            && window[1] == b'u'
            && window[2].eq_ignore_ascii_case(&b'd')
            && matches!(window[3].to_ascii_lowercase(), b'8'..=b'9' | b'a'..=b'f')
    })
}

/// `JSON.parse(line)` as a usage parser sees it: `Some(Some(value))`, `Some(None)` when
/// `JSON.parse` throws too (the parser then reads nothing), or `None` when Node would read what
/// `serde_json` cannot hold.
pub(crate) fn parse_json_line(line: &str) -> Option<Option<Value>> {
    if escapes_a_surrogate(line) {
        return None;
    }
    match serde_json::from_str::<Value>(line) {
        Ok(parsed) => Some(Some(parsed)),
        Err(error) if rejects_what_node_reads(&error) => None,
        Err(_) => Some(None),
    }
}

/// `parseClaudeLine`.
pub fn parse_claude_line(line: &str) -> Option<Vec<UsageRecord>> {
    match parse_json_line(line)? {
        Some(parsed) => parse_claude_record(&parsed),
        None => Some(Vec::new()),
    }
}

/// `parseClaudeRecord`.
pub fn parse_claude_record(parsed: &Value) -> Option<Vec<UsageRecord>> {
    let none = Some(Vec::new());
    let Value::Object(record) = parsed else {
        return none;
    };
    if record.get("type").and_then(Value::as_str) != Some("assistant") {
        return none;
    }
    let Some(Value::Object(message)) = record.get("message") else {
        return none;
    };
    // `typeof [] === "object"`: an array reads as an object with none of these keys.
    let empty = Map::new();
    let usage = match message.get("usage") {
        Some(Value::Object(usage)) => usage,
        Some(Value::Array(_)) => &empty,
        _ => return none,
    };
    let Some(timestamp_ms) = timestamp_ms(record.get("timestamp"))? else {
        return none;
    };
    let model = string(message, "model").unwrap_or("");
    if model.is_empty() || model == CLAUDE_SYNTHETIC_MODEL {
        return none;
    }
    let message_id = string(message, "id");
    let request_id = string(record, "requestId");
    let dedupe_key = match (message_id, request_id) {
        (None, None) => None,
        _ => Some(format!(
            "{}:{}",
            message_id.unwrap_or(""),
            request_id.unwrap_or("")
        )),
    };
    let reported_cost_usd = record
        .get("costUSD")
        .and_then(Value::as_f64)
        .filter(|cost| cost.is_finite());
    let speed = if usage.get("speed").and_then(Value::as_str) == Some("fast") {
        UsageSpeed::Fast
    } else {
        UsageSpeed::Standard
    };
    let session_id = string(record, "sessionId").unwrap_or("").to_string();
    let executor = UsageRecord {
        provider: "claude".to_string(),
        timestamp_ms,
        model: model.to_string(),
        rate_model: None,
        session_id: session_id.clone(),
        totals: totals(usage)?,
        cache_creation_1h_tokens: cache_creation_1h(usage)?,
        reported_cost_usd,
        speed,
        unresolved_service_tier_turn_id: None,
        dedupe_key: dedupe_key.clone(),
    };

    // Top-level `usage` is the executor's alone; advisor calls appear only in `iterations`.
    let mut records = vec![executor];
    let iterations = match usage.get("iterations") {
        Some(Value::Array(iterations)) => iterations.as_slice(),
        _ => &[],
    };
    for (index, iteration) in iterations.iter().enumerate() {
        let Value::Object(advisor) = iteration else {
            continue;
        };
        if advisor.get("type").and_then(Value::as_str) != Some("advisor_message") {
            continue;
        }
        let advisor_model = string(advisor, "model").unwrap_or("");
        if advisor_model.is_empty() || advisor_model == CLAUDE_SYNTHETIC_MODEL {
            continue;
        }
        records.push(UsageRecord {
            provider: "claude".to_string(),
            timestamp_ms,
            model: advisor_model.to_string(),
            rate_model: None,
            session_id: session_id.clone(),
            totals: totals(advisor)?,
            cache_creation_1h_tokens: cache_creation_1h(advisor)?,
            reported_cost_usd: None,
            speed,
            unresolved_service_tier_turn_id: None,
            dedupe_key: dedupe_key
                .as_ref()
                .map(|key| format!("{key}:advisor:{index}")),
        });
    }
    Some(records)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
pub(crate) mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    /// A record as Node's `JSON.stringify` writes it, keys in `parseClaudeRecord`'s order.
    pub(crate) fn record_json(record: &UsageRecord) -> Value {
        let mut map = Map::new();
        map.insert("provider".into(), json!(record.provider));
        map.insert("timestampMs".into(), json!(record.timestamp_ms));
        map.insert("model".into(), json!(record.model));
        map.insert("sessionId".into(), json!(record.session_id));
        map.insert(
            "totals".into(),
            json!({
                "uncachedInputTokens": record.totals.uncached_input_tokens,
                "cachedInputTokens": record.totals.cached_input_tokens,
                "cacheCreationTokens": record.totals.cache_creation_tokens,
                "outputTokens": record.totals.output_tokens,
                "reasoningTokens": record.totals.reasoning_tokens,
            }),
        );
        if let Some(tokens) = record.cache_creation_1h_tokens {
            map.insert("cacheCreation1hTokens".into(), json!(tokens));
        }
        map.insert("reportedCostUsd".into(), json!(record.reported_cost_usd));
        map.insert(
            "speed".into(),
            json!(match record.speed {
                UsageSpeed::Standard => "standard",
                UsageSpeed::Fast => "fast",
                UsageSpeed::Ultrafast => "ultrafast",
            }),
        );
        map.insert("dedupeKey".into(), json!(record.dedupe_key));
        Value::Object(map)
    }

    /// JSON numbers compared by value (Node writes `3` where Rust has `3.0`).
    pub(crate) fn numbers_as_f64(value: &Value) -> Value {
        match value {
            Value::Number(number) => json!(number.as_f64()),
            Value::Array(items) => Value::Array(items.iter().map(numbers_as_f64).collect()),
            Value::Object(map) => Value::Object(
                map.iter()
                    .map(|(key, value)| (key.clone(), numbers_as_f64(value)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }

    /// `rust/fixtures/golden/usage.claudeTranscript/node.ndjson`: each line's input and what
    /// Node's real `parseClaudeLine` returned for it.
    #[test]
    fn claude_lines_match_node() {
        let golden = include_str!("../../../fixtures/golden/usage.claudeTranscript/node.ndjson");
        let mut answered = 0;
        for entry in golden.lines() {
            let entry: Value = serde_json::from_str(entry).expect("golden line");
            let line = entry["line"].as_str().expect("line");
            let expected = &entry["records"];
            match parse_claude_line(line) {
                Some(records) => {
                    let actual = Value::Array(records.iter().map(record_json).collect());
                    assert_eq!(numbers_as_f64(&actual), numbers_as_f64(expected), "{line}");
                    answered += 1;
                }
                None => assert!(
                    entry["rustHandsBack"] == json!(true),
                    "Rust handed back {line}"
                ),
            }
        }
        assert!(answered > 20, "{answered}");
    }

    #[test]
    fn hands_back_what_it_cannot_read_like_node() {
        // `Date.parse` reads these, the second in local time.
        for timestamp in [
            "2025-06-01T12:00:00Z",
            "2025-06-01T12:00:00",
            "June 1, 2025",
        ] {
            let line = json!({
                "type": "assistant", "timestamp": timestamp,
                "message": { "model": "claude-x", "usage": {} }
            });
            assert_eq!(parse_claude_line(&line.to_string()), None, "{timestamp}");
        }
        assert_eq!(parse_claude_line(r#"{"type":"assistant","x":1e400}"#), None);
        assert_eq!(parse_claude_line(r#"{"type":"\ud800"}"#), None);
        let deep = format!("{}{}", "[".repeat(200), "]".repeat(200));
        assert_eq!(parse_claude_line(&deep), None);
        // A truncated line is just skipped, as in Node.
        assert_eq!(parse_claude_line(r#"{"type":"assistant","#), Some(vec![]));
    }
}

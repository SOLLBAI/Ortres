//! Muse's runtime session usage lines (`packages/provider-muse/src/server/usage.ts`:
//! `museUsageFormat`), decoded as Node's `Entry` schema does.
//!
//! Where Muse keeps them is not ported: `museUsageReader.directories` asks the Muse binary for its
//! home (`MuseUsageHome`), so a summary with a Muse instance stays with Node.
//!
//! `None` means Rust cannot tell what Node reads from the line: JSON `serde_json` rejects but
//! `JSON.parse` reads, and token counts past `Number.MAX_SAFE_INTEGER`.
#![allow(dead_code)]

use serde_json::{Map, Value};

use crate::usage_claude::{parse_json_line, token_count};
use crate::usage_pricing::{UsageSpeed, UsageTokenTotals};
use crate::usage_records::UsageRecord;

/// `museUsageFormat.usageMarkers`.
pub const MUSE_USAGE_MARKERS: [&str; 2] = ["\"model_completed\"", "\"automated_review_completed\""];

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

fn non_empty<'a>(fields: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    fields
        .get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
}

fn object<'a>(fields: &'a Map<String, Value>, key: &str) -> Option<&'a Map<String, Value>> {
    fields.get(key).and_then(Value::as_object)
}

/// `a ?? b ?? c`: the first value that is neither absent nor `null`.
fn coalesce<'a>(usage: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a Value> {
    keys.iter()
        .find_map(|key| usage.get(*key).filter(|value| !value.is_null()))
}

/// `parseRecord`.
pub fn parse_muse_record(parsed: &Value) -> Option<Vec<UsageRecord>> {
    let none = Some(Vec::new());
    let Value::Object(entry) = parsed else {
        return none;
    };
    let number = |key: &str| entry.get(key).and_then(Value::as_f64);
    let literal = |key: &str, value: &str| entry.get(key).and_then(Value::as_str) == Some(value);
    if number("schema_version") != Some(1.0)
        || !matches!(number("payload_schema_version"), Some(version) if version == 1.0 || version == 3.0)
        || !literal("record_type", "event")
        || !literal("payload_type", "runtime.session")
    {
        return none;
    }
    let (Some(id), Some(recorded_at), Some(stream), Some(payload)) = (
        non_empty(entry, "id"),
        number("recorded_at"),
        object(entry, "stream"),
        object(entry, "payload"),
    ) else {
        return none;
    };
    let Some(session_id) = non_empty(stream, "id")
        .filter(|_| stream.get("kind").and_then(Value::as_str) == Some("session"))
    else {
        return none;
    };
    let source_run_record_id = match payload.get("source_run_record_id") {
        None => None,
        Some(Value::String(source)) if !source.is_empty() => Some(source.as_str()),
        Some(_) => return none,
    };
    let Some(event) = object(payload, "event") else {
        return none;
    };
    if !matches!(
        event.get("kind").and_then(Value::as_str),
        Some("model_completed" | "automated_review_completed")
    ) {
        return none;
    }
    let model = match event.get("model") {
        Some(Value::String(model)) if !model.is_empty() => model.as_str(),
        Some(Value::Object(model)) => match non_empty(model, "model_id") {
            Some(model) => model,
            None => return none,
        },
        _ => return none,
    };
    let Some(usage) = object(event, "usage") else {
        return none;
    };
    if recorded_at.fract() != 0.0 || recorded_at.abs() > MAX_SAFE_INTEGER || recorded_at < 0.0 {
        return none;
    }
    let input = token_count(usage.get("input_tokens"))?;
    let cached_input_tokens = input.min(token_count(coalesce(
        usage,
        &["cache_read_tokens", "cached_input_tokens", "cached_tokens"],
    ))?);
    let cache_creation_tokens =
        (input - cached_input_tokens).min(token_count(usage.get("cache_write_tokens"))?);
    let output_tokens = token_count(usage.get("output_tokens"))?;
    let totals = UsageTokenTotals {
        // Muse's cache counters are subsets of input; reasoning is a subset of output.
        uncached_input_tokens: input - cached_input_tokens - cache_creation_tokens,
        cached_input_tokens,
        cache_creation_tokens,
        output_tokens,
        reasoning_tokens: output_tokens.min(token_count(usage.get("reasoning_tokens"))?),
    };
    let total = u128::from(input) + u128::from(output_tokens);
    #[allow(clippy::cast_precision_loss)]
    if total as f64 > MAX_SAFE_INTEGER {
        return None;
    }
    if total == 0 {
        return none;
    }
    // Runtime envelopes can be copied into another session. The source record identifies the
    // inference even when the enclosing envelope has a new id.
    let dedupe_key = serde_json::to_string(&["muse", source_run_record_id.unwrap_or(id)]).ok()?;
    #[allow(clippy::cast_possible_truncation)]
    let timestamp_ms = (recorded_at / 1_000.0).trunc() as i64;
    Some(vec![UsageRecord {
        provider: "muse".to_owned(),
        timestamp_ms,
        model: model.to_owned(),
        rate_model: None,
        session_id: session_id.to_owned(),
        totals,
        cache_creation_1h_tokens: None,
        reported_cost_usd: None,
        speed: UsageSpeed::Standard,
        unresolved_service_tier_turn_id: None,
        dedupe_key: Some(dedupe_key),
    }])
}

/// `museUsageFormat.parseLine`.
pub fn parse_muse_line(line: &str) -> Option<Vec<UsageRecord>> {
    match parse_json_line(line)? {
        Some(parsed) => parse_muse_record(&parsed),
        None => Some(Vec::new()),
    }
}

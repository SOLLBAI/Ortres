//! Grok's `updates.jsonl` usage lines (`packages/provider-grok/src/server/usage.ts`:
//! `parseGrokLine`, `grokUsageFormat`) and where Grok keeps them (`grokUsageReader.directories`).
//!
//! `None` means Rust cannot tell what Node reads from the line, so the file goes to Node: JSON
//! `serde_json` rejects but `JSON.parse` reads, a token count or sum past
//! `Number.MAX_SAFE_INTEGER`, a timestamp that is not a whole number of milliseconds Rust holds,
//! and a `modelUsage` whose key order `Object.entries` would change (an array, or a key that is
//! an array index).
#![allow(dead_code)]

use serde_json::Value;

use crate::usage_claude::{parse_json_line, token_count};
use crate::usage_pricing::{UsageSpeed, UsageTokenTotals};
use crate::usage_records::UsageRecord;

/// `GROK_COST_USD_TICKS_PER_DOLLAR`.
pub const GROK_COST_USD_TICKS_PER_DOLLAR: f64 = 10_000_000_000.0;

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// `grokUsageFormat.usageMarkers`.
pub const GROK_USAGE_MARKERS: [&str; 1] = ["\"turn_completed\""];

/// The one file of a session folder that carries usage.
pub const GROK_USAGE_FILE_NAME: &str = "updates.jsonl";

/// `typeof value === "object" && value !== null`.
fn is_object(value: &Value) -> bool {
    value.is_object() || value.is_array()
}

/// `grokCostTicksToUsd`.
fn cost_ticks_to_usd(ticks: Option<f64>) -> Option<f64> {
    ticks
        .filter(|ticks| *ticks >= 0.0)
        .map(|ticks| ticks / GROK_COST_USD_TICKS_PER_DOLLAR)
}

/// `GrokUsageTotals`.
#[derive(Debug, Clone, Copy)]
struct GrokTotals {
    input: u64,
    output: u64,
    cached_read: u64,
    cache_creation: u64,
    reasoning: u64,
    cost_usd_ticks: Option<f64>,
}

/// `readGrokUsageTotals` on a value already known to be an object; `None` hands back.
fn read_totals(record: &Value) -> Option<GrokTotals> {
    Some(GrokTotals {
        input: token_count(record.get("inputTokens"))?,
        output: token_count(record.get("outputTokens"))?,
        cached_read: token_count(record.get("cachedReadTokens"))?,
        cache_creation: token_count(record.get("cacheCreationTokens"))?,
        reasoning: token_count(record.get("reasoningTokens"))?,
        // Any finite number, negative and fractional ones included.
        cost_usd_ticks: record.get("costUsdTicks").and_then(Value::as_f64),
    })
}

/// `grokTotalsToUsage`: Grok's `inputTokens` include the cached part, as Codex's do.
fn to_usage(totals: &GrokTotals) -> UsageTokenTotals {
    let uncached = i128::from(totals.input)
        - i128::from(totals.cached_read)
        - i128::from(totals.cache_creation);
    UsageTokenTotals {
        uncached_input_tokens: u64::try_from(uncached.max(0)).unwrap_or(0),
        cached_input_tokens: totals.cached_read,
        cache_creation_tokens: totals.cache_creation,
        output_tokens: totals.output,
        reasoning_tokens: totals.output.min(totals.reasoning),
    }
}

/// `totalTokens`; `None` past `MAX_SAFE_INTEGER`, where JS sums lose digits.
fn total_tokens(totals: &UsageTokenTotals) -> Option<u64> {
    let sum = u128::from(totals.uncached_input_tokens)
        + u128::from(totals.cached_input_tokens)
        + u128::from(totals.cache_creation_tokens)
        + u128::from(totals.output_tokens);
    #[allow(clippy::cast_precision_loss)]
    (sum as f64 <= MAX_SAFE_INTEGER).then(|| u64::try_from(sum).unwrap_or(0))
}

/// A whole-millisecond timestamp Rust holds; `None` hands back.
fn whole_ms(value: f64) -> Option<i64> {
    #[allow(clippy::cast_possible_truncation)]
    (value.fract() == 0.0 && value.abs() <= MAX_SAFE_INTEGER).then_some(value as i64)
}

/// Whether `Object.entries` lists `key` before the insertion-ordered keys.
fn is_array_index(key: &str) -> bool {
    !key.is_empty()
        && key.bytes().all(|byte| byte.is_ascii_digit())
        && (key == "0" || !key.starts_with('0'))
        && key
            .parse::<u64>()
            .is_ok_and(|index| index < u64::from(u32::MAX))
}

/// `parseGrokLine`.
pub fn parse_grok_line(line: &str) -> Option<Vec<UsageRecord>> {
    match parse_json_line(line)? {
        Some(parsed) => parse_grok_record(&parsed),
        None => Some(Vec::new()),
    }
}

fn record(
    timestamp_ms: i64,
    model: &str,
    session_id: &str,
    totals: UsageTokenTotals,
    reported_cost_usd: Option<f64>,
    dedupe_key: Option<String>,
) -> UsageRecord {
    UsageRecord {
        provider: "grok".to_owned(),
        timestamp_ms,
        model: model.to_owned(),
        rate_model: None,
        session_id: session_id.to_owned(),
        totals,
        cache_creation_1h_tokens: None,
        reported_cost_usd,
        speed: UsageSpeed::Standard,
        unresolved_service_tier_turn_id: None,
        dedupe_key,
    }
}

/// `parseGrokRecord`.
pub fn parse_grok_record(parsed: &Value) -> Option<Vec<UsageRecord>> {
    let none = Some(Vec::new());
    let Some(params) = parsed.get("params").filter(|params| is_object(params)) else {
        return none;
    };
    let Some(update) = params.get("update").filter(|update| is_object(update)) else {
        return none;
    };
    if update.get("sessionUpdate").and_then(Value::as_str) != Some("turn_completed") {
        return none;
    }
    let Some(usage) = update.get("usage").filter(|usage| is_object(usage)) else {
        return none;
    };
    let session_id = params
        .get("sessionId")
        .and_then(Value::as_str)
        .unwrap_or("");
    // T3's prompt ids restart with each Grok process, so a resumed session reuses them.
    let prompt_id = update.get("prompt_id").and_then(Value::as_str);

    let agent_timestamp = params
        .get("_meta")
        .filter(|meta| is_object(meta))
        .and_then(|meta| meta.get("agentTimestampMs"))
        .and_then(Value::as_f64);
    let timestamp = match agent_timestamp {
        Some(timestamp) => Some(timestamp),
        None => parsed
            .get("timestamp")
            .and_then(Value::as_f64)
            .map(|timestamp| {
                if timestamp > 1e12 {
                    timestamp
                } else {
                    timestamp * 1000.0
                }
            }),
    };
    let Some(timestamp) = timestamp else {
        return none;
    };
    let timestamp_ms = whole_ms(timestamp)?;

    let top_level = read_totals(usage)?;
    let mut entries: Vec<(&str, GrokTotals)> = Vec::new();
    match usage.get("modelUsage") {
        Some(Value::Object(models)) => {
            if models.keys().any(|key| is_array_index(key)) {
                return None;
            }
            for (model, raw) in models {
                if model.is_empty() || !is_object(raw) {
                    continue;
                }
                entries.push((model, read_totals(raw)?));
            }
        }
        Some(Value::Array(_)) => return None,
        _ => {}
    }

    if entries.is_empty() {
        let totals = to_usage(&top_level);
        if total_tokens(&totals)? == 0 {
            return none;
        }
        // No prompt id means two same-second updates cannot be told apart.
        let dedupe_key =
            prompt_id.map(|prompt| format!("{session_id}:{prompt}:{timestamp_ms}:grok"));
        return Some(vec![record(
            timestamp_ms,
            "grok",
            session_id,
            totals,
            cost_ticks_to_usd(top_level.cost_usd_ticks),
            dedupe_key,
        )]);
    }

    let top_level_cost = cost_ticks_to_usd(top_level.cost_usd_ticks);
    let mut used_ticked_cost = 0.0;
    let mut unticked_denominator: u64 = 0;
    for (_, totals) in &entries {
        let tokens = total_tokens(&to_usage(totals))?;
        if tokens == 0 {
            continue;
        }
        if totals.cost_usd_ticks.is_some() {
            used_ticked_cost += cost_ticks_to_usd(totals.cost_usd_ticks).unwrap_or(0.0);
        } else {
            unticked_denominator += tokens;
            #[allow(clippy::cast_precision_loss)]
            if unticked_denominator as f64 > MAX_SAFE_INTEGER {
                return None;
            }
        }
    }
    let remaining_cost = top_level_cost.map(|cost| (cost - used_ticked_cost).max(0.0));

    let mut records = Vec::new();
    for (model, raw) in &entries {
        let totals = to_usage(raw);
        let tokens = total_tokens(&totals)?;
        if tokens == 0 {
            continue;
        }
        let mut reported_cost = cost_ticks_to_usd(raw.cost_usd_ticks);
        if reported_cost.is_none()
            && let Some(remaining) = remaining_cost
            && unticked_denominator > 0
        {
            #[allow(clippy::cast_precision_loss)]
            let share = tokens as f64 / unticked_denominator as f64;
            reported_cost = Some(remaining * share);
        }
        let dedupe_key =
            prompt_id.map(|prompt| format!("{session_id}:{prompt}:{timestamp_ms}:{model}"));
        records.push(record(
            timestamp_ms,
            model,
            session_id,
            totals,
            reported_cost,
            dedupe_key,
        ));
    }
    Some(records)
}

/// `grokUsageReader.directories`: `<home>/sessions`, read for `updates.jsonl` only, where `home`
/// is the trimmed `GROK_HOME` or `<home directory>/.grok`, with `~` expanded. `None` hands back:
/// a home Rust cannot resolve without the process cwd.
pub fn grok_usage_directories(grok_home: Option<&str>, home_directory: &str) -> Option<String> {
    let configured = grok_home
        .map(|home| home.trim_matches(crate::list_folders::is_js_space))
        .filter(|home| !home.is_empty());
    let home = match configured {
        Some(home) => home.to_owned(),
        None => node_join(home_directory, ".grok")?,
    };
    let home = ortres_paths::expand_home_path(&home, home_directory);
    crate::usage_transcript::resolve_under(&home, "sessions")
}

/// `path.join(dir, name)` for an absolute `dir`; `None` hands back.
fn node_join(dir: &str, name: &str) -> Option<String> {
    crate::usage_transcript::resolve_under(dir, name)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
#[path = "usage_drivers_tests.rs"]
mod tests;

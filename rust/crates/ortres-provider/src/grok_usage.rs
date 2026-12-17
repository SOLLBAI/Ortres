use serde_json::Value;

use crate::usage_record::{
    UsageProviderKind, UsageRecord, UsageSpeed, UsageTokenTotals, token_count, total_tokens,
};

pub const GROK_COST_USD_TICKS_PER_DOLLAR: f64 = 10_000_000_000.0;

#[derive(Debug, Clone, Copy)]
struct GrokUsageTotals {
    input_tokens: u64,
    output_tokens: u64,
    cached_read_tokens: u64,
    cache_creation_tokens: u64,
    reasoning_tokens: u64,
    cost_usd_ticks: Option<f64>,
}

fn object_or_array(value: &Value) -> bool {
    value.is_object() || value.is_array()
}

fn finite_number(value: Option<&Value>) -> Option<f64> {
    value
        .and_then(Value::as_f64)
        .filter(|number| number.is_finite())
}

fn grok_cost_ticks_to_usd(ticks: Option<f64>) -> Option<f64> {
    match ticks {
        Some(ticks) if ticks.is_finite() && ticks >= 0.0 => {
            Some(ticks / GROK_COST_USD_TICKS_PER_DOLLAR)
        }
        _ => None,
    }
}

fn read_grok_usage_totals(value: &Value) -> Option<GrokUsageTotals> {
    if !object_or_array(value) {
        return None;
    }
    Some(GrokUsageTotals {
        input_tokens: token_count(value.get("inputTokens")),
        output_tokens: token_count(value.get("outputTokens")),
        cached_read_tokens: token_count(value.get("cachedReadTokens")),
        cache_creation_tokens: token_count(value.get("cacheCreationTokens")),
        reasoning_tokens: token_count(value.get("reasoningTokens")),
        cost_usd_ticks: finite_number(value.get("costUsdTicks")),
    })
}

fn grok_totals_to_usage(totals: &GrokUsageTotals) -> UsageTokenTotals {
    // Grok reports `inputTokens` inclusive of the cached portion, matching Codex.
    UsageTokenTotals {
        uncached_input_tokens: totals
            .input_tokens
            .saturating_sub(totals.cached_read_tokens)
            .saturating_sub(totals.cache_creation_tokens),
        cached_input_tokens: totals.cached_read_tokens,
        cache_creation_tokens: totals.cache_creation_tokens,
        output_tokens: totals.output_tokens,
        reasoning_tokens: totals.output_tokens.min(totals.reasoning_tokens),
    }
}

/// `parseGrokLine`: one line of updates.jsonl. Bad JSON or a non-usage line gives an empty Vec.
pub fn parse_grok_line(line: &str) -> Vec<UsageRecord> {
    match serde_json::from_str::<Value>(line) {
        Ok(parsed) => parse_grok_record(&parsed),
        Err(_) => Vec::new(),
    }
}

/// `parseGrokRecord`: the same, for an already parsed value.
pub fn parse_grok_record(parsed: &Value) -> Vec<UsageRecord> {
    let Some(params) = parsed.get("params").filter(|value| object_or_array(value)) else {
        return Vec::new();
    };
    let Some(update) = params.get("update").filter(|value| object_or_array(value)) else {
        return Vec::new();
    };
    if update.get("sessionUpdate").and_then(Value::as_str) != Some("turn_completed") {
        return Vec::new();
    }
    let Some(usage) = update.get("usage").filter(|value| object_or_array(value)) else {
        return Vec::new();
    };

    let session_id = params
        .get("sessionId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    // T3's prompt ids restart with each Grok process, so a resumed session reuses them.
    let prompt_id = update
        .get("prompt_id")
        .and_then(Value::as_str)
        .map(str::to_string);

    let mut timestamp_ms: Option<f64> = None;
    if let Some(meta) = params.get("_meta").filter(|value| object_or_array(value)) {
        timestamp_ms = finite_number(meta.get("agentTimestampMs"));
    }
    if timestamp_ms.is_none() {
        timestamp_ms = finite_number(parsed.get("timestamp")).map(|timestamp| {
            if timestamp > 1e12 {
                timestamp
            } else {
                timestamp * 1000.0
            }
        });
    }
    let Some(timestamp_ms) = timestamp_ms else {
        return Vec::new();
    };

    let Some(top_level) = read_grok_usage_totals(usage) else {
        return Vec::new();
    };

    let mut model_entries: Vec<(String, GrokUsageTotals)> = Vec::new();
    if let Some(model_usage) = usage.get("modelUsage") {
        if let Some(map) = model_usage.as_object() {
            for (model, raw) in map {
                if model.is_empty() {
                    continue;
                }
                let Some(totals) = read_grok_usage_totals(raw) else {
                    continue;
                };
                model_entries.push((model.clone(), totals));
            }
        } else if let Some(elements) = model_usage.as_array() {
            for (index, raw) in elements.iter().enumerate() {
                let Some(totals) = read_grok_usage_totals(raw) else {
                    continue;
                };
                model_entries.push((index.to_string(), totals));
            }
        }
    }

    if model_entries.is_empty() {
        let totals = grok_totals_to_usage(&top_level);
        if total_tokens(&totals) == 0 {
            return Vec::new();
        }
        return vec![UsageRecord {
            provider: UsageProviderKind::Grok,
            timestamp_ms,
            model: "grok".to_string(),
            rate_model: None,
            session_id: session_id.clone(),
            totals,
            cache_creation_1h_tokens: None,
            reported_cost_usd: grok_cost_ticks_to_usd(top_level.cost_usd_ticks),
            speed: UsageSpeed::Standard,
            unresolved_service_tier_turn_id: None,
            // No prompt id means we cannot tell two same-second updates apart.
            dedupe_key: prompt_id
                .as_ref()
                .map(|prompt| format!("{session_id}:{prompt}:{timestamp_ms}:grok")),
        }];
    }

    let top_level_cost_usd = grok_cost_ticks_to_usd(top_level.cost_usd_ticks);
    let mut used_ticked_cost_usd = 0.0_f64;
    let mut unticked_token_denominator = 0.0_f64;
    for (_, totals) in &model_entries {
        let tokens = total_tokens(&grok_totals_to_usage(totals));
        if tokens == 0 {
            continue;
        }
        if totals.cost_usd_ticks.is_some() {
            used_ticked_cost_usd += grok_cost_ticks_to_usd(totals.cost_usd_ticks).unwrap_or(0.0);
        } else {
            unticked_token_denominator += tokens as f64;
        }
    }
    let remaining_cost_usd = top_level_cost_usd.map(|cost| (cost - used_ticked_cost_usd).max(0.0));

    let mut results = Vec::new();
    for (model, entry_totals) in &model_entries {
        let totals = grok_totals_to_usage(entry_totals);
        let tokens = total_tokens(&totals);
        if tokens == 0 {
            continue;
        }

        let mut reported_cost_usd = grok_cost_ticks_to_usd(entry_totals.cost_usd_ticks);
        if reported_cost_usd.is_none()
            && unticked_token_denominator > 0.0
            && let Some(remaining) = remaining_cost_usd
        {
            reported_cost_usd = Some(remaining * (tokens as f64 / unticked_token_denominator));
        }

        results.push(UsageRecord {
            provider: UsageProviderKind::Grok,
            timestamp_ms,
            model: model.clone(),
            rate_model: None,
            session_id: session_id.clone(),
            totals,
            cache_creation_1h_tokens: None,
            reported_cost_usd,
            speed: UsageSpeed::Standard,
            unresolved_service_tier_turn_id: None,
            dedupe_key: prompt_id
                .as_ref()
                .map(|prompt| format!("{session_id}:{prompt}:{timestamp_ms}:{model}")),
        });
    }
    results
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    fn usage_line(usage: Value) -> String {
        json!({
            "timestamp": 1786372566_i64,
            "method": "_x.ai/session/update",
            "params": {
                "sessionId": "s1",
                "update": {
                    "sessionUpdate": "turn_completed",
                    "prompt_id": "p1",
                    "usage": usage
                },
                "_meta": { "agentTimestampMs": 1786372566485_i64 }
            }
        })
        .to_string()
    }

    fn totals(
        uncached_input_tokens: u64,
        cached_input_tokens: u64,
        cache_creation_tokens: u64,
        output_tokens: u64,
        reasoning_tokens: u64,
    ) -> UsageTokenTotals {
        UsageTokenTotals {
            uncached_input_tokens,
            cached_input_tokens,
            cache_creation_tokens,
            output_tokens,
            reasoning_tokens,
        }
    }

    fn record(
        model: &str,
        timestamp_ms: f64,
        session_id: &str,
        totals: UsageTokenTotals,
        reported_cost_usd: Option<f64>,
        dedupe_key: Option<&str>,
    ) -> UsageRecord {
        UsageRecord {
            provider: UsageProviderKind::Grok,
            timestamp_ms,
            model: model.to_string(),
            rate_model: None,
            session_id: session_id.to_string(),
            totals,
            cache_creation_1h_tokens: None,
            reported_cost_usd,
            speed: UsageSpeed::Standard,
            unresolved_service_tier_turn_id: None,
            dedupe_key: dedupe_key.map(str::to_string),
        }
    }

    #[test]
    fn parses_one_model_with_cost() {
        let fields = json!({
            "inputTokens": 20272,
            "outputTokens": 272,
            "cachedReadTokens": 11264,
            "cacheCreationTokens": 0,
            "reasoningTokens": 180,
            "costUsdTicks": 230272000
        });
        let usage = json!({
            "inputTokens": 20272,
            "outputTokens": 272,
            "cachedReadTokens": 11264,
            "cacheCreationTokens": 0,
            "reasoningTokens": 180,
            "costUsdTicks": 230272000,
            "modelUsage": { "grok-4.5-build": fields }
        });
        assert_eq!(
            parse_grok_line(&usage_line(usage)),
            vec![record(
                "grok-4.5-build",
                1786372566485.0,
                "s1",
                totals(9008, 11264, 0, 272, 180),
                Some(0.0230272),
                Some("s1:p1:1786372566485:grok-4.5-build"),
            )]
        );
    }

    #[test]
    fn aggregates_without_model_usage() {
        let usage = json!({
            "inputTokens": 1000,
            "outputTokens": 10,
            "cachedReadTokens": 100,
            "cacheCreationTokens": 50,
            "reasoningTokens": 30,
            "costUsdTicks": 230272000
        });
        assert_eq!(
            parse_grok_line(&usage_line(usage)),
            vec![record(
                "grok",
                1786372566485.0,
                "s1",
                totals(850, 100, 50, 10, 10),
                Some(0.0230272),
                Some("s1:p1:1786372566485:grok"),
            )]
        );
    }

    #[test]
    fn splits_cost_across_models() {
        let usage = json!({
            "costUsdTicks": 10000000000_i64,
            "modelUsage": {
                "grok-4.5": { "inputTokens": 300, "outputTokens": 0, "costUsdTicks": 4000000000_i64 },
                "grok-composer-2.5-fast": { "inputTokens": 100, "outputTokens": 0 },
                "grok-mini": { "inputTokens": 200, "outputTokens": 7 },
                "": { "inputTokens": 5 },
                "bad": 3,
                "zero": { "inputTokens": 0 }
            }
        });
        assert_eq!(
            parse_grok_line(&usage_line(usage)),
            vec![
                record(
                    "grok-4.5",
                    1786372566485.0,
                    "s1",
                    totals(300, 0, 0, 0, 0),
                    Some(0.4),
                    Some("s1:p1:1786372566485:grok-4.5"),
                ),
                record(
                    "grok-composer-2.5-fast",
                    1786372566485.0,
                    "s1",
                    totals(100, 0, 0, 0, 0),
                    Some(0.19543973941368076),
                    Some("s1:p1:1786372566485:grok-composer-2.5-fast"),
                ),
                record(
                    "grok-mini",
                    1786372566485.0,
                    "s1",
                    totals(200, 0, 0, 7, 0),
                    Some(0.40456026058631916),
                    Some("s1:p1:1786372566485:grok-mini"),
                ),
            ]
        );
    }

    #[test]
    fn parses_seconds_without_meta_or_prompt_id() {
        let line = json!({
            "timestamp": 1786372566_i64,
            "method": "_x.ai/session/update",
            "params": {
                "sessionId": "s1",
                "update": {
                    "sessionUpdate": "turn_completed",
                    "usage": {
                        "inputTokens": 10,
                        "outputTokens": 2,
                        "modelUsage": {
                            "grok-4.5": { "inputTokens": 10, "outputTokens": 2 }
                        }
                    }
                }
            }
        })
        .to_string();
        assert_eq!(
            parse_grok_line(&line),
            vec![record(
                "grok-4.5",
                1786372566000.0,
                "s1",
                totals(10, 0, 0, 2, 0),
                None,
                None,
            )]
        );
    }

    #[test]
    fn keeps_milliseconds_and_ignores_bad_meta() {
        let line = json!({
            "timestamp": 1786372566123_i64,
            "method": "_x.ai/session/update",
            "params": {
                "sessionId": "s1",
                "update": {
                    "sessionUpdate": "turn_completed",
                    "prompt_id": "p1",
                    "usage": {
                        "inputTokens": 10.9,
                        "outputTokens": 2,
                        "reasoningTokens": 9,
                        "modelUsage": {}
                    }
                },
                "_meta": { "agentTimestampMs": "x" }
            }
        })
        .to_string();
        assert_eq!(
            parse_grok_line(&line),
            vec![record(
                "grok",
                1786372566123.0,
                "s1",
                totals(10, 0, 0, 2, 2),
                None,
                Some("s1:p1:1786372566123:grok"),
            )]
        );
    }

    #[test]
    fn ignores_non_usage_and_empty_lines() {
        assert!(parse_grok_line("not json").is_empty());
        assert!(parse_grok_line(
            r#"{"params":{"sessionId":"s","update":{"sessionUpdate":"turn_completed","usage":{"inputTokens":1}}}}"#
        )
        .is_empty());
        assert!(parse_grok_line(&usage_line(json!({ "inputTokens": 0 }))).is_empty());
        assert!(parse_grok_line(&usage_line(json!(5))).is_empty());
        assert!(parse_grok_record(&json!(5)).is_empty());
    }

    #[test]
    fn ignores_negative_ticks_and_cached_above_input() {
        let fields = json!({
            "inputTokens": 100,
            "cachedReadTokens": 80,
            "cacheCreationTokens": 40,
            "outputTokens": 5,
            "costUsdTicks": -1
        });
        let usage = json!({
            "inputTokens": 100,
            "cachedReadTokens": 80,
            "cacheCreationTokens": 40,
            "outputTokens": 5,
            "costUsdTicks": -1,
            "modelUsage": { "m": fields }
        });
        assert_eq!(
            parse_grok_line(&usage_line(usage)),
            vec![record(
                "m",
                1786372566485.0,
                "s1",
                totals(0, 80, 40, 5, 0),
                None,
                Some("s1:p1:1786372566485:m"),
            )]
        );
    }

    #[test]
    fn array_model_usage_uses_index_as_model() {
        let usage = json!({
            "inputTokens": 5,
            "outputTokens": 1,
            "modelUsage": [{ "inputTokens": 5, "outputTokens": 1 }]
        });
        assert_eq!(
            parse_grok_line(&usage_line(usage)),
            vec![record(
                "0",
                1786372566485.0,
                "s1",
                totals(5, 0, 0, 1, 0),
                None,
                Some("s1:p1:1786372566485:0"),
            )]
        );
    }
}

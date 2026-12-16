use serde_json::{Map, Value};

use crate::usage_record::{
    UsageProviderKind, UsageRecord, UsageSpeed, UsageTokenTotals, token_count, total_tokens,
};

/// The `fallback` argument of `parseOpenCodeMessage`. Empty strings count as "not given".
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OpenCodeMessageFallback {
    pub id: Option<String>,
    pub session_id: Option<String>,
    pub timestamp_ms: Option<f64>,
}

const LITELLM_PREFIXES: [(&str, &str); 1] = [("opencode-go", "opencode_go")];
const OPENCODE_GATEWAYS: [&str; 2] = ["opencode", "opencode-go"];

fn object(value: Option<&Value>) -> Option<&Map<String, Value>> {
    value.and_then(Value::as_object)
}

fn field<'a>(map: Option<&'a Map<String, Value>>, key: &str) -> Option<&'a Value> {
    map.and_then(|map| map.get(key))
}

fn text(value: Option<&Value>) -> &str {
    value.and_then(Value::as_str).unwrap_or("")
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.filter(|value| !value.is_empty())
}

/// `parseOpenCodeMessage`.
pub fn parse_opencode_message(
    source: &str,
    fallback: &OpenCodeMessageFallback,
) -> Option<UsageRecord> {
    let parsed: Value = serde_json::from_str(source).ok()?;
    let message = object(Some(&parsed))?;
    if let Some(role) = message.get("role")
        && role.as_str() != Some("assistant")
    {
        return None;
    }

    let usage = object(message.get("tokens"));
    let cache = object(field(usage, "cache"));
    let model_ref = object(message.get("model"));

    let model = [
        text(field(model_ref, "id")),
        text(field(model_ref, "modelID")),
        text(message.get("modelID")),
    ]
    .into_iter()
    .find(|value| !value.is_empty())
    .unwrap_or("");
    let provider_id = [
        text(field(model_ref, "providerID")),
        text(message.get("providerID")),
    ]
    .into_iter()
    .find(|value| !value.is_empty())
    .unwrap_or("");

    let time = object(message.get("time"));
    let timestamp_ms = match field(time, "created") {
        Some(created) if !created.is_null() => {
            created.as_f64().filter(|timestamp| timestamp.is_finite())
        }
        _ => fallback
            .timestamp_ms
            .filter(|timestamp| timestamp.is_finite()),
    };
    if model.is_empty() {
        return None;
    }
    let timestamp_ms = timestamp_ms?;

    let reasoning_tokens = token_count(field(usage, "reasoning"));
    let totals = UsageTokenTotals {
        uncached_input_tokens: token_count(field(usage, "input")),
        cached_input_tokens: token_count(field(cache, "read")),
        cache_creation_tokens: token_count(field(cache, "write")),
        output_tokens: token_count(field(usage, "output")).saturating_add(reasoning_tokens),
        reasoning_tokens,
    };
    if total_tokens(&totals) == 0 {
        return None;
    }

    let id = match non_empty(fallback.id.as_deref()) {
        Some(id) => id.to_string(),
        None => text(message.get("id")).to_string(),
    };
    let session_id = match non_empty(fallback.session_id.as_deref()) {
        Some(session_id) => session_id.to_string(),
        None => text(message.get("sessionID")).to_string(),
    };

    let prefix = LITELLM_PREFIXES
        .iter()
        .find(|(gateway, _)| *gateway == provider_id)
        .map(|(_, prefix)| *prefix);
    let rate_model = prefix
        .filter(|_| !model.contains('/'))
        .map(|prefix| format!("{prefix}/{model}"));

    let free = OPENCODE_GATEWAYS.contains(&provider_id) && model.ends_with("-free");
    let reported_cost_usd = match message.get("cost").and_then(Value::as_f64) {
        Some(cost) if cost.is_finite() && (cost > 0.0 || (free && cost == 0.0)) => Some(cost),
        _ => None,
    };

    Some(UsageRecord {
        provider: UsageProviderKind::Opencode,
        timestamp_ms,
        model: model.to_string(),
        rate_model,
        session_id,
        totals,
        cache_creation_1h_tokens: None,
        reported_cost_usd,
        speed: UsageSpeed::Standard,
        unresolved_service_tier_turn_id: None,
        dedupe_key: non_empty(Some(id.as_str())).map(|id| format!("opencode:{id}")),
    })
}

/// `/^opencode(?:-[a-zA-Z0-9_-]+)?\.db$/` on a file name.
pub fn is_opencode_database_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("opencode") else {
        return false;
    };
    let Some(middle) = rest.strip_suffix(".db") else {
        return false;
    };
    if middle.is_empty() {
        return true;
    }
    let Some(suffix) = middle.strip_prefix('-') else {
        return false;
    };
    !suffix.is_empty()
        && suffix
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    fn fb() -> OpenCodeMessageFallback {
        OpenCodeMessageFallback::default()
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
        rate_model: Option<&str>,
        session_id: &str,
        timestamp_ms: f64,
        totals: UsageTokenTotals,
        reported_cost_usd: Option<f64>,
        dedupe_key: Option<&str>,
    ) -> UsageRecord {
        UsageRecord {
            provider: UsageProviderKind::Opencode,
            timestamp_ms,
            model: model.to_string(),
            rate_model: rate_model.map(str::to_string),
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
    fn parses_plain_assistant_message() {
        let source = json!({
            "id": "msg_1",
            "sessionID": "ses_1",
            "role": "assistant",
            "modelID": "claude-sonnet-4-5",
            "providerID": "anthropic",
            "time": { "created": 1760000000000_i64, "completed": 1760000001000_i64 },
            "cost": 0.0123,
            "tokens": {
                "input": 1200,
                "output": 300,
                "reasoning": 50,
                "cache": { "read": 4000, "write": 200 }
            }
        })
        .to_string();
        assert_eq!(
            parse_opencode_message(&source, &fb()),
            Some(record(
                "claude-sonnet-4-5",
                None,
                "ses_1",
                1760000000000.0,
                totals(1200, 4000, 200, 350, 50),
                Some(0.0123),
                Some("opencode:msg_1"),
            ))
        );
    }

    #[test]
    fn uses_fallback_id_session_and_free_gateway_rate_model() {
        let source = json!({
            "role": "assistant",
            "model": { "providerID": "opencode-go", "id": "kimi-k2-free" },
            "time": { "created": 1760000000000_i64 },
            "cost": 0,
            "tokens": { "input": 10, "output": 5 }
        })
        .to_string();
        let fallback = OpenCodeMessageFallback {
            id: Some("row-7".to_string()),
            session_id: Some("ses_db".to_string()),
            timestamp_ms: None,
        };
        assert_eq!(
            parse_opencode_message(&source, &fallback),
            Some(record(
                "kimi-k2-free",
                Some("opencode_go/kimi-k2-free"),
                "ses_db",
                1760000000000.0,
                totals(10, 0, 0, 5, 0),
                Some(0.0),
                Some("opencode:row-7"),
            ))
        );
    }

    #[test]
    fn uses_fallback_timestamp_and_skips_slashed_rate_model() {
        let source = json!({
            "role": "assistant",
            "model": { "providerID": "opencode-go", "modelID": "glm/4.6" },
            "cost": 0,
            "tokens": { "input": 10 }
        })
        .to_string();
        let fallback = OpenCodeMessageFallback {
            id: None,
            session_id: None,
            timestamp_ms: Some(1760000000500.0),
        };
        assert_eq!(
            parse_opencode_message(&source, &fallback),
            Some(record(
                "glm/4.6",
                None,
                "",
                1760000000500.0,
                totals(10, 0, 0, 0, 0),
                None,
                None,
            ))
        );
    }

    #[test]
    fn rejects_non_assistant_bad_json_missing_time_and_empty_totals() {
        let user = json!({
            "role": "user",
            "modelID": "m",
            "time": { "created": 1 },
            "tokens": { "input": 5 }
        })
        .to_string();
        assert_eq!(parse_opencode_message(&user, &fb()), None);
        assert_eq!(parse_opencode_message("\"{\"", &fb()), None);

        let string_created = json!({
            "modelID": "m",
            "time": { "created": "1" },
            "tokens": { "input": 5 }
        })
        .to_string();
        let fallback = OpenCodeMessageFallback {
            timestamp_ms: Some(9.0),
            ..OpenCodeMessageFallback::default()
        };
        assert_eq!(parse_opencode_message(&string_created, &fallback), None);

        let empty_tokens = json!({
            "modelID": "m",
            "time": { "created": 1 },
            "tokens": {}
        })
        .to_string();
        assert_eq!(parse_opencode_message(&empty_tokens, &fb()), None);

        let empty_model = json!({
            "modelID": "",
            "time": { "created": 1 },
            "tokens": { "input": 1 }
        })
        .to_string();
        assert_eq!(parse_opencode_message(&empty_model, &fb()), None);
    }

    #[test]
    fn truncates_tokens_and_only_zero_costs_free_gateway_models() {
        let free = json!({
            "modelID": "big-pickle-free",
            "providerID": "opencode",
            "time": { "created": 5 },
            "cost": 0,
            "tokens": { "input": 3.7, "output": -2, "reasoning": 2 }
        })
        .to_string();
        assert_eq!(
            parse_opencode_message(&free, &fb()),
            Some(record(
                "big-pickle-free",
                None,
                "",
                5.0,
                totals(3, 0, 0, 2, 2),
                Some(0.0),
                None,
            ))
        );

        let other_gateway = json!({
            "modelID": "x-free",
            "providerID": "openrouter",
            "time": { "created": 5 },
            "cost": 0,
            "tokens": { "input": 3 }
        })
        .to_string();
        assert_eq!(
            parse_opencode_message(&other_gateway, &fb()),
            Some(record(
                "x-free",
                None,
                "",
                5.0,
                totals(3, 0, 0, 0, 0),
                None,
                None,
            ))
        );
    }

    #[test]
    fn treats_empty_fallback_strings_as_not_given_and_null_created_as_missing() {
        let source = json!({
            "id": "msg_1",
            "sessionID": "ses_1",
            "time": { "created": null },
            "modelID": "m",
            "tokens": { "input": 1 }
        })
        .to_string();
        let fallback = OpenCodeMessageFallback {
            id: Some(String::new()),
            session_id: Some(String::new()),
            timestamp_ms: Some(12.0),
        };
        assert_eq!(
            parse_opencode_message(&source, &fallback),
            Some(record(
                "m",
                None,
                "ses_1",
                12.0,
                totals(1, 0, 0, 0, 0),
                None,
                Some("opencode:msg_1"),
            ))
        );
    }

    #[test]
    fn recognizes_opencode_database_names() {
        for name in [
            "opencode.db",
            "opencode-dev.db",
            "opencode-Dev_2-x.db",
            "opencode--.db",
        ] {
            assert!(is_opencode_database_name(name), "{name}");
        }
        for name in [
            "opencode-.db",
            "opencode.db-wal",
            "opencode-a.b.db",
            "xopencode.db",
            "opencode-\u{e9}.db",
        ] {
            assert!(!is_opencode_database_name(name), "{name}");
        }
    }
}

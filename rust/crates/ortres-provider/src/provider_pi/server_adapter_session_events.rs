#![allow(dead_code)]

//! Prompt rejection texts and token counts of the adapter in `server_adapter/`.

use crate::server_rpc::pi_record_number;
use serde_json::{Value, json};

/// `PI_UNSOLICITED_ACTIVITY_ERROR` (line 108–109).
pub const PI_UNSOLICITED_ACTIVITY_ERROR: &str = "Pi started agent work outside an active T3 turn. The session was stopped to prevent invisible tool execution.";

/// `PI_COMPACTING_PROMPT_REJECTION` (line 448).
pub const PI_COMPACTING_PROMPT_REJECTION: &str =
    "Cannot submit a prompt while compaction is in progress";

/// `nonNegativeInteger` (lines 951–954).
pub fn non_negative_integer(input: &Value, key: &str) -> Option<i64> {
    pi_record_number(input, key).map(|value| value.max(0.0) as i64)
}

/// `PiMessageTokenUsage` (lines 368–371, 957–973): Pi counts uncached input,
/// cache reads and cache writes separately; input includes all three.
pub fn pi_message_token_usage(usage: &Value) -> Value {
    let uncached = non_negative_integer(usage, "input");
    let cached = non_negative_integer(usage, "cacheRead");
    let output = non_negative_integer(usage, "output");
    let mut result = serde_json::Map::new();
    if let Some(uncached) = uncached {
        result.insert(
            "inputTokens".to_string(),
            json!(
                uncached
                    + cached.unwrap_or(0)
                    + non_negative_integer(usage, "cacheWrite").unwrap_or(0)
            ),
        );
    }
    if let Some(cached) = cached {
        result.insert("cachedInputTokens".to_string(), json!(cached));
    }
    if let Some(output) = output {
        result.insert("outputTokens".to_string(), json!(output));
    }
    Value::Object(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // TS: piMessageTokenUsage combines cached tokens into input (lines 957-973).
    #[test]
    fn token_usage_combines_cached_input() {
        let usage = json!({"input": 100, "cacheRead": 40, "cacheWrite": 10, "output": 25});
        assert_eq!(
            pi_message_token_usage(&usage),
            json!({"inputTokens": 150, "cachedInputTokens": 40, "outputTokens": 25})
        );
        assert_eq!(pi_message_token_usage(&json!({})), json!({}));
        assert_eq!(non_negative_integer(&json!({"n": -3.7}), "n"), Some(0));
        assert_eq!(non_negative_integer(&json!({"n": "x"}), "n"), None);
    }
}

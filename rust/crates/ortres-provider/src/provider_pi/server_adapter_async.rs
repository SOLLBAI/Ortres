#![allow(dead_code)]

//! Snapshots of `pi-subagents` background runs.

use serde_json::Value;

/// `PI_SUBAGENT_ASYNC_PREFIX` (line 102).
pub const PI_SUBAGENT_ASYNC_PREFIX: &str = "PI_SUBAGENT_ASYNC_JSON:";

/// `decodePiJson` (line 103): JSON-string decode or nothing.
pub fn decode_pi_json(text: &str) -> Option<Value> {
    serde_json::from_str(text).ok()
}

/// `piAsyncSubagentStatus` (lines 4404–4425).
pub fn pi_async_subagent_status(state: Option<&str>) -> Option<&'static str> {
    match state {
        Some("queued") => Some("pending"),
        Some("running") => Some("running"),
        Some("paused") => Some("waiting"),
        Some("complete") | Some("partial") => Some("completed"),
        Some("failed") | Some("rejected") => Some("failed"),
        Some("stopped") => Some("interrupted"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // TS: piAsyncSubagentStatus (lines 4404-4425).
    #[test]
    fn async_status_mapping() {
        assert_eq!(pi_async_subagent_status(Some("queued")), Some("pending"));
        assert_eq!(pi_async_subagent_status(Some("running")), Some("running"));
        assert_eq!(pi_async_subagent_status(Some("paused")), Some("waiting"));
        assert_eq!(
            pi_async_subagent_status(Some("complete")),
            Some("completed")
        );
        assert_eq!(pi_async_subagent_status(Some("partial")), Some("completed"));
        assert_eq!(pi_async_subagent_status(Some("failed")), Some("failed"));
        assert_eq!(pi_async_subagent_status(Some("rejected")), Some("failed"));
        assert_eq!(
            pi_async_subagent_status(Some("stopped")),
            Some("interrupted")
        );
        assert_eq!(pi_async_subagent_status(Some("bogus")), None);
        assert_eq!(pi_async_subagent_status(None), None);
    }

    #[test]
    fn decodes_only_json() {
        assert_eq!(decode_pi_json("{\"a\":1}"), Some(json!({"a": 1})));
        assert_eq!(decode_pi_json("not json"), None);
    }
}

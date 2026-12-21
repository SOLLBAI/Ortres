#![allow(dead_code)]

//! `server.getThreadInferenceStop` RPC forwarding gate (issue #1667).
//!
//! Node handler (`apps/server/src/ws.ts:2651`):
//! `inferenceStops.latest(input.threadId).pipe(Effect.map((stop) => ({ stop })))`.
//! The stops it reads are recorded only by Node's `InferenceGateway`
//! (`apps/server/src/inference/InferenceGateway.ts:261` calls `record`); no
//! Rust code records stops today (`inference/inference_stops.rs` has no
//! production recording site, and `AppState` holds no shared instance). A
//! local Rust instance would therefore always answer `null` while Node may
//! hold a stop — not the same answer. Per the issue's rule, every input is
//! forwarded to Node (`is_valid_input` returns `false`) until Rust records
//! stops through a shared instance. The handler below is kept for that day;
//! the router does not call it yet.

use serde_json::{Value, json};

use crate::inference_stops::InferenceStops;

/// Whether the payload is one this handler answers exactly as Node does.
/// False for every input today: Node holds the only recorded stops.
pub fn is_valid_input(_payload: &Value) -> bool {
    false
}

/// Answers `server.getThreadInferenceStop` from a shared `InferenceStops`
/// instance (`{ stop }`, `null` when nothing was recorded). Not yet wired:
/// no Rust recording path populates the shared instance.
pub async fn handler(payload: &Value, stops: &InferenceStops) -> Value {
    let thread_id = payload
        .get("threadId")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let stop = stops.latest(thread_id).await;
    json!({ "stop": stop })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::inference_stops::InferenceStopReason;

    #[test]
    fn all_inputs_forward_to_node_until_rust_records_stops() {
        assert!(!is_valid_input(&json!({ "threadId": "thread-1" })));
        assert!(!is_valid_input(&json!({ "threadId": " padded " })));
        assert!(!is_valid_input(&json!({ "threadId": "" })));
        assert!(!is_valid_input(&json!({})));
        assert!(!is_valid_input(&Value::Null));
    }

    #[tokio::test]
    async fn handler_reads_the_latest_recorded_stop() {
        let stops = crate::inference_stops::make();
        stops
            .record(
                Some("thread-1"),
                Some("run-1"),
                "server-1",
                "gpt-5",
                InferenceStopReason::Loop,
                1_700_000_000_000.0,
            )
            .await;
        let answer = handler(&json!({ "threadId": "thread-1" }), &stops).await;
        let stop = answer.get("stop").expect("stop");
        assert_eq!(
            stop.get("serverId").and_then(Value::as_str),
            Some("server-1")
        );
        assert_eq!(stop.get("model").and_then(Value::as_str), Some("gpt-5"));
        assert_eq!(stop.get("reason").and_then(Value::as_str), Some("loop"));
        assert_eq!(
            handler(&json!({ "threadId": "thread-2" }), &stops).await,
            json!({ "stop": null })
        );
    }
}

#![allow(dead_code)]
//! `[WS_METHODS.workflowsSubscribe]` of `apps/server/src/ws.ts`. Not routed yet.

use futures::StreamExt as _;
use ortres_protocol::server::ChunkStream;
use serde_json::Value;

use crate::workflows::workflows::WorkflowsService;

/// `Schema.Struct({})`; only an object, which is what clients send.
pub fn is_valid_input(payload: &Value) -> bool {
    payload.is_object()
}

/// `Workflows.watch`, one value to a chunk.
pub fn subscribe(workflows: &dyn WorkflowsService) -> ChunkStream {
    workflows.watch().map(|value| Ok(vec![value])).boxed()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::workflows_rpc::golden::{self, Loaded};

    #[tokio::test]
    async fn answers_like_node_in_the_recorded_cases() {
        let off = golden::off().0;
        for (case, line) in golden::recorded("subscribe") {
            assert!(is_valid_input(&case["payload"]), "{}", case["name"]);
            // The engine is not ported: these two only show the snapshot is passed on whole.
            let loaded = Loaded::new(match golden::server(&case) {
                "loaded" => json!({
                    "workflows": [{ "name": "greet", "version": 1, "triggers": [] }],
                    "runs": [],
                    "questions": [],
                    "definition": { "revision": 1, "problem": null },
                }),
                _ => json!({
                    "workflows": [],
                    "runs": [],
                    "questions": [],
                    "definition": { "revision": 0, "problem": null },
                }),
            });
            let chunks = match golden::server(&case) {
                "off" => subscribe(&off),
                "empty" | "loaded" => subscribe(&loaded),
                other => panic!("unknown server {other}"),
            };
            golden::check(&case, &line, golden::open_stream_exit(chunks).await);
        }
    }

    #[test]
    fn leaves_inputs_node_would_refuse_to_node() {
        for payload in [json!(null), json!("x")] {
            assert!(!is_valid_input(&payload), "{payload}");
        }
        assert!(is_valid_input(&json!({})));
    }
}

#![allow(dead_code)]
//! `[WS_METHODS.workflowsCancel]` of `apps/server/src/ws.ts`. Not routed yet.

use ortres_protocol::Failure;
use serde_json::Value;

use crate::workflows::workflows::WorkflowsService;
use crate::workflows_rpc::{optional_string, refused_input, request_error, string};

fn input(payload: &Value) -> Option<(&str, Option<&str>)> {
    Some((
        string(payload, "runId")?,
        optional_string(payload, "reason")?,
    ))
}

pub fn is_valid_input(payload: &Value) -> bool {
    input(payload).is_some()
}

pub async fn answer(payload: &Value, workflows: &dyn WorkflowsService) -> Result<Value, Failure> {
    let (run_id, reason) = input(payload).ok_or_else(refused_input)?;
    workflows
        .cancel(run_id, reason)
        .await
        .map_err(request_error)?;
    Ok(Value::Null)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;
    use crate::workflows::workflows::Workflows;
    use crate::workflows_rpc::golden::{self, Loaded};

    #[tokio::test]
    async fn answers_like_node_in_the_recorded_cases() {
        let off = golden::off().0;
        let empty = Workflows::disabled();
        let loaded = Loaded::new(Value::Null);
        for (case, line) in golden::recorded("cancel") {
            let workflows: &dyn WorkflowsService = match golden::server(&case) {
                "off" => &off,
                "empty" => &empty,
                "loaded" => &loaded,
                other => panic!("unknown server {other}"),
            };
            assert!(is_valid_input(&case["payload"]), "{}", case["name"]);
            let result = answer(&case["payload"], workflows).await;
            golden::check(&case, &line, golden::exit(result));
        }
        assert_eq!(
            *loaded.calls.lock().unwrap(),
            [
                json!(["cancel", "run-unknown", null]),
                json!(["cancel", "run-unknown", "Not needed"]),
            ]
        );
    }

    #[test]
    fn leaves_inputs_node_would_refuse_to_node() {
        for payload in [
            json!({}),
            json!({ "runId": 1 }),
            json!({ "runId": "run-1", "reason": null }),
        ] {
            assert!(!is_valid_input(&payload), "{payload}");
        }
        assert!(is_valid_input(&json!({ "runId": "run-1" })));
    }
}

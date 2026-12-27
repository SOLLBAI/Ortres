#![allow(dead_code)]
//! `[WS_METHODS.workflowsAnswer]` of `apps/server/src/ws.ts`. Not routed yet.

use ortres_protocol::Failure;
use serde_json::{Value, json};

use crate::workflows::workflows::WorkflowsService;
use crate::workflows_rpc::{optional_string, refused_input, request_error, string};

/// The run, the question, and the value handed to `Workflows.answer`, without a `reason` key when
/// none was given.
fn input(payload: &Value) -> Option<(&str, &str, Value)> {
    let mut value = json!({ "choice": string(payload, "choice")? });
    if let Some(reason) = optional_string(payload, "reason")? {
        value["reason"] = json!(reason);
    }
    Some((string(payload, "runId")?, string(payload, "name")?, value))
}

pub fn is_valid_input(payload: &Value) -> bool {
    input(payload).is_some()
}

pub async fn answer(payload: &Value, workflows: &dyn WorkflowsService) -> Result<Value, Failure> {
    let (run_id, name, value) = input(payload).ok_or_else(refused_input)?;
    workflows
        .answer(run_id, name, value)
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
        for (case, line) in golden::recorded("answer") {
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
                json!(["answer", "run-unknown", "approve", { "choice": "yes" }]),
                json!(["answer", "run-unknown", "approve", { "choice": "no", "reason": "Not yet" }]),
            ]
        );
    }

    #[test]
    fn leaves_inputs_node_would_refuse_to_node() {
        for payload in [
            json!({ "name": "approve", "choice": "yes" }),
            json!({ "runId": "run-1", "choice": "yes" }),
            json!({ "runId": "run-1", "name": "approve" }),
            json!({ "runId": "run-1", "name": "approve", "choice": "yes", "reason": null }),
        ] {
            assert!(!is_valid_input(&payload), "{payload}");
        }
        assert!(is_valid_input(
            &json!({ "runId": "run-1", "name": "approve", "choice": "yes" })
        ));
    }
}

#![allow(dead_code)]
//! `[WS_METHODS.workflowsDeleteDefinition]` of `apps/server/src/ws.ts`. Not routed yet.

use ortres_protocol::Failure;
use serde_json::Value;

use crate::workflows::workflow_runtime::WorkflowDefinitions;
use crate::workflows_rpc::{encoded, refused_input, string};

pub fn is_valid_input(payload: &Value) -> bool {
    string(payload, "name").is_some()
}

pub async fn answer(
    payload: &Value,
    definitions: &dyn WorkflowDefinitions,
) -> Result<Value, Failure> {
    let name = string(payload, "name").ok_or_else(refused_input)?;
    encoded(definitions.remove(name).await)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;
    use crate::workflows_rpc::golden::{self, Files};

    #[tokio::test]
    async fn answers_like_node_in_the_recorded_cases() {
        let off = golden::off().0;
        for (case, line) in golden::recorded("deleteDefinition") {
            let payload = &case["payload"];
            assert!(is_valid_input(payload), "{}", case["name"]);
            let files = match golden::server(&case) {
                "off" => {
                    golden::check(&case, &line, golden::exit(answer(payload, &off).await));
                    continue;
                }
                "empty" => Files::refusing(
                    "Could not delete missing.ts: NotFound: FileSystem.remove (<home>/workflows/missing.ts): ENOENT: no such file or directory, lstat '<home>/workflows/missing.ts'",
                    None,
                    None,
                ),
                "loaded" => Files::default(),
                other => panic!("unknown server {other}"),
            };
            golden::check(&case, &line, golden::exit(answer(payload, &files).await));
            assert_eq!(
                *files.calls.lock().unwrap(),
                [json!(["remove", payload["name"]])]
            );
        }
    }

    #[test]
    fn leaves_inputs_node_would_refuse_to_node() {
        for payload in [json!(null), json!({}), json!({ "name": 1 })] {
            assert!(!is_valid_input(&payload), "{payload}");
        }
        assert!(is_valid_input(&json!({ "name": "a.ts" })));
    }
}

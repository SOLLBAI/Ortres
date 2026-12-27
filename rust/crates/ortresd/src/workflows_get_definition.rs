#![allow(dead_code)]
//! `[WS_METHODS.workflowsGetDefinition]` of `apps/server/src/ws.ts`. Not routed yet.

use ortres_protocol::Failure;
use serde_json::Value;

use crate::workflows::workflow_runtime::WorkflowDefinitions;
use crate::workflows_rpc::encoded;

/// `Schema.Struct({})`; only an object, which is what clients send.
pub fn is_valid_input(payload: &Value) -> bool {
    payload.is_object()
}

pub async fn answer(definitions: &dyn WorkflowDefinitions) -> Result<Value, Failure> {
    encoded(definitions.read().await)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::workflows::workflow_runtime::WorkflowDefinitionFile;
    use crate::workflows_rpc::golden::{self, Files};

    #[tokio::test]
    async fn answers_like_node_in_the_recorded_cases() {
        let (off, directory) = golden::off();
        for (case, line) in golden::recorded("getDefinition") {
            assert!(is_valid_input(&case["payload"]), "{}", case["name"]);
            let mut files = Files::default();
            let result = match golden::server(&case) {
                "off" => {
                    let mut result = answer(&off).await.expect("off");
                    assert_eq!(result["directory"], json!(directory.to_string_lossy()));
                    result["directory"] = json!("<home>/workflows");
                    Ok(result)
                }
                "empty" => answer(&files).await,
                "loaded" => {
                    files.read.revision = 1;
                    files.read.files = vec![WorkflowDefinitionFile {
                        name: "greet.ts".to_string(),
                        source: "const { workflow } = T3;\nworkflow(\"greet\", { version: 1, payload: Schema.Struct({}), returns: Schema.String }, () =>\n  Effect.succeed(\"hello\"),\n);\n".to_string(),
                        workflows: vec!["greet@1".to_string()],
                        problems: Vec::new(),
                    }];
                    answer(&files).await
                }
                other => panic!("unknown server {other}"),
            };
            golden::check(&case, &line, golden::exit(result));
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

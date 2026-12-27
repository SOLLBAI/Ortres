#![allow(dead_code)]
//! `[WS_METHODS.workflowsSaveDefinition]` of `apps/server/src/ws.ts`. Not routed yet.

use ortres_protocol::Failure;
use serde_json::Value;

use crate::workflows::workflow_runtime::WorkflowDefinitions;
use crate::workflows_rpc::{encoded, refused_input, string};

fn input(payload: &Value) -> Option<(&str, &str)> {
    Some((string(payload, "name")?, string(payload, "source")?))
}

pub fn is_valid_input(payload: &Value) -> bool {
    input(payload).is_some()
}

pub async fn answer(
    payload: &Value,
    definitions: &dyn WorkflowDefinitions,
) -> Result<Value, Failure> {
    let (name, source) = input(payload).ok_or_else(refused_input)?;
    encoded(definitions.save(name, source).await)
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
        for (case, line) in golden::recorded("saveDefinition") {
            let payload = &case["payload"];
            assert!(is_valid_input(payload), "{}", case["name"]);
            // What a save finds wrong is the runtime's to say; here it shows how it is encoded.
            let files = match case["name"].as_str().unwrap() {
                "off-saveDefinition" => {
                    golden::check(&case, &line, golden::exit(answer(payload, &off).await));
                    continue;
                }
                "empty-saveDefinition-broken" => {
                    Files::refusing("Expression expected", Some("broken.ts"), Some(3))
                }
                "empty-saveDefinition-misnamed" => Files::refusing(
                    "Name the file with letters, digits, dashes, underscores and dots, ending in .ts: for example release.ts.",
                    None,
                    None,
                ),
                "loaded-saveDefinition" => Files::default(),
                other => panic!("unknown case {other}"),
            };
            golden::check(&case, &line, golden::exit(answer(payload, &files).await));
            assert_eq!(
                *files.calls.lock().unwrap(),
                [json!(["save", payload["name"], payload["source"]])]
            );
        }
    }

    #[test]
    fn leaves_inputs_node_would_refuse_to_node() {
        for payload in [
            json!({}),
            json!({ "name": "a.ts" }),
            json!({ "source": "" }),
            json!({ "name": 1, "source": "" }),
        ] {
            assert!(!is_valid_input(&payload), "{payload}");
        }
        assert!(is_valid_input(&json!({ "name": "a.ts", "source": "" })));
    }
}

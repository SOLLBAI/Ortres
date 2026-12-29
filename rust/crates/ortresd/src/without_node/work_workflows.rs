//! The code of a workflow is TypeScript, which nothing here runs. The files and the stored runs
//! are listed; everything that would run a workflow is refused, and no run is touched, so that a
//! later start with Node goes on with them.

use serde_json::{Value, json};

pub const NO_ENGINE: &str = "Workflows need Node to run, and this server runs without it.";

/// `None` for what is not asked about workflows.
pub fn answer(tag: &str, payload: &Value) -> Option<Value> {
    Some(match tag {
        "workflowLoad" => json!({ "error": { "cause": NO_ENGINE, "stack": "" } }),
        "workflowBuild" | "workflowClose" => Value::Null,
        "workflowCall" if payload["method"] == "hooks" => json!({ "value": [] }),
        "workflowCall" => {
            json!({ "error": { "_tag": "WorkflowInputError", "problem": NO_ENGINE } })
        }
        _ => return None,
    })
}

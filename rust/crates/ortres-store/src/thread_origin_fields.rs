use serde_json::{Map, Value};

use crate::payload_scalars::trimmed_non_empty;

pub const CREATED_BY: &[&str] = &["user", "agent", "system"];
pub const CREATION_SOURCE: &[&str] = &["web", "mobile", "mcp", "provider", "server"];
pub const HISTORY_ORIGIN: &[&str] = &["native", "v1_import"];
pub const RUNTIME_MODE: &[&str] = &[
    "approval-required",
    "auto-accept-edits",
    "auto",
    "full-access",
];
pub const INTERACTION_MODE: &[&str] = &["default", "plan"];

const RELATIONSHIP_TO_PARENT: &[&str] = &["fork", "subagent"];
const LINK_ACCESS: &[&str] = &[
    "read-only",
    "approval-required",
    "auto-accept-edits",
    "auto",
    "full-access",
];

fn object(value: &Value) -> Option<&Map<String, Value>> {
    value.as_object()
}

fn id(obj: &Map<String, Value>, key: &str) -> Option<String> {
    trimmed_non_empty(obj.get(key)?)
}

fn text(obj: &Map<String, Value>, key: &str) -> Option<String> {
    obj.get(key)?.as_str().map(str::to_string)
}

fn nullable_literal(obj: &Map<String, Value>, key: &str, allowed: &[&str]) -> Option<Value> {
    let value = obj.get(key)?;
    if value.is_null() {
        Some(Value::Null)
    } else {
        literal(value, allowed)
    }
}

fn nullable_id(obj: &Map<String, Value>, key: &str) -> Option<Value> {
    match obj.get(key)? {
        Value::Null => Some(Value::Null),
        value => trimmed_non_empty(value).map(Value::String),
    }
}

fn optional_bool(obj: &Map<String, Value>, key: &str) -> Option<Option<Value>> {
    match obj.get(key) {
        None => Some(None),
        Some(Value::Bool(value)) => Some(Some(Value::Bool(*value))),
        Some(_) => None,
    }
}

pub fn normalize_lineage(value: &Value) -> Option<Value> {
    let obj = object(value)?;
    let parent_thread_id = nullable_id(obj, "parentThreadId")?;
    let relationship_to_parent =
        nullable_literal(obj, "relationshipToParent", RELATIONSHIP_TO_PARENT)?;
    let root_thread_id = id(obj, "rootThreadId")?;
    let side_chat = optional_bool(obj, "sideChat")?;
    let workflow_step = optional_bool(obj, "workflowStep")?;

    let mut out = Map::new();
    out.insert("parentThreadId".to_string(), parent_thread_id);
    out.insert("relationshipToParent".to_string(), relationship_to_parent);
    out.insert("rootThreadId".to_string(), Value::String(root_thread_id));
    if let Some(side_chat) = side_chat {
        out.insert("sideChat".to_string(), side_chat);
    }
    if let Some(workflow_step) = workflow_step {
        out.insert("workflowStep".to_string(), workflow_step);
    }
    Some(Value::Object(out))
}

pub fn normalize_forked_from(value: &Value) -> Option<Value> {
    if value.is_null() {
        return Some(Value::Null);
    }
    let obj = object(value)?;
    let kind = obj.get("type")?.as_str()?;
    let mut out = Map::new();
    match kind {
        "run" => {
            let thread_id = id(obj, "threadId")?;
            let run_id = id(obj, "runId")?;
            out.insert("type".to_string(), Value::String("run".to_string()));
            out.insert("threadId".to_string(), Value::String(thread_id));
            out.insert("runId".to_string(), Value::String(run_id));
        }
        "node" => {
            let node_id = id(obj, "nodeId")?;
            out.insert("type".to_string(), Value::String("node".to_string()));
            out.insert("nodeId".to_string(), Value::String(node_id));
        }
        "provider_thread" => {
            let provider_thread_id = id(obj, "providerThreadId")?;
            out.insert(
                "type".to_string(),
                Value::String("provider_thread".to_string()),
            );
            out.insert(
                "providerThreadId".to_string(),
                Value::String(provider_thread_id),
            );
            if obj.contains_key("providerTurnId") {
                let provider_turn_id = id(obj, "providerTurnId")?;
                out.insert(
                    "providerTurnId".to_string(),
                    Value::String(provider_turn_id),
                );
            }
        }
        _ => return None,
    }
    Some(Value::Object(out))
}

pub fn normalize_delegated_from(value: &Value) -> Option<Value> {
    let obj = object(value)?;
    let environment_id = id(obj, "environmentId")?;
    let thread_id = id(obj, "threadId")?;
    let title = text(obj, "title")?;
    let mut out = Map::new();
    out.insert("environmentId".to_string(), Value::String(environment_id));
    out.insert("threadId".to_string(), Value::String(thread_id));
    out.insert("title".to_string(), Value::String(title));
    Some(Value::Object(out))
}

pub fn normalize_workflow_run(value: &Value) -> Option<Value> {
    let obj = object(value)?;
    let environment_id = id(obj, "environmentId")?;
    let run_id = id(obj, "runId")?;
    let workflow = id(obj, "workflow")?;
    let step = id(obj, "step")?;
    let mut out = Map::new();
    out.insert("environmentId".to_string(), Value::String(environment_id));
    out.insert("runId".to_string(), Value::String(run_id));
    out.insert("workflow".to_string(), Value::String(workflow));
    out.insert("step".to_string(), Value::String(step));
    Some(Value::Object(out))
}

pub fn normalize_link_origin(value: &Value) -> Option<Value> {
    let obj = object(value)?;
    let session_id = id(obj, "sessionId")?;
    let label = text(obj, "label")?;
    let access = match obj.get("access") {
        None => None,
        Some(value) => Some(literal(value, LINK_ACCESS)?),
    };
    let mut out = Map::new();
    out.insert("sessionId".to_string(), Value::String(session_id));
    out.insert("label".to_string(), Value::String(label));
    if let Some(access) = access {
        out.insert("access".to_string(), access);
    }
    Some(Value::Object(out))
}

/// Returns the value unchanged when it is a string in `allowed`; else `None`.
pub fn literal(value: &Value, allowed: &[&str]) -> Option<Value> {
    let string = value.as_str()?;
    if allowed.contains(&string) {
        Some(value.clone())
    } else {
        None
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn encoded(value: Option<Value>) -> Option<String> {
        value.map(|value| serde_json::to_string(&value).expect("serialize value"))
    }

    #[test]
    fn lineage_cases() {
        assert_eq!(
            encoded(normalize_lineage(&json!({
                "parentThreadId": null,
                "relationshipToParent": null,
                "rootThreadId": " t1 "
            }))),
            Some(
                r#"{"parentThreadId":null,"relationshipToParent":null,"rootThreadId":"t1"}"#
                    .to_string()
            )
        );
        assert_eq!(
            encoded(normalize_lineage(&json!({
                "workflowStep": true,
                "sideChat": false,
                "rootThreadId": "r",
                "relationshipToParent": "subagent",
                "parentThreadId": "p"
            }))),
            Some(r#"{"parentThreadId":"p","relationshipToParent":"subagent","rootThreadId":"r","sideChat":false,"workflowStep":true}"#.to_string())
        );
        for input in [
            json!({"parentThreadId": "p", "relationshipToParent": "other", "rootThreadId": "r"}),
            json!({"relationshipToParent": null, "rootThreadId": "r"}),
            json!({"parentThreadId": "p", "relationshipToParent": null, "rootThreadId": "r", "sideChat": null}),
        ] {
            assert_eq!(normalize_lineage(&input), None, "input: {input:?}");
        }
    }

    #[test]
    fn forked_from_cases() {
        assert_eq!(
            encoded(normalize_forked_from(&json!(null))),
            Some("null".to_string())
        );
        assert_eq!(
            encoded(normalize_forked_from(
                &json!({"type": "run", "threadId": " t ", "runId": "r", "x": 1})
            )),
            Some(r#"{"type":"run","threadId":"t","runId":"r"}"#.to_string())
        );
        assert_eq!(
            encoded(normalize_forked_from(
                &json!({"nodeId": "n", "type": "node"})
            )),
            Some(r#"{"type":"node","nodeId":"n"}"#.to_string())
        );
        assert_eq!(
            encoded(normalize_forked_from(
                &json!({"type": "provider_thread", "providerThreadId": "pt"})
            )),
            Some(r#"{"type":"provider_thread","providerThreadId":"pt"}"#.to_string())
        );
        assert_eq!(
            encoded(normalize_forked_from(&json!({
                "type": "provider_thread",
                "providerThreadId": "pt",
                "providerTurnId": " ptu "
            }))),
            Some(
                r#"{"type":"provider_thread","providerThreadId":"pt","providerTurnId":"ptu"}"#
                    .to_string()
            )
        );
        for input in [
            json!({"type": "run", "threadId": "t"}),
            json!({"type": "other"}),
        ] {
            assert_eq!(normalize_forked_from(&input), None, "input: {input:?}");
        }
    }

    #[test]
    fn delegated_from_cases() {
        assert_eq!(
            encoded(normalize_delegated_from(&json!({
                "environmentId": " e ",
                "threadId": "t",
                "title": " Remote "
            }))),
            Some(r#"{"environmentId":"e","threadId":"t","title":" Remote "}"#.to_string())
        );
        assert_eq!(
            normalize_delegated_from(&json!({"environmentId": "e", "threadId": "t"})),
            None
        );
        assert_eq!(normalize_delegated_from(&json!(null)), None);
    }

    #[test]
    fn workflow_run_cases() {
        assert_eq!(
            encoded(normalize_workflow_run(&json!({
                "environmentId": "e",
                "runId": " run-1 ",
                "workflow": "triage",
                "step": "agent"
            }))),
            Some(
                r#"{"environmentId":"e","runId":"run-1","workflow":"triage","step":"agent"}"#
                    .to_string()
            )
        );
        assert_eq!(
            normalize_workflow_run(&json!({
                "environmentId": "e",
                "runId": "run-1",
                "workflow": "triage",
                "step": " "
            })),
            None
        );
    }

    #[test]
    fn link_origin_cases() {
        assert_eq!(
            encoded(normalize_link_origin(
                &json!({"sessionId": " s ", "label": " L "})
            )),
            Some(r#"{"sessionId":"s","label":" L "}"#.to_string())
        );
        assert_eq!(
            encoded(normalize_link_origin(&json!({
                "access": "full-access",
                "label": "",
                "sessionId": "s"
            }))),
            Some(r#"{"sessionId":"s","label":"","access":"full-access"}"#.to_string())
        );
        assert_eq!(
            normalize_link_origin(&json!({"sessionId": "s", "label": "l", "access": "root"})),
            None
        );
    }

    #[test]
    fn literal_lists() {
        let lists: [(&[&str], &[&str]); 5] = [
            (CREATED_BY, &["user", "agent", "system"]),
            (
                CREATION_SOURCE,
                &["web", "mobile", "mcp", "provider", "server"],
            ),
            (HISTORY_ORIGIN, &["native", "v1_import"]),
            (
                RUNTIME_MODE,
                &[
                    "approval-required",
                    "auto-accept-edits",
                    "auto",
                    "full-access",
                ],
            ),
            (INTERACTION_MODE, &["default", "plan"]),
        ];
        for (allowed, values) in lists {
            assert_eq!(allowed, values);
            for value in allowed {
                let json_value = json!(value);
                assert_eq!(literal(&json_value, allowed), Some(json_value));
            }
        }
        for (allowed, value) in [
            (HISTORY_ORIGIN, "v2"),
            (CREATED_BY, "bot"),
            (CREATION_SOURCE, "cli"),
            (RUNTIME_MODE, "yolo"),
            (INTERACTION_MODE, "x"),
        ] {
            assert_eq!(literal(&json!(value), allowed), None);
        }
        assert_eq!(literal(&json!(1), CREATED_BY), None);
    }
}

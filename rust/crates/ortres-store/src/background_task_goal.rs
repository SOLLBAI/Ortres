//! Decoders for a pending background task and a provider goal, ported from
//! `packages/contracts/src/orchestrationV2.ts`.

use serde_json::{Map, Value, json};

use crate::payload_scalars::{non_negative_int, provider_slug, trimmed_non_empty};

fn optional_string_field(object: &Map<String, Value>, key: &str) -> Option<Option<String>> {
    match object.get(key) {
        None => Some(None),
        Some(Value::String(value)) => Some(Some(value.clone())),
        Some(_) => None,
    }
}

fn optional_id_field(object: &Map<String, Value>, key: &str) -> Option<Option<String>> {
    match object.get(key) {
        None => Some(None),
        Some(value) => trimmed_non_empty(value).map(Some),
    }
}

fn optional_non_negative_field(object: &Map<String, Value>, key: &str) -> Option<Option<i64>> {
    match object.get(key) {
        None => Some(None),
        Some(value) => non_negative_int(value).map(Some),
    }
}

fn background_task_fallback(
    task_id: String,
    description: Option<String>,
    parent_task_id: Option<String>,
) -> Option<Value> {
    let mut output = Map::new();
    output.insert("taskId".to_string(), Value::String(task_id));
    if let Some(description) = description {
        output.insert("description".to_string(), Value::String(description));
    }
    if let Some(parent_task_id) = parent_task_id {
        output.insert("parentTaskId".to_string(), Value::String(parent_task_id));
    }
    output.insert(
        "kind".to_string(),
        Value::String("background_task".to_string()),
    );
    Some(Value::Object(output))
}

/// `OrchestrationV2PendingBackgroundTask` decode then encode.
pub fn normalize_background_task(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    let command = optional_string_field(object, "command")?;
    let item_id = optional_id_field(object, "itemId")?;
    let source_thread_id = optional_id_field(object, "sourceThreadId")?;
    let task_id = object.get("taskId").and_then(trimmed_non_empty)?;
    let description = optional_id_field(object, "description")?;
    let parent_task_id = optional_id_field(object, "parentTaskId")?;
    let native_item_id = optional_id_field(object, "nativeItemId")?;
    let run_id = optional_id_field(object, "runId")?;
    let awaited = match object.get("awaited") {
        None => false,
        Some(Value::Bool(true)) => true,
        Some(_) => return None,
    };
    let kind = match object.get("kind") {
        None => None,
        Some(Value::String(kind)) => Some(kind.as_str()),
        Some(_) => return None,
    };
    let Some(kind) = kind.filter(|kind| {
        matches!(
            *kind,
            "subagent" | "command" | "monitor" | "background_task"
        )
    }) else {
        return background_task_fallback(task_id, description, parent_task_id);
    };

    let mut output = Map::new();
    if let Some(command) = command {
        output.insert("command".to_string(), Value::String(command));
    }
    if let Some(item_id) = item_id {
        output.insert("itemId".to_string(), Value::String(item_id));
    }
    if let Some(source_thread_id) = source_thread_id {
        output.insert(
            "sourceThreadId".to_string(),
            Value::String(source_thread_id),
        );
    }
    output.insert("taskId".to_string(), Value::String(task_id));
    if let Some(description) = description {
        output.insert("description".to_string(), Value::String(description));
    }
    if let Some(parent_task_id) = parent_task_id {
        output.insert("parentTaskId".to_string(), Value::String(parent_task_id));
    }
    if let Some(native_item_id) = native_item_id {
        output.insert("nativeItemId".to_string(), Value::String(native_item_id));
    }
    if let Some(run_id) = run_id {
        output.insert("runId".to_string(), Value::String(run_id));
    }
    if awaited {
        output.insert("awaited".to_string(), Value::Bool(true));
    }
    output.insert("kind".to_string(), Value::String(kind.to_string()));
    if kind == "subagent" {
        if let Some(value) = object.get("providerInstanceId") {
            let slug = provider_slug(value)?;
            output.insert("providerInstanceId".to_string(), Value::String(slug));
        }
        if let Some(value) = object.get("childThreadId") {
            let child_thread_id = trimmed_non_empty(value)?;
            output.insert("childThreadId".to_string(), Value::String(child_thread_id));
        }
    }
    Some(Value::Object(output))
}

/// `OrchestrationV2ProviderGoal` decode then encode.
pub fn normalize_goal(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    let objective = object.get("objective").and_then(trimmed_non_empty)?;
    let status = match object.get("status").and_then(Value::as_str) {
        Some(status)
            if matches!(
                status,
                "active" | "paused" | "blocked" | "usage_limited" | "budget_limited" | "complete"
            ) =>
        {
            status
        }
        _ => return None,
    };
    let tokens_used = optional_non_negative_field(object, "tokensUsed")?;
    let time_used_seconds = optional_non_negative_field(object, "timeUsedSeconds")?;
    let checks = optional_non_negative_field(object, "checks")?;

    let mut output = Map::new();
    output.insert("objective".to_string(), Value::String(objective));
    output.insert("status".to_string(), Value::String(status.to_string()));
    if let Some(tokens_used) = tokens_used {
        output.insert("tokensUsed".to_string(), json!(tokens_used));
    }
    match object.get("tokenBudget") {
        None => {}
        Some(Value::Null) => {
            output.insert("tokenBudget".to_string(), Value::Null);
        }
        Some(value) => {
            let token_budget = non_negative_int(value)?;
            output.insert("tokenBudget".to_string(), json!(token_budget));
        }
    }
    if let Some(time_used_seconds) = time_used_seconds {
        output.insert("timeUsedSeconds".to_string(), json!(time_used_seconds));
    }
    if let Some(checks) = checks {
        output.insert("checks".to_string(), json!(checks));
    }
    if let Some(value) = object.get("lastCheck") {
        let last_check = value.as_str()?;
        output.insert(
            "lastCheck".to_string(),
            Value::String(last_check.to_string()),
        );
    }
    Some(Value::Object(output))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    fn bg(value: Value) -> Option<String> {
        normalize_background_task(&value).map(|value| serde_json::to_string(&value).unwrap())
    }

    fn goal(value: Value) -> Option<String> {
        normalize_goal(&value).map(|value| serde_json::to_string(&value).unwrap())
    }

    #[test]
    fn normalizes_known_background_task_kinds_in_field_order() {
        assert_eq!(
            bg(json!({
                "taskId": " bg-1 ",
                "kind": "command",
                "command": "npm test",
                "description": " Run tests ",
                "awaited": true,
            }))
            .as_deref(),
            Some(
                r#"{"command":"npm test","taskId":"bg-1","description":"Run tests","awaited":true,"kind":"command"}"#
            )
        );
        assert_eq!(
            bg(json!({
                "kind": "subagent",
                "taskId": "s1",
                "childThreadId": " c1 ",
                "providerInstanceId": "claudeAgent",
                "runId": "r1",
            }))
            .as_deref(),
            Some(
                r#"{"taskId":"s1","runId":"r1","kind":"subagent","providerInstanceId":"claudeAgent","childThreadId":"c1"}"#
            )
        );
        assert_eq!(
            bg(json!({ "taskId": "x", "kind": "monitor" })).as_deref(),
            Some(r#"{"taskId":"x","kind":"monitor"}"#)
        );
        assert_eq!(
            bg(json!({
                "taskId": "x",
                "kind": "background_task",
                "parentTaskId": "p",
            }))
            .as_deref(),
            Some(r#"{"taskId":"x","parentTaskId":"p","kind":"background_task"}"#)
        );
    }

    #[test]
    fn unknown_kinds_decode_as_plain_background_tasks() {
        assert_eq!(
            bg(json!({
                "taskId": "t9",
                "kind": "future_kind",
                "description": "Later",
                "parentTaskId": "p",
                "command": "c",
                "runId": "r",
            }))
            .as_deref(),
            Some(
                r#"{"taskId":"t9","description":"Later","parentTaskId":"p","kind":"background_task"}"#
            )
        );
        assert_eq!(
            bg(json!({ "taskId": "t9" })).as_deref(),
            Some(r#"{"taskId":"t9","kind":"background_task"}"#)
        );
        assert_eq!(
            bg(json!({
                "taskId": " t ",
                "kind": "zz",
                "description": " d ",
            }))
            .as_deref(),
            Some(r#"{"taskId":"t","description":"d","kind":"background_task"}"#)
        );
    }

    #[test]
    fn rejects_invalid_background_tasks() {
        let cases = [
            json!({ "taskId": "t9", "kind": "command", "awaited": false }),
            json!({ "taskId": " ", "kind": "command" }),
            json!({ "taskId": "t", "kind": "subagent", "providerInstanceId": "2bad" }),
            json!({ "taskId": "t", "kind": 5 }),
            json!({ "taskId": "t", "kind": "zz", "command": 5 }),
            json!({ "taskId": "t", "kind": "zz", "awaited": false }),
            json!({ "taskId": "t", "command": 5 }),
        ];
        for case in cases {
            assert_eq!(bg(case), None);
        }
    }

    #[test]
    fn normalizes_goals_and_rejects_invalid_values() {
        assert_eq!(
            goal(json!({ "objective": " Ship it ", "status": "active" })).as_deref(),
            Some(r#"{"objective":"Ship it","status":"active"}"#)
        );
        assert_eq!(
            goal(json!({
                "lastCheck": "ok",
                "checks": 2,
                "timeUsedSeconds": 60,
                "tokenBudget": null,
                "tokensUsed": 100,
                "status": "complete",
                "objective": "o",
            }))
            .as_deref(),
            Some(
                r#"{"objective":"o","status":"complete","tokensUsed":100,"tokenBudget":null,"timeUsedSeconds":60,"checks":2,"lastCheck":"ok"}"#
            )
        );
        assert_eq!(goal(json!({ "objective": "o", "status": "done" })), None);
        assert_eq!(
            goal(json!({ "objective": "o", "status": "active", "tokensUsed": -1 })),
            None
        );
    }
}

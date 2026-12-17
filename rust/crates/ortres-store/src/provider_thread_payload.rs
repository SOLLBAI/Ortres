use serde_json::Value;

use crate::background_task_goal::{normalize_background_task, normalize_goal};
use crate::payload_scalars::{
    iso_time, non_negative_int, positive_int, provider_slug, trimmed_non_empty,
};

#[derive(Debug, Clone, PartialEq)]
pub struct ShellProviderThread {
    pub id: String,
    pub provider_instance_id: String,
    pub app_thread_id: Option<String>,
    pub owner_node_id: Option<String>,
    pub status: String,
    /// Canonical `iso_time` text.
    pub created_at: String,
    /// Each element is the output of `normalize_background_task`.
    pub pending_background_tasks: Vec<Value>,
    /// The output of `normalize_goal`, or `None` for `null`/absent.
    pub goal: Option<Value>,
}

fn nullable_id(value: &Value) -> Option<Option<String>> {
    match value {
        Value::Null => Some(None),
        other => Some(Some(trimmed_non_empty(other)?)),
    }
}

fn check_provider_ref(value: &Value) -> Option<()> {
    if value.is_null() {
        return Some(());
    }
    let object = value.as_object()?;
    provider_slug(object.get("driver")?)?;
    nullable_id(object.get("nativeId")?)?;
    let strength = object.get("strength")?.as_str()?;
    if !matches!(strength, "strong" | "weak" | "none") {
        return None;
    }
    if let Some(fingerprint) = object.get("fingerprint") {
        trimmed_non_empty(fingerprint)?;
    }
    if let Some(ordinal) = object.get("ordinal") {
        non_negative_int(ordinal)?;
    }
    Some(())
}

fn check_nullable_positive(value: &Value) -> Option<()> {
    if value.is_null() {
        Some(())
    } else {
        positive_int(value).map(|_| ())
    }
}

fn check_forked_from(value: &Value) -> Option<()> {
    if value.is_null() {
        return Some(());
    }
    let object = value.as_object()?;
    trimmed_non_empty(object.get("providerThreadId")?)?;
    if let Some(provider_turn_id) = object.get("providerTurnId") {
        trimmed_non_empty(provider_turn_id)?;
    }
    if let Some(checkpoint_id) = object.get("checkpointId") {
        trimmed_non_empty(checkpoint_id)?;
    }
    Some(())
}

/// `decodeProviderThreadPayload`: `None` when the text is not JSON or a checked field is invalid.
pub fn decode_shell_provider_thread(payload_json: &str) -> Option<ShellProviderThread> {
    let payload: Value = serde_json::from_str(payload_json).ok()?;
    let object = payload.as_object()?;

    let id = trimmed_non_empty(object.get("id")?)?;
    provider_slug(object.get("driver")?)?;
    let provider_instance_id = provider_slug(object.get("providerInstanceId")?)?;
    nullable_id(object.get("providerSessionId")?)?;
    let app_thread_id = nullable_id(object.get("appThreadId")?)?;
    let owner_node_id = nullable_id(object.get("ownerNodeId")?)?;
    check_provider_ref(object.get("nativeThreadRef")?)?;
    check_provider_ref(object.get("nativeConversationHeadRef")?)?;
    let status = object.get("status")?.as_str()?;
    if !matches!(
        status,
        "not_loaded" | "idle" | "active" | "archived" | "closed" | "error"
    ) {
        return None;
    }
    check_nullable_positive(object.get("firstRunOrdinal")?)?;
    check_nullable_positive(object.get("lastRunOrdinal")?)?;
    let handoff_ids = object.get("handoffIds")?.as_array()?;
    for handoff_id in handoff_ids {
        trimmed_non_empty(handoff_id)?;
    }
    check_forked_from(object.get("forkedFrom")?)?;

    let pending_background_tasks = match object.get("pendingBackgroundTasks") {
        None => Vec::new(),
        Some(value) => {
            let items = value.as_array()?;
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(normalize_background_task(item)?);
            }
            out
        }
    };
    let goal = match object.get("goal") {
        None | Some(Value::Null) => None,
        Some(value) => Some(normalize_goal(value)?),
    };
    let created_at = iso_time(object.get("createdAt")?)?;
    iso_time(object.get("updatedAt")?)?;
    // contextUsage and nativeMetadata are not checked: Node validates them, but the thread shell never reads them.

    Some(ShellProviderThread {
        id,
        provider_instance_id,
        app_thread_id,
        owner_node_id,
        status: status.to_owned(),
        created_at,
        pending_background_tasks,
        goal,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    fn base() -> Value {
        json!({
            "id": "pt1",
            "driver": "codex",
            "providerInstanceId": "codex",
            "providerSessionId": null,
            "appThreadId": "t1",
            "ownerNodeId": null,
            "nativeThreadRef": null,
            "nativeConversationHeadRef": null,
            "status": "idle",
            "firstRunOrdinal": 1,
            "lastRunOrdinal": 2,
            "handoffIds": [],
            "forkedFrom": null,
            "createdAt": "2026-01-01T00:00:00Z",
            "updatedAt": "2026-01-01T00:01:00.000Z"
        })
    }

    fn decode(value: &Value) -> Option<ShellProviderThread> {
        decode_shell_provider_thread(&serde_json::to_string(value).unwrap())
    }

    #[test]
    fn decodes_the_base_shell_fields() {
        assert_eq!(
            decode(&base()),
            Some(ShellProviderThread {
                id: "pt1".to_owned(),
                provider_instance_id: "codex".to_owned(),
                app_thread_id: Some("t1".to_owned()),
                owner_node_id: None,
                status: "idle".to_owned(),
                created_at: "2026-01-01T00:00:00.000Z".to_owned(),
                pending_background_tasks: Vec::new(),
                goal: None,
            })
        );
    }

    #[test]
    fn decodes_pending_background_tasks_and_goal() {
        let mut value = base();
        let object = value.as_object_mut().unwrap();
        object.insert(
            "pendingBackgroundTasks".to_owned(),
            json!([
                {"taskId": "b", "kind": "command"},
                {"taskId": "z", "kind": "weird", "description": "W"}
            ]),
        );
        object.insert(
            "goal".to_owned(),
            json!({"objective": "g", "status": "paused"}),
        );
        object.insert("contextUsage".to_owned(), Value::Null);
        let thread = decode(&value).unwrap();
        let tasks: Vec<String> = thread
            .pending_background_tasks
            .iter()
            .map(|task| serde_json::to_string(task).unwrap())
            .collect();
        assert_eq!(
            tasks,
            vec![
                r#"{"taskId":"b","kind":"command"}"#,
                r#"{"taskId":"z","description":"W","kind":"background_task"}"#,
            ]
        );
        assert_eq!(
            thread.goal,
            Some(json!({"objective": "g", "status": "paused"}))
        );
    }

    #[test]
    fn accepts_nullable_thread_links() {
        let mut value = base();
        let object = value.as_object_mut().unwrap();
        object.insert("appThreadId".to_owned(), Value::Null);
        object.insert("ownerNodeId".to_owned(), json!("n1"));
        let thread = decode(&value).unwrap();
        assert_eq!(thread.app_thread_id, None);
        assert_eq!(thread.owner_node_id.as_deref(), Some("n1"));
    }

    #[test]
    fn rejects_invalid_payloads() {
        let mut zombie = base();
        zombie["status"] = json!("zombie");
        assert_eq!(decode(&zombie), None);

        let mut zero_ordinal = base();
        zero_ordinal["firstRunOrdinal"] = json!(0);
        assert_eq!(decode(&zero_ordinal), None);

        let mut bad_goal = base();
        bad_goal["goal"] = json!({"objective": "g", "status": "nope"});
        assert_eq!(decode(&bad_goal), None);

        let mut no_handoffs = base();
        no_handoffs.as_object_mut().unwrap().remove("handoffIds");
        assert_eq!(decode(&no_handoffs), None);

        assert_eq!(decode_shell_provider_thread("{"), None);
    }
}

//! `OrchestratorMcpDelegateTaskInput` and `OrchestratorMcpTaskCancelInput` as their schemas decode
//! them. `None` is what the schema refuses; such a call is for Node, which says why.

use serde_json::Value;

use super::super::inputs::{
    Arguments, client_request_id, optional, target, trimmed, trimmed_within,
};
use super::{DelegateTaskInput, McpTarget, TaskCancelInput};
use crate::managed_settings::RuntimeMode;
use crate::mcp::mcp_invocation_context::ProviderInteractionMode;

/// Some providers send the whole target object as JSON text.
fn target_or_text(value: &Value) -> Option<McpTarget> {
    match value {
        Value::String(text) => target(&serde_json::from_str(text).ok()?),
        value => target(value),
    }
}

/// `OrchestratorMcpRuntimeMode`: `inherit` is `Some(None)`.
fn runtime_mode(value: &Value) -> Option<Option<RuntimeMode>> {
    match value.as_str()? {
        "inherit" => Some(None),
        "approval-required" => Some(Some(RuntimeMode::ApprovalRequired)),
        "auto-accept-edits" => Some(Some(RuntimeMode::AutoAcceptEdits)),
        "auto" => Some(Some(RuntimeMode::Auto)),
        "full-access" => Some(Some(RuntimeMode::FullAccess)),
        _ => None,
    }
}

fn interaction_mode(value: &Value) -> Option<Option<ProviderInteractionMode>> {
    match value.as_str()? {
        "inherit" => Some(None),
        "default" => Some(Some(ProviderInteractionMode::Default)),
        "plan" => Some(Some(ProviderInteractionMode::Plan)),
        _ => None,
    }
}

fn role(value: &Value) -> Option<String> {
    let role = value.as_str()?;
    matches!(
        role,
        "implementation" | "research" | "review" | "design" | "test" | "general"
    )
    .then(|| role.to_owned())
}

/// A choice of two words, `false` when it is absent.
fn choice(arguments: &Arguments, key: &str, off: &str, on: &str) -> Option<bool> {
    let chosen = optional(arguments, key, |value| match value.as_str()? {
        word if word == on => Some(true),
        word if word == off => Some(false),
        _ => None,
    });
    chosen.map(Option::unwrap_or_default)
}

impl DelegateTaskInput {
    pub fn decode(arguments: &Arguments) -> Option<Self> {
        Some(Self {
            task: trimmed_within(120_000)(arguments.get("task")?)?,
            target: optional(arguments, "target", target_or_text)?,
            title: optional(arguments, "title", trimmed_within(512))?,
            role: optional(arguments, "role", role)?,
            worktree: choice(arguments, "isolation", "shared", "worktree")?,
            wait: choice(arguments, "mode", "async", "wait")?,
            timeout_ms: optional(arguments, "timeoutMs", Value::as_f64)?,
            client_request_id: client_request_id(arguments)?,
            runtime_mode: optional(arguments, "runtimeMode", runtime_mode)?.flatten(),
            interaction_mode: optional(arguments, "interactionMode", interaction_mode)?.flatten(),
        })
    }
}

impl TaskCancelInput {
    pub fn decode(arguments: &Arguments) -> Option<Self> {
        let reason = |value: &Value| {
            let reason = value.as_str()?;
            (reason.encode_utf16().count() <= 2_000).then(|| reason.to_owned())
        };
        Some(Self {
            task_id: trimmed(arguments.get("taskId")?)?,
            reason: optional(arguments, "reason", reason)?,
            client_request_id: client_request_id(arguments)?,
        })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn arguments(value: &Value) -> Arguments {
        value.as_object().unwrap().clone()
    }

    #[test]
    fn decodes_delegate_task_arguments_as_the_schema_does() {
        let input = DelegateTaskInput::decode(&arguments(&json!({
            "task": "  Review.  ",
            "target": "{\"driverKind\":\"codex\",\"options\":{\" effort \":\"high\"},\"extra\":1}",
            "mode": "wait",
            "isolation": "shared",
            "runtimeMode": "inherit",
            "interactionMode": "plan",
        })))
        .expect("input");
        assert_eq!(input.task, "Review.");
        assert!(input.wait && !input.worktree);
        assert_eq!(input.runtime_mode, None);
        assert_eq!(input.interaction_mode, Some(ProviderInteractionMode::Plan));
        let target = input.target.expect("target");
        assert_eq!(target.driver_kind.as_deref(), Some("codex"));
        assert_eq!(target.options.expect("options")[0].id, "effort");
    }

    #[test]
    fn leaves_arguments_it_cannot_decode_to_node() {
        for value in [
            json!({}),
            json!({ "task": "   " }),
            json!({ "task": "a", "title": null }),
            json!({ "task": "a", "target": { "providerInstanceId": "not a slug" } }),
            json!({ "task": "a", "mode": "later" }),
            json!({ "task": "a", "clientRequestId": "x".repeat(257) }),
        ] {
            assert!(
                DelegateTaskInput::decode(&arguments(&value)).is_none(),
                "{value}"
            );
        }
        let long = json!({ "taskId": "t", "reason": "x".repeat(2_001) });
        assert!(TaskCancelInput::decode(&arguments(&long)).is_none());
    }
}

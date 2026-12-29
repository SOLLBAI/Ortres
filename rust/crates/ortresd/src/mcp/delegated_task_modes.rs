#![allow(dead_code)]

//! Port of `apps/server/src/mcp/delegatedTaskModes.ts`.

use crate::managed_settings::RuntimeMode;
use crate::mcp::mcp_invocation_context::{OrchestratorMcpFailure, ProviderInteractionMode};

/// `runtimeModeRank`: how much a runtime mode allows, narrowest first.
pub fn runtime_mode_rank(mode: RuntimeMode) -> u8 {
    match mode {
        RuntimeMode::ApprovalRequired => 0,
        RuntimeMode::AutoAcceptEdits => 1,
        RuntimeMode::Auto => 2,
        RuntimeMode::FullAccess => 3,
    }
}

/// `interactionModeRank`: plan, then default.
pub fn interaction_mode_rank(mode: ProviderInteractionMode) -> u8 {
    match mode {
        ProviderInteractionMode::Plan => 0,
        ProviderInteractionMode::Default => 1,
    }
}

/// The `target` of `resolveRuntimeMode`: the provider the child runs on.
#[derive(Debug, Clone, Copy)]
pub struct TargetModes<'a> {
    pub instance_id: &'a str,
    pub supported_runtime_modes: Option<&'a [RuntimeMode]>,
}

/// `resolveRuntimeMode`: the mode asked for, never broader than the parent's. `requested` is `None`
/// for `inherit` or no value. An inherited mode the target does not offer steps down to the broadest
/// one it does; an explicitly requested one is refused instead.
pub fn resolve_runtime_mode(
    parent_mode: RuntimeMode,
    requested: Option<RuntimeMode>,
    target: Option<TargetModes<'_>>,
) -> Result<RuntimeMode, OrchestratorMcpFailure> {
    let resolved = requested.unwrap_or(parent_mode);
    if runtime_mode_rank(resolved) > runtime_mode_rank(parent_mode) {
        return Err(OrchestratorMcpFailure {
            code: "runtime_mode_escalation_denied",
            message: format!(
                "Child runtime mode {} is broader than parent mode {}.",
                resolved.as_str(),
                parent_mode.as_str()
            ),
        });
    }
    let Some((instance_id, supported)) = target.and_then(|target| {
        let supported = target.supported_runtime_modes?;
        (!supported.is_empty() && !supported.contains(&resolved))
            .then_some((target.instance_id, supported))
    }) else {
        return Ok(resolved);
    };
    if requested.is_some() {
        let offered: Vec<&str> = supported.iter().map(|mode| mode.as_str()).collect();
        return Err(OrchestratorMcpFailure {
            code: "invalid_request",
            message: format!(
                "Provider {instance_id} does not offer runtime mode {}, so it would run as approval-required. Use one of: {}.",
                resolved.as_str(),
                offered.join(", ")
            ),
        });
    }
    Ok(supported
        .iter()
        .copied()
        .filter(|mode| runtime_mode_rank(*mode) <= runtime_mode_rank(resolved))
        .max_by_key(|mode| runtime_mode_rank(*mode))
        .unwrap_or(RuntimeMode::ApprovalRequired))
}

/// `resolveInteractionMode`.
pub fn resolve_interaction_mode(
    parent_mode: ProviderInteractionMode,
    requested: Option<ProviderInteractionMode>,
) -> Result<ProviderInteractionMode, OrchestratorMcpFailure> {
    let resolved = requested.unwrap_or(parent_mode);
    if interaction_mode_rank(resolved) > interaction_mode_rank(parent_mode) {
        return Err(OrchestratorMcpFailure {
            code: "interaction_mode_escalation_denied",
            message: format!(
                "Child interaction mode {} is broader than parent mode {}.",
                resolved.as_str(),
                parent_mode.as_str()
            ),
        });
    }
    Ok(resolved)
}

/// `taskPrompt`: the task as its child receives it, with the role the caller asked for.
pub fn task_prompt(task: &str, role: Option<&str>) -> String {
    match role {
        None | Some("general") => task.to_owned(),
        Some(role) => format!("Act as the {role} sub-agent for this task.\n\n{task}"),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn steps_an_inherited_mode_down_and_refuses_an_asked_one() {
        let supported = [RuntimeMode::ApprovalRequired, RuntimeMode::AutoAcceptEdits];
        let target = Some(TargetModes {
            instance_id: "cursor",
            supported_runtime_modes: Some(&supported),
        });
        assert_eq!(
            resolve_runtime_mode(RuntimeMode::FullAccess, None, target),
            Ok(RuntimeMode::AutoAcceptEdits)
        );
        let refused =
            resolve_runtime_mode(RuntimeMode::FullAccess, Some(RuntimeMode::Auto), target)
                .unwrap_err();
        assert_eq!(refused.code, "invalid_request");
        assert_eq!(
            refused.message,
            "Provider cursor does not offer runtime mode auto, so it would run as approval-required. Use one of: approval-required, auto-accept-edits."
        );
        assert_eq!(task_prompt("Do it.", Some("general")), "Do it.");
        assert_eq!(
            task_prompt("Do it.", Some("review")),
            "Act as the review sub-agent for this task.\n\nDo it."
        );
    }
}

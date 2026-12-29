//! What the loaders need from `threadAccess.ts`, `linkOrigin.ts` and `delegatedTaskModes.ts`.

// Stand-ins with the signatures of `thread_access`, `link_origin` and `delegated_task_modes`; swap for them once merged.

use ortres_shared::agent_awareness::encode_uri_component;
use ortres_shared::thread_links::{
    has_thread_links, parse_thread_link_href, thread_link_candidates, thread_link_refs,
};
use serde_json::Value;

use super::OrchestratorMcpService;
use crate::managed_settings::RuntimeMode;
use crate::mcp::mcp_invocation_context::{
    ClientModes, McpInvocationScope, OrchestratorMcpFailure, ProviderInteractionMode,
};

const DELEGATED_TASK_PREFIX: &str = "thread:delegated-task:";

fn field<'a>(record: &'a Value, key: &str) -> Option<&'a str> {
    record.get(key).and_then(Value::as_str)
}

fn unset(record: &Value, key: &str) -> bool {
    record.get(key).is_none_or(Value::is_null)
}

pub(super) fn runtime_mode_of(record: &Value) -> Option<RuntimeMode> {
    match field(record, "runtimeMode")? {
        "approval-required" => Some(RuntimeMode::ApprovalRequired),
        "auto-accept-edits" => Some(RuntimeMode::AutoAcceptEdits),
        "auto" => Some(RuntimeMode::Auto),
        "full-access" => Some(RuntimeMode::FullAccess),
        _ => None,
    }
}

pub(super) fn modes_of(record: &Value) -> Option<ClientModes> {
    let interaction_mode = match field(record, "interactionMode")? {
        "default" => ProviderInteractionMode::Default,
        "plan" => ProviderInteractionMode::Plan,
        _ => return None,
    };
    Some(ClientModes {
        runtime_mode: runtime_mode_of(record)?,
        interaction_mode,
    })
}

fn runtime_mode_rank(mode: RuntimeMode) -> u8 {
    match mode {
        RuntimeMode::ApprovalRequired => 0,
        RuntimeMode::AutoAcceptEdits => 1,
        RuntimeMode::Auto => 2,
        RuntimeMode::FullAccess => 3,
    }
}

/// The `target` of `resolveRuntimeMode`: the provider the child runs on.
#[derive(Debug, Clone, Copy)]
pub(super) struct TargetModes<'a> {
    pub instance_id: &'a str,
    pub supported_runtime_modes: Option<&'a [RuntimeMode]>,
}

/// `resolveRuntimeMode`.
pub(super) fn resolve_runtime_mode(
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
pub(super) fn resolve_interaction_mode(
    parent_mode: ProviderInteractionMode,
    requested: Option<ProviderInteractionMode>,
) -> Result<ProviderInteractionMode, OrchestratorMcpFailure> {
    let resolved = requested.unwrap_or(parent_mode);
    if parent_mode == ProviderInteractionMode::Plan && resolved != ProviderInteractionMode::Plan {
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

/// `assertTargetWithinLimits`.
pub(super) fn assert_target_within_limits(
    limits: ClientModes,
    target: &Value,
) -> Result<(), OrchestratorMcpFailure> {
    let target_modes = modes_of(target).ok_or_else(|| OrchestratorMcpFailure {
        code: "orchestration_error",
        message: "The operation could not be completed.".to_owned(),
    })?;
    resolve_runtime_mode(limits.runtime_mode, Some(target_modes.runtime_mode), None)
        .map(drop)
        .and_then(|()| {
            resolve_interaction_mode(limits.interaction_mode, Some(target_modes.interaction_mode))
                .map(drop)
        })
        .map_err(|error| OrchestratorMcpFailure {
            code: error.code,
            message: format!(
                "Thread \"{}\" runs in {}/{}, above this caller's {}/{} limit. For linked calls, this limit is also capped by the link's approved access. This call does not create an approval request. Have the user act directly in the target thread through an authorized client.",
                field(target, "id").unwrap_or_default(),
                target_modes.runtime_mode.as_str(),
                target_modes.interaction_mode.as_str(),
                limits.runtime_mode.as_str(),
                limits.interaction_mode.as_str(),
            ),
        })
}

fn has_pending_background_subagent(shell: &Value, provider_instance_id: Option<&str>) -> bool {
    shell["pendingBackgroundTasks"]
        .as_array()
        .is_some_and(|tasks| {
            tasks.iter().any(|task| {
                field(task, "kind") == Some("subagent")
                    && field(task, "providerInstanceId") == provider_instance_id
            })
        })
}

/// `isLiveCallerShell`.
pub(super) fn is_live_caller_shell(
    shell: Option<&Value>,
    provider_instance_id: Option<&str>,
) -> bool {
    shell.is_some_and(|shell| {
        unset(shell, "archivedAt")
            && field(shell, "providerInstanceId") == provider_instance_id
            && (!unset(shell, "activeRunId")
                || has_pending_background_subagent(shell, provider_instance_id))
    })
}

/// `fencingLinkOrigin(..) !== undefined`.
fn is_fenced(scope: &McpInvocationScope, caller: Option<&Value>) -> bool {
    let recorded = caller
        .and_then(|caller| caller.get("linkOrigin"))
        .filter(|origin| !origin.is_null());
    match recorded {
        Some(origin) => field(origin, "access") != Some("full-access"),
        None => scope
            .client
            .as_ref()
            .filter(|client| client.linked)
            .is_some_and(|client| client.access.as_str() != "full-access"),
    }
}

fn suggested_thread_id(thread_id: &str) -> Option<String> {
    let Some(rest) = thread_id.strip_prefix(DELEGATED_TASK_PREFIX) else {
        return Some(format!("mcp:{thread_id}"));
    };
    let encoded = encode_uri_component(rest);
    (encoded != rest).then(|| format!("{DELEGATED_TASK_PREFIX}{encoded}"))
}

fn candidate_thread_ids(thread_id: &str, environment_id: &str) -> Vec<String> {
    if !has_thread_links(thread_id) {
        return suggested_thread_id(thread_id).into_iter().collect();
    }
    let refs = match parse_thread_link_href(thread_id) {
        None => thread_link_refs(thread_id, environment_id),
        Some(link) => thread_link_candidates(&link, environment_id),
    };
    refs.into_iter()
        .filter(|reference| reference.environment_id == environment_id)
        .map(|reference| reference.thread_id)
        .collect()
}

impl OrchestratorMcpService {
    /// `threadNotFound`.
    pub(super) async fn thread_not_found(
        &self,
        scope: &McpInvocationScope,
        thread_id: &str,
        message: &str,
    ) -> OrchestratorMcpFailure {
        let mut suggested = None;
        for candidate in candidate_thread_ids(thread_id, &scope.environment_id) {
            let shell = self
                .threads
                .get_thread_shell(&candidate)
                .await
                .ok()
                .flatten();
            if shell.is_some_and(|shell| unset(&shell, "deletedAt")) {
                suggested = Some(candidate);
                break;
            }
        }
        if let Some(suggested) = &suggested
            && has_thread_links(thread_id)
        {
            return OrchestratorMcpFailure {
                code: "thread_not_found",
                message: format!(
                    "`{thread_id}` is a thread link, not a thread id. Pass `{suggested}` instead."
                ),
            };
        }
        let mcp_hint = suggested.map_or_else(String::new, |suggested| {
            format!(" Did you mean `{suggested}`?")
        });
        let caller = match &scope.thread {
            None => None,
            Some(thread) => self
                .threads
                .get_thread_shell(&thread.thread_id)
                .await
                .ok()
                .flatten(),
        };
        let links_hint = if scope.linked_environments == Some(false)
            || scope.client.as_ref().is_some_and(|client| client.linked)
            || is_fenced(scope, caller.as_ref())
        {
            ""
        } else {
            " Thread ids belong to one environment: for a thread on a linked one, find it with `t3_environment_links` and pass its `environmentId` to a tool that takes one."
        };
        OrchestratorMcpFailure {
            code: "thread_not_found",
            message: format!("{message}{mcp_hint}{links_hint}"),
        }
    }
}

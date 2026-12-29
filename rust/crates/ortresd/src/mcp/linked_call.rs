//! A tool call that names another machine, on a server without Node: what `routed` in
//! `McpToolAccess.ts` does with it. Node forwards the calls of its own server.

use serde_json::{Map, Value};

use super::mcp_invocation_context::{
    McpInvocationScope, OrchestratorMcpFailure, ProviderInteractionMode,
};
use super::mcp_tool_access::{
    Access, LinkedStart, RequestedModes, Route, links_unavailable, route, take_environment_id,
};
use super::thread_access::ThreadAccessReads;
use super::tool_handler::ToolOutcome;
use crate::managed_settings::RuntimeMode;
use crate::peer::remote_delegation::RemoteDelegation;

/// The linked environment that a call is for. `None` for one that this machine answers.
pub fn target(
    tool: &str,
    scope: &McpInvocationScope,
    arguments: &Map<String, Value>,
) -> Option<String> {
    let target = take_environment_id(tool, &mut Value::Object(arguments.clone()))?;
    (target != scope.environment_id).then_some(target)
}

fn requested_modes(arguments: &Map<String, Value>) -> RequestedModes {
    let mode = |key: &str| arguments.get(key).and_then(Value::as_str);
    RequestedModes {
        runtime_mode: match mode("runtimeMode") {
            Some("approval-required") => Some(RuntimeMode::ApprovalRequired),
            Some("auto-accept-edits") => Some(RuntimeMode::AutoAcceptEdits),
            Some("auto") => Some(RuntimeMode::Auto),
            Some("full-access") => Some(RuntimeMode::FullAccess),
            _ => None,
        },
        interaction_mode: match mode("interactionMode") {
            Some("default") => Some(ProviderInteractionMode::Default),
            Some("plan") => Some(ProviderInteractionMode::Plan),
            _ => None,
        },
    }
}

/// The rule each tool declares. `None` for a tool that has none for another machine, so a new one
/// is refused until it is named here.
fn access(tool: &str, arguments: &Map<String, Value>) -> Option<Access<'static>> {
    let threads = Access::WritesThreads { threads: &[] };
    let reads_when = |reads: bool| if reads { Access::Reads } else { threads };
    let action = arguments.get("action").and_then(Value::as_str);
    Some(match tool {
        "ci_logs"
        | "list_scheduled_tasks"
        | "list_thread_pull_requests"
        | "orchestrator_capabilities"
        | "pull_request_list"
        | "pull_request_read"
        | "read_pull_request_guide"
        | "t3_agent_profiles"
        | "t3_environment_read"
        | "t3_project_list"
        | "t3_project_read"
        | "t3_thread_list"
        | "t3_thread_read"
        | "t3_thread_search"
        | "t3_thread_wait"
        | "t3_worktree_list" => Access::Reads,
        "t3_thread_transfer" => reads_when(action == Some("status")),
        "t3_thread_configure" => reads_when(!arguments.contains_key("modelSelection")),
        "t3_pending_request" => reads_when(action != Some("respond")),
        "t3_queue" => reads_when(matches!(action, Some("list" | "read"))),
        "link_pull_request"
        | "link_pull_requests"
        | "t3_thread_interrupt"
        | "t3_thread_organize"
        | "t3_thread_send"
        | "t3_thread_update"
        | "t3_workflow_stop"
        | "unlink_pull_request"
        | "unlink_pull_requests"
        | "unwatch_pull_request"
        | "watch_pull_request" => threads,
        "ci_rerun"
        | "pull_request_create"
        | "pull_request_merge"
        | "pull_request_respond"
        | "pull_request_review"
        | "pull_request_update"
        | "write_pull_request_guides" => Access::WritesWithCapability,
        "delete_scheduled_task" => Access::Writes {
            linked_callers_allowed: false,
        },
        "schedule_task" if arguments.contains_key("scheduledTaskId") => Access::Writes {
            linked_callers_allowed: false,
        },
        "schedule_task" => Access::StartsThreads {
            requested: RequestedModes::default(),
            linked: LinkedStart::Refused("schedule tasks in this environment"),
        },
        "t3_thread_launch" => Access::StartsThreads {
            requested: requested_modes(arguments),
            linked: LinkedStart::Stamped,
        },
        "run_scheduled_task_now"
        | "t3_environment_preferences_update"
        | "t3_project_delete"
        | "t3_project_update" => Access::WritesEnvironment {
            linked_callers_allowed: false,
        },
        "t3_project_clone" | "t3_project_create" => Access::WritesEnvironment {
            linked_callers_allowed: true,
        },
        _ => return None,
    })
}

/// Checks the caller here, then has the linked environment run the call. The arguments are decoded.
pub async fn call<T: ThreadAccessReads + ?Sized>(
    tool: &str,
    scope: &McpInvocationScope,
    threads: &T,
    remote: Option<&RemoteDelegation>,
    target: String,
    arguments: Map<String, Value>,
) -> ToolOutcome {
    match forward(tool, scope, threads, remote, target, arguments).await {
        Ok(result) => ToolOutcome::Success(result),
        Err(failure) => failure.into(),
    }
}

async fn forward<T: ThreadAccessReads + ?Sized>(
    tool: &str,
    scope: &McpInvocationScope,
    threads: &T,
    remote: Option<&RemoteDelegation>,
    target: String,
    arguments: Map<String, Value>,
) -> Result<Value, OrchestratorMcpFailure> {
    let access = access(tool, &arguments).ok_or_else(links_unavailable)?;
    let Route::Linked(target) = route(&access, scope, threads, Some(target)).await? else {
        return Err(links_unavailable());
    };
    let remote = remote.ok_or_else(links_unavailable)?;
    let request = (tool == "t3_thread_send").then(|| arguments.clone());
    let answer = remote
        .forwarding
        .call(scope, tool, &target, arguments)
        .await?;
    match request {
        Some(request) => remote.follow_up(scope, &target, &request, answer).await,
        None => Ok(answer),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::super::mcp_tool_access::LINKED_ENVIRONMENT_TOOLS;
    use super::*;

    fn rule(tool: &str, arguments: Value) -> Access<'static> {
        access(tool, arguments.as_object().unwrap()).unwrap()
    }

    #[test]
    fn every_tool_that_takes_a_linked_environment_has_a_rule_for_it() {
        for tool in LINKED_ENVIRONMENT_TOOLS {
            assert!(rule(tool, json!({})).has_remote_check(), "{tool}");
        }
        for tool in ["delegate_task", "t3_environment_link", "html_render"] {
            assert!(access(tool, &Map::new()).is_none(), "{tool}");
        }
    }

    #[test]
    fn a_tool_that_reads_or_writes_goes_by_its_arguments() {
        let threads = Access::WritesThreads { threads: &[] };
        for (tool, reads, writes) in [
            (
                "t3_thread_transfer",
                json!({ "action": "status" }),
                json!({ "action": "import" }),
            ),
            (
                "t3_thread_configure",
                json!({}),
                json!({ "modelSelection": {} }),
            ),
            (
                "t3_pending_request",
                json!({ "action": "read" }),
                json!({ "action": "respond" }),
            ),
            (
                "t3_queue",
                json!({ "action": "list" }),
                json!({ "action": "cancel" }),
            ),
        ] {
            assert_eq!(rule(tool, reads), Access::Reads, "{tool}");
            assert_eq!(rule(tool, writes), threads, "{tool}");
        }
        let launch = rule("t3_thread_launch", json!({ "runtimeMode": "auto" }));
        assert_eq!(
            launch,
            Access::StartsThreads {
                requested: RequestedModes {
                    runtime_mode: Some(RuntimeMode::Auto),
                    interaction_mode: None,
                },
                linked: LinkedStart::Stamped,
            }
        );
    }
}

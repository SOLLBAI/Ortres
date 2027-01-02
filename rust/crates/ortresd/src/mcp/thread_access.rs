#![allow(dead_code)]

//! Port of `apps/server/src/mcp/threadAccess.ts`: which threads a caller may see or change. The TS
//! effects take the scope and the thread service from their context; here both are passed in.
//! Thread records are in their encoded form.

use std::fmt;

use futures::FutureExt;
use futures::future::BoxFuture;
use ortres_orchestration::orchestrator::OrchestratorError;
use ortres_orchestration::thread_management_service::{
    self, ProjectThread, ThreadManagementError, ThreadManagementFailure, ThreadManagementService,
};
use ortres_shared::agent_awareness::encode_uri_component;
use ortres_shared::thread_links::{
    has_thread_links, parse_thread_link_href, thread_link_candidates, thread_link_refs,
};
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::Value;

use crate::managed_settings::RuntimeMode;
use crate::mcp::delegated_task_modes::{resolve_interaction_mode, resolve_runtime_mode};
use crate::mcp::link_origin::fencing_link_origin;
use crate::mcp::mcp_invocation_context::{
    ClientModes, McpCapability, McpInvocationScope, OrchestratorMcpFailure,
    ProviderInteractionMode, client_mode_ceiling,
};

const DELEGATED_TASK_PREFIX: &str = "thread:delegated-task:";

/// The reads of `ThreadManagementService` that access checks need.
pub trait ThreadAccessReads: Send + Sync {
    /// `getThreadShell`.
    fn get_thread_shell<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, OrchestratorError>>;

    /// `getProjectThreadRecords`.
    fn get_project_thread_records<'a>(
        &'a self,
        input: ProjectThread<'a>,
        fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, ThreadManagementError>>;
}

/// The same reads of the service without its layer scope.
impl ThreadAccessReads for thread_management_service::ThreadManagement {
    fn get_thread_shell<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, OrchestratorError>> {
        self.get_thread_shell(thread_id).boxed()
    }

    fn get_project_thread_records<'a>(
        &'a self,
        input: ProjectThread<'a>,
        fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, ThreadManagementError>> {
        self.get_project_thread_records(input, fields, filter)
            .boxed()
    }
}

impl ThreadAccessReads for ThreadManagementService {
    fn get_thread_shell<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, OrchestratorError>> {
        let management: &thread_management_service::ThreadManagement = self;
        management.get_thread_shell(thread_id).boxed()
    }

    fn get_project_thread_records<'a>(
        &'a self,
        input: ProjectThread<'a>,
        fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, ThreadManagementError>> {
        let management: &thread_management_service::ThreadManagement = self;
        management
            .get_project_thread_records(input, fields, filter)
            .boxed()
    }
}

fn field<'a>(record: &'a Value, key: &str) -> Option<&'a str> {
    record.get(key).and_then(Value::as_str)
}

/// A key that is absent or `null`.
fn unset(record: &Value, key: &str) -> bool {
    record.get(key).is_none_or(Value::is_null)
}

fn runtime_mode(record: &Value) -> Option<RuntimeMode> {
    match field(record, "runtimeMode")? {
        "approval-required" => Some(RuntimeMode::ApprovalRequired),
        "auto-accept-edits" => Some(RuntimeMode::AutoAcceptEdits),
        "auto" => Some(RuntimeMode::Auto),
        "full-access" => Some(RuntimeMode::FullAccess),
        _ => None,
    }
}

fn modes(record: &Value) -> Option<ClientModes> {
    let interaction_mode = match field(record, "interactionMode")? {
        "default" => ProviderInteractionMode::Default,
        "plan" => ProviderInteractionMode::Plan,
        _ => return None,
    };
    Some(ClientModes {
        runtime_mode: runtime_mode(record)?,
        interaction_mode,
    })
}

fn suggested_thread_id(thread_id: &str) -> Option<String> {
    let Some(rest) = thread_id.strip_prefix(DELEGATED_TASK_PREFIX) else {
        return Some(format!("mcp:{thread_id}"));
    };
    let encoded = encode_uri_component(rest);
    (encoded != rest).then(|| format!("{DELEGATED_TASK_PREFIX}{encoded}"))
}

/// A pasted link (bare, Markdown, or hosted) names its thread; only this environment's can be read
/// here.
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

/// `threadNotFound`: the failure for a thread id that names nothing, with the id it may have meant.
/// The id is never rewritten, so permission checks keyed on it still hold.
pub async fn thread_not_found<T: ThreadAccessReads + ?Sized>(
    threads: &T,
    scope: &McpInvocationScope,
    thread_id: &str,
    message: &str,
) -> OrchestratorMcpFailure {
    let mut suggested = None;
    for candidate in candidate_thread_ids(thread_id, &scope.environment_id) {
        let shell = threads.get_thread_shell(&candidate).await.ok().flatten();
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
        Some(thread) => threads
            .get_thread_shell(&thread.thread_id)
            .await
            .ok()
            .flatten(),
    };
    // A peer link's caller would be pointed at this machine's links, and a fenced one may not use
    // them.
    let links_hint = if scope.linked_environments == Some(false)
        || scope.client.as_ref().is_some_and(|client| client.linked)
        || fencing_link_origin(scope, caller.as_ref()).is_some()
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

/// `unavailable`.
pub fn unavailable() -> OrchestratorMcpFailure {
    OrchestratorMcpFailure {
        code: "orchestration_error",
        message: "The operation could not be completed.".to_owned(),
    }
}

/// `dispatchFailure`.
pub fn dispatch_failure(error: &ThreadManagementFailure) -> OrchestratorMcpFailure {
    match error.tag() {
        "ThreadManagementProviderInstanceDisabledError"
        | "OrchestratorRuntimeModeAboveCeilingError"
        | "OrchestratorProviderSelectionBusyError" => OrchestratorMcpFailure {
            code: "invalid_request",
            message: error.to_string(),
        },
        "OrchestratorDispatchError" | "OrchestratorCommandRejectedError" => {
            let encoded = error.to_value();
            match encoded
                .as_ref()
                .and_then(|encoded| encoded.get("cause"))
                .and_then(|cause| {
                    cause
                        .as_str()
                        .or_else(|| cause.get("message").and_then(Value::as_str))
                })
                .filter(|cause| !cause.is_empty())
            {
                Some(cause) => OrchestratorMcpFailure {
                    code: "orchestration_error",
                    message: cause.chars().take(1000).collect(),
                },
                None => unavailable(),
            }
        }
        _ => unavailable(),
    }
}

/// `CallerLimits`.
pub type CallerLimits = ClientModes;

/// `Caller`. `shell` is `caller`, the calling thread; a client from outside has none. The thread
/// service is not held here: callers pass it where it is read.
pub struct Caller<'a> {
    pub scope: &'a McpInvocationScope,
    pub shell: Option<Value>,
    pub limits: CallerLimits,
}

/// The thread record is left out.
impl fmt::Debug for Caller<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Caller")
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}

/// `readCaller`.
pub async fn read_caller<'a, T: ThreadAccessReads + ?Sized>(
    scope: &'a McpInvocationScope,
    threads: &T,
) -> Result<Caller<'a>, OrchestratorMcpFailure> {
    if !scope.capabilities.contains(&McpCapability::Orchestration) {
        return Err(OrchestratorMcpFailure {
            code: "capability_denied",
            message: "This credential cannot control threads.".to_owned(),
        });
    }
    load_caller(scope, threads).await
}

/// `loadCaller`.
pub async fn load_caller<'a, T: ThreadAccessReads + ?Sized>(
    scope: &'a McpInvocationScope,
    threads: &T,
) -> Result<Caller<'a>, OrchestratorMcpFailure> {
    let Some(thread) = &scope.thread else {
        return Ok(Caller {
            scope,
            shell: None,
            limits: client_mode_ceiling(scope.client.as_ref()),
        });
    };
    let shell = threads
        .get_thread_shell(&thread.thread_id)
        .await
        .map_err(|_| unavailable())?;
    let Some(shell) = shell.filter(|shell| unset(shell, "deletedAt")) else {
        return Err(OrchestratorMcpFailure {
            code: "thread_not_found",
            message: "The calling thread was not found.".to_owned(),
        });
    };
    let limits = modes(&shell).ok_or_else(unavailable)?;
    Ok(Caller {
        scope,
        shell: Some(shell),
        limits,
    })
}

/// `assertTargetWithinLimits`. A target whose modes cannot be read is refused as `unavailable`.
pub fn assert_target_within_limits(
    limits: CallerLimits,
    target: &Value,
) -> Result<(), OrchestratorMcpFailure> {
    let target_modes = modes(target).ok_or_else(unavailable)?;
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

/// `hasPendingBackgroundSubagent`. The orchestration crate's copy is not public.
fn has_pending_background_subagent(shell: &Value, provider_instance_id: Option<&str>) -> bool {
    shell
        .get("pendingBackgroundTasks")
        .and_then(Value::as_array)
        .is_some_and(|tasks| {
            tasks.iter().any(|task| {
                field(task, "kind") == Some("subagent")
                    && field(task, "providerInstanceId") == provider_instance_id
            })
        })
}

/// `isLiveCallerShell`: background subagents keep their credentials until the provider exits;
/// archived threads and other instances cannot act.
pub fn is_live_caller_shell(shell: Option<&Value>, provider_instance_id: Option<&str>) -> bool {
    shell.is_some_and(|shell| {
        unset(shell, "archivedAt")
            && field(shell, "providerInstanceId") == provider_instance_id
            && (!unset(shell, "activeRunId")
                || has_pending_background_subagent(shell, provider_instance_id))
    })
}

/// `assertLiveCaller`: a thread caller needs a live run, or its background subagent, in an
/// unarchived thread. OAuth clients rely on their session and ceiling.
pub fn assert_live_caller(context: &Caller<'_>) -> Result<(), OrchestratorMcpFailure> {
    let Some(shell) = &context.shell else {
        return Ok(());
    };
    let instance = context
        .scope
        .thread
        .as_ref()
        .map(|thread| thread.provider_instance_id.as_str());
    if is_live_caller_shell(Some(shell), instance) {
        return Ok(());
    }
    Err(OrchestratorMcpFailure {
        code: "parent_not_active",
        message: "The calling provider no longer owns an active thread run.".to_owned(),
    })
}

/// `assertFullAccess`.
pub fn assert_full_access(
    context: &Caller<'_>,
    message: &str,
) -> Result<(), OrchestratorMcpFailure> {
    if context.limits.runtime_mode == RuntimeMode::FullAccess
        && context.limits.interaction_mode == ProviderInteractionMode::Default
    {
        return Ok(());
    }
    Err(OrchestratorMcpFailure {
        code: "capability_denied",
        message: message.to_owned(),
    })
}

/// `assertBroadestAccess`: for work whose definition picks its own modes, the caller must hold the
/// broadest modes a thread may run in here.
pub fn assert_broadest_access(
    context: &Caller<'_>,
    what: &str,
) -> Result<(), OrchestratorMcpFailure> {
    let broadest = context
        .scope
        .runtime_mode_ceiling
        .unwrap_or(RuntimeMode::FullAccess);
    if resolve_runtime_mode(context.limits.runtime_mode, Some(broadest), None).is_ok()
        && context.limits.interaction_mode == ProviderInteractionMode::Default
    {
        return Ok(());
    }
    Err(OrchestratorMcpFailure {
        code: "capability_denied",
        message: format!(
            "Only a caller with {}/default access can {what}, because that work picks its own modes. This caller is limited to {}/{}.",
            broadest.as_str(),
            context.limits.runtime_mode.as_str(),
            context.limits.interaction_mode.as_str(),
        ),
    })
}

fn target_required(argument: &str) -> OrchestratorMcpFailure {
    OrchestratorMcpFailure {
        code: "target_required",
        message: format!(
            "Pass {argument}: this MCP client is not running inside an Ortres thread."
        ),
    }
}

/// `resolveProjectId`.
pub fn resolve_project_id(
    context: &Caller<'_>,
    project_id: Option<&str>,
) -> Result<String, OrchestratorMcpFailure> {
    project_id
        .or_else(|| field(context.shell.as_ref()?, "projectId"))
        .map(str::to_owned)
        .ok_or_else(|| target_required("projectId"))
}

fn resolve_thread_id(
    context: &Caller<'_>,
    thread_id: Option<&str>,
) -> Result<String, OrchestratorMcpFailure> {
    thread_id
        .or_else(|| field(context.shell.as_ref()?, "id"))
        .map(str::to_owned)
        .ok_or_else(|| target_required("threadId"))
}

/// `readThread`: the caller, with the records of the thread it names or of its own.
pub async fn read_thread<'a, T: ThreadAccessReads + ?Sized>(
    scope: &'a McpInvocationScope,
    threads: &T,
    thread_id: Option<&str>,
    fields: &[ProjectionRecordField],
    mut filter: ProjectionRecordFilter,
) -> Result<(Caller<'a>, ThreadRecords), OrchestratorMcpFailure> {
    let context = read_caller(scope, threads).await?;
    let target_id = resolve_thread_id(&context, thread_id)?;
    let shell = threads
        .get_thread_shell(&target_id)
        .await
        .map_err(|_| unavailable())?;
    let Some(shell) = shell.filter(|shell| unset(shell, "deletedAt")) else {
        return Err(
            thread_not_found(threads, scope, &target_id, "The thread was not found.").await,
        );
    };
    filter
        .turn_item_types
        .get_or_insert_with(|| vec!["user_input_request".to_owned()]);
    let input = ProjectThread {
        project_id: field(&shell, "projectId").ok_or_else(unavailable)?,
        thread_id: &target_id,
    };
    let records = threads
        .get_project_thread_records(input, fields, filter)
        .await
        .map_err(|error| match error {
            ThreadManagementError::ThreadNotFound { .. } => OrchestratorMcpFailure {
                code: "thread_not_found",
                message: "The thread was not found.".to_owned(),
            },
            _ => unavailable(),
        })?;
    Ok((context, records))
}

/// `newCommandId`.
pub fn new_command_id() -> String {
    format!("mcp:{}", uuid::Uuid::new_v4())
}

#[cfg(test)]
#[path = "thread_access_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(crate) mod tests;

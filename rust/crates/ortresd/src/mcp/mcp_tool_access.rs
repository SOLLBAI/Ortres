#![allow(dead_code)]

//! Port of `apps/server/src/mcp/McpToolAccess.ts`: who may call which tool.
//!
//! TypeScript declares a handler by wrapping it in `reads`, `writes` and so on. Here a tool names
//! its rule as an [`Access`], and a handler takes a [`Checked`], which only [`check_here`] builds,
//! so no handler runs unchecked. `either` needs no rule of its own: the server picks the `Access`
//! from the parameters. What `afterForwarding` adds runs on [`Route::Linked`].

use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};

use ortres_orchestration::dispatch_mode_limit::{self as limit, DispatchModeLimitValue};
use ortres_orchestration::orchestrator::with_dispatch_mode_limit;
use ortres_shared::js_text::js_trim;
use serde_json::Value;

use crate::auth::pairing_grant_store::AuthMcpClientAccess;
use crate::managed_settings::RuntimeMode;
use crate::mcp::delegated_task_modes::{resolve_interaction_mode, resolve_runtime_mode};
use crate::mcp::link_origin::{
    OrchestrationV2LinkOrigin, assert_full_access_naming_link, assert_not_linked, assert_same_link,
    caller_link_origin,
};
use crate::mcp::mcp_invocation_context::{
    McpInvocationScope, OrchestratorMcpFailure, ProviderInteractionMode, require_thread_scope,
};
use crate::mcp::thread_access::{
    Caller, ThreadAccessReads, assert_broadest_access, assert_full_access, assert_live_caller,
    assert_target_within_limits, load_caller, read_caller, unavailable,
};

const FULL_ACCESS_REQUIRED: &str = "Changing projects or environment settings needs a live full-access/default calling thread or a full-access client.";
const CHANGES_ENVIRONMENT: &str = "change projects or environment settings";

/// The tools whose `environmentId` is `OrchestratorMcpEnvironmentTarget`: they run in the linked
/// environment it names. Other tools may name an environment for their own reasons.
pub const LINKED_ENVIRONMENT_TOOLS: [&str; 47] = [
    "ci_logs",
    "ci_rerun",
    "delete_scheduled_task",
    "link_pull_request",
    "link_pull_requests",
    "list_scheduled_tasks",
    "list_thread_pull_requests",
    "orchestrator_capabilities",
    "pull_request_create",
    "pull_request_list",
    "pull_request_merge",
    "pull_request_read",
    "pull_request_respond",
    "pull_request_review",
    "pull_request_update",
    "read_pull_request_guide",
    "run_scheduled_task_now",
    "schedule_task",
    "t3_agent_profiles",
    "t3_environment_preferences_update",
    "t3_environment_read",
    "t3_pending_request",
    "t3_project_clone",
    "t3_project_create",
    "t3_project_delete",
    "t3_project_list",
    "t3_project_read",
    "t3_project_update",
    "t3_queue",
    "t3_thread_configure",
    "t3_thread_interrupt",
    "t3_thread_launch",
    "t3_thread_list",
    "t3_thread_organize",
    "t3_thread_read",
    "t3_thread_search",
    "t3_thread_send",
    "t3_thread_transfer",
    "t3_thread_update",
    "t3_thread_wait",
    "t3_workflow_stop",
    "t3_worktree_list",
    "unlink_pull_request",
    "unlink_pull_requests",
    "unwatch_pull_request",
    "watch_pull_request",
    "write_pull_request_guides",
];

/// What a linked caller of a tool that starts threads gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkedStart<'a> {
    /// Threads stamped with its `linkOrigin`.
    Stamped,
    /// A refusal, where the tool cannot carry an origin: the `what` of "it cannot …".
    Refused(&'a str),
}

/// The modes a call asks for; `None` is `inherit` or no value.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RequestedModes {
    pub runtime_mode: Option<RuntimeMode>,
    pub interaction_mode: Option<ProviderInteractionMode>,
}

/// `StartedModes`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartedModes {
    pub runtime_mode: RuntimeMode,
    pub interaction_mode: ProviderInteractionMode,
    /// The linked environment the caller acts for. The thread must carry it.
    pub link_origin: Option<OrchestrationV2LinkOrigin>,
}

/// The access rule of one call, named after the TypeScript declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access<'a> {
    /// `reads`.
    Reads,
    /// `readsAsCaller`.
    ReadsAsCaller,
    /// `actsAsCaller`.
    ActsAsCaller,
    /// `writes`: changes something that belongs to no thread. `linked_callers_allowed` is
    /// `linkedCallers: "allowed"`.
    Writes { linked_callers_allowed: bool },
    /// `writesOwnerWork`: drives work that runs in modes its definition picks.
    WritesOwnerWork { what: &'a str },
    /// `writesWithCapability`: the handler checks the capability.
    WritesWithCapability,
    /// `writesThreads`, with the threads the parameters name.
    WritesThreads { threads: &'a [Option<&'a str>] },
    /// `startsThreads`.
    StartsThreads {
        requested: RequestedModes,
        linked: LinkedStart<'a>,
    },
    /// `writesEnvironment`. Call [`check_here`] again after a wait, before writing: the caller's
    /// modes may have changed.
    WritesEnvironment { linked_callers_allowed: bool },
}

impl Access<'_> {
    /// Whether a call of this rule can be checked for a linked environment. `either` has one if
    /// any of its rules does.
    pub fn has_remote_check(&self) -> bool {
        !matches!(self, Self::ReadsAsCaller | Self::ActsAsCaller)
    }
}

/// A call that passed its access rule. Only [`check_here`] builds one.
#[derive(Debug)]
pub struct Checked<'a> {
    caller: Option<Caller<'a>>,
    started: Option<StartedModes>,
    limit: Option<DispatchModeLimitValue>,
}

impl<'a> Checked<'a> {
    fn new(caller: Option<Caller<'a>>) -> Self {
        Self {
            caller,
            started: None,
            limit: None,
        }
    }

    /// The caller the rule read; `Reads` and `ReadsAsCaller` read none.
    pub fn caller(&self) -> Option<&Caller<'a>> {
        self.caller.as_ref()
    }

    /// The modes of `StartsThreads`.
    pub fn started(&self) -> Option<&StartedModes> {
        self.started.as_ref()
    }

    /// `Effect.provideService(DispatchModeLimit, …)`: runs the handler of `WritesThreads` so that
    /// the orchestrator rechecks the caller's limit under its lock. A task the handler spawns does
    /// not inherit it.
    pub async fn limited<T>(&self, handler: impl Future<Output = T>) -> T {
        match &self.limit {
            None => handler.await,
            Some(limit) => with_dispatch_mode_limit(limit.clone(), handler).await,
        }
    }

    /// `escalationDenied`: set when the orchestrator refused a command under [`Self::limited`]. It
    /// replaces the handler's own error, which may have wrapped the refusal.
    pub fn escalation_denied(&self) -> Option<OrchestratorMcpFailure> {
        let refused = self.limit.as_ref()?.refused.as_ref()?;
        let refusal = refused
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()?;
        Some(OrchestratorMcpFailure {
            code: match refusal.mode {
                limit::ExceededMode::Runtime => "runtime_mode_escalation_denied",
                limit::ExceededMode::Interaction => "interaction_mode_escalation_denied",
            },
            message: format!(
                "Thread {} now runs in {}/{} mode, above this caller's. Its user changed it while this call ran.",
                refusal.thread_id,
                refusal.runtime_mode.as_str(),
                refusal.interaction_mode.as_str(),
            ),
        })
    }
}

fn dispatch_limit(caller: &Caller<'_>) -> DispatchModeLimitValue {
    DispatchModeLimitValue {
        runtime_mode: match caller.limits.runtime_mode {
            RuntimeMode::ApprovalRequired => limit::RuntimeMode::ApprovalRequired,
            RuntimeMode::AutoAcceptEdits => limit::RuntimeMode::AutoAcceptEdits,
            RuntimeMode::Auto => limit::RuntimeMode::Auto,
            RuntimeMode::FullAccess => limit::RuntimeMode::FullAccess,
        },
        interaction_mode: match caller.limits.interaction_mode {
            ProviderInteractionMode::Default => limit::ProviderInteractionMode::Default,
            ProviderInteractionMode::Plan => limit::ProviderInteractionMode::Plan,
        },
        refused: Some(Arc::new(Mutex::new(None))),
    }
}

fn refuse_read_only_client(scope: &McpInvocationScope) -> Result<(), OrchestratorMcpFailure> {
    if scope
        .client
        .as_ref()
        .is_some_and(|client| client.access == AuthMcpClientAccess::ReadOnly)
    {
        return Err(OrchestratorMcpFailure {
            code: "capability_denied",
            message: "This tool changes the environment, and this MCP client was approved for read-only access.".to_owned(),
        });
    }
    Ok(())
}

async fn writing_caller<'a, T: ThreadAccessReads + ?Sized>(
    scope: &'a McpInvocationScope,
    threads: &T,
) -> Result<Caller<'a>, OrchestratorMcpFailure> {
    refuse_read_only_client(scope)?;
    let caller = load_caller(scope, threads).await?;
    assert_live_caller(&caller)?;
    Ok(caller)
}

async fn orchestrating_caller<'a, T: ThreadAccessReads + ?Sized>(
    scope: &'a McpInvocationScope,
    threads: &T,
) -> Result<Caller<'a>, OrchestratorMcpFailure> {
    refuse_read_only_client(scope)?;
    let caller = read_caller(scope, threads).await?;
    assert_live_caller(&caller)?;
    Ok(caller)
}

fn started_modes(
    caller: &Caller<'_>,
    requested: RequestedModes,
) -> Result<StartedModes, OrchestratorMcpFailure> {
    Ok(StartedModes {
        runtime_mode: resolve_runtime_mode(
            caller.limits.runtime_mode,
            requested.runtime_mode,
            None,
        )?,
        interaction_mode: resolve_interaction_mode(
            caller.limits.interaction_mode,
            requested.interaction_mode,
        )?,
        link_origin: caller_link_origin(caller.scope, caller.shell.as_ref()),
    })
}

/// The check a declaration runs before its handler, for a call that runs here.
pub async fn check_here<'a, T: ThreadAccessReads + ?Sized>(
    access: &Access<'_>,
    scope: &'a McpInvocationScope,
    threads: &T,
) -> Result<Checked<'a>, OrchestratorMcpFailure> {
    match *access {
        Access::Reads => Ok(Checked::new(None)),
        Access::ReadsAsCaller => {
            require_thread_scope(scope, "This tool")?;
            Ok(Checked::new(None))
        }
        Access::ActsAsCaller => {
            require_thread_scope(scope, "This tool")?;
            Ok(Checked::new(Some(writing_caller(scope, threads).await?)))
        }
        Access::Writes {
            linked_callers_allowed,
        } => {
            let caller = orchestrating_caller(scope, threads).await?;
            if !linked_callers_allowed {
                assert_not_linked(
                    scope,
                    caller.shell.as_ref(),
                    "change this environment's scheduled tasks",
                )?;
            }
            Ok(Checked::new(Some(caller)))
        }
        Access::WritesOwnerWork { what } => {
            let caller = orchestrating_caller(scope, threads).await?;
            assert_not_linked(scope, caller.shell.as_ref(), what)?;
            assert_broadest_access(&caller, what)?;
            Ok(Checked::new(Some(caller)))
        }
        Access::WritesWithCapability => {
            let caller = writing_caller(scope, threads).await?;
            assert_not_linked(
                scope,
                caller.shell.as_ref(),
                "start work here that is not its link's",
            )?;
            Ok(Checked::new(Some(caller)))
        }
        Access::WritesThreads { threads: named } => {
            let caller = writing_caller(scope, threads).await?;
            let own = scope
                .thread
                .as_ref()
                .map(|thread| thread.thread_id.as_str());
            for thread_id in named.iter().flatten() {
                if Some(*thread_id) == own {
                    continue;
                }
                let target = threads
                    .get_thread_shell(thread_id)
                    .await
                    .map_err(|_| unavailable())?;
                let deleted = |target: &Value| !target.get("deletedAt").is_none_or(Value::is_null);
                if let Some(target) = target.filter(|target| !deleted(target)) {
                    assert_target_within_limits(caller.limits, &target)?;
                    assert_same_link(scope, caller.shell.as_ref(), &target)?;
                }
            }
            let limit = dispatch_limit(&caller);
            Ok(Checked {
                limit: Some(limit),
                ..Checked::new(Some(caller))
            })
        }
        Access::StartsThreads { requested, linked } => {
            let caller = writing_caller(scope, threads).await?;
            if let LinkedStart::Refused(refused) = linked {
                assert_not_linked(scope, caller.shell.as_ref(), refused)?;
            }
            let started = started_modes(&caller, requested)?;
            Ok(Checked {
                started: Some(started),
                ..Checked::new(Some(caller))
            })
        }
        Access::WritesEnvironment {
            linked_callers_allowed,
        } => {
            let caller = orchestrating_caller(scope, threads).await?;
            if !linked_callers_allowed {
                assert_not_linked(scope, caller.shell.as_ref(), CHANGES_ENVIRONMENT)?;
            }
            assert_full_access_naming_link(&caller, FULL_ACCESS_REQUIRED, CHANGES_ENVIRONMENT)?;
            Ok(Checked::new(Some(caller)))
        }
    }
}

/// `RemoteCheck`: what a call bound for a linked environment checks here before it goes: the
/// caller, not the thread or project it names, which live there and are checked there.
pub async fn check_remote<T: ThreadAccessReads + ?Sized>(
    access: &Access<'_>,
    scope: &McpInvocationScope,
    threads: &T,
) -> Result<(), OrchestratorMcpFailure> {
    match *access {
        Access::Reads => Ok(()),
        Access::ReadsAsCaller | Access::ActsAsCaller => Err(OrchestratorMcpFailure {
            code: "invalid_request",
            message: "This action acts as the calling thread, which is here. Omit environmentId."
                .to_owned(),
        }),
        Access::Writes { .. } => orchestrating_caller(scope, threads).await.map(drop),
        Access::WritesOwnerWork { .. } => check_here(access, scope, threads).await.map(drop),
        Access::WritesWithCapability | Access::WritesThreads { .. } => {
            writing_caller(scope, threads).await.map(drop)
        }
        Access::StartsThreads { requested, .. } => {
            let caller = writing_caller(scope, threads).await?;
            started_modes(&caller, requested).map(drop)
        }
        // Linked work never reaches a link at all; that is checked as the call goes.
        Access::WritesEnvironment { .. } => {
            let caller = orchestrating_caller(scope, threads).await?;
            assert_full_access(&caller, FULL_ACCESS_REQUIRED)
        }
    }
}

/// Where a call goes.
#[derive(Debug)]
pub enum Route<'a> {
    Here(Checked<'a>),
    /// Forward the call, with this `environmentId`, to the linked environment.
    Linked(String),
}

/// Takes `environmentId` out of the parameters of a tool that runs in the environment it names, so
/// the handler here never sees it. Other tools keep it.
pub fn take_environment_id(tool: &str, params: &mut Value) -> Option<String> {
    if !LINKED_ENVIRONMENT_TOOLS.contains(&tool) {
        return None;
    }
    let params = params.as_object_mut()?;
    // Anything that is not an id stays, for the parameter decoder to refuse.
    let environment_id = js_trim(params.get("environmentId")?.as_str()?).to_owned();
    if environment_id.is_empty() {
        return None;
    }
    params.shift_remove("environmentId");
    Some(environment_id)
}

/// `routed`: checks a call, here or before it goes to the linked environment it names.
/// `environment_id` is what [`take_environment_id`] returned. After `Route::Linked` the caller
/// fails with [`links_unavailable`] if it cannot forward.
pub async fn route<'a, T: ThreadAccessReads + ?Sized>(
    access: &Access<'_>,
    scope: &'a McpInvocationScope,
    threads: &T,
    environment_id: Option<String>,
) -> Result<Route<'a>, OrchestratorMcpFailure> {
    // `PeerForwarding.remoteTarget`: nothing when the call names this environment.
    let Some(target) = environment_id.filter(|target| *target != scope.environment_id) else {
        return check_here(access, scope, threads).await.map(Route::Here);
    };
    if scope.linked_environments == Some(false) {
        return Err(linked_environments_off());
    }
    check_remote(access, scope, threads).await?;
    Ok(Route::Linked(target))
}

/// `PeerForwarding.linkedEnvironmentsOff`.
pub fn linked_environments_off() -> OrchestratorMcpFailure {
    OrchestratorMcpFailure {
        code: "capability_denied",
        message: "Linked environments is off on this machine, so no tool can act on another machine. Leave out environmentId to work here; the user can turn it on in Settings → Labs.".to_owned(),
    }
}

/// `linksUnavailable`.
pub fn links_unavailable() -> OrchestratorMcpFailure {
    OrchestratorMcpFailure {
        code: "orchestration_error",
        message: "This environment cannot reach linked environments.".to_owned(),
    }
}

/// The two refusals of `routed` when a toolkit is built. `thread_only` says the tool's
/// `EnabledWhen` is one of the `THREAD_ONLY` predicates, which hide it from outside clients.
pub fn validate_declaration(
    tool: &str,
    has_remote_check: bool,
    thread_only: bool,
    takes_linked_environment: bool,
) -> Result<(), String> {
    if !has_remote_check && !thread_only {
        return Err(format!(
            "{tool} acts as its calling thread, so outside clients must not be offered it."
        ));
    }
    if takes_linked_environment && !has_remote_check {
        return Err(format!(
            "{tool} takes a linked environment, but it acts as its calling thread, which is here."
        ));
    }
    Ok(())
}

#[cfg(test)]
#[path = "mcp_tool_access_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;

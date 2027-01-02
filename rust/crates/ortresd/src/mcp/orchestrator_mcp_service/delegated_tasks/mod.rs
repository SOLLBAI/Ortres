//! `delegateTask`, `taskStatus` and `cancelTask` of `OrchestratorMcpService.ts`.

mod cancel;
mod input;
mod result;
#[cfg(test)]
mod tests;
mod threads;
mod wait;

use self::cancel::cancel_task;
use self::threads::{TaskThreads, outlive};
use self::wait::{UpgradeWake, await_task};

use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::StreamExt as _;
use futures::future::BoxFuture;
use futures::stream::{self, BoxStream};
use ortres_orchestration::dispatch_mode_limit as limit;
use ortres_orchestration::event_sink::stream::StreamInput;
use ortres_orchestration::orchestrator::{
    OrchestratorError, OrchestratorV2DispatchResult, dispatch_mode_limit,
    user_facing_orchestrator_error_message, with_dispatch_mode_limit,
};
use ortres_orchestration::thread_launch_service::ThreadLaunchPreparationInput;
use ortres_orchestration::thread_management_service::{
    StopDelegatedTasksInput, ThreadManagementFailure, latest_active_run,
};
use ortres_orchestration::user_facing_errors::user_facing_dispatch_error_message;
use ortres_shared::orchestration_timing::is_orchestration_v2_work_active;
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{
    OmitSettledSubagents, ProjectionRecordField as Field, ProjectionRecordFilter,
};
use serde_json::{Map, Value, json};

use self::result::ChildRead;
use super::task_state::{ends_task_wait, is_terminal_task_status};
use super::{
    AcknowledgeTaskRead, McpTarget, OrchestratorMcpError, OrchestratorMcpService, ResolveTarget,
    ResolvedTarget, Result, failure, field, modes_of, owned, request_key, stable_command_id,
    text_of, thread_management_failure, unset,
};
use crate::managed_settings::RuntimeMode;
use crate::mcp::delegated_task_modes::{
    TargetModes, resolve_interaction_mode, resolve_runtime_mode, task_prompt,
};
use crate::mcp::mcp_invocation_context::{
    McpInvocationScope, McpThreadInvocationScope, ProviderInteractionMode, require_thread_scope,
};
use crate::orchestrator_runtime::run::RunningThreads;
use crate::peer::remote_delegation::{self, RemoteDelegation};
use crate::project::project_service::Project;

const MAX_LISTED_TASKS: usize = 10;

/// `OrchestratorMcpDelegateTaskInput`, decoded.
#[derive(Debug, Clone, Default)]
pub struct DelegateTaskInput {
    pub task: String,
    pub target: Option<McpTarget>,
    pub title: Option<String>,
    pub role: Option<String>,
    /// `isolation: "worktree"`.
    pub worktree: bool,
    /// `mode: "wait"`.
    pub wait: bool,
    pub timeout_ms: Option<f64>,
    pub client_request_id: Option<String>,
    pub runtime_mode: Option<RuntimeMode>,
    pub interaction_mode: Option<ProviderInteractionMode>,
}

/// `OrchestratorMcpTaskCancelInput`.
#[derive(Debug, Clone, Default)]
pub struct TaskCancelInput {
    pub task_id: String,
    pub reason: Option<String>,
    pub client_request_id: Option<String>,
}

/// What `delegateTask` asks of `ThreadLaunchService` and `GitVcsDriver`.
pub trait DelegationWorkspaces: Send + Sync {
    /// `threadLaunch.isNonGitProject`.
    fn is_non_git_project<'a>(&'a self, project_id: &'a str) -> BoxFuture<'a, bool>;

    /// `gitDriver.resolveCommit`: the commit, or `None` when it cannot be resolved.
    fn resolve_commit(&self, cwd: String, revision: String) -> BoxFuture<'_, Option<String>>;

    /// `threadLaunch.prepareRun`.
    fn prepare_run(&self, input: ThreadLaunchPreparationInput) -> BoxFuture<'_, ()>;
}

impl DelegationWorkspaces for RunningThreads {
    fn is_non_git_project<'a>(&'a self, project_id: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(self.launches.launches.is_non_git_project(project_id))
    }

    fn resolve_commit(&self, cwd: String, revision: String) -> BoxFuture<'_, Option<String>> {
        let host = Arc::clone(&self.source_control().host);
        Box::pin(async move { host.resolve_commit(cwd, revision).await.ok() })
    }

    fn prepare_run(&self, input: ThreadLaunchPreparationInput) -> BoxFuture<'_, ()> {
        Box::pin(self.launches.launches.prepare_run(input))
    }
}

impl OrchestratorMcpService {
    /// `delegateTask`.
    pub async fn delegate_task(
        &self,
        workspaces: Arc<dyn DelegationWorkspaces>,
        scope: &McpInvocationScope,
        input: DelegateTaskInput,
    ) -> Result<Value> {
        delegate_task(self, workspaces, scope, input).await
    }

    /// `taskStatus`.
    pub async fn task_status(&self, scope: &McpInvocationScope, task_id: &str) -> Result<Value> {
        task_status(self, scope, task_id).await
    }

    /// `cancelTask`.
    pub async fn cancel_task(
        &self,
        scope: &McpInvocationScope,
        input: TaskCancelInput,
    ) -> Result<Value> {
        cancel_task(self, scope, input).await
    }
}

async fn task_status<T: TaskThreads>(
    threads: &T,
    scope: &McpInvocationScope,
    task_id: &str,
) -> Result<Value> {
    let scope = require_thread_scope(scope, "task_status")?;
    read_task(threads, scope, task_id, Read::acknowledging()).await
}

/// The last three parameters of `readTask`.
#[derive(Clone, Copy)]
struct Read {
    wait_timed_out: bool,
    acknowledge_terminal: bool,
    /// `acknowledgeOperation`.
    operation: &'static str,
}

const STATUS_ACKNOWLEDGE: &str = "task-status-acknowledge";

impl Read {
    fn acknowledging() -> Self {
        Self {
            wait_timed_out: false,
            acknowledge_terminal: true,
            operation: STATUS_ACKNOWLEDGE,
        }
    }
}

impl AcknowledgeTaskRead for OrchestratorMcpService {
    fn acknowledge<'a>(
        &'a self,
        scope: &'a McpInvocationScope,
        task_id: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(acknowledge_thread_read(self, scope, task_id))
    }
}

async fn acknowledge_thread_read<T: TaskThreads>(
    threads: &T,
    scope: &McpInvocationScope,
    task_id: &str,
) -> Result<()> {
    let scope = require_thread_scope(scope, "t3_thread_read")?;
    let read = Read {
        operation: "thread-read-acknowledge",
        ..Read::acknowledging()
    };
    read_task(threads, scope, task_id, read).await.map(drop)
}

fn is_app_owned(task: &Value) -> bool {
    field(task, "origin") == Some("app_owned")
}

fn has_child(task: &Value) -> bool {
    !unset(task, "childThreadId") || !unset(task, "remoteChild")
}

async fn load_tasks<T: TaskThreads>(
    threads: &T,
    thread_id: &str,
    task_id: &str,
) -> Result<Vec<Value>> {
    let filter = ProjectionRecordFilter {
        subagent_ids: Some(vec![task_id.to_owned()]),
        ..ProjectionRecordFilter::default()
    };
    let records = threads.records(thread_id, &[Field::Subagents], filter);
    Ok(records.await?.subagents)
}

/// `taskNotFound`.
async fn task_not_found<T: TaskThreads>(
    threads: &T,
    scope: McpThreadInvocationScope<'_>,
    task_id: &str,
) -> OrchestratorMcpError {
    let thread_id = &scope.thread.thread_id;
    let filter = ProjectionRecordFilter {
        omit_settled_subagents: Some(OmitSettledSubagents::All),
        ..ProjectionRecordFilter::default()
    };
    let records = match threads
        .records(thread_id, &[Field::Subagents], filter)
        .await
    {
        Ok(records) => records,
        Err(error) => return error,
    };
    let open: Vec<&Value> = records
        .subagents
        .iter()
        .filter(|task| is_app_owned(task) && has_child(task))
        .collect();
    let listed: Vec<String> = open
        .iter()
        .take(MAX_LISTED_TASKS)
        .map(|task| {
            let id = text_of(task, "id");
            match field(task, "title").filter(|title| !title.is_empty()) {
                Some(title) => format!("{id} ({title})"),
                None => id.to_owned(),
            }
        })
        .collect();
    let listed = listed.join(", ");
    let more = if open.len() > MAX_LISTED_TASKS {
        format!(", and {} more", open.len() - MAX_LISTED_TASKS)
    } else {
        String::new()
    };
    let tail = if open.is_empty() {
        "This thread has no open delegated tasks.".to_owned()
    } else {
        format!("Open delegated tasks on this thread: {listed}{more}.")
    };
    failure(
        "task_not_found",
        format!("No delegated task with id {task_id} exists on thread {thread_id}. {tail}"),
    )
}

/// The `delegated_task.completion-delivery.acknowledge` of a result that the caller now reads.
async fn acknowledge<T: TaskThreads>(
    threads: &T,
    scope: McpThreadInvocationScope<'_>,
    task_id: &str,
    operation: &str,
) -> Result<()> {
    let thread_id = &scope.thread.thread_id;
    let parent = threads.caller_records(thread_id).await?;
    let instance = scope.thread.provider_instance_id.as_str();
    let own: Vec<Value> = parent
        .runs
        .into_iter()
        .filter(|run| field(run, "providerInstanceId") == Some(instance))
        .collect();
    let observing = latest_active_run(&own).map(|run| run["id"].clone());
    let command_id = stable_command_id(scope.scope, &request_key(None), operation, None);
    let command = json!({
        "type": "delegated_task.completion-delivery.acknowledge",
        "commandId": command_id,
        "parentThreadId": thread_id,
        "taskId": task_id,
        "observedByRunId": observing.unwrap_or(Value::Null),
    });
    threads.dispatch(command).await.map(drop).map_err(|error| {
        failure(
            "orchestration_error",
            format!("Unable to acknowledge delegated task {task_id}: {error}"),
        )
    })
}

fn delivery_state(task: &Value) -> Option<&str> {
    field(&task["completionDelivery"], "state")
}

/// `readTask`.
async fn read_task<T: TaskThreads>(
    threads: &T,
    scope: McpThreadInvocationScope<'_>,
    task_id: &str,
    read: Read,
) -> Result<Value> {
    OrchestratorMcpService::require_capability(scope.scope)?;
    let thread_id = scope.thread.thread_id.as_str();
    let tasks = load_tasks(threads, thread_id, task_id).await?;
    let task = tasks.into_iter().find(|task| {
        field(task, "id") == Some(task_id)
            && is_app_owned(task)
            && field(task, "threadId") == Some(thread_id)
    });
    let Some(task) = task.filter(has_child) else {
        return Err(task_not_found(threads, scope, task_id).await);
    };
    let Some(child_thread_id) = field(&task, "childThreadId") else {
        return read_remote_task(threads, scope, &task, read).await;
    };
    let fields = [
        Field::Runs,
        Field::Messages,
        Field::ContextTransfers,
        Field::Subagents,
        Field::ProviderThreads,
        Field::ProviderTurns,
        Field::RuntimeRequests,
        Field::Nodes,
    ];
    // Progress reads only active or undelivered tasks under the child.
    let filter = ProjectionRecordFilter {
        message_roles: owned(&["user"]),
        omit_settled_leaf_nodes: true,
        omit_settled_subagents: Some(OmitSettledSubagents::All),
        ..ProjectionRecordFilter::default()
    };
    let controls = threads
        .child_records(child_thread_id, &fields, filter)
        .await?;
    let child = ChildRead::of(&task, &controls)?;
    let held_for_restart = child.may_be_held()
        && threads
            .result_pending(child_thread_id, child.delegated_task_id())
            .await?;
    let plan = child.plan(held_for_restart)?;
    let filter = ProjectionRecordFilter {
        message_roles: owned(&["assistant"]),
        message_run_ids: Some(plan.result_run_ids.clone()),
        turn_item_run_ids: Some(plan.result_run_ids.iter().cloned().map(Some).collect()),
        turn_item_types: owned(
            ortres_provider::provider_core::server_subagent_projection::SUBAGENT_RESULT_TURN_ITEM_TYPES,
        ),
        ..ProjectionRecordFilter::default()
    };
    let fields = [Field::Messages, Field::TurnItems];
    let results = threads
        .child_records(child_thread_id, &fields, filter)
        .await?;
    let answer = child.result(scope.scope, &plan, results, read.wait_timed_out)?;
    if read.acknowledge_terminal
        && is_terminal_task_status(text_of(&answer, "status"))
        && !matches!(delivery_state(&task), Some("acknowledged" | "disposed"))
    {
        acknowledge(threads, scope, task_id, read.operation).await?;
    }
    Ok(answer)
}

/// `readRemoteTask`.
async fn read_remote_task<T: TaskThreads>(
    threads: &T,
    scope: McpThreadInvocationScope<'_>,
    task: &Value,
    read: Read,
) -> Result<Value> {
    if unset(task, "result") {
        // Beside Node only Node asks the linked environment how far its run is.
        let remote = threads.remote_delegation();
        let remote = remote.ok_or(OrchestratorMcpError::DeferredTool)?;
        let starting = remote.run_status(scope, task).await.as_deref() == Some("starting");
        let status = if starting { "starting" } else { "running" };
        return Ok(result::remote_result(task, status, read.wait_timed_out));
    }
    let status = field(task, "status")
        .filter(|status| is_terminal_task_status(status))
        .unwrap_or("completed");
    let task_id = text_of(task, "id");
    if read.acknowledge_terminal
        && !matches!(delivery_state(task), Some("acknowledged" | "disposed"))
    {
        acknowledge(threads, scope, task_id, read.operation).await?;
    }
    Ok(result::remote_result(task, status, read.wait_timed_out))
}

/// `userFacingDispatchErrorMessage(error) ?? errorMessage(error)`.
fn dispatch_message(error: &ThreadManagementFailure) -> String {
    let message = match error {
        ThreadManagementFailure::Orchestrator(error) => {
            user_facing_orchestrator_error_message(error)
        }
        ThreadManagementFailure::Management(error) => user_facing_dispatch_error_message(
            &json!({ "name": error.tag(), "message": error.to_string() }),
        ),
        ThreadManagementFailure::Defect(_) => None,
    };
    message.unwrap_or_else(|| error.to_string())
}

/// What is decided before `delegated_task.request`.
struct Delegation {
    command: Value,
    command_id: String,
    wait: bool,
    request_key: String,
}

/// Every check of `delegateTask`, in its order. Writes nothing.
async fn plan_delegation<T: TaskThreads>(
    threads: &T,
    workspaces: &dyn DelegationWorkspaces,
    scope: McpThreadInvocationScope<'_>,
    parent: ThreadRecords,
    input: &DelegateTaskInput,
) -> Result<Delegation> {
    let target = input.target.as_ref();
    let project_id = text_of(&parent.thread, "projectId");
    let other_project = match target.and_then(|target| target.project_id.as_deref()) {
        Some(requested) if requested != project_id => {
            let project = threads.project(requested).await?;
            if project.archived_at.is_some() || project.deleted_at.is_some() {
                return Err(failure(
                    "invalid_request",
                    format!("Project {requested} is not available."),
                ));
            }
            Some(project)
        }
        _ => None,
    };
    let parent_run = match latest_active_run(&parent.runs) {
        Some(run) => Some(run.clone()),
        None => {
            threads
                .background_run(scope.scope, text_of(&parent.thread, "id"))
                .await?
        }
    };
    let instance = scope.thread.provider_instance_id.as_str();
    let parent_run = parent_run.filter(|run| {
        !unset(run, "rootNodeId") && field(run, "providerInstanceId") == Some(instance)
    });
    let Some(parent_run) = parent_run else {
        return Err(failure(
            "parent_not_active",
            "Delegated tasks require an active run owned by this MCP provider session.",
        ));
    };
    let providers = threads.providers().await;
    let key = request_key(input.client_request_id.as_deref());
    let command_id = stable_command_id(scope.scope, &key, "delegate-task", None);
    let is_retry = threads.has_receipt(&command_id).await;
    let cwd = match &other_project {
        Some(project) => Some(project.workspace_root.clone()),
        None => threads.parent_cwd(&parent).await,
    };
    let resolved = threads
        .resolve(
            ResolveTarget {
                parent_thread: &parent.thread,
                project_id: other_project.as_ref().map(|project| project.id.as_str()),
                target,
                providers: &providers,
                skip_project_enablement_filter: is_retry,
                skip_advertised_model_check: is_retry,
            },
            cwd.as_deref(),
        )
        .await?;
    let modes = modes_of(&parent.thread).ok_or_else(|| {
        let id = &scope.thread.thread_id;
        OrchestratorMcpError::Defect(format!("Thread {id} has modes this server cannot read."))
    })?;
    let target_modes = TargetModes {
        instance_id: text_of(&resolved.model_selection, "instanceId"),
        supported_runtime_modes: resolved.supported_runtime_modes.as_deref(),
    };
    let runtime_mode =
        resolve_runtime_mode(modes.runtime_mode, input.runtime_mode, Some(target_modes))?;
    let interaction_mode =
        resolve_interaction_mode(modes.interaction_mode, input.interaction_mode)?;
    let strategy = if input.worktree && !is_retry {
        Some(worktree_strategy(threads, workspaces, &parent, other_project.as_ref()).await?)
    } else {
        None
    };

    let mut command = Map::new();
    let mut set = |key: &str, value: Value| command.insert(key.to_owned(), value);
    set("type", json!("delegated_task.request"));
    set("createdBy", json!("agent"));
    set("creationSource", json!("mcp"));
    set("commandId", json!(command_id));
    set("parentThreadId", json!(scope.thread.thread_id));
    if let Some(project) = &other_project {
        set("projectId", json!(project.id));
    }
    set("parentRunId", parent_run["id"].clone());
    set("parentNodeId", parent_run["rootNodeId"].clone());
    set(
        "task",
        json!(task_prompt(&input.task, input.role.as_deref())),
    );
    if let Some(title) = &input.title {
        set("title", json!(title));
    }
    set("modelSelection", resolved.model_selection);
    set("runtimeMode", json!(runtime_mode.as_str()));
    set("interactionMode", json!(interaction_mode.as_str()));
    if let Some(strategy) = strategy {
        set("workspaceStrategy", strategy);
    }
    // Async delegations wake the parent on every child terminal; wait delegations deliver
    // through the blocking tool call until `await_task` gives up the wait.
    let wake = if input.wait { "settled_only" } else { "always" };
    set("completionWake", json!(wake));
    Ok(Delegation {
        command: Value::Object(command),
        command_id,
        wait: input.wait,
        request_key: key,
    })
}

async fn worktree_strategy<T: TaskThreads>(
    threads: &T,
    workspaces: &dyn DelegationWorkspaces,
    parent: &ThreadRecords,
    other_project: Option<&Project>,
) -> Result<Value> {
    let project_id = other_project
        .map(|project| project.id.as_str())
        .unwrap_or_else(|| text_of(&parent.thread, "projectId"));
    if workspaces.is_non_git_project(project_id).await {
        // A plain project folder has no commit of its own; `HEAD` leaves each repository on its
        // default branch.
        return Ok(json!({ "type": "worktree", "baseRef": "HEAD" }));
    }
    let project = match other_project {
        Some(project) => project.clone(),
        None => threads.project(project_id).await?,
    };
    let worktree = if other_project.is_none() {
        field(&parent.thread, "worktreePath")
    } else {
        None
    };
    let cwd = worktree.unwrap_or(&project.workspace_root).to_owned();
    let Some(base) = workspaces.resolve_commit(cwd, "HEAD".to_owned()).await else {
        return Err(failure(
            "invalid_request",
            "Unable to resolve the parent checkout commit.",
        ));
    };
    // Launch preparation creates the worktree from the project root, so a parent checkout in
    // another repository (such as a Git folder inside Scratch) would hand it a commit it cannot
    // find.
    if worktree.is_some() {
        let root = project.workspace_root.clone();
        if workspaces
            .resolve_commit(root, base.clone())
            .await
            .is_none()
        {
            return Err(failure(
                "invalid_request",
                format!(
                    "Isolation \"worktree\" creates the child checkout in project \"{}\" ({}), which does not contain the parent checkout's commit. Use isolation \"shared\" to work in the parent's checkout.",
                    project.title, project.workspace_root
                ),
            ));
        }
    }
    Ok(json!({ "type": "worktree", "baseRef": base, "startFromOrigin": false }))
}

/// The command commits the child's preparing run, which only this call prepares. Answers the task.
async fn request_task<T: TaskThreads>(
    threads: &T,
    workspaces: &dyn DelegationWorkspaces,
    command: Value,
    command_id: String,
) -> Result<String> {
    let dispatched = threads.dispatch(command).await;
    let dispatched = dispatched.map_err(|error| match &error {
        ThreadManagementFailure::Management(management)
            if error.tag() == "ThreadManagementProviderInstanceDisabledError" =>
        {
            super::thread_management_error(management)
        }
        _ => failure(
            "orchestration_error",
            format!(
                "Unable to create delegated task: {}",
                dispatch_message(&error)
            ),
        ),
    })?;
    let task = dispatched.stored_events.iter().find(|stored| {
        stored["event"]["type"] == "subagent.updated"
            && stored["event"]["payload"]["origin"] == "app_owned"
    });
    let Some(task) = task.map(|stored| &stored["event"]["payload"]) else {
        return Err(failure(
            "orchestration_error",
            "Delegated task command did not produce a task projection.",
        ));
    };
    let task_id = text_of(task, "id").to_owned();
    if let Some(child) = field(task, "childThreadId") {
        let run = dispatched.stored_events.iter().find(|stored| {
            stored["event"]["type"] == "run.created" && stored["event"]["threadId"] == child
        });
        let run = run.map(|stored| &stored["event"]["payload"]);
        if let Some(run) = run.filter(|run| run.get("workspacePreparation").is_some()) {
            let input = ThreadLaunchPreparationInput {
                command_id,
                thread_id: child.to_owned(),
                run_id: text_of(run, "id").to_owned(),
            };
            workspaces.prepare_run(input).await;
        }
    }
    Ok(task_id)
}

/// `delegateTask` to a linked environment.
async fn delegate_remotely<T: TaskThreads>(
    threads: &T,
    caller: &McpInvocationScope,
    input: DelegateTaskInput,
) -> Result<Value> {
    let remote = threads.remote_delegation();
    let remote = remote.ok_or(OrchestratorMcpError::DeferredTool)?;
    OrchestratorMcpService::require_capability(caller)?;
    let scope = require_thread_scope(caller, "delegate_task")?;
    let timeout_ms = input.timeout_ms;
    let (owned_threads, owned_scope) = (threads.clone(), caller.clone());
    // A caller that goes away leaves no thread there without its task here.
    let delegated = outlive(async move {
        let scope = require_thread_scope(&owned_scope, "delegate_task")?;
        let target = input.target.clone().unwrap_or_default();
        let environment_id = target.environment_id.clone().unwrap_or_default();
        let task_id = remote
            .delegate(scope, &input, &target, &environment_id)
            .await?;
        let wake = input
            .wait
            .then(|| UpgradeWake::new(&owned_threads, scope, &task_id, &task_id));
        Ok::<_, OrchestratorMcpError>((task_id, wake))
    });
    let (task_id, wake) = delegated.await?;
    match wake {
        Some(wake) => await_task(threads, scope, wake, timeout_ms).await,
        None => read_task(threads, scope, &task_id, Read::acknowledging()).await,
    }
}

async fn delegate_task<T: TaskThreads>(
    threads: &T,
    workspaces: Arc<dyn DelegationWorkspaces>,
    caller: &McpInvocationScope,
    input: DelegateTaskInput,
) -> Result<Value> {
    let remote = input
        .target
        .as_ref()
        .and_then(|target| target.environment_id.as_deref())
        .is_some_and(|environment| environment != caller.environment_id);
    if remote {
        return delegate_remotely(threads, caller, input).await;
    }
    OrchestratorMcpService::require_capability(caller)?;
    let scope = require_thread_scope(caller, "delegate_task")?;
    let parent = threads.caller_records(&scope.thread.thread_id).await?;
    let delegation = plan_delegation(threads, workspaces.as_ref(), scope, parent, &input).await?;

    // From the request on, a caller that goes away stops nothing: the run is prepared, and a
    // wait that nobody reads any more still upgrades the wake.
    let owned_threads = threads.clone();
    let owned_scope = caller.clone();
    let requested = outlive(async move {
        let Delegation {
            command,
            command_id,
            wait,
            request_key,
        } = delegation;
        let task_id =
            request_task(&owned_threads, workspaces.as_ref(), command, command_id).await?;
        let wake = match owned_scope.thread.as_ref() {
            Some(thread) if wait => {
                let scope = McpThreadInvocationScope {
                    scope: &owned_scope,
                    thread,
                };
                Some(UpgradeWake::new(
                    &owned_threads,
                    scope,
                    &task_id,
                    &request_key,
                ))
            }
            _ => None,
        };
        Ok::<_, OrchestratorMcpError>((task_id, wake))
    });
    let (task_id, wake) = requested.await?;
    match wake {
        Some(wake) => await_task(threads, scope, wake, input.timeout_ms).await,
        None => read_task(threads, scope, &task_id, Read::acknowledging()).await,
    }
}

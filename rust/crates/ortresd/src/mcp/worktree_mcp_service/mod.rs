//! Port of `apps/server/src/mcp/WorktreeMcpService.ts`.

#![allow(dead_code)]

use std::any::Any;
use std::collections::HashSet;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex, PoisonError};

use futures::FutureExt as _;
use ortres_orchestration::dispatch_mode_limit::{ProviderInteractionMode, RuntimeMode};
use ortres_provider::provider_core::server_random_uuid::random_uuid_v4;
use ortres_shared::js_text::js_trim;
use ortres_shared::project_settings::resolve_project_settings;
use serde::Serialize;
use serde_json::{Map, Value, json};
use tokio::sync::watch;

use crate::list_refs::trim_ascii;
use crate::mcp::mcp_invocation_context::{McpCapability, McpInvocationScope, McpThreadCaller};
use crate::mcp::thread_metadata_mcp_service::encode_uri_component;
use crate::project::project_service::{Project, ServerSettingsService};
use crate::project::project_setup_script_runner::{
    ProjectSetupScriptProject, ProjectSetupScriptRunnerInput, ProjectSetupScriptRunnerResult,
};
use crate::server_git_workflow::is_hand_back;
use crate::workspace::restore_missing_worktree::ProjectCommands;
use crate::workspace::task_folders::layout_command::project_commands_for_agent;
use crate::workspace::task_folders::{BranchStart, CreateTaskFolder, ProjectCommandsNow};
use crate::workspace::workspace_lease::ENDING;

pub mod host;
#[cfg(test)]
pub(crate) mod tests;

pub use host::{
    WorktreeGit, WorktreeProjects, WorktreeSetupScripts, WorktreeTaskFolders, WorktreeThreads,
};

/// `WorktreeMcpFailure`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "_tag", rename = "WorktreeMcpFailure")]
pub struct WorktreeMcpFailure {
    pub code: &'static str,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorktreeMcpError {
    Failure(WorktreeMcpFailure),
    /// Only before the first write: Node answers the whole call.
    DeferredTool,
}

impl From<WorktreeMcpFailure> for WorktreeMcpError {
    fn from(failure: WorktreeMcpFailure) -> Self {
        Self::Failure(failure)
    }
}

/// A Git call of a handoff that failed before the handoff wrote anything; a fetch, which Node
/// does again, does not count.
fn git_failed(prefix: &str, message: String) -> WorktreeMcpError {
    if is_hand_back(&message) {
        WorktreeMcpError::DeferredTool
    } else {
        operation_failed(prefix, message).into()
    }
}

/// `WorktreeMcpHandoffInput`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorktreeMcpHandoffInput {
    pub branch: String,
    pub base_ref: Option<String>,
    pub start_from_origin: Option<bool>,
    pub run_setup_script: Option<bool>,
    pub continuation_prompt: Option<String>,
}

/// `TrimmedNonEmptyString.check(Schema.isMaxLength(120_000))`.
const CONTINUATION_PROMPT_MAX_LENGTH: usize = 120_000;

impl WorktreeMcpHandoffInput {
    /// `None` for what the schema refuses.
    pub fn decode(arguments: &Map<String, Value>) -> Option<Self> {
        let ref_name = |value: &Value| {
            let name = trim_ascii(value.as_str()?);
            (!name.is_empty()).then(|| name.to_owned())
        };
        let flag = |key: &str| match arguments.get(key) {
            None => Some(None),
            Some(value) => value.as_bool().map(Some),
        };
        let prompt = match arguments.get("continuationPrompt") {
            None => None,
            Some(value) => {
                let text = js_trim(value.as_str()?);
                let length = text.encode_utf16().count();
                if length == 0 || length > CONTINUATION_PROMPT_MAX_LENGTH {
                    return None;
                }
                Some(text.to_owned())
            }
        };
        Some(Self {
            branch: ref_name(arguments.get("branch")?)?,
            base_ref: match arguments.get("baseRef") {
                None => None,
                Some(value) => Some(ref_name(value)?),
            },
            start_from_origin: flag("startFromOrigin")?,
            run_setup_script: flag("runSetupScript")?,
            continuation_prompt: prompt,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(
    tag = "status",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum WorktreeMcpSetupScriptStatus {
    Started {
        script_name: String,
        terminal_id: String,
    },
    NoScript,
    Skipped,
    Failed {
        detail: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum WorktreeMcpContinuationStatus {
    Scheduled { delivery: &'static str },
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeMcpHandoffResult {
    pub worktree_path: String,
    pub branch: String,
    pub base_ref: String,
    pub started_from_origin: bool,
    pub setup_script: WorktreeMcpSetupScriptStatus,
    pub continuation: WorktreeMcpContinuationStatus,
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeMcpStatusResult {
    pub attached: bool,
    pub worktree_path: Value,
    pub branch: Value,
    pub project_workspace_root: String,
    pub default_start_from_origin: bool,
}

fn failure(code: &'static str, message: impl Into<String>) -> WorktreeMcpFailure {
    WorktreeMcpFailure {
        code,
        message: message.into(),
    }
}

fn operation_failed(prefix: &str, detail: impl std::fmt::Display) -> WorktreeMcpFailure {
    failure("operation_failed", format!("{prefix}: {detail}"))
}

fn panic_message(panic: &(dyn Any + Send)) -> String {
    panic
        .downcast_ref::<&str>()
        .map(|message| (*message).to_owned())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "the operation panicked".to_owned())
}

fn require_capability(scope: &McpInvocationScope) -> Result<(), WorktreeMcpFailure> {
    if scope.capabilities.contains(&McpCapability::Worktree) {
        return Ok(());
    }
    Err(failure(
        "capability_denied",
        "This MCP credential does not grant worktree capabilities.",
    ))
}

fn require_thread_scope(
    scope: &McpInvocationScope,
) -> Result<&McpThreadCaller, WorktreeMcpFailure> {
    scope.thread.as_ref().ok_or_else(|| {
        failure(
            "thread_credential_required",
            "Worktree handoff and status act as the calling Ortres thread, so they need an agent running inside Ortres.",
        )
    })
}

fn thread_not_found(thread_id: &str) -> WorktreeMcpFailure {
    failure(
        "thread_not_found",
        format!("Thread '{thread_id}' was not found."),
    )
}

fn already_in_worktree(thread_id: &str, worktree_path: &str) -> WorktreeMcpFailure {
    failure(
        "already_in_worktree",
        format!("Thread '{thread_id}' is already attached to worktree '{worktree_path}'."),
    )
}

pub struct WorktreeMcpServiceDeps {
    pub threads: Arc<dyn WorktreeThreads>,
    pub projects: Arc<dyn WorktreeProjects>,
    pub settings: Arc<dyn ServerSettingsService>,
    pub git: Arc<dyn WorktreeGit>,
    pub setup_scripts: Arc<dyn WorktreeSetupScripts>,
    pub task_folders: Arc<dyn WorktreeTaskFolders>,
    /// `managedPolicy.limits.maxRuntimeMode`.
    pub max_runtime_mode: Option<RuntimeMode>,
}

/// One per process: it holds which threads have a handoff in flight.
pub struct WorktreeMcpService {
    deps: WorktreeMcpServiceDeps,
    handoffs_in_flight: Mutex<HashSet<String>>,
}

/// Gives the thread's handoff back however it ends.
struct InFlight {
    service: Arc<WorktreeMcpService>,
    thread_id: String,
}

impl Drop for InFlight {
    fn drop(&mut self) {
        let set = &self.service.handoffs_in_flight;
        set.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.thread_id);
    }
}

/// What a handoff settled on before it writes anything.
struct Prepared {
    thread_id: String,
    provider_session_id: String,
    project: Project,
    thread_project_id: String,
    task_plan: Option<crate::workspace::task_folders::TaskFolderPlan>,
    project_is_repository: bool,
    base_ref: String,
    start_from_origin: bool,
    worktree_base_ref: String,
    base_ref_name: String,
    started_from_origin: bool,
}

struct Created {
    path: String,
    ref_name: String,
    task_folder: Option<String>,
    started_from_origin: bool,
}

impl WorktreeMcpService {
    pub fn new(deps: WorktreeMcpServiceDeps) -> Self {
        Self {
            deps,
            handoffs_in_flight: Mutex::default(),
        }
    }

    /// The thread's record, as the store encodes it.
    async fn load_thread(&self, thread_id: &str) -> Result<Value, WorktreeMcpFailure> {
        use ortres_orchestration::orchestrator::OrchestratorError;
        let thread =
            self.deps
                .threads
                .get_thread(thread_id)
                .await
                .map_err(|error| match error {
                    OrchestratorError::Projection { .. } => thread_not_found(thread_id),
                    error => operation_failed(&format!("Unable to read thread {thread_id}"), error),
                })?;
        if !thread["deletedAt"].is_null() {
            return Err(thread_not_found(thread_id));
        }
        Ok(thread)
    }

    async fn load_project(
        &self,
        thread_id: &str,
        project_id: &str,
    ) -> Result<Project, WorktreeMcpFailure> {
        let project = self.deps.projects.get_by_id(project_id).await;
        let project = project.map_err(|error| {
            operation_failed(&format!("Unable to read project {project_id}"), error)
        })?;
        project.ok_or_else(|| {
            failure(
                "project_not_found",
                format!("Project '{project_id}' was not found for thread '{thread_id}'."),
            )
        })
    }

    async fn default_start_from_origin(
        &self,
        project_id: &str,
    ) -> Result<bool, WorktreeMcpFailure> {
        let settings = self.deps.settings.get_settings().await.map_err(|error| {
            let message = error["message"].as_str().map(str::to_owned);
            let message = message.unwrap_or_else(|| crate::git_command_error::message_of(&error));
            operation_failed("Unable to read server settings", message)
        })?;
        let settings = match settings {
            Value::Object(settings) => settings,
            _ => Map::new(),
        };
        let resolved = resolve_project_settings(&settings, Some(project_id), None, None).settings;
        // The schema decodes an absent value as true.
        Ok(resolved.get("newWorktreesStartFromOrigin") != Some(&Value::Bool(false)))
    }

    /// `t3_worktree_status`.
    pub async fn status(
        &self,
        scope: &McpInvocationScope,
    ) -> Result<WorktreeMcpStatusResult, WorktreeMcpFailure> {
        require_capability(scope)?;
        let thread_id = &require_thread_scope(scope)?.thread_id;
        let thread = self.load_thread(thread_id).await?;
        let project_id = thread["projectId"].as_str().unwrap_or_default();
        let project = self.load_project(thread_id, project_id).await?;
        let default_start_from_origin = self.default_start_from_origin(&project.id).await?;
        Ok(WorktreeMcpStatusResult {
            attached: !thread["worktreePath"].is_null(),
            worktree_path: thread["worktreePath"].clone(),
            branch: thread["branch"].clone(),
            project_workspace_root: project.workspace_root,
            default_start_from_origin,
        })
    }

    /// `listRefs`: `refs` is `VcsListRefsInput` without its `cwd`.
    pub async fn list_refs(
        &self,
        worktree_path: Option<&str>,
        workspace_root: &str,
        mut refs: Map<String, Value>,
    ) -> Result<Value, ListRefsError> {
        // Storage cleanup removes a worktree but keeps its path on the thread.
        let cwd = match worktree_path {
            Some(path)
                if tokio::fs::try_exists(path)
                    .await
                    .map_err(|error| ListRefsError::Failed(error.to_string()))? =>
            {
                path
            }
            _ => workspace_root,
        };
        refs.insert("cwd".to_owned(), json!(cwd));
        match self.deps.git.list_refs(Value::Object(refs)).await {
            Some(result) => result.map_err(ListRefsError::Failed),
            None => Err(ListRefsError::DeferredTool),
        }
    }

    /// `t3_worktree_handoff`.
    pub async fn handoff(
        self: &Arc<Self>,
        scope: &McpInvocationScope,
        input: WorktreeMcpHandoffInput,
    ) -> Result<WorktreeMcpHandoffResult, WorktreeMcpError> {
        require_capability(scope)?;
        let caller = require_thread_scope(scope)?;
        let thread_id = caller.thread_id.clone();
        let taken = self
            .handoffs_in_flight
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(thread_id.clone());
        if !taken {
            return Err(failure(
                "handoff_in_progress",
                format!("A worktree handoff is already in progress for thread '{thread_id}'."),
            )
            .into());
        }
        let in_flight = InFlight {
            service: Arc::clone(self),
            thread_id,
        };
        let caller = caller.clone();
        // Dropped with this future, which the task sees.
        let (_waiting, gone) = watch::channel(());
        let service = Arc::clone(self);
        let task = ENDING.outlive(async move {
            let _in_flight = in_flight;
            service.perform_handoff(caller, input, gone).await
        });
        match task.await {
            Ok(done) => done,
            Err(error) => match error.try_into_panic() {
                Ok(panic) => std::panic::resume_unwind(panic),
                // The runtime is shutting down, so nothing polls this again.
                Err(_) => std::future::pending().await,
            },
        }
    }

    /// Runs in a task of its own. A caller who is gone stops it before the worktree is made, or
    /// while it is made; from then on it ends, since binding the thread detaches the caller.
    async fn perform_handoff(
        self: Arc<Self>,
        caller: McpThreadCaller,
        input: WorktreeMcpHandoffInput,
        mut gone: watch::Receiver<()>,
    ) -> Result<WorktreeMcpHandoffResult, WorktreeMcpError> {
        let cancelled = || failure("operation_failed", "The request was cancelled.");
        // Its Git, a fetch at most, is left to end.
        let prepared = self.prepare(caller, &input).await?;
        if gone.has_changed().is_err() {
            return Err(cancelled().into());
        }
        let commands = self.project_commands_now(&prepared.thread_id);
        // Dropping a creation half way makes it end Git and remove what it made.
        let created = tokio::select! {
            biased;
            created = self.create(&prepared, &input, commands.clone()) => created?,
            _ = gone.changed() => return Err(cancelled().into()),
        };
        Ok(self.bind(prepared, created, input, commands).await?)
    }

    async fn prepare(
        &self,
        caller: McpThreadCaller,
        input: &WorktreeMcpHandoffInput,
    ) -> Result<Prepared, WorktreeMcpError> {
        let thread_id = caller.thread_id;
        let thread = self.load_thread(&thread_id).await?;
        if let Some(path) = thread["worktreePath"].as_str() {
            return Err(already_in_worktree(&thread_id, path).into());
        }
        if !thread["archivedAt"].is_null() {
            return Err(failure(
                "invalid_request",
                format!("Thread '{thread_id}' is archived and cannot be handed off to a worktree."),
            )
            .into());
        }

        let thread_project_id = thread["projectId"].as_str().unwrap_or_default().to_owned();
        let project = self.load_project(&thread_id, &thread_project_id).await?;
        let project_cwd = project.workspace_root.as_str();

        // A project that tracks repositories moves into a task folder: its own folder, which need
        // not be a repository, and a worktree of each tracked one.
        let task_plan = self.deps.task_folders.plan(&project.id).await;
        let task_plan = task_plan.map_err(|error| {
            operation_failed("Unable to read the project's repositories", error.detail)
        })?;
        let project_is_repository = task_plan
            .as_ref()
            .is_none_or(|plan| plan.project_is_repository);
        let local_status = self.deps.git.local_status(project_cwd).await;
        let local_status =
            local_status.map_err(|error| git_failed("Unable to read git status", error))?;
        if project_is_repository && local_status["isRepo"] != true {
            return Err(failure(
                "invalid_request",
                format!("Project workspace '{project_cwd}' is not a git repository."),
            )
            .into());
        }

        let local_branch_names = if project_is_repository {
            let names = self.deps.git.list_local_branch_names(project_cwd).await;
            names.map_err(|error| operation_failed("Unable to list branches", error))?
        } else {
            Vec::new()
        };
        if local_branch_names.contains(&input.branch) {
            let checkout = self.deps.git.checkout_of(project_cwd, &input.branch).await;
            let Some(checkout) = checkout else {
                return Err(WorktreeMcpError::DeferredTool);
            };
            let checked_out = checkout.as_ref().map_or_else(String::new, |path| {
                format!(" and is checked out at '{path}'")
            });
            let and_worktree = if checkout.is_none() {
                ""
            } else {
                " and its worktree"
            };
            return Err(failure(
                "invalid_request",
                format!(
                    "Branch '{}' already exists{checked_out}. Choose a different branch name, or delete the existing branch{and_worktree} first.",
                    input.branch
                ),
            )
            .into());
        }

        let base_ref = match &input.base_ref {
            Some(base_ref) => base_ref.clone(),
            // Each repository starts from its own default branch.
            None if !project_is_repository => "HEAD".to_owned(),
            None => local_status["refName"]
                .as_str()
                .ok_or_else(|| {
                    failure(
                        "invalid_request",
                        "Could not determine the current branch of the project workspace (detached HEAD?). Pass baseRef explicitly.",
                    )
                })?
                .to_owned(),
        };

        let start_from_origin = match input.start_from_origin {
            Some(start_from_origin) => start_from_origin,
            None => self.default_start_from_origin(&project.id).await?,
        };

        let mut worktree_base_ref = base_ref.clone();
        let mut base_ref_name = base_ref.clone();
        let mut started_from_origin = false;
        if start_from_origin && project_is_repository {
            let resolved = self
                .deps
                .git
                .fetch_worktree_base_commit(project_cwd, &base_ref)
                .await
                .map_err(|error| {
                    git_failed(
                        &format!("Unable to fetch the remote base of '{base_ref}'"),
                        error,
                    )
                })?;
            if let Some(resolved) = resolved {
                worktree_base_ref = resolved.commit_sha;
                base_ref_name = format!("refs/remotes/{}", resolved.remote_ref_name);
                started_from_origin = true;
            }
        }

        Ok(Prepared {
            thread_id,
            provider_session_id: caller.provider_session_id,
            project,
            thread_project_id,
            task_plan,
            project_is_repository,
            base_ref,
            start_from_origin,
            worktree_base_ref,
            base_ref_name,
            started_from_origin,
        })
    }

    /// The agent asks, so its thread's modes decide what of the project's own code runs for it:
    /// as they are when each piece is about to run, since the fetch in between can take a while.
    fn project_commands_now(self: &Arc<Self>, thread_id: &str) -> ProjectCommandsNow {
        let (service, thread_id) = (Arc::clone(self), thread_id.to_owned());
        ProjectCommandsNow::Asked(Arc::new(move || {
            let (service, thread_id) = (Arc::clone(&service), thread_id.clone());
            async move { service.project_commands(&thread_id).await }.boxed()
        }))
    }

    async fn project_commands(&self, thread_id: &str) -> ProjectCommands {
        // A thread that cannot be read might be below Full access.
        let Ok(thread) = self.load_thread(thread_id).await else {
            return ProjectCommands::AgentBelowFullAccess;
        };
        let runtime = thread["runtimeMode"].as_str().and_then(RuntimeMode::parse);
        let interaction = thread["interactionMode"]
            .as_str()
            .and_then(ProviderInteractionMode::parse);
        let (Some(runtime), Some(interaction)) = (runtime, interaction) else {
            return ProjectCommands::AgentBelowFullAccess;
        };
        let origin = Some(&thread["linkOrigin"]).filter(|origin| !origin.is_null());
        project_commands_for_agent(origin, runtime, interaction, self.deps.max_runtime_mode)
    }

    async fn create(
        &self,
        prepared: &Prepared,
        input: &WorktreeMcpHandoffInput,
        project_commands: ProjectCommandsNow,
    ) -> Result<Created, WorktreeMcpError> {
        const FAILED: &str = "Unable to create the worktree";
        let Some(plan) = prepared.task_plan.clone() else {
            let created = self
                .deps
                .git
                .create_worktree(
                    &prepared.project.workspace_root,
                    &prepared.worktree_base_ref,
                    &input.branch,
                    &prepared.base_ref_name,
                )
                .await
                .map_err(|error| git_failed(FAILED, error))?;
            return Ok(Created {
                path: created.path,
                ref_name: created.ref_name,
                task_folder: None,
                started_from_origin: prepared.started_from_origin,
            });
        };
        let creation = CreateTaskFolder {
            plan,
            branch: input.branch.clone(),
            project_start: BranchStart {
                ref_name: prepared.worktree_base_ref.clone(),
                base_ref_name: prepared.base_ref_name.clone(),
            },
            base_branch: input.base_ref.clone(),
            start_from_origin: prepared.start_from_origin,
            project_commands,
            project_progress: None,
            on_claimed: None,
            on_repository: None,
        };
        let created = self.deps.task_folders.create(creation).await;
        let created = created.map_err(|error| operation_failed(FAILED, error.detail))?;
        // A layout command is handed the branch name, not the fetched commit.
        let started_from_origin = !created.laid_out_by_project
            && (prepared.started_from_origin || created.repositories_started_from_origin);
        Ok(Created {
            path: created.task_folder.project_path,
            ref_name: created.branch,
            task_folder: Some(created.task_folder.root),
            started_from_origin,
        })
    }

    async fn remove_created(
        &self,
        prepared: &Prepared,
        created: &Created,
        commands: ProjectCommandsNow,
    ) {
        let removed = match &created.task_folder {
            None => {
                let cwd = &prepared.project.workspace_root;
                match self.deps.git.remove_worktree(cwd, &created.path).await {
                    Ok(()) => {
                        let git = &self.deps.git;
                        git.delete_local_branch(cwd, &created.ref_name).await
                    }
                    Err(error) => Err(error),
                }
            }
            Some(root) => {
                let folders = &self.deps.task_folders;
                folders
                    .remove(root, &created.ref_name, commands)
                    .await
                    .map_err(|error| error.detail)
            }
        };
        if let Err(error) = removed {
            tracing::warn!(%error, path = %created.path, "the worktree of a failed handoff stays");
        }
    }

    async fn recheck_and_dispatch(
        &self,
        prepared: &Prepared,
        created: &Created,
        input: &WorktreeMcpHandoffInput,
    ) -> Result<Vec<Value>, WorktreeMcpFailure> {
        let thread_id = &prepared.thread_id;
        // A concurrent UI binding may have landed during git work; do not orphan a second worktree.
        let recheck = self.load_thread(thread_id).await?;
        if let Some(path) = recheck["worktreePath"].as_str() {
            return Err(already_in_worktree(thread_id, path));
        }
        if !recheck["archivedAt"].is_null() {
            return Err(failure(
                "invalid_request",
                format!(
                    "Thread '{thread_id}' was archived while the worktree was being created; the handoff was rolled back."
                ),
            ));
        }
        let uuid = random_uuid_v4();
        let session = encode_uri_component(&prepared.provider_session_id);
        let id = |kind: &str, operation: &str| [kind, "mcp", &session, operation, &uuid].join(":");
        let mut command = json!({
            "type": "thread.metadata.update",
            "commandId": id("command", "worktree-handoff"),
            "threadId": thread_id,
            "branch": created.ref_name,
            "worktreePath": created.path,
            "expectedWorktreePath": null,
        });
        // Binding detaches the session and ends the caller; a later send could lose the race.
        if let Some(prompt) = &input.continuation_prompt {
            command["continuation"] = json!({
                "messageId": id("message", "worktree-continuation"),
                "text": prompt,
            });
        }
        const FAILED: &str = "Unable to re-point the thread at the worktree";
        AssertUnwindSafe(self.deps.threads.dispatch(&command))
            .catch_unwind()
            .await
            .map_err(|panic| operation_failed(FAILED, panic_message(&*panic)))?
            .map_err(|error| operation_failed(FAILED, error))
            .map(|dispatched| dispatched.stored_events)
    }

    async fn bind(
        &self,
        prepared: Prepared,
        created: Created,
        input: WorktreeMcpHandoffInput,
        commands: ProjectCommandsNow,
    ) -> Result<WorktreeMcpHandoffResult, WorktreeMcpFailure> {
        let bound = AssertUnwindSafe(self.recheck_and_dispatch(&prepared, &created, &input))
            .catch_unwind()
            .await;
        let events = match bound {
            Ok(Ok(events)) => events,
            Ok(Err(error)) => {
                self.remove_created(&prepared, &created, commands).await;
                return Err(error);
            }
            Err(panic) => {
                self.remove_created(&prepared, &created, commands).await;
                std::panic::resume_unwind(panic);
            }
        };
        let continuation = if input.continuation_prompt.is_none() {
            WorktreeMcpContinuationStatus::Skipped
        } else {
            let started = events.iter().any(|stored| {
                let event = &stored["event"];
                event["type"] == "run.created" && event["payload"]["status"] != "queued"
            });
            WorktreeMcpContinuationStatus::Scheduled {
                delivery: if started { "started" } else { "queued" },
            }
        };

        self.deps.git.refresh_status(&created.path);

        let mut setup_script = WorktreeMcpSetupScriptStatus::Skipped;
        // The saved setup script is the project's code too: below Full access it waits for a person.
        let run_setup = input.run_setup_script.unwrap_or(true);
        let setup_waits = run_setup
            && self.project_commands(&prepared.thread_id).await
                == ProjectCommands::AgentBelowFullAccess;
        if run_setup && !setup_waits {
            setup_script = self.run_setup_script(&prepared, &created).await;
        }

        let mut note = if matches!(continuation, WorktreeMcpContinuationStatus::Scheduled { .. }) {
            "Handoff recorded. Changing the workspace detaches this provider session, so the current turn ends shortly after this call; the queued continuation prompt then starts the next turn inside the worktree with the conversation preserved. The worktree is not removed automatically when the thread is deleted."
        } else {
            "Handoff recorded. Changing the workspace detaches this provider session, so the current turn ends shortly after this call; the conversation continues inside the worktree when the thread receives its next message. Pass continuationPrompt to resume automatically. The worktree is not removed automatically when the thread is deleted."
        }
        .to_owned();
        if setup_waits {
            note.push_str(
                " Project setup scripts do not run for a handoff from a thread below Full access.",
            );
        }
        Ok(WorktreeMcpHandoffResult {
            worktree_path: created.path,
            branch: created.ref_name,
            base_ref: prepared.base_ref,
            started_from_origin: created.started_from_origin,
            setup_script,
            continuation,
            note,
        })
    }

    async fn run_setup_script(
        &self,
        prepared: &Prepared,
        created: &Created,
    ) -> WorktreeMcpSetupScriptStatus {
        let project = &prepared.project;
        let input = ProjectSetupScriptRunnerInput {
            thread_id: prepared.thread_id.clone(),
            project_id: Some(prepared.thread_project_id.clone()),
            project_cwd: Some(project.workspace_root.clone()),
            worktree_path: created.path.clone(),
            project: Some(ProjectSetupScriptProject {
                id: project.id.clone(),
                workspace_root: project.workspace_root.clone(),
                scripts: project.scripts.clone(),
            }),
            ..ProjectSetupScriptRunnerInput::default()
        };
        let ran = AssertUnwindSafe(self.deps.setup_scripts.run_for_thread(input))
            .catch_unwind()
            .await
            .unwrap_or_else(|panic| Err(panic_message(&*panic)));
        match ran {
            Ok(ProjectSetupScriptRunnerResult::Started(started)) => {
                WorktreeMcpSetupScriptStatus::Started {
                    script_name: started.script_name,
                    terminal_id: started.terminal_id,
                }
            }
            Ok(ProjectSetupScriptRunnerResult::SkippedForLink) => {
                WorktreeMcpSetupScriptStatus::Skipped
            }
            Ok(ProjectSetupScriptRunnerResult::NoScript) => WorktreeMcpSetupScriptStatus::NoScript,
            Err(detail) => {
                tracing::warn!(
                    thread_id = %prepared.thread_id,
                    worktree_path = %created.path,
                    %detail,
                    "worktree handoff setup script failed"
                );
                WorktreeMcpSetupScriptStatus::Failed { detail }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListRefsError {
    /// Git or the file system failed; the tool answers `unavailable`.
    Failed(String),
    /// A read only: Node answers it.
    DeferredTool,
}

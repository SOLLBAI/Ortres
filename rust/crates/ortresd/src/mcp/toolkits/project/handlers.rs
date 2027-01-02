//! Port of `apps/server/src/mcp/toolkits/project/handlers.ts`: all but `t3_thread_launch`, which is
//! in `launch.rs`. A linked environment's calls and arguments that do not decode go to Node.

use std::sync::Arc;

use futures::FutureExt as _;
use ortres_shared::project_scripts::resolve_project_scripts;
use ortres_shared::project_settings::{
    LegacyProjectSettingsFields, ProjectSettingSource, ThreadEnvMode, resolve_project_settings,
};
use ortres_shared::server_settings::ServerSettings;
use serde::Serialize;
use serde_json::{Map, Value, json};

use super::launch;
use super::ports::{LivePorts, ProjectPorts};
use super::tools::{
    agent_profiles_params, project_clone_params, project_create_params, project_delete_params,
    project_list_params, project_read_params, project_update_params,
};
use crate::mcp::mcp_invocation_context::{McpInvocationScope, OrchestratorMcpFailure};
use crate::mcp::mcp_tool_access::{Access, Checked, check_here};
use crate::mcp::thread_access::{new_command_id, read_caller, unavailable};
use crate::mcp::tool_handler::{ToolCall, ToolHandler, ToolOutcome};
use crate::orchestrator_runtime::node_settings::NodeServerSettings;
use crate::project::project_service::{Project, ProjectCreateInput, ProjectServiceError};
use crate::source_control::source_control_repository_service::CloneOptions;

type Ports = Arc<dyn ProjectPorts>;

/// Why a call has no success.
pub(super) enum Stop {
    /// Node answers it. Only before the tool's first write.
    Node,
    Failed(OrchestratorMcpFailure),
}

impl From<OrchestratorMcpFailure> for Stop {
    fn from(failure: OrchestratorMcpFailure) -> Self {
        Self::Failed(failure)
    }
}

pub(super) type Answer = Result<Value, Stop>;

fn outcome(answer: Answer) -> ToolOutcome {
    match answer {
        Ok(success) => ToolOutcome::Success(success),
        Err(Stop::Node) => ToolOutcome::DeferredTool,
        Err(Stop::Failed(failure)) => failure.into(),
    }
}

pub fn handler(tool: &str) -> Option<ToolHandler> {
    let handler: ToolHandler = match tool {
        "t3_thread_launch" => |call| run(call, Tool::ThreadLaunch).boxed(),
        "t3_agent_profiles" => |call| run(call, Tool::AgentProfiles).boxed(),
        "t3_project_list" => |call| run(call, Tool::List).boxed(),
        "t3_project_read" => |call| run(call, Tool::Read).boxed(),
        "t3_project_create" => |call| run(call, Tool::Create).boxed(),
        "t3_project_update" => |call| run(call, Tool::Update).boxed(),
        "t3_project_delete" => |call| run(call, Tool::Delete).boxed(),
        "t3_project_clone" => |call| run(call, Tool::Clone).boxed(),
        _ => return None,
    };
    Some(handler)
}

#[derive(Clone, Copy)]
pub(super) enum Tool {
    ThreadLaunch,
    AgentProfiles,
    List,
    Read,
    Create,
    Update,
    Delete,
    Clone,
}

impl Tool {
    fn declared(self) -> &'static [&'static str] {
        match self {
            Self::ThreadLaunch => &[
                "environmentId",
                "projectId",
                "scratch",
                "title",
                "generateTitle",
                "modelSelection",
                "runtimeMode",
                "interactionMode",
                "workspaceStrategy",
                "agentProfile",
                "message",
                "attachments",
                "outputSchema",
                "clientRequestId",
                "notifyOnCompletion",
                "delegatedFrom",
                "workflowRun",
            ],
            Self::AgentProfiles => &["environmentId", "includeArchived"],
            Self::List => &["environmentId", "cursor", "limit"],
            Self::Read => &["environmentId", "projectId"],
            Self::Create => &[
                "environmentId",
                "title",
                "workspaceRoot",
                "createWorkspaceRootIfMissing",
                "defaultModelSelection",
                "scripts",
                "trackedFolders",
            ],
            Self::Update => &[
                "environmentId",
                "projectId",
                "title",
                "workspaceRoot",
                "defaultModelSelection",
                "autoPull",
                "projectIcon",
                "faviconPath",
                "defaultThreadEnvMode",
                "scripts",
                "trackedFolders",
                "pinned",
                "archived",
            ],
            Self::Delete => &["environmentId", "projectId", "force"],
            Self::Clone => &[
                "environmentId",
                "provider",
                "repository",
                "remoteUrl",
                "destinationPath",
                "protocol",
            ],
        }
    }
}

async fn run(call: ToolCall, tool: Tool) -> ToolOutcome {
    if !call.takes_only(tool.declared()) {
        return ToolOutcome::DeferredTool;
    }
    let Some(threads) = call.host.threads() else {
        return ToolOutcome::DeferredTool;
    };
    let settings = NodeServerSettings(Arc::clone(&call.host.node));
    let ports: Ports = Arc::new(LivePorts { threads, settings });
    answer(&ports, &call.scope, tool, call.arguments).await
}

pub(super) async fn answer(
    ports: &Ports,
    scope: &McpInvocationScope,
    tool: Tool,
    arguments: Map<String, Value>,
) -> ToolOutcome {
    let arguments = Value::Object(arguments);
    outcome(match tool {
        Tool::ThreadLaunch => Box::pin(launch::thread_launch(ports, scope, &arguments)).await,
        Tool::AgentProfiles => agent_profiles(ports, scope, &arguments).await,
        Tool::List => project_list(ports, scope, &arguments).await,
        Tool::Read => project_read(ports, scope, &arguments).await,
        Tool::Create => Box::pin(project_create(ports, scope, &arguments)).await,
        Tool::Update => Box::pin(project_update(ports, scope, &arguments)).await,
        Tool::Delete => Box::pin(project_delete(ports, scope, &arguments)).await,
        Tool::Clone => Box::pin(project_clone(ports, scope, &arguments)).await,
    })
}

/// `routed` for a call that runs here: one that names a linked environment goes to Node.
pub(super) async fn checked<'a>(
    ports: &Ports,
    scope: &'a McpInvocationScope,
    environment_id: Option<&str>,
    access: Access<'_>,
) -> Result<Checked<'a>, Stop> {
    if environment_id.is_some_and(|target| target != scope.environment_id) {
        return Err(Stop::Node);
    }
    Ok(check_here(&access, scope, ports.as_ref()).await?)
}

pub(super) fn encoded(value: &impl Serialize) -> Result<Value, Stop> {
    serde_json::to_value(value).map_err(|error| {
        tracing::error!(%error, "a project tool's answer cannot be encoded");
        unavailable().into()
    })
}

fn invalid_request(message: &str) -> Stop {
    Stop::Failed(OrchestratorMcpFailure {
        code: "invalid_request",
        message: message.to_owned(),
    })
}

fn orchestration_error(message: String) -> Stop {
    Stop::Failed(OrchestratorMcpFailure {
        code: "orchestration_error",
        message,
    })
}

fn project_failure(error: &ProjectServiceError) -> Stop {
    match error {
        ProjectServiceError::Operation(_) | ProjectServiceError::Node(_) => {
            tracing::warn!(error = ?error, "a project tool failed");
            unavailable().into()
        }
        ProjectServiceError::Invalid(error) => invalid_request(&error.detail),
        ProjectServiceError::NotFound(_) => invalid_request("The project was not found."),
        ProjectServiceError::Conflict(_) => {
            invalid_request("The workspace is already registered to a project.")
        }
        ProjectServiceError::NotEmpty(_) => {
            invalid_request("The project is not empty; force=true is required to delete it.")
        }
    }
}

/// `withSavedProjectSettings`: Settings, not the project record, hold the default model and actions
/// that new threads use.
fn with_saved_project_settings(
    settings: &ServerSettings,
    project: &Project,
) -> Result<Value, Stop> {
    let legacy = legacy_settings_fields(project);
    let resolved = resolve_project_settings(settings, Some(&project.id), Some(&legacy), None);
    let model = match resolved.sources.get("defaultModelSelection") {
        Some(ProjectSettingSource::Project) => resolved.settings.get("defaultModelSelection"),
        _ => None,
    };
    let scripts: Vec<Value> = project.scripts.iter().map(|script| json!(script)).collect();
    let settings = Value::Object(settings.clone());
    let scripts = resolve_project_scripts(&settings, &project.id, &scripts);
    let mut saved = encoded(project)?;
    saved["defaultModelSelection"] = model.cloned().unwrap_or(Value::Null);
    saved["scripts"] = Value::Array(scripts);
    Ok(saved)
}

pub(super) fn legacy_settings_fields(project: &Project) -> LegacyProjectSettingsFields {
    LegacyProjectSettingsFields {
        default_model_selection: project
            .default_model_selection
            .clone()
            .and_then(|model| serde_json::from_value(model).ok()),
        default_thread_env_mode: match project.default_thread_env_mode.as_deref() {
            Some("local") => Some(ThreadEnvMode::Local),
            Some("worktree") => Some(ThreadEnvMode::Worktree),
            _ => None,
        },
    }
}

async fn saved_settings(ports: &Ports) -> Result<ServerSettings, Stop> {
    ports
        .get_settings()
        .await
        .ok_or_else(|| unavailable().into())
}

/// The project is already committed, so a failed Settings read must not report the create as failed.
async fn saved_after_create(ports: &Ports, project: &Project) -> Result<Value, Stop> {
    match ports.get_settings().await {
        Some(settings) => with_saved_project_settings(&settings, project),
        None => encoded(project),
    }
}

/// Runs a write to its end though the client may leave: nothing is left half made.
pub(super) async fn to_the_end<T: Send + 'static>(
    work: impl Future<Output = T> + Send + 'static,
) -> Result<T, Stop> {
    tokio::spawn(work).await.map_err(|_| {
        // Not what it panicked with: that can quote the arguments.
        tracing::error!("a project tool's write stopped");
        unavailable().into()
    })
}

async fn agent_profiles(ports: &Ports, scope: &McpInvocationScope, arguments: &Value) -> Answer {
    let params = agent_profiles_params(arguments).map_err(|_| Stop::Node)?;
    let environment = params.environment_id.as_deref();
    checked(ports, scope, environment, Access::Reads).await?;
    let snapshot = ports.agent_profiles().await.ok_or_else(unavailable)?;
    let profiles: Vec<Value> = snapshot
        .profiles
        .iter()
        .filter(|profile| {
            params.include_archived == Some(true) || profile.file.archived_at.is_none()
        })
        .map(|profile| {
            json!({
                "id": profile.id,
                "name": profile.file.fields.name,
                "archived": profile.file.archived_at.is_some(),
            })
        })
        .collect();
    Ok(json!({ "profiles": profiles }))
}

async fn project_list(ports: &Ports, scope: &McpInvocationScope, arguments: &Value) -> Answer {
    let params = project_list_params(arguments).map_err(|_| Stop::Node)?;
    let environment = params.environment_id.as_deref();
    checked(ports, scope, environment, Access::Reads).await?;
    read_caller(scope, ports.as_ref()).await?;
    let page = ports
        .list_page(params.cursor.unwrap_or(0), params.limit.unwrap_or(20))
        .await
        .map_err(|_| unavailable())?;
    let settings = saved_settings(ports).await?;
    let projects = page
        .projects
        .iter()
        .map(|project| with_saved_project_settings(&settings, project))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!({ "projects": projects, "nextCursor": page.next_cursor }))
}

async fn project_read(ports: &Ports, scope: &McpInvocationScope, arguments: &Value) -> Answer {
    let params = project_read_params(arguments).map_err(|_| Stop::Node)?;
    let environment = params.environment_id.as_deref();
    checked(ports, scope, environment, Access::Reads).await?;
    read_caller(scope, ports.as_ref()).await?;
    let project = ports.get_by_id(&params.project_id).await;
    let project = project
        .map_err(|_| unavailable())?
        .ok_or_else(|| invalid_request("The project was not found."))?;
    with_saved_project_settings(&saved_settings(ports).await?, &project)
}

async fn project_create(ports: &Ports, scope: &McpInvocationScope, arguments: &Value) -> Answer {
    let params = project_create_params(arguments).map_err(|_| Stop::Node)?;
    let access = Access::WritesEnvironment {
        linked_callers_allowed: true,
    };
    checked(ports, scope, params.environment_id.as_deref(), access).await?;
    let Some(workspace_root) = params.workspace_root else {
        // Only updates record model defaults; reject defaults that creation would silently drop.
        if params.scripts.is_some()
            || params.tracked_folders.is_some()
            || params.create_workspace_root_if_missing.is_some()
            || params.default_model_selection.is_some()
        {
            return Err(invalid_request(
                "A project started from its title takes only a title; set scripts or defaultModelSelection afterwards with t3_project_update.",
            ));
        }
        let (held, title) = (Arc::clone(ports), params.title);
        let created = to_the_end(async move { held.create_named_project(title).await }).await?;
        let created = created.map_err(orchestration_error)?;
        let project = ports.get_by_id(&created.project_id).await;
        let project = project.ok().flatten().ok_or_else(unavailable)?;
        let mut saved = saved_after_create(ports, &project).await?;
        if let Some(commit_error) = created.commit_error {
            saved["commitError"] = Value::String(commit_error);
        }
        return Ok(saved);
    };
    if matches!(params.default_model_selection, Some(Some(_))) {
        return Err(invalid_request(
            "Creating a project does not set its default model; set defaultModelSelection afterwards with t3_project_update.",
        ));
    }
    let command_id = new_command_id();
    let input = ProjectCreateInput {
        project_id: command_id.clone(),
        command_id,
        title: params.title,
        workspace_root,
        create_workspace_root_if_missing: params.create_workspace_root_if_missing,
        scripts: params.scripts,
        tracked_folders: params.tracked_folders,
    };
    let held = Arc::clone(ports);
    let created = to_the_end(async move { held.create(input).await }).await?;
    let created = created.map_err(|error| project_failure(&error))?;
    saved_after_create(ports, &created).await
}

async fn project_update(ports: &Ports, scope: &McpInvocationScope, arguments: &Value) -> Answer {
    let params = project_update_params(arguments).map_err(|_| Stop::Node)?;
    let access = Access::WritesEnvironment {
        linked_callers_allowed: false,
    };
    checked(ports, scope, params.environment_id.as_deref(), access).await?;
    let mut input = params.input;
    input.command_id = new_command_id();
    let held = Arc::clone(ports);
    let updated = to_the_end(async move { held.update(input).await }).await?;
    let updated = updated.map_err(|error| project_failure(&error))?;
    with_saved_project_settings(&saved_settings(ports).await?, &updated)
}

async fn project_delete(ports: &Ports, scope: &McpInvocationScope, arguments: &Value) -> Answer {
    let params = project_delete_params(arguments).map_err(|_| Stop::Node)?;
    let access = Access::WritesEnvironment {
        linked_callers_allowed: false,
    };
    checked(ports, scope, params.environment_id.as_deref(), access).await?;
    let mut input = params.input;
    if ports.is_scratch_project(&input.project_id).await {
        return Err(invalid_request(
            "\"No project\" is the built-in scratch project and cannot be deleted through MCP. The user can remove it in Settings.",
        ));
    }
    if !ports.clones_are_here() {
        return Err(Stop::Node);
    }
    input.command_id = new_command_id();
    let held = Arc::clone(ports);
    // `mutateProjectWithClone`.
    let deleted = to_the_end(async move {
        let project_id = input.project_id.clone();
        let deleted = held.delete(input).await;
        if deleted.is_ok() {
            held.discard_clone(&project_id).await;
        }
        deleted
    })
    .await?;
    encoded(&deleted.map_err(|error| project_failure(&error))?)
}

async fn project_clone(ports: &Ports, scope: &McpInvocationScope, arguments: &Value) -> Answer {
    let params = project_clone_params(arguments).map_err(|_| Stop::Node)?;
    // An existing destination is never adopted.
    let access = Access::WritesEnvironment {
        linked_callers_allowed: true,
    };
    checked(ports, scope, params.environment_id.as_deref(), access).await?;
    if !ports.can_clone() {
        return Err(Stop::Node);
    }
    // Agents' MCP calls have their own long budget, and an aborted call interrupts git.
    let options = CloneOptions {
        on_progress: None,
        timeout: None,
    };
    let cloned = ports.clone_repository(params.input, options).await;
    let cloned = cloned.map_err(orchestration_error)?;
    Ok(json!({
        "cwd": cloned.cwd,
        "remoteUrl": cloned.remote_url,
        "repository": encoded(&cloned.repository)?,
    }))
}

#[cfg(test)]
#[path = "handlers_tests.rs"]
#[allow(
    clippy::expect_used,
    clippy::panic,
    clippy::result_large_err,
    clippy::unwrap_used
)]
mod tests;

#![allow(dead_code)]

//! Port of `apps/server/src/mcp/toolkits/project/tools.ts`.

use std::fmt;
use std::sync::LazyLock;

use ortres_orchestration::project_commands::{
    ProjectIconOverride, ProjectScript, ProjectTrackedFolder,
};
use ortres_provider::provider_options::ModelSelection;
use ortres_store::active_threads::DelegatedFrom;
use ortres_store::model_selection::normalize_model_selection;
use ortres_store::payload_scalars::{git_ref_name, trimmed_non_empty};
use regex::Regex;
use serde::Serialize;
use serde_json::{Map, Value};

use crate::agent_profiles::agent_profile_service::is_agent_profile_id;
use crate::managed_settings::RuntimeMode;
use crate::mcp::mcp_invocation_context::ProviderInteractionMode;
use crate::mcp_attachment_input::McpAttachmentInput;
use crate::project::project_clone_tracker::SourceControlCloneProtocol;
use crate::project::project_service::{
    Project, ProjectDeleteInput, ProjectPage, ProjectUpdateInput,
};
use crate::settings_models::project_script;
use crate::source_control::source_control_repository_service::CloneInput;
use crate::workspace::workspace_folders::PROJECT_TRACKED_FOLDERS_MAX;

/// `ProjectToolkit`, in its order.
pub const PROJECT_TOOLKIT: [&str; 8] = [
    "t3_thread_launch",
    "t3_agent_profiles",
    "t3_project_list",
    "t3_project_read",
    "t3_project_create",
    "t3_project_update",
    "t3_project_delete",
    "t3_project_clone",
];

/// The tool's entry in the exported catalog: description, input schema and annotations.
pub fn project_tool(name: &str) -> Option<&'static Value> {
    if !PROJECT_TOOLKIT.contains(&name) {
        return None;
    }
    crate::mcp_tools::catalog()?
        .get("tools")?
        .as_array()?
        .iter()
        .find(|tool| tool.get("name").and_then(Value::as_str) == Some(name))
}

/// The argument that does not decode. The value is left out on purpose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidParameter {
    pub field: &'static str,
}

impl fmt::Display for InvalidParameter {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.field)
    }
}

impl std::error::Error for InvalidParameter {}

type Decoded<T> = Result<T, InvalidParameter>;

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;
const PAGE_LIMIT_MAX: u64 = 100;
const MESSAGE_MAX_LENGTH: usize = 120_000;
const ATTACHMENTS_MAX: usize = 8;
const CLIENT_REQUEST_ID_MAX_LENGTH: usize = 256;

const PROJECT_ICON_COLOR: [&str; 18] = [
    "gray", "red", "orange", "amber", "yellow", "lime", "green", "emerald", "teal", "cyan", "sky",
    "blue", "indigo", "violet", "purple", "fuchsia", "pink", "rose",
];

static MONOGRAM_TEXT: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^[\p{L}\p{N}][\p{L}\p{N}\p{M}\x{200c}\x{200d}]*$").ok());

fn object(value: &Value) -> Decoded<&Map<String, Value>> {
    value.as_object().ok_or(InvalidParameter {
        field: "parameters",
    })
}

/// `Schema.optional`: the key may be left out; a `null` only passes if `decode` takes it.
pub(crate) fn optional<T>(
    map: &Map<String, Value>,
    field: &'static str,
    decode: impl FnOnce(&Value) -> Option<T>,
) -> Decoded<Option<T>> {
    map.get(field)
        .map(|value| decode(value).ok_or(InvalidParameter { field }))
        .transpose()
}

fn required<T>(
    map: &Map<String, Value>,
    field: &'static str,
    decode: impl FnOnce(&Value) -> Option<T>,
) -> Decoded<T> {
    map.get(field)
        .and_then(decode)
        .ok_or(InvalidParameter { field })
}

/// `Schema.NullOr`.
fn nullable<T>(
    decode: impl FnOnce(&Value) -> Option<T>,
) -> impl FnOnce(&Value) -> Option<Option<T>> {
    move |value| {
        if value.is_null() {
            Some(None)
        } else {
            decode(value).map(Some)
        }
    }
}

fn string(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn trimmed_max(max: usize) -> impl Fn(&Value) -> Option<String> {
    move |value| trimmed_non_empty(value).filter(|text| utf16_len(text) <= max)
}

fn non_negative_int(value: &Value) -> Option<u64> {
    let number = value.as_f64()?;
    (number.fract() == 0.0 && (0.0..=MAX_SAFE_INTEGER).contains(&number)).then_some(number as u64)
}

fn cursor(value: &Value) -> Option<usize> {
    usize::try_from(non_negative_int(value)?).ok()
}

/// `clampedPositiveInt(100)`.
fn page_limit(value: &Value) -> Option<usize> {
    let limit = non_negative_int(value).filter(|limit| *limit >= 1)?;
    usize::try_from(limit.min(PAGE_LIMIT_MAX)).ok()
}

pub(crate) fn array<T>(
    max: usize,
    decode: impl Fn(&Value) -> Option<T>,
) -> impl FnOnce(&Value) -> Option<Vec<T>> {
    move |value| {
        let items = value.as_array().filter(|items| items.len() <= max)?;
        items.iter().map(decode).collect()
    }
}

fn model_selection(value: &Value) -> Option<ModelSelection> {
    serde_json::from_value(normalize_model_selection(value)?).ok()
}

fn script(value: &Value) -> Option<ProjectScript> {
    serde_json::from_value(project_script(value)?).ok()
}

/// One of `ProjectAddedFolders`, which has no `discovered`.
pub(crate) fn added_folder(value: &Value) -> Option<ProjectTrackedFolder> {
    let folder = value.as_object()?;
    Some(ProjectTrackedFolder {
        path: trimmed_non_empty(folder.get("path")?)?,
        name: trimmed_max(128)(folder.get("name")?)?,
        discovered: None,
    })
}

fn icon_color(value: &Value) -> Option<String> {
    string(value).filter(|color| PROJECT_ICON_COLOR.contains(&color.as_str()))
}

fn lucide_icon_name(value: &Value) -> Option<String> {
    trimmed_max(64)(value).filter(|name| {
        name.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
    })
}

fn monogram_text(value: &Value) -> Option<String> {
    let pattern = MONOGRAM_TEXT.as_ref()?;
    trimmed_max(32)(value).filter(|text| pattern.is_match(text))
}

/// `ProjectIconOverride`.
fn project_icon(value: &Value) -> Option<ProjectIconOverride> {
    let icon = value.as_object()?;
    match icon.get("kind")?.as_str()? {
        "lucide" => Some(ProjectIconOverride::Lucide {
            name: lucide_icon_name(icon.get("name")?)?,
            color: icon_color(icon.get("color")?)?,
        }),
        "emoji" => Some(ProjectIconOverride::Emoji {
            emoji: trimmed_max(32)(icon.get("emoji")?)?,
        }),
        "monogram" => Some(ProjectIconOverride::Monogram {
            text: monogram_text(icon.get("text")?)?,
            color: icon_color(icon.get("color")?)?,
        }),
        _ => None,
    }
}

fn thread_env_mode(value: &Value) -> Option<String> {
    string(value).filter(|mode| matches!(mode.as_str(), "local" | "worktree"))
}

fn source_control_provider(value: &Value) -> Option<String> {
    trimmed_max(64)(value).filter(|kind| {
        kind.starts_with(|c: char| c.is_ascii_lowercase())
            && kind
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    })
}

fn clone_protocol(value: &Value) -> Option<SourceControlCloneProtocol> {
    match value.as_str()? {
        "auto" => Some(SourceControlCloneProtocol::Auto),
        "ssh" => Some(SourceControlCloneProtocol::Ssh),
        "https" => Some(SourceControlCloneProtocol::Https),
        _ => None,
    }
}

fn runtime_mode(value: &Value) -> Option<RuntimeMode> {
    [
        RuntimeMode::ApprovalRequired,
        RuntimeMode::AutoAcceptEdits,
        RuntimeMode::Auto,
        RuntimeMode::FullAccess,
    ]
    .into_iter()
    .find(|mode| value.as_str() == Some(mode.as_str()))
}

fn interaction_mode(value: &Value) -> Option<ProviderInteractionMode> {
    [
        ProviderInteractionMode::Default,
        ProviderInteractionMode::Plan,
    ]
    .into_iter()
    .find(|mode| value.as_str() == Some(mode.as_str()))
}

/// `OrchestrationV2ThreadLaunchWorkspaceStrategy`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceStrategy {
    Root {
        branch: Option<String>,
    },
    ExistingWorktree {
        worktree_path: String,
        branch: Option<String>,
    },
    Worktree {
        base_ref: String,
        branch: Option<String>,
        start_from_origin: Option<bool>,
        /// The `path` of each tracked folder to give a worktree.
        repositories: Option<Vec<String>>,
    },
}

fn workspace_strategy(value: &Value) -> Option<WorkspaceStrategy> {
    let strategy = value.as_object()?;
    let branch = match strategy.get("branch") {
        None => None,
        Some(branch) => Some(git_ref_name(branch)?),
    };
    match strategy.get("type")?.as_str()? {
        "root" => Some(WorkspaceStrategy::Root { branch }),
        "existing_worktree" => Some(WorkspaceStrategy::ExistingWorktree {
            worktree_path: trimmed_non_empty(strategy.get("worktreePath")?)?,
            branch,
        }),
        "worktree" => Some(WorkspaceStrategy::Worktree {
            base_ref: git_ref_name(strategy.get("baseRef")?)?,
            branch,
            start_from_origin: match strategy.get("startFromOrigin") {
                None => None,
                Some(flag) => Some(flag.as_bool()?),
            },
            repositories: match strategy.get("repositories") {
                None => None,
                Some(repositories) => Some(array(PROJECT_TRACKED_FOLDERS_MAX, |repository| {
                    trimmed_non_empty(repository.as_object()?.get("path")?)
                })(repositories)?),
            },
        }),
        _ => None,
    }
}

fn delegated_from(value: &Value) -> Option<DelegatedFrom> {
    let from = value.as_object()?;
    Some(DelegatedFrom {
        environment_id: trimmed_non_empty(from.get("environmentId")?)?,
        thread_id: trimmed_non_empty(from.get("threadId")?)?,
        title: string(from.get("title")?)?,
    })
}

/// `OrchestrationV2WorkflowOrigin`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowOrigin {
    pub environment_id: String,
    pub run_id: String,
    pub workflow: String,
    pub step: String,
}

fn workflow_origin(value: &Value) -> Option<WorkflowOrigin> {
    let origin = value.as_object()?;
    Some(WorkflowOrigin {
        environment_id: trimmed_non_empty(origin.get("environmentId")?)?,
        run_id: trimmed_non_empty(origin.get("runId")?)?,
        workflow: trimmed_non_empty(origin.get("workflow")?)?,
        step: trimmed_non_empty(origin.get("step")?)?,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectListParams {
    pub environment_id: Option<String>,
    pub cursor: Option<usize>,
    pub limit: Option<usize>,
}

pub fn project_list_params(value: &Value) -> Decoded<ProjectListParams> {
    let map = object(value)?;
    Ok(ProjectListParams {
        environment_id: optional(map, "environmentId", trimmed_non_empty)?,
        cursor: optional(map, "cursor", cursor)?,
        limit: optional(map, "limit", page_limit)?,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectReadParams {
    pub environment_id: Option<String>,
    pub project_id: String,
}

pub fn project_read_params(value: &Value) -> Decoded<ProjectReadParams> {
    let map = object(value)?;
    Ok(ProjectReadParams {
        environment_id: optional(map, "environmentId", trimmed_non_empty)?,
        project_id: required(map, "projectId", trimmed_non_empty)?,
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProjectCreateParams {
    pub environment_id: Option<String>,
    pub title: String,
    /// Left out, a repository is made from the title.
    pub workspace_root: Option<String>,
    pub create_workspace_root_if_missing: Option<bool>,
    pub default_model_selection: Option<Option<ModelSelection>>,
    pub scripts: Option<Vec<ProjectScript>>,
    pub tracked_folders: Option<Vec<ProjectTrackedFolder>>,
}

pub fn project_create_params(value: &Value) -> Decoded<ProjectCreateParams> {
    let map = object(value)?;
    Ok(ProjectCreateParams {
        environment_id: optional(map, "environmentId", trimmed_non_empty)?,
        title: required(map, "title", trimmed_non_empty)?,
        workspace_root: optional(map, "workspaceRoot", trimmed_non_empty)?,
        create_workspace_root_if_missing: optional(
            map,
            "createWorkspaceRootIfMissing",
            Value::as_bool,
        )?,
        default_model_selection: optional(map, "defaultModelSelection", nullable(model_selection))?,
        scripts: optional(map, "scripts", array(usize::MAX, script))?,
        tracked_folders: optional(
            map,
            "trackedFolders",
            array(PROJECT_TRACKED_FOLDERS_MAX, added_folder),
        )?,
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProjectUpdateParams {
    pub environment_id: Option<String>,
    /// `command_id` is empty: the handler makes it.
    pub input: ProjectUpdateInput,
}

pub fn project_update_params(value: &Value) -> Decoded<ProjectUpdateParams> {
    let map = object(value)?;
    let environment_id = optional(map, "environmentId", trimmed_non_empty)?;
    let input = ProjectUpdateInput {
        project_id: required(map, "projectId", trimmed_non_empty)?,
        title: optional(map, "title", trimmed_non_empty)?,
        workspace_root: optional(map, "workspaceRoot", trimmed_non_empty)?,
        default_model_selection: optional(
            map,
            "defaultModelSelection",
            nullable(normalize_model_selection),
        )?,
        auto_pull: optional(map, "autoPull", Value::as_bool)?,
        project_icon: optional(map, "projectIcon", nullable(project_icon))?,
        favicon_path: optional(map, "faviconPath", nullable(trimmed_non_empty))?,
        default_thread_env_mode: optional(map, "defaultThreadEnvMode", nullable(thread_env_mode))?,
        scripts: optional(map, "scripts", array(usize::MAX, script))?,
        tracked_folders: optional(
            map,
            "trackedFolders",
            array(PROJECT_TRACKED_FOLDERS_MAX, added_folder),
        )?,
        pinned: optional(map, "pinned", Value::as_bool)?,
        archived: optional(map, "archived", Value::as_bool)?,
        ..ProjectUpdateInput::default()
    };
    Ok(ProjectUpdateParams {
        environment_id,
        input,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectDeleteParams {
    pub environment_id: Option<String>,
    /// `command_id` is empty: the handler makes it.
    pub input: ProjectDeleteInput,
}

pub fn project_delete_params(value: &Value) -> Decoded<ProjectDeleteParams> {
    let map = object(value)?;
    Ok(ProjectDeleteParams {
        environment_id: optional(map, "environmentId", trimmed_non_empty)?,
        input: ProjectDeleteInput {
            project_id: required(map, "projectId", trimmed_non_empty)?,
            force: optional(map, "force", Value::as_bool)?,
            ..ProjectDeleteInput::default()
        },
    })
}

#[derive(Clone)]
pub struct ProjectCloneParams {
    pub environment_id: Option<String>,
    pub input: CloneInput,
}

pub fn project_clone_params(value: &Value) -> Decoded<ProjectCloneParams> {
    let map = object(value)?;
    Ok(ProjectCloneParams {
        environment_id: optional(map, "environmentId", trimmed_non_empty)?,
        input: CloneInput {
            provider: optional(map, "provider", source_control_provider)?,
            repository: optional(map, "repository", trimmed_non_empty)?,
            remote_url: optional(map, "remoteUrl", trimmed_non_empty)?,
            destination_path: required(map, "destinationPath", trimmed_non_empty)?,
            protocol: optional(map, "protocol", clone_protocol)?,
        },
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct ThreadLaunchParams {
    pub environment_id: Option<String>,
    pub project_id: Option<String>,
    pub scratch: Option<bool>,
    pub title: String,
    pub generate_title: Option<bool>,
    pub model_selection: Option<ModelSelection>,
    pub runtime_mode: Option<RuntimeMode>,
    pub interaction_mode: Option<ProviderInteractionMode>,
    pub workspace_strategy: Option<WorkspaceStrategy>,
    pub agent_profile: Option<String>,
    pub message: Option<String>,
    pub attachments: Option<Vec<McpAttachmentInput>>,
    pub output_schema: Option<Map<String, Value>>,
    pub client_request_id: Option<String>,
    pub notify_on_completion: Option<bool>,
    pub delegated_from: Option<DelegatedFrom>,
    pub workflow_run: Option<WorkflowOrigin>,
}

pub fn thread_launch_params(value: &Value) -> Decoded<ThreadLaunchParams> {
    let map = object(value)?;
    Ok(ThreadLaunchParams {
        environment_id: optional(map, "environmentId", trimmed_non_empty)?,
        project_id: optional(map, "projectId", trimmed_non_empty)?,
        scratch: optional(map, "scratch", Value::as_bool)?,
        title: required(map, "title", trimmed_non_empty)?,
        generate_title: optional(map, "generateTitle", Value::as_bool)?,
        model_selection: optional(map, "modelSelection", model_selection)?,
        runtime_mode: optional(map, "runtimeMode", runtime_mode)?,
        interaction_mode: optional(map, "interactionMode", interaction_mode)?,
        workspace_strategy: optional(map, "workspaceStrategy", workspace_strategy)?,
        agent_profile: optional(map, "agentProfile", |value| {
            string(value).filter(|id| is_agent_profile_id(id))
        })?,
        message: optional(map, "message", |value| {
            string(value).filter(|text| utf16_len(text) <= MESSAGE_MAX_LENGTH)
        })?,
        attachments: optional(
            map,
            "attachments",
            array(ATTACHMENTS_MAX, |value| {
                McpAttachmentInput::try_from(value).ok()
            }),
        )?,
        output_schema: optional(map, "outputSchema", |value| value.as_object().cloned())?,
        // A Rust string cannot hold the unpaired surrogates the contract also refuses.
        client_request_id: optional(
            map,
            "clientRequestId",
            trimmed_max(CLIENT_REQUEST_ID_MAX_LENGTH),
        )?,
        notify_on_completion: optional(map, "notifyOnCompletion", Value::as_bool)?,
        delegated_from: optional(map, "delegatedFrom", delegated_from)?,
        workflow_run: optional(map, "workflowRun", workflow_origin)?,
    })
}

/// `OrchestratorMcpAgentProfilesInput`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentProfilesParams {
    pub environment_id: Option<String>,
    pub include_archived: Option<bool>,
}

pub fn agent_profiles_params(value: &Value) -> Decoded<AgentProfilesParams> {
    let map = object(value)?;
    Ok(AgentProfilesParams {
        environment_id: optional(map, "environmentId", trimmed_non_empty)?,
        include_archived: optional(map, "includeArchived", Value::as_bool)?,
    })
}

pub type ProjectListSuccess = ProjectPage;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProjectCreateSuccess {
    #[serde(flatten)]
    pub project: Project,
    #[serde(rename = "commitError", skip_serializing_if = "Option::is_none")]
    pub commit_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadLaunchSuccess {
    pub thread_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    pub project_id: String,
    pub model_selection: ModelSelection,
    pub run_id: Option<String>,
    /// An `OrchestrationV2RunStatus`.
    pub status: Option<String>,
}

/// `OrchestratorMcpAgentProfileSummary`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgentProfileSummary {
    pub id: String,
    pub name: String,
    pub archived: bool,
}

/// `OrchestratorMcpAgentProfilesResult`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgentProfilesResult {
    pub profiles: Vec<AgentProfileSummary>,
}

#[cfg(test)]
#[path = "tools_tests.rs"]
mod tests;

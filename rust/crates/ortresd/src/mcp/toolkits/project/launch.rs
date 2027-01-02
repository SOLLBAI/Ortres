//! `t3_thread_launch` of `apps/server/src/mcp/toolkits/project/handlers.ts`.
//!
//! A model that its provider does not advertise goes to Node, which scans the thread's folder for
//! more models before it refuses.

use std::path::Path;
use std::sync::{Arc, LazyLock};

use ortres_orchestration::orchestrator::{
    OrchestratorError, OutputSchemas as _, output_request_problem,
};
use ortres_orchestration::run_output_schemas::JsonOutputSchemas;
use ortres_orchestration::thread_launch_service::{
    CheckWorktreeBaseInput, ThreadLaunchWorkspaceStrategy, WorktreeBaseError,
};
use ortres_orchestration::thread_management_service::{
    ThreadManagementFailure, ThreadManagementWaitInput,
};
use ortres_orchestration::thread_message_intake::{ThreadLaunchFailure, ThreadMessageIntakeError};
use ortres_provider::provider_options::ModelSelection;
use ortres_shared::js_text::js_trim;
use ortres_shared::project_settings::{
    ProjectFileBackedSettingKey, resolve_project_file_backed_setting, resolve_project_settings,
};
use ortres_shared::server_settings::{ServerProvider, ServerSettings};
use ortres_shared::t3_project_file::parse_t3_project_file;
use ortres_shared::usage_limits::{NewThreadModelInput, resolve_new_thread_model_selection};
use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};

use super::handlers::{Answer, Stop, checked, encoded, legacy_settings_fields, to_the_end};
use super::ports::ProjectPorts;
use super::tools::{ThreadLaunchParams, WorkspaceStrategy, thread_launch_params};
use crate::git_execute::GitRun;
use crate::managed_settings::RuntimeMode;
use crate::mcp::delegated_task_modes::{TargetModes, resolve_runtime_mode};
use crate::mcp::mcp_invocation_context::{
    McpInvocationScope, OrchestratorMcpFailure, thread_link_for,
};
use crate::mcp::mcp_tool_access::{Access, LinkedStart, RequestedModes};
use crate::mcp::orchestrator_mcp_service::{
    OrchestratorMcpError, require_advertised_model, validate_model_options, with_workspace_models,
};
use crate::mcp::thread_access::{new_command_id, read_caller, resolve_project_id, unavailable};
use crate::mcp_attachment_input::McpAttachmentInput;
use crate::project::project_service::Project;

type Ports = Arc<dyn ProjectPorts>;

// Anchored to the fatal line: other diagnostics, such as a dubious-ownership refusal, quote the path.
static NON_REPOSITORY_FATAL: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"(?im)^fatal: (?:not a git repository|gitfile does not point to a valid repository)",
    )
    .ok()
});

const T3_PROJECT_FILE_MAX_BYTES: u64 = 1024 * 1024;
const LAUNCH_NOTICE_WAIT_MS: u64 = 24 * 60 * 60 * 1_000;

struct LaunchNotice {
    caller_id: String,
    thread_id: String,
    project_id: String,
    run_id: String,
    link: Option<String>,
    environment_id: Option<String>,
}

/// `runOutcome`: a run whose awaited lost work was cancelled by a restart reads as interrupted.
fn launch_run_outcome(run: &Value) -> Option<String> {
    let status = run["status"].as_str()?;
    let interrupted = matches!(status, "completed" | "cancelled")
        && run["restartCancelledBackgroundWork"]
            .as_array()
            .is_some_and(|work| {
                work.iter().any(|work| {
                    work["awaited"].as_bool() == Some(true)
                        || !matches!(work["kind"].as_str(), Some("shell" | "monitor"))
                })
            });
    Some(if interrupted { "interrupted" } else { status }.to_owned())
}

/// `notifyWhenLaunchEnds`: one wake for the caller once the launched thread's first run and its
/// delegated work settle. Stable ids make a retried launch's notice a replay; failures are dropped.
async fn notify_when_launch_ends(ports: Ports, launched: LaunchNotice) {
    let waited = ports
        .wait_for_thread(ThreadManagementWaitInput {
            project_id: launched.project_id.clone(),
            thread_id: launched.thread_id.clone(),
            run_id: Some(launched.run_id.clone()),
            timeout_ms: LAUNCH_NOTICE_WAIT_MS,
            until_delegated_work_settled: true,
            ..ThreadManagementWaitInput::default()
        })
        .await;
    let Ok(waited) = waited else {
        return;
    };
    if waited.timed_out {
        return;
    }
    let Some(run) = waited.result_run.or(waited.run) else {
        return;
    };
    let Some(status) = launch_run_outcome(&run) else {
        return;
    };
    let caller = ports
        .get_thread_shell(&launched.caller_id)
        .await
        .ok()
        .flatten();
    let Some(caller) = caller else {
        return;
    };
    // An archived or deleted caller is not woken.
    if caller
        .get("deletedAt")
        .is_some_and(|value| !value.is_null())
        || caller
            .get("archivedAt")
            .is_some_and(|value| !value.is_null())
    {
        return;
    }
    let key = format!(
        "{}:{}:{}",
        launched.environment_id.as_deref().unwrap_or("here"),
        launched.thread_id,
        launched.run_id
    );
    let link = launched
        .link
        .as_deref()
        .unwrap_or(launched.thread_id.as_str());
    let where_suffix = launched
        .environment_id
        .as_deref()
        .map(|environment| format!(" environmentId {environment}"))
        .unwrap_or_default();
    let notification_outcome = match status.as_str() {
        "completed" => "completed",
        "failed" => "failed",
        "cancelled" | "interrupted" => "cancelled",
        _ => "unknown",
    };
    let command = json!({
        "type": "message.dispatch",
        "commandId": format!("server:launch-notice:{key}"),
        "threadId": launched.caller_id,
        "messageId": format!("message:launch-notice:{key}"),
        "text": format!(
            "The thread you launched, {link}, ended: {status}. Read it with t3_thread_read threadId {}{where_suffix}.",
            launched.thread_id
        ),
        "notification": {
            "source": { "kind": "system" },
            "outcome": notification_outcome,
            "summary": format!("Launched thread {status}"),
        },
        "attachments": [],
        "dispatchMode": { "type": "queue_after_active" },
        "createdBy": "agent",
        "creationSource": "server",
    });
    let _ = ports.dispatch(command).await;
}

fn refused(code: &'static str, message: impl Into<String>) -> Stop {
    Stop::Failed(OrchestratorMcpFailure {
        code,
        message: message.into(),
    })
}

fn invalid_request(message: impl Into<String>) -> Stop {
    refused("invalid_request", message)
}

/// A fixed-length id, so a long key fits in the scratch folder name derived from it.
fn launch_command_id(namespace: &str, key: &str) -> String {
    let pair = json!([namespace, key]);
    let pair = ortres_shared::js_json::stringify(&pair).unwrap_or_else(|_| pair.to_string());
    format!(
        "mcp:launch:{}",
        hex::encode(Sha256::digest(pair.as_bytes()))
    )
}

fn attachment(input: &McpAttachmentInput) -> Value {
    match input {
        McpAttachmentInput::Image {
            id,
            name,
            mime_type,
            size_bytes,
        } => json!({
            "type": "image", "id": id, "name": name,
            "mimeType": mime_type, "sizeBytes": size_bytes,
        }),
        McpAttachmentInput::File {
            id,
            name,
            mime_type,
            size_bytes,
            source,
        } => {
            let mut file = json!({
                "type": "file", "id": id, "name": name,
                "mimeType": mime_type, "sizeBytes": size_bytes,
            });
            if let Some(source) = source {
                file["source"] = json!({ "_tag": source._tag });
            }
            file
        }
    }
}

fn is_pending_upload(attachment: &Value) -> bool {
    serde_json::from_value(attachment.clone()).is_ok_and(|attachment| {
        ortres_orchestration::attachment_claims::attachment_is_pending_upload(&attachment)
    })
}

fn strategy_value(strategy: &WorkspaceStrategy) -> Value {
    let (mut value, branch) = match strategy {
        WorkspaceStrategy::Root { branch } => (json!({ "type": "root" }), branch),
        WorkspaceStrategy::ExistingWorktree {
            worktree_path,
            branch,
        } => (
            json!({ "type": "existing_worktree", "worktreePath": worktree_path }),
            branch,
        ),
        WorkspaceStrategy::Worktree {
            base_ref,
            branch,
            start_from_origin,
            repositories,
        } => {
            let mut value = json!({ "type": "worktree", "baseRef": base_ref });
            if let Some(start) = start_from_origin {
                value["startFromOrigin"] = json!(start);
            }
            if let Some(repositories) = repositories {
                let repositories: Vec<Value> = repositories
                    .iter()
                    .map(|path| json!({ "path": path }))
                    .collect();
                value["repositories"] = Value::Array(repositories);
            }
            (value, branch)
        }
    };
    if let Some(branch) = branch {
        value["branch"] = json!(branch);
    }
    value
}

fn worktree_check_hint(error: &WorktreeBaseError, start_from_origin: Option<bool>) -> String {
    match error {
        WorktreeBaseError::TaskFolder(_) => {
            "Pass `repositories` paths from the project's tracked Git folders.".to_owned()
        }
        WorktreeBaseError::NotRepository { .. } => {
            "Use workspaceStrategy: {type: \"root\"}, or pass the projectId of a Git repository."
                .to_owned()
        }
        WorktreeBaseError::BranchExists { .. } => {
            "Pass a branch name that does not exist yet, or omit branch to get a generated name."
                .to_owned()
        }
        WorktreeBaseError::BranchConflict { branch, .. } => {
            let sibling = branch.replace('/', "-");
            let such_as = if sibling == *branch {
                String::new()
            } else {
                format!(", such as \"{sibling}\"")
            };
            format!("Use a name that does not nest under or contain an existing branch{such_as}.")
        }
        WorktreeBaseError::BaseRef { .. } => {
            let rest = if start_from_origin == Some(true) {
                "; no remote of the project has it either."
            } else {
                ", or set startFromOrigin:true if it exists only on a remote."
            };
            format!("Pass a branch, tag, or commit that exists there{rest}")
        }
    }
}

/// Require project worktrees so launches cannot target arbitrary host directories. Returns the
/// path Git registered, so the thread stays bound to that worktree.
async fn project_worktree_path(
    ports: &Ports,
    workspace_root: &str,
    worktree_path: &str,
) -> Result<String, Stop> {
    let registered = ports.list_worktree_paths(workspace_root).await;
    let requested = worktree_path.to_owned();
    let found = tokio::task::spawn_blocking(move || {
        let real =
            |path: &str| std::fs::canonicalize(path).unwrap_or_else(|_| Path::new(path).to_owned());
        let requested = real(&requested);
        registered
            .into_iter()
            .find(|candidate| real(candidate) == requested)
    })
    .await;
    found.ok().flatten().ok_or_else(|| {
        invalid_request(
            "worktreePath must be one of the project's git worktrees. t3_worktree_list shows them.",
        )
    })
}

/// The composer falls back to the project's t3.json when no setting picks the mode.
async fn project_file_thread_env_mode(workspace_root: &str) -> Value {
    let path = format!("{workspace_root}/t3.json");
    let contents = tokio::task::spawn_blocking(move || {
        use std::io::Read as _;
        let mut raw = String::new();
        // The repository chooses what this file is, so only a regular file of a sane size is read.
        let file = crate::assets::media_file::open_regular_file(&path).ok()?;
        file.take(T3_PROJECT_FILE_MAX_BYTES + 1)
            .read_to_string(&mut raw)
            .ok()?;
        (raw.len() as u64 <= T3_PROJECT_FILE_MAX_BYTES).then_some(raw)
    })
    .await;
    let file = contents.ok().flatten();
    let file = file.and_then(|contents| parse_t3_project_file(&contents));
    let key = ProjectFileBackedSettingKey::DefaultThreadEnvMode;
    resolve_project_file_backed_setting(key, &Value::Null, file.as_ref()).0
}

/// Branches from the checkout's current branch, as the composer does; a checkout with no commit or
/// a detached HEAD stays shared.
async fn default_worktree_strategy(
    ports: &Ports,
    workspace_root: &str,
) -> Result<Option<WorkspaceStrategy>, Stop> {
    let unreadable = || {
        refused(
            "orchestration_error",
            "Could not read the project's current branch for the new worktree. No thread was created. Retry, or pass workspaceStrategy.",
        )
    };
    let git = |args: &[&str]| {
        let args = args.iter().map(|arg| (*arg).to_owned()).collect();
        let mut run = GitRun::new("mcp.defaultWorktreeStrategy", workspace_root, args);
        run.allow_non_zero_exit = true;
        run.timeout = Some(std::time::Duration::from_secs(5));
        run
    };
    // Not peeled: a branch whose tip object is missing still resolves, so only an unborn HEAD exits 1.
    let commit = ports
        .execute_git(git(&["rev-parse", "--verify", "--quiet", "HEAD"]))
        .await
        .ok_or_else(unreadable)?;
    // Only Git saying "no commit yet" (exit 1) or "not a repository" keeps the launch shared.
    if commit.exit_code == Some(1)
        || NON_REPOSITORY_FATAL
            .as_ref()
            .is_some_and(|fatal| fatal.is_match(&commit.stderr))
    {
        return Ok(None);
    }
    if commit.exit_code != Some(0) {
        return Err(unreadable());
    }
    // symbolic-ref skips the index, so a held index lock cannot drop the launch into the shared checkout.
    let head = ports
        .execute_git(git(&["symbolic-ref", "--quiet", "--short", "HEAD"]))
        .await
        .ok_or_else(unreadable)?;
    match head.exit_code {
        Some(1) => Ok(None),
        Some(0) if !js_trim(&head.stdout).is_empty() => Ok(Some(WorkspaceStrategy::Worktree {
            base_ref: js_trim(&head.stdout).to_owned(),
            branch: None,
            start_from_origin: None,
            repositories: None,
        })),
        _ => Err(unreadable()),
    }
}

/// The settings a set key of `record` holds.
fn set<'a>(record: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    record.get(key).filter(|value| !value.is_null())
}

fn runtime_mode_of(value: &str) -> Option<RuntimeMode> {
    [
        RuntimeMode::ApprovalRequired,
        RuntimeMode::AutoAcceptEdits,
        RuntimeMode::Auto,
        RuntimeMode::FullAccess,
    ]
    .into_iter()
    .find(|mode| mode.as_str() == value)
}

fn agent_profile_launch_problem(
    profiles: &[(&str, &str, bool)],
    unusable_ids: &[&str],
    id: &str,
) -> Option<String> {
    match profiles.iter().find(|profile| profile.0 == id) {
        None if unusable_ids.contains(&id) => Some(format!(
            "The agent profile \"{id}\" is unusable. Fix or delete its file, then retry."
        )),
        None => Some(format!(
            "No agent profile \"{id}\" exists. Call t3_agent_profiles to list the available profiles."
        )),
        Some((_, name, true)) => Some(format!(
            "The agent profile \"{name}\" is archived, so it cannot start a thread. Restore it or pick another profile."
        )),
        Some(_) => None,
    }
}

async fn check_agent_profile(ports: &Ports, id: &str) -> Result<(), Stop> {
    let snapshot = ports.agent_profiles().await.ok_or_else(unavailable)?;
    let profiles: Vec<_> = snapshot
        .profiles
        .iter()
        .map(|profile| {
            (
                profile.id.as_str(),
                profile.file.fields.name.as_str(),
                profile.file.archived_at.is_some(),
            )
        })
        .collect();
    let unusable: Vec<&str> = snapshot
        .issues
        .iter()
        .map(|issue| issue.id.as_str())
        .collect();
    agent_profile_launch_problem(&profiles, &unusable, id)
        .map_or(Ok(()), |problem| Err(invalid_request(problem)))
}

/// `validateSelection`: the model with its options normalized. `may_hand_to_node`: nothing is
/// written yet, so Node can look for a missing model in the folder's own config.
async fn validate_selection(
    ports: &Ports,
    requested: ModelSelection,
    cwd: &str,
    may_hand_to_node: bool,
) -> Result<ModelSelection, Stop> {
    let refused = match check_selection(ports.get_providers().await, requested.clone(), cwd) {
        Err(refused) if refused.code == "model_unavailable" => refused,
        checked => return checked.map_err(Stop::from),
    };
    match ports.scan_workspace(&requested.instance_id, cwd).await {
        Some(scanned) => check_selection(scanned, requested, cwd).map_err(Stop::from),
        None if may_hand_to_node => Err(Stop::Node),
        None => Err(refused.into()),
    }
}

fn check_selection(
    providers: Vec<ServerProvider>,
    mut requested: ModelSelection,
    cwd: &str,
) -> Result<ModelSelection, OrchestratorMcpFailure> {
    let providers = with_workspace_models(providers, Some(cwd));
    let provider = providers
        .iter()
        .find(|provider| provider["instanceId"].as_str() == Some(requested.instance_id.as_str()));
    let Some(provider) = provider else {
        return Ok(requested);
    };
    let checked = require_advertised_model(provider, &requested.model).and_then(|()| {
        validate_model_options(provider, &requested.model, requested.options.as_deref())
    });
    match checked {
        Ok(Some(options)) => {
            requested.options = Some(options);
            Ok(requested)
        }
        Ok(None) => Ok(requested),
        Err(OrchestratorMcpError::Failure(failure)) => Err(failure),
        Err(error) => {
            tracing::error!(?error, "a provider's model options cannot be read");
            Err(unavailable())
        }
    }
}

fn launch_failure(error: &ThreadMessageIntakeError) -> Stop {
    let ceiling = |cause: &(dyn std::error::Error + 'static)| {
        let orchestrator = cause
            .downcast_ref::<OrchestratorError>()
            .map(|error| error.tag());
        let managed = cause
            .downcast_ref::<ThreadManagementFailure>()
            .map(ThreadManagementFailure::tag);
        orchestrator.or(managed) == Some("OrchestratorRuntimeModeAboveCeilingError")
    };
    match error {
        ThreadMessageIntakeError::Claim(error) => refused("orchestration_error", error.to_string()),
        ThreadMessageIntakeError::Launch(ThreadLaunchFailure::ProviderInstanceDisabled(cause)) => {
            invalid_request(cause.to_string())
        }
        // The administrator's ceiling refuses the mode; say so rather than "unavailable".
        ThreadMessageIntakeError::Launch(ThreadLaunchFailure::Launch { cause, .. })
            if ceiling(cause.as_ref()) =>
        {
            invalid_request(cause.to_string())
        }
        _ => {
            tracing::warn!(tag = error.tag(), %error, "t3_thread_launch failed");
            unavailable().into()
        }
    }
}

pub(super) async fn thread_launch(
    ports: &Ports,
    scope: &McpInvocationScope,
    arguments: &Value,
) -> Answer {
    let input: ThreadLaunchParams = thread_launch_params(arguments).map_err(|_| Stop::Node)?;
    let access = Access::StartsThreads {
        requested: RequestedModes {
            runtime_mode: input.runtime_mode,
            interaction_mode: input.interaction_mode,
        },
        // The launched thread carries the caller's link, if it has one.
        linked: LinkedStart::Stamped,
    };
    let environment = input.environment_id.as_deref();
    let access = checked(ports, scope, environment, access).await?;
    let started = access.started().cloned().ok_or_else(unavailable)?;
    let context = read_caller(scope, ports.as_ref()).await?;
    let caller = context.shell.as_ref();
    let caller_id = caller
        .and_then(|shell| shell.get("id"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    // A retry with the same key replays the first launch: the ids derive from the caller and the
    // key, and the launch service replays a command it already accepted.
    let command_id = match &input.client_request_id {
        None => new_command_id(),
        Some(key) => launch_command_id(&scope.request_namespace, key),
    };
    let thread_id = command_id.clone();
    let message_id = command_id.clone();
    let attachments: Vec<Value> = input.attachments.iter().flatten().map(attachment).collect();
    let message = input.message.as_deref();
    if input.generate_title == Some(true)
        && message.is_none_or(|text| js_trim(text).is_empty())
        && attachments.is_empty()
    {
        return Err(invalid_request(
            "Title generation requires a message or attachments. No thread was created.",
        ));
    }
    let output_schema = input.output_schema.clone().map(Value::Object);
    if let Some(schema) = &output_schema {
        let asked = json!({ "text": message.unwrap_or_default(), "attachments": attachments });
        let problem =
            output_request_problem(schema, &asked, |schema| JsonOutputSchemas.compile(schema));
        if problem.is_some() || message.is_none_or(str::is_empty) {
            return Err(invalid_request(problem.unwrap_or_else(|| {
                "outputSchema needs a message that asks for the result.".to_owned()
            })));
        }
    }
    if !attachments.iter().all(is_pending_upload) {
        return Err(invalid_request(
            "A new thread accepts only pending attachment uploads.",
        ));
    }
    let scratch = input.scratch == Some(true);
    if scratch && (input.project_id.is_some() || input.workspace_strategy.is_some()) {
        return Err(invalid_request(
            "scratch:true picks its own project and folder; omit projectId and workspaceStrategy.",
        ));
    }
    // A retry of an accepted launch replays it: it keeps the model it started with and skips the
    // checks only a new launch needs, which the project may no longer pass, such as a base branch
    // deleted since.
    let launched = match input.client_request_id {
        None => None,
        Some(_) => ports
            .get_thread_shell(&thread_id)
            .await
            .map_err(|_| unavailable())?,
    };
    let launched = launched.filter(|shell| shell.get("deletedAt").is_none_or(Value::is_null));
    let launched_model = launched
        .as_ref()
        .map(|shell| shell["modelSelection"].clone());
    let replaying = launched_model.is_some();

    let project_id = if scratch {
        let held = Arc::clone(ports);
        let ensured = to_the_end(async move { held.ensure_scratch_project().await }).await?;
        ensured.map_err(|message| refused("orchestration_error", message))?
    } else {
        resolve_project_id(&context, input.project_id.as_deref())?
    };
    // A launch that names a profile must not silently start without one.
    if !replaying && let Some(id) = &input.agent_profile {
        check_agent_profile(ports, id).await?;
    }
    if launched
        .as_ref()
        .is_some_and(|shell| shell["projectId"].as_str() != Some(project_id.as_str()))
    {
        return Err(invalid_request(
            "A launch retry must use the original project.",
        ));
    }
    let existing = matches!(
        input.workspace_strategy,
        Some(WorkspaceStrategy::ExistingWorktree { .. })
    );
    let project: Option<Project> = if replaying && !existing {
        None
    } else {
        let found = ports.get_by_id(&project_id).await;
        let found = found.map_err(|_| unavailable())?;
        Some(found.ok_or_else(|| invalid_request("The project was not found."))?)
    };
    let workspace_strategy = match (&project, input.workspace_strategy.clone()) {
        (
            Some(project),
            Some(WorkspaceStrategy::ExistingWorktree {
                worktree_path,
                branch,
            }),
        ) => Some(WorkspaceStrategy::ExistingWorktree {
            worktree_path: project_worktree_path(ports, &project.workspace_root, &worktree_path)
                .await?,
            branch,
        }),
        (_, strategy) => strategy,
    };
    let new_project = project.as_ref().filter(|_| !replaying);
    let validated_model = match (input.model_selection, new_project) {
        (Some(requested), Some(project)) => {
            // The thread runs in this folder, whose own provider config can add models.
            let cwd = match &workspace_strategy {
                Some(WorkspaceStrategy::ExistingWorktree { worktree_path, .. }) => worktree_path,
                _ => &project.workspace_root,
            };
            Some(validate_selection(ports, requested, cwd, !scratch).await?)
        }
        (requested, _) => requested,
    };
    let project_settings: Option<ServerSettings> = match new_project {
        None => None,
        Some(project) => {
            let settings = ports.get_settings().await.ok_or_else(unavailable)?;
            let legacy = legacy_settings_fields(project);
            let resolved =
                resolve_project_settings(&settings, Some(&project_id), Some(&legacy), None);
            Some(resolved.settings)
        }
    };
    // An outside caller that names no workspace follows the new-threads-in-a-worktree default, as
    // the composer does.
    let requested = match (&workspace_strategy, caller, new_project, &project_settings) {
        (None, None, Some(project), Some(settings)) => {
            let mode = match set(settings, "defaultThreadEnvMode") {
                Some(mode) => mode.clone(),
                None => project_file_thread_env_mode(&project.workspace_root).await,
            };
            if mode == "worktree" {
                default_worktree_strategy(ports, &project.workspace_root).await?
            } else {
                None
            }
        }
        _ => workspace_strategy,
    };
    // An omitted startFromOrigin follows the new-worktree setting. Otherwise a stale local branch
    // silently becomes the base.
    let strategy = match requested {
        Some(WorkspaceStrategy::Worktree {
            base_ref,
            branch,
            start_from_origin: None,
            repositories,
        }) if project_settings.is_some() => Some(WorkspaceStrategy::Worktree {
            base_ref,
            branch,
            start_from_origin: project_settings
                .as_ref()
                .and_then(|settings| settings.get("newWorktreesStartFromOrigin"))
                .and_then(Value::as_bool),
            repositories,
        }),
        requested => requested,
    };
    let strategy_json = strategy
        .as_ref()
        .map_or_else(|| json!({ "type": "root" }), strategy_value);
    // Reject unresolved base refs and blocked branch names before accepting a launch; worktree
    // provisioning happens later.
    if !replaying
        && let Some(WorkspaceStrategy::Worktree {
            start_from_origin, ..
        }) = &strategy
    {
        let workspace_strategy: ThreadLaunchWorkspaceStrategy =
            serde_json::from_value(strategy_json.clone()).map_err(|error| {
                tracing::error!(%error, "a workspace strategy cannot be read back");
                unavailable()
            })?;
        let check = CheckWorktreeBaseInput {
            project_id: project_id.clone(),
            workspace_strategy,
            command_id: None,
        };
        if let Err(error) = ports.check_worktree_base(&check).await {
            let hint = worktree_check_hint(&error, *start_from_origin);
            return Err(invalid_request(format!(
                "{error} No thread was created. {hint}"
            )));
        }
    }
    // A caller outside a thread has nothing to inherit, so it starts with the project's effective
    // defaults, as the composer does. Its mode stays within the ceiling it was approved with.
    let project_defaults = project_settings.as_ref().filter(|_| caller.is_none());
    let model_selection = match &validated_model {
        Some(model) => Some(encoded(model)?),
        None => match launched_model.or_else(|| {
            caller
                .map(|shell| shell["modelSelection"].clone())
                .filter(|model| !model.is_null())
        }) {
            Some(model) => Some(model),
            None => match project_defaults {
                None => None,
                Some(defaults) => {
                    let providers = ports.get_providers().await;
                    resolve_new_thread_model_selection(NewThreadModelInput {
                        default_selection: set(defaults, "defaultModelSelection"),
                        explicit_selection: None,
                        fallback_selection: set(defaults, "fallbackModelSelection"),
                        providers: &providers,
                        now: crate::owned_tables::now_millis(),
                        settings: Some(defaults),
                        project_id: Some(&project_id),
                    })
                    .selection
                    .cloned()
                }
            },
        },
    };
    let Some(model_selection) = model_selection else {
        return Err(invalid_request(
            "Pass modelSelection: the project has no default model. orchestrator_capabilities lists providers and models.",
        ));
    };
    let mut runtime_mode = started.runtime_mode;
    if let Some(defaults) = project_defaults
        && input.runtime_mode.is_none()
    {
        let default = set(defaults, "defaultRuntimeMode")
            .and_then(Value::as_str)
            .and_then(runtime_mode_of);
        runtime_mode = resolve_runtime_mode(runtime_mode, default, None).unwrap_or(runtime_mode);
    }
    if !replaying {
        let providers = ports.get_providers().await;
        let instance_id = model_selection["instanceId"].as_str().unwrap_or_default();
        let supported: Option<Vec<RuntimeMode>> = providers
            .iter()
            .find(|provider| provider["instanceId"].as_str() == Some(instance_id))
            .and_then(|provider| provider["supportedRuntimeModes"].as_array())
            .map(|modes| {
                modes
                    .iter()
                    .filter_map(|mode| mode.as_str().and_then(runtime_mode_of))
                    .collect()
            });
        let target = TargetModes {
            instance_id,
            supported_runtime_modes: supported.as_deref(),
        };
        runtime_mode = resolve_runtime_mode(runtime_mode, input.runtime_mode, Some(target))?;
    }

    let mut launch = json!({
        "commandId": command_id,
        "threadId": thread_id,
        "projectId": project_id,
        "title": input.title,
        "modelSelection": model_selection,
        "runtimeMode": runtime_mode.as_str(),
        "interactionMode": started.interaction_mode.as_str(),
        "workspaceStrategy": strategy_json,
        "createdBy": "agent",
        "creationSource": "mcp",
    });
    if let Some(generate) = input.generate_title {
        launch["generateTitle"] = json!(generate);
    }
    if input.generate_title != Some(true) {
        launch["titleRenamed"] = json!(true);
    }
    if let Some(profile) = &input.agent_profile {
        launch["agentProfileId"] = json!(profile);
    }
    if message.is_some() || !attachments.is_empty() {
        let mut initial = json!({
            "messageId": message_id,
            "text": message.unwrap_or_default(),
            "attachments": attachments,
        });
        if let Some(sender) = caller.and_then(|shell| shell["id"].as_str()) {
            initial["senderThreadId"] = json!(sender);
        }
        if let Some(schema) = output_schema {
            initial["outputSchema"] = schema;
        }
        launch["initialMessage"] = initial;
    }
    if let Some(from) = &input.delegated_from {
        // Kept only alongside linkOrigin: thread.create drops it otherwise.
        launch["delegatedFrom"] = json!({
            "environmentId": from.environment_id,
            "threadId": from.thread_id,
            "title": from.title,
        });
    }
    if let Some(origin) = &started.link_origin {
        launch["linkOrigin"] = encoded(origin)?;
        // A link's word for it, like `delegatedFrom`: nothing else may name a run.
        if let Some(run) = &input.workflow_run {
            launch["workflowRun"] = json!({
                "environmentId": run.environment_id,
                "runId": run.run_id,
                "workflow": run.workflow,
                "step": run.step,
            });
        }
    }

    // In a task of its own: a launch claims the uploads and stores the thread in several steps.
    let held = Arc::clone(ports);
    let result = to_the_end(async move { held.launch_thread(launch).await });
    let result = result.await?.map_err(|error| launch_failure(&error))?;
    let thread = &result.projection["thread"];
    let run = result.projection["runs"].as_array().and_then(|runs| {
        runs.iter()
            .find(|run| run["userMessageId"].as_str() == Some(message_id.as_str()))
    });
    let mut answer = Map::new();
    answer.insert("threadId".to_owned(), thread["id"].clone());
    let link = match thread_link_for(
        &scope.environment_id,
        scope.client.as_ref(),
        thread["id"].as_str().unwrap_or_default(),
        thread["title"].as_str(),
    ) {
        Ok(link) => {
            answer.insert("link".to_owned(), Value::String(link.clone()));
            Some(link)
        }
        Err(error) => {
            tracing::warn!(%error, "a launched thread has no link");
            None
        }
    };
    let launched_thread_id = thread["id"].as_str().unwrap_or_default().to_owned();
    let launched_project_id = thread["projectId"].as_str().unwrap_or_default().to_owned();
    let launched_run_id = run.and_then(|run| run["id"].as_str()).map(str::to_owned);
    answer.insert("projectId".to_owned(), thread["projectId"].clone());
    answer.insert(
        "modelSelection".to_owned(),
        thread["modelSelection"].clone(),
    );
    let of_run = |key: &str| run.map_or(Value::Null, |run| run[key].clone());
    answer.insert("runId".to_owned(), of_run("id"));
    answer.insert("status".to_owned(), of_run("status"));
    if input.notify_on_completion == Some(true)
        && let Some(caller_id) = caller_id
        && let Some(run_id) = launched_run_id
    {
        let notice = LaunchNotice {
            caller_id,
            thread_id: launched_thread_id,
            project_id: launched_project_id,
            run_id,
            link,
            environment_id: input.environment_id.clone(),
        };
        let held = Arc::clone(ports);
        tokio::spawn(async move {
            notify_when_launch_ends(held, notice).await;
        });
    }
    Ok(Value::Object(answer))
}

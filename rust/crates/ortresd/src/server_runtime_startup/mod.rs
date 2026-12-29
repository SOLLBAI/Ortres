//! `apps/server/src/serverRuntimeStartup.ts`: what starts after the server is built, what is held
//! back until it is ready, and what stops with it. Node still starts the server: only the project of
//! the working folder is made with this.
#![allow(dead_code)]

use std::error::Error;
use std::fmt;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use futures::future::BoxFuture;
use futures::{FutureExt, StreamExt};
use indexmap::IndexSet;
use ortres_orchestration::dispatch_mode_limit::{ProviderInteractionMode, RuntimeMode};
use ortres_orchestration::legacy_legacy_v1_thread_importer::LegacyV1ImportSummary;
use ortres_orchestration::provider_runtime_recovery_service::ProviderRuntimeReconciliationSummary;
use ortres_orchestration::thread_launch_service::{
    ThreadLaunchFailure, ThreadLaunchInput, ThreadLaunchWorkspaceStrategy,
};
use ortres_shared::agent_awareness::is_listed_thread_lineage;
use ortres_shared::project_settings::{
    LegacyProjectSettingsFields, ThreadEnvMode, resolve_project_settings,
};
use ortres_shared::server_settings::{DEFAULT_MODEL, ModelSelection, ServerSettings};
use ortres_store::active_shell_index::ShellIndexEntry;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use crate::project::project_service::{
    Project, ProjectBootstrapInput, ProjectBootstrapResult, ProjectServiceError,
};

mod resolve_startup_browser_target;
#[cfg(test)]
mod tests;

#[allow(unused_imports)]
pub use resolve_startup_browser_target::{
    ServerRuntimeStartup, StartupOptions, layer_with_options, start_effect_worker_with_relay,
};

/// What one of the parts that startup calls failed with.
pub type StartupCause = Box<dyn Error + Send + Sync>;

/// `ServerConfig.RuntimeMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerRuntimeMode {
    Web,
    Desktop,
}

impl ServerRuntimeMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Web => "web",
            Self::Desktop => "desktop",
        }
    }
}

/// The fields of `ServerConfig` that startup reads.
#[derive(Debug, Clone)]
pub struct StartupConfig {
    pub mode: ServerRuntimeMode,
    pub host: Option<String>,
    pub port: u16,
    pub cwd: String,
    pub base_dir: String,
    pub dev_url: Option<String>,
    pub no_browser: bool,
    /// `startupPresentation === "headless"`.
    pub headless: bool,
    pub auto_bootstrap_project_from_cwd: bool,
}

/// What the project and the thread of the working folder are made with.
pub trait AutoBootstrapInputs: Send + Sync {
    /// `serverSettings.getSettings`.
    fn get_settings(&self) -> BoxFuture<'_, Result<ServerSettings, StartupCause>>;
    /// `ProjectService.bootstrap`.
    fn bootstrap(
        &self,
        input: ProjectBootstrapInput,
    ) -> BoxFuture<'_, Result<ProjectBootstrapResult, ProjectServiceError>>;
    /// `ThreadManagementService.listActiveShellIndex`.
    fn list_active_shell_index(&self) -> BoxFuture<'_, Result<Vec<ShellIndexEntry>, StartupCause>>;
    /// `ThreadLaunchService.launch`, answering the thread id.
    fn launch(
        &self,
        input: ThreadLaunchInput,
    ) -> BoxFuture<'_, Result<String, ThreadLaunchFailure>>;
}

/// Everything startup starts or asks, each named after the TypeScript method it stands for.
pub trait StartupInputs: AutoBootstrapInputs {
    /// `keybindings.start`.
    fn start_keybindings(&self) -> BoxFuture<'_, Result<(), StartupCause>>;
    /// `serverSettings.start`.
    fn start_server_settings(&self) -> BoxFuture<'_, Result<(), StartupCause>>;
    /// `serverEnvironment.getDescriptor`.
    fn get_descriptor(&self) -> BoxFuture<'_, Value>;
    /// `lifecycleEvents.publish`.
    fn publish_lifecycle_event(&self, event: Value);
    /// `legacyV1ThreadImporter.pendingThreadCount`.
    fn pending_thread_count(&self) -> BoxFuture<'_, Result<i64, StartupCause>>;
    /// `legacyV1ThreadImporter.reconcileShells`.
    fn reconcile_shells(&self) -> BoxFuture<'_, Result<LegacyV1ImportSummary, StartupCause>>;
    /// `legacyV1ThreadImporter.importPendingTranscripts`.
    fn import_pending_transcripts(&self) -> BoxFuture<'_, LegacyV1ImportSummary>;
    /// `providerRuntimeRecovery.recover`.
    fn recover(&self) -> BoxFuture<'_, Result<ProviderRuntimeReconciliationSummary, StartupCause>>;
    /// `providerRuntimeRecovery.prepareForShutdown`.
    fn prepare_for_shutdown(&self) -> BoxFuture<'_, Result<(), StartupCause>>;
    /// `providerRuntimeRecovery.reconcile("shutdown")`.
    fn reconcile_on_shutdown(
        &self,
    ) -> BoxFuture<'_, Result<ProviderRuntimeReconciliationSummary, StartupCause>>;
    /// `providerSessions.shutdown`.
    fn shutdown_provider_sessions(&self) -> BoxFuture<'_, Result<(), StartupCause>>;
    /// `orchestrator.recoverDelegatedTasks`.
    fn recover_delegated_tasks(&self) -> BoxFuture<'_, Result<(), StartupCause>>;
    /// `EffectWorker.runDaemonFromEnvironment`. Dropping the future interrupts the worker.
    fn run_effect_worker(&self) -> BoxFuture<'static, ()>;
    /// `agentAwarenessRelay.start`.
    fn start_relay(&self) -> BoxFuture<'_, Result<(), StartupCause>>;
    /// `ProjectStoreV2.listShells`.
    fn list_shells(&self) -> BoxFuture<'_, Result<Vec<Value>, StartupCause>>;
    /// `GitVcsDriver.statusDetails` with `AwaitStatusFetch`: it waits for the fetch.
    fn status_details<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, Result<Value, StartupCause>>;
    /// `GitVcsDriver.pullCurrentBranch`.
    fn pull_current_branch<'a>(
        &'a self,
        cwd: &'a str,
    ) -> BoxFuture<'a, Result<Value, StartupCause>>;
    /// `formatHeadlessServeOutput(issueHeadlessServeAccessInfo())`.
    fn headless_serve_output(&self) -> BoxFuture<'_, Result<String, StartupCause>>;
    /// `serverAuth.issueStartupPairingUrl`.
    fn issue_startup_pairing_url<'a>(
        &'a self,
        base_url: &'a str,
    ) -> BoxFuture<'a, Result<String, StartupCause>>;
    /// `externalLauncher.launchBrowser`. The target carries the pairing token.
    fn launch_browser<'a>(&'a self, target: &'a str) -> BoxFuture<'a, Result<(), StartupCause>>;
    /// `Console.log`: stdout only, never the log.
    fn console_log(&self, line: &str);
    /// `launcher.prepareTrial`, answering the encoded update outcome.
    fn prepare_trial<'a>(
        &'a self,
        base_dir: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, StartupCause>>;
    /// `DateTime.now`, in epoch milliseconds.
    fn date_time_now(&self) -> i64;
}

/// `ServerRuntimeStartupError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerRuntimeStartupError {
    pub mode: ServerRuntimeMode,
    pub host: Option<String>,
    pub port: u16,
    pub cause: String,
}

impl ServerRuntimeStartupError {
    fn new(config: &StartupConfig, cause: impl Into<String>) -> Self {
        Self {
            mode: config.mode,
            host: config.host.clone(),
            port: config.port,
            cause: cause.into(),
        }
    }
}

impl fmt::Display for ServerRuntimeStartupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Server runtime startup failed before command readiness.")
    }
}

impl Error for ServerRuntimeStartupError {}

/// A task that is interrupted when its owner lets go of it.
pub struct ScopedTask(JoinHandle<()>);

impl ScopedTask {
    fn spawn(task: impl Future<Output = ()> + Send + 'static) -> Self {
        Self(tokio::spawn(task))
    }

    /// `forkParkedFiber`. The receiver answers once the task is parked; the owner holds the task
    /// before it waits, so that no drop can detach it.
    fn parked(
        activation: crate::server_activation::ServerActivation,
        effect: impl Future<Output = ()> + Send + 'static,
    ) -> (Self, oneshot::Receiver<()>) {
        let (parked, parked_receiver) = oneshot::channel();
        let task = Self::spawn(async move {
            let _ = parked.send(());
            if let Some(activation) = activation {
                activation().await;
            }
            effect.await;
        });
        (task, parked_receiver)
    }

    /// `Fiber.interrupt`: returns once the task is gone.
    async fn interrupt(mut self) {
        self.0.abort();
        let _ = (&mut self.0).await;
    }
}

impl Drop for ScopedTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// `CommandReadinessState`.
#[derive(Debug, Clone)]
enum CommandReadinessState {
    Pending,
    Ready,
    Failed(ServerRuntimeStartupError),
}

type CommandReady = Option<Result<(), ServerRuntimeStartupError>>;

/// `QueuedCommand.run`.
type QueuedCommand = BoxFuture<'static, ()>;

/// `CommandGate`.
pub struct CommandGate {
    command_ready: watch::Sender<CommandReady>,
    command_readiness_state: Mutex<CommandReadinessState>,
    command_queue: mpsc::UnboundedSender<QueuedCommand>,
    command_worker: ScopedTask,
    /// What a queued command answers when the gate is closed under it.
    closed: ServerRuntimeStartupError,
}

async fn await_ready(
    mut ready: watch::Receiver<CommandReady>,
    closed: ServerRuntimeStartupError,
) -> Result<(), ServerRuntimeStartupError> {
    match ready.wait_for(Option::is_some).await {
        Ok(outcome) => outcome.clone().unwrap_or(Err(closed)),
        Err(_) => Err(closed),
    }
}

/// `makeCommandGate`.
pub fn make_command_gate(closed: ServerRuntimeStartupError) -> CommandGate {
    let (command_queue, mut queued) = mpsc::unbounded_channel::<QueuedCommand>();
    CommandGate {
        command_ready: watch::Sender::new(None),
        command_readiness_state: Mutex::new(CommandReadinessState::Pending),
        command_queue,
        command_worker: ScopedTask::spawn(async move {
            while let Some(command) = queued.recv().await {
                command.await;
            }
        }),
        closed,
    }
}

impl CommandGate {
    pub async fn await_command_ready(&self) -> Result<(), ServerRuntimeStartupError> {
        await_ready(self.command_ready.subscribe(), self.closed.clone()).await
    }

    fn set_state(
        &self,
        state: CommandReadinessState,
        outcome: Result<(), ServerRuntimeStartupError>,
    ) {
        *self
            .command_readiness_state
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = state;
        // A `Deferred` is completed once.
        self.command_ready.send_if_modified(|ready| {
            let first = ready.is_none();
            if first {
                *ready = Some(outcome);
            }
            first
        });
    }

    pub fn signal_command_ready(&self) {
        self.set_state(CommandReadinessState::Ready, Ok(()));
    }

    pub fn fail_command_ready(&self, error: ServerRuntimeStartupError) {
        self.set_state(CommandReadinessState::Failed(error.clone()), Err(error));
    }

    /// Interrupts the command worker, as closing its scope does.
    fn close(&self) {
        self.command_worker.0.abort();
    }

    /// Runs `effect` now when ready. Before that, the queue owns it: it runs in order once ready,
    /// even if the caller has gone.
    pub async fn enqueue_command<A, E>(
        &self,
        effect: impl Future<Output = Result<A, E>> + Send + 'static,
    ) -> Result<A, E>
    where
        A: Send + 'static,
        E: From<ServerRuntimeStartupError> + Send + 'static,
    {
        let readiness_state = self
            .command_readiness_state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        match readiness_state {
            CommandReadinessState::Ready => return effect.await,
            CommandReadinessState::Failed(error) => return Err(error.into()),
            CommandReadinessState::Pending => {}
        }
        let (settle, result) = oneshot::channel();
        let ready = await_ready(self.command_ready.subscribe(), self.closed.clone());
        let _ = self.command_queue.send(Box::pin(async move {
            let exit = AssertUnwindSafe(async move {
                ready.await?;
                effect.await
            })
            .catch_unwind()
            .await;
            let _ = settle.send(exit);
        }));
        match result.await {
            Ok(Ok(result)) => result,
            Ok(Err(defect)) => std::panic::resume_unwind(defect),
            Err(_) => Err(self.closed.clone().into()),
        }
    }
}

/// `getAutoBootstrapThreadModelSelection`.
fn get_auto_bootstrap_thread_model_selection() -> ModelSelection {
    ModelSelection {
        instance_id: "codex".to_owned(),
        model: DEFAULT_MODEL.to_owned(),
        options: None,
    }
}

/// `AutoBootstrapWelcomeTargets`.
#[derive(Debug, Default)]
pub struct AutoBootstrapWelcomeTargets {
    pub bootstrap_project_id: Option<String>,
    pub bootstrap_thread_id: Option<String>,
}

/// `autoPullProjects`, over project shells (`id`, `workspaceRoot`).
pub async fn auto_pull_projects(
    inputs: &dyn StartupInputs,
    projects: &[Value],
    settings: &ServerSettings,
) {
    let workspace_roots: IndexSet<String> = projects
        .iter()
        .filter(|project| {
            resolve_project_settings(settings, project["id"].as_str(), None, None)
                .settings
                .get("defaultAutoPull")
                == Some(&Value::Bool(true))
        })
        .filter_map(|project| project["workspaceRoot"].as_str().map(str::to_owned))
        .collect();

    futures::stream::iter(workspace_roots)
        .for_each_concurrent(4, |cwd| async move {
            if let Err(cause) = auto_pull(inputs, &cwd).await {
                tracing::warn!(cwd, %cause, "Automatic project pull failed");
            }
        })
        .await;
}

async fn auto_pull(inputs: &dyn StartupInputs, cwd: &str) -> Result<(), StartupCause> {
    // Startup checks once, so it waits for the fetch rather than reading the old references.
    let status = inputs.status_details(cwd).await?;
    let flag = |key: &str| status[key].as_bool() == Some(true);
    let count = |key: &str| status[key].as_i64().unwrap_or(0);
    let reason = if !flag("isRepo") {
        Some("not-a-repository")
    } else if !flag("isDefaultBranch") {
        Some("not-on-default-branch")
    } else if !flag("hasUpstream") {
        Some("no-upstream")
    } else if flag("hasWorkingTreeChanges") {
        Some("working-tree-changes")
    } else if count("aheadCount") > 0 {
        Some("local-commits")
    } else {
        None
    };
    if let Some(reason) = reason {
        tracing::debug!(cwd, reason, "Skipped automatic project pull");
        return Ok(());
    }
    if count("behindCount") <= 0 {
        return Ok(());
    }
    let result = inputs.pull_current_branch(cwd).await?;
    tracing::debug!(
        cwd,
        status = result["status"].as_str(),
        ref_name = result["refName"].as_str(),
        "Automatic project pull completed"
    );
    Ok(())
}

/// `resolveWelcomeBase`: the folder and its name.
fn resolve_welcome_base(config: &StartupConfig) -> (String, String) {
    let project_name = config
        .cwd
        .split(['/', '\\'])
        .rfind(|segment| !segment.is_empty())
        .unwrap_or("project");
    (config.cwd.clone(), project_name.to_owned())
}

fn legacy_project_settings_fields(project: &Project) -> LegacyProjectSettingsFields {
    LegacyProjectSettingsFields {
        default_model_selection: project
            .default_model_selection
            .clone()
            .and_then(|selection| serde_json::from_value(selection).ok()),
        default_thread_env_mode: match project.default_thread_env_mode.as_deref() {
            Some("local") => Some(ThreadEnvMode::Local),
            Some("worktree") => Some(ThreadEnvMode::Worktree),
            _ => None,
        },
    }
}

/// `resolveAutoBootstrapWelcomeTargets`.
pub async fn resolve_auto_bootstrap_welcome_targets(
    cwd: &str,
    inputs: &(impl AutoBootstrapInputs + ?Sized),
) -> Result<AutoBootstrapWelcomeTargets, StartupCause> {
    let random_uuid = || uuid::Uuid::new_v4().to_string();
    let thread_model_selection = get_auto_bootstrap_thread_model_selection();
    let title = Path::new(cwd)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "project".to_owned());
    let bootstrapped = inputs
        .bootstrap(ProjectBootstrapInput {
            command_id: random_uuid(),
            project_id: random_uuid(),
            title,
            workspace_root: cwd.to_owned(),
            create_workspace_root_if_missing: None,
            scripts: None,
            tracked_folders: None,
        })
        .await;
    let project = match bootstrapped {
        Ok(bootstrapped) => bootstrapped.project,
        // A folder the project rules refuse must not stop the server from starting there.
        Err(ProjectServiceError::Invalid(error)) => {
            tracing::warn!(detail = error.detail, "Skipped bootstrap project");
            return Ok(AutoBootstrapWelcomeTargets::default());
        }
        Err(error) => return Err(error.message().into()),
    };
    let existing_thread = inputs
        .list_active_shell_index()
        .await?
        .into_iter()
        .find(|thread| {
            thread.project_id == project.id
                && is_listed_thread_lineage(Some(&json!({
                    "relationshipToParent": thread.lineage.relationship_to_parent,
                    "sideChat": thread.lineage.side_chat,
                    "workflowStep": thread.lineage.workflow_step,
                })))
        });
    let bootstrap_thread_id = match existing_thread {
        Some(thread) => Some(thread.id),
        None => {
            let settings = inputs.get_settings().await?;
            let settings = resolve_project_settings(
                &settings,
                Some(&project.id),
                Some(&legacy_project_settings_fields(&project)),
                None,
            )
            .settings;
            let model_selection = match settings.get("defaultModelSelection") {
                Some(selection) if !selection.is_null() => selection.clone(),
                _ => serde_json::to_value(thread_model_selection)?,
            };
            let runtime_mode = match settings.get("defaultRuntimeMode").and_then(Value::as_str) {
                Some("approval-required") => RuntimeMode::ApprovalRequired,
                Some("auto-accept-edits") => RuntimeMode::AutoAcceptEdits,
                Some("auto") => RuntimeMode::Auto,
                _ => RuntimeMode::FullAccess,
            };
            let launched = inputs
                .launch(ThreadLaunchInput {
                    command_id: random_uuid(),
                    thread_id: None,
                    reuse_existing_thread: false,
                    project_id: project.id.clone(),
                    title: "New thread".to_owned(),
                    generate_title: false,
                    title_renamed: false,
                    model_selection,
                    runtime_mode,
                    interaction_mode: ProviderInteractionMode::Default,
                    workspace_strategy: ThreadLaunchWorkspaceStrategy::Root { branch: None },
                    agent_profile_id: None,
                    initial_message: None,
                    imported_native_thread: None,
                    created_by: "system".to_owned(),
                    creation_source: "server".to_owned(),
                    link_origin: None,
                    delegated_from: None,
                    workflow_run: None,
                })
                .await;
            // The bootstrap thread is optional; its launch must not prevent opening the app.
            match launched {
                Ok(thread_id) => Some(thread_id),
                Err(ThreadLaunchFailure::Management(error))
                    if error.tag() == "ThreadManagementProviderInstanceDisabledError" =>
                {
                    tracing::info!(
                        project_id = project.id,
                        %error,
                        "Skipped bootstrap thread because its provider instance is disabled"
                    );
                    None
                }
                Err(ThreadLaunchFailure::Launch(error)) => {
                    tracing::warn!(
                        project_id = project.id,
                        operation = error.operation.as_str(),
                        "Failed to launch bootstrap thread"
                    );
                    None
                }
                Err(error) => return Err(Box::new(error)),
            }
        }
    };
    Ok(AutoBootstrapWelcomeTargets {
        bootstrap_project_id: Some(project.id),
        bootstrap_thread_id,
    })
}

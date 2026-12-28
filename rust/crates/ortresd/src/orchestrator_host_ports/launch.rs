#![allow(dead_code)]

//! What a thread launch asks of this server (`ThreadLaunchService.ts`), over the services that
//! [`super::workspace`] builds. Its Git is in `launch_git.rs`, its task folders in
//! `launch_task_folders.rs`.

use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use futures::future::BoxFuture;
use ortres_orchestration::event_sink::write_effect::WriteCause;
use ortres_orchestration::provider_turn_start_service::ProviderTurnStartProviders;
use ortres_orchestration::thread_launch_service::{
    Answer, GenerateBranchName, LaunchCheckpointStore, LaunchClones, LaunchGit,
    LaunchManagedFolders, LaunchProject, LaunchProjects, LaunchProviders, LaunchSetupScripts,
    LaunchTaskFolders, LaunchTerminals, LaunchTextGeneration, RunSetupScript, StartedSetupScript,
};
use ortres_shared::server_settings::ServerProvider;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::watch;

use super::workspace::terminals;
use crate::checkpoint_service::CheckpointStore as _;
use crate::git_command_error::message_of;
use crate::node_calls::NodeCalls;
use crate::orchestrator_runtime::node_instances::NodeInstances;
use crate::project::git_clone_progress::parse_git_clone_progress_line;
use crate::project::managed_project_folders::{FolderForThreadInput, ManagedProjectFolders};
use crate::project::project_clone_host::ProjectClones;
use crate::project::project_clone_tracker::refuse_unfinished_clone;
use crate::project::project_service::ProjectService;
use crate::project::project_setup_script_runner::{
    ObserveCompletion, ProjectSetupScriptProject, ProjectSetupScriptRunner,
    ProjectSetupScriptRunnerInput, ProjectSetupScriptRunnerResult, ProjectSetupScriptTrigger,
};
use crate::terminal_session::TerminalError;
use crate::vcs_checkpoint_store::VcsCheckpointStore;

const BRANCH_NAME: &str = "orchestrationBranchName";
/// The launch stops waiting long before.
const BRANCH_NAME_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// The fields of `ThreadLaunchServices` of the same names. `provider_registry` is
/// [`LaunchedProviders`], and `is_git_clone_progress_line` the function below.
pub struct LaunchPorts {
    pub projects: Arc<dyn LaunchProjects>,
    pub clones: Arc<dyn LaunchClones>,
    pub terminals: Arc<dyn LaunchTerminals>,
    pub git: Arc<dyn LaunchGit>,
    pub checkpoint_store: Arc<dyn LaunchCheckpointStore>,
    pub setup_scripts: Arc<dyn LaunchSetupScripts>,
    pub text_generation: Arc<dyn LaunchTextGeneration>,
    pub managed_folders: Arc<dyn LaunchManagedFolders>,
    pub task_folders: Arc<dyn LaunchTaskFolders>,
}

pub fn is_git_clone_progress_line(line: &str) -> bool {
    parse_git_clone_progress_line(line).is_some()
}

/// An error of Git or of its manager as JSON.
pub(super) fn cause_of(error: Value) -> WriteCause {
    let message = error["message"].as_str().map(str::to_owned);
    message.unwrap_or_else(|| message_of(&error)).into()
}

/// The creations that may still run after their caller left, each with what it claimed.
#[derive(Default)]
pub(super) struct Creations(Mutex<Vec<Creation>>);

struct Creation {
    claimed: Arc<OnceLock<String>>,
    ended: watch::Receiver<()>,
}

impl Creations {
    /// The creation is over once the sender is dropped.
    pub(super) fn begin(&self, claimed: Arc<OnceLock<String>>) -> watch::Sender<()> {
        let (running, ended) = watch::channel(());
        let mut creations = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        creations.retain(|creation| creation.ended.has_changed().is_ok());
        creations.push(Creation { claimed, ended });
        running
    }

    /// Waits until nothing creates `path` any more.
    pub(super) async fn ended(&self, path: &str) {
        let running: Vec<_> = {
            let creations = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            (creations.iter())
                .filter(|creation| creation.claimed.get().is_some_and(|it| it == path))
                .map(|creation| creation.ended.clone())
                .collect()
        };
        for mut ended in running {
            while ended.changed().await.is_ok() {}
        }
    }
}

pub struct LaunchedProjects(pub Arc<ProjectService>);

impl LaunchProjects for LaunchedProjects {
    fn get_by_id<'a>(&'a self, project_id: &'a str) -> Answer<'a, Option<LaunchProject>> {
        Box::pin(async move {
            let project = self.0.get_by_id(project_id, false).await?;
            Ok(project.map(|project| LaunchProject {
                id: project.id,
                title: project.title,
                workspace_root: project.workspace_root,
                scripts: project.scripts,
            }))
        })
    }
}

pub struct ClonesHere(pub &'static ProjectClones);

impl LaunchClones for ClonesHere {
    fn reject_commands_during_clone(&self, project_id: &str) -> Result<(), WriteCause> {
        let clone = (self.0.snapshot(project_id))
            .ok_or("ortresd does not know whether the repository is still being cloned.")?;
        Ok(refuse_unfinished_clone(clone.map(|clone| clone.phase))?)
    }
}

pub struct SetupTerminals;

impl LaunchTerminals for SetupTerminals {
    fn close<'a>(&'a self, thread_id: &'a str, terminal_id: &'a str) -> Answer<'a, ()> {
        Box::pin(async move {
            let failed = |error: TerminalError| WriteCause::from(format!("{error:?}"));
            let terminals = terminals().map_err(failed)?;
            let closed = terminals.close(thread_id, Some(terminal_id), true).await;
            closed.map_err(failed)
        })
    }
}

pub struct LaunchedCheckpoints(pub Arc<VcsCheckpointStore>);

impl LaunchCheckpointStore for LaunchedCheckpoints {
    fn is_git_repository<'a>(&'a self, cwd: &'a str) -> Answer<'a, bool> {
        Box::pin(async move { self.0.is_git_repository(cwd).await.map_err(cause_of) })
    }
}

pub struct LaunchedScripts(pub Arc<ProjectSetupScriptRunner>);

impl LaunchSetupScripts for LaunchedScripts {
    fn run_for_thread(&self, input: RunSetupScript) -> Answer<'_, Option<StartedSetupScript>> {
        Box::pin(async move {
            let project = input.project;
            let started = self.0.run_for_thread(ProjectSetupScriptRunnerInput {
                thread_id: input.thread_id,
                project_id: Some(project.id.clone()),
                project_cwd: Some(project.workspace_root.clone()),
                worktree_path: input.worktree_path,
                trigger: ProjectSetupScriptTrigger::Setup,
                project: Some(ProjectSetupScriptProject {
                    id: project.id,
                    workspace_root: project.workspace_root,
                    scripts: project.scripts,
                }),
                observe_completion: input
                    .on_output_line
                    .map(|on_output_line| ObserveCompletion {
                        on_output_line: Some(on_output_line),
                    }),
            });
            let ProjectSetupScriptRunnerResult::Started(started) = started.await? else {
                return Ok(None);
            };
            Ok(Some(StartedSetupScript {
                script_name: started.script_name,
                script_command: started.script_command,
                terminal_id: started.terminal_id,
                r#async: started.r#async,
                completion: started.completion.map(|completion| {
                    Box::pin(async move { completion.await.exit_code })
                        as BoxFuture<'static, Option<i64>>
                }),
            }))
        })
    }
}

pub struct LaunchedProviders(pub NodeInstances);

impl LaunchProviders for LaunchedProviders {
    fn get_providers(&self) -> BoxFuture<'_, Vec<ServerProvider>> {
        ProviderTurnStartProviders::get_providers(&self.0)
    }
}

/// Node names the branch, with one of its providers (apps/server/src/ortresd/OrtresdThreadTitles.ts).
pub struct NodeBranchNames(pub Arc<NodeCalls>);

/// Node answers with one of them.
#[derive(Deserialize)]
struct Named {
    value: Option<Branch>,
    error: Option<Refused>,
}

#[derive(Deserialize)]
struct Branch {
    branch: String,
}

#[derive(Deserialize)]
struct Refused {
    detail: String,
}

impl LaunchTextGeneration for NodeBranchNames {
    fn generate_branch_name(&self, input: GenerateBranchName) -> Answer<'_, String> {
        let request = json!({
            "naming": input.naming,
            "cwd": input.cwd,
            "message": input.message,
            "attachments": input.attachments,
            "modelSelection": input.model_selection,
            "projectId": input.project_id,
        });
        Box::pin(async move {
            let answer = self.0.call(BRANCH_NAME, request, BRANCH_NAME_TIMEOUT).await;
            let answer = answer.map_err(|_| "The server did not answer.")?;
            let named: Named = serde_json::from_value(answer)?;
            match named {
                Named {
                    error: Some(refused),
                    ..
                } => Err(refused.detail.into()),
                Named {
                    value: Some(named), ..
                } => Ok(named.branch),
                _ => Err("The server's answer cannot be read.".into()),
            }
        })
    }
}

pub struct ManagedFolders(pub ManagedProjectFolders);

impl LaunchManagedFolders for ManagedFolders {
    fn is_scratch_project<'a>(&'a self, project_id: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(self.0.is_scratch_project(project_id))
    }

    fn folder_for_thread<'a>(
        &'a self,
        project_id: &'a str,
        thread_id: &'a str,
        text: &'a str,
    ) -> Answer<'a, Option<String>> {
        let input = FolderForThreadInput {
            project_id: project_id.to_owned(),
            thread_id: thread_id.to_owned(),
            text: text.to_owned(),
        };
        Box::pin(async move {
            let folder = self.0.folder_for_thread(input).await;
            folder.map_err(|error| error.message().into())
        })
    }
}

#[cfg(test)]
#[path = "launch_tests.rs"]
mod tests;

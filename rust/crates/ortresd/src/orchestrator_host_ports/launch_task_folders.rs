#![allow(dead_code)]

//! The task folders of a thread launch, over the server's one `TaskFolderService`.

use std::sync::{Arc, OnceLock};

use ortres_orchestration::dispatch_mode_limit::{DispatchModesImpl, RuntimeMode};
use ortres_orchestration::thread_launch_service::{
    Answer, CreateTaskFolder, CreatedWorktree, LaunchTaskFolders, PlannedTaskFolder,
    ProjectCommands, ProjectCommandsNow, RemoveTaskFolder, RenameBranchInput,
};
use serde_json::Value;

use super::launch::Creations;
use crate::workspace::restore_missing_worktree::{self as restore, project_commands_for_link};
use crate::workspace::task_folders::layout_command::project_commands_for_agent;
use crate::workspace::task_folders::{self as types, TaskFolderService};

pub struct LaunchedTaskFolders {
    folders: Arc<TaskFolderService>,
    creations: Arc<Creations>,
}

struct Planned {
    folders: Arc<TaskFolderService>,
    creations: Arc<Creations>,
    plan: types::TaskFolderPlan,
}

fn answered(commands: restore::ProjectCommands) -> ProjectCommands {
    match commands {
        restore::ProjectCommands::Permitted => ProjectCommands::Permitted,
        restore::ProjectCommands::RequestNotPermitted => ProjectCommands::RequestNotPermitted,
        restore::ProjectCommands::AgentBelowFullAccess => ProjectCommands::AgentBelowFullAccess,
    }
}

fn asked(now: ProjectCommandsNow) -> types::ProjectCommandsNow {
    types::ProjectCommandsNow::Asked(Arc::new(move || {
        let commands = now();
        Box::pin(async move {
            match commands.await {
                ProjectCommands::Permitted => restore::ProjectCommands::Permitted,
                ProjectCommands::RequestNotPermitted => {
                    restore::ProjectCommands::RequestNotPermitted
                }
                ProjectCommands::AgentBelowFullAccess => {
                    restore::ProjectCommands::AgentBelowFullAccess
                }
            }
        })
    }))
}

impl LaunchedTaskFolders {
    pub fn new(folders: Arc<TaskFolderService>) -> Self {
        Self {
            folders,
            creations: Arc::default(),
        }
    }
}

impl PlannedTaskFolder for Planned {
    fn project_is_repository(&self) -> bool {
        self.plan.project_is_repository
    }

    fn create(&self, input: CreateTaskFolder) -> Answer<'_, CreatedWorktree> {
        let claimed = Arc::<OnceLock<String>>::default();
        // Held by the creation, which drops it after a rollback.
        let running = self.creations.begin(Arc::clone(&claimed));
        let progress = Arc::clone(&input.progress);
        let on_claimed: types::OnClaimed = Arc::new(move |folder, branch| {
            let _running = &running;
            let _ = claimed.set(folder.root.clone());
            progress.on_task_folder_claimed(&folder.root, &folder.project_path, &branch);
            Box::pin(async {})
        });
        let progress = Arc::clone(&input.progress);
        let on_repository: types::OnRepository = Arc::new(move |repository| {
            progress.on_repository(&repository.name, repository.done, repository.total);
            Box::pin(async {})
        });
        let creation = types::CreateTaskFolder {
            plan: self.plan.clone(),
            branch: input.branch,
            project_start: types::BranchStart {
                ref_name: input.start_ref_name,
                base_ref_name: input.start_base_ref_name,
            },
            base_branch: Some(input.base_branch),
            start_from_origin: input.start_from_origin,
            project_commands: asked(input.project_commands),
            project_progress: Some(input.progress),
            on_claimed: Some(on_claimed),
            on_repository: Some(on_repository),
        };
        Box::pin(async move {
            let created = self.folders.create(creation).await?;
            Ok(CreatedWorktree {
                path: created.task_folder.project_path,
                ref_name: created.branch,
            })
        })
    }
}

impl LaunchTaskFolders for LaunchedTaskFolders {
    fn plan<'a>(
        &'a self,
        project_id: &'a str,
        repositories: Option<&'a [String]>,
    ) -> Answer<'a, Option<Box<dyn PlannedTaskFolder>>> {
        Box::pin(async move {
            let plan = self.folders.plan(project_id, repositories).await?;
            Ok(plan.map(|plan| {
                Box::new(Planned {
                    folders: Arc::clone(&self.folders),
                    creations: Arc::clone(&self.creations),
                    plan,
                }) as Box<dyn PlannedTaskFolder>
            }))
        })
    }

    fn rename_branch(&self, input: RenameBranchInput) -> Answer<'_, String> {
        Box::pin(async move {
            let renamed = self.folders.rename_branch(types::RenameTaskFolderBranch {
                root: input.cwd,
                old_branch: input.old_branch,
                new_branch: input.new_branch,
                exact_name: input.exact_name,
            });
            Ok(renamed.await?)
        })
    }

    fn remove<'a>(&'a self, input: RemoveTaskFolder<'a>) -> Answer<'a, Vec<String>> {
        Box::pin(async move {
            self.creations.ended(input.root).await;
            let removal = types::RemoveTaskFolder {
                force: true,
                forget: true,
                project_commands: asked(input.project_commands),
                delete_branch: input.delete_branch,
                inspect: None,
            };
            let removed = self.folders.remove(input.root, removal).await?;
            Ok(removed.kept.into_iter().map(|kept| kept.path).collect())
        })
    }

    fn project_commands_for_link(&self, link_origin: Option<&Value>) -> ProjectCommands {
        answered(project_commands_for_link(link_origin))
    }

    fn project_commands_for_agent(
        &self,
        link_origin: Option<&Value>,
        modes: &DispatchModesImpl,
        max_runtime_mode: Option<RuntimeMode>,
    ) -> ProjectCommands {
        answered(project_commands_for_agent(
            link_origin,
            modes.runtime_mode,
            modes.interaction_mode,
            max_runtime_mode,
        ))
    }
}

#[cfg(test)]
#[path = "launch_task_folders_tests.rs"]
mod tests;

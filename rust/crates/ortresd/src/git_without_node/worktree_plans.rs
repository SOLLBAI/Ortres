//! `OrtresdWorktreePlans.ts`.

use std::sync::Arc;

use ortres_shared::project_settings::resolve_project_settings;
use ortres_store::project_store::find_active_project_by_workspace_root;
use ortres_store::shell_snapshot::get_thread_shell_by_value;
use serde_json::{Map, Value, json};

use super::{Answer, Server};
use crate::git_stacked_pull_request::PullRequests;
use crate::git_stacked_push::StackedGit;
use crate::source_control::server_source_control_host::git::HostGit;
use crate::workspace::task_folders::live::LiveTaskFolders;
use crate::workspace::task_folders::{ProjectFolderWorktree, TaskFolderService};
use crate::workspace_paths::path_join;

/// The settings task folders read, and no other: others hold secrets.
fn picked(settings: &Value) -> Map<String, Value> {
    ["newWorktreesStartFromOrigin", "worktreeSubmodules"]
        .into_iter()
        .filter_map(|key| Some((key.to_owned(), settings.get(key)?.clone())))
        .collect()
}

fn task_folder_settings(settings: &Value) -> Value {
    let overrides = settings["projectSettingsOverrides"].as_object();
    let overrides: Map<String, Value> = overrides
        .into_iter()
        .flatten()
        .map(|(project, overrides)| (project.clone(), Value::Object(picked(overrides))))
        .collect();
    let mut shown = picked(settings);
    for key in ["worktreesDirectory", "fastWorktreeCheckout"] {
        shown.insert(key.to_owned(), settings[key].clone());
    }
    shown.insert("projectSettingsOverrides".to_owned(), overrides.into());
    Value::Object(shown)
}

impl Server {
    fn worktrees_dir(&self) -> String {
        path_join(&self.inputs.base_dir, "worktrees")
    }

    pub(super) async fn task_folder_context(&self) -> Answer {
        let settings = self.settings().await?;
        // A managed policy keeps this server from starting.
        Ok(json!({
            "settings": task_folder_settings(&settings),
            "worktreesDir": self.worktrees_dir(),
            "home": self.inputs.home,
            "layoutCommandsOffBy": null,
            "fullAccessOff": null,
        }))
    }

    async fn task_folders(&self) -> Result<Arc<TaskFolderService>, String> {
        let git = self.repositories.git()?;
        let folders = LiveTaskFolders::open(&self.inputs.vcs, &self.inputs.tables, &git).await;
        let folders = folders
            .map_err(|_| "The task folders could not be read from the server's database.")?;
        let service = folders.for_cleanup().await;
        service.map_err(|_| "The server settings for task folders could not be read.".to_owned())
    }

    /// `projectSettingsFor`.
    async fn project_of(&self, input: &Value) -> Option<String> {
        let sql = self.inputs.tables.reader().await?;
        if let Some(id) = input["threadId"].as_str() {
            let shell = sql.read(|connection| get_thread_shell_by_value(connection, id));
            let shell = shell.await.flatten();
            if let Some(project) = shell.as_ref().and_then(|shell| shell["projectId"].as_str()) {
                return Some(project.to_owned());
            }
        }
        if let Some(project) = input["projectId"].as_str() {
            return Some(project.to_owned());
        }
        let cwd = input["cwd"].as_str()?;
        let project = sql.read(|connection| find_active_project_by_workspace_root(connection, cwd));
        Some(project.await.ok()??.project_id)
    }

    /// Null when a task folder is made for the request; the settings otherwise.
    pub(super) async fn create_worktree_plan(&self, input: &Value) -> Answer {
        let worktree = ProjectFolderWorktree::read(input).ok_or("Expected a worktree")?;
        let creates = self.task_folders().await?;
        let creates = creates.creates_for_project_folder(&worktree).await;
        if creates.map_err(|error| error.message())? {
            return Ok(Value::Null);
        }
        let settings = self.settings().await.ok();
        let whole = settings.as_ref().and_then(|settings| settings.as_object());
        let submodules = match whole {
            Some(whole) => {
                let project = self.project_of(input).await;
                let resolved = resolve_project_settings(whole, project.as_deref(), None, None);
                resolved.settings.get("worktreeSubmodules").cloned()
            }
            None => None,
        };
        let setting = |key: &str| whole.and_then(|whole| whole.get(key)).cloned();
        Ok(json!({
            "worktreesDirectory": setting("worktreesDirectory").unwrap_or_else(|| json!("")),
            "defaultWorktreesDir": self.worktrees_dir(),
            "home": self.inputs.home,
            "submodules": submodules,
            // The copy it needs on macOS is Node's.
            "fastCheckout": !cfg!(target_os = "macos")
                && setting("fastWorktreeCheckout") == Some(Value::Bool(true)),
        }))
    }

    pub(super) async fn remove_worktree_plan(&self, path: &str) -> Answer {
        let is_task_folder = self.task_folders().await?.is_task_folder_path(path).await;
        let is_task_folder = is_task_folder.map_err(|error| error.message())?;
        Ok(json!({ "taskFolder": is_task_folder }))
    }

    /// The pull requests of one checkout.
    pub(super) fn pull_requests_at(&self, cwd: &str) -> Result<PullRequests, String> {
        let hosts = self.hosts()?;
        let host = HostGit::new(self.repositories.git()?, hosts.definitions.clone());
        Ok(PullRequests {
            git: StackedGit {
                vcs: self.inputs.vcs.clone(),
                host,
                cwd: cwd.to_owned(),
            },
            providers: hosts.providers,
            definitions: hosts.definitions,
        })
    }

    /// `GitManager.shareBranchBase`: a host that does not take the base only lacks its copy.
    pub(super) async fn share_branch_base(&self, cwd: &str, branch: &str) {
        let Ok(checkout) = self.pull_requests_at(cwd) else {
            return;
        };
        let Ok(Some(base)) = checkout.git.branch_base(branch).await else {
            return;
        };
        let Ok(provider) = checkout.providers.resolve(cwd).await else {
            return;
        };
        let recorded = provider.record_branch_base(cwd.to_owned(), branch.to_owned(), base);
        if let Err(error) = recorded.await {
            tracing::warn!(
                error = error.tag(),
                "the host did not take the base of a branch"
            );
        }
    }
}

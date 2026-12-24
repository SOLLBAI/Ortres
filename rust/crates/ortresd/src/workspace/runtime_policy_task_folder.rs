//! `RuntimePolicy.test.ts` "in a task folder": the runtime policy over the real workspace folders
//! and recorded task folders. It lives here because `ortres-orchestration` cannot use `ortresd`.

#![allow(clippy::expect_used)]

use std::sync::{Arc, Mutex};

use futures::future::{BoxFuture, FutureExt};
use ortres_fs::read_file::node_realpath;
use ortres_orchestration::project_commands::ProjectTrackedFolder;
use ortres_orchestration::runtime_policy::{
    RuntimePolicyResolveInput, RuntimePolicySources, RuntimePolicyThread, from_project_store,
};
use ortres_provider::provider_adapter_input::{
    ProviderAdapterV2RuntimeWorkspace, ProviderInteractionMode, RuntimeMode,
};
use ortres_provider::provider_options::ModelSelection;
use rusqlite::{Connection, params};
use serde_json::json;

use super::workspace_folders::{
    HostFolderFileSystem, ProjectFolders, WorkspaceFolders, WorkspaceFoldersDeps,
};
use crate::task_folder::{candidates, task_folder_answer};

const PROJECT_ID: &str = "project:runtime-policy";

struct Sources {
    project_root: String,
    folders: WorkspaceFolders,
}

impl RuntimePolicySources for Sources {
    fn workspace_root(&self, _: &str) -> BoxFuture<'static, Result<Option<String>, String>> {
        std::future::ready(Ok(Some(self.project_root.clone()))).boxed()
    }

    fn supported_runtime_modes(&self, _: &str) -> BoxFuture<'static, Option<Vec<RuntimeMode>>> {
        std::future::ready(None).boxed()
    }

    fn workspace_for_thread(
        &self,
        project_id: &str,
        worktree_path: Option<&str>,
    ) -> BoxFuture<'static, Result<ProviderAdapterV2RuntimeWorkspace, String>> {
        let found = self.folders.for_thread(project_id, worktree_path);
        async move {
            found
                .await
                .map(Into::into)
                .map_err(|error| error.to_string())
        }
        .boxed()
    }
}

// RuntimePolicy.test.ts:224
#[tokio::test]
async fn reaches_the_task_folders_worktrees_never_the_checkouts_they_were_made_from() {
    let directory = tempfile::tempdir().expect("tempdir");
    let base = node_realpath(&directory.path().to_string_lossy()).expect("resolved");
    let at = |parts: &[&str]| {
        parts
            .iter()
            .fold(std::path::PathBuf::from(&base), |path, part| {
                path.join(part)
            })
            .to_string_lossy()
            .into_owned()
    };
    let project_root = at(&["project-root"]);
    let repository = at(&["tracked", "api"]);
    let task_root = at(&["worktrees", "task"]);
    let project_worktree = at(&["worktrees", "task", "project-root"]);
    let repository_worktree = at(&["worktrees", "task", "tracked", "api"]);
    for path in [
        &project_root,
        &repository,
        &project_worktree,
        &repository_worktree,
    ] {
        std::fs::create_dir_all(path).expect("directory");
    }

    let connection = Connection::open_in_memory().expect("database");
    ortres_store::migrations::run_migration_module(128, &connection).expect("task folders");
    let repositories = json!([{
        "repositoryPath": repository,
        "worktreePath": repository_worktree,
        "name": "api",
    }]);
    connection
        .execute(
            "INSERT INTO task_folders (root, real_root, project_id, project_root, anchor,
               project_path, project_is_worktree, repositories_json, created_at)
             VALUES (?1, ?1, ?2, ?3, ?4, ?5, 1, ?6, '2026-06-21T00:00:00.000Z')",
            params![
                task_root,
                PROJECT_ID,
                project_root,
                base,
                project_worktree,
                repositories.to_string(),
            ],
        )
        .expect("task folder");
    let connection = Mutex::new(connection);

    let project = ProjectFolders {
        workspace_root: project_root.clone(),
        tracked_folders: vec![ProjectTrackedFolder {
            path: repository,
            name: "api".to_owned(),
            discovered: None,
        }],
    };
    let folders = WorkspaceFolders::new(WorkspaceFoldersDeps {
        home_directory: at(&["home"]),
        file_system: Arc::new(HostFolderFileSystem),
        get_project: Arc::new(move |_| std::future::ready(Ok(Some(project.clone()))).boxed()),
        find_containing_task_folder: Arc::new(move |path| {
            let found = candidates(&path)
                .and_then(|candidates| {
                    task_folder_answer(&connection.lock().expect("database"), &candidates)
                })
                .ok_or_else(|| "task folder lookup".to_owned())
                .and_then(|answer| {
                    serde_json::from_value(answer["taskFolder"].clone())
                        .map_err(|error| error.to_string())
                });
            std::future::ready(found).boxed()
        }),
    });

    let policy = from_project_store(
        Arc::new(Sources {
            project_root,
            folders,
        }),
        None,
    );
    let resolved = policy
        .resolve(RuntimePolicyResolveInput {
            thread: RuntimePolicyThread {
                id: "thread:runtime-policy".to_owned(),
                project_id: PROJECT_ID.to_owned(),
                runtime_mode: RuntimeMode::FullAccess,
                interaction_mode: ProviderInteractionMode::Default,
                worktree_path: Some(project_worktree),
            },
            model_selection: ModelSelection {
                instance_id: "codex".to_owned(),
                model: "gpt-5.5".to_owned(),
                options: None,
            },
        })
        .await
        .expect("policy");

    let workspace = resolved.workspace.expect("workspace");
    let paths: Vec<_> = workspace
        .folders
        .iter()
        .map(|folder| folder.path.as_str())
        .collect();
    assert_eq!(paths, [repository_worktree.as_str()]);
    assert_eq!(workspace.extra_roots, [repository_worktree]);
}

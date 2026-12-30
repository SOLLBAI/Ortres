//! Requests for a project that lays its own folder out (`worktreeLayout` in its `t3.json`). Node
//! holds `layoutLocks` and `neverLaidOut` for those in memory, so they stay with Node, and these
//! are asked before anything is written. Without Node nothing is left to it.

use std::sync::Arc;

use ortres_shared::t3_project_file::parse_t3_project_file;

use super::types::ProjectFolderWorktree;
use super::{T3_PROJECT_FILE_NAME, TaskFolderService, declares_layout};
use crate::git_worktree_run::parsers_may_differ;
use crate::layout_command_approvals::TaskFolderError;
use crate::project::project_service::blocking;
use crate::workspace_paths::path_resolve;
use crate::worktrees_directory::join;

impl TaskFolderService {
    /// Whether the project has a layout, or a `t3.json` that Node may read otherwise.
    async fn may_have_layout(&self, project_root: &str) -> bool {
        if ortres_fs::collation::alone() {
            return false;
        }
        let files = Arc::clone(&self.file_system);
        let path = join(project_root, T3_PROJECT_FILE_NAME);
        blocking(move || {
            let Ok(contents) = files.read_file_string(&path) else {
                return false;
            };
            let file = parse_t3_project_file(&contents);
            parsers_may_differ(&contents, file.is_some()) || file.is_some_and(declares_layout)
        })
        .await
    }

    /// Whether `create_for_project_folder` would lay `input` out with the project's command.
    pub async fn create_is_nodes(
        &self,
        input: &ProjectFolderWorktree,
    ) -> Result<bool, TaskFolderError> {
        if input.new_ref_name.is_none() || input.path.is_some() {
            return Ok(false);
        }
        let Some(project) = self.find_active_by_workspace_root(&input.cwd).await? else {
            return Ok(false);
        };
        let root = path_resolve(&[&project.folders.workspace_root]);
        Ok(self.may_have_layout(&root).await)
    }

    /// Whether `path` is, or lies in, a task folder of such a project.
    pub async fn path_is_nodes(&self, path: &str) -> Result<bool, TaskFolderError> {
        let Some(folder) = self.store().find_containing(path).await? else {
            return Ok(false);
        };
        Ok(self.may_have_layout(&folder.project_root).await)
    }

    /// [`Self::path_is_nodes`] for the thread's worktree. A thread without one is refused as the
    /// request itself would be.
    pub async fn thread_is_nodes(&self, thread_id: &str) -> Result<bool, TaskFolderError> {
        let thread = self.worktree_thread(thread_id).await?;
        self.path_is_nodes(&thread.worktree_path).await
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::super::testkit::*;
    use super::*;

    const COMMENTED: &str = "{\n  // ours\n  \"worktreeLayout\": { \"create\": \"true\", },\n}\n";

    fn new_worktree(cwd: &str) -> ProjectFolderWorktree {
        ProjectFolderWorktree {
            cwd: cwd.to_owned(),
            ref_name: "main".to_owned(),
            new_ref_name: Some("task/one".to_owned()),
            base_ref_name: None,
            path: None,
        }
    }

    async fn answers(world: &World, input: &ProjectFolderWorktree) -> bool {
        world.service.create_is_nodes(input).await.unwrap()
    }

    #[tokio::test]
    async fn leaves_the_creation_of_a_project_with_its_own_layout_to_node() {
        let world = World::new();
        let shop = world.repository("shop");
        world.set_project(&shop, &[]).await;
        let input = new_worktree(&shop);
        assert!(!answers(&world, &input).await);

        world.write_layout("true", None);
        assert!(answers(&world, &input).await);
        let existing_branch = ProjectFolderWorktree {
            new_ref_name: None,
            ..input.clone()
        };
        assert!(!answers(&world, &existing_branch).await);
        let named_path = ProjectFolderWorktree {
            path: Some(world.path("elsewhere")),
            ..input.clone()
        };
        assert!(!answers(&world, &named_path).await);
        let no_project = new_worktree(&world.path("elsewhere"));
        assert!(!answers(&world, &no_project).await);

        write(&join(&shop, "t3.json"), COMMENTED);
        assert!(answers(&world, &input).await);

        write(&join(&shop, "t3.json"), "{ \"iconPath\": 1 }");
        assert!(!answers(&world, &input).await);
        // Node decodes the lone surrogate, which `serde_json` refuses.
        let unsure = r#"{ "x": "\ud800", "worktreeLayout": { "create": "true" } }"#;
        write(&join(&shop, "t3.json"), unsure);
        assert!(answers(&world, &input).await);
    }

    /// A task folder made before its project declared a layout.
    async fn task_folder(world: &World) -> (String, String, String) {
        let shop = world.path("shop");
        let api = world.repository("shop/api");
        world.set_project(&shop, &[&api]).await;
        let folder = world.create("task/one", None, None).await.task_folder;
        (shop, folder.root, folder.project_path)
    }

    #[tokio::test]
    async fn leaves_a_path_in_the_task_folder_of_a_project_with_its_own_layout_to_node() {
        let world = World::new();
        let (shop, root, project_path) = task_folder(&world).await;
        let inside = join(&project_path, "api");
        let service = &world.service;
        assert!(!service.path_is_nodes(&root).await.unwrap());

        world.write_layout("true", None);
        for path in [&root, &project_path, &inside] {
            assert!(service.path_is_nodes(path).await.unwrap(), "{path}");
        }
        // The project's own folder is no task folder.
        assert!(!service.path_is_nodes(&shop).await.unwrap());

        write(&join(&shop, "t3.json"), COMMENTED);
        assert!(service.path_is_nodes(&root).await.unwrap());
    }

    #[tokio::test]
    async fn leaves_a_thread_in_such_a_task_folder_to_node() {
        let world = World::new();
        let (shop, _, project_path) = task_folder(&world).await;
        world.set_thread(&project_path, "task/one").await;
        world
            .set_thread_as("thread:elsewhere", Some((&shop, "main")))
            .await;
        world.set_thread_as("thread:local", None).await;
        let service = &world.service;
        assert!(!service.thread_is_nodes(THREAD).await.unwrap());

        world.write_layout("true", None);
        assert!(service.thread_is_nodes(THREAD).await.unwrap());
        let elsewhere = service.thread_is_nodes("thread:elsewhere").await;
        assert!(!elsewhere.unwrap());
        let local = service.thread_is_nodes("thread:local").await;
        assert_eq!(
            local.unwrap_err().detail,
            "This thread does not work in a worktree."
        );
    }
}

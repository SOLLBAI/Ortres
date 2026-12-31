#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! `TaskFolders.testkit.ts`: the service and its record over real Git.

use crate::node_calls::test_link::FakeLink as _;
use std::future::Future;
use std::path::Path;
use std::sync::{Arc, Mutex};

use futures::StreamExt;
use futures::future::BoxFuture;
use ortres_orchestration::sql_client::SqlClient;
use ortres_protocol::Exit;
use ortres_store::project_store::apply_project_event;
use ortres_store::projection_apply::ProjectionWriter;
use serde_json::{Value, json};

use super::store::TaskFolderStore;
use super::types::*;
use super::{TaskFolderService, TaskFolderServiceDeps};
use crate::layout_command_approvals::{TaskFolderError, command_hash};
use crate::project::project_service::test_fixture::{
    Fixture, NoHosts, TestSettings, git, native, native_thread_created, temp_directory,
};
use crate::server_git_workflow::testkit::server_git;
use crate::task_folder::layout_commands_answer;
use crate::test_git_workflow::{Hook, TestGitWorkflow};
use crate::vcs_branch::VcsState;
use crate::workspace::restore_missing_worktree::{
    ProjectCommands, RecreateCause, RestoreTaskFolderInput, TaskFolderCheckout, TaskFolders,
};
use crate::workspace::workspace_folders::TaskFolder;
use crate::worktrees_directory::join;

pub const PROJECT: &str = "project:task-folders";
pub const THREAD: &str = "thread:task-folders";
const NOW: &str = "2026-06-21T00:00:00.000Z";

pub fn hook<F, Fut>(run: F) -> Hook
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    Arc::new(move || Box::pin(run()) as BoxFuture<'static, ()>)
}

pub fn write(path: &str, contents: &str) {
    std::fs::create_dir_all(Path::new(path).parent().unwrap()).unwrap();
    std::fs::write(path, contents).unwrap();
}

pub fn read(path: &str) -> String {
    std::fs::read_to_string(path).unwrap()
}

pub fn exists(path: &str) -> bool {
    Path::new(path).exists()
}

pub fn is_link(path: &str) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|entry| entry.is_symlink())
}

pub fn link_target(path: &str) -> String {
    let target = std::fs::read_link(path).unwrap();
    let target = target.to_str().unwrap();
    target.strip_prefix(r"\\?\").unwrap_or(target).to_owned()
}

/// Node's side of `vcs`: what `answer` says to each request's tag and payload.
pub fn answer_as_node(vcs: &Arc<VcsState>, answer: impl Fn(&str, &Value) -> Exit + Send + 'static) {
    let mut requests = vcs.node().subscribe();
    let node = Arc::clone(vcs.node());
    tokio::spawn(async move {
        while let Some(Ok(batch)) = requests.next().await {
            for request in batch {
                let exit = answer(request["tag"].as_str().unwrap(), &request["payload"]);
                node.answer(request["id"].as_u64().unwrap(), exit);
            }
        }
    });
}

/// The project's row, with the folders it tracks by hand.
pub async fn record_project(sql: &SqlClient, workspace_root: &str, tracked: &[&str]) {
    let tracked: Vec<Value> = (tracked.iter())
        .map(|path| {
            let name = path.rsplit(['/', '\\']).next().unwrap();
            json!({ "path": path, "name": name })
        })
        .collect();
    let event = json!({
        "type": "project.created",
        "payload": {
            "projectId": PROJECT,
            "title": "Shop",
            "workspaceRoot": workspace_root,
            "trackedFolders": tracked,
            "defaultModelSelection": null,
            "scripts": [],
            "createdAt": NOW,
            "updatedAt": NOW,
        },
    });
    sql.run(|connection| apply_project_event(connection, &event))
        .await
        .unwrap();
}

/// `worktree` is the thread's worktree path and branch.
pub async fn record_thread(sql: &SqlClient, thread_id: &str, worktree: Option<(&str, &str)>) {
    let mut payload = native_thread_created(PROJECT, thread_id)["payload"].take();
    payload["worktreePath"] = json!(worktree.map(|(path, _)| path));
    payload["branch"] = json!(worktree.map(|(_, branch)| branch));
    let event = json!({
        "id": format!("event:{}", uuid::Uuid::new_v4()),
        "type": "thread.created",
        "threadId": thread_id,
        "occurredAt": NOW,
        "payload": payload,
    });
    sql.run(|connection| {
        let writer = ProjectionWriter {
            connection,
            hosts: &NoHosts,
        };
        writer.apply(&event, None).unwrap();
    })
    .await;
}

/// Revoke in the project's settings, for the `create` command.
pub async fn revoke_create_command(sql: SqlClient) {
    let revoke = "DELETE FROM layout_command_approvals WHERE project_id = ?1 AND kind = 'create'";
    sql.run(|connection| connection.execute(revoke, [PROJECT]))
        .await
        .unwrap();
}

pub struct World {
    /// The test's temporary folder, as a real path.
    pub root: String,
    pub worktrees_dir: String,
    pub sql: SqlClient,
    pub settings: Arc<TestSettings>,
    pub workflow: Arc<TestGitWorkflow>,
    pub service: Arc<TaskFolderService>,
    workspace_root: Mutex<String>,
    /// Removed with the world.
    _folders: [tempfile::TempDir; 2],
}

impl World {
    pub fn new() -> Self {
        Self::with_policy(None)
    }

    pub fn with_policy(layout_commands_off_by: Option<&str>) -> Self {
        Self::over(layout_commands_off_by, |_, _, _, workflow| workflow)
    }

    /// The service over the Git that the product gives it.
    pub fn over_server_git(vcs: &Arc<VcsState>) -> Self {
        Self::over(None, |sql, settings, worktrees_dir, _| {
            let server_settings = Arc::clone(settings) as _;
            Arc::new(server_git(vcs, sql, server_settings, worktrees_dir))
        })
    }

    fn over(
        layout_commands_off_by: Option<&str>,
        git: impl FnOnce(
            &SqlClient,
            &Arc<TestSettings>,
            &str,
            Arc<TestGitWorkflow>,
        ) -> Arc<dyn TaskFolderGit>,
    ) -> Self {
        let (folder, root) = temp_directory("task-folders-");
        let (worktrees, worktrees_dir) = temp_directory("task-folders-worktrees-");
        let sql = Fixture::new().deps.sql;
        let settings = Arc::new(TestSettings::default());
        let workflow = Arc::new(TestGitWorkflow::new(&worktrees_dir));
        let git = git(&sql, &settings, &worktrees_dir, Arc::clone(&workflow));
        let service = Arc::new(TaskFolderService::new(TaskFolderServiceDeps {
            sql: sql.clone(),
            store: TaskFolderStore {
                sql: sql.clone(),
                owned: None,
                now: Arc::new(|| NOW.to_owned()),
            },
            git,
            server_settings: Arc::clone(&settings) as _,
            worktrees_dir: worktrees_dir.clone(),
            home_directory: "/nonexistent".to_owned(),
            layout_commands_off_by: layout_commands_off_by.map(str::to_owned),
            full_access_off: None,
        }));
        Self {
            root,
            worktrees_dir,
            sql,
            settings,
            workflow,
            service,
            workspace_root: Mutex::default(),
            _folders: [folder, worktrees],
        }
    }

    pub fn path(&self, relative: &str) -> String {
        native(format!("{}/{relative}", self.root))
    }

    pub async fn set_project(&self, workspace_root: &str, tracked: &[&str]) {
        workspace_root.clone_into(&mut self.workspace_root.lock().unwrap());
        record_project(&self.sql, workspace_root, tracked).await;
    }

    pub async fn set_thread(&self, worktree_path: &str, branch: &str) {
        self.set_thread_as(THREAD, Some((worktree_path, branch)))
            .await;
    }

    pub async fn set_thread_as(&self, thread_id: &str, worktree: Option<(&str, &str)>) {
        record_thread(&self.sql, thread_id, worktree).await;
    }

    pub fn repository(&self, relative: &str) -> String {
        let folder = self.path(relative);
        write(&join(&folder, "README.md"), &format!("{relative}\n"));
        git(&folder, &["init", "-q", "-b", "main"]);
        git(
            &folder,
            &["config", "user.email", "task-folders@example.test"],
        );
        git(&folder, &["config", "user.name", "Task folders"]);
        git(&folder, &["config", "core.autocrlf", "false"]);
        git(&folder, &["add", "."]);
        git(&folder, &["commit", "-q", "-m", "initial"]);
        folder
    }

    pub fn run(&self, cwd: &str, args: &[&str]) -> String {
        git(cwd, args)
    }

    pub fn worktree_count(&self, folder: &str) -> usize {
        let listed = git(folder, &["worktree", "list", "--porcelain"]);
        (listed.lines())
            .filter(|line| line.starts_with("worktree "))
            .count()
    }

    pub async fn plan(
        &self,
        repositories: Option<&[&str]>,
    ) -> Result<Option<TaskFolderPlan>, TaskFolderError> {
        let repositories: Option<Vec<String>> =
            repositories.map(|paths| paths.iter().map(|path| (*path).to_owned()).collect());
        self.service.plan(PROJECT, repositories.as_deref()).await
    }

    pub async fn try_create(
        &self,
        branch: &str,
        repositories: Option<&[&str]>,
        base_branch: Option<&str>,
    ) -> Result<CreatedTaskFolder, TaskFolderError> {
        let plan = self.plan(repositories).await?.expect("a plan");
        let input = CreateTaskFolder {
            plan,
            branch: branch.to_owned(),
            project_start: BranchStart {
                ref_name: "main".to_owned(),
                base_ref_name: "main".to_owned(),
            },
            base_branch: base_branch.map(str::to_owned),
            start_from_origin: false,
            project_commands: ProjectCommands::Permitted.into(),
            project_progress: None,
            on_claimed: None,
            on_repository: None,
        };
        self.service.create(input).await
    }

    pub async fn create(
        &self,
        branch: &str,
        repositories: Option<&[&str]>,
        base_branch: Option<&str>,
    ) -> CreatedTaskFolder {
        let created = self.try_create(branch, repositories, base_branch).await;
        created.expect("the task folder is created")
    }

    pub async fn find(&self, target: &str) -> Option<TaskFolder> {
        self.service.find(target).await.unwrap()
    }

    pub async fn remove(&self, root: &str, force: bool) -> TaskFolderRemoval {
        let input = RemoveTaskFolder {
            force,
            forget: true,
            project_commands: ProjectCommands::Permitted.into(),
            delete_branch: None,
            inspect: None,
        };
        self.service.remove(root, input).await.unwrap()
    }

    /// Restores the folder, with Git for each missing checkout. Answers the ones Git made.
    pub async fn restore(
        &self,
        task_folder: &TaskFolder,
        branch: &str,
        project_commands: ProjectCommands,
    ) -> Result<Vec<String>, RecreateCause> {
        let made = Mutex::new(Vec::new());
        let recreate = |checkout: TaskFolderCheckout| {
            let add = ["worktree", "add", "-q", &checkout.worktree_path, branch];
            git(&checkout.repository_path, &["worktree", "prune"]);
            git(&checkout.repository_path, &add);
            made.lock().unwrap().push(checkout.worktree_path);
            Box::pin(async { Ok(()) }) as BoxFuture<'_, Result<(), RecreateCause>>
        };
        let input = RestoreTaskFolderInput {
            task_folder: task_folder.clone(),
            project_commands,
            branch,
            recreate: &recreate,
        };
        self.service.restore(input).await?;
        Ok(made.into_inner().unwrap())
    }

    /// The project's `t3.json`.
    pub fn write_layout(&self, create: &str, remove: Option<&str>) {
        let mut layout = json!({ "create": create });
        if let Some(remove) = remove {
            layout["remove"] = json!(remove);
        }
        let file = join(&self.workspace_root.lock().unwrap(), "t3.json");
        write(&file, &json!({ "worktreeLayout": layout }).to_string());
    }

    /// `layoutCommands`: each command the file declares, with its approval.
    async fn layout_commands(&self) -> Vec<Value> {
        let answer = self
            .sql
            .read(|connection| layout_commands_answer(connection, PROJECT))
            .await;
        let mut answer = answer.expect("the layout commands are read");
        serde_json::from_value(answer["commands"].take()).unwrap()
    }

    /// Approves the commands as the project's file holds them now, as a person's client does.
    pub async fn approve_layout_commands(&self) {
        let approve = "INSERT OR REPLACE INTO layout_command_approvals
             (project_id, kind, command_hash, approved_at) VALUES (?1, ?2, ?3, ?4)";
        for command in self.layout_commands().await {
            let kind = command["kind"].as_str().unwrap();
            let hash = command_hash(command["command"].as_str().unwrap()).unwrap();
            self.sql
                .run(|connection| connection.execute(approve, [PROJECT, kind, hash.as_str(), NOW]))
                .await
                .unwrap();
        }
    }

    pub async fn revoke_create_command(&self) {
        revoke_create_command(self.sql.clone()).await;
    }

    pub async fn approved(&self) -> Vec<bool> {
        (self.layout_commands().await.iter())
            .map(|command| command["approved"].as_bool().unwrap())
            .collect()
    }
}

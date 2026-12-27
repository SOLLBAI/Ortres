#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! The restores of `TaskFolders.test.ts`, on real Git, of folders laid out by hand.

use std::sync::Mutex;

use ortres_store::project_store::apply_project_event;
use pretty_assertions::assert_eq;
use serde_json::json;

use super::*;
use crate::layout_command_approvals::command_hash;
use crate::project::project_service::test_fixture::{
    Fixture, TestSettings, git, native, temp_directory,
};
use crate::test_git_workflow::TestGitWorkflow;
use crate::workspace::restore_missing_worktree::ProjectCommands;

const BRANCH: &str = "feature";
const NOW: &str = "2026-10-06T14:00:00.000Z";

struct World {
    root: String,
    sql: SqlClient,
    service: TaskFolderService,
    project_root: String,
    /// Removed with the world.
    _folder: tempfile::TempDir,
}

fn write(path: &str, contents: &str) {
    std::fs::create_dir_all(Path::new(path).parent().unwrap()).unwrap();
    std::fs::write(path, contents).unwrap();
}

fn is_link(path: &str) -> bool {
    std::fs::symlink_metadata(path).unwrap().is_symlink()
}

fn branch_of(folder: &str) -> String {
    git(folder, &["symbolic-ref", "--short", "HEAD"])
}

impl World {
    /// `project` is the project's folder, below the temporary one.
    async fn new(project: &str, layout_commands_off_by: Option<&str>) -> Self {
        let (folder, root) = temp_directory("task-folders-");
        let sql = Fixture::new().deps.sql;
        let service = TaskFolderService::new(TaskFolderServiceDeps {
            sql: sql.clone(),
            store: TaskFolderStore {
                sql: sql.clone(),
                owned: None,
                now: Arc::new(|| NOW.to_owned()),
            },
            git: Arc::new(TestGitWorkflow::new("/nonexistent")),
            server_settings: Arc::new(TestSettings::default()),
            worktrees_dir: "/nonexistent".to_owned(),
            home_directory: "/nonexistent".to_owned(),
            layout_commands_off_by: layout_commands_off_by.map(str::to_owned),
            full_access_off: None,
        });
        let world = Self {
            project_root: native(format!("{root}/{project}")),
            root,
            sql,
            service,
            _folder: folder,
        };
        world.set_tracked(json!([])).await;
        world
    }

    /// The project's row, with the folders it tracks by hand.
    async fn set_tracked(&self, tracked_folders: Value) {
        let event = json!({
            "type": "project.created",
            "payload": {
                "projectId": "project",
                "title": "Project",
                "workspaceRoot": self.project_root,
                "trackedFolders": tracked_folders,
                "defaultModelSelection": null,
                "scripts": [],
                "createdAt": NOW,
                "updatedAt": NOW,
            },
        });
        self.sql
            .run(|connection| apply_project_event(connection, &event))
            .await
            .unwrap();
    }

    fn path(&self, relative: &str) -> String {
        native(format!("{}/{relative}", self.root))
    }

    /// A repository with the thread's branch.
    fn repository(&self, relative: &str) -> String {
        let folder = self.path(relative);
        write(&join(&folder, "README.md"), "start\n");
        git(&folder, &["init", "-q", "-b", "main"]);
        git(&folder, &["add", "."]);
        git(&folder, &["commit", "-q", "-m", "initial"]);
        git(&folder, &["branch", BRANCH]);
        folder
    }

    fn task_folder(&self, project_path: &str, repositories: &[(&str, &str)]) -> TaskFolder {
        let project_root = self.project_root.clone();
        TaskFolder {
            root: self.path("worktrees/feature"),
            project_id: "project".to_owned(),
            project_is_worktree: Path::new(&project_root).join(".git").exists(),
            anchor: project_root.clone(),
            project_root,
            project_path: self.path(project_path),
            repositories: (repositories.iter())
                .map(|(repository, worktree)| TaskFolderRepository {
                    repository_path: self.path(repository),
                    worktree_path: self.path(worktree),
                    name: repository.rsplit('/').next().unwrap().to_owned(),
                })
                .collect(),
        }
    }

    /// Restores the folder, with Git for each missing checkout. Answers the ones it made.
    async fn restore(
        &self,
        task_folder: &TaskFolder,
        project_commands: ProjectCommands,
    ) -> Result<Vec<String>, RecreateCause> {
        let made = Mutex::new(Vec::new());
        let recreate = |checkout: TaskFolderCheckout| {
            let add = ["worktree", "add", "-q", &checkout.worktree_path, BRANCH];
            git(&checkout.repository_path, &["worktree", "prune"]);
            git(&checkout.repository_path, &add);
            made.lock().unwrap().push(checkout.worktree_path);
            Box::pin(async { Ok(()) }) as BoxFuture<'_, Result<(), RecreateCause>>
        };
        let input = RestoreTaskFolderInput {
            task_folder: task_folder.clone(),
            project_commands,
            branch: BRANCH,
            recreate: &recreate,
        };
        self.service.restore(input).await?;
        Ok(made.into_inner().unwrap())
    }

    async fn permitted(&self, task_folder: &TaskFolder) -> Vec<String> {
        let restored = self.restore(task_folder, ProjectCommands::Permitted);
        restored.await.expect("the folder is restored")
    }

    /// Why the restore is refused.
    async fn refused(&self, task_folder: &TaskFolder) -> String {
        let restored = self.restore(task_folder, ProjectCommands::Permitted).await;
        let Err(RecreateCause::Other(error)) = restored else {
            panic!("the restore is refused: {restored:?}");
        };
        assert_eq!(error["_tag"], "TaskFolderError");
        assert_eq!(error["operation"], "create");
        error["detail"].as_str().unwrap().to_owned()
    }

    async fn approve(&self, command: &str) {
        let hash = command_hash(command).unwrap();
        let approve = "INSERT OR REPLACE INTO layout_command_approvals
             (project_id, kind, command_hash, approved_at) VALUES ('project', 'create', ?1, ?2)";
        self.sql
            .run(|connection| connection.execute(approve, [hash.as_str(), NOW]))
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn restores_a_recorded_repository_the_project_stopped_tracking_as_its_worktree() {
    let world = World::new("shop", None).await;
    world.repository("shop/api");
    world.repository("shop/web");
    write(&world.path("shop/docs/guide.md"), "read\n");
    let t3_json = json!({ "ignoreRepositories": ["web"] }).to_string();
    write(&world.path("shop/t3.json"), &t3_json);
    let (api, web) = (
        world.path("worktrees/feature/api"),
        world.path("worktrees/feature/web"),
    );
    let task_folder = world.task_folder(
        "worktrees/feature",
        &[
            ("shop/api", "worktrees/feature/api"),
            ("shop/web", "worktrees/feature/web"),
        ],
    );

    assert_eq!(
        world.permitted(&task_folder).await,
        [api.clone(), web.clone()]
    );

    // A link there would be the original checkout, on its own branch.
    for worktree in [&api, &web] {
        assert!(!is_link(worktree), "{worktree}");
        assert_eq!(branch_of(worktree), BRANCH);
    }
    for name in ["t3.json", "docs"] {
        assert!(is_link(&join(&task_folder.root, name)), "{name}");
    }
    let guide = world.path("worktrees/feature/docs/guide.md");
    assert_eq!(std::fs::read_to_string(guide).unwrap(), "read\n");
    // Nothing is missing any more.
    assert_eq!(world.permitted(&task_folder).await, Vec::<String>::new());
}

#[tokio::test]
async fn resumes_once_an_excluded_dependencys_worktree_is_replaced_by_a_clone() {
    let world = World::new("phoenix", None).await;
    world.repository("phoenix");
    let dependency = world.repository("phoenix/deps/heroicons");
    let task_folder = world.task_folder(
        "worktrees/feature/phoenix",
        &[(
            "phoenix/deps/heroicons",
            "worktrees/feature/phoenix/deps/heroicons",
        )],
    );
    world.service.store().put(&task_folder).await.unwrap();
    assert_eq!(world.permitted(&task_folder).await.len(), 2);
    let clone = task_folder.repositories[0].worktree_path.clone();
    std::fs::remove_dir_all(&clone).unwrap();
    git(
        &world.root,
        &["clone", "-q", "--local", &dependency, &clone],
    );
    let t3_json = json!({ "ignoreRepositories": ["deps"] }).to_string();
    write(&world.path("phoenix/t3.json"), &t3_json);

    // Tracked by hand, the clone is still not the thread's worktree.
    let by_hand = json!([{ "path": dependency, "name": "heroicons" }]);
    world.set_tracked(by_hand).await;
    let refused = world.refused(&task_folder).await;
    assert!(refused.contains("is not a worktree of"), "{refused}");

    world.set_tracked(json!([])).await;
    assert_eq!(world.permitted(&task_folder).await, Vec::<String>::new());
    assert_eq!(git(&clone, &["rev-parse", "--git-dir"]), ".git");
    let stored = world.service.store().find_containing(&task_folder.root);
    let stored = stored.await.unwrap().expect("the folder is recorded");
    assert!(stored.repositories.is_empty());
}

#[tokio::test]
async fn refuses_a_checkout_in_the_place_of_the_threads_own() {
    let world = World::new("project", None).await;
    let project = world.repository("project");
    let task_folder = world.task_folder("worktrees/feature", &[]);
    let worktree = &task_folder.project_path;
    assert_eq!(
        world.permitted(&task_folder).await,
        std::slice::from_ref(worktree)
    );

    // A copy elsewhere names the same registration, which is of the first path.
    let moved = TaskFolder {
        project_path: world.path("worktrees/moved"),
        ..task_folder.clone()
    };
    std::fs::rename(worktree, &moved.project_path).unwrap();
    let expected = |worktree: &str| {
        format!(
            "{worktree} holds a checkout that is not a worktree of {project}. Move it away to restore the thread's worktree."
        )
    };
    assert_eq!(world.refused(&moved).await, expected(&moved.project_path));

    world.repository("worktrees/feature");
    assert_eq!(world.refused(&task_folder).await, expected(worktree));
    assert_eq!(branch_of(worktree), "main");
}

/// The command writes what it was given to `ran`, then checks the project out.
#[cfg(unix)]
fn layout_command(ran: &str) -> String {
    format!(
        r#"printf '%s\n' "$PWD" "$T3_PROJECT_ROOT" "$T3_WORKTREE_ROOT" "$T3_WORKTREE_PROJECT_PATH" "$T3_WORKTREE_BRANCH" "$T3_WORKTREE_BASE" "$T3_WORKTREE_REPOSITORIES" > "{ran}" && git worktree prune && git worktree add -q "$T3_WORKTREE_PROJECT_PATH" "$T3_WORKTREE_BRANCH""#
    )
}

#[cfg(unix)]
fn write_layout(world: &World, command: &str) {
    let layout = json!({ "worktreeLayout": { "create": command } });
    write(&world.path("project/t3.json"), &layout.to_string());
}

// The command is written for `sh`.
#[cfg(unix)]
#[tokio::test]
async fn rebuilds_a_folder_with_the_projects_layout_command_only_once_its_exact_text_is_approved() {
    let world = World::new("project", None).await;
    let project = world.repository("project");
    let api = world.repository("api");
    let task_folder = world.task_folder(
        "worktrees/feature/project",
        &[("api", "worktrees/feature/api")],
    );
    let api_worktree = task_folder.repositories[0].worktree_path.clone();
    let both = [task_folder.project_path.clone(), api_worktree.clone()];
    let ran = world.path("ran");
    let was_run = || Path::new(&ran).exists();
    let remove = || std::fs::remove_dir_all(&task_folder.root).unwrap();
    let command = layout_command(&ran);
    write_layout(&world, &command);

    // A missing checkout comes back plain.
    assert_eq!(world.permitted(&task_folder).await, both);
    assert!(!was_run());

    world.approve(&command).await;
    remove();
    let refused = ProjectCommands::RequestNotPermitted;
    assert_eq!(world.restore(&task_folder, refused).await.unwrap(), both);
    assert!(!was_run());

    // What the command leaves missing comes back plain too.
    remove();
    let made = world.permitted(&task_folder).await;
    assert_eq!(made, std::slice::from_ref(&api_worktree));
    for worktree in &both {
        assert_eq!(branch_of(worktree), BRANCH);
    }
    let given = std::fs::read_to_string(&ran).unwrap();
    let expected = [
        project.as_str(),
        &project,
        &task_folder.root,
        &task_folder.project_path,
        BRANCH,
        "",
        &api,
    ];
    assert_eq!(given.lines().collect::<Vec<_>>(), expected);

    // New text is a new command.
    std::fs::remove_file(&ran).unwrap();
    write_layout(&world, &format!("{command} # changed"));
    remove();
    assert_eq!(world.permitted(&task_folder).await, both);
    assert!(!was_run());
}

// The command is written for `sh`.
#[cfg(unix)]
#[tokio::test]
async fn a_layout_command_that_changed_while_it_waited_for_its_turn_is_not_run() {
    let world = World::new("project", None).await;
    world.repository("project");
    let task_folder = world.task_folder("worktrees/feature", &[]);
    let (ran, other) = (world.path("ran"), world.path("other"));
    let command = layout_command(&ran);
    write_layout(&world, &layout_command(&other));
    world.approve(&layout_command(&other)).await;
    let recreate = |_: TaskFolderCheckout| {
        Box::pin(async { Ok(()) }) as BoxFuture<'_, Result<(), RecreateCause>>
    };
    let input = RestoreTaskFolderInput {
        task_folder,
        project_commands: ProjectCommands::Permitted,
        branch: BRANCH,
        recreate: &recreate,
    };
    world.service.restore_layout(&command, &input, &[]).await;
    assert!(!Path::new(&ran).exists());
    assert!(!Path::new(&other).exists());
}

// The command is written for `sh`.
#[cfg(unix)]
#[tokio::test]
async fn leaves_an_approved_layout_command_unrun_when_policy_turns_layout_commands_off() {
    let world = World::new("project", Some("Acme")).await;
    world.repository("project");
    let task_folder = world.task_folder("worktrees/feature", &[]);
    let ran = world.path("ran");
    let command = layout_command(&ran);
    write_layout(&world, &command);
    world.approve(&command).await;
    assert_eq!(
        world.permitted(&task_folder).await,
        std::slice::from_ref(&task_folder.project_path)
    );
    assert!(!Path::new(&ran).exists());
}

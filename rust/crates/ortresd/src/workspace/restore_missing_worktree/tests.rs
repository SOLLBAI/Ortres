#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! `restoreMissingWorktree.ts` has no test file: one test for each of its branches, on real
//! repositories.

use pretty_assertions::assert_eq;
use serde_json::json;
use tokio::sync::Notify;

use super::*;
use crate::project::project_service::test_fixture::{
    Fixture, TestSettings, git, native, temp_directory,
};
use crate::project::project_service::{ProjectCreateInput, ProjectServiceDeps, make};
use crate::test_git_workflow::{BeforeCreate, TestGitWorkflow};
use crate::workspace::workspace_folders::TaskFolderRepository;

const BRANCH: &str = "t3/feature";

/// `TaskFolders` that knows `folder` and recreates each of its checkouts.
#[derive(Default)]
struct TestTaskFolders {
    folder: Option<Result<TaskFolder, Value>>,
    restore_fails: Option<Value>,
    restored: Mutex<Vec<(String, ProjectCommands)>>,
    /// Every path a restore asked about, which is the first thing it does.
    asked: Mutex<Vec<String>>,
}

impl TaskFolders for TestTaskFolders {
    fn find<'a>(&'a self, target: &'a str) -> BoxFuture<'a, Result<Option<TaskFolder>, Value>> {
        self.asked.lock().unwrap().push(target.to_owned());
        Box::pin(async { self.folder.clone().transpose() })
    }

    fn restore<'a>(
        &'a self,
        input: RestoreTaskFolderInput<'a>,
    ) -> BoxFuture<'a, Result<(), RecreateCause>> {
        let restored = (input.branch.to_owned(), input.project_commands);
        self.restored.lock().unwrap().push(restored);
        Box::pin(async move {
            if let Some(error) = &self.restore_fails {
                return Err(error.clone().into());
            }
            for repository in input.task_folder.repositories {
                let checkout = TaskFolderCheckout {
                    worktree_path: repository.worktree_path,
                    repository_path: repository.repository_path,
                };
                (input.recreate)(checkout).await?;
            }
            Ok(())
        })
    }
}

struct Harness {
    _folder: tempfile::TempDir,
    root: String,
    /// The project's checkout: a repository with one commit on `main`.
    project: String,
    /// A path in the managed worktrees folder, with nothing there.
    worktree: String,
    git: Arc<TestGitWorkflow>,
    task_folders: Arc<TestTaskFolders>,
    settings: Arc<TestSettings>,
    projects: Arc<ProjectService>,
    restore: Arc<RestoreMissingWorktree>,
}

async fn harness() -> Harness {
    harness_with(TestTaskFolders::default(), None).await
}

async fn harness_with(
    task_folders: TestTaskFolders,
    before_create: Option<BeforeCreate>,
) -> Harness {
    let (folder, root) = temp_directory("t3-restore-worktree-");
    let project = native(format!("{root}/project"));
    std::fs::create_dir(&project).unwrap();
    git(&project, &["init", "--quiet", "--initial-branch=main"]);
    commit(&project, "README.md", "readme\n");
    let worktrees_dir = native(format!("{root}/worktrees"));
    let mut workflow = TestGitWorkflow::new(&worktrees_dir);
    workflow.before_create = before_create;
    let git = Arc::new(workflow);
    let task_folders = Arc::new(task_folders);
    let fixture = Fixture::new();
    let projects = Arc::new(make(ProjectServiceDeps {
        worktrees_dir: worktrees_dir.clone(),
        ..fixture.deps.clone()
    }));
    let harness = Harness {
        _folder: folder,
        worktree: native(format!("{worktrees_dir}/project/feature")),
        restore: Arc::new(make_restore_missing_worktree(RestoreMissingWorktreeDeps {
            git_workflow: Arc::clone(&git) as Arc<dyn GitWorkflow>,
            projects: Arc::clone(&projects),
            task_folders: Arc::clone(&task_folders) as Arc<dyn TaskFolders>,
            server_settings: Arc::clone(&fixture.settings) as Arc<dyn ServerSettingsService>,
            base_dir: root.clone(),
            worktrees_dir,
            home_directory: "/nonexistent".to_owned(),
        })),
        root,
        project,
        git,
        task_folders,
        settings: fixture.settings,
        projects,
    };
    harness.create_project("project", &harness.project).await;
    harness
}

fn commit(cwd: &str, name: &str, contents: &str) -> String {
    std::fs::write(native(format!("{cwd}/{name}")), contents).unwrap();
    git(cwd, &["add", name]);
    git(cwd, &["commit", "--quiet", "--message", name]);
    git(cwd, &["rev-parse", "HEAD"])
}

fn write(path: &str, contents: &str) {
    std::fs::create_dir_all(dirname(path)).unwrap();
    std::fs::write(path, contents).unwrap();
}

fn read(path: &str) -> String {
    std::fs::read_to_string(path).unwrap()
}

fn read_directory(path: &str) -> Vec<String> {
    let mut names: Vec<_> = (std::fs::read_dir(path).unwrap())
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn is_there(path: &str) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

impl Harness {
    async fn create_project(&self, id: &str, workspace_root: &str) {
        let created = self.projects.create(ProjectCreateInput {
            command_id: format!("command:{id}"),
            project_id: id.to_owned(),
            title: id.to_owned(),
            workspace_root: workspace_root.to_owned(),
            ..Default::default()
        });
        created.await.unwrap();
    }

    fn thread(&self) -> WorktreeThread {
        self.thread_at(&self.worktree)
    }

    fn thread_at(&self, worktree_path: &str) -> WorktreeThread {
        WorktreeThread {
            id: "thread".to_owned(),
            project_id: "project".to_owned(),
            worktree_path: Some(worktree_path.to_owned()),
            branch: Some(BRANCH.to_owned()),
            link_origin: None,
        }
    }

    async fn restore(
        &self,
        thread: &WorktreeThread,
    ) -> Result<Option<RecreatedWorktree>, WorktreeRestoreError> {
        self.restore.restore(thread).await
    }

    /// Restores the thread's worktree and answers the commit it is at.
    async fn recreated_at(&self) -> String {
        let recreated = self.restore(&self.thread()).await.unwrap().unwrap();
        assert_eq!(recreated.worktree_path, self.worktree);
        assert_eq!(recreated.project.id, "project");
        let branch = git(&self.worktree, &["branch", "--show-current"]);
        assert_eq!(branch, BRANCH);
        git(&self.worktree, &["rev-parse", "HEAD"])
    }

    /// Makes `origin`, whose `main` is one commit behind the project's.
    fn add_remote(&self) -> String {
        let remote = native(format!("{}/remote.git", self.root));
        let pushed = git(&self.project, &["rev-parse", "HEAD"]);
        git(
            &self.root,
            &["clone", "--quiet", "--bare", &self.project, &remote],
        );
        git(&self.project, &["remote", "add", "origin", &remote]);
        git(&self.project, &["fetch", "--quiet", "origin"]);
        git(&self.project, &["remote", "set-head", "origin", "main"]);
        commit(&self.project, "local.txt", "not pushed\n");
        pushed
    }

    fn calls(&self) -> Vec<&'static str> {
        self.git.calls.lock().unwrap().clone()
    }

    /// The folders next to the thread's worktree.
    fn beside(&self) -> Vec<String> {
        read_directory(&dirname(&self.worktree))
    }
}

/// Windows can hold a folder for a moment after the Git process that used it has ended.
fn remove_folder(path: &str) {
    const SHARING_VIOLATION: i32 = 32;
    let give_up = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while let Err(error) = std::fs::remove_dir_all(path) {
        let held = cfg!(windows) && error.raw_os_error() == Some(SHARING_VIOLATION);
        assert!(held && std::time::Instant::now() < give_up, "{error}");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[tokio::test]
async fn does_nothing_for_a_thread_without_a_worktree() {
    let harness = harness().await;
    let thread = WorktreeThread {
        worktree_path: None,
        ..harness.thread()
    };
    assert_eq!(harness.restore(&thread).await, Ok(None));
    assert_eq!(harness.calls(), Vec::<&str>::new());
}

#[tokio::test]
async fn recreates_an_empty_folder_for_a_no_project_thread_only_directly_inside_its_root() {
    let harness = harness().await;
    let scratch = native(format!("{}/scratch", harness.root));
    std::fs::create_dir(&scratch).unwrap();
    harness.create_project("scratch", &scratch).await;
    let thread = |project_id: &str, folder: &str| WorktreeThread {
        project_id: project_id.to_owned(),
        branch: None,
        ..harness.thread_at(folder)
    };
    let refused = [
        ("scratch", native(format!("{scratch}/nested/folder"))),
        ("scratch", native(format!("{scratch}/../scratch/dotted"))),
        ("scratch", native(format!("{}/beside", harness.root))),
        ("project", native(format!("{scratch}/other-project"))),
        // Directly inside its project, which is not the No project.
        ("project", native(format!("{}/in-project", harness.project))),
        ("unknown", native(format!("{scratch}/unknown-project"))),
    ];
    for (project_id, folder) in refused {
        let restored = harness.restore(&thread(project_id, &folder)).await;
        assert_eq!(restored, Ok(None));
        assert!(!is_there(&folder), "{folder}");
    }
    let folder = native(format!("{scratch}/2026-09-04-hello-89abcdef"));
    let restored = harness.restore(&thread("scratch", &folder)).await;
    assert_eq!(restored, Ok(None));
    assert_eq!(read_directory(&folder), Vec::<String>::new());
    // One that is there keeps its files.
    write(&native(format!("{folder}/notes.txt")), "mine\n");
    let restored = harness.restore(&thread("scratch", &folder)).await;
    assert_eq!(restored, Ok(None));
    assert_eq!(read(&native(format!("{folder}/notes.txt"))), "mine\n");
    assert_eq!(harness.calls(), Vec::<&str>::new());
}

#[cfg(unix)]
#[tokio::test]
async fn recreates_a_no_project_folder_at_the_target_of_a_symlinked_scratch() {
    let harness = harness().await;
    let target = native(format!("{}/visible-chats", harness.root));
    std::fs::create_dir(&target).unwrap();
    std::os::unix::fs::symlink(&target, native(format!("{}/scratch", harness.root))).unwrap();
    harness.create_project("scratch", &target).await;
    let folder = native(format!("{target}/thread"));
    let thread = WorktreeThread {
        project_id: "scratch".to_owned(),
        branch: None,
        ..harness.thread_at(&folder)
    };
    assert_eq!(harness.restore(&thread).await, Ok(None));
    assert!(is_there(&folder));
}

#[tokio::test]
async fn leaves_a_folder_that_still_holds_a_checkout_alone() {
    let harness = harness().await;
    write(
        &native(format!("{}/.git", harness.worktree)),
        "gitdir: /gone\n",
    );
    write(&native(format!("{}/work.txt", harness.worktree)), "mine\n");
    assert_eq!(harness.restore(&harness.thread()).await, Ok(None));
    assert_eq!(read_directory(&harness.worktree), [".git", "work.txt"]);
    assert_eq!(harness.calls(), Vec::<&str>::new());
}

#[tokio::test]
async fn leaves_a_path_outside_the_managed_worktrees_alone() {
    let harness = harness().await;
    let managed = dirname(&dirname(&harness.worktree));
    let elsewhere = native(format!("{}/elsewhere", harness.root));
    let unmanaged = [
        native(format!("{elsewhere}/feature")),
        managed.clone(),
        native(format!("{managed}/feature")),
        native(format!("{managed}/project/feature/nested")),
        native(format!("{managed}/project/../feature")),
    ];
    for path in &unmanaged {
        assert_eq!(harness.restore(&harness.thread_at(path)).await, Ok(None));
        assert!(!is_there(path), "{path}");
    }
    // A folder of files the user keeps there is not touched either.
    write(&native(format!("{elsewhere}/feature/work.txt")), "mine\n");
    let restored = harness.restore(&harness.thread_at(&unmanaged[0])).await;
    assert_eq!(restored, Ok(None));
    assert_eq!(read_directory(&unmanaged[0]), ["work.txt"]);
    assert_eq!(harness.calls(), Vec::<&str>::new());

    // The setting is read at every restore.
    remove_folder(&elsewhere);
    harness
        .settings
        .update(json!({ "worktreesDirectory": harness.root }));
    let recreated = harness.restore(&harness.thread_at(&unmanaged[0])).await;
    assert!(recreated.unwrap().is_some());
}

#[cfg(unix)]
#[tokio::test]
async fn leaves_a_managed_path_that_a_symlink_leads_out_of_alone() {
    let harness = harness().await;
    let outside = native(format!("{}/outside", harness.root));
    std::fs::create_dir(&outside).unwrap();
    let managed = dirname(&dirname(&harness.worktree));
    std::fs::create_dir(&managed).unwrap();
    std::os::unix::fs::symlink(&outside, native(format!("{managed}/project"))).unwrap();
    assert_eq!(harness.restore(&harness.thread()).await, Ok(None));
    assert_eq!(read_directory(&outside), Vec::<String>::new());
}

#[cfg(unix)]
#[tokio::test]
async fn leaves_dot_dot_after_a_symlink_inside_the_managed_folder_alone() {
    let harness = harness().await;
    let managed = dirname(&dirname(&harness.worktree));
    let heads = format!("{}/.git/refs/heads", harness.project);
    std::fs::create_dir_all(format!("{managed}/project/x")).unwrap();
    std::os::unix::fs::symlink(&heads, format!("{managed}/project/x/link")).unwrap();
    // Git follows `link` before it applies `..`, so this is a folder in the project's `.git`.
    let path = format!("{managed}/project/x/link/../../new-worktree");
    assert_eq!(harness.restore(&harness.thread_at(&path)).await, Ok(None));
    assert_eq!(harness.calls(), Vec::<&str>::new());
    assert!(!is_there(&format!("{}/.git/new-worktree", harness.project)));
    assert_eq!(read_directory(&format!("{managed}/project")), ["x"]);
}

#[cfg(unix)]
#[tokio::test]
async fn recreates_a_worktree_at_the_real_path_of_a_symlinked_managed_folder() {
    let harness = harness().await;
    let managed = dirname(&dirname(&harness.worktree));
    let real = format!("{}/real-worktrees", harness.root);
    std::fs::create_dir(&real).unwrap();
    std::os::unix::fs::symlink(&real, &managed).unwrap();
    let path = format!("{real}/project/feature");
    let recreated = harness.restore(&harness.thread_at(&path)).await;
    assert_eq!(recreated.unwrap().unwrap().worktree_path, path);
    assert!(is_there(&format!("{path}/README.md")));
}

#[tokio::test]
async fn does_nothing_for_a_project_that_is_gone() {
    let harness = harness().await;
    let thread = WorktreeThread {
        project_id: "unknown".to_owned(),
        ..harness.thread()
    };
    assert_eq!(harness.restore(&thread).await, Ok(None));
    assert!(!is_there(&harness.worktree));
    assert_eq!(harness.calls(), Vec::<&str>::new());
}

#[tokio::test]
async fn checks_out_the_threads_branch_when_it_is_still_there() {
    let harness = harness().await;
    // Git still lists the worktree whose folder was deleted, until it is pruned.
    let add = [
        "worktree",
        "add",
        "--quiet",
        "-b",
        BRANCH,
        &harness.worktree,
    ];
    git(&harness.project, &add);
    let work = commit(&harness.worktree, "work.txt", "work\n");
    remove_folder(&harness.worktree);
    assert_eq!(harness.recreated_at().await, work);
    assert_eq!(
        harness.calls(),
        ["pruneWorktrees", "listLocalBranchNames", "createWorktree"]
    );
}

#[tokio::test]
async fn starts_a_deleted_branch_from_where_it_was_pushed() {
    let harness = harness().await;
    harness.add_remote();
    git(&harness.project, &["switch", "--quiet", "--create", BRANCH]);
    let pushed = commit(&harness.project, "work.txt", "work\n");
    git(&harness.project, &["push", "--quiet", "origin", BRANCH]);
    git(&harness.project, &["switch", "--quiet", "main"]);
    git(&harness.project, &["branch", "--quiet", "-D", BRANCH]);
    assert_eq!(harness.recreated_at().await, pushed);
    assert!(!harness.calls().contains(&"localStatus"));
}

#[tokio::test]
async fn starts_a_branch_that_is_nowhere_from_the_projects_current_branch() {
    let harness = harness().await;
    harness.add_remote();
    git(
        &harness.project,
        &["switch", "--quiet", "--create", "develop"],
    );
    let current = commit(&harness.project, "develop.txt", "develop\n");
    assert_eq!(harness.recreated_at().await, current);
    assert_eq!(
        harness.calls(),
        [
            "pruneWorktrees",
            "listLocalBranchNames",
            "resolvePrimaryRemoteName",
            "hasCommit",
            "invalidateLocalStatus",
            "localStatus",
            "createWorktree"
        ]
    );
}

#[tokio::test]
async fn starts_from_the_remotes_default_branch_when_the_project_is_detached() {
    let harness = harness().await;
    let pushed = harness.add_remote();
    git(&harness.project, &["switch", "--quiet", "--detach"]);
    assert_eq!(harness.recreated_at().await, pushed);
    // The thread's branch does not track the default branch.
    let key = format!("branch.{BRANCH}.merge");
    let args = ["config", "--default", "none", "--get", &key];
    assert_eq!(git(&harness.project, &args), "none");
}

#[tokio::test]
async fn starts_from_head_when_the_project_is_detached_and_has_no_remote() {
    let harness = harness().await;
    git(&harness.project, &["switch", "--quiet", "--detach"]);
    let head = commit(&harness.project, "detached.txt", "detached\n");
    assert_eq!(harness.recreated_at().await, head);
}

#[tokio::test]
async fn says_so_when_there_is_no_commit_to_start_from() {
    let harness = harness().await;
    let head = native(format!("{}/.git/HEAD", harness.project));
    std::fs::write(head, format!("{}\n", "1".repeat(40))).unwrap();
    let error = harness.restore(&harness.thread()).await.unwrap_err();
    assert_eq!(error.tag(), "WorktreeRecreateNoBaseError");
    assert_eq!(
        error.message(),
        format!(
            "Could not recreate branch '{BRANCH}' at {}: the project workspace has no commit to start it from.",
            harness.worktree
        )
    );
    assert!(!is_there(&harness.worktree));
}

#[tokio::test]
async fn reports_git_refusing_the_worktree() {
    let harness = harness().await;
    git(&harness.project, &["switch", "--quiet", "--create", BRANCH]);
    let error = harness.restore(&harness.thread()).await.unwrap_err();
    assert_eq!(
        error.message(),
        format!(
            "Could not recreate the worktree for branch '{BRANCH}' at {}.",
            harness.worktree
        )
    );
    let WorktreeRestoreError::Recreate(error) = error else {
        panic!("Git refused: {error:?}");
    };
    assert_eq!(error.cause["_tag"], "GitCommandError");
}

#[cfg(unix)]
#[tokio::test]
async fn clears_a_folder_of_leftovers_and_keeps_the_folder_itself() {
    use std::os::unix::fs::MetadataExt;
    let harness = harness().await;
    write(
        &native(format!("{}/node_modules/a/index.js", harness.worktree)),
        "a\n",
    );
    let shared = native(format!("{}/shared-cache", harness.root));
    write(&native(format!("{shared}/kept.txt")), "kept\n");
    std::os::unix::fs::symlink(&shared, native(format!("{}/.next", harness.worktree))).unwrap();
    let inode = std::fs::metadata(&harness.worktree).unwrap().ino();
    harness.recreated_at().await;
    assert_eq!(read_directory(&harness.worktree), [".git", "README.md"]);
    assert_eq!(std::fs::metadata(&harness.worktree).unwrap().ino(), inode);
    // A link goes, never what it points at.
    assert_eq!(read(&native(format!("{shared}/kept.txt"))), "kept\n");
}

#[tokio::test]
async fn a_folder_counts_as_leftovers_only_without_anything_else() {
    let harness = harness().await;
    let folder = &harness.worktree;
    std::fs::create_dir_all(folder).unwrap();
    assert!(is_leftover_folder(folder).unwrap());
    write(&native(format!("{folder}/node_modules/a/index.js")), "a\n");
    assert!(is_leftover_folder(folder).unwrap());
    write(
        &native(format!("{folder}/.next")),
        "a file, not a build folder\n",
    );
    assert!(!is_leftover_folder(folder).unwrap());
    std::fs::remove_file(native(format!("{folder}/.next"))).unwrap();
    write(&native(format!("{folder}/work.txt")), "mine\n");
    assert!(!is_leftover_folder(folder).unwrap());
    // What came in after the check is not cleared with the leftovers.
    clear_leftovers(folder).unwrap();
    assert_eq!(read_directory(folder), ["work.txt"]);
    std::fs::remove_file(native(format!("{folder}/work.txt"))).unwrap();
    write(&native(format!("{folder}/.git")), "gitdir: /gone\n");
    assert!(!is_leftover_folder(folder).unwrap());
    assert!(is_leftover_folder(&native(format!("{folder}/missing"))).is_err());
}

#[tokio::test]
async fn finishes_a_stopped_removal_and_gives_the_next_turn_a_complete_checkout() {
    let harness = harness().await;
    harness.recreated_at().await;
    let trash = native(format!("{}.trash-000001", harness.worktree));
    std::fs::rename(&harness.worktree, &trash).unwrap();
    // The part of the checkout a removal deleted before it stopped.
    std::fs::remove_file(native(format!("{trash}/README.md"))).unwrap();
    let recreated = harness.restore(&harness.thread()).await.unwrap().unwrap();
    assert_eq!(recreated.worktree_path, harness.worktree);
    assert_eq!(read_directory(&harness.worktree), [".git", "README.md"]);
    assert_eq!(
        read(&native(format!("{}/README.md", harness.worktree))),
        "readme\n"
    );
    assert_eq!(git(&harness.worktree, &["status", "--porcelain"]), "");
    assert_eq!(harness.beside(), ["feature"]);
}

#[tokio::test]
async fn sets_a_folder_with_other_files_aside_while_its_worktree_is_recreated() {
    let harness = harness_with(
        TestTaskFolders::default(),
        Some(Box::new(|worktree| {
            Box::pin(async move {
                let beside = read_directory(&dirname(&worktree));
                assert_eq!(beside.len(), 1, "{beside:?}");
                assert!(beside[0].starts_with(".t3-replaced-"), "{beside:?}");
                let aside = native(format!("{}/{}/folder", dirname(&worktree), beside[0]));
                assert_eq!(
                    read(&native(format!("{aside}/apps/web/index.ts"))),
                    "tracked\n"
                );
                Ok(())
            })
        })),
    )
    .await;
    write(
        &native(format!("{}/apps/web/index.ts", harness.worktree)),
        "tracked\n",
    );
    harness.recreated_at().await;
    assert_eq!(read_directory(&harness.worktree), [".git", "README.md"]);
    assert_eq!(harness.beside(), ["feature"]);
}

/// Leaves half a checkout behind, then does what `then` does.
fn half_a_checkout(
    then: impl Fn() -> BoxFuture<'static, Result<(), Value>> + Send + Sync + 'static,
) -> BeforeCreate {
    Box::new(move |worktree| {
        write(&native(format!("{worktree}/README.md")), "half\n");
        write(&native(format!("{worktree}/half.txt")), "half\n");
        then()
    })
}

#[tokio::test]
async fn puts_the_folder_back_when_the_recreate_fails_part_way() {
    let failure = json!({ "_tag": "GitCommandError", "detail": "disk full" });
    let failing = failure.clone();
    let harness = harness_with(
        TestTaskFolders::default(),
        Some(half_a_checkout(move || {
            let failing = failing.clone();
            Box::pin(async { Err(failing) })
        })),
    )
    .await;
    write(&native(format!("{}/work.txt", harness.worktree)), "mine\n");
    let error = harness.restore(&harness.thread()).await.unwrap_err();
    let expected = WorktreeRecreateError {
        worktree_path: harness.worktree.clone(),
        branch: BRANCH.to_owned(),
        cause: failure,
    };
    assert_eq!(error, WorktreeRestoreError::Recreate(expected));
    assert_eq!(read_directory(&harness.worktree), ["work.txt"]);
    assert_eq!(
        read(&native(format!("{}/work.txt", harness.worktree))),
        "mine\n"
    );
    assert_eq!(harness.beside(), ["feature"]);
}

#[tokio::test]
async fn puts_the_folder_back_when_the_restore_is_dropped() {
    let checking_out = Arc::new(Notify::new());
    let reached = Arc::clone(&checking_out);
    let harness = harness_with(
        TestTaskFolders::default(),
        Some(half_a_checkout(move || {
            reached.notify_one();
            Box::pin(std::future::pending())
        })),
    )
    .await;
    write(&native(format!("{}/work.txt", harness.worktree)), "mine\n");
    let restoring = tokio::spawn({
        let service = layer_thread_worktree_restore(Arc::clone(&harness.restore));
        let thread = harness.thread();
        async move { service.restore(&thread).await }
    });
    checking_out.notified().await;
    assert!(!is_there(&native(format!("{}/work.txt", harness.worktree))));
    restoring.abort();
    assert!(restoring.await.unwrap_err().is_cancelled());
    // Back already when the next one gets the lease.
    let files = with_workspace_lease(&harness.worktree, async {
        read_directory(&harness.worktree)
    });
    assert_eq!(files.await, ["work.txt"]);
}

#[cfg(unix)]
#[tokio::test]
async fn keeps_the_folder_set_aside_when_it_cannot_be_put_back() {
    use std::os::unix::fs::PermissionsExt;
    let set_writable = |folder: &str, writable: bool| {
        let mode = if writable { 0o755 } else { 0o555 };
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    let harness = harness_with(
        TestTaskFolders::default(),
        Some(Box::new(move |worktree| {
            set_writable(&dirname(&worktree), false);
            Box::pin(async { Err(json!({ "_tag": "GitCommandError" })) })
        })),
    )
    .await;
    write(&native(format!("{}/work.txt", harness.worktree)), "mine\n");
    let error = harness.restore(&harness.thread()).await.unwrap_err();
    let parent = dirname(&harness.worktree);
    set_writable(&parent, true);
    assert_eq!(error.tag(), "WorktreeRecreateError");
    let beside = harness.beside();
    assert_eq!(beside.len(), 1, "{beside:?}");
    let kept = native(format!("{parent}/{}/folder/work.txt", beside[0]));
    assert_eq!(read(&kept), "mine\n");
}

#[cfg(unix)]
#[tokio::test]
async fn leaves_nothing_behind_when_the_folder_cannot_be_set_aside() {
    let harness = harness().await;
    std::fs::create_dir_all(dirname(&harness.worktree)).unwrap();
    // Missing by now: the rename is what fails.
    let failure = harness
        .restore
        .recreate_aside(&harness.project, &harness.worktree, BRANCH);
    let Err(RecreateCause::Other(Value::String(cause))) = failure.await else {
        panic!("there was no folder to set aside");
    };
    assert!(cause.contains("No such file or directory"), "{cause}");
    assert_eq!(harness.beside(), Vec::<String>::new());
    assert_eq!(harness.calls(), Vec::<&str>::new());
}

/// A task folder in `root` whose one repository is `project`.
fn task_folder(root: &str) -> TaskFolder {
    TaskFolder {
        root: native(format!("{root}/worktrees/project/feature")),
        project_id: "project".to_owned(),
        project_root: native(format!("{root}/project")),
        anchor: native(format!("{root}/project")),
        project_path: native(format!("{root}/worktrees/project/feature/project")),
        project_is_worktree: false,
        repositories: vec![TaskFolderRepository {
            repository_path: native(format!("{root}/project")),
            worktree_path: native(format!("{root}/worktrees/project/feature/api")),
            name: "api".to_owned(),
        }],
    }
}

/// A harness whose worktree is a task folder.
async fn task_folder_harness(restore_fails: Option<Value>) -> Harness {
    let plain = harness().await;
    let task_folders = Arc::new(TestTaskFolders {
        folder: Some(Ok(task_folder(&plain.root))),
        restore_fails,
        ..Default::default()
    });
    let restore = make_restore_missing_worktree(RestoreMissingWorktreeDeps {
        git_workflow: Arc::clone(&plain.git) as Arc<dyn GitWorkflow>,
        projects: Arc::clone(&plain.projects),
        task_folders: Arc::clone(&task_folders) as Arc<dyn TaskFolders>,
        server_settings: Arc::clone(&plain.settings) as Arc<dyn ServerSettingsService>,
        base_dir: plain.root.clone(),
        worktrees_dir: native(format!("{}/worktrees", plain.root)),
        home_directory: "/nonexistent".to_owned(),
    });
    Harness {
        task_folders,
        restore: Arc::new(restore),
        ..plain
    }
}

#[tokio::test]
async fn recreates_the_missing_checkouts_of_a_task_folder() {
    let harness = task_folder_harness(None).await;
    let checkout = native(format!("{}/api", harness.worktree));
    write(
        &native(format!("{checkout}/node_modules/a/index.js")),
        "a\n",
    );
    // A task folder is restored even when the thread's own folder is there.
    assert_eq!(harness.restore(&harness.thread()).await, Ok(None));
    assert_eq!(read_directory(&checkout), [".git", "README.md"]);
    assert_eq!(git(&checkout, &["branch", "--show-current"]), BRANCH);
    let origin = |access: Value| Some(json!({ "sessionId": "session", "access": access }));
    for link_origin in [origin(json!("full-access")), origin(json!("read-only"))] {
        remove_folder(&checkout);
        let thread = WorktreeThread {
            link_origin,
            ..harness.thread()
        };
        assert_eq!(harness.restore(&thread).await, Ok(None));
    }
    // An origin stamped before access was recorded stays fenced.
    assert_eq!(
        project_commands_for_link(Some(&json!({ "sessionId": "session" }))),
        ProjectCommands::RequestNotPermitted
    );
    let branch = BRANCH.to_owned();
    assert_eq!(
        *harness.task_folders.restored.lock().unwrap(),
        [
            (branch.clone(), ProjectCommands::Permitted),
            (branch.clone(), ProjectCommands::Permitted),
            (branch, ProjectCommands::RequestNotPermitted),
        ]
    );
}

#[tokio::test]
async fn names_the_threads_folder_when_a_task_folder_is_not_restored() {
    // Files a user keeps in a checkout's place are not cleared: Git refuses the folder.
    let harness = task_folder_harness(None).await;
    let kept = native(format!("{}/api/work.txt", harness.worktree));
    write(&kept, "mine\n");
    let error = harness.restore(&harness.thread()).await.unwrap_err();
    let WorktreeRestoreError::Recreate(error) = error else {
        panic!("Git refused: {error:?}");
    };
    assert_eq!(error.worktree_path, harness.worktree);
    assert_eq!(error.cause["_tag"], "GitCommandError");
    assert_eq!(read(&kept), "mine\n");

    let failure = json!({ "_tag": "TaskFolderError" });
    let harness = task_folder_harness(Some(failure.clone())).await;
    let error = harness.restore(&harness.thread()).await.unwrap_err();
    let expected = WorktreeRecreateError {
        worktree_path: harness.worktree.clone(),
        branch: BRANCH.to_owned(),
        cause: failure,
    };
    assert_eq!(error, WorktreeRestoreError::Recreate(expected));

    // A repository without a commit keeps its own error, with the checkout's own path.
    let harness = task_folder_harness(None).await;
    let head = native(format!("{}/.git/HEAD", harness.project));
    std::fs::write(head, format!("{}\n", "1".repeat(40))).unwrap();
    let error = harness.restore(&harness.thread()).await.unwrap_err();
    let expected = WorktreeRecreateNoBaseError {
        worktree_path: native(format!("{}/api", harness.worktree)),
        branch: BRANCH.to_owned(),
    };
    assert_eq!(error, WorktreeRestoreError::NoBase(expected));
}

#[tokio::test]
async fn goes_on_as_a_plain_worktree_when_task_folders_cannot_be_read() {
    let task_folders = TestTaskFolders {
        folder: Some(Err(json!({ "_tag": "TaskFolderError" }))),
        ..Default::default()
    };
    let harness = harness_with(task_folders, None).await;
    harness.recreated_at().await;
}

#[tokio::test]
async fn restores_a_missing_worktree_before_a_send_only_under_the_workspace_lease() {
    let harness = harness().await;
    let service = layer_thread_worktree_restore(Arc::clone(&harness.restore));
    let thread = harness.thread();
    let mut restoring = std::pin::pin!(service.restore(&thread));
    let asked = || harness.task_folders.asked.lock().unwrap().len();
    let holds = async {
        assert!(futures::poll!(restoring.as_mut()).is_pending());
        assert_eq!(asked(), 0);
    };
    with_workspace_lease(&path_resolve(&[&harness.worktree]), holds).await;
    assert_eq!(restoring.await, Ok(()));
    assert_eq!(asked(), 1);
    let recreated = service.take_recreated("thread").unwrap();
    assert_eq!(recreated.worktree_path, harness.worktree);
    assert_eq!(service.take_recreated("thread"), None);
}

#[tokio::test]
async fn concurrent_restores_recreate_the_worktree_once_and_hand_it_out_once() {
    let harness = harness().await;
    let service = layer_thread_worktree_restore(Arc::clone(&harness.restore));
    let thread = harness.thread();
    // The lease is on the resolved path.
    let alias = harness.thread_at(&native(format!("{}/", harness.worktree)));
    let (first, second) = tokio::join!(service.restore(&thread), service.restore(&alias));
    assert_eq!((first, second), (Ok(()), Ok(())));
    let created = harness.calls().into_iter();
    assert_eq!(created.filter(|call| *call == "createWorktree").count(), 1);
    let recreated = service.take_recreated("thread").unwrap();
    assert_eq!(recreated.worktree_path, harness.worktree);
    assert_eq!(service.take_recreated("thread"), None);

    let without = WorktreeThread {
        worktree_path: None,
        ..harness.thread()
    };
    assert_eq!(service.restore(&without).await, Ok(()));
    assert_eq!(service.take_recreated("thread"), None);
}

#[tokio::test]
async fn a_terminal_recovers_only_inside_its_threads_worktree() {
    let harness = harness().await;
    let thread = harness.thread();
    let without = WorktreeThread {
        worktree_path: None,
        ..thread.clone()
    };
    let get_thread_shell: GetThreadShell = Arc::new(move |thread_id| {
        let shell = match thread_id.as_str() {
            "thread" => Ok(Some(thread.clone())),
            "without" => Ok(Some(without.clone())),
            "failing" => Err(json!({ "_tag": "ControlReadError" })),
            _ => Ok(None),
        };
        Box::pin(async { shell })
    });
    let launch = make_prepare_terminal_launch(Arc::clone(&harness.restore), get_thread_shell);
    let nested = native(format!("{}/apps/web", harness.worktree));
    for (thread_id, cwd) in [
        ("without", None),
        ("failing", None),
        ("unknown", None),
        ("thread", Some(harness.project.as_str())),
        ("thread", Some(&format!("{}-2", harness.worktree))),
    ] {
        let prepared = launch.prepare(thread_id, cwd).await;
        assert!(prepared.is_none(), "{thread_id} {cwd:?}");
    }
    for cwd in [None, Some(harness.worktree.as_str()), Some(&nested)] {
        let prepared = launch.prepare("thread", cwd).await.unwrap();
        assert_eq!(prepared.worktree_path, harness.worktree);
    }
    let prepared = launch.prepare("thread", Some(&nested)).await.unwrap();
    assert!(prepared.recover().await);
    assert!(is_there(&native(format!("{}/README.md", harness.worktree))));

    // A recovery that fails keeps the launch's own error.
    remove_folder(&harness.worktree);
    git(&harness.project, &["worktree", "prune"]);
    git(&harness.project, &["switch", "--quiet", BRANCH]);
    assert!(!prepared.recover().await);
}

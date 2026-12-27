#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! Port of `apps/server/src/project/ManagedProjectFolders.test.ts`.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::future::join_all;
use ortres_orchestration::command_receipt_store::ProjectCommandReceiptV2;
use ortres_orchestration::event_sink::EventSinkWriteError;
use ortres_orchestration::event_sink::sql_context::SqlEventSink;
use ortres_orchestration::event_sink::write_effect::{
    CommitCommandInput, CommitCommandResult, CommitProjectCommandInput, CommitProjectCommandResult,
    CommitRejectedProjectCommandInput,
};
use pretty_assertions::assert_eq;
use serde_json::json;
use tokio::sync::Notify;

use super::super::project_service::test_fixture::{Fixture, git, native, temp_directory};
use super::super::project_service::{ProjectEventSink, ProjectServiceDeps, make as make_projects};
use super::*;
use crate::device::device_service::test_hosts::Logged;
use crate::owned_tables::testing::tables;
use crate::test_git_workflow::{TestGitWorkflow, execute};
use crate::vcs_driver_registry::{VcsError, VcsProcessErrorContext, VcsProcessRun, vcs_process};

/// `GitVcsDriver` over the Git at `program`, with `env` as the host's environment.
struct RealGit {
    program: &'static str,
    env: Vec<(String, String)>,
}

impl ProjectRepositoryGit for RealGit {
    fn read_config_value<'a>(
        &'a self,
        cwd: &'a str,
        key: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, Value>> {
        Box::pin(async move {
            let args = ["config", "--get", key].map(str::to_owned).to_vec();
            let mut run = GitRun::new("GitVcsDriver.readConfigValue", cwd, args);
            run.allow_non_zero_exit = true;
            let value = self.execute(run).await?.stdout.trim().to_owned();
            Ok((!value.is_empty()).then_some(value))
        })
    }

    fn execute<'a>(&'a self, mut run: GitRun<'a>) -> BoxFuture<'a, Result<GitResult, Value>> {
        run.env.extend(self.env.iter().cloned());
        Box::pin(execute(self.program, run))
    }
}

fn environment(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    (pairs.iter())
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

/// `withGitEnv(TEST_IDENTITY, …)`, reading `config` instead of this machine's configuration.
fn with_identity(config: &str) -> Arc<RealGit> {
    Arc::new(RealGit {
        program: "git",
        env: environment(&[
            ("GIT_CONFIG_GLOBAL", config),
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_AUTHOR_NAME", "Test"),
            ("GIT_AUTHOR_EMAIL", "test@test.com"),
            ("GIT_COMMITTER_NAME", "Test"),
            ("GIT_COMMITTER_EMAIL", "test@test.com"),
        ]),
    })
}

struct Harness {
    _folder: tempfile::TempDir,
    base_dir: String,
    projects: Arc<ProjectService>,
    folders: Arc<ManagedProjectFolders>,
}

type MakeEventSink = fn(&Fixture) -> Arc<dyn ProjectEventSink>;

#[derive(Default)]
struct HarnessOptions {
    vcs_process: Option<VcsProcessRun>,
    git: Option<Arc<dyn ProjectRepositoryGit>>,
    event_sink: Option<MakeEventSink>,
}

fn harness_at(
    folder: tempfile::TempDir,
    base_dir: String,
    options: HarnessOptions,
) -> (Harness, Fixture) {
    let fixture = Fixture::new();
    fixture.set_time("2026-09-04T12:00:00.000Z");
    let event_sink = match options.event_sink {
        Some(event_sink) => event_sink(&fixture),
        None => Arc::clone(&fixture.deps.event_sink),
    };
    let projects = Arc::new(make_projects(ProjectServiceDeps {
        event_sink,
        normalize_workspace_root: {
            let paths = crate::workspace_paths::make("/nonexistent".to_owned());
            Arc::new(move |root, create| paths.normalize_workspace_root(root, create))
        },
        ..fixture.deps.clone()
    }));
    let worktrees_dir = native(format!("{base_dir}/worktrees"));
    let run = options.vcs_process.unwrap_or_else(vcs_process);
    let folders = make(ManagedProjectFoldersDeps {
        base_dir: base_dir.clone(),
        git_workflow: Arc::new(TestGitWorkflow::over(run, &worktrees_dir)),
        git: options.git.unwrap_or_else(|| with_identity("/dev/null")),
        projects: Arc::clone(&projects),
        now: Arc::clone(&fixture.deps.now),
    });
    let harness = Harness {
        _folder: folder,
        base_dir,
        projects,
        folders: Arc::new(folders),
    };
    (harness, fixture)
}

/// `withScratch`.
fn harness(options: HarnessOptions) -> Harness {
    let (folder, base_dir) = temp_directory("t3-managed-folders-");
    harness_at(folder, base_dir, options).0
}

fn thread_input(project_id: &str, thread_id: &str, text: &str) -> FolderForThreadInput {
    FolderForThreadInput {
        project_id: project_id.to_owned(),
        thread_id: thread_id.to_owned(),
        text: text.to_owned(),
    }
}

fn exists(path: &str) -> bool {
    Path::new(path).exists()
}

fn read_directory(path: &str) -> Vec<String> {
    let mut names: Vec<_> = (std::fs::read_dir(path).unwrap())
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn offers_nothing_and_says_why_once_when_the_data_dir_sits_inside_a_git_checkout() {
    let (folder, checkout) = temp_directory("t3-scratch-repo-");
    git(&checkout, &["init", "--quiet"]);
    let base_dir = native(format!("{checkout}/.t3"));
    std::fs::create_dir(&base_dir).unwrap();
    let repository_root = git(&base_dir, &["rev-parse", "--show-toplevel"]);
    let logged = Logged::default();
    let _subscriber = tracing::subscriber::set_default(logged.clone());
    let (harness, _fixture) = harness_at(folder, base_dir.clone(), HarnessOptions::default());
    let scratch = &harness.folders;
    assert_eq!(scratch.scratch_root().await, None);
    assert!(!scratch.is_scratch_project("project:any").await);
    let failure = scratch.ensure_scratch_project().await.unwrap_err();
    assert_eq!(failure.tag(), "ScratchUnavailableError");
    assert!(failure.message().contains(&base_dir));
    // The root prefixes the data dir, so it must appear on its own.
    assert!(
        (failure.message().replace(&base_dir, "")).contains(&repository_root),
        "{}",
        failure.message()
    );
    scratch.ensure_scratch_project().await.unwrap_err();
    let warnings = logged.0.lock().unwrap().clone();
    assert_eq!(warnings.matches("Threads without a project").count(), 1);
    assert!(warnings.contains(&base_dir));
}

fn vcs_context(input: &crate::vcs_driver_registry::VcsProcessInput) -> Box<VcsProcessErrorContext> {
    Box::new(VcsProcessErrorContext {
        operation: input.operation.to_owned(),
        command: input.command.clone(),
        cwd: input.cwd.clone(),
        argument_count: None,
    })
}

#[tokio::test]
async fn offers_a_scratch_folder_when_git_is_not_installed() {
    let harness = harness(HarnessOptions {
        vcs_process: Some(Arc::new(|input| {
            let error = VcsError::ProcessSpawn {
                context: vcs_context(&input),
                not_found: true,
                cause: format!("spawn {}", input.command),
            };
            Box::pin(async { Err(error) })
        })),
        ..Default::default()
    });
    let root = native(format!("{}/scratch", harness.base_dir));
    assert_eq!(harness.folders.scratch_root().await, Some(root));
}

#[tokio::test]
async fn offers_the_scratch_folder_once_a_git_check_that_timed_out_is_asked_again() {
    let real = vcs_process();
    let timed_out = AtomicBool::new(false);
    let harness = harness(HarnessOptions {
        vcs_process: Some(Arc::new(move |input| {
            if timed_out.swap(true, Ordering::SeqCst) {
                return real(input);
            }
            let error = VcsError::ProcessTimeout {
                context: vcs_context(&input),
                timeout_ms: 5_000,
            };
            Box::pin(async { Err(error) })
        })),
        ..Default::default()
    });
    assert_eq!(harness.folders.scratch_root().await, None);
    let root = native(format!("{}/scratch", harness.base_dir));
    assert_eq!(harness.folders.scratch_root().await, Some(root));
}

#[tokio::test]
async fn creates_one_scratch_project_even_for_concurrent_first_requests() {
    let harness = harness(HarnessOptions::default());
    let scratch = &harness.folders;
    let racers = join_all((0..8).map(|_| scratch.ensure_scratch_project())).await;
    let again = scratch.ensure_scratch_project().await.unwrap();
    for racer in racers {
        assert_eq!(racer.unwrap(), again);
    }
    let snapshot = harness.projects.snapshot().await.unwrap();
    let root = scratch.scratch_root().await.unwrap();
    let scratch_projects: Vec<_> = (snapshot.projects.iter())
        .filter(|project| project.workspace_root == root)
        .collect();
    assert_eq!(scratch_projects.len(), 1);
    assert_eq!(scratch_projects[0].title, "No project");
    assert_eq!(
        json!(scratch_projects[0].project_icon),
        json!({ "kind": "lucide", "name": "message-square-dashed", "color": "gray" })
    );
}

#[tokio::test]
async fn recreates_the_scratch_folder_after_it_is_deleted() {
    let harness = harness(HarnessOptions::default());
    let scratch = &harness.folders;
    let project = scratch.ensure_scratch_project().await.unwrap();
    let root = scratch.scratch_root().await.unwrap();
    std::fs::remove_dir_all(&root).unwrap();
    assert_eq!(scratch.ensure_scratch_project().await.unwrap(), project);
    assert!(exists(&root));

    std::fs::remove_dir_all(&root).unwrap();
    let input = thread_input(&project.project_id, "thread-after-delete", "Still works");
    let folder = scratch.folder_for_thread(input).await.unwrap();
    assert!(exists(&folder.unwrap()));
}

#[tokio::test]
async fn gives_each_scratch_thread_its_own_folder_named_from_its_message() {
    let harness = harness(HarnessOptions::default());
    let scratch = &harness.folders;
    let project_id = scratch.ensure_scratch_project().await.unwrap().project_id;
    let root = scratch.scratch_root().await.unwrap();
    let folder_for = async |thread_id: &str, text: &str| {
        let input = thread_input(&project_id, thread_id, text);
        scratch.folder_for_thread(input).await.unwrap().unwrap()
    };
    let name_of = |folder: &str| {
        let (parent, name) = folder.rsplit_once(std::path::MAIN_SEPARATOR).unwrap();
        assert_eq!(parent, root);
        name.to_owned()
    };
    let text = "Convert these PNGs to WebP, please!";
    let folders = [
        folder_for("thread:a:0123456789abcdef", text).await,
        folder_for("thread:b:0123456789abcdef", text).await,
        folder_for("thread:b0123456789abcdef", text).await,
    ];
    assert_eq!(BTreeSet::from(folders.clone()).len(), 3);
    for folder in &folders {
        let name = name_of(folder);
        assert!(
            name.starts_with("2026-09-04-convert-these-pngs-to-webp-"),
            "{name}"
        );
        assert!(exists(folder));
    }
    // The last eight characters of the id, then all of it, then a random suffix.
    assert!(folders[0].ends_with("-webp-89abcdef"), "{}", folders[0]);
    let full = "-webp-threadb0123456789abcdef";
    assert!(folders[1].ends_with(full), "{}", folders[1]);
    let suffix = folders[2].rsplit_once(full).unwrap().1;
    assert_eq!(suffix.len(), 9, "{suffix}");

    let pasted = format!("{}../../etc", "word ".repeat(10_000));
    let pasted = name_of(&folder_for("thread-pasted", &pasted).await);
    assert!(pasted.len() <= 80, "{pasted}");
    let accented = name_of(&folder_for("thread-diacritics", "tìm kiếm skill").await);
    assert!(
        accented.starts_with("2026-09-04-tim-kiem-skill-"),
        "{accented}"
    );
}

#[tokio::test]
async fn leaves_threads_in_other_projects_alone() {
    let harness = harness(HarnessOptions::default());
    let scratch = &harness.folders;
    let scratch_id = scratch.ensure_scratch_project().await.unwrap().project_id;
    let other = harness.projects.create(ProjectCreateInput {
        command_id: "command:other".to_owned(),
        project_id: "project:other".to_owned(),
        title: "Other".to_owned(),
        workspace_root: native(format!("{}/other", harness.base_dir)),
        create_workspace_root_if_missing: Some(true),
        ..Default::default()
    });
    let other = other.await.unwrap();
    let input = thread_input(&other.id, "thread-other", "Hello");
    assert_eq!(scratch.folder_for_thread(input).await.unwrap(), None);
    let root = scratch.scratch_root().await.unwrap();
    assert_eq!(read_directory(&root), Vec::<String>::new());
    assert!(scratch.is_scratch_project(&scratch_id).await);
    assert!(!scratch.is_scratch_project(&other.id).await);
}

#[cfg(unix)]
#[tokio::test]
async fn still_knows_no_project_when_its_folder_is_the_target_of_a_symlinked_scratch() {
    let harness = harness(HarnessOptions::default());
    let scratch = &harness.folders;
    let root = scratch.scratch_root().await.unwrap();
    let target = native(format!("{}/visible-chats", harness.base_dir));
    std::fs::create_dir(&target).unwrap();
    std::os::unix::fs::symlink(&target, &root).unwrap();
    let project = scratch.ensure_scratch_project().await.unwrap();
    let updated = harness.projects.update(ProjectUpdateInput {
        command_id: "command:point-at-target".to_owned(),
        project_id: project.project_id.clone(),
        workspace_root: Some(target.clone()),
        ..Default::default()
    });
    updated.await.unwrap();

    assert!(scratch.is_scratch_project(&project.project_id).await);
    assert_eq!(scratch.ensure_scratch_project().await.unwrap(), project);
    assert_eq!(scratch.scratch_root().await, Some(target));
}

#[tokio::test]
async fn starts_a_named_project_as_a_committed_repository_and_suffixes_a_taken_name() {
    let (folder, base_dir) = temp_directory("t3-managed-folders-");
    let attributes = native(format!("{base_dir}/crlf.gitattributes"));
    let crlf_config = native(format!("{base_dir}/crlf.gitconfig"));
    std::fs::write(&attributes, "* text=auto eol=crlf\n").unwrap();
    for (key, value) in [
        ("core.safecrlf", "true"),
        ("core.attributesFile", &attributes),
    ] {
        git(&base_dir, &["config", "--file", &crlf_config, key, value]);
    }
    let options = HarnessOptions {
        git: Some(with_identity(&crlf_config)),
        ..Default::default()
    };
    let (harness, _fixture) = harness_at(folder, base_dir, options);
    let folders = &harness.folders;
    let root = native(format!("{}/projects", harness.base_dir));
    assert_eq!(folders.named_projects_root(), root);

    let first = folders.create_named_project("Pinball Stats".to_owned());
    let first = first.await.unwrap();
    let second = folders.create_named_project("pinball stats".to_owned());
    let second = second.await.unwrap();

    assert_eq!(
        first.workspace_root,
        native(format!("{root}/pinball-stats"))
    );
    assert_eq!(
        second.workspace_root,
        native(format!("{root}/pinball-stats-2"))
    );
    assert_eq!(first.commit_error, None);
    let project = harness.projects.get_by_id(&first.project_id, false).await;
    let project = project.unwrap().unwrap();
    assert_eq!(project.title, "Pinball Stats");
    assert_eq!(project.workspace_root, first.workspace_root);

    let read = |name: &str| {
        std::fs::read_to_string(native(format!("{}/{name}", first.workspace_root))).unwrap()
    };
    let readme = read("README.md");
    assert!(readme.contains("# Pinball Stats"), "{readme}");
    assert!(readme.contains("src=\"assets/icon.svg\""), "{readme}");
    let icon = read("assets/icon.svg");
    assert!(icon.contains(">PS</text>"), "{icon}");
    let git_output = |args: &[&str]| git(&first.workspace_root, args);
    assert_eq!(git_output(&["log", "--format=%s"]), "Initial commit");
    assert_eq!(git_output(&["rev-parse", "--abbrev-ref", "HEAD"]), "main");
    assert_eq!(git_output(&["status", "--porcelain"]), "");
}

#[tokio::test]
async fn gives_concurrent_named_projects_with_the_same_name_distinct_folders() {
    let harness = harness(HarnessOptions::default());
    let created = (0..4).map(|_| harness.folders.create_named_project("Race".to_owned()));
    let created: Vec<_> = (join_all(created).await.into_iter())
        .map(Result::unwrap)
        .collect();
    let roots: BTreeSet<_> = created.iter().map(|it| &it.workspace_root).collect();
    let ids: BTreeSet<_> = created.iter().map(|it| &it.project_id).collect();
    assert_eq!((roots.len(), ids.len()), (4, 4));
    let snapshot = harness.projects.snapshot().await.unwrap();
    for root in roots {
        assert!(
            (snapshot.projects.iter()).any(|project| project.workspace_root == *root),
            "{root}"
        );
    }
}

#[tokio::test]
async fn keeps_a_named_project_and_reports_why_when_git_cannot_commit() {
    let (folder, base_dir) = temp_directory("t3-managed-folders-");
    let config = native(format!("{base_dir}/no-identity.gitconfig"));
    std::fs::write(&config, "[user]\n\tuseConfigOnly = true\n").unwrap();
    let options = HarnessOptions {
        git: Some(Arc::new(RealGit {
            program: "git",
            env: environment(&[("GIT_CONFIG_GLOBAL", &config), ("GIT_CONFIG_NOSYSTEM", "1")]),
        })),
        ..Default::default()
    };
    let (harness, _fixture) = harness_at(folder, base_dir, options);
    let result = harness
        .folders
        .create_named_project("No Identity".to_owned());
    let result = result.await.unwrap();
    let commit_error = result.commit_error.unwrap_or_default();
    assert!(commit_error.contains("no name or email"), "{commit_error}");
    let project = harness.projects.get_by_id(&result.project_id, false).await;
    assert!(project.unwrap().is_some());
    assert!(exists(&native(format!(
        "{}/README.md",
        result.workspace_root
    ))));
    assert!(exists(&native(format!("{}/.git", result.workspace_root))));
}

#[tokio::test]
async fn says_git_is_not_installed_when_a_named_project_cannot_start_git() {
    let harness = harness(HarnessOptions {
        git: Some(Arc::new(RealGit {
            program: "/nonexistent/git",
            env: Vec::new(),
        })),
        ..Default::default()
    });
    let failure = harness
        .folders
        .create_named_project("T3Code Test".to_owned());
    assert_eq!(
        failure.await.unwrap_err().message(),
        "Git isn't installed on this machine. Install Git to create a project."
    );
    let left = read_directory(harness.folders.named_projects_root());
    assert_eq!(left, Vec::<String>::new());
}

#[tokio::test]
async fn keeps_a_folder_that_another_project_owns_when_the_create_conflicts() {
    let harness = harness(HarnessOptions::default());
    let folders = &harness.folders;
    let taken = native(format!("{}/taken", folders.named_projects_root()));
    let owner = harness.projects.create(ProjectCreateInput {
        command_id: "command:owner".to_owned(),
        project_id: "project:owner".to_owned(),
        title: "Owner".to_owned(),
        workspace_root: taken.clone(),
        create_workspace_root_if_missing: Some(true),
        ..Default::default()
    });
    owner.await.unwrap();
    std::fs::remove_dir_all(&taken).unwrap();

    let failure = folders.create_named_project("Taken".to_owned());
    let failure = failure.await.unwrap_err();

    assert_eq!(failure.tag(), "NamedProjectCreateError");
    assert_eq!(failure.message(), "Failed to create the project.");
    assert!(exists(&native(format!("{taken}/README.md"))));
    let owner = harness.projects.get_by_workspace_root(&taken, false).await;
    assert_eq!(owner.unwrap().unwrap().id, "project:owner");
    assert_eq!(read_directory(folders.named_projects_root()), ["taken"]);
}

/// Refuses every project commit: `ProjectService.create` answers `dispatch-project-command`. With
/// a sink, the commit is made and only its answer is lost.
struct StoreUnavailable(Option<Arc<SqlEventSink>>);

fn store_unavailable(command_id: String) -> EventSinkWriteError {
    EventSinkWriteError {
        event_count: 1,
        command_id: Some(command_id),
        cause: Some(json!("store unavailable")),
    }
}

impl ProjectEventSink for StoreUnavailable {
    fn commit_project_command(
        &self,
        input: CommitProjectCommandInput,
    ) -> BoxFuture<'_, Result<CommitProjectCommandResult, EventSinkWriteError>> {
        Box::pin(async {
            let command_id = input.command_id.clone();
            if let Some(sink) = &self.0 {
                sink.commit_project_command(input).await?;
            }
            Err(store_unavailable(command_id))
        })
    }

    fn commit_rejected_project_command(
        &self,
        input: CommitRejectedProjectCommandInput,
    ) -> BoxFuture<'_, Result<ProjectCommandReceiptV2, EventSinkWriteError>> {
        Box::pin(async { Err(store_unavailable(input.command_id)) })
    }

    fn commit_command(
        &self,
        input: CommitCommandInput,
    ) -> BoxFuture<'_, Result<CommitCommandResult, EventSinkWriteError>> {
        Box::pin(async { Err(store_unavailable(input.command_id)) })
    }
}

#[tokio::test]
async fn removes_the_folder_when_the_project_create_is_rejected_for_another_reason() {
    let harness = harness(HarnessOptions {
        event_sink: Some(|_| Arc::new(StoreUnavailable(None))),
        ..Default::default()
    });
    let failure = harness.folders.create_named_project("Rejected".to_owned());
    assert_eq!(failure.await.unwrap_err().tag(), "NamedProjectCreateError");
    let left = read_directory(harness.folders.named_projects_root());
    assert_eq!(left, Vec::<String>::new());
}

#[tokio::test]
async fn keeps_the_folder_when_the_project_exists_although_its_create_failed() {
    let harness = harness(HarnessOptions {
        event_sink: Some(|fixture| Arc::new(StoreUnavailable(Some(Arc::clone(&fixture.sink))))),
        ..Default::default()
    });
    let failure = harness.folders.create_named_project("Owned".to_owned());
    assert_eq!(failure.await.unwrap_err().tag(), "NamedProjectCreateError");
    let root = harness.folders.named_projects_root();
    let folder = native(format!("{root}/owned"));
    let owner = harness.projects.get_by_workspace_root(&folder, false);
    assert_eq!(owner.await.unwrap().unwrap().title, "Owned");
    assert_eq!(read_directory(root), ["owned"]);
}

/// Never finishes a command, and tells `scaffolding` once one started.
#[derive(Default)]
struct StuckGit {
    scaffolding: Notify,
}

impl ProjectRepositoryGit for StuckGit {
    fn read_config_value<'a>(
        &'a self,
        _cwd: &'a str,
        _key: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, Value>> {
        Box::pin(async { Ok(None) })
    }

    fn execute<'a>(&'a self, _run: GitRun<'a>) -> BoxFuture<'a, Result<GitResult, Value>> {
        self.scaffolding.notify_one();
        Box::pin(std::future::pending())
    }
}

#[tokio::test]
async fn removes_the_folder_when_the_create_is_cancelled_before_the_project_exists() {
    let stuck = Arc::new(StuckGit::default());
    let harness = harness(HarnessOptions {
        git: Some(Arc::clone(&stuck) as Arc<dyn ProjectRepositoryGit>),
        ..Default::default()
    });
    let folders = Arc::clone(&harness.folders);
    let creating = tokio::spawn(async move {
        let created = folders.create_named_project("Cancelled".to_owned());
        created.await.map(|_| ())
    });
    stuck.scaffolding.notified().await;
    let root = harness.folders.named_projects_root();
    assert_eq!(read_directory(root), ["cancelled"]);
    creating.abort();
    assert!(creating.await.unwrap_err().is_cancelled());

    assert_eq!(read_directory(root), Vec::<String>::new());
    assert_eq!(harness.projects.snapshot().await.unwrap().projects, []);
}

#[test]
fn describes_a_failed_first_commit() {
    let told = [
        (
            "\nAuthor identity unknown\n\n*** Please tell me who you are.\n",
            "Git has no name or email on this machine. Set user.name and user.email, then commit.",
        ),
        (
            "hint: a hook ran\nerror: gpg failed to sign the data \n\n",
            "error: gpg failed to sign the data",
        ),
        (" \n", "Git could not make the first commit."),
    ];
    for (stderr, message) in told {
        assert_eq!(describe_commit_failure(stderr), message);
    }
}

#[test]
fn draws_an_icon_from_any_typed_name() {
    // The colours are the ones Node picks for these names.
    for (name, background) in [
        ("Pinball Stats", "#4f46e5"),
        ("Đặt tên dự án 🎱", "#db2777"),
    ] {
        let icon = named_project_icon_svg(name);
        assert!(icon.contains(&format!("fill=\"{background}\"")), "{icon}");
    }
    for (name, initials, font_size) in [
        ("ß", ">SS</text>", "\"26\""),
        ("x", ">X</text>", "\"32\""),
        (" <> ", ">&lt;</text>", "\"32\""),
        ("  ", ">?</text>", "\"32\""),
        ("🎱", ">🎱</text>", "\"26\""),
    ] {
        let icon = named_project_icon_svg(name);
        assert!(icon.contains(initials), "{icon}");
        assert!(icon.contains(&format!("font-size={font_size}")), "{icon}");
    }
}

/// The recorded answers of `method`, below `base`, with `<root>/base` as Node's data folder.
fn recorded(method: &str, base: &str) -> Vec<Value> {
    let recorded = match method {
        "projects.ensureScratch" => {
            include_str!("../../../../../fixtures/golden/projects.ensureScratch/node.ndjson")
        }
        _ => include_str!("../../../../../fixtures/golden/projects.createNew/node.ndjson"),
    };
    (recorded.lines())
        .map(|line| {
            let mut case: Value = serde_json::from_str(line).unwrap();
            if let Some(root) = case["exit"]["ok"].get_mut("workspaceRoot") {
                let folder = root.as_str().unwrap().strip_prefix("<root>/base").unwrap();
                *root = json!(native(format!("{base}{folder}")));
            }
            case
        })
        .collect()
}

#[tokio::test]
async fn answers_the_recorded_requests_for_a_scratch_project_as_node_does() {
    let harness = harness(HarnessOptions::default());
    let mut ids = BTreeSet::new();
    for case in recorded("projects.ensureScratch", &harness.base_dir) {
        let answer = rpc::ensure_scratch(&harness.folders).await.unwrap();
        let id = answer["projectId"].as_str().unwrap().to_owned();
        assert_eq!(answer, json!({ "projectId": id }), "{}", case["name"]);
        assert_eq!(
            id.len(),
            case["exit"]["ok"]["projectId"].as_str().unwrap().len()
        );
        ids.insert(id);
    }
    assert_eq!(ids.len(), 1);
}

#[tokio::test]
async fn answers_the_recorded_requests_for_a_new_project_as_node_does() {
    let harness = harness(HarnessOptions::default());
    let cases = recorded("projects.createNew", &harness.base_dir);
    assert_eq!(cases.len(), 3);
    for case in cases {
        let name = rpc::read_name(&case["payload"]).expect("payload");
        let mut answer = rpc::create_new(&harness.folders, name).await.unwrap();
        // The id is new each time.
        assert_eq!(answer["projectId"].as_str().unwrap().len(), 36);
        answer["projectId"] = case["exit"]["ok"]["projectId"].clone();
        assert_eq!(answer, case["exit"]["ok"], "{}", case["name"]);
    }
}

#[tokio::test]
async fn a_scratch_project_that_cannot_be_made_fails_as_a_dispatch() {
    let (folder, checkout) = temp_directory("t3-scratch-repo-");
    git(&checkout, &["init", "--quiet"]);
    let (harness, _fixture) = harness_at(folder, checkout, HarnessOptions::default());
    let failure = harness.folders.ensure_scratch_project().await.unwrap_err();
    assert_eq!(
        rpc::ensure_scratch(&harness.folders).await,
        Err(ortres_protocol::Failure::Fail(json!({
            "_tag": "OrchestrationDispatchCommandError",
            "message": failure.message(),
            "cause": { "name": "ScratchUnavailableError", "message": failure.message() },
        })))
    );
}

/// The `cause` of a dispatch that failed with `message`.
fn dispatch_cause(answer: Result<Value, ortres_protocol::Failure>, message: &str) -> Value {
    let Err(ortres_protocol::Failure::Fail(mut error)) = answer else {
        panic!("{answer:?}");
    };
    let cause = error["cause"].take();
    assert_eq!(
        error,
        json!({ "_tag": "OrchestrationDispatchCommandError", "message": message, "cause": null })
    );
    assert_eq!(cause["message"], message);
    cause
}

#[tokio::test]
async fn a_folder_that_cannot_be_made_is_told_with_the_systems_error_behind_it() {
    let harness = harness(HarnessOptions::default());
    let folders = &harness.folders;
    let blocked = |folder: &str| {
        std::fs::write(folder, "a file").unwrap();
        json!({
            "name": "PlatformError",
            "message": format!("AlreadyExists: FileSystem.makeDirectory ({folder})"),
            "cause": {
                "name": "Error",
                "message": format!("EEXIST: file already exists, mkdir '{folder}'"),
            },
        })
    };
    let expected = blocked(&native(format!("{}/scratch", harness.base_dir)));
    let message = "Failed to create the folder for threads without a project.";
    let cause = dispatch_cause(rpc::ensure_scratch(folders).await, message);
    assert_eq!(cause["name"], "ScratchFolderError");
    assert_eq!(cause["cause"], expected);

    let expected = blocked(folders.named_projects_root());
    let message = "Failed to create the project folder.";
    let created = rpc::create_new(folders, "Blocked".to_owned()).await;
    let cause = dispatch_cause(created, message);
    assert_eq!(cause["name"], "NamedProjectFolderError");
    assert_eq!(cause["cause"], expected);
}

#[tokio::test]
async fn a_project_that_cannot_be_made_is_told_with_the_errors_behind_it() {
    let harness = harness(HarnessOptions {
        event_sink: Some(|_| Arc::new(StoreUnavailable(None))),
        ..Default::default()
    });
    let refused = |cause: &Value| {
        let message = cause["cause"]["message"].as_str().unwrap();
        let failed = "Project operation 'dispatch-project-command' failed for ";
        assert!(message.starts_with(failed), "{message}");
        assert_eq!(
            cause["cause"],
            json!({
                "name": "ProjectOperationError",
                "message": message,
                "cause": {
                    "name": "EventSinkWriteError",
                    "message": "Failed to write 1 orchestration V2 event(s).",
                    "cause": { "name": "Error", "message": "store unavailable" },
                },
            })
        );
    };
    let message = "Failed to create the project for threads without a project.";
    let cause = dispatch_cause(rpc::ensure_scratch(&harness.folders).await, message);
    assert_eq!(cause["name"], "ScratchProjectError");
    refused(&cause);

    let created = rpc::create_new(&harness.folders, "Refused".to_owned()).await;
    let cause = dispatch_cause(created, "Failed to create the project.");
    assert_eq!(cause["name"], "NamedProjectCreateError");
    refused(&cause);
}

#[tokio::test]
async fn a_git_that_cannot_start_is_told_with_the_errors_behind_it() {
    let harness = harness(HarnessOptions {
        git: Some(Arc::new(RealGit {
            program: "/nonexistent/git",
            env: Vec::new(),
        })),
        ..Default::default()
    });
    let created = rpc::create_new(&harness.folders, "No git".to_owned()).await;
    let message = "Git isn't installed on this machine. Install Git to create a project.";
    let cause = dispatch_cause(created, message);
    assert_eq!(cause["name"], "NamedProjectFolderError");
    assert_eq!(cause["cause"]["name"], "GitCommandError");
    assert_eq!(cause["cause"]["cause"]["name"], "PlatformError");
    let told = cause["cause"]["message"].as_str().unwrap();
    assert!(told.starts_with("Git command failed in "), "{told}");
}

#[test]
fn a_new_projects_name_is_trimmed_and_has_at_most_200_characters() {
    let read = |name: Value| rpc::read_name(&json!({ "name": name }));
    assert_eq!(read(json!(" My App\n")).as_deref(), Some("My App"));
    // Counted as JavaScript does: this one is two units.
    let longest = "🐙".repeat(100);
    assert_eq!(read(json!(longest)), Some(longest.clone()));
    for refused in [json!(format!("{longest}x")), json!(" "), json!(1)] {
        assert_eq!(read(refused.clone()), None, "{refused}");
    }
    assert_eq!(rpc::read_name(&json!({})), None);
}

fn state_dir(base_dir: &str) -> String {
    native(format!("{base_dir}/userdata"))
}

fn unanswered() -> Result<Value, ortres_protocol::Failure> {
    use crate::methods::{HandBack, hand_back_because};
    Err(hand_back_because(HandBack::Unsupported))
}

#[tokio::test]
async fn answers_for_a_scratch_project_that_exists_and_makes_its_folder_again() {
    let (_folder, base_dir) = temp_directory("t3-managed-folders-");
    let root = scratch_folder_root(&base_dir);
    let tables = tables().with_projects(&[("scratch", &root)]);
    let vcs = crate::vcs_driver_registry::layer();
    let answer = rpc::existing_scratch_project(&vcs, &state_dir(&base_dir), tables.store()).await;
    assert_eq!(answer, Ok(json!({ "projectId": "scratch" })));
    assert!(exists(&root));
}

#[tokio::test]
async fn leaves_the_first_scratch_project_and_a_data_folder_in_a_checkout_to_node() {
    let (_folder, base_dir) = temp_directory("t3-managed-folders-");
    let root = scratch_folder_root(&base_dir);
    let vcs = crate::vcs_driver_registry::layer();
    let state_dir = state_dir(&base_dir);
    let none = tables().with_projects(&[("other", &native(format!("{base_dir}/other")))]);
    let answer = rpc::existing_scratch_project(&vcs, &state_dir, none.store());
    assert_eq!(answer.await, unanswered());

    std::fs::remove_dir(&root).unwrap();
    git(&base_dir, &["init", "--quiet"]);
    let tables = tables().with_projects(&[("scratch", &root)]);
    let vcs = crate::vcs_driver_registry::layer();
    let answer = rpc::existing_scratch_project(&vcs, &state_dir, tables.store());
    assert_eq!(answer.await, unanswered());
    assert!(!exists(&root));
}

#[cfg(unix)]
#[tokio::test]
async fn answers_for_the_scratch_project_at_the_target_of_a_symlinked_folder_first() {
    let (_folder, base_dir) = temp_directory("t3-managed-folders-");
    let root = scratch_folder_root(&base_dir);
    let target = format!("{base_dir}/visible-chats");
    std::fs::create_dir(&target).unwrap();
    std::os::unix::fs::symlink(&target, &root).unwrap();
    let vcs = crate::vcs_driver_registry::layer();
    let tables = tables().with_projects(&[("link", &root)]);
    let ask = async || {
        rpc::existing_scratch_project(&vcs, &state_dir(&base_dir), tables.store())
            .await
            .unwrap()["projectId"]
            .clone()
    };
    assert_eq!(ask().await, "link");
    tables.add_project("target", &target);
    assert_eq!(ask().await, "target");
}

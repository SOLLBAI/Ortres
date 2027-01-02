#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! `storageCleanup.test.ts`: nested repositories, submodules, task folders and orphan worktree
//! reports, on real Git.

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

use futures::StreamExt as _;
use futures::future::BoxFuture;
use ortres_fs::read_file::node_realpath;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::inputs::{Answer, CleanupLease, CleanupProject, StorageCleanupInputs};
use super::service::{CleanupConfig, StartSources, StorageCleanup};
use super::testkit::*;
use super::{BranchPullRequest, CleanupError, Outcome, Report, ReportEntry};
use crate::git_execute::{GitFailure, GitResult, GitRun};
#[cfg(unix)]
use crate::workspace::task_folders::testkit::World;
use crate::workspace::task_folders::{RemoveTaskFolder, TaskFolderRemoval, TaskFolderService};
use crate::workspace::workspace_folders::TaskFolder;

const NESTED: &str = "Contains a nested Git repository";
const NO_THREAD: &str = "No thread uses this worktree";

pub(super) fn path(target: &Path) -> &str {
    target.to_str().unwrap()
}

/// The directory that holds everything of the fixture.
pub(super) fn base(f: &Fixture) -> String {
    node_realpath(path(f.tmp.path())).unwrap()
}

/// `it.live` cases run on the real clock.
pub(super) fn live(f: &Fixture) {
    let since = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap();
    let millis = i64::try_from(since.as_millis()).unwrap();
    f.now.store(millis, Ordering::SeqCst);
}

pub(super) async fn live_fixture() -> Fixture {
    let f = fixture().await;
    live(&f);
    f
}

/// Stores the threads' worktree paths and `extra` as the thread projection does: the orphan report
/// reads them from the database.
pub(super) async fn store(f: &Fixture, extra: &[&str]) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let mut paths: Vec<String> = (f.state().threads.iter())
        .filter_map(|thread| thread["worktreePath"].as_str().map(str::to_owned))
        .collect();
    paths.extend(extra.iter().map(|path| (*path).to_owned()));
    for worktree in paths {
        let id = format!("stored-{}", NEXT.fetch_add(1, Ordering::SeqCst));
        let payload = json!({ "worktreePath": worktree }).to_string();
        let values = [
            ("thread_id", Some(id.as_str())),
            ("project_id", Some("project-1")),
            ("payload_json", Some(payload.as_str())),
        ];
        insert(&f.sql, "orchestration_v2_projection_threads", AT, &values).await;
    }
}

/// A run with the default stored paths.
pub(super) async fn swept(f: &Fixture) -> Report {
    store(f, &[&f.worktree]).await;
    f.run().await
}

pub(super) fn found<'a>(report: &'a Report, target: &str) -> &'a ReportEntry {
    Fixture::entry(report, target).unwrap_or_else(|| panic!("no entry for {target}: {report:?}"))
}

pub(super) fn said(entry: &ReportEntry) -> (Outcome, &str) {
    (entry.outcome, entry.reason.as_str())
}

pub(super) fn read(target: &str) -> String {
    fs::read_to_string(target).unwrap()
}

pub(super) fn write(target: &str, contents: &str) {
    fs::create_dir_all(Path::new(target).parent().unwrap()).unwrap();
    fs::write(target, contents).unwrap();
}

pub(super) fn mkdir(target: &str) {
    fs::create_dir_all(target).unwrap();
}

pub(super) async fn stdout(cwd: &str, args: &[&str]) -> String {
    git(cwd, args).await.trim().to_owned()
}

/// `fs.utimes(target, 1, 1)`.
pub(super) fn utime(target: &str) {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        options.access_mode(0x0100).custom_flags(0x0200_0000);
    }
    let file = options.open(target).unwrap();
    file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1))
        .unwrap();
}

/// `allocatedBytes`.
pub(super) fn allocated(target: &str) -> u64 {
    let metadata = fs::symlink_metadata(target).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        metadata.blocks() * 512
    }
    #[cfg(not(unix))]
    {
        metadata.len()
    }
}

#[cfg(unix)]
pub(super) fn symlink(target: &str, link: &str) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[cfg(unix)]
pub(super) fn chmod(target: &str, mode: u32) {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(target, fs::Permissions::from_mode(mode)).unwrap();
}

/// Restores a folder's permissions when a test ends, so the fixture can be removed.
#[cfg(unix)]
pub(super) struct Writable(pub String);

#[cfg(unix)]
impl Drop for Writable {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
    }
}

/// Permissions do not stop the root user.
#[cfg(unix)]
pub(super) fn permissions_are_ignored() -> bool {
    let probe = tempfile::tempdir().unwrap();
    chmod(path(probe.path()), 0);
    let ignored = fs::read_dir(probe.path()).is_ok();
    chmod(path(probe.path()), 0o700);
    ignored
}

/// `annexWorktree`: git-annex replaces the `.git` file with a link to the admin folder.
#[cfg(unix)]
pub(super) async fn annex(worktree: &str) {
    let admin = stdout(worktree, &["rev-parse", "--absolute-git-dir"]).await;
    fs::remove_file(format!("{worktree}/.git")).unwrap();
    symlink(&admin, &format!("{worktree}/.git"));
}

/// The fixture's inputs, removing worktrees as the server's Git driver does, and noting whether
/// `git clean` ran.
pub(super) struct RealRemoval {
    fake: Arc<Fake>,
    pub cleans: AtomicUsize,
}

impl StorageCleanupInputs for RealRemoval {
    fn workspace_lease<'a>(&'a self, path: &'a str) -> Answer<'a, Box<dyn CleanupLease>> {
        self.fake.workspace_lease(path)
    }
    fn clean_thread_records(&self) -> Answer<'_, ()> {
        self.fake.clean_thread_records()
    }
    fn get_settings(&self) -> Answer<'_, ortres_shared::server_settings::ServerSettings> {
        self.fake.get_settings()
    }
    fn list_shells(&self) -> Answer<'_, Vec<CleanupProject>> {
        self.fake.list_shells()
    }
    fn list_projects(&self) -> Answer<'_, Vec<CleanupProject>> {
        self.fake.list_projects()
    }
    fn get_shell_snapshot(&self) -> Answer<'_, Vec<Value>> {
        self.fake.get_shell_snapshot()
    }
    fn get_thread_worktree_paths(&self) -> Answer<'_, Vec<(String, String)>> {
        self.fake.get_thread_worktree_paths()
    }
    fn get_thread_shell<'a>(&'a self, thread_id: &'a str) -> Answer<'a, Option<Value>> {
        self.fake.get_thread_shell(thread_id)
    }
    fn is_live<'a>(&'a self, provider_session_id: &'a str) -> BoxFuture<'a, bool> {
        self.fake.is_live(provider_session_id)
    }
    fn branch_pull_request<'a>(
        &'a self,
        cwd: &'a str,
        branch: &'a str,
    ) -> Answer<'a, Option<BranchPullRequest>> {
        self.fake.branch_pull_request(cwd, branch)
    }
    fn invalidate_status<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, ()> {
        self.fake.invalidate_status(cwd)
    }
    fn current_branch<'a>(&'a self, cwd: &'a str) -> Answer<'a, Option<String>> {
        self.fake.current_branch(cwd)
    }
    fn reconcile_branch<'a>(&'a self, cwd: &'a str, ref_name: Option<&'a str>) -> Answer<'a, ()> {
        self.fake.reconcile_branch(cwd, ref_name)
    }
    fn find_task_folder<'a>(&'a self, target: &'a str) -> Answer<'a, Option<TaskFolder>> {
        self.fake.find_task_folder(target)
    }
    fn remove_task_folder<'a>(
        &'a self,
        root: &'a str,
        input: RemoveTaskFolder<'a>,
    ) -> Answer<'a, TaskFolderRemoval> {
        self.fake.remove_task_folder(root, input)
    }
    fn execute<'a>(&'a self, run: GitRun<'a>) -> Answer<'a, GitResult> {
        if run.args.first().is_some_and(|arg| arg == "clean") {
            self.cleans.fetch_add(1, Ordering::SeqCst);
        }
        self.fake.execute(run)
    }
    fn resolve_commit<'a>(&'a self, cwd: &'a str, revision: &'a str) -> Answer<'a, String> {
        self.fake.resolve_commit(cwd, revision)
    }
    fn resolve_primary_remote_name<'a>(&'a self, cwd: &'a str) -> Answer<'a, String> {
        self.fake.resolve_primary_remote_name(cwd)
    }
    fn resolve_default_branch_name<'a>(
        &'a self,
        cwd: &'a str,
        remote_name: &'a str,
    ) -> Answer<'a, Option<String>> {
        self.fake.resolve_default_branch_name(cwd, remote_name)
    }
    fn fetch_remote_tracking_branch<'a>(
        &'a self,
        cwd: &'a str,
        remote_name: &'a str,
        remote_branch: &'a str,
    ) -> Answer<'a, ()> {
        self.fake
            .fetch_remote_tracking_branch(cwd, remote_name, remote_branch)
    }
    fn list_worktree_paths<'a>(&'a self, cwd: &'a str) -> Answer<'a, Vec<String>> {
        self.fake.list_worktree_paths(cwd)
    }
    fn remove_linked_worktree<'a>(
        &'a self,
        repository: &'a str,
        worktree_path: &'a str,
        force: bool,
        lease: &'a dyn CleanupLease,
    ) -> Answer<'a, ()> {
        Box::pin(async move {
            crate::git_worktree_run::remove_linked_worktree_for_cleanup(
                "git",
                repository,
                worktree_path,
                force,
                &|| lease.is_held(),
            )
            .await
            .map_err(|failure| match failure {
                GitFailure::Error(error) => CleanupError::Git(error),
                GitFailure::HandBack => CleanupError::Failed("git did not run".to_owned()),
            })
        })
    }
}

/// Builds the service again over other inputs or folders.
pub(super) fn rebuild(
    f: &mut Fixture,
    inputs: Arc<dyn StorageCleanupInputs>,
    config: CleanupConfig,
) {
    let clock = Arc::clone(&f.now);
    f.config = config.clone();
    f.service = StorageCleanup::new(
        inputs,
        f.sql.clone(),
        config,
        Arc::new(move || clock.load(Ordering::SeqCst)),
    );
}

pub(super) fn use_real_removal(f: &mut Fixture) -> Arc<RealRemoval> {
    let inputs = Arc::new(RealRemoval {
        fake: Arc::clone(&f.fake),
        cleans: AtomicUsize::new(0),
    });
    let config = f.config.clone();
    rebuild(f, Arc::clone(&inputs) as _, config);
    inputs
}

/// The report of the sweep `start` runs.
pub(super) async fn automatic_report(f: &Fixture) -> Report {
    let sources = StartSources {
        activated: Box::pin(std::future::ready(())),
        settings_changes: futures::stream::empty().boxed(),
        domain_events: futures::stream::empty().boxed(),
    };
    f.service.start(sources).await.unwrap();
    let mut reports = f.service.reports();
    let report = within("startup sweep", reports.wait_for(Option::is_some))
        .await
        .unwrap()
        .clone();
    f.service.drain().await;
    report.unwrap()
}

#[tokio::test]
async fn keeps_a_worktree_holding_an_ignored_nested_repository_uppercase_or_bare() {
    for kind in ["repository", "uppercase", "bare"] {
        let f = live_fixture().await;
        f.set_policy(json!({ "worktreeKeepWhen": "tracked-changes" }));
        let nested = format!("{}/dist/nested", f.worktree);
        if kind == "uppercase" {
            git(&f.repo, &["worktree", "add", "-b", "nested", &nested]).await;
            fs::rename(format!("{nested}/.git"), format!("{nested}/.GIT")).unwrap();
        } else {
            let mut args = vec!["clone", "--no-hardlinks"];
            if kind == "bare" {
                args.push("--bare");
            }
            args.extend([f.repo.as_str(), nested.as_str()]);
            git(&f.repo, &args).await;
        }
        write(&format!("{nested}/uncommitted.txt"), "irreplaceable work\n");
        assert_eq!(git(&f.worktree, &["status", "--porcelain"]).await, "");

        let report = swept(&f).await;

        assert_eq!(
            said(found(&report, &f.worktree)),
            (Outcome::Kept, NESTED),
            "{kind}"
        );
        assert_eq!(
            read(&format!("{nested}/uncommitted.txt")),
            "irreplaceable work\n"
        );
        let mut args = Vec::new();
        let git_dir;
        if kind == "uppercase" {
            git_dir = format!("--git-dir={}", &read(&format!("{nested}/.GIT")).trim()[8..]);
            args.extend([git_dir.as_str(), "--work-tree=."]);
        }
        args.extend([
            "-c",
            "safe.bareRepository=all",
            "rev-parse",
            "--is-bare-repository",
        ]);
        assert_eq!(stdout(&nested, &args).await, (kind == "bare").to_string());
    }
}

#[tokio::test]
async fn removes_a_worktree_whose_ignored_folder_holds_a_gitfile_pointing_nowhere() {
    let f = live_fixture().await;
    write(
        &format!("{}/dist/suite/.git", f.worktree),
        "gitdir: ../.git/modules/x\n",
    );
    let report = swept(&f).await;
    let entry = &report.entries[0];
    assert!(entry.reason != NESTED, "{}", entry.reason);
    assert_eq!(entry.outcome, Outcome::Removed);
    assert!(!f.exists(&f.worktree));
}

#[tokio::test]
async fn keeps_a_worktree_whose_gitfile_target_exists_only_with_its_trailing_space() {
    let f = live_fixture().await;
    mkdir(&format!("{}/dist/suite/git ", f.worktree));
    write(&format!("{}/dist/suite/.git", f.worktree), "gitdir: git \n");
    let report = swept(&f).await;
    assert_eq!(said(&report.entries[0]), (Outcome::Kept, NESTED));
}

/// `submoduleCleanupFixture`.
struct Submodules {
    f: Fixture,
    submodule: String,
    child: String,
}

impl Submodules {
    async fn new() -> Self {
        let f = live_fixture().await;
        let submodule = format!("{}/module", f.worktree);
        let child = format!("{submodule}/child");
        for (cwd, name) in [(&f.worktree, "module"), (&submodule, "child")] {
            // A CRLF checkout, the default of Git for Windows, would differ from what the test writes.
            let add = [
                "-c",
                "core.autocrlf=false",
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                &f.repo,
                name,
            ];
            git(cwd, &add).await;
            let added = format!("{cwd}/{name}");
            git(&added, &["config", "core.autocrlf", "false"]).await;
            git(&added, &["config", "user.name", "Cleanup test"]).await;
            git(&added, &["config", "user.email", "cleanup@example.test"]).await;
        }
        let built = Self {
            f,
            submodule,
            child,
        };
        built.record().await;
        built
    }

    async fn record(&self) {
        git(&self.submodule, &["commit", "-am", "record child"]).await;
        git(&self.submodule, &["push", "origin", "HEAD:submodule"]).await;
        git(&self.f.worktree, &["commit", "-am", "record module"]).await;
    }
}

#[tokio::test]
async fn inspects_a_pnpm_store_excluded_from_reclaimed_bytes_for_nested_repositories() {
    let f = live_fixture().await;
    f.set_policy(json!({ "worktreeKeepWhen": "tracked-changes" }));
    let store_dir = format!("{}/store", base(&f));
    mkdir(&store_dir);
    let nested = format!("{}/node_modules/.pnpm/nested", f.worktree);
    git(&f.repo, &["clone", "--no-hardlinks", &f.repo, &nested]).await;
    write(&format!("{nested}/uncommitted.txt"), "keep me");
    write(
        &format!("{}/node_modules/.modules.yaml", f.worktree),
        &json!({ "storeDir": store_dir, "virtualStoreDir": ".pnpm" }).to_string(),
    );
    let report = swept(&f).await;
    assert_eq!(said(found(&report, &f.worktree)), (Outcome::Kept, NESTED));
    assert_eq!(read(&format!("{nested}/uncommitted.txt")), "keep me");
}

#[tokio::test]
async fn keeps_an_ignored_repository_inside_a_registered_submodule() {
    let s = Submodules::new().await;
    s.f.set_policy(json!({ "worktreeKeepWhen": "tracked-changes" }));
    let nested = format!("{}/dist/nested", s.submodule);
    git(&s.f.repo, &["clone", "--no-hardlinks", &s.f.repo, &nested]).await;
    write(&format!("{nested}/uncommitted.txt"), "keep me");
    let report = swept(&s.f).await;
    assert_eq!(said(found(&report, &s.f.worktree)), (Outcome::Kept, NESTED));
    assert_eq!(read(&format!("{nested}/uncommitted.txt")), "keep me");
}

struct WorldFolders(Arc<TaskFolderService>);

impl FakeTaskFolders for WorldFolders {
    fn find<'a>(&'a self, target: &'a str) -> BoxFuture<'a, Option<TaskFolder>> {
        Box::pin(async move { self.0.store().find_containing(target).await.unwrap() })
    }

    fn remove<'a>(
        &'a self,
        root: &'a str,
        input: RemoveTaskFolder<'a>,
    ) -> Answer<'a, TaskFolderRemoval> {
        Box::pin(async move {
            let removed = self.0.remove(root, input).await;
            removed.map_err(|error| CleanupError::Failed(error.detail))
        })
    }
}

fn below<'a>(report: &'a Report, root: &str) -> Vec<&'a ReportEntry> {
    (report.entries.iter())
        .filter(|entry| entry.path.as_deref().is_some_and(|p| p.starts_with(root)))
        .collect()
}

fn outcomes(entries: &[&ReportEntry]) -> Vec<(String, Outcome)> {
    (entries.iter())
        .map(|entry| (entry.path.clone().unwrap(), entry.outcome))
        .collect()
}

#[cfg(unix)]
#[tokio::test]
async fn removes_a_task_folders_clean_worktrees_and_keeps_the_one_with_uncommitted_work() {
    if permissions_are_ignored() {
        return;
    }
    let f = live_fixture().await;
    let mut tracked = Vec::new();
    for name in ["api", "web"] {
        let folder = format!("{}/dist/{name}", f.repo);
        mkdir(&folder);
        git(&folder, &["init", "-b", "main"]).await;
        git(&folder, &["config", "user.email", "cleanup@example.test"]).await;
        git(&folder, &["config", "user.name", "Cleanup test"]).await;
        write(&format!("{folder}/tracked.txt"), "original\n");
        git(&folder, &["add", "."]).await;
        git(&folder, &["commit", "-m", "initial"]).await;
        tracked.push(folder);
    }
    let world = World::new();
    world
        .set_project(&f.repo, &[tracked[0].as_str(), tracked[1].as_str()])
        .await;
    let root = world.create("task", None, None).await.task_folder.root;
    // A nested worktree's uncommitted work must survive its thread's cleanup.
    write(&format!("{root}/dist/api/tracked.txt"), "uncommitted\n");
    assert!(
        f.fake
            .task_folders
            .set(Arc::new(WorldFolders(Arc::clone(&world.service))))
            .is_ok()
    );
    f.set_setting("worktreesDirectory", json!(world.worktrees_dir));
    f.set_threads(vec![shell(
        json!({ "branch": "task", "worktreePath": root }),
    )]);
    let (api, web) = (format!("{root}/dist/api"), format!("{root}/dist/web"));
    f.fake.leases_lost.store(true, Ordering::SeqCst);
    swept(&f).await;
    assert!(f.exists(&web) && f.exists(&api), "removed without a lease");
    f.fake.leases_lost.store(false, Ordering::SeqCst);

    let report = swept(&f).await;

    let mut entries = below(&report, &root);
    entries.sort_by(|left, right| left.path.cmp(&right.path));
    let told: Vec<_> = (entries.iter())
        .map(|entry| {
            let (outcome, reason) = said(entry);
            (entry.path.clone().unwrap(), outcome, reason.to_owned())
        })
        .collect();
    assert_eq!(told.len(), 3, "{told:?}");
    assert_eq!(
        &told[..2],
        &[
            (
                root.clone(),
                Outcome::Kept,
                "Holds a repository that was kept".to_owned()
            ),
            (
                api.clone(),
                Outcome::Kept,
                "Has uncommitted changes (1 file)".to_owned()
            ),
        ]
    );
    assert_eq!(
        (told[2].0.as_str(), told[2].1),
        (web.as_str(), Outcome::Removed)
    );
    assert!(found(&report, &web).bytes.unwrap() > 0);
    assert_eq!(read(&format!("{api}/tracked.txt")), "uncommitted\n");
    assert!(!f.exists(&web));
    // The thread is alive, so the record keeps the whole layout for when it resumes.
    assert_eq!(world.find(&root).await.unwrap().repositories.len(), 2);

    git(&api, &["checkout", "--", "tracked.txt"]).await;
    // Git deletes the checkout, then fails on metadata it cannot delete.
    let admin = stdout(&api, &["rev-parse", "--absolute-git-dir"]).await;
    let stuck = format!("{admin}/scratch");
    mkdir(&stuck);
    write(&format!("{stuck}/f"), "x\n");
    chmod(&stuck, 0o555);
    let _writable = Writable(stuck.clone());

    let second = f.run().await;

    assert_eq!(
        outcomes(&below(&second, &root)),
        vec![(api.clone(), Outcome::Kept), (root.clone(), Outcome::Kept)]
    );
    assert!(!f.exists(&api));
    // The checkout is gone, so the folder goes and only the record keeps the metadata in view.
    assert_eq!(
        outcomes(&below(&f.run().await, &root)),
        vec![
            (api.clone(), Outcome::Failed),
            (root.clone(), Outcome::Removed)
        ]
    );
    assert!(!f.exists(&root));
    chmod(&stuck, 0o755);
    let last = f.run().await;
    assert_eq!(
        outcomes(&last.entries.iter().collect::<Vec<_>>()),
        vec![(api.clone(), Outcome::Removed)]
    );
    assert!(!f.exists(&admin));
    assert_eq!(read(&format!("{}/tracked.txt", tracked[0])), "original\n");
}

#[tokio::test]
async fn removes_clean_submodules_recursively_including_deinitialized_repositories() {
    let mut s = Submodules::new().await;
    let inputs = use_real_removal(&mut s.f);
    let (f, submodule) = (&s.f, &s.submodule);
    f.set_policy(json!({ "worktreeKeepWhen": "tracked-changes" }));
    write(&format!("{}/notes.txt", f.worktree), "untracked\n");
    write(&format!("{}/.env", f.worktree), "ignored\n");
    let allow = ["-c", "protocol.file.allow=always", "submodule", "add"];
    let add = |name: &'static str| {
        let mut args = allow.to_vec();
        args.extend([f.repo.as_str(), name]);
        args
    };
    git(submodule, &add("stored")).await;
    let legacy = format!("{}/legacy", f.worktree);
    git(&f.repo, &["clone", "--no-hardlinks", &f.repo, &legacy]).await;
    git(&f.worktree, &["submodule", "add", &f.repo, "legacy"]).await;
    assert!(fs::metadata(format!("{legacy}/.git")).unwrap().is_dir());
    git(&legacy, &add("child")).await;
    git(&legacy, &add("stored")).await;
    let record = [
        "-c",
        "user.name=Cleanup test",
        "-c",
        "user.email=cleanup@example.test",
        "commit",
        "-am",
        "record legacy children",
    ];
    git(&legacy, &record).await;
    git(&legacy, &["push", "origin", "HEAD:legacy"]).await;
    git(&legacy, &["submodule", "deinit", "stored"]).await;
    s.record().await;
    git(submodule, &["submodule", "deinit", "stored"]).await;
    let checkpoint = stdout(
        submodule,
        &[
            "commit-tree",
            "HEAD^{tree}",
            "-p",
            "HEAD",
            "-m",
            "checkpoint",
        ],
    )
    .await;
    let reference = "refs/t3/orchestration-v2/checkpoints/test";
    git(submodule, &["update-ref", reference, &checkpoint]).await;
    let admin = stdout(&f.worktree, &["rev-parse", "--absolute-git-dir"]).await;

    let report = swept(f).await;

    assert_eq!(inputs.cleans.load(Ordering::SeqCst), 0);
    assert_eq!(found(&report, &f.worktree).outcome, Outcome::Removed);
    assert_eq!(
        (
            report.counts.removed,
            report.counts.kept,
            report.counts.failed
        ),
        (1, 0, 0)
    );
    assert!(!f.exists(&f.worktree));
    assert!(!f.exists(&admin));
}

async fn outcome_of_worktree(f: &Fixture) -> Outcome {
    let report = swept(f).await;
    found(&report, &f.worktree).outcome
}

#[tokio::test]
async fn keeps_nested_submodule_files_protected_by_the_current_keep_rule() {
    let s = Submodules::new().await;
    let (f, child) = (&s.f, &s.child);
    let tracked = format!("{child}/tracked.txt");
    let env = format!("{child}/.env");
    let notes = format!("{child}/notes.txt");
    f.set_policy(json!({ "worktreeKeepWhen": "tracked-changes" }));
    write(&tracked, "local edit\n");
    assert_eq!(outcome_of_worktree(f).await, Outcome::Kept);
    assert_eq!(read(&tracked), "local edit\n");
    write(&tracked, "original\n");
    f.set_policy(json!({ "worktreeKeepWhen": "any-local-files" }));
    write(&env, "local secret\n");
    assert_eq!(outcome_of_worktree(f).await, Outcome::Kept);
    assert_eq!(read(&env), "local secret\n");

    fs::remove_file(&env).unwrap();
    // A paused rebase in a submodule keeps its autostash only there; status is clean meanwhile.
    f.set_policy(json!({ "worktreeKeepWhen": "uncommitted-changes" }));
    write(&tracked, "autostashed\n");
    let pause = [
        "-c",
        "sequence.editor=echo break >",
        "rebase",
        "--autostash",
        "-i",
        "HEAD",
    ];
    git(child, &pause).await;
    assert_eq!(stdout(child, &["status", "--porcelain"]).await, "");
    kept_for(f, "git operation in progress").await;
    git(child, &["rebase", "--abort"]).await;
    assert_eq!(read(&tracked), "autostashed\n");
    write(&tracked, "original\n");

    git(&s.submodule, &["submodule", "deinit", "child"]).await;
    write(&env, "secret after deinit\n");
    let outcome = outcome_of_worktree(f).await;
    assert_eq!(
        (outcome, fs::read_to_string(&env).ok()),
        (Outcome::Kept, Some("secret after deinit\n".to_owned()))
    );

    fs::remove_file(&env).unwrap();
    f.set_policy(json!({ "worktreeKeepWhen": "uncommitted-changes" }));
    write(&notes, "notes after deinit\n");
    let outcome = outcome_of_worktree(f).await;
    assert_eq!(
        (outcome, fs::read_to_string(&notes).ok()),
        (Outcome::Kept, Some("notes after deinit\n".to_owned()))
    );
}

async fn kept_for(f: &Fixture, part: &str) {
    let report = swept(f).await;
    let entry = found(&report, &f.worktree);
    assert_eq!(entry.outcome, Outcome::Kept, "{}", entry.reason);
    assert!(entry.reason.contains(part), "{}", entry.reason);
}

#[tokio::test]
async fn keeps_unpushed_submodule_history_after_checkout_and_deinitialization() {
    let s = Submodules::new().await;
    let (f, child) = (&s.f, &s.child);
    let tracked = format!("{child}/tracked.txt");
    git(child, &["checkout", "-b", "local-only"]).await;
    write(&tracked, "unpublished work\n");
    git(child, &["commit", "-am", "local work"]).await;
    let local = stdout(child, &["rev-parse", "HEAD"]).await;
    s.record().await;
    kept_for(f, "remote-tracking").await;
    assert_eq!(read(&tracked), "unpublished work\n");

    git(child, &["checkout", "main"]).await;
    s.record().await;
    kept_for(f, "remote-tracking").await;
    let child_git = stdout(child, &["rev-parse", "--absolute-git-dir"]).await;
    git(&s.submodule, &["submodule", "deinit", "child"]).await;
    kept_for(f, "remote-tracking").await;
    let in_child = |args: &[&str]| {
        let mut all = vec!["--git-dir".to_owned(), child_git.clone()];
        all.extend(args.iter().map(|arg| (*arg).to_owned()));
        let cwd = f.worktree.clone();
        async move {
            let all: Vec<&str> = all.iter().map(String::as_str).collect();
            git(&cwd, &all).await
        }
    };
    assert_eq!(
        in_child(&["rev-parse", "refs/heads/local-only"])
            .await
            .trim(),
        local
    );
    assert_eq!(
        in_child(&["show", "local-only:tracked.txt"]).await,
        "unpublished work\n"
    );
    in_child(&["branch", "-D", "local-only"]).await;
    kept_for(f, "remote-tracking").await;
    let show = format!("{local}:tracked.txt");
    assert_eq!(in_child(&["show", &show]).await, "unpublished work\n");
}

#[tokio::test]
async fn keeps_submodules_when_stored_repository_metadata_is_malformed() {
    let s = Submodules::new().await;
    let (f, child) = (&s.f, &s.child);
    f.set_policy(json!({ "worktreeKeepWhen": "tracked-changes" }));
    let child_git = stdout(child, &["rev-parse", "--absolute-git-dir"]).await;
    git(&s.submodule, &["submodule", "deinit", "child"]).await;
    write(&format!("{child_git}/HEAD"), "not a ref\n");
    let notes = format!("{}/notes.txt", f.worktree);
    write(&notes, "keep while the worktree stays\n");
    kept_for(f, "inspected").await;
    assert!(f.exists(&f.worktree));
    assert_eq!(read(&format!("{child_git}/HEAD")), "not a ref\n");
    assert_eq!(read(&notes), "keep while the worktree stays\n");
}

#[tokio::test]
async fn preserves_late_tracked_edits_when_submodules_were_never_initialized() {
    let f = live_fixture().await;
    let head = stdout(&f.worktree, &["rev-parse", "HEAD"]).await;
    write(
        &format!("{}/.gitmodules", f.worktree),
        "[submodule \"module\"]\n\tpath = module\n\turl = /unused\n",
    );
    git(&f.worktree, &["add", ".gitmodules"]).await;
    let info = format!("160000,{head},module");
    git(
        &f.worktree,
        &["update-index", "--add", "--cacheinfo", &info],
    )
    .await;
    git(
        &f.worktree,
        &["commit", "-m", "record uninitialized module"],
    )
    .await;
    mkdir(&format!("{}/module", f.worktree));
    f.fake.edit_before_removal.store(true, Ordering::SeqCst);
    let report = swept(&f).await;
    assert_eq!(found(&report, &f.worktree).outcome, Outcome::Failed);
    assert_eq!(read(&format!("{}/tracked.txt", f.worktree)), "late edit\n");
}

fn entries_for<'a>(report: &'a Report, target: &str) -> Vec<&'a ReportEntry> {
    let key = |path: &str| path.replace('\\', "/").to_lowercase();
    (report.entries.iter())
        .filter(|entry| {
            let path = entry.path.as_deref();
            path.is_some_and(|path| key(path) == key(target))
        })
        .collect()
}

fn paths(report: &Report) -> Vec<String> {
    (report.entries.iter())
        .filter_map(|entry| entry.path.clone())
        .collect()
}

#[tokio::test]
async fn keeps_orphan_results_visible_when_thread_results_fill_the_report() {
    let f = live_fixture().await;
    let root = &f.config.worktrees_dir;
    let threads = (0..205)
        .map(|index| {
            shell(json!({
                "id": format!("busy-{index}"),
                "branch": "busy",
                "worktreePath": format!("{root}/busy-{index}"),
                "status": "running",
            }))
        })
        .collect();
    f.set_threads(threads);
    for index in 0..205 {
        mkdir(&format!("{root}/busy-{index}"));
    }
    let orphans = ["one", "two"].map(|name| native(&format!("{root}/repository/{name}")));
    for orphan in &orphans {
        mkdir(orphan);
        utime(orphan);
    }
    let report = swept(&f).await;
    assert_eq!(report.entries.len(), 200);
    let mut first = paths(&report)[..2].to_vec();
    first.sort();
    assert_eq!(first, orphans.to_vec());
    assert_eq!(
        (
            report.counts.removed,
            report.counts.kept,
            report.counts.failed
        ),
        (0, 207, 0)
    );
    assert_eq!(report.omitted_count, 7);
}

#[tokio::test]
async fn skips_an_ancestor_of_a_referenced_thread_worktree() {
    let variants: &[&str] = &[
        #[cfg(unix)]
        "canonical",
        #[cfg(windows)]
        "win32",
        #[cfg(unix)]
        "linux",
    ];
    for &platform in variants {
        let f = live_fixture().await;
        f.set_threads(Vec::new());
        let ancestor = format!("{}/repository/stack", f.config.worktrees_dir);
        let worktree = format!("{ancestor}/feature");
        git(&f.repo, &["worktree", "add", "-b", "nested", &worktree]).await;
        let stored = match platform {
            #[cfg(unix)]
            "canonical" => {
                let alias = format!("{}/alias", f.repo);
                symlink(&worktree, &alias);
                alias
            }
            "win32" => worktree.to_uppercase(),
            _ => worktree.clone(),
        };
        utime(&ancestor);
        store(&f, &[&stored]).await;
        assert_eq!(f.run().await.entries, Vec::new(), "{platform}");
        assert!(f.exists(&worktree));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn continues_reporting_when_a_project_root_cannot_be_probed() {
    let f = live_fixture().await;
    f.set_threads(Vec::new());
    let looped = format!("{}/loop", f.repo);
    symlink(&looped, &looped);
    f.state().project_roots = vec![f.repo.clone(), looped];
    let orphan = format!("{}/repository/orphan", f.config.worktrees_dir);
    mkdir(&orphan);
    utime(&orphan);
    let report = swept(&f).await;
    assert_eq!(report.entries.len(), 1, "{report:?}");
    let entry = &report.entries[0];
    assert_eq!(
        (entry.path.as_deref(), entry.outcome, entry.bytes),
        (Some(native(&orphan).as_str()), Outcome::Kept, Some(0))
    );
}

/// The TypeScript case runs the sweep by hand, which removes or refuses a linked orphan under
/// `storageCleanup.ts`; only the automatic sweep reports it as the case expects.
#[cfg(unix)]
#[tokio::test]
async fn reports_a_linked_orphans_size_without_removing_its_files() {
    for location in ["nested", "direct", "annexed"] {
        let f = live_fixture().await;
        f.set_threads(Vec::new());
        let folder = if location == "nested" {
            "repository/"
        } else {
            ""
        };
        let orphan = format!("{}/{folder}orphan", f.config.worktrees_dir);
        git(&f.repo, &["worktree", "add", "-b", "orphan", &orphan]).await;
        if location == "annexed" {
            annex(&orphan).await;
        }
        // Links are not measured, and the annexed `.git` is one.
        let bytes: u64 = fs::read_dir(&orphan)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| location != "annexed" || name != ".git")
            .map(|name| allocated(&format!("{orphan}/{name}")))
            .sum();
        let outside = format!("{}/outside", base(&f));
        write(&format!("{outside}/external"), "outside data");
        symlink(&outside, &format!("{orphan}/linked-directory"));
        symlink(
            &format!("{outside}/missing"),
            &format!("{orphan}/dangling-link"),
        );
        age_tree(&orphan);
        store(&f, &[&f.worktree]).await;

        let report = automatic_report(&f).await;

        let expected = ReportEntry {
            reason: NO_THREAD.to_owned(),
            bytes: Some(bytes),
            ..ReportEntry::worktree(Some(orphan.clone()))
        };
        assert_eq!(report.entries, vec![expected], "{location}");
        assert_eq!(report.bytes_freed, 0);
        assert_eq!(read(&format!("{orphan}/tracked.txt")), "original\n");
        assert_eq!(read(&format!("{outside}/external")), "outside data");
        assert_eq!(
            stdout(&orphan, &["rev-parse", "--is-inside-work-tree"]).await,
            "true"
        );
    }
}

#[tokio::test]
async fn removes_an_agent_created_orphan_worktree_only_after_its_pull_request_merged() {
    for state in ["merged", "dirty", "unmerged"] {
        let f = fixture_with(json!({ "worktreeOnMerge": true })).await;
        live(&f);
        f.set_threads(Vec::new());
        let remote = format!("{}/remote", base(&f));
        mkdir(&remote);
        git(&remote, &["init", "--bare", "-b", "main"]).await;
        git(&f.repo, &["remote", "add", "origin", &remote]).await;
        git(&f.repo, &["push", "origin", "main"]).await;
        git(&f.repo, &["fetch", "origin"]).await;
        git(&f.repo, &["remote", "set-head", "origin", "main"]).await;
        let orphan = format!("{}/agent-made", f.config.worktrees_dir);
        git(&f.repo, &["worktree", "add", "-b", "agent-branch", &orphan]).await;
        write(&format!("{orphan}/tracked.txt"), "agent work\n");
        git(&orphan, &["commit", "-am", "agent work"]).await;
        let head = stdout(&orphan, &["rev-parse", "HEAD"]).await;
        if state != "unmerged" {
            let pull_request = BranchPullRequest {
                state: "merged".to_owned(),
                head_ref: "agent-branch".to_owned(),
                base_ref: "main".to_owned(),
                head_sha: Some(head),
            };
            f.state().pull_requests = HashMap::from([("agent-branch".to_owned(), pull_request)]);
        }
        if state == "dirty" {
            write(&format!("{orphan}/tracked.txt"), "unsaved\n");
        }
        age_tree(&orphan);

        let report = swept(&f).await;

        let told: Vec<_> = entries_for(&report, &orphan)
            .into_iter()
            .map(said)
            .collect();
        let expected = match state {
            "merged" => (
                Outcome::Removed,
                "Pull request was merged; no thread used this worktree",
            ),
            "dirty" => (
                Outcome::Kept,
                "No thread uses this worktree; has uncommitted changes (1 file)",
            ),
            _ => (Outcome::Kept, NO_THREAD),
        };
        assert_eq!(told, vec![expected], "{state}");
        assert_eq!(f.exists(&orphan), state != "merged");
        // The branch stays; only the checkout goes.
        assert!(
            !stdout(&f.repo, &["branch", "--list", "agent-branch"])
                .await
                .is_empty()
        );
    }
}

#[tokio::test]
async fn manual_cleanup_removes_a_clean_orphan_worktree() {
    for variant in ["off-clean", "off-dirty", "on-clean", "on-dirty"] {
        let (rules, state) = variant.split_once('-').unwrap();
        let policy = if rules == "on" {
            json!({ "worktreeOnDelete": true })
        } else {
            json!({})
        };
        let f = fixture_with(policy).await;
        live(&f);
        let orphan = format!("{}/manual-orphan", f.config.worktrees_dir);
        git(
            &f.repo,
            &["worktree", "add", "-b", "manual-orphan", &orphan],
        )
        .await;
        if state == "dirty" {
            write(&format!("{orphan}/tracked.txt"), "unsaved\n");
        }
        age_tree(&orphan);
        f.fake.leases_lost.store(true, Ordering::SeqCst);
        swept(&f).await;
        assert!(f.exists(&orphan), "removed without a lease: {variant}");
        f.fake.leases_lost.store(false, Ordering::SeqCst);

        let report = swept(&f).await;

        let told: Vec<_> = entries_for(&report, &orphan)
            .into_iter()
            .map(said)
            .collect();
        let expected = if state == "clean" {
            (Outcome::Removed, NO_THREAD)
        } else {
            (
                Outcome::Kept,
                "No thread uses this worktree; has uncommitted changes (1 file)",
            )
        };
        assert_eq!(told, vec![expected], "{variant}");
        assert_eq!(f.exists(&orphan), state != "clean");
        assert!(
            !stdout(&f.repo, &["branch", "--list", "manual-orphan"])
                .await
                .is_empty()
        );
    }
}

/// The automatic rules off.
pub(super) fn disable(f: &Fixture) {
    f.set_policy(json!({ "worktreeAfterDays": null, "worktreeOnDelete": false }));
}

#[tokio::test]
async fn manual_cleanup_keeps_an_orphan_worktree_with_ignored_files() {
    let f = live_fixture().await;
    disable(&f);
    f.set_threads(Vec::new());
    let orphan = format!("{}/ignored-files", f.config.worktrees_dir);
    git(
        &f.repo,
        &["worktree", "add", "-b", "ignored-files", &orphan],
    )
    .await;
    write(&format!("{orphan}/.env"), "SECRET=1\n");
    age_tree(&orphan);

    let report = swept(&f).await;

    let told: Vec<_> = entries_for(&report, &orphan)
        .into_iter()
        .map(said)
        .collect();
    assert_eq!(
        told,
        vec![(
            Outcome::Kept,
            "No thread uses this worktree; has ignored files (.env)"
        )]
    );
    assert_eq!(read(&format!("{orphan}/.env")), "SECRET=1\n");
}

#[tokio::test]
async fn manual_cleanup_honours_a_project_that_turned_worktree_cleanup_off() {
    let f = live_fixture().await;
    disable(&f);
    f.set_threads(Vec::new());
    f.set_setting(
        "projectSettingsOverrides",
        json!({ "project-1": { "worktreeCleanup": { "mode": "off" } } }),
    );
    let orphan = format!("{}/project-off", f.config.worktrees_dir);
    git(&f.repo, &["worktree", "add", "-b", "project-off", &orphan]).await;
    age_tree(&orphan);

    let report = swept(&f).await;

    let told: Vec<_> = entries_for(&report, &orphan)
        .into_iter()
        .map(said)
        .collect();
    assert_eq!(
        told,
        vec![(
            Outcome::Kept,
            "No thread uses this worktree; worktree cleanup is off for this project"
        )]
    );
    assert!(f.exists(&orphan));
}

fn unowned(report: &Report) -> Vec<&ReportEntry> {
    (report.entries.iter())
        .filter(|entry| entry.thread_id.is_none())
        .collect()
}

#[tokio::test]
async fn keeps_an_orphan_worktree_with_a_file_touched_recently_deep_inside() {
    let f = live_fixture().await;
    f.set_threads(Vec::new());
    let orphan = format!("{}/agent-working", f.config.worktrees_dir);
    git(
        &f.repo,
        &["worktree", "add", "-b", "agent-working", &orphan],
    )
    .await;
    mkdir(&format!("{orphan}/src/nested"));
    age_tree(&orphan);
    // The root and checkout are old; the agent is still writing one file deep inside.
    write(
        &format!("{orphan}/src/nested/working.ts"),
        "export const x = 1\n",
    );
    let report = swept(&f).await;
    assert_eq!(unowned(&report), Vec::<&ReportEntry>::new());
    assert!(f.exists(&orphan));
}

#[tokio::test]
async fn does_not_report_a_folder_referenced_by_a_thread() {
    for location in ["active", "outside-active-snapshot"] {
        let f = live_fixture().await;
        let worktree = format!("{}/repository/referenced", f.config.worktrees_dir);
        git(&f.repo, &["worktree", "add", "-b", "referenced", &worktree]).await;
        if location == "active" {
            f.set_threads(vec![shell(json!({
                "branch": "referenced",
                "worktreePath": worktree,
                "status": "running",
            }))]);
            store(&f, &[&f.worktree]).await;
        } else {
            f.set_threads(Vec::new());
            store(&f, &[&f.worktree, &worktree]).await;
        }
        utime(&worktree);
        let report = f.run().await;
        assert_eq!(unowned(&report), Vec::<&ReportEntry>::new(), "{location}");
        assert!(f.exists(&worktree));
    }
}

#[tokio::test]
async fn does_not_report_a_folder_containing_a_project_checkout() {
    let variants: &[&str] = &[
        "exact",
        "nested",
        #[cfg(unix)]
        "symlink",
    ];
    for &location in variants {
        let f = live_fixture().await;
        f.set_threads(Vec::new());
        let worktree = format!("{}/repository/project-checkout", f.config.worktrees_dir);
        mkdir(&format!("{worktree}/nested"));
        let project = match location {
            "exact" => worktree.clone(),
            "nested" => format!("{worktree}/nested"),
            #[cfg(unix)]
            _ => {
                let alias = format!("{}/alias", f.repo);
                symlink(&format!("{worktree}/nested"), &alias);
                alias
            }
            #[cfg(not(unix))]
            _ => unreachable!(),
        };
        f.state().project_roots = vec![f.repo.clone(), project];
        utime(&worktree);
        assert_eq!(swept(&f).await.entries, Vec::new(), "{location}");
        assert!(f.exists(&worktree));
    }
}

#[tokio::test]
async fn does_not_report_project_internals_under_a_custom_managed_root() {
    let variants: &[&str] = &[
        "exact",
        "contains",
        #[cfg(unix)]
        "symlink",
    ];
    for &location in variants {
        let f = live_fixture().await;
        f.set_threads(Vec::new());
        let source = format!("{}/src", f.repo);
        mkdir(&format!("{source}/nested/deep"));
        #[cfg(unix)]
        if location == "symlink" {
            let alias = format!("{}/project-alias", f.config.worktrees_dir);
            symlink(&f.repo, &alias);
            f.state().project_roots = vec![alias];
        }
        if location == "contains" {
            f.state().project_roots = vec![f.repo.clone(), format!("{source}/nested")];
        }
        let directory = if location == "contains" {
            &source
        } else {
            &f.repo
        };
        f.set_setting("worktreesDirectory", json!(directory));
        assert_eq!(swept(&f).await.entries, Vec::new(), "{location}");
        assert!(f.exists(&format!("{source}/nested/deep")));
    }
}

#[tokio::test]
async fn ends_a_custom_worktrees_folder_by_the_kind_of_home() {
    for (worktree_home, expected) in [(false, Outcome::Removed), (true, Outcome::Kept)] {
        let mut f = live_fixture().await;
        if worktree_home {
            let checkout = format!("{}/dev-checkout", base(&f));
            write(
                &format!("{checkout}/.git"),
                "gitdir: /repo/.git/worktrees/dev\n",
            );
            let base_dir = format!("{checkout}/.t3");
            let worktrees_dir = format!("{base_dir}/worktrees");
            mkdir(&worktrees_dir);
            let moved = format!("{worktrees_dir}/feature");
            git(&f.repo, &["worktree", "move", &f.worktree, &moved]).await;
            f.worktree = moved;
            let config = CleanupConfig {
                base_dir,
                worktrees_dir,
                ..f.config.clone()
            };
            let inputs = Arc::clone(&f.fake) as Arc<dyn StorageCleanupInputs>;
            rebuild(&mut f, inputs, config);
        }
        let custom = format!("{}/real-worktrees", base(&f));
        mkdir(&custom);
        let real = format!("{custom}/seeded");
        git(&f.repo, &["worktree", "add", "-b", "seeded", &real]).await;
        f.set_setting("worktreesDirectory", json!(custom));
        f.set_threads(vec![
            shell(json!({ "branch": "feature", "worktreePath": f.worktree })),
            shell(json!({
                "id": "seeded",
                "lineage": {
                    "rootThreadId": "seeded",
                    "parentThreadId": null,
                    "relationshipToParent": null,
                },
                "branch": "seeded",
                "worktreePath": real,
            })),
        ]);

        let report = swept(&f).await;

        assert_eq!(
            Fixture::entry(&report, &real).map(|entry| entry.outcome),
            Some(expected)
        );
        assert_eq!(f.exists(&real), expected == Outcome::Kept);
        assert!(!f.exists(&f.worktree));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn skips_symbolic_links_at_both_directory_levels_and_disabled_cleanup() {
    let f = live_fixture().await;
    f.set_threads(Vec::new());
    let outside = format!("{}/outside", base(&f));
    mkdir(&format!("{outside}/checkout"));
    let project = format!("{}/repository", f.config.worktrees_dir);
    mkdir(&project);
    symlink(
        &outside,
        &format!("{}/linked-project", f.config.worktrees_dir),
    );
    symlink(
        &format!("{outside}/checkout"),
        &format!("{project}/linked-checkout"),
    );
    symlink(
        &format!("{outside}/missing"),
        &format!("{project}/dangling-link"),
    );
    assert_eq!(swept(&f).await.entries, Vec::new());
    let orphan = format!("{project}/orphan");
    mkdir(&orphan);
    disable(&f);
    assert_eq!(f.run().await.entries, Vec::new());
    assert!(f.exists(&orphan));
}

#[tokio::test]
async fn reports_ordinary_folders_with_an_honest_reason_and_keeps_their_files() {
    let f = live_fixture().await;
    f.set_threads(Vec::new());
    let folder = format!("{}/repository/leftover", f.config.worktrees_dir);
    write(&format!("{folder}/payload"), "leftover data");
    utime(&folder);
    let report = swept(&f).await;
    assert_eq!(report.entries.len(), 1, "{report:?}");
    let entry = &report.entries[0];
    assert_eq!(entry.path, Some(native(&folder)));
    assert_eq!(
        said(entry),
        (
            Outcome::Kept,
            "No thread uses this folder, and it isn't a git worktree"
        )
    );
    assert_eq!(entry.bytes, Some(allocated(&format!("{folder}/payload"))));
    assert_eq!(report.bytes_freed, 0);
    assert_eq!(read(&format!("{folder}/payload")), "leftover data");
}

#[tokio::test]
async fn reports_linked_worktrees_nested_deeper_inside_a_plain_folder() {
    let f = live_fixture().await;
    f.set_threads(Vec::new());
    let replay = format!("{}/repository/replay", f.config.worktrees_dir);
    let deep = format!("{}/repository/deep", f.config.worktrees_dir);
    let worktrees = [format!("{deep}/a/b"), format!("{replay}/1376")];
    for (index, worktree) in worktrees.iter().enumerate() {
        let branch = format!("nested-{index}");
        git(&f.repo, &["worktree", "add", "-b", &branch, worktree]).await;
    }
    for worktree in &worktrees {
        age_tree(worktree);
    }
    for folder in [format!("{deep}/a"), deep.clone(), replay.clone()] {
        utime(&folder);
    }
    let report = swept(&f).await;
    let slashed = |target: &str| target.replace('\\', "/");
    let mut told: Vec<_> = (report.entries.iter())
        .map(|entry| (entry.path.as_deref().map(slashed), entry.reason.clone()))
        .collect();
    told.sort();
    let expected: Vec<_> = (worktrees.iter())
        .map(|worktree| (Some(slashed(worktree)), NO_THREAD.to_owned()))
        .collect();
    assert_eq!(told, expected);
}

#[tokio::test]
async fn still_reports_a_plain_folder_whose_nested_worktree_registration_is_stale() {
    let f = live_fixture().await;
    f.set_threads(Vec::new());
    let replay = native(&format!("{}/repository/replay", f.config.worktrees_dir));
    let worktree = format!("{replay}/1376");
    git(&f.repo, &["worktree", "add", "-b", "locked", &worktree]).await;
    git(&f.repo, &["worktree", "lock", &worktree]).await;
    fs::rename(&worktree, format!("{replay}/moved")).unwrap();
    mkdir(&worktree);
    utime(&replay);
    assert_eq!(paths(&swept(&f).await), vec![replay]);
}

#[tokio::test]
async fn does_not_report_nested_worktrees_inside_a_project_checkout() {
    let f = live_fixture().await;
    f.set_threads(Vec::new());
    let project = format!("{}/repository/replay/project", f.config.worktrees_dir);
    let worktree = format!("{project}/nested");
    mkdir(&project);
    f.state().project_roots = vec![f.repo.clone(), project.clone()];
    git(&f.repo, &["worktree", "add", "-b", "nested", &worktree]).await;
    for folder in [&worktree, &project] {
        utime(folder);
    }
    assert_eq!(swept(&f).await.entries, Vec::new());
}

/// The TypeScript case also slows folder discovery to show it is not counted; discovery has no
/// hook here.
#[tokio::test]
async fn measures_new_orphans_first_and_rotates_cached_refreshes_when_the_budget_runs_out() {
    let f = fixture().await;
    f.set_threads(Vec::new());
    let parent = format!("{}/repository", f.config.worktrees_dir);
    let cached = format!("{parent}/a-cached");
    let later = format!("{parent}/b-cached");
    let discovered = format!("{parent}/c-discovered");
    let bundle = format!("{later}/build/bundle.js");
    write(&bundle, &"x".repeat(64 * 1024));
    utime(&later);
    let size = allocated(&bundle);
    let bytes_of = |report: &Report, target: &str| found(report, target).bytes;
    // One folder per run fixes the order of the cached sizes: `cached`, then `later`.
    swept(&f).await;
    mkdir(&format!("{cached}/build"));
    utime(&cached);
    let first = f.run().await;
    assert_eq!(bytes_of(&first, &later), Some(size));

    let slow = native(&format!("{cached}/build"));
    let now = Arc::clone(&f.now);
    f.service
        .set_on_read_directory(Arc::new(move |directory: &str| {
            if directory == slow {
                now.fetch_add(30_000, Ordering::SeqCst);
            }
        }));
    fs::remove_file(&bundle).unwrap();
    mkdir(&discovered);
    utime(&discovered);
    let second = f.run().await;
    assert_eq!(bytes_of(&second, &discovered), Some(0));
    assert_eq!(bytes_of(&second, &later), Some(size));

    let third = f.run().await;
    assert_eq!(bytes_of(&third, &later), Some(0));
}

#[cfg(unix)]
#[tokio::test]
async fn retains_the_last_orphan_size_on_a_failed_refresh_and_can_refresh_it_later() {
    if permissions_are_ignored() {
        return;
    }
    let f = live_fixture().await;
    f.set_threads(Vec::new());
    let orphan = format!("{}/repository/orphan", f.config.worktrees_dir);
    let build = format!("{orphan}/build");
    let bundle = format!("{build}/bundle.js");
    write(&bundle, "build output");
    utime(&orphan);
    let size = allocated(&bundle);
    assert_eq!(found(&swept(&f).await, &orphan).bytes, Some(size));
    fs::remove_file(&bundle).unwrap();
    chmod(&build, 0);
    let writable = Writable(build.clone());
    assert_eq!(found(&f.run().await, &orphan).bytes, Some(size));
    drop(writable);
    assert_eq!(found(&f.run().await, &orphan).bytes, Some(0));
}

#[cfg(unix)]
#[tokio::test]
async fn continues_after_an_inaccessible_directorys_git_probe() {
    if permissions_are_ignored() {
        return;
    }
    let f = live_fixture().await;
    f.set_threads(Vec::new());
    let blocked = format!("{}/a-inaccessible", f.config.worktrees_dir);
    let orphan = format!("{}/z-repository/orphan", f.config.worktrees_dir);
    mkdir(&blocked);
    write(&format!("{orphan}/file"), "x");
    chmod(&blocked, 0);
    let writable = Writable(blocked.clone());
    utime(&orphan);
    let report = swept(&f).await;
    drop(writable);
    assert_eq!(report.entries.len(), 1, "{report:?}");
    let entry = &report.entries[0];
    assert_eq!(
        (entry.path.as_deref(), entry.outcome, entry.bytes),
        (
            Some(native(&orphan).as_str()),
            Outcome::Kept,
            Some(allocated(&format!("{orphan}/file")))
        )
    );
    assert!(f.exists(&orphan));
}

// The `linux` rows need a file system that tells cases apart, and `node_realpath` answers with the
// case on disk on macOS.
#[cfg(any(target_os = "linux", windows))]
#[tokio::test]
async fn compares_thread_paths_with_host_casing_rules_and_excludes_existing_projects() {
    let f = live_fixture().await;
    f.set_threads(Vec::new());
    let parent = format!("{}/repository", f.config.worktrees_dir);
    let referenced = format!("{parent}/Referenced");
    let project = format!("{parent}/Project");
    let nested = format!("{parent}/Nested");
    for folder in [&referenced, &project, &nested] {
        mkdir(&format!("{folder}/child"));
        utime(folder);
    }
    f.state().project_roots = vec![f.repo.clone(), project, format!("{nested}/child")];
    store(&f, &[&f.worktree, &referenced.to_uppercase()]).await;
    let mut reported = paths(&f.run().await);
    reported.sort();
    let expected = if cfg!(windows) {
        Vec::new()
    } else {
        vec![referenced]
    };
    assert_eq!(reported, expected);
}

#[cfg(any(target_os = "linux", windows))]
fn assert_casing_row(report: &Report, reason: &str) {
    let entry = &report.entries[0];
    if cfg!(windows) {
        assert_eq!(said(entry), (Outcome::Kept, reason));
    } else {
        assert_eq!(entry.outcome, Outcome::Removed, "{}", entry.reason);
    }
}

#[cfg(any(target_os = "linux", windows))]
#[tokio::test]
async fn matches_a_terminal_at_the_worktree_root_with_host_casing_rules() {
    for field in ["cwd", "worktreePath"] {
        let f = live_fixture().await;
        let upper = f.worktree.to_uppercase();
        if field == "cwd" {
            f.terminal(&upper, None);
        } else {
            f.terminal(&f.repo, Some(&upper));
        }
        assert_casing_row(&swept(&f).await, "Open terminal");
    }
}

#[cfg(any(target_os = "linux", windows))]
#[tokio::test]
async fn matches_a_provider_session_at_the_worktree_root_with_host_casing_rules() {
    let f = live_fixture().await;
    f.open_session("session-1", "thread-1", &f.worktree.to_uppercase())
        .await;
    assert_casing_row(&swept(&f).await, "Provider session is still open");
}

fn big_folder(root: &str, relative: &str) {
    let folder = format!("{root}/{relative}");
    fs::create_dir_all(&folder).unwrap();
    let block = vec![0u8; 1024 * 1024];
    for part in 0..52 {
        fs::write(format!("{folder}/part-{part}.bin"), &block).unwrap();
    }
}

#[tokio::test]
async fn frees_installed_packages_in_a_kept_worktree_and_keeps_local_changes() {
    let f = fixture().await;
    let worktree = f.worktree.clone();
    fs::write(
        format!("{worktree}/.gitignore"),
        ".env\ndist/\nnode_modules/\ntarget/\n",
    )
    .unwrap();
    fs::write(format!("{worktree}/tracked.txt"), "edited\n").unwrap();
    fs::write(format!("{worktree}/.env"), "SECRET=1\n").unwrap();
    fs::create_dir_all(format!("{worktree}/dist")).unwrap();
    fs::write(format!("{worktree}/dist/app.js"), "built\n").unwrap();
    big_folder(&worktree, "node_modules");
    fs::create_dir_all(format!("{worktree}/target")).unwrap();
    fs::write(
        format!("{worktree}/target/CACHEDIR.TAG"),
        "Signature: 8a477f597d28d172789f06886806bc55\n",
    )
    .unwrap();
    big_folder(&worktree, "target");

    let report = swept(&f).await;
    let entry = found(&report, &worktree);
    assert_eq!(
        said(entry),
        (
            Outcome::Kept,
            "Has uncommitted changes (2 files). Deleted node_modules and target to free disk space"
        )
    );
    let freed = entry.bytes_freed.expect("freed bytes");
    assert!(freed >= 100 * 1024 * 1024, "{freed}");
    assert_eq!(report.bytes_freed, freed);
    assert!(!Path::new(&format!("{worktree}/node_modules")).exists());
    assert!(!Path::new(&format!("{worktree}/target")).exists());
    assert_eq!(read(&format!("{worktree}/tracked.txt")), "edited\n");
    assert_eq!(read(&format!("{worktree}/.env")), "SECRET=1\n");
    assert_eq!(read(&format!("{worktree}/dist/app.js")), "built\n");
}

#[tokio::test]
async fn leaves_a_worktree_with_an_open_terminal_alone() {
    let f = fixture().await;
    let worktree = f.worktree.clone();
    fs::write(format!("{worktree}/tracked.txt"), "edited\n").unwrap();
    fs::create_dir_all(format!("{worktree}/node_modules")).unwrap();
    fs::write(format!("{worktree}/node_modules/app.js"), "package\n").unwrap();
    f.terminal(&worktree, None);

    let report = swept(&f).await;
    let entry = found(&report, &worktree);
    assert_eq!(said(entry), (Outcome::Kept, "Open terminal"));
    assert!(Path::new(&format!("{worktree}/node_modules/app.js")).exists());
}

#[tokio::test]
async fn leaves_a_worktree_whose_thread_is_running_alone() {
    let f = fixture().await;
    let worktree = f.worktree.clone();
    f.update_thread(json!({ "status": "running", "activeRunId": "run-1" }));
    fs::write(format!("{worktree}/tracked.txt"), "edited\n").unwrap();
    fs::create_dir_all(format!("{worktree}/node_modules")).unwrap();
    fs::write(format!("{worktree}/node_modules/app.js"), "package\n").unwrap();

    let report = swept(&f).await;
    let entry = found(&report, &worktree);
    assert_eq!(
        said(entry),
        (Outcome::Kept, "Thread is running or has pending work")
    );
    assert!(Path::new(&format!("{worktree}/node_modules/app.js")).exists());
}

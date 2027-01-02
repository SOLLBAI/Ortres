//! `cleanupFixture`: a real repository with one worktree, a migrated database, and stand-ins for
//! the services cleanup asks. Git is the real one.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use crate::node_calls::test_link::FakeLink as _;
use std::collections::HashMap;
use std::fs;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, SystemTime};

use futures::StreamExt as _;
use futures::future::BoxFuture;
use ortres_fs::read_file::node_realpath;
use ortres_orchestration::sql_client::SqlClient;
use ortres_protocol::{CauseReason, Exit};
use ortres_shared::server_settings::ServerSettings;
use ortres_store::migrations::{RunMigrationsOptions, run_migration_module, run_migrations};
use ortres_store::payload_scalars::format_iso_millis;
use rusqlite::{Connection, params_from_iter};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::inputs::{Answer, CleanupLease, CleanupProject, StorageCleanupInputs};
use super::live::{is_live_of, node_lease, pull_request_of};
use super::records::clean_thread_records;
use super::service::{CleanupConfig, StorageCleanup};
use super::{BranchPullRequest, CleanupError, DAY_MS, Report, ReportEntry};
use crate::git_execute::{GitFailure, GitResult, GitRun, execute_git};
use crate::git_failure_detail::fetch_failure_detail;
use crate::node_calls::NodeCalls;
use crate::server_settings_codec::default_server_settings;
use crate::vcs_write::{WRITE_LEASE, WRITE_LEASE_RENEW};
use crate::workspace::task_folders::{RemoveTaskFolder, TaskFolderRemoval};
use crate::workspace::workspace_folders::TaskFolder;

/// `Date.parse("2026-06-10T12:00:00.000Z")`.
pub const NOW_MS: i64 = 1_781_092_800_000;
pub const AT: &str = "2026-01-01T00:00:00.000Z";

/// The ISO date `offset_ms` from now.
pub fn at(offset_ms: i64) -> String {
    format_iso_millis(NOW_MS + offset_ms)
}

/// Writes `over`'s keys over `base`'s.
pub fn with(mut base: Value, over: Value) -> Value {
    for (key, value) in over.as_object().unwrap() {
        base[key.as_str()] = value.clone();
    }
    base
}

/// `shell()`: an idle thread last touched ten days ago, with `over`'s fields.
pub fn shell(over: Value) -> Value {
    let base = json!({
        "id": "thread-1",
        "projectId": "project-1",
        "title": "Thread",
        "providerInstanceId": "codex",
        "worktreePath": null,
        "lineage": {
            "rootThreadId": "thread-1",
            "parentThreadId": null,
            "relationshipToParent": null,
        },
        "forkedFrom": null,
        "createdBy": "user",
        "creationSource": "web",
        "activeRunId": null,
        "latestVisibleMessage": null,
        "hasActionableProposedPlan": false,
        "deletedAt": null,
        "branch": null,
        "status": "idle",
        "activityRunStatus": null,
        "pendingRuntimeRequest": null,
        "pendingBackgroundTasks": [],
        "latestRunId": null,
        "latestRunRequestedAt": null,
        "latestRunStartedAt": null,
        "latestRunCompletedAt": null,
        "latestUserMessageAt": null,
        "createdAt": at(-30 * DAY_MS),
        "updatedAt": at(-10 * DAY_MS),
        "archivedAt": null,
        "settledOverride": null,
        "settledAt": null,
        "snoozedUntil": null,
        "snoozedAt": null,
    });
    with(base, over)
}

/// The spelling cleanup reports and lists: native separators.
pub fn native(path: &str) -> String {
    super::resolve(path)
}

/// Fails a test that would otherwise wait for ever.
pub async fn within<F: Future>(what: &str, future: F) -> F::Output {
    tokio::time::timeout(DEADLINE, future)
        .await
        .unwrap_or_else(|_| panic!("no answer within {DEADLINE:?}: {what}"))
}

pub const DEADLINE: Duration = Duration::from_secs(120);

pub fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn database() -> SqlClient {
    let connection = Connection::open_in_memory().unwrap();
    run_migrations(
        &connection,
        RunMigrationsOptions::default(),
        &run_migration_module,
        &mut |_| {},
    )
    .unwrap();
    SqlClient::new(connection)
}

pub async fn execute(sql: &SqlClient, statement: &str) {
    sql.run(|connection| connection.execute_batch(statement))
        .await
        .unwrap();
}

/// Inserts `values`, and `key` in every other column the table requires.
pub async fn insert(sql: &SqlClient, table: &str, key: &str, values: &[(&str, Option<&str>)]) {
    sql.run(|connection| {
        let required: Vec<String> = connection
            .prepare(&format!(
                "SELECT name FROM pragma_table_info('{table}')
                 WHERE (\"notnull\" = 1 AND dflt_value IS NULL) OR pk > 0"
            ))
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let mut columns: Vec<(String, Option<String>)> = values
            .iter()
            .map(|(name, value)| ((*name).to_owned(), value.map(str::to_owned)))
            .collect();
        for name in required {
            if !columns.iter().any(|(known, _)| *known == name) {
                // The triggers of these tables read JSON out of the payload.
                let value = if name == "payload_json" { "{}" } else { key };
                columns.push((name, Some(value.to_owned())));
            }
        }
        let names: Vec<&str> = columns.iter().map(|(name, _)| name.as_str()).collect();
        let marks = vec!["?"; columns.len()].join(", ");
        connection
            .execute(
                &format!(
                    "INSERT OR REPLACE INTO {table} ({}) VALUES ({marks})",
                    names.join(", ")
                ),
                params_from_iter(columns.iter().map(|(_, value)| value)),
            )
            .unwrap();
    })
    .await;
}

/// Runs real Git in `cwd` and returns its output; a failure panics.
pub async fn git(cwd: &str, args: &[&str]) -> String {
    let args = args.iter().map(|arg| (*arg).to_owned()).collect();
    let run = GitRun::new("cleanup-test", cwd, args);
    match execute_git("git", &run).await {
        Ok(result) => result.stdout,
        Err(failure) => panic!("git failed in {cwd}: {failure:?}"),
    }
}

/// Dates every file and folder below `root` (and `root`) at the start of time, so an old worktree
/// is old throughout.
pub fn age_tree(root: &str) {
    let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1);
    if let Ok(entries) = fs::read_dir(root) {
        for entry in entries.flatten() {
            let target = entry.path();
            let Ok(metadata) = fs::symlink_metadata(&target) else {
                continue;
            };
            if metadata.is_symlink() {
                continue;
            }
            if metadata.is_dir() {
                age_tree(target.to_str().unwrap());
            } else {
                set_modified(&target, old);
            }
        }
    }
    set_modified(std::path::Path::new(root), old);
}

fn set_modified(path: &std::path::Path, to: SystemTime) {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        // FILE_WRITE_ATTRIBUTES, and FILE_FLAG_BACKUP_SEMANTICS to open a directory.
        options.access_mode(0x0100).custom_flags(0x0200_0000);
    }
    // A read-only file of a Git object store cannot always be opened; the folder's date is enough.
    if let Ok(file) = options.open(path) {
        let _ = file.set_modified(to);
    }
}

/// Stands in for the task folder service.
pub trait FakeTaskFolders: Send + Sync {
    fn find<'a>(&'a self, target: &'a str) -> BoxFuture<'a, Option<TaskFolder>>;
    fn remove<'a>(
        &'a self,
        root: &'a str,
        input: RemoveTaskFolder<'a>,
    ) -> Answer<'a, TaskFolderRemoval>;
}

type Hook = Arc<dyn Fn() + Send + Sync>;

pub struct State {
    pub settings: ServerSettings,
    pub threads: Vec<Value>,
    /// Project `n` is `project-{n}`.
    pub project_roots: Vec<String>,
    pub pull_requests: HashMap<String, BranchPullRequest>,
    pub live_sessions: bool,
    pub on_live_check: Option<Hook>,
}

#[derive(Default)]
pub struct Counts {
    /// The folders Git ran in.
    pub git_folders: Mutex<Vec<String>>,
    pub status_commands: AtomicUsize,
    pub snapshot_reads: AtomicUsize,
    pub session_live_checks: AtomicUsize,
}

pub struct Fake {
    pub state: Mutex<State>,
    pub counts: Counts,
    /// Writes a late tracked edit right before Git's own clean check.
    pub edit_before_removal: AtomicBool,
    worktree: String,
    /// Set once: a removal borrows it for as long as the fake.
    pub task_folders: OnceLock<Arc<dyn FakeTaskFolders>>,
    sql: SqlClient,
    /// Lets the real lease say it was lost, after Node gave it.
    pub leases_lost: Arc<AtomicBool>,
    pub leases_refused: Arc<AtomicBool>,
    node: OnceLock<Arc<NodeCalls>>,
    /// When set, liveness and pull requests are asked of this Node instead of read here.
    pub questions: Mutex<Option<Arc<NodeCalls>>>,
}

/// The server's own lease, which a test can declare lost.
struct FakeLease(Box<dyn CleanupLease>, Arc<AtomicBool>);

impl CleanupLease for FakeLease {
    fn is_held(&self) -> bool {
        self.0.is_held() && !self.1.load(Ordering::SeqCst)
    }
}

/// Answers the lease requests as Node does.
fn lease_node(refused: Arc<AtomicBool>) -> Arc<NodeCalls> {
    let node = Arc::new(NodeCalls::default());
    let mut requests = node.subscribe();
    let answering = Arc::clone(&node);
    tokio::spawn(async move {
        while let Some(Ok(batch)) = requests.next().await {
            for request in batch {
                let id = request["id"].as_u64().unwrap();
                let exit = match request["tag"].as_str().unwrap() {
                    WRITE_LEASE if refused.load(Ordering::SeqCst) => {
                        Exit::Failure(vec![CauseReason::Die(json!("refused"))])
                    }
                    WRITE_LEASE_RENEW => Exit::Success(Value::Bool(true)),
                    _ => Exit::Success(Value::Null),
                };
                answering.answer(id, exit);
            }
        }
    });
    node
}

fn git_failure(failure: GitFailure) -> CleanupError {
    match failure {
        GitFailure::Error(error) => CleanupError::Git(error),
        GitFailure::Deferred => CleanupError::Failed("git did not run".into()),
    }
}

impl Fake {
    fn late_edit(&self) {
        if self.edit_before_removal.load(Ordering::SeqCst) {
            fs::write(format!("{}/tracked.txt", self.worktree), "late edit\n").unwrap();
        }
    }

    async fn output(&self, cwd: &str, args: &[&str]) -> Result<GitResult, CleanupError> {
        let args = args.iter().map(|arg| (*arg).to_owned()).collect();
        let mut run = GitRun::new("cleanup-test", cwd, args);
        run.allow_non_zero_exit = true;
        execute_git("git", &run).await.map_err(git_failure)
    }
}

impl StorageCleanupInputs for Fake {
    fn workspace_lease<'a>(&'a self, path: &'a str) -> Answer<'a, Box<dyn CleanupLease>> {
        Box::pin(async move {
            let refused = Arc::clone(&self.leases_refused);
            let node = self.node.get_or_init(|| lease_node(refused));
            let lease = node_lease(node, path).await?;
            let lost = Arc::clone(&self.leases_lost);
            Ok(Box::new(FakeLease(lease, lost)) as Box<dyn CleanupLease>)
        })
    }
    fn clean_thread_records(&self) -> Answer<'_, ()> {
        Box::pin(clean_thread_records(&self.sql, self))
    }
    fn get_settings(&self) -> Answer<'_, ServerSettings> {
        Box::pin(async { Ok(locked(&self.state).settings.clone()) })
    }
    fn list_shells(&self) -> Answer<'_, Vec<CleanupProject>> {
        Box::pin(async {
            Ok((locked(&self.state).project_roots.iter().enumerate())
                .map(|(index, root)| CleanupProject {
                    id: format!("project-{}", index + 1),
                    workspace_root: root.clone(),
                })
                .collect())
        })
    }
    fn list_projects(&self) -> Answer<'_, Vec<CleanupProject>> {
        self.list_shells()
    }
    fn get_shell_snapshot(&self) -> Answer<'_, Vec<Value>> {
        Box::pin(async {
            self.counts.snapshot_reads.fetch_add(1, Ordering::SeqCst);
            let state = locked(&self.state);
            let roots: Vec<&str> = state
                .threads
                .iter()
                .filter(|thread| thread["deletedAt"].is_null())
                .filter(|thread| thread["worktreePath"].as_str().is_some())
                .filter_map(|thread| thread["lineage"]["rootThreadId"].as_str())
                .collect();
            Ok(state
                .threads
                .iter()
                .filter(|thread| thread["deletedAt"].is_null())
                .filter(|thread| {
                    thread["worktreePath"].as_str().is_some()
                        || thread["lineage"]["rootThreadId"]
                            .as_str()
                            .is_some_and(|root| roots.contains(&root))
                })
                .cloned()
                .collect())
        })
    }
    fn get_thread_worktree_paths(&self) -> Answer<'_, Vec<(String, String)>> {
        Box::pin(async {
            Ok((locked(&self.state).threads.iter())
                .filter(|thread| thread["deletedAt"].is_null())
                .filter_map(|thread| {
                    let path = thread["worktreePath"].as_str()?;
                    Some((thread["id"].as_str()?.to_owned(), path.to_owned()))
                })
                .collect())
        })
    }
    fn get_thread_shell<'a>(&'a self, thread_id: &'a str) -> Answer<'a, Option<Value>> {
        Box::pin(async move {
            Ok((locked(&self.state).threads.iter())
                .find(|thread| thread["id"] == thread_id)
                .cloned())
        })
    }
    fn is_live<'a>(&'a self, provider_session_id: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(async {
            let node = locked(&self.questions).clone();
            if let Some(node) = node {
                return is_live_of(&node, provider_session_id).await;
            }
            self.counts
                .session_live_checks
                .fetch_add(1, Ordering::SeqCst);
            let (live, hook) = {
                let state = locked(&self.state);
                (state.live_sessions, state.on_live_check.clone())
            };
            if let Some(hook) = hook {
                hook();
            }
            live
        })
    }
    fn branch_pull_request<'a>(
        &'a self,
        cwd: &'a str,
        branch: &'a str,
    ) -> Answer<'a, Option<BranchPullRequest>> {
        Box::pin(async move {
            let node = locked(&self.questions).clone();
            if let Some(node) = node {
                return pull_request_of(&node, cwd, branch).await;
            }
            Ok(locked(&self.state).pull_requests.get(branch).cloned())
        })
    }
    fn invalidate_status<'a>(&'a self, _cwd: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
    fn current_branch<'a>(&'a self, cwd: &'a str) -> Answer<'a, Option<String>> {
        Box::pin(async move {
            let result = self.output(cwd, &["branch", "--show-current"]).await?;
            let branch = result.stdout.trim();
            Ok((!branch.is_empty()).then(|| branch.to_owned()))
        })
    }
    fn reconcile_branch<'a>(&'a self, cwd: &'a str, ref_name: Option<&'a str>) -> Answer<'a, ()> {
        Box::pin(async move {
            let Some(branch) = ref_name else {
                return Ok(());
            };
            for thread in &mut locked(&self.state).threads {
                let same = thread["worktreePath"]
                    .as_str()
                    .is_some_and(|path| node_realpath(path).is_ok_and(|real| real == cwd));
                if same {
                    thread["branch"] = json!(branch);
                }
            }
            Ok(())
        })
    }
    fn find_task_folder<'a>(&'a self, target: &'a str) -> Answer<'a, Option<TaskFolder>> {
        Box::pin(async move {
            Ok(match self.task_folders.get() {
                Some(service) => service.find(target).await,
                None => None,
            })
        })
    }
    fn remove_task_folder<'a>(
        &'a self,
        root: &'a str,
        input: RemoveTaskFolder<'a>,
    ) -> Answer<'a, TaskFolderRemoval> {
        Box::pin(async move {
            match self.task_folders.get() {
                Some(service) => service.remove(root, input).await,
                None => Err(CleanupError::Failed("no task folders".into())),
            }
        })
    }
    fn execute<'a>(&'a self, run: GitRun<'a>) -> Answer<'a, GitResult> {
        Box::pin(async move {
            locked(&self.counts.git_folders).push(run.cwd.to_owned());
            if run.args.first().is_some_and(|arg| arg == "status") {
                self.counts.status_commands.fetch_add(1, Ordering::SeqCst);
            }
            if run.args.iter().any(|arg| arg == "--porcelain") {
                self.late_edit();
            }
            execute_git("git", &run).await.map_err(git_failure)
        })
    }
    fn resolve_commit<'a>(&'a self, cwd: &'a str, revision: &'a str) -> Answer<'a, String> {
        Box::pin(async move {
            let commit = format!("{revision}^{{commit}}");
            let result = self
                .output(cwd, &["rev-parse", "--verify", &commit])
                .await?;
            match result.exit_code {
                Some(0) => Ok(result.stdout.trim().to_owned()),
                _ => Err(CleanupError::Failed(format!("cannot resolve {revision}"))),
            }
        })
    }
    fn resolve_primary_remote_name<'a>(&'a self, cwd: &'a str) -> Answer<'a, String> {
        Box::pin(async move {
            let remotes = self.output(cwd, &["remote"]).await?.stdout;
            let names: Vec<&str> = remotes.lines().collect();
            let primary = names.iter().find(|name| **name == "origin");
            Ok((*primary.or(names.first()).unwrap()).to_owned())
        })
    }
    fn resolve_default_branch_name<'a>(
        &'a self,
        cwd: &'a str,
        remote_name: &'a str,
    ) -> Answer<'a, Option<String>> {
        Box::pin(async move {
            let head = format!("refs/remotes/{remote_name}/HEAD");
            let result = self.output(cwd, &["symbolic-ref", &head]).await?;
            let prefix = format!("refs/remotes/{remote_name}/");
            Ok((result.exit_code == Some(0))
                .then(|| {
                    result
                        .stdout
                        .trim()
                        .strip_prefix(&prefix)
                        .map(str::to_owned)
                })
                .flatten())
        })
    }
    fn fetch_remote_tracking_branch<'a>(
        &'a self,
        cwd: &'a str,
        remote_name: &'a str,
        remote_branch: &'a str,
    ) -> Answer<'a, ()> {
        Box::pin(async move {
            let refspec =
                format!("+refs/heads/{remote_branch}:refs/remotes/{remote_name}/{remote_branch}");
            let args = ["fetch", "--quiet", "--no-tags", remote_name, &refspec];
            let result = self.output(cwd, &args).await?;
            match result.exit_code {
                Some(0) => Ok(()),
                // Worded as `GitVcsDriver.fetchRemoteTrackingBranch` words it.
                _ => Err(CleanupError::Failed(
                    fetch_failure_detail(&result.stderr)
                        .map_or_else(|| result.stderr.trim().to_owned(), str::to_owned),
                )),
            }
        })
    }
    fn list_worktree_paths<'a>(&'a self, cwd: &'a str) -> Answer<'a, Vec<String>> {
        Box::pin(async move {
            let listing = self
                .output(cwd, &["worktree", "list", "--porcelain"])
                .await?;
            Ok((listing.stdout.lines())
                .filter_map(|line| line.strip_prefix("worktree ").map(str::to_owned))
                .collect())
        })
    }
    fn remove_linked_worktree<'a>(
        &'a self,
        repository: &'a str,
        worktree_path: &'a str,
        force: bool,
        _lease: &'a dyn CleanupLease,
    ) -> Answer<'a, ()> {
        Box::pin(async move {
            self.late_edit();
            let mut args = vec!["worktree", "remove"];
            if force {
                args.push("--force");
            }
            args.push(worktree_path);
            let result = self.output(repository, &args).await?;
            match result.exit_code {
                Some(0) => Ok(()),
                _ => Err(CleanupError::Failed(result.stderr.trim().to_owned())),
            }
        })
    }
}

pub struct Fixture {
    pub service: Arc<StorageCleanup>,
    pub fake: Arc<Fake>,
    pub sql: SqlClient,
    pub config: CleanupConfig,
    /// The project checkout.
    pub repo: String,
    /// A clean worktree of `repo` on branch `feature`, used by `thread-1`.
    pub worktree: String,
    /// What the clock says.
    pub now: Arc<AtomicI64>,
    /// Everything above lives in here and is removed with the fixture.
    pub tmp: TempDir,
}

/// `cleanupFixture()`: worktrees go after eight days of inactivity or with their deleted thread.
pub async fn fixture() -> Fixture {
    fixture_with(json!({ "worktreeAfterDays": 8, "worktreeOnDelete": true })).await
}

/// `cleanupFixture(storageCleanup)`: `policy` goes over the default `storageCleanup`.
pub async fn fixture_with(policy: Value) -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let base = node_realpath(tmp.path().to_str().unwrap()).unwrap();
    let below = |name: &str| native(&format!("{base}/{name}"));
    let repo = below("repo");
    let worktrees_dir = below("worktrees");
    let config = CleanupConfig {
        base_dir: below("home"),
        state_dir: below("home/state"),
        worktrees_dir: worktrees_dir.clone(),
        browser_artifacts_dir: below("home/browser-artifacts"),
        logs_dir: below("home/logs"),
        provider_event_log_path: below("home/logs/provider/events.log"),
        home_directory: below("home"),
    };
    for directory in [&repo, &worktrees_dir, &config.state_dir] {
        fs::create_dir_all(directory).unwrap();
    }
    git(&repo, &["init", "-b", "main"]).await;
    git(&repo, &["config", "user.email", "cleanup@example.test"]).await;
    git(&repo, &["config", "user.name", "Cleanup test"]).await;
    git(&repo, &["config", "core.autocrlf", "false"]).await;
    fs::write(format!("{repo}/tracked.txt"), "original\n").unwrap();
    fs::write(format!("{repo}/.gitignore"), ".env\ndist/\nnode_modules/\n").unwrap();
    git(&repo, &["add", "."]).await;
    git(&repo, &["commit", "-m", "initial"]).await;
    let worktree = native(&format!("{worktrees_dir}/feature"));
    git(&repo, &["worktree", "add", "-b", "feature", &worktree]).await;

    let mut settings = default_server_settings().as_object().unwrap().clone();
    let cleanup = settings["storageCleanup"].clone();
    settings.insert("storageCleanup".to_owned(), with(cleanup, policy));
    let sql = database();
    let fake = Arc::new(Fake {
        state: Mutex::new(State {
            settings,
            threads: vec![shell(
                json!({ "branch": "feature", "worktreePath": worktree }),
            )],
            project_roots: vec![repo.clone()],
            pull_requests: HashMap::new(),
            live_sessions: true,
            on_live_check: None,
        }),
        counts: Counts::default(),
        edit_before_removal: AtomicBool::new(false),
        worktree: worktree.clone(),
        task_folders: OnceLock::new(),
        sql: sql.clone(),
        leases_lost: Arc::default(),
        leases_refused: Arc::default(),
        node: OnceLock::new(),
        questions: Mutex::default(),
    });
    insert_project(&sql, "project-1", &repo).await;
    let now = Arc::new(AtomicI64::new(NOW_MS));
    let clock = Arc::clone(&now);
    let service = StorageCleanup::new(
        Arc::clone(&fake) as Arc<dyn StorageCleanupInputs>,
        sql.clone(),
        config.clone(),
        Arc::new(move || clock.load(Ordering::SeqCst)),
    );
    Fixture {
        service,
        fake,
        sql,
        config,
        repo,
        worktree,
        now,
        tmp,
    }
}

pub async fn insert_project(sql: &SqlClient, id: &str, workspace_root: &str) {
    let values = [
        ("project_id", Some(id)),
        ("workspace_root", Some(workspace_root)),
    ];
    insert(sql, "projection_projects", AT, &values).await;
}

impl Fixture {
    pub fn state(&self) -> MutexGuard<'_, State> {
        locked(&self.fake.state)
    }

    pub fn set_threads(&self, threads: Vec<Value>) {
        self.state().threads = threads;
    }

    /// Writes `over` into `thread-1`.
    pub fn update_thread(&self, over: Value) {
        let mut state = self.state();
        let thread = state.threads[0].clone();
        state.threads[0] = with(thread, over);
    }

    /// Writes `over` into `storageCleanup`.
    pub fn set_policy(&self, over: Value) {
        let mut state = self.state();
        let cleanup = state.settings["storageCleanup"].clone();
        state
            .settings
            .insert("storageCleanup".to_owned(), with(cleanup, over));
    }

    pub fn set_setting(&self, key: &str, value: Value) {
        self.state().settings.insert(key.to_owned(), value);
    }

    /// Stores a deleted thread as the projection does.
    pub async fn delete_thread(&self, thread: Value) {
        let thread = with(thread, json!({ "deletedAt": at(-DAY_MS) }));
        let payload = thread.to_string();
        let values = [
            ("thread_id", thread["id"].as_str()),
            ("project_id", thread["projectId"].as_str()),
            ("deleted_at", thread["deletedAt"].as_str()),
            ("payload_json", Some(payload.as_str())),
        ];
        insert(
            &self.sql,
            "orchestration_v2_projection_threads",
            AT,
            &values,
        )
        .await;
        let id = thread["id"].clone();
        self.state().threads.retain(|other| other["id"] != id);
    }

    /// A stored provider session that is not stopped.
    pub async fn open_session(&self, id: &str, thread_id: &str, cwd: &str) {
        let payload = json!({ "id": id, "cwd": cwd, "status": "ready" }).to_string();
        let values = [
            ("provider_session_id", Some(id)),
            ("thread_id", Some(thread_id)),
            ("status", Some("ready")),
            ("payload_json", Some(payload.as_str())),
        ];
        insert(
            &self.sql,
            "orchestration_v2_projection_provider_sessions",
            AT,
            &values,
        )
        .await;
    }

    /// Deletion work of a thread in the outbox.
    pub async fn set_outbox(&self, thread_id: &str, status: &str) {
        let values = [("thread_id", Some(thread_id)), ("status", Some(status))];
        insert(&self.sql, "orchestration_v2_effect_outbox", AT, &values).await;
    }

    pub async fn schedule_task(&self, thread_id: &str) {
        let values = [("thread_id", Some(thread_id)), ("enabled", Some("1"))];
        insert(&self.sql, "scheduled_tasks", thread_id, &values).await;
    }

    pub fn terminal(&self, cwd: &str, worktree_path: Option<&str>) {
        self.service.note_terminal_event(&json!({
            "type": "upsert",
            "terminal": {
                "threadId": "thread-1",
                "terminalId": "terminal-1",
                "status": "running",
                "cwd": cwd,
                "worktreePath": worktree_path,
            },
        }));
    }

    pub async fn run(&self) -> Report {
        within("run_now", self.service.run_now()).await.unwrap()
    }

    pub fn exists(&self, path: &str) -> bool {
        std::path::Path::new(path).exists()
    }

    /// The reason of the entry for `path`.
    pub fn entry<'a>(report: &'a Report, path: &str) -> Option<&'a ReportEntry> {
        report
            .entries
            .iter()
            .find(|entry| (entry.path.as_deref()).is_some_and(|told| native(told) == native(path)))
    }
}

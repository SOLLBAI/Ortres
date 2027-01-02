//! `StorageCleanup` over this server's database, Git, terminals and task folders, and the calls
//! for what is held in memory. No answer keeps.

use std::sync::{Arc, LazyLock, OnceLock};
use std::time::Duration;

use futures::StreamExt as _;
use futures::future::{BoxFuture, ready};
use futures::stream::BoxStream;
use ortres_orchestration::event_sink::write_effect::WriteWithEffectsInput;
use ortres_orchestration::sql_client::SqlClient;
use ortres_protocol::Failure;
use ortres_provider::provider_core::server_id_allocator::{allocate, derive};
use ortres_shared::server_settings::ServerSettings;
use ortres_store::payload_scalars::format_iso_millis;
use ortres_store::shell_snapshot::{get_shell_snapshot, get_thread_shell_by_value};
use ortres_store::shell_thread_rows::ShellRowOptions;
use serde_json::{Value, json};
use tokio::sync::{OnceCell, watch};

use super::inputs::{Answer, CleanupLease, CleanupProject, StorageCleanupInputs};
use super::records::clean_thread_records;
use super::service::{CleanupConfig, StartSources, StorageCleanup};
use super::{BranchPullRequest, CleanupError, Report, format_names};
use crate::forge::source_control_definitions::registry::built_in_source_control_definitions;
use crate::git_execute::{GitFailure, GitResult, GitRun};
use crate::git_worktree_remove::{listed_worktree_paths, normalize_fallback_list};
use crate::node_calls::NodeCalls;
use crate::orchestrator_runtime::run::running;
use crate::owned_tables::{Caller, OwnedTables};
use crate::project_shells;
use crate::server_source_control_host::SourceControlGitRemoteBranch;
use crate::source_control::server_source_control_host::git::HostGit;
use crate::vcs_branch::VcsState;
use crate::vcs_write::{WriteLease, WriteLock};
use crate::workspace::restore_missing_worktree::TaskFolders as _;
use crate::workspace::task_folders::live::LiveTaskFolders;
use crate::workspace::task_folders::{Kept, RemoveTaskFolder, TaskFolderRemoval};
use crate::workspace::workspace_folders::TaskFolder;
use crate::workspace_paths::path_resolve;

const SETTINGS: &str = "storageCleanupSettings";
const PATHS: &str = "storageCleanupPaths";
const IS_LIVE: &str = "storageCleanupIsLive";
const PULL_REQUEST: &str = "storageCleanupPullRequest";
const RECONCILE_BRANCH: &str = "storageCleanupReconcileBranch";
const THREAD_RECORDS: &str = "storageCleanupThreadRecords";
const INVALIDATE_STATUS: &str = "invalidateStatus";

const CALL_TIMEOUT: Duration = Duration::from_secs(10);
/// Past Node's own 40 s limit on an answer (`HANDLER_TIMEOUT`).
const SLOW_CALL_TIMEOUT: Duration = Duration::from_secs(45);
/// Node does not limit these: they delete the rows of every deleted thread.
const RECORDS_TIMEOUT: Duration = Duration::from_secs(10 * 60);

static GIT: OnceLock<String> = OnceLock::new();
static CLEANUP: OnceCell<Arc<StorageCleanup>> = OnceCell::const_new();
static REPORTS: LazyLock<watch::Sender<Option<Report>>> =
    LazyLock::new(|| watch::Sender::new(None));

/// The Git executable Node resolved, once it is known.
pub fn set_git(git: Option<&str>) {
    if let Some(git) = git {
        let _ = GIT.set(git.to_owned());
    }
}

/// `StorageCleanup.reports`.
pub fn reports() -> watch::Receiver<Option<Report>> {
    REPORTS.subscribe()
}

fn failed(error: impl std::fmt::Display) -> CleanupError {
    CleanupError::Failed(error.to_string())
}

async fn ask(
    node: &NodeCalls,
    tag: &str,
    payload: Value,
    timeout: Duration,
) -> Result<Value, CleanupError> {
    let answer = node.call(tag, payload, timeout).await;
    answer.map_err(|_| CleanupError::Failed(format!("Node did not answer {tag}")))
}

/// The one instance: its queue lets one sweep run at a time.
pub async fn cleanup(
    vcs: &Arc<VcsState>,
    tables: &Arc<OwnedTables>,
) -> Result<Arc<StorageCleanup>, CleanupError> {
    let made = CLEANUP.get_or_try_init(|| async {
        let git = GIT.get().ok_or_else(|| failed("Git is not available"))?;
        let sql = tables.reader().await;
        let sql = sql.ok_or_else(|| failed("The database is not ready"))?;
        let paths = ask(vcs.node(), PATHS, json!({}), SLOW_CALL_TIMEOUT).await?;
        let path = |key: &str| {
            let path = paths[key].as_str().filter(|path| !path.is_empty());
            path.map(str::to_owned)
                .ok_or_else(|| failed(format!("Node gave no {key}")))
        };
        let logs_dir = path("logsDir")?;
        let provider_event_log_path = paths["providerEventLogPath"]
            .as_str()
            .filter(|path| !path.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                crate::worktrees_directory::join(
                    &crate::worktrees_directory::join(&logs_dir, "provider"),
                    "events.log",
                )
            });
        let config = CleanupConfig {
            base_dir: path("baseDir")?,
            state_dir: path("stateDir")?,
            worktrees_dir: path("worktreesDir")?,
            browser_artifacts_dir: path("browserArtifactsDir")?,
            logs_dir,
            provider_event_log_path,
            home_directory: path("homeDirectory")?,
        };
        let definitions = built_in_source_control_definitions().map_err(|_| failed("Git host"))?;
        let inputs = Arc::new(LiveInputs {
            vcs: Arc::clone(vcs),
            tables: Arc::clone(tables),
            git: git.clone(),
            host: HostGit::new(git.clone(), Arc::new(definitions))
                .locked_by(Arc::clone(vcs.node())),
            sql: sql.clone(),
        });
        // Without the terminals here a shell in a worktree could not be seen.
        let host = crate::terminal_rpc::TERMINALS.host();
        let host = host.map_err(|_| failed("Terminals are not ready"))?;
        let clock = Arc::new(crate::owned_tables::now_millis);
        let service = StorageCleanup::with_reports(inputs, sql, config, clock, REPORTS.clone());
        let listener = Arc::downgrade(&service);
        // The host keeps the subscriber for as long as the process runs.
        let subscription = host.subscribe_metadata(Arc::new(move |event| {
            if let Some(service) = listener.upgrade() {
                service.note_terminal_event(event);
            }
        }));
        std::mem::forget(subscription);
        Ok::<_, CleanupError>(service)
    });
    made.await.cloned()
}

/// What [`start`] started, until dropped.
pub struct Started(Arc<StorageCleanup>);

impl Drop for Started {
    fn drop(&mut self) {
        self.0.stop();
    }
}

/// Starts the sweeps on activation, on settings changes and on domain events.
pub async fn start(
    vcs: &Arc<VcsState>,
    tables: &Arc<OwnedTables>,
    activated: BoxFuture<'static, ()>,
    settings_changed: BoxStream<'static, Value>,
) -> Result<Started, CleanupError> {
    let service = cleanup(vcs, tables).await?;
    let threads = running().map_err(failed)?;
    let events = threads.runtime.threads.management().stream_domain_events();
    let domain_events = events.scan((), |(), event| {
        let event = event.inspect_err(|error| {
            tracing::warn!(%error, "Storage cleanup event stream failed");
        });
        ready(event.ok())
    });
    let node = Arc::clone(vcs.node());
    let settings_changes = settings_changed.filter_map(move |_| {
        let node = Arc::clone(&node);
        async move { settings_of(&node).await.ok() }
    });
    let sources = StartSources {
        activated,
        settings_changes: settings_changes.boxed(),
        domain_events: domain_events.boxed(),
    };
    service.start(sources).await?;
    Ok(Started(service))
}

async fn settings_of(node: &Arc<NodeCalls>) -> Result<ServerSettings, CleanupError> {
    let answer = ask(node, SETTINGS, json!({}), SLOW_CALL_TIMEOUT).await?;
    serde_json::from_value(answer).map_err(failed)
}

/// Only a clear `false` lets go.
pub(super) async fn is_live_of(node: &Arc<NodeCalls>, provider_session_id: &str) -> bool {
    let payload = json!({ "providerSessionId": provider_session_id });
    let answer = ask(node, IS_LIVE, payload, SLOW_CALL_TIMEOUT).await;
    answer.ok() != Some(Value::Bool(false))
}

/// A lookup Node did not answer is an error, never "no pull request".
pub(super) async fn pull_request_of(
    node: &Arc<NodeCalls>,
    cwd: &str,
    branch: &str,
) -> Result<Option<BranchPullRequest>, CleanupError> {
    let payload = json!({ "cwd": cwd, "branch": branch });
    let answer = ask(node, PULL_REQUEST, payload, SLOW_CALL_TIMEOUT).await?;
    if answer.is_null() {
        return Ok(None);
    }
    let text = |key: &str| {
        let value = answer[key].as_str().map(str::to_owned);
        value.ok_or_else(|| failed("Node gave no pull request"))
    };
    Ok(Some(BranchPullRequest {
        state: text("state")?,
        head_ref: text("headRef")?,
        base_ref: text("baseRef")?,
        head_sha: answer["headSha"].as_str().map(str::to_owned),
    }))
}

pub(super) async fn node_lease(
    node: &Arc<NodeCalls>,
    path: &str,
) -> Result<Box<dyn CleanupLease>, CleanupError> {
    let lease = WriteLease::acquire(node, path, WriteLock::Workspace).await;
    let lease = lease.ok_or_else(|| failed("The workspace is in use"))?;
    // The wait may have used up the lease's time, and `is_held` counts from a renewal.
    if !lease.renews().await {
        return Err(failed("The workspace is in use"));
    }
    Ok(Box::new(Lease(lease)))
}

/// Fails with `OrtresdDefer` when the sweep and its report are Node's: the database is newer than
/// this build, or there is no Git or no terminals here to check against.
pub async fn ensure_ours(tables: &OwnedTables, caller: Caller) -> Result<(), Failure> {
    tables.ensure_owned(caller).await?;
    if GIT.get().is_none() || !crate::terminal_rpc::TERMINALS.are_here() {
        return Err(Failure::Die(
            json!({ "_tag": "OrtresdDefer", "reason": "gate" }),
        ));
    }
    Ok(())
}

struct Lease(WriteLease);

impl CleanupLease for Lease {
    fn is_held(&self) -> bool {
        self.0.is_held()
    }
}

struct LiveInputs {
    vcs: Arc<VcsState>,
    tables: Arc<OwnedTables>,
    git: String,
    host: HostGit,
    sql: SqlClient,
}

impl LiveInputs {
    async fn task_folders(&self) -> Result<LiveTaskFolders, CleanupError> {
        LiveTaskFolders::open(&self.vcs, &self.tables, &self.git)
            .await
            .map_err(|_| failed("Task folders are not available"))
    }

    async fn git_result<T>(
        &self,
        result: impl Future<Output = Result<T, GitFailure>>,
    ) -> Result<T, CleanupError> {
        result.await.map_err(|error| match error {
            GitFailure::Error(error) => CleanupError::Git(error),
            GitFailure::HandBack => failed("Failed to spawn Git process."),
        })
    }
}

impl StorageCleanupInputs for LiveInputs {
    fn get_settings(&self) -> Answer<'_, ServerSettings> {
        Box::pin(settings_of(self.vcs.node()))
    }

    fn list_shells(&self) -> Answer<'_, Vec<CleanupProject>> {
        Box::pin(async {
            let shells = self
                .sql
                .read(|connection| project_shells::list_shells(connection, None))
                .await
                .ok_or_else(|| failed("Could not read the projects"))?;
            shells
                .iter()
                .map(|shell| {
                    let text = |key: &str| shell[key].as_str().map(str::to_owned);
                    Some(CleanupProject {
                        id: text("id")?,
                        workspace_root: text("workspaceRoot")?,
                    })
                })
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| failed("Could not read the projects"))
        })
    }

    fn list_projects(&self) -> Answer<'_, Vec<CleanupProject>> {
        Box::pin(async {
            self.sql
                .read(|connection| {
                    let mut statement = connection
                        .prepare("SELECT project_id, workspace_root FROM projection_projects")?;
                    statement
                        .query_map([], |row| {
                            Ok(CleanupProject {
                                id: row.get(0)?,
                                workspace_root: row.get(1)?,
                            })
                        })?
                        .collect::<rusqlite::Result<Vec<_>>>()
                })
                .await
                .map_err(failed)
        })
    }

    fn get_shell_snapshot(&self) -> Answer<'_, Vec<Value>> {
        Box::pin(async {
            let snapshot = self
                .sql
                .read(|connection| get_shell_snapshot(connection, &ShellRowOptions::default()))
                .await;
            let threads = snapshot.and_then(|snapshot| {
                let list = |key: &str| snapshot[key].as_array().cloned();
                Some([list("threads")?, list("archivedThreads")?].concat())
            });
            threads.ok_or_else(|| failed("Could not read the threads"))
        })
    }

    fn get_thread_worktree_paths(&self) -> Answer<'_, Vec<(String, String)>> {
        Box::pin(async {
            self.sql
                .read(|connection| {
                    let mut statement = connection.prepare(
                        "
        SELECT thread_id, json_extract(payload_json, '$.worktreePath') AS worktree_path
        FROM orchestration_v2_projection_threads
        WHERE deleted_at IS NULL
          AND json_extract(payload_json, '$.worktreePath') IS NOT NULL
      ",
                    )?;
                    statement
                        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                        .collect::<rusqlite::Result<Vec<_>>>()
                })
                .await
                .map_err(failed)
        })
    }

    fn get_thread_shell<'a>(&'a self, thread_id: &'a str) -> Answer<'a, Option<Value>> {
        Box::pin(async move {
            let shell = self
                .sql
                .read(|connection| get_thread_shell_by_value(connection, thread_id))
                .await;
            shell.ok_or_else(|| failed("Could not read the thread"))
        })
    }

    fn is_live<'a>(&'a self, provider_session_id: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(is_live_of(self.vcs.node(), provider_session_id))
    }

    fn branch_pull_request<'a>(
        &'a self,
        cwd: &'a str,
        branch: &'a str,
    ) -> Answer<'a, Option<BranchPullRequest>> {
        Box::pin(pull_request_of(self.vcs.node(), cwd, branch))
    }

    fn invalidate_status<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            crate::vcs_write::refresh_status_after_removal(&self.vcs, cwd, cwd);
            let payload = json!({ "cwd": cwd });
            let _ = ask(self.vcs.node(), INVALIDATE_STATUS, payload, CALL_TIMEOUT).await;
        })
    }

    fn current_branch<'a>(&'a self, cwd: &'a str) -> Answer<'a, Option<String>> {
        Box::pin(async move {
            self.git_result(crate::git_worktree_base_run::current_branch(&self.git, cwd))
                .await
        })
    }

    fn reconcile_branch<'a>(&'a self, cwd: &'a str, ref_name: Option<&'a str>) -> Answer<'a, ()> {
        Box::pin(async move {
            let payload = json!({ "cwd": cwd, "refName": ref_name });
            ask(
                self.vcs.node(),
                RECONCILE_BRANCH,
                payload,
                SLOW_CALL_TIMEOUT,
            )
            .await?;
            Ok(())
        })
    }

    fn clean_thread_records(&self) -> Answer<'_, ()> {
        Box::pin(async {
            // Only the owner of the threads writes their tables.
            if let Ok(threads) = running() {
                return clean_thread_records(&threads.runtime.stores.sql, self).await;
            }
            ask(self.vcs.node(), THREAD_RECORDS, json!({}), RECORDS_TIMEOUT).await?;
            Ok(())
        })
    }

    fn workspace_lease<'a>(&'a self, path: &'a str) -> Answer<'a, Box<dyn CleanupLease>> {
        Box::pin(node_lease(self.vcs.node(), path))
    }

    fn find_task_folder<'a>(&'a self, target: &'a str) -> Answer<'a, Option<TaskFolder>> {
        Box::pin(async move {
            let folders = self.task_folders().await?;
            let service = folders.for_cleanup().await;
            let service = service.map_err(|_| failed("Task folders are not available"))?;
            service.find(target).await.map_err(CleanupError::Git)
        })
    }

    fn remove_task_folder<'a>(
        &'a self,
        root: &'a str,
        input: RemoveTaskFolder<'a>,
    ) -> Answer<'a, TaskFolderRemoval> {
        Box::pin(async move {
            let folders = self.task_folders().await?;
            let service = folders.for_cleanup().await;
            let service = service.map_err(|_| failed("Task folders are not available"))?;
            // Node holds the locks of a project's own layout command in memory.
            if service
                .path_is_nodes(root)
                .await
                .map_err(|error| failed(error.to_json()))?
            {
                return Ok(TaskFolderRemoval {
                    kept: vec![Kept {
                        path: root.to_owned(),
                        reason: "its project lays the folder out with its own command".to_owned(),
                    }],
                    ..TaskFolderRemoval::default()
                });
            }
            let removed = service.remove(root, input).await;
            removed.map_err(|error| CleanupError::Git(error.to_json()))
        })
    }

    fn execute<'a>(&'a self, run: GitRun<'a>) -> Answer<'a, GitResult> {
        Box::pin(async move { self.host.run(run).await.map_err(CleanupError::Git) })
    }

    fn resolve_commit<'a>(&'a self, cwd: &'a str, revision: &'a str) -> Answer<'a, String> {
        Box::pin(async move {
            let commit = self.host.resolve_commit(cwd, revision).await;
            commit.map_err(CleanupError::Git)
        })
    }

    fn resolve_primary_remote_name<'a>(&'a self, cwd: &'a str) -> Answer<'a, String> {
        Box::pin(async move {
            let name = self.host.resolve_primary_remote_name(cwd).await;
            name.map_err(CleanupError::Git)
        })
    }

    fn resolve_default_branch_name<'a>(
        &'a self,
        cwd: &'a str,
        remote_name: &'a str,
    ) -> Answer<'a, Option<String>> {
        Box::pin(async move {
            let name = crate::git_worktree_base_run::resolve_default_branch_name(
                &self.git,
                cwd,
                remote_name,
            );
            self.git_result(name).await
        })
    }

    fn fetch_remote_tracking_branch<'a>(
        &'a self,
        cwd: &'a str,
        remote_name: &'a str,
        remote_branch: &'a str,
    ) -> Answer<'a, ()> {
        Box::pin(async move {
            let input = SourceControlGitRemoteBranch {
                cwd: cwd.to_owned(),
                remote_name: remote_name.to_owned(),
                remote_branch: remote_branch.to_owned(),
            };
            let fetched = self.host.fetch_remote_tracking_branch(&input).await;
            fetched.map_err(CleanupError::Git)
        })
    }

    fn list_worktree_paths<'a>(&'a self, cwd: &'a str) -> Answer<'a, Vec<String>> {
        Box::pin(async move {
            let run = |args: Vec<String>| {
                let mut run = GitRun::new("GitVcsDriver.listWorktreePaths", cwd, args);
                run.allow_non_zero_exit = true;
                run
            };
            let list = run(crate::git_worktree_remove::worktree_list_args());
            let mut result = self.host.run(list).await.map_err(CleanupError::Git)?;
            if result.exit_code != Some(0) {
                let list = run(crate::git_worktree_remove::worktree_list_fallback_args());
                result = self.host.run(list).await.map_err(CleanupError::Git)?;
                if result.exit_code != Some(0) {
                    return Err(failed("git worktree list failed"));
                }
                result.stdout = normalize_fallback_list(&result.stdout);
            }
            let paths = listed_worktree_paths(&result.stdout).into_iter();
            Ok(paths.map(|path| path_resolve(&[cwd, &path])).collect())
        })
    }

    fn remove_linked_worktree<'a>(
        &'a self,
        repository: &'a str,
        worktree_path: &'a str,
        force: bool,
        lease: &'a dyn CleanupLease,
    ) -> Answer<'a, ()> {
        Box::pin(async move {
            let still_held = || lease.is_held();
            self.git_result(crate::git_worktree_run::remove_linked_worktree_for_cleanup(
                &self.git,
                repository,
                worktree_path,
                force,
                &still_held,
            ))
            .await
        })
    }

    fn note_freed<'a>(&'a self, thread: &'a Value, names: &'a [String]) -> BoxFuture<'a, ()> {
        Box::pin(note_freed(thread, names))
    }
}

/// The only trace in the thread of why its packages are gone: setup runs again for a recreated
/// worktree, but not here, where it could overwrite the local files the worktree was kept for.
async fn note_freed(thread: &Value, names: &[String]) {
    let Some(run_id) = thread["latestRunId"].as_str() else {
        return;
    };
    let Ok(threads) = running() else {
        return;
    };
    let thread_id = thread["id"].as_str().unwrap_or_default();
    let now = format_iso_millis(crate::owned_tables::now_millis());
    let message = format!(
        "Cleanup deleted {} to save space. Reinstall or rebuild to continue. Your local changes were kept.",
        format_names(names)
    );
    let event = json!({
        "id": allocate::event(allocate::EventInput {
            thread_id: Some(thread_id),
            ..allocate::EventInput::default()
        }),
        "type": "turn-item.updated",
        "threadId": thread_id,
        "runId": run_id,
        "occurredAt": now.clone(),
        "payload": {
            "id": derive::run_signal_turn_item(run_id, "storage-cleanup"),
            "threadId": thread_id,
            "runId": run_id,
            "nodeId": null,
            "providerThreadId": null,
            "providerTurnId": null,
            "nativeItemRef": null,
            "parentItemId": null,
            // The event sink allocates the real position, after the run's existing items.
            "ordinal": 0,
            "status": "completed",
            "title": "Worktree cleaned up",
            "startedAt": now.clone(),
            "completedAt": now.clone(),
            "updatedAt": now,
            "type": "system_notice",
            "level": "info",
            "message": message,
        },
    });
    let written = threads
        .runtime
        .stores
        .event_sink
        .write(WriteWithEffectsInput {
            events: vec![event],
            ..WriteWithEffectsInput::default()
        })
        .await;
    if let Err(error) = written {
        tracing::warn!(%error, "storage cleanup could not note deleted packages in the thread");
    }
}

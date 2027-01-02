//! `cleanWorktrees`: which worktrees, task folders and scratch folders go, and why the others stay.
//! Every condition is looked at again under the workspace lease, right before the removal.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::future::BoxFuture;
use ortres_fs::read_file::node_realpath;
use ortres_shared::dev_home::resolve_worktree_t3_home;
use ortres_shared::js_text::js_trim;
use ortres_shared::project_settings::{WorktreeCleanupRules, resolve_worktree_cleanup};
use ortres_shared::server_settings::ServerSettings;
use serde_json::Value;

use super::git_checks::{
    branch_changed, cleanup_git, exists, local_changes_reason, real_path, submodule_removal,
    worktree_admin_dir, worktree_repository,
};
use super::inputs::CleanupProject;
use super::inputs::{CleanupLease, held};
use super::leftovers::{note_leftover, remove_recursively};
use super::measure::{
    InspectRepositories, measure_folders, measure_worktree, measure_worktree_bounded,
    modified_millis,
};
use super::orphans::{OrphanRun, is_linked_worktree};
use super::rebuildable::{
    REBUILDABLE_MIN_BYTES, holds_cut_delete, rebuildable_folders, remove_rebuildable_folders,
};
use super::service::Cleanup;
use super::{
    CleanupError, DAY_MS, LimitRecoverySettings, MergedWorktree, Outcome, ReportEntry,
    SETTLE_SCRIPT_GRACE_MS, TEAM_SESSION_THREAD_TAG, Trigger, any_worktree_policy, format_names,
    inside, millis, path_key, resolve, sentence, storage_cleanup_activity_at,
    storage_cleanup_pull_request_merged, storage_cleanup_thread_idle, text,
    worktree_cleanup_enabled, worktree_owner, worktree_settlement_chain,
};
use crate::git_execute::GitRun;
use crate::project::managed_project_folders::scratch_folder_root;
use crate::project::project_service::blocking;
use crate::workspace::restore_missing_worktree::{TaskFolderCheckout, project_commands_for_link};
use crate::workspace::task_folders::{RemoveTaskFolder, Verdict};
use crate::workspace::workspace_folders::TaskFolder;
use crate::workspace::workspace_lease::with_workspace_lease;
use crate::worktrees_directory::{
    basename, dirname, is_filesystem_root, join, managed_worktrees_directories,
};

const PROVIDER_SESSIONS: &str = "
            SELECT payload_json FROM orchestration_v2_projection_provider_sessions
            WHERE status != 'stopped'
          ";

/// What the sweep's deleted-thread worktrees still wait for.
#[derive(Debug, Default)]
pub struct Worktrees {
    pub waiting: bool,
    pub kept: Vec<String>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn failed(error: impl std::fmt::Display) -> CleanupError {
    CleanupError::Failed(error.to_string())
}

/// Threads may store one checkout through different symlinked spellings; keys of real paths are
/// compared, never opened.
#[derive(Default)]
struct CanonicalPaths(Mutex<HashMap<String, String>>);

impl CanonicalPaths {
    async fn get(&self, target: &str) -> String {
        let resolved = resolve(target);
        if let Some(key) = locked(&self.0).get(&resolved) {
            return key.clone();
        }
        let path = resolved.clone();
        let key = blocking(move || path_key(&node_realpath(&path).unwrap_or(path))).await;
        locked(&self.0).insert(resolved, key.clone());
        key
    }

    /// Whether `target` is one of the folders or below one. A cwd in a deleted folder cannot be
    /// resolved, so stored spellings are compared too.
    async fn occupies(&self, worktree_paths: &[String], target: &str) -> bool {
        let targets = [resolve(target), self.get(target).await];
        worktree_paths.iter().any(|worktree| {
            (targets.iter()).any(|cwd| path_key(cwd) == path_key(worktree) || inside(worktree, cwd))
        })
    }
}

/// What one sweep read once.
struct Sweep<'a> {
    settings: &'a ServerSettings,
    limits: LimitRecoverySettings,
    now: i64,
    trigger: Trigger,
    roots: Vec<String>,
    scratch_root: Option<String>,
    threads: &'a [Value],
    threads_by_id: HashMap<&'a str, &'a Value>,
    projects: Vec<CleanupProject>,
    canonical: CanonicalPaths,
}

/// What the candidates fetch once each. Failures are kept too, so one broken repository costs one
/// fetch per sweep.
#[derive(Default)]
struct Caches {
    refreshed_default_refs: HashMap<(String, String), Result<(), CleanupError>>,
    default_branches: HashMap<(String, String), Option<String>>,
}

/// The thread a worktree is judged by.
struct Candidate<'a> {
    thread: &'a Value,
    /// The project's folder, of a deleted thread only.
    deleted_workspace_root: Option<&'a str>,
    group: Vec<&'a Value>,
}

/// One candidate's answers.
struct Judged<'a> {
    candidate: Candidate<'a>,
    rules: WorktreeCleanupRules,
    entry: ReportEntry,
    worktree_path: String,
    worktree_key: String,
    activity_at: i64,
    settlement_chain: Vec<&'a Value>,
}

/// Where the candidates write what became of them.
struct Outcomes<'a> {
    entries: &'a mut Vec<ReportEntry>,
    result: Worktrees,
}

/// A checkout of a task folder that stays for local changes and may lose its packages.
#[derive(Clone)]
struct KeptCheckout {
    path: String,
    reason: String,
    head: String,
}

struct Freed {
    folders: Vec<String>,
    bytes: u64,
}

impl Judged<'_> {
    fn deleted(&self) -> bool {
        self.candidate.deleted_workspace_root.is_some()
    }

    fn branch(&self) -> Option<&str> {
        text(self.candidate.thread, "branch")
    }

    fn project_id(&self) -> &str {
        text(self.candidate.thread, "projectId").unwrap_or_default()
    }

    fn keep(&self, out: &mut Outcomes<'_>, reason: &str) {
        if self.deleted() && self.rules.worktree_on_delete {
            out.result.kept.push(self.worktree_path.clone());
        }
        let entry = self.entry.with(Outcome::Kept, sentence(reason));
        out.entries.push(entry);
    }

    /// For reasons a provider session stop or finished deletion work can clear.
    fn wait_for_stop(&self, out: &mut Outcomes<'_>, reason: &str) -> String {
        if self.deleted() && self.rules.worktree_on_delete {
            out.result.waiting = true;
        }
        reason.to_owned()
    }

    fn removed(&self, out: &mut Outcomes<'_>, reason: &str, bytes: Option<u64>) {
        let entry = self.entry.with(Outcome::Removed, sentence(reason));
        out.entries.push(ReportEntry { bytes, ..entry });
    }
}

/// `scheduled.some(...)`, `scratchKeepReason`'s listing: names in the order libuv gives them.
fn first_local_file(folder: &str) -> io::Result<Option<String>> {
    let mut names = fs::read_dir(folder)?
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect::<io::Result<Vec<_>>>()?;
    names.sort();
    Ok(names.into_iter().find(|name| name != "node_modules"))
}

fn symlinked(folder: &str) -> io::Result<Option<String>> {
    let real_parent = node_realpath(&dirname(folder))?;
    let real = node_realpath(folder)?;
    Ok((real == join(&real_parent, basename(folder))).then_some(real))
}

/// Ties what an inspection borrows to the future it returns.
fn checkout_inspection<'a, F>(inspect: F) -> F
where
    F: Fn(TaskFolderCheckout) -> BoxFuture<'a, Verdict> + Send + Sync,
{
    inspect
}

/// A stored thread of a deleted worktree. A record that does not read fails the whole pass.
fn decode_thread(payload: &str) -> Result<Value, CleanupError> {
    let thread: Value = serde_json::from_str(payload).map_err(failed)?;
    let strings = ["id", "projectId", "title"];
    let nullable = ["worktreePath", "branch"];
    if strings.iter().all(|key| thread[*key].is_string())
        && (nullable.iter()).all(|key| {
            thread
                .get(key)
                .is_some_and(|v| v.is_null() || v.is_string())
        })
        && thread["lineage"].is_object()
    {
        Ok(thread)
    } else {
        Err(failed("Could not decode a stored thread."))
    }
}

/// `decodeCleanupSession`, as far as a session protects a folder: (id, cwd).
fn decode_session(payload: &str) -> Result<(String, String), CleanupError> {
    let session: Value = serde_json::from_str(payload).map_err(failed)?;
    match (session["id"].as_str(), session["cwd"].as_str()) {
        (Some(id), Some(cwd)) => Ok((id.to_owned(), cwd.to_owned())),
        _ => Err(failed("Could not decode a stored provider session.")),
    }
}

fn default_branch_of_listing(stdout: &str) -> Option<String> {
    stdout.split('\n').find_map(|line| {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let name = line
            .strip_prefix("ref: refs/heads/")?
            .strip_suffix("\tHEAD")?;
        (!name.is_empty()).then(|| name.to_owned())
    })
}

fn is_hex_commit(sha: &str) -> bool {
    (40..=64).contains(&sha.len()) && sha.chars().all(|c| c.is_ascii_hexdigit())
}

impl Cleanup {
    async fn git(
        &self,
        operation: &'static str,
        cwd: &str,
        args: &[&str],
        allow_non_zero_exit: bool,
    ) -> Result<crate::git_execute::GitResult, CleanupError> {
        let args = args.iter().map(|arg| (*arg).to_owned()).collect();
        let mut run = GitRun::new(operation, cwd, args);
        run.allow_non_zero_exit = allow_non_zero_exit;
        self.inputs.execute(run).await
    }

    async fn contains_project_root(
        &self,
        worktree_paths: &[String],
        workspace_roots: Vec<String>,
    ) -> bool {
        let paths = worktree_paths.to_vec();
        blocking(move || {
            let contains = |project: &str| {
                paths.iter().any(|worktree| {
                    path_key(project) == path_key(worktree) || inside(worktree, project)
                })
            };
            workspace_roots.iter().any(|root| {
                let project = resolve(root);
                contains(&project) || node_realpath(&project).is_ok_and(|real| contains(&real))
            })
        })
        .await
    }

    async fn has_terminal(&self, sweep: &Sweep<'_>, worktree_paths: &[String]) -> bool {
        for terminal in self.live_terminals() {
            if terminal.status != "starting" && terminal.status != "running" {
                continue;
            }
            if let Some(worktree) = &terminal.worktree_path
                && sweep.canonical.occupies(worktree_paths, worktree).await
            {
                return true;
            }
            if sweep
                .canonical
                .occupies(worktree_paths, &terminal.cwd)
                .await
            {
                return true;
            }
        }
        false
    }

    /// Nothing can bring a scratch folder's files back, so these hold whatever the retention says.
    async fn scratch_keep_reason(
        &self,
        folder: &str,
        thread_ids: &[String],
        rules: &WorktreeCleanupRules,
    ) -> Result<Option<String>, CleanupError> {
        let path = folder.to_owned();
        let real = blocking(move || symlinked(&path)).await;
        if real
            .map_err(|error| CleanupError::file("realPath", folder, &error))?
            .is_none()
        {
            return Ok(Some("folder is a symbolic link".to_owned()));
        }
        // Every file here is untracked, and only "tracked-changes" lets cleanup delete those.
        if rules.worktree_keep_when != "tracked-changes" {
            let path = folder.to_owned();
            let file = blocking(move || first_local_file(&path)).await;
            if let Some(file) =
                file.map_err(|error| CleanupError::file("readDirectory", folder, &error))?
            {
                return Ok(Some(format!("has local files ({file})")));
            }
        }
        // Each run of a scheduled task works on what its earlier runs left in the folder.
        let scheduled = self
            .sql
            .read(|connection| {
                let mut statement = connection.prepare(
                    "
        SELECT thread_id AS \"threadId\" FROM scheduled_tasks
        WHERE enabled = 1 AND thread_id IS NOT NULL
      ",
                )?;
                statement
                    .query_map([], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
            .map_err(failed)?;
        if scheduled.iter().any(|task| thread_ids.contains(task)) {
            return Ok(Some("thread has a scheduled task".to_owned()));
        }
        Ok(None)
    }

    /// `worktreePathReason`: symlinked parents are allowed, never a symlinked worktree directory.
    async fn worktree_path_reason(
        &self,
        sweep: &Sweep<'_>,
        worktree_path: &str,
    ) -> Result<Option<String>, CleanupError> {
        let path = worktree_path.to_owned();
        let real = blocking(move || symlinked(&path)).await;
        let Some(real) =
            real.map_err(|error| CleanupError::file("realPath", worktree_path, &error))?
        else {
            return Ok(Some("worktree is a symbolic link".to_owned()));
        };
        if !sweep.roots.iter().any(|root| inside(root, &real)) {
            return Ok(Some("outside the managed worktree folder".to_owned()));
        }
        let path = worktree_path.to_owned();
        let linked = match blocking(move || is_linked_worktree(&path)).await {
            Ok(linked) => linked,
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => return Err(CleanupError::file("stat", worktree_path, &error)),
        };
        Ok((!linked).then(|| "not a linked worktree".to_owned()))
    }

    async fn settings_changed(
        &self,
        sweep: &Sweep<'_>,
        project_id: &str,
        rules: &WorktreeCleanupRules,
    ) -> Result<bool, CleanupError> {
        let current = self.inputs.get_settings().await?;
        Ok(LimitRecoverySettings::read(&current) != sweep.limits
            || resolve_worktree_cleanup(&current, Some(project_id)) != *rules)
    }

    /// The checks a single worktree passes before removal, for one checkout of a task folder.
    /// The third value is the commit at which packages may be freed when local changes keep it.
    async fn inspect_checkout(
        &self,
        sweep: &Sweep<'_>,
        judged: &Judged<'_>,
        checkout: &str,
        lease: &dyn CleanupLease,
    ) -> (Verdict, Option<u64>, Option<String>) {
        let inputs = self.inputs.as_ref();
        let rules = &judged.rules;
        let inspected = async {
            let mut moved = self.worktree_path_reason(sweep, checkout).await?;
            if moved.is_none() && branch_changed(inputs, checkout, judged.branch()).await? {
                moved = Some("repository or branch changed".to_owned());
            }
            let verdict = |keep: Option<String>, force: bool| Verdict { keep, force };
            if moved.is_some() {
                return Ok((verdict(moved, false), None, None));
            }
            if let Some(changes) = local_changes_reason(inputs, checkout, rules).await? {
                // Read before anything else can move, so a later commit cannot pass as checked.
                let head = inputs.resolve_commit(checkout, "HEAD").await?;
                return Ok((verdict(Some(changes), false), None, Some(head)));
            }
            let measured = measure_worktree_bounded(
                inputs,
                checkout,
                InspectRepositories::Checkout,
                self.on_read_directory(),
            )
            .await;
            let bytes = measured.bytes;
            if measured.reason.is_some() {
                return Ok((verdict(measured.reason, false), bytes, None));
            }
            // Measuring takes time, and what follows deletes ignored files under these rules.
            if (self.settings_changed(sweep, judged.project_id(), rules)).await? {
                let reason = "settings changed since check".to_owned();
                return Ok((verdict(Some(reason), false), bytes, None));
            }
            // Before anything is deleted: a submodule may be why this checkout stays whole.
            let submodules = submodule_removal(inputs, checkout, rules).await;
            if submodules.reason.is_some() {
                return Ok((verdict(submodules.reason, submodules.force), bytes, None));
            }
            if rules.worktree_keep_when == "tracked-changes" && !submodules.force {
                held(lease)?;
                cleanup_git(inputs, checkout, &["clean", "-ffdx"], "git clean").await?;
            }
            let keep = if submodules.force {
                local_changes_reason(inputs, checkout, rules).await?
            } else {
                None
            };
            Ok::<_, CleanupError>((verdict(keep, submodules.force), bytes, None))
        };
        inspected.await.unwrap_or_else(|error| {
            let verdict = Verdict {
                keep: Some(error.reason()),
                force: false,
            };
            (verdict, None, None)
        })
    }

    /// Re-reads this path's threads and sessions so new activity cancels the removal; full
    /// per-worktree snapshots take seconds.
    async fn blocked_since_check(
        &self,
        sweep: &Sweep<'_>,
        judged: &Judged<'_>,
        guarded_paths: &[String],
        workspace_root: &str,
        out: &mut Outcomes<'_>,
    ) -> Result<Option<String>, CleanupError> {
        let thread = judged.candidate.thread;
        let group = &judged.candidate.group;
        let mut roots = vec![workspace_root.to_owned()];
        roots.extend(
            (self.inputs.list_shells().await?)
                .into_iter()
                .map(|project| project.workspace_root),
        );
        if self.contains_project_root(guarded_paths, roots).await {
            return Ok(Some("contains a project checkout".to_owned()));
        }
        let mut latest = Vec::new();
        for (thread_id, path) in self.inputs.get_thread_worktree_paths().await? {
            if sweep.canonical.get(&path).await == judged.worktree_key {
                latest.push(thread_id);
            }
        }
        if self.has_terminal(sweep, guarded_paths).await {
            return Ok(Some(judged.wait_for_stop(out, "open terminal")));
        }
        if judged.deleted() {
            let settings = self.inputs.get_settings().await?;
            if !resolve_worktree_cleanup(&settings, Some(judged.project_id())).worktree_on_delete {
                return Ok(Some(
                    "thread or cleanup settings changed since check".to_owned(),
                ));
            }
            // Durable deletion cleanup must succeed or be cancelled before its checkout goes.
            let thread_id = text(thread, "id").unwrap_or_default();
            let pending = self
                .sql
                .read(|connection| {
                    let mut statement = connection.prepare(
                        "
              SELECT status FROM orchestration_v2_effect_outbox
              WHERE thread_id = ?1 AND status NOT IN ('succeeded', 'cancelled')
            ",
                    )?;
                    statement
                        .query_map([thread_id], |row| row.get::<_, String>(0))?
                        .collect::<rusqlite::Result<Vec<_>>>()
                })
                .await
                .map_err(failed)?;
            // Failed effects never retry, so only running work can finish and free the path.
            if pending.iter().any(|status| status != "failed") {
                return Ok(Some(
                    judged.wait_for_stop(out, "thread deletion is still pending"),
                ));
            }
            if !pending.is_empty() {
                return Ok(Some("thread deletion is still pending".to_owned()));
            }
        }
        let mut latest_group = Vec::new();
        for thread_id in &latest {
            if let Some(shell) = self.inputs.get_thread_shell(thread_id).await? {
                latest_group.push(shell);
            }
        }
        let mut latest_keys = Vec::new();
        for shell in &latest_group {
            latest_keys.push(match text(shell, "worktreePath") {
                Some(path) => Some(sweep.canonical.get(path).await),
                None => None,
            });
        }
        let owned: Vec<&Value> = judged
            .deleted()
            .then_some(thread)
            .into_iter()
            .chain(&latest_group)
            .collect();
        let owner = worktree_owner(&owned).map(|index| owned[index]);
        let changed = latest_group.len() != group.len()
            || owner.is_none_or(|owner| {
                owner["id"] != thread["id"] || owner["branch"] != thread["branch"]
            })
            || latest_group.iter().enumerate().any(|(index, shell)| {
                let Some(previous) = group.iter().find(|member| member["id"] == shell["id"]) else {
                    return true;
                };
                shell["branch"] != thread["branch"]
                    || shell["settledAt"] != previous["settledAt"]
                    || (!shell["settledAt"].is_null()
                        && shell["updatedAt"] != previous["updatedAt"])
                    || !storage_cleanup_thread_idle(shell, sweep.now, sweep.limits)
                    || latest_keys[index].as_ref() != Some(&judged.worktree_key)
                    || storage_cleanup_activity_at(shell) != storage_cleanup_activity_at(previous)
            });
        if changed {
            return Ok(Some(judged.wait_for_stop(
                out,
                "thread activity or shared worktree changed since check",
            )));
        }
        if judged.settlement_chain.len() > 1 {
            let mut ancestors = Vec::new();
            for ancestor in &judged.settlement_chain[1..] {
                let id = text(ancestor, "id").unwrap_or_default();
                if let Some(shell) = self.inputs.get_thread_shell(id).await? {
                    ancestors.push(shell);
                }
            }
            let by_id: HashMap<&str, &Value> = (latest_group.iter().chain(&ancestors))
                .filter_map(|shell| Some((text(shell, "id")?, shell)))
                .collect();
            let latest_settlement = (latest_group.iter())
                .find(|shell| shell["id"] == thread["id"])
                .and_then(|shell| {
                    worktree_settlement_chain(shell, &by_id, sweep.now, sweep.limits)
                        .last()
                        .copied()
                });
            let settled = judged.settlement_chain.last();
            let same = match (latest_settlement, settled) {
                (Some(latest), Some(settled)) => ["id", "settledAt", "updatedAt"]
                    .iter()
                    .all(|key| latest[*key] == settled[*key]),
                _ => false,
            };
            if !same {
                return Ok(Some("parent settlement changed since check".to_owned()));
            }
        }
        // Sessions can outlive their run and can be shared across app threads.
        let rows = self
            .sql
            .read(|connection| {
                let mut statement = connection.prepare(PROVIDER_SESSIONS)?;
                statement
                    .query_map([], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
            .map_err(failed)?;
        let sessions = (rows.iter())
            .map(|row| decode_session(row))
            .collect::<Result<Vec<_>, _>>()?;
        // Ready persisted sessions may have released their runtime; only live ones protect.
        for (id, cwd) in sessions {
            if sweep.canonical.occupies(guarded_paths, &cwd).await && self.inputs.is_live(&id).await
            {
                return Ok(Some(
                    judged.wait_for_stop(out, "provider session is still open"),
                ));
            }
        }
        Ok(None)
    }

    async fn remove_scratch_folder(
        &self,
        sweep: &Sweep<'_>,
        judged: &Judged<'_>,
        guarded_paths: &[String],
        workspace_root: &str,
        removal_reason: &str,
        out: &mut Outcomes<'_>,
    ) -> Result<(), CleanupError> {
        let worktree_path = judged.worktree_path.as_str();
        let thread_ids: Vec<String> = (judged.candidate.group.iter())
            .filter_map(|member| text(member, "id").map(str::to_owned))
            .collect();
        let mut blocked = self
            .scratch_keep_reason(worktree_path, &thread_ids, &judged.rules)
            .await?;
        if blocked.is_none() {
            blocked = Box::pin(self.blocked_since_check(
                sweep,
                judged,
                guarded_paths,
                workspace_root,
                out,
            ))
            .await?;
        }
        if let Some(blocked) = blocked {
            judged.keep(out, &blocked);
            return Ok(());
        }
        let measure = || {
            measure_worktree_bounded(
                self.inputs.as_ref(),
                worktree_path,
                InspectRepositories::PlainFolder,
                self.on_read_directory(),
            )
        };
        let inspection = measure().await;
        if let Some(reason) = inspection.reason {
            judged.keep(out, &reason);
            return Ok(());
        }
        let lease = self.inputs.workspace_lease(worktree_path).await?;
        with_workspace_lease(worktree_path, async {
            // Walked again under the lease: a repository deleted with the folder is gone for good.
            if let Some(reason) = measure().await.reason {
                judged.keep(out, &reason);
                return Ok(());
            }
            // The walk takes time, so the cheap checks run last, right before removal.
            let mut blocked = self
                .scratch_keep_reason(worktree_path, &thread_ids, &judged.rules)
                .await?;
            if blocked.is_none() {
                blocked = Box::pin(self.blocked_since_check(
                    sweep,
                    judged,
                    guarded_paths,
                    workspace_root,
                    out,
                ))
                .await?;
            }
            if let Some(blocked) = blocked {
                judged.keep(out, &blocked);
                return Ok(());
            }
            if (self.settings_changed(sweep, judged.project_id(), &judged.rules)).await? {
                judged.keep(out, "settings changed since check");
                return Ok(());
            }
            held(&*lease)?;
            remove_recursively(worktree_path).await?;
            judged.removed(out, removal_reason, inspection.bytes);
            // The stored path stays so the next turn recreates the folder, empty.
            tracing::info!(
                thread_id = text(judged.candidate.thread, "id"),
                "storage cleanup removed scratch folder"
            );
            Ok(())
        })
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn remove_task_folder(
        &self,
        sweep: &Sweep<'_>,
        judged: &Judged<'_>,
        task_folder: &TaskFolder,
        guarded_paths: &[String],
        workspace_root: &str,
        removal_reason: &str,
        out: &mut Outcomes<'_>,
        freed_names: &mut Vec<String>,
    ) -> Result<(), CleanupError> {
        if let Some(blocked) =
            Box::pin(self.blocked_since_check(sweep, judged, guarded_paths, workspace_root, out))
                .await?
        {
            judged.keep(out, &blocked);
            return Ok(());
        }
        let kept_changed = Mutex::new(Vec::<KeptCheckout>::new());
        let lease = self.inputs.workspace_lease(&judged.worktree_path).await?;
        with_workspace_lease(&judged.worktree_path, async {
            if let Some(blocked) = Box::pin(self.blocked_since_check(
                sweep,
                judged,
                guarded_paths,
                workspace_root,
                out,
            ))
            .await?
            {
                judged.keep(out, &blocked);
                return Ok(());
            }
            if (self.settings_changed(sweep, judged.project_id(), &judged.rules)).await? {
                judged.keep(out, "settings changed since check");
                return Ok(());
            }
            let checkout_bytes = Mutex::new(HashMap::<String, Option<u64>>::new());
            let admin_dirs = Mutex::new(HashMap::<String, String>::new());
            let freeable_checkouts = Mutex::new(HashMap::<String, String>::new());
            // Each checkout passes the checks a single worktree does, or it stays.
            let lease = &*lease;
            let inspect = checkout_inspection(|checkout: TaskFolderCheckout| {
                let (checkout_bytes, admin_dirs, freeable_checkouts) =
                    (&checkout_bytes, &admin_dirs, &freeable_checkouts);
                Box::pin(async move {
                    let path = checkout.worktree_path;
                    if let Ok(admin_dir) = worktree_admin_dir(self.inputs.as_ref(), &path).await {
                        locked(admin_dirs).insert(path.clone(), admin_dir);
                    }
                    let (mut verdict, bytes, freeable_at) =
                        self.inspect_checkout(sweep, judged, &path, lease).await;
                    if let Err(error) = held(lease) {
                        verdict.keep = Some(error.reason());
                    }
                    locked(checkout_bytes).insert(path.clone(), bytes);
                    if let Some(head) = freeable_at {
                        locked(freeable_checkouts).insert(path, head);
                    }
                    verdict
                })
            });
            let origin = judged.candidate.thread.get("linkOrigin");
            held(lease)?;
            let result = self
                .inputs
                .remove_task_folder(
                    &task_folder.root,
                    RemoveTaskFolder {
                        force: false,
                        forget: judged.deleted(),
                        project_commands: project_commands_for_link(
                            origin.filter(|origin| !origin.is_null()),
                        )
                        .into(),
                        delete_branch: None,
                        inspect: Some(&inspect),
                    },
                )
                .await?;
            for removed in &result.removed {
                let bytes = locked(&checkout_bytes).get(removed).copied().flatten();
                let entry = judged
                    .entry
                    .with(Outcome::Removed, sentence(removal_reason));
                out.entries.push(ReportEntry {
                    path: Some(removed.clone()),
                    bytes,
                    ..entry
                });
            }
            for kept in &result.kept {
                let entry = ReportEntry {
                    path: Some(kept.path.clone()),
                    ..judged.entry.clone()
                };
                if let Some(head) = locked(&freeable_checkouts).get(&kept.path).cloned() {
                    locked(&kept_changed).push(KeptCheckout {
                        path: kept.path.clone(),
                        reason: kept.reason.clone(),
                        head,
                    });
                } else {
                    out.entries
                        .push(entry.with(Outcome::Kept, sentence(&kept.reason)));
                }
                let admin_dir = locked(&admin_dirs).get(&kept.path).cloned();
                if let Some(admin_dir) = admin_dir {
                    note_leftover(&self.leftovers_path(), &admin_dir, &entry).await;
                }
            }
            if !result.kept.is_empty() && judged.deleted() && judged.rules.worktree_on_delete {
                out.result.kept.push(judged.worktree_path.clone());
            }
            self.inputs.invalidate_status(workspace_root).await;
            tracing::info!(
                thread_id = text(judged.candidate.thread, "id"),
                removed = result.removed.len(),
                kept = result.kept.len(),
                "storage cleanup removed task folder"
            );
            Ok(())
        })
        .await?;
        // After the lease: measuring packages takes time, and a starting turn waits on it.
        let kept_changed = locked(&kept_changed).clone();
        for checkout in kept_changed.iter() {
            Box::pin(self.keep_and_free(
                sweep,
                judged,
                &checkout.path,
                &checkout.reason,
                &checkout.head,
                guarded_paths,
                workspace_root,
                out,
                false,
                freed_names,
            ))
            .await;
        }
        Ok(())
    }

    /// Nothing watches an idle worktree, so its threads still record the branch it left. Recording
    /// the checked-out one lets the next sweep apply the rules to it.
    async fn follow_branch(&self, worktree_path: &str) {
        let followed = async {
            let cwd = real_path(worktree_path).await?;
            let branch = self.inputs.current_branch(&cwd).await?;
            self.inputs.reconcile_branch(&cwd, branch.as_deref()).await
        };
        if let Err(error) = followed.await {
            tracing::warn!(cwd = worktree_path, %error, "Failed to reconcile worktree branch");
        }
    }

    /// Whether Git says the work is elsewhere: `Ok(Err(reason))` keeps the worktree, and
    /// `Ok(Ok(reason))` names why it may go, when it may.
    #[allow(clippy::too_many_arguments)]
    async fn shipped(
        &self,
        sweep: &Sweep<'_>,
        judged: &Judged<'_>,
        workspace_root: &str,
        head: &str,
        unchanged_applies: bool,
        not_due_reason: &str,
        caches: &mut Caches,
    ) -> Result<Result<Option<&'static str>, String>, CleanupError> {
        let inputs = self.inputs.as_ref();
        let rules = &judged.rules;
        let thread = judged.candidate.thread;
        let worktree_path = judged.worktree_path.as_str();
        let settled_thread = judged.settlement_chain.last();
        let repository_cwd = resolve(workspace_root);
        let remotes = self
            .git(
                "StorageCleanup.listRemotes",
                &repository_cwd,
                &["remote"],
                false,
            )
            .await?;
        let remote = if js_trim(&remotes.stdout).is_empty() {
            None
        } else {
            Some(inputs.resolve_primary_remote_name(&repository_cwd).await?)
        };
        let (branch, default_ref) = match &remote {
            None => {
                if !unchanged_applies {
                    return Ok(Err(if rules.worktree_unchanged {
                        not_due_reason.to_owned()
                    } else {
                        "no remote is configured for merged-worktree cleanup".to_owned()
                    }));
                }
                let project_head = self
                    .git(
                        "StorageCleanup.resolveProjectBranch",
                        &repository_cwd,
                        &["symbolic-ref", "--quiet", "HEAD"],
                        true,
                    )
                    .await?;
                if project_head.exit_code != Some(0) {
                    return Ok(Err("project branch is unavailable".to_owned()));
                }
                let default_ref = js_trim(&project_head.stdout).to_owned();
                let branch = default_ref.get("refs/heads/".len()..).unwrap_or_default();
                (branch.to_owned(), default_ref)
            }
            Some(remote) => {
                let key = (repository_cwd.clone(), remote.clone());
                let branch = match caches.default_branches.get(&key) {
                    Some(branch) => branch.clone(),
                    None => {
                        let mut branch = inputs
                            .resolve_default_branch_name(&repository_cwd, remote)
                            .await?;
                        // Without a local HEAD ref, only the remote can identify its default; a
                        // conventional name may be a feature branch.
                        if branch.is_none() {
                            let args = ["ls-remote", "--symref", "--", remote.as_str(), "HEAD"];
                            let mut run = GitRun::new(
                                "StorageCleanup.resolveDefaultBranch",
                                &repository_cwd,
                                args.iter().map(|arg| (*arg).to_owned()).collect(),
                            );
                            run.timeout = Some(Duration::from_secs(20));
                            branch = (inputs.execute(run).await.ok())
                                .and_then(|result| default_branch_of_listing(&result.stdout));
                        }
                        caches.default_branches.insert(key, branch.clone());
                        branch
                    }
                };
                let Some(branch) = branch else {
                    return Ok(Err("default branch is unavailable".to_owned()));
                };
                let default_ref = format!("refs/remotes/{remote}/{branch}");
                let key = (repository_cwd.clone(), default_ref.clone());
                let refresh = match caches.refreshed_default_refs.get(&key) {
                    Some(refresh) => refresh.clone(),
                    None => {
                        let refresh = inputs
                            .fetch_remote_tracking_branch(&repository_cwd, remote, &branch)
                            .await;
                        caches.refreshed_default_refs.insert(key, refresh.clone());
                        refresh
                    }
                };
                refresh?;
                (branch, default_ref)
            }
        };
        let base = inputs.resolve_commit(worktree_path, &default_ref).await?;
        let ancestor = self
            .git(
                "StorageCleanup.integratedBranch",
                worktree_path,
                &["merge-base", "--is-ancestor", head, &base],
                true,
            )
            .await?;
        // A rebase or cherry-pick land rewrites SHAs; patch-equivalent commits still count.
        let integrated = if ancestor.exit_code == Some(0) {
            true
        } else {
            let range = format!("{base}...{head}");
            let patches = self
                .git(
                    "StorageCleanup.integratedPatches",
                    worktree_path,
                    &["rev-list", "--cherry-pick", "--right-only", &range],
                    true,
                )
                .await?;
            patches.exit_code == Some(0) && js_trim(&patches.stdout).is_empty()
        };
        if integrated && unchanged_applies {
            return Ok(Ok(Some(if remote.is_none() {
                "no commits beyond the project branch"
            } else {
                "no commits beyond the default branch"
            })));
        }
        // A subagent's isolated branch ships through its parent's pull request or a direct merge,
        // never a pull request of its own, so a finished one counts once on the default.
        let subagent_finished = rules.worktree_on_merge
            && thread["lineage"]["relationshipToParent"] == "subagent"
            && settled_thread.is_some();
        if remote.is_some() && integrated && subagent_finished {
            return Ok(Ok(Some("work is on the default branch")));
        }
        if remote.is_some()
            && rules.worktree_on_merge
            && let Some(own) = judged.branch()
        {
            let pull_request = inputs.branch_pull_request(worktree_path, own).await?;
            let worktree = MergedWorktree {
                branch: own,
                default_branch: &branch,
                head_sha: head,
                integrated,
            };
            if storage_cleanup_pull_request_merged(pull_request.as_ref(), worktree) {
                return Ok(Ok(Some("pull request was merged")));
            }
        }
        // Squash and rebase merges leave a subagent's commits off the default branch, so its work
        // counts as shipped when a parent's merged pull request head contains it.
        if subagent_finished && remote.is_some() {
            let mut seen = vec![text(thread, "id")];
            let mut child = thread;
            while child["lineage"]["relationshipToParent"] == "subagent" {
                let parent = (child["lineage"]["parentThreadId"].as_str())
                    .and_then(|id| sweep.threads_by_id.get(id).copied());
                let Some(parent) = parent.filter(|parent| !seen.contains(&text(parent, "id")))
                else {
                    break;
                };
                seen.push(text(parent, "id"));
                child = parent;
                let Some(parent_branch) = text(parent, "branch") else {
                    continue;
                };
                if Some(parent_branch) == judged.branch() {
                    continue;
                }
                let pull_request = inputs
                    .branch_pull_request(worktree_path, parent_branch)
                    .await?;
                let Some(head_sha) = pull_request
                    .filter(|pull| pull.state == "merged" && pull.base_ref == branch)
                    .and_then(|pull| pull.head_sha)
                    .filter(|sha| is_hex_commit(sha))
                else {
                    continue;
                };
                let contained = self
                    .git(
                        "StorageCleanup.shippedThroughParent",
                        worktree_path,
                        &["merge-base", "--is-ancestor", head, &head_sha],
                        true,
                    )
                    .await?;
                if contained.exit_code == Some(0) {
                    return Ok(Ok(Some("parent's pull request was merged")));
                }
            }
        }
        if remote.is_none() {
            return Ok(Err(if integrated {
                not_due_reason.to_owned()
            } else {
                "has commits beyond the project branch".to_owned()
            }));
        }
        Ok(Ok(None))
    }

    async fn rebuildable_blocked(
        &self,
        sweep: &Sweep<'_>,
        judged: &Judged<'_>,
        checkout_path: &str,
        guarded_paths: &[String],
        workspace_root: &str,
    ) -> Result<Option<String>, CleanupError> {
        if let Some(reason) = self.worktree_path_reason(sweep, checkout_path).await? {
            return Ok(Some(reason));
        }
        // A lock asks Git to leave the worktree alone, and removal honors it.
        let admin_dir = worktree_admin_dir(self.inputs.as_ref(), checkout_path).await?;
        if exists(&join(&admin_dir, "locked")).await? {
            return Ok(Some("worktree is locked".to_owned()));
        }
        let mut entries = Vec::new();
        let mut out = Outcomes {
            entries: &mut entries,
            result: Worktrees::default(),
        };
        if let Some(reason) = Box::pin(self.blocked_since_check(
            sweep,
            judged,
            guarded_paths,
            workspace_root,
            &mut out,
        ))
        .await?
        {
            return Ok(Some(reason));
        }
        if self
            .settings_changed(sweep, judged.project_id(), &judged.rules)
            .await?
        {
            return Ok(Some("settings changed since check".to_owned()));
        }
        Ok(None)
    }

    async fn measure_rebuildable(
        &self,
        sweep: &Sweep<'_>,
        root: &str,
        rules: &WorktreeCleanupRules,
        activity_at: i64,
    ) -> Result<Freed, CleanupError> {
        let mut chosen = Freed {
            folders: Vec::new(),
            bytes: 0,
        };
        for group in rebuildable_folders(self.inputs.as_ref(), root, rules).await? {
            let mut parts = vec![activity_at.to_string()];
            for folder in &group {
                let target = folder.clone();
                let modified = blocking(move || {
                    fs::metadata(&target)
                        .ok()
                        .and_then(|metadata| modified_millis(&metadata))
                })
                .await;
                parts.push(format!(
                    "{folder}:{}",
                    modified.map_or_else(|| "undefined".to_owned(), |value| value.to_string())
                ));
            }
            let fingerprint = parts.join("\0");
            if sweep.trigger == Trigger::Automatic
                && self.kept_rebuildable(&group[0]).as_deref() == Some(fingerprint.as_str())
            {
                continue;
            }
            let measured = measure_folders(root, &group, self.on_read_directory()).await;
            if measured.reason.is_some() {
                self.remember_rebuildable(&group[0], fingerprint);
                continue;
            }
            let bytes = measured.bytes.unwrap_or(0);
            let group_clone = group.clone();
            let has_cut =
                blocking(move || group_clone.iter().any(|folder| holds_cut_delete(folder))).await;
            if bytes < REBUILDABLE_MIN_BYTES && !has_cut {
                self.remember_rebuildable(&group[0], fingerprint);
                continue;
            }
            chosen.folders.extend(group);
            chosen.bytes += bytes;
        }
        Ok(chosen)
    }

    #[allow(clippy::too_many_arguments)]
    async fn free_rebuildable(
        &self,
        sweep: &Sweep<'_>,
        judged: &Judged<'_>,
        checkout_path: &str,
        checked_head: &str,
        guarded_paths: &[String],
        workspace_root: &str,
        freed_names: &mut Vec<String>,
    ) -> Result<Option<Freed>, CleanupError> {
        if self
            .rebuildable_blocked(sweep, judged, checkout_path, guarded_paths, workspace_root)
            .await?
            .is_some()
        {
            return Ok(None);
        }
        let root = real_path(checkout_path).await?;
        let chosen = self
            .measure_rebuildable(sweep, &root, &judged.rules, judged.activity_at)
            .await?;
        if chosen.folders.is_empty() {
            return Ok(None);
        }
        let lease_path = judged.worktree_path.clone();
        let lease = self.inputs.workspace_lease(&lease_path).await?;
        // The walk takes time: a turn may have started, or a file may have entered Git.
        Box::pin(with_workspace_lease::<Result<Option<Freed>, CleanupError>>(
            &lease_path,
            async {
                if self
                    .rebuildable_blocked(
                        sweep,
                        judged,
                        checkout_path,
                        guarded_paths,
                        workspace_root,
                    )
                    .await?
                    .is_some()
                {
                    return Ok(None);
                }
                if self.inputs.resolve_commit(&root, "HEAD").await? != checked_head {
                    return Ok(None);
                }
                let current: HashSet<String> =
                    rebuildable_folders(self.inputs.as_ref(), &root, &judged.rules)
                        .await?
                        .into_iter()
                        .flatten()
                        .collect();
                if !chosen.folders.iter().all(|folder| current.contains(folder)) {
                    return Ok(None);
                }
                let whole: Vec<String> = {
                    let folders = chosen.folders.clone();
                    blocking(move || {
                        folders
                            .into_iter()
                            .filter(|folder| !holds_cut_delete(folder))
                            .collect()
                    })
                    .await
                };
                held(&*lease)?;
                let folders = chosen.folders.clone();
                let removed = blocking(move || remove_rebuildable_folders(&folders)).await;
                if removed.is_err() {
                    // Once it starts deleting, a delete that fails still took the install.
                    let cut = blocking(move || {
                        whole
                            .into_iter()
                            .filter(|folder| holds_cut_delete(folder))
                            .collect::<Vec<_>>()
                    })
                    .await;
                    for folder in cut {
                        let name = basename(&folder).to_owned();
                        if !freed_names.contains(&name) {
                            freed_names.push(name);
                        }
                    }
                    return Err(CleanupError::Failed(
                        "Could not delete installed packages and build output".to_owned(),
                    ));
                }
                tracing::info!(
                    thread_id = text(judged.candidate.thread, "id"),
                    folders = chosen.folders.len(),
                    "storage cleanup freed a kept worktree"
                );
                Ok(Some(chosen))
            },
        ))
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn keep_and_free(
        &self,
        sweep: &Sweep<'_>,
        judged: &Judged<'_>,
        checkout_path: &str,
        reason: &str,
        checked_head: &str,
        guarded_paths: &[String],
        workspace_root: &str,
        out: &mut Outcomes<'_>,
        mark_result_kept: bool,
        freed_names: &mut Vec<String>,
    ) {
        let freed = Box::pin(self.free_rebuildable(
            sweep,
            judged,
            checkout_path,
            checked_head,
            guarded_paths,
            workspace_root,
            freed_names,
        ))
        .await;
        let kept_entry = ReportEntry {
            path: Some(checkout_path.to_owned()),
            ..judged.entry.clone()
        };
        match freed {
            Err(error) => {
                let reason = format!("{}. {}", sentence(reason), error.reason());
                out.entries.push(kept_entry.with(Outcome::Failed, reason));
                tracing::warn!(
                    thread_id = text(judged.candidate.thread, "id"),
                    %error,
                    "storage cleanup could not free a kept worktree"
                );
            }
            Ok(None) => {
                if mark_result_kept {
                    judged.keep(out, reason);
                } else {
                    out.entries
                        .push(kept_entry.with(Outcome::Kept, sentence(reason)));
                }
            }
            Ok(Some(chosen)) => {
                let mut names: Vec<String> = Vec::new();
                for folder in &chosen.folders {
                    let name = basename(folder).to_owned();
                    if !names.contains(&name) {
                        names.push(name);
                    }
                }
                for name in &names {
                    if !freed_names.contains(name) {
                        freed_names.push(name.clone());
                    }
                }
                if mark_result_kept && judged.deleted() && judged.rules.worktree_on_delete {
                    out.result.kept.push(judged.worktree_path.clone());
                }
                let mut entry = kept_entry.with(
                    Outcome::Kept,
                    format!(
                        "{}. Deleted {} to free disk space",
                        sentence(reason),
                        format_names(&names)
                    ),
                );
                entry.bytes_freed = (chosen.bytes > 0).then_some(chosen.bytes);
                out.entries.push(entry);
            }
        }
    }

    async fn note_freed_in_thread(&self, group: &[&Value], thread: &Value, names: &[String]) {
        if names.is_empty() {
            return;
        }
        let shell = (group.iter())
            .find(|member| member["id"] == thread["id"])
            .copied();
        if let Some(shell) = shell {
            self.inputs.note_freed(shell, names).await;
        }
    }

    async fn clean_candidate(
        &self,
        sweep: &Sweep<'_>,
        judged: &Judged<'_>,
        caches: &mut Caches,
        out: &mut Outcomes<'_>,
    ) -> Result<(), CleanupError> {
        let inputs = self.inputs.as_ref();
        let thread = judged.candidate.thread;
        let group = &judged.candidate.group;
        let rules = &judged.rules;
        let deleted = judged.deleted();
        let worktree_path = judged.worktree_path.as_str();
        let worktree_paths = vec![judged.worktree_path.clone(), judged.worktree_key.clone()];
        let mut freed_names: Vec<String> = Vec::new();
        let now = sweep.now;
        let task_folder = inputs.find_task_folder(worktree_path).await?;
        // Terminals, sessions and project folders anywhere in a task folder protect all of it.
        let (guarded_path, guarded_paths) = match &task_folder {
            None => (worktree_path, worktree_paths.clone()),
            Some(folder) => {
                let root = folder.root.as_str();
                let paths = vec![root.to_owned(), sweep.canonical.get(root).await];
                (root, paths)
            }
        };
        let path = guarded_path.to_owned();
        match blocking(move || fs::exists(path)).await {
            Ok(true) => {}
            Ok(false) => return Ok(()),
            // A stored path under a regular file cannot exist, but access() fails with ENOTDIR.
            Err(error) if error.kind() == io::ErrorKind::NotADirectory => return Ok(()),
            Err(error) => return Err(CleanupError::file("access", guarded_path, &error)),
        }
        if deleted && !rules.worktree_on_delete {
            judged.keep(out, "no rules apply");
            return Ok(());
        }
        let members: Vec<&Value> = deleted
            .then_some(thread)
            .into_iter()
            .chain(group.iter().copied())
            .collect();
        if members.len() > 1 && worktree_owner(&members).is_none() {
            judged.keep(out, &format!("shared by {} threads", members.len()));
            return Ok(());
        }
        let workspace_root = judged.candidate.deleted_workspace_root.or_else(|| {
            (sweep.projects.iter())
                .find(|project| project.id == judged.project_id())
                .map(|project| project.workspace_root.as_str())
        });
        let Some(workspace_root) = workspace_root else {
            judged.keep(out, "project is unavailable");
            return Ok(());
        };
        if !group
            .iter()
            .all(|member| storage_cleanup_thread_idle(member, now, sweep.limits))
        {
            let reason = judged.wait_for_stop(out, "thread is running or has pending work");
            judged.keep(out, &reason);
            return Ok(());
        }
        let scratch = thread["branch"].is_null()
            && sweep
                .scratch_root
                .as_deref()
                .is_some_and(|root| path_key(&dirname(&judged.worktree_key)) == path_key(root));
        if thread["branch"].is_null() && !scratch {
            judged.keep(out, "thread has no branch");
            return Ok(());
        }
        if group
            .iter()
            .any(|member| member["branch"] != thread["branch"])
        {
            judged.keep(
                out,
                "a subagent thread's branch differs from this worktree's branch",
            );
            return Ok(());
        }
        if self.has_terminal(sweep, &guarded_paths).await {
            let reason = judged.wait_for_stop(out, "open terminal");
            judged.keep(out, &reason);
            return Ok(());
        }
        let activity_at = judged.activity_at;
        let parents = judged.settlement_chain.iter().skip(1);
        if group.iter().chain(parents).any(|member| {
            !member["settledAt"].is_null()
                && millis(member, "updatedAt").is_none_or(|updated| {
                    now.saturating_sub(updated.max(activity_at)) < SETTLE_SCRIPT_GRACE_MS
                })
        }) {
            let reason = judged.wait_for_stop(out, "settled moments ago");
            judged.keep(out, &reason);
            return Ok(());
        }
        let old = !deleted
            && rules
                .worktree_after_days
                .is_some_and(|days| activity_at < now - days * DAY_MS);
        let settled_thread = judged.settlement_chain.last().copied();
        let settled_for = settled_thread
            .and_then(|settled| millis(settled, "settledAt"))
            .map(|settled| now.saturating_sub(settled.max(activity_at)));
        let settled_days = settled_for.map(|elapsed| elapsed.div_euclid(DAY_MS));
        let settled = settled_for
            .zip(rules.worktree_settled_after_days)
            .is_some_and(|(elapsed, days)| elapsed >= days * DAY_MS);
        // A team member's session takes its next task without settling, so once it has been idle
        // for a day a worktree with nothing new can go; its next task gets a fresh one.
        let team_session = !deleted
            && !group.is_empty()
            && group.iter().all(|member| {
                (member["tags"].as_array())
                    .is_some_and(|tags| tags.iter().any(|tag| tag == TEAM_SESSION_THREAD_TAG))
            });
        // A worktree is unchanged before its first commit, so only finished threads qualify.
        let unchanged_applies = team_session
            || (rules.worktree_unchanged
                && (settled_thread.is_some() || !thread["archivedAt"].is_null()));
        let mut eligible = deleted || old || settled;
        let days_inactive = now.saturating_sub(activity_at).div_euclid(DAY_MS);
        let days_settled = settled_days.unwrap_or_default();
        let mut removal_reason = if deleted {
            "thread was deleted".to_owned()
        } else if old {
            format!("inactive for {days_inactive} days")
        } else {
            format!("settled for {days_settled} days")
        };
        let not_due_reason = match (rules.worktree_after_days, rules.worktree_settled_after_days) {
            (Some(after), _) if !deleted => format!("inactive for {days_inactive} of {after} days"),
            (_, Some(_)) if settled_for.is_none() => "not settled".to_owned(),
            (_, Some(after)) => format!("settled for {days_settled} of {after} days"),
            _ if rules.worktree_on_merge => "not merged".to_owned(),
            _ if unchanged_applies => "has commits beyond the default branch".to_owned(),
            _ if rules.worktree_unchanged => "not settled".to_owned(),
            _ => "no rules apply".to_owned(),
        };
        // The merge and unchanged rules read Git, which a scratch folder does not have.
        if scratch && !eligible {
            let by_age =
                rules.worktree_after_days.is_some() || rules.worktree_settled_after_days.is_some();
            judged.keep(
                out,
                if by_age {
                    &not_due_reason
                } else {
                    "no rules apply"
                },
            );
            return Ok(());
        }
        // A member starts its next task in the worktree it kept, so one that worked recently stays
        // even when its branch has shipped.
        if team_session && !eligible && activity_at > now - DAY_MS {
            judged.keep(out, "team member may take its next task here");
            return Ok(());
        }
        // Only Git-based rules can make a not-yet-due worktree eligible, so skip Git otherwise.
        if !eligible && !unchanged_applies && !rules.worktree_on_merge {
            judged.keep(out, &not_due_reason);
            return Ok(());
        }
        if scratch {
            return Box::pin(self.remove_scratch_folder(
                sweep,
                judged,
                &guarded_paths,
                workspace_root,
                &removal_reason,
                out,
            ))
            .await;
        }
        if let Some(task_folder) = &task_folder {
            // Merged and unchanged compare one branch with one default branch; a task folder has a
            // repository per folder, so only age, settling and deletion remove it.
            if !eligible {
                judged.keep(out, &not_due_reason);
                return Ok(());
            }
            Box::pin(self.remove_task_folder(
                sweep,
                judged,
                task_folder,
                &guarded_paths,
                workspace_root,
                &removal_reason,
                out,
                &mut freed_names,
            ))
            .await?;
            self.note_freed_in_thread(group, thread, &freed_names).await;
            return Ok(());
        }
        if let Some(reason) = self.worktree_path_reason(sweep, worktree_path).await? {
            judged.keep(out, &reason);
            return Ok(());
        }
        let roots = std::iter::once(workspace_root.to_owned())
            .chain((sweep.projects.iter()).map(|project| project.workspace_root.clone()))
            .collect();
        if self.contains_project_root(&worktree_paths, roots).await {
            judged.keep(out, "contains a project checkout");
            return Ok(());
        }
        if branch_changed(inputs, worktree_path, judged.branch()).await? {
            // A deleted owner cannot follow, so its remaining subagents stay on its branch.
            if !deleted {
                self.follow_branch(worktree_path).await;
            }
            judged.keep(out, "repository or branch changed");
            return Ok(());
        }
        let head = inputs.resolve_commit(worktree_path, "HEAD").await?;
        if !eligible {
            let shipped = Box::pin(self.shipped(
                sweep,
                judged,
                workspace_root,
                &head,
                unchanged_applies,
                &not_due_reason,
                caches,
            ));
            match shipped.await? {
                Err(reason) => {
                    judged.keep(out, &reason);
                    return Ok(());
                }
                Ok(Some(reason)) => {
                    eligible = true;
                    reason.clone_into(&mut removal_reason);
                }
                Ok(None) => {}
            }
        }
        if !eligible {
            judged.keep(out, &not_due_reason);
            return Ok(());
        }
        // A full status walks the whole checkout, so only a removable worktree pays for it.
        if let Some(changes) = local_changes_reason(inputs, worktree_path, rules).await? {
            // A worktree that stays for its local changes still gives back what can be reinstalled.
            Box::pin(self.keep_and_free(
                sweep,
                judged,
                worktree_path,
                &changes,
                &head,
                &guarded_paths,
                workspace_root,
                out,
                true,
                &mut freed_names,
            ))
            .await;
            self.note_freed_in_thread(group, thread, &freed_names).await;
            return Ok(());
        }
        if let Some(blocked) =
            Box::pin(self.blocked_since_check(sweep, judged, &guarded_paths, workspace_root, out))
                .await?
        {
            judged.keep(out, &blocked);
            return Ok(());
        }
        // Inspected before the lease: provider startup must not wait for directory traversal.
        let inspection = measure_worktree(
            inputs,
            worktree_path,
            InspectRepositories::Checkout,
            self.on_read_directory(),
        )
        .await;
        if let Some(reason) = inspection.reason {
            judged.keep(out, &reason);
            return Ok(());
        }
        let lease = inputs.workspace_lease(worktree_path).await?;
        with_workspace_lease(worktree_path, async {
            if let Some(reason) = self.worktree_path_reason(sweep, worktree_path).await? {
                judged.keep(out, &reason);
                return Ok(());
            }
            if let Some(blocked) = Box::pin(self.blocked_since_check(
                sweep,
                judged,
                &guarded_paths,
                workspace_root,
                out,
            ))
            .await?
            {
                judged.keep(out, &blocked);
                return Ok(());
            }
            if branch_changed(inputs, worktree_path, judged.branch()).await? {
                judged.keep(out, "repository or branch changed since check");
                return Ok(());
            }
            if inputs.resolve_commit(worktree_path, "HEAD").await? != head {
                judged.keep(out, "commit changed since check");
                return Ok(());
            }
            if let Some(changes) = local_changes_reason(inputs, worktree_path, rules).await? {
                judged.keep(out, &changes);
                return Ok(());
            }
            if (self.settings_changed(sweep, judged.project_id(), rules)).await? {
                judged.keep(out, "settings changed since check");
                return Ok(());
            }
            let submodules = submodule_removal(inputs, worktree_path, rules).await;
            if let Some(reason) = submodules.reason {
                judged.keep(out, &reason);
                return Ok(());
            }
            if submodules.force
                && let Some(changes) = local_changes_reason(inputs, worktree_path, rules).await?
            {
                judged.keep(out, &changes);
                return Ok(());
            }
            let repository = worktree_repository(inputs, worktree_path).await?;
            // Forced removal already discards local files; do not widen its final-check window.
            held(&*lease)?;
            if rules.worktree_keep_when == "tracked-changes" && !submodules.force {
                cleanup_git(inputs, worktree_path, &["clean", "-ffdx"], "git clean").await?;
            }
            let admin_dir = worktree_admin_dir(inputs, worktree_path).await?;
            // Git requires force for submodules; the recursive checks above cannot make the
            // removal atomic.
            held(&*lease)?;
            if let Err(error) = inputs
                .remove_linked_worktree(&repository, worktree_path, submodules.force, &*lease)
                .await
            {
                note_leftover(&self.leftovers_path(), &admin_dir, &judged.entry).await;
                return Err(error);
            }
            judged.removed(out, &removal_reason, inspection.bytes);
            inputs.invalidate_status(workspace_root).await;
            // Branch and path stay, so the turn start can recreate the checkout on resume.
            tracing::info!(
                thread_id = text(thread, "id"),
                "storage cleanup removed worktree"
            );
            Ok(())
        })
        .await
    }

    /// Finishes removing trash folders that stopped worktree removals left under the managed roots.
    pub(super) async fn clean_worktree_trash(&self, settings: &ServerSettings) {
        let roots = self.managed_roots(settings).await;
        blocking(move || crate::worktree_trash::sweep_trash(&roots)).await;
    }

    /// The folders cleanup may remove from. A git worktree's dev home is seeded from real data, so
    /// its threads and copied settings can point at the developer's real worktrees.
    async fn managed_roots(&self, settings: &ServerSettings) -> Vec<String> {
        let setting = |key: &str| settings.get(key).and_then(Value::as_str);
        let directory = setting("worktreesDirectory").unwrap_or_default().to_owned();
        let previous: Vec<String> = (settings.get("previousWorktreesDirectories"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|value| value.as_str().map(str::to_owned))
            .collect();
        let config = self.config.clone();
        blocking(move || {
            let dev_home = resolve_worktree_t3_home(Path::new(&config.base_dir))
                .is_some_and(|home| home == Path::new(&resolve(&config.base_dir)));
            let directories = if dev_home {
                vec![config.worktrees_dir.clone()]
            } else {
                managed_worktrees_directories(
                    &directory,
                    &previous,
                    &config.worktrees_dir,
                    &config.home_directory,
                )
            };
            (directories.iter())
                .filter_map(|directory| node_realpath(directory).ok())
                .filter(|root| !is_filesystem_root(root))
                .collect()
        })
        .await
    }

    /// `cleanWorktrees`.
    pub(super) async fn clean_worktrees(
        &self,
        settings: &ServerSettings,
        now: i64,
        entries: &mut Vec<ReportEntry>,
        trigger: Trigger,
    ) -> Result<Worktrees, CleanupError> {
        let has_policy = any_worktree_policy(settings, worktree_cleanup_enabled);
        if !has_policy && trigger != Trigger::Manual {
            return Ok(Worktrees::default());
        }
        let roots = self.managed_roots(settings).await;
        let scratch_root = real_path(&scratch_folder_root(&self.config.base_dir))
            .await
            .ok();
        // Without automatic rules, a manual run still removes clean worktrees no session owns.
        if !has_policy {
            let projects = self.inputs.list_projects().await?;
            let run = OrphanRun {
                roots: &roots,
                projects: &projects,
                scratch_root: scratch_root.as_deref(),
                trigger,
                settings,
                manual_cleanup: true,
            };
            Box::pin(self.report_orphan_worktrees(run, entries)).await?;
            return Ok(Worktrees::default());
        }
        let deleted_rows = self
            .sql
            .read(|connection| {
                let mut statement = connection.prepare(
                    "
          SELECT t.payload_json, p.workspace_root AS \"workspaceRoot\"
          FROM orchestration_v2_projection_threads t
          JOIN projection_projects p ON p.project_id = t.project_id
          WHERE t.deleted_at IS NOT NULL
        ",
                )?;
                statement
                    .query_map([], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
            .map_err(failed)?;
        let mut deleted_threads = Vec::new();
        for (payload, workspace_root) in deleted_rows {
            let thread = decode_thread(&payload)?;
            if !thread["worktreePath"].is_null() && !thread["branch"].is_null() {
                deleted_threads.push((thread, workspace_root));
            }
        }
        let projects = self.inputs.list_shells().await?;
        let threads = self.inputs.get_shell_snapshot().await?;
        let sweep = Sweep {
            settings,
            limits: LimitRecoverySettings::read(settings),
            now,
            trigger,
            roots,
            scratch_root,
            threads: &threads,
            threads_by_id: (threads.iter())
                .filter_map(|thread| Some((text(thread, "id")?, thread)))
                .collect(),
            projects,
            canonical: CanonicalPaths::default(),
        };
        // Threads by the folder they use, in the order first seen.
        let mut groups: Vec<(String, Vec<&Value>)> = Vec::new();
        for thread in sweep.threads {
            let Some(path) = text(thread, "worktreePath") else {
                continue;
            };
            let key = sweep.canonical.get(path).await;
            match groups.iter_mut().find(|(other, _)| *other == key) {
                Some((_, group)) => group.push(thread),
                None => groups.push((key, vec![thread])),
            }
        }
        let mut deleted_keys = Vec::new();
        for (thread, _) in &deleted_threads {
            let path = text(thread, "worktreePath").unwrap_or_default();
            deleted_keys.push(sweep.canonical.get(path).await);
        }
        let mut candidates = Vec::new();
        for (key, group) in &groups {
            // A deleted thread still owns the worktree its remaining subagents share, but only
            // deletion cleanup acts on it; otherwise the live rules apply.
            let owner = (deleted_threads.iter().zip(&deleted_keys))
                .filter(|(_, deleted_key)| *deleted_key == key)
                .find(|((deleted, _), _)| {
                    let project = text(deleted, "projectId");
                    let mut members = vec![deleted];
                    members.extend(group.iter().copied());
                    resolve_worktree_cleanup(sweep.settings, project).worktree_on_delete
                        && worktree_owner(&members) == Some(0)
                });
            candidates.push(match owner {
                Some(((deleted, root), _)) => Candidate {
                    thread: deleted,
                    deleted_workspace_root: Some(root),
                    group: group.clone(),
                },
                None => Candidate {
                    thread: group[worktree_owner(group).unwrap_or(0)],
                    deleted_workspace_root: None,
                    group: group.clone(),
                },
            });
        }
        for ((thread, root), key) in deleted_threads.iter().zip(&deleted_keys) {
            if !groups.iter().any(|(other, _)| other == key) {
                candidates.push(Candidate {
                    thread,
                    deleted_workspace_root: Some(root),
                    group: Vec::new(),
                });
            }
        }
        let mut caches = Caches::default();
        let mut out = Outcomes {
            entries,
            result: Worktrees::default(),
        };
        for candidate in candidates {
            let thread = candidate.thread;
            let rules = resolve_worktree_cleanup(sweep.settings, text(thread, "projectId"));
            if !worktree_cleanup_enabled(&rules) {
                continue;
            }
            let worktree_path = resolve(text(thread, "worktreePath").unwrap_or_default());
            let worktree_key = sweep.canonical.get(&worktree_path).await;
            // Dates that cannot be read count as activity still to come, which keeps.
            let activity_at = if candidate.group.is_empty() {
                i64::MIN
            } else {
                (candidate.group.iter())
                    .map(|member| storage_cleanup_activity_at(member).unwrap_or(i64::MAX))
                    .max()
                    .unwrap_or(i64::MAX)
            };
            let settlement_chain = if candidate.deleted_workspace_root.is_some() {
                Vec::new()
            } else {
                worktree_settlement_chain(thread, &sweep.threads_by_id, sweep.now, sweep.limits)
            };
            let project_path = candidate.deleted_workspace_root.or_else(|| {
                let id = text(thread, "projectId").unwrap_or_default();
                (sweep.projects.iter())
                    .find(|project| project.id == id)
                    .map(|project| project.workspace_root.as_str())
            });
            let entry = ReportEntry {
                project_path: project_path.map(str::to_owned),
                thread_id: text(thread, "id").map(str::to_owned),
                thread_title: text(thread, "title").map(str::to_owned),
                ..ReportEntry::worktree(Some(worktree_path.clone()))
            };
            let judged = Judged {
                candidate,
                rules,
                entry,
                worktree_path,
                worktree_key,
                activity_at,
                settlement_chain,
            };
            let cleaned = Box::pin(self.clean_candidate(&sweep, &judged, &mut caches, &mut out));
            if let Err(error) = cleaned.await {
                let entry = judged.entry.with(Outcome::Failed, error.reason());
                out.entries.push(entry);
                if judged.deleted() && judged.rules.worktree_on_delete {
                    out.result.kept.push(judged.worktree_path.clone());
                }
                tracing::warn!(
                    thread_id = text(judged.candidate.thread, "id"),
                    %error,
                    "storage cleanup failed for worktree"
                );
            }
        }
        let projects = self.inputs.list_projects().await?;
        let run = OrphanRun {
            roots: &sweep.roots,
            projects: &projects,
            scratch_root: sweep.scratch_root.as_deref(),
            trigger,
            settings,
            manual_cleanup: trigger == Trigger::Manual,
        };
        Box::pin(self.report_orphan_worktrees(run, out.entries)).await?;
        Ok(out.result)
    }
}

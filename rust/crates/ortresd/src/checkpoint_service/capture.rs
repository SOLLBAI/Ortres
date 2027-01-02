//! The members of `CheckpointService.ts` that capture: the baseline before a turn, and the
//! checkpoints after it.

use std::pin::Pin;
use std::sync::{MutexGuard, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use futures::FutureExt;
use ortres_forge::git_checkpoints::off_thread;
use ortres_orchestration::checkpoint_capture_service::{
    CaptureCheckpoints, CaptureInput, CaptureRepositoryInput, CapturedRepository,
    MaterializeBaselineInput,
};
use ortres_orchestration::provider_commit_batch::BoxError;
use ortres_orchestration::run_execution_service::{CaptureBaselineInput, RunExecutionCheckpoints};
use tokio::time::timeout;

use super::*;
use crate::checkpoint_diff::{is_git_import, parse_numstat_in_any_case};

/// A turn waits for its baseline, so a slow folder starts the turn without one.
const BASELINE_CAPTURE_BUDGET: Duration = Duration::from_secs(5);
/// How many folders are remembered as timing out.
const CAPTURE_TIMEOUTS_CAPACITY: usize = 128;

/// Unlike the streak of timeouts, a success never rewinds the count, so a waiter can order
/// outcomes. A baseline running out of its short budget is not a post-turn capture timing out.
#[derive(Clone, Copy, Default)]
struct LastCapture {
    count: u64,
    timed_out: bool,
}

/// What this process knows of a repository scope's folder as of a run ordinal. With `clean_head`
/// the folder matched that commit exactly, and no snapshot ref need exist until a turn changes it;
/// `None` means the ordinal's ref holds its state. Unknown after a restart.
#[derive(Clone)]
struct RepositoryState {
    ordinal: i64,
    clean_head: Option<String>,
    /// Epoch seconds.
    seen_at: i64,
}

#[derive(Default)]
pub(super) struct Known {
    /// Captures that timed out in a row, by folder, the latest last.
    timeouts: Vec<(String, u32)>,
    last_captures: HashMap<String, LastCapture>,
    /// By scope id.
    repositories: HashMap<String, RepositoryState>,
    /// Turns whose start ref holds their checkout: `(scope_id, run ordinal)`.
    start_refs: HashSet<(String, i64)>,
}

impl Known {
    pub(super) fn forget_repository(&mut self, scope_id: &str) {
        self.repositories.remove(scope_id);
    }

    fn timeouts_in(&self, cwd: &str) -> u32 {
        let found = self.timeouts.iter().find(|(folder, _)| folder == cwd);
        found.map_or(0, |(_, count)| *count)
    }

    fn note_capture(&mut self, cwd: &str, timed_out: bool, baseline: bool) {
        let timeouts = self.timeouts_in(cwd);
        self.timeouts.retain(|(folder, _)| folder != cwd);
        if timed_out {
            if self.timeouts.len() == CAPTURE_TIMEOUTS_CAPACITY {
                self.timeouts.remove(0);
            }
            self.timeouts.push((cwd.to_owned(), timeouts + 1));
        }
        let last = self.last_captures.entry(cwd.to_owned()).or_default();
        last.count += 1;
        last.timed_out = timed_out && !baseline;
    }
}

/// Work that runs Git. Dropped before its end, it ends on a thread of its own, since that waits
/// for Git; the locks in the work, and the leases around it, are held until then.
struct EndedOffThread<T: 'static>(Option<BoxFuture<'static, T>>);

fn ended_off_thread<T: 'static>(
    work: impl Future<Output = T> + Send + 'static,
) -> EndedOffThread<T> {
    EndedOffThread(Some(work.boxed()))
}

impl<T: 'static> Future for EndedOffThread<T> {
    type Output = T;

    fn poll(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<T> {
        let Some(work) = self.0.as_mut() else {
            return Poll::Pending;
        };
        let done = work.poll_unpin(context);
        if done.is_ready() {
            self.0 = None;
        }
        done
    }
}

impl<T: 'static> Drop for EndedOffThread<T> {
    fn drop(&mut self) {
        if let Some(work) = self.0.take()
            && tokio::runtime::Handle::try_current().is_ok()
        {
            outlive(async move {
                let _ = tokio::task::spawn_blocking(move || drop(work)).await;
            });
        }
    }
}

/// `Effect.timeout`: `None` once `limit` is over and the work has ended.
async fn within<T: 'static>(limit: Duration, mut work: BoxFuture<'static, T>) -> Option<T> {
    match timeout(limit, &mut work).await {
        Ok(done) => Some(done),
        Err(_) => {
            // Ending Git blocks, so not on this thread.
            let _ = off_thread(move || drop(work)).await;
            None
        }
    }
}

fn is_timeout(error: &Value) -> bool {
    error["_tag"] == "VcsProcessTimeoutError" || error["_tag"] == "TimeoutError"
}

fn is_unsupported(error: &Value) -> bool {
    error["_tag"] == "VcsUnsupportedOperationError"
}

/// Whose checkpoint it is.
struct Attribution {
    run_id: Option<String>,
    node_id: String,
    parent_checkpoint_id: Option<String>,
    app_run_ordinal: Option<i64>,
    captured_at: String,
}

fn make_checkpoint(
    scope: &Value,
    ordinal: i64,
    of: Attribution,
    status: &str,
    files: Vec<Value>,
) -> Value {
    let scope_id = text(&scope["id"]);
    json!({
        "id": allocate::checkpoint(scope_id, &ordinal.to_string()),
        "threadId": scope["threadId"],
        "scopeId": scope_id,
        "runId": of.run_id,
        "nodeId": of.node_id,
        "parentCheckpointId": of.parent_checkpoint_id,
        "ordinalWithinScope": ordinal,
        "appRunOrdinal": of.app_run_ordinal,
        "ref": checkpoint_ref_for_scope_ordinal(scope_id, ordinal),
        "status": status,
        "files": files,
        "capturedAt": of.captured_at,
    })
}

/// A folder as `captureRepository` found it after the run.
struct RunEnd {
    changed: bool,
    clean_head: Option<String>,
}

impl Service {
    pub(super) fn known(&self) -> MutexGuard<'_, Known> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn captures_so_far(&self, cwd: &str) -> u64 {
        let known = self.known();
        known.last_captures.get(cwd).map_or(0, |last| last.count)
    }

    fn repository_state(&self, scope_id: &str, ordinal: i64) -> Option<RepositoryState> {
        let known = self.known();
        let state = known.repositories.get(scope_id);
        state.filter(|state| state.ordinal == ordinal).cloned()
    }

    fn note_repository_state(&self, scope_id: &str, ordinal: i64, clean_head: Option<String>) {
        let state = RepositoryState {
            ordinal,
            clean_head,
            seen_at: (self.deps.now)().div_euclid(1000),
        };
        self.known().repositories.insert(scope_id.to_owned(), state);
    }

    /// The caller holds the folder's lock. Post-turn captures always probe for recovery.
    async fn capture_workspace_checkpoint(
        &self,
        folder: CheckpointFolder,
        previous_ref: Option<&str>,
        baseline: bool,
    ) -> Result<Vec<String>, Value> {
        let cwd = folder.cwd.clone();
        let store = Arc::clone(&self.deps.store);
        let captured = if baseline {
            let capture = async move { store.capture_checkpoint_with_skipped(&folder, None).await };
            let captured = within(BASELINE_CAPTURE_BUDGET, capture.boxed()).await;
            captured.unwrap_or_else(|| Err(json!({ "_tag": "TimeoutError" })))
        } else {
            store
                .capture_checkpoint_with_skipped(&folder, previous_ref)
                .await
        };
        let timed_out = captured.as_ref().is_err_and(is_timeout);
        self.known().note_capture(&cwd, timed_out, baseline);
        captured
    }

    /// `repository`, `missing` or `error`: a failed probe is an operational error, not proof that
    /// the workspace has no repository.
    async fn probe_repository(&self, scope: &Value, force_missing: bool) -> &'static str {
        if force_missing {
            return "missing";
        }
        match self.deps.store.is_git_repository(text(&scope["cwd"])).await {
            Ok(true) => "repository",
            Ok(false) => "missing",
            Err(cause) => {
                tracing::warn!(
                    scope_id = text(&scope["id"]),
                    %cause,
                    "orchestration V2 checkpoint repository probe failed"
                );
                "error"
            }
        }
    }

    /// Records the checkout a turn started from when it differs from the previous checkpoint, so
    /// edits made between turns stay out of this turn's diff. An unchanged folder gets no snapshot.
    async fn capture_turn_start_baseline(
        &self,
        scope: &Value,
        ordinal: i64,
        exclude_paths: &[String],
        clean_head: Option<&str>,
    ) -> Result<(), Value> {
        if ordinal <= 0 {
            return Ok(());
        }
        let (id, cwd) = (text(&scope["id"]), text(&scope["cwd"]));
        let store = &self.deps.store;
        if self.known().timeouts_in(cwd) >= 2 {
            return Ok(());
        }
        let previous_ref = checkpoint_ref_for_scope_ordinal(id, ordinal);
        if store
            .working_tree_matches_checkpoint(cwd, &previous_ref, exclude_paths)
            .await?
        {
            return Ok(());
        }
        let turn_ordinal = ordinal + 1;
        let start_ref = turn_start_ref(&checkpoint_ref_for_scope_ordinal(id, turn_ordinal));
        if store.has_checkpoint_ref(cwd, &start_ref).await? {
            self.known()
                .start_refs
                .insert((id.to_owned(), turn_ordinal));
            return Ok(());
        }
        let captured = if let Some(head) = clean_head {
            let input = CaptureHeadInput {
                cwd: cwd.to_owned(),
                checkpoint_ref: start_ref,
                head: head.to_owned(),
                seen_at: None,
            };
            let captured = store.capture_head_checkpoint(&input).await;
            captured.map(|()| Vec::new())
        } else {
            let folder = CheckpointFolder {
                cwd: cwd.to_owned(),
                checkpoint_ref: start_ref,
                exclude_paths: exclude_paths.to_vec(),
            };
            self.capture_workspace_checkpoint(folder, None, true).await
        };
        match captured {
            Err(error) if is_unsupported(&error) => Ok(()),
            captured => {
                captured.map(drop)?;
                self.known()
                    .start_refs
                    .insert((id.to_owned(), turn_ordinal));
                Ok(())
            }
        }
    }

    async fn capture_scope_baseline(
        &self,
        scope: &Value,
        ordinal: i64,
        exclude_paths: Vec<String>,
    ) -> Result<(), Value> {
        let (id, cwd) = (text(&scope["id"]), text(&scope["cwd"]));
        let store = &self.deps.store;
        let capture = async {
            if !store.is_git_repository(cwd).await? {
                return Ok(());
            }
            let clean_head = store.resolve_clean_head(cwd).await?;
            self.capture_turn_start_baseline(scope, ordinal, &exclude_paths, clean_head.as_deref())
                .await?;
            // A clean folder only needs its HEAD noted. Snapshotting it from that commit happens
            // lazily when a baseline is materialized, so a wave of threads in one folder does not
            // each run a full worktree capture under this lock.
            if let Some(clean_head) = clean_head {
                self.note_repository_state(id, ordinal, Some(clean_head));
                return Ok(());
            }
            let checkpoint_ref = checkpoint_ref_for_scope_ordinal(id, ordinal);
            if store.has_checkpoint_ref(cwd, &checkpoint_ref).await? {
                return Ok(());
            }
            if self.known().timeouts_in(cwd) >= 2 {
                tracing::warn!(
                    scope_id = id,
                    ordinal_within_scope = ordinal,
                    "orchestration V2 checkpoint baseline skipped after repeated capture timeouts"
                );
                return Ok(());
            }
            let folder = CheckpointFolder {
                cwd: cwd.to_owned(),
                checkpoint_ref,
                exclude_paths,
            };
            match self.capture_workspace_checkpoint(folder, None, true).await {
                Err(error) if is_unsupported(&error) => Ok(()),
                captured => captured.map(drop),
            }
        };
        let captured = self.workspace_locks.with_lock(cwd.to_owned(), capture);
        captured.await.map_err(|cause| {
            json!({
                "_tag": "CheckpointBaselineCaptureError",
                "scopeId": id,
                "ordinalWithinScope": ordinal,
                "cause": cause,
            })
        })
    }

    /// A clean repository is only noted, which costs one status. One with uncommitted work is
    /// snapshotted now, before the turn can change it.
    async fn note_repository_baseline(
        &self,
        scope: &Value,
        ordinal: i64,
        exclude_paths: Vec<String>,
    ) -> Result<(), Value> {
        let (id, cwd) = (text(&scope["id"]), text(&scope["cwd"]));
        let store = &self.deps.store;
        let note = async {
            // Usually the state its last run ended with, so most turns start without asking Git.
            if self.repository_state(id, ordinal).is_some() {
                self.capture_turn_start_baseline(scope, ordinal, &exclude_paths, None)
                    .await?;
                return Ok(());
            }
            let clean_head = store.resolve_clean_head(cwd).await?;
            self.capture_turn_start_baseline(scope, ordinal, &exclude_paths, clean_head.as_deref())
                .await?;
            if clean_head.is_none() {
                let folder = CheckpointFolder {
                    cwd: cwd.to_owned(),
                    checkpoint_ref: checkpoint_ref_for_scope_ordinal(id, ordinal),
                    exclude_paths,
                };
                if !store
                    .has_checkpoint_ref(cwd, &folder.checkpoint_ref)
                    .await?
                {
                    store.capture_checkpoint(&folder, None).await?;
                }
            }
            self.note_repository_state(id, ordinal, clean_head);
            Ok(())
        };
        self.workspace_locks.with_lock(cwd.to_owned(), note).await
    }

    async fn capture_repository_baselines(
        self: &Arc<Self>,
        scopes: Vec<Value>,
        ordinal: i64,
        mut nested: HashMap<String, Vec<String>>,
    ) {
        let service = Arc::clone(self);
        let scope_count = scopes.len();
        let scopes = scopes.into_iter().map(move |scope| {
            let exclude_paths = nested.remove(text(&scope["id"])).unwrap_or_default();
            (Arc::clone(&service), scope, exclude_paths)
        });
        let captured = stream::iter(scopes).for_each_concurrent(
            REPOSITORY_SCOPE_CONCURRENCY,
            move |(service, scope, exclude_paths)| async move {
                let noted = service.note_repository_baseline(&scope, ordinal, exclude_paths);
                if let Err(cause) = noted.await {
                    tracing::warn!(
                        scope_id = text(&scope["id"]),
                        %cause,
                        "orchestration V2 repository baseline capture failed"
                    );
                }
            },
        );
        if (within(BASELINE_CAPTURE_BUDGET, captured.boxed()).await).is_none() {
            tracing::warn!(
                scope_count,
                "orchestration V2 repository baselines ran out of time; the rest start without one"
            );
        }
    }

    /// `thread` holds `projectId` and `worktreePath`. With it, the tracked repositories it reaches
    /// get a baseline too, a few at a time and all within one budget, so many repositories delay a
    /// turn no longer than one. A repository that misses the budget has no baseline this turn.
    pub(super) async fn capture_baseline(
        self: &Arc<Self>,
        scope: Value,
        ordinal: i64,
        thread: Option<Value>,
    ) -> Result<(), Value> {
        let repositories = match &thread {
            None => Vec::new(),
            Some(thread) => {
                let project_id = text(&thread["projectId"]);
                let worktree_path = thread["worktreePath"].as_str();
                self.repository_scopes_if_readable(&scope, project_id, worktree_path)
                    .await
                    .unwrap_or_default()
            }
        };
        if repositories.is_empty() {
            return self
                .capture_scope_baseline(&scope, ordinal, Vec::new())
                .await;
        }
        let mut scopes = vec![scope.clone()];
        scopes.extend(repositories.iter().cloned());
        let mut nested = resolve_nested_scope_paths(&scopes).await;
        let excluded = nested.remove(text(&scope["id"])).unwrap_or_default();
        // Side by side, so the repositories add no wait of their own; the thread folder's failure
        // is still the caller's to report once they have had their turn.
        let (root, ()) = tokio::join!(
            self.capture_scope_baseline(&scope, ordinal, excluded),
            self.capture_repository_baselines(repositories, ordinal, nested),
        );
        root
    }

    async fn materialize_baseline_checkpoint(&self, input: MaterializeBaselineInput) -> Value {
        let MaterializeBaselineInput {
            scope,
            ordinal_within_scope: ordinal,
            ..
        } = &input;
        let cwd = text(&scope["cwd"]).to_owned();
        let materialize = self.materialized_status(scope, *ordinal, input.force_missing);
        let status = self.workspace_locks.with_lock(cwd, materialize).await;
        let of = Attribution {
            run_id: None,
            node_id: input.node_id,
            parent_checkpoint_id: None,
            app_run_ordinal: None,
            captured_at: input.captured_at,
        };
        make_checkpoint(&input.scope, input.ordinal_within_scope, of, status, vec![])
    }

    async fn materialized_status(
        &self,
        scope: &Value,
        ordinal: i64,
        force_missing: bool,
    ) -> &'static str {
        let (id, cwd) = (text(&scope["id"]), text(&scope["cwd"]));
        let store = &self.deps.store;
        let repository = self.probe_repository(scope, force_missing).await;
        if repository != "repository" {
            return repository;
        }
        let checkpoint_ref = checkpoint_ref_for_scope_ordinal(id, ordinal);
        match store.has_checkpoint_ref(cwd, &checkpoint_ref).await {
            Ok(true) => return "ready",
            Ok(false) => {}
            Err(cause) => {
                tracing::warn!(
                    scope_id = id,
                    checkpoint_ref,
                    %cause,
                    "orchestration V2 baseline ref lookup failed"
                );
                return "error";
            }
        }
        // The baseline was left as its start HEAD when the folder was clean; snapshot that commit
        // now instead of having captured the whole worktree at thread start.
        let Some(RepositoryState {
            clean_head: Some(head),
            seen_at,
            ..
        }) = self.repository_state(id, ordinal)
        else {
            return "missing";
        };
        let input = CaptureHeadInput {
            cwd: cwd.to_owned(),
            checkpoint_ref,
            head,
            seen_at: Some(seen_at),
        };
        match store.capture_head_checkpoint(&input).await {
            Ok(()) => "ready",
            Err(cause) => {
                tracing::warn!(
                    scope_id = id,
                    checkpoint_ref = input.checkpoint_ref,
                    %cause,
                    "orchestration V2 clean baseline snapshot failed"
                );
                "missing"
            }
        }
    }

    /// The checkpoint, and whether what changed could not be listed. `clean_head` is the commit a
    /// clean folder matches, which then needs no staging to snapshot.
    async fn capture_summarized(
        &self,
        input: CaptureInput,
        clean_head: Option<String>,
    ) -> (Value, bool, Vec<String>) {
        let cwd = text(&input.scope["cwd"]).to_owned();
        let captures_before_lock =
            (input.captures_before_lock).unwrap_or_else(|| self.captures_so_far(&cwd));
        let capture = async {
            let (status, skipped_paths) = self
                .captured_status(&input, clean_head, captures_before_lock)
                .await;
            match status {
                "ready" => (status, self.changed_files(&input).await, skipped_paths),
                _ => (status, Some(Vec::new()), Vec::new()),
            }
        };
        let (status, files, skipped_paths) = self.workspace_locks.with_lock(cwd, capture).await;
        let ordinal = input.ordinal_within_scope;
        let parent = (ordinal > 0)
            .then(|| allocate::checkpoint(text(&input.scope["id"]), &(ordinal - 1).to_string()));
        let summary_failed = files.is_none();
        let of = Attribution {
            run_id: input.run_id,
            node_id: input.node_id,
            parent_checkpoint_id: parent,
            app_run_ordinal: input.app_run_ordinal,
            captured_at: input.captured_at,
        };
        let files = files.unwrap_or_default();
        let checkpoint = make_checkpoint(&input.scope, ordinal, of, status, files);
        (checkpoint, summary_failed, skipped_paths)
    }

    async fn captured_status(
        &self,
        input: &CaptureInput,
        clean_head: Option<String>,
        captures_before_lock: u64,
    ) -> (&'static str, Vec<String>) {
        let (id, cwd) = (text(&input.scope["id"]), text(&input.scope["cwd"]));
        let repository = self
            .probe_repository(&input.scope, input.force_missing)
            .await;
        if repository != "repository" {
            return (repository, Vec::new());
        }
        let range = checkpoint_range(input);
        let captured = if let Some(head) = clean_head {
            let capture = CaptureHeadInput {
                cwd: range.cwd,
                checkpoint_ref: range.to.clone(),
                head,
                seen_at: None,
            };
            self.deps
                .store
                .capture_head_checkpoint(&capture)
                .await
                .map(|()| Vec::new())
        } else {
            // Threads sharing a folder queue on its lock. One that waited out another's timeout
            // would only time out again while its own queued messages wait behind it.
            let last = self.known().last_captures.get(cwd).copied();
            if last.is_some_and(|last| last.timed_out && last.count > captures_before_lock) {
                tracing::warn!(
                    scope_id = id,
                    checkpoint_ref = range.to,
                    "orchestration V2 checkpoint capture skipped after a capture timed out in its folder"
                );
                return ("error", Vec::new());
            }
            let folder = CheckpointFolder {
                cwd: range.cwd,
                checkpoint_ref: range.to.clone(),
                exclude_paths: input.exclude_paths.clone(),
            };
            let previous = (input.ordinal_within_scope > 0).then_some(range.from.as_str());
            self.capture_workspace_checkpoint(folder, previous, false)
                .await
        };
        match captured {
            Ok(skipped_paths) => ("ready", skipped_paths),
            Err(error) if is_unsupported(&error) => ("missing", Vec::new()),
            Err(cause) => {
                tracing::warn!(
                    scope_id = id,
                    checkpoint_ref = range.to,
                    %cause,
                    "orchestration V2 checkpoint capture failed"
                );
                ("error", Vec::new())
            }
        }
    }

    /// The files the turn changed. A pull or rebase can change thousands of files that it did not
    /// write. `None` when Git could not list them.
    async fn changed_files(&self, input: &CaptureInput) -> Option<Vec<Value>> {
        let id = text(&input.scope["id"]);
        let store = &self.deps.store;
        let mut range = checkpoint_range(input);
        if self
            .known()
            .start_refs
            .contains(&(id.to_owned(), input.ordinal_within_scope))
        {
            range.from = turn_start_ref(&range.to);
        }
        match store.has_checkpoint_ref(&range.cwd, &range.from).await {
            Ok(true) => {}
            Ok(false) => return Some(Vec::new()),
            Err(cause) => {
                tracing::warn!(
                    scope_id = id,
                    checkpoint_ref = range.from,
                    %cause,
                    "orchestration V2 previous checkpoint ref lookup failed"
                );
                return Some(Vec::new());
            }
        }
        // An earlier checkpoint can predate a nested folder getting its own scope.
        let diff = match store.numstat(&range, &input.exclude_paths).await {
            Ok(diff) => diff,
            Err(cause) => {
                tracing::warn!(
                    scope_id = id,
                    checkpoint_ref = range.to,
                    %cause,
                    "orchestration V2 checkpoint diff summary failed"
                );
                return None;
            }
        };
        let authored_paths = match store.list_authored_paths(&range).await {
            Ok(paths) => paths,
            Err(cause) => {
                tracing::warn!(
                    scope_id = id,
                    checkpoint_ref = range.to,
                    %cause,
                    "orchestration V2 checkpoint authored paths failed"
                );
                None
            }
        };
        let files = parse_numstat_in_any_case(&diff).into_iter();
        let files = files
            .filter(|file| !is_git_import(file, authored_paths.as_ref()))
            .map(|file| {
                json!({
                    "path": file.path,
                    "kind": "modified",
                    "additions": file.additions,
                    "deletions": file.deletions,
                })
            });
        Some(files.collect())
    }

    /// How the run left the repository, with a snapshot of how it found it when it changed.
    async fn repository_at_run_end(&self, scope: &Value, baseline_ordinal: i64) -> RunEnd {
        let (id, cwd) = (text(&scope["id"]), text(&scope["cwd"]));
        let store = &self.deps.store;
        let clean_head = store.resolve_clean_head(cwd).await.unwrap_or_default();
        let known = self.repository_state(id, baseline_ordinal);
        let seen_at = known.as_ref().map(|known| known.seen_at);
        let clean_at_start = known.and_then(|known| known.clean_head);
        if clean_head.is_some() && clean_at_start == clean_head {
            return RunEnd {
                changed: false,
                clean_head,
            };
        }
        let checkpoint_ref = checkpoint_ref_for_scope_ordinal(id, baseline_ordinal);
        let exists = store.has_checkpoint_ref(cwd, &checkpoint_ref).await;
        if !exists.unwrap_or(false) {
            // The turn started on a clean folder; its snapshot was left until one was needed.
            if let Some(head) = clean_at_start {
                let input = CaptureHeadInput {
                    cwd: cwd.to_owned(),
                    checkpoint_ref,
                    head,
                    seen_at,
                };
                let _ = store.capture_head_checkpoint(&input).await;
            } else if clean_head.is_some() {
                // How the turn started is unknown and nothing is uncommitted: nothing to show.
                return RunEnd {
                    changed: false,
                    clean_head,
                };
            }
        }
        RunEnd {
            changed: true,
            clean_head,
        }
    }

    async fn capture_repository(
        &self,
        input: CaptureRepositoryInput,
    ) -> Option<CapturedRepository> {
        let CaptureRepositoryInput {
            scope,
            run_id,
            node_id,
            ordinal_within_scope: ordinal,
            captured_at,
            baseline_captured_at,
            baseline_recorded,
            exclude_paths,
        } = input;
        let id = text(&scope["id"]).to_owned();
        let cwd = text(&scope["cwd"]).to_owned();
        let captures_before_lock = self.captures_so_far(&cwd);
        let end = self.repository_at_run_end(&scope, ordinal - 1);
        let RunEnd {
            changed,
            clean_head,
        } = self.workspace_locks.with_lock(cwd, end).await;
        if !changed {
            self.note_repository_state(&id, ordinal, clean_head);
            return None;
        }
        let baseline = if baseline_recorded {
            None
        } else {
            let baseline = MaterializeBaselineInput {
                scope: scope.clone(),
                ordinal_within_scope: ordinal - 1,
                node_id: node_id.clone(),
                captured_at: baseline_captured_at,
                force_missing: false,
            };
            Some(self.materialize_baseline_checkpoint(baseline).await)
        };
        let capture = CaptureInput {
            scope,
            run_id: Some(run_id),
            node_id,
            ordinal_within_scope: ordinal,
            app_run_ordinal: None,
            captured_at,
            force_missing: false,
            exclude_paths,
            captures_before_lock: Some(captures_before_lock),
        };
        let (checkpoint, summary_failed, skipped_paths) =
            self.capture_summarized(capture, clean_head.clone()).await;
        if checkpoint["status"] == "ready" {
            self.note_repository_state(&id, ordinal, clean_head);
            // A pull or a commit of what was already there moves the snapshot and lists no file.
            let lists_nothing = checkpoint["files"].as_array().is_none_or(Vec::is_empty);
            let baseline_ready = (baseline.as_ref()).is_none_or(|found| found["status"] == "ready");
            if lists_nothing && baseline_ready && !summary_failed {
                return None;
            }
        } else {
            self.known().forget_repository(&id);
        }
        Some(CapturedRepository {
            baseline,
            checkpoint,
            skipped_paths,
        })
    }
}

/// From the checkpoint before this one to this one.
fn checkpoint_range(input: &CaptureInput) -> CheckpointRange {
    let scope_id = text(&input.scope["id"]);
    let ordinal = input.ordinal_within_scope;
    CheckpointRange {
        cwd: text(&input.scope["cwd"]).to_owned(),
        from: checkpoint_ref_for_scope_ordinal(scope_id, (ordinal - 1).max(0)),
        to: checkpoint_ref_for_scope_ordinal(scope_id, ordinal),
    }
}

impl RunExecutionCheckpoints for CheckpointService {
    fn capture_baseline(&self, input: CaptureBaselineInput) -> BoxFuture<'_, Result<(), BoxError>> {
        let service = Arc::clone(&self.0);
        let captured = ended_off_thread(async move {
            let CaptureBaselineInput {
                scope,
                ordinal_within_scope,
                thread,
            } = input;
            service
                .capture_baseline(scope, ordinal_within_scope, Some(thread))
                .await
        });
        captured
            .map(|captured| {
                captured.map_err(|cause| Arc::new(RunExecutionCause(cause)) as BoxError)
            })
            .boxed()
    }
}

impl CaptureCheckpoints for CheckpointService {
    fn repository_scopes(
        &self,
        root_scope: Value,
        project_id: String,
        worktree_path: Option<String>,
    ) -> BoxFuture<'_, Vec<Value>> {
        RollbackCheckpoints::repository_scopes_if_readable(
            self,
            root_scope,
            project_id,
            worktree_path,
        )
        .map(Option::unwrap_or_default)
        .boxed()
    }

    fn nested_scope_paths(
        &self,
        scopes: Vec<Value>,
    ) -> BoxFuture<'_, HashMap<String, Vec<String>>> {
        async move { resolve_nested_scope_paths(&scopes).await }.boxed()
    }

    fn captures_so_far(&self, cwd: &str) -> u64 {
        self.0.captures_so_far(cwd)
    }

    fn materialize_baseline_checkpoint(
        &self,
        input: MaterializeBaselineInput,
    ) -> BoxFuture<'_, Value> {
        let service = Arc::clone(&self.0);
        ended_off_thread(async move { service.materialize_baseline_checkpoint(input).await })
            .boxed()
    }

    fn capture(&self, input: CaptureInput) -> BoxFuture<'_, Value> {
        let service = Arc::clone(&self.0);
        ended_off_thread(async move { service.capture_summarized(input, None).await.0 }).boxed()
    }

    fn capture_with_skipped(&self, input: CaptureInput) -> BoxFuture<'_, (Value, Vec<String>)> {
        let service = Arc::clone(&self.0);
        ended_off_thread(async move {
            let (checkpoint, _, skipped_paths) = service.capture_summarized(input, None).await;
            (checkpoint, skipped_paths)
        })
        .boxed()
    }

    fn capture_repository(
        &self,
        input: CaptureRepositoryInput,
    ) -> BoxFuture<'_, Option<CapturedRepository>> {
        let service = Arc::clone(&self.0);
        ended_off_thread(async move { service.capture_repository(input).await }).boxed()
    }
}

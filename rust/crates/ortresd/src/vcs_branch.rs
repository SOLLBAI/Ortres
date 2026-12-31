//! Which branch each checkout is on, as `VcsStatusBroadcaster` in
//! apps/server/src/vcs/VcsStatusBroadcaster.ts tracks it: `subscribeVcsBranch`,
//! `vcs.refreshBranch`, and the branch changes Node's WorktreeBranchSync follows.
//! Detailed status (crate::vcs_status::owner) shares these HEAD watches and
//! publishes the branch each of its local reads sees.
//!
//! One `VcsState` serves every connection. Subscribers share one HEAD watch per
//! checkout, which stops when the last of them leaves. Changes fan out through
//! one `watch` channel carrying the latest revision: a subscriber that falls
//! behind skips to the newest branch instead of replaying every move.

use crate::git;
use crate::git_without_node::refusals::unread;
use crate::list_refs::{detect_alone, has_project_vcs_config};
use futures::stream;
use futures::{StreamExt, future};
use notify::{EventKind, RecursiveMode, Watcher};
use ortres_fs::collation::alone;
use ortres_protocol::Failure;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;
use tokio::sync::{OwnedMutexGuard, mpsc, watch};

/// `timeoutMs` of `probeWorkTree` and `currentBranch` in Node.
const GIT_TIMEOUT: Duration = Duration::from_secs(5);
/// `maxOutputBytes` of `detectRepository`'s probe.
const PROBE_MAX_OUTPUT: usize = 16_384;
const MAX_OUTPUT: usize = 1 << 20;
/// `CHECKOUT_REFRESH_RETRY`: a held index.lock fails the read, and its removal
/// moves no HEAD to trigger another.
const RETRY_FIRST_DELAY: Duration = Duration::from_secs(1);
const RETRY_MAX_DELAY: Duration = Duration::from_secs(30);

pub use ortres_forge::node_calls::ChunkStream;

#[derive(Clone, Debug, PartialEq)]
pub struct Branch {
    pub ref_name: Option<String>,
    pub is_repo: bool,
}

impl Branch {
    /// `VcsBranchStatus` in packages/contracts/src/git.ts.
    pub fn to_json(&self) -> Value {
        json!({ "refName": self.ref_name, "isRepo": self.is_repo })
    }
}

const CURRENT_BRANCH: &str = "GitWorkflowService.currentBranch";

/// Git gave an answer this port does not read exactly like Node; Node answers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Unanswered;

#[cfg(test)]
impl From<Unanswered> for String {
    fn from(_: Unanswered) -> Self {
        "unanswered".into()
    }
}

struct Published {
    branch: Branch,
    revision: u64,
    /// A slow read must not replace a branch a newer read already published.
    observation: u64,
}

struct HeadWatch {
    /// Names this watch for `branchConfirmedUnder`.
    id: u64,
    subscribers: usize,
    ready: watch::Receiver<bool>,
    task: tokio::task::JoinHandle<()>,
}

#[derive(Default)]
struct Inner {
    branches: HashMap<String, Published>,
    revision: u64,
    observation: u64,
    watches: HashMap<String, HeadWatch>,
    watch_ids: u64,
    /// `branchConfirmedUnder`: a branch read while this watch was ready stays current for its lifetime.
    confirmed: HashMap<String, u64>,
    /// `headGenerations`: bumped on every HEAD event, so a read a checkout overtook cannot confirm.
    generations: HashMap<String, u64>,
    locks: HashMap<String, Arc<tokio::sync::Mutex<()>>>,
}

pub struct VcsState {
    /// The git Node runs; set once Node reports it, `None` when it runs none.
    git: OnceLock<Option<String>>,
    /// Node's collation is ported (`ortres_fs::collation`), so its `localeCompare` orders
    /// paths as ours does.
    collation_ported: OnceLock<bool>,
    /// Node's local status caches, for the reads Node asks of ortresd.
    status_caches: crate::vcs_status::caches::Caches,
    /// What ortresd asks of Node.
    node: Arc<crate::node_calls::NodeCalls>,
    /// The clone cache of `fastWorktreeCheckout`; unset where checkouts cannot be cloned.
    checkout_cache: OnceLock<Arc<crate::worktree_checkout_cache::WorktreeCheckoutCache>>,
    /// Detailed status: its cache, subscribers and pollers.
    owner: crate::vcs_status::owner::Owner,
    /// The identities Node reports changes of; unset while Node alone resolves them.
    repository_identities:
        OnceLock<Arc<crate::project::repository_identity::RepositoryIdentityResolver>>,
    inner: Mutex<Inner>,
    /// The latest branch revision.
    changed: watch::Sender<u64>,
}

impl Default for VcsState {
    fn default() -> Self {
        Self {
            git: OnceLock::new(),
            collation_ported: OnceLock::new(),
            status_caches: Default::default(),
            node: Arc::default(),
            checkout_cache: OnceLock::new(),
            owner: Default::default(),
            repository_identities: OnceLock::new(),
            inner: Mutex::default(),
            changed: watch::Sender::new(0),
        }
    }
}

impl VcsState {
    pub fn set_git(&self, git: Option<String>) {
        let _ = self.git.set(git);
    }

    pub fn set_repository_identities(
        &self,
        identities: Arc<crate::project::repository_identity::RepositoryIdentityResolver>,
    ) {
        let _ = self.repository_identities.set(identities);
    }

    pub fn set_checkout_cache(
        &self,
        cache: Arc<crate::worktree_checkout_cache::WorktreeCheckoutCache>,
    ) {
        let _ = self.checkout_cache.set(cache);
    }

    pub fn checkout_cache(
        &self,
    ) -> Option<&Arc<crate::worktree_checkout_cache::WorktreeCheckoutCache>> {
        self.checkout_cache.get()
    }

    pub fn set_collation_ported(&self, ported: bool) {
        let _ = self.collation_ported.set(ported);
    }

    pub fn status_caches(&self) -> &crate::vcs_status::caches::Caches {
        &self.status_caches
    }

    pub fn node(&self) -> &Arc<crate::node_calls::NodeCalls> {
        &self.node
    }

    pub(crate) fn owner(&self) -> &crate::vcs_status::owner::Owner {
        &self.owner
    }

    /// The git Node runs, if it runs one.
    pub fn git(&self) -> Option<String> {
        self.git.get().cloned().flatten()
    }

    /// The git to read detailed status with: none until Node reports a ported
    /// collation (`ortres_fs::collation`), since file paths sort by its `localeCompare`.
    pub fn status_git(&self) -> Option<String> {
        if self.collation_ported.get() != Some(&true) {
            return None;
        }
        self.git()
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn next_observation(&self) -> u64 {
        let mut inner = self.inner();
        inner.observation += 1;
        inner.observation
    }

    pub(crate) fn current(&self, cwd: &str) -> Option<(Branch, u64)> {
        self.inner()
            .branches
            .get(cwd)
            .map(|published| (published.branch.clone(), published.revision))
    }

    /// `publishBranch`: a new revision only when the branch moved.
    pub(crate) fn publish(&self, cwd: &str, branch: Branch, observation: u64) {
        let mut inner = self.inner();
        if let Some(previous) = inner.branches.get_mut(cwd) {
            if previous.observation > observation {
                return;
            }
            if previous.branch == branch {
                previous.observation = observation;
                return;
            }
        }
        inner.revision += 1;
        let revision = inner.revision;
        inner.branches.insert(
            cwd.to_string(),
            Published {
                branch,
                revision,
                observation,
            },
        );
        self.changed.send_replace(revision);
    }

    /// Branch changes published after `seen`, oldest first, one per checkout.
    fn changes_since(&self, seen: u64) -> Vec<(u64, String, Option<String>)> {
        let mut changes: Vec<_> = self
            .inner()
            .branches
            .iter()
            .filter(|(_, published)| published.revision > seen)
            .map(|(cwd, published)| {
                (
                    published.revision,
                    cwd.clone(),
                    published.branch.ref_name.clone(),
                )
            })
            .collect();
        changes.sort_by_key(|(revision, _, _)| *revision);
        changes
    }

    /// Reads of one checkout run one at a time, as Node's `localRefreshLocks`.
    pub(crate) async fn lock(self: &Arc<Self>, cwd: &str) -> CwdLock {
        let lock = self
            .inner()
            .locks
            .entry(cwd.to_string())
            .or_default()
            .clone();
        CwdLock {
            state: self.clone(),
            cwd: cwd.to_string(),
            guard: Some(lock.lock_owned().await),
        }
    }

    /// `readHeadBranch`.
    pub(crate) async fn read_head_branch(&self, cwd: &str) -> Result<(u64, Branch), Unanswered> {
        let observation = self.next_observation();
        let git = self.git.get().cloned().flatten().ok_or(Unanswered)?;
        Ok((observation, current_branch(self, &git, cwd).await?))
    }

    /// `refreshBranchStatusCore`: kept serialized with detailed reads and refreshes.
    pub(crate) async fn refresh_core(
        self: &Arc<Self>,
        cwd: &str,
    ) -> Result<(Branch, u64), Unanswered> {
        use crate::vcs_status::owner;
        let _lock = self.lock(cwd).await;
        if self.owner.has_detailed_subscribers(cwd) {
            let local = owner::get_or_load_local_unlocked(self, cwd).await?;
            return Ok(self.current(cwd).unwrap_or((owner::branch_of(&local), 0)));
        }
        let (observation, branch) = self.read_head_branch(cwd).await?;
        // HEAD cannot certify working-tree totals, even when it has not moved.
        self.owner.forget_local(cwd);
        if self.owner.has_detailed_subscribers(cwd) {
            let local = owner::load_local(self, cwd, true).await?;
            return Ok(self.current(cwd).unwrap_or((owner::branch_of(&local), 0)));
        }
        self.publish(cwd, branch.clone(), observation);
        Ok(self.current(cwd).unwrap_or((branch, 0)))
    }

    /// `readyHeadWatch`: the watch of `cwd` while it runs and is ready.
    pub(crate) fn ready_watch(&self, cwd: &str) -> Option<u64> {
        let inner = self.inner();
        let running = inner.watches.get(cwd)?;
        (!running.task.is_finished() && *running.ready.borrow()).then_some(running.id)
    }

    pub(crate) fn head_generation(&self, cwd: &str) -> Option<u64> {
        self.inner().generations.get(cwd).copied()
    }

    pub(crate) fn confirmed_under(&self, cwd: &str) -> Option<u64> {
        self.inner().confirmed.get(cwd).copied()
    }

    /// Confirms the branch just read, unless a HEAD event since `generation` overtook it.
    pub(crate) fn confirm(&self, cwd: &str, watch: Option<u64>, generation: Option<u64>) {
        let mut inner = self.inner();
        if let Some(watch) = watch
            && inner.generations.get(cwd).copied() == generation
        {
            inner.confirmed.insert(cwd.to_string(), watch);
        }
    }

    fn head_moved(&self, cwd: &str) {
        let mut inner = self.inner();
        inner.confirmed.remove(cwd);
        *inner.generations.entry(cwd.to_string()).or_default() += 1;
    }

    /// Starts or joins the HEAD watch of `cwd`.
    pub(crate) fn retain_watch(self: &Arc<Self>, cwd: &str) -> WatchLease {
        let mut inner = self.inner();
        let subscribers = match inner.watches.get_mut(cwd) {
            Some(running) if !running.task.is_finished() => {
                running.subscribers += 1;
                return WatchLease {
                    state: self.clone(),
                    cwd: cwd.to_string(),
                    ready: running.ready.clone(),
                };
            }
            // A watch that ended, say before the repository existed, restarts for everyone holding it.
            Some(ended) => ended.subscribers + 1,
            None => 1,
        };
        let (ready_tx, ready) = watch::channel(false);
        let task = tokio::spawn(watch_head(self.clone(), cwd.to_string(), Ready(ready_tx)));
        inner.watch_ids += 1;
        let id = inner.watch_ids;
        inner.watches.insert(
            cwd.to_string(),
            HeadWatch {
                id,
                subscribers,
                ready: ready.clone(),
                task,
            },
        );
        WatchLease {
            state: self.clone(),
            cwd: cwd.to_string(),
            ready,
        }
    }

    fn release_watch(&self, cwd: &str) {
        let mut inner = self.inner();
        let Some(running) = inner.watches.get_mut(cwd) else {
            return;
        };
        if running.subscribers > 1 {
            running.subscribers -= 1;
            return;
        }
        if let Some(ended) = inner.watches.remove(cwd) {
            ended.task.abort();
            // Here, so a watch that registers next for cwd cannot lose its generation.
            if inner.confirmed.get(cwd) == Some(&ended.id) {
                inner.confirmed.remove(cwd);
            }
            inner.generations.remove(cwd);
        }
    }

    #[cfg(test)]
    fn watching(&self, cwd: &str) -> Option<usize> {
        self.inner()
            .watches
            .get(cwd)
            .map(|running| running.subscribers)
    }
}

pub(crate) struct CwdLock {
    state: Arc<VcsState>,
    cwd: String,
    guard: Option<OwnedMutexGuard<()>>,
}

impl Drop for CwdLock {
    fn drop(&mut self) {
        let mut inner = self.state.inner();
        self.guard = None;
        // Only the map holds it now: nobody is waiting.
        if inner
            .locks
            .get(&self.cwd)
            .is_some_and(|lock| Arc::strong_count(lock) == 1)
        {
            inner.locks.remove(&self.cwd);
        }
    }
}

/// A subscriber's hold on a HEAD watch.
pub(crate) struct WatchLease {
    state: Arc<VcsState>,
    cwd: String,
    ready: watch::Receiver<bool>,
}

impl WatchLease {
    /// Subscribers wait for the watch, so a checkout after their read still arrives.
    pub(crate) async fn ready(&mut self) {
        let _ = self.ready.wait_for(|ready| *ready).await;
    }
}

impl Drop for WatchLease {
    fn drop(&mut self) {
        self.state.release_watch(&self.cwd);
    }
}

/// Marks a watch ready when it is, or when it ends without starting.
struct Ready(watch::Sender<bool>);

impl Drop for Ready {
    fn drop(&mut self) {
        self.0.send_replace(true);
    }
}

/// `watchHead`: refreshes the branch when HEAD or the index beside it changes,
/// then detailed status behind it.
async fn watch_head(state: Arc<VcsState>, cwd: String, ready: Ready) {
    let Some(git) = state.git.get().cloned().flatten() else {
        return;
    };
    let Some(head) = head_path(&git, &cwd).await else {
        return;
    };
    // Git replaces HEAD by renaming HEAD.lock, which a watch on the file itself would lose.
    let Some(directory) = Path::new(&head).parent().map(Path::to_path_buf) else {
        return;
    };
    let (events, mut received) = mpsc::unbounded_channel();
    let Ok(mut watcher) = notify::recommended_watcher(move |event| {
        let _ = events.send(event);
    }) else {
        return;
    };
    if watcher
        .watch(&directory, RecursiveMode::NonRecursive)
        .is_err()
    {
        return;
    }
    let mut watcher = Some(watcher);
    drop(ready);
    // Detailed status waits behind its own reads; the branch keeps up on the stage here.
    let reconcile = Arc::new(tokio::sync::Notify::new());
    let _reconciler = Aborted(tokio::spawn(reconcile_on_notice(
        state.clone(),
        cwd.clone(),
        reconcile.clone(),
    )));
    // A rebase moves HEAD many times; refresh once for whatever arrived during a refresh.
    let mut pending = false;
    loop {
        if !pending {
            if watcher.is_none() {
                return;
            }
            let Some(event) = received.recv().await else {
                return;
            };
            note(&state, &cwd, event, &directory, &mut pending, &mut watcher);
            // Node takes what one OS notification delivered as one chunk, and its
            // sliding buffer keeps only the last: a burst is one refresh there too.
            while watcher.is_some()
                && let Ok(event) = received.try_recv()
            {
                note(&state, &cwd, event, &directory, &mut pending, &mut watcher);
            }
            continue;
        }
        pending = false;
        let refresh = publish_checked_out_ref(&state, &cwd);
        tokio::pin!(refresh);
        loop {
            tokio::select! {
                () = &mut refresh => break,
                Some(event) = received.recv(), if watcher.is_some() => {
                    note(&state, &cwd, event, &directory, &mut pending, &mut watcher);
                }
            }
        }
        reconcile.notify_one();
    }
}

/// Aborts a task when its owner goes, as a watch that stops does.
struct Aborted(tokio::task::JoinHandle<()>);

impl Drop for Aborted {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The second stage of `watchHead`: one reconcile for whatever the first stage finished meanwhile.
async fn reconcile_on_notice(state: Arc<VcsState>, cwd: String, notice: Arc<tokio::sync::Notify>) {
    loop {
        notice.notified().await;
        let mut delay = RETRY_FIRST_DELAY;
        while crate::vcs_status::owner::reconcile_checked_out_ref(&state, &cwd)
            .await
            .is_err()
        {
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(RETRY_MAX_DELAY);
        }
    }
}

/// Reads one watch event. On Windows a watch outlives its deleted directory and
/// reports it ~150k times a second, so a removal that took the directory stops
/// the watch, after one last read that sees the checkout gone.
fn note(
    state: &VcsState,
    cwd: &str,
    event: notify::Result<notify::Event>,
    directory: &Path,
    pending: &mut bool,
    watcher: &mut Option<notify::RecommendedWatcher>,
) {
    let moved = match event {
        Err(_) => {
            *watcher = None;
            !directory.exists()
        }
        Ok(event) if matches!(event.kind, EventKind::Remove(_)) && !directory.exists() => {
            *watcher = None;
            true
        }
        // A terminal commit moves the branch ref but not HEAD; it always rewrites the index beside it.
        Ok(event) => event.paths.iter().any(|path| {
            matches!(
                path.file_name().and_then(|name| name.to_str()),
                Some("HEAD" | "index")
            )
        }),
    };
    if moved {
        // On arrival: the cache keeps the old branch until the reads behind land.
        state.head_moved(cwd);
        *pending = true;
    }
}

/// `publishCheckedOutRef`, retried as `CHECKOUT_REFRESH_RETRY`.
async fn publish_checked_out_ref(state: &Arc<VcsState>, cwd: &str) {
    let mut delay = RETRY_FIRST_DELAY;
    loop {
        let published = if state.owner.has_detailed_subscribers(cwd) {
            state
                .read_head_branch(cwd)
                .await
                .map(|(observation, branch)| state.publish(cwd, branch, observation))
        } else {
            state.refresh_core(cwd).await.map(drop)
        };
        if published.is_ok() {
            return;
        }
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(RETRY_MAX_DELAY);
    }
}

/// `normalizeCwd`: the real path, or the path as given when it has none.
pub async fn normalize_cwd(cwd: String) -> String {
    let given = cwd.clone();
    tokio::task::spawn_blocking(move || ortres_fs::read_file::node_realpath(&cwd).unwrap_or(cwd))
        .await
        .unwrap_or(given)
}

/// Node runs git as `git -C <cwd>` from its own working directory, so a missing
/// cwd is git's failure rather than a failed spawn.
async fn git_in(
    git: &str,
    cwd: &str,
    args: &[&str],
    env: &[(&str, &str)],
    max_output: usize,
) -> Option<git::GitOutput> {
    let here = std::env::current_dir().ok()?;
    let mut full = vec!["-C", cwd];
    full.extend_from_slice(args);
    git::capture(git, &full, here.to_str()?, env, GIT_TIMEOUT, max_output).await
}

/// `detectRepository` through `probeWorkTree`: whether `cwd` is in a work tree,
/// with Node's detection cache.
pub(crate) async fn is_repository(
    state: &VcsState,
    git: &str,
    cwd: &str,
) -> Result<bool, Unanswered> {
    if has_project_vcs_config(cwd) {
        return Err(Unanswered);
    }
    if state.status_caches.is_detected(cwd) {
        return Ok(true);
    }
    if alone() {
        let Some(layout) = detect_alone(cwd).await.ok_or(Unanswered)? else {
            return Ok(false);
        };
        let (root, common_dir) = (&layout.toplevel, &layout.common_dir_output);
        state
            .status_caches
            .remember_detection(cwd, root, common_dir);
        return Ok(true);
    }
    let output = git_in(
        git,
        cwd,
        &[
            "rev-parse",
            "--is-inside-work-tree",
            "--show-toplevel",
            "--git-common-dir",
        ],
        &[("LC_ALL", "C")],
        PROBE_MAX_OUTPUT,
    )
    .await
    .ok_or(Unanswered)?;
    if output.success {
        let stdout = output.stdout.strip_suffix('\n').unwrap_or(&output.stdout);
        let lines: Vec<&str> = stdout.split('\n').collect();
        if lines.first().map(|line| line.trim()) != Some("true") {
            return Ok(false);
        }
        // A newline inside a path breaks the line framing; Node then asks again per path.
        return match lines.as_slice() {
            [_, root, common_dir] => {
                state
                    .status_caches
                    .remember_detection(cwd, root, common_dir);
                Ok(true)
            }
            _ => Err(Unanswered),
        };
    }
    let names_no_repository = output.stderr.split('\n').any(|line| {
        line.starts_with("fatal: not a git repository")
            || line.starts_with("fatal: cannot use bare repository")
    });
    if output.stdout.starts_with("false") || names_no_repository || !Path::new(cwd).exists() {
        return Ok(false);
    }
    Err(Unanswered)
}

/// `currentBranch`, and `isRepo` as `readHeadBranch` derives it.
pub(crate) async fn current_branch(
    state: &VcsState,
    git: &str,
    cwd: &str,
) -> Result<Branch, Unanswered> {
    if !is_repository(state, git, cwd).await? {
        return Ok(Branch {
            ref_name: None,
            is_repo: false,
        });
    }
    let output = git_in(
        git,
        cwd,
        &["symbolic-ref", "--quiet", "HEAD"],
        &[],
        MAX_OUTPUT,
    )
    .await
    .ok_or(Unanswered)?;
    let ref_name = match output.code {
        Some(0) => {
            let name = output
                .stdout
                .trim_matches(|c: char| matches!(c, ' ' | '\t' | '\n' | '\u{b}' | '\u{c}' | '\r'));
            let name = name.strip_prefix("refs/heads/").unwrap_or(name);
            (!name.is_empty()).then(|| name.to_string())
        }
        // A detached HEAD.
        Some(1) => None,
        _ => return Err(Unanswered),
    };
    Ok(Branch {
        ref_name,
        is_repo: true,
    })
}

/// `headPath`: the HEAD file, which a linked worktree keeps under the common dir.
async fn head_path(git: &str, cwd: &str) -> Option<PathBuf> {
    // Clients keep watching threads whose worktree was removed; spawning there fails noisily.
    if !Path::new(cwd).exists() {
        return None;
    }
    let output = git_in(
        git,
        cwd,
        &["rev-parse", "--path-format=absolute", "--git-path", "HEAD"],
        &[],
        MAX_OUTPUT,
    )
    .await?;
    let path = output.stdout.trim();
    (output.success && !path.is_empty()).then(|| PathBuf::from(path))
}

/// `streamBranchStatus`: the branch now, then each time it moves. Fails only
/// before its first value, when Node has to answer.
pub fn stream_branch_status(state: Arc<VcsState>, cwd: String) -> ChunkStream {
    stream::once(async move {
        let cwd = normalize_cwd(cwd).await;
        let mut changes = state.changed.subscribe();
        // Watch before reading so a checkout in between still publishes.
        let mut lease = state.retain_watch(&cwd);
        lease.ready().await;
        let Ok((branch, revision)) = state.refresh_core(&cwd).await else {
            let failure = unread(CURRENT_BRANCH, &cwd, crate::methods::hand_back()).await;
            return stream::once(future::ready(Err(failure))).boxed();
        };
        changes.borrow_and_update();
        let first = Ok(vec![branch.to_json()]);
        let later = stream::unfold(
            (state, cwd, changes, lease, branch, revision),
            |(state, cwd, mut changes, lease, mut last, mut seen)| async move {
                loop {
                    changes.changed().await.ok()?;
                    let Some((branch, revision)) = state.current(&cwd) else {
                        continue;
                    };
                    if revision <= seen {
                        continue;
                    }
                    seen = revision;
                    if branch == last {
                        continue;
                    }
                    last = branch.clone();
                    let chunk = Ok(vec![branch.to_json()]);
                    return Some((chunk, (state, cwd, changes, lease, last, seen)));
                }
            },
        );
        stream::once(future::ready(first)).chain(later).boxed()
    })
    .flatten()
    .boxed()
}

/// `refreshBranchStatus`.
pub async fn refresh_branch(state: Arc<VcsState>, cwd: String) -> Result<Branch, Failure> {
    let cwd = normalize_cwd(cwd).await;
    if !state.owner.has_detailed_subscribers(&cwd) {
        return match state.refresh_core(&cwd).await {
            Ok((branch, _)) => Ok(branch),
            Err(Unanswered) => Err(unread(CURRENT_BRANCH, &cwd, crate::methods::hand_back()).await),
        };
    }
    let (observation, branch) = match state.read_head_branch(&cwd).await {
        Ok(read) => read,
        Err(Unanswered) => {
            return Err(unread(CURRENT_BRANCH, &cwd, crate::methods::hand_back()).await);
        }
    };
    state.publish(&cwd, branch.clone(), observation);
    tokio::spawn(async move {
        if state.refresh_core(&cwd).await.is_err() {
            eprintln!("ortresd: VCS branch refresh failed");
        }
    });
    Ok(branch)
}

/// `streamBranchChanges`: `{ cwd, refName }` for every published branch move
/// from now on. One that falls behind gets each checkout's latest move.
pub fn stream_branch_changes(state: Arc<VcsState>) -> ChunkStream {
    let mut changes = state.changed.subscribe();
    let seen = *changes.borrow_and_update();
    stream::unfold(
        (state, changes, seen),
        |(state, mut changes, mut seen)| async move {
            loop {
                changes.changed().await.ok()?;
                let moved = state.changes_since(seen);
                let Some((latest, _, _)) = moved.last() else {
                    continue;
                };
                seen = *latest;
                let values = moved
                    .into_iter()
                    .map(|(_, cwd, ref_name)| json!({ "cwd": cwd, "refName": ref_name }))
                    .collect();
                return Some((Ok(values), (state, changes, seen)));
            }
        },
    )
    .boxed()
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use std::process::Command;

    fn branch(ref_name: Option<&str>, is_repo: bool) -> Branch {
        Branch {
            ref_name: ref_name.map(str::to_string),
            is_repo,
        }
    }

    fn state() -> Arc<VcsState> {
        let state = Arc::new(VcsState::default());
        state.set_git(Some("git".into()));
        state
    }

    fn run_git(cwd: &Path, args: &[&str]) -> Result<(), String> {
        let status = Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(cwd)
            .output()
            .map_err(|e| e.to_string())?;
        if status.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&status.stderr).into_owned())
        }
    }

    fn repository() -> Result<(tempfile::TempDir, String), String> {
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        let root = dir.path();
        run_git(root, &["init", "-q", "-b", "main"])?;
        run_git(root, &["commit", "-q", "--allow-empty", "-m", "one"])?;
        let real = ortres_fs::read_file::node_realpath(&root.to_string_lossy())
            .map_err(|e| e.to_string())?;
        Ok((dir, real))
    }

    async fn next_value(stream: &mut ChunkStream) -> Result<Vec<Value>, String> {
        tokio::time::timeout(Duration::from_secs(20), stream.next())
            .await
            .map_err(|_| "timed out".to_string())?
            .ok_or_else(|| "ended".to_string())?
            .map_err(|failure| format!("{failure:?}"))
    }

    /// Reads values until one equals `expected`; watch timing may repeat or skip none of them.
    async fn until(stream: &mut ChunkStream, expected: Value) -> Result<(), String> {
        loop {
            let values = next_value(stream).await?;
            if values.last() == Some(&expected) {
                return Ok(());
            }
        }
    }

    #[test]
    fn publishes_a_revision_only_when_the_branch_moves() {
        let state = VcsState::default();
        state.publish("/a", branch(Some("main"), true), 2);
        state.publish("/a", branch(Some("main"), true), 3);
        assert_eq!(state.current("/a"), Some((branch(Some("main"), true), 1)));
        // An older read cannot replace what a newer one saw.
        state.publish("/a", branch(Some("old"), true), 1);
        assert_eq!(state.current("/a"), Some((branch(Some("main"), true), 1)));
        state.publish("/b", branch(None, false), 4);
        state.publish("/a", branch(None, true), 5);
        assert_eq!(
            state.changes_since(0),
            vec![(2, "/b".to_string(), None), (3, "/a".to_string(), None),]
        );
        assert_eq!(*state.changed.borrow(), 3);
    }

    #[tokio::test]
    async fn streams_checkouts_detaches_and_removal() -> Result<(), String> {
        let state = state();
        let (dir, cwd) = repository()?;
        let mut changes = stream_branch_changes(state.clone());
        let mut branches = stream_branch_status(state.clone(), cwd.clone());
        assert_eq!(
            next_value(&mut branches).await?,
            vec![branch(Some("main"), true).to_json()]
        );
        assert_eq!(state.watching(&cwd), Some(1));
        assert_eq!(
            next_value(&mut changes).await?,
            vec![json!({ "cwd": cwd, "refName": "main" })]
        );

        run_git(dir.path(), &["checkout", "-q", "-b", "feature"])?;
        until(&mut branches, branch(Some("feature"), true).to_json()).await?;
        let moved = next_value(&mut changes).await?;
        assert_eq!(
            moved.last(),
            Some(&json!({ "cwd": cwd, "refName": "feature" }))
        );

        run_git(dir.path(), &["checkout", "-q", "--detach"])?;
        until(&mut branches, branch(None, true).to_json()).await?;

        let removed = dir.path().to_path_buf();
        drop(dir);
        assert!(!removed.exists());
        until(&mut branches, branch(None, false).to_json()).await?;

        drop(branches);
        assert_eq!(state.watching(&cwd), None);
        Ok(())
    }

    #[tokio::test]
    async fn a_linked_worktree_watches_its_own_head() -> Result<(), String> {
        let state = state();
        let (dir, _) = repository()?;
        let linked = dir.path().join("linked");
        run_git(
            dir.path(),
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "side",
                &linked.to_string_lossy(),
            ],
        )?;
        let cwd = ortres_fs::read_file::node_realpath(&linked.to_string_lossy())
            .map_err(|e| e.to_string())?;
        let mut branches = stream_branch_status(state.clone(), cwd);
        assert_eq!(
            next_value(&mut branches).await?,
            vec![branch(Some("side"), true).to_json()]
        );
        run_git(&linked, &["checkout", "-q", "-b", "side-two"])?;
        until(&mut branches, branch(Some("side-two"), true).to_json()).await
    }

    #[tokio::test]
    async fn subscribers_share_one_watch() -> Result<(), String> {
        let state = state();
        let (_dir, cwd) = repository()?;
        let mut first = stream_branch_status(state.clone(), cwd.clone());
        let mut second = stream_branch_status(state.clone(), cwd.clone());
        next_value(&mut first).await?;
        next_value(&mut second).await?;
        assert_eq!(state.watching(&cwd), Some(2));
        drop(first);
        assert_eq!(state.watching(&cwd), Some(1));
        drop(second);
        assert_eq!(state.watching(&cwd), None);
        Ok(())
    }

    #[tokio::test]
    async fn a_folder_outside_any_repository() -> Result<(), String> {
        let state = state();
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        let cwd = dir.path().to_string_lossy().into_owned();
        assert_eq!(
            refresh_branch(state.clone(), cwd.clone()).await,
            Ok(branch(None, false))
        );
        let missing = dir.path().join("missing").to_string_lossy().into_owned();
        assert_eq!(
            refresh_branch(state.clone(), missing).await,
            Ok(branch(None, false))
        );
        Ok(())
    }

    #[tokio::test]
    async fn hands_back_without_git_or_with_a_project_vcs_config() -> Result<(), String> {
        let without_git = Arc::new(VcsState::default());
        without_git.set_git(None);
        let (dir, cwd) = repository()?;
        assert!(
            refresh_branch(without_git.clone(), cwd.clone())
                .await
                .is_err()
        );
        let mut stream = stream_branch_status(without_git, cwd.clone());
        assert_eq!(stream.next().await, Some(Err(crate::methods::hand_back())));
        assert!(stream.next().await.is_none());

        std::fs::create_dir(dir.path().join(".t3code")).map_err(|e| e.to_string())?;
        std::fs::write(dir.path().join(".t3code").join("vcs.json"), "{}")
            .map_err(|e| e.to_string())?;
        assert!(refresh_branch(state(), cwd).await.is_err());
        Ok(())
    }
}

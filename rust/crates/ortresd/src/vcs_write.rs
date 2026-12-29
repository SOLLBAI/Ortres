//! `vcs.createRef` without `switchRef`, `vcs.init`, `vcs.createWorktree`,
//! `vcs.removeWorktree` and `vcs.pull`, answered here while Node keeps running beside
//! ortresd (`[WS_METHODS.vcsCreateRef]`, `[WS_METHODS.vcsInit]`,
//! `[WS_METHODS.vcsCreateWorktree]`, `[WS_METHODS.vcsRemoveWorktree]` and
//! `[WS_METHODS.vcsPull]` in apps/server/src/ws.ts).
//!
//! The worktree methods first ask Node whether a task folder takes the request
//! (`vcsCreateWorktreePlan` / `vcsRemoveWorktreePlan`, which write nothing): task
//! folders are made and removed only by Node, so those requests are handed back.
//! For a plain worktree Node also answers the settings `GitManager.createWorktree`
//! reads (worktree folder, submodules, fast checkout).
//!
//! A request handed back after git wrote would run the write twice, so everything
//! that sends one to Node is decided before the first write: the payload (only
//! what `VcsCreateRefInput` / `VcsInitInput` keep as is) and the lease below. After the lease is held, only an executor that ran nothing
//! (`GitFailure::HandBack`) hands back, and for `git init`, which rewrites nothing
//! when run again, one that did not start.
//!
//! # Locks
//!
//! Node serializes its git writes with locks that live in its process. Rather than
//! keep a second set here, ortresd takes Node's: before its first write it asks Node
//! for a write lease (`vcsWriteLease`, apps/server/src/ortresd/OrtresdWriteLeases.ts)
//! and holds it until after its last. For `createRef` the lease is the repository's
//! shared-config lock, which Node's own `git branch` takes (`writesSharedConfig`), so
//! a Rust `createRef` and any Node `.git/config` write on the same repository wait for
//! each other as two Node writes do. `vcs.init` takes no lock in Node, so its lease
//! holds none. The worktree methods hold a `repository` lease (no lock; given only
//! for a repository, like `ensureGitCommand`) for the whole write, and `createWorktree`
//! leases the shared-config lock again around each of its config writes, where Node
//! takes it (`git_worktree_run::ConfigLock`). `vcs.pull` holds a `repository` lease too,
//! and, once it has read `branch.<b>.remote`, a `pull` lease that claims that remote's
//! background status fetch in Node (or waits for a running one) until the pull is done;
//! its give-back says whether the pull fetched everything, so Node skips or still runs the
//! claimed fetch exactly as its own `pullCurrentBranch` would. A lease Node cannot give (Node not
//! connected, `cwd` not a repository, 30 s of waiting) before the first write hands
//! the request back before anything ran.
//!
//! The lease is renewed every `RENEW_EVERY` while held; Node lets a lease lapse after
//! 20 s without one, so an ortresd that dies mid-write cannot block Node for good.
//!
//! # Caches and status
//!
//! Giving the lease back makes Node drop its caches of the repository's refs
//! (`invalidateRefs`: the `listRefs` snapshot, `repositoryPaths`, the default branch
//! and primary remote), as `withListRefsInvalidation` does after Node's own writes.
//! The same entries are dropped from ortresd's status caches. Then the status refresh
//! `ws.ts` forks after either write (`refreshGitStatus`) runs here, since ortresd owns
//! git status while it runs Node.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use ortres_protocol::{CauseReason, Failure};
use serde_json::{Value, json};

use crate::git_execute::GitFailure;
use crate::git_pull_run::StatusFetchClaim;
use crate::git_worktree_run::{ConfigLock, CreateWorktreeInput, CreateWorktreeOptions};
use crate::list_refs::trim_ascii;
use crate::methods::{HandBack, hand_back_because, is_untrimmed};
use crate::node_calls::{NodeCallError, NodeCalls};
use crate::owned_tables::OwnedTables;
use crate::vcs_branch::VcsState;
use crate::vcs_driver_registry::{VcsError, check_requested_kind, init_repository};
use crate::vcs_pull::{read_cwd, without_lease};
use crate::workspace::task_folders::ProjectFolderWorktree;
use crate::workspace::task_folders::live::LiveTaskFolders;
use crate::workspace::task_folders::rpc::{RemoveWorktree, project_commands_for_session};

pub const WRITE_LEASE: &str = "vcsWriteLease";
pub const WRITE_LEASE_RENEW: &str = "vcsWriteLeaseRenew";
pub const WRITE_RELEASE: &str = "vcsWriteRelease";
/// Whether a task folder takes the request, and the settings for a worktree it does not
/// (apps/server/src/ortresd/OrtresdWorktreePlans.ts).
pub const CREATE_WORKTREE_PLAN: &str = "vcsCreateWorktreePlan";
pub const REMOVE_WORKTREE_PLAN: &str = "vcsRemoveWorktreePlan";
/// `GitManager.shareBranchBase` (apps/server/src/ortresd/OrtresdWorktreePlans.ts), run after a
/// worktree with `newRefName` and `baseRefName`: hands the recorded base to the host's tools.
pub const SHARE_BRANCH_BASE: &str = "vcsShareBranchBase";
/// `assertCheckoutIdle`, answered by Node (apps/server/src/ortresd/OrtresdCheckoutGuard.ts):
/// `true` when no thread works in the checkout. Anything else hands the switch back.
pub const CHECKOUT_IDLE: &str = "vcsCheckoutIdle";
/// `clearCacheDirectories` on the repository root, for `createRef`'s `clearCaches`.
pub const CLEAR_CACHES: &str = "vcsClearCaches";
/// Past Node's own 30 s wait for the lock (`ACQUIRE_TIMEOUT`), so Node answers first.
const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(35);
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
/// Inside Node's 40 s `HANDLER_TIMEOUT`; removing a large `target` can take a while.
const CLEAR_CACHES_TIMEOUT: Duration = Duration::from_secs(38);
/// Well inside Node's 20 s `LEASE_TTL`.
const RENEW_EVERY: Duration = Duration::from_secs(5);
/// Work under a lease stops this long after its last renewal was sent, well inside `LEASE_TTL`.
pub(crate) const HELD_FOR: Duration = Duration::from_secs(12);

/// A trimmed, non-empty `TrimmedNonEmptyString`; anything else goes to Node.
fn is_cwd(payload: &Value) -> bool {
    payload
        .get("cwd")
        .and_then(Value::as_str)
        .is_some_and(|cwd| !cwd.is_empty() && is_untrimmed(cwd))
}

/// A `GitRefName` its decode keeps as is: non-empty, no ASCII edge whitespace.
fn is_ref_name(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|name| !name.is_empty() && trim_ascii(name) == name)
}

/// `VcsCreateRefInput`, with or without a switch.
pub fn is_local_create_ref(payload: &Value) -> bool {
    is_cwd(payload)
        && payload.get("refName").is_some_and(is_ref_name)
        && payload.get("startPoint").is_none_or(is_ref_name)
        && payload.get("switchRef").is_none_or(Value::is_boolean)
        && payload.get("clearCaches").is_none_or(Value::is_boolean)
}

/// `VcsSwitchRefInput`.
pub fn is_local_switch_ref(payload: &Value) -> bool {
    is_cwd(payload) && payload.get("refName").is_some_and(is_ref_name)
}

/// `VcsInitInput`.
pub fn is_local_init(payload: &Value) -> bool {
    is_cwd(payload)
        && payload
            .get("kind")
            .is_none_or(|kind| matches!(kind.as_str(), Some("git" | "jj" | "unknown")))
}

/// `vcs.createWorktree`'s payload, `VcsCreateWorktreeInput` with `path: null`.
pub fn is_local_create_worktree(payload: &Value) -> bool {
    is_cwd(payload)
        && payload.get("refName").is_some_and(is_ref_name)
        && payload.get("newRefName").is_none_or(is_ref_name)
        && payload.get("baseRefName").is_none_or(is_ref_name)
        && payload.get("path") == Some(&Value::Null)
}

/// `VcsPullInput`: a `cwd` its decode keeps as is.
pub fn is_local_pull(payload: &Value) -> bool {
    read_cwd(payload).is_some()
}

/// `VcsRemoveWorktreeInput`.
pub fn is_local_remove_worktree(payload: &Value) -> bool {
    is_cwd(payload)
        && payload
            .get("path")
            .and_then(Value::as_str)
            .is_some_and(|path| !path.is_empty() && is_untrimmed(path))
        && payload.get("force").is_none_or(Value::is_boolean)
}

/// Which of Node's locks a lease holds (`WriteLock` in OrtresdWriteLeases.ts).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WriteLock<'a> {
    None,
    /// No lock, but given only for a repository Node would run the write in.
    Repository,
    SharedConfig,
    /// The remote's background status fetch, claimed (or awaited, when it already runs)
    /// before a pull's own fetch: `claimStatusFetch` in `GitVcsDriverCore.ts`.
    StatusFetch {
        remote: &'a str,
    },
    /// The workspace lease on the real path of the repository root, which Node's `switchRef`
    /// and `createRef` with `switchRef` hold for the whole write (`withCheckoutLease`).
    Checkout,
    /// `LibraryWritePermit`: Node's marketplace and agent asset edits. No repository.
    Library,
    /// `AgentProfileService.withFolderLock`. No repository.
    AgentProfiles,
    /// `Keybindings.withExternalWrite`. No repository.
    Keybindings,
    /// `ServerSettingsService.withExternalWrite`. No repository.
    Settings,
    /// `withWorkspaceLease` on `cwd` itself, which Node holds to restore or remove a worktree.
    /// No repository.
    Workspace,
}

impl WriteLock<'_> {
    fn payload(self, id: &str, cwd: &str) -> Value {
        let tag = match self {
            WriteLock::None => "none",
            WriteLock::Repository => "repository",
            WriteLock::SharedConfig => "config",
            WriteLock::StatusFetch { .. } => "pull",
            WriteLock::Checkout => "checkout",
            WriteLock::Library => "library",
            WriteLock::AgentProfiles => "agentProfiles",
            WriteLock::Keybindings => "keybindings",
            WriteLock::Settings => "settings",
            WriteLock::Workspace => "workspace",
        };
        let mut payload = json!({ "leaseId": id, "cwd": cwd, "lock": tag });
        if let WriteLock::StatusFetch { remote } = self {
            payload["remote"] = json!(remote);
        }
        payload
    }
}

/// When the last renewal Node confirmed was sent. By the wall clock, as Node's lease is, so time
/// spent asleep counts.
#[derive(Default)]
pub(crate) struct Held(Mutex<Option<SystemTime>>);

impl Held {
    pub(crate) fn set(&self, renewed_at: Option<SystemTime>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = renewed_at;
    }

    pub(crate) fn is_held(&self) -> bool {
        self.time_left().is_some()
    }

    fn time_left(&self) -> Option<Duration> {
        let renewed_at = *self.0.lock().unwrap_or_else(PoisonError::into_inner);
        HELD_FOR
            .checked_sub(renewed_at?.elapsed().ok()?)
            .filter(|left| !left.is_zero())
    }

    /// Resolves once [`Self::is_held`] is false.
    pub(crate) async fn lapsed(&self) {
        while let Some(left) = self.time_left() {
            tokio::time::sleep(left).await;
        }
    }
}

/// How the refusal of a lease ends that waited for its lock in vain.
pub const LOCK_TIMED_OUT: &str = "timed out waiting for the lock";

/// Why a [`WriteLease`] was not given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotGiven {
    /// Somebody else had the lock for as long as this waited. Told only without Node.
    Busy,
    Refused,
}

impl NotGiven {
    fn of(node: &NodeCalls, error: &NodeCallError) -> Self {
        let is_timeout = |reason: &CauseReason| match reason {
            CauseReason::Die(Value::String(message)) => message.ends_with(LOCK_TIMED_OUT),
            _ => false,
        };
        let timed_out = match error {
            NodeCallError::TimedOut => true,
            NodeCallError::Failed(reasons) => reasons.iter().any(is_timeout),
            _ => false,
        };
        if timed_out && node.answers_here() {
            Self::Busy
        } else {
            Self::Refused
        }
    }
}

/// Node's write lease, held from `acquire` until `release` (or drop).
pub struct WriteLease {
    node: Arc<NodeCalls>,
    id: String,
    held: Arc<Held>,
    renewer: tokio::task::JoinHandle<()>,
    released: bool,
}

impl WriteLease {
    /// `None` when Node did not give it; nothing is held then.
    pub async fn acquire(node: &Arc<NodeCalls>, cwd: &str, lock: WriteLock<'_>) -> Option<Self> {
        Self::ask(node, cwd, lock).await.ok()
    }

    /// [`Self::acquire`], with why it was not given.
    pub async fn ask(
        node: &Arc<NodeCalls>,
        cwd: &str,
        lock: WriteLock<'_>,
    ) -> Result<Self, NotGiven> {
        let id = uuid::Uuid::new_v4().to_string();
        let payload = lock.payload(&id, cwd);
        let held = Arc::new(Held::default());
        let mut asked = Asked {
            node,
            id: &id,
            answered: false,
        };
        let answer = node.call(WRITE_LEASE, payload, ACQUIRE_TIMEOUT).await;
        let refusal = answer.err().map(|error| NotGiven::of(node, &error));
        let given = refusal.is_none();
        asked.answered = true;
        drop(asked);
        // The wait may have used up the lease's time, so work that goes on for long under these
        // counts from a renewal.
        let renewed = match lock {
            WriteLock::Library
            | WriteLock::AgentProfiles
            | WriteLock::Keybindings
            | WriteLock::Settings
                if given =>
            {
                renew_once(node, &id, &held).await == Ok(Value::Bool(true))
            }
            _ => {
                held.set(given.then(SystemTime::now));
                given
            }
        };
        if !renewed {
            // Cancels an acquisition still running in Node, or a lease it took late.
            give_back(node.clone(), id);
            return Err(refusal.unwrap_or(NotGiven::Refused));
        }
        let renewer = tokio::spawn(renew(node.clone(), id.clone(), held.clone()));
        Ok(Self {
            node: node.clone(),
            id,
            held,
            renewer,
            released: false,
        })
    }

    /// Renews at once; whether Node still had the lease.
    pub async fn renews(&self) -> bool {
        renew_once(&self.node, &self.id, &self.held).await == Ok(Value::Bool(true))
    }

    /// Whether Node confirmed a lease on one of its files, or one that was renewed with
    /// [`Self::renews`], recently enough to write.
    pub fn is_held(&self) -> bool {
        self.held.is_held()
    }

    /// `is_held`, for work that outlives a borrow. A released lease counts as held until it would
    /// have run out.
    pub fn still_held(&self) -> crate::shared_file_turn::StillHeld {
        let held = Arc::clone(&self.held);
        Arc::new(move || held.is_held())
    }

    /// `renews`, for work that outlives a borrow. A renewal Node does not answer leaves the lease
    /// until it would have run out.
    pub fn check(&self) -> crate::source_control::server_source_control_host::git::LeaseCheck {
        let (node, id) = (Arc::clone(&self.node), self.id.clone());
        let held = Arc::clone(&self.held);
        Arc::new(move || {
            let (node, id, held) = (Arc::clone(&node), id.clone(), Arc::clone(&held));
            Box::pin(async move {
                match renew_once(&node, &id, &held).await {
                    Ok(answer) => answer == Value::Bool(true),
                    Err(_) => held.is_held(),
                }
            })
        })
    }

    /// Node drops its ref caches, then the lock is released.
    pub async fn release(self) {
        let payload = json!({ "leaseId": self.id });
        self.send_release(payload).await;
    }

    /// `release` for a `StatusFetch` lease: how the pull ended, so Node settles the claimed
    /// fetch as `pullCurrentBranch` does (skipped only for `ok && !fetched_upstream_only`).
    /// A lease given back without this (dropped, or lapsed) lets the fetch run.
    pub async fn release_pull(self, ok: bool, fetched_upstream_only: bool) {
        let payload = json!({
            "leaseId": self.id,
            "ok": ok,
            "fetchedUpstreamOnly": fetched_upstream_only,
        });
        self.send_release(payload).await;
    }

    async fn send_release(mut self, payload: Value) {
        self.released = true;
        self.renewer.abort();
        if self
            .node
            .call(WRITE_RELEASE, payload, CALL_TIMEOUT)
            .await
            .is_err()
        {
            eprintln!("ortresd: Node did not take back a write lease; it lapses on its own");
        }
    }
}

/// A lease Node was asked for. Dropped before the answer, it gives back what Node may still take.
struct Asked<'a> {
    node: &'a Arc<NodeCalls>,
    id: &'a str,
    answered: bool,
}

impl Drop for Asked<'_> {
    fn drop(&mut self) {
        if !self.answered {
            give_back(self.node.clone(), self.id.to_owned());
        }
    }
}

impl Drop for WriteLease {
    /// A request dropped mid-write (its client interrupted it) still gives the lease back.
    fn drop(&mut self) {
        self.renewer.abort();
        if !self.released {
            give_back(self.node.clone(), std::mem::take(&mut self.id));
        }
    }
}

fn give_back(node: Arc<NodeCalls>, id: String) {
    if let Ok(runtime) = tokio::runtime::Handle::try_current() {
        runtime.spawn(async move {
            let _ = node
                .call(WRITE_RELEASE, json!({ "leaseId": id }), CALL_TIMEOUT)
                .await;
        });
    }
}

/// An unanswered renewal leaves `held` to run out.
async fn renew_once(node: &NodeCalls, id: &str, held: &Held) -> Result<Value, NodeCallError> {
    let sent_at = SystemTime::now();
    let answer = node
        .call(WRITE_LEASE_RENEW, json!({ "leaseId": id }), CALL_TIMEOUT)
        .await;
    if let Ok(answer) = &answer {
        held.set((*answer == Value::Bool(true)).then_some(sent_at));
    }
    answer
}

async fn renew(node: Arc<NodeCalls>, id: String, held: Arc<Held>) {
    loop {
        tokio::time::sleep(RENEW_EVERY).await;
        if renew_once(&node, &id, &held).await == Ok(Value::Bool(false)) {
            eprintln!("ortresd: a write outlived its lease");
            return;
        }
    }
}

/// What `ws.ts` forks after the write: `refreshGitStatus(cwd)`, errors logged.
pub(crate) fn refresh_status_after(vcs: &Arc<VcsState>, cwd: &str) {
    vcs.status_caches().forget_refs(cwd);
    let vcs = vcs.clone();
    let cwd = cwd.to_string();
    tokio::spawn(async move {
        if crate::vcs_status::owner::refresh_status(&vcs, cwd, false)
            .await
            .is_err()
        {
            eprintln!("ortresd: refreshing git status after a write failed");
        }
    });
}

/// What `ws.ts` forks after it removed the worktree at `path`: `refreshLocalStatus(path)`.
/// Subscribers of the removed checkout learn it is no longer a repository. No project-root refresh.
pub(crate) fn refresh_status_after_removal(vcs: &Arc<VcsState>, cwd: &str, path: &str) {
    vcs.status_caches().forget_refs(cwd);
    let vcs = vcs.clone();
    let path = path.to_string();
    tokio::spawn(async move {
        if crate::vcs_status::owner::refresh_local_status(&vcs, path)
            .await
            .is_err()
        {
            eprintln!("ortresd: refreshing git status after a worktree removal failed");
        }
    });
}

/// `GitManager.shareBranchBase`, which `GitManager.createWorktree` runs before it answers and which
/// never fails there. A Node that does not answer only costs the host's copy of the base.
pub(crate) async fn share_branch_base(node: &NodeCalls, cwd: &str, branch: &str) {
    let payload = json!({ "cwd": cwd, "branch": branch });
    let _ = node.call(SHARE_BRANCH_BASE, payload, CALL_TIMEOUT).await;
}

fn lease_refused() -> Failure {
    hand_back_because(HandBack::Lease)
}

fn not_given(why: NotGiven) -> Failure {
    match why {
        NotGiven::Busy => hand_back_because(HandBack::Busy),
        NotGiven::Refused => lease_refused(),
    }
}

fn unsupported() -> Failure {
    hand_back_because(HandBack::Unsupported)
}

fn gate() -> Failure {
    hand_back_because(HandBack::Gate)
}

pub(crate) fn failure(error: GitFailure) -> Failure {
    match error {
        GitFailure::Error(error) => Failure::Fail(error),
        GitFailure::HandBack => hand_back_because(HandBack::Unsupported),
    }
}

/// `vcs.createRef` without `switchRef`: `GitWorkflowService.createRef`, which is
/// `ensureGitCommand` (Node's lease resolves the repository the same way) and the
/// driver's `createRef` (`git branch` under the shared-config lock). With `switchRef`, see
/// `create_and_switch_ref`.
pub async fn create_ref(vcs: &Arc<VcsState>, git: &str, payload: &Value) -> Result<Value, Failure> {
    let cwd = payload["cwd"].as_str().ok_or_else(gate)?;
    let ref_name = payload["refName"].as_str().ok_or_else(gate)?;
    let start_point = payload.get("startPoint").and_then(Value::as_str);
    if payload.get("switchRef") == Some(&Value::Bool(true)) {
        let clear_caches = payload.get("clearCaches") == Some(&Value::Bool(true));
        return create_and_switch_ref(vcs, git, cwd, ref_name, start_point, clear_caches).await;
    }
    let lease = WriteLease::ask(vcs.node(), cwd, WriteLock::SharedConfig)
        .await
        .map_err(not_given)?;
    let result = crate::git_ref_run::create_ref(git, cwd, ref_name, start_point).await;
    lease.release().await;
    let value = result.map_err(failure)?;
    refresh_status_after(vcs, cwd);
    Ok(value)
}

/// `vcs.init`: `VcsProvisioningService.initRepository`, `git init` in `cwd`.
/// The cause of a Git that did not start or be read is a Node error, so Node answers it,
/// running `git init` again, which changes nothing a first failed run left.
pub async fn init(vcs: &Arc<VcsState>, payload: &Value) -> Result<Value, Failure> {
    let cwd = payload["cwd"].as_str().ok_or_else(gate)?;
    check_requested_kind(payload.get("kind").and_then(Value::as_str))
        .map_err(|error| Failure::Fail(error.encode()))?;
    let lease = WriteLease::acquire(vcs.node(), cwd, WriteLock::None)
        .await
        .ok_or_else(lease_refused)?;
    let result = init_repository(cwd).await;
    lease.release().await;
    result.map_err(|error| match error {
        VcsError::ProcessSpawn { .. } | VcsError::ProcessOutputRead { .. }
            if !vcs.node().answers_here() =>
        {
            unsupported()
        }
        error => Failure::Fail(error.encode()),
    })?;
    refresh_status_after(vcs, cwd);
    Ok(Value::Null)
}

/// Whether a lease that a write asked for on its way was refused as [`NotGiven::Busy`]: the
/// executors only know that there was none.
#[derive(Default)]
struct WasBusy(AtomicBool);

impl WasBusy {
    fn note(&self, asked: Result<WriteLease, NotGiven>) -> Option<WriteLease> {
        if matches!(asked, Err(NotGiven::Busy)) {
            self.0.store(true, Ordering::Relaxed);
        }
        asked.ok()
    }

    fn failure(&self, error: GitFailure) -> Failure {
        match error {
            GitFailure::HandBack if self.0.load(Ordering::Relaxed) => not_given(NotGiven::Busy),
            error => failure(error),
        }
    }
}

/// Node's shared-config lock for `createWorktree`'s config writes, one lease per write.
pub struct LeasedConfigLock<'a> {
    node: &'a Arc<NodeCalls>,
    cwd: &'a str,
    was_busy: WasBusy,
}

impl<'a> LeasedConfigLock<'a> {
    pub fn new(node: &'a Arc<NodeCalls>, cwd: &'a str) -> Self {
        Self {
            node,
            cwd,
            was_busy: WasBusy::default(),
        }
    }
}

impl ConfigLock for LeasedConfigLock<'_> {
    type Guard = WriteLease;
    async fn hold(&self) -> Option<WriteLease> {
        let asked = WriteLease::ask(self.node, self.cwd, WriteLock::SharedConfig).await;
        self.was_busy.note(asked)
    }
    async fn release(&self, guard: WriteLease) {
        guard.release().await;
    }
}

/// `CreateWorktreeOptions` as `GitManager.createWorktree` fills them, from Node's plan.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct WorktreePlan {
    pub(crate) worktrees_directory: String,
    pub(crate) default_worktrees_dir: String,
    pub(crate) home: String,
    pub(crate) submodules: Option<String>,
    pub(crate) fast_checkout: bool,
}

impl WorktreePlan {
    pub(crate) fn parse(plan: &Value) -> Option<Self> {
        let text = |key: &str| plan.get(key).and_then(Value::as_str).map(str::to_string);
        Some(Self {
            worktrees_directory: text("worktreesDirectory")?,
            default_worktrees_dir: text("defaultWorktreesDir")?,
            home: text("home")?,
            submodules: match plan.get("submodules")? {
                Value::Null => None,
                Value::String(mode) => Some(mode.clone()),
                _ => return None,
            },
            fast_checkout: plan.get("fastCheckout")?.as_bool()?,
        })
    }
}

/// `vcs.createWorktree`: `taskFolders.createForProjectFolder` when Node's plan says the request
/// makes a task folder ([`LiveTaskFolders`]), else `GitWorkflowService.createWorktree`: `ensureGitCommand`
/// (the lease resolves the repository the same way) and the driver's `createWorktree` with
/// the settings Node reads for it. The shared-config lock is leased around each config write,
/// as Node takes it.
pub async fn create_worktree(
    vcs: &Arc<VcsState>,
    git: &str,
    payload: &Value,
    tables: &Arc<OwnedTables>,
    scopes: &[String],
) -> Result<Value, Failure> {
    let cwd = payload["cwd"].as_str().ok_or_else(gate)?;
    let ref_name = payload["refName"].as_str().ok_or_else(gate)?;
    let node = vcs.node();
    let plan = node
        .call(CREATE_WORKTREE_PLAN, payload.clone(), ACQUIRE_TIMEOUT)
        .await
        .map_err(|_| hand_back_because(HandBack::NodeCall))?;
    // Null: a task folder is made for the request.
    if plan.is_null() {
        let input = ProjectFolderWorktree::read(payload).ok_or_else(gate)?;
        let task_folders = LiveTaskFolders::open(vcs, tables, git).await?;
        let commands = project_commands_for_session(scopes);
        // `None`: ortresd finds no task folder where Node does.
        return task_folders
            .create(&input, commands)
            .await?
            .ok_or_else(unsupported);
    }
    let plan = WorktreePlan::parse(&plan).ok_or_else(unsupported)?;
    let input = CreateWorktreeInput {
        cwd,
        ref_name,
        new_ref_name: payload.get("newRefName").and_then(Value::as_str),
        base_ref_name: payload.get("baseRefName").and_then(Value::as_str),
        path: None,
    };
    let options = CreateWorktreeOptions {
        worktrees_directory: &plan.worktrees_directory,
        default_worktrees_dir: &plan.default_worktrees_dir,
        home: &plan.home,
        submodules: plan.submodules.as_deref(),
        fast_checkout: plan.fast_checkout,
        on_checked_out: None,
        progress: None,
        attempt: None,
    };
    let lease = WriteLease::ask(node, cwd, WriteLock::Repository)
        .await
        .map_err(not_given)?;
    let config = LeasedConfigLock::new(node, cwd);
    let result =
        crate::git_worktree_run::create_worktree_locked(git, input, options, &config).await;
    if result.is_ok()
        && let (Some(branch), Some(_)) = (input.new_ref_name, input.base_ref_name)
    {
        share_branch_base(node, cwd, branch).await;
    }
    // Node drops the ref and worktree caches (`invalidateWorktreeCreationCaches`) on release.
    lease.release().await;
    let value = result.map_err(|error| config.was_busy.failure(error))?;
    refresh_status_after(vcs, cwd);
    Ok(value)
}

/// `vcs.removeWorktree`: `taskFolders.removeIfTaskFolder` when Node's plan says the path is a
/// task folder ([`LiveTaskFolders`]), else `GitWorkflowService.removeWorktree`. Node takes no lock for
/// it; the lease resolves the repository like `ensureGitCommand` and drops the ref caches
/// (`withListRefsInvalidation`) once git is done.
pub async fn remove_worktree(
    vcs: &Arc<VcsState>,
    git: &str,
    payload: &Value,
    tables: &Arc<OwnedTables>,
    scopes: &[String],
) -> Result<Value, Failure> {
    let cwd = payload["cwd"].as_str().ok_or_else(gate)?;
    let path = payload["path"].as_str().ok_or_else(gate)?;
    let force = payload.get("force") == Some(&Value::Bool(true));
    let node = vcs.node();
    let plan = node
        .call(
            REMOVE_WORKTREE_PLAN,
            json!({ "path": path }),
            ACQUIRE_TIMEOUT,
        )
        .await
        .map_err(|_| hand_back_because(HandBack::NodeCall))?;
    match plan.get("taskFolder") {
        Some(Value::Bool(false)) => {}
        Some(Value::Bool(true)) => {
            let input = RemoveWorktree::read(payload).ok_or_else(gate)?;
            let task_folders = LiveTaskFolders::open(vcs, tables, git).await?;
            let commands = project_commands_for_session(scopes);
            // `false`: ortresd finds no task folder where Node does.
            let removed = task_folders.remove(&input, commands).await?;
            return removed.then_some(Value::Null).ok_or_else(unsupported);
        }
        _ => return Err(unsupported()),
    }
    let lease = WriteLease::ask(node, cwd, WriteLock::Repository)
        .await
        .map_err(not_given)?;
    let result = crate::git_worktree_run::remove_worktree(git, cwd, path, force).await;
    lease.release().await;
    result.map_err(failure)?;
    refresh_status_after_removal(vcs, cwd, path);
    Ok(Value::Null)
}

/// `assertCheckoutIdle`, asked of Node before anything runs: only a clear `true` goes on.
/// A busy checkout, a guard not registered yet, or no Node hands the request back, and Node
/// answers it (with its own "still working in this checkout" error when busy). Without Node the
/// answer for a busy checkout is that error.
async fn checkout_is_idle(
    node: &Arc<NodeCalls>,
    operation: &str,
    cwd: &str,
) -> Result<(), Failure> {
    let payload = json!({ "operation": operation, "cwd": cwd });
    match node.call(CHECKOUT_IDLE, payload, ACQUIRE_TIMEOUT).await {
        Ok(Value::Bool(true)) => Ok(()),
        Ok(mut answer) if answer.get("error").is_some() => {
            Err(Failure::Fail(answer["error"].take()))
        }
        _ => Err(lease_refused()),
    }
}

/// The idle check, then the checkout lease for the whole switch, then the switch.
/// Fails with a hand-back or a busy checkout, nothing written.
async fn under_checkout_lease<T>(
    node: &Arc<NodeCalls>,
    operation: &str,
    cwd: &str,
    write: impl Future<Output = T>,
) -> Result<T, Failure> {
    checkout_is_idle(node, operation, cwd).await?;
    let lease = WriteLease::ask(node, cwd, WriteLock::Checkout).await;
    let lease = lease.map_err(not_given)?;
    let result = write.await;
    lease.release().await;
    Ok(result)
}

/// What `ws.ts` runs after a successful switch: `refreshAfterCheckout(cwd)`, which returns once
/// the local status is published. ortresd owns git status, so it runs here.
async fn refresh_after_checkout(vcs: &Arc<VcsState>, cwd: &str) {
    vcs.status_caches().forget_refs(cwd);
    if crate::vcs_status::owner::refresh_after_checkout(vcs, cwd.to_string())
        .await
        .is_err()
    {
        eprintln!("ortresd: refreshing git status after a checkout failed");
    }
}

/// `vcs.switchRef`: `assertCheckoutIdle` (asked of Node), then `GitWorkflowService.switchRef`:
/// `ensureGitCommand` and `withCheckoutLease` (one `checkout` lease, which resolves the
/// repository the same way), and the driver's `switchRef`, which leases the shared-config lock
/// around the writes Node takes it for. Then `refreshAfterCheckout`.
pub async fn switch_ref(vcs: &Arc<VcsState>, git: &str, payload: &Value) -> Result<Value, Failure> {
    let cwd = payload["cwd"].as_str().ok_or_else(gate)?;
    let ref_name = payload["refName"].as_str().ok_or_else(gate)?;
    let node = vcs.node();
    let config = LeasedConfigLock::new(node, cwd);
    let write = crate::git_switch_ref_run::switch_ref_locked(git, cwd, ref_name, &config, false);
    let result = under_checkout_lease(node, "GitWorkflowService.switchRef", cwd, write).await?;
    let value = result.map_err(|error| config.was_busy.failure(error))?;
    refresh_after_checkout(vcs, cwd).await;
    Ok(value)
}

/// `vcs.createRef` with `switchRef`: as `switch_ref`, with `git branch` first under the
/// shared-config lock, and `clearCaches` (asked of Node, errors ignored) inside the lease.
async fn create_and_switch_ref(
    vcs: &Arc<VcsState>,
    git: &str,
    cwd: &str,
    ref_name: &str,
    start_point: Option<&str>,
    clear_caches: bool,
) -> Result<Value, Failure> {
    let node = vcs.node();
    let config = LeasedConfigLock::new(node, cwd);
    let write = async {
        let result = crate::git_switch_ref_run::create_and_switch_ref_locked(
            git,
            cwd,
            ref_name,
            start_point,
            &config,
        )
        .await;
        if clear_caches && result.is_ok() {
            let _ = node
                .call(CLEAR_CACHES, json!({ "cwd": cwd }), CLEAR_CACHES_TIMEOUT)
                .await;
        }
        result
    };
    let result = under_checkout_lease(node, "GitWorkflowService.createRef", cwd, write).await?;
    let value = result.map_err(|error| config.was_busy.failure(error))?;
    refresh_after_checkout(vcs, cwd).await;
    Ok(value)
}

/// The remote's background status fetch, claimed through a `StatusFetch` lease for the
/// length of the pull and settled by its give-back.
struct LeasedStatusFetch<'a> {
    node: &'a Arc<NodeCalls>,
    cwd: &'a str,
    was_busy: WasBusy,
}

impl StatusFetchClaim for LeasedStatusFetch<'_> {
    type Guard = WriteLease;
    async fn claim(&self, remote: &str) -> Option<WriteLease> {
        let lock = WriteLock::StatusFetch { remote };
        let asked = WriteLease::ask(self.node, self.cwd, lock).await;
        self.was_busy.note(asked)
    }
    async fn settle(&self, guard: WriteLease, ok: bool, fetched_upstream_only: bool) {
        guard.release_pull(ok, fetched_upstream_only).await;
    }
}

/// `vcs.pull`: `GitWorkflowService.pullCurrentBranch`, which is `ensureGitCommand` (the
/// `repository` lease resolves the repository the same way, and its give-back drops the ref
/// caches as `withListRefsInvalidation` does) and the driver's `pullCurrentBranch`. Its
/// claim of the remote's status fetch is a second lease, taken once the remote is read and
/// before the pull; one Node refuses hands the request back with nothing written.
pub async fn pull(vcs: &Arc<VcsState>, git: &str, payload: &Value) -> Result<Value, Failure> {
    let cwd = read_cwd(payload).ok_or_else(gate)?;
    let node = vcs.node();
    let lease = match WriteLease::ask(node, cwd, WriteLock::Repository).await {
        Ok(lease) => lease,
        Err(why @ NotGiven::Busy) => return Err(not_given(why)),
        Err(NotGiven::Refused) => {
            return Err(without_lease(&crate::vcs_driver_registry::layer(), cwd).await);
        }
    };
    let claim = LeasedStatusFetch {
        node,
        cwd,
        was_busy: WasBusy::default(),
    };
    let result = crate::git_pull_run::pull_current_branch_claimed(git, cwd, &claim).await;
    lease.release().await;
    let value = result.map_err(|error| claim.was_busy.failure(error))?;
    refresh_status_after(vcs, cwd);
    Ok(value)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::methods::hand_back;
    use futures::StreamExt;
    use pretty_assertions::assert_eq;
    use std::path::Path;
    use std::process::Command;
    use std::sync::Mutex;

    /// The single worktree cases: tables nobody located, and a session without scopes.
    async fn create_worktree(
        vcs: &Arc<VcsState>,
        git: &str,
        payload: &Value,
    ) -> Result<Value, Failure> {
        super::create_worktree(vcs, git, payload, &Arc::default(), &[]).await
    }

    async fn remove_worktree(
        vcs: &Arc<VcsState>,
        git: &str,
        payload: &Value,
    ) -> Result<Value, Failure> {
        super::remove_worktree(vcs, git, payload, &Arc::default(), &[]).await
    }

    #[test]
    fn takes_only_payloads_node_would_keep_as_is() {
        let cwd = "/repo";
        assert!(is_local_create_ref(&json!({ "cwd": cwd, "refName": "a" })));
        assert!(is_local_create_ref(
            &json!({ "cwd": cwd, "refName": "a", "startPoint": "origin/main", "switchRef": false })
        ));
        assert!(is_local_create_ref(
            &json!({ "cwd": cwd, "refName": "a", "switchRef": true, "clearCaches": true })
        ));
        assert!(is_local_switch_ref(&json!({ "cwd": cwd, "refName": "a" })));
        assert!(!is_local_switch_ref(
            &json!({ "cwd": cwd, "refName": "a " })
        ));
        assert!(!is_local_switch_ref(&json!({ "cwd": cwd })));
        for payload in [
            json!({ "cwd": cwd, "refName": " a" }),
            json!({ "cwd": cwd, "refName": "" }),
            json!({ "cwd": cwd, "refName": "a", "startPoint": "b\t" }),
            json!({ "cwd": cwd, "refName": "a", "switchRef": "no" }),
            json!({ "cwd": cwd, "refName": "a", "clearCaches": 1 }),
            json!({ "cwd": " /repo", "refName": "a" }),
            json!({ "refName": "a" }),
        ] {
            assert!(!is_local_create_ref(&payload), "{payload}");
        }
        assert!(is_local_init(&json!({ "cwd": cwd })));
        assert!(is_local_init(&json!({ "cwd": cwd, "kind": "git" })));
        assert!(is_local_init(&json!({ "cwd": cwd, "kind": "jj" })));
        assert!(is_local_init(&json!({ "cwd": cwd, "kind": "unknown" })));
        assert!(!is_local_init(&json!({ "cwd": cwd, "kind": "svn" })));
        assert!(!is_local_init(&json!({ "cwd": "" })));
    }

    fn run_git(cwd: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args(args)
            .current_dir(cwd)
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?} failed");
    }

    fn git_output(cwd: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(cwd)
            .output()
            .expect("run git");
        String::from_utf8(output.stdout).expect("utf-8")
    }

    /// The repositories `rust/fixtures/golden/vcs.writes/node.ndjson` was recorded in.
    fn repositories() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        let r1 = dir.path().join("r1");
        std::fs::create_dir(&r1).expect("r1");
        run_git(&r1, &["init", "-q", "-b", "main"]);
        run_git(&r1, &["config", "user.name", "T"]);
        run_git(&r1, &["config", "user.email", "t@example.test"]);
        run_git(&r1, &["config", "commit.gpgsign", "false"]);
        std::fs::write(r1.join("a.txt"), "a\n").expect("a.txt");
        run_git(&r1, &["add", "."]);
        run_git(&r1, &["commit", "-q", "-m", "init"]);
        run_git(dir.path(), &["clone", "-q", "r1", "r2"]);
        let r3 = dir.path().join("r3");
        std::fs::create_dir(&r3).expect("r3");
        run_git(&r3, &["init", "-q", "-b", "main"]);
        std::fs::create_dir(dir.path().join("plain")).expect("plain");
        std::fs::create_dir(dir.path().join("fresh")).expect("fresh");
        std::fs::create_dir(dir.path().join("blocked")).expect("blocked");
        std::fs::write(dir.path().join("blocked/.git"), "no repository\n").expect(".git");
        dir
    }

    /// A stand-in for Node's write leases: one lock for every repository, given
    /// only for repositories, and a log of each request.
    struct FakeNode {
        log: Arc<Mutex<Vec<(String, Value)>>>,
        task: tokio::task::JoinHandle<()>,
    }

    fn fake_node(state: &Arc<VcsState>, held: Arc<tokio::sync::Mutex<()>>) -> FakeNode {
        fake_node_with(state, held, json!({}))
    }

    /// `plans` holds Node's answers to the worktree plans: `create` and `remove`; with
    /// `refusePull`, Node does not give `pull` leases; with `busy`, a thread works in the checkout.
    fn fake_node_with(
        state: &Arc<VcsState>,
        held: Arc<tokio::sync::Mutex<()>>,
        plans: Value,
    ) -> FakeNode {
        let mut requests = state.node().subscribe();
        let calls = state.node().clone();
        let log = Arc::new(Mutex::new(Vec::new()));
        let seen = log.clone();
        let task = tokio::spawn(async move {
            let mut guards = std::collections::HashMap::new();
            while let Some(Ok(batch)) = requests.next().await {
                for request in batch {
                    let tag = request["tag"].as_str().unwrap_or_default().to_string();
                    let id = request["id"].as_u64().unwrap_or_default();
                    let payload = request["payload"].clone();
                    seen.lock().unwrap().push((tag.clone(), payload.clone()));
                    let lease = payload["leaseId"].as_str().unwrap_or_default().to_string();
                    let exit = match tag.as_str() {
                        CREATE_WORKTREE_PLAN => ortres_protocol::Exit::Success(
                            plans.get("create").cloned().unwrap_or(Value::Null),
                        ),
                        REMOVE_WORKTREE_PLAN => ortres_protocol::Exit::Success(
                            plans
                                .get("remove")
                                .cloned()
                                .unwrap_or(json!({ "taskFolder": false })),
                        ),
                        WRITE_LEASE => {
                            let cwd = payload["cwd"].as_str().unwrap_or_default();
                            let refused = payload["lock"] == "pull" && plans["refusePull"] == true;
                            if refused
                                || payload["lock"] != "none"
                                    && !Path::new(cwd).join(".git").exists()
                            {
                                ortres_protocol::Exit::Failure(vec![
                                    ortres_protocol::CauseReason::Die(json!("not a repository")),
                                ])
                            } else {
                                if payload["lock"] == "config" {
                                    guards.insert(lease, held.clone().lock_owned().await);
                                }
                                ortres_protocol::Exit::Success(Value::Null)
                            }
                        }
                        CHECKOUT_IDLE => {
                            ortres_protocol::Exit::Success(Value::Bool(plans["busy"] != true))
                        }
                        WRITE_RELEASE => {
                            guards.remove(&lease);
                            ortres_protocol::Exit::Success(Value::Null)
                        }
                        _ => ortres_protocol::Exit::Success(Value::Bool(true)),
                    };
                    calls.answer(id, exit);
                }
            }
        });
        FakeNode { log, task }
    }

    fn state() -> Arc<VcsState> {
        let state = Arc::new(VcsState::default());
        state.set_git(Some("git".into()));
        state
    }

    /// Replays the cases Node answered and compares each answer.
    #[tokio::test]
    async fn answers_like_node_in_the_recorded_cases() {
        let dir = repositories();
        let repos = dir.path().to_string_lossy().into_owned();
        let sep = std::path::MAIN_SEPARATOR_STR;
        let place = |line: &str| {
            fn walk(value: &mut Value, prefix: &str) {
                match value {
                    Value::String(text) => *text = text.replace("<repos>/", prefix),
                    Value::Array(items) => items.iter_mut().for_each(|item| walk(item, prefix)),
                    Value::Object(fields) => {
                        fields.values_mut().for_each(|item| walk(item, prefix))
                    }
                    _ => {}
                }
            }
            let mut value: Value = serde_json::from_str(line).expect("case");
            walk(&mut value, &format!("{repos}{sep}"));
            value
        };
        let state = state();
        let node = fake_node(&state, Arc::new(tokio::sync::Mutex::new(())));
        let fixture = include_str!("../../../fixtures/golden/vcs.writes/node.ndjson");
        let mut compared = 0;
        for line in fixture.lines().filter(|line| !line.is_empty()) {
            let case = place(line);
            let name = case["name"].as_str().unwrap_or_default();
            let payload = &case["payload"];
            let answer = match case["method"].as_str() {
                Some("vcs.createRef") => create_ref(&state, "git", payload).await,
                Some("vcs.init") => init(&state, payload).await,
                Some("vcs.listRefs") => crate::list_refs::answer("git", payload)
                    .await
                    .and_then(Result::ok)
                    .ok_or_else(hand_back),
                other => panic!("unexpected method {other:?}"),
            };
            let expected = &case["exit"];
            match name {
                // Not a repository: Node's lease refuses, so Node answers.
                "createRef.notRepo" => {
                    assert_eq!(answer, Err(lease_refused()), "{name}");
                    continue;
                }
                // Git's own words, which name the folder and differ between its versions.
                "init.missing" | "init.blocked" => {
                    let Err(Failure::Fail(mut error)) = answer else {
                        panic!("{name}: expected a failure");
                    };
                    let mut expected = expected["err"]["reasons"][0]["error"].clone();
                    for error in [&mut error, &mut expected] {
                        let length = error["stderrLength"].take();
                        assert!(length.as_u64().is_some_and(|length| length > 0), "{name}");
                    }
                    assert_eq!(error, expected, "{name}");
                    compared += 1;
                    continue;
                }
                _ => {}
            }
            let actual = match answer {
                Ok(Value::Null) => json!({}),
                Ok(value) => json!({ "ok": value }),
                Err(Failure::Fail(error)) => json!({
                    "err": { "_id": "Cause", "reasons": [{ "_tag": "Fail", "error": error }] }
                }),
                Err(other) => panic!("{name}: {other:?}"),
            };
            assert_eq!(&actual, expected, "{name}");
            compared += 1;
        }
        assert_eq!(compared, 14);
        // `branch.autoSetupMerge` wrote the upstream inside the lease.
        assert_eq!(
            git_output(
                &dir.path().join("r2"),
                &["config", "--get", "branch.track.merge"]
            )
            .trim(),
            "refs/heads/main"
        );
        let log = node.log.lock().unwrap().clone();
        let leases = log.iter().filter(|(tag, _)| tag == WRITE_LEASE).count();
        let releases = log.iter().filter(|(tag, _)| tag == WRITE_RELEASE).count();
        // Every lease taken was given back: 8 `createRef` (one refused) and 4 `init`;
        // a kind no driver has asks for none.
        assert_eq!((leases, releases), (12, 12));
        node.task.abort();
    }

    #[tokio::test]
    async fn hands_back_before_any_write_without_node() {
        let dir = repositories();
        let r1 = dir.path().join("r1");
        let state = state();
        let payload = json!({ "cwd": r1.to_string_lossy(), "refName": "never" });
        assert_eq!(
            create_ref(&state, "git", &payload).await,
            Err(lease_refused())
        );
        assert_eq!(git_output(&r1, &["branch", "--list", "never"]), "");
        let fresh = dir.path().join("fresh");
        let payload = json!({ "cwd": fresh.to_string_lossy() });
        assert_eq!(init(&state, &payload).await, Err(lease_refused()));
        assert!(!fresh.join(".git").exists());
    }

    #[tokio::test]
    async fn waits_for_node_s_lock_and_writes_only_once_it_is_held() {
        let dir = repositories();
        let r1 = dir.path().join("r1");
        let state = state();
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        let node = fake_node(&state, lock.clone());
        // Node is in a `.git/config` write of its own.
        let node_write = lock.clone().lock_owned().await;
        let payload = json!({ "cwd": r1.to_string_lossy(), "refName": "waited" });
        let write = tokio::spawn({
            let state = state.clone();
            async move { create_ref(&state, "git", &payload).await }
        });
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!write.is_finished());
        assert_eq!(git_output(&r1, &["branch", "--list", "waited"]), "");
        drop(node_write);
        assert_eq!(
            write.await.expect("join"),
            Ok(json!({ "refName": "waited" }))
        );
        assert_eq!(
            git_output(&r1, &["branch", "--list", "waited"]).trim(),
            "waited"
        );
        // The lease was given back, so Node's next write takes the lock at once.
        let again = tokio::time::timeout(Duration::from_secs(5), lock.lock()).await;
        assert!(again.is_ok());
        node.task.abort();
    }

    #[tokio::test]
    async fn an_unanswered_renewal_keeps_a_lease_that_has_not_run_out() {
        use crate::project::project_clone_node::test_node;

        let node = Arc::new(NodeCalls::default());
        let _fake = test_node::start_on(Arc::clone(&node), |tag, _| match tag {
            "vcsWriteLeaseRenew" => test_node::died(),
            _ => ortres_protocol::Exit::Success(Value::Null),
        });
        let lease = WriteLease::acquire(&node, "/repo", WriteLock::Checkout)
            .await
            .expect("lease");

        assert!((lease.check())().await);
    }

    fn worktree_plan(worktrees: &Path) -> Value {
        json!({
            "worktreesDirectory": "",
            "defaultWorktreesDir": worktrees.to_string_lossy(),
            "home": "",
            "submodules": null,
            "fastCheckout": false,
        })
    }

    fn worktree_list(repo: &Path) -> String {
        git_output(repo, &["worktree", "list", "--porcelain"])
    }

    #[test]
    fn takes_only_worktree_payloads_node_would_keep_as_is() {
        let cwd = "/repo";
        assert!(is_local_create_worktree(
            &json!({ "cwd": cwd, "refName": "main", "path": null })
        ));
        assert!(is_local_create_worktree(
            &json!({ "cwd": cwd, "refName": "main", "newRefName": "f", "path": null })
        ));
        assert!(is_local_create_worktree(
            &json!({ "cwd": cwd, "refName": "main", "newRefName": "f", "baseRefName": "main", "path": null })
        ));
        for payload in [
            json!({ "cwd": cwd, "refName": "main", "newRefName": "f", "baseRefName": " main", "path": null }),
            json!({ "cwd": cwd, "refName": "main" }),
            json!({ "cwd": cwd, "refName": "main", "path": "/elsewhere" }),
            json!({ "cwd": cwd, "refName": " main", "path": null }),
            json!({ "cwd": cwd, "refName": "main", "newRefName": "", "path": null }),
            json!({ "cwd": "", "refName": "main", "path": null }),
        ] {
            assert!(!is_local_create_worktree(&payload), "{payload}");
        }
        assert!(is_local_remove_worktree(
            &json!({ "cwd": cwd, "path": "/wt" })
        ));
        assert!(is_local_remove_worktree(
            &json!({ "cwd": cwd, "path": "/wt", "force": true })
        ));
        for payload in [
            json!({ "cwd": cwd, "path": "" }),
            json!({ "cwd": cwd, "path": "/wt " }),
            json!({ "cwd": cwd, "path": "/wt", "force": "yes" }),
            json!({ "cwd": cwd }),
        ] {
            assert!(!is_local_remove_worktree(&payload), "{payload}");
        }
    }

    /// A new branch cut from a base: the base is recorded under a second config lease, after
    /// the checkout, and Node shares it with the host's tools before the lease is given back.
    #[tokio::test]
    async fn records_and_shares_the_base_of_a_new_worktree_branch() {
        let dir = repositories();
        let r2 = dir.path().join("r2");
        let worktrees = dir.path().join("worktrees");
        let state = state();
        let node = fake_node_with(
            &state,
            Arc::new(tokio::sync::Mutex::new(())),
            json!({ "create": worktree_plan(&worktrees) }),
        );
        let cwd = r2.to_string_lossy().into_owned();
        let payload = json!({
            "cwd": cwd,
            "refName": "origin/main",
            "newRefName": "topic",
            "baseRefName": "origin/main",
            "path": null,
        });
        let created = create_worktree(&state, "git", &payload)
            .await
            .expect("created");
        assert_eq!(created["worktree"]["refName"], "topic");
        assert_eq!(
            git_output(&r2, &["config", "--get", "branch.topic.t3-merge-base"]).trim(),
            "main"
        );
        assert_eq!(
            git_output(&r2, &["config", "--get", "branch.topic.t3-merge-base-ref"]).trim(),
            "refs/remotes/origin/main"
        );
        let log = node.log.lock().unwrap().clone();
        let calls: Vec<String> = log
            .iter()
            .filter(|(tag, _)| tag != WRITE_LEASE_RENEW)
            .map(|(tag, payload)| match tag.as_str() {
                WRITE_LEASE => format!("lease:{}", payload["lock"].as_str().unwrap_or_default()),
                SHARE_BRANCH_BASE => {
                    format!("{tag}:{}", payload["branch"].as_str().unwrap_or_default())
                }
                other => other.to_string(),
            })
            .collect();
        assert_eq!(
            calls,
            [
                CREATE_WORKTREE_PLAN,
                "lease:repository",
                "lease:config",
                WRITE_RELEASE,
                "lease:config",
                WRITE_RELEASE,
                "vcsShareBranchBase:topic",
                WRITE_RELEASE,
            ]
        );
        node.task.abort();
    }

    /// A worktree on a new branch under Node's leases, then its removal; Node's caches are
    /// dropped by each give-back.
    #[tokio::test]
    async fn creates_and_removes_worktrees_under_node_s_leases() {
        let dir = repositories();
        let r1 = dir.path().join("r1");
        let worktrees = dir.path().join("worktrees");
        let state = state();
        let node = fake_node_with(
            &state,
            Arc::new(tokio::sync::Mutex::new(())),
            json!({ "create": worktree_plan(&worktrees) }),
        );
        let cwd = r1.to_string_lossy().into_owned();
        let payload =
            json!({ "cwd": cwd, "refName": "main", "newRefName": "wt-branch", "path": null });
        let created = create_worktree(&state, "git", &payload)
            .await
            .expect("created");
        assert_eq!(created["worktree"]["refName"], "wt-branch");
        let path = created["worktree"]["path"]
            .as_str()
            .expect("path")
            .to_string();
        assert!(Path::new(&path).join("a.txt").exists());
        assert!(path.starts_with(&*worktrees.to_string_lossy()), "{path}");
        assert!(worktree_list(&r1).contains("branch refs/heads/wt-branch"));

        // An existing branch is refused by git, and its error is answered here.
        let again = create_worktree(&state, "git", &payload).await;
        assert!(matches!(again, Err(Failure::Fail(_))), "{again:?}");

        let removed = remove_worktree(&state, "git", &json!({ "cwd": cwd, "path": path })).await;
        assert_eq!(removed, Ok(Value::Null));
        assert!(!Path::new(&path).exists());
        assert!(!worktree_list(&r1).contains("wt-branch"));

        let log = node.log.lock().unwrap().clone();
        let tags: Vec<String> = log
            .iter()
            .filter(|(tag, _)| tag != WRITE_LEASE_RENEW)
            .map(|(tag, payload)| match tag.as_str() {
                WRITE_LEASE => format!("lease:{}", payload["lock"].as_str().unwrap_or_default()),
                other => other.to_string(),
            })
            .collect();
        assert_eq!(
            tags,
            [
                CREATE_WORKTREE_PLAN,
                "lease:repository",
                "lease:config",
                WRITE_RELEASE,
                WRITE_RELEASE,
                CREATE_WORKTREE_PLAN,
                "lease:repository",
                // `git branch` fails under the lock; nothing else ran.
                "lease:config",
                WRITE_RELEASE,
                WRITE_RELEASE,
                REMOVE_WORKTREE_PLAN,
                "lease:repository",
                WRITE_RELEASE,
            ]
        );
        node.task.abort();
    }

    /// The recorded cases of single worktrees; those of task folders are replayed in
    /// workspace/task_folders/rpc_tests.rs.
    #[tokio::test]
    async fn makes_and_removes_worktrees_like_node_in_the_recorded_cases() {
        let dir = repositories();
        let root = ortres_fs::read_file::node_realpath(&dir.path().to_string_lossy());
        let root = std::path::PathBuf::from(root.expect("real path"));
        let r1 = root.join("r1");
        run_git(&r1, &["branch", "taken"]);
        for (name, project_file) in [
            (
                "comment",
                "{\n  // only a.txt\n  \"worktreeSparsePatternsPath\": \"sparse\"\n}\n",
            ),
            (
                "trailing",
                "{ \"worktreeSparsePatternsPath\": \"sparse\", }\n",
            ),
            (
                "invalid",
                "{ \"worktreeSparsePatternsPath\": \"sparse\", \"defaultThreadEnvMode\": 1 }\n",
            ),
        ] {
            let branch = format!("pf/{name}");
            run_git(&r1, &["checkout", "-q", "-b", &branch, "main"]);
            std::fs::write(r1.join("extra.txt"), "extra\n").expect("extra.txt");
            std::fs::write(r1.join("sparse"), "/a.txt\n").expect("sparse");
            std::fs::write(r1.join("t3.json"), project_file).expect("t3.json");
            run_git(&r1, &["add", "."]);
            run_git(&r1, &["commit", "-q", "-m", &branch]);
            run_git(&r1, &["checkout", "-q", "main"]);
        }
        let state = state();
        let node = fake_node_with(
            &state,
            Arc::new(tokio::sync::Mutex::new(())),
            json!({ "create": worktree_plan(&root.join("worktrees")) }),
        );
        let at = |path: &Path| path.to_string_lossy().into_owned();
        // The recorded folders come before the ones they start with.
        let mut names = vec![
            ("<root>/repos/single".to_owned(), at(&r1)),
            ("<root>/repos/plain2".to_owned(), at(&root.join("plain"))),
        ];
        // Git's own words differ between its versions.
        fn placed(value: &Value, names: &[(String, String)]) -> Value {
            match value {
                Value::String(text) => Value::String(
                    (names.iter()).fold(text.clone(), |text, (from, to)| text.replace(from, to)),
                ),
                Value::Array(items) => items.iter().map(|item| placed(item, names)).collect(),
                Value::Object(fields) => (fields.iter())
                    .filter(|(key, _)| *key != "stderrLength")
                    .map(|(key, field)| (key.clone(), placed(field, names)))
                    .collect(),
                other => other.clone(),
            }
        }
        let recorded = [
            include_str!("../../../fixtures/golden/vcs.createWorktree/node.ndjson"),
            include_str!("../../../fixtures/golden/vcs.removeWorktree/node.ndjson"),
        ];
        let mut answered = 0;
        for line in recorded.iter().flat_map(|cases| cases.lines()) {
            let case: Value = serde_json::from_str(line).expect("case");
            let name = case["name"].as_str().expect("name");
            if !name.starts_with("worktree.") {
                continue;
            }
            if name == "worktree.remove.dirty" {
                let changed = Path::new(&names[0].1).join("a.txt");
                std::fs::write(changed, "changed\n").expect("a.txt");
            }
            let payload = placed(&case["payload"], &names);
            let answer = if case["method"] == "vcs.createWorktree" {
                assert!(is_local_create_worktree(&payload), "{name}");
                create_worktree(&state, "git", &payload).await
            } else {
                assert!(is_local_remove_worktree(&payload), "{name}");
                remove_worktree(&state, "git", &payload).await
            };
            if name.ends_with(".notRepo") {
                // Node gives no lease outside a repository, and answers itself.
                assert_eq!(answer, Err(hand_back_because(HandBack::Lease)), "{name}");
                continue;
            }
            let recorded_path = case["exit"]["ok"]["worktree"]["path"].as_str();
            if let (Some(recorded), Ok(created)) = (recorded_path, &answer) {
                let path = created["worktree"]["path"].as_str().expect("path");
                assert!(Path::new(path).join("a.txt").exists(), "{name}");
                if let Some(kind) = name.strip_prefix("worktree.projectFile.") {
                    let extra = Path::new(path).join("extra.txt").exists();
                    assert_eq!(extra, kind == "invalid", "{name}");
                }
                let place = names.len() - 2;
                names.insert(place, (recorded.to_owned(), path.to_owned()));
            }
            let expected = match case["exit"].get("err") {
                // Recorded on macOS. On Windows Node looks for changes itself before Git does.
                Some(_) if cfg!(windows) && name == "worktree.remove.dirty" => {
                    let path = payload["path"].as_str().expect("path");
                    Err(json!({
                        "_tag": "GitCommandError",
                        "operation": "GitVcsDriver.removeWorktree",
                        "command": "git worktree remove",
                        "cwd": payload["cwd"],
                        "detail": crate::git_worktree_remove::modified_detail(path),
                    }))
                }
                Some(cause) => Err(placed(&cause["reasons"][0]["error"], &names)),
                None => Ok(placed(&case["exit"]["ok"], &names)),
            };
            let answer = match answer {
                Ok(value) => Ok(value),
                Err(Failure::Fail(error)) => Err(placed(&error, &[])),
                Err(other) => panic!("{name}: {other:?}"),
            };
            assert_eq!(answer, expected, "{name}");
            answered += 1;
        }
        assert_eq!(answered, 15);
        let left = worktree_list(&r1);
        assert!(left.contains("feat/two"), "{left}");
        assert!(
            !left.contains("feat/one") && !left.contains("taken"),
            "{left}"
        );
        node.task.abort();
    }

    #[tokio::test]
    async fn tells_subscribers_of_a_removed_worktree_that_it_is_no_repository() {
        let dir = repositories();
        let root = ortres_fs::read_file::node_realpath(&dir.path().to_string_lossy());
        let root = std::path::PathBuf::from(root.expect("real path"));
        let state = state();
        state.set_collation_ported(true);
        let node = fake_node_with(
            &state,
            Arc::new(tokio::sync::Mutex::new(())),
            json!({ "create": worktree_plan(&root.join("worktrees")) }),
        );
        let cwd = root.join("r1").to_string_lossy().into_owned();
        let payload =
            json!({ "cwd": cwd, "refName": "main", "newRefName": "wt-branch", "path": null });
        let created = create_worktree(&state, "git", &payload)
            .await
            .expect("created");
        let path = created["worktree"]["path"].as_str().expect("path");
        let mut events =
            crate::vcs_status::owner::stream_status(state.clone(), path.to_string(), false);
        let snapshot = events.next().await.expect("open").expect("snapshot");
        assert_eq!(snapshot[0]["local"]["refName"], "wt-branch");

        let removed = remove_worktree(&state, "git", &json!({ "cwd": cwd, "path": path })).await;
        assert_eq!(removed, Ok(Value::Null));
        // Git can touch the index on its way, which shows the worktree half removed first.
        let last = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let values = events.next().await.expect("open").expect("event");
                let last = values.last().cloned().expect("a value");
                if last["local"]["isRepo"] == false {
                    return last;
                }
            }
        });
        // What Node sent for the same removal.
        let gone = json!({
            "_tag": "localUpdated",
            "local": {
                "isRepo": false,
                "hasPrimaryRemote": false,
                "isDefaultRef": false,
                "refName": null,
                "hasWorkingTreeChanges": false,
                "workingTree": { "files": [], "insertions": 0, "deletions": 0 },
            },
        });
        assert_eq!(last.await.expect("published"), gone);
        node.task.abort();
    }

    #[tokio::test]
    async fn leaves_a_missing_node_and_task_folders_without_their_table_to_node() {
        let dir = repositories();
        let r1 = dir.path().join("r1");
        let worktrees = dir.path().join("worktrees");
        let cwd = r1.to_string_lossy().into_owned();
        let create = json!({ "cwd": cwd, "refName": "main", "newRefName": "tf", "path": null });

        // No Node: nothing is written.
        let state = state();
        assert_eq!(
            create_worktree(&state, "git", &create).await,
            Err(hand_back_because(HandBack::NodeCall))
        );
        let remove = json!({ "cwd": cwd, "path": dir.path().join("wt").to_string_lossy() });
        assert_eq!(
            remove_worktree(&state, "git", &remove).await,
            Err(hand_back_because(HandBack::NodeCall))
        );

        // Node finds a task folder, whose table is not ortresd's here.
        let node = fake_node_with(
            &state,
            Arc::new(tokio::sync::Mutex::new(())),
            json!({ "create": null, "remove": { "taskFolder": true } }),
        );
        assert_eq!(
            create_worktree(&state, "git", &create).await,
            Err(hand_back_because(HandBack::Db))
        );
        assert_eq!(git_output(&r1, &["branch", "--list", "tf"]), "");
        assert!(!worktrees.exists());

        // The same for a path that is a task folder.
        let path = dir.path().join("wt");
        run_git(
            &r1,
            &[
                "worktree",
                "add",
                "-q",
                &path.to_string_lossy(),
                "-b",
                "kept",
            ],
        );
        let remove = json!({ "cwd": cwd, "path": path.to_string_lossy() });
        assert_eq!(
            remove_worktree(&state, "git", &remove).await,
            Err(hand_back_because(HandBack::Db))
        );
        assert!(path.join("a.txt").exists());
        let log = node.log.lock().unwrap().clone();
        assert!(log.iter().all(|(tag, _)| tag != WRITE_LEASE), "{log:?}");
        node.task.abort();
    }

    #[tokio::test]
    async fn creates_the_branch_only_once_node_s_config_lock_is_held() {
        let dir = repositories();
        let r1 = dir.path().join("r1");
        let worktrees = dir.path().join("worktrees");
        let state = state();
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        let node = fake_node_with(
            &state,
            lock.clone(),
            json!({ "create": worktree_plan(&worktrees) }),
        );
        let node_write = lock.clone().lock_owned().await;
        let payload = json!({
            "cwd": r1.to_string_lossy(), "refName": "main", "newRefName": "waited", "path": null
        });
        let write = tokio::spawn({
            let state = state.clone();
            async move { create_worktree(&state, "git", &payload).await }
        });
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!write.is_finished());
        assert_eq!(git_output(&r1, &["branch", "--list", "waited"]), "");
        drop(node_write);
        let created = write.await.expect("join").expect("created");
        assert_eq!(created["worktree"]["refName"], "waited");
        let again = tokio::time::timeout(Duration::from_secs(5), lock.lock()).await;
        assert!(again.is_ok());
        node.task.abort();
    }

    #[test]
    fn takes_only_pull_payloads_node_would_decode() {
        assert!(is_local_pull(&json!({ "cwd": "/repo" })));
        assert!(is_local_pull(&json!({ "cwd": "/repo " })));
        for payload in [json!({ "cwd": "" }), json!({ "cwd": " " }), json!({})] {
            assert!(!is_local_pull(&payload), "{payload}");
        }
    }

    fn commit(repo: &Path, file: &str) {
        std::fs::write(repo.join(file), format!("{file}\n")).expect("write");
        run_git(repo, &["add", "."]);
        run_git(
            repo,
            &[
                "-c",
                "user.name=T",
                "-c",
                "user.email=t@example.test",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "-m",
                file,
            ],
        );
    }

    /// The lease requests Node saw, without their ids: `(tag, lock, remote, ok, fetchedUpstreamOnly)`.
    fn lease_calls(node: &FakeNode) -> Vec<Value> {
        node.log
            .lock()
            .unwrap()
            .iter()
            .filter(|(tag, _)| tag == WRITE_LEASE || tag == WRITE_RELEASE)
            .map(|(tag, payload)| {
                let mut payload = payload.clone();
                payload.as_object_mut().unwrap().remove("leaseId");
                payload.as_object_mut().unwrap().remove("cwd");
                json!([tag, payload])
            })
            .collect()
    }

    #[tokio::test]
    async fn pulls_under_node_s_leases_and_settles_the_claimed_status_fetch() {
        let dir = repositories();
        let (r1, r2) = (dir.path().join("r1"), dir.path().join("r2"));
        let state = state();
        let node = fake_node(&state, Arc::new(tokio::sync::Mutex::new(())));
        let payload = json!({ "cwd": r2.to_string_lossy() });
        commit(&r1, "b.txt");
        assert_eq!(
            pull(&state, "git", &payload).await,
            Ok(json!({ "status": "pulled", "refName": "main", "upstreamRef": "origin/main" }))
        );
        assert_eq!(
            git_output(&r2, &["rev-parse", "HEAD"]),
            git_output(&r1, &["rev-parse", "HEAD"])
        );
        assert_eq!(
            lease_calls(&node),
            vec![
                json!([WRITE_LEASE, { "lock": "repository" }]),
                json!([WRITE_LEASE, { "lock": "pull", "remote": "origin" }]),
                json!([WRITE_RELEASE, { "ok": true, "fetchedUpstreamOnly": false }]),
                json!([WRITE_RELEASE, {}]),
            ]
        );
        node.log.lock().unwrap().clear();

        // A failed pull settles the claim as failed, so Node's status fetch still runs.
        commit(&r1, "c.txt");
        commit(&r2, "d.txt");
        let Err(Failure::Fail(error)) = pull(&state, "git", &payload).await else {
            panic!("diverged pull should fail");
        };
        assert_eq!(error["operation"], "GitVcsDriver.pullCurrentBranch.pull");
        assert_eq!(
            lease_calls(&node),
            vec![
                json!([WRITE_LEASE, { "lock": "repository" }]),
                json!([WRITE_LEASE, { "lock": "pull", "remote": "origin" }]),
                json!([WRITE_RELEASE, { "ok": false, "fetchedUpstreamOnly": false }]),
                json!([WRITE_RELEASE, {}]),
            ]
        );
        node.log.lock().unwrap().clear();

        // No upstream: the precheck answers before a remote is read or claimed.
        run_git(&r2, &["checkout", "-q", "-b", "local"]);
        let Err(Failure::Fail(error)) = pull(&state, "git", &payload).await else {
            panic!("a branch without upstream should fail");
        };
        assert_eq!(
            error["detail"],
            "Current branch has no upstream configured. Push with upstream first."
        );
        assert_eq!(
            lease_calls(&node),
            vec![
                json!([WRITE_LEASE, { "lock": "repository" }]),
                json!([WRITE_RELEASE, {}]),
            ]
        );
        node.task.abort();
    }

    /// The ref-lock retry fetches only the upstream, which leaves the claimed status fetch to run.
    #[tokio::test]
    async fn reports_a_retry_that_fetched_only_the_upstream() {
        let dir = repositories();
        let (r1, r2) = (dir.path().join("r1"), dir.path().join("r2"));
        run_git(&r1, &["branch", "other"]);
        run_git(&r2, &["fetch", "-q"]);
        commit(&r1, "b.txt");
        run_git(&r1, &["checkout", "-q", "other"]);
        commit(&r1, "o.txt");
        run_git(&r1, &["checkout", "-q", "main"]);
        // Someone else's fetch holds the lock of an unrelated remote-tracking ref.
        std::fs::write(r2.join(".git/refs/remotes/origin/other.lock"), "").expect("lock");
        let state = state();
        let node = fake_node(&state, Arc::new(tokio::sync::Mutex::new(())));
        let payload = json!({ "cwd": r2.to_string_lossy() });
        assert_eq!(
            pull(&state, "git", &payload).await,
            Ok(json!({ "status": "pulled", "refName": "main", "upstreamRef": "origin/main" }))
        );
        assert_eq!(
            lease_calls(&node),
            vec![
                json!([WRITE_LEASE, { "lock": "repository" }]),
                json!([WRITE_LEASE, { "lock": "pull", "remote": "origin" }]),
                json!([WRITE_RELEASE, { "ok": true, "fetchedUpstreamOnly": true }]),
                json!([WRITE_RELEASE, {}]),
            ]
        );
        node.task.abort();
    }

    /// A claim Node refuses, or no Node at all, hands the pull back with nothing written.
    #[tokio::test]
    async fn hands_a_pull_back_before_it_runs_when_node_refuses() {
        let dir = repositories();
        let (r1, r2) = (dir.path().join("r1"), dir.path().join("r2"));
        commit(&r1, "b.txt");
        let before = git_output(&r2, &["rev-parse", "HEAD"]);
        let payload = json!({ "cwd": r2.to_string_lossy() });

        let alone = state();
        assert_eq!(pull(&alone, "git", &payload).await, Err(lease_refused()));

        let state = state();
        let node = fake_node_with(
            &state,
            Arc::new(tokio::sync::Mutex::new(())),
            json!({ "refusePull": true }),
        );
        assert_eq!(pull(&state, "git", &payload).await, Err(unsupported()));
        assert_eq!(git_output(&r2, &["rev-parse", "HEAD"]), before);
        assert_eq!(
            git_output(&r2, &["rev-parse", "origin/main"]),
            before,
            "nothing was fetched"
        );
        // Both leases were given back: the refused one cancelled, the repository one released.
        let calls = lease_calls(&node);
        assert_eq!(calls[0], json!([WRITE_LEASE, { "lock": "repository" }]));
        assert_eq!(
            calls[1],
            json!([WRITE_LEASE, { "lock": "pull", "remote": "origin" }])
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
        let releases = lease_calls(&node)
            .iter()
            .filter(|call| call[0] == WRITE_RELEASE)
            .count();
        assert_eq!(releases, 2);

        let not_repo = json!({ "cwd": dir.path().join("plain").to_string_lossy() });
        let Err(Failure::Fail(error)) = pull(&state, "git", &not_repo).await else {
            panic!("a folder without a repository is refused here");
        };
        assert_eq!(error["operation"], "GitWorkflowService.pullCurrentBranch");
        node.task.abort();
    }

    fn head_branch(repo: &Path) -> String {
        git_output(repo, &["branch", "--show-current"])
            .trim()
            .to_string()
    }

    /// The NodeCalls of a switch, without ids or cwd.
    fn switch_calls(node: &FakeNode) -> Vec<Value> {
        node.log
            .lock()
            .unwrap()
            .iter()
            .map(|(tag, payload)| {
                let mut payload = payload.clone();
                if let Some(fields) = payload.as_object_mut() {
                    fields.remove("leaseId");
                    fields.remove("cwd");
                }
                json!([tag, payload])
            })
            .collect()
    }

    #[tokio::test]
    async fn switches_refs_under_the_checkout_lease_and_config_leases_where_node_takes_them() {
        let dir = repositories();
        let (r1, r2) = (dir.path().join("r1"), dir.path().join("r2"));
        run_git(&r1, &["branch", "feature"]);
        run_git(&r2, &["fetch", "-q"]);
        run_git(&r2, &["branch", "local"]);
        let state = state();
        let node = fake_node(&state, Arc::new(tokio::sync::Mutex::new(())));
        let cwd = r2.to_string_lossy().into_owned();

        // An existing local branch: no config write.
        let payload = json!({ "cwd": cwd, "refName": "local" });
        assert_eq!(
            switch_ref(&state, "git", &payload).await,
            Ok(json!({ "refName": "local" }))
        );
        assert_eq!(head_branch(&r2), "local");
        assert_eq!(
            switch_calls(&node),
            vec![
                json!([CHECKOUT_IDLE, { "operation": "GitWorkflowService.switchRef" }]),
                json!([WRITE_LEASE, { "lock": "checkout" }]),
                json!([WRITE_RELEASE, {}]),
            ]
        );
        node.log.lock().unwrap().clear();

        // A name only the remote has: git's guess writes the upstream, under the config lease.
        let payload = json!({ "cwd": cwd, "refName": "feature" });
        assert_eq!(
            switch_ref(&state, "git", &payload).await,
            Ok(json!({ "refName": "feature" }))
        );
        assert_eq!(head_branch(&r2), "feature");
        assert_eq!(
            git_output(&r2, &["config", "--get", "branch.feature.remote"]).trim(),
            "origin"
        );
        assert_eq!(
            switch_calls(&node),
            vec![
                json!([CHECKOUT_IDLE, { "operation": "GitWorkflowService.switchRef" }]),
                json!([WRITE_LEASE, { "lock": "checkout" }]),
                json!([WRITE_LEASE, { "lock": "config" }]),
                json!([WRITE_RELEASE, {}]),
                json!([WRITE_RELEASE, {}]),
            ]
        );
        node.log.lock().unwrap().clear();

        // A missing ref fails like Node's checkout, after the lease was given back.
        let payload = json!({ "cwd": cwd, "refName": "nope" });
        let Err(Failure::Fail(error)) = switch_ref(&state, "git", &payload).await else {
            panic!("a missing ref should fail");
        };
        assert_eq!(error["operation"], "GitVcsDriver.switchRef.checkout");
        let calls = switch_calls(&node);
        let leases = calls.iter().filter(|call| call[0] == WRITE_LEASE).count();
        let releases = calls.iter().filter(|call| call[0] == WRITE_RELEASE).count();
        assert_eq!((leases, releases), (2, 2));
        node.task.abort();
    }

    #[tokio::test]
    async fn creates_and_switches_a_ref_then_clears_caches_inside_the_lease() {
        let dir = repositories();
        let r1 = dir.path().join("r1");
        let state = state();
        let node = fake_node(&state, Arc::new(tokio::sync::Mutex::new(())));
        let payload = json!({
            "cwd": r1.to_string_lossy(),
            "refName": "topic",
            "switchRef": true,
            "clearCaches": true,
        });
        assert_eq!(
            create_ref(&state, "git", &payload).await,
            Ok(json!({ "refName": "topic" }))
        );
        assert_eq!(head_branch(&r1), "topic");
        assert_eq!(
            switch_calls(&node),
            vec![
                json!([CHECKOUT_IDLE, { "operation": "GitWorkflowService.createRef" }]),
                json!([WRITE_LEASE, { "lock": "checkout" }]),
                json!([WRITE_LEASE, { "lock": "config" }]),
                json!([WRITE_RELEASE, {}]),
                json!([CLEAR_CACHES, {}]),
                json!([WRITE_RELEASE, {}]),
            ]
        );
        node.task.abort();
    }

    /// The branch stream of a checkout shows a Rust switch and a Rust `createRef` + switch.
    #[tokio::test]
    async fn the_branch_stream_follows_rust_switches() {
        let dir = repositories();
        let r1 = dir.path().join("r1");
        run_git(&r1, &["branch", "other"]);
        let cwd = ortres_fs::read_file::node_realpath(&r1.to_string_lossy()).expect("realpath");
        let state = state();
        let node = fake_node(&state, Arc::new(tokio::sync::Mutex::new(())));
        let mut branches = crate::vcs_branch::stream_branch_status(state.clone(), cwd.clone());
        let mut until = async |ref_name: &str| {
            loop {
                let next = tokio::time::timeout(Duration::from_secs(20), branches.next())
                    .await
                    .expect("a branch in time")
                    .expect("stream open")
                    .expect("a branch");
                if next.last().map(|branch| &branch["refName"]) == Some(&json!(ref_name)) {
                    return;
                }
            }
        };
        until("main").await;
        let switch = json!({ "cwd": cwd, "refName": "other" });
        assert_eq!(
            switch_ref(&state, "git", &switch).await,
            Ok(json!({ "refName": "other" }))
        );
        until("other").await;
        let create = json!({ "cwd": cwd, "refName": "topic", "switchRef": true });
        assert_eq!(
            create_ref(&state, "git", &create).await,
            Ok(json!({ "refName": "topic" }))
        );
        until("topic").await;
        node.task.abort();
    }

    /// A busy checkout, a guard Node has not registered, or no Node: handed back, nothing written.
    #[tokio::test]
    async fn hands_a_switch_back_before_any_write() {
        let dir = repositories();
        let r1 = dir.path().join("r1");
        run_git(&r1, &["branch", "other"]);
        let switch = json!({ "cwd": r1.to_string_lossy(), "refName": "other" });
        let create = json!({ "cwd": r1.to_string_lossy(), "refName": "never", "switchRef": true });

        let alone = state();
        assert_eq!(
            switch_ref(&alone, "git", &switch).await,
            Err(lease_refused())
        );
        assert_eq!(
            create_ref(&alone, "git", &create).await,
            Err(lease_refused())
        );

        let state = state();
        let node = fake_node_with(
            &state,
            Arc::new(tokio::sync::Mutex::new(())),
            json!({ "busy": true }),
        );
        assert_eq!(
            switch_ref(&state, "git", &switch).await,
            Err(lease_refused())
        );
        assert_eq!(
            create_ref(&state, "git", &create).await,
            Err(lease_refused())
        );
        assert_eq!(head_branch(&r1), "main");
        assert_eq!(git_output(&r1, &["branch", "--list", "never"]), "");
        assert!(
            switch_calls(&node)
                .iter()
                .all(|call| call[0] == CHECKOUT_IDLE),
            "no lease was asked for"
        );
        node.task.abort();

        // Not a repository: the checkout lease refuses.
        let fresh = super::tests::state();
        let node = fake_node(&fresh, Arc::new(tokio::sync::Mutex::new(())));
        let plain = json!({ "cwd": dir.path().join("plain").to_string_lossy(), "refName": "main" });
        assert_eq!(
            switch_ref(&fresh, "git", &plain).await,
            Err(lease_refused())
        );
        node.task.abort();
    }

    /// `git` with a fixed identity and clock, so the recorded repositories can be rebuilt.
    fn fixed_git(cwd: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "init.defaultBranch=main",
            ])
            .args(args)
            .current_dir(cwd)
            .env("GIT_AUTHOR_NAME", "T")
            .env("GIT_AUTHOR_EMAIL", "t@example.test")
            .env("GIT_COMMITTER_NAME", "T")
            .env("GIT_COMMITTER_EMAIL", "t@example.test")
            .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
            .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?} in {cwd:?} failed");
    }

    fn fixed_commit(repo: &Path, file: &str, text: &str) {
        std::fs::write(repo.join(file), text).expect("write");
        fixed_git(repo, &["add", "."]);
        fixed_git(repo, &["commit", "-q", "-m", file]);
    }

    /// A clone whose `origin` is the relative `../origin.git`, so no absolute path reaches
    /// git's output.
    fn fixed_clone(root: &Path, name: &str) -> std::path::PathBuf {
        fixed_git(root, &["clone", "-q", "origin.git", name]);
        let repo = root.join(name);
        fixed_git(&repo, &["remote", "set-url", "origin", "../origin.git"]);
        repo
    }

    /// The repositories `rust/fixtures/golden/vcs.pull_switch/node.ndjson` was recorded in:
    /// a bare `origin.git` and clones of it, each set up for one case.
    fn build_pull_switch_repositories(root: &Path) {
        fixed_git(root, &["init", "-q", "--bare", "-b", "main", "origin.git"]);
        let seed = root.join("seed");
        std::fs::create_dir(&seed).expect("seed");
        fixed_git(&seed, &["init", "-q", "-b", "main"]);
        fixed_git(&seed, &["remote", "add", "origin", "../origin.git"]);
        fixed_commit(&seed, "a.txt", "a\n");
        for branch in ["other", "feature", "feature2"] {
            fixed_git(&seed, &["branch", branch]);
        }
        fixed_git(
            &seed,
            &[
                "push", "-q", "origin", "main", "other", "feature", "feature2",
            ],
        );
        // Clones that are one commit behind `origin/main`.
        for name in ["ff", "diverged", "dirty", "reflock", "reflockup"] {
            fixed_clone(root, name);
        }
        fixed_commit(&seed, "a.txt", "a2\n");
        fixed_git(&seed, &["checkout", "-q", "other"]);
        fixed_commit(&seed, "o.txt", "o\n");
        fixed_git(&seed, &["checkout", "-q", "main"]);
        fixed_git(&seed, &["push", "-q", "origin", "main", "other"]);

        // A local commit on the file `origin/main` changed: not a fast-forward.
        fixed_commit(&root.join("diverged"), "a.txt", "local\n");
        // An uncommitted change to the file the pull would update.
        std::fs::write(root.join("dirty").join("a.txt"), "dirty\n").expect("dirty");
        // Someone else's fetch holds an unrelated remote-tracking ref: the ref-lock retry.
        let locks = root.join("reflock").join(".git/refs/remotes/origin");
        std::fs::create_dir_all(&locks).expect("refs");
        std::fs::write(locks.join("other.lock"), "").expect("lock");
        // The upstream's own ref is locked: the retry fails too.
        let locks = root.join("reflockup").join(".git/refs/remotes/origin");
        std::fs::create_dir_all(&locks).expect("refs");
        std::fs::write(locks.join("main.lock"), "").expect("lock");

        // Clones that are up to date.
        fixed_clone(root, "up");
        let noup = fixed_clone(root, "noup");
        fixed_git(&noup, &["checkout", "-q", "-b", "solo"]);
        let detached = fixed_clone(root, "detached");
        fixed_git(&detached, &["checkout", "-q", "--detach"]);
        let gone = fixed_clone(root, "gone");
        fixed_git(&gone, &["remote", "set-url", "origin", "../missing.git"]);
        let sw = fixed_clone(root, "sw");
        fixed_git(&sw, &["branch", "dev", "HEAD~1"]);
        // Switching to `dev` would overwrite an uncommitted `a.txt`.
        let swd = fixed_clone(root, "swd");
        fixed_git(&swd, &["branch", "dev", "HEAD~1"]);
        std::fs::write(swd.join("a.txt"), "dirty\n").expect("dirty");
        fixed_clone(root, "cs");
        // Worktrees on new branches cut from a base (an end-to-end run only: managed worktree
        // paths hash the absolute git common dir, so no recording is committed).
        let wt = fixed_clone(root, "wt");
        fixed_git(&wt, &["branch", "dev", "HEAD~1"]);
        fixed_git(&wt, &["tag", "v1", "HEAD~1"]);

        // An unborn branch whose upstream is configured: its first pull.
        let unborn = root.join("unborn");
        std::fs::create_dir(&unborn).expect("unborn");
        fixed_git(&unborn, &["init", "-q", "-b", "main"]);
        fixed_git(&unborn, &["remote", "add", "origin", "../origin.git"]);
        fixed_git(&unborn, &["config", "branch.main.remote", "origin"]);
        fixed_git(&unborn, &["config", "branch.main.merge", "refs/heads/main"]);

        std::fs::create_dir(root.join("plain")).expect("plain");
    }

    /// Replays `vcs.pull_switch/node.ndjson`, which Node answered in the same repositories, and
    /// compares each answer: pulls (fast-forward, no upstream, detached, diverged, dirty tree,
    /// the ref-lock retry and its failure, an unborn branch, an unreachable remote), switches
    /// and `createRef` with `switchRef`, and Node's `listRefs` after them.
    #[tokio::test]
    async fn pulls_and_switches_like_node_in_the_recorded_cases() {
        let dir = tempfile::tempdir().expect("tempdir");
        build_pull_switch_repositories(dir.path());
        let prefix = format!(
            "{}{}",
            dir.path().to_string_lossy(),
            std::path::MAIN_SEPARATOR_STR
        );
        fn place(value: &mut Value, prefix: &str) {
            match value {
                Value::String(text) => *text = text.replace("<repos>/", prefix),
                Value::Array(items) => items.iter_mut().for_each(|item| place(item, prefix)),
                Value::Object(fields) => fields.values_mut().for_each(|item| place(item, prefix)),
                _ => {}
            }
        }
        let state = state();
        let node = fake_node(&state, Arc::new(tokio::sync::Mutex::new(())));
        let fixture = include_str!("../../../fixtures/golden/vcs.pull_switch/node.ndjson");
        let mut compared = 0;
        for line in fixture.lines().filter(|line| !line.is_empty()) {
            let mut case: Value = serde_json::from_str(line).expect("case");
            place(&mut case, &prefix);
            let name = case["name"].as_str().unwrap_or_default().to_string();
            let payload = &case["payload"];
            let answer = match case["method"].as_str() {
                Some("vcs.pull") => pull(&state, "git", payload).await,
                Some("vcs.switchRef") => switch_ref(&state, "git", payload).await,
                Some("vcs.createRef") => create_ref(&state, "git", payload).await,
                Some("vcs.listRefs") => crate::list_refs::answer("git", payload)
                    .await
                    .and_then(Result::ok)
                    .ok_or_else(hand_back),
                // A status read, answered by ortresd's status owner; the end-to-end run
                // compared it.
                Some("vcs.refreshStatus") => continue,
                other => panic!("unexpected method {other:?}"),
            };
            // Not a repository: Node's lease refuses, so Node answers all but a pull.
            let not_repo = name.ends_with("notRepo") || name.ends_with("NotRepo");
            if not_repo && case["method"] != "vcs.pull" {
                let Err(Failure::Die(defect)) = answer else {
                    panic!("{name}: expected a hand-back");
                };
                assert_eq!(defect["_tag"], "OrtresdDefer", "{name}");
                continue;
            }
            let mut actual = match answer {
                Ok(value) => json!({ "ok": value }),
                Err(Failure::Fail(error)) => json!({
                    "err": { "_id": "Cause", "reasons": [{ "_tag": "Fail", "error": error }] }
                }),
                Err(other) => panic!("{name}: {other:?}"),
            };
            let mut expected = case["exit"].clone();
            // Git names the locked ref's absolute path in that stderr.
            if name == "pull.refLockUpstream" {
                for value in [&mut actual, &mut expected] {
                    let error = &mut value["err"]["reasons"][0]["error"];
                    assert!(error["stderrLength"].as_u64().unwrap_or(0) > 0, "{name}");
                    error.as_object_mut().unwrap().remove("stderrLength");
                }
            }
            assert_eq!(actual, expected, "{name}");
            compared += 1;
        }
        assert_eq!(compared, 29);
        let log = node.log.lock().unwrap().clone();
        let leases = log.iter().filter(|(tag, _)| tag == WRITE_LEASE).count();
        let releases = log.iter().filter(|(tag, _)| tag == WRITE_RELEASE).count();
        assert_eq!(leases, releases, "every lease taken was given back");
        node.task.abort();
    }

    /// Builds the recording repositories under `ORTRESD_GOLDEN_REPOS` (an empty folder), for
    /// recording `vcs.pull_switch/node.ndjson` against Node and replaying it through ortresd.
    #[test]
    #[ignore = "builds the recording repositories on demand"]
    fn build_pull_switch_recording_repositories() {
        let root = std::env::var("ORTRESD_GOLDEN_REPOS").expect("ORTRESD_GOLDEN_REPOS");
        build_pull_switch_repositories(Path::new(&root));
    }
}

//! Detailed git status, owned here when ortresd runs: the cache, the client
//! streams, the remote pollers and the refreshes of Node's `VcsStatusBroadcaster`
//! (apps/server/src/vcs/VcsStatusBroadcaster.ts), ported function by function.
//! Node's broadcaster proxies every call here, so its own callers keep working.
//!
//! What only Node can do stays there, asked over the reverse channel
//! (crate::node_calls): the fetch, the pull request lookup, the automatic pull
//! with its policy, the fetch interval and the background policy. Those are
//! asked when a poll or refresh needs them, never per event.
//!
//! Events fan out per checkout through a `watch` carrying the latest local and
//! remote values with their revisions: a subscriber that falls behind skips to
//! the newest values, in the order they were published.

use super::{local, remote};
use crate::git_without_node::refusals::unread;
use crate::vcs_branch::{Branch, ChunkStream, Unanswered, VcsState, normalize_cwd};
use futures::{FutureExt, StreamExt, future, stream};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::{OwnedMutexGuard, watch};

/// `VCS_STATUS_CACHE_CAPACITY`.
const CACHE_CAPACITY: usize = 256;
/// `VCS_STATUS_REFRESH_FAILURE_BASE_DELAY` and `_MAX_DELAY`.
const FAILURE_BASE_DELAY: Duration = Duration::from_secs(30);
const FAILURE_MAX_DELAY: Duration = Duration::from_secs(15 * 60);
/// `DEFAULT_AUTOMATIC_GIT_FETCH_INTERVAL`.
const DEFAULT_FETCH_INTERVAL: Duration = Duration::from_secs(30);
/// Node bounds each request at 40 s (OrtresdNodeRequests.ts); this only bounds a stalled Node.
const CALL_TIMEOUT: Duration = Duration::from_secs(45);
/// A pull runs as long as git takes; Node bounds it the same way.
const AUTO_PULL_TIMEOUT: Duration = Duration::from_secs(11 * 60);
/// `REF_SNAPSHOT_MAX_OUTPUT_BYTES`.
const REF_SNAPSHOT_MAX: usize = 16 * 1024 * 1024;
/// The `timeoutOption` on the worktree read of `readRefSnapshot`.
const WORKTREES_TIMEOUT: Duration = Duration::from_secs(5);
const GIT_TIMEOUT: Duration = Duration::from_secs(30);

/// Node callbacks (apps/server/src/ortresd/OrtresdNodeRequests.ts).
pub const FETCH_FOR_STATUS: &str = "fetchForStatus";
pub const STATUS_POLICY: &str = "statusPolicy";
pub const INVALIDATE_STATUS: &str = "invalidateStatus";
pub const AUTO_PULL: &str = "autoPull";

type R<T> = Result<T, Unanswered>;

struct CachedLocal {
    fingerprint: String,
    value: Value,
    includes_branch_changes: bool,
}

struct CachedRemote {
    branch: Option<String>,
    fingerprint: String,
    /// A `VcsStatusRemoteResult`, or null.
    value: Value,
}

#[derive(Clone, Default)]
struct Entry {
    local: Option<Arc<CachedLocal>>,
    remote: Option<Arc<CachedRemote>>,
}

struct LocalRead {
    local: Value,
    includes_branch_changes: bool,
}

struct LocalRefreshResult {
    started_at: u64,
    local: Value,
    includes_branch_changes: bool,
}

/// What subscribers of one checkout see: the latest published values, each with
/// the revision it was published at.
#[derive(Clone, Default)]
struct Published {
    revision: u64,
    local: Option<(u64, Arc<Value>)>,
    remote: Option<(u64, Arc<Value>)>,
}

/// The cache in Map order: a read or write moves an entry to the end.
#[derive(Default)]
struct Cache {
    order: BTreeMap<u64, String>,
    entries: HashMap<String, (u64, Entry)>,
    next: u64,
}

impl Cache {
    fn get(&self, cwd: &str) -> Option<&Entry> {
        self.entries.get(cwd).map(|(_, entry)| entry)
    }

    /// `retainCachedStatus` without the eviction.
    fn put_last(&mut self, cwd: &str, entry: Entry) {
        if let Some((position, _)) = self.entries.remove(cwd) {
            self.order.remove(&position);
        }
        self.next += 1;
        self.order.insert(self.next, cwd.to_string());
        self.entries.insert(cwd.to_string(), (self.next, entry));
    }

    /// `Map.set` on a key already there keeps its place.
    fn put_in_place(&mut self, cwd: &str, entry: Entry) {
        match self.entries.get_mut(cwd) {
            Some(slot) => slot.1 = entry,
            None => self.put_last(cwd, entry),
        }
    }

    fn remove(&mut self, cwd: &str) {
        if let Some((position, _)) = self.entries.remove(cwd) {
            self.order.remove(&position);
        }
    }

    fn len(&self) -> usize {
        self.entries.len()
    }
}

struct Poller {
    task: tokio::task::JoinHandle<()>,
    subscribers: usize,
    demand_cwds: Arc<Mutex<BTreeMap<String, usize>>>,
}

type SharedRefresh = watch::Sender<Option<R<Value>>>;

#[derive(Default)]
struct Inner {
    cache: Cache,
    detailed_subscribers: HashMap<String, usize>,
    active_remote_reads: HashMap<String, usize>,
    branch_changes_demand: HashMap<String, usize>,
    pollers: HashMap<String, Poller>,
    local_refresh_requests: HashMap<String, u64>,
    local_refresh_results: HashMap<String, LocalRefreshResult>,
    /// Upstream details the turn-end refresh read, handed once to the PR lookup after it.
    upstream_reads: HashMap<String, Value>,
    channels: HashMap<String, watch::Sender<Published>>,
    /// Missing is idle; `None` is running with no follow-up queued.
    queued_refreshes: HashMap<String, Option<SharedRefresh>>,
}

#[derive(Default)]
pub struct Owner {
    inner: Mutex<Inner>,
    /// One permit per cwd for remote reads that write the cache, so a poll that
    /// started first cannot overwrite a fresher turn-end read.
    remote_locks: KeyedLocks,
}

#[derive(Default)]
struct KeyedLocks {
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

struct KeyedGuard<'a> {
    locks: &'a KeyedLocks,
    key: String,
    guard: Option<OwnedMutexGuard<()>>,
}

impl KeyedLocks {
    async fn lock(&self, key: &str) -> KeyedGuard<'_> {
        let lock = self
            .locks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(key.to_string())
            .or_default()
            .clone();
        KeyedGuard {
            locks: self,
            key: key.to_string(),
            guard: Some(lock.lock_owned().await),
        }
    }
}

impl Drop for KeyedGuard<'_> {
    fn drop(&mut self) {
        let mut locks = self
            .locks
            .locks
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        self.guard = None;
        if locks
            .get(&self.key)
            .is_some_and(|lock| Arc::strong_count(lock) == 1)
        {
            locks.remove(&self.key);
        }
    }
}

fn increment(counts: &mut HashMap<String, usize>, cwd: &str) {
    *counts.entry(cwd.to_string()).or_default() += 1;
}

fn decrement(counts: &mut HashMap<String, usize>, cwd: &str) {
    match counts.get_mut(cwd) {
        Some(count) if *count > 1 => *count -= 1,
        _ => {
            counts.remove(cwd);
        }
    }
}

impl Inner {
    /// `evictExcessStatuses`: watched snapshots and remote reads stay coherent until done.
    fn evict_excess(&mut self, retained: Option<&str>) {
        if self.cache.len() <= CACHE_CAPACITY {
            return;
        }
        let candidates: Vec<String> = self.cache.order.values().cloned().collect();
        for candidate in candidates {
            if self.cache.len() <= CACHE_CAPACITY {
                break;
            }
            if Some(candidate.as_str()) == retained
                || self.detailed_subscribers.contains_key(&candidate)
                || self.active_remote_reads.contains_key(&candidate)
            {
                continue;
            }
            self.cache.remove(&candidate);
            // Keep the request counter, so a queued caller cannot take an older result as later.
            self.local_refresh_results.remove(&candidate);
            self.upstream_reads.remove(&candidate);
        }
    }

    fn retain(&mut self, cwd: &str, entry: Entry) {
        self.cache.put_last(cwd, entry);
        self.evict_excess(Some(cwd));
    }

    /// `getCachedStatus`: a hit moves to the end.
    fn cached(&mut self, cwd: &str) -> Option<Entry> {
        let entry = self.cache.get(cwd).cloned()?;
        self.retain(cwd, entry.clone());
        Some(entry)
    }

    fn wants_branch_changes(&self, cwd: &str) -> bool {
        self.branch_changes_demand.contains_key(cwd)
    }

    fn emit(&mut self, cwd: &str, local: Option<Value>, remote: Option<Value>) {
        let Some(sender) = self.channels.get(cwd) else {
            return;
        };
        if sender.receiver_count() == 0 {
            self.channels.remove(cwd);
            return;
        }
        sender.send_modify(|published| {
            published.revision += 1;
            if let Some(local) = local {
                published.local = Some((published.revision, Arc::new(local)));
            }
            if let Some(remote) = remote {
                published.remote = Some((published.revision, Arc::new(remote)));
            }
        });
    }
}

impl Owner {
    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn has_detailed_subscribers(&self, cwd: &str) -> bool {
        self.inner().detailed_subscribers.contains_key(cwd)
    }

    /// What `refreshBranchStatusCore` drops when no detailed subscriber holds `cwd`.
    pub fn forget_local(&self, cwd: &str) {
        let mut inner = self.inner();
        inner.local_refresh_results.remove(cwd);
        if let Some(previous) = inner.cache.get(cwd).cloned() {
            inner.cache.put_in_place(
                cwd,
                Entry {
                    local: None,
                    ..previous
                },
            );
        }
    }

    fn cached(&self, cwd: &str) -> Option<Entry> {
        self.inner().cached(cwd)
    }

    fn wants_branch_changes(&self, cwd: &str) -> bool {
        self.inner().wants_branch_changes(cwd)
    }

    /// The local status that a refresh left, without reading one.
    #[cfg(all(test, unix))]
    pub(crate) fn cached_local(&self, cwd: &str) -> Option<Value> {
        Some(self.cached(cwd)?.local?.value.clone())
    }

    #[cfg(test)]
    fn cached_cwds(&self) -> Vec<String> {
        self.inner().cache.order.values().cloned().collect()
    }
}

/// Counts toward one of the demand maps for as long as it lives.
struct Lease {
    state: Arc<VcsState>,
    cwd: String,
    kind: LeaseKind,
}

#[derive(Clone, Copy)]
enum LeaseKind {
    Detailed,
    BranchChanges,
    RemoteRead,
}

impl Lease {
    fn new(state: &Arc<VcsState>, cwd: &str, kind: LeaseKind) -> Self {
        {
            let mut inner = state.owner().inner();
            let counts = match kind {
                LeaseKind::Detailed => &mut inner.detailed_subscribers,
                LeaseKind::BranchChanges => &mut inner.branch_changes_demand,
                LeaseKind::RemoteRead => &mut inner.active_remote_reads,
            };
            increment(counts, cwd);
        }
        Self {
            state: state.clone(),
            cwd: cwd.to_string(),
            kind,
        }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut inner = self.state.owner().inner();
        match self.kind {
            LeaseKind::Detailed => decrement(&mut inner.detailed_subscribers, &self.cwd),
            LeaseKind::BranchChanges => decrement(&mut inner.branch_changes_demand, &self.cwd),
            LeaseKind::RemoteRead => decrement(&mut inner.active_remote_reads, &self.cwd),
        }
        if !matches!(self.kind, LeaseKind::BranchChanges) {
            inner.evict_excess(None);
        }
    }
}

fn fingerprint(value: &Value) -> String {
    value.to_string()
}

fn ref_name(local: &Value) -> Option<String> {
    local
        .get("refName")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// The branch a local status names, as `publishBranch` takes it.
pub fn branch_of(local: &Value) -> Branch {
    Branch {
        ref_name: ref_name(local),
        is_repo: local.get("isRepo") == Some(&Value::Bool(true)),
    }
}

/// `mergeGitStatusParts`.
fn merge(local: &Value, remote: &Value) -> Value {
    let mut merged = local.as_object().cloned().unwrap_or_default();
    let empty = json!({
        "hasUpstream": false,
        "aheadCount": 0,
        "behindCount": 0,
        "aheadOfDefaultCount": 0,
        "pr": null,
    });
    let remote = if remote.is_object() { remote } else { &empty };
    if let Some(fields) = remote.as_object() {
        for (key, value) in fields {
            merged.insert(key.clone(), value.clone());
        }
    }
    Value::Object(merged)
}

/// `withRefsDigest`: sha256 of the refs, cut to 32 hex digits.
fn with_refs_digest(mut status: Value, refs: Option<&str>) -> Value {
    if let (Some(refs), Some(fields)) = (refs, status.as_object_mut()) {
        let digest = Sha256::digest(refs.as_bytes());
        let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        fields.insert("refsDigest".into(), json!(hex[..32]));
    }
    status
}

/// `remoteRefreshFailureDelay`.
fn failure_delay(consecutive_failures: u32, interval: Duration) -> Duration {
    let exponent = consecutive_failures.saturating_sub(1).min(20);
    let backoff = FAILURE_BASE_DELAY
        .saturating_mul(1u32 << exponent)
        .min(FAILURE_MAX_DELAY);
    interval.max(backoff)
}

fn status_git(state: &VcsState) -> R<String> {
    state.status_git().ok_or(Unanswered)
}

/// `readLocalStatus` of the broadcaster: totals only while someone shows them.
async fn read_local_status(state: &VcsState, cwd: &str) -> R<LocalRead> {
    let git = status_git(state)?;
    let caches = state.status_caches();
    let include = state.owner().wants_branch_changes(cwd);
    let local = local::read_local_status(caches, &git, cwd, include)
        .await
        .ok_or(Unanswered)?;
    // A subscriber that shows totals arrived during the read and must not receive it without them.
    if !include && state.owner().wants_branch_changes(cwd) {
        let local = local::read_local_status(caches, &git, cwd, true)
            .await
            .ok_or(Unanswered)?;
        return Ok(LocalRead {
            local,
            includes_branch_changes: true,
        });
    }
    Ok(LocalRead {
        local,
        includes_branch_changes: include,
    })
}

/// `updateCachedLocalStatus`.
fn update_cached_local(
    state: &VcsState,
    cwd: &str,
    read: LocalRead,
    observation: u64,
    publish: bool,
) -> Value {
    let LocalRead {
        local,
        includes_branch_changes,
    } = read;
    let next = Arc::new(CachedLocal {
        fingerprint: fingerprint(&local),
        value: local.clone(),
        includes_branch_changes,
    });
    let branch = ref_name(&local);
    {
        let mut inner = state.owner().inner();
        let previous = inner.cache.get(cwd).cloned().unwrap_or_default();
        let remote = previous
            .remote
            .clone()
            .filter(|remote| remote.branch == branch);
        let local_changed = previous
            .local
            .as_ref()
            .is_none_or(|previous| previous.fingerprint != next.fingerprint);
        let remote_cleared = previous.remote.is_some() && remote.is_none();
        inner.retain(
            cwd,
            Entry {
                local: Some(next),
                remote,
            },
        );
        drop(inner);
        state.publish(cwd, branch_of(&local), observation);
        let mut inner = state.owner().inner();
        if publish && remote_cleared {
            inner.emit(cwd, None, Some(Value::Null));
        }
        if publish && local_changed {
            inner.emit(cwd, Some(local.clone()), None);
        }
    }
    local
}

/// `updateCachedRemoteStatus`: a remote read for another branch than the cached local is dropped.
fn update_cached_remote(
    state: &VcsState,
    cwd: &str,
    remote: Option<Arc<CachedRemote>>,
    publish: bool,
) -> Value {
    let mut inner = state.owner().inner();
    inner.upstream_reads.remove(cwd);
    let previous = inner.cache.get(cwd).cloned().unwrap_or_default();
    let next = match (remote, &previous.local) {
        (Some(remote), Some(local)) if remote.branch == ref_name(&local.value) => Some(remote),
        _ => None,
    };
    let changed =
        previous.remote.as_ref().map(|r| &r.fingerprint) != next.as_ref().map(|r| &r.fingerprint);
    let value = next
        .as_ref()
        .map_or(Value::Null, |remote| remote.value.clone());
    inner.retain(
        cwd,
        Entry {
            remote: next,
            ..previous
        },
    );
    if publish && changed {
        inner.emit(cwd, None, Some(value.clone()));
    }
    value
}

fn cached_remote(branch: Option<String>, value: Value) -> Arc<CachedRemote> {
    Arc::new(CachedRemote {
        branch,
        fingerprint: fingerprint(&value),
        value,
    })
}

/// `loadLocalStatus`.
pub async fn load_local(state: &Arc<VcsState>, cwd: &str, publish: bool) -> R<Value> {
    let observation = state.next_observation();
    let read = read_local_status(state, cwd).await?;
    Ok(update_cached_local(state, cwd, read, observation, publish))
}

/// `workflow.currentBranch`.
async fn current_branch(state: &VcsState, cwd: &str) -> R<Option<String>> {
    let git = status_git(state)?;
    Ok(crate::vcs_branch::current_branch(state, &git, cwd)
        .await?
        .ref_name)
}

/// `getOrLoadLocalStatus`, for a caller holding the checkout's lock.
pub async fn get_or_load_local_unlocked(state: &Arc<VcsState>, cwd: &str) -> R<Value> {
    let watch = state.ready_watch(cwd);
    let generation = state.head_generation(cwd);
    let confirm = |value: Value| {
        state.confirm(cwd, watch, generation);
        value
    };
    let cached = state.owner().cached(cwd).and_then(|entry| entry.local);
    let Some(cached) = cached else {
        return Ok(confirm(load_local(state, cwd, false).await?));
    };
    if cached.includes_branch_changes || !state.owner().wants_branch_changes(cwd) {
        if watch.is_some() && state.confirmed_under(cwd) == watch {
            return Ok(cached.value.clone());
        }
        if current_branch(state, cwd).await? == ref_name(&cached.value) {
            return Ok(confirm(cached.value.clone()));
        }
    }
    Ok(confirm(load_local(state, cwd, true).await?))
}

async fn get_or_load_local(state: &Arc<VcsState>, cwd: &str) -> R<Value> {
    let _lock = state.lock(cwd).await;
    get_or_load_local_unlocked(state, cwd).await
}

/// `getStatusParts`.
async fn status_parts(state: &Arc<VcsState>, cwd: &str) -> R<(Value, Value)> {
    if let Some(Entry {
        local: Some(local),
        remote,
    }) = state.owner().cached(cwd)
    {
        let remote = remote.map_or(Value::Null, |remote| remote.value.clone());
        return Ok((local.value.clone(), remote));
    }
    Ok((get_or_load_local(state, cwd).await?, Value::Null))
}

/// `withRemoteWriteLock`.
async fn with_remote_write_lock<T>(
    state: &Arc<VcsState>,
    cwd: &str,
    work: impl Future<Output = T>,
) -> T {
    let _active = Lease::new(state, cwd, LeaseKind::RemoteRead);
    let _lock = state.owner().remote_locks.lock(cwd).await;
    work.await
}

/// `refreshLocalStatusCore`: a refresh that started after a request saw every
/// change it could mean, so queued callers share it.
async fn refresh_local_status_core(state: &Arc<VcsState>, cwd: &str) -> R<Value> {
    let requested_at = {
        let mut inner = state.owner().inner();
        let requested = inner
            .local_refresh_requests
            .entry(cwd.to_string())
            .or_default();
        *requested += 1;
        *requested
    };
    let _lock = state.lock(cwd).await;
    let started_at = {
        let inner = state.owner().inner();
        if let Some(shared) = inner.local_refresh_results.get(cwd)
            && shared.started_at >= requested_at
            && (shared.includes_branch_changes || !inner.wants_branch_changes(cwd))
        {
            return Ok(shared.local.clone());
        }
        inner
            .local_refresh_requests
            .get(cwd)
            .copied()
            .unwrap_or(requested_at)
    };
    let observation = state.next_observation();
    let read = read_local_status(state, cwd).await?;
    state.owner().inner().local_refresh_results.insert(
        cwd.to_string(),
        LocalRefreshResult {
            started_at,
            local: read.local.clone(),
            includes_branch_changes: read.includes_branch_changes,
        },
    );
    Ok(update_cached_local(state, cwd, read, observation, true))
}

struct Divergence {
    ref_name: String,
    ahead_count: Value,
    behind_count: Value,
    details: Value,
}

/// `workflow.upstreamDivergence`: remote details without a fetch.
async fn upstream_divergence(state: &VcsState, cwd: &str) -> R<Option<Divergence>> {
    let git = status_git(state)?;
    let details = remote::read_remote_details(
        state.status_caches(),
        &git,
        cwd,
        true,
        &remote::Head::default(),
    )
    .await
    .ok_or(Unanswered)?;
    let branch = details.get("branch").and_then(Value::as_str);
    if details.get("hasUpstream") != Some(&Value::Bool(true)) {
        return Ok(None);
    }
    let Some(ref_name) = branch.map(str::to_string) else {
        return Ok(None);
    };
    Ok(Some(Divergence {
        ref_name,
        ahead_count: details.get("aheadCount").cloned().unwrap_or(json!(0)),
        behind_count: details.get("behindCount").cloned().unwrap_or(json!(0)),
        details,
    }))
}

fn with_divergence(remote: &Value, ahead: &Value, behind: &Value) -> Value {
    let mut value = remote.clone();
    if let Some(fields) = value.as_object_mut() {
        fields.insert("aheadCount".into(), ahead.clone());
        fields.insert("behindCount".into(), behind.clone());
    }
    value
}

/// `refreshLocalStatus`: divergence is local git data, so a turn end updates it
/// without waiting for a forge lookup.
pub async fn refresh_local_status(state: &Arc<VcsState>, raw_cwd: String) -> R<Value> {
    status_git(state)?;
    let cwd = normalize_cwd(raw_cwd).await;
    state.owner().inner().upstream_reads.remove(&cwd);
    let local = refresh_local_status_core(state, &cwd).await?;
    let has_upstream = state
        .owner()
        .cached(&cwd)
        .and_then(|entry| entry.remote)
        .is_some_and(|remote| remote.value.get("hasUpstream") == Some(&Value::Bool(true)));
    if has_upstream {
        let divergence = upstream_divergence(state, &cwd).await?;
        let latest = state.owner().cached(&cwd).and_then(|entry| entry.remote);
        if let (Some(divergence), Some(latest)) = (divergence, latest)
            && !latest.value.is_null()
            && latest.branch.as_deref() == Some(divergence.ref_name.as_str())
        {
            let value = with_divergence(
                &latest.value,
                &divergence.ahead_count,
                &divergence.behind_count,
            );
            let remote = cached_remote(Some(divergence.ref_name.clone()), value);
            update_cached_remote(state, &cwd, Some(remote), true);
            state
                .owner()
                .inner()
                .upstream_reads
                .insert(cwd.clone(), divergence.details);
        }
    }
    Ok(local)
}

#[derive(Default)]
struct RemoteOptions {
    refresh_upstream: bool,
    refresh_missing_pull_request: bool,
    status_details: Option<Value>,
}

/// `workflow.remoteStatus`: the remote details read here, after Node's fetch when
/// asked, completed by Node's pull request lookup.
async fn remote_status_value(state: &VcsState, cwd: &str, options: &RemoteOptions) -> R<Value> {
    let git = status_git(state)?;
    if !crate::vcs_branch::is_repository(state, &git, cwd).await? {
        return Ok(Value::Null);
    }
    let details = match &options.status_details {
        Some(details) => details.clone(),
        None => {
            let head = if options.refresh_upstream {
                match call(state, FETCH_FOR_STATUS, json!({ "cwd": cwd }), CALL_TIMEOUT).await? {
                    Value::Null => return Ok(Value::Null),
                    head => remote::Head {
                        branch_ref: head
                            .get("branchRef")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        upstream_remote_name: head
                            .get("upstreamRemoteName")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                    },
                }
            } else {
                remote::Head::default()
            };
            remote::read_remote_details(state.status_caches(), &git, cwd, true, &head)
                .await
                .ok_or(Unanswered)?
        }
    };
    super::pull_request_status(state, cwd, details, options.refresh_missing_pull_request)
        .await
        .ok_or(Unanswered)
}

async fn call(state: &VcsState, tag: &str, payload: Value, timeout: Duration) -> R<Value> {
    state
        .node()
        .call(tag, payload, timeout)
        .await
        .map_err(|_| Unanswered)
}

fn same_remote(a: &Option<Arc<CachedRemote>>, b: &Option<Arc<CachedRemote>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        (None, None) => true,
        _ => false,
    }
}

/// `readRemoteStatus` of the broadcaster: `None` when HEAD moved during the read.
async fn read_remote_status(
    state: &Arc<VcsState>,
    cwd: &str,
    mut options: RemoteOptions,
) -> R<Option<Arc<CachedRemote>>> {
    let branch = current_branch(state, cwd).await?;
    let previous = state.owner().cached(cwd).and_then(|entry| entry.remote);
    if options
        .status_details
        .as_ref()
        .is_some_and(|details| details.get("branch").and_then(Value::as_str) != branch.as_deref())
    {
        options.status_details = None;
    }
    let remote = remote_status_value(state, cwd, &options).await?;
    let latest = state.owner().cached(cwd).and_then(|entry| entry.remote);
    // An overlapping turn refresh and fetch can both move divergence during the forge lookup.
    let refreshed = if remote.get("hasUpstream") == Some(&Value::Bool(true))
        && !same_remote(&latest, &previous)
        && latest
            .as_ref()
            .is_some_and(|latest| latest.branch == branch)
    {
        upstream_divergence(state, cwd).await?
    } else {
        None
    };
    let value = match refreshed {
        Some(refreshed) if !remote.is_null() && Some(&refreshed.ref_name) == branch.as_ref() => {
            with_divergence(&remote, &refreshed.ahead_count, &refreshed.behind_count)
        }
        _ => remote,
    };
    let current = current_branch(state, cwd).await?;
    let cached_branch = state
        .owner()
        .cached(cwd)
        .and_then(|entry| entry.local)
        .map(|local| ref_name(&local.value));
    if branch != current || cached_branch != Some(current.clone()) {
        refresh_local_status_core(state, cwd).await?;
    }
    Ok((branch == current).then(|| cached_remote(branch, value)))
}

/// `maybeAutoPull`: Node runs the policy and the pull; this reconciles after.
async fn maybe_auto_pull(
    state: &Arc<VcsState>,
    cwd: &str,
    remote_read: &Option<Arc<CachedRemote>>,
    policy_cwds: &[String],
) -> R<Option<(Value, Value)>> {
    let Some(read) = remote_read else {
        return Ok(None);
    };
    let remote = &read.value;
    let count = |key: &str| remote.get(key).and_then(Value::as_f64).unwrap_or(0.0);
    if remote.get("hasUpstream") != Some(&Value::Bool(true))
        || count("aheadCount") > 0.0
        || count("behindCount") <= 0.0
    {
        return Ok(None);
    }
    let payload = json!({ "cwd": cwd, "branch": read.branch, "policyCwds": policy_cwds });
    let answer = match call(state, AUTO_PULL, payload, AUTO_PULL_TIMEOUT).await {
        Ok(answer) => answer,
        Err(Unanswered) => {
            eprintln!("ortresd: Node did not answer an automatic pull");
            return Ok(None);
        }
    };
    if answer.get("attempted") != Some(&Value::Bool(true)) {
        return Ok(None);
    }
    if answer.get("pulled") == Some(&Value::Bool(true)) {
        let reconciled = async {
            refresh_local_status_core(state, cwd).await?;
            let refreshed = read_remote_status(state, cwd, RemoteOptions::default()).await?;
            update_cached_remote(state, cwd, refreshed, true);
            status_parts(state, cwd).await
        }
        .await;
        if let Ok(parts) = reconciled {
            return Ok(Some(parts));
        }
        eprintln!("ortresd: reading status after an automatic pull failed");
    }
    // A pull or its follow-up reads can fail after local state changed.
    refresh_local_status_core(state, cwd).await?;
    update_cached_remote(state, cwd, remote_read.clone(), true);
    Ok(Some(status_parts(state, cwd).await?))
}

/// `readLocalStatusRefSnapshot`: refs, HEAD and shallow boundaries.
async fn local_ref_snapshot(state: &VcsState, cwd: &str) -> Option<String> {
    let git = state.git()?;
    let runner = local::Runner {
        git: &git,
        caches: state.status_caches(),
    };
    let refs = runner
        .exec(
            cwd,
            &["show-ref", "--head"],
            &[],
            None,
            REF_SNAPSHOT_MAX,
            GIT_TIMEOUT,
        )
        .await
        .ok()?;
    if refs.code != Some(0) {
        return None;
    }
    let head = runner
        .run(cwd, &["symbolic-ref", "--quiet", "HEAD"])
        .await
        .ok()?;
    // Exit 1 means detached HEAD; other failures require a full status read.
    if !matches!(head.code, Some(0 | 1)) {
        return None;
    }
    // Deepening a shallow clone changes ancestry without moving refs.
    let common_dir = remote::common_dir(&runner, cwd).await.ok()?;
    let shallow_path = std::path::Path::new(&common_dir).join("shallow");
    let shallow = if shallow_path.exists() {
        std::fs::read_to_string(&shallow_path).ok()?
    } else {
        String::new()
    };
    Some(format!("{}\0{}\0{shallow}", refs.stdout, head.stdout))
}

/// `readRefSnapshot`: the local refs plus the paths of the linked worktrees.
async fn ref_snapshot(state: &VcsState, cwd: &str, refs: Option<String>) -> Option<String> {
    let refs = match refs {
        Some(refs) => refs,
        None => local_ref_snapshot(state, cwd).await?,
    };
    let git = state.git()?;
    let runner = local::Runner {
        git: &git,
        caches: state.status_caches(),
    };
    let common_dir = remote::common_dir(&runner, cwd).await.ok()?;
    let list_cwd = crate::list_refs::parent_if_dot_git(&common_dir);
    let worktrees = tokio::time::timeout(
        WORKTREES_TIMEOUT,
        crate::list_refs::worktree_paths(&git, &list_cwd, &common_dir),
    )
    .await
    .ok()???;
    let mut stamps: Vec<String> = worktrees
        .iter()
        .map(|(branch, path)| json!([branch, path]).to_string())
        .collect();
    // JavaScript sorts by UTF-16 code units.
    stamps.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    Some(format!("{refs}\0{}", stamps.join("\n")))
}

/// `refreshRemoteStatus`. `refs_at_local_read` holds the refs this caller's last
/// local read saw; the local re-read is skipped while they hold.
async fn refresh_remote_status(
    state: &Arc<VcsState>,
    cwd: &str,
    refresh_upstream: bool,
    policy_cwds: &[String],
    refs_at_local_read: Option<&Mutex<Option<String>>>,
) -> R<Value> {
    with_remote_write_lock(state, cwd, async {
        let remote_read = read_remote_status(
            state,
            cwd,
            RemoteOptions {
                refresh_upstream,
                ..RemoteOptions::default()
            },
        )
        .await?;
        let pulled = if refresh_upstream {
            maybe_auto_pull(state, cwd, &remote_read, policy_cwds).await?
        } else {
            None
        };
        if let Some((_, remote)) = pulled {
            return Ok(remote);
        }
        // Base refs and merge bases can move without changing divergence counts.
        match refs_at_local_read {
            None => {
                refresh_local_status_core(state, cwd).await?;
            }
            Some(seen) => {
                let refs = local_ref_snapshot(state, cwd).await;
                let held =
                    refs.is_some() && *seen.lock().unwrap_or_else(PoisonError::into_inner) == refs;
                if !held {
                    *seen.lock().unwrap_or_else(PoisonError::into_inner) = None;
                    refresh_local_status_core(state, cwd).await?;
                    *seen.lock().unwrap_or_else(PoisonError::into_inner) = refs;
                }
            }
        }
        Ok(update_cached_remote(state, cwd, remote_read, true))
    })
    .await
}

/// The fetch interval and whether background work may run for `demand_cwds`.
struct Policy {
    fetch_interval: Duration,
    should_run: bool,
}

async fn policy(state: &VcsState, demand_cwds: &[String]) -> Policy {
    let payload = json!({ "demandCwds": demand_cwds });
    match call(state, STATUS_POLICY, payload, CALL_TIMEOUT).await {
        Ok(answer) => Policy {
            fetch_interval: answer
                .get("fetchIntervalMs")
                .and_then(Value::as_f64)
                .filter(|ms| ms.is_finite() && *ms >= 0.0)
                .map_or(DEFAULT_FETCH_INTERVAL, |ms| {
                    Duration::from_secs_f64(ms / 1000.0)
                }),
            should_run: answer.get("shouldRun") == Some(&Value::Bool(true)),
        },
        // Without Node there is nothing to fetch or look up.
        Err(Unanswered) => Policy {
            fetch_interval: DEFAULT_FETCH_INTERVAL,
            should_run: false,
        },
    }
}

/// `refreshRemoteAndLocalTotals`.
async fn refresh_remote_and_local_totals(
    state: &Arc<VcsState>,
    cwd: &str,
    policy_cwd: &str,
    refs_before_local_read: Option<String>,
) -> R<(Value, Option<String>)> {
    with_remote_write_lock(state, cwd, async {
        let refresh_upstream = !policy(state, &[]).await.fetch_interval.is_zero();
        // Bump the PR lookup epoch after earlier remote writers have finished.
        let _ = call(
            state,
            INVALIDATE_STATUS,
            json!({ "cwd": cwd }),
            CALL_TIMEOUT,
        )
        .await;
        let remote_read = read_remote_status(
            state,
            cwd,
            RemoteOptions {
                refresh_upstream,
                ..RemoteOptions::default()
            },
        )
        .await?;
        // Without a fetch, the cached behind count cannot justify an automatic pull.
        if refresh_upstream
            && let Some((local, remote)) =
                maybe_auto_pull(state, cwd, &remote_read, &[policy_cwd.to_string()]).await?
        {
            return Ok((merge(&local, &remote), None));
        }
        update_cached_remote(state, cwd, remote_read, true);
        // A fetch, ours or not, can move the base used for local Changes totals.
        let refs = match &refs_before_local_read {
            None => None,
            Some(_) => local_ref_snapshot(state, cwd).await,
        };
        if refs.is_none() || refs != refs_before_local_read {
            refresh_local_status_core(state, cwd).await?;
        }
        let (local, remote) = status_parts(state, cwd).await?;
        Ok((merge(&local, &remote), refs))
    })
    .await
}

/// `refreshStatus` itself, without the queue.
async fn refresh_status_now(state: &Arc<VcsState>, raw_cwd: &str, local_only: bool) -> R<Value> {
    let cwd = normalize_cwd(raw_cwd.to_string()).await;
    let _demand = Lease::new(state, &cwd, LeaseKind::BranchChanges);
    if local_only {
        let (refs, local) = tokio::join!(
            ref_snapshot(state, &cwd, None),
            refresh_local_status_core(state, &cwd)
        );
        local?;
        // Never cache a remote here: readers take `value: null` as "read and found no PR".
        let (local, remote) = status_parts(state, &cwd).await?;
        return Ok(with_refs_digest(merge(&local, &remote), refs.as_deref()));
    }
    let refs_before = local_ref_snapshot(state, &cwd).await;
    refresh_local_status_core(state, &cwd).await?;
    let (status, refs) = refresh_remote_and_local_totals(state, &cwd, raw_cwd, refs_before).await?;
    let refs = match refs {
        None => None,
        Some(refs) => ref_snapshot(state, &cwd, Some(refs)).await,
    };
    Ok(with_refs_digest(status, refs.as_deref()))
}

/// `vcs.refreshStatus`: overlapping full refreshes share one follow-up, which
/// runs on its own so one caller leaving does not cancel it for the rest.
pub async fn refresh_status(state: &Arc<VcsState>, raw_cwd: String, local_only: bool) -> R<Value> {
    status_git(state)?;
    if local_only {
        return refresh_status_now(state, &raw_cwd, true).await;
    }
    let (requested, _) = watch::channel(None);
    let shared = {
        let mut inner = state.owner().inner();
        match inner.queued_refreshes.get_mut(&raw_cwd) {
            None => {
                inner.queued_refreshes.insert(raw_cwd.clone(), None);
                tokio::spawn(run_queued_refreshes(
                    state.clone(),
                    raw_cwd.clone(),
                    requested.clone(),
                ));
                requested
            }
            Some(follow_up) => follow_up.get_or_insert(requested).clone(),
        }
    };
    let mut result = shared.subscribe();
    let done = result.wait_for(Option::is_some).await;
    match done.as_deref() {
        Ok(Some(result)) => result.clone(),
        _ => Err(Unanswered),
    }
}

/// `read`, whose panic counts as a failure: a refresh that others wait for must end.
async fn caught<T>(read: impl Future<Output = R<T>>) -> R<T> {
    AssertUnwindSafe(read)
        .catch_unwind()
        .await
        .unwrap_or(Err(Unanswered))
}

async fn run_queued_refreshes(state: Arc<VcsState>, raw_cwd: String, first: SharedRefresh) {
    let mut next = Some(first);
    while let Some(shared) = next {
        let result = caught(refresh_status_now(&state, &raw_cwd, false)).await;
        shared.send_replace(Some(result));
        let mut inner = state.owner().inner();
        next = match inner.queued_refreshes.get_mut(&raw_cwd) {
            Some(follow_up @ Some(_)) => follow_up.take(),
            _ => {
                inner.queued_refreshes.remove(&raw_cwd);
                None
            }
        };
    }
}

/// `getStatus`: the cached status, read once when missing.
pub async fn get_status(state: &Arc<VcsState>, raw_cwd: String) -> R<Value> {
    status_git(state)?;
    let cwd = normalize_cwd(raw_cwd).await;
    let _demand = Lease::new(state, &cwd, LeaseKind::BranchChanges);
    get_or_load_local(state, &cwd).await?;
    if let Some(Entry {
        local: Some(local),
        remote: Some(remote),
    }) = state.owner().cached(&cwd)
    {
        return Ok(merge(&local.value, &remote.value));
    }
    with_remote_write_lock(state, &cwd, async {
        let latest = state.owner().cached(&cwd).and_then(|entry| entry.remote);
        let remote = match latest {
            Some(remote) => Some(remote),
            None => {
                let refresh_upstream = !policy(state, &[]).await.fetch_interval.is_zero();
                let options = RemoteOptions {
                    refresh_upstream,
                    ..RemoteOptions::default()
                };
                read_remote_status(state, &cwd, options).await?
            }
        };
        update_cached_remote(state, &cwd, remote, false);
        let (local, remote) = status_parts(state, &cwd).await?;
        Ok(merge(&local, &remote))
    })
    .await
}

/// `refreshAfterCheckout`: returns once the new branch is published, and
/// finishes the slower remote read on its own, so a client leaving mid-switch
/// still leaves status correct.
pub async fn refresh_after_checkout(state: &Arc<VcsState>, raw_cwd: String) -> R<()> {
    status_git(state)?;
    let cwd = normalize_cwd(raw_cwd.clone()).await;
    let (local_done, mut done) = tokio::sync::oneshot::channel::<()>();
    let state = state.clone();
    tokio::spawn(async move {
        let local = refresh_local_status_core(&state, &cwd).await;
        drop(local_done);
        let refreshed = match local {
            Ok(_) => refresh_remote_and_local_totals(&state, &cwd, &raw_cwd, None)
                .await
                .map(drop),
            Err(failure) => Err(failure),
        };
        if refreshed.is_err() {
            eprintln!("ortresd: refreshing status after a checkout failed");
        }
    });
    let _ = (&mut done).await;
    Ok(())
}

/// `refreshPullRequestStatus`: turn completion updates divergence even while
/// background polling is paused.
pub async fn refresh_pull_request_status(state: &Arc<VcsState>, raw_cwd: String) -> R<Value> {
    status_git(state)?;
    let cwd = normalize_cwd(raw_cwd).await;
    with_remote_write_lock(state, &cwd, async {
        let Some(cached) = state.owner().cached(&cwd) else {
            return Ok(Value::Null);
        };
        if cached
            .remote
            .as_ref()
            .is_some_and(|remote| remote.value.is_null())
        {
            return Ok(Value::Null);
        }
        let status_details = state.owner().inner().upstream_reads.remove(&cwd);
        let options = RemoteOptions {
            refresh_upstream: false,
            refresh_missing_pull_request: true,
            status_details,
        };
        let remote_read = read_remote_status(state, &cwd, options).await?;
        Ok(update_cached_remote(state, &cwd, remote_read, true))
    })
    .await
}

/// `reconcileCheckedOutRef`: a checkout outside Ortres calls no refresh, so the
/// HEAD watch rereads detailed status, remote too but without a fetch.
pub async fn reconcile_checked_out_ref(state: &Arc<VcsState>, cwd: &str) -> R<()> {
    if !state.owner().has_detailed_subscribers(cwd) {
        return Ok(());
    }
    let has_remote = state
        .owner()
        .cached(cwd)
        .is_some_and(|entry| entry.remote.is_some());
    if has_remote {
        refresh_remote_status(state, cwd, false, &[cwd.to_string()], None).await?;
    } else {
        refresh_local_status_core(state, cwd).await?;
    }
    Ok(())
}

/// `makeRemoteRefreshLoop`: polls remote status for as long as a subscriber wants it.
async fn poll_remote(
    state: Arc<VcsState>,
    cwd: String,
    demand_cwds: Arc<Mutex<BTreeMap<String, usize>>>,
    refresh_immediately: bool,
) {
    let mut consecutive_failures = 0u32;
    let mut needs_initial_refresh = refresh_immediately;
    let refs_at_local_read = Mutex::new(None);
    if !refresh_immediately {
        let interval = policy(&state, &[]).await.fetch_interval;
        tokio::time::sleep(active_interval(interval)).await;
    }
    loop {
        let demand: Vec<String> = demand_cwds
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .keys()
            .cloned()
            .collect();
        let policy = policy(&state, &demand).await;
        let active = active_interval(policy.fetch_interval);
        let delay = if (policy.fetch_interval.is_zero() && !needs_initial_refresh)
            || !(needs_initial_refresh || policy.should_run)
        {
            active
        } else {
            let refreshed = caught(refresh_remote_status(
                &state,
                &cwd,
                !policy.fetch_interval.is_zero(),
                &demand,
                Some(&refs_at_local_read),
            ))
            .await;
            if refreshed.is_ok() {
                needs_initial_refresh = false;
                consecutive_failures = 0;
                active
            } else {
                consecutive_failures += 1;
                let delay = failure_delay(consecutive_failures, active);
                eprintln!(
                    "ortresd: VCS remote status refresh failed ({consecutive_failures} in a row, next in {}s)",
                    delay.as_secs()
                );
                delay
            }
        };
        tokio::time::sleep(delay).await;
    }
}

fn active_interval(configured: Duration) -> Duration {
    if configured.is_zero() {
        DEFAULT_FETCH_INTERVAL
    } else {
        configured
    }
}

/// Values of a request Node already decoded, for the handlers in internal.rs and methods.rs.
pub fn flag(payload: &Value, key: &str) -> Option<bool> {
    match payload.get(key) {
        None => Some(false),
        Some(value) => value.as_bool(),
    }
}

/// A subscriber's hold on the remote poller of one checkout.
struct PollerLease {
    state: Arc<VcsState>,
    cwd: String,
    demand_cwd: String,
}

/// `retainRemotePoller`.
fn retain_poller(
    state: &Arc<VcsState>,
    cwd: &str,
    demand_cwd: &str,
    refresh_immediately: bool,
) -> PollerLease {
    let mut inner = state.owner().inner();
    match inner.pollers.get_mut(cwd) {
        Some(existing) => {
            existing.subscribers += 1;
            *existing
                .demand_cwds
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(demand_cwd.to_string())
                .or_default() += 1;
        }
        None => {
            let demand_cwds = Arc::new(Mutex::new(BTreeMap::from([(demand_cwd.to_string(), 1)])));
            let task = tokio::spawn(poll_remote(
                state.clone(),
                cwd.to_string(),
                demand_cwds.clone(),
                refresh_immediately,
            ));
            inner.pollers.insert(
                cwd.to_string(),
                Poller {
                    task,
                    subscribers: 1,
                    demand_cwds,
                },
            );
        }
    }
    PollerLease {
        state: state.clone(),
        cwd: cwd.to_string(),
        demand_cwd: demand_cwd.to_string(),
    }
}

impl Drop for PollerLease {
    /// `releaseRemotePoller`.
    fn drop(&mut self) {
        let mut inner = self.state.owner().inner();
        let Some(existing) = inner.pollers.get_mut(&self.cwd) else {
            return;
        };
        if existing.subscribers > 1 {
            existing.subscribers -= 1;
            let mut demand = existing
                .demand_cwds
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            match demand.get_mut(&self.demand_cwd) {
                Some(count) if *count > 1 => *count -= 1,
                _ => {
                    demand.remove(&self.demand_cwd);
                }
            }
            return;
        }
        if let Some(ended) = inner.pollers.remove(&self.cwd) {
            ended.task.abort();
        }
    }
}

/// What a status that could not be read is told of.
pub const LOCAL_STATUS: &str = "GitWorkflowService.localStatus";

/// What a subscriber holds for the life of its stream.
struct Subscription {
    changes: watch::Receiver<Published>,
    seen_local: u64,
    seen_remote: u64,
    // Released in reverse: the poller first, as Node's `Stream.ensuring` does.
    _poller: Option<PollerLease>,
    _watch: crate::vcs_branch::WatchLease,
    _demand: Option<Lease>,
    _detailed: Lease,
}

fn revision_of(part: &Option<(u64, Arc<Value>)>) -> u64 {
    part.as_ref().map_or(0, |(revision, _)| *revision)
}

/// `streamStatus` (`subscribeVcsStatus`): a snapshot, then each published
/// change. Fails only before its first value, when Node has to answer.
pub fn stream_status(state: Arc<VcsState>, raw_cwd: String, include_remote: bool) -> ChunkStream {
    stream::once(async move {
        let Ok(_) = status_git(&state) else {
            return stream::once(future::ready(Err(crate::methods::hand_back()))).boxed();
        };
        let cwd = normalize_cwd(raw_cwd.clone()).await;
        let detailed = Lease::new(&state, &cwd, LeaseKind::Detailed);
        let demand = include_remote.then(|| Lease::new(&state, &cwd, LeaseKind::BranchChanges));
        let mut changes = {
            let mut inner = state.owner().inner();
            inner
                .channels
                .entry(cwd.clone())
                .or_insert_with(|| watch::Sender::new(Published::default()))
                .subscribe()
        };
        let (seen_local, seen_remote) = {
            let published = changes.borrow_and_update();
            (
                revision_of(&published.local),
                revision_of(&published.remote),
            )
        };
        // Watch before reading so a checkout in between still publishes.
        let mut head_watch = state.retain_watch(&cwd);
        head_watch.ready().await;
        let Ok(local) = get_or_load_local(&state, &cwd).await else {
            let left = crate::methods::hand_back();
            let failure = unread(LOCAL_STATUS, &cwd, left).await;
            return stream::once(future::ready(Err(failure))).boxed();
        };
        let cached_remote = state.owner().cached(&cwd).and_then(|entry| entry.remote);
        let remote = cached_remote
            .as_ref()
            .map_or(Value::Null, |remote| remote.value.clone());
        let poller =
            include_remote.then(|| retain_poller(&state, &cwd, &raw_cwd, cached_remote.is_none()));
        let first = Ok(vec![json!({
            "_tag": "snapshot",
            "local": local,
            "remote": remote,
        })]);
        let subscription = Subscription {
            changes,
            seen_local,
            seen_remote,
            _poller: poller,
            _watch: head_watch,
            _demand: demand,
            _detailed: detailed,
        };
        let later = stream::unfold(subscription, |mut subscription| async move {
            loop {
                subscription.changes.changed().await.ok()?;
                let published = subscription.changes.borrow_and_update().clone();
                let mut events: Vec<(u64, Value)> = Vec::new();
                if let Some((revision, local)) = &published.local
                    && *revision > subscription.seen_local
                {
                    subscription.seen_local = *revision;
                    let event = json!({ "_tag": "localUpdated", "local": local.as_ref() });
                    events.push((*revision, event));
                }
                if let Some((revision, remote)) = &published.remote
                    && *revision > subscription.seen_remote
                {
                    subscription.seen_remote = *revision;
                    let event = json!({ "_tag": "remoteUpdated", "remote": remote.as_ref() });
                    events.push((*revision, event));
                }
                if events.is_empty() {
                    continue;
                }
                events.sort_by_key(|(revision, _)| *revision);
                let values = events.into_iter().map(|(_, event)| event).collect();
                return Some((Ok(values), subscription));
            }
        });
        stream::once(future::ready(first)).chain(later).boxed()
    })
    .flatten()
    .boxed()
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use std::path::Path;
    use std::process::Command;

    fn run_git(cwd: &Path, args: &[&str]) -> Result<String, String> {
        let output = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "init.defaultBranch=main",
            ])
            .args(args)
            .current_dir(cwd)
            .output()
            .map_err(|e| e.to_string())?;
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).into_owned())
        } else {
            Err(String::from_utf8_lossy(&output.stderr).into_owned())
        }
    }

    fn state() -> Arc<VcsState> {
        let state = Arc::new(VcsState::default());
        state.set_git(Some("git".into()));
        state.set_collation_ported(true);
        state
    }

    fn real(path: &Path) -> Result<String, String> {
        ortres_fs::read_file::node_realpath(&path.to_string_lossy()).map_err(|e| e.to_string())
    }

    /// A bare origin, a clone that tracks it, and the clone's path.
    fn repositories() -> Result<(tempfile::TempDir, String), String> {
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        let root = dir.path();
        run_git(root, &["init", "-q", "--bare", "origin.git"])?;
        run_git(root, &["clone", "-q", "origin.git", "clone"])?;
        let clone = root.join("clone");
        std::fs::write(clone.join("a.txt"), "one\n").map_err(|e| e.to_string())?;
        run_git(&clone, &["add", "a.txt"])?;
        run_git(&clone, &["commit", "-q", "-m", "one"])?;
        run_git(&clone, &["push", "-q", "-u", "origin", "main"])?;
        let cwd = real(&clone)?;
        Ok((dir, cwd))
    }

    async fn next(stream: &mut ChunkStream) -> Result<Vec<Value>, String> {
        tokio::time::timeout(Duration::from_secs(20), stream.next())
            .await
            .map_err(|_| "timed out".to_string())?
            .ok_or_else(|| "ended".to_string())?
            .map_err(|failure| format!("{failure:?}"))
    }

    /// Answers Node's callbacks the way the stand-in in each test needs.
    fn fake_node(
        state: &Arc<VcsState>,
        answer: impl Fn(&str, &Value) -> Value + Send + 'static,
    ) -> (tokio::task::JoinHandle<()>, Arc<Mutex<Vec<String>>>) {
        let mut requests = state.node().subscribe();
        let calls = state.node().clone();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        let task = tokio::spawn(async move {
            while let Some(Ok(batch)) = requests.next().await {
                for request in batch {
                    let tag = request["tag"].as_str().unwrap_or_default().to_string();
                    let id = request["id"].as_u64().unwrap_or_default();
                    let value = answer(&tag, &request["payload"]);
                    log.lock().unwrap_or_else(PoisonError::into_inner).push(tag);
                    calls.answer(id, ortres_protocol::Exit::Success(value));
                }
            }
        });
        (task, seen)
    }

    #[test]
    fn evicts_the_oldest_entries_it_does_not_need() {
        let mut inner = Inner::default();
        inner.detailed_subscribers.insert("/0".into(), 1);
        for index in 0..=CACHE_CAPACITY + 1 {
            inner.retain(&format!("/{index}"), Entry::default());
        }
        assert_eq!(inner.cache.len(), CACHE_CAPACITY);
        let order: Vec<_> = inner.cache.order.values().cloned().collect();
        assert_eq!(order.first().map(String::as_str), Some("/0"));
        assert_eq!(order.get(1).map(String::as_str), Some("/3"));
        // A read moves the entry to the end.
        inner.cached("/3");
        let order: Vec<_> = inner.cache.order.values().cloned().collect();
        assert_eq!(order.last().map(String::as_str), Some("/3"));
    }

    #[test]
    fn digests_refs_like_node() {
        let status = with_refs_digest(json!({ "isRepo": true }), Some("abc"));
        // sha256("abc"), first 32 hex digits.
        assert_eq!(
            status,
            json!({ "isRepo": true, "refsDigest": "ba7816bf8f01cfea414140de5dae2223" })
        );
        assert_eq!(with_refs_digest(json!({}), None), json!({}));
    }

    #[test]
    fn merges_parts_in_node_order() {
        let local = json!({ "isRepo": false, "refName": null });
        assert_eq!(
            merge(&local, &Value::Null).to_string(),
            r#"{"isRepo":false,"refName":null,"hasUpstream":false,"aheadCount":0,"behindCount":0,"aheadOfDefaultCount":0,"pr":null}"#
        );
    }

    #[test]
    fn backs_off_failed_polls() {
        let interval = Duration::from_secs(30);
        assert_eq!(failure_delay(1, interval), Duration::from_secs(30));
        assert_eq!(failure_delay(2, interval), Duration::from_secs(60));
        assert_eq!(failure_delay(9, interval), FAILURE_MAX_DELAY);
        assert_eq!(
            failure_delay(1, Duration::from_secs(120)),
            Duration::from_secs(120)
        );
    }

    #[tokio::test]
    async fn streams_local_changes_without_node() -> Result<(), String> {
        let state = state();
        let (_dir, cwd) = repositories()?;
        let mut events = stream_status(state.clone(), cwd.clone(), false);
        let snapshot = next(&mut events).await?;
        assert_eq!(snapshot[0]["_tag"], json!("snapshot"));
        assert_eq!(snapshot[0]["remote"], Value::Null);
        assert_eq!(snapshot[0]["local"]["refName"], json!("main"));
        assert_eq!(snapshot[0]["local"].get("branchChanges"), None);
        assert!(state.owner().has_detailed_subscribers(&cwd));

        std::fs::write(Path::new(&cwd).join("b.txt"), "two\n").map_err(|e| e.to_string())?;
        let local = refresh_local_status(&state, cwd.clone()).await?;
        assert_eq!(local["hasWorkingTreeChanges"], json!(true));
        assert_eq!(
            next(&mut events).await?,
            vec![json!({ "_tag": "localUpdated", "local": local })]
        );
        // The same status again publishes nothing.
        refresh_local_status(&state, cwd.clone()).await?;

        // A checkout in a terminal reaches subscribers through the HEAD watch.
        run_git(Path::new(&cwd), &["checkout", "-q", "-b", "side"])?;
        loop {
            let values = next(&mut events).await?;
            if values.last().and_then(|v| v["local"]["refName"].as_str()) == Some("side") {
                break;
            }
        }
        assert_eq!(
            state.current(&cwd).map(|(b, _)| b.ref_name),
            Some(Some("side".into()))
        );

        drop(events);
        assert!(!state.owner().has_detailed_subscribers(&cwd));
        Ok(())
    }

    /// A folder that was moved, or whose drive is not mounted, as Node was recorded with it.
    /// Windows does not move a folder while its HEAD is watched.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_folder_that_is_gone_is_no_repository_until_it_is_back() -> Result<(), String> {
        let state = state();
        let (_dir, cwd) = repositories()?;
        let mut events = stream_status(state.clone(), cwd.clone(), false);
        assert_eq!(next(&mut events).await?[0]["local"]["refName"], "main");

        let away = format!("{cwd}-away");
        std::fs::rename(&cwd, &away).map_err(|e| e.to_string())?;
        let gone = local::non_repository();
        assert_eq!(refresh_local_status(&state, cwd.clone()).await?, gone);
        assert_eq!(
            next(&mut events).await?,
            [json!({ "_tag": "localUpdated", "local": gone })]
        );
        let status = refresh_status(&state, cwd.clone(), true).await?;
        assert_eq!(status, merge(&gone, &Value::Null));
        // Clients keep watching threads whose worktree was removed.
        let mut late = stream_status(state.clone(), cwd.clone(), false);
        assert_eq!(
            next(&mut late).await?,
            [json!({ "_tag": "snapshot", "local": gone, "remote": null })]
        );
        let under_a_file = Path::new(&away).join("a.txt").join("x");
        let under_a_file = under_a_file.to_string_lossy().into_owned();
        assert_eq!(refresh_local_status(&state, under_a_file).await?, gone);
        let link = format!("{cwd}-link");
        std::os::unix::fs::symlink("nowhere", &link).map_err(|e| e.to_string())?;
        assert_eq!(refresh_local_status(&state, link).await?, gone);
        // A folder whose state cannot be read may still be there.
        let unreadable = format!("{cwd}-loop");
        std::os::unix::fs::symlink(&unreadable, &unreadable).map_err(|e| e.to_string())?;
        assert!(refresh_local_status(&state, unreadable).await.is_err());

        std::fs::rename(&away, &cwd).map_err(|e| e.to_string())?;
        let back = refresh_local_status(&state, cwd.clone()).await?;
        assert_eq!(back["refName"], "main");
        assert_eq!(
            next(&mut events).await?,
            [json!({ "_tag": "localUpdated", "local": back })]
        );
        Ok(())
    }

    #[tokio::test]
    async fn refreshes_local_only_with_a_refs_digest() -> Result<(), String> {
        let state = state();
        let (_dir, cwd) = repositories()?;
        let status = refresh_status(&state, cwd.clone(), true).await?;
        assert_eq!(status["refName"], json!("main"));
        assert_eq!(status["hasUpstream"], json!(false));
        assert!(status["branchChanges"].is_object());
        let digest = status["refsDigest"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        assert_eq!(digest.len(), 32);
        // The digest moves with the refs.
        run_git(Path::new(&cwd), &["branch", "other"])?;
        let moved = refresh_status(&state, cwd.clone(), true).await?;
        assert_ne!(moved["refsDigest"], json!(digest));
        Ok(())
    }

    #[tokio::test]
    async fn hands_back_without_node_collation_or_git() {
        let state = Arc::new(VcsState::default());
        state.set_git(Some("git".into()));
        let mut events = stream_status(state.clone(), "/nowhere".into(), true);
        assert_eq!(events.next().await, Some(Err(crate::methods::hand_back())));
        assert!(events.next().await.is_none());
        assert_eq!(
            refresh_status(&state, "/nowhere".into(), false).await,
            Err(Unanswered)
        );
    }

    #[tokio::test]
    async fn polls_remote_status_through_node_and_pulls_only_when_behind() -> Result<(), String> {
        let state = state();
        let (dir, cwd) = repositories()?;
        let pr = json!(null);
        let (node, calls) = fake_node(&state, move |tag, payload| match tag {
            STATUS_POLICY => json!({ "fetchIntervalMs": 30_000, "shouldRun": true }),
            FETCH_FOR_STATUS => json!({ "branchRef": "refs/heads/main\n" }),
            AUTO_PULL => json!({ "attempted": false, "pulled": false }),
            super::super::PULL_REQUEST_STATUS => {
                let details = &payload["details"];
                json!({
                    "hasUpstream": details["hasUpstream"],
                    "aheadCount": details["aheadCount"],
                    "behindCount": details["behindCount"],
                    "aheadOfDefaultCount": details["aheadOfDefaultCount"],
                    "pr": pr,
                })
            }
            _ => Value::Null,
        });
        let mut events = stream_status(state.clone(), cwd.clone(), true);
        let snapshot = next(&mut events).await?;
        assert_eq!(snapshot[0]["remote"], Value::Null);
        assert!(snapshot[0]["local"]["branchChanges"].is_object());
        // The first poll runs at once and publishes the remote.
        let remote = loop {
            let values = next(&mut events).await?;
            if let Some(remote) = values.iter().find(|v| v["_tag"] == json!("remoteUpdated")) {
                break remote["remote"].clone();
            }
        };
        assert_eq!(remote["hasUpstream"], json!(true));
        assert_eq!(remote["behindCount"], json!(0));
        let tags = calls.lock().unwrap_or_else(PoisonError::into_inner).clone();
        assert!(tags.contains(&FETCH_FOR_STATUS.to_string()));
        assert!(!tags.contains(&AUTO_PULL.to_string()));

        // Another clone pushes; a full refresh fetches through Node and asks it to pull.
        run_git(dir.path(), &["clone", "-q", "origin.git", "other"])?;
        let other = dir.path().join("other");
        std::fs::write(other.join("c.txt"), "three\n").map_err(|e| e.to_string())?;
        run_git(&other, &["add", "c.txt"])?;
        run_git(&other, &["commit", "-q", "-m", "three"])?;
        run_git(&other, &["push", "-q", "origin", "main"])?;
        run_git(Path::new(&cwd), &["fetch", "-q", "origin"])?;
        let status = refresh_status(&state, cwd.clone(), false).await?;
        assert_eq!(status["behindCount"], json!(1));
        assert!(status["refsDigest"].is_string());
        let tags = calls.lock().unwrap_or_else(PoisonError::into_inner).clone();
        assert!(tags.contains(&AUTO_PULL.to_string()));
        assert!(tags.contains(&INVALIDATE_STATUS.to_string()));

        // The cached status now carries the remote.
        let cached = get_status(&state, cwd.clone()).await?;
        assert_eq!(cached["behindCount"], json!(1));
        assert_eq!(
            refresh_pull_request_status(&state, cwd.clone()).await?["behindCount"],
            json!(1)
        );
        drop(events);
        node.abort();
        Ok(())
    }

    #[tokio::test]
    async fn queued_refreshes_share_one_follow_up() -> Result<(), String> {
        let state = state();
        let (_dir, cwd) = repositories()?;
        let (node, _) = fake_node(&state, |tag, _| match tag {
            STATUS_POLICY => json!({ "fetchIntervalMs": 0, "shouldRun": false }),
            super::super::PULL_REQUEST_STATUS => json!({
                "hasUpstream": true, "aheadCount": 0, "behindCount": 0,
                "aheadOfDefaultCount": 0, "pr": null,
            }),
            _ => Value::Null,
        });
        let results =
            futures::future::join_all((0..4).map(|_| refresh_status(&state, cwd.clone(), false)))
                .await;
        for result in &results {
            assert_eq!(
                result.as_ref().map(|s| s["refName"].clone()),
                Ok(json!("main"))
            );
        }
        assert!(state.owner().inner().queued_refreshes.is_empty());
        assert_eq!(state.owner().cached_cwds(), vec![cwd]);
        node.abort();
        Ok(())
    }
}

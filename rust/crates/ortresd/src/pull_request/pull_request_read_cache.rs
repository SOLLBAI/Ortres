#![allow(dead_code)]

//! Port of `apps/server/src/pullRequest/PullRequestReadCache.ts`.
//!
//! A read is cached for a minute, in memory and in one file per key. Invalidating a scope gives
//! it a new revision, which entries stored under an older one no longer match.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::FutureExt;
use futures::future::{BoxFuture, Shared, WeakShared};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;

const CONCURRENT_READS: usize = 512;
/// Invalidation excludes only reads whose scopes share its stripe, not every PR read.
const SCOPE_STRIPES: usize = 64;
/// Entry filenames are the URI-encoded `<storeId>:<key>`; the scope revisions file has no store
/// id.
const STORE_ID: &str = "pr-v2";
/// A file untouched for a day is long expired; the day only leaves slack for clock changes.
const ENTRY_FILE_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);
const PRUNE_INTERVAL: Duration = Duration::from_secs(60 * 60);
const TTL_MS: i64 = 60_000;
const REVISIONS_KEY: &str = "revisions";

/// The encoded `PullRequestOperationError` or `PullRequestUnavailableError`.
type ReadError = Value;
type ReadResult = Result<String, ReadError>;
type Lookup = Shared<BoxFuture<'static, ReadResult>>;

/// `KeyValueStore`; the error is the platform's description.
pub trait KeyValueStore: Send + Sync {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<String>, String>>;
    fn set<'a>(&'a self, key: &'a str, value: String) -> BoxFuture<'a, Result<(), String>>;
    fn remove<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<(), String>>;
    fn clear(&self) -> BoxFuture<'_, Result<(), String>>;
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
pub struct MemoryKeyValueStore(Mutex<HashMap<String, String>>);

impl KeyValueStore for MemoryKeyValueStore {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<String>, String>> {
        let value = lock(&self.0).get(key).cloned();
        Box::pin(std::future::ready(Ok(value)))
    }

    fn set<'a>(&'a self, key: &'a str, value: String) -> BoxFuture<'a, Result<(), String>> {
        lock(&self.0).insert(key.to_owned(), value);
        Box::pin(std::future::ready(Ok(())))
    }

    fn remove<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<(), String>> {
        lock(&self.0).remove(key);
        Box::pin(std::future::ready(Ok(())))
    }

    fn clear(&self) -> BoxFuture<'_, Result<(), String>> {
        lock(&self.0).clear();
        Box::pin(std::future::ready(Ok(())))
    }
}

pub struct FileKeyValueStore {
    directory: PathBuf,
}

impl FileKeyValueStore {
    pub async fn open(directory: PathBuf) -> Result<Self, String> {
        tokio::fs::create_dir_all(&directory)
            .await
            .map_err(|error| error.to_string())?;
        Ok(Self { directory })
    }

    fn path(&self, key: &str) -> PathBuf {
        // Keys are the store id, hex digits and `revisions`; `:` alone needs encoding.
        self.directory.join(key.replace(':', "%3A"))
    }
}

fn absent_is_fine<T: Default>(result: std::io::Result<T>) -> Result<T, String> {
    match result {
        Ok(value) => Ok(value),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(error) => Err(error.to_string()),
    }
}

impl KeyValueStore for FileKeyValueStore {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<String>, String>> {
        Box::pin(async move {
            absent_is_fine(tokio::fs::read_to_string(self.path(key)).await.map(Some))
        })
    }

    fn set<'a>(&'a self, key: &'a str, value: String) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            tokio::fs::write(self.path(key), value)
                .await
                .map_err(|error| error.to_string())
        })
    }

    fn remove<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move { absent_is_fine(tokio::fs::remove_file(self.path(key)).await) })
    }

    fn clear(&self) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            let mut entries = tokio::fs::read_dir(&self.directory)
                .await
                .map_err(|error| error.to_string())?;
            while let Some(entry) = entries
                .next_entry()
                .await
                .map_err(|error| error.to_string())?
            {
                absent_is_fine(tokio::fs::remove_file(entry.path()).await)?;
            }
            Ok(())
        })
    }
}

/// The store the layer provides: the directory's files, or memory when it is unavailable.
pub async fn open_store(directory: PathBuf) -> Arc<dyn KeyValueStore> {
    match FileKeyValueStore::open(directory).await {
        Ok(store) => Arc::new(store),
        Err(cause) => {
            tracing::warn!(%cause, "PR cache directory unavailable; using memory cache");
            Arc::new(MemoryKeyValueStore::default())
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Revision {
    revision: String,
    expires_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    payload: String,
    expires_at: i64,
    revision: String,
}

/// Every revision a read asked for is the one the entry was stored under; an empty one asks for
/// nothing.
fn matches_revision(wanted: &str, stored: &str) -> bool {
    let stored: Vec<&str> = stored.split(':').collect();
    wanted
        .split(':')
        .enumerate()
        .all(|(index, value)| value.is_empty() || stored.get(index) == Some(&value))
}

/// `Hash.string` of Effect, so scopes share a stripe as they do in Node.
fn hash_string(text: &str) -> u32 {
    let units: Vec<u16> = text.encode_utf16().collect();
    let hash = units.iter().rev().fold(5381_u32, |hash, unit| {
        hash.wrapping_mul(33) ^ u32::from(*unit)
    });
    (hash & 0xbfff_ffff) | ((hash >> 1) & 0x4000_0000)
}

fn stripe_of(scope: &str) -> usize {
    hash_string(scope) as usize % SCOPE_STRIPES
}

type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

fn system_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
        })
}

struct State {
    store: Arc<dyn KeyValueStore>,
    clock: Clock,
    /// Entries held in memory, by key and revision.
    memory: Mutex<IndexMap<(String, String), Entry>>,
}

impl State {
    fn fresh(&self, entry: &Entry, revision: &str) -> bool {
        entry.expires_at > (self.clock)() && matches_revision(revision, &entry.revision)
    }

    fn remember(&self, key: &str, revision: &str, entry: Entry) {
        let mut memory = lock(&self.memory);
        if memory.len() >= CONCURRENT_READS {
            memory.shift_remove_index(0);
        }
        memory.insert((key.to_owned(), revision.to_owned()), entry);
    }

    /// The cached payload, else `read`'s, stored under the revisions this read started with. A
    /// store that fails or an entry that does not decode leaves the read uncached.
    async fn answer(self: Arc<Self>, key: String, revision: String, read: Lookup) -> ReadResult {
        let held = lock(&self.memory)
            .get(&(key.clone(), revision.clone()))
            .cloned();
        if let Some(entry) = held
            && self.fresh(&entry, &revision)
        {
            return Ok(entry.payload);
        }
        let file = format!("{STORE_ID}:{key}");
        let stored = match self.store.get(&file).await {
            Ok(stored) => stored,
            Err(_) => return read.await,
        };
        if let Some(text) = stored {
            let Ok(entry) = serde_json::from_str::<Entry>(&text) else {
                return read.await;
            };
            if self.fresh(&entry, &revision) {
                self.remember(&key, &revision, entry.clone());
                return Ok(entry.payload);
            }
        }
        let payload = read.await?;
        let entry = Entry {
            payload: payload.clone(),
            expires_at: (self.clock)() + TTL_MS,
            revision: revision.clone(),
        };
        if let Ok(text) = serde_json::to_string(&entry)
            && self.store.set(&file, text).await.is_ok()
        {
            self.remember(&key, &revision, entry);
        }
        Ok(payload)
    }
}

type Flights = HashMap<(String, String), WeakShared<BoxFuture<'static, ReadResult>>>;

/// `PullRequestReadCache`.
pub struct PullRequestReadCache {
    state: Arc<State>,
    enabled: Arc<AtomicBool>,
    reads: Arc<Semaphore>,
    stripes: Vec<Arc<Semaphore>>,
    /// The scope revisions, once read.
    revisions: Arc<tokio::sync::Mutex<Option<HashMap<String, Revision>>>>,
    revision_writes: Arc<tokio::sync::Mutex<()>>,
    /// Reads in progress; dropped with their last caller, so an abandoned read is not joined.
    flights: Mutex<Flights>,
}

impl PullRequestReadCache {
    pub fn new(store: Arc<dyn KeyValueStore>) -> Self {
        Self::with_clock(store, Arc::new(system_millis))
    }

    pub(crate) fn with_clock(store: Arc<dyn KeyValueStore>, clock: Clock) -> Self {
        Self {
            state: Arc::new(State {
                store,
                clock,
                memory: Mutex::new(IndexMap::new()),
            }),
            enabled: Arc::new(AtomicBool::new(true)),
            reads: Arc::new(Semaphore::new(CONCURRENT_READS)),
            stripes: (0..SCOPE_STRIPES)
                .map(|_| Arc::new(Semaphore::new(CONCURRENT_READS)))
                .collect(),
            revisions: Arc::default(),
            revision_writes: Arc::default(),
            flights: Mutex::default(),
        }
    }

    /// The revisions on disk. Without them the persisted entries cannot be trusted, so a file
    /// that does not decode clears the store.
    async fn load_revisions(
        store: &dyn KeyValueStore,
        held: &mut Option<HashMap<String, Revision>>,
    ) -> Result<HashMap<String, Revision>, String> {
        if let Some(revisions) = held {
            return Ok(revisions.clone());
        }
        let raw = store.get(REVISIONS_KEY).await?;
        let revisions = match serde_json::from_str(raw.as_deref().unwrap_or("{}")) {
            Ok(revisions) => revisions,
            Err(_) => {
                store.clear().await?;
                tracing::warn!("PR cache reset after invalid scope revisions");
                HashMap::new()
            }
        };
        *held = Some(revisions.clone());
        Ok(revisions)
    }

    /// `get`: `lookup` is polled at most once, and only when nothing cached answers.
    pub async fn get(
        &self,
        key: &str,
        lookup: BoxFuture<'static, ReadResult>,
        scopes: &[&str],
    ) -> ReadResult {
        if !self.enabled.load(Ordering::SeqCst) {
            return lookup.await;
        }
        let read = lookup.shared();
        // The semaphores are never closed, so an acquire cannot fail.
        let _slot = self.reads.acquire().await.ok();
        let mut stripes: Vec<usize> = scopes
            .iter()
            .map(|scope| stripe_of(scope))
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        stripes.sort_unstable();
        // A read stores its result under the revisions it started with, so an invalidation of one
        // of its scopes must wait for it; reads of other scopes run on.
        let mut held = Vec::with_capacity(stripes.len());
        for stripe in stripes {
            if let Some(semaphore) = self.stripes.get(stripe) {
                held.push(semaphore.acquire().await.ok());
            }
        }
        let current = {
            let mut revisions = self.revisions.lock().await;
            Self::load_revisions(self.state.store.as_ref(), &mut revisions).await
        };
        let Ok(current) = current else {
            return read.await;
        };
        let now = (self.state.clock)();
        let revision = scopes
            .iter()
            .map(|scope| {
                current
                    .get(*scope)
                    .filter(|value| value.expires_at > now)
                    .map_or("", |value| value.revision.as_str())
            })
            .collect::<Vec<_>>()
            .join(":");
        let flight_key = (hex::encode(Sha256::digest(key.as_bytes())), revision);
        let flight = {
            let mut flights = lock(&self.flights);
            flights.retain(|_, flight| flight.upgrade().is_some());
            match flights.get(&flight_key).and_then(WeakShared::upgrade) {
                Some(flight) => flight,
                None => {
                    let (hashed, revision) = flight_key.clone();
                    let flight = Arc::clone(&self.state)
                        .answer(hashed, revision, read)
                        .boxed()
                        .shared();
                    if let Some(weak) = flight.downgrade() {
                        flights.insert(flight_key.clone(), weak);
                    }
                    flight
                }
            }
        };
        let answer = flight.await;
        // A finished read is answered from the cache, and a failed one is asked again.
        lock(&self.flights).remove(&flight_key);
        answer
    }

    /// `invalidate`. Once the permits are held it runs to completion, whatever becomes of the
    /// caller.
    pub async fn invalidate(&self, scope: &str) {
        let Some(stripe) = self.stripes.get(stripe_of(scope)) else {
            return;
        };
        let permits = u32::try_from(CONCURRENT_READS).unwrap_or(u32::MAX);
        let held = Arc::clone(stripe).acquire_many_owned(permits).await.ok();
        let writes = Arc::clone(&self.revision_writes).lock_owned().await;
        let state = Arc::clone(&self.state);
        let revisions = Arc::clone(&self.revisions);
        let enabled = Arc::clone(&self.enabled);
        let scope = scope.to_owned();
        let task = tokio::spawn(async move {
            let _held = (held, writes);
            let written = async {
                let now = (state.clock)();
                let mut revisions = revisions.lock().await;
                let mut next = Self::load_revisions(state.store.as_ref(), &mut revisions).await?;
                next.retain(|_, value| value.expires_at > now);
                next.insert(
                    scope,
                    Revision {
                        revision: uuid::Uuid::new_v4().to_string(),
                        expires_at: now + TTL_MS,
                    },
                );
                let encoded = serde_json::to_string(&next).map_err(|error| error.to_string())?;
                state.store.set(REVISIONS_KEY, encoded).await?;
                *revisions = Some(next);
                Ok::<(), String>(())
            };
            if written.await.is_err() {
                enabled.store(false, Ordering::SeqCst);
                tracing::warn!("PR cache disabled after clearing failed");
            }
        });
        if task.await.is_err() {
            self.enabled.store(false, Ordering::SeqCst);
        }
    }
}

fn is_entry_file(name: &str) -> bool {
    let Some(rest) = name.strip_prefix(STORE_ID) else {
        return false;
    };
    let digest = rest.strip_prefix("%3A").unwrap_or(rest);
    digest.len() == 64
        && digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// `pruneExpiredEntryFiles`: the cache drops an expired entry only when it is read again, so
/// files for PRs nobody reopens would otherwise stay forever.
pub async fn prune_expired_entry_files(directory: &Path, now: SystemTime) -> Result<(), String> {
    let Some(cutoff) = now.checked_sub(ENTRY_FILE_MAX_AGE) else {
        return Ok(());
    };
    let mut entries = tokio::fs::read_dir(directory)
        .await
        .map_err(|error| error.to_string())?;
    let mut failures = Vec::new();
    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|error| error.to_string())?
    {
        if !entry.file_name().to_str().is_some_and(is_entry_file) {
            continue;
        }
        let pruned = async {
            if entry.metadata().await?.modified()? < cutoff {
                tokio::fs::remove_file(entry.path()).await?;
            }
            Ok::<(), std::io::Error>(())
        };
        if let Err(error) = pruned.await
            && error.kind() != std::io::ErrorKind::NotFound
        {
            failures.push(error.to_string());
        }
    }
    if let Some(cause) = failures.first() {
        tracing::warn!(failed = failures.len(), %cause, "Failed to prune some PR cache files");
    }
    Ok(())
}

/// The layer's background cleanup: now, then hourly, until dropped.
pub async fn prune_periodically(directory: PathBuf) {
    loop {
        if let Err(cause) = prune_expired_entry_files(&directory, SystemTime::now()).await {
            tracing::warn!(%cause, "Failed to prune PR cache files");
        }
        tokio::time::sleep(PRUNE_INTERVAL).await;
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::AtomicUsize;
    use tokio::sync::watch;

    async fn cache(directory: &Path) -> Arc<PullRequestReadCache> {
        let store = FileKeyValueStore::open(directory.to_path_buf())
            .await
            .expect("store");
        Arc::new(PullRequestReadCache::new(Arc::new(store)))
    }

    fn memory_cache() -> Arc<PullRequestReadCache> {
        Arc::new(PullRequestReadCache::new(Arc::new(
            MemoryKeyValueStore::default(),
        )))
    }

    fn answer(value: &str) -> BoxFuture<'static, ReadResult> {
        std::future::ready(Ok(value.to_owned())).boxed()
    }

    /// Answers with the number of reads made so far.
    fn counted(reads: &Arc<AtomicUsize>) -> BoxFuture<'static, ReadResult> {
        let reads = Arc::clone(reads);
        async move { Ok((reads.fetch_add(1, Ordering::SeqCst) + 1).to_string()) }.boxed()
    }

    fn never() -> BoxFuture<'static, ReadResult> {
        std::future::pending().boxed()
    }

    /// A read that reports it started and answers once released.
    fn gated(
        value: &str,
        started: watch::Sender<bool>,
        mut release: watch::Receiver<bool>,
    ) -> BoxFuture<'static, ReadResult> {
        let value = value.to_owned();
        async move {
            started.send_replace(true);
            let _ = release.wait_for(|released| *released).await;
            Ok(value)
        }
        .boxed()
    }

    fn files(directory: &Path) -> Vec<String> {
        std::fs::read_dir(directory)
            .expect("directory")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
    }

    // PullRequestReadCache.test.ts:199
    #[tokio::test]
    async fn does_not_keep_a_callers_data_alive_after_its_reads_and_invalidations() {
        let cache = memory_cache();
        let mut swept = Vec::new();
        for index in 0..5 {
            let groups: Arc<Vec<String>> =
                Arc::new((0..1_000).map(|id| format!("group-{id}")).collect());
            swept.push(Arc::downgrade(&groups));
            for pr in ["pr-1", "pr-2"] {
                cache.invalidate(pr).await;
                let held = Arc::clone(&groups);
                let read = async move { Ok(held.len().to_string()) }.boxed();
                let answered = cache.get(&format!("{pr}-{index}"), read, &[pr]).await;
                assert_eq!(answered, Ok("1000".to_owned()));
                // Answered from the cache, so this read is dropped unpolled.
                let held = Arc::clone(&groups);
                let again = async move { Ok(held.len().to_string()) }.boxed();
                let cached = cache.get(&format!("{pr}-{index}"), again, &[pr]).await;
                assert_eq!(cached, answered);
            }
        }
        assert!(swept.iter().all(|groups| groups.strong_count() == 0));
    }

    #[tokio::test]
    async fn clears_in_flight_reads_before_a_new_service_can_reuse_them() {
        let directory = tempfile::tempdir().expect("directory");
        let cache_ = cache(directory.path()).await;
        let (started, mut has_started) = watch::channel(false);
        let (release, released) = watch::channel(false);
        let reading = Arc::clone(&cache_);
        let read = tokio::spawn(async move {
            reading
                .get("summary", gated("old", started, released), &["pr"])
                .await
        });
        has_started
            .wait_for(|started| *started)
            .await
            .expect("started");
        let invalidating = Arc::clone(&cache_);
        let invalidate = tokio::spawn(async move { invalidating.invalidate("pr").await });
        // Another PR's invalidation does not wait on this read; this one's does.
        cache_.invalidate("other-pr").await;
        assert!(!invalidate.is_finished());
        release.send_replace(true);
        read.await.expect("join").expect("read");
        invalidate.await.expect("join");
        let restarted = cache(directory.path()).await;
        assert_eq!(
            restarted.get("summary", answer("new"), &["pr"]).await,
            Ok("new".to_owned())
        );
    }

    #[tokio::test]
    async fn prunes_expired_entry_files_the_store_wrote() {
        let directory = tempfile::tempdir().expect("directory");
        let cache = cache(directory.path()).await;
        cache
            .get("summary", answer("value"), &[])
            .await
            .expect("read");
        assert_eq!(files(directory.path()).len(), 1);
        let later = SystemTime::now() + Duration::from_secs(2 * 24 * 60 * 60);
        prune_expired_entry_files(directory.path(), later)
            .await
            .expect("prune");
        assert!(files(directory.path()).is_empty());
    }

    #[tokio::test]
    async fn invalidates_only_the_changed_scope_across_restarts() {
        let directory = tempfile::tempdir().expect("directory");
        let reads = Arc::new(AtomicUsize::new(0));
        let first = cache(directory.path()).await;
        for (key, scopes) in [
            ("first", ["project", "pr-1"]),
            ("second", ["project", "pr-2"]),
            ("third", ["other-project", "pr-3"]),
        ] {
            first
                .get(key, counted(&reads), &scopes)
                .await
                .expect("read");
        }
        first.invalidate("pr-1").await;
        let restarted = cache(directory.path()).await;
        let answers = futures::future::join_all(
            (0..10).map(|_| restarted.get("first", counted(&reads), &["project", "pr-1"])),
        )
        .await;
        assert_eq!(answers, vec![Ok("4".to_owned()); 10]);
        assert_eq!(
            restarted
                .get("second", counted(&reads), &["project", "pr-2"])
                .await,
            Ok("2".to_owned())
        );
        restarted.invalidate("project").await;
        let again = cache(directory.path()).await;
        assert_eq!(
            again
                .get("second", counted(&reads), &["project", "pr-2"])
                .await,
            Ok("5".to_owned())
        );
        assert_eq!(
            again
                .get("third", counted(&reads), &["other-project", "pr-3"])
                .await,
            Ok("3".to_owned())
        );
        assert_eq!(reads.load(Ordering::SeqCst), 5);
        let count = files(directory.path()).len();
        for _ in 0..3 {
            again.invalidate("pr-1").await;
            again
                .get("first", counted(&reads), &["project", "pr-1"])
                .await
                .expect("read");
        }
        assert_eq!(files(directory.path()).len(), count);
    }

    #[tokio::test]
    async fn shares_a_pending_refresh_without_blocking_an_unrelated_cached_pr() {
        let cache = memory_cache();
        cache
            .get("first", answer("old"), &["pr-1"])
            .await
            .expect("read");
        cache
            .get("second", answer("warm"), &["pr-2"])
            .await
            .expect("read");
        cache.invalidate("pr-1").await;
        let (started, mut has_started) = watch::channel(false);
        let (release, released) = watch::channel(false);
        let refreshing = Arc::clone(&cache);
        let pending = tokio::spawn(async move {
            futures::future::join_all((0..10).map(|_| {
                refreshing.get(
                    "first",
                    gated("fresh", started.clone(), released.clone()),
                    &["pr-1"],
                )
            }))
            .await
        });
        has_started
            .wait_for(|started| *started)
            .await
            .expect("started");
        assert_eq!(
            cache.get("second", never(), &["pr-2"]).await,
            Ok("warm".to_owned())
        );
        release.send_replace(true);
        assert_eq!(
            pending.await.expect("join"),
            vec![Ok("fresh".to_owned()); 10]
        );
    }

    #[tokio::test]
    async fn does_not_persist_failed_reads() {
        let directory = tempfile::tempdir().expect("directory");
        let first = cache(directory.path()).await;
        let error = json!({ "_tag": "PullRequestOperationError", "operation": "summary" });
        let failed = std::future::ready(Err(error.clone())).boxed();
        assert_eq!(first.get("summary", failed, &[]).await, Err(error));
        let restarted = cache(directory.path()).await;
        assert_eq!(
            restarted.get("summary", answer("recovered"), &[]).await,
            Ok("recovered".to_owned())
        );
    }

    #[tokio::test]
    async fn recovers_from_malformed_scope_revisions_without_reusing_stale_entries() {
        for corrupt in ["", "{", r#"{"pr":{"revision":42}}"#] {
            let directory = tempfile::tempdir().expect("directory");
            let original = cache(directory.path()).await;
            original
                .get("summary", answer("stale"), &["pr"])
                .await
                .expect("read");
            std::fs::write(directory.path().join("revisions"), corrupt).expect("write");
            let recovered = cache(directory.path()).await;
            let reads = Arc::new(AtomicUsize::new(0));
            for expected in ["1", "1"] {
                let read = recovered.get("summary", counted(&reads), &["pr"]).await;
                assert_eq!(read, Ok(expected.to_owned()), "{corrupt}");
            }
            recovered.invalidate("pr").await;
            assert_eq!(
                recovered.get("summary", counted(&reads), &["pr"]).await,
                Ok("2".to_owned())
            );
            let restarted = cache(directory.path()).await;
            assert_eq!(
                restarted.get("summary", counted(&reads), &["pr"]).await,
                Ok("2".to_owned())
            );
            assert_eq!(reads.load(Ordering::SeqCst), 2);
        }
    }

    /// Fails its first read, and holds the revisions write until released.
    struct FaultyStore {
        memory: MemoryKeyValueStore,
        fail_first_get: AtomicBool,
        written: watch::Sender<bool>,
        release: watch::Receiver<bool>,
    }

    impl KeyValueStore for FaultyStore {
        fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<String>, String>> {
            if self.fail_first_get.swap(false, Ordering::SeqCst) {
                return std::future::ready(Err("unavailable".to_owned())).boxed();
            }
            self.memory.get(key)
        }

        fn set<'a>(&'a self, key: &'a str, value: String) -> BoxFuture<'a, Result<(), String>> {
            async move {
                self.memory.set(key, value).await?;
                if key == REVISIONS_KEY {
                    self.written.send_replace(true);
                    let mut release = self.release.clone();
                    let _ = release.wait_for(|released| *released).await;
                }
                Ok(())
            }
            .boxed()
        }

        fn remove<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<(), String>> {
            self.memory.remove(key)
        }

        fn clear(&self) -> BoxFuture<'_, Result<(), String>> {
            self.memory.clear()
        }
    }

    fn faulty(
        fail_first_get: bool,
    ) -> (
        Arc<PullRequestReadCache>,
        watch::Receiver<bool>,
        watch::Sender<bool>,
    ) {
        let (written, has_written) = watch::channel(false);
        let (release, released) = watch::channel(false);
        let store = FaultyStore {
            memory: MemoryKeyValueStore::default(),
            fail_first_get: AtomicBool::new(fail_first_get),
            written,
            release: released,
        };
        (
            Arc::new(PullRequestReadCache::new(Arc::new(store))),
            has_written,
            release,
        )
    }

    #[tokio::test]
    async fn resumes_caching_after_a_failed_scope_read() {
        let (cache, _, _release) = faulty(true);
        let reads = Arc::new(AtomicUsize::new(0));
        for expected in ["1", "2", "2"] {
            let read = cache.get("summary", counted(&reads), &["pr"]).await;
            assert_eq!(read, Ok(expected.to_owned()));
        }
    }

    #[tokio::test]
    async fn cancels_abandoned_reads_without_blocking_invalidation() {
        let cache = memory_cache();
        let (started, mut has_started) = watch::channel(false);
        let (_release, released) = watch::channel(false);
        let reading = Arc::clone(&cache);
        let read = tokio::spawn(async move {
            reading
                .get("summary", gated("never", started, released), &["pr"])
                .await
        });
        has_started
            .wait_for(|started| *started)
            .await
            .expect("started");
        read.abort();
        assert!(read.await.is_err());
        cache.invalidate("pr").await;
        assert_eq!(
            cache.get("summary", answer("fresh"), &["pr"]).await,
            Ok("fresh".to_owned())
        );
    }

    #[tokio::test]
    async fn finishes_the_revision_update_when_invalidation_is_cancelled_after_writing() {
        let (cache, mut has_written, release) = faulty(false);
        cache
            .get("summary", answer("old"), &["pr"])
            .await
            .expect("read");
        let invalidating = Arc::clone(&cache);
        let invalidation = tokio::spawn(async move { invalidating.invalidate("pr").await });
        has_written
            .wait_for(|written| *written)
            .await
            .expect("written");
        invalidation.abort();
        assert!(invalidation.await.is_err());
        release.send_replace(true);
        assert_eq!(
            cache.get("summary", answer("fresh"), &["pr"]).await,
            Ok("fresh".to_owned())
        );
    }
}

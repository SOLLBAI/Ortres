#![allow(dead_code)]

//! Repository identities and favicons of projects, resolved in the background and cached. Ported
//! from `apps/server/src/project/ProjectEnrichmentService.ts`.

use std::collections::{HashMap, HashSet};
use std::fmt::Display;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use futures::FutureExt;
use futures::future::BoxFuture;
use indexmap::IndexMap;
use serde_json::Value;
use tokio::sync::{OnceCell, broadcast, mpsc};

use crate::project::project_favicon_resolver::{
    ProjectFaviconResolutionError, ProjectFaviconResolver, is_missing_workspace_root,
};
use crate::watch_directory_replacements::AbortOnDrop;

const DEFAULT_CACHE_CAPACITY: usize = 512;
const DEFAULT_MAX_PENDING: usize = 512;
const DEFAULT_CONCURRENCY: usize = 4;
const DEFAULT_SUCCESS_TTL: Duration = Duration::from_secs(60);
/// Frequent shell reads scan ~20 files per project; icons change rarely, so cache longer than
/// identities.
const DEFAULT_FAVICON_TTL: Duration = Duration::from_secs(15 * 60);
const DEFAULT_FAILURE_TTL: Duration = Duration::from_secs(5);
const CHANGES_CAPACITY: usize = 256;

/// `RepositoryIdentity` from `packages/contracts`, passed through as JSON.
pub type RepositoryIdentity = Value;

/// `RepositoryIdentityResolver`. `Err` is a defect: the resolver declares no error of its own.
pub trait RepositoryIdentityResolver: Send + Sync {
    fn resolve<'a>(
        &'a self,
        workspace_root: &'a str,
        refresh: bool,
    ) -> BoxFuture<'a, Result<Option<RepositoryIdentity>, String>>;
}

/// The parts of `ProjectFaviconResolver` enrichment uses.
pub trait FaviconResolver: Send + Sync {
    fn resolve_path<'a>(
        &'a self,
        workspace_root: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, ProjectFaviconResolutionError>>;
    fn invalidate(&self, workspace_root: &str);
}

impl FaviconResolver for ProjectFaviconResolver {
    fn resolve_path<'a>(
        &'a self,
        workspace_root: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, ProjectFaviconResolutionError>> {
        Box::pin(ProjectFaviconResolver::resolve_path(
            self,
            workspace_root,
            None,
        ))
    }

    fn invalidate(&self, workspace_root: &str) {
        ProjectFaviconResolver::invalidate(self, workspace_root);
    }
}

/// `ProjectEnrichment`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProjectEnrichment {
    pub repository_identity: Option<RepositoryIdentity>,
    pub favicon_path: Option<String>,
    pub repository_identity_resolved: bool,
}

/// `ProjectEnrichmentChange`.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectEnrichmentChange {
    pub workspace_root: String,
    pub enrichment: ProjectEnrichment,
    pub repository_identity_resolved: bool,
}

/// `ProjectEnrichmentServiceOptions`.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProjectEnrichmentServiceOptions {
    pub cache_capacity: Option<usize>,
    pub max_pending: Option<usize>,
    pub concurrency: Option<usize>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

type Now = Arc<dyn Fn() -> Instant + Send + Sync>;

/// A finished or running lookup; the cell shares a running one between callers.
type CacheEntry<V, E> = Arc<OnceCell<(Result<Option<V>, E>, Instant)>>;

/// `Cache.makeWith` over `Effect.exit(lookup)`: least recently read entries leave first.
struct Cache<V, E> {
    entries: Mutex<IndexMap<String, CacheEntry<V, E>>>,
    capacity: usize,
    success_ttl: Duration,
    now: Now,
}

/// Forgets an abandoned lookup, so its entry does not pass for one still running.
struct Lookup<'a, V, E> {
    cache: &'a Cache<V, E>,
    key: &'a str,
    entry: Option<CacheEntry<V, E>>,
}

impl<V, E> Drop for Lookup<'_, V, E> {
    fn drop(&mut self) {
        // Under the lock, so of several callers leaving at once the last one sees it is the last.
        let mut entries = lock(&self.cache.entries);
        self.entry = None;
        if entries
            .get(self.key)
            .is_some_and(|entry| !entry.initialized() && Arc::strong_count(entry) == 1)
        {
            entries.shift_remove(self.key);
        }
    }
}

impl<V: Clone, E: Clone> Cache<V, E> {
    fn new(capacity: usize, success_ttl: Duration, now: Now) -> Self {
        Self {
            entries: Mutex::new(IndexMap::new()),
            capacity,
            success_ttl,
            now,
        }
    }

    fn is_expired(&self, entry: &CacheEntry<V, E>) -> bool {
        entry
            .get()
            .is_some_and(|(_, expires_at)| (self.now)() >= *expires_at)
    }

    async fn get<Fut>(&self, key: &str, lookup: impl FnOnce() -> Fut) -> Result<Option<V>, E>
    where
        Fut: Future<Output = Result<Option<V>, E>>,
    {
        let entry = {
            let mut entries = lock(&self.entries);
            let entry = entries
                .shift_remove(key)
                .filter(|entry| !self.is_expired(entry))
                .unwrap_or_default();
            entries.insert(key.to_string(), Arc::clone(&entry));
            while entries.len() > self.capacity {
                entries.shift_remove_index(0);
            }
            entry
        };
        let running = Lookup {
            cache: self,
            key,
            entry: Some(Arc::clone(&entry)),
        };
        // `running` must hold the only handle here, or its last one would outlive its check.
        drop(entry);
        let Some(entry) = &running.entry else {
            return lookup().await;
        };
        entry
            .get_or_init(|| async {
                let result = lookup().await;
                let ttl = if result.is_ok() {
                    self.success_ttl
                } else {
                    DEFAULT_FAILURE_TTL
                };
                (result, (self.now)() + ttl)
            })
            .await
            .0
            .clone()
    }

    /// The finished lookup of `key`, if it has not expired.
    fn get_success(&self, key: &str) -> Option<Result<Option<V>, E>> {
        let entries = lock(&self.entries);
        let entry = entries.get(key).filter(|entry| !self.is_expired(entry))?;
        entry.get().map(|(result, _)| result.clone())
    }

    /// Whether `key` is cached or being looked up.
    fn has(&self, key: &str) -> bool {
        lock(&self.entries)
            .get(key)
            .is_some_and(|entry| !self.is_expired(entry))
    }

    fn invalidate(&self, key: &str) {
        lock(&self.entries).shift_remove(key);
    }
}

fn available_value<V, E>(cached: Option<Result<Option<V>, E>>) -> Option<V> {
    cached.and_then(Result::ok).flatten()
}

fn is_successfully_resolved<V, E>(cached: Option<&Result<Option<V>, E>>) -> bool {
    matches!(cached, Some(Ok(_)))
}

#[derive(Default)]
struct Identities {
    /// Outlives the cache entry so an expired or refreshing identity still reads as its last value.
    last: IndexMap<String, RepositoryIdentity>,
    /// `invalidate` drops a root's in-flight lookup so its late result cannot overwrite a newer one.
    lookups_in_flight: HashMap<String, u64>,
    next_lookup: u64,
}

/// `EnrichmentWorkLane`.
struct EnrichmentWorkLane {
    pending_roots: Mutex<HashSet<String>>,
    queue: mpsc::Sender<String>,
}

#[derive(Clone, Copy)]
enum Field {
    RepositoryIdentity,
    FaviconPath,
}

impl Field {
    fn as_str(self) -> &'static str {
        match self {
            Self::RepositoryIdentity => "repositoryIdentity",
            Self::FaviconPath => "faviconPath",
        }
    }
}

struct Inner {
    repository_identity_resolver: Arc<dyn RepositoryIdentityResolver>,
    favicon_resolver: Arc<dyn FaviconResolver>,
    cache_capacity: usize,
    max_pending: usize,
    identities: Mutex<Identities>,
    repository_identity_cache: Cache<RepositoryIdentity, String>,
    favicon_cache: Cache<String, ProjectFaviconResolutionError>,
    repository_identity_lane: EnrichmentWorkLane,
    favicon_lane: EnrichmentWorkLane,
    changes: broadcast::Sender<ProjectEnrichmentChange>,
}

/// `ProjectEnrichmentService`. Dropping it stops its workers.
pub struct ProjectEnrichmentService {
    inner: Arc<Inner>,
    _workers: Vec<AbortOnDrop>,
}

/// A subscription to changes. One that falls behind loses the oldest.
pub struct ProjectEnrichmentChanges(broadcast::Receiver<ProjectEnrichmentChange>);

impl ProjectEnrichmentChanges {
    /// The next change, or `None` once the service is gone.
    pub async fn take(&mut self) -> Option<ProjectEnrichmentChange> {
        loop {
            match self.0.recv().await {
                Ok(change) => return Some(change),
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    }
}

fn log_failure<V, E: Display>(workspace_root: &str, field: Field, result: &Result<V, E>) {
    if let Err(cause) = result {
        tracing::warn!(
            workspace_root,
            field = field.as_str(),
            %cause,
            "Failed to enrich optional project metadata"
        );
    }
}

/// Removes its lookup when the lookup ends or is dropped.
struct LookupInFlight<'a> {
    inner: &'a Inner,
    workspace_root: &'a str,
    lookup: u64,
}

impl LookupInFlight<'_> {
    fn is_current(&self, identities: &Identities) -> bool {
        identities.lookups_in_flight.get(self.workspace_root) == Some(&self.lookup)
    }
}

impl Drop for LookupInFlight<'_> {
    fn drop(&mut self) {
        let mut identities = lock(&self.inner.identities);
        if self.is_current(&identities) {
            identities.lookups_in_flight.remove(self.workspace_root);
        }
    }
}

impl Inner {
    fn remember_repository_identity(
        &self,
        identities: &mut Identities,
        workspace_root: &str,
        repository_identity: Option<&RepositoryIdentity>,
    ) {
        identities.last.shift_remove(workspace_root);
        let Some(repository_identity) = repository_identity else {
            return;
        };
        if identities.last.len() >= self.cache_capacity {
            identities.last.shift_remove_index(0);
        }
        identities
            .last
            .insert(workspace_root.to_string(), repository_identity.clone());
    }

    async fn resolver_result(
        &self,
        workspace_root: &str,
        refresh: bool,
    ) -> Result<Option<RepositoryIdentity>, String> {
        // A panicking resolver would otherwise take its worker with it.
        AssertUnwindSafe(async {
            self.repository_identity_resolver
                .resolve(workspace_root, refresh)
                .await
        })
        .catch_unwind()
        .await
        .unwrap_or_else(|_| Err("The repository identity resolver panicked.".to_string()))
    }

    async fn look_up_repository_identity(
        &self,
        workspace_root: &str,
    ) -> Result<Option<RepositoryIdentity>, String> {
        let in_flight = {
            let mut identities = lock(&self.identities);
            identities.next_lookup += 1;
            let lookup = identities.next_lookup;
            identities
                .lookups_in_flight
                .insert(workspace_root.to_string(), lookup);
            LookupInFlight {
                inner: self,
                workspace_root,
                lookup,
            }
        };
        let result = self.resolver_result(workspace_root, false).await;
        if let Ok(repository_identity) = &result {
            let mut identities = lock(&self.identities);
            if in_flight.is_current(&identities) {
                self.remember_repository_identity(
                    &mut identities,
                    workspace_root,
                    repository_identity.as_ref(),
                );
            }
        }
        result
    }

    async fn cached_repository_identity(
        &self,
        workspace_root: &str,
    ) -> Result<Option<RepositoryIdentity>, String> {
        self.repository_identity_cache
            .get(workspace_root, || {
                self.look_up_repository_identity(workspace_root)
            })
            .await
    }

    async fn resolve_repository_identity(&self, workspace_root: &str) {
        let repository_identity = self.cached_repository_identity(workspace_root).await;
        log_failure(
            workspace_root,
            Field::RepositoryIdentity,
            &repository_identity,
        );
        let repository_identity_resolved = repository_identity.is_ok();
        // Sending fails only while nobody is subscribed.
        let _ = self.changes.send(ProjectEnrichmentChange {
            workspace_root: workspace_root.to_string(),
            repository_identity_resolved,
            enrichment: ProjectEnrichment {
                repository_identity: available_value(Some(repository_identity)),
                favicon_path: available_value(self.favicon_cache.get_success(workspace_root)),
                repository_identity_resolved,
            },
        });
    }

    async fn resolve_favicon(&self, workspace_root: &str) {
        let favicon_path = self
            .favicon_cache
            .get(workspace_root, || {
                self.favicon_resolver.resolve_path(workspace_root)
            })
            .await;
        if matches!(&favicon_path, Err(error) if is_missing_workspace_root(error)) {
            return;
        }
        log_failure(workspace_root, Field::FaviconPath, &favicon_path);
    }

    fn lane(&self, field: Field) -> &EnrichmentWorkLane {
        match field {
            Field::RepositoryIdentity => &self.repository_identity_lane,
            Field::FaviconPath => &self.favicon_lane,
        }
    }

    fn remove_pending(&self, field: Field, workspace_root: &str) {
        lock(&self.lane(field).pending_roots).remove(workspace_root);
    }

    fn reserve_pending(&self, field: Field, workspace_root: &str) -> bool {
        let mut pending = lock(&self.lane(field).pending_roots);
        pending.len() < self.max_pending && pending.insert(workspace_root.to_string())
    }

    fn request_lane(&self, field: Field, workspace_root: &str) {
        if !self.reserve_pending(field, workspace_root) {
            return;
        }
        if self
            .lane(field)
            .queue
            .try_send(workspace_root.to_string())
            .is_err()
        {
            self.remove_pending(field, workspace_root);
            tracing::warn!(
                workspace_root,
                field = field.as_str(),
                "Project metadata enrichment queue is full"
            );
        }
    }

    async fn resolve(&self, field: Field, workspace_root: &str) {
        let resolved = AssertUnwindSafe(async {
            match field {
                Field::RepositoryIdentity => self.resolve_repository_identity(workspace_root).await,
                Field::FaviconPath => self.resolve_favicon(workspace_root).await,
            }
        })
        .catch_unwind()
        .await;
        if resolved.is_err() {
            log_failure::<(), _>(workspace_root, field, &Err("The resolver panicked."));
        }
        self.remove_pending(field, workspace_root);
    }
}

fn start_workers(
    inner: &Arc<Inner>,
    field: Field,
    queue: mpsc::Receiver<String>,
    concurrency: usize,
) -> Vec<AbortOnDrop> {
    let queue = Arc::new(tokio::sync::Mutex::new(queue));
    (0..concurrency)
        .map(|_| {
            let inner = Arc::clone(inner);
            let queue = Arc::clone(&queue);
            AbortOnDrop(tokio::spawn(async move {
                loop {
                    let next = queue.lock().await.recv().await;
                    let Some(workspace_root) = next else {
                        return;
                    };
                    inner.resolve(field, &workspace_root).await;
                }
            }))
        })
        .collect()
}

/// `make`. Must run inside a tokio runtime, which its workers then run on.
pub fn make(
    repository_identity_resolver: Arc<dyn RepositoryIdentityResolver>,
    favicon_resolver: Arc<dyn FaviconResolver>,
    options: ProjectEnrichmentServiceOptions,
) -> ProjectEnrichmentService {
    make_with(
        repository_identity_resolver,
        favicon_resolver,
        options,
        Arc::new(Instant::now),
    )
}

/// `layer`.
pub fn layer(
    repository_identity_resolver: Arc<dyn RepositoryIdentityResolver>,
    favicon_resolver: Arc<dyn FaviconResolver>,
) -> ProjectEnrichmentService {
    make(
        repository_identity_resolver,
        favicon_resolver,
        ProjectEnrichmentServiceOptions::default(),
    )
}

fn make_with(
    repository_identity_resolver: Arc<dyn RepositoryIdentityResolver>,
    favicon_resolver: Arc<dyn FaviconResolver>,
    options: ProjectEnrichmentServiceOptions,
    now: Now,
) -> ProjectEnrichmentService {
    let cache_capacity = options
        .cache_capacity
        .unwrap_or(DEFAULT_CACHE_CAPACITY)
        .max(1);
    let max_pending = options.max_pending.unwrap_or(DEFAULT_MAX_PENDING).max(1);
    let concurrency = options.concurrency.unwrap_or(DEFAULT_CONCURRENCY).max(1);
    let make_work_lane = || {
        let (queue, received) = mpsc::channel(max_pending);
        let lane = EnrichmentWorkLane {
            pending_roots: Mutex::new(HashSet::new()),
            queue,
        };
        (lane, received)
    };
    let (repository_identity_lane, repository_identity_queue) = make_work_lane();
    let (favicon_lane, favicon_queue) = make_work_lane();
    let (changes, _) = broadcast::channel(CHANGES_CAPACITY);
    let inner = Arc::new(Inner {
        repository_identity_resolver,
        favicon_resolver,
        cache_capacity,
        max_pending,
        identities: Mutex::new(Identities::default()),
        repository_identity_cache: Cache::new(
            cache_capacity,
            DEFAULT_SUCCESS_TTL,
            Arc::clone(&now),
        ),
        favicon_cache: Cache::new(cache_capacity, DEFAULT_FAVICON_TTL, now),
        repository_identity_lane,
        favicon_lane,
        changes,
    });
    let mut workers = start_workers(
        &inner,
        Field::RepositoryIdentity,
        repository_identity_queue,
        concurrency,
    );
    workers.extend(start_workers(
        &inner,
        Field::FaviconPath,
        favicon_queue,
        concurrency,
    ));
    ProjectEnrichmentService {
        inner,
        _workers: workers,
    }
}

impl ProjectEnrichmentService {
    /// What is known of a project now, without starting any work.
    pub fn peek(&self, workspace_root: &str) -> ProjectEnrichment {
        let repository_identity = self
            .inner
            .repository_identity_cache
            .get_success(workspace_root);
        let repository_identity_resolved = is_successfully_resolved(repository_identity.as_ref());
        ProjectEnrichment {
            repository_identity: if repository_identity_resolved {
                available_value(repository_identity)
            } else {
                lock(&self.inner.identities)
                    .last
                    .get(workspace_root)
                    .cloned()
            },
            favicon_path: available_value(self.inner.favicon_cache.get_success(workspace_root)),
            repository_identity_resolved,
        }
    }

    /// Queues whatever is not cached yet.
    pub fn request(&self, workspace_root: &str) {
        if !self.inner.repository_identity_cache.has(workspace_root) {
            self.inner
                .request_lane(Field::RepositoryIdentity, workspace_root);
        }
        if !self.inner.favicon_cache.has(workspace_root) {
            self.inner.request_lane(Field::FaviconPath, workspace_root);
        }
    }

    pub fn get_available(&self, workspace_root: &str) -> ProjectEnrichment {
        let available = self.peek(workspace_root);
        self.request(workspace_root);
        available
    }

    pub async fn read_repository_identity(
        &self,
        workspace_root: &str,
    ) -> Option<RepositoryIdentity> {
        self.inner
            .cached_repository_identity(workspace_root)
            .await
            .ok()
            .flatten()
    }

    pub fn invalidate<'a>(&self, workspace_roots: impl IntoIterator<Item = &'a str>) {
        for workspace_root in workspace_roots {
            self.inner
                .repository_identity_cache
                .invalidate(workspace_root);
            {
                let mut identities = lock(&self.inner.identities);
                identities.lookups_in_flight.remove(workspace_root);
                identities.last.shift_remove(workspace_root);
            }
            self.inner.favicon_cache.invalidate(workspace_root);
            // The resolver keeps its own misses, which would outlive a clone filling the folder.
            self.inner.favicon_resolver.invalidate(workspace_root);
        }
    }

    /// Re-resolves past both identity caches and publishes a found identity, leaving the favicon
    /// alone.
    pub async fn refresh_repository_identity(&self, workspace_root: &str) {
        let refreshed = self.inner.resolver_result(workspace_root, true).await;
        log_failure(workspace_root, Field::RepositoryIdentity, &refreshed);
        // Remote-less folders hit this after every turn; publishing their unchanged null would
        // push a shell frame to every subscriber.
        if !matches!(refreshed, Ok(Some(_))) {
            return;
        }
        self.inner
            .repository_identity_cache
            .invalidate(workspace_root);
        self.inner.resolve_repository_identity(workspace_root).await;
    }

    pub fn subscribe_changes(&self) -> ProjectEnrichmentChanges {
        ProjectEnrichmentChanges(self.inner.changes.subscribe())
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    use pretty_assertions::assert_eq;
    use serde_json::json;
    use tokio::sync::Semaphore;

    use super::*;

    fn identity(workspace_root: &str, version: u64) -> RepositoryIdentity {
        json!({
            "canonicalKey": format!("example.test/v{version}{workspace_root}"),
            "locator": {
                "source": "git-remote",
                "remoteName": "origin",
                "remoteUrl": format!("https://example.test/v{version}{workspace_root}.git"),
            },
            "rootPath": workspace_root,
        })
    }

    fn key(enrichment: &ProjectEnrichment) -> Option<&str> {
        enrichment.repository_identity.as_ref()?["canonicalKey"].as_str()
    }

    type Resolved<T, E> = BoxFuture<'static, Result<Option<T>, E>>;

    struct Repositories<F>(F);

    impl<F> RepositoryIdentityResolver for Repositories<F>
    where
        F: Fn(String) -> Resolved<RepositoryIdentity, String> + Send + Sync,
    {
        fn resolve<'a>(
            &'a self,
            workspace_root: &'a str,
            _refresh: bool,
        ) -> BoxFuture<'a, Result<Option<RepositoryIdentity>, String>> {
            (self.0)(workspace_root.to_string())
        }
    }

    struct Favicons<F>(F);

    impl<F> FaviconResolver for Favicons<F>
    where
        F: Fn(String) -> Resolved<String, ProjectFaviconResolutionError> + Send + Sync,
    {
        fn resolve_path<'a>(
            &'a self,
            workspace_root: &'a str,
        ) -> BoxFuture<'a, Result<Option<String>, ProjectFaviconResolutionError>> {
            (self.0)(workspace_root.to_string())
        }
        fn invalidate(&self, _workspace_root: &str) {}
    }

    fn no_favicon(_root: String) -> Resolved<String, ProjectFaviconResolutionError> {
        Box::pin(async { Ok(None) })
    }

    /// `Deferred<void>`.
    #[derive(Clone)]
    struct Deferred(Arc<Semaphore>);

    impl Deferred {
        fn new() -> Self {
            Self(Arc::new(Semaphore::new(0)))
        }
        fn succeed(&self) {
            self.0.close();
        }
        async fn wait(&self) {
            assert!(self.0.acquire().await.is_err());
        }
    }

    /// `TestClock`.
    #[derive(Clone, Default)]
    struct TestClock(Arc<AtomicU64>);

    impl TestClock {
        fn now(&self) -> Now {
            let start = Instant::now();
            let seconds = Arc::clone(&self.0);
            Arc::new(move || start + Duration::from_secs(seconds.load(Ordering::SeqCst)))
        }
        fn adjust(&self, seconds: u64) {
            self.0.fetch_add(seconds, Ordering::SeqCst);
        }
    }

    fn options(max_pending: usize, concurrency: usize) -> ProjectEnrichmentServiceOptions {
        ProjectEnrichmentServiceOptions {
            cache_capacity: Some(8),
            max_pending: Some(max_pending),
            concurrency: Some(concurrency),
        }
    }

    async fn wait_for_available(
        service: &ProjectEnrichmentService,
        workspace_root: &str,
        predicate: impl Fn(&ProjectEnrichment) -> bool,
    ) -> ProjectEnrichment {
        let mut changes = service.subscribe_changes();
        loop {
            let available = service.peek(workspace_root);
            if predicate(&available) {
                return available;
            }
            changes.take().await.unwrap();
        }
    }

    fn has_identity(enrichment: &ProjectEnrichment) -> bool {
        enrichment.repository_identity.is_some()
    }

    #[tokio::test]
    async fn publishes_repository_completion_while_favicon_enrichment_is_still_pending() {
        let service = layer(
            Arc::new(Repositories(|root: String| {
                Box::pin(async move { Ok(Some(identity(&root, 1))) }) as Resolved<_, _>
            })),
            Arc::new(Favicons(|_| {
                Box::pin(std::future::pending()) as Resolved<_, _>
            })),
        );
        let mut changes = service.subscribe_changes();
        service.request("/completed");

        let change = changes.take().await.unwrap();
        assert_eq!(change.workspace_root, "/completed");
        assert!(change.repository_identity_resolved);
        assert_eq!(key(&change.enrichment), Some("example.test/v1/completed"));
        assert_eq!(change.enrichment.favicon_path, None);
    }

    #[tokio::test]
    async fn keeps_repository_workers_available_when_every_favicon_worker_is_hung() {
        let favicon_workers_started = Deferred::new();
        let favicon_starts = Arc::new(AtomicUsize::new(0));
        let started = favicon_workers_started.clone();
        let starts = Arc::clone(&favicon_starts);
        let service = make(
            Arc::new(Repositories(|root: String| {
                Box::pin(async move { Ok(Some(identity(&root, 1))) }) as Resolved<_, _>
            })),
            Arc::new(Favicons(move |_| {
                if starts.fetch_add(1, Ordering::SeqCst) + 1 == 2 {
                    started.succeed();
                }
                Box::pin(std::future::pending()) as Resolved<_, _>
            })),
            options(4, 2),
        );
        service.request("/favicon-hung-a");
        service.request("/favicon-hung-b");
        favicon_workers_started.wait().await;

        service.request("/repository-later");
        let available = wait_for_available(&service, "/repository-later", has_identity).await;
        assert_eq!(key(&available), Some("example.test/v1/repository-later"));
        assert_eq!(favicon_starts.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn reports_successful_cached_null_as_resolved_while_cold_and_failed_lookups_stay_unresolved()
     {
        let repository_started = Deferred::new();
        let started = repository_started.clone();
        let service = layer(
            Arc::new(Repositories(move |root: String| {
                let started = started.clone();
                Box::pin(async move {
                    match root.as_str() {
                        "/no-remote" => Ok(None),
                        "/fails" => Err("repository resolver failed".to_string()),
                        "/panics" => panic!("repository resolver panicked"),
                        _ => {
                            started.succeed();
                            std::future::pending().await
                        }
                    }
                }) as Resolved<_, _>
            })),
            Arc::new(Favicons(no_favicon)),
        );
        let mut changes = service.subscribe_changes();

        assert_eq!(
            service.peek("/never-requested"),
            ProjectEnrichment::default()
        );

        let in_flight = service.get_available("/in-flight");
        assert_eq!(in_flight.repository_identity, None);
        assert!(!in_flight.repository_identity_resolved);
        repository_started.wait().await;
        assert!(!service.peek("/in-flight").repository_identity_resolved);

        service.request("/no-remote");
        let null_change = changes.take().await.unwrap();
        assert_eq!(null_change.workspace_root, "/no-remote");
        assert!(null_change.repository_identity_resolved);
        assert_eq!(null_change.enrichment.repository_identity, None);
        assert!(null_change.enrichment.repository_identity_resolved);

        let warm_null = service.get_available("/no-remote");
        assert_eq!(warm_null.repository_identity, None);
        assert!(warm_null.repository_identity_resolved);

        for root in ["/fails", "/panics"] {
            service.request(root);
            let fail_change = changes.take().await.unwrap();
            assert_eq!(fail_change.workspace_root, root);
            assert!(!fail_change.repository_identity_resolved);
            let failed = service.peek(root);
            assert_eq!(failed.repository_identity, None);
            assert!(!failed.repository_identity_resolved);
        }
    }

    #[tokio::test]
    async fn deduplicates_requests_bounds_pending_work_and_reloads_invalidated_roots() {
        let first_started = Deferred::new();
        let release_first = Deferred::new();
        let repository_calls = Arc::new(Mutex::new(Vec::<String>::new()));
        let version = Arc::new(AtomicU64::new(1));
        let resolver = {
            let (first_started, release_first) = (first_started.clone(), release_first.clone());
            let (calls, version) = (Arc::clone(&repository_calls), Arc::clone(&version));
            Repositories(move |root: String| {
                let (first_started, release_first) = (first_started.clone(), release_first.clone());
                let (calls, version) = (Arc::clone(&calls), Arc::clone(&version));
                Box::pin(async move {
                    lock(&calls).push(root.clone());
                    if root == "/first" && version.load(Ordering::SeqCst) == 1 {
                        first_started.succeed();
                        release_first.wait().await;
                    }
                    Ok(Some(identity(&root, version.load(Ordering::SeqCst))))
                }) as Resolved<_, _>
            })
        };
        let service = make(
            Arc::new(resolver),
            Arc::new(Favicons(|root: String| {
                Box::pin(async move { Ok(Some(format!("{root}/favicon.svg"))) }) as Resolved<_, _>
            })),
            options(2, 1),
        );
        let calls = || lock(&repository_calls).clone();
        for _ in 0..20 {
            service.request("/first");
        }
        first_started.wait().await;
        service.request("/second");
        service.request("/dropped");
        assert_eq!(calls(), ["/first"]);

        release_first.succeed();
        wait_for_available(&service, "/second", has_identity).await;
        assert_eq!(calls(), ["/first", "/second"]);

        service.request("/dropped");
        wait_for_available(&service, "/dropped", has_identity).await;
        assert_eq!(calls(), ["/first", "/second", "/dropped"]);

        version.store(2, Ordering::SeqCst);
        service.invalidate(["/first"]);
        let invalidated = service.get_available("/first");
        assert_eq!(invalidated.repository_identity, None);
        let refreshed = wait_for_available(&service, "/first", |value| {
            key(value) == Some("example.test/v2/first")
        })
        .await;
        assert_eq!(key(&refreshed), Some("example.test/v2/first"));
        assert_eq!(calls(), ["/first", "/second", "/dropped", "/first"]);
    }

    #[tokio::test]
    async fn keeps_the_last_resolved_repository_identity_after_it_expires_and_while_it_refreshes() {
        let refresh_started = Deferred::new();
        let started = refresh_started.clone();
        let resolve_calls = AtomicUsize::new(0);
        let clock = TestClock::default();
        let service = make_with(
            Arc::new(Repositories(move |root: String| {
                let refreshing = resolve_calls.fetch_add(1, Ordering::SeqCst) + 1 > 1;
                let started = started.clone();
                Box::pin(async move {
                    if refreshing {
                        started.succeed();
                        std::future::pending::<()>().await;
                    }
                    Ok(Some(identity(&root, 1)))
                }) as Resolved<_, _>
            })),
            Arc::new(Favicons(no_favicon)),
            ProjectEnrichmentServiceOptions::default(),
            clock.now(),
        );
        let mut changes = service.subscribe_changes();
        service.request("/widgets");
        let resolved = changes.take().await.unwrap();
        assert_eq!(key(&resolved.enrichment), Some("example.test/v1/widgets"));

        clock.adjust(61);

        let expired = service.get_available("/widgets");
        assert_eq!(key(&expired), Some("example.test/v1/widgets"));
        assert!(!expired.repository_identity_resolved);

        refresh_started.wait().await;
        assert_eq!(
            key(&service.peek("/widgets")),
            Some("example.test/v1/widgets")
        );
    }

    #[tokio::test]
    async fn does_not_let_a_lookup_invalidated_mid_flight_replace_a_newer_last_identity() {
        let first_started = Deferred::new();
        let release_first = Deferred::new();
        let (started, release) = (first_started.clone(), release_first.clone());
        let resolve_calls = AtomicU64::new(0);
        let clock = TestClock::default();
        let service = Arc::new(make_with(
            Arc::new(Repositories(move |root: String| {
                let call = resolve_calls.fetch_add(1, Ordering::SeqCst) + 1;
                let (started, release) = (started.clone(), release.clone());
                Box::pin(async move {
                    if call == 1 {
                        started.succeed();
                        release.wait().await;
                    }
                    Ok(Some(identity(&root, call)))
                }) as Resolved<_, _>
            })),
            Arc::new(Favicons(no_favicon)),
            ProjectEnrichmentServiceOptions::default(),
            clock.now(),
        ));
        let first_lookup = tokio::spawn({
            let service = Arc::clone(&service);
            async move { service.read_repository_identity("/widgets").await }
        });
        first_started.wait().await;
        service.invalidate(["/widgets"]);
        let newer = service.read_repository_identity("/widgets").await;
        assert_eq!(newer, Some(identity("/widgets", 2)));

        release_first.succeed();
        first_lookup.await.unwrap();
        clock.adjust(61);

        assert_eq!(
            key(&service.peek("/widgets")),
            Some("example.test/v2/widgets")
        );
    }

    #[tokio::test]
    async fn keeps_a_lookups_identity_when_another_root_is_invalidated_mid_flight() {
        let started = Deferred::new();
        let release = Deferred::new();
        let (lookup_started, lookup_release) = (started.clone(), release.clone());
        let clock = TestClock::default();
        let service = Arc::new(make_with(
            Arc::new(Repositories(move |root: String| {
                let (started, release) = (lookup_started.clone(), lookup_release.clone());
                Box::pin(async move {
                    started.succeed();
                    release.wait().await;
                    Ok(Some(identity(&root, 1)))
                }) as Resolved<_, _>
            })),
            Arc::new(Favicons(no_favicon)),
            ProjectEnrichmentServiceOptions::default(),
            clock.now(),
        ));
        let lookup = tokio::spawn({
            let service = Arc::clone(&service);
            async move { service.read_repository_identity("/widgets").await }
        });
        started.wait().await;
        service.invalidate(["/other"]);
        release.succeed();
        lookup.await.unwrap();
        clock.adjust(61);

        assert_eq!(
            key(&service.peek("/widgets")),
            Some("example.test/v1/widgets")
        );
    }

    #[tokio::test]
    async fn an_abandoned_lookup_does_not_block_the_next_one() {
        let started = Deferred::new();
        let lookup_started = started.clone();
        let calls = AtomicU64::new(0);
        let service = Arc::new(layer(
            Arc::new(Repositories(move |root: String| {
                let call = calls.fetch_add(1, Ordering::SeqCst) + 1;
                let started = lookup_started.clone();
                Box::pin(async move {
                    if call == 1 {
                        started.succeed();
                        std::future::pending::<()>().await;
                    }
                    Ok(Some(identity(&root, call)))
                }) as Resolved<_, _>
            })),
            Arc::new(Favicons(no_favicon)),
        ));
        let abandoned = tokio::spawn({
            let service = Arc::clone(&service);
            async move { service.read_repository_identity("/widgets").await }
        });
        started.wait().await;
        abandoned.abort();
        assert!(abandoned.await.unwrap_err().is_cancelled());

        service.request("/widgets");
        let available = wait_for_available(&service, "/widgets", has_identity).await;
        assert_eq!(key(&available), Some("example.test/v2/widgets"));
    }

    #[tokio::test]
    async fn a_refresh_publishes_a_found_identity_and_stays_quiet_about_none() {
        let calls = AtomicU64::new(0);
        let service = layer(
            Arc::new(Repositories(move |root: String| {
                let call = calls.fetch_add(1, Ordering::SeqCst) + 1;
                Box::pin(async move { Ok((root != "/no-remote").then(|| identity(&root, call))) })
                    as Resolved<_, _>
            })),
            Arc::new(Favicons(no_favicon)),
        );
        let mut changes = service.subscribe_changes();
        service.refresh_repository_identity("/no-remote").await;
        service.refresh_repository_identity("/widgets").await;
        let change = changes.take().await.unwrap();
        assert_eq!(change.workspace_root, "/widgets");
        // One call for `/no-remote`, one past the caches, one to fill the cache again.
        assert_eq!(key(&change.enrichment), Some("example.test/v3/widgets"));
    }
}

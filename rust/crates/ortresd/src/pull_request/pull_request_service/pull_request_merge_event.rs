#![allow(dead_code)]

//! Port of `apps/server/src/pullRequest/PullRequestService.ts`, part 1: the service, what it is
//! made from, and its cache limits.
//!
//! Inputs and answers are the wire JSON of `packages/contracts/src/pullRequest.ts`. An error is
//! the encoded `PullRequestOperationError` or `PullRequestUnavailableError`; its `cause` may still
//! be a whole `PullRequestProviderError`, which `wire_error` reduces to what a client is sent.

use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

use futures::future::BoxFuture;
use futures::stream::{self, BoxStream, StreamExt};
use indexmap::IndexMap;
use ortres_shared::server_settings::ServerSettings;
use ortres_store::errors::PullRequestFilesViewedRepositoryError;
use ortres_store::pull_request_files_viewed::{
    PullRequestFilesViewedPage, PullRequestFilesViewedScope, SetPullRequestFilesViewedInput,
};
use serde_json::{Value, json};
use tokio::sync::broadcast;

use super::detail_cache::DiffRead;
use super::effect_cache::{Cache, Clock, Read, lock};
use super::filter_options_limit::SourceControlProviders;
use super::provider_api::PullRequestProviderApi;
use super::reference_key::ResolvedViewer;
use super::refresh_after_turn::{HeldDiffFiles, ServiceViewedFiles};
use super::revalidate::{Epochs, LastGoodRead, StaleDiff};
use crate::forge::source_control_core::server_source_control_rate_limit::SourceControlRateLimit;
use crate::forge::source_control_core::shared_definition::http_url::SourceControlDefinitionRegistry;
use crate::list_delta::ListDeltaTracker;
use crate::pull_request::pull_request_provider_registry::PullRequestProviderRegistry;
use crate::pull_request::pull_request_read_cache::PullRequestReadCache;
use crate::pull_request_viewed_files::{self, PullRequestViewedFiles};

/// `supersedesReading` over the `PullRequestReading` fields of two summaries.
pub fn supersedes_reading(current: Option<&Value>, next: &Value) -> bool {
    let Some(current) = current else {
        return true;
    };
    if current["state"] == "merged" && next["state"] != "merged" {
        return false;
    }
    let updated = |reading: &Value| reading["updatedAt"].as_str().unwrap_or_default().to_owned();
    if updated(next) != updated(current) {
        return updated(next) > updated(current);
    }
    let observed = |reading: &Value| reading["observedAt"].as_f64().unwrap_or(f64::NEG_INFINITY);
    observed(next) >= observed(current)
}

/// Providers request one extra row; 10 keeps the first page small and the probe within API limits.
pub const DEFAULT_REPOSITORY_LIST_LIMIT: i64 = 10;
pub const REPOSITORY_CONCURRENCY: usize = 12;
pub const REPOSITORY_SEARCH_CHUNK: usize = 100;
pub const FILTERED_LIST_READS: usize = 5;

// Host reads spawn CLIs and hit low quotas; briefly share results and identical in-flight reads.
pub const LIST_CACHE_TTL: i64 = 30_000;
pub const DETAIL_CACHE_TTL: i64 = 60_000;
pub const MERGED_DETAIL_CACHE_TTL: i64 = 600_000;
/// `detailTimeToLive`.
pub fn detail_time_to_live(state: Option<&str>) -> i64 {
    if state == Some("merged") {
        MERGED_DETAIL_CACHE_TTL
    } else {
        DETAIL_CACHE_TTL
    }
}
pub const CHECKS_CACHE_TTL: i64 = 15_000;
pub const REPORTED_STATE_DEDUPE_MS: i64 = 5 * 60 * 1_000;
pub const DIFF_CACHE_TTL: i64 = 60_000;
pub const COMMIT_DIFF_CACHE_TTL: i64 = 600_000;
pub const LIST_STATS_CACHE_TTL: i64 = 60_000;
pub const FILES_VIEWED_CACHE_TTL: i64 = 15_000;
pub const DIFF_STALE_WINDOW: i64 = 600_000;
pub const DIFF_SWEEP_INTERVAL: Duration = Duration::from_secs(60);
pub const VIEWER_CACHE_TTL: i64 = 600_000;
pub const STALE_DETAIL_WINDOW: i64 = 600_000;
pub const LIST_CACHE_CAPACITY: usize = 64;
pub const LIST_STATS_CACHE_CAPACITY: usize = 32;
pub const DETAIL_CACHE_CAPACITY: usize = 128;
pub const DIFF_CACHE_CAPACITY: usize = 128;
/// Each holder stays within this UTF-16 patch budget as well as its entry-count bound.
pub const DIFF_CACHE_PATCH_BUDGET_BYTES: usize = 32 * 1024 * 1024;
pub const FILES_VIEWED_CACHE_CAPACITY: usize = 128;
pub const VIEWER_CACHE_CAPACITY: usize = 32;

/// `canCacheDiff`, over the patch's size in UTF-16 bytes.
pub fn can_cache_diff(bytes: usize) -> bool {
    bytes <= DIFF_CACHE_PATCH_BUDGET_BYTES
}

/// `diffCacheEvictions`: the newest entries that fit the budget stay.
pub fn diff_cache_evictions(entries: &[(String, usize)]) -> Vec<String> {
    let mut bytes = 0;
    let mut evictions = Vec::new();
    for (key, size) in entries.iter().rev() {
        if bytes + size > DIFF_CACHE_PATCH_BUDGET_BYTES {
            evictions.push(key.clone());
        } else {
            bytes += size;
        }
    }
    evictions
}

/// The parts of `ProjectService` the service reads; shells are `OrchestrationProjectShell` JSON.
pub trait ProjectShells: Send + Sync {
    fn list_shells(
        &self,
        project_ids: Option<Vec<String>>,
    ) -> BoxFuture<'static, Result<Vec<Value>, Value>>;
    fn get_shell(&self, project_id: String) -> BoxFuture<'static, Result<Option<Value>, Value>>;
}

/// `PullRequestFilesViewedRepository`, whose Rust port borrows a connection.
pub trait FilesViewedStore: Send + Sync {
    fn list(
        &self,
        scope: PullRequestFilesViewedScope,
    ) -> BoxFuture<'static, Result<PullRequestFilesViewedPage, PullRequestFilesViewedRepositoryError>>;
    fn set(
        &self,
        input: SetPullRequestFilesViewedInput,
    ) -> BoxFuture<'static, Result<(), PullRequestFilesViewedRepositoryError>>;
}

pub type Sleep = Arc<dyn Fn(Duration) -> BoxFuture<'static, ()> + Send + Sync>;
type GetSettings = Arc<dyn Fn() -> BoxFuture<'static, Result<ServerSettings, Value>> + Send + Sync>;
type ResolveRepositoryIdentity =
    Arc<dyn Fn(String) -> BoxFuture<'static, Option<Value>> + Send + Sync>;

/// The services `make` takes from its context.
pub struct PullRequestServiceDependencies {
    pub registry: PullRequestProviderRegistry<Arc<dyn PullRequestProviderApi>>,
    pub definitions: Arc<SourceControlDefinitionRegistry>,
    /// `ServerSettingsService.getSettings`.
    pub get_settings: GetSettings,
    pub projects: Arc<dyn ProjectShells>,
    /// `RepositoryIdentityResolver.resolve`, by workspace root.
    pub resolve_repository_identity: ResolveRepositoryIdentity,
    pub source_control_providers: Arc<dyn SourceControlProviders>,
    pub rate_limits: Arc<SourceControlRateLimit>,
    pub files_viewed_store: Arc<dyn FilesViewedStore>,
    pub read_cache: Arc<PullRequestReadCache>,
    /// Milliseconds since the epoch.
    pub clock: Clock,
    pub sleep: Sleep,
}

/// `PubSub.sliding(64)`: a subscriber that falls behind loses the oldest events.
fn events<T: Clone + Send + 'static>(receiver: broadcast::Receiver<T>) -> BoxStream<'static, T> {
    stream::unfold(receiver, |mut receiver| async move {
        loop {
            match receiver.recv().await {
                Ok(event) => return Some((event, receiver)),
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    })
    .boxed()
}

/// A `SubscriptionRef` holding a revision.
pub struct Revisions {
    current: Mutex<i64>,
    changes: broadcast::Sender<i64>,
}

impl Revisions {
    pub(super) fn new() -> Self {
        Self {
            current: Mutex::new(0),
            changes: broadcast::Sender::new(64),
        }
    }

    pub fn update(&self, next: impl FnOnce(i64) -> i64) {
        let mut current = lock(&self.current);
        *current = next(*current);
        // Nobody may be subscribed.
        let _ = self.changes.send(*current);
    }

    pub fn set(&self, revision: i64) {
        self.update(|_| revision);
    }

    /// `SubscriptionRef.changes`, without the revision nothing has happened at.
    pub(super) fn subscribe(&self) -> BoxStream<'static, i64> {
        let current = lock(&self.current);
        let changes = events(self.changes.subscribe());
        stream::iter([*current])
            .chain(changes)
            .filter(|revision| std::future::ready(*revision > 0))
            .boxed()
    }
}

pub struct Caches {
    pub viewer_flights: Arc<Cache<ResolvedViewer>>,
    pub list: Arc<Cache<Value>>,
    pub checks: Arc<Cache<Value>>,
    pub watch_fingerprint: Arc<Cache<Value>>,
    pub detail: Arc<Cache<Value>>,
    pub activity: Arc<Cache<Value>>,
    pub change_breakdown: Arc<Cache<Value>>,
    pub preview: Arc<Cache<Value>>,
    pub diff: Arc<Cache<DiffRead>>,
    pub files_viewed: Arc<Cache<Value>>,
    /// Each with the time its read finished.
    pub list_stats: Arc<Cache<(Value, i64)>>,
}

pub type DetailListener = Box<dyn Fn(Value) + Send + Sync>;

pub struct Inner {
    pub dependencies: PullRequestServiceDependencies,
    /// Told `{ reference, summary }` of each detail newer than the last one.
    pub detail_readings: OnceLock<DetailListener>,
    pub merged_pull_requests: broadcast::Sender<Value>,
    pub state_changes: broadcast::Sender<Value>,
    pub pull_request_refreshes: Revisions,
    pub linked_thread_refreshes: Revisions,
    pub list_deltas: Mutex<ListDeltaTracker<Value, Value>>,
    pub viewers_by_host: Mutex<IndexMap<String, (i64, ResolvedViewer)>>,
    pub caches: Caches,
    pub epochs: Mutex<Epochs>,
    pub last_good_summary: LastGoodRead,
    pub last_good_detail: LastGoodRead,
    pub stale_diff: StaleDiff,
    pub diff_files: HeldDiffFiles,
    pub diff_sweep_pending: Mutex<bool>,
    pub viewed_files: PullRequestViewedFiles,
}

/// `PullRequestService`.
#[derive(Clone)]
pub struct PullRequestService(pub Arc<Inner>);

fn entry_key(entry: &Value) -> String {
    let field = |key: &str| entry[key].as_str().unwrap_or_default();
    format!(
        "{}\0{}\0{}\0{}",
        field("projectId"),
        field("host").to_lowercase(),
        field("repository").to_lowercase(),
        entry["number"]
    )
}

/// `make`.
pub fn make(dependencies: PullRequestServiceDependencies) -> PullRequestService {
    let clock = Arc::clone(&dependencies.clock);
    let details = || Cache::new(DETAIL_CACHE_CAPACITY, Arc::clone(&clock));
    let caches = Caches {
        viewer_flights: Cache::new(VIEWER_CACHE_CAPACITY, Arc::clone(&clock)),
        list: Cache::new(LIST_CACHE_CAPACITY, Arc::clone(&clock)),
        checks: details(),
        watch_fingerprint: details(),
        detail: details(),
        activity: details(),
        change_breakdown: details(),
        preview: details(),
        diff: Cache::new(DIFF_CACHE_CAPACITY, Arc::clone(&clock)),
        files_viewed: Cache::new(FILES_VIEWED_CACHE_CAPACITY, Arc::clone(&clock)),
        list_stats: Cache::new(LIST_STATS_CACHE_CAPACITY, Arc::clone(&clock)),
    };
    let list_deltas = ListDeltaTracker::new(
        entry_key,
        |entry: &Value| {
            json!({
                "projectId": entry["projectId"],
                "host": entry["host"],
                "repository": entry["repository"],
                "number": entry["number"],
            })
        },
        clock(),
        Value::to_string,
        8,
    );
    PullRequestService(Arc::new_cyclic(|inner: &Weak<Inner>| Inner {
        detail_readings: OnceLock::new(),
        merged_pull_requests: broadcast::Sender::new(64),
        state_changes: broadcast::Sender::new(64),
        pull_request_refreshes: Revisions::new(),
        linked_thread_refreshes: Revisions::new(),
        list_deltas: Mutex::new(list_deltas),
        viewers_by_host: Mutex::default(),
        caches,
        epochs: Mutex::default(),
        last_good_summary: LastGoodRead::new(DETAIL_CACHE_CAPACITY),
        last_good_detail: LastGoodRead::new(DETAIL_CACHE_CAPACITY),
        stale_diff: StaleDiff::default(),
        diff_files: HeldDiffFiles::default(),
        diff_sweep_pending: Mutex::new(false),
        viewed_files: pull_request_viewed_files::make(Arc::new(ServiceViewedFiles::new(
            inner.clone(),
        ))),
        dependencies,
    }))
}

impl PullRequestService {
    pub(super) fn now(&self) -> i64 {
        (self.0.dependencies.clock)()
    }

    /// `subscribeMerges`: `PullRequestMergeEvent`s from now on.
    pub fn subscribe_merges(&self) -> BoxStream<'static, Value> {
        events(self.0.merged_pull_requests.subscribe())
    }

    /// `subscribeStateChanges`: a `ThreadPullRequestKey` for each change from now on.
    pub fn subscribe_state_changes(&self) -> BoxStream<'static, Value> {
        events(self.0.state_changes.subscribe())
    }

    /// `subscribeRefreshes`.
    pub fn subscribe_refreshes(&self) -> BoxStream<'static, i64> {
        self.0.pull_request_refreshes.subscribe()
    }

    /// `subscribeLinkedThreadRefreshes`.
    pub fn subscribe_linked_thread_refreshes(&self) -> BoxStream<'static, i64> {
        self.0.linked_thread_refreshes.subscribe()
    }

    /// `observeRead`: the time is taken before the provider read, so a slow response keeps its
    /// original freshness through the caches.
    pub(super) async fn observe_read<T>(
        &self,
        read: impl Future<Output = Read<T>>,
    ) -> Read<(T, i64)> {
        let observed_at = self.now();
        Ok((read.await?, observed_at))
    }
}

#[cfg(test)]
#[path = "service_support_tests.rs"]
pub(super) mod support;

#[cfg(test)]
#[path = "pull_request_merge_event_tests.rs"]
mod pull_request_merge_event_tests;

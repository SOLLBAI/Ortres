#![allow(dead_code)]
//! Port of `packages/provider-muse/src/server/MuseUsageHome.ts`.
//!
//! `MuseUsageHome.resolve` returns `Option<Option<String>>`: the outer `None` is `Option.none()`
//! (discovery still running), `Some(None)` is `Option.some(undefined)` (no installation), and
//! `Some(Some(home))` is a resolved Muse home.
//!
//! The Effect `Cache` is a small map with a 32-entry LRU and TTLs: a resolved home is kept
//! forever, anything else is retried after 30 seconds. Concurrent lookups of one key share one
//! initialization. Environment maps carry only defined variables; TS drops `undefined` values
//! before the lookup.
//!
//! `layer` takes the SDK's `spawnMspConnection`, which has no Rust port.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use futures::FutureExt;
use futures::future::{BoxFuture, Shared, WeakShared};
use ortres_shared::env_trampoline::{env_trampoline, supports_env_chdir};
use ortres_shared::host_process;
use ortres_shared::shell::SpawnExecutableResolution;

use crate::server_sdk::{
    MuseLaunch, MuseSdkHostOptions, SpawnMuseFn, create_muse_sdk_host_effect,
    muse_initialize_params,
};

/// The cache key's environment: `Object.fromEntries` of the defined variables, ordered so equal
/// environments compare equal.
pub type MuseEnvironment = BTreeMap<String, String>;

pub type MuseHomeFuture = Pin<Box<dyn Future<Output = Option<String>> + Send>>;

/// `initialize`: starts the read-only SDK host and yields `initializeResult.museHome`, or `None`
/// when the host cannot start (`Effect.orElseSucceed(() => undefined)`).
pub type InitializeMuseHome = Arc<dyn Fn(&str, &MuseEnvironment) -> MuseHomeFuture + Send + Sync>;

/// `SpawnExecutableResolution`: the executable a binary path resolves to, `None` if missing.
pub type ResolveExecutable = Arc<dyn Fn(&str, &MuseEnvironment) -> Option<String> + Send + Sync>;

/// `capacity: 32`
const CACHE_CAPACITY: usize = 32;
/// `Duration.seconds(30)`: how long an unresolved home is kept before retrying.
const RETRY_TTL: Duration = Duration::from_secs(30);

type CacheKey = (String, MuseEnvironment);

struct CacheEntry {
    home: Option<String>,
    /// `None` is `Duration.infinity`.
    expires_at: Option<Instant>,
    last_used: u64,
}

type Lookup = BoxFuture<'static, Option<String>>;

#[derive(Default)]
struct Cache {
    entries: HashMap<CacheKey, CacheEntry>,
    /// Lookups still running. Weak, so one that every caller left is dropped and starts afresh.
    pending: HashMap<CacheKey, WeakShared<Lookup>>,
    clock: u64,
}

struct Inner {
    initialize: InitializeMuseHome,
    resolve_executable: ResolveExecutable,
    cache: Mutex<Cache>,
}

impl Cache {
    fn settled(&mut self, key: &CacheKey) -> Option<Option<String>> {
        self.clock += 1;
        let entry = self.entries.get_mut(key)?;
        if entry
            .expires_at
            .is_some_and(|expires_at| expires_at <= Instant::now())
        {
            self.entries.remove(key);
            return None;
        }
        entry.last_used = self.clock;
        Some(entry.home.clone())
    }

    fn store(&mut self, key: CacheKey, home: Option<String>) {
        self.clock += 1;
        self.pending.remove(&key);
        if !self.entries.contains_key(&key)
            && self.entries.len() >= CACHE_CAPACITY
            && let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| key.clone())
        {
            self.entries.remove(&oldest);
        }
        // Retry unavailable installations, but keep resolved homes across scans.
        let expires_at = home
            .as_ref()
            .is_none_or(String::is_empty)
            .then(|| Instant::now() + RETRY_TTL);
        self.entries.insert(
            key,
            CacheEntry {
                home,
                expires_at,
                last_used: self.clock,
            },
        );
    }
}

/// `layer`: discovery through a read-only SDK host on this machine.
pub fn layer(spawn: SpawnMuseFn) -> MuseUsageHome {
    let initialize: InitializeMuseHome = Arc::new(move |binary_path, environment| {
        let options = MuseSdkHostOptions {
            binary_path: binary_path.to_string(),
            environment: Some(environment.clone().into_iter().collect()),
            read_only: Some(true),
            startup_timeout_ms: Some(5_000),
            ..Default::default()
        };
        let spawn = spawn.clone();
        Box::pin(async move {
            let host = create_muse_sdk_host_effect(
                options,
                host_process::platform(),
                supports_env_chdir(),
                &|command, args, cwd| {
                    env_trampoline(command, args, cwd)
                        .map(|(command, args)| MuseLaunch { command, args })
                },
                spawn,
                muse_initialize_params(true),
                SpawnExecutableResolution::default_value(),
            )
            .await
            .ok()?;
            (host.close)().await;
            host.muse_home
        })
    });
    let resolve_executable: ResolveExecutable = Arc::new(|binary_path, environment| {
        let environment = environment.clone().into_iter().collect();
        SpawnExecutableResolution::default_value()(
            binary_path,
            host_process::platform(),
            &environment,
        )
    });
    MuseUsageHome::new(initialize, resolve_executable)
}

/// `MuseUsageHome`
#[derive(Clone)]
pub struct MuseUsageHome {
    inner: Arc<Inner>,
}

impl MuseUsageHome {
    pub fn new(initialize: InitializeMuseHome, resolve_executable: ResolveExecutable) -> Self {
        Self {
            inner: Arc::new(Inner {
                initialize,
                resolve_executable,
                cache: Mutex::default(),
            }),
        }
    }

    /// Moves every retry deadline `by` closer, standing in for a test clock.
    #[cfg(test)]
    pub(crate) fn advance(&self, by: Duration) {
        for entry in self.cache().entries.values_mut() {
            entry.expires_at = entry.expires_at.and_then(|at| at.checked_sub(by));
        }
    }

    fn cache(&self) -> MutexGuard<'_, Cache> {
        self.inner
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// `Cache.getSuccess`: the cached value while its TTL holds.
    fn settled(&self, key: &CacheKey) -> Option<Option<String>> {
        self.cache().settled(key)
    }

    /// `Cache.get`: the cached value, the lookup already running, or a new one.
    fn get(&self, key: &CacheKey) -> Shared<Lookup> {
        let mut cache = self.cache();
        if let Some(home) = cache.settled(key) {
            return std::future::ready(home).boxed().shared();
        }
        if let Some(running) = cache.pending.get(key).and_then(WeakShared::upgrade) {
            return running;
        }
        let usage = self.clone();
        let owned_key = key.clone();
        let lookup = async move {
            let home = (usage.inner.initialize)(&owned_key.0, &owned_key.1).await;
            usage.cache().store(owned_key, home.clone());
            home
        }
        .boxed()
        .shared();
        if let Some(weak) = lookup.downgrade() {
            cache.pending.insert(key.clone(), weak);
        }
        lookup
    }

    /// `resolve`
    pub async fn resolve(
        &self,
        binary_path: &str,
        environment: &MuseEnvironment,
        await_refresh: bool,
    ) -> Option<Option<String>> {
        let key: CacheKey = (binary_path.to_string(), environment.clone());
        if let Some(settled) = self.settled(&key) {
            return Some(settled);
        }
        // Spawn failures surface asynchronously; without this a missing CLI would report as pending.
        if (self.inner.resolve_executable)(binary_path, environment).is_none() {
            return Some(None);
        }
        if await_refresh {
            return Some(self.get(&key).await);
        }
        // Discovery runs detached so a departing caller cannot cancel it.
        let mut lookup = self.get(&key);
        // A lookup that settled synchronously needs no refresh.
        if let Some(home) = (&mut lookup).now_or_never() {
            return Some(home);
        }
        tokio::spawn(lookup);
        None
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use pretty_assertions::assert_eq;

    use super::*;

    fn environment(pairs: &[(&str, &str)]) -> MuseEnvironment {
        pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    }

    fn home_with(
        home: Option<&'static str>,
        calls: Arc<AtomicUsize>,
    ) -> (InitializeMuseHome, ResolveExecutable) {
        let initialize: InitializeMuseHome = Arc::new(move |_binary, _env| {
            calls.fetch_add(1, Ordering::SeqCst);
            let value = home.map(str::to_string);
            Box::pin(async move { value })
        });
        let resolve: ResolveExecutable = Arc::new(|binary, _env| Some(binary.to_string()));
        (initialize, resolve)
    }

    #[tokio::test]
    async fn a_missing_executable_resolves_to_no_installation_and_is_not_cached() {
        let calls = Arc::new(AtomicUsize::new(0));
        let (initialize, _) = home_with(Some("/home/muse"), calls.clone());
        let resolve: ResolveExecutable = Arc::new(|_binary, _env| None);
        let usage = MuseUsageHome::new(initialize, resolve);
        let env = environment(&[]);
        assert_eq!(usage.resolve("muse", &env, true).await, Some(None));
        assert_eq!(usage.resolve("muse", &env, false).await, Some(None));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn an_awaited_refresh_returns_the_home_and_keeps_it_across_scans() {
        let calls = Arc::new(AtomicUsize::new(0));
        let (initialize, resolve) = home_with(Some("/home/muse"), calls.clone());
        let usage = MuseUsageHome::new(initialize, resolve);
        let env = environment(&[("HOME", "/home/user")]);
        assert_eq!(
            usage.resolve("muse", &env, true).await,
            Some(Some("/home/muse".to_string()))
        );
        assert_eq!(
            usage.resolve("muse", &env, false).await,
            Some(Some("/home/muse".to_string()))
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn an_unresolved_home_is_kept_for_the_retry_window() {
        let calls = Arc::new(AtomicUsize::new(0));
        let (initialize, resolve) = home_with(None, calls.clone());
        let usage = MuseUsageHome::new(initialize, resolve);
        let env = environment(&[]);
        assert_eq!(usage.resolve("muse", &env, true).await, Some(None));
        assert_eq!(usage.resolve("muse", &env, true).await, Some(None));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn only_a_resolved_home_is_kept_without_an_expiry() {
        let mut cache = Cache::default();
        let key = |name: &str| (name.to_string(), environment(&[]));
        cache.store(key("found"), Some("/home/muse".to_string()));
        cache.store(key("missing"), None);
        cache.store(key("empty"), Some(String::new()));
        assert!(cache.entries[&key("found")].expires_at.is_none());
        assert!(cache.entries[&key("empty")].expires_at.is_some());
        assert_eq!(cache.settled(&key("missing")), Some(None));

        let missing = cache.entries.get_mut(&key("missing")).unwrap();
        missing.expires_at = Some(Instant::now());
        assert_eq!(cache.settled(&key("missing")), None);
        assert!(!cache.entries.contains_key(&key("missing")));
    }

    #[test]
    fn a_full_cache_drops_the_entry_used_least_recently() {
        let mut cache = Cache::default();
        let key = |index: usize| (index.to_string(), environment(&[]));
        for index in 0..CACHE_CAPACITY {
            cache.store(key(index), Some("/home/muse".to_string()));
        }
        assert!(cache.settled(&key(0)).is_some());
        cache.store(key(CACHE_CAPACITY), Some("/home/muse".to_string()));
        assert_eq!(cache.entries.len(), CACHE_CAPACITY);
        assert!(cache.settled(&key(0)).is_some());
        assert_eq!(cache.settled(&key(1)), None);
    }

    #[tokio::test]
    async fn a_different_environment_is_a_different_entry() {
        let calls = Arc::new(AtomicUsize::new(0));
        let (initialize, resolve) = home_with(Some("/home/muse"), calls.clone());
        let usage = MuseUsageHome::new(initialize, resolve);
        usage
            .resolve("muse", &environment(&[("A", "1")]), true)
            .await;
        usage
            .resolve("muse", &environment(&[("A", "2")]), true)
            .await;
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn concurrent_lookups_share_one_initialization() {
        let calls = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new(tokio::sync::Notify::new());
        let initialize: InitializeMuseHome = {
            let calls = calls.clone();
            let gate = gate.clone();
            Arc::new(move |_binary, _env| {
                calls.fetch_add(1, Ordering::SeqCst);
                let gate = gate.clone();
                Box::pin(async move {
                    gate.notified().await;
                    Some("/home/muse".to_string())
                })
            })
        };
        let resolve: ResolveExecutable = Arc::new(|binary, _env| Some(binary.to_string()));
        let usage = MuseUsageHome::new(initialize, resolve);
        let env = environment(&[]);
        // Discovery is still running, so nothing is known yet.
        assert_eq!(usage.resolve("muse", &env, false).await, None);
        assert_eq!(usage.resolve("muse", &env, false).await, None);
        gate.notify_one();
        let home = Some(Some("/home/muse".to_string()));
        let (first, second) = tokio::join!(
            usage.resolve("muse", &env, true),
            usage.resolve("muse", &env, true)
        );
        assert_eq!((first, second), (home.clone(), home));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_lookup_that_settles_at_once_is_not_reported_as_running() {
        let (initialize, resolve) = home_with(Some("/home/muse"), Arc::default());
        let usage = MuseUsageHome::new(initialize, resolve);
        assert_eq!(
            usage.resolve("muse", &environment(&[]), false).await,
            Some(Some("/home/muse".to_string()))
        );
    }

    #[tokio::test]
    async fn the_layer_reads_the_home_from_a_read_only_host_and_closes_it() {
        use crate::server_sdk::{InitializeResult, InitializeSchema, SpawnedMuseConnection};

        let closed = Arc::new(AtomicUsize::new(0));
        let spawned = Arc::new(Mutex::new(Vec::new()));
        let spawn: SpawnMuseFn = {
            let closed = closed.clone();
            let spawned = spawned.clone();
            Arc::new(move |input| {
                spawned.lock().expect("spawned").push(input);
                let closed = closed.clone();
                SpawnedMuseConnection {
                    initialize: Box::pin(async {
                        Ok(InitializeResult {
                            granted_capabilities: Vec::new(),
                            schema: Some(InitializeSchema { version: 1 }),
                            muse_home: Some("/home/muse".to_string()),
                        })
                    }),
                    close: Arc::new(move || {
                        closed.fetch_add(1, Ordering::SeqCst);
                        Box::pin(async {})
                    }),
                    stderr_tail: Arc::new(Vec::new),
                }
            })
        };
        // Any executable file will do: the injected spawn never runs it.
        let binary = std::env::current_exe().expect("test binary");
        let binary = binary.to_string_lossy();
        let usage = layer(spawn);
        assert_eq!(
            usage
                .resolve(&binary, &environment(&[("A", "1")]), true)
                .await,
            Some(Some("/home/muse".to_string()))
        );
        assert_eq!(closed.load(Ordering::SeqCst), 1);
        let spawned = spawned.lock().expect("spawned");
        assert_eq!(spawned.len(), 1);
        assert!(
            spawned[0].args.ends_with(
                &[
                    "serve",
                    "--disable-shell",
                    "--disable-write",
                    "--no-session-log"
                ]
                .map(str::to_string)
            )
        );
        assert_eq!(spawned[0].env.get("A").map(String::as_str), Some("1"));
    }
}

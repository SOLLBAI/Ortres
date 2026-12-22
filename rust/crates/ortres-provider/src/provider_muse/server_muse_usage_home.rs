#![allow(dead_code)]
//! Port of `packages/provider-muse/src/server/MuseUsageHome.ts`.
//!
//! `MuseUsageHome.resolve` returns `Option<Option<String>>`: the outer `None` is `Option.none()`
//! (discovery still running), `Some(None)` is `Option.some(undefined)` (no installation), and
//! `Some(Some(home))` is a resolved Muse home.
//!
//! The Effect `Cache` is a small map with a 32-entry LRU and TTLs: a resolved home is kept
//! forever, anything else is retried after 30 seconds. Gaps: concurrent lookups of one key do not
//! share an in-flight initialization (the Effect cache does), and the SDK host is injected as the
//! `initialize` closure, since `createMuseSdkHostEffect` is not wired to a process spawner here.
//! Environment maps carry only defined variables; TS drops `undefined` values before the lookup.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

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

struct Inner {
    initialize: InitializeMuseHome,
    resolve_executable: ResolveExecutable,
    cache: Mutex<(HashMap<CacheKey, CacheEntry>, u64)>,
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
                cache: Mutex::new((HashMap::new(), 0)),
            }),
        }
    }

    /// `Cache.getSuccess`: the cached value while its TTL holds.
    fn settled(&self, key: &CacheKey) -> Option<Option<String>> {
        let mut guard = self.inner.cache.lock().ok()?;
        let (entries, clock) = &mut *guard;
        *clock += 1;
        let now = Instant::now();
        let entry = entries.get_mut(key)?;
        if entry.expires_at.is_some_and(|expires_at| expires_at <= now) {
            entries.remove(key);
            return None;
        }
        entry.last_used = *clock;
        Some(entry.home.clone())
    }

    /// `Cache.get`: the cached value, or initialize and store it.
    async fn get(&self, key: &CacheKey) -> Option<String> {
        if let Some(home) = self.settled(key) {
            return home;
        }
        let home = (self.inner.initialize)(&key.0, &key.1).await;
        let expires_at = match &home {
            Some(_) => None,
            None => Some(Instant::now() + RETRY_TTL),
        };
        if let Ok(mut guard) = self.inner.cache.lock() {
            let (entries, clock) = &mut *guard;
            *clock += 1;
            if !entries.contains_key(key)
                && entries.len() >= CACHE_CAPACITY
                && let Some(oldest) = entries
                    .iter()
                    .min_by_key(|(_, entry)| entry.last_used)
                    .map(|(key, _)| key.clone())
            {
                entries.remove(&oldest);
            }
            entries.insert(
                key.clone(),
                CacheEntry {
                    home: home.clone(),
                    expires_at,
                    last_used: *clock,
                },
            );
        }
        home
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
        let background = self.clone();
        tokio::spawn(async move {
            background.get(&key).await;
        });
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
}

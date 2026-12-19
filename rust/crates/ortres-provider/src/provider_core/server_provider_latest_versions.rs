#![allow(dead_code, clippy::unwrap_used, clippy::collapsible_if)]

//! Ported from `packages/provider-core/src/server/ProviderLatestVersions.ts`.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, Notify};

pub const FOUND_TTL: Duration = Duration::from_secs(3600);
pub const MISSING_TTL: Duration = Duration::from_secs(60);

pub type Version = Option<String>; // None = null (missing), Some = version
pub type InFlightResult = Option<Version>; // None = failure, Some(None)=missing, Some(Some(v))=found

struct Pending {
    result: Arc<Mutex<Option<InFlightResult>>>,
    notify: Arc<Notify>,
}

enum Entry {
    Resolved {
        expires_at: Instant,
        version: Version,
    },
    Pending(Arc<Pending>),
}

pub struct ProviderLatestVersions {
    entries: Arc<Mutex<HashMap<String, Entry>>>,
}

impl ProviderLatestVersions {
    pub fn new() -> Self {
        Self {
            entries: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn with_seed(seed: impl IntoIterator<Item = (String, Version)>) -> Self {
        let mut map = HashMap::new();
        for (k, v) in seed {
            map.insert(
                k,
                Entry::Resolved {
                    expires_at: Instant::now() + Duration::from_secs(86400 * 365 * 100),
                    version: v,
                },
            );
        }
        Self {
            entries: Arc::new(Mutex::new(map)),
        }
    }

    pub async fn cached<F, Fut, E>(&self, key: &str, lookup: F, fresh: bool) -> Result<Version, E>
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<Version, E>> + Send + 'static,
        E: Send + 'static + Clone,
    {
        loop {
            let (existing_opt, pending_opt) = {
                let mut guard = self.entries.lock().await;
                let now = Instant::now();
                let existing_entry = guard.get(key);
                let should_use_existing = !fresh
                    && existing_entry.is_some_and(|e| match e {
                        Entry::Resolved { expires_at, .. } => *expires_at > now,
                        Entry::Pending(_) => true,
                    });
                if should_use_existing {
                    let cloned = match existing_entry {
                        Some(Entry::Resolved {
                            expires_at,
                            version,
                        }) => Some(Entry::Resolved {
                            expires_at: *expires_at,
                            version: version.clone(),
                        }),
                        Some(Entry::Pending(p)) => Some(Entry::Pending(p.clone())),
                        _ => None,
                    };
                    (cloned, None)
                } else {
                    let pending = Arc::new(Pending {
                        result: Arc::new(Mutex::new(None)),
                        notify: Arc::new(Notify::new()),
                    });
                    guard.insert(key.to_string(), Entry::Pending(pending.clone()));
                    (None, Some(pending))
                }
            };

            if let Some(existing) = existing_opt {
                match existing {
                    Entry::Resolved { version, .. } => {
                        return Ok(version);
                    }
                    Entry::Pending(pending) => {
                        let result = {
                            loop {
                                {
                                    let guard = pending.result.lock().await;
                                    if let Some(res) = guard.clone() {
                                        break res;
                                    }
                                }
                                pending.notify.notified().await;
                            }
                        };
                        match result {
                            None => continue,
                            Some(v) => return Ok(v),
                        }
                    }
                }
            } else if let Some(pending) = pending_opt {
                struct OwnerGuard {
                    key: String,
                    entries: Arc<Mutex<HashMap<String, Entry>>>,
                    pending: Arc<Pending>,
                    completed: bool,
                }
                impl Drop for OwnerGuard {
                    fn drop(&mut self) {
                        if !self.completed {
                            let key = self.key.clone();
                            let entries = self.entries.clone();
                            let pending = self.pending.clone();
                            let _ = pending.result.try_lock().map(|mut guard| {
                                *guard = Some(None);
                            });
                            pending.notify.notify_waiters();
                            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                                handle.spawn(async move {
                                    let mut guard = entries.lock().await;
                                    if let Some(Entry::Pending(p)) = guard.get(&key) {
                                        if Arc::ptr_eq(p, &pending) {
                                            guard.remove(&key);
                                        }
                                    }
                                });
                            } else if let Ok(mut guard) = entries.try_lock() {
                                if let Some(Entry::Pending(p)) = guard.get(&key) {
                                    if Arc::ptr_eq(p, &pending) {
                                        guard.remove(&key);
                                    }
                                }
                            }
                        }
                    }
                }

                let mut guard = OwnerGuard {
                    key: key.to_string(),
                    entries: self.entries.clone(),
                    pending: pending.clone(),
                    completed: false,
                };

                let lookup_result = lookup().await;
                guard.completed = true;

                match lookup_result {
                    Ok(version) => {
                        let expires_at = Instant::now()
                            + if version.is_some() {
                                FOUND_TTL
                            } else {
                                MISSING_TTL
                            };
                        {
                            let mut entries_guard = self.entries.lock().await;
                            if let Some(Entry::Pending(p)) = entries_guard.get(key) {
                                if Arc::ptr_eq(p, &pending) {
                                    entries_guard.insert(
                                        key.to_string(),
                                        Entry::Resolved {
                                            expires_at,
                                            version: version.clone(),
                                        },
                                    );
                                }
                            }
                        }
                        {
                            let mut res_guard = pending.result.lock().await;
                            *res_guard = Some(Some(version.clone()));
                        }
                        pending.notify.notify_waiters();
                        return Ok(version);
                    }
                    Err(e) => {
                        {
                            let mut entries_guard = self.entries.lock().await;
                            if let Some(Entry::Pending(p)) = entries_guard.get(key) {
                                if Arc::ptr_eq(p, &pending) {
                                    entries_guard.remove(key);
                                }
                            }
                        }
                        {
                            let mut res_guard = pending.result.lock().await;
                            *res_guard = Some(None);
                        }
                        pending.notify.notify_waiters();
                        return Err(e);
                    }
                }
            }
        }
    }

    pub async fn invalidate(&self, key: &str) {
        let mut guard = self.entries.lock().await;
        guard.remove(key);
    }

    pub async fn invalidate_all(&self) {
        let mut guard = self.entries.lock().await;
        guard.clear();
    }
}

impl Default for ProviderLatestVersions {
    fn default() -> Self {
        Self::new()
    }
}

pub fn make(seed: impl IntoIterator<Item = (String, Option<String>)>) -> ProviderLatestVersions {
    ProviderLatestVersions::with_seed(seed)
}

pub fn layer() -> ProviderLatestVersions {
    ProviderLatestVersions::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    #[tokio::test]
    async fn concurrent_misses_share_single_lookup() {
        let svc = Arc::new(ProviderLatestVersions::new());
        let (tx, rx) = tokio::sync::watch::channel(false);
        let rx = Arc::new(Mutex::new(rx));
        let lookups = Arc::new(AtomicUsize::new(0));

        let lookup = {
            let rx = rx.clone();
            let lookups = lookups.clone();
            move || {
                let rx = rx.clone();
                let lookups = lookups.clone();
                async move {
                    lookups.fetch_add(1, Ordering::SeqCst);
                    {
                        let mut rx_guard = rx.lock().await;
                        while !*rx_guard.borrow() {
                            let _ = rx_guard.changed().await;
                        }
                    }
                    Ok::<Option<String>, String>(Some("2.0.0".to_string()))
                }
            }
        };

        let mut handles = Vec::new();
        for _ in 0..3 {
            let svc = svc.clone();
            let lookup = lookup.clone();
            handles.push(tokio::spawn(async move {
                svc.cached("@example/cli", lookup, false).await.unwrap()
            }));
        }

        tokio::time::sleep(Duration::from_millis(100)).await;
        tx.send(true).unwrap();

        let mut results = Vec::new();
        for h in handles {
            results.push(h.await.unwrap());
        }

        assert_eq!(
            results,
            vec![
                Some("2.0.0".to_string()),
                Some("2.0.0".to_string()),
                Some("2.0.0".to_string())
            ]
        );
        assert_eq!(lookups.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn waiting_caller_looks_up_again_when_shared_lookup_interrupted() {
        let svc = Arc::new(ProviderLatestVersions::new());
        let lookups = Arc::new(AtomicUsize::new(0));

        let svc_clone = svc.clone();
        let lookups_clone = lookups.clone();
        let owner = tokio::spawn(async move {
            let l = {
                let lookups = lookups_clone.clone();
                move || {
                    let lookups = lookups.clone();
                    async move {
                        lookups.fetch_add(1, Ordering::SeqCst);
                        std::future::pending::<Result<Option<String>, String>>().await
                    }
                }
            };
            svc_clone.cached("@example/cli", l, false).await
        });

        tokio::time::sleep(Duration::from_millis(100)).await;

        let svc_clone2 = svc.clone();
        let lookups_clone2 = lookups.clone();
        let waiter = tokio::spawn(async move {
            let l = {
                let lookups = lookups_clone2.clone();
                move || {
                    let lookups = lookups.clone();
                    async move {
                        lookups.fetch_add(1, Ordering::SeqCst);
                        Ok::<Option<String>, String>(Some("2.0.0".to_string()))
                    }
                }
            };
            svc_clone2.cached("@example/cli", l, false).await.unwrap()
        });

        assert_eq!(lookups.load(Ordering::SeqCst), 1);
        owner.abort();
        let _ = owner.await;

        let result = waiter.await.unwrap();
        assert_eq!(result, Some("2.0.0".to_string()));

        let result2 = svc
            .cached(
                "@example/cli",
                || async { Ok::<Option<String>, String>(Some("2.0.0".to_string())) },
                false,
            )
            .await
            .unwrap();
        assert_eq!(result2, Some("2.0.0".to_string()));
        assert_eq!(lookups.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn caller_interrupted_while_claims_frees_key() {
        let svc = Arc::new(ProviderLatestVersions::new());
        let lookups = Arc::new(AtomicUsize::new(0));

        let svc_clone = svc.clone();
        let lookups_clone = lookups.clone();
        let owner = tokio::spawn(async move {
            let l = {
                let lookups = lookups_clone.clone();
                move || {
                    let lookups = lookups.clone();
                    async move {
                        lookups.fetch_add(1, Ordering::SeqCst);
                        Ok::<Option<String>, String>(Some("2.0.0".to_string()))
                    }
                }
            };
            svc_clone.cached("@example/cli", l, false).await
        });

        owner.abort();
        let _ = owner.await;

        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(lookups.load(Ordering::SeqCst), 0);

        let next = svc
            .cached(
                "@example/cli",
                {
                    let lookups = lookups.clone();
                    move || {
                        let lookups = lookups.clone();
                        async move {
                            lookups.fetch_add(1, Ordering::SeqCst);
                            Ok::<Option<String>, String>(Some("2.0.0".to_string()))
                        }
                    }
                },
                false,
            )
            .await
            .unwrap();
        assert_eq!(lookups.load(Ordering::SeqCst), 1);
        assert_eq!(next, Some("2.0.0".to_string()));
    }

    #[tokio::test]
    async fn waiting_caller_retries_after_owner_fails() {
        let svc = Arc::new(ProviderLatestVersions::new());
        let (tx, rx) = tokio::sync::watch::channel(false);
        let rx = Arc::new(Mutex::new(rx));

        let svc_clone = svc.clone();
        let owner = tokio::spawn(async move {
            let rx = rx.clone();
            svc_clone
                .cached(
                    "cli",
                    {
                        let rx = rx.clone();
                        move || {
                            let rx = rx.clone();
                            async move {
                                let mut rx_guard = rx.lock().await;
                                while !*rx_guard.borrow() {
                                    let _ = rx_guard.changed().await;
                                }
                                Err::<Option<String>, _>("offline".to_string())
                            }
                        }
                    },
                    false,
                )
                .await
        });

        let retries = Arc::new(AtomicUsize::new(0));
        let retries_clone = retries.clone();
        let svc_clone2 = svc.clone();
        let waiter = tokio::spawn(async move {
            svc_clone2
                .cached(
                    "cli",
                    {
                        let retries = retries_clone.clone();
                        move || {
                            let retries = retries.clone();
                            async move {
                                retries.fetch_add(1, Ordering::SeqCst);
                                Ok::<Option<String>, String>(Some("2.0.0".to_string()))
                            }
                        }
                    },
                    false,
                )
                .await
                .unwrap()
        });

        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(retries.load(Ordering::SeqCst), 0);

        tx.send(true).unwrap();

        let owner_res = owner.await.unwrap();
        assert!(owner_res.is_err());

        let waiter_res = waiter.await.unwrap();
        assert_eq!(waiter_res, Some("2.0.0".to_string()));
        assert_eq!(retries.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn interrupting_waiter_leaves_shared_lookup_running() {
        let svc = Arc::new(ProviderLatestVersions::new());
        let (tx, rx) = tokio::sync::watch::channel(false);
        let rx = Arc::new(Mutex::new(rx));
        let lookups = Arc::new(AtomicUsize::new(0));

        let svc_clone = svc.clone();
        let lookups_clone = lookups.clone();
        let rx_clone = rx.clone();
        let owner = tokio::spawn(async move {
            svc_clone
                .cached(
                    "cli",
                    {
                        let lookups = lookups_clone.clone();
                        let rx = rx_clone.clone();
                        move || {
                            let lookups = lookups.clone();
                            let rx = rx.clone();
                            async move {
                                lookups.fetch_add(1, Ordering::SeqCst);
                                let mut rx_guard = rx.lock().await;
                                while !*rx_guard.borrow() {
                                    let _ = rx_guard.changed().await;
                                }
                                Ok::<Option<String>, String>(Some("2.0.0".to_string()))
                            }
                        }
                    },
                    false,
                )
                .await
                .unwrap()
        });

        let svc_clone2 = svc.clone();
        let waiter = tokio::spawn(async move {
            svc_clone2
                .cached(
                    "cli",
                    || async { Ok::<Option<String>, String>(Some("2.0.0".to_string())) },
                    false,
                )
                .await
                .unwrap()
        });

        tokio::time::sleep(Duration::from_millis(100)).await;
        waiter.abort();
        let _ = waiter.await;

        tx.send(true).unwrap();
        let owner_res = owner.await.unwrap();
        assert_eq!(owner_res, Some("2.0.0".to_string()));

        let cached = svc
            .cached(
                "cli",
                || async { Ok::<Option<String>, String>(Some("2.0.0".to_string())) },
                false,
            )
            .await
            .unwrap();
        assert_eq!(cached, Some("2.0.0".to_string()));
        assert_eq!(lookups.load(Ordering::SeqCst), 1);
    }
}

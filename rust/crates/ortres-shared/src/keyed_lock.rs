//! Port of `packages/shared/src/KeyedLock.ts`.
//!
//! Per-key FIFO locks and a runner that queues effects per key.

use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};

use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinHandle;

/// TS `KeyedLock<Key>`: locks are taken per key and waiters are served in FIFO order (tokio's
/// semaphore is fair). Not reentrant: taking a key while already holding it deadlocks.
pub struct KeyedLock<Key> {
    locks: Mutex<Vec<(Key, LockEntry)>>,
}

impl<Key: Eq + Clone> KeyedLock<Key> {
    fn entries(&self) -> MutexGuard<'_, Vec<(Key, LockEntry)>> {
        self.locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// `acquire`: returns the key's semaphore and counts this user (holder or waiter).
    fn acquire(&self, key: &Key) -> Arc<Semaphore> {
        let mut locks = self.entries();
        if let Some((_, entry)) = locks.iter_mut().find(|(existing, _)| existing == key) {
            entry.users += 1;
            return Arc::clone(&entry.semaphore);
        }
        let semaphore = Arc::new(Semaphore::new(1));
        locks.push((
            key.clone(),
            LockEntry {
                semaphore: Arc::clone(&semaphore),
                users: 1,
            },
        ));
        semaphore
    }

    /// `release`: decrements users and drops the entry once nobody holds or waits for the key.
    fn release(&self, key: &Key) {
        let mut locks = self.entries();
        let Some(position) = locks.iter().position(|(existing, _)| existing == key) else {
            return;
        };
        if locks[position].1.users == 1 {
            locks.remove(position);
        } else {
            locks[position].1.users -= 1;
        }
    }

    /// `withLock`: runs `effect` while holding the key's permit; the key entry is dropped even
    /// when the future is cancelled or `effect` panics.
    pub async fn with_lock<T>(&self, key: Key, effect: impl Future<Output = T>) -> T {
        let _guard = self.lock(key).await;
        effect.await
    }

    /// `withLock` for a holder that is not one future: the key's permit, held until the drop.
    pub async fn lock(&self, key: Key) -> KeyedLockGuard<'_, Key> {
        let semaphore = self.acquire(&key);
        let mut guard = KeyedLockGuard {
            lock: self,
            key,
            permit: None,
        };
        // The semaphore is never closed, so acquire only fails on a shutdown that cannot happen.
        guard.permit = semaphore.acquire_owned().await.ok();
        guard
    }

    /// `activeKeys`: keys that currently have a holder or waiter, in first-connection order.
    pub fn active_keys(&self) -> Vec<Key> {
        self.entries().iter().map(|(key, _)| key.clone()).collect()
    }
}

/// TS `LockEntry`.
struct LockEntry {
    semaphore: Arc<Semaphore>,
    users: usize,
}

/// A held key. Dropping it is `release`.
pub struct KeyedLockGuard<'a, Key: Eq + Clone> {
    lock: &'a KeyedLock<Key>,
    key: Key,
    permit: Option<OwnedSemaphorePermit>,
}

impl<Key: Eq + Clone> Drop for KeyedLockGuard<'_, Key> {
    fn drop(&mut self) {
        drop(self.permit.take());
        self.lock.release(&self.key);
    }
}

/// `make`.
pub fn make<Key: Eq + Clone>() -> KeyedLock<Key> {
    KeyedLock {
        locks: Mutex::new(Vec::new()),
    }
}

/// TS `KeyedRunner<Key>`.
pub struct KeyedRunner<Key> {
    lock: Arc<KeyedLock<Key>>,
}

impl<Key: Eq + Clone + Send + Sync + 'static> KeyedRunner<Key> {
    /// `run`: spawns `effect` queued on `key`; a busy key delays only its own later effects.
    pub fn run(
        &self,
        key: Key,
        effect: impl Future<Output = ()> + Send + 'static,
    ) -> JoinHandle<()> {
        let lock = Arc::clone(&self.lock);
        tokio::spawn(async move { lock.with_lock(key, effect).await })
    }
}

/// `makeRunner`.
pub fn make_runner<Key: Eq + Clone + Send + Sync + 'static>() -> KeyedRunner<Key> {
    KeyedRunner {
        lock: Arc::new(make()),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use tokio::sync::Notify;

    use super::*;

    fn record(events: &Arc<Mutex<Vec<String>>>, event: &str) {
        events.lock().unwrap().push(event.to_string());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn runs_one_holder_of_a_key_at_a_time_waiters_in_the_order_they_queued() {
        let lock = Arc::new(make::<String>());
        let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let first_entered = Arc::new(Notify::new());
        let release_first = Arc::new(Notify::new());

        let first = {
            let lock = Arc::clone(&lock);
            let events = Arc::clone(&events);
            let first_entered = Arc::clone(&first_entered);
            let release_first = Arc::clone(&release_first);
            tokio::spawn(async move {
                lock.with_lock("key".to_string(), async move {
                    record(&events, "first:start");
                    first_entered.notify_one();
                    release_first.notified().await;
                    record(&events, "first:end");
                })
                .await;
            })
        };
        first_entered.notified().await;
        let second = {
            let lock = Arc::clone(&lock);
            let events = Arc::clone(&events);
            tokio::spawn(async move {
                lock.with_lock("key".to_string(), async move {
                    record(&events, "second");
                })
                .await;
            })
        };
        let third = {
            let lock = Arc::clone(&lock);
            let events = Arc::clone(&events);
            tokio::spawn(async move {
                lock.with_lock("key".to_string(), async move {
                    record(&events, "third");
                })
                .await;
            })
        };
        tokio::task::yield_now().await;
        assert_eq!(
            *events.lock().unwrap(),
            vec!["first:start".to_string()],
            "later holders must wait while the first holds the key"
        );

        release_first.notify_one();
        first.await.unwrap();
        second.await.unwrap();
        third.await.unwrap();
        assert_eq!(
            *events.lock().unwrap(),
            vec![
                "first:start".to_string(),
                "first:end".to_string(),
                "second".to_string(),
                "third".to_string(),
            ]
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn runs_holders_of_different_keys_concurrently() {
        let lock = Arc::new(make::<String>());
        let (entered_tx, mut entered_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let release = Arc::new(Semaphore::new(0));
        let hold = |key: &str| {
            let lock = Arc::clone(&lock);
            let entered_tx = entered_tx.clone();
            let release = Arc::clone(&release);
            let key = key.to_string();
            async move {
                lock.with_lock(key.clone(), async move {
                    entered_tx.send(key).unwrap();
                    let _permit = release.acquire().await.unwrap();
                })
                .await;
            }
        };

        let holder_a = tokio::spawn(hold("a"));
        let holder_b = tokio::spawn(hold("b"));
        let first = tokio::time::timeout(Duration::from_secs(5), entered_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let second = tokio::time::timeout(Duration::from_secs(5), entered_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let mut both = vec![first, second];
        both.sort();
        assert_eq!(both, vec!["a".to_string(), "b".to_string()]);
        release.add_permits(2);
        holder_a.await.unwrap();
        holder_b.await.unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn keeps_no_lock_for_a_key_once_its_holders_and_waiters_are_gone() {
        let lock = Arc::new(make::<String>());
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());

        let holder = {
            let lock = Arc::clone(&lock);
            let entered = Arc::clone(&entered);
            let release = Arc::clone(&release);
            tokio::spawn(async move {
                lock.with_lock("key".to_string(), async move {
                    entered.notify_one();
                    release.notified().await;
                })
                .await;
            })
        };
        entered.notified().await;
        let abandoned = {
            let lock = Arc::clone(&lock);
            tokio::spawn(async move {
                lock.with_lock("key".to_string(), async {}).await;
            })
        };
        let waiting = {
            let lock = Arc::clone(&lock);
            tokio::spawn(async move {
                lock.with_lock("key".to_string(), async {}).await;
            })
        };
        tokio::task::yield_now().await;
        assert_eq!(lock.active_keys(), vec!["key".to_string()]);

        abandoned.abort();
        let _ = abandoned.await;
        assert_eq!(lock.active_keys(), vec!["key".to_string()]);
        release.notify_one();
        holder.await.unwrap();
        waiting.await.unwrap();
        let failed: Result<(), &str> = lock
            .with_lock("other".to_string(), async { Err("boom") })
            .await;
        assert_eq!(failed, Err("boom"));

        assert_eq!(lock.active_keys(), Vec::<String>::new());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn runner_keeps_each_keys_effects_in_run_order_and_never_holds_up_another_key() {
        let runner = make_runner::<String>();
        let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let release = Arc::new(Notify::new());
        let other_ran = Arc::new(Notify::new());
        let busy_ran = Arc::new(Notify::new());

        {
            let events = Arc::clone(&events);
            let release = Arc::clone(&release);
            runner.run("busy".to_string(), async move {
                release.notified().await;
                record(&events, "busy:1");
            });
        }
        {
            let events = Arc::clone(&events);
            runner.run("busy".to_string(), async move {
                record(&events, "busy:2");
            });
        }
        {
            let events = Arc::clone(&events);
            let busy_ran = Arc::clone(&busy_ran);
            runner.run("busy".to_string(), async move {
                record(&events, "busy:3");
                busy_ran.notify_one();
            });
        }
        {
            let events = Arc::clone(&events);
            let other_ran = Arc::clone(&other_ran);
            runner.run("other".to_string(), async move {
                record(&events, "other");
                other_ran.notify_one();
            });
        }
        tokio::time::timeout(Duration::from_secs(5), other_ran.notified())
            .await
            .unwrap();
        assert_eq!(*events.lock().unwrap(), vec!["other".to_string()]);

        release.notify_one();
        tokio::time::timeout(Duration::from_secs(5), busy_ran.notified())
            .await
            .unwrap();
        assert_eq!(
            *events.lock().unwrap(),
            vec![
                "other".to_string(),
                "busy:1".to_string(),
                "busy:2".to_string(),
                "busy:3".to_string(),
            ]
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn runs_the_effect_in_the_callers_scope() {
        struct Finalizer(Arc<AtomicBool>);
        impl Drop for Finalizer {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }

        let lock = make::<String>();
        let finalized = Arc::new(AtomicBool::new(false));
        let caller_scope = {
            let finalized = Arc::clone(&finalized);
            lock.with_lock("key".to_string(), async move { Finalizer(finalized) })
                .await
        };
        assert!(!finalized.load(Ordering::SeqCst));
        drop(caller_scope);
        assert!(finalized.load(Ordering::SeqCst));
    }
}

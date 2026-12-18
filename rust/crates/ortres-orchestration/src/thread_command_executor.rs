//! Port of `apps/server/src/orchestration-v2/ThreadCommandExecutor.ts`.

use std::future::Future;

use ortres_shared::keyed_lock::{self, KeyedLock};
use tokio::sync::Semaphore;

/// `ThreadCommandExecutor`: per-thread command lock plus a global deletion lock. One thread
/// deletion plans and commits at a time: each decides what its deleted fork sources keep for the
/// forks still alive. Take the deletion lock before any thread lock.
pub struct ThreadCommandExecutor {
    lock: KeyedLock<String>,
    deletion: Semaphore,
}

impl ThreadCommandExecutor {
    /// `KeyedLock.withLock` for `ThreadId`.
    pub async fn with_lock<T>(&self, thread_id: String, effect: impl Future<Output = T>) -> T {
        self.lock.with_lock(thread_id, effect).await
    }

    /// `withDeletionLock`: runs one thread deletion at a time.
    pub async fn with_deletion_lock<T>(&self, effect: impl Future<Output = T>) -> T {
        // Effect's `Semaphore.withPermit` cannot fail; a closed tokio semaphore is unreachable.
        let _permit = self.deletion.acquire().await.ok();
        effect.await
    }

    /// `KeyedLock.activeKeys` for `ThreadId`.
    pub fn active_keys(&self) -> Vec<String> {
        self.lock.active_keys()
    }
}

/// `make`.
pub fn make() -> ThreadCommandExecutor {
    ThreadCommandExecutor {
        lock: keyed_lock::make(),
        deletion: Semaphore::new(1),
    }
}

/// `layer`: builds the service from `make`.
pub fn layer() -> ThreadCommandExecutor {
    make()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tokio::sync::Notify;

    use super::*;

    #[tokio::test(flavor = "current_thread")]
    async fn make_serializes_commands_for_the_same_thread_and_reports_active_keys() {
        let executor = Arc::new(layer());
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());

        let first = {
            let executor = Arc::clone(&executor);
            let active = Arc::clone(&active);
            let peak = Arc::clone(&peak);
            let entered = Arc::clone(&entered);
            let release = Arc::clone(&release);
            tokio::spawn(async move {
                executor
                    .with_lock("thread:1".to_string(), async move {
                        let running = active.fetch_add(1, Ordering::SeqCst) + 1;
                        peak.fetch_max(running, Ordering::SeqCst);
                        entered.notify_one();
                        release.notified().await;
                        active.fetch_sub(1, Ordering::SeqCst);
                    })
                    .await;
            })
        };
        entered.notified().await;
        assert_eq!(executor.active_keys(), vec!["thread:1".to_string()]);
        let second = {
            let executor = Arc::clone(&executor);
            let active = Arc::clone(&active);
            let peak = Arc::clone(&peak);
            tokio::spawn(async move {
                executor
                    .with_lock("thread:1".to_string(), async move {
                        let running = active.fetch_add(1, Ordering::SeqCst) + 1;
                        peak.fetch_max(running, Ordering::SeqCst);
                        active.fetch_sub(1, Ordering::SeqCst);
                    })
                    .await;
            })
        };
        tokio::task::yield_now().await;
        assert_eq!(peak.load(Ordering::SeqCst), 1);
        release.notify_one();
        first.await.unwrap();
        second.await.unwrap();
        assert_eq!(executor.active_keys(), Vec::<String>::new());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn deletion_lock_runs_one_deletion_at_a_time() {
        let executor = Arc::new(make());
        let running = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());

        let first = {
            let executor = Arc::clone(&executor);
            let running = Arc::clone(&running);
            let peak = Arc::clone(&peak);
            let entered = Arc::clone(&entered);
            let release = Arc::clone(&release);
            tokio::spawn(async move {
                executor
                    .with_deletion_lock(async move {
                        let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                        peak.fetch_max(now, Ordering::SeqCst);
                        entered.notify_one();
                        release.notified().await;
                        running.fetch_sub(1, Ordering::SeqCst);
                    })
                    .await;
            })
        };
        entered.notified().await;
        let second = {
            let executor = Arc::clone(&executor);
            let running = Arc::clone(&running);
            let peak = Arc::clone(&peak);
            tokio::spawn(async move {
                executor
                    .with_deletion_lock(async move {
                        let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                        peak.fetch_max(now, Ordering::SeqCst);
                        running.fetch_sub(1, Ordering::SeqCst);
                    })
                    .await;
            })
        };
        tokio::task::yield_now().await;
        assert_eq!(peak.load(Ordering::SeqCst), 1);
        release.notify_one();
        first.await.unwrap();
        second.await.unwrap();
        assert_eq!(peak.load(Ordering::SeqCst), 1);
    }
}

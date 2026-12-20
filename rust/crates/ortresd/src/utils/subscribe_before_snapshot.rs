#![allow(dead_code)]
//! Port of `apps/server/src/utils/subscribeBeforeSnapshot.ts`.
//!
//! Subscribes to a change channel around a snapshot read so no change is missed between the
//! snapshot and the subscription.

use std::future::Future;

use tokio::sync::{Semaphore, broadcast};

/// TS `SnapshotSubscription<A>`: the value read from `snapshot` and the changes published after
/// the subscription began. TS `Stream.Stream<A>` maps to a `broadcast::Receiver<A>` (a sliding
/// `PubSub`).
#[derive(Debug)]
pub struct SnapshotSubscription<A> {
    pub latest: A,
    pub changes: broadcast::Receiver<A>,
}

/// `subscribeBeforeSnapshot`: reads `snapshot` then subscribes while holding one permit of `mutex`,
/// so a publisher that also holds the permit cannot publish between the read and the subscription.
pub async fn subscribe_before_snapshot<A, E>(
    changes: &broadcast::Sender<A>,
    snapshot: impl Future<Output = Result<A, E>>,
    mutex: &Semaphore,
) -> Result<SnapshotSubscription<A>, E> {
    // Effect's `Semaphore.withPermits(1)` cannot fail; a closed tokio semaphore has no counterpart.
    let _permit = mutex.acquire().await.ok();
    let latest = snapshot.await?;
    let changes = changes.subscribe();
    Ok(SnapshotSubscription { latest, changes })
}

/// `subscribeBeforeSnapshotWithoutMutex`: subscribes before reading `snapshot`, so a change that
/// lands while the snapshot is being read is still delivered.
pub async fn subscribe_before_snapshot_without_mutex<A, E>(
    changes: &broadcast::Sender<A>,
    snapshot: impl Future<Output = Result<A, E>>,
) -> Result<SnapshotSubscription<A>, E> {
    let receiver = changes.subscribe();
    let latest = snapshot.await?;
    Ok(SnapshotSubscription {
        latest,
        changes: receiver,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicI64, Ordering};
    use std::time::Duration;

    use tokio::sync::Notify;

    use super::*;

    #[tokio::test]
    async fn atomically_reads_the_initial_snapshot_before_receiving_later_changes() {
        let (changes, _) = broadcast::channel::<i64>(1);
        let latest = Arc::new(AtomicI64::new(1));
        let mutex = Arc::new(Semaphore::new(1));
        let snapshot_started = Arc::new(Notify::new());
        let finish_snapshot = Arc::new(Notify::new());

        let subscription_handle = {
            let changes = changes.clone();
            let latest = Arc::clone(&latest);
            let mutex = Arc::clone(&mutex);
            let snapshot_started = Arc::clone(&snapshot_started);
            let finish_snapshot = Arc::clone(&finish_snapshot);
            tokio::spawn(async move {
                let snapshot = {
                    let latest = Arc::clone(&latest);
                    async move {
                        snapshot_started.notify_one();
                        finish_snapshot.notified().await;
                        Ok::<i64, ()>(latest.load(Ordering::SeqCst))
                    }
                };
                subscribe_before_snapshot(&changes, snapshot, &mutex).await
            })
        };

        snapshot_started.notified().await;
        let publish_handle = {
            let changes = changes.clone();
            let latest = Arc::clone(&latest);
            let mutex = Arc::clone(&mutex);
            tokio::spawn(async move {
                let _permit = mutex.acquire().await.unwrap();
                latest.store(2, Ordering::SeqCst);
                changes.send(2).unwrap();
            })
        };
        finish_snapshot.notify_one();

        let mut subscription = subscription_handle.await.unwrap().unwrap();
        publish_handle.await.unwrap();
        let first_change =
            tokio::time::timeout(Duration::from_secs(1), subscription.changes.recv())
                .await
                .unwrap()
                .unwrap();

        assert_eq!(subscription.latest, 1);
        assert_eq!(first_change, 2);
    }

    #[tokio::test]
    async fn subscribes_before_an_uncoordinated_snapshot_can_change() {
        let (changes, _) = broadcast::channel::<i64>(1);
        let latest = Arc::new(AtomicI64::new(1));
        let snapshot_started = Arc::new(Notify::new());
        let finish_snapshot = Arc::new(Notify::new());

        let subscription_handle = {
            let changes = changes.clone();
            let latest = Arc::clone(&latest);
            let snapshot_started = Arc::clone(&snapshot_started);
            let finish_snapshot = Arc::clone(&finish_snapshot);
            tokio::spawn(async move {
                let snapshot = {
                    let latest = Arc::clone(&latest);
                    async move {
                        snapshot_started.notify_one();
                        finish_snapshot.notified().await;
                        Ok::<i64, ()>(latest.load(Ordering::SeqCst))
                    }
                };
                subscribe_before_snapshot_without_mutex(&changes, snapshot).await
            })
        };

        snapshot_started.notified().await;
        latest.store(2, Ordering::SeqCst);
        changes.send(2).unwrap();
        finish_snapshot.notify_one();

        let mut subscription = subscription_handle.await.unwrap().unwrap();
        let first_change =
            tokio::time::timeout(Duration::from_secs(1), subscription.changes.recv())
                .await
                .unwrap()
                .unwrap();

        assert_eq!(subscription.latest, 2);
        assert_eq!(first_change, 2);
    }
}

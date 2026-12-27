//! Fibers that end with the scope that started them.

use std::future::Future;

use tokio::sync::watch;

/// A `Scope`. Dropping it ends its fibers.
pub(crate) struct Scope(watch::Sender<()>);

/// Starts fibers in a [`Scope`] without keeping it open.
#[derive(Clone)]
pub(crate) struct ScopeRef(watch::Receiver<()>);

pub(crate) fn make() -> (Scope, ScopeRef) {
    let (open, closed) = watch::channel(());
    (Scope(open), ScopeRef(closed))
}

impl Scope {
    /// How many fibers have not ended, given how many [`ScopeRef`]s there are.
    #[cfg(test)]
    pub(crate) fn fibers(&self, refs: usize) -> usize {
        self.0.receiver_count() - refs
    }
}

impl ScopeRef {
    /// `fiber`, which ends early when the scope closes and is not polled after that.
    pub(crate) fn enclose(
        &self,
        fiber: impl Future<Output = ()> + Send + 'static,
    ) -> impl Future<Output = ()> + Send + 'static {
        let mut closed = self.0.clone();
        async move {
            tokio::select! {
                biased;
                _ = closed.changed() => {}
                () = fiber => {}
            }
        }
    }

    /// `Effect.forkScoped`.
    pub(crate) fn fork(&self, fiber: impl Future<Output = ()> + Send + 'static) {
        tokio::spawn(self.enclose(fiber));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tokio::sync::Notify;

    use super::*;
    use crate::provider_session_manager::test_fixture::clock::settle;

    /// More than one of each, because a `select!` without `biased` ends some of them in time.
    const FIBERS: usize = 64;

    #[tokio::test]
    async fn a_closed_scope_runs_neither_a_fiber_that_wakes_nor_one_that_starts() {
        let (scope, fibers) = make();
        let (woken, ran) = (Arc::new(Notify::new()), Arc::new(AtomicUsize::new(0)));
        for _ in 0..FIBERS {
            let (woken, ran) = (Arc::clone(&woken), Arc::clone(&ran));
            fibers.fork(async move {
                woken.notified().await;
                ran.fetch_add(1, Ordering::SeqCst);
            });
        }
        settle().await;
        woken.notify_waiters();
        drop(scope);
        settle().await;
        assert_eq!(ran.load(Ordering::SeqCst), 0, "a fiber went on");
        for _ in 0..FIBERS {
            let ran = Arc::clone(&ran);
            let fiber = async move {
                ran.fetch_add(1, Ordering::SeqCst);
            };
            fibers.enclose(fiber).await;
        }
        assert_eq!(ran.load(Ordering::SeqCst), 0, "a fiber began");
    }
}

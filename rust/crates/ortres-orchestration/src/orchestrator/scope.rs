//! Fibers that end with the scope that started them.

use std::future::Future;

use tokio::sync::watch;

/// A `Scope`. Dropping it ends its fibers.
pub(super) struct Scope(watch::Sender<()>);

/// Starts fibers in a [`Scope`] without keeping it open.
#[derive(Clone)]
pub(super) struct ScopeRef(watch::Receiver<()>);

pub(super) fn make() -> (Scope, ScopeRef) {
    let (open, closed) = watch::channel(());
    (Scope(open), ScopeRef(closed))
}

impl Scope {
    /// How many fibers have not ended, given how many [`ScopeRef`]s there are.
    #[cfg(test)]
    pub(super) fn fibers(&self, refs: usize) -> usize {
        self.0.receiver_count() - refs
    }
}

impl ScopeRef {
    /// `fiber`, which ends early when the scope closes.
    pub(super) fn enclose(
        &self,
        fiber: impl Future<Output = ()> + Send + 'static,
    ) -> impl Future<Output = ()> + Send + 'static {
        let mut closed = self.0.clone();
        async move {
            tokio::select! {
                _ = closed.changed() => {}
                () = fiber => {}
            }
        }
    }

    /// `Effect.forkScoped`.
    pub(super) fn fork(&self, fiber: impl Future<Output = ()> + Send + 'static) {
        tokio::spawn(self.enclose(fiber));
    }
}

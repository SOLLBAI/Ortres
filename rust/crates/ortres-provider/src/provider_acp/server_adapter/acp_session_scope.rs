#![allow(dead_code)]

//! `Scope.Closeable` and `Semaphore.make(1)` for the ACP session closure of
//! `packages/provider-acp/src/server/adapter.ts`.

use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::future::BoxFuture;
use tokio::sync::OwnedMutexGuard;
use tokio::task::{AbortHandle, JoinHandle};

use super::node_status::AcpDeferred;

/// Locks for a short synchronous section. Never hold the guard across an await.
pub fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `Semaphore.make(1)`: fair and not reentrant. The guard is the permit; it can move to another
/// task, which is how `interruptTurn` hands `runtimeTransitionPermit` to its transition fiber.
#[derive(Clone, Default)]
pub struct AcpPermit(Arc<tokio::sync::Mutex<()>>);

impl AcpPermit {
    /// `Semaphore.take(1)`; dropping the guard is `release(1)`.
    pub async fn take(&self) -> OwnedMutexGuard<()> {
        Arc::clone(&self.0).lock_owned().await
    }

    /// `Semaphore.withPermitsIfAvailable(1)`: `None` when the permit is taken.
    pub fn take_if_available(&self) -> Option<OwnedMutexGuard<()>> {
        Arc::clone(&self.0).try_lock_owned().ok()
    }

    /// `Semaphore.withPermit`.
    pub async fn with_permit<F: Future>(&self, effect: F) -> F::Output {
        let _permit = self.take().await;
        effect.await
    }
}

enum ScopeEntry {
    Finalizer(BoxFuture<'static, ()>),
    Fiber {
        abort: AbortHandle,
        /// `false` for `Effect.uninterruptible`: closing waits for the end instead.
        interruptible: bool,
        ended: AcpDeferred,
    },
}

#[derive(Default)]
struct ScopeState {
    closed: bool,
    next_key: u64,
    entries: Vec<(u64, ScopeEntry)>,
}

/// `Scope.Closeable`. Clones share the scope.
#[derive(Clone, Default)]
pub struct AcpScope(Arc<Mutex<ScopeState>>);

struct FiberEnd {
    scope: AcpScope,
    key: u64,
    ended: AcpDeferred,
}

impl Drop for FiberEnd {
    fn drop(&mut self) {
        lock(&self.scope.0)
            .entries
            .retain(|(key, _)| *key != self.key);
        self.ended.succeed(());
    }
}

impl AcpScope {
    /// `Scope.make`.
    pub fn make() -> Self {
        Self::default()
    }

    pub fn ptr_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    pub fn is_closed(&self) -> bool {
        lock(&self.0).closed
    }

    /// `Scope.addFinalizer`. On a closed scope the finalizer runs at once.
    pub async fn add_finalizer(&self, finalizer: impl Future<Output = ()> + Send + 'static) {
        let finalizer: BoxFuture<'static, ()> = Box::pin(finalizer);
        let late = {
            let mut state = lock(&self.0);
            if state.closed {
                Some(finalizer)
            } else {
                let key = state.next_key;
                state.next_key += 1;
                state.entries.push((key, ScopeEntry::Finalizer(finalizer)));
                None
            }
        };
        if let Some(finalizer) = late {
            finalizer.await;
        }
    }

    /// `Effect.forkIn(scope)`: closing the scope interrupts the fiber and waits for its end. On a
    /// closed scope the effect is dropped without running. What TypeScript does in `ensuring` must
    /// be a drop guard moved into `effect`, because an interrupt drops the future.
    pub fn fork_in(&self, effect: impl Future<Output = ()> + Send + 'static) -> JoinHandle<()> {
        self.fork(effect, true)
    }

    /// `effect.pipe(Effect.uninterruptible, Effect.forkIn(scope))`.
    pub fn fork_uninterruptible_in(
        &self,
        effect: impl Future<Output = ()> + Send + 'static,
    ) -> JoinHandle<()> {
        self.fork(effect, false)
    }

    fn fork(
        &self,
        effect: impl Future<Output = ()> + Send + 'static,
        interruptible: bool,
    ) -> JoinHandle<()> {
        let mut state = lock(&self.0);
        if state.closed {
            drop(state);
            let dropped = tokio::spawn(std::future::ready(()));
            drop(effect);
            return dropped;
        }
        let key = state.next_key;
        state.next_key += 1;
        let ended = AcpDeferred::new();
        let end = FiberEnd {
            scope: self.clone(),
            key,
            ended: ended.clone(),
        };
        // The entry is pushed under the same lock, so a fiber that ends at once still finds it.
        let handle = tokio::spawn(async move {
            let _end = end;
            effect.await;
        });
        state.entries.push((
            key,
            ScopeEntry::Fiber {
                abort: handle.abort_handle(),
                interruptible,
                ended,
            },
        ));
        handle
    }

    /// `Scope.close(scope, Exit.void)`: finalizers and fibers end one by one, newest first. A
    /// second close does nothing. The fiber that closes its own scope is not waited for.
    pub async fn close(&self) {
        let entries = {
            let mut state = lock(&self.0);
            state.closed = true;
            std::mem::take(&mut state.entries)
        };
        for (_, entry) in entries.into_iter().rev() {
            match entry {
                ScopeEntry::Finalizer(finalizer) => finalizer.await,
                ScopeEntry::Fiber {
                    abort,
                    interruptible,
                    ended,
                } => {
                    if tokio::task::try_id() == Some(abort.id()) {
                        continue;
                    }
                    if interruptible {
                        abort.abort();
                    }
                    ended.wait().await;
                }
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    type Log = Arc<Mutex<Vec<&'static str>>>;

    struct OnDrop(Log, &'static str);

    impl Drop for OnDrop {
        fn drop(&mut self) {
            lock(&self.0).push(self.1);
        }
    }

    #[tokio::test]
    async fn closes_newest_first_and_only_once() {
        let log = Log::default();
        let scope = AcpScope::make();
        for name in ["first", "second"] {
            let log = Arc::clone(&log);
            scope
                .add_finalizer(async move { lock(&log).push(name) })
                .await;
        }
        let guard = OnDrop(Arc::clone(&log), "fiber");
        scope.fork_in(async move {
            let _guard = guard;
            std::future::pending::<()>().await;
        });
        scope.close().await;
        scope.close().await;
        assert_eq!(*lock(&log), ["fiber", "second", "first"]);
        assert!(scope.is_closed());
    }

    #[tokio::test]
    async fn a_closed_scope_runs_finalizers_at_once_and_drops_fibers() {
        let log = Log::default();
        let scope = AcpScope::make();
        scope.close().await;
        let late = Arc::clone(&log);
        scope
            .add_finalizer(async move { lock(&late).push("late") })
            .await;
        let guard = OnDrop(Arc::clone(&log), "guard");
        let ran = Arc::clone(&log);
        scope
            .fork_in(async move {
                let _guard = guard;
                lock(&ran).push("ran");
            })
            .await
            .unwrap();
        assert_eq!(*lock(&log), ["late", "guard"]);
    }

    #[tokio::test]
    async fn close_waits_for_an_uninterruptible_fiber() {
        let log = Log::default();
        let scope = AcpScope::make();
        let release = AcpDeferred::<()>::new();
        let (gate, ran) = (release.clone(), Arc::clone(&log));
        scope.fork_uninterruptible_in(async move {
            gate.wait().await;
            lock(&ran).push("transition");
        });
        let closing = tokio::spawn({
            let scope = scope.clone();
            async move { scope.close().await }
        });
        tokio::task::yield_now().await;
        assert!(!closing.is_finished());
        release.succeed(());
        closing.await.unwrap();
        assert_eq!(*lock(&log), ["transition"]);
    }

    #[tokio::test]
    async fn an_ended_fiber_leaves_the_scope_and_a_fiber_can_close_its_own_scope() {
        let scope = AcpScope::make();
        scope.fork_in(async {}).await.unwrap();
        assert_eq!(lock(&scope.0).entries.len(), 0);
        let own = scope.clone();
        scope
            .fork_in(async move { own.close().await })
            .await
            .unwrap();
        assert!(scope.is_closed());
    }

    #[tokio::test]
    async fn a_permit_moves_between_tasks() {
        let permit = AcpPermit::default();
        let guard = permit.take().await;
        assert!(permit.take_if_available().is_none());
        tokio::spawn(async move { drop(guard) }).await.unwrap();
        assert!(permit.take_if_available().is_some());
        assert_eq!(permit.with_permit(async { 7 }).await, 7);
    }
}

//! What Effect's fibers and scopes do for the manager: forks that end with the service, and work
//! that cleans up in place when its caller goes away.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use futures::future::BoxFuture;
use ortres_shared::keyed_lock::KeyedLock;
use tokio::sync::watch;
use tokio::task::{AbortHandle, JoinSet};

/// `Fiber.Fiber<void>`.
#[derive(Debug, Clone)]
pub(crate) struct Fiber {
    /// `None` when the scope was closed before the fork.
    abort: Option<AbortHandle>,
    /// Its sender lives in the fiber.
    ended: watch::Receiver<()>,
}

impl Fiber {
    /// `Fiber.interrupt`: returns once the fiber has stopped, so a fiber must not do it to itself.
    pub(super) async fn interrupt(&self) {
        self.abort();
        self.join().await;
    }

    /// [`Self::interrupt`] without the wait.
    pub(super) fn abort(&self) {
        if let Some(abort) = &self.abort {
            abort.abort();
        }
    }

    /// `Fiber.await`.
    pub(super) async fn join(&self) {
        let mut ended = self.ended.clone();
        while ended.changed().await.is_ok() {}
    }

    /// `===`.
    pub(super) fn is(&self, other: &Self) -> bool {
        self.ended.same_channel(&other.ended)
    }
}

/// A scope whose only finalizers are its fibers: `layerScope`, and the `FiberSet` of release
/// retries.
#[derive(Debug)]
pub(crate) struct FiberScope(Mutex<Option<JoinSet<()>>>);

impl FiberScope {
    pub(crate) fn new() -> Self {
        Self(Mutex::new(Some(JoinSet::new())))
    }

    /// `Effect.forkIn(scope)`. A closed scope runs nothing.
    pub(crate) fn fork(&self, work: impl Future<Output = ()> + Send + 'static) -> Fiber {
        let (alive, ended) = watch::channel(());
        let mut scope = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let abort = scope.as_mut().map(|fibers| {
            while fibers.try_join_next().is_some() {}
            fibers.spawn(async move {
                let _alive = alive;
                work.await;
            })
        });
        Fiber { abort, ended }
    }

    /// `Scope.close`: interrupts the fibers and waits until they have stopped.
    pub(super) async fn close(&self) {
        let fibers = self.take();
        if let Some(mut fibers) = fibers {
            fibers.shutdown().await;
        }
    }

    /// `close` for a service that is dropped, which cannot wait.
    pub(super) fn abandon(&self) {
        drop(self.take());
    }

    fn take(&self) -> Option<JoinSet<()>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

/// How interruptible work ends without a result.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Stopped<E> {
    Interrupted,
    Failed(E),
}

impl<E> From<E> for Stopped<E> {
    fn from(error: E) -> Self {
        Self::Failed(error)
    }
}

/// Tells [`OwnedWork`] that its caller went away, or that the service is closing.
#[derive(Debug, Clone)]
pub(super) struct Interrupt {
    /// Its sender lives in the caller's future.
    caller: watch::Receiver<()>,
    closing: watch::Receiver<bool>,
}

impl Interrupt {
    pub(super) fn is_requested(&self) -> bool {
        self.caller.has_changed().is_err() || *self.closing.borrow()
    }

    pub(super) async fn requested(&self) {
        let (mut caller, mut closing) = (self.caller.clone(), self.closing.clone());
        tokio::select! {
            () = async { while caller.changed().await.is_ok() {} } => {}
            // An error means that the service is gone.
            _ = closing.wait_for(|closing| *closing) => {}
        }
    }

    /// Runs an interruptible step, which is dropped at the interrupt. A step that ends first counts
    /// as done; the next one is then not started.
    pub(super) async fn run<T, E>(
        &self,
        step: impl Future<Output = T> + Send,
    ) -> Result<T, Stopped<E>> {
        if self.is_requested() {
            return Err(Stopped::Interrupted);
        }
        tokio::select! {
            biased;
            done = step => Ok(done),
            () = self.requested() => Err(Stopped::Interrupted),
        }
    }

    /// `KeyedLock.withLock` whose wait is interruptible and whose `work` is not: that one asks for
    /// the interrupt itself.
    pub(super) async fn locked<Key: Eq + Clone + Send, T, E>(
        &self,
        lock: &KeyedLock<Key>,
        key: Key,
        work: impl Future<Output = Result<T, Stopped<E>>> + Send,
    ) -> Result<T, Stopped<E>> {
        let entered = AtomicBool::new(false);
        let locked = lock.with_lock(key, async {
            entered.store(true, Ordering::Relaxed);
            work.await
        });
        let interrupted = async {
            self.requested().await;
            if entered.load(Ordering::Relaxed) {
                std::future::pending::<()>().await;
            }
        };
        tokio::select! {
            biased;
            done = locked => done,
            () = interrupted => Err(Stopped::Interrupted),
        }
    }

    /// [`Self::run`] for a step that can fail.
    pub(super) async fn attempt<T, E>(
        &self,
        step: impl Future<Output = Result<T, E>> + Send,
    ) -> Result<T, Stopped<E>> {
        self.run(step).await?.map_err(Stopped::Failed)
    }
}

/// Work that has to clean up with `await`s when its caller is dropped. It runs on a task of its own,
/// which nothing aborts: it stops at its next [`Interrupt`] step and cleans up in line, still
/// holding the locks it took.
#[derive(Debug)]
pub(super) struct OwnedWork {
    closing: watch::Sender<bool>,
    running: Arc<watch::Sender<usize>>,
}

struct Running(Arc<watch::Sender<usize>>);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.send_modify(|running| *running -= 1);
    }
}

impl OwnedWork {
    pub(super) fn new() -> Self {
        Self {
            closing: watch::Sender::new(false),
            running: Arc::new(watch::Sender::new(0)),
        }
    }

    /// The work starts when the returned future is first polled. It does not inherit the caller's
    /// task-locals, so it is never part of the caller's SQL transaction.
    pub(super) fn run<T, F>(
        &self,
        work: impl FnOnce(Interrupt) -> F + Send + 'static,
    ) -> BoxFuture<'static, T>
    where
        T: Send + 'static,
        F: Future<Output = T> + Send + 'static,
    {
        let closing = self.closing.subscribe();
        let running = Arc::clone(&self.running);
        Box::pin(async move {
            let (_caller, gone) = watch::channel(());
            let interrupt = Interrupt {
                caller: gone,
                closing,
            };
            running.send_modify(|running| *running += 1);
            let running = Running(running);
            let task = tokio::spawn(async move {
                let _running = running;
                work(interrupt).await
            });
            match task.await {
                Ok(done) => done,
                Err(error) => match error.try_into_panic() {
                    Ok(panic) => std::panic::resume_unwind(panic),
                    // Only a runtime that shuts down cancels the task, and it polls nothing again.
                    Err(_) => futures::future::pending().await,
                },
            }
        })
    }

    /// Interrupts the work that runs and all later work.
    pub(super) fn interrupt_all(&self) {
        self.closing.send_replace(true);
    }

    /// Returns once no work is running, clean-up included.
    pub(super) async fn settled(&self) {
        let mut running = self.running.subscribe();
        let _ = running.wait_for(|running| *running == 0).await;
    }
}

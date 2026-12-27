//! The layer's `Scope`: every fiber of one engine, ended together when it closes.

use std::future::Future;
use std::sync::{Mutex, PoisonError};

use tokio::sync::{oneshot, watch};
use tokio::task::{AbortHandle, JoinSet};

pub(super) struct Scope {
    tasks: Mutex<Option<JoinSet<()>>>,
    closed: watch::Sender<bool>,
}

impl Default for Scope {
    fn default() -> Self {
        Self {
            tasks: Mutex::new(Some(JoinSet::new())),
            closed: watch::Sender::new(false),
        }
    }
}

impl Scope {
    fn taken(&self) -> Option<JoinSet<()>> {
        let tasks = self.tasks.lock();
        let taken = tasks.unwrap_or_else(PoisonError::into_inner).take();
        self.closed.send_replace(true);
        taken
    }

    /// `forkIn(scope)`. Nothing runs in a closed scope.
    pub(super) fn fork(
        &self,
        task: impl Future<Output = ()> + Send + 'static,
    ) -> Option<AbortHandle> {
        let mut tasks = self.tasks.lock().unwrap_or_else(PoisonError::into_inner);
        let tasks = tasks.as_mut()?;
        while tasks.try_join_next().is_some() {}
        Some(tasks.spawn(task))
    }

    /// Runs `work` in the scope, so that only closing the scope ends it, not the caller going away.
    /// Nothing when the scope closed first, or the work broke.
    pub(super) async fn run<T: Send + 'static>(
        &self,
        work: impl Future<Output = T> + Send + 'static,
    ) -> Option<T> {
        let (answer, answered) = oneshot::channel();
        self.fork(async move {
            let _ = answer.send(work.await);
        })?;
        answered.await.ok()
    }

    pub(super) fn closed(&self) -> impl Future<Output = ()> + Send + 'static {
        let mut closed = self.closed.subscribe();
        async move {
            // The sender gone says the same.
            let _ = closed.wait_for(|closed| *closed).await;
        }
    }

    pub(super) fn is_closed(&self) -> bool {
        *self.closed.borrow()
    }

    pub(super) async fn close(&self) {
        if let Some(mut tasks) = self.taken() {
            tasks.shutdown().await;
        }
    }

    /// Closes to new tasks and lets those under way end, until `given_up`.
    pub(super) async fn drain(&self, given_up: impl Future<Output = ()>) {
        let Some(mut tasks) = self.taken() else {
            return;
        };
        let ended = tokio::select! {
            biased;
            () = async { while tasks.join_next().await.is_some() {} } => true,
            () = given_up => false,
        };
        if !ended {
            tracing::warn!(
                left = tasks.len(),
                "Workflow steps still under way are given up; they run again"
            );
            tasks.shutdown().await;
        }
    }

    /// Dropping the set aborts what is in it.
    pub(super) fn abort(&self) {
        drop(self.taken());
    }
}

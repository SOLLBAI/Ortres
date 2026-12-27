//! Work that a caller who goes away does not cut short, as an Effect finalizer does not.

use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::refusal;
use crate::git::ended_on_drop;
use crate::layout_command_approvals::TaskFolderError;
use crate::project::project_service::blocking;
use crate::workspace::workspace_lease::Ending;

/// Whether the caller of an operation still waits for it, and the server goes on.
#[derive(Clone)]
pub(super) struct Interrupt {
    operation: &'static str,
    gone: watch::Receiver<()>,
    stopping: watch::Receiver<bool>,
}

impl Interrupt {
    /// Nobody reads this error: it is what sets a rollback off.
    fn cancelled(&self) -> TaskFolderError {
        refusal(self.operation, "The request was cancelled.".to_owned())
    }

    /// Fails once the caller is gone or the server stops.
    pub(super) fn check(&self) -> Result<(), TaskFolderError> {
        if self.gone.has_changed().is_err() || *self.stopping.borrow() {
            return Err(self.cancelled());
        }
        Ok(())
    }

    async fn set(&self) {
        let (mut gone, mut stopping) = (self.gone.clone(), self.stopping.clone());
        tokio::select! {
            _ = gone.changed() => {}
            _ = stopping.wait_for(|stopping| *stopping) => {}
        }
    }

    /// `work`, ended with its processes when the caller goes or the server stops.
    pub(super) async fn or<T: Send + 'static>(
        &self,
        work: impl Future<Output = Result<T, TaskFolderError>> + Send + 'static,
    ) -> Result<T, TaskFolderError> {
        self.check()?;
        let mut work = Box::pin(work);
        tokio::select! {
            biased;
            done = &mut work => return done,
            () = self.set() => {}
        }
        // Blocks until its processes have ended, and the runtime has one thread.
        blocking(move || drop(work)).await;
        Err(self.cancelled())
    }
}

/// Runs `work` in a task of its own, which tells it when the caller is gone and lets it finish.
/// The leases around the caller stay held until then, and a server that stops waits for it.
pub(super) async fn apart<T, Work>(
    ending: &Ending,
    operation: &'static str,
    work: impl FnOnce(Interrupt) -> Work,
) -> T
where
    T: Send + 'static,
    Work: Future<Output = T> + Send + 'static,
{
    // Dropped with this future, which the receivers see.
    let (_caller, gone) = watch::channel(());
    let work = work(Interrupt {
        operation,
        gone,
        stopping: ending.stopping(),
    });
    settled(ending.outlive(ended_on_drop(work))).await
}

/// What a task of ours answers.
pub(super) async fn settled<T>(task: JoinHandle<T>) -> T {
    match task.await {
        Ok(done) => done,
        Err(error) => match error.try_into_panic() {
            Ok(panic) => std::panic::resume_unwind(panic),
            // The runtime is shutting down, so nothing polls this again.
            Err(_) => std::future::pending().await,
        },
    }
}

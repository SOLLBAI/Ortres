//! Work that a caller who goes away does not cut short, as an Effect finalizer does not.

use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::refusal;
use crate::git::ended_on_drop;
use crate::layout_command_approvals::TaskFolderError;
use crate::project::project_service::blocking;
use crate::workspace::workspace_lease::outlive;

/// Whether the caller of an operation still waits for it.
#[derive(Clone)]
pub(super) struct Interrupt {
    operation: &'static str,
    gone: watch::Receiver<()>,
}

impl Interrupt {
    /// Nobody reads this error: it is what sets a rollback off.
    fn cancelled(&self) -> TaskFolderError {
        refusal(self.operation, "The request was cancelled.".to_owned())
    }

    /// Fails once the caller is gone.
    pub(super) fn check(&self) -> Result<(), TaskFolderError> {
        self.gone.has_changed().map_err(|_| self.cancelled())?;
        Ok(())
    }

    /// `work`, ended with its processes when the caller goes.
    pub(super) async fn or<T: Send + 'static>(
        &self,
        work: impl Future<Output = Result<T, TaskFolderError>> + Send + 'static,
    ) -> Result<T, TaskFolderError> {
        self.check()?;
        let mut gone = self.gone.clone();
        let mut work = Box::pin(work);
        tokio::select! {
            biased;
            done = &mut work => return done,
            _ = gone.changed() => {}
        }
        // Blocks until its processes have ended.
        blocking(move || drop(work)).await;
        Err(self.cancelled())
    }
}

/// Runs `work` in a task of its own, which tells it when the caller is gone and lets it finish.
/// The leases around the caller stay held until then.
pub(super) async fn apart<T, Work>(
    operation: &'static str,
    work: impl FnOnce(Interrupt) -> Work,
) -> T
where
    T: Send + 'static,
    Work: Future<Output = T> + Send + 'static,
{
    // Dropped with this future, which the receivers see.
    let (_caller, gone) = watch::channel(());
    let work = work(Interrupt { operation, gone });
    settled(outlive(ended_on_drop(work))).await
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

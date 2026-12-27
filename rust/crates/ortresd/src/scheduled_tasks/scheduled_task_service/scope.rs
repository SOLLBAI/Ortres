//! The service's `Effect.scope`: work that outlives the call that started it and ends with the
//! service.

use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::watch;
use tokio::task::JoinSet;

struct Running(Arc<watch::Sender<usize>>);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.send_modify(|running| *running -= 1);
    }
}

#[derive(Default)]
pub struct Scope {
    /// Dropping the set aborts what still runs.
    tasks: Mutex<JoinSet<()>>,
    running: Arc<watch::Sender<usize>>,
}

impl Scope {
    /// `Effect.forkIn`.
    pub fn spawn(&self, work: impl Future<Output = ()> + Send + 'static) {
        self.running.send_modify(|running| *running += 1);
        let running = Running(Arc::clone(&self.running));
        let mut tasks = self.tasks.lock().unwrap_or_else(PoisonError::into_inner);
        while tasks.try_join_next().is_some() {}
        tasks.spawn(async move {
            let _running = running;
            work.await;
        });
    }

    pub async fn settle(&self) {
        let mut running = self.running.subscribe();
        // The sender lives in `self`, so the wait cannot fail.
        let _ = running.wait_for(|running| *running == 0).await;
    }
}

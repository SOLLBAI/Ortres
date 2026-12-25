#![allow(dead_code)]

//! The finalizers of `AntigravityInstallation.ts`'s scopes: temporary directories and validated
//! processes are let go in order, also when the future that holds them is dropped.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use ortres_provider::server_acp_session_runtime::spawn::AcpProcessHost;
use ortres_provider::server_acp_session_runtime::terminate::acp_taskkill_terminator;
use tokio::sync::watch;

use super::super::codex_installation::lock;
use super::{AntigravityInstallation, chmod};

/// Runs cleanups one after another, in the order they were deferred.
#[derive(Default)]
pub(crate) struct Cleanups {
    deferred: AtomicUsize,
    finished: watch::Sender<usize>,
}

/// Lets the next cleanup run, also after a panic.
struct Finished(Arc<Cleanups>);

impl Drop for Finished {
    fn drop(&mut self) {
        self.0.finished.send_modify(|finished| *finished += 1);
    }
}

impl Cleanups {
    pub(crate) fn defer(self: &Arc<Self>, cleanup: impl Future<Output = ()> + Send + 'static) {
        // Without a runtime the process is ending, and nothing can wait for the cleanup.
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let turn = self.deferred.fetch_add(1, Ordering::SeqCst);
        let cleanups = Arc::clone(self);
        runtime.spawn(async move {
            cleanups.finished(turn).await;
            let _finished = Finished(cleanups);
            cleanup.await;
        });
    }

    async fn finished(&self, count: usize) {
        // The sender is `self`, so the wait cannot fail.
        let _ = self
            .finished
            .subscribe()
            .wait_for(|finished| *finished >= count)
            .await;
    }

    /// Waits for everything deferred until now.
    pub(crate) async fn settled(&self) {
        self.finished(self.deferred.load(Ordering::SeqCst)).await;
    }
}

/// The pids of the agents that validations started and that still run.
#[derive(Clone, Default)]
pub struct ValidationAgents(Arc<Mutex<BTreeSet<u32>>>);

struct RunningAgent(ValidationAgents, u32);

impl Drop for RunningAgent {
    fn drop(&mut self) {
        lock(&self.0.0).remove(&self.1);
    }
}

impl ValidationAgents {
    /// `host`, whose agents are recorded here until they end.
    pub(crate) fn watched(&self, mut host: AcpProcessHost) -> AcpProcessHost {
        let agents = self.clone();
        let watch = host.process_watch.take();
        host.process_watch = Some(Arc::new(move |pid| {
            lock(&agents.0).insert(pid);
            let running = RunningAgent(agents.clone(), pid);
            Box::new((running, watch.as_ref().map(|watch| watch(pid))))
        }));
        host
    }

    /// Stops the process tree of each agent that still runs.
    pub(crate) fn stop_trees(&self) -> impl Future<Output = ()> + Send + 'static {
        let agents = self.clone();
        async move {
            let running: Vec<u32> = lock(&agents.0).iter().copied().collect();
            for pid in running {
                if let Err(error) = acp_taskkill_terminator()(i64::from(pid)).await {
                    tracing::debug!(?error, "Could not stop an Antigravity validation");
                }
            }
        }
    }
}

/// `fs.makeTempDirectoryScoped`. Dropping it removes the directory.
pub(crate) struct TempDirectory {
    installation: Arc<AntigravityInstallation>,
    path: PathBuf,
}

impl TempDirectory {
    pub(crate) fn make(
        installation: &Arc<AntigravityInstallation>,
        parent: &Path,
        prefix: &str,
    ) -> std::io::Result<Self> {
        let directory = Self {
            path: tempfile::Builder::new()
                .prefix(prefix)
                .tempdir_in(parent)?
                .keep(),
            installation: Arc::clone(installation),
        };
        chmod(&directory.path, 0o700)?;
        Ok(directory)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirectory {
    fn drop(&mut self) {
        let installation = Arc::clone(&self.installation);
        let path = std::mem::take(&mut self.path);
        self.installation.cleanups.defer(async move {
            let files = &installation.options.host.files;
            let removed = match files.before_remove(path.clone()).await {
                Ok(()) => installation.remove_release_directory(&path).await,
                Err(error) => Err(error),
            };
            if let Err(error) = removed {
                tracing::debug!(%error, "Could not remove an Antigravity temporary directory");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_a_validation_agent_until_it_ends() {
        let agents = ValidationAgents::default();
        let mut host = crate::acp_registry_host::agent_process_host();
        host.process_watch = None;
        let watch = agents.watched(host).process_watch;
        let running = watch.map(|watch| watch(7));
        let recorded: Vec<u32> = lock(&agents.0).iter().copied().collect();
        assert_eq!(recorded, [7]);
        drop(running);
        assert!(lock(&agents.0).is_empty());
    }
}

//! Starts and stops what [`layer`](super::layer) built, in the order of `serverRuntimeStartup.ts`.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::OrchestrationRuntime;
use crate::provider_runtime_recovery_service::{
    ProviderRuntimeReconciliationSummary, RecoveryTrigger,
};
use crate::provider_session_manager::ProviderSessionManagerV2Shape as _;

/// How long [`OrchestrationRuntime::stop`] lets a running effect end by itself.
const WORKER_STOP_TIMEOUT: Duration = Duration::from_secs(1);

/// The loops of a started runtime. Dropping it ends them at once.
pub struct RunningWorkers {
    stop: watch::Sender<bool>,
    effects: JoinHandle<()>,
    transcripts: JoinHandle<()>,
}

impl Drop for RunningWorkers {
    fn drop(&mut self) {
        self.effects.abort();
        self.transcripts.abort();
    }
}

/// The step that failed, and why.
#[derive(Debug)]
pub struct StartError {
    step: &'static str,
    cause: String,
}

impl fmt::Display for StartError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "The orchestrator stopped at {}: {}",
            self.step, self.cause
        )
    }
}

impl std::error::Error for StartError {}

fn failed<E: fmt::Display>(step: &'static str) -> impl FnOnce(E) -> StartError {
    move |error| StartError {
        step,
        cause: error.to_string(),
    }
}

impl OrchestrationRuntime {
    /// Brings what the last process left behind in order, and only then takes new work.
    pub async fn start(
        &self,
    ) -> Result<(RunningWorkers, ProviderRuntimeReconciliationSummary), StartError> {
        let importer = &self.stores.legacy_importer;
        let shells = importer.reconcile_shells().await;
        shells.map_err(failed("the import of old threads"))?;
        let recovered = self.recovery.recover().await;
        let recovered = recovered.map_err(failed("the recovery of runs"))?;
        let delegated = self.orchestrator.recover_delegated_tasks().await;
        delegated.map_err(failed("the recovery of delegated tasks"))?;

        let (stop, stopping) = watch::channel(false);
        let worker = Arc::clone(&self.effect_worker);
        let effects = tokio::spawn(async move { worker.run_daemon(stopping).await });
        let importer = Arc::clone(importer);
        let transcripts = tokio::spawn(async move {
            importer.import_pending_transcripts().await;
        });
        let workers = RunningWorkers {
            stop,
            effects,
            transcripts,
        };
        Ok((workers, recovered))
    }

    /// Takes no more work, marks the runs to go on after the restart, ends every agent and settles
    /// what their threads still show as running.
    pub async fn stop(&self, mut workers: RunningWorkers) {
        workers.stop.send_replace(true);
        let ended = tokio::time::timeout(WORKER_STOP_TIMEOUT, &mut workers.effects).await;
        if ended.is_err() {
            tracing::warn!("An orchestration effect was cut off at shutdown");
        }
        drop(workers);
        if let Err(error) = self.recovery.prepare_for_shutdown().await {
            tracing::warn!(%error, "Runs may not go on after the restart");
        }
        self.provider_sessions.shutdown().await;
        match self.recovery.reconcile(RecoveryTrigger::Shutdown).await {
            Ok(summary) => tracing::info!(?summary, "Settled the threads at shutdown"),
            Err(error) => tracing::warn!(%error, "Could not settle the threads at shutdown"),
        }
        self.provider_sessions.close_layer().await;
    }
}

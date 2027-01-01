use std::any::Any;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt;
use futures::future::BoxFuture;
use futures::future::join_all;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::sync::{oneshot, watch};
use tokio::task::JoinSet;

use crate::effect_outbox::{
    EffectOutboxError, EffectOutboxV2Shape, OrchestrationEffectRequestV2,
    OrchestrationEffectStatusV2, OrchestrationEffectV2,
};
use crate::sql_client::Clock;

mod executor;
mod inputs;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(crate) mod test_support;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod worker_tests;

pub use executor::{EffectExecutorServices, OrchestrationEffectExecutorV2, layer_executor};
pub(crate) use inputs::error_cause;
pub use inputs::{
    EffectAttachments, EffectNativeThreads, EffectRollbacks, EffectRunFinalization,
    EffectThreadTitles, EffectThreads, EffectTurnStarts, FailStartingRunError,
    FailStartingRunInput, RollbackFailure, StartRunExit, StartRunInput, StartedAttempt,
    ThreadCallError,
};

const MAX_ATTEMPTS: i64 = 5;
/// `SQLITE_FULL`: a full disk can be freed while the server keeps running.
const SQLITE_FULL: i64 = 13;
const LIVENESS_POLL: Duration = Duration::from_secs(30);
const SLOT_WAIT: Duration = Duration::from_secs(30);
const DELEGATED_TASKS_STOP_TIMEOUT: Duration = Duration::from_secs(30);
const FAILED_CLAIM_COOL_OFF: Duration = Duration::from_secs(1);
const DAEMON_SLOTS: u32 = 4;

#[derive(Debug)]
pub enum EffectExecutionError {
    Retry(String),
    RunStateMissing(String),
}

pub trait EffectExecutor: Send + Sync {
    fn execute(
        &self,
        effect: OrchestrationEffectV2,
        will_retry: bool,
    ) -> BoxFuture<'_, Result<(), EffectExecutionError>>;
}

#[derive(Clone)]
pub struct EffectWorker {
    outbox: Arc<dyn EffectOutboxV2Shape>,
    executor: Arc<dyn EffectExecutor>,
    worker_id: String,
    now: Clock,
}

/// What `classifySqliteError` calls a lock timeout: `SQLITE_BUSY` and `SQLITE_LOCKED`, with their
/// extended codes.
fn is_sqlite_lock(errcode: i64) -> bool {
    matches!(errcode & 0xff, 5 | 6)
}

/// A settlement that fails for a lock or a full disk can succeed once either clears; waiting is
/// the only way to free the thread while this worker owns the running row.
fn is_sqlite_lock_or_full(errcode: i64) -> bool {
    is_sqlite_lock(errcode) || errcode & 0xff == SQLITE_FULL
}

impl EffectWorker {
    pub fn new(
        outbox: Arc<dyn EffectOutboxV2Shape>,
        executor: Arc<dyn EffectExecutor>,
        worker_id: String,
        now: Clock,
    ) -> Self {
        Self {
            outbox,
            executor,
            worker_id,
            now,
        }
    }

    pub async fn run_once(
        &self,
        recovery: bool,
        max_running_title_generations: Option<u32>,
    ) -> Result<bool, EffectOutboxError> {
        let Some(effect) = self
            .outbox
            .claim_next(
                self.worker_id.clone(),
                recovery.then_some(true),
                max_running_title_generations,
            )
            .await?
        else {
            return Ok(false);
        };

        let id = effect.id.clone();
        let mut cancelled = self.outbox.await_cancellation(id.clone());
        // Register first, then check persisted cancellation to cover both sides of the claim.
        let armed = futures::poll!(cancelled.as_mut());
        let already_cancelled = match self.was_cancelled(&id).await {
            Ok(cancelled) => cancelled,
            Err(error) => {
                self.outbox.clear_cancellation(id.clone()).await;
                self.recover_claim(&id, &requeue(&error)).await;
                return Err(error);
            }
        };
        if armed.is_ready() || already_cancelled {
            self.outbox.clear_cancellation(id).await;
            return Ok(true);
        }

        let execution = async {
            // The executor is called inside the guard: it can panic before it returns a future.
            let execute = AssertUnwindSafe(async {
                self.executor
                    .execute(effect.clone(), effect.attempt_count < MAX_ATTEMPTS)
                    .await
            })
            .catch_unwind()
            .map(|result| {
                result.unwrap_or_else(|panic| {
                    Err(EffectExecutionError::Retry(panic_text(panic.as_ref())))
                })
            });
            if matches!(
                effect.request,
                OrchestrationEffectRequestV2::DelegatedTasksStop { .. }
            ) {
                // A hung stop would keep the thread lease and block every later effect.
                tokio::time::timeout(DELEGATED_TASKS_STOP_TIMEOUT, execute)
                    .await
                    .map_err(|_| EffectExecutionError::Retry("Timed out after 30s.".to_owned()))?
            } else {
                execute.await
            }
        };
        let outcome = tokio::select! {
            biased;
            () = &mut cancelled => None,
            result = execution => Some(result),
        };
        self.outbox.clear_cancellation(id.clone()).await;

        let Some(outcome) = outcome else {
            return Ok(true);
        };
        let mut operation = "complete";
        let settlement = match outcome {
            Ok(()) => Settlement::Succeeded,
            Err(failure) => {
                operation = "reschedule";
                let (error, run_state_missing) = match failure {
                    EffectExecutionError::Retry(error) => (error, false),
                    EffectExecutionError::RunStateMissing(error) => (error, true),
                };
                let non_retryable = already_stopped(&effect.request, &error);
                tracing::warn!(
                    effect_id = id,
                    effect_type = effect.request.type_name(),
                    attempt_count = effect.attempt_count,
                    non_retryable,
                    error,
                    "Orchestration effect execution failed"
                );
                if non_retryable {
                    Settlement::Succeeded
                } else if effect.attempt_count >= MAX_ATTEMPTS
                    && (run_state_missing || !owns_starting_run(&effect.request))
                {
                    Settlement::Failed(error)
                } else {
                    let exponent = effect.attempt_count.saturating_sub(1).clamp(0, 9) as u32;
                    let delay = (100_i64 << exponent).min(30_000);
                    Settlement::Retry(error, delay)
                }
            }
        };
        let updated = match self.settle(&id, &settlement).await {
            Ok(updated) => updated,
            Err(error) => {
                let recovery = match (&settlement, &effect.request) {
                    (Settlement::Succeeded, request) if process_bound(request) => {
                        terminalize(&error)
                    }
                    (Settlement::Failed(_), _) => terminalize(&error),
                    _ => requeue(&error),
                };
                self.recover_claim(&id, &recovery).await;
                return Err(error);
            }
        };
        if updated || self.was_cancelled(&id).await? {
            Ok(true)
        } else {
            Err(EffectOutboxError {
                operation: operation.to_owned(),
                effect_id: Some(id),
                cause: Some(serde_json::json!(
                    "The worker no longer owns the effect lease."
                )),
            })
        }
    }

    /// Releases a claim after the worker itself failed; the caller reports that first failure.
    async fn recover_claim(&self, id: &str, recovery: &Settlement) {
        match self.settle(id, recovery).await {
            Ok(true) => {}
            Ok(false) => {
                tracing::warn!(
                    effect_id = id,
                    "Could not recover effect after worker lost its lease"
                );
            }
            Err(error) => {
                tracing::error!(effect_id = id, %error, "Failed to settle the claimed effect");
            }
        }
    }

    async fn settle(&self, id: &str, settlement: &Settlement) -> Result<bool, EffectOutboxError> {
        loop {
            let result = match settlement {
                Settlement::Succeeded => {
                    self.outbox
                        .succeed(id.to_owned(), self.worker_id.clone())
                        .await
                }
                Settlement::Failed(error) => {
                    self.outbox
                        .fail(id.to_owned(), self.worker_id.clone(), error.clone())
                        .await
                }
                Settlement::Retry(error, delay) => {
                    self.outbox
                        .retry(id.to_owned(), self.worker_id.clone(), error.clone(), *delay)
                        .await
                }
            };
            match result {
                Err(error)
                    if error
                        .cause
                        .as_ref()
                        .and_then(|cause| cause["errcode"].as_i64())
                        .is_some_and(is_sqlite_lock_or_full) =>
                {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                result => return result,
            }
        }
    }

    async fn was_cancelled(&self, id: &str) -> Result<bool, EffectOutboxError> {
        Ok(self
            .outbox
            .get(id.to_owned())
            .await?
            .is_some_and(|effect| effect.status == OrchestrationEffectStatusV2::Cancelled))
    }

    pub async fn drain(&self, max_effects: usize) -> Result<usize, EffectOutboxError> {
        let mut worked = 0;
        while worked < max_effects && self.run_once(false, None).await? {
            worked += 1;
        }
        Ok(worked)
    }

    pub async fn run_daemon(&self, shutdown: watch::Receiver<bool>) {
        // Reserve a slot for turns even when title generation is slow.
        join_all((0..DAEMON_SLOTS).map(|_| self.run(shutdown.clone(), Some(DAEMON_SLOTS - 1))))
            .await;
    }

    pub async fn run(
        &self,
        mut shutdown: watch::Receiver<bool>,
        max_running_title_generations: Option<u32>,
    ) {
        let mut attempts = JoinSet::new();
        tokio::select! {
            biased;
            _ = shutdown.wait_for(|stopping| *stopping) => {}
            () = async {
                loop {
                    while let Some(result) = attempts.try_join_next() {
                        if let Err(error) = result {
                            tracing::warn!(%error, "Orchestration effect worker task failed");
                        }
                    }
                    let (completed, result) = oneshot::channel();
                    let worker = self.clone();
                    attempts.spawn(async move {
                        let outcome = worker.run_once(false, max_running_title_generations).await;
                        if let Err(error) = &outcome {
                            tracing::warn!(%error, "Orchestration effect worker failed");
                        }
                        let _ = completed.send(outcome);
                    });
                    let delay = match tokio::time::timeout(SLOT_WAIT, result).await {
                        // The running row still guards its thread while this slot claims other work.
                        Err(_) | Ok(Ok(Ok(true))) => {
                            tokio::task::yield_now().await;
                            continue;
                        }
                        Ok(Ok(Ok(false))) => {
                            self.next_delay(max_running_title_generations).await
                        }
                        // Failed claims can leave overdue rows; cool off, also from notifications.
                        Ok(Ok(Err(_)) | Err(_)) => {
                            tokio::time::sleep(FAILED_CLAIM_COOL_OFF).await;
                            continue;
                        }
                    };
                    tokio::select! {
                        () = self.outbox.await_available() => {}
                        () = tokio::time::sleep(delay) => {}
                    }
                }
            } => {}
        }
        attempts.shutdown().await;
    }

    async fn next_delay(&self, max_running_title_generations: Option<u32>) -> Duration {
        let next = match self
            .outbox
            .next_claimable_at(max_running_title_generations)
            .await
        {
            Ok(next) => next,
            Err(error) => {
                tracing::warn!(%error, "Failed to read the next orchestration effect deadline");
                return LIVENESS_POLL;
            }
        };
        next.and_then(|next| OffsetDateTime::parse(&next, &Rfc3339).ok())
            .and_then(|next| i64::try_from(next.unix_timestamp_nanos() / 1_000_000).ok())
            .map_or(LIVENESS_POLL, |next| {
                let remaining = next.saturating_sub((self.now)());
                Duration::from_millis(if remaining > 0 { remaining as u64 } else { 25 })
                    .min(LIVENESS_POLL)
            })
    }
}

enum Settlement {
    Succeeded,
    Failed(String),
    Retry(String, i64),
}

/// `requeueClaim`.
fn requeue(error: &EffectOutboxError) -> Settlement {
    Settlement::Retry(
        format!(
            "Worker failed before settling the claimed effect: {}",
            with_cause(error)
        ),
        0,
    )
}

/// `terminalizeClaim`.
fn terminalize(error: &EffectOutboxError) -> Settlement {
    Settlement::Failed(format!(
        "Worker failed to settle a process-bound effect after execution started: {}",
        with_cause(error)
    ))
}

fn with_cause(error: &EffectOutboxError) -> String {
    match &error.cause {
        None => error.to_string(),
        Some(cause) => match cause["message"].as_str().or(cause.as_str()) {
            Some(message) => format!("{error} {message}"),
            None => format!("{error} {cause}"),
        },
    }
}

fn panic_text(panic: &(dyn Any + Send)) -> String {
    let message = panic
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| panic.downcast_ref::<String>().map(String::as_str));
    match message {
        Some(message) => format!("The effect executor panicked: {message}"),
        None => "The effect executor panicked.".to_owned(),
    }
}

fn process_bound(request: &OrchestrationEffectRequestV2) -> bool {
    matches!(
        request,
        OrchestrationEffectRequestV2::ProviderSessionApplyModelSelection { .. }
            | OrchestrationEffectRequestV2::ProviderSessionApplyThreadTitle { .. }
            | OrchestrationEffectRequestV2::ProviderTurnStart { .. }
            | OrchestrationEffectRequestV2::ProviderTurnInterrupt { .. }
            | OrchestrationEffectRequestV2::ProviderTurnSteer { .. }
            | OrchestrationEffectRequestV2::ProviderTurnRestart { .. }
            | OrchestrationEffectRequestV2::RuntimeRequestRespond { .. }
    )
}
fn owns_starting_run(request: &OrchestrationEffectRequestV2) -> bool {
    matches!(
        request,
        OrchestrationEffectRequestV2::ProviderTurnStart { .. }
            | OrchestrationEffectRequestV2::ProviderTurnRestart { .. }
    )
}

fn already_stopped(request: &OrchestrationEffectRequestV2, error: &str) -> bool {
    if !matches!(
        request,
        OrchestrationEffectRequestV2::ProviderTurnInterrupt { .. }
    ) {
        return false;
    }
    let error = error.to_ascii_lowercase();
    [
        "is not active",
        "hard teardown is already in progress",
        "treating as already interrupted",
        "treating as already stopped",
    ]
    .iter()
    .any(|text| error.contains(text))
}

#[cfg(test)]
#[allow(clippy::panic)]
mod tests {
    use std::error::Error;
    use std::sync::atomic::{AtomicI64, Ordering};

    use rusqlite::Connection;
    use serde_json::Value;
    use tokio::sync::Notify;

    use crate::effect_outbox::PendingOrchestrationEffectV2;
    use crate::effect_outbox::sql::SqlEffectOutbox;
    use crate::sql_client::SqlClient;

    use super::*;

    struct Executor<F>(F);
    impl<F> EffectExecutor for Executor<F>
    where
        F: Fn(OrchestrationEffectV2, bool) -> BoxFuture<'static, Result<(), EffectExecutionError>>
            + Send
            + Sync,
    {
        fn execute(
            &self,
            effect: OrchestrationEffectV2,
            will_retry: bool,
        ) -> BoxFuture<'_, Result<(), EffectExecutionError>> {
            (self.0)(effect, will_retry)
        }
    }

    struct Storage {
        client: SqlClient,
        outbox: Arc<SqlEffectOutbox>,
        now: Clock,
        time: Arc<AtomicI64>,
    }

    fn storage() -> Result<Storage, Box<dyn Error>> {
        storage_in(Connection::open_in_memory()?)
    }

    fn storage_in(connection: Connection) -> Result<Storage, Box<dyn Error>> {
        let schema: Value = serde_json::from_str(include_str!(
            "../../../fixtures/golden/orchestration_writes/schema.json"
        ))?;
        let statement = schema["statements"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .find(|statement| {
                statement.starts_with("CREATE TABLE \"orchestration_v2_effect_outbox\"")
            })
            .ok_or("outbox schema missing")?;
        connection.execute_batch(statement)?;
        let time = Arc::new(AtomicI64::new(1_777_593_600_000));
        let now: Clock = {
            let time = Arc::clone(&time);
            Arc::new(move || time.load(Ordering::Relaxed))
        };
        let client = SqlClient::new(connection);
        Ok(Storage {
            outbox: Arc::new(SqlEffectOutbox::new(client.clone(), now.clone())),
            client,
            now,
            time,
        })
    }

    fn pending(id: &str) -> PendingOrchestrationEffectV2 {
        PendingOrchestrationEffectV2 {
            id: id.to_owned(),
            command_id: format!("command:{id}"),
            thread_id: "thread".to_owned(),
            request: OrchestrationEffectRequestV2::ProviderTurnStart {
                run_id: id.to_owned(),
            },
            available_at: None,
        }
    }

    #[tokio::test]
    async fn retries_only_after_the_durable_deadline() -> Result<(), Box<dyn Error>> {
        let Storage {
            outbox, now, time, ..
        } = storage()?;
        let execute = Executor(
            |effect: OrchestrationEffectV2, will_retry: bool| -> BoxFuture<'static, _> {
                Box::pin(async move {
                    assert!(will_retry);
                    if effect.attempt_count == 1 {
                        Err(EffectExecutionError::Retry("provider busy".to_owned()))
                    } else {
                        Ok(())
                    }
                })
            },
        );
        let worker = EffectWorker::new(outbox.clone(), Arc::new(execute), "worker".to_owned(), now);
        outbox.enqueue(vec![pending("first")]).await?;
        assert!(worker.run_once(false, None).await?);
        let row = outbox
            .get("first".to_owned())
            .await?
            .ok_or("effect missing")?;
        assert_eq!(row.status, OrchestrationEffectStatusV2::Pending);
        assert_eq!(row.last_error.as_deref(), Some("provider busy"));
        assert!(!worker.run_once(false, None).await?);
        time.fetch_add(100, Ordering::Relaxed);
        assert_eq!(worker.drain(2).await?, 1);
        let row = outbox
            .get("first".to_owned())
            .await?
            .ok_or("effect missing")?;
        assert_eq!(row.status, OrchestrationEffectStatusV2::Succeeded);
        assert_eq!(row.attempt_count, 2);
        Ok(())
    }

    #[tokio::test]
    async fn cancelling_a_claim_releases_its_thread_lane() -> Result<(), Box<dyn Error>> {
        let Storage { outbox, now, .. } = storage()?;
        let started = Arc::new(Notify::new());
        let execute = Executor({
            let started = started.clone();
            move |effect: OrchestrationEffectV2, _| -> BoxFuture<'static, _> {
                let started = started.clone();
                Box::pin(async move {
                    if effect.id == "first" {
                        started.notify_one();
                        std::future::pending().await
                    } else {
                        Ok(())
                    }
                })
            }
        });
        let worker = EffectWorker::new(outbox.clone(), Arc::new(execute), "worker".to_owned(), now);
        outbox.enqueue(vec![pending("first")]).await?;
        let run = async {
            assert!(worker.run_once(false, None).await?);
            Ok::<_, EffectOutboxError>(())
        };
        let cancel = async {
            started.notified().await;
            outbox.enqueue(vec![pending("second")]).await?;
            assert!(!worker.run_once(false, None).await?);
            let cancelled = outbox
                .cancel_unsettled(
                    "thread".to_owned(),
                    vec!["provider-turn.start".to_owned()],
                    "stop".to_owned(),
                )
                .await?;
            assert!(cancelled.iter().any(|id| id == "first"));
            outbox.signal_cancellations(cancelled).await;
            Ok::<_, EffectOutboxError>(())
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::try_join!(run, cancel)
        })
        .await??;
        let row = outbox
            .get("first".to_owned())
            .await?
            .ok_or("effect missing")?;
        assert_eq!(row.status, OrchestrationEffectStatusV2::Cancelled);
        outbox.enqueue(vec![pending("third")]).await?;
        assert!(worker.run_once(false, None).await?);
        let row = outbox
            .get("third".to_owned())
            .await?
            .ok_or("effect missing")?;
        assert_eq!(row.status, OrchestrationEffectStatusV2::Succeeded);
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn retries_a_hung_delegated_tasks_stop() -> Result<(), Box<dyn Error>> {
        let Storage { outbox, now, .. } = storage()?;
        let execute =
            Executor(|_, _| -> BoxFuture<'static, _> { Box::pin(std::future::pending()) });
        let worker = EffectWorker::new(outbox.clone(), Arc::new(execute), "worker".to_owned(), now);
        outbox
            .enqueue(vec![PendingOrchestrationEffectV2 {
                request: OrchestrationEffectRequestV2::DelegatedTasksStop { reason: None },
                ..pending("stop")
            }])
            .await?;
        let started_at = tokio::time::Instant::now();
        assert!(
            tokio::time::timeout(
                DELEGATED_TASKS_STOP_TIMEOUT + Duration::from_secs(1),
                worker.run_once(false, None)
            )
            .await??
        );
        assert!(started_at.elapsed() >= DELEGATED_TASKS_STOP_TIMEOUT);
        let stop = outbox.get("stop".to_owned()).await?.ok_or("stop missing")?;
        assert_eq!(stop.status, OrchestrationEffectStatusV2::Pending);
        assert_eq!(stop.lease_owner, None);
        assert_eq!(stop.last_error.as_deref(), Some("Timed out after 30s."));
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn slow_effect_keeps_its_thread_lease_but_releases_the_daemon_slot()
    -> Result<(), Box<dyn Error>> {
        let Storage { outbox, now, .. } = storage()?;
        let (started, mut running) = tokio::sync::mpsc::unbounded_channel();
        let release_first = Arc::new(Notify::new());
        let same_thread_started = Arc::new(Notify::new());
        let other_thread_started = Arc::new(Notify::new());
        let execute = Executor({
            let release_first = release_first.clone();
            let same_thread_started = same_thread_started.clone();
            let other_thread_started = other_thread_started.clone();
            move |effect: OrchestrationEffectV2, _| -> BoxFuture<'static, _> {
                let started = started.clone();
                let release_first = release_first.clone();
                let same_thread_started = same_thread_started.clone();
                let other_thread_started = other_thread_started.clone();
                Box::pin(async move {
                    match effect.id.as_str() {
                        "first" => {
                            let _ = started.send(());
                            release_first.notified().await;
                        }
                        "same" => same_thread_started.notify_one(),
                        "other" => other_thread_started.notify_one(),
                        _ => {
                            let _ = started.send(());
                            std::future::pending().await
                        }
                    }
                    Ok(())
                })
            }
        });
        let worker = EffectWorker::new(outbox.clone(), Arc::new(execute), "worker".to_owned(), now);
        let (stop, shutdown) = watch::channel(false);
        let mut initial = vec![pending("first")];
        initial.extend((1..DAEMON_SLOTS).map(|index| {
            let id = format!("blocking-{index}");
            PendingOrchestrationEffectV2 {
                thread_id: id.clone(),
                ..pending(&id)
            }
        }));
        outbox.enqueue(initial).await?;
        let daemon = tokio::spawn(async move { worker.run_daemon(shutdown).await });
        for _ in 0..DAEMON_SLOTS {
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(1), running.recv()).await?,
                Some(())
            );
        }
        let other = PendingOrchestrationEffectV2 {
            thread_id: "another-thread".to_owned(),
            ..pending("other")
        };
        outbox.enqueue(vec![pending("same"), other]).await?;
        tokio::time::advance(SLOT_WAIT).await;
        tokio::time::timeout(Duration::from_secs(1), other_thread_started.notified()).await?;
        let first = outbox
            .get("first".to_owned())
            .await?
            .ok_or("first missing")?;
        let same = outbox.get("same".to_owned()).await?.ok_or("same missing")?;
        assert_eq!(first.status, OrchestrationEffectStatusV2::Running);
        assert_eq!(first.lease_owner.as_deref(), Some("worker"));
        assert_eq!(same.status, OrchestrationEffectStatusV2::Pending);

        release_first.notify_one();
        tokio::time::timeout(Duration::from_secs(31), same_thread_started.notified()).await?;
        stop.send(true)?;
        daemon.await?;
        let first = outbox
            .get("first".to_owned())
            .await?
            .ok_or("first missing")?;
        assert_eq!(first.status, OrchestrationEffectStatusV2::Succeeded);
        assert_eq!(first.attempt_count, 1);
        Ok(())
    }

    const PANIC: &str = "The effect executor panicked: executor broke";

    async fn row(outbox: &SqlEffectOutbox, id: &str) -> Result<OrchestrationEffectV2, String> {
        outbox
            .get(id.to_owned())
            .await
            .map_err(|error| error.to_string())?
            .ok_or_else(|| format!("{id} missing"))
    }

    fn continuation(id: &str) -> PendingOrchestrationEffectV2 {
        PendingOrchestrationEffectV2 {
            request: OrchestrationEffectRequestV2::ProviderRuntimeContinue {
                source_run_id: "run".to_owned(),
                process_loss_count: None,
                cause: None,
            },
            ..pending(id)
        }
    }

    #[tokio::test]
    async fn a_panic_is_retried_with_the_usual_delay() -> Result<(), Box<dyn Error>> {
        // The panic comes before the executor returns its future, then from that future.
        for before_future in [true, false] {
            let Storage {
                outbox, now, time, ..
            } = storage()?;
            let execute = Executor(
                move |effect: OrchestrationEffectV2, _| -> BoxFuture<'static, _> {
                    let panics = effect.attempt_count <= 2;
                    assert!(!(panics && before_future), "executor broke");
                    Box::pin(async move {
                        assert!(!panics, "executor broke");
                        Ok(())
                    })
                },
            );
            let worker =
                EffectWorker::new(outbox.clone(), Arc::new(execute), "worker".to_owned(), now);
            outbox.enqueue(vec![pending("first")]).await?;
            for (attempt, delay) in [(1, 100), (2, 200)] {
                assert!(worker.run_once(false, None).await?);
                let first = row(&outbox, "first").await?;
                assert_eq!(first.status, OrchestrationEffectStatusV2::Pending);
                assert_eq!(first.attempt_count, attempt);
                assert_eq!(first.lease_owner, None);
                assert_eq!(first.last_error.as_deref(), Some(PANIC));
                time.fetch_add(delay - 1, Ordering::Relaxed);
                assert!(!worker.run_once(false, None).await?);
                time.fetch_add(1, Ordering::Relaxed);
            }
            assert!(worker.run_once(false, None).await?);
            let first = row(&outbox, "first").await?;
            assert_eq!(first.status, OrchestrationEffectStatusV2::Succeeded);
        }
        Ok(())
    }

    #[tokio::test]
    async fn a_panic_on_the_last_attempt_fails_the_row_and_frees_its_thread()
    -> Result<(), Box<dyn Error>> {
        let Storage {
            outbox, now, time, ..
        } = storage()?;
        let execute = Executor(
            |effect: OrchestrationEffectV2, will_retry| -> BoxFuture<'static, _> {
                Box::pin(async move {
                    if effect.id == "next" {
                        return Ok(());
                    }
                    assert_eq!(will_retry, effect.attempt_count < MAX_ATTEMPTS);
                    std::panic::panic_any("executor broke".to_owned())
                })
            },
        );
        let worker = EffectWorker::new(outbox.clone(), Arc::new(execute), "worker".to_owned(), now);
        outbox.enqueue(vec![continuation("first")]).await?;
        for attempt in 1..=MAX_ATTEMPTS {
            assert!(worker.run_once(false, None).await?);
            let first = row(&outbox, "first").await?;
            assert_eq!(first.attempt_count, attempt);
            assert_eq!(first.last_error.as_deref(), Some(PANIC));
            assert_eq!(
                first.status,
                if attempt < MAX_ATTEMPTS {
                    OrchestrationEffectStatusV2::Pending
                } else {
                    OrchestrationEffectStatusV2::Failed
                }
            );
            time.fetch_add(30_000, Ordering::Relaxed);
        }
        outbox.enqueue(vec![pending("next")]).await?;
        assert!(worker.run_once(false, None).await?);
        let next = row(&outbox, "next").await?;
        assert_eq!(next.status, OrchestrationEffectStatusV2::Succeeded);
        Ok(())
    }

    #[tokio::test]
    async fn a_cancelled_effect_that_panics_stays_cancelled() -> Result<(), Box<dyn Error>> {
        let Storage { outbox, now, .. } = storage()?;
        let execute = Executor({
            let outbox = outbox.clone();
            move |_, _| -> BoxFuture<'static, _> {
                let outbox = outbox.clone();
                Box::pin(async move {
                    // Committed, but its signal has not reached the worker yet.
                    let cancelled = outbox
                        .cancel_unsettled(
                            "thread".to_owned(),
                            vec!["provider-turn.start".to_owned()],
                            "stop".to_owned(),
                        )
                        .await;
                    assert!(cancelled.is_err(), "executor broke");
                    Ok(())
                })
            }
        });
        let worker = EffectWorker::new(outbox.clone(), Arc::new(execute), "worker".to_owned(), now);
        outbox.enqueue(vec![pending("first")]).await?;
        assert!(worker.run_once(false, None).await?);
        let first = row(&outbox, "first").await?;
        assert_eq!(first.status, OrchestrationEffectStatusV2::Cancelled);
        assert_eq!(first.last_error.as_deref(), Some("stop"));
        Ok(())
    }

    // apps/server/src/orchestration-v2/EffectWorker.test.ts:342
    #[tokio::test]
    async fn requeues_a_claim_when_a_pre_execution_worker_check_fails() -> Result<(), Box<dyn Error>>
    {
        let Storage {
            client,
            outbox,
            now,
            ..
        } = storage()?;
        let execute = Executor(|_, _| -> BoxFuture<'static, _> {
            Box::pin(async { panic!("the effect must not run") })
        });
        client
            .run(|connection| {
                // The claim reads its row before this breaks it for the check after it.
                connection.execute_batch(
                    "CREATE TRIGGER break_claimed AFTER UPDATE ON orchestration_v2_effect_outbox
                     WHEN NEW.status = 'running' AND NEW.payload_json <> 'broken'
                     BEGIN
                       UPDATE orchestration_v2_effect_outbox SET payload_json = 'broken'
                       WHERE effect_id = NEW.effect_id;
                     END",
                )
            })
            .await?;
        let worker = EffectWorker::new(outbox.clone(), Arc::new(execute), "worker".to_owned(), now);
        outbox.enqueue(vec![pending("first")]).await?;
        let error = worker
            .run_once(false, None)
            .await
            .err()
            .ok_or("the failed check was not reported")?;
        assert_eq!(error.operation, "get");
        let (status, lease, last_error, waits): (String, Option<String>, String, bool) = client
            .run(|connection| {
                connection.query_row(
                    "SELECT status, lease_owner, last_error, available_at > updated_at
                     FROM orchestration_v2_effect_outbox",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )
            })
            .await?;
        assert_eq!((status.as_str(), lease, waits), ("pending", None, false));
        assert!(
            last_error.starts_with(
                "Worker failed before settling the claimed effect: \
                 Orchestration effect outbox get failed for first. "
            ),
            "{last_error}"
        );
        Ok(())
    }

    struct TempFolder(std::path::PathBuf);

    impl Drop for TempFolder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    // apps/server/src/orchestration-v2/EffectWorker.test.ts:413
    #[tokio::test(start_paused = true)]
    async fn keeps_requeueing_a_failed_claim_while_the_database_is_locked()
    -> Result<(), Box<dyn Error>> {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let folder = TempFolder(std::env::temp_dir().join(format!(
            "ortres-effect-worker-{}-{stamp}",
            std::process::id()
        )));
        std::fs::create_dir(&folder.0)?;
        let path = folder.0.join("outbox.sqlite");
        let connection = Connection::open(&path)?;
        connection.busy_timeout(Duration::ZERO)?;
        let Storage {
            client,
            outbox,
            now,
            ..
        } = storage_in(connection)?;
        let other = Arc::new(std::sync::Mutex::new(Connection::open(&path)?));
        let locked = Arc::new(Notify::new());
        let execute = Executor({
            let (other, locked) = (Arc::clone(&other), Arc::clone(&locked));
            move |_, _| -> BoxFuture<'static, _> {
                let began = other
                    .lock()
                    .map(|other| other.execute_batch("BEGIN IMMEDIATE"));
                assert!(matches!(began, Ok(Ok(()))));
                locked.notify_one();
                Box::pin(async {
                    Err(EffectExecutionError::Retry(
                        "simulated database is locked".to_owned(),
                    ))
                })
            }
        });
        let worker = EffectWorker::new(outbox.clone(), Arc::new(execute), "worker".to_owned(), now);
        outbox.enqueue(vec![continuation("first")]).await?;
        let release = async {
            locked.notified().await;
            tokio::time::sleep(Duration::from_millis(99)).await;
            let first = row(&outbox, "first").await?;
            assert_eq!(first.status, OrchestrationEffectStatusV2::Running);
            other
                .lock()
                .map_err(|error| error.to_string())?
                .execute_batch("COMMIT")
                .map_err(|error| error.to_string())
        };
        let (ran, released) = tokio::join!(worker.run_once(false, None), release);
        released?;
        assert!(ran?);
        let first = row(&outbox, "first").await?;
        assert_eq!(first.status, OrchestrationEffectStatusV2::Pending);
        assert_eq!(
            first.last_error.as_deref(),
            Some("simulated database is locked")
        );
        // Windows keeps an open database file from being removed.
        drop((worker, outbox, client, other));
        drop(folder);
        Ok(())
    }

    // apps/server/src/orchestration-v2/EffectWorker.test.ts:609
    #[tokio::test]
    async fn terminalizes_a_process_bound_claim_when_success_settlement_fails()
    -> Result<(), Box<dyn Error>> {
        for (effect, status, reason) in [
            (
                pending("first"),
                OrchestrationEffectStatusV2::Failed,
                "Worker failed to settle a process-bound effect after execution started: ",
            ),
            (
                continuation("first"),
                OrchestrationEffectStatusV2::Pending,
                "Worker failed before settling the claimed effect: ",
            ),
        ] {
            let Storage {
                client,
                outbox,
                now,
                ..
            } = storage()?;
            client
                .run(|connection| {
                    connection.execute_batch(
                        "CREATE TRIGGER refuse_success
                         BEFORE UPDATE ON orchestration_v2_effect_outbox
                         WHEN NEW.status = 'succeeded'
                         BEGIN
                           SELECT RAISE(ABORT, 'simulated success settlement failure');
                         END",
                    )
                })
                .await?;
            let runs = Arc::new(AtomicI64::new(0));
            let execute = Executor({
                let runs = Arc::clone(&runs);
                move |_, _| -> BoxFuture<'static, _> {
                    runs.fetch_add(1, Ordering::Relaxed);
                    Box::pin(async { Ok(()) })
                }
            });
            let worker =
                EffectWorker::new(outbox.clone(), Arc::new(execute), "worker".to_owned(), now);
            outbox.enqueue(vec![effect]).await?;
            assert!(worker.run_once(false, None).await.is_err());
            assert_eq!(runs.load(Ordering::Relaxed), 1);
            let first = row(&outbox, "first").await?;
            assert_eq!(first.status, status);
            let error = first.last_error.unwrap_or_default();
            assert!(error.starts_with(reason), "{error}");
            assert!(
                error.contains("simulated success settlement failure"),
                "{error}"
            );
        }
        Ok(())
    }
}

use std::sync::Arc;
use std::time::Duration;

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

const MAX_ATTEMPTS: i64 = 5;
const LIVENESS_POLL: Duration = Duration::from_secs(30);
const SLOT_WAIT: Duration = Duration::from_secs(30);
const DELEGATED_TASKS_STOP_TIMEOUT: Duration = Duration::from_secs(30);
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
                self.outbox
                    .retry(id, self.worker_id.clone(), error.to_string(), 0)
                    .await?;
                return Err(error);
            }
        };
        if armed.is_ready() || already_cancelled {
            self.outbox.clear_cancellation(id).await;
            return Ok(true);
        }

        let execution = async {
            let execute = self
                .executor
                .execute(effect.clone(), effect.attempt_count < MAX_ATTEMPTS);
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
        let settlement = match outcome {
            Ok(()) => Settlement::Succeeded,
            Err(failure) => {
                let (error, run_state_missing) = match failure {
                    EffectExecutionError::Retry(error) => (error, false),
                    EffectExecutionError::RunStateMissing(error) => (error, true),
                };
                if already_stopped(&effect.request, &error) {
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
                let reason = format!("Worker failed before settling the claimed effect: {error}");
                let recovery = match (&settlement, &effect.request) {
                    (Settlement::Succeeded, request) if process_bound(request) => {
                        Settlement::Failed(reason)
                    }
                    (Settlement::Failed(_), _) => Settlement::Failed(reason),
                    _ => Settlement::Retry(reason, 0),
                };
                if let Err(recovery_error) = self.settle(&id, &recovery).await {
                    tracing::error!(effect_id = id, %recovery_error, "Failed to settle the claimed effect");
                }
                return Err(error);
            }
        };
        if updated || self.was_cancelled(&id).await? {
            Ok(true)
        } else {
            Err(EffectOutboxError {
                operation: "settle".to_owned(),
                effect_id: Some(id),
                cause: Some(serde_json::json!(
                    "The worker no longer owns the effect lease."
                )),
            })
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
                        .is_some_and(|code| code & 0xff == 5) =>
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
                        Ok(Ok(Err(_)) | Err(_)) => Duration::from_secs(1),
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
        outbox: Arc<SqlEffectOutbox>,
        now: Clock,
        time: Arc<AtomicI64>,
    }

    fn storage() -> Result<Storage, Box<dyn Error>> {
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
        let connection = Connection::open_in_memory()?;
        connection.execute_batch(statement)?;
        let time = Arc::new(AtomicI64::new(1_777_593_600_000));
        let now: Clock = {
            let time = Arc::clone(&time);
            Arc::new(move || time.load(Ordering::Relaxed))
        };
        Ok(Storage {
            outbox: Arc::new(SqlEffectOutbox::new(
                SqlClient::new(connection),
                now.clone(),
            )),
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
        let Storage { outbox, now, time } = storage()?;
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
}

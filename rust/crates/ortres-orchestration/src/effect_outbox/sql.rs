#![allow(dead_code)]

//! `layer` in `apps/server/src/orchestration-v2/EffectOutbox.ts`: the outbox over
//! `orchestration_v2_effect_outbox`, and the in-memory signals its workers wait on.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};

use ortres_store::errors::sqlite_error_cause;
use ortres_store::payload_scalars::{format_iso_millis, iso_millis};
use rusqlite::{Connection, OptionalExtension, Row, params, params_from_iter};
use serde_json::{Value, json};
use tokio::sync::{Semaphore, watch};

use super::row_to_effect::{decode_rows, row_to_effect};
use super::{
    EffectOutboxError, EffectOutboxV2Shape, EffectRow, OrchestrationEffectStatusV2,
    OrchestrationEffectV2, PROCESS_BOUND_EFFECT_TYPES, PRUNE_BATCH_SIZE,
    PendingOrchestrationEffectV2, REPLAY_SAFE_EFFECT_TYPES_AFTER_PROCESS_LOSS,
    SETTLED_EFFECT_RETENTION, encode_request,
};
use crate::sql_client::{Clock, SqlClient};

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
type Outbox<T> = Result<T, EffectOutboxError>;

/// The capacity of the `available` queue, which drops what does not fit.
const MAX_AVAILABLE: usize = 64;

const EFFECT_COLUMNS: &str = "effect_id, command_id, thread_id, effect_type, payload_json, status,
  attempt_count, available_at, lease_owner, created_at, updated_at, completed_at, last_error";

fn read_effect_row(row: &Row<'_>) -> rusqlite::Result<EffectRow> {
    Ok(EffectRow {
        effect_id: row.get(0)?,
        command_id: row.get(1)?,
        thread_id: row.get(2)?,
        effect_type: row.get(3)?,
        payload_json: row.get(4)?,
        status: row.get(5)?,
        attempt_count: row.get(6)?,
        available_at: row.get(7)?,
        lease_owner: row.get(8)?,
        created_at: row.get(9)?,
        updated_at: row.get(10)?,
        completed_at: row.get(11)?,
        last_error: row.get(12)?,
    })
}

fn outbox_error(operation: &str, effect_id: Option<&str>, cause: Value) -> EffectOutboxError {
    EffectOutboxError {
        operation: operation.to_owned(),
        effect_id: effect_id.map(str::to_owned),
        cause: Some(cause),
    }
}

fn sql_error(operation: &'static str) -> impl Fn(rusqlite::Error) -> EffectOutboxError {
    move |error| outbox_error(operation, None, sqlite_error_cause(&error))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// `Deferred<void>`.
#[derive(Clone)]
struct Signal(Arc<watch::Sender<bool>>);

impl Signal {
    fn new() -> Self {
        Self(Arc::new(watch::Sender::new(false)))
    }

    fn succeed(&self) {
        self.0.send_replace(true);
    }

    async fn wait(self) {
        // `self` holds the sender, so the wait cannot fail.
        let _ = self.0.subscribe().wait_for(|done| *done).await;
    }
}

type Signals = Mutex<HashMap<String, Signal>>;

fn signal(signals: &Signals, effect_id: &str) -> Signal {
    lock(signals)
        .entry(effect_id.to_owned())
        .or_insert_with(Signal::new)
        .clone()
}

/// `?` marks from `first` for `sql.in`.
fn marks(first: usize, count: usize) -> String {
    (first..first + count)
        .map(|index| format!("?{index}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn effect_ids(
    connection: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> rusqlite::Result<Vec<String>> {
    connection
        .prepare_cached(sql)?
        .query_map(params, |row| row.get(0))?
        .collect()
}

/// `claimableCandidatePredicate`. Retry backoff must block later effects so turns cannot race a
/// pending rollback. `available_before` is the SQL of the time bound.
fn claimable_candidate_predicate(
    available_before: Option<&str>,
    exclude_restart_continuations: bool,
    max_running_title_generations: Option<u32>,
) -> String {
    let available = match available_before {
        None => "1 = 1".to_owned(),
        Some(before) => format!("candidate.available_at <= {before}"),
    };
    let blocking = if exclude_restart_continuations {
        "active.effect_type != 'provider-runtime.continue'"
    } else {
        "1 = 1"
    };
    let titles = match max_running_title_generations {
        None => "1 = 1".to_owned(),
        Some(max) => format!(
            "(
               candidate.effect_type != 'thread-title.generate'
               OR (
                 SELECT COUNT(*)
                 FROM orchestration_v2_effect_outbox AS running_title
                 WHERE running_title.status = 'running'
                   AND running_title.effect_type = 'thread-title.generate'
               ) < {max}
             )"
        ),
    };
    format!(
        "{available}
         AND candidate.status = 'pending'
         AND NOT EXISTS (
           SELECT 1
           FROM orchestration_v2_effect_outbox AS active
           WHERE active.thread_id = candidate.thread_id
             AND (
               active.status = 'running'
               OR (
                 active.status = 'pending'
                 AND active.rowid < candidate.rowid
                 AND {blocking}
               )
             )
             AND (
               (
                 candidate.effect_type = 'thread-title.generate'
                 AND active.effect_type = 'thread-title.generate'
               )
               OR
               (
                 candidate.effect_type != 'thread-title.generate'
                 AND active.effect_type != 'thread-title.generate'
               )
             )
         )
         AND {titles}"
    )
}

/// How a worker leaves the effect it runs.
struct Settlement<'a> {
    operation: &'static str,
    status: &'static str,
    effect_id: String,
    worker_id: String,
    last_error: Option<&'a str>,
}

pub struct SqlEffectOutbox {
    client: SqlClient,
    now: Clock,
    available: Semaphore,
    cancellation_signals: Signals,
    settled_signals: Signals,
}

impl SqlEffectOutbox {
    pub fn new(client: SqlClient, now: Clock) -> Self {
        Self {
            client,
            now,
            available: Semaphore::new(0),
            cancellation_signals: Signals::default(),
            settled_signals: Signals::default(),
        }
    }

    fn now_iso(&self) -> String {
        format_iso_millis((self.now)())
    }

    fn signal_settled(&self, effect_ids: &[String]) {
        for effect_id in effect_ids {
            let signal = lock(&self.settled_signals).remove(effect_id);
            if let Some(signal) = signal {
                signal.succeed();
            }
        }
    }

    fn offer_available(&self, count: usize) {
        let room = MAX_AVAILABLE.saturating_sub(self.available.available_permits());
        self.available.add_permits(count.min(room));
    }

    async fn effects(
        &self,
        operation: &'static str,
        condition: &'static str,
        ids: Vec<String>,
    ) -> Outbox<Vec<OrchestrationEffectV2>> {
        let rows = self
            .client
            .run(|connection| {
                connection
                    .prepare_cached(&format!(
                        "SELECT {EFFECT_COLUMNS}
                         FROM orchestration_v2_effect_outbox
                         WHERE {condition}"
                    ))?
                    .query_map(params_from_iter(ids), read_effect_row)?
                    .collect::<rusqlite::Result<Vec<_>>>()
            })
            .await
            .map_err(sql_error(operation))?;
        decode_rows(operation, &rows)
    }

    async fn read(&self, effect_id: String) -> Outbox<Option<OrchestrationEffectV2>> {
        let id = effect_id.clone();
        self.effects("get", "effect_id = ?1 LIMIT 1", vec![id])
            .await
            .map(|effects| effects.into_iter().next())
            .map_err(|error| EffectOutboxError {
                effect_id: Some(effect_id),
                ..error
            })
    }

    /// Ends an effect this worker still leases. False when it no longer does.
    async fn settle(&self, settlement: Settlement<'_>) -> Outbox<bool> {
        let Settlement {
            operation,
            status,
            effect_id,
            worker_id,
            last_error,
        } = settlement;
        let now = self.now_iso();
        let settled = self
            .client
            .run(|connection| {
                effect_ids(
                    connection,
                    "UPDATE orchestration_v2_effect_outbox
                     SET
                       status = ?1,
                       lease_owner = NULL,
                       completed_at = ?2,
                       updated_at = ?2,
                       last_error = ?3
                     WHERE effect_id = ?4
                       AND status = 'running'
                       AND lease_owner = ?5
                     RETURNING effect_id",
                    params![status, now, last_error, effect_id, worker_id],
                )
            })
            .await
            .map_err(|error| {
                outbox_error(operation, Some(&effect_id), sqlite_error_cause(&error))
            })?;
        if settled.len() != 1 {
            return Ok(false);
        }
        lock(&self.cancellation_signals).remove(&effect_id);
        self.signal_settled(&settled);
        self.offer_available(1);
        Ok(true)
    }

    async fn enqueue_effects(&self, effects: Vec<PendingOrchestrationEffectV2>) -> Outbox<()> {
        let invalid = |message: String| outbox_error("enqueue", None, Value::String(message));
        let now = self.now_iso();
        let rows = effects
            .iter()
            .map(|effect| {
                let payload =
                    encode_request(&effect.request).map_err(|error| invalid(error.to_string()))?;
                let effect_type = json!(effect.request)["type"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                let available_at = match &effect.available_at {
                    None => now.clone(),
                    Some(at) => iso_millis(at)
                        .map(format_iso_millis)
                        .ok_or_else(|| invalid(format!("Invalid availableAt timestamp: {at}")))?,
                };
                Ok((effect, effect_type, payload, available_at))
            })
            .collect::<Outbox<Vec<_>>>()?;
        self.client
            .run(|connection| {
                let mut insert = connection.prepare_cached(
                    "INSERT INTO orchestration_v2_effect_outbox (
                       effect_id,
                       command_id,
                       thread_id,
                       effect_type,
                       payload_json,
                       status,
                       attempt_count,
                       available_at,
                       created_at,
                       updated_at
                     )
                     VALUES (?1, ?2, ?3, ?4, ?5, 'pending', 0, ?6, ?7, ?7)
                     ON CONFLICT(effect_id) DO NOTHING",
                )?;
                for (effect, effect_type, payload, available_at) in rows {
                    insert.execute(params![
                        effect.id,
                        effect.command_id,
                        effect.thread_id,
                        effect_type,
                        payload,
                        available_at,
                        now,
                    ])?;
                }
                Ok(())
            })
            .await
            .map_err(sql_error("enqueue"))
    }

    async fn cancel_unsettled_effects(
        &self,
        thread_id: String,
        effect_types: Vec<String>,
        reason: String,
    ) -> Outbox<Vec<String>> {
        if effect_types.is_empty() {
            return Ok(Vec::new());
        }
        let sql = format!(
            "UPDATE orchestration_v2_effect_outbox
             SET
               status = 'cancelled',
               lease_owner = NULL,
               completed_at = ?1,
               updated_at = ?1,
               last_error = ?2
             WHERE thread_id = ?3
               AND status IN ('pending', 'running')
               AND effect_type IN ({})
             RETURNING effect_id",
            marks(4, effect_types.len())
        );
        let bindings: Vec<_> = [self.now_iso(), reason, thread_id]
            .into_iter()
            .chain(effect_types)
            .collect();
        self.client
            .run(|connection| effect_ids(connection, &sql, params_from_iter(bindings)))
            .await
            .map_err(sql_error("cancel-unsettled"))
    }

    /// Returns how many effects were requeued and cancelled.
    async fn reconcile(&self) -> Outbox<(u64, u64)> {
        let now = self.now_iso();
        let with_now = |effect_types: &'static [&'static str]| {
            params_from_iter(
                std::iter::once(now.clone()).chain(effect_types.iter().map(ToString::to_string)),
            )
        };
        let cancel = format!(
            "UPDATE orchestration_v2_effect_outbox
             SET
               status = 'cancelled',
               lease_owner = NULL,
               completed_at = ?1,
               updated_at = ?1,
               last_error = 'Cancelled because the server process ended before the effect completed.'
             WHERE status IN ('pending', 'running')
               AND effect_type IN ({})
             RETURNING effect_id",
            marks(2, PROCESS_BOUND_EFFECT_TYPES.len())
        );
        let requeue = format!(
            "UPDATE orchestration_v2_effect_outbox
             SET
               status = 'pending',
               lease_owner = NULL,
               available_at = ?1,
               updated_at = ?1,
               last_error = 'Requeued after the previous server process ended.'
             WHERE status = 'running'
               AND effect_type IN ({})
             RETURNING effect_id",
            marks(2, REPLAY_SAFE_EFFECT_TYPES_AFTER_PROCESS_LOSS.len())
        );
        let (cancelled, requeued) = self
            .client
            .run(|connection| {
                let cancelled =
                    effect_ids(connection, &cancel, with_now(&PROCESS_BOUND_EFFECT_TYPES))?;
                let requeued = effect_ids(
                    connection,
                    &requeue,
                    with_now(&REPLAY_SAFE_EFFECT_TYPES_AFTER_PROCESS_LOSS),
                )?;
                Ok((cancelled.len(), requeued.len()))
            })
            .await
            .map_err(sql_error("reconcile-process-loss"))?;
        self.offer_available(requeued);
        Ok((requeued as u64, cancelled as u64))
    }

    async fn claim(
        &self,
        worker_id: String,
        exclude_restart_continuations: bool,
        max_running_title_generations: Option<u32>,
    ) -> Outbox<Option<OrchestrationEffectV2>> {
        let now = self.now_iso();
        let claimable = claimable_candidate_predicate(
            Some("?2"),
            exclude_restart_continuations,
            max_running_title_generations,
        );
        let candidate = if exclude_restart_continuations {
            "candidate.effect_type != 'provider-runtime.continue'"
        } else {
            "1 = 1"
        };
        let sql = format!(
            "UPDATE orchestration_v2_effect_outbox
             SET
               status = 'running',
               attempt_count = attempt_count + 1,
               lease_owner = ?1,
               updated_at = ?2,
               last_error = NULL
             WHERE effect_id = (
               SELECT candidate.effect_id
               FROM orchestration_v2_effect_outbox AS candidate
               WHERE {claimable}
                 AND {candidate}
               ORDER BY
                 candidate.available_at ASC,
                 candidate.created_at ASC,
                 candidate.effect_id ASC
               LIMIT 1
             )
             RETURNING {EFFECT_COLUMNS}"
        );
        loop {
            let row = self
                .client
                .run(|connection| {
                    connection
                        .prepare_cached(&sql)?
                        .query_row([&worker_id, &now], read_effect_row)
                        .optional()
                })
                .await
                .map_err(sql_error("claim"))?;
            let Some(row) = row else {
                return Ok(None);
            };
            let failure = match row_to_effect(&row) {
                Ok(effect) => {
                    lock(&self.cancellation_signals).insert(row.effect_id, Signal::new());
                    return Ok(Some(effect));
                }
                Err(failure) => failure,
            };
            // Left running, an unreadable row would block every later effect on its thread.
            tracing::warn!(
                effect_id = row.effect_id,
                effect_type = row.effect_type,
                cause = %failure,
                "Failing an orchestration effect this build cannot decode"
            );
            let error = format!(
                "This server build cannot decode the {} effect.",
                row.effect_type
            );
            self.settle(Settlement {
                operation: "fail",
                status: "failed",
                effect_id: row.effect_id,
                worker_id: worker_id.clone(),
                last_error: Some(&error),
            })
            .await?;
        }
    }

    async fn next_claimable(
        &self,
        max_running_title_generations: Option<u32>,
    ) -> Outbox<Option<String>> {
        let claimable = claimable_candidate_predicate(None, false, max_running_title_generations);
        let available_at: Option<String> = self
            .client
            .run(|connection| {
                connection
                    .prepare_cached(&format!(
                        "SELECT MIN(candidate.available_at) AS available_at
                         FROM orchestration_v2_effect_outbox AS candidate
                         WHERE {claimable}"
                    ))?
                    .query_row([], |row| row.get(0))
            })
            .await
            .map_err(sql_error("next-claimable"))?;
        available_at
            .map(|at| {
                iso_millis(&at).map(format_iso_millis).ok_or_else(|| {
                    let message = format!("Invalid available_at timestamp: {at}");
                    outbox_error("next-claimable", None, Value::String(message))
                })
            })
            .transpose()
    }

    async fn retry_effect(
        &self,
        effect_id: String,
        worker_id: String,
        error: String,
        delay_ms: i64,
    ) -> Outbox<bool> {
        let now = (self.now)();
        let available_at = format_iso_millis(now.saturating_add(delay_ms.max(0)));
        let retried = self
            .client
            .run(|connection| {
                effect_ids(
                    connection,
                    "UPDATE orchestration_v2_effect_outbox
                     SET
                       status = 'pending',
                       available_at = ?1,
                       lease_owner = NULL,
                       updated_at = ?2,
                       last_error = ?3
                     WHERE effect_id = ?4
                       AND status = 'running'
                       AND lease_owner = ?5
                     RETURNING effect_id",
                    params![
                        available_at,
                        format_iso_millis(now),
                        error,
                        effect_id,
                        worker_id
                    ],
                )
            })
            .await
            .map_err(|error| outbox_error("retry", Some(&effect_id), sqlite_error_cause(&error)))?;
        if retried.len() != 1 {
            return Ok(false);
        }
        lock(&self.cancellation_signals).remove(&effect_id);
        self.offer_available(1);
        Ok(true)
    }

    async fn prune(&self) -> Outbox<u64> {
        let retention = i64::try_from(SETTLED_EFFECT_RETENTION.whole_milliseconds());
        let cutoff = format_iso_millis((self.now)() - retention.unwrap_or(i64::MAX));
        let mut pruned = 0;
        loop {
            // Live continuations retain their preceding intent's cumulative crash budget.
            // Separate batch statements release the write lock between batches.
            let deleted = self
                .client
                .run(|connection| {
                    effect_ids(
                        connection,
                        "DELETE FROM orchestration_v2_effect_outbox
                         WHERE rowid IN (
                           SELECT rowid
                           FROM orchestration_v2_effect_outbox
                           WHERE status IN ('succeeded', 'cancelled')
                             AND completed_at < ?1
                             AND NOT (
                               effect_type = 'provider-runtime.continue'
                               AND EXISTS (
                                 SELECT 1 FROM orchestration_v2_projection_runs AS recovery_run
                                 WHERE recovery_run.thread_id =
                                     orchestration_v2_effect_outbox.thread_id
                                   AND recovery_run.status IN (
                                     'queued', 'preparing', 'starting', 'running', 'waiting'
                                   )
                                   AND json_extract(
                                     recovery_run.payload_json,
                                     '$.restartContinuationOfRunId'
                                   ) = json_extract(
                                     orchestration_v2_effect_outbox.payload_json,
                                     '$.sourceRunId'
                                   )
                               )
                             )
                           LIMIT ?2
                         )
                         RETURNING effect_id",
                        params![cutoff, PRUNE_BATCH_SIZE],
                    )
                })
                .await
                .map_err(sql_error("prune-settled"))?
                .len();
            pruned += deleted as u64;
            if (deleted as i64) < PRUNE_BATCH_SIZE {
                return Ok(pruned);
            }
            tokio::task::yield_now().await;
        }
    }
}

impl EffectOutboxV2Shape for SqlEffectOutbox {
    fn await_available(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {
            if let Ok(permit) = self.available.acquire().await {
                permit.forget();
            }
        })
    }

    fn notify_available(&self, count: Option<u64>) -> BoxFuture<'_, ()> {
        let count = usize::try_from(count.unwrap_or(1)).unwrap_or(MAX_AVAILABLE);
        Box::pin(async move { self.offer_available(count) })
    }

    fn enqueue(&self, effects: Vec<PendingOrchestrationEffectV2>) -> BoxFuture<'_, Outbox<()>> {
        Box::pin(self.enqueue_effects(effects))
    }

    fn get(&self, effect_id: String) -> BoxFuture<'_, Outbox<Option<OrchestrationEffectV2>>> {
        Box::pin(self.read(effect_id))
    }

    fn list_by_command_id(
        &self,
        command_id: String,
    ) -> BoxFuture<'_, Outbox<Vec<OrchestrationEffectV2>>> {
        Box::pin(self.effects(
            "list",
            "command_id = ?1 ORDER BY created_at ASC, effect_id ASC",
            vec![command_id],
        ))
    }

    fn first_steer(
        &self,
        thread_id: String,
        message_id: String,
    ) -> BoxFuture<'_, Outbox<Option<OrchestrationEffectV2>>> {
        Box::pin(async {
            let effects = self
                .effects(
                    "first-steer",
                    "thread_id = ?1
                     AND effect_type = 'provider-turn.steer'
                     AND json_extract(payload_json, '$.messageId') = ?2
                     ORDER BY rowid ASC
                     LIMIT 1",
                    vec![thread_id, message_id],
                )
                .await?;
            Ok(effects.into_iter().next())
        })
    }

    fn cancel_unsettled(
        &self,
        thread_id: String,
        effect_types: Vec<String>,
        reason: String,
    ) -> BoxFuture<'_, Outbox<Vec<String>>> {
        Box::pin(self.cancel_unsettled_effects(thread_id, effect_types, reason))
    }

    fn signal_cancellations(&self, effect_ids: Vec<String>) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            for effect_id in &effect_ids {
                if let Some(signal) = lock(&self.cancellation_signals).get(effect_id) {
                    signal.succeed();
                }
            }
            self.signal_settled(&effect_ids);
            self.offer_available(effect_ids.len());
        })
    }

    fn await_cancellation(&self, effect_id: String) -> BoxFuture<'_, ()> {
        Box::pin(async move { signal(&self.cancellation_signals, &effect_id).wait().await })
    }

    fn clear_cancellation(&self, effect_id: String) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            lock(&self.cancellation_signals).remove(&effect_id);
        })
    }

    fn await_settled(&self, effect_id: String) -> BoxFuture<'_, Outbox<()>> {
        Box::pin(async move {
            // Registered before the read, so a settle right after it still resolves.
            let settled = signal(&self.settled_signals, &effect_id);
            let effect = self.read(effect_id.clone()).await?;
            let unsettled = effect.is_some_and(|effect| {
                matches!(
                    effect.status,
                    OrchestrationEffectStatusV2::Pending | OrchestrationEffectStatusV2::Running
                )
            });
            if unsettled {
                settled.wait().await;
            } else {
                self.signal_settled(&[effect_id]);
            }
            Ok(())
        })
    }

    fn reconcile_after_process_loss(&self) -> BoxFuture<'_, Outbox<(u64, u64)>> {
        Box::pin(self.reconcile())
    }

    fn claim_next(
        &self,
        worker_id: String,
        exclude_restart_continuations: Option<bool>,
        max_running_title_generations: Option<u32>,
    ) -> BoxFuture<'_, Outbox<Option<OrchestrationEffectV2>>> {
        Box::pin(self.claim(
            worker_id,
            exclude_restart_continuations.unwrap_or(false),
            max_running_title_generations,
        ))
    }

    fn next_claimable_at(
        &self,
        max_running_title_generations: Option<u32>,
    ) -> BoxFuture<'_, Outbox<Option<String>>> {
        Box::pin(self.next_claimable(max_running_title_generations))
    }

    fn succeed(&self, effect_id: String, worker_id: String) -> BoxFuture<'_, Outbox<bool>> {
        Box::pin(self.settle(Settlement {
            operation: "succeed",
            status: "succeeded",
            effect_id,
            worker_id,
            last_error: None,
        }))
    }

    fn retry(
        &self,
        effect_id: String,
        worker_id: String,
        error: String,
        delay_ms: i64,
    ) -> BoxFuture<'_, Outbox<bool>> {
        Box::pin(self.retry_effect(effect_id, worker_id, error, delay_ms))
    }

    fn fail(
        &self,
        effect_id: String,
        worker_id: String,
        error: String,
    ) -> BoxFuture<'_, Outbox<bool>> {
        Box::pin(async move {
            self.settle(Settlement {
                operation: "fail",
                status: "failed",
                effect_id,
                worker_id,
                last_error: Some(&error),
            })
            .await
        })
    }

    fn prune_settled(&self) -> BoxFuture<'_, Outbox<u64>> {
        Box::pin(self.prune())
    }
}

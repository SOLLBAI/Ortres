//! Webhook triggers: admission, the coalescing tick and the delivery's run.
//!
//! The URL token and the signing secret never reach a log, an error or `Debug` output.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::FutureExt;
use ortres_shared::date_parse::date_parse;
use ortres_shared::due_hint::DueHint;
use ortres_shared::js_text::js_trim;
use rusqlite::{OptionalExtension, params};
use serde_json::Value;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use super::deliveries::{Delivery, PROMPT_TOO_LONG, dedupe_error, logged_prompt, replace_request};
use super::run::{RunError, Trigger, WebhookRun, panic_message};
use super::{Inner, ScheduledTask, ScheduledTaskError, format_iso, lock, store};
use crate::scheduled_tasks::schedule::{ScheduledTaskSchedule, WebhookSignature};
use crate::scheduled_tasks::webhook_dedupe::{
    accept_immediate_webhook_dedupe, accept_webhook_dedupe, decode_pending_request,
    release_webhook_replay,
};
use crate::scheduled_tasks::webhook_verification::{
    constant_time_equals, verify_webhook_signature,
};
use crate::settings_plain::utf16_len;
use crate::webhook_filter::{describe_failed_webhook_filter, find_failed_webhook_filter};
use crate::webhook_template::{WebhookRequest, render_webhook_prompt};

const PROVIDER_SEND_TURN_MAX_INPUT_CHARS: usize = 120_000;
const WEBHOOK_DEDUPE_LOG_PER_MINUTE: usize = 10;
const WEBHOOK_FILTERED_LOG_PER_MINUTE: usize = 10;
const WEBHOOK_MAX_QUEUED_PER_TASK: i64 = 20;
/// The relay's limit per task and minute, enforced here too: tunnel hostnames are public.
const WEBHOOK_RATE_LIMIT_PER_MINUTE: usize = 60;
const RELAY_CLAIM_HOURS: i64 = 48;

/// `WebhookTriggerRequest`.
#[derive(Clone)]
pub struct WebhookTriggerRequest {
    pub request: WebhookRequest,
    pub hook_id: String,
    pub token: String,
    pub body: Vec<u8>,
    pub relay_delivery_id: Option<String>,
    pub received_at: Option<String>,
}

impl fmt::Debug for WebhookTriggerRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebhookTriggerRequest")
            .field("method", &self.request.method)
            .field("hook_id", &self.hook_id)
            .field("body_bytes", &self.body.len())
            .field("relay_delivery_id", &self.relay_delivery_id)
            .finish_non_exhaustive()
    }
}

/// `WebhookTriggerResult`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebhookTriggerResult {
    /// `accepted`, `duplicate`, `coalesced`, `prompt_too_long` or `filtered`.
    Accepted {
        delivery_id: String,
        outcome: &'static str,
    },
    /// The threads do not run yet. Nothing was looked up or recorded.
    NotReady,
    NotFound,
    RejectedSignature,
    Disabled,
    BlockedByPolicy,
    /// `rate_limited` or `queue_full`.
    RateLimited {
        outcome: &'static str,
    },
    Expired,
}

/// One accepted time in a sliding window, told apart from another of the same millisecond.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Slot {
    at: i64,
    serial: u64,
}

#[derive(Default)]
struct RateWindow {
    accepted: Vec<Slot>,
    rejected_logged: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RateSlot {
    Allowed(Slot),
    FirstRejected,
    Rejected,
}

#[derive(Default)]
struct RateWindows(HashMap<String, RateWindow>);

impl RateWindows {
    /// `takeRateSlot`: a sliding minute of deliveries that can start work.
    fn take(&mut self, id: &str, now: i64, serial: u64) -> RateSlot {
        let window = self.0.entry(id.to_owned()).or_default();
        window.accepted.retain(|slot| now - slot.at < 60_000);
        if window.accepted.len() >= WEBHOOK_RATE_LIMIT_PER_MINUTE {
            let first = !window.rejected_logged;
            window.rejected_logged = true;
            return if first {
                RateSlot::FirstRejected
            } else {
                RateSlot::Rejected
            };
        }
        let slot = Slot { at: now, serial };
        window.accepted.push(slot);
        window.rejected_logged = false;
        RateSlot::Allowed(slot)
    }

    fn give_back(&mut self, id: &str, slot: Slot) {
        if let Some(window) = self.0.get_mut(id) {
            window.accepted.retain(|kept| *kept != slot);
        }
    }

    fn recent(&self, id: &str, now: i64) -> usize {
        self.0.get(id).map_or(0, |window| {
            window
                .accepted
                .iter()
                .filter(|slot| now - slot.at < 60_000)
                .count()
        })
    }
}

/// The times a task wrote to the log in the last minute.
#[derive(Default)]
struct LogWindows(HashMap<String, Vec<i64>>);

impl LogWindows {
    fn take(&mut self, id: &str, now: i64, limit: usize) -> bool {
        let recent = self.0.entry(id.to_owned()).or_default();
        recent.retain(|at| now - at < 60_000);
        let free = recent.len() < limit;
        if free {
            recent.push(now);
        }
        free
    }
}

/// What the webhooks of this server keep in memory.
pub(super) struct Memory {
    serial: u64,
    rate: RateWindows,
    rejected_rate: RateWindows,
    dedupe_log: LogWindows,
    filtered_log: LogWindows,
    /// One run of a task at a time, in the order they were accepted.
    permits: HashMap<String, Arc<Semaphore>>,
    /// Keyed by task id and creation time, so that late deliveries cannot decrement a recreated
    /// task's count.
    queued: HashMap<String, i64>,
    pending_in_flight: HashSet<String>,
    pending: DueHint,
}

impl Default for Memory {
    fn default() -> Self {
        Self {
            serial: 0,
            rate: RateWindows::default(),
            rejected_rate: RateWindows::default(),
            dedupe_log: LogWindows::default(),
            filtered_log: LogWindows::default(),
            permits: HashMap::new(),
            queued: HashMap::new(),
            pending_in_flight: HashSet::new(),
            pending: ortres_shared::due_hint::make(),
        }
    }
}

impl Memory {
    /// `forgetWebhookTask`.
    pub(super) fn forget(&mut self, id: &str) {
        self.rate.0.remove(id);
        self.rejected_rate.0.remove(id);
        self.dedupe_log.0.remove(id);
        self.filtered_log.0.remove(id);
        self.permits.remove(id);
    }

    fn take_rate_slot(&mut self, id: &str, now: i64) -> RateSlot {
        self.serial += 1;
        self.rate.take(id, now, self.serial)
    }

    fn take_rejected_slot(&mut self, id: &str, now: i64) -> RateSlot {
        self.serial += 1;
        self.rejected_rate.take(id, now, self.serial)
    }

    fn permit(&mut self, id: &str) -> Arc<Semaphore> {
        Arc::clone(
            self.permits
                .entry(id.to_owned())
                .or_insert_with(|| Arc::new(Semaphore::new(1))),
        )
    }

    /// `takeRateSlot` for a run, as the refusal the admission carries out of its transaction.
    fn reserve_run(&mut self, id: &str, now: i64) -> Result<(), String> {
        match self.take_rate_slot(id, now) {
            RateSlot::Allowed(_) => Ok(()),
            RateSlot::FirstRejected => Err(FIRST_REJECTED.to_owned()),
            RateSlot::Rejected => Err(REJECTED.to_owned()),
        }
    }
}

const FIRST_REJECTED: &str = "first_rejected";
const REJECTED: &str = "rejected";
const QUEUE_FULL: &str = "queue_full";

/// How an admission's transaction ends that takes back what it wrote.
enum Refusal {
    /// One of the three refusals above, or why the dedupe state could not be written.
    Dedupe(String),
    Error(ScheduledTaskError),
}

impl From<rusqlite::Error> for Refusal {
    fn from(error: rusqlite::Error) -> Self {
        Self::Error(dedupe_error(error))
    }
}

impl From<ScheduledTaskError> for Refusal {
    fn from(error: ScheduledTaskError) -> Self {
        Self::Error(error)
    }
}

enum Admission {
    Outcome(&'static str),
    Limited { outcome: &'static str, log: bool },
}

fn admitted(result: Result<&'static str, Refusal>) -> Result<Admission, ScheduledTaskError> {
    match result {
        Ok(outcome) => Ok(Admission::Outcome(outcome)),
        Err(Refusal::Dedupe(refusal)) => match refusal.as_str() {
            QUEUE_FULL => Ok(Admission::Limited {
                outcome: QUEUE_FULL,
                log: false,
            }),
            FIRST_REJECTED | REJECTED => Ok(Admission::Limited {
                outcome: "rate_limited",
                log: refusal == FIRST_REJECTED,
            }),
            _ => Err(dedupe_error(refusal)),
        },
        Err(Refusal::Error(error)) => Err(error),
    }
}

/// A delivery's place in the task's queue, given back when its run ends or is dropped.
struct QueueSlot {
    inner: Arc<Inner>,
    key: String,
    held: AtomicBool,
}

impl QueueSlot {
    fn hold(&self) {
        *lock(&self.inner.memory)
            .queued
            .entry(self.key.clone())
            .or_default() += 1;
        self.held.store(true, Ordering::SeqCst);
    }
}

impl Drop for QueueSlot {
    fn drop(&mut self) {
        if !self.held.load(Ordering::SeqCst) {
            return;
        }
        let mut memory = lock(&self.inner.memory);
        if let Some(count) = memory.queued.get_mut(&self.key) {
            *count -= 1;
            if *count <= 0 {
                memory.queued.remove(&self.key);
            }
        }
    }
}

/// `pendingInFlight`: the task's one worker.
struct Worker {
    inner: Arc<Inner>,
    task_id: String,
}

impl Drop for Worker {
    fn drop(&mut self) {
        lock(&self.inner.memory)
            .pending_in_flight
            .remove(&self.task_id);
    }
}

/// Lines up for `semaphore` now, so that runs keep the order they were accepted in whichever of
/// the spawned futures is polled first.
fn line_up(semaphore: Arc<Semaphore>) -> impl Future<Output = Option<OwnedSemaphorePermit>> + Send {
    let mut waiting = Box::pin(semaphore.acquire_owned());
    let ready = (&mut waiting).now_or_never();
    async move {
        match ready {
            Some(permit) => permit.ok(),
            None => waiting.await.ok(),
        }
    }
}

/// Marks the pending poll stale however the trigger ends: an accepted delivery may have opened a
/// window.
struct PendingStale(Arc<Inner>);

impl Drop for PendingStale {
    fn drop(&mut self) {
        lock(&self.0.memory).pending.invalidate();
    }
}

/// One verified delivery on its way in.
struct Arrival {
    request: WebhookTriggerRequest,
    task: ScheduledTask,
    secret: Option<String>,
    delivery_id: String,
    now: i64,
    received_at: i64,
}

/// The relay claim of one delivery.
struct Claim {
    acquired: bool,
}

impl Inner {
    /// `log` inside the trigger.
    async fn log(
        &self,
        arrival: &Arrival,
        outcome: &str,
        signature_verified: bool,
        missing: &[String],
        rendered_prompt: Option<&str>,
        error: Option<&str>,
    ) -> Result<(), ScheduledTaskError> {
        let received_at = format_iso(arrival.received_at).unwrap_or_default();
        self.record_delivery(Delivery {
            id: &arrival.delivery_id,
            task_id: &arrival.task.id,
            received_at: &received_at,
            request: &arrival.request.request,
            body: &arrival.request.body,
            outcome,
            signature_verified,
            missing,
            rendered_prompt,
            error,
        })
        .await
    }

    /// A delivery that stays held on the relay must give up its claim, or the next pass would
    /// treat it as already delivered.
    async fn release_claim(&self, arrival: &Arrival, claim: &Claim) {
        let Some(relay) = &arrival.request.relay_delivery_id else {
            return;
        };
        if !claim.acquired {
            return;
        }
        let released = self
            .services
            .sql
            .run(|connection| {
                connection.execute(
                    "DELETE FROM scheduled_task_webhook_relay_deliveries
                WHERE relay_delivery_id = ?1",
                    params![relay],
                )
            })
            .await;
        if let Err(cause) = released {
            tracing::warn!(%cause, "Could not release a webhook relay claim");
        }
    }

    pub(super) async fn trigger_webhook(
        self: &Arc<Self>,
        request: WebhookTriggerRequest,
    ) -> Result<WebhookTriggerResult, ScheduledTaskError> {
        // Refused before any lookup or log, so a blocked hook neither runs nor records.
        if self.webhook_policy_block.is_some() {
            return Ok(WebhookTriggerResult::BlockedByPolicy);
        }
        // An accepted delivery whose run cannot start would be lost.
        if !self.services.threads.are_ready() {
            return Ok(WebhookTriggerResult::NotReady);
        }
        let hook = js_trim(&request.hook_id).to_owned();
        if hook.is_empty() {
            return Ok(WebhookTriggerResult::NotFound);
        }
        let rows = self.rows_of(&hook).await?;
        // A wrong token is indistinguishable from an unknown hook, so the URL does not reveal
        // which hooks exist.
        let Some(row) = rows.first().filter(|row| {
            row.webhook_token
                .as_deref()
                .is_some_and(|token| constant_time_equals(&request.token, token))
        }) else {
            return Ok(WebhookTriggerResult::NotFound);
        };
        let task = store::decode_row(row, None)?;
        if !matches!(task.schedule, ScheduledTaskSchedule::Webhook { .. }) {
            return Ok(WebhookTriggerResult::NotFound);
        }
        let now = self.now();
        // Anyone can reach the tunnel and set the relay's header, so a receive time is never
        // later than now: a future one would pin the delivery in the log and slip past the max
        // age.
        let received_at = request
            .received_at
            .as_deref()
            .and_then(date_parse)
            .map_or(now, |received| received.min(now));
        let delivery_id = match &request.relay_delivery_id {
            None => format!("delivery:{}", uuid::Uuid::new_v4()),
            Some(relay) => format!("delivery:relay:{relay}"),
        };
        let arrival = Arrival {
            secret: row.webhook_secret.clone(),
            request,
            task,
            delivery_id,
            now,
            received_at,
        };
        let stopped =
            ScheduledTaskError::new("Could not record webhook delivery.").task(&arrival.task.id);
        let Some(scope) = self.scope.upgrade().filter(|scope| !scope.is_closed()) else {
            return Err(stopped);
        };
        // From the claim until the run is forked nothing may interrupt: a request dropped in
        // between (the relay hangs up after its timeout) would leave a claimed delivery that
        // never runs, or a queue slot that is never released.
        let (answer, answered) = tokio::sync::oneshot::channel();
        let inner = Arc::clone(self);
        scope.spawn_critical(async move {
            let stale = PendingStale(Arc::clone(&inner));
            let result = inner.admit(arrival).await;
            drop(stale);
            // The caller may be gone; the delivery stands.
            let _ = answer.send(result);
        });
        drop(scope);
        answered.await.unwrap_or(Err(stopped))
    }

    /// The claim and everything after it, with what an error gives back.
    async fn admit(
        self: Arc<Self>,
        arrival: Arrival,
    ) -> Result<WebhookTriggerResult, ScheduledTaskError> {
        let mut claim = Claim { acquired: false };
        // A panic too gives the claim back, or the relay's retry would be called a duplicate.
        let result = AssertUnwindSafe(self.admit_claimed(&arrival, &mut claim))
            .catch_unwind()
            .await
            .unwrap_or_else(|panic| {
                Err(
                    ScheduledTaskError::new("Could not record webhook delivery.")
                        .task(&arrival.task.id)
                        .cause(panic_message(panic.as_ref())),
                )
            });
        if result.is_err() {
            self.release_claim(&arrival, &claim).await;
            if arrival.request.relay_delivery_id.is_none() || claim.acquired {
                let released = self
                    .services
                    .sql
                    .run(|connection| release_webhook_replay(connection, &arrival.delivery_id))
                    .await;
                if let Err(cause) = released {
                    tracing::warn!(%cause, "Could not release a webhook replay key");
                }
            }
        }
        result
    }

    async fn admit_claimed(
        self: &Arc<Self>,
        arrival: &Arrival,
        claim: &mut Claim,
    ) -> Result<WebhookTriggerResult, ScheduledTaskError> {
        let task = &arrival.task;
        let now = arrival.now;
        let delivery_id = arrival.delivery_id.clone();
        let request = &arrival.request.request;
        let sql = &self.services.sql;
        let accepted = |outcome| WebhookTriggerResult::Accepted {
            delivery_id: delivery_id.clone(),
            outcome,
        };
        let ScheduledTaskSchedule::Webhook {
            signature,
            max_delivery_age_minutes,
            dedupe,
            filters,
        } = &task.schedule
        else {
            return Ok(WebhookTriggerResult::NotFound);
        };

        // Claimed in its own table, kept longer than the relay holds a request, because the
        // delivery log is trimmed.
        if let Some(relay) = &arrival.request.relay_delivery_id {
            let now_iso = format_iso(now).unwrap_or_default();
            let claimed = sql
                .run(|connection| {
                    connection.execute(
                        "INSERT INTO scheduled_task_webhook_relay_deliveries
                  (relay_delivery_id, task_id, seen_at)
                VALUES (?1, ?2, ?3)
                ON CONFLICT (relay_delivery_id) DO NOTHING",
                        params![relay, task.id, now_iso],
                    )
                })
                .await
                .map_err(|cause| {
                    ScheduledTaskError::new("Could not record webhook delivery.")
                        .task(&task.id)
                        .cause(cause)
                })?;
            if claimed == 0 {
                return Ok(accepted("duplicate"));
            }
            claim.acquired = true;
            let oldest = format_iso(now - RELAY_CLAIM_HOURS * 60 * 60 * 1_000);
            let trimmed = sql
                .run(|connection| {
                    connection.execute(
                        "DELETE FROM scheduled_task_webhook_relay_deliveries
                WHERE seen_at < ?1",
                        params![oldest],
                    )
                })
                .await;
            if let Err(cause) = trimmed {
                tracing::warn!(%cause, "Could not trim webhook relay claims");
            }
        }

        // Reject floods before signature work or rejection-log writes; valid deliveries give
        // this reservation back once validation succeeds.
        // Taken before the match: a guard in its scrutinee would be held across the awaits.
        let slot = lock(&self.memory).take_rejected_slot(&task.id, now);
        let rejection = match slot {
            RateSlot::Allowed(slot) => slot,
            refused => {
                if refused == RateSlot::FirstRejected {
                    self.log(arrival, "rate_limited", false, &[], None, None)
                        .await?;
                }
                self.release_claim(arrival, claim).await;
                return Ok(WebhookTriggerResult::RateLimited {
                    outcome: "rate_limited",
                });
            }
        };
        let refund = || {
            lock(&self.memory)
                .rejected_rate
                .give_back(&task.id, rejection);
        };
        if !task.enabled {
            self.log(arrival, "disabled", false, &[], None, None)
                .await?;
            return Ok(WebhookTriggerResult::Disabled);
        }
        if let Some(signature) = signature
            && !verified(signature, arrival)
        {
            self.log(arrival, "rejected_signature", false, &[], None, None)
                .await?;
            return Ok(WebhookTriggerResult::RejectedSignature);
        }
        let signed = signature.is_some();
        if let Some(Some(minutes)) = max_delivery_age_minutes
            && now - arrival.received_at > minutes * 60_000
        {
            self.log(arrival, "expired", signed, &[], None, None)
                .await?;
            return Ok(WebhookTriggerResult::Expired);
        }

        if let Some(failed) =
            find_failed_webhook_filter(filters.as_deref().unwrap_or_default(), request)
        {
            let logs = lock(&self.memory).filtered_log.take(
                &task.id,
                now,
                WEBHOOK_FILTERED_LOG_PER_MINUTE,
            );
            if logs {
                let why = describe_failed_webhook_filter(&failed);
                self.log(arrival, "filtered", signed, &[], None, Some(&why))
                    .await?;
            }
            refund();
            self.release_claim(arrival, claim).await;
            return Ok(accepted("filtered"));
        }

        if dedupe.is_none()
            && lock(&self.memory).rate.recent(&task.id, now) >= WEBHOOK_RATE_LIMIT_PER_MINUTE
        {
            let slot = lock(&self.memory).take_rate_slot(&task.id, now);
            if slot == RateSlot::FirstRejected {
                self.log(arrival, "rate_limited", false, &[], None, None)
                    .await?;
            }
            self.release_claim(arrival, claim).await;
            return Ok(WebhookTriggerResult::RateLimited {
                outcome: "rate_limited",
            });
        }
        let queue_key = format!("{}\0{}", task.id, task.created_at);
        // The pending rows and the deliveries running without one, against the task's limit.
        let check_capacity = |connection: &rusqlite::Connection| -> Result<(), String> {
            let pending: i64 = connection
                .query_row(
                    "SELECT COUNT(*) AS count FROM scheduled_task_webhook_pending
              WHERE task_id = ?1 AND state IN ('pending', 'dispatching', 'running')",
                    params![task.id],
                    |row| row.get(0),
                )
                .map_err(|error| error.to_string())?;
            let queued = lock(&self.memory)
                .queued
                .get(&queue_key)
                .copied()
                .unwrap_or_default();
            if pending + queued >= WEBHOOK_MAX_QUEUED_PER_TASK {
                return Err(QUEUE_FULL.to_owned());
            }
            Ok(())
        };
        let task_value = serde_json::to_value(task).map_err(dedupe_error)?;

        let deduped = if dedupe.is_none() {
            Admission::Outcome("run")
        } else {
            admitted(
                sql.with_transaction(async {
                    let outcome = sql
                        .run(|connection| {
                            accept_webhook_dedupe(
                                connection,
                                &task_value,
                                request,
                                &arrival.delivery_id,
                                now,
                                Some(&mut || lock(&self.memory).reserve_run(&task.id, now)),
                                Some(&mut || {
                                    Ok(lock(&self.memory).dedupe_log.take(
                                        &task.id,
                                        now,
                                        WEBHOOK_DEDUPE_LOG_PER_MINUTE,
                                    ))
                                }),
                                Some(&mut || check_capacity(connection)),
                                Some(&mut |owner| {
                                    replace_request(
                                        connection,
                                        owner,
                                        request,
                                        &arrival.request.body,
                                    )
                                    .map_err(|error| error.to_string())
                                }),
                            )
                        })
                        .await
                        .map_err(Refusal::Dedupe)?;
                    let logs = match outcome {
                        "pending" | "coalesced" => true,
                        "duplicate" => lock(&self.memory).dedupe_log.take(
                            &task.id,
                            now,
                            WEBHOOK_DEDUPE_LOG_PER_MINUTE,
                        ),
                        _ => false,
                    };
                    if logs {
                        let logged = if outcome == "pending" {
                            "accepted"
                        } else {
                            outcome
                        };
                        self.log(arrival, logged, signed, &[], None, None).await?;
                    }
                    Ok::<_, Refusal>(outcome)
                })
                .await,
            )?
        };
        let deduped = match deduped {
            Admission::Limited { outcome, log } => {
                refund();
                if log {
                    self.log(arrival, "rate_limited", false, &[], None, None)
                        .await?;
                }
                self.release_claim(arrival, claim).await;
                return Ok(WebhookTriggerResult::RateLimited { outcome });
            }
            Admission::Outcome(outcome) => outcome,
        };
        if deduped != "run" {
            if !matches!(deduped, "coalesced" | "coalesced_unlogged") {
                refund();
            }
            let outcome = match deduped {
                "pending" => "accepted",
                "coalesced_unlogged" => "coalesced",
                other => other,
            };
            if deduped == "duplicate" {
                self.release_claim(arrival, claim).await;
                return Ok(accepted(outcome));
            }
            claim.acquired = false;
            return Ok(accepted(outcome));
        }

        let mut frame = [0_u8; 6];
        getrandom::fill(&mut frame).map_err(|cause| {
            ScheduledTaskError::new("Could not generate frame id.").cause(cause)
        })?;
        let rendered = render_webhook_prompt(&task.prompt, request, &hex::encode(frame), false);
        // Providers trim the prompt before checking, so whitespace around it is free.
        if utf16_len(js_trim(&rendered.prompt)) > PROVIDER_SEND_TURN_MAX_INPUT_CHARS {
            self.log(
                arrival,
                "dispatch_failed",
                signed,
                &rendered.missing,
                Some(&rendered.prompt),
                Some(PROMPT_TOO_LONG),
            )
            .await?;
            sql.run(|connection| release_webhook_replay(connection, &arrival.delivery_id))
                .await
                .map_err(dedupe_error)?;
            self.release_claim(arrival, claim).await;
            return Ok(accepted("prompt_too_long"));
        }
        // Bounds the deliveries one task holds, so that steady traffic to a stuck task cannot
        // pile up parked runs.
        refund();
        let slot = QueueSlot {
            inner: Arc::clone(self),
            key: queue_key.clone(),
            held: AtomicBool::new(false),
        };
        let immediate = admitted(
            sql.with_transaction(async {
                let outcome = sql
                    .run(|connection| {
                        accept_immediate_webhook_dedupe(
                            connection,
                            &task_value,
                            request,
                            &arrival.delivery_id,
                            now,
                            // Immediate reservations are serialized with persisted windows.
                            Some(&mut || {
                                check_capacity(connection)?;
                                lock(&self.memory).reserve_run(&task.id, now)?;
                                slot.hold();
                                Ok(())
                            }),
                        )
                    })
                    .await
                    .map_err(Refusal::Dedupe)?;
                if outcome == "duplicate" {
                    let logs = lock(&self.memory).dedupe_log.take(
                        &task.id,
                        now,
                        WEBHOOK_DEDUPE_LOG_PER_MINUTE,
                    );
                    if logs {
                        self.log(arrival, "duplicate", signed, &[], None, None)
                            .await?;
                    }
                } else {
                    self.log(
                        arrival,
                        "accepted",
                        signed,
                        &rendered.missing,
                        Some(&rendered.prompt),
                        None,
                    )
                    .await?;
                }
                Ok::<_, Refusal>(outcome)
            })
            .await,
        )?;
        match immediate {
            Admission::Limited { outcome, log } => {
                drop(slot);
                if log {
                    self.log(arrival, "rate_limited", false, &[], None, None)
                        .await?;
                }
                self.release_claim(arrival, claim).await;
                return Ok(WebhookTriggerResult::RateLimited { outcome });
            }
            Admission::Outcome("duplicate") => {
                drop(slot);
                self.release_claim(arrival, claim).await;
                return Ok(accepted("duplicate"));
            }
            Admission::Outcome(_) => {}
        }
        let turn = line_up(lock(&self.memory).permit(&task.id));
        let inner = Arc::clone(self);
        let task = task.clone();
        let prompt = rendered.prompt;
        if let Some(scope) = self.scope.upgrade() {
            let delivery_id = delivery_id.clone();
            scope.spawn_critical(async move {
                let _slot = slot;
                let Some(_permit) = turn.await else {
                    return;
                };
                let task_id = task.id.clone();
                if let Err(cause) = inner.run_delivery(task, &delivery_id, prompt).await {
                    tracing::warn!(%task_id, %cause, "Webhook dispatch failed");
                }
            });
        }
        // The run owns the accepted delivery now; retries must keep its claim.
        claim.acquired = false;
        Ok(accepted("accepted"))
    }

    /// `runWebhookDelivery`. `false` keeps the pending row, to finish the bookkeeping later.
    async fn run_delivery(
        self: &Arc<Self>,
        task: ScheduledTask,
        delivery_id: &str,
        prompt: String,
    ) -> Result<bool, ScheduledTaskError> {
        let dispatched = Arc::new(AtomicBool::new(false));
        let webhook = WebhookRun {
            delivery_id: delivery_id.to_owned(),
            prompt,
            dispatched: Arc::clone(&dispatched),
        };
        let failure = match self
            .run_task(task.clone(), Trigger::Webhook, Some(webhook), None)
            .await
        {
            Ok(result) if !result.dispatch_failed => return Ok(true),
            Ok(_) => Ok("The run failed to start."),
            Err(RunError::Skipped(reason)) => {
                self.mark_delivery_failed(delivery_id, &reason).await;
                match self.release_failed_delivery(delivery_id).await {
                    Ok(()) => return Ok(true),
                    Err(error) => Err(error),
                }
            }
            Err(RunError::Failed(error)) => Err(error),
        };
        let failure = match failure {
            Ok(message) => {
                self.mark_delivery_failed(delivery_id, message).await;
                match self.release_failed_delivery(delivery_id).await {
                    Ok(()) => return Ok(true),
                    Err(error) => error,
                }
            }
            Err(error) => error,
        };
        // A dispatch that went out owns the replay key even if the bookkeeping failed.
        let started = dispatched.load(Ordering::SeqCst);
        tracing::warn!(
            task_id = %task.id,
            cause = ?failure,
            "Webhook dispatch failed"
        );
        self.mark_delivery_failed(
            delivery_id,
            if started {
                "The run started, but completion could not be recorded."
            } else {
                "The run failed to start."
            },
        )
        .await;
        if !started {
            let sql = &self.services.sql;
            sql.with_transaction(async {
                sql.run(|connection| {
                    let counted = connection.execute(
                        "UPDATE scheduled_task_webhook_pending SET state = 'failed'
                WHERE delivery_id = ?1 AND state = 'running'",
                        params![delivery_id],
                    )?;
                    if counted > 0 {
                        connection.execute(
                            "UPDATE scheduled_tasks SET run_count = run_count + 1
                WHERE task_id = ?1 AND created_at = ?2",
                            params![task.id, task.created_at],
                        )?;
                    }
                    Ok(())
                })
                .await
            })
            .await
            .map_err(|cause: rusqlite::Error| dedupe_error(cause))?;
            self.release_failed_delivery(delivery_id).await?;
        }
        Ok(!started)
    }

    /// `dispatchPendingWebhooks`.
    pub(super) async fn dispatch_pending_webhooks(
        self: &Arc<Self>,
    ) -> Result<(), ScheduledTaskError> {
        let now = self.now();
        let read_version = {
            let memory = lock(&self.memory);
            if memory.pending.is_idle(now) {
                return Ok(());
            }
            memory.pending.version()
        };
        let tasks: Vec<String> = self
            .services
            .sql
            .run(|connection| {
                connection.execute(
                    "UPDATE scheduled_task_webhook_pending SET state = 'dispatching' WHERE state = 'pending' AND due_at <= ?1",
                    params![now],
                )?;
                connection
                    .prepare(
                        "SELECT DISTINCT task_id FROM scheduled_task_webhook_pending WHERE state IN ('dispatching', 'running', 'completed', 'failed')",
                    )?
                    .query_map([], |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()
            })
            .await
            .map_err(dedupe_error)?;
        // Workers can leave rows behind to retry, so keep polling while any are claimed.
        if tasks.is_empty() {
            let next: Option<i64> = self
                .services
                .sql
                .read(|connection| {
                    connection.query_row(
                        "SELECT MIN(due_at) AS due_at FROM scheduled_task_webhook_pending WHERE state = 'pending'",
                        [],
                        |row| row.get(0),
                    )
                })
                .await
                .map_err(dedupe_error)?;
            lock(&self.memory)
                .pending
                .record(read_version, next.unwrap_or(i64::MAX), now);
        }
        let Some(scope) = self.scope.upgrade().filter(|scope| !scope.is_closed()) else {
            return Ok(());
        };
        // One worker per task waits for its turn, then drains the rows in order.
        for task_id in tasks {
            if !lock(&self.memory).pending_in_flight.insert(task_id.clone()) {
                continue;
            }
            let worker = Worker {
                inner: Arc::clone(self),
                task_id: task_id.clone(),
            };
            let turn = line_up(lock(&self.memory).permit(&task_id));
            let inner = Arc::clone(self);
            scope.spawn_critical(async move {
                let _worker = worker;
                let Some(_permit) = turn.await else {
                    return;
                };
                if let Err(cause) = inner.drain_pending(&task_id).await {
                    tracing::warn!(%task_id, ?cause, "Pending webhook dispatch failed");
                }
            });
        }
        Ok(())
    }

    /// The pending rows of one task, oldest first.
    async fn drain_pending(self: &Arc<Self>, task_id: &str) -> Result<(), ScheduledTaskError> {
        let sql = &self.services.sql;
        loop {
            // Closed meanwhile: the next start drains the rest.
            if !self.is_open() {
                return Ok(());
            }
            let entry: Option<(String, String, String, String)> = sql
                .read(|connection| {
                    connection
                        .query_row(
                            "SELECT delivery_id, task_json, request_json, state FROM scheduled_task_webhook_pending
              WHERE task_id = ?1 AND state IN ('dispatching', 'running', 'completed', 'failed') ORDER BY due_at, rowid LIMIT 1",
                            params![task_id],
                            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                        )
                        .optional()
                })
                .await
                .map_err(dedupe_error)?;
            let Some((delivery_id, task_json, request_json, state)) = entry else {
                return Ok(());
            };
            if state == "completed" || state == "failed" {
                if state == "failed" {
                    self.mark_delivery_failed(&delivery_id, "The run failed to start.")
                        .await;
                    self.release_failed_delivery(&delivery_id).await?;
                }
                self.remove_pending(&delivery_id).await?;
                continue;
            }
            // A panic here must not leave the row `dispatching`, ahead of the task's later rows.
            let prepared = AssertUnwindSafe(async {
                let (task, task_json, request) = self
                    .prepare_pending(task_id, &state, &task_json, &request_json)
                    .await?;
                let mut frame = [0_u8; 6];
                getrandom::fill(&mut frame).ok()?;
                let rendered =
                    render_webhook_prompt(&task.prompt, &request, &hex::encode(frame), false);
                Some((task, task_json, rendered))
            })
            .catch_unwind()
            .await
            .ok()
            .flatten();
            let Some((task, task_json, rendered)) = prepared else {
                self.mark_delivery_failed(
                    &delivery_id,
                    "The pending webhook payload could not be prepared.",
                )
                .await;
                self.release_failed_delivery(&delivery_id).await?;
                self.remove_pending(&delivery_id).await?;
                continue;
            };
            if utf16_len(js_trim(&rendered.prompt)) > PROVIDER_SEND_TURN_MAX_INPUT_CHARS {
                self.mark_delivery_failed(&delivery_id, PROMPT_TOO_LONG)
                    .await;
                self.release_failed_delivery(&delivery_id).await?;
            } else {
                sql.run(|connection| {
                    if let Some(task_json) = &task_json {
                        connection.execute(
                            "UPDATE scheduled_task_webhook_pending SET task_json = ?1 WHERE delivery_id = ?2",
                            params![task_json, delivery_id],
                        )?;
                    }
                    connection.execute(
                        "UPDATE scheduled_task_webhook_deliveries SET outcome = 'accepted', error = NULL, rendered_prompt = ?1, missing_fields_json = ?2 WHERE delivery_id = ?3",
                        params![
                            logged_prompt(&rendered.prompt),
                            Value::from(rendered.missing.clone()).to_string(),
                            delivery_id
                        ],
                    )
                })
                .await
                .map_err(dedupe_error)?;
                if !self
                    .run_delivery(task, &delivery_id, rendered.prompt)
                    .await?
                {
                    return Ok(());
                }
            }
            self.remove_pending(&delivery_id).await?;
        }
    }

    /// The task and request of a pending row, and the task's JSON when its prompt changed.
    async fn prepare_pending(
        &self,
        task_id: &str,
        state: &str,
        task_json: &str,
        request_json: &str,
    ) -> Option<(ScheduledTask, Option<String>, WebhookRequest)> {
        // A running row was already sent, so recovery keeps the prompt it was sent with.
        let current = if state == "dispatching" {
            self.find_task(task_id).await.ok()?
        } else {
            None
        };
        let value: Value = serde_json::from_str(task_json).ok()?;
        let mut task = ScheduledTask::from_value(&value)?;
        // The snapshot keeps the identity `run_task` checks; the prompt is the one saved now.
        let mut changed = None;
        if let Some(current) = current
            && current.created_at == task.created_at
            && current.prompt != task.prompt
        {
            task.prompt = current.prompt;
            changed = Some(serde_json::to_string(&task).ok()?);
        }
        let request = decode_pending_request(request_json).ok()?;
        Some((
            task,
            changed,
            WebhookRequest {
                method: request.method,
                path: request.path,
                query: request.query,
                headers: request.headers,
                body_text: request.body_text,
            },
        ))
    }

    async fn remove_pending(&self, delivery_id: &str) -> Result<(), ScheduledTaskError> {
        self.services
            .sql
            .run(|connection| {
                connection.execute(
                    "DELETE FROM scheduled_task_webhook_pending WHERE delivery_id = ?1",
                    params![delivery_id],
                )
            })
            .await
            .map(|_| ())
            .map_err(dedupe_error)
    }
}

fn verified(signature: &WebhookSignature, arrival: &Arrival) -> bool {
    let Some(secret) = &arrival.secret else {
        return false;
    };
    let headers: HashMap<String, String> =
        arrival.request.request.headers.iter().cloned().collect();
    verify_webhook_signature(
        &signature.header,
        &signature.encoding,
        &signature.prefix,
        secret,
        &headers,
        &arrival.request.body,
    )
}

#[cfg(test)]
mod rate_tests {
    use super::{RateSlot, RateWindows};

    #[test]
    fn a_valid_request_refunds_its_own_reservation_without_expiring_an_interleaved_rejection() {
        let mut windows = RateWindows::default();
        let RateSlot::Allowed(valid) = windows.take("task", 0, 1) else {
            unreachable!("an empty window allows");
        };
        assert!(matches!(
            windows.take("task", 30_000, 2),
            RateSlot::Allowed(_)
        ));
        windows.give_back("task", valid);
        // The valid reservation would have expired now; the rejection still counts.
        for serial in 3..62 {
            let slot = windows.take("task", 61_000, serial);
            assert!(matches!(slot, RateSlot::Allowed(_)), "{serial}");
        }
        assert_eq!(windows.take("task", 61_000, 62), RateSlot::FirstRejected);
    }
}

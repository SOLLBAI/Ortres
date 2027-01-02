#![allow(dead_code)]
//! Port of `apps/server/src/orchestration-v2/EventSink.ts` lines 470–941: the conditional writes and
//! command commits.
//!
//! `layerBase` closes over helpers from the file's other parts (transactions, event normalization,
//! projection and publication). They are passed in as [`EventSinkContext`].

use std::error::Error;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};

use futures::StreamExt;
use futures::future::BoxFuture;
use ortres_shared::js_json;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

use super::projected_thread_ids;
use crate::command_receipt_store::{
    self, AnyCommandReceiptV2, CommandReceiptStoreV2Error, CommandReceiptStoreV2Shape,
    CommandReceiptV2, CommandReceiptV2Status, ProjectCommandReceiptV2,
};
use crate::effect_outbox::{EffectOutboxV2Shape, PendingOrchestrationEffectV2};
use crate::event_store::{
    ApplicationProjectEvent, EventStoreV2Shape, OrchestrationV2DomainEvent,
    OrchestrationV2StoredEvent, UnsequencedProjectEvent,
};

/// The untyped failure these effects end with; the service wraps it in `EventSinkWriteError`.
pub type WriteCause = Box<dyn Error + Send + Sync>;

/// What a committed write announces. Plain data, so a provider batch can hold it back until its own
/// commit.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Publication {
    pub cancelled_effect_ids: Vec<String>,
    /// How many effects the write queued.
    pub effect_count: usize,
    pub stored_events: Vec<OrchestrationV2StoredEvent>,
    pub project_event: Option<ApplicationProjectEvent>,
}

impl Publication {
    pub async fn deliver(
        self,
        effect_outbox: &dyn EffectOutboxV2Shape,
        event_store: &dyn EventStoreV2Shape,
    ) {
        if !self.cancelled_effect_ids.is_empty() {
            effect_outbox
                .signal_cancellations(self.cancelled_effect_ids)
                .await;
        }
        if self.effect_count > 0 {
            effect_outbox
                .notify_available(Some(self.effect_count as u64))
                .await;
        }
        let events: Vec<_> = self
            .stored_events
            .into_iter()
            .chain(self.project_event)
            .collect();
        if !events.is_empty() {
            event_store.publish_committed(events).await;
        }
    }
}

/// What these effects use from the rest of `layerBase`.
///
/// The transactions are boxed: rustc cannot prove that a future holding `impl Future` ones is `Send`.
pub trait EventSinkContext: Send + Sync {
    /// Runs `transaction` in one SQL transaction, then delivers the publication of its result, in
    /// commit order. Waits only for queued provider snapshots of `thread_ids`.
    fn commit_then_publish<T: Send>(
        &self,
        thread_ids: Vec<String>,
        transaction: BoxFuture<'_, Result<T, WriteCause>>,
        publication: impl FnOnce(&T) -> Publication + Send,
    ) -> impl Future<Output = Result<T, WriteCause>> + Send;

    /// `sql.withTransaction`.
    fn with_transaction<T: Send>(
        &self,
        transaction: BoxFuture<'_, Result<T, WriteCause>>,
    ) -> impl Future<Output = Result<T, WriteCause>> + Send;

    /// Adds to `CurrentProviderBatch`'s `eventCount`, when a batch is open.
    fn count_batch_events(&self, count: usize);

    fn guard_user_input_cancellations(
        &self,
        events: Vec<OrchestrationV2DomainEvent>,
    ) -> impl Future<Output = Result<Vec<OrchestrationV2DomainEvent>, WriteCause>> + Send;

    fn normalize_events(
        &self,
        events: Vec<OrchestrationV2DomainEvent>,
    ) -> impl Future<Output = Result<Vec<OrchestrationV2DomainEvent>, WriteCause>> + Send;

    fn apply_stored_events(
        &self,
        stored_events: &[OrchestrationV2StoredEvent],
    ) -> impl Future<Output = Result<(), WriteCause>> + Send;

    fn update_delegated_completion_only(
        &self,
        events: Vec<OrchestrationV2DomainEvent>,
        includes_run: impl Fn(&str) -> bool + Send + Sync,
    ) -> impl Future<Output = Result<Vec<OrchestrationV2DomainEvent>, WriteCause>> + Send;

    /// `ProjectStore.apply`.
    fn apply_project_event(
        &self,
        event: &ApplicationProjectEvent,
    ) -> impl Future<Output = Result<(), WriteCause>> + Send;

    /// `ProjectionStore.encodeProviderThreadPayload`.
    fn encode_provider_thread_payload(&self, payload: &Value) -> Result<String, WriteCause>;
    /// `ProjectionStore.encodeTurnItemPayload`.
    fn encode_turn_item_payload(&self, payload: &Value) -> Result<String, WriteCause>;
    /// `ProjectionStore.encodeSubagentPayload`.
    fn encode_subagent_payload(&self, payload: &Value) -> Result<String, WriteCause>;
}

/// Commits only if another thread does not own this native session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnlessNativeThreadOwned {
    pub driver: String,
    pub provider_instance_id: String,
    pub app_thread_id: Option<String>,
    /// `nativeThreadRef`, with its `nativeId`; `None` skips the check.
    pub native_thread_ref: Option<NativeThreadRef>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NativeThreadRef {
    pub native_id: Option<String>,
}

/// The input of `writeWithEffects`; `write` passes no effects.
#[derive(Debug, Clone, Default)]
pub struct WriteWithEffectsInput {
    /// Rebuilds each run.updated from the stored row with only its delegatedCompletion replaced.
    /// The batch must not also change that run's lifecycle.
    pub update_delegated_completion_only: bool,
    pub unless_native_thread_owned: Option<UnlessNativeThreadOwned>,
    pub guard_pending_user_input_cancellations: bool,
    pub command_id: Option<String>,
    pub events: Vec<OrchestrationV2DomainEvent>,
    pub effects: Vec<PendingOrchestrationEffectV2>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnlessInterruptRequested {
    pub request_id: String,
    pub result_id: String,
}

#[derive(Debug, Clone, Default)]
pub struct WriteIfRunCurrentInput {
    pub guard_pending_user_input_cancellations: bool,
    pub command_id: Option<String>,
    pub thread_id: String,
    pub run_id: String,
    pub active_attempt_id: String,
    pub expected_status: String,
    /// Also refuse while this run interrupt request is stored without its result.
    pub unless_interrupt_requested: Option<UnlessInterruptRequested>,
    pub events: Vec<OrchestrationV2DomainEvent>,
    pub effects: Vec<PendingOrchestrationEffectV2>,
}

#[derive(Debug, Clone, Default)]
pub struct WriteIfProviderThreadOwnerInput {
    pub guard_pending_user_input_cancellations: bool,
    pub command_id: Option<String>,
    pub provider_thread_id: String,
    pub run_id: String,
    pub active_attempt_id: String,
    pub expected_last_run_ordinal: i64,
    pub events: Vec<OrchestrationV2DomainEvent>,
}

/// The input of the three `writeIf…Unchanged` effects; `expected` is the contract value.
#[derive(Debug, Clone, Default)]
pub struct WriteIfUnchangedInput {
    pub expected: Value,
    pub events: Vec<OrchestrationV2DomainEvent>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ConditionalWriteResult {
    pub committed: bool,
    pub stored_events: Vec<OrchestrationV2StoredEvent>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CancelUnsettledEffects {
    pub effect_types: Vec<String>,
    pub reason: String,
}

#[derive(Debug, Clone, Default)]
pub struct CommitCommandInput {
    pub command_id: String,
    pub thread_id: String,
    pub command_type: String,
    pub accepted_at: String,
    pub events: Vec<OrchestrationV2DomainEvent>,
    pub effects: Vec<PendingOrchestrationEffectV2>,
    pub cancel_unsettled_effects: Option<CancelUnsettledEffects>,
    /// Like `update_delegated_completion_only`, for this run's run.updated only.
    pub update_delegated_completion_only_run_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CommitCommandResult {
    pub receipt: CommandReceiptV2,
    pub stored_events: Vec<OrchestrationV2StoredEvent>,
    pub committed: bool,
    pub cancelled_effect_count: usize,
}

/// A command the planner accepted without changing events or the outbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitNoopCommandInput {
    pub command_id: String,
    pub thread_id: String,
    pub command_type: String,
    pub accepted_at: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommitRejectedCommandInput {
    pub command_id: String,
    pub thread_id: String,
    pub command_type: String,
    pub rejected_at: String,
    pub error: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommitRejectedProjectCommandInput {
    pub command_id: String,
    pub project_id: String,
    pub command_type: String,
    pub rejected_at: String,
    pub error: String,
}

#[derive(Debug, Clone, Default)]
pub struct CommitProjectCommandInput {
    pub command_id: String,
    pub project_id: String,
    pub command_type: String,
    pub accepted_at: String,
    pub event: UnsequencedProjectEvent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitProjectCommandResult {
    pub receipt: ProjectCommandReceiptV2,
    pub committed: bool,
}

/// `commitCommandEffect`'s transaction result.
struct CommandCommit {
    receipt: CommandReceiptV2,
    stored_events: Vec<OrchestrationV2StoredEvent>,
    committed: bool,
    cancelled_effect_ids: Vec<String>,
}

/// The receipt, as `f64` sequences come from the event store.
#[allow(clippy::cast_possible_truncation)]
fn receipt_sequence(sequence: f64) -> i64 {
    sequence as i64
}

fn sequence_of(event: &Value) -> Option<i64> {
    event.get("sequence")?.as_i64()
}

fn lock(connection: &Mutex<Connection>) -> MutexGuard<'_, Connection> {
    connection
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The write effects of `layerBase`.
pub struct EventSinkWrites<Context> {
    pub context: Context,
    /// The connection the context's transactions run on.
    pub connection: Arc<Mutex<Connection>>,
    pub event_store: Arc<dyn EventStoreV2Shape>,
    pub effect_outbox: Arc<dyn EffectOutboxV2Shape>,
}

impl<Context: EventSinkContext> EventSinkWrites<Context> {
    fn receipts<T>(
        &self,
        read: impl FnOnce(&dyn CommandReceiptStoreV2Shape) -> Result<T, CommandReceiptStoreV2Error>,
    ) -> Result<T, WriteCause> {
        Ok(read(&command_receipt_store::layer(&lock(
            &self.connection,
        )))?)
    }

    async fn guarded(
        &self,
        guard: bool,
        events: Vec<OrchestrationV2DomainEvent>,
    ) -> Result<Vec<OrchestrationV2DomainEvent>, WriteCause> {
        if guard {
            self.context.guard_user_input_cancellations(events).await
        } else {
            Ok(events)
        }
    }

    /// Normalizes, appends and projects `events`.
    async fn store(
        &self,
        command_id: Option<String>,
        events: Vec<OrchestrationV2DomainEvent>,
    ) -> Result<Vec<OrchestrationV2StoredEvent>, WriteCause> {
        let normalized = self.context.normalize_events(events).await?;
        let stored_events = self.event_store.append(command_id, normalized).await?;
        self.context.apply_stored_events(&stored_events).await?;
        Ok(stored_events)
    }

    fn native_thread_owned(&self, imported: &UnlessNativeThreadOwned) -> Result<bool, WriteCause> {
        let Some(native_thread_ref) = &imported.native_thread_ref else {
            return Ok(false);
        };
        let owner = lock(&self.connection)
            .query_row(
                "SELECT p.provider_thread_id
                 FROM orchestration_v2_projection_provider_threads p
                 WHERE p.driver = ?1
                   AND p.provider_instance_id = ?2
                   AND p.thread_id IS NOT ?3
                   AND (CASE WHEN json_valid(p.payload_json)
                     THEN json_extract(p.payload_json, '$.nativeThreadRef.nativeId') END) = ?4
                   AND NOT EXISTS (
                     SELECT 1 FROM orchestration_v2_projection_threads t
                     WHERE t.thread_id = p.thread_id AND t.deleted_at IS NOT NULL
                   )
                 LIMIT 1",
                params![
                    imported.driver,
                    imported.provider_instance_id,
                    imported.app_thread_id,
                    native_thread_ref.native_id,
                ],
                |_| Ok(()),
            )
            .optional()?;
        Ok(owner.is_some())
    }

    /// `writeEffect`.
    pub async fn write_effect(
        &self,
        input: WriteWithEffectsInput,
    ) -> Result<Vec<OrchestrationV2StoredEvent>, WriteCause> {
        self.context.count_batch_events(input.events.len());
        let effect_count = input.effects.len();
        self.context
            .commit_then_publish(
                projected_thread_ids(&input.events),
                Box::pin(async {
                    // Check ownership in the same transaction that claims the native session.
                    if let Some(imported) = &input.unless_native_thread_owned
                        && self.native_thread_owned(imported)?
                    {
                        return Ok(Vec::new());
                    }
                    // Checkpoint capture can finish after a cohort writer reads its parent run.
                    // Merge in this transaction so the event log and projection keep that
                    // completion.
                    let events = if input.update_delegated_completion_only {
                        self.context
                            .update_delegated_completion_only(input.events, |_| true)
                            .await?
                    } else {
                        input.events
                    };
                    let events = self
                        .guarded(input.guard_pending_user_input_cancellations, events)
                        .await?;
                    let committed = self.store(input.command_id, events).await?;
                    self.effect_outbox.enqueue(input.effects).await?;
                    Ok(committed)
                }),
                |committed: &Vec<OrchestrationV2StoredEvent>| Publication {
                    effect_count,
                    stored_events: committed.clone(),
                    ..Default::default()
                },
            )
            .await
    }

    fn run_is_current(&self, input: &WriteIfRunCurrentInput) -> Result<bool, WriteCause> {
        let connection = lock(&self.connection);
        let current: Option<(String, Option<String>)> = connection
            .query_row(
                "SELECT
                   status,
                   json_extract(payload_json, '$.activeAttemptId') AS active_attempt_id
                 FROM orchestration_v2_projection_runs
                 WHERE run_id = ?1
                   AND thread_id = ?2
                 LIMIT 1",
                [&input.run_id, &input.thread_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let expected = current.is_some_and(|(status, active_attempt_id)| {
            status == input.expected_status
                && active_attempt_id.as_deref() == Some(input.active_attempt_id.as_str())
        });
        let Some(interrupt) = input
            .unless_interrupt_requested
            .as_ref()
            .filter(|_| expected)
        else {
            return Ok(expected);
        };
        let pending: i64 = connection.query_row(
            "SELECT EXISTS (
               SELECT 1 FROM orchestration_v2_projection_turn_items
               WHERE thread_id = ?1 AND turn_item_id = ?2
             ) AND NOT EXISTS (
               SELECT 1 FROM orchestration_v2_projection_turn_items
               WHERE thread_id = ?1 AND turn_item_id = ?3
             ) AS pending",
            [
                &input.thread_id,
                &interrupt.request_id,
                &interrupt.result_id,
            ],
            |row| row.get(0),
        )?;
        Ok(pending != 1)
    }

    /// `writeIfRunCurrentEffect`.
    pub async fn write_if_run_current_effect(
        &self,
        input: WriteIfRunCurrentInput,
    ) -> Result<ConditionalWriteResult, WriteCause> {
        let effect_count = input.effects.len();
        let thread_ids = std::iter::once(input.thread_id.clone())
            .chain(projected_thread_ids(&input.events))
            .collect();
        self.context
            .commit_then_publish(
                thread_ids,
                Box::pin(async {
                    if !self.run_is_current(&input)? {
                        return Ok(ConditionalWriteResult::default());
                    }
                    let events = self
                        .guarded(input.guard_pending_user_input_cancellations, input.events)
                        .await?;
                    let stored_events = self.store(input.command_id, events).await?;
                    self.effect_outbox.enqueue(input.effects).await?;
                    Ok(ConditionalWriteResult {
                        committed: true,
                        stored_events,
                    })
                }),
                |result: &ConditionalWriteResult| Publication {
                    effect_count: if result.committed { effect_count } else { 0 },
                    stored_events: result.stored_events.clone(),
                    ..Default::default()
                },
            )
            .await
    }

    /// Runs a write that `is_current` can refuse from inside its transaction.
    async fn write_if(
        &self,
        is_current: impl FnOnce(&Connection) -> rusqlite::Result<bool> + Send,
        guard: bool,
        command_id: Option<String>,
        events: Vec<OrchestrationV2DomainEvent>,
    ) -> Result<ConditionalWriteResult, WriteCause> {
        self.context
            .commit_then_publish(
                projected_thread_ids(&events),
                Box::pin(async {
                    let current = is_current(&lock(&self.connection))?;
                    if !current {
                        return Ok(ConditionalWriteResult::default());
                    }
                    let events = self.guarded(guard, events).await?;
                    let stored_events = self.store(command_id, events).await?;
                    Ok(ConditionalWriteResult {
                        committed: true,
                        stored_events,
                    })
                }),
                |result: &ConditionalWriteResult| Publication {
                    stored_events: result.stored_events.clone(),
                    ..Default::default()
                },
            )
            .await
    }

    /// `writeIfProviderThreadOwnerEffect`.
    pub async fn write_if_provider_thread_owner_effect(
        &self,
        input: WriteIfProviderThreadOwnerInput,
    ) -> Result<ConditionalWriteResult, WriteCause> {
        let WriteIfProviderThreadOwnerInput {
            provider_thread_id,
            run_id,
            active_attempt_id,
            expected_last_run_ordinal,
            ..
        } = input;
        let is_current = move |connection: &Connection| {
            let current: Option<(Option<String>, Option<i64>)> = connection
                .query_row(
                    "SELECT
                       json_extract(r.payload_json, '$.activeAttemptId') AS active_attempt_id,
                       p.last_run_ordinal
                     FROM orchestration_v2_projection_provider_threads p
                     JOIN orchestration_v2_projection_runs r
                       ON r.run_id = ?1
                      AND r.thread_id = p.thread_id
                     WHERE p.provider_thread_id = ?2
                     LIMIT 1",
                    [run_id, provider_thread_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            Ok(current == Some((Some(active_attempt_id), Some(expected_last_run_ordinal))))
        };
        self.write_if(
            is_current,
            input.guard_pending_user_input_cancellations,
            input.command_id,
            input.events,
        )
        .await
    }

    /// `writeIfStoredPayloadMatches`: appends the events only if the stored payload still matches,
    /// in one transaction. `stored_payload` selects `payload_json` by the id in `?1`.
    async fn write_if_stored_payload_matches(
        &self,
        stored_payload: &'static str,
        id: String,
        expected_json: String,
        events: Vec<OrchestrationV2DomainEvent>,
    ) -> Result<ConditionalWriteResult, WriteCause> {
        let is_current = move |connection: &Connection| {
            let payload_json: Option<String> = connection
                .query_row(stored_payload, [id], |row| row.get(0))
                .optional()?;
            Ok(payload_json.is_some_and(|stored| is_same_payload(&stored, &expected_json)))
        };
        self.write_if(is_current, false, None, events).await
    }

    /// `writeIfProviderThreadUnchangedEffect`.
    pub async fn write_if_provider_thread_unchanged_effect(
        &self,
        input: WriteIfUnchangedInput,
    ) -> Result<ConditionalWriteResult, WriteCause> {
        let expected_json = self
            .context
            .encode_provider_thread_payload(&input.expected)?;
        self.write_if_stored_payload_matches(
            "SELECT payload_json
             FROM orchestration_v2_projection_provider_threads
             WHERE provider_thread_id = ?1
             LIMIT 1",
            expected_id(&input.expected),
            expected_json,
            input.events,
        )
        .await
    }

    /// `writeIfTurnItemUnchangedEffect`.
    pub async fn write_if_turn_item_unchanged_effect(
        &self,
        input: WriteIfUnchangedInput,
    ) -> Result<ConditionalWriteResult, WriteCause> {
        let expected_json = self.context.encode_turn_item_payload(&input.expected)?;
        self.write_if_stored_payload_matches(
            "SELECT payload_json
             FROM orchestration_v2_projection_turn_items
             WHERE turn_item_id = ?1
             LIMIT 1",
            expected_id(&input.expected),
            expected_json,
            input.events,
        )
        .await
    }

    /// `writeIfSubagentUnchangedEffect`.
    pub async fn write_if_subagent_unchanged_effect(
        &self,
        input: WriteIfUnchangedInput,
    ) -> Result<ConditionalWriteResult, WriteCause> {
        let expected_json = self.context.encode_subagent_payload(&input.expected)?;
        self.write_if_stored_payload_matches(
            "SELECT payload_json
             FROM orchestration_v2_projection_subagents
             WHERE subagent_id = ?1
             LIMIT 1",
            expected_id(&input.expected),
            expected_json,
            input.events,
        )
        .await
    }

    /// `existingCommandResult`.
    async fn existing_command_result(&self, command_id: &str) -> Result<CommandCommit, WriteCause> {
        let receipt = self
            .receipts(|receipts| receipts.get_by_command_id(command_id))?
            .ok_or_else(|| {
                format!("Command receipt {command_id} disappeared during its transaction.")
            })?;
        let mut events = self.event_store.read_by_command_id(command_id.to_owned());
        let mut stored_events = Vec::new();
        while let Some(event) = events.next().await {
            stored_events.push(event?);
        }
        Ok(CommandCommit {
            receipt,
            stored_events,
            committed: false,
            cancelled_effect_ids: Vec::new(),
        })
    }

    /// Whether a planned fork's source is missing or deleted.
    fn fork_source_is_gone(
        &self,
        events: &[OrchestrationV2DomainEvent],
    ) -> Result<bool, WriteCause> {
        for event in events {
            if event.get("type").and_then(Value::as_str) != Some("thread.created") {
                continue;
            }
            let forked_from = event.pointer("/payload/forkedFrom");
            let field = |key: &str| forked_from?.get(key)?.as_str();
            if field("type") != Some("run") {
                continue;
            }
            let source = lock(&self.connection)
                .query_row(
                    "SELECT 1 FROM orchestration_v2_projection_threads
                     WHERE thread_id = ?1 AND deleted_at IS NULL",
                    [field("threadId")],
                    |_| Ok(()),
                )
                .optional()?;
            if source.is_none() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn latest_sequence(&self, thread_id: &str) -> Result<i64, WriteCause> {
        let sequence = self
            .event_store
            .latest_sequence(Some(thread_id.to_owned()))
            .await?;
        Ok(receipt_sequence(sequence))
    }

    async fn commit_command_transaction(
        &self,
        input: CommitCommandInput,
    ) -> Result<CommandCommit, WriteCause> {
        let reserved = CommandReceiptV2 {
            command_id: input.command_id.clone(),
            thread_id: input.thread_id.clone(),
            command_type: input.command_type.clone(),
            accepted_at: input.accepted_at,
            result_sequence: 0,
            status: CommandReceiptV2Status::Accepted,
            error: None,
        };
        let inserted = self.receipts(|receipts| {
            receipts.insert_if_absent(&AnyCommandReceiptV2::Thread(reserved.clone()))
        })?;
        if !inserted {
            return self.existing_command_result(&input.command_id).await;
        }

        // The thread id is still reserved by a tombstone. Check inside the same write
        // transaction as the receipt so another command cannot race the create.
        if input.command_type == "thread.create"
            && lock(&self.connection)
                .query_row(
                    "SELECT 1 FROM orchestration_v2_projection_threads WHERE thread_id = ?1",
                    [&input.thread_id],
                    |_| Ok(()),
                )
                .optional()?
                .is_some()
        {
            let receipt = CommandReceiptV2 {
                result_sequence: self.latest_sequence(&input.thread_id).await?,
                status: CommandReceiptV2Status::Rejected,
                error: Some(format!(
                    "Thread {} already exists. Use a new thread id.",
                    input.thread_id
                )),
                ..reserved
            };
            self.receipts(|receipts| {
                receipts.upsert(&AnyCommandReceiptV2::Thread(receipt.clone()))
            })?;
            return Ok(CommandCommit {
                receipt,
                stored_events: Vec::new(),
                committed: false,
                cancelled_effect_ids: Vec::new(),
            });
        }

        // Planning does not lock the source. Once deletion commits, maintenance
        // can remove its checkpoints, so a new fork must not revive that history.
        if input.command_type == "thread.fork" && self.fork_source_is_gone(&input.events)? {
            let receipt = CommandReceiptV2 {
                result_sequence: self.latest_sequence(&input.thread_id).await?,
                status: CommandReceiptV2Status::Rejected,
                error: Some("Cannot fork a missing or deleted thread.".to_owned()),
                ..reserved
            };
            self.receipts(|receipts| {
                receipts.upsert(&AnyCommandReceiptV2::Thread(receipt.clone()))
            })?;
            return Ok(CommandCommit {
                receipt,
                stored_events: Vec::new(),
                committed: false,
                cancelled_effect_ids: Vec::new(),
            });
        }

        let events = match &input.update_delegated_completion_only_run_id {
            None => input.events,
            Some(run_id) => {
                self.context
                    .update_delegated_completion_only(input.events, |id| id == run_id)
                    .await?
            }
        };
        let normalized = self.context.normalize_events(events).await?;
        let stored_events = self
            .event_store
            .append(Some(input.command_id.clone()), normalized)
            .await?;
        // A Stop that changes nothing can still queue the stop of its delegated tasks.
        let sequence = match stored_events.last().and_then(sequence_of) {
            Some(sequence) => sequence,
            None if input.effects.is_empty() => {
                return Err(format!(
                    "Command {} produced no orchestration events.",
                    input.command_id
                )
                .into());
            }
            None => self.latest_sequence(&input.thread_id).await?,
        };
        self.context.apply_stored_events(&stored_events).await?;
        self.effect_outbox.enqueue(input.effects).await?;
        let receipt = CommandReceiptV2 {
            result_sequence: sequence,
            ..reserved
        };
        self.receipts(|receipts| receipts.upsert(&AnyCommandReceiptV2::Thread(receipt.clone())))?;
        let cancelled_effect_ids = match input.cancel_unsettled_effects {
            None => Vec::new(),
            Some(cancel) => {
                self.effect_outbox
                    .cancel_unsettled(input.thread_id, cancel.effect_types, cancel.reason)
                    .await?
            }
        };
        Ok(CommandCommit {
            receipt,
            stored_events,
            committed: true,
            cancelled_effect_ids,
        })
    }

    /// `commitCommandEffect`.
    pub async fn commit_command_effect(
        &self,
        input: CommitCommandInput,
    ) -> Result<CommitCommandResult, WriteCause> {
        let effect_count = input.effects.len();
        let thread_ids = std::iter::once(input.thread_id.clone())
            .chain(projected_thread_ids(&input.events))
            .collect();
        let result = self
            .context
            .commit_then_publish(
                thread_ids,
                Box::pin(self.commit_command_transaction(input)),
                |result: &CommandCommit| Publication {
                    cancelled_effect_ids: result.cancelled_effect_ids.clone(),
                    effect_count: if result.committed { effect_count } else { 0 },
                    stored_events: if result.committed {
                        result.stored_events.clone()
                    } else {
                        Vec::new()
                    },
                    project_event: None,
                },
            )
            .await?;
        Ok(CommitCommandResult {
            receipt: result.receipt,
            stored_events: result.stored_events,
            committed: result.committed,
            cancelled_effect_count: result.cancelled_effect_ids.len(),
        })
    }

    /// Record an accepted no-op at the thread's current sequence. The sequence read and
    /// receipt reservation share a transaction with competing commands.
    pub async fn commit_noop_command_effect(
        &self,
        input: CommitNoopCommandInput,
    ) -> Result<CommitCommandResult, WriteCause> {
        self.context
            .with_transaction(Box::pin(async {
                let receipt = CommandReceiptV2 {
                    result_sequence: self.latest_sequence(&input.thread_id).await?,
                    command_id: input.command_id,
                    thread_id: input.thread_id,
                    command_type: input.command_type,
                    accepted_at: input.accepted_at,
                    status: CommandReceiptV2Status::Accepted,
                    error: None,
                };
                let inserted = self.receipts(|receipts| {
                    receipts.insert_if_absent(&AnyCommandReceiptV2::Thread(receipt.clone()))
                })?;
                if !inserted {
                    let existing = self.existing_command_result(&receipt.command_id).await?;
                    return Ok(CommitCommandResult {
                        receipt: existing.receipt,
                        stored_events: existing.stored_events,
                        committed: false,
                        cancelled_effect_count: 0,
                    });
                }
                Ok(CommitCommandResult {
                    receipt,
                    stored_events: Vec::new(),
                    committed: true,
                    cancelled_effect_count: 0,
                })
            }))
            .await
    }

    /// `commitRejectedCommandEffect`.
    pub async fn commit_rejected_command_effect(
        &self,
        input: CommitRejectedCommandInput,
    ) -> Result<CommandReceiptV2, WriteCause> {
        self.context
            .with_transaction(Box::pin(async {
                let receipt = CommandReceiptV2 {
                    result_sequence: self.latest_sequence(&input.thread_id).await?,
                    command_id: input.command_id,
                    thread_id: input.thread_id,
                    command_type: input.command_type,
                    accepted_at: input.rejected_at,
                    status: CommandReceiptV2Status::Rejected,
                    error: Some(input.error),
                };
                let inserted = self.receipts(|receipts| {
                    receipts.insert_if_absent(&AnyCommandReceiptV2::Thread(receipt.clone()))
                })?;
                if inserted {
                    return Ok(receipt);
                }
                let existing =
                    self.receipts(|receipts| receipts.get_by_command_id(&receipt.command_id))?;
                Ok(existing.unwrap_or(receipt))
            }))
            .await
    }

    /// `existingProjectReceipt`.
    fn existing_project_receipt(
        &self,
        command_id: &str,
    ) -> Result<ProjectCommandReceiptV2, WriteCause> {
        self.receipts(|receipts| receipts.get_project_by_command_id(command_id))?
            .ok_or_else(|| {
                format!("Command {command_id} was already used by a thread command.").into()
            })
    }

    /// `commitProjectCommandEffect`.
    pub async fn commit_project_command_effect(
        &self,
        input: CommitProjectCommandInput,
    ) -> Result<CommitProjectCommandResult, WriteCause> {
        let (receipt, event) = self
            .context
            .commit_then_publish(
                Vec::new(),
                Box::pin(async {
                    let mut receipt = ProjectCommandReceiptV2 {
                        command_id: input.command_id,
                        project_id: input.project_id,
                        command_type: input.command_type,
                        accepted_at: input.accepted_at,
                        result_sequence: 0,
                        status: CommandReceiptV2Status::Accepted,
                        error: None,
                    };
                    let inserted = self.receipts(|receipts| {
                        receipts.insert_if_absent(&AnyCommandReceiptV2::Project(receipt.clone()))
                    })?;
                    if !inserted {
                        return Ok((self.existing_project_receipt(&receipt.command_id)?, None));
                    }
                    let event = self.event_store.append_project_event(input.event).await?;
                    self.context.apply_project_event(&event).await?;
                    receipt.result_sequence =
                        sequence_of(&event).ok_or("The stored project event has no sequence.")?;
                    self.receipts(|receipts| {
                        receipts.upsert(&AnyCommandReceiptV2::Project(receipt.clone()))
                    })?;
                    Ok((receipt, Some(event)))
                }),
                |(_, event): &(_, Option<ApplicationProjectEvent>)| Publication {
                    project_event: event.clone(),
                    ..Default::default()
                },
            )
            .await?;
        Ok(CommitProjectCommandResult {
            receipt,
            committed: event.is_some(),
        })
    }

    /// `commitRejectedProjectCommandEffect`.
    pub async fn commit_rejected_project_command_effect(
        &self,
        input: CommitRejectedProjectCommandInput,
    ) -> Result<ProjectCommandReceiptV2, WriteCause> {
        self.context
            .with_transaction(Box::pin(async {
                let sequence = self.event_store.latest_application_sequence().await?;
                let receipt = ProjectCommandReceiptV2 {
                    command_id: input.command_id,
                    project_id: input.project_id,
                    command_type: input.command_type,
                    accepted_at: input.rejected_at,
                    result_sequence: receipt_sequence(sequence),
                    status: CommandReceiptV2Status::Rejected,
                    error: Some(input.error),
                };
                let inserted = self.receipts(|receipts| {
                    receipts.insert_if_absent(&AnyCommandReceiptV2::Project(receipt.clone()))
                })?;
                if inserted {
                    Ok(receipt)
                } else {
                    self.existing_project_receipt(&receipt.command_id)
                }
            }))
            .await
    }
}

/// `expected` was read from a stored row, where half an emoji became U+FFFD.
fn is_same_payload(stored: &str, expected: &str) -> bool {
    let read = || js_json::stringify(&js_json::parse(stored)?).ok();
    stored == expected || read().is_some_and(|read| read == expected)
}

fn expected_id(expected: &Value) -> String {
    expected
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::effect_outbox::{
        EffectOutboxError, OrchestrationEffectRequestV2, OrchestrationEffectV2,
    };
    use crate::event_store::{OrchestrationEventStore, layer_base};
    use futures::stream::BoxStream;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    const NOW: &str = "2026-12-01T00:00:00.000Z";

    type Log = Vec<(Option<String>, Value)>;

    /// An in-memory event log shared by the store, the outbox and the context.
    #[derive(Clone, Default)]
    struct World {
        log: Arc<Mutex<Log>>,
        calls: Arc<Mutex<Vec<String>>>,
    }

    impl World {
        fn call(&self, call: impl Into<String>) {
            self.calls.lock().unwrap().push(call.into());
        }

        fn take_calls(&self) -> Vec<String> {
            std::mem::take(&mut self.calls.lock().unwrap())
        }

        fn add(&self, command_id: Option<&String>, event: &Value) -> Value {
            let mut log = self.log.lock().unwrap();
            let stored = json!({ "sequence": log.len() + 1, "event": event });
            log.push((command_id.cloned(), stored.clone()));
            stored
        }
    }

    impl OrchestrationEventStore for World {
        fn append_agent_events(
            &self,
            command_id: Option<String>,
            events: Vec<Value>,
        ) -> BoxFuture<'static, Result<Vec<Value>, Value>> {
            let stored = events
                .iter()
                .map(|event| self.add(command_id.as_ref(), event))
                .collect();
            Box::pin(async move { Ok(stored) })
        }

        fn append_project_event(&self, event: Value) -> BoxFuture<'static, Result<Value, Value>> {
            let stored = self.add(None, &event);
            Box::pin(async move { Ok(stored) })
        }

        fn read_agent_events(
            &self,
            _: Option<f64>,
            _: Option<f64>,
            _: Option<String>,
            command_id: Option<String>,
            _: Option<String>,
            _: Option<f64>,
        ) -> BoxStream<'static, Result<Value, Value>> {
            let log = self.log.lock().unwrap();
            let events: Vec<_> = log
                .iter()
                .filter(|(id, _)| *id == command_id)
                .map(|(_, event)| Ok(event.clone()))
                .collect();
            futures::stream::iter(events).boxed()
        }

        fn latest_agent_sequence(
            &self,
            _: Option<String>,
        ) -> BoxFuture<'static, Result<f64, Value>> {
            let latest = self.log.lock().unwrap().len() as f64;
            Box::pin(async move { Ok(latest) })
        }

        fn latest_application_sequence(&self) -> BoxFuture<'static, Result<f64, Value>> {
            self.latest_agent_sequence(None)
        }

        fn publish_committed(&self, events: Vec<Value>) -> BoxFuture<'static, ()> {
            self.call(format!("publish:{}", events.len()));
            Box::pin(async {})
        }
    }

    type OutboxResult<'a, T> = BoxFuture<'a, Result<T, EffectOutboxError>>;

    impl EffectOutboxV2Shape for World {
        fn notify_available(&self, count: Option<u64>) -> BoxFuture<'_, ()> {
            self.call(format!("notify:{}", count.unwrap()));
            Box::pin(async {})
        }
        fn enqueue(&self, effects: Vec<PendingOrchestrationEffectV2>) -> OutboxResult<'_, ()> {
            self.call(format!("enqueue:{}", effects.len()));
            Box::pin(async { Ok(()) })
        }
        fn cancel_unsettled(
            &self,
            thread_id: String,
            effect_types: Vec<String>,
            reason: String,
        ) -> OutboxResult<'_, Vec<String>> {
            self.call(format!("cancel:{thread_id}:{effect_types:?}:{reason}"));
            Box::pin(async { Ok(vec!["cancelled".to_owned()]) })
        }
        fn signal_cancellations(&self, effect_ids: Vec<String>) -> BoxFuture<'_, ()> {
            self.call(format!("signal:{}", effect_ids.len()));
            Box::pin(async {})
        }
        fn await_available(&self) -> BoxFuture<'_, ()> {
            panic!("unused")
        }
        fn get(&self, _: String) -> OutboxResult<'_, Option<OrchestrationEffectV2>> {
            panic!("unused")
        }
        fn list_by_command_id(&self, _: String) -> OutboxResult<'_, Vec<OrchestrationEffectV2>> {
            panic!("unused")
        }
        fn first_steer(
            &self,
            _: String,
            _: String,
        ) -> OutboxResult<'_, Option<OrchestrationEffectV2>> {
            panic!("unused")
        }
        fn await_cancellation(&self, _: String) -> BoxFuture<'_, ()> {
            panic!("unused")
        }
        fn clear_cancellation(&self, _: String) -> BoxFuture<'_, ()> {
            panic!("unused")
        }
        fn await_settled(&self, _: String) -> OutboxResult<'_, ()> {
            panic!("unused")
        }
        fn reconcile_after_process_loss(&self) -> OutboxResult<'_, (u64, u64)> {
            panic!("unused")
        }
        fn claim_next(
            &self,
            _: String,
            _: Option<bool>,
            _: Option<u32>,
        ) -> OutboxResult<'_, Option<OrchestrationEffectV2>> {
            panic!("unused")
        }
        fn next_claimable_at(&self, _: Option<u32>) -> OutboxResult<'_, Option<String>> {
            panic!("unused")
        }
        fn succeed(&self, _: String, _: String) -> OutboxResult<'_, bool> {
            panic!("unused")
        }
        fn retry(&self, _: String, _: String, _: String, _: i64) -> OutboxResult<'_, bool> {
            panic!("unused")
        }
        fn fail(&self, _: String, _: String, _: String) -> OutboxResult<'_, bool> {
            panic!("unused")
        }
        fn prune_settled(&self) -> OutboxResult<'_, u64> {
            panic!("unused")
        }
    }

    struct TestContext {
        world: World,
        connection: Arc<Mutex<Connection>>,
    }

    impl TestContext {
        fn sql(&self, statement: &str) {
            lock(&self.connection).execute_batch(statement).unwrap();
        }
    }

    impl EventSinkContext for TestContext {
        async fn commit_then_publish<T: Send>(
            &self,
            thread_ids: Vec<String>,
            transaction: BoxFuture<'_, Result<T, WriteCause>>,
            publication: impl FnOnce(&T) -> Publication + Send,
        ) -> Result<T, WriteCause> {
            self.world.call(format!("commit:{}", thread_ids.join(",")));
            let committed = self.with_transaction(transaction).await?;
            let event_store = layer_base(Arc::new(self.world.clone()));
            publication(&committed)
                .deliver(&self.world, &event_store)
                .await;
            Ok(committed)
        }

        async fn with_transaction<T: Send>(
            &self,
            transaction: BoxFuture<'_, Result<T, WriteCause>>,
        ) -> Result<T, WriteCause> {
            self.sql("BEGIN");
            let result = transaction.await;
            self.sql(if result.is_ok() { "COMMIT" } else { "ROLLBACK" });
            result
        }

        fn count_batch_events(&self, count: usize) {
            self.world.call(format!("count:{count}"));
        }

        async fn guard_user_input_cancellations(
            &self,
            events: Vec<Value>,
        ) -> Result<Vec<Value>, WriteCause> {
            self.world.call("guard");
            Ok(events)
        }

        async fn normalize_events(&self, events: Vec<Value>) -> Result<Vec<Value>, WriteCause> {
            Ok(events)
        }

        async fn apply_stored_events(&self, stored_events: &[Value]) -> Result<(), WriteCause> {
            for stored in stored_events {
                let event = &stored["event"];
                let deleted_at = event["payload"]["deletedAt"].as_str();
                lock(&self.connection).execute(
                    "INSERT OR REPLACE INTO orchestration_v2_projection_threads VALUES (?1, ?2)",
                    params![event["threadId"].as_str(), deleted_at],
                )?;
            }
            Ok(())
        }

        async fn update_delegated_completion_only(
            &self,
            events: Vec<Value>,
            includes_run: impl Fn(&str) -> bool + Send + Sync,
        ) -> Result<Vec<Value>, WriteCause> {
            self.world.call(format!(
                "delegated:{}:{}",
                includes_run("run"),
                includes_run("other")
            ));
            Ok(events)
        }

        async fn apply_project_event(&self, _: &Value) -> Result<(), WriteCause> {
            self.world.call("apply-project");
            Ok(())
        }

        fn encode_provider_thread_payload(&self, payload: &Value) -> Result<String, WriteCause> {
            Ok(payload.to_string())
        }
        fn encode_turn_item_payload(&self, payload: &Value) -> Result<String, WriteCause> {
            Ok(payload.to_string())
        }
        fn encode_subagent_payload(&self, payload: &Value) -> Result<String, WriteCause> {
            Ok(payload.to_string())
        }
    }

    fn sink() -> (EventSinkWrites<TestContext>, World) {
        let connection = Connection::open_in_memory().unwrap();
        connection
            .execute_batch(
                "CREATE TABLE orchestration_command_receipts (
                   command_id TEXT PRIMARY KEY, aggregate_kind TEXT NOT NULL,
                   aggregate_id TEXT NOT NULL, command_type TEXT NOT NULL,
                   accepted_at TEXT NOT NULL, result_sequence INTEGER NOT NULL,
                   status TEXT NOT NULL, error TEXT);
                 CREATE TABLE orchestration_v2_projection_threads (
                   thread_id TEXT PRIMARY KEY, deleted_at TEXT);
                 CREATE TABLE orchestration_v2_projection_runs (
                   run_id TEXT PRIMARY KEY, thread_id TEXT, status TEXT, payload_json TEXT);
                 CREATE TABLE orchestration_v2_projection_provider_threads (
                   provider_thread_id TEXT PRIMARY KEY, driver TEXT, provider_instance_id TEXT,
                   thread_id TEXT, last_run_ordinal INTEGER, payload_json TEXT);
                 CREATE TABLE orchestration_v2_projection_turn_items (
                   turn_item_id TEXT PRIMARY KEY, thread_id TEXT, payload_json TEXT);
                 CREATE TABLE orchestration_v2_projection_subagents (
                   subagent_id TEXT PRIMARY KEY, payload_json TEXT);",
            )
            .unwrap();
        let connection = Arc::new(Mutex::new(connection));
        let world = World::default();
        let sink = EventSinkWrites {
            context: TestContext {
                world: world.clone(),
                connection: Arc::clone(&connection),
            },
            connection,
            event_store: Arc::new(layer_base(Arc::new(world.clone()))),
            effect_outbox: Arc::new(world.clone()),
        };
        (sink, world)
    }

    fn event(kind: &str, thread_id: &str, payload: Value) -> Value {
        json!({
            "id": format!("{thread_id}-{kind}"), "type": kind, "threadId": thread_id,
            "occurredAt": NOW, "payload": payload,
        })
    }

    fn effect() -> PendingOrchestrationEffectV2 {
        PendingOrchestrationEffectV2 {
            id: "effect".to_owned(),
            command_id: "command".to_owned(),
            thread_id: "thread".to_owned(),
            request: OrchestrationEffectRequestV2::TerminalCleanup,
            available_at: None,
        }
    }

    fn command(command_type: &str, events: Vec<Value>) -> CommitCommandInput {
        CommitCommandInput {
            command_id: "command".to_owned(),
            thread_id: "thread".to_owned(),
            command_type: command_type.to_owned(),
            accepted_at: NOW.to_owned(),
            events,
            ..Default::default()
        }
    }

    async fn write(sink: &EventSinkWrites<TestContext>, event: Value) {
        let input = WriteWithEffectsInput {
            events: vec![event],
            ..Default::default()
        };
        sink.write_effect(input).await.unwrap();
    }

    // EventSink.test.ts
    #[tokio::test]
    async fn rejects_a_planned_fork_whose_source_was_deleted_before_it_committed() {
        let (sink, world) = sink();
        write(&sink, event("thread.created", "fork-source", json!({}))).await;
        let forked_from = json!({ "type": "run", "threadId": "fork-source", "runId": "run" });
        let planned_fork = command(
            "thread.fork",
            vec![event(
                "thread.created",
                "thread",
                json!({ "forkedFrom": forked_from }),
            )],
        );
        write(
            &sink,
            event("thread.deleted", "fork-source", json!({ "deletedAt": NOW })),
        )
        .await;
        let rejected = sink
            .commit_command_effect(planned_fork.clone())
            .await
            .unwrap();
        assert_eq!(rejected.receipt.status, CommandReceiptV2Status::Rejected);
        assert_eq!(rejected.receipt.result_sequence, 2);
        assert_eq!(
            rejected.receipt.error.as_deref(),
            Some("Cannot fork a missing or deleted thread.")
        );
        assert!(!rejected.committed);
        let replayed = sink.commit_command_effect(planned_fork).await.unwrap();
        assert_eq!(replayed.receipt, rejected.receipt);
        assert!(!replayed.committed);
        assert_eq!(world.log.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn rejects_reusing_a_deleted_thread_id_and_replays_the_rejection() {
        let (sink, world) = sink();
        lock(&sink.connection)
            .execute(
                "INSERT INTO orchestration_v2_projection_threads (thread_id, deleted_at) VALUES (?1, ?2)",
                ["thread", "2026-05-01T00:00:00.000Z"],
            )
            .unwrap();
        let input = command(
            "thread.create",
            vec![event("thread.created", "thread", json!({}))],
        );
        let result = sink.commit_command_effect(input.clone()).await.unwrap();
        assert!(!result.committed);
        assert_eq!(result.receipt.status, CommandReceiptV2Status::Rejected);
        assert_eq!(
            result.receipt.error.as_deref(),
            Some("Thread thread already exists. Use a new thread id.")
        );
        assert!(result.stored_events.is_empty());
        assert_eq!(world.take_calls(), ["commit:thread,thread"]);
        let replay = sink.commit_command_effect(input).await.unwrap();
        assert_eq!(replay, result);
        assert_eq!(world.take_calls(), ["commit:thread,thread"]);
    }

    #[tokio::test]
    async fn commits_a_command_once_and_replays_its_result() {
        let (sink, world) = sink();
        let mut input = command(
            "thread.create",
            vec![event("thread.created", "thread", json!({}))],
        );
        input.effects = vec![effect()];
        input.cancel_unsettled_effects = Some(CancelUnsettledEffects {
            effect_types: vec!["terminal.cleanup".to_owned()],
            reason: "stopped".to_owned(),
        });
        input.update_delegated_completion_only_run_id = Some("run".to_owned());
        let committed = sink.commit_command_effect(input.clone()).await.unwrap();
        assert!(committed.committed);
        assert_eq!(committed.receipt.result_sequence, 1);
        assert_eq!(committed.cancelled_effect_count, 1);
        assert_eq!(
            world.take_calls(),
            [
                "commit:thread,thread",
                "delegated:true:false",
                "enqueue:1",
                "cancel:thread:[\"terminal.cleanup\"]:stopped",
                "signal:1",
                "notify:1",
                "publish:1",
            ]
        );
        let replayed = sink.commit_command_effect(input).await.unwrap();
        assert!(!replayed.committed);
        assert_eq!(replayed.receipt, committed.receipt);
        assert_eq!(replayed.stored_events, committed.stored_events);
        assert_eq!(world.take_calls(), ["commit:thread,thread"]);
    }

    #[tokio::test]
    async fn a_command_without_events_needs_an_effect() {
        let (sink, world) = sink();
        let error = sink
            .commit_command_effect(command("run.interrupt", Vec::new()))
            .await
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "Command command produced no orchestration events."
        );
        // The failed transaction released the command id.
        write(&sink, event("thread.created", "thread", json!({}))).await;
        world.take_calls();
        let mut input = command("run.interrupt", Vec::new());
        input.effects = vec![effect()];
        let committed = sink.commit_command_effect(input).await.unwrap();
        assert!(committed.committed);
        assert_eq!(committed.receipt.result_sequence, 1);
    }

    #[tokio::test]
    async fn writes_nothing_when_another_thread_owns_the_native_session() {
        let (sink, world) = sink();
        sink.context.sql(
            "INSERT INTO orchestration_v2_projection_provider_threads VALUES
               ('p', 'codex', 'codex', 'owner', 1, '{\"nativeThreadRef\":{\"nativeId\":\"n\"}}')",
        );
        for (app_thread_id, native_id, written) in [
            (Some("other"), Some("n"), 0),
            (None, Some("n"), 0),
            (Some("owner"), Some("n"), 1),
            (Some("other"), Some("m"), 1),
            (Some("other"), None, 1),
        ] {
            let input = WriteWithEffectsInput {
                unless_native_thread_owned: Some(UnlessNativeThreadOwned {
                    driver: "codex".to_owned(),
                    provider_instance_id: "codex".to_owned(),
                    app_thread_id: app_thread_id.map(str::to_owned),
                    native_thread_ref: native_id.map(|id| NativeThreadRef {
                        native_id: Some(id.to_owned()),
                    }),
                }),
                guard_pending_user_input_cancellations: true,
                events: vec![event("thread.created", "other", json!({}))],
                ..Default::default()
            };
            world.take_calls();
            assert_eq!(sink.write_effect(input).await.unwrap().len(), written);
            assert_eq!(
                world.take_calls().contains(&"guard".to_owned()),
                written == 1
            );
        }
    }

    #[tokio::test]
    async fn writes_only_while_the_run_is_current() {
        let (sink, _) = sink();
        sink.context.sql(
            "INSERT INTO orchestration_v2_projection_runs VALUES
               ('run', 'thread', 'running', '{\"activeAttemptId\":\"attempt\"}');
             INSERT INTO orchestration_v2_projection_turn_items VALUES ('request', 'thread', '{}')",
        );
        let input = WriteIfRunCurrentInput {
            thread_id: "thread".to_owned(),
            run_id: "run".to_owned(),
            active_attempt_id: "attempt".to_owned(),
            expected_status: "running".to_owned(),
            events: vec![event("run.updated", "thread", json!({ "id": "run" }))],
            effects: vec![effect()],
            ..Default::default()
        };
        let committed = async |input: &WriteIfRunCurrentInput| {
            let result = sink.write_if_run_current_effect(input.clone()).await;
            let result = result.unwrap();
            assert_eq!(result.stored_events.len(), usize::from(result.committed));
            result.committed
        };
        assert!(committed(&input).await);
        let mut stale = input.clone();
        stale.expected_status = "completed".to_owned();
        assert!(!committed(&stale).await);
        let mut stale = input.clone();
        stale.active_attempt_id = "older".to_owned();
        assert!(!committed(&stale).await);
        let mut stale = input.clone();
        stale.thread_id = "other".to_owned();
        assert!(!committed(&stale).await);

        let mut interrupted = input;
        interrupted.unless_interrupt_requested = Some(UnlessInterruptRequested {
            request_id: "request".to_owned(),
            result_id: "result".to_owned(),
        });
        assert!(!committed(&interrupted).await);
        sink.context.sql(
            "INSERT INTO orchestration_v2_projection_turn_items VALUES ('result', 'thread', '{}')",
        );
        assert!(committed(&interrupted).await);
    }

    #[tokio::test]
    async fn writes_only_for_the_provider_thread_owner() {
        let (sink, _) = sink();
        sink.context.sql(
            "INSERT INTO orchestration_v2_projection_runs VALUES
               ('run', 'thread', 'running', '{\"activeAttemptId\":\"attempt\"}');
             INSERT INTO orchestration_v2_projection_provider_threads VALUES
               ('p', 'codex', 'codex', 'thread', 2, '{}')",
        );
        for (attempt, ordinal, committed) in [
            ("attempt", 2, true),
            ("attempt", 1, false),
            ("older", 2, false),
        ] {
            let input = WriteIfProviderThreadOwnerInput {
                provider_thread_id: "p".to_owned(),
                run_id: "run".to_owned(),
                active_attempt_id: attempt.to_owned(),
                expected_last_run_ordinal: ordinal,
                events: vec![event("node.updated", "thread", json!({}))],
                ..Default::default()
            };
            let result = sink.write_if_provider_thread_owner_effect(input).await;
            assert_eq!(result.unwrap().committed, committed);
        }
    }

    #[tokio::test]
    async fn writes_only_while_the_stored_payload_is_unchanged() {
        let (sink, _) = sink();
        let stored = json!({ "id": "x", "status": "running" });
        sink.context.sql(&format!(
            "INSERT INTO orchestration_v2_projection_provider_threads (provider_thread_id, payload_json)
               VALUES ('x', '{stored}');
             INSERT INTO orchestration_v2_projection_turn_items VALUES ('x', 'thread', '{stored}');
             INSERT INTO orchestration_v2_projection_subagents VALUES ('x', '{stored}')"
        ));
        // Half an emoji, which the read behind `expected` gave as U+FFFD.
        let cut = r#"{"id":"cut","title":"\ud83d"}"#;
        sink.context.sql(&format!(
            "INSERT INTO orchestration_v2_projection_provider_threads (provider_thread_id, payload_json)
               VALUES ('cut', '{cut}');
             INSERT INTO orchestration_v2_projection_turn_items VALUES ('cut', 'thread', '{cut}');
             INSERT INTO orchestration_v2_projection_subagents VALUES ('cut', '{cut}')"
        ));
        for (expected, committed) in [
            (stored, true),
            (json!({ "id": "x", "status": "completed" }), false),
            (json!({ "id": "missing" }), false),
            (json!({ "id": "cut", "title": "\u{fffd}" }), true),
            (json!({ "id": "cut", "title": "\u{fffd}\u{fffd}" }), false),
        ] {
            let input = WriteIfUnchangedInput {
                expected,
                events: vec![event("node.updated", "thread", json!({}))],
            };
            let results = [
                sink.write_if_provider_thread_unchanged_effect(input.clone())
                    .await,
                sink.write_if_turn_item_unchanged_effect(input.clone())
                    .await,
                sink.write_if_subagent_unchanged_effect(input).await,
            ];
            for result in results {
                assert_eq!(result.unwrap().committed, committed);
            }
        }
    }

    #[tokio::test]
    async fn keeps_the_first_receipt_of_a_rejected_command() {
        let (sink, _) = sink();
        let mut input = CommitRejectedCommandInput {
            command_id: "command".to_owned(),
            thread_id: "thread".to_owned(),
            command_type: "run.start".to_owned(),
            rejected_at: NOW.to_owned(),
            error: "first".to_owned(),
        };
        let first = sink
            .commit_rejected_command_effect(input.clone())
            .await
            .unwrap();
        assert_eq!(first.status, CommandReceiptV2Status::Rejected);
        input.error = "second".to_owned();
        let second = sink.commit_rejected_command_effect(input).await.unwrap();
        assert_eq!(second, first);
    }

    #[tokio::test]
    async fn commits_a_project_command_once() {
        let (sink, world) = sink();
        let input = CommitProjectCommandInput {
            command_id: "command".to_owned(),
            project_id: "project".to_owned(),
            command_type: "project.create".to_owned(),
            accepted_at: NOW.to_owned(),
            event: json!({ "type": "project.created" }),
        };
        let first = sink
            .commit_project_command_effect(input.clone())
            .await
            .unwrap();
        assert!(first.committed);
        assert_eq!(first.receipt.result_sequence, 1);
        assert_eq!(
            world.take_calls(),
            ["commit:", "apply-project", "publish:1"]
        );
        let replayed = sink
            .commit_project_command_effect(input.clone())
            .await
            .unwrap();
        assert!(!replayed.committed);
        assert_eq!(replayed.receipt, first.receipt);

        let rejected = CommitRejectedCommandInput {
            command_id: "thread-command".to_owned(),
            thread_id: "thread".to_owned(),
            rejected_at: NOW.to_owned(),
            ..Default::default()
        };
        sink.commit_rejected_command_effect(rejected).await.unwrap();
        let mut reused = input;
        reused.command_id = "thread-command".to_owned();
        let error = sink.commit_project_command_effect(reused).await;
        assert_eq!(
            error.unwrap_err().to_string(),
            "Command thread-command was already used by a thread command."
        );
    }

    #[tokio::test]
    async fn keeps_the_first_receipt_of_a_rejected_project_command() {
        let (sink, _) = sink();
        let mut input = CommitRejectedProjectCommandInput {
            command_id: "command".to_owned(),
            project_id: "project".to_owned(),
            command_type: "project.create".to_owned(),
            rejected_at: NOW.to_owned(),
            error: "first".to_owned(),
        };
        let first = sink
            .commit_rejected_project_command_effect(input.clone())
            .await
            .unwrap();
        assert_eq!(first.status, CommandReceiptV2Status::Rejected);
        assert_eq!(first.error.as_deref(), Some("first"));
        input.error = "second".to_owned();
        let second = sink.commit_rejected_project_command_effect(input).await;
        assert_eq!(second.unwrap(), first);
    }
}

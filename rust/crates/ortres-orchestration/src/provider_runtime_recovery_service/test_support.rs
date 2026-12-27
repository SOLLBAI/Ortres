//! One fake for the three stores that the recovery reads and writes.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use ortres_store::control_reads::{ProjectionStoreThreadNotFoundError, ProjectionStoreV2Error};
use ortres_store::recovery_thread_ids::RecoveryKind;
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::Value;

use super::inputs::{RecoveryEvents, RecoveryOutbox, RecoveryProjections};
use super::{ProviderRuntimeRecoveryService, ProviderRuntimeRecoveryServices, layer};
use crate::effect_outbox::{
    EffectOutboxError, EffectOutboxV2Shape, OrchestrationEffectRequestV2,
    OrchestrationEffectStatusV2, OrchestrationEffectV2, PendingOrchestrationEffectV2,
};
use crate::effect_worker::test_support::{FakeSettings, records};
use crate::event_sink::EventSinkWriteError;
use crate::event_sink::write_effect::{CommitCommandInput, WriteCause, WriteWithEffectsInput};
use crate::sql_client::SqlClient;

/// 2026-10-03T12:00:00.000Z
pub(super) const NOW: i64 = 1_791_028_800_000;
pub(super) const NOW_ISO: &str = "2026-10-03T12:00:00.000Z";

type Read = dyn Fn(&str) -> Result<ThreadRecords, ProjectionStoreV2Error> + Send + Sync;
type OnCommit = dyn Fn(&CommitCommandInput) -> Result<usize, EventSinkWriteError> + Send + Sync;
type OnWrite = dyn Fn(&WriteWithEffectsInput) -> Result<(), EventSinkWriteError> + Send + Sync;

/// What the recovery wrote and called, in order.
#[derive(Default)]
struct Log {
    commits: Vec<CommitCommandInput>,
    writes: Vec<WriteWithEffectsInput>,
    calls: Vec<String>,
}

/// `Layer.mock` of the projection store, the event sink and the outbox. A test sets the fields it
/// needs before it wraps the store in an `Arc`.
pub(super) struct FakeStore {
    /// The answer of `getRecoveryThreadIds`.
    pub(super) thread_ids: Vec<String>,
    /// `getRuntimeRecoveryProjection`.
    pub(super) read: Box<Read>,
    /// `getThreadRecords`; `None` answers what `read` does. Both only give the turn items of the
    /// asked types and runs.
    pub(super) records: Option<Box<Read>>,
    /// `getMessagesById` finds among these.
    pub(super) messages: Vec<Value>,
    /// Sees each `commitCommand`, and answers `cancelledEffectCount`.
    pub(super) on_commit: Box<OnCommit>,
    pub(super) on_write: Box<OnWrite>,
    /// The outbox rows that `get` and `listByCommandId` find by their ids.
    pub(super) effects: Vec<OrchestrationEffectV2>,
    /// What `cancelUnsettled` answers.
    pub(super) cancelled: Vec<String>,
    /// `reconcileAfterProcessLoss`: `(requeued, cancelled)`.
    pub(super) reconciled: (u64, u64),
    /// Whether the transaction of `withProviderBatch` cannot commit.
    pub(super) batch_fails: bool,
    log: Mutex<Log>,
}

impl FakeStore {
    /// Every thread of `thread_ids` reads as `read` says.
    pub(super) fn reading(
        thread_ids: &[&str],
        read: impl Fn(&str) -> Result<ThreadRecords, ProjectionStoreV2Error> + Send + Sync + 'static,
    ) -> Self {
        Self {
            thread_ids: thread_ids.iter().map(|id| (*id).to_owned()).collect(),
            read: Box::new(read),
            records: None,
            messages: Vec::new(),
            on_commit: Box::new(|_| Ok(0)),
            on_write: Box::new(|_| Ok(())),
            effects: Vec::new(),
            cancelled: Vec::new(),
            reconciled: (0, 0),
            batch_fails: false,
            log: Mutex::default(),
        }
    }

    /// One thread, whose messages are also the ones `getMessagesById` finds.
    pub(super) fn of(projection: &Value) -> Self {
        let projection = records(projection);
        let messages = projection.messages.clone();
        let thread_id = projection.thread["id"].as_str().unwrap().to_owned();
        let store = Self::reading(&[&thread_id], move |_| Ok(projection.clone()));
        Self { messages, ..store }
    }

    pub(super) fn commits(&self) -> Vec<CommitCommandInput> {
        self.log.lock().unwrap().commits.clone()
    }

    /// The input of the only `commitCommand`.
    pub(super) fn commit(&self) -> CommitCommandInput {
        let mut commits = self.commits();
        assert_eq!(commits.len(), 1);
        commits.remove(0)
    }

    pub(super) fn writes(&self) -> Vec<WriteWithEffectsInput> {
        self.log.lock().unwrap().writes.clone()
    }

    /// `ids <kind> <include> <exclude>`, `begin`, `rollback`, `commit <thread>`, `cancel <thread>`,
    /// `signal <ids>`, `reopen <id>`, `write <events> <effects>` and `drain`, in order.
    pub(super) fn calls(&self) -> Vec<String> {
        self.log.lock().unwrap().calls.clone()
    }

    fn call(&self, call: String) {
        self.log.lock().unwrap().calls.push(call);
    }
}

/// The recovery over `store`, with the given server settings and the clock at [`NOW`].
pub(super) fn recovery(store: &Arc<FakeStore>, settings: Value) -> ProviderRuntimeRecoveryService {
    layer(ProviderRuntimeRecoveryServices {
        settings: Arc::new(FakeSettings::of(settings)),
        projections: store.clone(),
        event_sink: store.clone(),
        outbox: store.clone(),
        now: Arc::new(|| NOW),
    })
}

/// A stored outbox row.
pub(super) fn stored_effect(
    id: &str,
    command_id: &str,
    request: OrchestrationEffectRequestV2,
    status: OrchestrationEffectStatusV2,
    attempt_count: i64,
) -> OrchestrationEffectV2 {
    OrchestrationEffectV2 {
        id: id.to_owned(),
        command_id: command_id.to_owned(),
        thread_id: "thread:stored-effect".to_owned(),
        request,
        status,
        attempt_count,
        available_at: NOW_ISO.to_owned(),
        lease_owner: None,
        created_at: NOW_ISO.to_owned(),
        updated_at: NOW_ISO.to_owned(),
        completed_at: None,
        last_error: None,
    }
}

/// The payloads of the events of one type.
pub(super) fn payloads<'a>(events: &'a [Value], kind: &str) -> Vec<&'a Value> {
    let of_kind = events.iter().filter(|event| event["type"] == kind);
    of_kind.map(|event| &event["payload"]).collect()
}

/// The requests of pending effects.
pub(super) fn requests(
    effects: &[PendingOrchestrationEffectV2],
) -> Vec<OrchestrationEffectRequestV2> {
    effects
        .iter()
        .map(|effect| effect.request.clone())
        .collect()
}

/// `{ type: "provider-runtime.continue", sourceRunId, processLossCount }`.
pub(super) fn continue_request(
    source_run_id: &str,
    process_loss_count: i64,
) -> OrchestrationEffectRequestV2 {
    OrchestrationEffectRequestV2::ProviderRuntimeContinue {
        source_run_id: source_run_id.to_owned(),
        process_loss_count: Some(process_loss_count),
        cause: None,
    }
}

/// The reads of a database in which one thread cannot be recovered.
pub(crate) struct BrokenThread {
    pub(crate) sql: SqlClient,
    pub(crate) thread_id: Option<String>,
}

impl RecoveryProjections for BrokenThread {
    fn get_recovery_thread_ids(
        &self,
        kind: RecoveryKind,
        include: Option<Vec<String>>,
        exclude: Option<Vec<String>>,
    ) -> BoxFuture<'_, Result<Vec<String>, ProjectionStoreV2Error>> {
        self.sql.get_recovery_thread_ids(kind, include, exclude)
    }

    fn get_runtime_recovery_projection<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<ThreadRecords, ProjectionStoreV2Error>> {
        if self.thread_id.as_deref() == Some(thread_id) {
            return Box::pin(async move { Err(not_found(thread_id)) });
        }
        self.sql.get_runtime_recovery_projection(thread_id)
    }

    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, ProjectionStoreV2Error>> {
        self.sql.get_thread_records(thread_id, fields, filter)
    }

    fn get_messages_by_id<'a>(
        &'a self,
        thread_id: &'a str,
        message_ids: Vec<String>,
    ) -> BoxFuture<'a, Result<HashMap<String, Value>, ProjectionStoreV2Error>> {
        self.sql.get_messages_by_id(thread_id, message_ids)
    }
}

pub(super) fn not_found(thread_id: &str) -> ProjectionStoreV2Error {
    ProjectionStoreV2Error::ThreadNotFound(ProjectionStoreThreadNotFoundError {
        thread_id: thread_id.to_owned(),
    })
}

impl RecoveryProjections for FakeStore {
    fn get_recovery_thread_ids(
        &self,
        kind: RecoveryKind,
        include: Option<Vec<String>>,
        exclude: Option<Vec<String>>,
    ) -> BoxFuture<'_, Result<Vec<String>, ProjectionStoreV2Error>> {
        self.call(format!("ids {} {include:?} {exclude:?}", kind.as_str()));
        Box::pin(async { Ok(self.thread_ids.clone()) })
    }

    fn get_runtime_recovery_projection<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<ThreadRecords, ProjectionStoreV2Error>> {
        Box::pin(async move { (self.read)(thread_id) })
    }

    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        _fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, ProjectionStoreV2Error>> {
        Box::pin(async move {
            let mut records = self.records.as_ref().unwrap_or(&self.read)(thread_id)?;
            records.turn_items.retain(|item| {
                let of_type = filter.turn_item_types.as_ref().is_none_or(|types| {
                    item["type"]
                        .as_str()
                        .is_some_and(|kind| types.iter().any(|other| other == kind))
                });
                let of_run = filter.turn_item_run_ids.as_ref().is_none_or(|run_ids| {
                    run_ids
                        .iter()
                        .any(|id| id.as_deref() == item["runId"].as_str())
                });
                of_type && of_run
            });
            Ok(records)
        })
    }

    fn get_messages_by_id<'a>(
        &'a self,
        _thread_id: &'a str,
        message_ids: Vec<String>,
    ) -> BoxFuture<'a, Result<HashMap<String, Value>, ProjectionStoreV2Error>> {
        Box::pin(async move {
            let by_id = |id: String| {
                let message = self.messages.iter().find(|message| message["id"] == *id)?;
                Some((id, message.clone()))
            };
            Ok(message_ids.into_iter().filter_map(by_id).collect())
        })
    }
}

impl RecoveryEvents for FakeStore {
    fn commit_command(
        &self,
        input: CommitCommandInput,
    ) -> BoxFuture<'_, Result<usize, EventSinkWriteError>> {
        Box::pin(async move {
            let cancelled = (self.on_commit)(&input)?;
            self.call(format!("commit {}", input.thread_id));
            self.log.lock().unwrap().commits.push(input);
            Ok(cancelled)
        })
    }

    fn write_with_effects(
        &self,
        input: WriteWithEffectsInput,
    ) -> BoxFuture<'_, Result<(), EventSinkWriteError>> {
        Box::pin(async move {
            (self.on_write)(&input)?;
            self.call(format!(
                "write {} {}",
                input.events.len(),
                input.effects.len()
            ));
            self.log.lock().unwrap().writes.push(input);
            Ok(())
        })
    }

    fn with_provider_batch<'a>(
        &'a self,
        work: BoxFuture<'a, Result<(), WriteCause>>,
    ) -> BoxFuture<'a, Result<(), WriteCause>> {
        Box::pin(async move {
            let (commits, writes) = (self.commits().len(), self.writes().len());
            self.call("begin".to_owned());
            let mut result = work.await;
            if self.batch_fails {
                result = result.and(Err("disk full".into()));
            }
            if result.is_err() {
                let mut log = self.log.lock().unwrap();
                log.commits.truncate(commits);
                log.writes.truncate(writes);
                log.calls.push("rollback".to_owned());
            }
            result
        })
    }
}

impl RecoveryOutbox for FakeStore {
    fn reopen_settled(
        &self,
        effect: PendingOrchestrationEffectV2,
    ) -> BoxFuture<'_, Result<(), EffectOutboxError>> {
        self.call(format!("reopen {}", effect.id));
        Box::pin(async { Ok(()) })
    }
}

impl EffectOutboxV2Shape for FakeStore {
    fn await_available(&self) -> BoxFuture<'_, ()> {
        panic!("unused awaitAvailable")
    }

    fn notify_available(&self, _: Option<u64>) -> BoxFuture<'_, ()> {
        panic!("unused notifyAvailable")
    }

    fn enqueue(
        &self,
        _: Vec<PendingOrchestrationEffectV2>,
    ) -> BoxFuture<'_, Result<(), EffectOutboxError>> {
        panic!("unused enqueue")
    }

    fn get(
        &self,
        effect_id: String,
    ) -> BoxFuture<'_, Result<Option<OrchestrationEffectV2>, EffectOutboxError>> {
        let found = self.effects.iter().find(|effect| effect.id == effect_id);
        Box::pin(async move { Ok(found.cloned()) })
    }

    fn list_by_command_id(
        &self,
        command_id: String,
    ) -> BoxFuture<'_, Result<Vec<OrchestrationEffectV2>, EffectOutboxError>> {
        let of_command = |effect: &&OrchestrationEffectV2| effect.command_id == command_id;
        let found = self.effects.iter().filter(of_command).cloned().collect();
        Box::pin(async move { Ok(found) })
    }

    fn first_steer(
        &self,
        _: String,
        _: String,
    ) -> BoxFuture<'_, Result<Option<OrchestrationEffectV2>, EffectOutboxError>> {
        panic!("unused firstSteer")
    }

    fn cancel_unsettled(
        &self,
        thread_id: String,
        _effect_types: Vec<String>,
        _reason: String,
    ) -> BoxFuture<'_, Result<Vec<String>, EffectOutboxError>> {
        self.call(format!("cancel {thread_id}"));
        Box::pin(async { Ok(self.cancelled.clone()) })
    }

    fn signal_cancellations(&self, effect_ids: Vec<String>) -> BoxFuture<'_, ()> {
        self.call(format!("signal {}", effect_ids.join(" ")));
        Box::pin(async {})
    }

    fn await_cancellation(&self, _: String) -> BoxFuture<'_, ()> {
        panic!("unused awaitCancellation")
    }

    fn clear_cancellation(&self, _: String) -> BoxFuture<'_, ()> {
        panic!("unused clearCancellation")
    }

    fn await_settled(&self, _: String) -> BoxFuture<'_, Result<(), EffectOutboxError>> {
        panic!("unused awaitSettled")
    }

    fn reconcile_after_process_loss(&self) -> BoxFuture<'_, Result<(u64, u64), EffectOutboxError>> {
        self.call("drain".to_owned());
        Box::pin(async { Ok(self.reconciled) })
    }

    fn claim_next(
        &self,
        _: String,
        _: Option<bool>,
        _: Option<u32>,
    ) -> BoxFuture<'_, Result<Option<OrchestrationEffectV2>, EffectOutboxError>> {
        panic!("unused claimNext")
    }

    fn next_claimable_at(
        &self,
        _: Option<u32>,
    ) -> BoxFuture<'_, Result<Option<String>, EffectOutboxError>> {
        panic!("unused nextClaimableAt")
    }

    fn succeed(&self, _: String, _: String) -> BoxFuture<'_, Result<bool, EffectOutboxError>> {
        panic!("unused succeed")
    }

    fn retry(
        &self,
        _: String,
        _: String,
        _: String,
        _: i64,
    ) -> BoxFuture<'_, Result<bool, EffectOutboxError>> {
        panic!("unused retry")
    }

    fn fail(
        &self,
        _: String,
        _: String,
        _: String,
    ) -> BoxFuture<'_, Result<bool, EffectOutboxError>> {
        panic!("unused fail")
    }

    fn prune_settled(&self) -> BoxFuture<'_, Result<u64, EffectOutboxError>> {
        panic!("unused pruneSettled")
    }
}

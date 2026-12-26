#![allow(clippy::unwrap_used)]

//! An event sink on a migrated in-memory database, and stand-ins that pause its stores.

use std::borrow::Borrow;
use std::sync::Arc;

use futures::future::BoxFuture;
use futures::stream::{self, BoxStream, StreamExt};
use ortres_store::thread_pull_requests::{ChangeRequestHosts, ChangeRequestLink};
use rusqlite::Connection;
use serde_json::{Value, json};
use tokio::sync::Notify;

use super::sql_context::{EventSinkOptions, SqlEventSink, layer};
use super::write_effect::WriteWithEffectsInput;
use crate::effect_outbox::{
    EffectOutboxError, EffectOutboxV2Shape, OrchestrationEffectRequestV2, OrchestrationEffectV2,
    PendingOrchestrationEffectV2,
};
use crate::event_store::{
    ApplicationProjectEvent, ApplicationStoredEvent, EventStoreV2Error, EventStoreV2Shape,
    OrchestrationV2DomainEvent, OrchestrationV2StoredEvent, UnsequencedProjectEvent,
};
use crate::sql_client::SqlClient;

pub(super) const NOW: &str = "2026-10-06T14:00:00.000Z";

pub(crate) struct NoHosts;

impl ChangeRequestHosts for NoHosts {
    fn parse_change_request_url(&self, _url: &str) -> Option<ChangeRequestLink> {
        None
    }

    fn canonical_repository_key(&self, key: &str) -> String {
        key.to_owned()
    }

    fn has_repository_key(&self, _key: &str) -> bool {
        false
    }
}

/// The schema and rows Node's migrations leave behind.
pub(crate) fn database() -> Connection {
    let schema: Value = serde_json::from_str(include_str!(
        "../../../../fixtures/golden/orchestration_writes/schema.json"
    ))
    .unwrap();
    let connection = Connection::open_in_memory().unwrap();
    for statement in schema["statements"].as_array().unwrap() {
        connection
            .execute_batch(statement.as_str().unwrap())
            .unwrap();
    }
    for (table, rows) in schema["rows"].as_object().unwrap() {
        if table.starts_with("orchestration_v2_message_search") {
            continue;
        }
        for cells in rows.as_object().unwrap().values() {
            let cells: Vec<_> = (cells.as_array().unwrap().iter())
                .map(|cell| cell.as_str().unwrap())
                .collect();
            let insert = format!("INSERT INTO \"{table}\" VALUES ({})", cells.join(", "));
            connection.execute_batch(&insert).unwrap();
        }
    }
    connection
}

pub(super) fn sink() -> SqlEventSink {
    layer(
        SqlClient::new(database()),
        EventSinkOptions {
            hosts: Arc::new(NoHosts),
            now: Arc::new(|| 1_791_295_200_000),
            batch_provider_commits: true,
            is_viewed: Arc::new(|_| false),
        },
    )
}

pub(super) fn execute(sink: &SqlEventSink, statements: &str) {
    let connection = sink.writes.connection.lock().unwrap();
    connection.execute_batch(statements).unwrap();
}

pub(super) fn event(id: &str, event_type: &str, thread_id: &str, payload: Value) -> Value {
    json!({
        "id": id,
        "type": event_type,
        "threadId": thread_id,
        "occurredAt": NOW,
        "payload": payload,
    })
}

pub(super) fn thread(id: &str) -> Value {
    json!({
        "createdBy": "user",
        "creationSource": "web",
        "id": id,
        "projectId": "project",
        "title": "Thread",
        "providerInstanceId": "codex",
        "modelSelection": { "instanceId": "codex", "model": "gpt-5" },
        "runtimeMode": "full-access",
        "interactionMode": "default",
        "branch": null,
        "worktreePath": null,
        "activeProviderThreadId": null,
        "lineage": { "parentThreadId": null, "relationshipToParent": null, "rootThreadId": id },
        "forkedFrom": null,
        "createdAt": NOW,
        "updatedAt": NOW,
        "archivedAt": null,
        "settledOverride": null,
        "settledAt": null,
        "lastVisitedAt": null,
        "deletedAt": null,
    })
}

/// `threadCreatedEvent`.
pub(super) fn created(id: &str, thread_id: &str) -> Value {
    event(id, "thread.created", thread_id, thread(thread_id))
}

/// `thread.metadata-updated` events that each give the thread a new title.
pub(super) fn retitled(id: &str, thread_id: &str, count: usize) -> Vec<Value> {
    (0..count)
        .map(|index| {
            let mut payload = thread(thread_id);
            payload["title"] = json!(format!("Updated {index}"));
            let id = format!("{id}:{index}");
            event(&id, "thread.metadata-updated", thread_id, payload)
        })
        .collect()
}

pub(super) fn run(thread_id: &str, id: &str, status: &str) -> Value {
    json!({
        "id": id,
        "threadId": thread_id,
        "ordinal": 1,
        "providerInstanceId": "codex",
        "modelSelection": { "instanceId": "codex", "model": "gpt-5" },
        "providerThreadId": null,
        "userMessageId": format!("message:{id}"),
        "rootNodeId": null,
        "activeAttemptId": null,
        "status": status,
        "queuePosition": null,
        "requestedAt": NOW,
        "startedAt": NOW,
        "completedAt": if status == "running" { None } else { Some(NOW) },
        "checkpointId": null,
        "contextHandoffId": null,
    })
}

pub(super) fn provider_thread(id: &str, app_thread_id: &str) -> Value {
    json!({
        "id": id,
        "driver": "codex",
        "providerInstanceId": "codex",
        "providerSessionId": null,
        "appThreadId": app_thread_id,
        "ownerNodeId": null,
        "nativeThreadRef": null,
        "nativeConversationHeadRef": null,
        "status": "idle",
        "firstRunOrdinal": null,
        "lastRunOrdinal": null,
        "handoffIds": [],
        "forkedFrom": null,
        "createdAt": NOW,
        "updatedAt": NOW,
    })
}

pub(super) fn effect(id: &str, thread_id: &str) -> PendingOrchestrationEffectV2 {
    PendingOrchestrationEffectV2 {
        id: id.to_owned(),
        command_id: format!("command:{id}"),
        thread_id: thread_id.to_owned(),
        request: OrchestrationEffectRequestV2::TerminalCleanup,
        available_at: None,
    }
}

pub(super) fn writes(events: Vec<Value>) -> WriteWithEffectsInput {
    WriteWithEffectsInput {
        events,
        ..Default::default()
    }
}

pub(super) fn sequences<E: Borrow<Value>>(events: &[E]) -> Vec<f64> {
    (events.iter())
        .map(|event| event.borrow()["sequence"].as_f64().unwrap())
        .collect()
}

/// A place where a test holds the code under test.
#[derive(Default)]
pub(super) struct Gate {
    pub reached: Notify,
    pub release: Notify,
    /// The code went on, or was dropped while it waited.
    pub left: Notify,
}

struct Leaving(Arc<Gate>);

impl Drop for Leaving {
    fn drop(&mut self) {
        self.0.left.notify_one();
    }
}

impl Gate {
    async fn pass(self: Arc<Self>) {
        let _leaving = Leaving(self.clone());
        self.reached.notify_one();
        self.release.notified().await;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BlockedRead {
    HighWater,
    Replay,
}

/// An event store that holds one kind of read at the gate.
pub(super) struct BlockedStore {
    pub inner: Arc<dyn EventStoreV2Shape>,
    pub blocked: BlockedRead,
    pub gate: Arc<Gate>,
}

impl EventStoreV2Shape for BlockedStore {
    fn append(
        &self,
        command_id: Option<String>,
        events: Vec<OrchestrationV2DomainEvent>,
    ) -> BoxFuture<'static, Result<Vec<OrchestrationV2StoredEvent>, EventStoreV2Error>> {
        self.inner.append(command_id, events)
    }

    fn append_project_event(
        &self,
        event: UnsequencedProjectEvent,
    ) -> BoxFuture<'static, Result<ApplicationProjectEvent, EventStoreV2Error>> {
        self.inner.append_project_event(event)
    }

    fn read(
        &self,
        after_sequence: Option<f64>,
        through_sequence: Option<f64>,
        thread_id: Option<String>,
        event_type: Option<String>,
        limit: Option<f64>,
    ) -> BoxStream<'static, Result<OrchestrationV2StoredEvent, EventStoreV2Error>> {
        let events = self.inner.read(
            after_sequence,
            through_sequence,
            thread_id,
            event_type,
            limit,
        );
        if self.blocked != BlockedRead::Replay {
            return events;
        }
        let gate = self.gate.clone();
        stream::once(async move {
            gate.pass().await;
            events
        })
        .flatten()
        .boxed()
    }

    fn read_by_command_id(
        &self,
        command_id: String,
    ) -> BoxStream<'static, Result<OrchestrationV2StoredEvent, EventStoreV2Error>> {
        self.inner.read_by_command_id(command_id)
    }

    fn latest_sequence(
        &self,
        thread_id: Option<String>,
    ) -> BoxFuture<'static, Result<f64, EventStoreV2Error>> {
        let latest = self.inner.latest_sequence(thread_id);
        if self.blocked != BlockedRead::HighWater {
            return latest;
        }
        let gate = self.gate.clone();
        Box::pin(async move {
            // The read sees the database as it was when the test blocked it.
            let latest = latest.await;
            gate.pass().await;
            latest
        })
    }

    fn latest_application_sequence(&self) -> BoxFuture<'static, Result<f64, EventStoreV2Error>> {
        self.inner.latest_application_sequence()
    }

    fn publish_committed(&self, events: Vec<ApplicationStoredEvent>) -> BoxFuture<'static, ()> {
        self.inner.publish_committed(events)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OutboxPause {
    /// Inside the transaction, once the effects are queued.
    Enqueue,
    EnqueueThenFail,
    /// After the commit, before its events are published.
    Notify,
}

/// `layerPausingOutbox`.
pub(super) struct PausingOutbox {
    pub inner: Arc<dyn EffectOutboxV2Shape>,
    pub pause: OutboxPause,
    pub gate: Arc<Gate>,
}

type OutboxResult<'a, T> = BoxFuture<'a, Result<T, EffectOutboxError>>;

impl EffectOutboxV2Shape for PausingOutbox {
    fn await_available(&self) -> BoxFuture<'_, ()> {
        self.inner.await_available()
    }
    fn notify_available(&self, count: Option<u64>) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            if self.pause == OutboxPause::Notify {
                self.gate.clone().pass().await;
            }
            self.inner.notify_available(count).await;
        })
    }
    fn enqueue(&self, effects: Vec<PendingOrchestrationEffectV2>) -> OutboxResult<'_, ()> {
        Box::pin(async move {
            let pauses = !effects.is_empty() && self.pause != OutboxPause::Notify;
            self.inner.enqueue(effects).await?;
            if pauses {
                self.gate.clone().pass().await;
                assert!(
                    self.pause != OutboxPause::EnqueueThenFail,
                    "Injected transaction failure"
                );
            }
            Ok(())
        })
    }
    fn get(&self, effect_id: String) -> OutboxResult<'_, Option<OrchestrationEffectV2>> {
        self.inner.get(effect_id)
    }
    fn list_by_command_id(&self, id: String) -> OutboxResult<'_, Vec<OrchestrationEffectV2>> {
        self.inner.list_by_command_id(id)
    }
    fn first_steer(
        &self,
        thread_id: String,
        message_id: String,
    ) -> OutboxResult<'_, Option<OrchestrationEffectV2>> {
        self.inner.first_steer(thread_id, message_id)
    }
    fn cancel_unsettled(
        &self,
        thread_id: String,
        effect_types: Vec<String>,
        reason: String,
    ) -> OutboxResult<'_, Vec<String>> {
        self.inner.cancel_unsettled(thread_id, effect_types, reason)
    }
    fn signal_cancellations(&self, effect_ids: Vec<String>) -> BoxFuture<'_, ()> {
        self.inner.signal_cancellations(effect_ids)
    }
    fn await_cancellation(&self, effect_id: String) -> BoxFuture<'_, ()> {
        self.inner.await_cancellation(effect_id)
    }
    fn clear_cancellation(&self, effect_id: String) -> BoxFuture<'_, ()> {
        self.inner.clear_cancellation(effect_id)
    }
    fn await_settled(&self, effect_id: String) -> OutboxResult<'_, ()> {
        self.inner.await_settled(effect_id)
    }
    fn reconcile_after_process_loss(&self) -> OutboxResult<'_, (u64, u64)> {
        self.inner.reconcile_after_process_loss()
    }
    fn claim_next(
        &self,
        worker_id: String,
        exclude_restart_continuations: Option<bool>,
        max_running_title_generations: Option<u32>,
    ) -> OutboxResult<'_, Option<OrchestrationEffectV2>> {
        self.inner.claim_next(
            worker_id,
            exclude_restart_continuations,
            max_running_title_generations,
        )
    }
    fn next_claimable_at(&self, max_running: Option<u32>) -> OutboxResult<'_, Option<String>> {
        self.inner.next_claimable_at(max_running)
    }
    fn succeed(&self, effect_id: String, worker_id: String) -> OutboxResult<'_, bool> {
        self.inner.succeed(effect_id, worker_id)
    }
    fn retry(
        &self,
        effect_id: String,
        worker_id: String,
        error: String,
        delay_ms: i64,
    ) -> OutboxResult<'_, bool> {
        self.inner.retry(effect_id, worker_id, error, delay_ms)
    }
    fn fail(&self, effect_id: String, worker_id: String, error: String) -> OutboxResult<'_, bool> {
        self.inner.fail(effect_id, worker_id, error)
    }
    fn prune_settled(&self) -> OutboxResult<'_, u64> {
        self.inner.prune_settled()
    }
}

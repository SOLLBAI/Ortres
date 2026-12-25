#![allow(dead_code)]

//! The rest of `layerBase` in `apps/server/src/orchestration-v2/EventSink.ts`: the transactions,
//! event normalization and projections the write effects run on.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};

use futures::future::BoxFuture;
use ortres_store::payload_scalars::format_iso_millis;
use ortres_store::project_store::apply_project_event;
use ortres_store::projection_apply::{
    ProjectionWriter, encode_provider_thread_payload, encode_subagent_payload,
    encode_turn_item_payload, record_projected_sequence, write_thread_touches,
};
use ortres_store::projection_payloads::{self, ThreadRead};
use ortres_store::thread_pull_requests::ChangeRequestHosts;
use rusqlite::Connection;
use serde_json::Value;

use super::stream::LiveEvents;
use super::write_effect::{EventSinkContext, EventSinkWrites, Publication, WriteCause};
use super::{EventSinkWriteError, ProviderBatchPublication};
use crate::effect_outbox::EffectOutboxV2Shape;
use crate::effect_outbox::sql::SqlEffectOutbox;
use crate::event_store::{
    ApplicationProjectEvent, EventStoreV2Shape, OrchestrationV2DomainEvent,
    OrchestrationV2StoredEvent, layer_base,
};
use crate::event_store_sql::SqlOrchestrationEventStore;
use crate::provider_commit_batch::{self, CommitBatchError, ProviderCommitBatch};
use crate::sql_client::{Clock, SqlClient};
use crate::turn_item_position_store::{
    self, TurnItemPositionStoreV2, TurnItemPositionStoreV2Shape,
};

type Batch = Arc<Mutex<ProviderBatchPublication>>;

struct BatchScope {
    parent: Option<Arc<Self>>,
    client: SqlClient,
    batch: Batch,
}

tokio::task_local! {
    /// `CurrentProviderBatch`.
    static CURRENT_PROVIDER_BATCH: Arc<BatchScope>;
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn current_batch(client: &SqlClient) -> Option<Batch> {
    let mut scope = CURRENT_PROVIDER_BATCH.try_with(Arc::clone).ok();
    while let Some(frame) = scope {
        if client.shares_connection(&frame.client) {
            return Some(frame.batch.clone());
        }
        scope = frame.parent.clone();
    }
    None
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn batch_error(cause: WriteCause) -> CommitBatchError {
    match cause.downcast::<CommitBatchError>() {
        Ok(error) => *error,
        Err(cause) => CommitBatchError {
            cause: cause.to_string(),
        },
    }
}

fn is_lock_timeout(error: &rusqlite::Error) -> bool {
    error.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseBusy)
}

/// Commits transactions and publishes what they announce. Cheap to clone.
#[derive(Clone)]
struct Commits {
    client: SqlClient,
    now: Clock,
    effect_outbox: Arc<dyn EffectOutboxV2Shape>,
    event_store: Arc<dyn EventStoreV2Shape>,
    live: LiveEvents,
}

impl Commits {
    /// Runs under the writer's permit, so a stream that subscribes too late for these events finds
    /// them in its replay.
    async fn deliver(&self, publication: Publication) {
        let live = (self.live.is_followed()).then(|| publication.stored_events.clone());
        publication
            .deliver(self.effect_outbox.as_ref(), self.event_store.as_ref())
            .await;
        if let Some(events) = live {
            self.live.publish(events);
        }
    }

    /// `commitThenPublishNow`.
    async fn commit_then_publish_now<T>(
        &self,
        transaction: impl Future<Output = Result<T, WriteCause>>,
        publication: impl FnOnce(&T) -> Publication,
    ) -> Result<T, WriteCause> {
        self.client
            .with_transaction_then(transaction, |committed| {
                let publication = publication(committed);
                let owner = self.clone();
                Some(Box::pin(async move { owner.deliver(publication).await }))
            })
            .await
    }

    /// Writes what the batch put off, last in its transaction.
    fn finish_batch(&self, batch: &ProviderBatchPublication) -> rusqlite::Result<()> {
        let connection = self.client.connection();
        let connection = lock(&connection);
        write_thread_touches(&connection, &batch.projection.thread_touches)?;
        match batch.projected_sequence {
            Some(sequence) => {
                record_projected_sequence(&connection, sequence, &format_iso_millis((self.now)()))
            }
            None => Ok(()),
        }
    }

    /// `withProviderBatch`: every write inside `effect` shares one transaction, and its thread
    /// touches, projected sequence and publications happen once.
    async fn with_provider_batch<T>(
        &self,
        effect: impl Future<Output = Result<T, WriteCause>>,
    ) -> Result<T, WriteCause> {
        if current_batch(&self.client).is_some() {
            return effect.await;
        }
        let batch = Batch::default();
        let scope = Arc::new(BatchScope {
            parent: CURRENT_PROVIDER_BATCH.try_with(Arc::clone).ok(),
            client: self.client.clone(),
            batch: batch.clone(),
        });
        // Normalization mutates run-local state, so only a transaction that never began is retried.
        let mut effect = Some(effect);
        let mut retries = 0;
        let result = loop {
            let result = self
                .client
                .with_transaction_then(
                    async {
                        let effect = effect.take().ok_or("The provider batch already ran.")?;
                        let result = CURRENT_PROVIDER_BATCH.scope(scope.clone(), effect).await?;
                        self.finish_batch(&lock(&batch))?;
                        Ok::<_, WriteCause>(result)
                    },
                    |_| {
                        let publications = std::mem::take(&mut lock(&batch).publish);
                        let owner = self.clone();
                        Some(Box::pin(async move {
                            for publication in publications {
                                owner.deliver(publication).await;
                            }
                        }))
                    },
                )
                .await;
            let locked = matches!(&result, Err(cause)
                if cause.downcast_ref::<rusqlite::Error>().is_some_and(is_lock_timeout));
            if effect.is_some() && locked && retries < 2 {
                retries += 1;
                continue;
            }
            break result;
        };
        result.map_err(|cause| match cause.downcast::<rusqlite::Error>() {
            Ok(error) => EventSinkWriteError {
                event_count: i64::try_from(lock(&batch).event_count).unwrap_or(i64::MAX),
                command_id: None,
                cause: Some(ortres_store::errors::sqlite_error_cause(&error)),
            }
            .into(),
            Err(cause) => cause,
        })
    }

    /// One provider snapshot inside a batch: a savepoint, whose failure also takes back what the
    /// snapshot put off.
    async fn isolate_snapshot(
        &self,
        work: impl Future<Output = Result<(), CommitBatchError>>,
    ) -> Result<(), CommitBatchError> {
        let batch = current_batch(&self.client);
        let before = batch.as_ref().map(|batch| {
            let batch = lock(batch);
            (
                batch.publish.len(),
                batch.event_count,
                batch.projected_sequence,
                batch.projection.clone(),
            )
        });
        let result = self
            .client
            .with_transaction(async { work.await.map_err(WriteCause::from) })
            .await;
        if result.is_err()
            && let (Some(batch), Some(before)) = (batch, before)
        {
            let mut batch = lock(&batch);
            let publications;
            (
                publications,
                batch.event_count,
                batch.projected_sequence,
                batch.projection,
            ) = before;
            batch.publish.truncate(publications);
        }
        result.map_err(batch_error)
    }
}

/// [`EventSinkContext`] on a real database.
pub struct SqlEventSinkContext {
    commits: Commits,
    coordinator: ProviderCommitBatch,
    positions: TurnItemPositionStoreV2,
    hosts: Arc<dyn ChangeRequestHosts + Send + Sync>,
}

/// The event sink over one database, with the stores it shares with its readers and workers.
pub struct SqlEventSink {
    pub writes: EventSinkWrites<SqlEventSinkContext>,
    pub events: SqlOrchestrationEventStore,
    pub effect_outbox: Arc<SqlEffectOutbox>,
    pub(super) live: LiveEvents,
}

/// What `layerBase` reads from its environment.
pub struct EventSinkOptions {
    pub hosts: Arc<dyn ChangeRequestHosts + Send + Sync>,
    pub now: Clock,
    /// `ProviderCommitBatch.enabled`.
    pub batch_provider_commits: bool,
    /// `ThreadViewers.isViewed`.
    pub is_viewed: Arc<dyn Fn(&str) -> bool + Send + Sync>,
}

/// `layer`. Call it inside a tokio runtime: the commit coordinator starts a worker task.
pub fn layer(client: SqlClient, options: EventSinkOptions) -> SqlEventSink {
    let events = SqlOrchestrationEventStore::new(client.clone());
    let event_store: Arc<dyn EventStoreV2Shape> = Arc::new(layer_base(Arc::new(events.clone())));
    let effect_outbox = Arc::new(SqlEffectOutbox::new(
        client.clone(),
        Arc::clone(&options.now),
    ));
    let live = LiveEvents::default();
    let commits = Commits {
        client: client.clone(),
        now: options.now,
        effect_outbox: Arc::<SqlEffectOutbox>::clone(&effect_outbox),
        event_store: Arc::clone(&event_store),
        live: live.clone(),
    };
    let (batches, snapshots) = (commits.clone(), commits.clone());
    let coordinator = provider_commit_batch::make(
        Arc::new(move |work| {
            let commits = batches.clone();
            Box::pin(async move {
                commits
                    .with_provider_batch(async { work().await.map_err(WriteCause::from) })
                    .await
                    .map_err(batch_error)
            })
        }),
        options.batch_provider_commits,
        Some(Arc::new(move |work| {
            let commits = snapshots.clone();
            Box::pin(async move { commits.isolate_snapshot(work()).await })
        })),
        Some(options.is_viewed),
    );
    SqlEventSink {
        writes: EventSinkWrites {
            context: SqlEventSinkContext {
                commits,
                coordinator,
                positions: turn_item_position_store::layer(client.connection()),
                hosts: options.hosts,
            },
            connection: client.connection(),
            event_store,
            effect_outbox: Arc::<SqlEffectOutbox>::clone(&effect_outbox),
        },
        events,
        effect_outbox,
        live,
    }
}

/// A stored payload of `thread_id`, or the errors `controlReadError` gives.
fn stored_payload(
    read: Option<ThreadRead<Option<String>>>,
    thread_id: &str,
) -> Result<Option<Value>, WriteCause> {
    let unreadable = || format!("Failed to read orchestration projection for thread {thread_id}.");
    match read.ok_or_else(unreadable)? {
        ThreadRead::NoThread => {
            Err(format!("No orchestration projection exists for thread {thread_id}.").into())
        }
        ThreadRead::Found(None) => Ok(None),
        ThreadRead::Found(Some(payload)) => Ok(Some(
            ortres_shared::js_json::parse(&payload).ok_or_else(unreadable)?,
        )),
    }
}

impl SqlEventSinkContext {
    /// `coordinator`, which `consumeProviderEvents` hands its streams to.
    pub fn coordinator(&self) -> &ProviderCommitBatch {
        &self.coordinator
    }

    /// `withProviderBatch`.
    pub async fn with_provider_batch<T>(
        &self,
        effect: impl Future<Output = Result<T, WriteCause>>,
    ) -> Result<T, WriteCause> {
        self.commits.with_provider_batch(effect).await
    }

    async fn run<T>(
        &self,
        statements: impl FnOnce(&Connection) -> Result<T, WriteCause>,
    ) -> Result<T, WriteCause> {
        self.commits.client.run(statements).await
    }
}

impl EventSinkContext for SqlEventSinkContext {
    async fn commit_then_publish<T: Send>(
        &self,
        thread_ids: Vec<String>,
        transaction: BoxFuture<'_, Result<T, WriteCause>>,
        publication: impl FnOnce(&T) -> Publication + Send,
    ) -> Result<T, WriteCause> {
        if let Some(batch) = current_batch(&self.commits.client) {
            let committed = transaction.await?;
            lock(&batch).publish.push(publication(&committed));
            return Ok(committed);
        }
        let commit = self
            .commits
            .commit_then_publish_now(transaction, publication);
        if self.commits.client.in_transaction() {
            return commit.await;
        }
        self.coordinator
            .barrier(async { Ok(commit.await) }, Some(thread_ids))
            .await
            .map_err(|error| WriteCause::from(error.to_string()))?
    }

    async fn with_transaction<T: Send>(
        &self,
        transaction: BoxFuture<'_, Result<T, WriteCause>>,
    ) -> Result<T, WriteCause> {
        self.commits.client.with_transaction(transaction).await
    }

    fn count_batch_events(&self, count: usize) {
        if let Some(batch) = current_batch(&self.commits.client) {
            lock(&batch).event_count += count;
        }
    }

    // A user can answer after terminal normalization reads the pending request.
    // Recheck inside the write transaction so stale cleanup cannot erase answers.
    async fn guard_user_input_cancellations(
        &self,
        events: Vec<OrchestrationV2DomainEvent>,
    ) -> Result<Vec<OrchestrationV2DomainEvent>, WriteCause> {
        let mut stale_requests = HashSet::new();
        let mut stale_nodes = HashSet::new();
        for event in &events {
            let payload = &event["payload"];
            if text(event, "type") != Some("runtime-request.updated")
                || text(payload, "kind") != Some("user_input")
                || text(payload, "status") != Some("cancelled")
            {
                continue;
            }
            let thread_id = text(event, "threadId").unwrap_or_default();
            let request_id = text(payload, "id").unwrap_or_default();
            let current = self
                .run(|connection| {
                    stored_payload(
                        projection_payloads::runtime_request(connection, thread_id, request_id),
                        thread_id,
                    )
                })
                .await?;
            let is_pending = current.is_some_and(|current| {
                text(&current, "status") == Some("pending")
                    && text(&current, "kind") == Some("user_input")
                    && text(&current, "providerTurnId") == text(payload, "providerTurnId")
                    && text(&current["responseCapability"], "type") != Some("message")
            });
            if !is_pending {
                stale_requests.insert(request_id.to_owned());
                stale_nodes.extend(text(payload, "nodeId").map(str::to_owned));
            }
        }
        let is_stale = |event: &Value| {
            let payload = &event["payload"];
            let is_in = |stale: &HashSet<String>, key| {
                text(payload, key).is_some_and(|id| stale.contains(id))
            };
            text(payload, "status") == Some("cancelled")
                && match text(event, "type") {
                    Some("runtime-request.updated") => is_in(&stale_requests, "id"),
                    Some("node.updated") => is_in(&stale_nodes, "id"),
                    Some("turn-item.updated") => {
                        text(payload, "type") == Some("user_input_request")
                            && is_in(&stale_requests, "requestId")
                    }
                    _ => false,
                }
        };
        Ok(events
            .into_iter()
            .filter(|event| !is_stale(event))
            .collect())
    }

    async fn normalize_events(
        &self,
        events: Vec<OrchestrationV2DomainEvent>,
    ) -> Result<Vec<OrchestrationV2DomainEvent>, WriteCause> {
        let run_ordinals: HashMap<String, i64> = events
            .iter()
            .filter(|event| matches!(text(event, "type"), Some("run.created" | "run.updated")))
            .filter_map(|event| {
                let run = &event["payload"];
                Some((text(run, "id")?.to_owned(), run.get("ordinal")?.as_i64()?))
            })
            .collect();
        events
            .into_iter()
            .map(|mut event| {
                if text(&event, "type") == Some("turn-item.updated") {
                    let item = &event["payload"];
                    let run_ordinal =
                        text(item, "runId").and_then(|run_id| run_ordinals.get(run_id));
                    event["payload"] = self.positions.normalize(item, run_ordinal.copied())?;
                }
                Ok(event)
            })
            .collect()
    }

    async fn apply_stored_events(
        &self,
        stored_events: &[OrchestrationV2StoredEvent],
    ) -> Result<(), WriteCause> {
        let batch = current_batch(&self.commits.client);
        let mut batch = batch.as_deref().map(lock);
        let connection = self.commits.client.connection();
        let connection = lock(&connection);
        let writer = ProjectionWriter {
            connection: &connection,
            hosts: self.hosts.as_ref(),
        };
        for stored in stored_events {
            let projection = batch.as_deref_mut().map(|batch| &mut batch.projection);
            writer.apply(&stored["event"], projection)?;
        }
        let Some(sequence) = stored_events
            .last()
            .and_then(|stored| stored.get("sequence")?.as_i64())
        else {
            return Ok(());
        };
        match batch.as_deref_mut() {
            Some(batch) => batch.projected_sequence = Some(sequence),
            None => record_projected_sequence(
                &connection,
                sequence,
                &format_iso_millis((self.commits.now)()),
            )?,
        }
        Ok(())
    }

    async fn update_delegated_completion_only(
        &self,
        events: Vec<OrchestrationV2DomainEvent>,
        includes_run: impl Fn(&str) -> bool + Send + Sync,
    ) -> Result<Vec<OrchestrationV2DomainEvent>, WriteCause> {
        let mut updated = Vec::with_capacity(events.len());
        for mut event in events {
            let run_id = text(&event["payload"], "id").unwrap_or_default();
            if text(&event, "type") == Some("run.updated") && includes_run(run_id) {
                let thread_id = text(&event, "threadId").unwrap_or_default();
                let current = self
                    .run(|connection| {
                        stored_payload(
                            projection_payloads::run(connection, thread_id, run_id),
                            thread_id,
                        )
                    })
                    .await?;
                if let Some(Value::Object(mut current)) = current {
                    match event["payload"].get("delegatedCompletion") {
                        Some(completion) => {
                            current.insert("delegatedCompletion".to_owned(), completion.clone());
                        }
                        None => {
                            current.shift_remove("delegatedCompletion");
                        }
                    }
                    event["payload"] = Value::Object(current);
                }
            }
            updated.push(event);
        }
        Ok(updated)
    }

    async fn apply_project_event(&self, event: &ApplicationProjectEvent) -> Result<(), WriteCause> {
        self.run(|connection| Ok(apply_project_event(connection, event)?))
            .await
    }

    fn encode_provider_thread_payload(&self, payload: &Value) -> Result<String, WriteCause> {
        encode_provider_thread_payload(payload).ok_or_else(|| "Invalid provider thread.".into())
    }

    fn encode_turn_item_payload(&self, payload: &Value) -> Result<String, WriteCause> {
        encode_turn_item_payload(payload).ok_or_else(|| "Invalid turn item.".into())
    }

    fn encode_subagent_payload(&self, payload: &Value) -> Result<String, WriteCause> {
        encode_subagent_payload(payload).ok_or_else(|| "Invalid subagent.".into())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use futures::{StreamExt, TryStreamExt};
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::super::stream::StreamInput;
    use super::super::test_fixture::{
        Gate, OutboxPause, PausingOutbox, created, effect, sequences, sink, writes,
    };
    use super::super::write_effect::{CommitCommandInput, WriteWithEffectsInput};
    use super::*;

    fn assert_send<T: Send>(_: &T) {}

    /// Compiles only while tasks can be spawned with these writes in them.
    #[allow(dead_code)]
    fn writes_run_on_spawned_tasks(
        sink: &SqlEventSink,
        write: WriteWithEffectsInput,
        command: CommitCommandInput,
    ) {
        let context = &sink.writes.context;
        assert_send(&sink.writes.commit_command_effect(command));
        assert_send(&context.with_provider_batch(sink.writes.write_effect(write)));
    }

    fn pausing_sink(pause: OutboxPause) -> (Arc<SqlEventSink>, Arc<Gate>) {
        let mut sink = sink();
        let gate = Arc::new(Gate::default());
        let outbox: Arc<dyn EffectOutboxV2Shape> = Arc::new(PausingOutbox {
            inner: sink.effect_outbox.clone(),
            pause,
            gate: gate.clone(),
        });
        sink.writes.effect_outbox = outbox.clone();
        sink.writes.context.commits.effect_outbox = outbox;
        (Arc::new(sink), gate)
    }

    fn first_write() -> WriteWithEffectsInput {
        WriteWithEffectsInput {
            effects: vec![effect("effect:first", "thread:first")],
            ..writes(vec![created("event:first", "thread:first")])
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Writer {
        Direct,
        ProviderBatch,
        CancelledProviderBatch,
    }

    // FoundationPersistence.test.ts:4292, all three modes
    #[tokio::test]
    async fn publishes_live_events_in_commit_order_across_concurrent_writers() {
        for mode in [
            Writer::Direct,
            Writer::ProviderBatch,
            Writer::CancelledProviderBatch,
        ] {
            let (sink, gate) = pausing_sink(OutboxPause::Notify);
            let published = sink.stream(StreamInput::default()).take(2);
            let mut published = published.try_collect::<Vec<_>>();
            assert!(futures::poll!(&mut published).is_pending());

            let writer = sink.clone();
            let first = tokio::spawn(async move {
                let write = writer.write_with_effects(first_write());
                if mode == Writer::Direct {
                    return write.await.map_err(WriteCause::from);
                }
                let write = async { write.await.map_err(WriteCause::from) };
                writer.with_provider_batch(write).await
            });
            gate.reached.notified().await;
            let second = writes(vec![created("event:second", "thread:second")]);
            let mut second = Box::pin(sink.write(second));
            assert!(futures::poll!(&mut second).is_pending());
            assert!(futures::poll!(&mut published).is_pending());
            if mode == Writer::CancelledProviderBatch {
                first.abort();
            }
            gate.release.notify_one();
            assert_eq!(first.await.is_err(), mode == Writer::CancelledProviderBatch);
            second.await.unwrap();
            assert_eq!(sequences(&published.await.unwrap()), [1.0, 2.0], "{mode:?}");
        }
    }

    // FoundationPersistence.test.ts:4577, all three scenarios
    #[tokio::test]
    async fn preserves_event_consistency_after_a_cancelled_or_failed_write() {
        for (pause, cancels) in [
            (OutboxPause::Enqueue, true),
            (OutboxPause::EnqueueThenFail, false),
            (OutboxPause::Notify, true),
        ] {
            let committed = pause == OutboxPause::Notify;
            let (sink, gate) = pausing_sink(pause);
            let count = if committed { 2 } else { 1 };
            let published = sink.stream(StreamInput::default()).take(count);
            let mut published = published.try_collect::<Vec<_>>();
            assert!(futures::poll!(&mut published).is_pending());

            let writer = sink.clone();
            let first = tokio::spawn(async move { writer.write_with_effects(first_write()).await });
            gate.reached.notified().await;
            if cancels {
                first.abort();
            }
            if pause != OutboxPause::Enqueue {
                gate.release.notify_one();
            }
            assert!(first.await.is_err(), "{pause:?}");

            let marker = writes(vec![created("event:marker", "thread:marker")]);
            sink.write(marker).await.unwrap();
            let stored: i64 = lock(&sink.writes.connection)
                .query_row(
                    "SELECT COUNT(*) FROM orchestration_v2_projection_threads
                     WHERE thread_id = 'thread:first'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(stored == 1, committed, "{pause:?}");
            let queued = sink.effect_outbox.get("effect:first".to_owned()).await;
            assert_eq!(queued.unwrap().is_some(), committed, "{pause:?}");
            let expected = if committed {
                vec![json!("thread:first"), json!("thread:marker")]
            } else {
                vec![json!("thread:marker")]
            };
            let threads: Vec<_> = (published.await.unwrap().iter())
                .map(|stored| stored["event"]["threadId"].clone())
                .collect();
            assert_eq!(threads, expected, "{pause:?}");
        }
    }

    #[tokio::test]
    async fn a_provider_batch_streams_nothing_before_its_own_commit() {
        let sink = sink();
        let mut stream = sink.stream(StreamInput::default());
        assert!(futures::poll!(stream.next()).is_pending());
        sink.with_provider_batch(async {
            for id in ["first", "second"] {
                sink.write(writes(vec![created(id, id)])).await?;
                assert!(futures::poll!(stream.next()).is_pending());
            }
            Ok(())
        })
        .await
        .unwrap();
        let events: Vec<_> = stream.take(2).try_collect().await.unwrap();
        assert_eq!(sequences(&events), [1.0, 2.0]);
    }
}

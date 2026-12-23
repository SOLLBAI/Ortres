#![allow(dead_code)]

//! `OrchestrationEventStore` (`apps/server/src/persistence/OrchestrationEventStore.ts`) over a
//! [`SqlClient`]. The SQL is `ortres_store::orchestration_event_store`.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use futures::future::BoxFuture;
use futures::stream::{self, BoxStream, StreamExt, TryStreamExt};
use ortres_store::orchestration_event_store::{
    AgentEventFilter, OrchestrationEventLog, OrchestrationEventStoreError, append_project_event,
    latest_agent_sequence, latest_application_sequence, read_agent_events_page,
};
use serde_json::Value;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::watch;

use crate::event_store::{
    ApplicationProjectEvent, ApplicationStoredEvent, OrchestrationEventStore,
    OrchestrationV2DomainEvent, OrchestrationV2StoredEvent, UnsequencedProjectEvent,
};
use crate::sql_client::SqlClient;

#[derive(Clone)]
pub struct SqlOrchestrationEventStore {
    client: SqlClient,
    log: Arc<Mutex<OrchestrationEventLog>>,
    committed_events: Arc<Mutex<Vec<UnboundedSender<ApplicationStoredEvent>>>>,
    thread_signals: Arc<ThreadSignals>,
}

type ThreadSignals = Mutex<HashMap<String, watch::Sender<()>>>;

struct ThreadSubscription {
    client: SqlClient,
    thread_id: String,
    signals: Weak<ThreadSignals>,
    changed: watch::Receiver<()>,
    after: i64,
    external_writer: bool,
    page: VecDeque<OrchestrationV2StoredEvent>,
}

impl Drop for ThreadSubscription {
    fn drop(&mut self) {
        if let Some(signals) = self.signals.upgrade() {
            let mut signals = lock(&signals);
            if signals
                .get(&self.thread_id)
                .is_some_and(|signal| signal.receiver_count() == 1)
            {
                signals.remove(&self.thread_id);
            }
        }
    }
}
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn encoded<T>(result: Result<T, OrchestrationEventStoreError>) -> Result<T, Value> {
    result.map_err(|error| error.to_value())
}

/// A sequence or limit from the trait's JavaScript numbers.
#[allow(clippy::cast_possible_truncation)]
fn whole(number: f64) -> i64 {
    number.floor() as i64
}

impl SqlOrchestrationEventStore {
    pub fn new(client: SqlClient) -> Self {
        Self {
            client,
            log: Arc::default(),
            committed_events: Arc::default(),
            thread_signals: Arc::default(),
        }
    }

    /// Wake subscribers after an external writer commits events.
    pub fn signal_threads<'a>(&self, thread_ids: impl IntoIterator<Item = &'a str>) {
        let signals = lock(&self.thread_signals);
        for thread_id in thread_ids {
            if let Some(signal) = signals.get(thread_id) {
                signal.send_replace(());
            }
        }
    }

    /// Replay and then follow one thread's committed events. Only the wakeup is retained in
    /// memory; a slow reader resumes from SQLite instead of buffering provider output.
    pub fn subscribe_thread(
        &self,
        thread_id: String,
        after: i64,
    ) -> BoxStream<'static, Result<OrchestrationV2StoredEvent, Value>> {
        self.follow_thread(thread_id, after, false)
    }

    pub fn follow_external_thread(
        &self,
        thread_id: String,
        after: i64,
    ) -> BoxStream<'static, Result<OrchestrationV2StoredEvent, Value>> {
        self.follow_thread(thread_id, after, true)
    }

    fn follow_thread(
        &self,
        thread_id: String,
        after: i64,
        external_writer: bool,
    ) -> BoxStream<'static, Result<OrchestrationV2StoredEvent, Value>> {
        let changed = lock(&self.thread_signals)
            .entry(thread_id.clone())
            .or_insert_with(|| watch::channel(()).0)
            .subscribe();
        let subscription = ThreadSubscription {
            client: self.client.clone(),
            thread_id,
            signals: Arc::downgrade(&self.thread_signals),
            changed,
            after,
            external_writer,
            page: VecDeque::new(),
        };
        stream::try_unfold(subscription, |mut subscription| async move {
            loop {
                if let Some(event) = subscription.page.pop_front() {
                    subscription.after = event["sequence"].as_i64().ok_or_else(|| {
                        serde_json::json!("Missing sequence in a stored orchestration event")
                    })?;
                    return Ok(Some((event, subscription)));
                }
                subscription.changed.borrow_and_update();
                let filter = AgentEventFilter {
                    thread_id: Some(subscription.thread_id.clone()),
                    ..AgentEventFilter::default()
                };
                let after = subscription.after;
                let page = if subscription.external_writer {
                    let connection = subscription.client.connection();
                    tokio::task::spawn_blocking(move || {
                        encoded(read_agent_events_page(
                            &lock(&connection),
                            after,
                            64,
                            &filter,
                        ))
                    })
                    .await
                    .map_err(|error| serde_json::json!(error.to_string()))??
                } else {
                    subscription
                        .client
                        .run(|connection| {
                            encoded(read_agent_events_page(connection, after, 64, &filter))
                        })
                        .await?
                };
                subscription.page = page.events.into();
                if subscription.page.is_empty() {
                    let changed = subscription.changed.changed();
                    let closed = if subscription.external_writer {
                        // Re-read after a missed sidecar notification, including a reconnect.
                        tokio::time::timeout(std::time::Duration::from_secs(30), changed)
                            .await
                            .is_ok_and(|result| result.is_err())
                    } else {
                        changed.await.is_err()
                    };
                    if closed {
                        return Ok(None);
                    }
                }
            }
        })
        .boxed()
    }
    /// `PubSub.subscribe(committedEvents)`: every event published from now on.
    pub fn subscribe(&self) -> UnboundedReceiver<ApplicationStoredEvent> {
        let (sender, receiver) = unbounded_channel();
        lock(&self.committed_events).push(sender);
        receiver
    }
}

impl OrchestrationEventStore for SqlOrchestrationEventStore {
    fn append_agent_events(
        &self,
        command_id: Option<String>,
        events: Vec<OrchestrationV2DomainEvent>,
    ) -> BoxFuture<'static, Result<Vec<OrchestrationV2StoredEvent>, Value>> {
        let (client, log) = (self.client.clone(), Arc::clone(&self.log));
        Box::pin(async move {
            client
                .run(|connection| {
                    encoded(lock(&log).append_agent_events(
                        connection,
                        command_id.as_deref(),
                        &events,
                    ))
                })
                .await
        })
    }

    fn append_project_event(
        &self,
        event: UnsequencedProjectEvent,
    ) -> BoxFuture<'static, Result<ApplicationProjectEvent, Value>> {
        let client = self.client.clone();
        Box::pin(async move {
            client
                .run(|connection| encoded(append_project_event(connection, &event)))
                .await
        })
    }

    fn read_agent_events(
        &self,
        after_sequence: Option<f64>,
        through_sequence: Option<f64>,
        thread_id: Option<String>,
        command_id: Option<String>,
        event_type: Option<String>,
        limit: Option<f64>,
    ) -> BoxStream<'static, Result<OrchestrationV2StoredEvent, Value>> {
        let client = self.client.clone();
        let filter = AgentEventFilter {
            through_sequence: through_sequence.map(whole),
            thread_id,
            command_id,
            event_type,
        };
        let start = (
            whole(after_sequence.unwrap_or(0.0)),
            limit.map_or(i64::MAX, whole),
        );
        stream::try_unfold(Some(start), move |page| {
            let (client, filter) = (client.clone(), filter.clone());
            async move {
                let Some((after, remaining)) = page else {
                    return Ok::<_, Value>(None);
                };
                let page = client
                    .run(|connection| {
                        encoded(read_agent_events_page(
                            connection, after, remaining, &filter,
                        ))
                    })
                    .await?;
                let read = i64::try_from(page.events.len()).unwrap_or(i64::MAX);
                let next = page.next.map(|after| (after, remaining - read));
                Ok(Some((stream::iter(page.events.into_iter().map(Ok)), next)))
            }
        })
        .try_flatten()
        .boxed()
    }

    fn latest_agent_sequence(
        &self,
        thread_id: Option<String>,
    ) -> BoxFuture<'static, Result<f64, Value>> {
        let client = self.client.clone();
        Box::pin(async move {
            client
                .run(|connection| encoded(latest_agent_sequence(connection, thread_id.as_deref())))
                .await
                .map(|sequence| sequence as f64)
        })
    }

    fn latest_application_sequence(&self) -> BoxFuture<'static, Result<f64, Value>> {
        let client = self.client.clone();
        Box::pin(async move {
            client
                .run(|connection| encoded(latest_application_sequence(connection)))
                .await
                .map(|sequence| sequence as f64)
        })
    }

    fn publish_committed(&self, events: Vec<ApplicationStoredEvent>) -> BoxFuture<'static, ()> {
        let committed_events = Arc::clone(&self.committed_events);
        let thread_signals = Arc::clone(&self.thread_signals);
        Box::pin(async move {
            {
                let thread_signals = lock(&thread_signals);
                for event in &events {
                    if let Some(signal) = event
                        .pointer("/event/threadId")
                        .and_then(Value::as_str)
                        .and_then(|thread_id| thread_signals.get(thread_id))
                    {
                        signal.send_replace(());
                    }
                }
            }
            lock(&committed_events).retain(|subscriber| {
                events
                    .iter()
                    .all(|event| subscriber.send(event.clone()).is_ok())
            });
        })
    }
}

#[cfg(test)]
mod tests {
    use std::{error::Error, time::Duration};

    use serde_json::json;

    use super::*;

    #[tokio::test]
    async fn thread_stream_replays_and_follows_commits_without_other_threads()
    -> Result<(), Box<dyn Error>> {
        let schema: Value = serde_json::from_str(include_str!(
            "../../../fixtures/golden/orchestration_writes/schema.json"
        ))?;
        let statement = schema["statements"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .find(|statement| statement.starts_with("CREATE TABLE orchestration_events "))
            .ok_or("event schema missing")?;
        let db = rusqlite::Connection::open_in_memory()?;
        db.execute_batch(statement)?;
        let client = SqlClient::new(db);
        let store = SqlOrchestrationEventStore::new(client.clone());
        let base: Value = serde_json::from_str(
            include_str!("../../../fixtures/golden/orchestration_writes/operations.jsonl")
                .lines()
                .next()
                .ok_or("event fixture missing")?,
        )?;
        let event = |id: &str, thread: &str| {
            let mut payload = base["payload"].clone();
            payload["id"] = json!(thread);
            payload["lineage"]["rootThreadId"] = json!(thread);
            json!({
                "type": "thread.created", "id": id, "threadId": thread, "providerInstanceId": "codex",
                "occurredAt": "2026-02-03T04:05:06.789Z", "payload": payload,
            })
        };
        let old = store
            .append_agent_events(None, vec![event("first", "thread:1")])
            .await
            .map_err(|error| error.to_string())?;
        store.publish_committed(old.clone()).await;
        let mut stream = store.subscribe_thread("thread:1".to_owned(), 0);
        assert_eq!(stream.next().await, Some(Ok(old[0].clone())));

        let mut waiting = stream.next();
        assert!(futures::poll!(&mut waiting).is_pending());
        let other = store
            .append_agent_events(None, vec![event("other", "thread:2")])
            .await
            .map_err(|error| error.to_string())?;
        store.publish_committed(other).await;
        assert!(futures::poll!(&mut waiting).is_pending());

        let live = store
            .append_agent_events(None, vec![event("second", "thread:1")])
            .await
            .map_err(|error| error.to_string())?;
        assert!(futures::poll!(&mut waiting).is_pending());
        store.publish_committed(live.clone()).await;
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(5), waiting).await?,
            Some(Ok(live[0].clone()))
        );
        drop(stream);
        assert!(lock(&store.thread_signals).is_empty());
        Ok(())
    }
}

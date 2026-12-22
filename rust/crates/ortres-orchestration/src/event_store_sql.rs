#![allow(dead_code)]

//! `OrchestrationEventStore` (`apps/server/src/persistence/OrchestrationEventStore.ts`) over a
//! [`SqlClient`]. The SQL is `ortres_store::orchestration_event_store`.

use std::sync::{Arc, Mutex, MutexGuard};

use futures::future::BoxFuture;
use futures::stream::{self, BoxStream, StreamExt, TryStreamExt};
use ortres_store::orchestration_event_store::{
    AgentEventFilter, OrchestrationEventLog, OrchestrationEventStoreError, append_project_event,
    latest_agent_sequence, latest_application_sequence, read_agent_events_page,
};
use serde_json::Value;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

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
        }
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
        Box::pin(async move {
            lock(&committed_events).retain(|subscriber| {
                events
                    .iter()
                    .all(|event| subscriber.send(event.clone()).is_ok())
            });
        })
    }
}

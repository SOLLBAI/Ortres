#![allow(dead_code)]

//! `apps/server/src/serverLifecycleEvents.ts`: the process-wide lifecycle event log, its
//! unbounded subscribers, and the first `ready` latch.

use std::sync::{Arc, Mutex, MutexGuard};

use futures::{Stream, StreamExt};
use serde_json::Value;
use tokio::sync::{broadcast, watch};

/// The event shape without `sequence`; `publish` appends it.
pub type LifecycleEventInput = Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotState {
    pub sequence: u64,
    pub events: Vec<Value>,
}

#[derive(Clone)]
pub struct ServerLifecycleEvents {
    state: Arc<Mutex<SnapshotState>>,
    pubsub: broadcast::Sender<Value>,
    ready: watch::Sender<bool>,
}

fn lock_state(mutex: &Mutex<SnapshotState>) -> MutexGuard<'_, SnapshotState> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

impl ServerLifecycleEvents {
    pub fn publish(&self, event: LifecycleEventInput) -> Value {
        let next_event = {
            let mut state = lock_state(&self.state);
            let next_sequence = state.sequence.saturating_add(1);
            state.sequence = next_sequence;
            let next_event = match event {
                Value::Object(mut object) => {
                    object.insert("sequence".to_owned(), Value::from(next_sequence));
                    Value::Object(object)
                }
                other => other,
            };
            let next_type = next_event
                .get("type")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let mut next_events = Vec::with_capacity(state.events.len() + 1);
            next_events.push(next_event.clone());
            for entry in &state.events {
                let entry_type = entry.get("type").and_then(Value::as_str).map(str::to_owned);
                if entry_type != next_type {
                    next_events.push(entry.clone());
                }
            }
            state.events = next_events;
            next_event
        };
        let _ = self.pubsub.send(next_event.clone());
        if next_event.get("type").and_then(Value::as_str) == Some("ready") {
            self.ready.send_replace(true);
        }
        next_event
    }

    pub fn snapshot(&self) -> SnapshotState {
        lock_state(&self.state).clone()
    }

    pub fn stream(&self) -> impl Stream<Item = Value> + Send + 'static {
        futures::stream::unfold(self.pubsub.subscribe(), |mut receiver| async move {
            loop {
                match receiver.recv().await {
                    Ok(event) => return Some((event, receiver)),
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => return None,
                }
            }
        })
    }

    /// What `subscribeServerLifecycle` sends: the latest event of each type in one chunk, then
    /// each later event.
    pub fn subscribe(&self) -> impl Stream<Item = Vec<Value>> + Send + 'static {
        // Subscribe before reading the snapshot so no publish can fall between them.
        let live = self.stream();
        let SnapshotState {
            sequence: read_up_to,
            mut events,
        } = self.snapshot();
        let sequence = |event: &Value| event.get("sequence").and_then(Value::as_u64);
        events.sort_by_key(sequence);
        let initial = (!events.is_empty()).then_some(events);
        let live = live
            .filter(move |event| std::future::ready(sequence(event) > Some(read_up_to)))
            .map(|event| vec![event]);
        futures::stream::iter(initial).chain(live)
    }

    /// Completes once the first ready event is published.
    pub async fn await_ready(&self) {
        let mut ready = self.ready.subscribe();
        // The read guard `wait_for` returns is dropped here, so the future stays `Send`.
        let became_ready = ready.wait_for(|value| *value).await.is_ok();
        if !became_ready {
            std::future::pending::<()>().await;
        }
    }
}

fn make() -> ServerLifecycleEvents {
    let state = Arc::new(Mutex::new(SnapshotState {
        sequence: 0,
        events: Vec::new(),
    }));
    let (pubsub, _) = broadcast::channel(1024);
    let (ready, _) = watch::channel(false);
    ServerLifecycleEvents {
        state,
        pubsub,
        ready,
    }
}

pub fn layer() -> ServerLifecycleEvents {
    make()
}

#[cfg(test)]
#[allow(clippy::panic)]
mod tests {
    use std::time::Duration;

    use futures::StreamExt;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn event(event_type: &str) -> Value {
        json!({"version": 1, "type": event_type, "payload": {"status": "running"}})
    }

    #[tokio::test]
    async fn publish_appends_the_sequence_and_updates_the_snapshot() {
        let service = layer();
        assert_eq!(
            service.snapshot(),
            SnapshotState {
                sequence: 0,
                events: Vec::new()
            }
        );
        let published = service.publish(event("welcome"));
        assert_eq!(
            published,
            json!({
                "version": 1,
                "type": "welcome",
                "payload": {"status": "running"},
                "sequence": 1
            })
        );
        assert_eq!(
            service.snapshot(),
            SnapshotState {
                sequence: 1,
                events: vec![published]
            }
        );
    }

    #[tokio::test]
    async fn snapshot_keeps_one_event_per_type_with_the_newest_first() {
        let service = layer();
        let welcome1 = service.publish(event("welcome"));
        let ready = service.publish(event("ready"));
        let welcome2 = service.publish(event("welcome"));
        assert_eq!(welcome1["sequence"], json!(1));
        assert_eq!(ready["sequence"], json!(2));
        assert_eq!(welcome2["sequence"], json!(3));
        assert_eq!(
            service.snapshot(),
            SnapshotState {
                sequence: 3,
                events: vec![welcome2, ready]
            }
        );
    }

    #[tokio::test]
    async fn stream_receives_events_published_after_subscribing() {
        let service = layer();
        let early = service.publish(event("legacyThreadMigration"));
        let mut stream = Box::pin(service.stream());
        let first = service.publish(event("welcome"));
        let second = service.publish(event("ready"));
        let first_result = tokio::time::timeout(Duration::from_secs(1), stream.next()).await;
        assert!(first_result.is_ok(), "expected the first event");
        let Ok(Some(received_first)) = first_result else {
            return;
        };
        let second_result = tokio::time::timeout(Duration::from_secs(1), stream.next()).await;
        assert!(second_result.is_ok(), "expected the second event");
        let Ok(Some(received_second)) = second_result else {
            return;
        };
        assert_eq!(received_first, first);
        assert_eq!(received_second, second);
        assert_eq!(early["sequence"], json!(1));
    }

    async fn next_chunks(
        stream: &mut (impl Stream<Item = Vec<Value>> + Unpin),
        count: usize,
    ) -> Vec<Value> {
        let read = stream.take(count).map(Value::Array).collect::<Vec<_>>();
        match tokio::time::timeout(Duration::from_secs(1), read).await {
            Ok(chunks) => chunks,
            Err(_) => panic!("expected {count} chunks"),
        }
    }

    #[tokio::test]
    async fn subscribers_get_the_chunks_node_sends() -> Result<(), String> {
        let recorded = include_str!("../../../fixtures/golden/subscribeServerLifecycle/node.json");
        let recorded: Value = serde_json::from_str(recorded).map_err(|e| e.to_string())?;
        let list = |value: &Value| value.as_array().cloned().unwrap_or_default();
        let input = |event: &Value| {
            let mut event = event.clone();
            if let Some(event) = event.as_object_mut() {
                event.shift_remove("sequence");
            }
            event
        };
        let (early, late) = (list(&recorded["early"]), list(&recorded["late"]));
        let service = layer();
        for event in list(&early[0]) {
            service.publish(input(&event));
        }
        let mut first = Box::pin(service.subscribe());
        assert_eq!(next_chunks(&mut first, 1).await, early[..1]);
        for event in list(&recorded["published"]) {
            service.publish(event);
        }
        assert_eq!(next_chunks(&mut first, early.len() - 1).await, early[1..]);
        let mut second = Box::pin(service.subscribe());
        assert_eq!(next_chunks(&mut second, late.len()).await, late);
        let more = service.publish(event("welcome"));
        assert_eq!(next_chunks(&mut second, 1).await, [json!([more])]);
        Ok(())
    }

    #[tokio::test]
    async fn await_ready_completes_on_the_first_ready_event() {
        let service = layer();
        service.publish(event("welcome"));
        let waiting = tokio::time::timeout(Duration::from_millis(20), service.await_ready()).await;
        assert!(waiting.is_err(), "not ready before the first ready event");
        let ready = service.publish(event("ready"));
        assert_eq!(ready["type"], json!("ready"));
        let resolved = tokio::time::timeout(Duration::from_secs(1), service.await_ready()).await;
        assert!(resolved.is_ok(), "ready must resolve after a ready event");
        // A second ready still resolves immediately.
        service.publish(event("ready"));
        let again = tokio::time::timeout(Duration::from_secs(1), service.await_ready()).await;
        assert!(again.is_ok(), "ready stays resolved");
    }
}

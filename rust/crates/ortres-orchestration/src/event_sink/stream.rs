#![allow(dead_code)]

//! `stream` and the live events of `apps/server/src/orchestration-v2/EventSink.ts`.

use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use futures::stream::{self, BoxStream, StreamExt, TryStreamExt};
use ortres_store::thread_event_wire::project_stored_event_for_wire;
use serde::{Serialize, Serializer};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::event_store::{EventStoreV2Error, EventStoreV2Shape, OrchestrationV2StoredEvent};
use crate::live_stream_budget::{ReplayLiveInput, replay_and_buffer_projected_live_events};

const CATCH_UP_PAGE_SIZE: usize = 256;

/// A stored event, shared by every stream it goes to.
pub type StreamEvent = Arc<OrchestrationV2StoredEvent>;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct StreamInput {
    pub thread_id: Option<String>,
    pub after_sequence: Option<f64>,
    pub event_type: Option<String>,
    /// For a client: events as they go over the wire, and an error for a reader that falls behind.
    /// Other streams keep every event until it is read.
    pub bounded: bool,
}

/// An event with its wire projection, made for the first stream that wants it.
#[derive(Debug, Clone)]
struct LiveEvent {
    stored: StreamEvent,
    wire: Arc<OnceLock<Option<StreamEvent>>>,
}

impl LiveEvent {
    fn new(stored: OrchestrationV2StoredEvent) -> Self {
        Self {
            stored: Arc::new(stored),
            wire: Arc::default(),
        }
    }

    fn sequence(&self) -> f64 {
        let sequence = self.stored.get("sequence").and_then(Value::as_f64);
        sequence.unwrap_or(f64::NAN)
    }

    fn text(&self, pointer: &str) -> Option<&str> {
        self.stored.pointer(pointer).and_then(Value::as_str)
    }

    fn for_wire(&self) -> Option<StreamEvent> {
        let project = || project_stored_event_for_wire(&self.stored);
        self.wire.get_or_init(project).clone()
    }
}

struct Follower {
    event_type: Option<String>,
    events: UnboundedSender<LiveEvent>,
}

/// `liveEvents` and `liveEventsByType`: a follower of one type is not sent the others, so it does
/// not hold them while it is slow.
#[derive(Clone, Default)]
pub struct LiveEvents {
    followers: Arc<Mutex<Vec<Follower>>>,
}

impl LiveEvents {
    fn followers(&self) -> MutexGuard<'_, Vec<Follower>> {
        self.followers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn follow(&self, event_type: Option<String>) -> UnboundedReceiver<LiveEvent> {
        let (events, receiver) = unbounded_channel();
        self.followers().push(Follower { event_type, events });
        receiver
    }

    pub fn is_followed(&self) -> bool {
        !self.followers().is_empty()
    }

    /// `publishLiveEvents`.
    pub fn publish(&self, stored_events: Vec<OrchestrationV2StoredEvent>) {
        let events: Vec<_> = stored_events.into_iter().map(LiveEvent::new).collect();
        self.followers().retain(|follower| {
            let wanted = |event: &&LiveEvent| {
                follower.event_type.is_none()
                    || follower.event_type.as_deref() == event.text("/event/type")
            };
            !follower.events.is_closed()
                && events
                    .iter()
                    .filter(wanted)
                    .all(|event| follower.events.send(event.clone()).is_ok())
        });
    }
}

fn received(receiver: UnboundedReceiver<LiveEvent>) -> BoxStream<'static, LiveEvent> {
    stream::unfold(receiver, |mut receiver| async move {
        receiver.recv().await.map(|event| (event, receiver))
    })
    .boxed()
}

pub(super) fn read_cause(error: &EventStoreV2Error) -> Value {
    serde_json::to_value(error).unwrap_or_else(|_| json!({ "message": error.to_string() }))
}

/// `catchUp`: the matching stored events after `after`, a page at a time.
fn catch_up(
    store: Arc<dyn EventStoreV2Shape>,
    input: &StreamInput,
    after: f64,
    through: f64,
) -> BoxStream<'static, Result<LiveEvent, Value>> {
    let (thread_id, event_type) = (input.thread_id.clone(), input.event_type.clone());
    stream::try_unfold(Some(after), move |after| {
        let (store, thread_id, event_type) = (store.clone(), thread_id.clone(), event_type.clone());
        async move {
            let Some(after) = after else {
                return Ok::<_, Value>(None);
            };
            let limit = Some(CATCH_UP_PAGE_SIZE as f64);
            let events: Vec<_> = store
                .read(Some(after), Some(through), thread_id, event_type, limit)
                .map_ok(LiveEvent::new)
                .try_collect()
                .await
                .map_err(|error| read_cause(&error))?;
            let next = (events.last().map(LiveEvent::sequence))
                .filter(|last| events.len() == CATCH_UP_PAGE_SIZE && *last < through);
            Ok(Some((stream::iter(events.into_iter().map(Ok)), next)))
        }
    })
    .try_flatten()
    .boxed()
}

/// What a bounded stream holds back: an event for the wire, or the failure that ends the stream.
/// The buffer reads `sequence` from it.
#[derive(Serialize)]
#[serde(untagged)]
enum Buffered {
    Event(#[serde(serialize_with = "serialize_shared")] StreamEvent),
    Failed { sequence: f64, cause: Value },
}

fn serialize_shared<S: Serializer>(event: &StreamEvent, serializer: S) -> Result<S::Ok, S::Error> {
    event.as_ref().serialize(serializer)
}

fn buffered(event: Result<LiveEvent, Value>) -> Buffered {
    match event {
        Ok(event) => match event.for_wire() {
            Some(projected) => Buffered::Event(projected),
            None => Buffered::Failed {
                sequence: event.sequence(),
                cause: json!({ "message": "Could not encode a stored event for the wire." }),
            },
        },
        Err(cause) => Buffered::Failed {
            sequence: 0.0,
            cause,
        },
    }
}

/// `replayAndBufferProjectedLiveEvents` as `stream` calls it.
fn bounded_events(
    store: Arc<dyn EventStoreV2Shape>,
    live: LiveEvents,
    input: StreamInput,
) -> BoxStream<'static, Result<StreamEvent, Value>> {
    // The buffer's own inputs cannot fail, so a failed high-water read is replayed as an item.
    let unread = Arc::new(OnceLock::new());
    let after = input.after_sequence.unwrap_or(0.0);
    let latest = {
        let (store, unread) = (store.clone(), unread.clone());
        async move {
            store.latest_sequence(None).await.unwrap_or_else(|error| {
                let _ = unread.set(read_cause(&error));
                0.0
            })
        }
    };
    let (event_type, thread_id) = (input.event_type.clone(), input.thread_id.clone());
    let batches = replay_and_buffer_projected_live_events(
        ReplayLiveInput {
            subscribe: Box::new(move || received(live.follow(event_type)).map(Ok).boxed()),
            latest_sequence: Box::pin(latest),
            replay: Box::new(move |through| match unread.get() {
                Some(cause) => stream::iter([Err(cause.clone())]).boxed(),
                None => catch_up(store.clone(), &input, after, through),
            }),
            after_sequence: Some(after),
            filter: Some(Box::new(move |event: &Result<LiveEvent, Value>| {
                event.as_ref().map_or(true, |event| {
                    thread_id.is_none() || thread_id.as_deref() == event.text("/event/threadId")
                })
            })),
            project: Box::new(buffered),
        },
        None,
    );
    batches
        .map(|batch| {
            let events = match batch {
                Ok(batch) => batch
                    .into_iter()
                    .map(|item| match item {
                        Buffered::Event(event) => Ok(event),
                        Buffered::Failed { cause, .. } => Err(cause),
                    })
                    .collect(),
                Err(error) => vec![Err(json!({
                    "_tag": "LiveStreamBufferError",
                    "message": error.message,
                }))],
            };
            stream::iter(events)
        })
        .flatten()
        .boxed()
}

fn all_events(
    store: Arc<dyn EventStoreV2Shape>,
    live: LiveEvents,
    input: StreamInput,
) -> BoxStream<'static, Result<StreamEvent, Value>> {
    stream::once(async move {
        let live = received(live.follow(input.event_type.clone()));
        let high_water = store.latest_sequence(None).await;
        let high_water = high_water.map_err(|error| read_cause(&error))?;
        let after = input.after_sequence.unwrap_or(0.0);
        let replay = catch_up(store, &input, after, high_water);
        let live = live.filter(move |event| {
            let thread_id = input.thread_id.as_deref();
            let follows = event.sequence() > high_water.max(after)
                && (thread_id.is_none() || thread_id == event.text("/event/threadId"));
            async move { follows }
        });
        Ok::<_, Value>(replay.chain(live.map(Ok)))
    })
    .try_flatten()
    .map_ok(|event| event.stored)
    .boxed()
}

/// `stream`, up to its first error.
pub(super) fn events(
    store: Arc<dyn EventStoreV2Shape>,
    live: LiveEvents,
    input: StreamInput,
) -> BoxStream<'static, Result<StreamEvent, Value>> {
    let events = if input.bounded {
        bounded_events(store, live, input)
    } else {
        all_events(store, live, input)
    };
    stream::unfold(Some(events), |events| async move {
        let mut events = events?;
        let event = events.next().await?;
        let rest = event.is_ok().then_some(events);
        Some((event, rest))
    })
    .boxed()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::super::sql_context::SqlEventSink;
    use super::super::test_fixture::{
        BlockedRead, BlockedStore, Gate, NOW, created, event, execute, retitled, run, sequences,
        sink, writes,
    };
    use super::super::{EventSinkStreamError, EventSinkWriteError};
    use super::*;
    use crate::live_stream_budget::LIVE_STREAM_MAX_ITEMS;

    type Written = Result<Vec<Value>, EventSinkWriteError>;

    async fn write(sink: &SqlEventSink, events: Vec<Value>) -> Vec<f64> {
        let written: Written = sink.write(writes(events)).await;
        sequences(&written.unwrap())
    }

    fn after(thread_id: &str, sequence: f64, bounded: bool) -> StreamInput {
        StreamInput {
            thread_id: Some(thread_id.to_owned()),
            after_sequence: Some(sequence),
            bounded,
            ..Default::default()
        }
    }

    async fn next(
        stream: &mut BoxStream<'static, Result<StreamEvent, EventSinkStreamError>>,
    ) -> StreamEvent {
        stream.next().await.unwrap().unwrap()
    }

    // FoundationPersistence.test.ts:956
    #[tokio::test]
    async fn projects_oversized_tool_bodies_once_before_replay_and_live_retention() {
        let sink = sink();
        let thread_id = "thread:large";
        let output = json!({ "content": [{
            "type": "text", "text": format!("first line\n{}", "x".repeat(9 * 1024 * 1024)),
        }] });
        let tool = json!({
            "id": "tool:large", "type": "dynamic_tool", "threadId": thread_id, "runId": null,
            "nodeId": null, "providerThreadId": null, "providerTurnId": null,
            "nativeItemRef": null, "parentItemId": null, "ordinal": 1, "status": "running",
            "title": "Large tool", "toolName": "mcp__large_tool", "input": { "query": "details" },
            "output": output, "startedAt": NOW, "completedAt": null, "updatedAt": NOW,
        });
        let update = |id: &str, payload: Value| event(id, "turn-item.updated", thread_id, payload);
        let history = vec![
            created("event:large:created", thread_id),
            update("event:large:replay", tool.clone()),
        ];
        let created = write(&sink, history).await[0];
        let mut first = sink.stream(after(thread_id, created, true));
        let mut second = sink.stream(after(thread_id, created, true));
        let replayed = next(&mut first).await;
        next(&mut second).await;

        let mut completed = tool.clone();
        completed["status"] = json!("completed");
        completed["completedAt"] = json!(NOW);
        let completed = write(&sink, vec![update("event:large:live", completed)]).await;
        let live = next(&mut first).await;
        assert_eq!(sequences(std::slice::from_ref(&live)), completed);
        assert!(Arc::ptr_eq(&live, &next(&mut second).await));
        for stored in [replayed, live] {
            assert!(serde_json::to_vec(stored.as_ref()).unwrap().len() < 4_000);
            assert_eq!(stored["event"]["type"], json!("turn-item.updated"));
            assert_eq!(stored["event"]["payload"]["type"], json!("dynamic_tool"));
            assert_eq!(stored["event"]["payload"].get("output"), None);
        }

        let mut full = sink.stream(after(thread_id, completed[0] - 1.0, false));
        assert_eq!(next(&mut full).await["event"]["payload"]["output"], output);
    }

    /// Holds one kind of read of `sink` at the returned gate.
    fn blocked(sink: &mut SqlEventSink, read: BlockedRead) -> Arc<Gate> {
        let gate = Arc::new(Gate::default());
        sink.writes.event_store = Arc::new(BlockedStore {
            inner: sink.writes.event_store.clone(),
            blocked: read,
            gate: gate.clone(),
        });
        gate
    }

    // FoundationPersistence.test.ts:1063, both phases
    #[tokio::test]
    async fn bounds_live_events_while_a_read_is_blocked() {
        for read in [BlockedRead::HighWater, BlockedRead::Replay] {
            let mut sink = sink();
            let thread_id = "thread:blocked";
            let created = write(&sink, vec![created("event:created", thread_id)]).await[0];
            let gate = blocked(&mut sink, read);
            let stream = sink.stream(after(thread_id, created, true));
            let reader = tokio::spawn(stream.collect::<Vec<_>>());
            gate.reached.notified().await;
            write(
                &sink,
                retitled("event", thread_id, LIVE_STREAM_MAX_ITEMS + 1),
            )
            .await;
            gate.left.notified().await;
            let mut results = reader.await.unwrap();
            assert_eq!(results.len(), 1, "{read:?}");
            let cause = results.remove(0).unwrap_err().cause.unwrap();
            assert_eq!(cause["_tag"], json!("LiveStreamBufferError"));
        }
    }

    // FoundationPersistence.test.ts:1117
    #[tokio::test]
    async fn keeps_internal_streams_subscribed_while_replay_is_blocked_beyond_the_buffer_cap() {
        let mut sink = sink();
        let thread_id = "thread:burst";
        let count = LIVE_STREAM_MAX_ITEMS + 1;
        let created = write(&sink, vec![created("event:created", thread_id)]).await[0];
        let gate = blocked(&mut sink, BlockedRead::HighWater);
        let stream = sink.stream(after(thread_id, created, false));
        let reader = tokio::spawn(stream.take(count).try_collect::<Vec<_>>());
        gate.reached.notified().await;
        let written = write(&sink, retitled("event", thread_id, count)).await;
        gate.release.notify_one();
        assert_eq!(sequences(&reader.await.unwrap().unwrap()), written);
    }

    // FoundationPersistence.test.ts:1165
    #[tokio::test]
    async fn filters_worker_replay_and_live_queues_without_losing_matching_events() {
        let sink = sink();
        let (thread_id, other) = ("thread:worker", "thread:other");
        let run_event = |id: &str, thread_id: &str, status: &str| {
            let run = run(thread_id, &format!("run:{thread_id}"), status);
            event(id, "run.updated", thread_id, run)
        };
        let history = write(
            &sink,
            vec![
                created("event:created", thread_id),
                created("event:other", other),
                run_event("event:history", thread_id, "completed"),
                run_event("event:other-history", other, "completed"),
            ],
        )
        .await;
        execute(
            &sink,
            &format!(
                "UPDATE orchestration_events SET payload_json = 'unreadable unrelated payload'
                 WHERE sequence = {}",
                history[0]
            ),
        );
        let mut stream = sink.stream(StreamInput {
            thread_id: Some(thread_id.to_owned()),
            event_type: Some("run.updated".to_owned()),
            ..Default::default()
        });
        assert_eq!(sequences(&[next(&mut stream).await]), [history[2]]);

        let follower = sink.live.follow(Some("run.updated".to_owned()));
        write(
            &sink,
            retitled("event:output", thread_id, LIVE_STREAM_MAX_ITEMS + 1),
        )
        .await;
        assert!(follower.is_empty());
        let live = write(
            &sink,
            vec![
                run_event("event:live:1", thread_id, "interrupted"),
                run_event("event:live:2", thread_id, "failed"),
            ],
        )
        .await;
        let received = [next(&mut stream).await, next(&mut stream).await];
        assert_eq!(sequences(&received), live);
    }

    // FoundationPersistence.test.ts:1254, also for a bounded stream
    #[tokio::test]
    async fn paginates_catch_up_beyond_the_event_store_read_limit() {
        let sink = sink();
        let count = 1_005;
        let mut events = vec![created("event:created", "thread:catch-up")];
        events.extend(retitled("event", "thread:catch-up", count - 1));
        let written = write(&sink, events).await;
        assert_eq!(written, (1..=count).map(|n| n as f64).collect::<Vec<_>>());
        for bounded in [false, true] {
            let stream = sink.stream(StreamInput {
                after_sequence: Some(0.0),
                bounded,
                ..Default::default()
            });
            let replayed: Vec<_> = stream.take(count).try_collect().await.unwrap();
            assert_eq!(sequences(&replayed), written);
        }
    }

    // FoundationPersistence.test.ts:1291
    #[tokio::test]
    async fn does_not_lose_or_duplicate_events_between_catch_up_and_live() {
        let sink = sink();
        let thread_id = "thread:race";
        let mut last = write(&sink, vec![created("event:created", thread_id)]).await[0];
        for next_event in retitled("event", thread_id, 32) {
            let id = next_event["id"].clone();
            let mut stream = sink.stream(after(thread_id, last, false));
            let reader = tokio::spawn(async move { next(&mut stream).await });
            tokio::task::yield_now().await;
            let written = write(&sink, vec![next_event]).await;
            let received = reader.await.unwrap();
            assert_eq!(sequences(std::slice::from_ref(&received)), written);
            assert_eq!(received["event"]["id"], id);
            last = written[0];
        }
    }

    #[tokio::test]
    async fn a_dropped_stream_stops_following() {
        let sink = sink();
        let mut stream = sink.stream(StreamInput::default());
        assert!(!sink.live.is_followed());
        assert!(futures::poll!(stream.next()).is_pending());
        assert!(sink.live.is_followed());
        drop(stream);
        write(&sink, vec![created("event:created", "thread:1")]).await;
        assert!(!sink.live.is_followed());
    }

    #[test]
    fn an_event_the_wire_cannot_carry_ends_a_bounded_stream_in_its_place() {
        let stored = json!({ "sequence": 7, "event": { "type": "turn-item.updated" } });
        let failed = serde_json::to_value(buffered(Ok(LiveEvent::new(stored)))).unwrap();
        assert_eq!(failed["sequence"], json!(7.0));
        assert!(failed["cause"]["message"].is_string());
    }
}

#![allow(dead_code)]

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use futures::{Stream, StreamExt};
use serde_json::{Value, json};
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;

use crate::live_stream_budget::{
    LiveStreamBudget, LiveStreamBufferError, LiveStreamLimits, RetainedLiveItem,
    make_live_stream_budget,
};

pub const COALESCE_WINDOW: Duration = Duration::from_millis(50);
pub const MAX_PENDING_UPDATES: usize = 512;

/// `ThreadLiveEvent`: the JSON of an `OrchestrationV2ThreadStreamItem` with `kind: "event"`.
pub type ThreadLiveEvent = Value;
/// `ThreadLiveInput`: a `ThreadLiveEvent` or `{ "kind": "synchronized" }`.
pub type ThreadLiveInput = Value;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn event_type(input: &ThreadLiveEvent) -> Option<&str> {
    input
        .get("event")
        .and_then(|event| event.get("type"))
        .and_then(Value::as_str)
}

fn event_payload(input: &ThreadLiveEvent) -> Option<&Value> {
    input.get("event").and_then(|event| event.get("payload"))
}

/// `coalescibleUpdateKey`.
pub fn coalescible_update_key(input: &ThreadLiveEvent) -> Option<String> {
    let event = input.get("event")?;
    let thread_id = event.get("threadId").and_then(Value::as_str).unwrap_or("");
    let run_id = event.get("runId").and_then(Value::as_str).unwrap_or("");
    let kind = event.get("type").and_then(Value::as_str)?;
    let prefix = format!("{thread_id}\u{0000}{run_id}\u{0000}{kind}");
    let payload = event_payload(input)?;
    if kind == "message.updated" {
        return (payload.get("role").and_then(Value::as_str) == Some("assistant")
            && payload.get("streaming").and_then(Value::as_bool) == Some(true))
        .then(|| {
            format!(
                "{prefix}\u{0000}{}",
                payload.get("id").and_then(Value::as_str).unwrap_or("")
            )
        });
    }
    if kind != "turn-item.updated"
        || payload.get("status").and_then(Value::as_str) != Some("running")
    {
        return None;
    }
    let payload_type = payload.get("type").and_then(Value::as_str)?;
    match payload_type {
        "assistant_message" | "reasoning" => {
            if payload.get("streaming").and_then(Value::as_bool) != Some(true) {
                return None;
            }
        }
        "command_execution" | "file_change" | "file_search" | "web_search" | "dynamic_tool" => {}
        _ => return None,
    }
    Some(format!(
        "{prefix}\u{0000}{payload_type}\u{0000}{}",
        payload.get("id").and_then(Value::as_str).unwrap_or("")
    ))
}

/// `coalesceLiveUpdatedEvents`.
pub fn coalesce_live_updated_events(events: &[ThreadLiveEvent]) -> Vec<ThreadLiveEvent> {
    let mut latest_updates: HashMap<String, usize> = HashMap::new();
    let mut superseded: HashSet<usize> = HashSet::new();
    let mut pending_keys: HashMap<String, String> = HashMap::new();
    for (index, event) in events.iter().enumerate() {
        let Some(key) = coalescible_update_key(event) else {
            latest_updates.clear();
            pending_keys.clear();
            continue;
        };
        let event_type = event_type(event).unwrap_or("").to_owned();
        if let Some(pending_key) = pending_keys.get(&event_type)
            && pending_key != &key
        {
            latest_updates.clear();
        }
        pending_keys.insert(event_type, key.clone());
        if let Some(previous) = latest_updates.get(&key) {
            superseded.insert(*previous);
        }
        latest_updates.insert(key, index);
    }
    events
        .iter()
        .enumerate()
        .filter(|(index, _)| !superseded.contains(index))
        .map(|(_, event)| event.clone())
        .collect()
}

struct State {
    closed: bool,
    ended: bool,
    window_generation: u64,
    window_task: Option<JoinHandle<()>>,
    pending_updates: Vec<RetainedLiveItem<ThreadLiveEvent>>,
    latest_updates: HashMap<String, RetainedLiveItem<ThreadLiveEvent>>,
    pending_keys: HashMap<String, String>,
    queue: VecDeque<RetainedLiveItem<ThreadLiveInput>>,
    source_error: Option<String>,
}

struct Inner {
    budget: LiveStreamBudget,
    state: Mutex<State>,
    notify: Notify,
    closed_tx: watch::Sender<bool>,
}

struct InFlightGuard {
    inner: Arc<Inner>,
    items: Vec<RetainedLiveItem<ThreadLiveInput>>,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.inner.budget.release(&self.items);
    }
}

#[derive(Clone)]
pub struct ThreadLiveEventCoalescer {
    inner: Arc<Inner>,
}

fn cancel_window(state: &mut State) {
    if let Some(task) = state.window_task.take() {
        task.abort();
    }
}

fn flush_pending(inner: &Inner, state: &mut State) {
    if state.pending_updates.is_empty() {
        return;
    }
    let items = std::mem::take(&mut state.pending_updates);
    state.latest_updates.clear();
    state.pending_keys.clear();
    state.queue.extend(items);
    inner.notify.notify_one();
}

fn close_locked(inner: &Inner, state: &mut State) {
    if state.closed {
        return;
    }
    state.closed = true;
    state.ended = true;
    state.window_generation += 1;
    cancel_window(state);
    let pending = std::mem::take(&mut state.pending_updates);
    inner.budget.release(&pending);
    state.latest_updates.clear();
    state.pending_keys.clear();
    let queued: Vec<RetainedLiveItem<ThreadLiveInput>> = state.queue.drain(..).collect();
    inner.budget.release(&queued);
    inner.closed_tx.send_replace(true);
    inner.notify.notify_one();
}

fn new_coalescer(options: Option<LiveStreamLimits>) -> ThreadLiveEventCoalescer {
    let budget = make_live_stream_budget(options);
    let (closed_tx, _) = watch::channel(false);
    ThreadLiveEventCoalescer {
        inner: Arc::new(Inner {
            budget,
            state: Mutex::new(State {
                closed: false,
                ended: false,
                window_generation: 0,
                window_task: None,
                pending_updates: Vec::new(),
                latest_updates: HashMap::new(),
                pending_keys: HashMap::new(),
                queue: VecDeque::new(),
                source_error: None,
            }),
            notify: Notify::new(),
            closed_tx,
        }),
    }
}

fn on_window(inner: &Arc<Inner>, generation: u64) {
    let mut state = lock(&inner.state);
    if generation != state.window_generation {
        return;
    }
    state.window_task = None;
    flush_pending(inner, &mut state);
}

impl ThreadLiveEventCoalescer {
    async fn offer_all_inner(
        &self,
        inputs: Vec<ThreadLiveInput>,
    ) -> Result<(), LiveStreamBufferError> {
        let inner = Arc::clone(&self.inner);
        let mut state = lock(&inner.state);
        for input in inputs {
            if let Err(error) = inner.budget.check() {
                close_locked(&inner, &mut state);
                return Err(error);
            }
            if state.closed {
                return Err(inner
                    .budget
                    .check()
                    .err()
                    .unwrap_or_else(|| LiveStreamBufferError {
                        message: String::new(),
                    }));
            }
            let starts_window = state.pending_updates.is_empty();
            let kind = input
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let key = (kind == "event")
                .then(|| coalescible_update_key(&input))
                .flatten();
            if kind == "event"
                && let Some(key) = key
            {
                let item_type = event_type(&input).unwrap_or("").to_owned();
                if let Some(pending_key) = state.pending_keys.get(&item_type)
                    && pending_key != &key
                {
                    state.latest_updates.clear();
                }
                state.pending_keys.insert(item_type, key.clone());
                let previous = state.latest_updates.get(&key).cloned();
                let previous_items: Vec<RetainedLiveItem<ThreadLiveEvent>> =
                    previous.iter().cloned().collect();
                let replaced = match inner.budget.replace(&previous_items, vec![input]) {
                    Ok(items) => items,
                    Err(error) => {
                        close_locked(&inner, &mut state);
                        return Err(error);
                    }
                };
                let Some(item) = replaced.into_iter().next() else {
                    continue;
                };
                if let Some(previous) = previous
                    && let Some(position) = state
                        .pending_updates
                        .iter()
                        .position(|pending| pending == &previous)
                {
                    state.pending_updates.remove(position);
                }
                state.pending_updates.push(item.clone());
                state.latest_updates.insert(key, item);
                if starts_window {
                    state.window_generation += 1;
                    let generation = state.window_generation;
                    let timer_inner = Arc::clone(&inner);
                    state.window_task = Some(tokio::spawn(async move {
                        tokio::time::sleep(COALESCE_WINDOW).await;
                        on_window(&timer_inner, generation);
                    }));
                }
                if state.pending_updates.len() >= MAX_PENDING_UPDATES {
                    cancel_window(&mut state);
                    state.window_generation += 1;
                    flush_pending(&inner, &mut state);
                }
                continue;
            }

            if kind == "event" {
                match inner.budget.retain(input) {
                    Ok(item) => state.pending_updates.push(item),
                    Err(error) => {
                        close_locked(&inner, &mut state);
                        return Err(error);
                    }
                }
            }
            cancel_window(&mut state);
            state.window_generation += 1;
            flush_pending(&inner, &mut state);
            if kind == "synchronized" {
                let marker = match inner.budget.retain(json!({"kind": "synchronized"})) {
                    Ok(marker) => marker,
                    Err(error) => {
                        close_locked(&inner, &mut state);
                        return Err(error);
                    }
                };
                state.queue.push_back(marker);
                inner.notify.notify_one();
            }
        }
        Ok(())
    }

    /// `offer`.
    pub async fn offer(&self, input: ThreadLiveInput) -> Result<(), LiveStreamBufferError> {
        self.offer_all_inner(vec![input]).await
    }

    /// `offerAll`.
    pub async fn offer_all(
        &self,
        inputs: Vec<ThreadLiveInput>,
    ) -> Result<(), LiveStreamBufferError> {
        self.offer_all_inner(inputs).await
    }

    /// `end`: flushes pending updates and ends the stream.
    pub async fn end(&self) {
        let mut state = lock(&self.inner.state);
        cancel_window(&mut state);
        state.window_generation += 1;
        flush_pending(&self.inner, &mut state);
        state.ended = true;
        self.inner.notify.notify_one();
    }

    /// `close`: releases undelivered work and marks the coalescer closed.
    pub async fn close(&self) {
        close_locked(&self.inner, &mut lock(&self.inner.state));
    }

    /// `stream`: delivered milestones, one item at a time; errors come from the budget.
    pub fn stream(
        &self,
    ) -> impl Stream<Item = Result<ThreadLiveInput, LiveStreamBufferError>> + Send + 'static {
        let inner = Arc::clone(&self.inner);
        futures::stream::unfold(
            (
                inner,
                None::<InFlightGuard>,
                VecDeque::<ThreadLiveInput>::new(),
                false,
            ),
            |(inner, mut guard, mut outputs, mut error_yielded)| async move {
                loop {
                    if let Some(value) = outputs.pop_front() {
                        return Some((Ok(value), (inner, guard, outputs, error_yielded)));
                    }
                    drop(guard.take());
                    if let Some(error) = inner.budget.check().err() {
                        if !error_yielded {
                            error_yielded = true;
                            return Some((Err(error), (inner, guard, outputs, error_yielded)));
                        }
                        return None;
                    }
                    let items = {
                        let mut state = lock(&inner.state);
                        if !state.queue.is_empty() {
                            Some(state.queue.drain(..).collect::<Vec<_>>())
                        } else if state.ended || state.closed {
                            return None;
                        } else {
                            None
                        }
                    };
                    let Some(items) = items else {
                        inner.notify.notified().await;
                        continue;
                    };
                    let mut guard_items = Vec::with_capacity(items.len());
                    for item in items {
                        outputs.push_back(item.value.clone());
                        guard_items.push(item);
                    }
                    guard = Some(InFlightGuard {
                        inner: Arc::clone(&inner),
                        items: guard_items,
                    });
                }
            },
        )
        .boxed()
    }

    /// `failed`: waits for the budget overflow error.
    pub async fn failed(&self) -> LiveStreamBufferError {
        self.inner.budget.failed().await
    }

    /// `closed`: waits until cleanup has completed.
    pub async fn closed(&self) {
        let mut receiver = self.inner.closed_tx.subscribe();
        if *receiver.borrow() {
            return;
        }
        let _ = receiver.changed().await;
    }

    /// `usage` as `(retainedItems, retainedSerializedBytes)`.
    pub fn usage(&self) -> (usize, usize) {
        self.inner.budget.usage()
    }
}

/// `makeThreadLiveEventCoalescer`.
pub async fn make_thread_live_event_coalescer(
    options: Option<LiveStreamLimits>,
) -> ThreadLiveEventCoalescer {
    new_coalescer(options)
}

/// `coalesceThreadLiveStream`: coalesces a source stream; source errors propagate as `Err(String)`.
pub fn coalesce_thread_live_stream<S>(
    source: S,
) -> impl Stream<Item = Result<ThreadLiveInput, String>> + Send + 'static
where
    S: Stream<Item = Result<ThreadLiveEvent, String>> + Send + 'static,
{
    let coalescer = new_coalescer(None);
    let output = coalescer.stream();
    let inner = Arc::clone(&coalescer.inner);
    let watch_inner = Arc::clone(&inner);
    tokio::spawn(async move {
        let mut source = Box::pin(source);
        while let Some(item) = source.next().await {
            match item {
                Ok(event) => {
                    if coalescer.offer(event).await.is_err() {
                        break;
                    }
                }
                Err(error) => {
                    let mut state = lock(&inner.state);
                    state.source_error = Some(error);
                    close_locked(&inner, &mut state);
                    break;
                }
            }
        }
        if !lock(&inner.state).closed {
            coalescer.end().await;
        }
    });
    futures::stream::unfold(
        (output, watch_inner, false),
        |(mut output, inner, done)| async move {
            if done {
                return None;
            }
            match output.next().await {
                Some(Ok(value)) => Some((Ok(value), (output, inner, false))),
                Some(Err(error)) => Some((Err(error.message), (output, inner, false))),
                None => {
                    let error = lock(&inner.state).source_error.take();
                    error.map(|error| (Err(error), (output, inner, true)))
                }
            }
        },
    )
    .boxed()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::live_stream_budget::serialized_size;
    use pretty_assertions::assert_eq;
    use std::time::Duration;

    const THREAD: &str = "thread-coalescer-test";
    const RUN: &str = "run-coalescer-test";
    const NOW: &str = "2026-01-01T00:00:01.000Z";

    fn tool_activity(sequence: u64, tool_call_id: &str, run_id: &str, completed: bool) -> Value {
        json!({
            "kind": "event",
            "sequence": sequence,
            "event": {
                "id": format!("event-{sequence}"),
                "type": "turn-item.updated",
                "threadId": THREAD,
                "runId": run_id,
                "occurredAt": NOW,
                "payload": {
                    "id": tool_call_id,
                    "type": "command_execution",
                    "threadId": THREAD,
                    "runId": run_id,
                    "status": if completed {"completed"} else {"running"},
                    "title": "Editing app.ts",
                    "input": "echo app.ts",
                    "output": format!("output-{sequence}"),
                }
            }
        })
    }

    fn tool(sequence: u64) -> Value {
        tool_activity(sequence, "call-edit", RUN, false)
    }

    fn message(sequence: u64, text: &str) -> Value {
        json!({
            "kind": "event",
            "sequence": sequence,
            "event": {
                "id": format!("event-{sequence}"),
                "type": "message.updated",
                "threadId": THREAD,
                "runId": RUN,
                "payload": {
                    "id": format!("message-{sequence}"),
                    "role": "assistant",
                    "text": text,
                    "streaming": false,
                }
            }
        })
    }

    fn streaming_message(sequence: u64, id: &str, text: &str, streaming: bool) -> Value {
        json!({
            "kind": "event",
            "sequence": sequence,
            "event": {
                "id": format!("event-{sequence}"),
                "type": "message.updated",
                "threadId": THREAD,
                "runId": RUN,
                "payload": {
                    "id": id,
                    "role": "assistant",
                    "text": text,
                    "streaming": streaming,
                }
            }
        })
    }

    fn text_item(
        sequence: u64,
        id: &str,
        text: &str,
        item_type: &str,
        status: &str,
        streaming: bool,
    ) -> Value {
        json!({
            "kind": "event",
            "sequence": sequence,
            "event": {
                "id": format!("event-{sequence}"),
                "type": "turn-item.updated",
                "threadId": THREAD,
                "runId": RUN,
                "payload": {
                    "id": id,
                    "type": item_type,
                    "threadId": THREAD,
                    "runId": RUN,
                    "status": status,
                    "text": text,
                    "streaming": streaming,
                }
            }
        })
    }

    fn sequences(inputs: &[ThreadLiveInput]) -> Vec<Value> {
        inputs
            .iter()
            .map(|input| {
                if input.get("kind").and_then(Value::as_str) == Some("event") {
                    input["sequence"].clone()
                } else {
                    input["kind"].clone()
                }
            })
            .collect()
    }

    fn collected_sequences(inputs: &[ThreadLiveInput]) -> Vec<Value> {
        sequences(inputs)
    }

    async fn collect_stream<S, E>(stream: S) -> Vec<ThreadLiveInput>
    where
        S: Stream<Item = Result<ThreadLiveInput, E>>,
    {
        stream
            .filter_map(|item| async move { item.ok() })
            .collect()
            .await
    }

    #[tokio::test]
    async fn replaces_superseded_tool_output_before_charging_the_item_budget() {
        let updates: Vec<Value> = (1..=1_100).map(tool).collect();
        let latest = updates.last().unwrap().clone();
        let coalescer = make_thread_live_event_coalescer(Some(LiveStreamLimits {
            max_items: Some(1),
            max_serialized_bytes: None,
        }))
        .await;
        coalescer.offer_all(updates).await.expect("offer");
        assert_eq!(coalescer.usage(), (1, serialized_size(&latest)));
        coalescer.end().await;
        let collected = collect_stream(coalescer.stream()).await;
        assert_eq!(collected, vec![latest.clone()]);
        assert_eq!(coalescer.usage(), (0, 0));
    }

    #[tokio::test]
    async fn replaces_superseded_tool_output_before_charging_the_byte_budget() {
        let updates: Vec<Value> = (1..=1_100).map(tool).collect();
        let latest = updates.last().unwrap().clone();
        let coalescer = make_thread_live_event_coalescer(Some(LiveStreamLimits {
            max_items: None,
            max_serialized_bytes: Some(serialized_size(&latest)),
        }))
        .await;
        coalescer.offer_all(updates).await.expect("offer");
        assert_eq!(coalescer.usage(), (1, serialized_size(&latest)));
        coalescer.end().await;
        assert_eq!(collect_stream(coalescer.stream()).await, vec![latest]);
        assert_eq!(coalescer.usage(), (0, 0));
    }

    #[tokio::test]
    async fn handles_a_tool_output_burst_larger_than_the_default_eight_mib_buffer() {
        let coalescer = make_thread_live_event_coalescer(None).await;
        let updates: Vec<Value> = (1..=150)
            .map(|sequence| {
                let mut event = tool(sequence);
                event["event"]["payload"]["output"] = json!("x".repeat(64 * 1024));
                event
            })
            .collect();
        let latest = updates.last().unwrap().clone();
        coalescer.offer_all(updates).await.expect("offer");
        coalescer.end().await;
        assert_eq!(collect_stream(coalescer.stream()).await, vec![latest]);
    }

    #[tokio::test]
    async fn still_fails_when_a_single_replacement_exceeds_the_byte_budget() {
        let first = tool(1);
        let coalescer = make_thread_live_event_coalescer(Some(LiveStreamLimits {
            max_items: None,
            max_serialized_bytes: Some(serialized_size(&first)),
        }))
        .await;
        coalescer.offer(first).await.expect("offer first");
        let mut overflow = tool(2);
        overflow["event"]["payload"]["output"] = json!("x".repeat(2_000));
        assert!(coalescer.offer(overflow).await.is_err());
        coalescer.closed().await;
        assert_eq!(coalescer.usage(), (0, 0));
    }

    #[test]
    fn preserves_tool_call_identity_switches_as_insertion_order_boundaries() {
        let events = vec![
            tool_activity(1, "call-a", RUN, false),
            tool_activity(2, "call-b", RUN, false),
            tool_activity(3, "call-a", RUN, false),
        ];
        assert_eq!(
            sequences(&coalesce_live_updated_events(&events)),
            vec![json!(1), json!(2), json!(3)]
        );
    }

    #[test]
    fn does_not_coalesce_stable_tool_calls_across_turns() {
        let events = vec![
            tool_activity(1, "call-edit", "turn-old", false),
            tool_activity(2, "call-edit", "turn-new", false),
        ];
        assert_eq!(
            sequences(&coalesce_live_updated_events(&events)),
            vec![json!(1), json!(2)]
        );
    }

    #[test]
    fn flushes_a_stable_update_run_before_a_completion_boundary() {
        let events = vec![
            tool(1),
            tool(2),
            tool_activity(3, "call-edit", RUN, true),
            tool(4),
        ];
        assert_eq!(
            sequences(&coalesce_live_updated_events(&events)),
            vec![json!(2), json!(3), json!(4)]
        );
    }

    #[test]
    fn keeps_the_latest_full_text_in_sequence_order_and_state_after_every_survivor() {
        let events = vec![
            streaming_message(1, "shared", "H", true),
            text_item(2, "shared", "H", "assistant_message", "running", true),
            text_item(3, "reasoning", "Think", "reasoning", "running", true),
            tool(4),
            text_item(5, "unique", "Keep me", "assistant_message", "running", true),
            streaming_message(6, "shared", "Hello", true),
            text_item(7, "shared", "Hello", "assistant_message", "running", true),
            text_item(
                8,
                "reasoning",
                "Thinking done",
                "reasoning",
                "running",
                true,
            ),
            tool(9),
            streaming_message(10, "shared", "Hello!", false),
            text_item(
                11,
                "shared",
                "Hello!",
                "assistant_message",
                "completed",
                false,
            ),
        ];
        let survivors = coalesce_live_updated_events(&events);
        assert_eq!(survivors, events);
        let latest_state = |input: &[ThreadLiveEvent]| {
            let mut state: std::collections::HashMap<String, Value> = HashMap::new();
            for event in input {
                let event_type = event_type(event).unwrap_or("").to_owned();
                let id = event_payload(event)
                    .and_then(|payload| payload.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                state.insert(
                    format!("{event_type}:{id}"),
                    event_payload(event).unwrap().clone(),
                );
            }
            state
        };
        for index in 0..survivors.len() {
            let received = &survivors[..=index];
            let cursor = received.last().unwrap()["sequence"].as_u64().unwrap();
            let mut combined = received.to_vec();
            let remaining: Vec<ThreadLiveEvent> = events
                .iter()
                .filter(|event| event["sequence"].as_u64().unwrap() > cursor)
                .cloned()
                .collect();
            combined.extend(coalesce_live_updated_events(&remaining));
            assert_eq!(latest_state(&combined), latest_state(&events));
        }
    }

    #[test]
    fn preserves_assistant_message_identity_changes_as_boundaries() {
        let events = vec![
            streaming_message(1, "message-a", "text-1", true),
            text_item(2, "item-a", "text-2", "assistant_message", "running", true),
            streaming_message(3, "message-b", "text-3", true),
            text_item(4, "item-b", "text-4", "assistant_message", "running", true),
            streaming_message(5, "message-a", "text-5", true),
            text_item(6, "item-a", "text-6", "assistant_message", "running", true),
        ];
        assert_eq!(coalesce_live_updated_events(&events), events);
    }

    #[tokio::test]
    async fn preserves_turn_item_insertion_and_partial_timeline_state_after_every_survivor_cursor()
    {
        let reasoning = |sequence: u64, id: &str, text: &str, completed: bool| {
            let mut event = text_item(
                sequence,
                id,
                text,
                "reasoning",
                if completed { "completed" } else { "running" },
                !completed,
            );
            event["event"]["runId"] = Value::Null;
            event["event"]["payload"]["runId"] = Value::Null;
            event
        };
        let events = vec![
            reasoning(1, "a", "A", false),
            reasoning(2, "b", "B", false),
            reasoning(3, "a", "AA", false),
            reasoning(4, "a", "Final A", true),
            reasoning(5, "b", "Final B", true),
        ];
        let survivors = collect_stream(coalesce_thread_live_stream(futures::stream::iter(
            events.clone().into_iter().map(Ok),
        )))
        .await;
        assert_eq!(sequences(&survivors), sequences(&events));
        let latest_texts = |input: &[ThreadLiveInput]| {
            let mut latest: Vec<(String, String)> = Vec::new();
            for event in input {
                if event.get("kind").and_then(Value::as_str) != Some("event") {
                    continue;
                }
                let payload = &event["event"]["payload"];
                if payload.get("type").and_then(Value::as_str) != Some("reasoning") {
                    continue;
                }
                let id = payload["id"].as_str().unwrap().to_owned();
                let text = payload["text"].as_str().unwrap().to_owned();
                if let Some(entry) = latest.iter_mut().find(|(existing, _)| existing == &id) {
                    entry.1 = text;
                } else {
                    latest.push((id, text));
                }
            }
            latest
        };
        assert_eq!(
            latest_texts(&survivors),
            vec![
                ("a".to_owned(), "Final A".to_owned()),
                ("b".to_owned(), "Final B".to_owned())
            ]
        );
    }

    #[tokio::test]
    async fn flushes_text_at_synchronization_and_completion_boundaries() {
        let coalescer = make_thread_live_event_coalescer(None).await;
        let events = vec![
            streaming_message(1, "message", "text-1", true),
            text_item(2, "item", "text-2", "reasoning", "running", true),
            streaming_message(3, "message", "text-3", true),
            text_item(4, "item", "text-4", "reasoning", "running", true),
            json!({"kind": "synchronized"}),
            streaming_message(5, "message", "text-5", true),
            text_item(6, "item", "text-6", "reasoning", "running", true),
            streaming_message(7, "message", "Final answer", false),
            text_item(8, "item", "Final answer", "reasoning", "completed", false),
            streaming_message(9, "message", "text-9", true),
            text_item(10, "item", "text-10", "reasoning", "running", true),
        ];
        coalescer.offer_all(events.clone()).await.expect("offer");
        coalescer.end().await;
        let collected = collect_stream(coalescer.stream()).await;
        assert_eq!(
            collected_sequences(&collected),
            collected_sequences(&events[2..])
        );
        assert_eq!(coalescer.usage(), (0, 0));
    }

    #[tokio::test]
    async fn flushes_growing_text_on_the_fixed_window_and_charges_only_unacknowledged_survivors() {
        let coalescer = make_thread_live_event_coalescer(None).await;
        let first = vec![
            streaming_message(1, "message", "Ã©", true),
            text_item(2, "item", "Ã©", "assistant_message", "running", true),
        ];
        let latest = vec![
            streaming_message(3, "message", "Ã©Ã©", true),
            text_item(4, "item", "Ã©Ã©", "assistant_message", "running", true),
        ];
        let serialized = |events: &[Value]| events.iter().map(serialized_size).sum::<usize>();
        coalescer.offer_all(first).await.expect("first");
        tokio::time::sleep(Duration::from_millis(40)).await;
        coalescer.offer_all(latest.clone()).await.expect("latest");
        assert_eq!(coalescer.usage(), (2, serialized(&latest)));
        tokio::time::sleep(Duration::from_millis(20)).await;
        let expected_usage = (2, serialized(&latest));
        assert_eq!(coalescer.usage(), expected_usage);
        let mut stream = Box::pin(coalescer.stream());
        let pulled = vec![
            stream.next().await.expect("one").expect("ok"),
            stream.next().await.expect("two").expect("ok"),
        ];
        assert_eq!(pulled, latest);
        assert_eq!(coalescer.usage(), expected_usage);
        let next = vec![
            streaming_message(5, "message", "text-5", true),
            text_item(6, "item", "text-6", "assistant_message", "running", true),
        ];
        coalescer.offer_all(next.clone()).await.expect("next");
        tokio::time::sleep(Duration::from_millis(70)).await;
        let pulled_next = vec![
            stream.next().await.expect("three").expect("ok"),
            stream.next().await.expect("four").expect("ok"),
        ];
        assert_eq!(pulled_next, next);
        coalescer.end().await;
        assert!(stream.next().await.is_none());
        assert_eq!(coalescer.usage(), (0, 0));
    }

    #[tokio::test]
    async fn keeps_the_flush_timer_alive_after_offer_returns() {
        let coalescer = make_thread_live_event_coalescer(None).await;
        coalescer.offer(tool(1)).await.expect("offer");
        tokio::time::sleep(Duration::from_millis(70)).await;
        let collected = collect_stream(coalescer.stream().take(1)).await;
        assert_eq!(collected_sequences(&collected), vec![json!(1)]);
    }

    #[tokio::test]
    async fn keeps_an_unacknowledged_batch_charged_and_clears_later_events_on_overflow() {
        let coalescer = make_thread_live_event_coalescer(Some(LiveStreamLimits {
            max_items: Some(3),
            max_serialized_bytes: None,
        }))
        .await;
        let first = message(1, &"Ã©".repeat(1_024));
        coalescer.offer(first.clone()).await.expect("offer first");
        let mut stream = Box::pin(coalescer.stream());
        let batch = stream.next().await.expect("batch").expect("ok");
        assert_eq!(sequences(&[batch]), vec![json!(1)]);
        coalescer
            .offer(message(2, "Still working"))
            .await
            .expect("second");
        coalescer.offer(tool(3)).await.expect("third");
        assert_eq!(coalescer.usage().0, 3);
        assert!(
            coalescer
                .offer(tool_activity(4, "call-edit", RUN, true))
                .await
                .is_err()
        );
        coalescer.closed().await;
        assert_eq!(coalescer.usage(), (1, serialized_size(&first)));
        drop(stream);
        assert_eq!(coalescer.usage(), (0, 0));
    }

    #[tokio::test]
    async fn flushes_the_last_update_before_a_finite_source_ends() {
        let source = futures::stream::iter(vec![Ok(tool(1)), Ok(tool(2))]);
        let collected = collect_stream(coalesce_thread_live_stream(source)).await;
        assert_eq!(collected_sequences(&collected), vec![json!(2)]);
    }

    #[tokio::test]
    async fn propagates_an_upstream_failure_instead_of_leaving_the_subscriber_waiting() {
        let source = futures::stream::iter(vec![Err("source stopped".to_owned())]);
        let result: Vec<Result<ThreadLiveInput, String>> =
            coalesce_thread_live_stream(source).collect().await;
        assert_eq!(result.len(), 1);
        assert_eq!(result[0], Err("source stopped".to_owned()));
    }
}

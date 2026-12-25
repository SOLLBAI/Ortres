#![allow(dead_code)]

//! `apps/server/src/orchestration-v2/CommandOutputHub.ts`: live command output, which bypasses
//! orchestration events. Expanded rows receive tails, coalesced appends, then persisted output.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::future::{BoxFuture, FutureExt};
use futures::stream::{self, BoxStream, StreamExt, TryStreamExt};
use ortres_client::command_output::{
    TERMINAL_OUTPUT_TAIL_CHARS, TerminalOutputState, append_terminal_output, empty_terminal_output,
    normalize_terminal_output, terminal_output_resume_text,
};
use ortres_shared::command_output::command_item_output;
use ortres_shared::orchestration_timing::is_orchestration_v2_work_active;
use ortres_store::control_reads::single_records::get_turn_item;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::event_sink::sql_context::SqlEventSink;
use crate::event_sink::stream::{StreamEvent, StreamInput};
use crate::sql_client::SqlClient;

/// Fastest a subscriber receives frames while output flows.
pub const COMMAND_OUTPUT_FRAME_INTERVAL: Duration = Duration::from_millis(100);
/// After a subscriber falls behind and is sent the whole tail, it waits this long.
pub const COMMAND_OUTPUT_REPLACE_INTERVAL: Duration = Duration::from_millis(500);
/// Raw text a subscriber may accumulate before it is sent the tail instead, in UTF-16 units.
pub const COMMAND_OUTPUT_MAX_APPEND_CHARS: usize = 16 * 1024;
/// Evict the least recently written command beyond this limit.
pub const MAX_LIVE_COMMANDS: usize = 64;
/// Retain finished tails for settlements that omit output.
pub const MAX_FINISHED_COMMANDS: usize = 16;
/// In UTF-16 units.
pub const MAX_FINAL_SOURCE_CHARS: usize = TERMINAL_OUTPUT_TAIL_CHARS * 4;
/// Folding costs the whole tail, not the chunk, so unread chunks are folded together.
const MAX_UNFOLDED_CHARS: usize = 16 * 1024;

const TURN_ITEM_UPDATED: &str = "turn-item.updated";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandOutputTarget {
    pub thread_id: String,
    pub item_id: String,
}

impl CommandOutputTarget {
    fn key(&self) -> String {
        format!("{}\u{0}{}", self.thread_id, self.item_id)
    }

    fn error(&self, message: &str, cause: Option<Value>) -> OrchestrationV2CommandOutputError {
        OrchestrationV2CommandOutputError {
            thread_id: self.thread_id.clone(),
            message: message.to_owned(),
            cause,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "_tag", rename_all = "camelCase")]
pub struct OrchestrationV2CommandOutputError {
    pub thread_id: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<Value>,
}

impl std::fmt::Display for OrchestrationV2CommandOutputError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for OrchestrationV2CommandOutputError {}

/// `OrchestrationV2CommandOutputFrame`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum CommandOutputFrame {
    Append {
        text: String,
        truncated: bool,
        running: bool,
    },
    Replace {
        text: String,
        truncated: bool,
        running: bool,
    },
}

impl CommandOutputFrame {
    fn replace((text, truncated): (String, bool), running: bool) -> Self {
        Self::Replace {
            text,
            truncated,
            running,
        }
    }

    fn is_running(&self) -> bool {
        match self {
            Self::Append { running, .. } | Self::Replace { running, .. } => *running,
        }
    }
}

type Read<T> = BoxFuture<'static, Result<T, Value>>;
type TurnItemUpdates = BoxStream<'static, Result<StreamEvent, Value>>;

/// What the hub reads of `EventSinkV2` and `ProjectionStoreV2`. Failures are error causes.
pub struct HubDeps {
    pub latest_sequence: Box<dyn Fn(String) -> Read<f64> + Send + Sync>,
    /// A thread's stored `turn-item.updated` events after a sequence, then the live ones.
    pub turn_item_updates: Box<dyn Fn(String, f64) -> TurnItemUpdates + Send + Sync>,
    pub get_turn_item: Box<dyn Fn(CommandOutputTarget) -> Read<Option<Value>> + Send + Sync>,
}

fn cause(name: &str, error: &impl std::fmt::Display) -> Value {
    json!({ "name": name, "message": error.to_string() })
}

impl HubDeps {
    pub fn new(sink: Arc<SqlEventSink>, projections: SqlClient) -> Self {
        const STREAM_ERROR: &str = "EventSinkStreamError";
        let sequences = Arc::clone(&sink);
        Self {
            latest_sequence: Box::new(move |thread_id| {
                let sink = Arc::clone(&sequences);
                async move {
                    let latest = sink.latest_sequence(Some(thread_id)).await;
                    latest.map_err(|error| cause(STREAM_ERROR, &error))
                }
                .boxed()
            }),
            turn_item_updates: Box::new(move |thread_id, after| {
                sink.stream(StreamInput {
                    thread_id: Some(thread_id),
                    after_sequence: Some(after),
                    event_type: Some(TURN_ITEM_UPDATED.to_owned()),
                    bounded: false,
                })
                .map_err(|error| cause(STREAM_ERROR, &error))
                .boxed()
            }),
            get_turn_item: Box::new(move |target| {
                let projections = projections.clone();
                async move {
                    let item = projections
                        .read(|connection| {
                            get_turn_item(connection, &target.thread_id, &target.item_id)
                        })
                        .await;
                    item.map_err(|error| cause("ProjectionStoreReadError", &error))
                }
                .boxed()
            }),
        }
    }
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `persistedCommandOutput`: the text and whether it lacks a part of `output`.
fn persisted_command_output(output: Option<&str>) -> (String, bool) {
    let Some(output) = output else {
        return (String::new(), false);
    };
    let mut source = output;
    // A UTF-8 text never has fewer bytes than UTF-16 units.
    if output.len() > MAX_FINAL_SOURCE_CHARS {
        let mut kept = 0;
        let start = output.char_indices().rev().find_map(|(index, character)| {
            kept += character.len_utf16();
            (kept > MAX_FINAL_SOURCE_CHARS).then(|| index + character.len_utf8())
        });
        if let Some((_, tail)) = start.and_then(|start| output.split_at_checked(start)) {
            source = tail;
            // Cut at a newline to avoid splitting escape sequences.
            if let Some((_, lines)) = source.split_once('\n')
                && !lines.is_empty()
            {
                source = lines;
            }
        }
    }
    let (text, truncated) = normalize_terminal_output(source, TERMINAL_OUTPUT_TAIL_CHARS);
    (text, truncated || source.len() != output.len())
}

/// The last lines of a running command, with the chunks that are not folded into them yet.
struct Tail {
    folded: TerminalOutputState,
    unfolded: String,
    unfolded_chars: usize,
}

impl Tail {
    fn new() -> Self {
        Self {
            folded: empty_terminal_output(),
            unfolded: String::new(),
            unfolded_chars: 0,
        }
    }

    fn push(&mut self, chunk: &str, chars: usize) {
        self.unfolded.push_str(chunk);
        self.unfolded_chars += chars;
        if self.unfolded_chars > MAX_UNFOLDED_CHARS {
            self.fold();
        }
    }

    fn fold(&mut self) -> &TerminalOutputState {
        if !self.unfolded.is_empty() {
            let unfolded = std::mem::take(&mut self.unfolded);
            self.unfolded_chars = 0;
            self.folded =
                append_terminal_output(&self.folded, &unfolded, TERMINAL_OUTPUT_TAIL_CHARS);
        }
        &self.folded
    }
}

/// A map in the order of its latest writes, as `setBounded` keeps a JavaScript `Map`.
struct Recent<V>(Vec<(String, V)>);

impl<V> Recent<V> {
    fn get_mut(&mut self, key: &str) -> Option<&mut V> {
        let found = self.0.iter_mut().find(|(entry, _)| entry == key);
        found.map(|(_, value)| value)
    }

    fn remove(&mut self, key: &str) -> Option<V> {
        let index = self.0.iter().position(|(entry, _)| entry == key)?;
        Some(self.0.remove(index).1)
    }

    /// `setBounded`; returns the key it evicted.
    fn set(&mut self, key: &str, value: V, max: usize) -> Option<String> {
        self.remove(key);
        self.0.push((key.to_owned(), value));
        (self.0.len() > max).then(|| self.0.remove(0).0)
    }
}

#[derive(Default)]
struct Subscriber {
    pending_append: String,
    pending_chars: usize,
    /// The subscriber keeps up: it needs what is pending, not the whole tail.
    in_step: bool,
    /// It is out of step because it fell behind.
    overflowed: bool,
    /// The latest output of a running item, for providers that report only that.
    snapshot: Option<Arc<str>>,
    settled: Option<Value>,
    lost: Option<Value>,
    wake: Arc<Notify>,
}

impl Subscriber {
    fn resync(&mut self) {
        self.in_step = false;
        self.pending_append = String::new();
        self.pending_chars = 0;
    }

    fn push(&mut self, chunk: &str, chars: usize) {
        if self.in_step {
            self.pending_append.push_str(chunk);
            self.pending_chars += chars;
            if self.pending_chars > COMMAND_OUTPUT_MAX_APPEND_CHARS {
                self.resync();
                self.overflowed = true;
            }
        }
        self.wake.notify_one();
    }

    fn observe(&mut self, item: &Value) {
        if item["type"] != "command_execution" {
            return;
        }
        let output = item["output"].as_str();
        if !is_orchestration_v2_work_active(item["status"].as_str().unwrap_or_default()) {
            self.settled = Some(item.clone());
        } else if output.is_some() && output != self.snapshot.as_deref() {
            self.snapshot = output.map(Arc::from);
        } else {
            return;
        }
        self.resync();
        self.wake.notify_one();
    }
}

struct State {
    tails: Recent<Tail>,
    finished: Recent<TerminalOutputState>,
    subscribers: HashMap<String, BTreeMap<u64, Subscriber>>,
    next_subscriber: u64,
}

impl State {
    fn subscriber(&mut self, key: &str, id: u64) -> Option<&mut Subscriber> {
        self.subscribers.get_mut(key)?.get_mut(&id)
    }
}

/// `CommandOutputHub`. Clones share one hub.
#[derive(Clone)]
pub struct CommandOutputHub {
    deps: Arc<HubDeps>,
    state: Arc<Mutex<State>>,
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

impl CommandOutputHub {
    pub fn new(deps: HubDeps) -> Self {
        Self {
            deps: Arc::new(deps),
            state: Arc::new(Mutex::new(State {
                tails: Recent(Vec::new()),
                finished: Recent(Vec::new()),
                subscribers: HashMap::new(),
                next_subscriber: 0,
            })),
        }
    }

    pub fn append(&self, target: &CommandOutputTarget, chunk: &str) {
        if chunk.is_empty() {
            return;
        }
        let (key, chars) = (target.key(), utf16_len(chunk));
        let mut state = lock(&self.state);
        let mut tail = state.tails.remove(&key).unwrap_or_else(Tail::new);
        tail.push(chunk, chars);
        if let Some(evicted) = state.tails.set(&key, tail, MAX_LIVE_COMMANDS) {
            // Eviction invalidates viewers' state; resync on their next frame.
            for subscriber in state.subscribers.get_mut(&evicted).into_iter().flatten() {
                subscriber.1.resync();
            }
        }
        for subscriber in state.subscribers.get_mut(&key).into_iter().flatten() {
            subscriber.1.push(chunk, chars);
        }
    }

    /// Retains the tail briefly for settlements without output; otherwise rows use persisted output.
    pub fn finish(&self, target: &CommandOutputTarget) {
        let key = target.key();
        let mut state = lock(&self.state);
        if let Some(mut tail) = state.tails.remove(&key) {
            tail.fold();
            state.finished.set(&key, tail.folded, MAX_FINISHED_COMMANDS);
        }
    }

    /// The command's output now and as it changes, until it settles. It subscribes when first polled.
    pub fn subscribe(
        &self,
        target: CommandOutputTarget,
    ) -> BoxStream<'static, Result<CommandOutputFrame, OrchestrationV2CommandOutputError>> {
        let hub = self.clone();
        stream::once(async move { hub.open(target).await })
            .map_ok(|viewer| {
                stream::try_unfold(Some(viewer), |viewer| async move {
                    let Some(mut viewer) = viewer else {
                        return Ok(None);
                    };
                    let frame = viewer.next_frame().await?;
                    let viewer = frame.is_running().then_some(viewer);
                    Ok(Some((frame, viewer)))
                })
            })
            .try_flatten()
            .boxed()
    }

    async fn open(
        &self,
        target: CommandOutputTarget,
    ) -> Result<Viewer, OrchestrationV2CommandOutputError> {
        let unread = |cause| target.error("Failed to read command output.", Some(cause));
        // Subscribe before reading to avoid losing intervening chunks.
        let mut viewer = Viewer::register(self, target.clone());
        let latest = (self.deps.latest_sequence)(target.thread_id.clone());
        let after = latest.await.map_err(unread)?;
        let updates = (self.deps.turn_item_updates)(target.thread_id.clone(), after);
        viewer.follow(updates);
        let item = (self.deps.get_turn_item)(target.clone());
        let item = item.await.map_err(unread)?;
        // Non-command rows would hold output subscriptions open forever.
        let item = item
            .filter(|item| item["type"] == "command_execution")
            .ok_or_else(|| target.error("No such command.", None))?;
        if let Some(subscriber) = lock(&self.state).subscriber(&viewer.key, viewer.id) {
            subscriber.observe(&item);
            subscriber.wake.notify_one();
        }
        Ok(viewer)
    }
}

/// What the next frame is made of, taken while the hub is locked. The work on a stored output, which
/// has no limit, comes after.
enum Next {
    Frame(CommandOutputFrame),
    Settled(Value),
    Snapshot(Option<Arc<str>>),
    Nothing,
}

/// One subscription, which ends when this is dropped.
struct Viewer {
    state: Arc<Mutex<State>>,
    target: CommandOutputTarget,
    key: String,
    id: u64,
    wake: Arc<Notify>,
    /// When the next frame may go out.
    due: Option<Instant>,
    updates: Option<JoinHandle<()>>,
}

impl Drop for Viewer {
    fn drop(&mut self) {
        if let Some(updates) = &self.updates {
            updates.abort();
        }
        let mut state = lock(&self.state);
        if let Some(subscribers) = state.subscribers.get_mut(&self.key) {
            subscribers.remove(&self.id);
            if subscribers.is_empty() {
                state.subscribers.remove(&self.key);
            }
        }
    }
}

impl Viewer {
    fn register(hub: &CommandOutputHub, target: CommandOutputTarget) -> Self {
        let (key, subscriber) = (target.key(), Subscriber::default());
        let wake = Arc::clone(&subscriber.wake);
        let mut state = lock(&hub.state);
        let id = state.next_subscriber;
        state.next_subscriber += 1;
        let subscribers = state.subscribers.entry(key.clone()).or_default();
        subscribers.insert(id, subscriber);
        Self {
            state: Arc::clone(&hub.state),
            target,
            key,
            id,
            wake,
            due: None,
            updates: None,
        }
    }

    /// Persisted items provide settlement and final output; snapshot-only providers (ACP, Pi) also
    /// stream here. A task of its own, so a viewer that does not read holds only the latest item.
    fn follow(&mut self, mut updates: TurnItemUpdates) {
        let (state, key, id) = (Arc::clone(&self.state), self.key.clone(), self.id);
        let item_id = self.target.item_id.clone();
        self.updates = Some(tokio::spawn(async move {
            while let Some(update) = updates.next().await {
                if matches!(&update, Ok(stored) if stored["event"]["payload"]["id"] != *item_id) {
                    continue;
                }
                let mut state = lock(&state);
                let Some(subscriber) = state.subscriber(&key, id) else {
                    return;
                };
                match update {
                    Ok(stored) => subscriber.observe(&stored["event"]["payload"]),
                    // A lost event stream cannot settle the row; end with an error.
                    Err(cause) => {
                        subscriber.lost = Some(cause);
                        subscriber.wake.notify_one();
                    }
                }
            }
        }));
    }

    async fn next_frame(
        &mut self,
    ) -> Result<CommandOutputFrame, OrchestrationV2CommandOutputError> {
        loop {
            self.wake.notified().await;
            let lost = lock(&self.state)
                .subscriber(&self.key, self.id)
                .and_then(|subscriber| subscriber.lost.take());
            if let Some(cause) = lost {
                let message = "Lost the thread's event stream.";
                return Err(self.target.error(message, Some(cause)));
            }
            if let Some(due) = self.due {
                tokio::time::sleep_until(due).await;
            }
            let now = Instant::now();
            let (next, interval) = self.take();
            self.due = Some(now + interval);
            return Ok(match next {
                Next::Nothing => continue,
                Next::Frame(frame) => frame,
                Next::Settled(item) => {
                    let output = command_item_output(&item);
                    CommandOutputFrame::replace(persisted_command_output(output.as_deref()), false)
                }
                Next::Snapshot(output) => {
                    CommandOutputFrame::replace(persisted_command_output(output.as_deref()), true)
                }
            });
        }
    }

    /// The next frame, and how long the one after it has to wait.
    fn take(&self) -> (Next, Duration) {
        let mut state = lock(&self.state);
        let State {
            tails,
            finished,
            subscribers,
            ..
        } = &mut *state;
        let subscriber = subscribers
            .get_mut(&self.key)
            .and_then(|subscribers| subscribers.get_mut(&self.id));
        let Some(subscriber) = subscriber else {
            return (Next::Nothing, COMMAND_OUTPUT_FRAME_INTERVAL);
        };
        let tail = match tails.get_mut(&self.key) {
            Some(tail) => Some(tail.fold()),
            None => finished.get_mut(&self.key).map(|tail| &*tail),
        };
        if let Some(item) = subscriber.settled.take() {
            let next = match tail {
                Some(tail) if !item["output"].is_string() => {
                    let output = (tail.text.clone(), tail.truncated);
                    Next::Frame(CommandOutputFrame::replace(output, false))
                }
                _ => Next::Settled(item),
            };
            return (next, COMMAND_OUTPUT_FRAME_INTERVAL);
        }
        let Some(tail) = tail.filter(|_| subscriber.in_step) else {
            let interval = if std::mem::take(&mut subscriber.overflowed) {
                COMMAND_OUTPUT_REPLACE_INTERVAL
            } else {
                COMMAND_OUTPUT_FRAME_INTERVAL
            };
            subscriber.resync();
            subscriber.in_step = true;
            let next = match tail {
                // Include terminal state so clients interpret later appends identically.
                Some(tail) => {
                    let output = (terminal_output_resume_text(tail), tail.truncated);
                    Next::Frame(CommandOutputFrame::replace(output, true))
                }
                None => Next::Snapshot(subscriber.snapshot.clone()),
            };
            return (next, interval);
        };
        let text = std::mem::take(&mut subscriber.pending_append);
        subscriber.pending_chars = 0;
        let next = if text.is_empty() {
            Next::Nothing
        } else {
            Next::Frame(CommandOutputFrame::Append {
                text,
                truncated: tail.truncated,
                running: true,
            })
        };
        (next, COMMAND_OUTPUT_FRAME_INTERVAL)
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "command_output_hub_tests.rs"]
mod tests;

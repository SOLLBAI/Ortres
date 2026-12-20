#![allow(dead_code)]

//! Port of `apps/server/src/orchestration-v2/CommandOutputHub.ts` (307 lines).
//!
//! Declarations: `COMMAND_OUTPUT_FRAME_INTERVAL_MS`,
//! `COMMAND_OUTPUT_REPLACE_INTERVAL_MS`, `COMMAND_OUTPUT_MAX_APPEND_CHARS`,
//! `MAX_LIVE_COMMANDS`, `MAX_FINISHED_COMMANDS`, `MAX_FINAL_SOURCE_CHARS`,
//! `Subscriber`, `CommandOutputTarget`, `CommandOutputHubShape`,
//! `CommandOutputHub`, `isCommandOutputError`, `commandKey`,
//! `persistedCommandOutput`, `setBounded`, `make`, `layer`. Depends on the
//! `Array` (#1942), `EventSink` (#2377/#2480/#2481), `terminalOutput`, and
//! `commandOutput` ports. Effects become futures/streams over injected
//! event-sink/projection/clock slices.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use ortres_client::terminal_output::{
    TERMINAL_OUTPUT_TAIL_CHARS, TerminalOutputState, append_terminal_output,
    empty_terminal_output, normalize_terminal_output, terminal_output_resume_text,
};

/// Output bypasses orchestration events; expanded rows receive tails, coalesced appends, then persisted output.

/// Fastest a subscriber receives frames while output flows.
pub const COMMAND_OUTPUT_FRAME_INTERVAL_MS: u64 = 100;
/// After a subscriber falls behind and is sent the whole tail, it waits this long.
pub const COMMAND_OUTPUT_REPLACE_INTERVAL_MS: u64 = 500;
/// Raw text a subscriber may accumulate before it is sent the tail instead.
pub const COMMAND_OUTPUT_MAX_APPEND_CHARS: usize = 16 * 1024;
/// Evict the least recently written command beyond this limit.
pub const MAX_LIVE_COMMANDS: usize = 64;
/// Retain finished tails for settlements that omit output.
pub const MAX_FINISHED_COMMANDS: usize = 16;
pub const MAX_FINAL_SOURCE_CHARS: usize = TERMINAL_OUTPUT_TAIL_CHARS * 4;

/// `Subscriber` (lines 43–49).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subscriber {
    pub pending_append: String,
    pub needs_replace: bool,
    /// `needsReplace` was caused by the subscriber falling behind.
    pub overflowed: bool,
    pub wake: Arc<tokio::sync::Notify>,
}

impl Subscriber {
    pub fn new() -> Self {
        Self {
            pending_append: String::new(),
            needs_replace: true,
            overflowed: false,
            wake: Arc::new(tokio::sync::Notify::new()),
        }
    }
}

impl Default for Subscriber {
    fn default() -> Self {
        Self::new()
    }
}

/// `CommandOutputTarget` (`OrchestrationV2SubscribeCommandOutputInput`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandOutputTarget {
    #[serde(rename = "threadId")]
    pub thread_id: String,
    #[serde(rename = "itemId")]
    pub item_id: String,
}

/// `OrchestrationV2CommandOutputError` (contracts).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrchestrationV2CommandOutputError {
    #[serde(rename = "threadId")]
    pub thread_id: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<serde_json::Value>,
}

impl OrchestrationV2CommandOutputError {
    pub fn new(thread_id: &str, message: impl Into<String>) -> Self {
        Self {
            thread_id: thread_id.to_string(),
            message: message.into(),
            cause: None,
        }
    }
    pub fn tag(&self) -> &'static str {
        "OrchestrationV2CommandOutputError"
    }
}

impl std::fmt::Display for OrchestrationV2CommandOutputError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for OrchestrationV2CommandOutputError {}

/// `isCommandOutputError` (`Schema.is(OrchestrationV2CommandOutputError)`).
pub fn is_command_output_error(value: &Value) -> bool {
    value.get("_tag").and_then(Value::as_str) == Some("OrchestrationV2CommandOutputError")
}

pub fn command_key(target: &CommandOutputTarget) -> String {
    format!("{}\u{0}{}", target.thread_id, target.item_id)
}

/// `persistedCommandOutput` (lines 72–89).
pub fn persisted_command_output(output: Option<&str>) -> (String, bool) {
    let Some(output) = output else {
        return (String::new(), false);
    };
    let mut source = output;
    if output.chars().count() > MAX_FINAL_SOURCE_CHARS {
        // Cut at a newline to avoid splitting escape sequences.
        let skip = output.chars().count() - MAX_FINAL_SOURCE_CHARS;
        let start_byte = output
            .char_indices()
            .nth(skip)
            .map(|(index, _)| index)
            .unwrap_or(output.len());
        source = &output[start_byte..];
        if let Some(newline) = source.find('\n')
            && newline + 1 < source.len()
        {
            source = &source[newline + 1..];
        }
    }
    let (text, truncated) = normalize_terminal_output(source, TERMINAL_OUTPUT_TAIL_CHARS);
    (text, truncated || source.len() != output.len())
}

/// Insertion-ordered map mirroring JS `Map` ordering.
pub struct OrderedMap<V> {
    entries: Vec<(String, V)>,
}

impl<V> OrderedMap<V> {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }
    pub fn get(&self, key: &str) -> Option<&V> {
        self.entries
            .iter()
            .find(|(entry, _)| entry == key)
            .map(|(_, value)| value)
    }
    pub fn insert(&mut self, key: String, value: V) {
        if let Some(existing) = self.entries.iter_mut().find(|(entry, _)| *entry == key) {
            existing.1 = value;
        } else {
            self.entries.push((key, value));
        }
    }
    pub fn remove(&mut self, key: &str) {
        self.entries.retain(|(entry, _)| entry != key);
    }
    pub fn contains_key(&self, key: &str) -> bool {
        self.entries.iter().any(|(entry, _)| entry == key)
    }
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.entries.iter().map(|(key, _)| key)
    }
}

impl<V> Default for OrderedMap<V> {
    fn default() -> Self {
        Self::new()
    }
}

/// `setBounded` (lines 91–104): LRU-ish insertion-order eviction.
pub fn set_bounded<V: Clone>(
    map: &mut OrderedMap<V>,
    key: &str,
    value: V,
    max: usize,
    on_evict: &dyn Fn(&str),
) {
    map.remove(key);
    map.insert(key.to_string(), value);
    if map.len() <= max {
        return;
    }
    if let Some(oldest) = map.keys().next().cloned() {
        map.remove(&oldest);
        on_evict(&oldest);
    }
}

/// Turn-item shape this hub reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnItem {
    pub id: String,
    #[serde(rename = "type")]
    pub item_type: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
}

/// Injected hub slices (EventSink + ProjectionStore + Clock).
pub struct HubDeps {
    pub latest_sequence: Arc<
        dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<i64, String>> + Send>> + Send + Sync,
    >,
    pub stream_turn_item_updates: Arc<
        dyn Fn(
                String,
                i64,
                String,
            ) -> Pin<Box<dyn Future<Output = Vec<TurnItem>> + Send>>
            + Send
            + Sync,
    >,
    pub get_turn_item: Arc<
        dyn Fn(
                CommandOutputTarget,
            ) -> Pin<Box<dyn Future<Output = Result<Option<TurnItem>, String>> + Send>>
            + Send
            + Sync,
    >,
    pub now_ms: Arc<dyn Fn() -> i64 + Send + Sync>,
    pub sleep: Arc<dyn Fn(Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>,
}

/// One emitted frame (`OrchestrationV2CommandOutputFrame`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum CommandOutputFrame {
    #[serde(rename = "append")]
    Append {
        text: String,
        truncated: bool,
        running: bool,
    },
    #[serde(rename = "replace")]
    Replace {
        text: String,
        truncated: bool,
        running: bool,
    },
}

struct SubscriberState {
    inner: Subscriber,
}

/// `CommandOutputHub` (`Context.Service`): constructed by `make`/`layer`.
pub struct CommandOutputHub {
    deps: Arc<HubDeps>,
    tails: Arc<Mutex<OrderedMap<TerminalOutputState>>>,
    finished: Arc<Mutex<OrderedMap<TerminalOutputState>>>,
    subscribers:
        Arc<Mutex<HashMap<String, Arc<Mutex<Vec<Arc<Mutex<SubscriberState>>>>>>>>>,
}

impl CommandOutputHub {
    /// `make` (line 106).
    pub fn make(deps: HubDeps) -> Self {
        Self {
            deps: Arc::new(deps),
            tails: Arc::new(Mutex::new(OrderedMap::new())),
            finished: Arc::new(Mutex::new(OrderedMap::new())),
            subscribers: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// `layer` (lines 303–307).
    pub fn layer(deps: HubDeps) -> Self {
        Self::make(deps)
    }

    fn wake_all(&self, key: &str, chunk: &str) {
        let subscribers = {
            let guard = self.subscribers.lock().expect("subscribers lock");
            guard
                .get(key)
                .map(|list| list.lock().expect("subscriber list").clone())
                .unwrap_or_default()
        };
        for subscriber in &subscribers {
            {
                let mut state = subscriber.lock().expect("subscriber lock");
                if !state.inner.needs_replace {
                    state.inner.pending_append.push_str(chunk);
                    if state.inner.pending_append.chars().count() > COMMAND_OUTPUT_MAX_APPEND_CHARS {
                        state.inner.needs_replace = true;
                        state.inner.overflowed = true;
                        state.inner.pending_append.clear();
                    }
                }
            }
            let wake = subscriber
                .lock()
                .expect("subscriber lock")
                .inner
                .wake
                .clone();
            wake.notify_waiters();
        }
    }

    /// `append` (lines 130–143).
    pub async fn append(&self, input: AppendInput) {
        if input.chunk.is_empty() {
            return;
        }
        let key = command_key(&input.target);
        {
            let mut tails = self.tails.lock().expect("tails lock");
            let current = tails
                .get(&key)
                .cloned()
                .unwrap_or_else(empty_terminal_output);
            let tail = append_terminal_output(current, &input.chunk);
            let subscribers = Arc::clone(&self.subscribers);
            set_bounded(&mut tails, &key, tail, MAX_LIVE_COMMANDS, &move |oldest: &str| {
                // Eviction invalidates viewers' state; resync on their next frame.
                let affected = {
                    let guard = subscribers.lock().expect("subscribers lock");
                    guard
                        .get(oldest)
                        .map(|list| list.lock().expect("subscriber list").clone())
                        .unwrap_or_default()
                };
                for subscriber in &affected {
                    let mut state = subscriber.lock().expect("subscriber lock");
                    state.inner.needs_replace = true;
                    state.inner.pending_append.clear();
                }
            });
        }
        self.wake_all(&key, &input.chunk);
    }

    /// `finish` (lines 145–152).
    pub fn finish(&self, target: &CommandOutputTarget) {
        let key = command_key(target);
        let mut tails = self.tails.lock().expect("tails lock");
        let Some(tail) = tails.get(&key).cloned() else {
            return;
        };
        tails.remove(&key);
        drop(tails);
        let mut finished = self.finished.lock().expect("finished lock");
        set_bounded(&mut finished, &key, tail, MAX_FINISHED_COMMANDS, &|_| {});
    }

    fn tail_for(&self, key: &str) -> Option<TerminalOutputState> {
        self.tails
            .lock()
            .expect("tails lock")
            .get(key)
            .cloned()
            .or_else(|| {
                self.finished
                    .lock()
                    .expect("finished lock")
                    .get(key)
                    .cloned()
            })
    }

    /// `subscribe` (lines 154–298): yields frames until the command settles.
    pub async fn subscribe(
        &self,
        target: CommandOutputTarget,
    ) -> Result<Vec<CommandOutputFrame>, OrchestrationV2CommandOutputError> {
        let key = command_key(&target);
        let subscriber = Arc::new(Mutex::new(SubscriberState {
            inner: Subscriber::new(),
        }));
        {
            let mut subscribers = self.subscribers.lock().expect("subscribers lock");
            subscribers
                .entry(key.clone())
                .or_default()
                .lock()
                .expect("subscriber list")
                .push(Arc::clone(&subscriber));
        }
        let cleanup = {
            let subscribers = Arc::clone(&self.subscribers);
            let key = key.clone();
            let subscriber = Arc::clone(&subscriber);
            move || {
                let mut guard = subscribers.lock().expect("subscribers lock");
                if let Some(list) = guard.get(&key) {
                    list.lock()
                        .expect("subscriber list")
                        .retain(|entry| !Arc::ptr_eq(entry, &subscriber));
                    let empty = list.lock().expect("subscriber list").is_empty();
                    if empty {
                        guard.remove(&key);
                    }
                }
            }
        };
        let result = self.subscribe_inner(&target, &key, &subscriber).await;
        cleanup();
        result
    }

    async fn subscribe_inner(
        &self,
        target: &CommandOutputTarget,
        key: &str,
        subscriber: &Arc<Mutex<SubscriberState>>,
    ) -> Result<Vec<CommandOutputFrame>, OrchestrationV2CommandOutputError> {
        // Persisted items provide settlement and final output; snapshot-only providers (ACP, Pi) also stream here.
        let mut snapshot_output: Option<String> = None;
        let mut settled: Option<TurnItem> = None;
        let mut observe = |item: Option<&TurnItem>,
                           snapshot_output: &mut Option<String>,
                           settled: &mut Option<TurnItem>,
                           subscriber: &Arc<Mutex<SubscriberState>>|
         -> bool {
            let Some(item) = item else {
                return false;
            };
            if item.item_type != "command_execution" {
                return false;
            }
            if !is_work_active(&item.status) {
                *settled = Some(item.clone());
            } else if item.output.is_some() && item.output != *snapshot_output {
                *snapshot_output = item.output.clone();
            } else {
                return false;
            }
            let mut state = subscriber.lock().expect("subscriber lock");
            state.inner.needs_replace = true;
            state.inner.wake.notify_waiters();
            true
        };

        let from_sequence = (self.deps.latest_sequence)(target.thread_id.clone())
            .await
            .map_err(|cause| {
                command_output_error(
                    target,
                    "Failed to read command output.",
                    Some(serde_json::json!(cause)),
                )
            })?;
        let streamed_items = (self.deps.stream_turn_item_updates)(
            target.thread_id.clone(),
            from_sequence,
            "turn-item.updated".to_string(),
        )
        .await;
        for item in &streamed_items {
            if item.id == target.item_id {
                observe(Some(item), &mut snapshot_output, &mut settled, subscriber);
            }
        }

        let item = (self.deps.get_turn_item)(target.clone())
            .await
            .map_err(|cause| {
                command_output_error(
                    target,
                    "Failed to read command output.",
                    Some(serde_json::json!(cause)),
                )
            })?;
        // Non-command rows would hold output subscriptions open forever.
        let Some(item) = item.filter(|item| item.item_type == "command_execution") else {
            return Err(OrchestrationV2CommandOutputError::new(
                &target.thread_id,
                "No such command.",
            ));
        };
        observe(
            Some(&item),
            &mut snapshot_output,
            &mut settled,
            subscriber,
        );
        subscriber
            .lock()
            .expect("subscriber lock")
            .inner
            .wake
            .notify_waiters();

        let mut frames: Vec<CommandOutputFrame> = Vec::new();
        let mut last_frame_at: Option<i64> = None;
        let mut throttle = COMMAND_OUTPUT_FRAME_INTERVAL_MS;

        loop {
            let wake = subscriber
                .lock()
                .expect("subscriber lock")
                .inner
                .wake
                .clone();
            wake.notified().await;
            let now = (self.deps.now_ms)();
            if let Some(last) = last_frame_at
                && now - last < throttle as i64
            {
                (self.deps.sleep)(Duration::from_millis(
                    (throttle as i64 - (now - last)) as u64,
                ))
                .await;
            }
            last_frame_at = Some((self.deps.now_ms)());
            throttle = COMMAND_OUTPUT_FRAME_INTERVAL_MS;
            let tail = self.tail_for(key);
            if let Some(settled_item) = &settled {
                if settled_item.output.is_none()
                    && let Some(tail) = &tail
                {
                    frames.push(CommandOutputFrame::Replace {
                        text: tail.text.clone(),
                        truncated: tail.truncated,
                        running: false,
                    });
                } else {
                    let (text, truncated) =
                        persisted_command_output(settled_item.output.as_deref());
                    frames.push(CommandOutputFrame::Replace {
                        text,
                        truncated,
                        running: false,
                    });
                }
                break;
            }
            let needs_replace = subscriber
                .lock()
                .expect("subscriber lock")
                .inner
                .needs_replace;
            if needs_replace || tail.is_none() {
                let overflowed_now = {
                    let mut state = subscriber.lock().expect("subscriber lock");
                    let overflowed = state.inner.overflowed;
                    state.inner.needs_replace = false;
                    state.inner.overflowed = false;
                    state.inner.pending_append.clear();
                    overflowed
                };
                if overflowed_now {
                    throttle = COMMAND_OUTPUT_REPLACE_INTERVAL_MS;
                }
                match tail {
                    None => {
                        let (text, truncated) =
                            persisted_command_output(snapshot_output.as_deref());
                        frames.push(CommandOutputFrame::Replace {
                            text,
                            truncated,
                            running: true,
                        });
                    }
                    Some(tail) => {
                        // Include terminal state so clients interpret later appends identically.
                        frames.push(CommandOutputFrame::Replace {
                            text: terminal_output_resume_text(&tail),
                            truncated: tail.truncated,
                            running: true,
                        });
                    }
                }
                continue;
            }
            let text = {
                let mut state = subscriber.lock().expect("subscriber lock");
                std::mem::take(&mut state.inner.pending_append)
            };
            if text.is_empty() {
                continue;
            }
            let truncated = tail.as_ref().is_some_and(|tail| tail.truncated);
            frames.push(CommandOutputFrame::Append {
                text,
                truncated,
                running: true,
            });
        }
        Ok(frames)
    }
}

/// `AppendInput` (`CommandOutputTarget & { chunk }`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppendInput {
    pub target: CommandOutputTarget,
    pub chunk: String,
}

fn command_output_error(
    target: &CommandOutputTarget,
    message: impl Into<String>,
    cause: Option<serde_json::Value>,
) -> OrchestrationV2CommandOutputError {
    OrchestrationV2CommandOutputError {
        thread_id: target.thread_id.clone(),
        message: message.into(),
        cause,
    }
}

pub fn is_work_active(status: &str) -> bool {
    // isOrchestrationV2WorkActive (contracts): only settled statuses are inactive.
    !matches!(
        status,
        "completed" | "failed" | "cancelled" | "interrupted"
    )
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn target() -> CommandOutputTarget {
        CommandOutputTarget {
            thread_id: "thread-1".to_string(),
            item_id: "item-1".to_string(),
        }
    }

    fn deps() -> HubDeps {
        HubDeps {
            latest_sequence: Arc::new(|_| Box::pin(async { Ok(0) })),
            stream_turn_item_updates: Arc::new(|_, _, _| Box::pin(async { Vec::new() })),
            get_turn_item: Arc::new(|_| {
                Box::pin(async {
                    Ok(Some(TurnItem {
                        id: "item-1".to_string(),
                        item_type: "command_execution".to_string(),
                        status: "running".to_string(),
                        output: None,
                    }))
                })
            }),
            now_ms: Arc::new(|| 1_700_000_000_000),
            sleep: Arc::new(|_| Box::pin(async {})),
        }
    }

    // TS: CommandOutputHub.test.ts branches (append/finish/eviction/persisted output)
    #[test]
    fn constants_and_bounded_eviction_match_the_ts_source() {
        assert_eq!(COMMAND_OUTPUT_FRAME_INTERVAL_MS, 100);
        assert_eq!(COMMAND_OUTPUT_REPLACE_INTERVAL_MS, 500);
        assert_eq!(COMMAND_OUTPUT_MAX_APPEND_CHARS, 16 * 1024);
        assert_eq!(MAX_LIVE_COMMANDS, 64);
        assert_eq!(MAX_FINISHED_COMMANDS, 16);
        assert_eq!(MAX_FINAL_SOURCE_CHARS, TERMINAL_OUTPUT_TAIL_CHARS * 4);
        assert_eq!(command_key(&target()), "thread-1\u{0}item-1");
        assert!(is_command_output_error(&serde_json::json!({
            "_tag": "OrchestrationV2CommandOutputError",
        })));

        let mut map: OrderedMap<i64> = OrderedMap::new();
        let mut evicted: Vec<String> = Vec::new();
        set_bounded(&mut map, "a", 1, 2, &|key| evicted.push(key.to_string()));
        set_bounded(&mut map, "b", 2, 2, &|key| evicted.push(key.to_string()));
        set_bounded(&mut map, "a", 3, 2, &|key| evicted.push(key.to_string()));
        set_bounded(&mut map, "c", 4, 2, &|key| evicted.push(key.to_string()));
        assert_eq!(map.len(), 2);
        assert_eq!(map.get("a"), Some(&3));
        assert_eq!(map.get("b"), None);
        assert_eq!(evicted, ["b"]);
    }

    #[test]
    fn persisted_output_truncates_at_newlines() {
        assert_eq!(persisted_command_output(None), (String::new(), false));
        assert_eq!(
            persisted_command_output(Some("hello")),
            ("hello".to_string(), false)
        );
        // Over the 4x tail cap: cut at the first newline of the kept window.
        let huge = format!("{}\n{}", "x".repeat(300_000), "tail-content");
        let (text, truncated) = persisted_command_output(Some(&huge));
        assert!(truncated);
        assert!(text.ends_with("tail-content"), "{}…", &text[text.len() - 20..]);
        assert!(!text.starts_with("xxxx"), "newline cut happened");
    }

    #[tokio::test]
    async fn append_and_finish_move_tails_to_finished() {
        let hub = CommandOutputHub::make(deps());
        hub.append(AppendInput {
            target: target(),
            chunk: "hello ".to_string(),
        })
        .await;
        hub.append(AppendInput {
            target: target(),
            chunk: "world".to_string(),
        })
        .await;
        assert!(hub.tail_for(&command_key(&target())).is_some());
        hub.finish(&target());
        // Tail survives in finished for settlement rows.
        assert!(hub.tail_for(&command_key(&target())).is_some());
        // Empty chunks are a no-op.
        hub.append(AppendInput {
            target: target(),
            chunk: String::new(),
        })
        .await;
    }

    #[tokio::test]
    async fn subscribe_fails_for_unknown_command_rows() {
        let mut hub_deps = deps();
        hub_deps.get_turn_item = Arc::new(|_| Box::pin(async { Ok(None) }));
        let hub = CommandOutputHub::make(hub_deps);
        let error = hub.subscribe(target()).await.expect_err("no such command");
        assert_eq!(error.message, "No such command.");
        assert_eq!(error.tag(), "OrchestrationV2CommandOutputError");
    }

    #[tokio::test]
    async fn subscribe_ends_with_settled_output() {
        let mut hub_deps = deps();
        hub_deps.get_turn_item = Arc::new(|_| {
            Box::pin(async {
                Ok(Some(TurnItem {
                    id: "item-1".to_string(),
                    item_type: "command_execution".to_string(),
                    status: "completed".to_string(),
                    output: Some("done\n".to_string()),
                }))
            })
        });
        let hub = CommandOutputHub::make(hub_deps);
        let frames = hub.subscribe(target()).await.expect("frames");
        assert_eq!(frames.len(), 1);
        match &frames[0] {
            CommandOutputFrame::Replace {
                text, running, ..
            } => {
                assert_eq!(text, "done\n");
                assert!(!running);
            }
            other => panic!("expected replace frame, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn finish_retains_tail_for_settlement_rows() {
        let hub = CommandOutputHub::make(deps());
        hub.append(AppendInput {
            target: target(),
            chunk: "partial ".to_string(),
        })
        .await;
        hub.finish(&target());
        let tail = hub.tail_for(&command_key(&target())).expect("finished tail");
        assert!(tail.text.contains("partial"));
        assert!(is_work_active("running"));
        assert!(!is_work_active("completed"));
    }
}

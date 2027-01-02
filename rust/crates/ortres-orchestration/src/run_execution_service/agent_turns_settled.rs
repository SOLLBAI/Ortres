//! `RunExecutionService.ts` lines 1611–2209: the consumer of a run's provider events. It routes and
//! stores each event, flushes held text, decides when the run's work is over, and settles the run
//! when its events stop without saying how the run ended.

use std::borrow::Cow;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::StreamExt;
use futures::stream::{self, BoxStream};
use ortres_provider::adapter_event::{
    OrchestrationV2ProviderFailureClass, SettledTurnStatus, ThreadDisposition, TurnTerminal,
    TurnTerminalSettled,
};
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::ProviderAdapterV2InterruptInput;
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2EventStream;
use ortres_provider::provider_failure::known_provider_failure_message;
use ortres_provider::provider_failure_text::{ProviderFailureInput, make_provider_failure};
use ortres_store::payload_scalars::format_iso_millis;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::JoinSet;

use super::interrupt_lost_tool_calls::is_storage_unavailable;
use super::make_failed_terminal_event::{EventSubscription, RootRun, RootRunIngestion};
use super::run_baseline_input::{FinalRunEventsInput, WriteIfRunCurrent};
use super::{
    OpenRunOwnedSubagentProjection, ProviderTerminalEvent, Records, RunExecutionCause,
    RunExecutionIngestError, child_turns_continue, field, is_terminal_provider_turn_status,
    prompt_dropped, route_provider_event, status, streamed_thread_id, terminal_status,
};
use crate::assistant_streaming::{
    ASSISTANT_IDLE_FLUSH_MS, AssistantStreamingFilter, ProviderEvent, StreamedMessage,
    make_assistant_streaming_filter,
};
use crate::provider_commit_batch::{BoxError, StreamPriority, interrupt_error, is_interrupt_error};
use crate::provider_event_ingestor::ProviderEventIngestInput;
use crate::provider_event_ingestor::normalize::{text, with};
use crate::user_facing_errors::user_facing_database_error_message;

const MAX_RETRY_DELAY: Duration = Duration::from_secs(30);
const STORAGE_RETRY_LIMIT: u32 = 5;
const RETRY_WARNING_INTERVAL_MS: i64 = 10 * 60_000;

/// `makeAssistantStreamingFilter` over whole events: the filter itself knows only a message's id
/// and text, and forgets the order in which messages began.
pub(super) struct AssistantStreaming {
    filter: AssistantStreamingFilter,
    /// The latest snapshot of each message still streaming, unless text waits for the whole turn.
    snapshots: Records,
    flushes_idle_text: bool,
}

/// `streamedMessage`, with the event field that holds it.
fn streamed_message(event: &Value) -> Option<(&'static str, &Value)> {
    match field(event, "type") {
        "message.updated" if text(&event["message"], "role") == Some("assistant") => {
            Some(("message", &event["message"]))
        }
        "turn_item.updated"
            if matches!(
                field(&event["turnItem"], "type"),
                "assistant_message" | "reasoning"
            ) =>
        {
            Some(("turnItem", &event["turnItem"]))
        }
        _ => None,
    }
}

impl AssistantStreaming {
    pub(super) fn new(response_streaming_mode: String) -> Self {
        let idle_flush_ms = ASSISTANT_IDLE_FLUSH_MS as f64;
        Self {
            flushes_idle_text: response_streaming_mode != "turn",
            filter: make_assistant_streaming_filter(response_streaming_mode, idle_flush_ms),
            snapshots: Records::new(),
        }
    }

    /// The event as it may be stored now; `None` while its text is held back.
    fn filter<'a>(&mut self, event: &'a Value, now: i64) -> Option<Cow<'a, Value>> {
        let streamed = streamed_message(event);
        let message = streamed.map(|(_, message)| StreamedMessage {
            id: field(message, "id").to_owned(),
            text: field(message, "text").to_owned(),
            streaming: message["streaming"] == json!(true),
        });
        let event_type = field(event, "type");
        if let Some(message) = message.as_ref().filter(|_| self.flushes_idle_text) {
            let key = format!("{event_type}:{}", message.id);
            if message.streaming {
                self.snapshots.insert(key, event.clone());
            } else {
                self.snapshots.shift_remove(&key);
            }
        }
        let node = &event["node"];
        let delivered = self.filter.filter(
            ProviderEvent {
                event_type: event_type.to_owned(),
                message,
                node_kind: text(node, "kind").map(str::to_owned),
                node_status: text(node, "status").map(str::to_owned),
            },
            now as f64,
        )?;
        let (Some((key, message)), Some(delivered)) = (streamed, delivered.message) else {
            return Some(Cow::Borrowed(event));
        };
        if text(message, "text") == Some(delivered.text.as_str()) {
            return Some(Cow::Borrowed(event));
        }
        let mut shortened = event.clone();
        shortened[key]["text"] = Value::String(delivered.text);
        Some(Cow::Owned(shortened))
    }

    fn next_idle_flush_at(&self) -> Option<i64> {
        self.filter.next_idle_flush_at().map(|at| at as i64)
    }

    /// The held snapshots due by `now`, in the order their messages began; counts them as
    /// delivered.
    fn take_idle_flushes(&mut self, now: i64) -> Vec<Value> {
        let due: Vec<String> = (self.filter.take_idle_flushes(now as f64).into_iter())
            .filter_map(|event| Some(format!("{}:{}", event.event_type, event.message?.id)))
            .collect();
        if due.is_empty() {
            return Vec::new();
        }
        (self.snapshots.iter())
            .filter(|(key, _)| due.contains(key))
            .map(|(_, event)| event.clone())
            .collect()
    }
}

/// `endPreviewActivity`: runs at most once, at the latest when it is dropped.
pub(super) struct PreviewTurn(Mutex<Option<Box<dyn FnOnce() + Send>>>);

impl PreviewTurn {
    pub(super) fn new(end: Box<dyn FnOnce() + Send>) -> Self {
        Self(Mutex::new(Some(end)))
    }

    fn end(&self) {
        let end = (self.0.lock().unwrap_or_else(PoisonError::into_inner)).take();
        if let Some(end) = end {
            end();
        }
    }
}

impl Drop for PreviewTurn {
    fn drop(&mut self) {
        self.end();
    }
}

/// The timer of the next idle flush, which ends when this is dropped.
pub(super) struct IdleFlushWake {
    at: i64,
    _timer: JoinSet<()>,
}

/// The consumer of a run's provider events, which outlives `start_root_run`.
pub(super) struct ProviderEventFiber {
    interrupt: Arc<Notify>,
    /// Closes when the consumer has ended, its finalizers included.
    running: watch::Receiver<()>,
}

impl ProviderEventFiber {
    /// `Fiber.await`.
    pub(super) fn ended(&self) -> impl Future<Output = ()> + Send + use<> {
        let mut running = self.running.clone();
        async move { while running.changed().await.is_ok() {} }
    }

    /// `Fiber.interrupt`: also waits for the consumer's finalizers.
    pub(super) async fn interrupt(&self) {
        self.interrupt.notify_one();
        self.ended().await;
    }
}

/// Closes the idle flush and ends the preview turn, also when the consumer is dropped or panics.
struct IngestionEnd<'a>(&'a RootRunIngestion);

impl Drop for IngestionEnd<'_> {
    fn drop(&mut self) {
        self.0.close_idle_flush();
        self.0.preview_turn.end();
    }
}

/// The session's events, with the idle flush ticks between them. Ends with the session's events.
fn with_idle_flush_ticks(
    events: ProviderAdapterV2EventStream,
    ticks: mpsc::Receiver<i64>,
) -> BoxStream<'static, Result<Value, BoxError>> {
    let next = async |(mut events, mut ticks): (
        ProviderAdapterV2EventStream,
        mpsc::Receiver<i64>,
    )| {
        let next: Result<Value, BoxError> = tokio::select! {
            // A busy stream must not keep an idle message's text waiting.
            biased;
            Some(at) = ticks.recv() => Ok(json!({ "type": "idle_flush", "at": at })),
            event = events.next() => match event? {
                Ok(event) => serde_json::to_value(event).map_err(|error| Arc::new(error) as BoxError),
                Err(ProviderAdapterV2Error::Interrupted) => Err(interrupt_error()),
                Err(error) => Err(Arc::new(error)),
            },
        };
        Some((next, (events, ticks)))
    };
    Box::pin(stream::unfold((events, ticks), next))
}

impl RootRunIngestion {
    fn agent_turns_settled(&self) -> bool {
        let state = self.state();
        let Some(terminal) = &state.terminal_event else {
            return false;
        };
        if terminal_status(terminal) != "completed" && !child_turns_continue(terminal) {
            return true;
        }
        state.pending_background_provider_turns.is_empty()
            && state.active_child_provider_turns.is_empty()
            && state.active_child_subagents.is_empty()
    }

    /// Claude background Bash has no turn-item projection. Use only the thread-scoped probe:
    /// session-wide pending work (siblings, wake buffers, session subagents) must not pin this root
    /// subscription.
    async fn thread_has_pending_background_work(&self) -> bool {
        let provider_thread = {
            let state = self.state();
            // The live probe reads adapter state, which can be ahead of the events consumed here.
            if state.root_snapshot_pending_work {
                return true;
            }
            state.latest_provider_thread.clone()
        };
        let session = &self.root.input.session;
        match session.has_pending_background_work_for_thread(provider_thread, None) {
            Some(pending) => pending.await,
            None => false,
        }
    }

    async fn should_stop_provider_event_ingestion(&self) -> bool {
        if !self.agent_turns_settled() {
            return false;
        }
        {
            let state = self.state();
            let stopped = (state.terminal_event.as_ref())
                .filter(|terminal| !child_turns_continue(terminal))
                .map_or("completed", terminal_status);
            if stopped != "completed" {
                // A failed turn can leave background work running in a live provider process.
                if stopped != "failed" || state.provider_thread_owner_lost {
                    return true;
                }
            } else {
                // Newly owned items depend on adapters emitting a non-terminal event before the
                // root terminal. Owner loss (a newer run claimed lastRunOrdinal) must not close
                // this stream while these sets are non-empty: turn_item.updated writes are not
                // ownership-gated, so late completions still land.
                if !state.active_background_turn_items.is_empty()
                    || !state.child_snapshot_pending_work.is_empty()
                {
                    return false;
                }
                if state.provider_thread_owner_lost {
                    return true;
                }
            }
        }
        !self.thread_has_pending_background_work().await
    }

    /// Whether the run owns the event. A child thread that moved to another run takes its open
    /// work along.
    fn route_event(&self, event: &Value) -> bool {
        let state = &mut *self.state();
        let subagent = &event["subagent"];
        let owned_child_thread = (field(event, "type") == "subagent.updated")
            .then(|| text(subagent, "childThreadId"))
            .flatten()
            .filter(|id| state.event_routing.owned_thread_ids.contains(*id));
        let (accepted, routing) =
            route_provider_event(event, &self.root.identity, &state.event_routing);
        let Cow::Owned(routing) = routing else {
            return accepted;
        };
        state.event_routing = routing;
        let routing = &state.event_routing;
        let Some(moved_thread_id) =
            owned_child_thread.filter(|id| !routing.owned_thread_ids.contains(*id))
        else {
            return accepted;
        };
        let moved_id = field(subagent, "id");
        let is_on_moved_thread = |record: &Value| text(record, "threadId") == Some(moved_thread_id);
        let current = std::mem::take(&mut state.open_run_owned_subagents);
        let detached_item_ids: Vec<&str> = (current.child_turn_items.values())
            .chain(current.turn_items.values())
            .filter(|item| is_on_moved_thread(item) || text(item, "nodeId") == Some(moved_id))
            .map(|item| field(item, "id"))
            .collect();
        (state.active_background_turn_items).retain(|id| !detached_item_ids.contains(&id.as_str()));
        let detached_subagent_ids: Vec<&str> = std::iter::once(moved_id)
            .chain(
                (current.subagents.values())
                    .filter(|subagent| is_on_moved_thread(subagent))
                    .map(|subagent| field(subagent, "id")),
            )
            .collect();
        state.active_child_subagents.retain(|id, thread_id| {
            !detached_subagent_ids.contains(&id.as_str()) && thread_id != moved_thread_id
        });
        let keep = |records: &Records, keeps: &dyn Fn(&str, &Value) -> bool| -> Records {
            (records.iter())
                .filter(|(id, record)| keeps(id, record))
                .map(|(id, record)| (id.clone(), record.clone()))
                .collect()
        };
        state.open_run_owned_subagents = OpenRunOwnedSubagentProjection {
            subagents: keep(&current.subagents, &|id, _| {
                !detached_subagent_ids.contains(&id)
            }),
            turn_items: keep(&current.turn_items, &|id, _| id != moved_id),
            child_turn_items: keep(&current.child_turn_items, &|_, item| {
                !is_on_moved_thread(item)
            }),
            nodes: keep(&current.nodes, &|id, node| {
                id != moved_id && !is_on_moved_thread(node)
            }),
            linked_child_thread_ids: (current.linked_child_thread_ids.iter())
                .filter(|id| *id != moved_thread_id)
                .cloned()
                .collect(),
        };
        let owned_turns = &routing.owned_provider_turns;
        (state.active_child_provider_turns).retain(|id| owned_turns.contains_key(id));
        (state.pending_background_provider_turns).retain(|id| owned_turns.contains_key(id));
        // Routing now rejects the moved thread's snapshots, so none would clear its entry.
        let owned_provider_threads = &routing.owned_provider_thread_ids;
        (state.child_snapshot_pending_work).retain(|id| owned_provider_threads.contains(id));
        accepted
    }

    /// Retries a write that can succeed once storage is available again, with doubling delays.
    pub(super) async fn retry_storage_unavailable<A, F, Fut>(
        &self,
        log_message: &str,
        mut write: F,
    ) -> Result<A, RunExecutionCause>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<A, RunExecutionCause>>,
    {
        let mut retries_left = STORAGE_RETRY_LIMIT;
        let mut delay = Duration::from_secs(1);
        let mut warned = false;
        loop {
            match write().await {
                Ok(value) => return Ok(value),
                Err(cause) if retries_left > 0 && is_storage_unavailable(&cause) => {
                    if !warned {
                        warned = true;
                        tracing::warn!(
                            run_id = self.root.identity.run_id,
                            %cause,
                            "{}",
                            log_message
                        );
                    }
                    retries_left -= 1;
                    tokio::time::sleep(delay).await;
                    delay = (delay * 2).min(MAX_RETRY_DELAY);
                }
                Err(cause) => return Err(cause),
            }
        }
    }

    /// Stores `delivered_event`, and returns how many events that wrote.
    async fn ingest_delivered(
        &self,
        event: &Value,
        delivered_event: Value,
    ) -> Result<usize, RunExecutionCause> {
        let RootRun {
            services,
            input,
            identity,
            ..
        } = &*self.root;
        let root_terminal_already_seen = self.state().terminal_event.is_some();
        let is_root_provider_thread_update = field(event, "type") == "provider_thread.updated"
            && text(&event["providerThread"], "id") == Some(identity.provider_thread_id.as_str());
        let (mut write_if_run_current, mut write_if_provider_thread_owner) = (None, None);
        if is_root_provider_thread_update {
            if root_terminal_already_seen {
                write_if_provider_thread_owner = Some(json!({
                    "providerThreadId": identity.provider_thread_id,
                    "runId": identity.run_id,
                    "activeAttemptId": identity.attempt_id,
                    "expectedLastRunOrdinal": input.run["ordinal"],
                }));
            } else {
                write_if_run_current = Some(json!({
                    "runId": identity.run_id,
                    "activeAttemptId": identity.attempt_id,
                    "expectedStatus": "running",
                }));
            }
        }
        let write = || {
            let provider_event_ingestor = Arc::clone(&services.provider_event_ingestor);
            let ingest_input = ProviderEventIngestInput {
                provider_session_id: input.provider_session_id.clone(),
                provider_instance_id: field(&input.run, "providerInstanceId").to_owned(),
                command_id: None,
                thread_id: identity.thread_id.clone(),
                run_id: Some(identity.run_id.clone()),
                node_id: text(&input.root_node, "id").map(str::to_owned),
                raw_event_id: None,
                event: delivered_event.clone(),
                write_if_run_current: write_if_run_current.clone(),
                write_if_provider_thread_owner: write_if_provider_thread_owner.clone(),
            };
            async move {
                provider_event_ingestor
                    .ingest_normalized(&ingest_input)
                    .await
                    .map_err(RunExecutionCause::from)
            }
        };
        let (root_run_finalized, root_turn_reported_ended) = {
            let state = self.state();
            (
                state.root_run_finalized,
                state.terminal_event.is_some()
                    || state.event_routing.root_turn_ended
                    || state
                        .latest_root_provider_turn
                        .as_ref()
                        .is_some_and(|turn| is_terminal_provider_turn_status(status(turn))),
            )
        };
        let stored_events = if !root_run_finalized && !root_turn_reported_ended {
            write().await?
        } else {
            let log_message = if root_run_finalized {
                "orchestration V2 provider event write failed after its run ended"
            } else {
                "orchestration V2 terminal event write failed"
            };
            self.retry_storage_unavailable(log_message, write).await?
        };
        if is_root_provider_thread_update && root_terminal_already_seen && stored_events.is_empty()
        {
            self.state().provider_thread_owner_lost = true;
        }
        Ok(stored_events.len())
    }

    /// The timer only wakes ingestion. The flush runs as an ingestion step outside any provider
    /// batch, so it stays ordered with routing and snapshots, and a write has committed when it
    /// returns.
    fn schedule_idle_flush(&self) {
        let mut state = self.state();
        let Some(at) = state.assistant_streaming.next_idle_flush_at() else {
            return;
        };
        let is_awake = (state.idle_flush_wake.as_ref()).is_some_and(|wake| wake.at <= at);
        if state.idle_flush_closed || is_awake {
            return;
        }
        let wait = u64::try_from(at - (self.root.services.now)()).unwrap_or_default();
        let ticks = self.idle_flush_ticks.clone();
        let mut timer = JoinSet::new();
        timer.spawn(async move {
            tokio::time::sleep(Duration::from_millis(wait)).await;
            // A full queue already holds a tick that has not been consumed.
            let _ = ticks.try_send(at);
        });
        state.idle_flush_wake = Some(IdleFlushWake { at, _timer: timer });
    }

    fn close_idle_flush(&self) {
        let mut state = self.state();
        state.idle_flush_closed = true;
        state.idle_flush_wake = None;
    }

    async fn flush_idle_assistant_text(&self, woke_at: i64) -> Result<(), RunExecutionCause> {
        // A tick means its timer slept until `woke_at`, but the wall clock can still read up to a
        // millisecond earlier; trusting it would keep the finished wake and never re-arm.
        let now = (self.root.services.now)().max(woke_at);
        let (due, root_settled) = {
            let mut state = self.state();
            // A wake due by now has fired; a later deadline needs a new one.
            if (state.idle_flush_wake.as_ref()).is_some_and(|wake| wake.at <= now) {
                state.idle_flush_wake = None;
            }
            if state.idle_flush_closed {
                return Ok(());
            }
            let due = state.assistant_streaming.take_idle_flushes(now);
            (due, state.root_run_finalized)
        };
        let identity = &self.root.identity;
        for event in due {
            // Settling the root run closed its messages; only children may still stream.
            if root_settled && streamed_thread_id(&event) == Some(identity.thread_id.as_str()) {
                continue;
            }
            // The held text's child may have been handed to another run since it arrived.
            if !route_provider_event(&event, identity, &self.state().event_routing).0 {
                continue;
            }
            self.ingest_delivered(&event, event.clone()).await?;
            self.track_child_lifecycle(&event, true);
        }
        self.schedule_idle_flush();
        Ok(())
    }

    async fn ingest_event(&self, event: Value) -> Result<(), RunExecutionCause> {
        let RootRun {
            services,
            input,
            identity,
            ..
        } = &*self.root;
        let event_type = field(&event, "type");
        let root_turn = (event_type == "provider_turn.updated")
            .then(|| &event["providerTurn"])
            .filter(|turn| {
                text(turn, "runAttemptId") == Some(identity.attempt_id.as_str())
                    && text(turn, "providerThreadId") == Some(identity.provider_thread_id.as_str())
            });
        let (delivered_event, started_root_turn) = {
            let mut state = self.state();
            if let Some(turn) = root_turn {
                state.latest_root_provider_turn = Some(turn.clone());
            }
            let started = root_turn
                .filter(|turn| !is_terminal_provider_turn_status(status(turn)))
                .filter(|_| !state.root_turn_ownership_checked);
            let now = (services.now)();
            (state.assistant_streaming.filter(&event, now), started)
        };
        let deliverable = delivered_event.is_some();
        let mut stored_event_count = 0;
        match (delivered_event, started_root_turn) {
            (Some(delivered_event), started_root_turn) => {
                let delivered_event = delivered_event.into_owned();
                if let (Some(turn), Some(should_start_provider_turn)) =
                    (started_root_turn, &input.should_start_provider_turn)
                {
                    self.state().root_turn_ownership_checked = true;
                    // Stop plans under this lock from stored turns. Storing the first turn and
                    // rechecking the attempt under it means Stop either saw the turn or already
                    // settled the run.
                    let store = async {
                        let stored = self.ingest_delivered(&event, delivered_event).await?;
                        let owned = should_start_provider_turn().await.unwrap_or(true);
                        Ok::<_, RunExecutionCause>((stored, owned))
                    };
                    let (stored, owned) = (services.thread_commands)
                        .with_lock(identity.thread_id.clone(), store)
                        .await?;
                    stored_event_count = stored;
                    if !owned {
                        self.interrupt_turn_started_after_stop(field(turn, "id"));
                    }
                } else {
                    stored_event_count = self.ingest_delivered(&event, delivered_event).await?;
                }
            }
            (None, _) => self.reserve_held_turn_item(&event).await?,
        }
        {
            let mut state = self.state();
            match event_type {
                "provider_thread.updated" => {
                    let provider_thread = &event["providerThread"];
                    let id = field(provider_thread, "id");
                    let pending = event["pendingBackgroundWork"].as_bool();
                    if id == identity.provider_thread_id {
                        if stored_event_count > 0 {
                            state.latest_provider_thread = provider_thread.clone();
                            state.root_snapshot_pending_work = pending == Some(true)
                                || (provider_thread["pendingBackgroundTasks"].as_array())
                                    .is_some_and(|tasks| !tasks.is_empty());
                        }
                    } else if pending == Some(true) {
                        state.child_snapshot_pending_work.insert(id.to_owned());
                    } else if pending == Some(false) {
                        state.child_snapshot_pending_work.remove(id);
                    }
                }
                "turn_item.updated" => {
                    let item = &event["turnItem"];
                    let root_turn_id = state.event_routing.root_provider_turn_id.as_deref();
                    if text(item, "providerTurnId") == root_turn_id
                        && let Some(ordinal) = item["ordinal"].as_u64()
                    {
                        state.latest_turn_item_ordinal =
                            state.latest_turn_item_ordinal.max(ordinal);
                    }
                }
                "background_work.updated" => {
                    let id = field(&event, "providerTurnId");
                    if event["pending"] == json!(true) {
                        (state.pending_background_provider_turns).insert(id.to_owned());
                    } else {
                        state.pending_background_provider_turns.remove(id);
                    }
                }
                _ => {}
            }
        }
        if event_type == "turn.terminal" {
            let terminal = TurnTerminal::deserialize(&event).map_err(|error| {
                RunExecutionCause(json!({ "_tag": "SchemaError", "message": error.to_string() }))
            })?;
            self.state().terminal_event = Some(terminal.clone());
            self.finalize_root_run(&terminal, None).await?;
        }
        self.track_child_lifecycle(&event, deliverable);
        self.schedule_idle_flush();
        Ok(())
    }

    /// Takes the position of an item whose first text is held back.
    async fn reserve_held_turn_item(&self, event: &Value) -> Result<(), RunExecutionCause> {
        let Some(("turnItem", item)) = streamed_message(event) else {
            return Ok(());
        };
        let id = field(item, "id");
        if item["streaming"] != json!(true) || self.state().reserved_held_turn_item_ids.contains(id)
        {
            return Ok(());
        }
        (self.root.services.turn_item_positions)
            .allocate(field(item, "threadId"), id, text(item, "runId"))
            .await?;
        (self.state().reserved_held_turn_item_ids).insert(id.to_owned());
        Ok(())
    }

    /// The interrupt is the service's work: it must still run when Stop ends this consumer.
    fn interrupt_turn_started_after_stop(&self, provider_turn_id: &str) {
        let root = Arc::clone(&self.root);
        let input = ProviderAdapterV2InterruptInput {
            provider_thread: self.state().latest_provider_thread.clone(),
            provider_turn_id: provider_turn_id.to_owned(),
            request_runtime_restart: None,
        };
        self.root.scope.fork_in(async move {
            if let Err(error) = root.input.session.interrupt_turn(input).await {
                tracing::warn!(
                    run_id = root.identity.run_id,
                    %error,
                    "orchestration V2 failed to interrupt a provider turn that started after Stop"
                );
            }
        });
    }

    async fn process(&self, event: Value) -> Result<(), RunExecutionCause> {
        if field(&event, "type") == "idle_flush" {
            let woke_at = event["at"].as_i64().unwrap_or_default();
            return self.flush_idle_assistant_text(woke_at).await;
        }
        if self.route_event(&event) {
            self.ingest_event(event).await?;
        }
        Ok(())
    }

    /// `providerEventFiber`. Runs until the run's work is over or it is interrupted; however it
    /// ends, the idle flush, the preview turn and the subscription end with it.
    pub(super) fn fork_provider_events(
        self: Arc<Self>,
        events: ProviderAdapterV2EventStream,
        ticks: mpsc::Receiver<i64>,
        subscription: EventSubscription,
    ) -> ProviderEventFiber {
        let (ended, running) = watch::channel(());
        let interrupt = Arc::new(Notify::new());
        let interrupted = Arc::clone(&interrupt);
        tokio::spawn(async move {
            let _ended = ended;
            {
                let _ingestion = IngestionEnd(&self);
                tokio::select! {
                    biased;
                    () = interrupted.notified() => {}
                    () = self.consume_and_settle(with_idle_flush_ticks(events, ticks)) => {}
                }
            }
            subscription.close().await;
        });
        ProviderEventFiber { interrupt, running }
    }

    async fn consume_and_settle(
        self: &Arc<Self>,
        source: BoxStream<'static, Result<Value, BoxError>>,
    ) {
        let RootRun {
            services,
            input,
            identity,
            ..
        } = &*self.root;
        let app_thread = &input.app_thread;
        let ingestion = Arc::clone(self);
        let process = Arc::new(move |event| {
            let ingestion = Arc::clone(&ingestion);
            let work = async move { ingestion.process(event).await };
            Box::pin(async move { work.await.map_err(|cause| Arc::new(cause) as BoxError) }) as _
        });
        let ingestion = Arc::clone(self);
        let after = Arc::new(move || {
            let ingestion = Arc::clone(&ingestion);
            Box::pin(async move {
                if ingestion.agent_turns_settled() {
                    ingestion.preview_turn.end();
                }
                Ok(ingestion.should_stop_provider_event_ingestion().await)
            }) as _
        });
        let ingestion = Arc::clone(self);
        let can_batch = Arc::new(move || {
            let seen = ingestion.state().terminal_event.is_some();
            Box::pin(async move { Ok(!seen) }) as _
        });
        let priority = StreamPriority {
            thread_id: identity.thread_id.clone(),
            // `isDelegatedAppThread`
            delegated: text(&app_thread["lineage"], "relationshipToParent") == Some("subagent")
                || !app_thread["delegatedFrom"].is_null(),
        };
        let consumed = (services.event_sink)
            .consume_provider_events(source, process, after, can_batch, Some(priority))
            .await;
        self.close_idle_flush();
        let settled = match consumed {
            // Server shutdown interrupts the subscription and leaves the run to restart recovery;
            // every other failure fails the run.
            Err(error) if is_interrupt_error(&*error) => return,
            Err(error) => Err(self.root.ingest_error(error.into())),
            Ok(()) => self.settle_ended_stream().await,
        };
        if let Err(error) = settled {
            self.settle_failed_ingestion(error).await;
        }
    }

    async fn settle_ended_stream(&self) -> Result<(), RunExecutionIngestError> {
        let terminal = self.state().terminal_event.clone();
        if let Some(terminal) = terminal {
            return self.finalize_root_run(&terminal, None).await;
        }
        // A session release interrupts or fails the stream; a clean end without a terminal means
        // the run would never settle.
        let input = &self.root.input;
        let error = ProviderAdapterV2Error::EventStream {
            driver: field(&input.provider_thread, "driver").to_owned(),
            provider_session_id: input.provider_session_id.clone(),
            detached_thread_id: None,
            raised_by_t3: Some(true),
            cause: Some(Box::new(json!(
                "Provider event stream ended without a root terminal."
            ))),
        };
        Err(self.root.ingest_error(error.into()))
    }

    /// Settles the run after its events stopped with `error`.
    async fn settle_failed_ingestion(&self, error: RunExecutionIngestError) {
        let RootRun {
            services,
            input,
            identity,
            ..
        } = &*self.root;
        let completed_at_ms = (services.now)();
        let completed_at = format_iso_millis(completed_at_ms);
        let (routing, root_provider_turn) = {
            let state = self.state();
            (
                state.event_routing.clone(),
                state.latest_root_provider_turn.clone(),
            )
        };
        let stream_error = error.provider_event_stream_error();
        // Replays a terminal turn as it was reported, and ends any other.
        let ended_turn = root_provider_turn.as_ref().map(|turn| {
            if is_terminal_provider_turn_status(status(turn)) {
                return turn.clone();
            }
            with(
                turn.clone(),
                [
                    ("status", json!("interrupted")),
                    ("completedAt", json!(completed_at)),
                ],
            )
        });
        // An exclusive session closes when its thread detaches, and no terminal follows. The
        // process is gone, so a handoff settles here with no interrupt.
        let detached = stream_error
            .is_some_and(|error| text(error, "detachedThreadId") == Some(&identity.thread_id));
        if detached && self.root.workspace_handed_off().await {
            let provider_turn_id = (routing.root_provider_turn_id.as_ref())
                .unwrap_or(&self.root.failed_provider_turn_id);
            let terminal = TurnTerminal::Settled(TurnTerminalSettled {
                driver: field(&input.provider_thread, "driver").to_owned(),
                provider_thread_id: identity.provider_thread_id.clone(),
                provider_turn_id: provider_turn_id.clone(),
                run_ordinal: self.root.run_ordinal(),
                status: SettledTurnStatus::Interrupted,
                failure: None,
                reason: None,
                thread_disposition: ThreadDisposition::Reusable,
                prompt_dropped: None,
                retained_runtime_request_ids: None,
            });
            let abandoned = (root_provider_turn.as_ref())
                .filter(|turn| !is_terminal_provider_turn_status(status(turn)))
                .and(ended_turn.as_ref());
            match self.finalize_root_run(&terminal, abandoned).await {
                Ok(()) => {
                    // Its tool calls, the handoff's own among them, died with that process.
                    self.end_work_lost_after_root_run(&completed_at).await;
                    return;
                }
                Err(error) => tracing::warn!(
                    run_id = identity.run_id,
                    cause = %RunExecutionCause::from(error),
                    "orchestration V2 failed to settle a run after its workspace handoff"
                ),
            }
        }
        // An adapter fails its stream when its runtime is gone. A failed write, or a session T3
        // released or saw end, leaves work that can still report or that the releaser settles.
        let runtime_lost = stream_error.is_some_and(|error| error["raisedByT3"] != json!(true));
        let cause = RunExecutionCause::from(error);
        tracing::warn!(
            run_id = identity.run_id,
            %cause,
            "orchestration V2 provider event ingestion failed"
        );
        let (root_run_finalized, provider_thread) = {
            let state = self.state();
            (
                state.root_run_finalized,
                state.latest_provider_thread.clone(),
            )
        };
        if root_run_finalized {
            if runtime_lost {
                self.end_work_lost_after_root_run(&completed_at).await;
            }
            return;
        }
        // Stop background work too; the failed consumer cannot persist terminal events. A failed
        // interrupt leaves the stored turn running so the next start retries it. The snapshot is
        // cached before it is published, so it may not be stored: replay a terminal one as-is.
        let mut abandoned_provider_turn = None;
        if let Some(provider_turn_id) =
            (routing.root_provider_turn_id).filter(|_| !routing.root_turn_ended)
        {
            let interrupted = (input.session).interrupt_turn(ProviderAdapterV2InterruptInput {
                provider_thread: provider_thread.clone(),
                provider_turn_id,
                request_runtime_restart: Some(true),
            });
            match interrupted.await {
                Ok(()) => abandoned_provider_turn = ended_turn,
                Err(error) => tracing::warn!(
                    run_id = identity.run_id,
                    %error,
                    "orchestration V2 failed to interrupt turn after ingestion failure"
                ),
            }
        }
        let (latest_item_ordinal, open_subagents, terminal_dropped_prompt) = {
            let state = self.state();
            (
                state.latest_turn_item_ordinal,
                state.open_run_owned_subagents.clone(),
                state.terminal_event.as_ref().is_some_and(prompt_dropped),
            )
        };
        let dropped_prompt = terminal_dropped_prompt
            || (root_provider_turn.as_ref())
                .is_some_and(|turn| turn["promptDropped"] == json!(true));
        let restored_handoffs = if dropped_prompt {
            self.root.load_dropped_inline_handoffs().await
        } else {
            Vec::new()
        };
        let lost_tool_calls = if runtime_lost {
            self.load_lost_root_tool_calls()
                .await
                .unwrap_or_else(|cause| {
                    tracing::warn!(
                        run_id = identity.run_id,
                        %cause,
                        "orchestration V2 failed to read tool calls lost with the provider runtime"
                    );
                    Vec::new()
                })
        } else {
            Vec::new()
        };
        let message = known_provider_failure_message(Some(&cause.0))
            .or_else(|| user_facing_database_error_message(&cause.0));
        let failure = make_provider_failure(&ProviderFailureInput {
            cause: Some(&cause.0),
            message: message.as_deref(),
            class: Some(OrchestrationV2ProviderFailureClass::Unknown),
            ..ProviderFailureInput::default()
        });
        let failure_write = RunFailureWrite {
            provider_thread,
            open_subagents,
            abandoned_provider_turn,
            restored_handoffs,
            lost_tool_calls,
            terminal: self.root.make_failed_terminal_event(
                failure,
                latest_item_ordinal + 1,
                dropped_prompt,
            ),
            completed_at,
            completed_at_ms,
        };
        // Startup may cancel the consumer and fail its own terminal write. Only service shutdown or
        // the atomic gate ends recovery.
        let root = Arc::clone(&self.root);
        let written =
            (self.root.scope).fork_in(async move { root.write_run_failure(failure_write).await });
        let _ = written.await;
    }
}

/// How a run whose provider events stopped is settled.
struct RunFailureWrite {
    provider_thread: Value,
    open_subagents: OpenRunOwnedSubagentProjection,
    abandoned_provider_turn: Option<Value>,
    restored_handoffs: Vec<Value>,
    lost_tool_calls: Vec<Value>,
    terminal: ProviderTerminalEvent,
    completed_at: String,
    completed_at_ms: i64,
}

impl RootRun {
    /// Tries until the write goes through or finds the run settled.
    async fn write_run_failure(&self, failure: RunFailureWrite) {
        let mut next_retry_warning_at = failure.completed_at_ms;
        let mut delay = Duration::from_secs(1);
        loop {
            let written = self
                .write_final_run_events(FinalRunEventsInput {
                    write_if_run_current: Some(WriteIfRunCurrent {
                        active_attempt_id: &self.identity.attempt_id,
                        expected_status: "running",
                        unless_interrupt_requested: false,
                    }),
                    open_run_owned_subagents: Some(&failure.open_subagents),
                    abandoned_provider_turn: failure.abandoned_provider_turn.as_ref(),
                    restored_handoffs: &failure.restored_handoffs,
                    lost_tool_calls: &failure.lost_tool_calls,
                    completed_at: Some(&failure.completed_at),
                    ..FinalRunEventsInput::new(&failure.provider_thread, &failure.terminal)
                })
                .await;
            let Err(cause) = written else { return };
            let now = (self.services.now)();
            if now >= next_retry_warning_at {
                tracing::warn!(
                    run_id = self.identity.run_id,
                    attempt_id = self.identity.attempt_id,
                    %cause,
                    "orchestration V2 run failure finalization retry"
                );
                // Persistent storage failures must not flood the same disk.
                next_retry_warning_at = now + RETRY_WARNING_INTERVAL_MS;
            }
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(MAX_RETRY_DELAY);
        }
    }
}

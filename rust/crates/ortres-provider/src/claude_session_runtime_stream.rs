//! Root `stream_event` frames, the delta coalescers' timed flushes, and the startup phase
//! (`handleSdkMessageFrame`'s stream branch, `assistantDeltas`, `reasoningDeltas`,
//! `cutOffStreamedText` and `reportStartupPhase` in `ClaudeAdapterV2.ts`).
//!
//! Streamed thinking and text are buffered by the P50 coalescers. A block's
//! `content_block_stop` completes it; the timed flush (every 50 ms while text is dirty) is the
//! caller's: it asks [`ClaudeSessionRuntime::next_delta_flush_at_ms`] when to call
//! [`ClaudeSessionRuntime::flush_due_deltas`].

use serde_json::{Value, json};

use super::{
    CLAUDE_PROVIDER, ClaudeSessionHost, ClaudeSessionRuntime, ContextUsage, LastReply, StreamItem,
    StreamUsage, TurnContext, iso, optional_usage_count, str_field,
};
use crate::adapter_event::{ProviderAdapterV2Event, ProviderSessionUpdated};
use crate::claude_result::claude_prompt_lifecycle;
use crate::text_delta_coalescer::ProviderTextDeltaUpdate;

/// What a root assistant snapshot's text blocks left for the reply (`unstreamedSnapshotText`
/// and whether `streamedSnapshotReply` was set).
#[derive(Debug, Default)]
pub(super) struct SnapshotText {
    pub(super) unstreamed: Vec<String>,
    /// `streamedSnapshotReply`.
    pub(super) streamed_reply: Option<LastReply>,
}

fn clock(now_ms: i64) -> u64 {
    u64::try_from(now_ms).unwrap_or(0)
}

fn optional_count(value: Option<&Value>) -> Option<Value> {
    optional_usage_count(value).map(|count| json!(count))
}

/// `mergeClaudeStreamUsage`: `message_delta` usage is cumulative for the message; absent or
/// `null` fields keep the `message_start` values.
fn merge_claude_stream_usage(current: &Value, delta: &Value) -> Value {
    let mut merged = current.as_object().cloned().unwrap_or_default();
    let iterations = delta
        .get("iterations")
        .filter(|value| !value.is_null())
        .or_else(|| current.get("iterations"))
        .cloned();
    match iterations {
        Some(iterations) => {
            merged.insert("iterations".to_owned(), iterations);
        }
        // `iterations: undefined` is dropped by JSON.stringify.
        None => {
            merged.remove("iterations");
        }
    }
    for (key, fallback) in [
        ("input_tokens", json!(0)),
        ("cache_creation_input_tokens", Value::Null),
        ("cache_read_input_tokens", Value::Null),
        ("output_tokens", json!(0)),
    ] {
        let value = optional_count(delta.get(key))
            .or_else(|| optional_count(current.get(key)))
            .unwrap_or(fallback);
        merged.insert(key.to_owned(), value);
    }
    Value::Object(merged)
}

impl<H: ClaudeSessionHost> ClaudeSessionRuntime<H> {
    /// The session record `openSession` built (`providerSession(...)`); startup-phase updates
    /// re-emit it.
    pub fn set_provider_session(&mut self, provider_session: Value) {
        self.provider_session = Some(provider_session);
    }

    /// When the next timed delta flush is due (the caller's clock), if any is scheduled.
    pub fn next_delta_flush_at_ms(&self) -> Option<u64> {
        match (
            self.reasoning_deltas.flush_due_at_ms(),
            self.assistant_deltas.flush_due_at_ms(),
        ) {
            (Some(reasoning), Some(assistant)) => Some(reasoning.min(assistant)),
            (reasoning, assistant) => reasoning.or(assistant),
        }
    }

    /// The coalescers' timed flushes that are due now: streamed thinking and text as running
    /// items.
    pub fn flush_due_deltas(&mut self) {
        let now = clock(self.now());
        let reasoning = self.reasoning_deltas.flush_due(now);
        let assistant = self.assistant_deltas.flush_due(now);
        let Some(mut context) = self.active.take() else {
            return;
        };
        for update in &reasoning {
            self.emit_reasoning_update(&mut context, update);
        }
        for update in &assistant {
            self.emit_assistant_delta_update(&mut context, update);
        }
        self.active = Some(context);
    }

    /// `reportStartupPhase`.
    pub(super) fn report_startup_phase(&mut self, phase: Option<&str>) {
        if phase == self.reported_startup_phase.as_deref() {
            return;
        }
        self.reported_startup_phase = phase.map(str::to_owned);
        let Some(session) = self.provider_session.clone() else {
            return;
        };
        let now = self.now();
        let mut session = session;
        if let Some(object) = session.as_object_mut() {
            object.remove("startupPhase");
            if let Some(phase) = phase {
                object.insert("startupPhase".to_owned(), json!(phase));
            }
            object.insert("updatedAt".to_owned(), json!(iso(now)));
        }
        self.events
            .push(ProviderAdapterV2Event::ProviderSessionUpdated(
                ProviderSessionUpdated {
                    driver: CLAUDE_PROVIDER.to_owned(),
                    provider_session: session,
                },
            ));
    }

    /// The request-lifecycle half of the unanswered-request watch: a turn's first API request
    /// reports the `connecting` startup phase, and the next root frame clears it.
    pub(super) fn track_request_lifecycle(&mut self, context: &mut TurnContext, message: &Value) {
        let message_type = str_field(message, "type");
        let subtype = str_field(message, "subtype").unwrap_or_default();
        let requesting = message_type == Some("system")
            && subtype == "status"
            && str_field(message, "status") == Some("requesting");
        let prompt_started = claude_prompt_lifecycle(message).is_some_and(|lifecycle| {
            lifecycle.state == "started"
                && context.echo.prompt_uuid.as_deref() == Some(lifecycle.uuid.as_str())
        });
        if requesting || prompt_started {
            if requesting
                && self
                    .requested_turns
                    .insert(context.provider_turn_id.clone())
            {
                self.connecting_turn = Some(context.provider_turn_id.clone());
                self.report_startup_phase(Some("connecting"));
            }
            // The unanswered-request watch (`claude_session_runtime_watch.rs`) restarts.
            context.unanswered_request_since = Some(self.now());
            return;
        }
        let task_frame = message_type == Some("system")
            && subtype.starts_with("task_")
            && !(subtype == "task_started"
                && message
                    .get("spawn_depth")
                    .and_then(Value::as_f64)
                    .unwrap_or(1.0)
                    <= 1.0);
        // Background tasks from earlier turns keep streaming while the root request hangs.
        if message.get("parent_tool_use_id").is_none_or(Value::is_null) && !task_frame {
            context.unanswered_request_since = None;
            if self.connecting_turn.as_deref() == Some(context.provider_turn_id.as_str()) {
                self.connecting_turn = None;
                self.report_startup_phase(None);
            }
        }
    }

    /// A root `stream_event` frame.
    pub(super) fn handle_stream_event(&mut self, context: &mut TurnContext, message: &Value) {
        let event = message.get("event").unwrap_or(&Value::Null);
        let event_type = str_field(event, "type").unwrap_or_default();
        let index = event.get("index").and_then(Value::as_u64);
        let block = event.get("content_block").unwrap_or(&Value::Null);
        let block_type = str_field(block, "type");
        let delta = event.get("delta").unwrap_or(&Value::Null);
        let delta_type = str_field(delta, "type");
        match event_type {
            "message_start" => {
                let inner = event.get("message").unwrap_or(&Value::Null);
                let message_id = str_field(inner, "id").unwrap_or_default().to_owned();
                context.stream_message_id = Some(message_id.clone());
                context.reasoning_stream_blocks.clear();
                context.assistant_stream_blocks.clear();
                let usage = inner
                    .get("usage")
                    .filter(|usage| !usage.is_null())
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let requested_at = self.now();
                context.stream_usage = Some(StreamUsage {
                    message_id,
                    usage: Some(usage.clone()),
                    requested_at: Some(requested_at),
                });
                self.emit_context_usage(context, ContextUsage::Message(&usage));
            }
            "message_delta" => {
                let Some(usage) = event.get("usage").filter(|usage| !usage.is_null()) else {
                    return;
                };
                let Some(current) = context
                    .stream_usage
                    .as_ref()
                    .and_then(|stream| stream.usage.clone())
                else {
                    return;
                };
                let merged = merge_claude_stream_usage(&current, usage);
                if let Some(stream) = &mut context.stream_usage {
                    stream.usage = Some(merged.clone());
                }
                self.emit_context_usage(context, ContextUsage::Message(&merged));
            }
            "content_block_start" if block_type == Some("thinking") => {
                let Some(message_id) = context.stream_message_id.clone() else {
                    return;
                };
                let slot = context
                    .reasoning_next_block_index
                    .entry(message_id.clone())
                    .or_insert(0);
                let block_index = *slot;
                *slot += 1;
                let item_id = format!("{message_id}:thinking:{block_index}");
                if let Some(index) = index {
                    context
                        .reasoning_stream_blocks
                        .insert(index, item_id.clone());
                }
                self.ensure_reasoning_block(context, &item_id);
                let thinking = str_field(block, "thinking").unwrap_or_default();
                let now = clock(self.now());
                self.reasoning_deltas
                    .append(now, &context.native_turn_id, &item_id, thinking);
            }
            "content_block_delta" if delta_type == Some("thinking_delta") => {
                let Some(item_id) = index
                    .and_then(|index| context.reasoning_stream_blocks.get(&index))
                    .cloned()
                else {
                    return;
                };
                let thinking = str_field(delta, "thinking").unwrap_or_default();
                let now = clock(self.now());
                self.reasoning_deltas
                    .append(now, &context.native_turn_id, &item_id, thinking);
            }
            "content_block_start" if block_type == Some("text") => {
                let Some(message_id) = context.stream_message_id.clone() else {
                    return;
                };
                let slot = context
                    .assistant_next_block_index
                    .entry(message_id.clone())
                    .or_insert(0);
                let block_index = *slot;
                *slot += 1;
                let item_id = format!("{message_id}:text:{block_index}");
                if let Some(index) = index {
                    context
                        .assistant_stream_blocks
                        .insert(index, item_id.clone());
                }
                context.last_reply = None;
                let started_at = self.now();
                let item = StreamItem {
                    item_id: item_id.clone(),
                    started_at,
                    status: "completed",
                    text: None,
                };
                match context
                    .stream_items
                    .iter_mut()
                    .find(|existing| existing.item_id == item_id)
                {
                    Some(existing) => *existing = item,
                    None => context.stream_items.push(item),
                }
                context.resolve_item_ordinal(&item_id);
                let text = str_field(block, "text").unwrap_or_default();
                let now = clock(self.now());
                self.assistant_deltas
                    .append(now, &context.native_turn_id, &item_id, text);
            }
            "content_block_delta" if delta_type == Some("text_delta") => {
                let Some(item_id) = index
                    .and_then(|index| context.assistant_stream_blocks.get(&index))
                    .cloned()
                else {
                    return;
                };
                let text = str_field(delta, "text").unwrap_or_default();
                let now = clock(self.now());
                self.assistant_deltas
                    .append(now, &context.native_turn_id, &item_id, text);
            }
            "content_block_stop" => {
                let Some(index) = index else {
                    return;
                };
                if let Some(item_id) = context.reasoning_stream_blocks.remove(&index) {
                    let (update, _) = self.reasoning_deltas.complete(
                        &context.native_turn_id,
                        &item_id,
                        None,
                        false,
                    );
                    if let Some(update) = update {
                        self.emit_reasoning_update(context, &update);
                    }
                }
                let Some(item_id) = context.assistant_stream_blocks.get(&index).cloned() else {
                    return;
                };
                if !context
                    .stream_items
                    .iter()
                    .any(|item| item.item_id == item_id)
                {
                    return;
                }
                let text = self.complete_assistant_delta(context, &item_id, None);
                if let Some(item) = context
                    .stream_items
                    .iter_mut()
                    .find(|item| item.item_id == item_id)
                {
                    item.text = Some(text);
                }
                context.assistant_stream_blocks.remove(&index);
            }
            _ => {}
        }
    }

    /// `assistantDeltas.complete` with `emitEmpty: false`: emits the completed update and
    /// returns the completed text.
    fn complete_assistant_delta(
        &mut self,
        context: &mut TurnContext,
        item_id: &str,
        final_text: Option<&str>,
    ) -> String {
        let (update, text) =
            self.assistant_deltas
                .complete(&context.native_turn_id, item_id, final_text, false);
        if let Some(update) = update {
            self.emit_assistant_delta_update(context, &update);
        }
        text
    }

    /// `assistantDeltas`' `emit`.
    pub(super) fn emit_assistant_delta_update(
        &mut self,
        context: &mut TurnContext,
        update: &ProviderTextDeltaUpdate,
    ) {
        if context.native_turn_id != update.turn_id || update.text.is_empty() {
            return;
        }
        let Some(item) = context
            .stream_items
            .iter()
            .find(|item| item.item_id == update.item_id)
            .cloned()
        else {
            return;
        };
        context
            .emitted_native_item_ids
            .insert(update.item_id.clone());
        let now = self.now();
        self.publish_assistant_artifacts_with(
            context,
            &update.item_id,
            &update.text,
            if update.completed {
                item.status
            } else {
                "running"
            },
            item.started_at,
            now,
            Some(item.started_at),
            false,
        );
    }

    /// The text blocks of a root assistant snapshot: streamed blocks complete with the
    /// snapshot's text; the rest is returned as unstreamed reply text.
    pub(super) fn snapshot_text_block(
        &mut self,
        context: &mut TurnContext,
        message_id: &str,
        block: &Value,
        out: &mut SnapshotText,
    ) {
        let slot = context
            .snapshot_text_block_index
            .entry(message_id.to_owned())
            .or_insert(0);
        let index = *slot;
        *slot += 1;
        let item_id = format!("{message_id}:text:{index}");
        let block_text = str_field(block, "text").unwrap_or_default();
        let Some(streamed) = context
            .stream_items
            .iter()
            .find(|item| item.item_id == item_id)
            .cloned()
        else {
            out.unstreamed.push(block_text.to_owned());
            return;
        };
        let text = match streamed.text {
            Some(text) if block_text.is_empty() || block_text == text => text,
            _ => self.complete_assistant_delta(
                context,
                &item_id,
                (!block_text.is_empty()).then_some(block_text),
            ),
        };
        if let Some(item) = context
            .stream_items
            .iter_mut()
            .find(|item| item.item_id == item_id)
        {
            item.text = Some(text.clone());
        }
        if !text.is_empty() {
            out.streamed_reply = Some(LastReply {
                native_item_id: item_id,
                text,
                started_at: streamed.started_at,
            });
        }
    }

    /// The finalize half of streaming: the startup phase ends, streamed thinking completes, and
    /// streamed text completes (a completed turn) or is cut off (`cutOffStreamedText`).
    /// `cutOffStreamedText`.
    pub(super) fn cut_off_streamed_text(&mut self, context: &mut TurnContext) {
        for item in &mut context.stream_items {
            item.status = "interrupted";
        }
        for update in self.assistant_deltas.flush_turn(&context.native_turn_id) {
            self.emit_assistant_delta_update(context, &update);
        }
    }

    pub(super) fn finish_streams(&mut self, context: &mut TurnContext, completed: bool) {
        if self.connecting_turn.as_deref() == Some(context.provider_turn_id.as_str()) {
            self.connecting_turn = None;
            self.report_startup_phase(None);
        }
        for update in self.reasoning_deltas.flush_turn(&context.native_turn_id) {
            self.emit_reasoning_update(context, &update);
        }
        if !completed {
            for item in &mut context.stream_items {
                item.status = "interrupted";
            }
        }
        for update in self.assistant_deltas.flush_turn(&context.native_turn_id) {
            self.emit_assistant_delta_update(context, &update);
        }
    }
}

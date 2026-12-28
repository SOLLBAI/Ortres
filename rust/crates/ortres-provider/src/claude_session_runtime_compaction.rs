//! Compaction (the compaction branches of `handleSdkMessageFrame` and `finalizeActiveTurn` in
//! `ClaudeAdapterV2.ts`).
//!
//! `status: compacting` opens a running `compaction` item, the status that reports
//! `compact_result` completes, fails or stops it, and `compact_boundary` completes it with the
//! token counts before and after. The boundary also releases the attachment budget the compacted
//! history held and resets context usage; `conversation_reset` resets context usage too. A
//! compaction still running when the turn ends fails or stops with it.

use serde_json::{Value, json};

use super::{
    CLAUDE_PROVIDER, ClaudeSessionHost, ClaudeSessionRuntime, ContextUsage, TurnContext, derive_id,
    iso, js_trim, native_ref, str_field,
};
use crate::claude_turn_usage::RuntimeTurnState;

/// `IDLE_COMPACTION_TEXT`.
const IDLE_COMPACTION_TEXT: &str = "/compact";

/// `isCompactionCommandMessage` for the turn's user message.
pub fn is_compaction_command_message(message: Option<&Value>) -> bool {
    let Some(message) = message else {
        return false;
    };
    let text = message
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or_default();
    js_trim(text).to_lowercase() == IDLE_COMPACTION_TEXT
        && message
            .get("attachments")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty)
}

impl<H: ClaudeSessionHost> ClaudeSessionRuntime<H> {
    /// The compaction frames of `handleSdkMessageFrame`. Returns `true` when the frame is fully
    /// handled.
    pub(super) fn apply_compaction_frame(
        &mut self,
        context: &mut TurnContext,
        message: &Value,
    ) -> bool {
        let message_type = str_field(message, "type");
        let subtype = str_field(message, "subtype");
        if message_type == Some("system")
            && subtype == Some("status")
            && (message.get("compact_result").is_some()
                || (message.get("status") == Some(&Value::Null)
                    && message.get("permissionMode").is_none()))
        {
            self.apply_compaction_status(context, message);
        }
        // Every trigger discards the conversation, so reset whatever the trigger is.
        if message_type == Some("conversation_reset") {
            self.forget_delivered_app_context(&context.native_thread_id);
            context.app_context_offered = None;
            if let Some(stream) = context.stream_usage.as_mut() {
                stream.usage = None;
            }
            context.compaction_tokens = Some(0);
            self.emit_context_usage(context, ContextUsage::Tokens(0));
            return true;
        }
        let compacting =
            subtype == Some("status") && str_field(message, "status") == Some("compacting");
        if message_type != Some("system") || !(subtype == Some("compact_boundary") || compacting) {
            return false;
        }
        let running = context
            .compaction
            .as_ref()
            .is_some_and(|item| item["status"] == "running");
        if compacting && running {
            return true;
        }
        let now = self.now();
        let native_item_id = str_field(message, "uuid").unwrap_or_default().to_owned();
        let existing = if subtype == Some("compact_boundary") {
            context.compaction.clone()
        } else {
            None
        };
        let compaction = match existing {
            Some(item) => item,
            None => {
                let ordinal = context.resolve_item_ordinal(&native_item_id);
                json!({
                    "id": derive_id(&["turn-item", "provider", CLAUDE_PROVIDER, "native-item", &native_item_id]),
                    "threadId": context.thread_id,
                    "runId": context.run_id,
                    "nodeId": context.root_node_id,
                    "providerThreadId": context.provider_thread_id,
                    "providerTurnId": context.provider_turn_id,
                    "nativeItemRef": native_ref(&native_item_id, "strong"),
                    "parentItemId": null,
                    "ordinal": ordinal,
                    "type": "compaction",
                    "driver": CLAUDE_PROVIDER,
                    "status": "running",
                    "title": "Compacting context",
                    "startedAt": iso(now),
                    "completedAt": null,
                    "updatedAt": iso(now),
                })
            }
        };
        if compacting {
            // Offers made while compaction runs are outside the history it removes.
            if let Some(budget) = self.budgets.get(&context.native_thread_id).copied() {
                self.compacting_budgets
                    .insert(context.native_thread_id.clone(), budget);
            }
            context.compaction = Some(compaction.clone());
            self.emit_turn_item(compaction);
            return true;
        }
        let metadata = message.get("compact_metadata").unwrap_or(&Value::Null);
        if self.budgets.contains_key(&context.native_thread_id) {
            let compacting_budget = self.compacting_budgets.remove(&context.native_thread_id);
            // Aggregate persisted usage cannot identify attachments in a preserved segment.
            // Retain it conservatively on partial compacts.
            if metadata.get("preserved_segment").is_none()
                && metadata.get("preserved_messages").is_none()
                && let Some(budget) = self.budgets.get_mut(&context.native_thread_id)
            {
                let compacted = compacting_budget.unwrap_or(*budget);
                budget.pages = budget.pages.saturating_sub(compacted.pages);
                budget.bytes = budget.bytes.saturating_sub(compacted.bytes);
            }
            let native_thread_id = context.native_thread_id.clone();
            self.persist_attachment_budget(&native_thread_id);
        }
        self.forget_delivered_app_context(&context.native_thread_id);
        context.app_context_offered = None;
        if let Some(stream) = context.stream_usage.as_mut() {
            stream.usage = None;
        }
        let after_token_count = metadata
            .get("post_tokens")
            .and_then(Value::as_f64)
            .filter(|tokens| tokens.is_finite() && *tokens > 0.0)
            .map(|tokens| tokens.round() as u64);
        context.compaction_tokens = after_token_count;
        if let Some(tokens) = after_token_count {
            self.emit_context_usage(context, ContextUsage::Tokens(tokens));
        }
        let mut completed = compaction;
        if let Some(object) = completed.as_object_mut() {
            object.insert("status".to_owned(), json!("completed"));
            object.insert("title".to_owned(), json!("Context compacted"));
            if object.get("completedAt").is_none_or(Value::is_null) {
                object.insert("completedAt".to_owned(), json!(iso(now)));
            }
            object.insert("updatedAt".to_owned(), json!(iso(now)));
            if let Some(before) = metadata.get("pre_tokens") {
                object.insert("beforeTokenCount".to_owned(), before.clone());
            }
            if let Some(after) = after_token_count {
                object.insert("afterTokenCount".to_owned(), json!(after));
            }
        }
        self.emit_turn_item(completed);
        context.compaction = None;
        true
    }

    /// A `status` frame that reports how a compaction ended.
    fn apply_compaction_status(&mut self, context: &mut TurnContext, message: &Value) {
        let compact_result = str_field(message, "compact_result");
        // The CLI reports a compaction it aborted for our interrupt as failed.
        let failed = compact_result == Some("failed")
            && !self.interrupted_turns.contains(&context.provider_turn_id);
        let compact_error = str_field(message, "compact_error").map(str::to_owned);
        if message.get("compact_result").is_some() {
            context.compaction_failure = failed.then(|| compact_error.clone());
        }
        if !context
            .compaction
            .as_ref()
            .is_some_and(|item| item["status"] == "running")
        {
            return;
        }
        let Some(mut compaction) = context.compaction.take() else {
            return;
        };
        let now = iso(self.now());
        let succeeded = compact_result == Some("success");
        if let Some(object) = compaction.as_object_mut() {
            let (status, title) = if succeeded {
                ("completed", "Context compacted")
            } else if failed {
                ("failed", "Context compaction failed")
            } else {
                ("interrupted", "Context compaction stopped")
            };
            object.insert("status".to_owned(), json!(status));
            object.insert("title".to_owned(), json!(title));
            if failed && let Some(error) = compact_error.filter(|error| !error.is_empty()) {
                object.insert("summary".to_owned(), json!(error));
            }
            object.insert("completedAt".to_owned(), json!(now));
            object.insert("updatedAt".to_owned(), json!(now));
        }
        self.emit_turn_item(compaction.clone());
        if succeeded {
            // A successful status can precede the boundary that supplies its token counts.
            context.compaction = Some(compaction);
        } else {
            self.compacting_budgets.remove(&context.native_thread_id);
        }
    }

    /// `finalizeActiveTurn`'s end of a compaction still running: failed, or stopped with an
    /// interrupted or cancelled turn, with the `/compact` result's text as its summary.
    pub(super) fn end_running_compaction(
        &mut self,
        context: &mut TurnContext,
        status: RuntimeTurnState,
        result: Option<&Value>,
        completed_at: i64,
    ) {
        let compaction = context.compaction.take();
        let Some(mut compaction) = compaction.filter(|item| item["status"] == "running") else {
            return;
        };
        let reason = result
            .filter(|result| str_field(result, "subtype") == Some("success"))
            .and_then(|result| str_field(result, "result"))
            .map(js_trim)
            .unwrap_or_default()
            .to_owned();
        if let Some(object) = compaction.as_object_mut() {
            let (status, title) = match status {
                RuntimeTurnState::Completed => ("failed", "Context compaction failed"),
                RuntimeTurnState::Failed => ("failed", "Context compaction failed"),
                RuntimeTurnState::Interrupted => ("interrupted", "Context compaction stopped"),
                RuntimeTurnState::Cancelled => ("cancelled", "Context compaction stopped"),
            };
            object.insert("status".to_owned(), json!(status));
            object.insert("title".to_owned(), json!(title));
            if !reason.is_empty() {
                object.insert("summary".to_owned(), json!(reason));
            }
            object.insert("completedAt".to_owned(), json!(iso(completed_at)));
            object.insert("updatedAt".to_owned(), json!(iso(completed_at)));
        }
        self.emit_turn_item(compaction);
    }
}

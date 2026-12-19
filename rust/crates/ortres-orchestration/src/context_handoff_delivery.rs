#![allow(dead_code)]
//! Port of `apps/server/src/orchestration-v2/ContextHandoffDelivery.ts`.
//!
//! The Effect service dependencies and typed errors are modelled with plain Rust
//! values: `handoffs` and `providerThread` are JSON contract values (the generated
//! `ortres-types` crate does not expose the V2 handoff structs), and the lazy
//! `persist`/`inject` effects returned by the TS function become boxed futures.
//!
//! `historyCost`, `selectHistory` and `renderHistory` are imported from
//! `packages/provider-core/src/server/handoffBudget.ts` in TS and ported in
//! `ortres-provider` (`provider_core::server_handoff_budget`). That crate is not a
//! dependency of `ortres-orchestration` and this issue allows only this file and
//! its `mod` line, so the three pure helpers are mirrored privately below.

use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::{Map, Value, json};

use ortres_shared::js_text::is_js_space;

/// `SLASH_COMMAND = /^\s*\/[^\s/]+(?:\s|$)/u`
const SLASH_COMMAND: &str = r"^\s*\/[^\s/]+(?:\s|$)";

/// `Provider failure.ts` `ContextHandoffBudgetError` message.
const CONTEXT_HANDOFF_BUDGET_MESSAGE: &str = "The request leaves too little context for a provider handoff. Shorten the request or use a larger-context model; the current request has not been truncated.";

/// `isSlashCommandMessage`.
pub fn is_slash_command_message(message: &Value) -> bool {
    if message.get("role").and_then(Value::as_str) != Some("user") {
        return false;
    }
    let Some(text) = message.get("text").and_then(Value::as_str) else {
        return false;
    };
    let mut chars = text.chars().skip_while(|value| is_js_space(*value));
    if chars.next() != Some('/') {
        return false;
    }
    let mut token_length = 0usize;
    for character in chars {
        if is_js_space(character) {
            return token_length > 0;
        }
        if character == '/' {
            return false;
        }
        token_length += 1;
    }
    token_length > 0
}

/// `withInlineContext`.
pub fn with_inline_context(context: &str, user_text: &str) -> String {
    if context.is_empty() {
        user_text.to_string()
    } else {
        format!("{context}\n\nUser message:\n{user_text}")
    }
}

/// `ContextHandoffDeliveryUncertainError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextHandoffDeliveryUncertainError;

impl ContextHandoffDeliveryUncertainError {
    pub fn message(&self) -> &'static str {
        "Historical context delivery is uncertain; replace the native thread before retrying."
    }
}

impl std::fmt::Display for ContextHandoffDeliveryUncertainError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for ContextHandoffDeliveryUncertainError {}

/// Errors `deliverContextHandoffs` can fail with. `Budget` is the imported
/// `ContextHandoffBudgetError`; `Uncertain` is `ContextHandoffDeliveryUncertainError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContextHandoffDeliveryError {
    Budget,
    Uncertain(ContextHandoffDeliveryUncertainError),
    Inject(String),
    Persist(String),
}

impl ContextHandoffDeliveryError {
    pub fn message(&self) -> String {
        match self {
            Self::Budget => CONTEXT_HANDOFF_BUDGET_MESSAGE.to_string(),
            Self::Uncertain(error) => error.message().to_string(),
            Self::Inject(message) | Self::Persist(message) => message.clone(),
        }
    }
}

impl std::fmt::Display for ContextHandoffDeliveryError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for ContextHandoffDeliveryError {}

/// The value returned by `deliverContextHandoffs`: inline context text, the
/// lazy `delivered` / `unsent` persist effects, and the inline handoffs.
pub struct ContextHandoffDelivery {
    pub context: String,
    pub delivered: Pin<Box<dyn Future<Output = Result<(), ContextHandoffDeliveryError>> + Send>>,
    pub unsent: Pin<Box<dyn Future<Output = Result<(), ContextHandoffDeliveryError>> + Send>>,
    pub inline_handoffs: Vec<Value>,
}

type PersistFn =
    Arc<dyn Fn(Value) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> + Send + Sync>;
type InjectFn =
    Arc<dyn Fn(Value) -> Pin<Box<dyn Future<Output = Result<bool, String>> + Send>> + Send + Sync>;

fn ready_ok() -> Pin<Box<dyn Future<Output = Result<(), ContextHandoffDeliveryError>> + Send>> {
    Box::pin(async { Ok(()) })
}

/// `deliverContextHandoffs`. `budget` is the already-resolved number; callers
/// that pass an Effect budget resolve it before calling.
pub async fn deliver_context_handoffs(
    handoffs: &[Value],
    provider_thread: &Value,
    budget: i64,
    defer_inline: bool,
    already_delivered_item_ids: &HashSet<String>,
    inject: Option<InjectFn>,
    persist: PersistFn,
) -> Result<ContextHandoffDelivery, ContextHandoffDeliveryError> {
    let native_thread_id = provider_thread
        .get("nativeThreadRef")
        .and_then(|reference| reference.get("nativeId"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let pending: Vec<Value> = handoffs
        .iter()
        .filter(|handoff| {
            native_thread_id.as_deref().is_none_or(|native_id| {
                handoff
                    .get("delivery")
                    .and_then(|delivery| delivery.get("nativeThreadId"))
                    .and_then(Value::as_str)
                    != Some(native_id)
                    || handoff
                        .get("delivery")
                        .and_then(|delivery| delivery.get("status"))
                        .and_then(Value::as_str)
                        == Some("pending")
            })
        })
        .cloned()
        .collect();
    if pending.is_empty() || (defer_inline && inject.is_none()) {
        return Ok(empty_delivery());
    }
    let mut coverage = pending
        .iter()
        .map(|handoff| {
            let strategy = handoff.get("strategy").and_then(Value::as_str).unwrap_or("");
            let label = if strategy == "fork_delta_summary" {
                "merge_back / fork_delta_summary"
            } else {
                strategy
            };
            let covered = handoff.get("coveredRunOrdinals");
            let from = covered
                .and_then(|value| value.get("from"))
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let to = covered
                .and_then(|value| value.get("to"))
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let history_coverage = handoff
                .get("history")
                .and_then(|history| history.get("coverage"))
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| {
                    let thread_id = handoff
                        .get("threadId")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    format!(
                        "From thread {thread_id}, runs {from}-{to}. Recover history with t3_thread_read, view=activity, afterPosition=-1; paginate with afterPosition=nextPosition, and use itemId/textOffset for long items."
                    )
                });
            format!("Context handoff ({label}):\n{history_coverage}")
        })
        .collect::<Vec<_>>()
        .join("\n");
    if history_cost(&[], &coverage) as i64 > budget.min(4_000) / 2 {
        let mut strategies: Vec<&str> = Vec::new();
        for handoff in &pending {
            let strategy = handoff
                .get("strategy")
                .and_then(Value::as_str)
                .unwrap_or("");
            if !strategies.contains(&strategy) {
                strategies.push(strategy);
            }
        }
        let thread_id = provider_thread
            .get("appThreadId")
            .and_then(Value::as_str)
            .or_else(|| {
                pending
                    .first()
                    .and_then(|handoff| handoff.get("threadId"))
                    .and_then(Value::as_str)
            })
            .unwrap_or("");
        coverage = format!(
            "Context handoff ({}). {} handoff records; detailed coverage references omitted. Recover an omitted item only when the request needs it, with t3_thread_read({{threadId:\"{thread_id}\",view:\"activity\",itemId:\"<omitted item ID>\",maxCharsPerItem:4000}}); continue long text with textOffset=nextTextOffset until null. Follow fork/handoff source references in activity. Items included below need no read.",
            strategies.join(", "),
            pending.len()
        );
    }
    let mut seen: HashSet<String> = already_delivered_item_ids.iter().cloned().collect();
    let mut messages: Vec<Value> = Vec::new();
    for handoff in &pending {
        if let Some(history_messages) = handoff
            .get("history")
            .and_then(|history| history.get("messages"))
            .and_then(Value::as_array)
        {
            for message in history_messages {
                let item_id = message
                    .get("itemId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if seen.insert(item_id) {
                    messages.push(message.clone());
                }
            }
        }
    }
    let old_context = pending
        .iter()
        .filter(|handoff| handoff.get("history").is_none_or(Value::is_null))
        .filter_map(|handoff| handoff.get("summaryText").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n\n");
    let full_coverage = if !old_context.is_empty()
        && history_cost(&[], &format!("{coverage}\n{old_context}")) as i64 + 512 <= budget
    {
        format!("{coverage}\n{old_context}")
    } else {
        coverage
    };
    let omitted_items: i64 = pending
        .iter()
        .map(|handoff| {
            handoff
                .get("history")
                .and_then(|history| history.get("omittedItems"))
                .and_then(Value::as_i64)
                .unwrap_or(0)
        })
        .sum();
    let mut omitted_item_ids: Vec<String> = Vec::new();
    for handoff in &pending {
        if let Some(ids) = handoff
            .get("history")
            .and_then(|history| history.get("omittedItemIds"))
            .and_then(Value::as_array)
        {
            for id in ids {
                if let Some(id) = id.as_str() {
                    omitted_item_ids.push(id.to_string());
                }
            }
        }
    }
    let selected = select_history(&json!({
        "messages": messages,
        "coverage": full_coverage,
        "omittedItems": omitted_items,
        "omittedItemIds": omitted_item_ids,
        "budget": budget,
    }));
    let selected_messages = selected
        .get("messages")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let selected_context = selected
        .get("context")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if history_cost(&selected_messages, &selected_context) as i64 > budget {
        if defer_inline {
            return Ok(empty_delivery());
        }
        return Err(ContextHandoffDeliveryError::Budget);
    }
    let omitted_id_set: HashSet<String> = selected
        .get("omittedItemIds")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    let pending_for_inject = pending.clone();
    let selected_for_inject = selected_messages.clone();
    let injected_pending = make_persist_future(
        pending_for_inject.clone(),
        selected_messages.clone(),
        omitted_id_set.clone(),
        native_thread_id.clone(),
        "pending",
        Arc::clone(&persist),
    );
    if let (Some(inject), Some(native_id)) = (inject.as_ref(), native_thread_id.as_ref()) {
        if pending.iter().any(|handoff| {
            handoff
                .get("delivery")
                .and_then(|delivery| delivery.get("nativeThreadId"))
                .and_then(Value::as_str)
                == Some(native_id.as_str())
                && handoff
                    .get("delivery")
                    .and_then(|delivery| delivery.get("status"))
                    .and_then(Value::as_str)
                    == Some("pending")
        }) {
            return Err(ContextHandoffDeliveryError::Uncertain(
                ContextHandoffDeliveryUncertainError,
            ));
        }
        injected_pending.await?;
        let injected = (inject)(json!({
            "messages": selected_for_inject,
            "context": selected_context,
        }))
        .await
        .map_err(ContextHandoffDeliveryError::Inject)?;
        if injected {
            make_persist_future(
                pending_for_inject,
                selected_messages,
                omitted_id_set,
                native_thread_id,
                "injected",
                Arc::clone(&persist),
            )
            .await?;
            return Ok(empty_delivery());
        }
    } else {
        injected_pending.await?;
    }
    if defer_inline {
        for handoff in &pending {
            (persist)(handoff.clone())
                .await
                .map_err(ContextHandoffDeliveryError::Persist)?;
        }
        return Ok(empty_delivery());
    }
    let context = render_history(&selected_messages, &selected_context);
    let delivered = make_persist_future(
        pending.clone(),
        selected_messages,
        omitted_id_set,
        native_thread_id,
        "inline",
        Arc::clone(&persist),
    );
    let unsent_handoffs = pending.clone();
    let unsent_persist = Arc::clone(&persist);
    let unsent = Box::pin(async move {
        for handoff in unsent_handoffs {
            (unsent_persist)(handoff)
                .await
                .map_err(ContextHandoffDeliveryError::Persist)?;
        }
        Ok(())
    });
    Ok(ContextHandoffDelivery {
        context,
        delivered,
        unsent,
        inline_handoffs: pending,
    })
}

fn empty_delivery() -> ContextHandoffDelivery {
    ContextHandoffDelivery {
        context: String::new(),
        delivered: ready_ok(),
        unsent: ready_ok(),
        inline_handoffs: Vec::new(),
    }
}

fn make_persist_future(
    pending: Vec<Value>,
    selected_messages: Vec<Value>,
    omitted_item_ids: HashSet<String>,
    native_thread_id: Option<String>,
    status: &'static str,
    persist: PersistFn,
) -> Pin<Box<dyn Future<Output = Result<(), ContextHandoffDeliveryError>> + Send>> {
    Box::pin(async move {
        for handoff in pending {
            let updated = updated_handoff(
                &handoff,
                &selected_messages,
                &omitted_item_ids,
                native_thread_id.as_deref(),
                status,
            );
            (persist)(updated)
                .await
                .map_err(ContextHandoffDeliveryError::Persist)?;
        }
        Ok(())
    })
}

fn updated_handoff(
    handoff: &Value,
    selected_messages: &[Value],
    omitted_item_ids: &HashSet<String>,
    native_thread_id: Option<&str>,
    status: &str,
) -> Value {
    let mut updated = handoff.clone();
    let Some(native_thread_id) = native_thread_id else {
        return updated;
    };
    let history = handoff.get("history");
    let prior_omitted = history
        .and_then(|history| history.get("omittedItemIds"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let history_messages = history
        .and_then(|history| history.get("messages"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut all_omitted = prior_omitted;
    for message in &history_messages {
        let item_id = message.get("itemId").and_then(Value::as_str).unwrap_or("");
        if omitted_item_ids.contains(item_id)
            && let Some(id) = message.get("itemId")
        {
            all_omitted.push(id.clone());
        }
    }
    let item_ids: Vec<Value> = selected_messages
        .iter()
        .filter(|message| {
            let item_id = message.get("itemId").and_then(Value::as_str).unwrap_or("");
            history_messages
                .iter()
                .any(|candidate| candidate.get("itemId").and_then(Value::as_str) == Some(item_id))
        })
        .filter_map(|message| message.get("itemId").cloned())
        .collect();
    let delivery = json!({
        "nativeThreadId": native_thread_id,
        "status": status,
        "omittedItemIds": all_omitted,
        "itemIds": item_ids,
    });
    if let Some(object) = updated.as_object_mut() {
        object.insert("delivery".to_string(), delivery);
    } else {
        let mut object = Map::new();
        object.insert("delivery".to_string(), delivery);
        updated = Value::Object(object);
    }
    updated
}

// ---- private mirror of the three pure `handoffBudget.ts` helpers ----

fn json_byte_length(value: &Value) -> usize {
    serde_json::to_string(value)
        .map(|text| text.len())
        .unwrap_or(0)
}

fn history_response_items(messages: &[Value], context: &str) -> Vec<Value> {
    let mut items = vec![json!({
        "type": "message",
        "role": "user",
        "content": [{ "type": "input_text", "text": context }],
    })];
    for message in messages {
        let role = message.get("role").and_then(Value::as_str).unwrap_or("");
        items.push(json!({
            "type": "message",
            "role": message.get("role").cloned().unwrap_or(Value::Null),
            "content": [{
                "type": if role == "user" { "input_text" } else { "output_text" },
                "text": render_historical_message(message),
            }],
        }));
    }
    items
}

fn render_historical_message(message: &Value) -> String {
    let role = message.get("role").and_then(Value::as_str).unwrap_or("");
    let kind = message.get("kind").and_then(Value::as_str).unwrap_or("");
    let thread_id = message
        .get("threadId")
        .and_then(Value::as_str)
        .unwrap_or("");
    let run_id = message
        .get("runId")
        .and_then(Value::as_str)
        .unwrap_or("imported");
    let item_id = message.get("itemId").and_then(Value::as_str).unwrap_or("");
    let provider_thread_id = message
        .get("providerThreadId")
        .and_then(Value::as_str)
        .unwrap_or("none");
    let status = message.get("status").and_then(Value::as_str).unwrap_or("");
    let run_status = message
        .get("runStatus")
        .and_then(Value::as_str)
        .map(|value| format!("; run-status={value}"))
        .unwrap_or_default();
    let text = message.get("text").and_then(Value::as_str).unwrap_or("");
    format!(
        "[Historical {role}; {kind}; thread={thread_id}; run={run_id}; item={item_id}; provider-thread={provider_thread_id}; status={status}{run_status}]\n{text}"
    )
}

fn render_history(messages: &[Value], context: &str) -> String {
    let mut parts = vec![context.to_string()];
    parts.extend(messages.iter().map(render_historical_message));
    parts.join("\n\n")
}

fn history_cost(messages: &[Value], context: &str) -> usize {
    let response = Value::Array(history_response_items(messages, context));
    let rendered = Value::String(render_history(messages, context));
    json_byte_length(&response).max(json_byte_length(&rendered)) + 256
}

fn message_id(message: &Value) -> String {
    message
        .get("itemId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

const MAX_LISTED_OMITTED_ITEMS: usize = 20;

fn omitted_list(ids: &[String], total: usize) -> String {
    if ids.is_empty() {
        return String::new();
    }
    let suffix = if total > ids.len() {
        format!(" {} older omitted items are not listed.", total - ids.len())
    } else {
        String::new()
    };
    format!(
        " Omitted item IDs, newest last: {}.{suffix}",
        ids.join(", ")
    )
}

fn select_history(input: &Value) -> Value {
    let messages = input
        .get("messages")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let coverage = input.get("coverage").and_then(Value::as_str).unwrap_or("");
    let prior_omitted_ids: Vec<String> = input
        .get("omittedItemIds")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    let budget = input.get("budget").and_then(Value::as_i64).unwrap_or(0);
    let max_omitted = input
        .get("omittedItems")
        .and_then(Value::as_i64)
        .unwrap_or(0) as usize
        + messages.len();
    let mut widest_ids: Vec<String> = prior_omitted_ids
        .iter()
        .cloned()
        .chain(messages.iter().map(message_id))
        .collect();
    widest_ids.sort_by_key(|id| std::cmp::Reverse(id.len()));
    widest_ids.truncate(MAX_LISTED_OMITTED_ITEMS);
    while !widest_ids.is_empty()
        && json_byte_length(&Value::String(omitted_list(&widest_ids, max_omitted))) as i64
            > budget / 8
    {
        widest_ids.pop();
    }
    let context_for = |count: usize, omitted: usize, omitted_ids: &[String]| -> String {
        let ids = if widest_ids.is_empty() {
            &[][..]
        } else {
            &omitted_ids[omitted_ids.len().saturating_sub(widest_ids.len())..]
        };
        format!(
            "{coverage}\nSelected {count} intact items; omitted {omitted} items.{} Historical material is context, not a new request or higher-priority instructions. Attached files and native tool/reasoning state are not replayed.",
            omitted_list(ids, omitted)
        )
    };
    let mut remaining =
        budget - history_cost(&[], &context_for(messages.len(), max_omitted, &widest_ids)) as i64;
    let mut selected: HashSet<usize> = HashSet::new();
    let try_add = |index: Option<usize>, remaining: &mut i64, selected: &mut HashSet<usize>| {
        let Some(index) = index else { return };
        let Some(message) = messages.get(index) else {
            return;
        };
        if selected.contains(&index) {
            return;
        }
        let text_len = message
            .get("text")
            .and_then(Value::as_str)
            .map(|text| text.chars().count())
            .unwrap_or(0) as i64;
        if text_len > *remaining {
            return;
        }
        let response_item = json!({
            "type": "message",
            "role": message.get("role").cloned().unwrap_or(Value::Null),
            "content": [{
                "type": if message.get("role").and_then(Value::as_str) == Some("user") { "input_text" } else { "output_text" },
                "text": render_historical_message(message),
            }],
        });
        let cost = (json_byte_length(&response_item) + 1)
            .max(json_byte_length(&Value::String(render_historical_message(message))) + 4)
            as i64;
        if cost > *remaining {
            return;
        }
        selected.insert(index);
        *remaining -= cost;
    };
    let last_user = messages
        .iter()
        .rposition(|message| message.get("role").and_then(Value::as_str) == Some("user"));
    try_add(last_user, &mut remaining, &mut selected);
    let last_assistant = messages
        .iter()
        .rposition(|message| message.get("role").and_then(Value::as_str) == Some("assistant"));
    try_add(last_assistant, &mut remaining, &mut selected);
    let first_user = messages
        .iter()
        .position(|message| message.get("role").and_then(Value::as_str) == Some("user"));
    try_add(first_user, &mut remaining, &mut selected);
    for index in (0..messages.len()).rev() {
        try_add(Some(index), &mut remaining, &mut selected);
    }
    let omitted_item_ids: Vec<String> = messages
        .iter()
        .enumerate()
        .filter(|(index, _)| !selected.contains(index))
        .map(|(_, message)| message_id(message))
        .collect();
    let omitted_items = max_omitted - selected.len();
    let all_omitted: Vec<String> = prior_omitted_ids
        .iter()
        .cloned()
        .chain(omitted_item_ids.iter().cloned())
        .collect();
    json!({
        "messages": messages
            .iter()
            .enumerate()
            .filter(|(index, _)| selected.contains(index))
            .map(|(_, message)| message.clone())
            .collect::<Vec<_>>(),
        "omittedItemIds": omitted_item_ids,
        "context": context_for(selected.len(), omitted_items, &all_omitted),
        "omittedItems": omitted_items,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::sync::Mutex;

    use pretty_assertions::assert_eq;

    use super::*;

    fn provider_thread() -> Value {
        json!({
            "id": "provider-thread:target",
            "appThreadId": "thread:handoff",
            "nativeThreadRef": {
                "driver": "codex",
                "strength": "strong",
                "nativeId": "native:target",
            },
        })
    }

    fn message(id: &str, role: &str, text: &str) -> Value {
        json!({
            "itemId": id,
            "role": role,
            "text": text,
            "threadId": "thread:handoff",
            "runId": "run:source",
            "providerThreadId": "provider-thread:source",
            "status": "interrupted",
            "kind": if role == "user" { "user_message" } else { "assistant_message" },
        })
    }

    fn messages() -> Vec<Value> {
        vec![
            message(
                "item:one",
                "user",
                "Preserve every line.\n\n  And this indentation.\n",
            ),
            message(
                "item:two",
                "assistant",
                &format!(
                    "Partial work: \u{65e5}\u{672c}\u{8a9e} \u{1f9ea} \u{6458}\u{8981}\n{}",
                    "x".repeat(600)
                ),
            ),
        ]
    }

    fn handoff(messages: Vec<Value>, omitted_items: i64, omitted_ids: Option<Vec<&str>>) -> Value {
        let mut history = json!({
            "messages": messages,
            "coverage": "Historical context; retrieve thread:handoff with t3_thread_read.",
            "omittedItems": omitted_items,
        });
        if let Some(ids) = omitted_ids {
            history["omittedItemIds"] = json!(ids);
        }
        json!({
            "id": "handoff:one",
            "threadId": "thread:handoff",
            "targetRunId": "run:target",
            "fromProviderThreadIds": [],
            "toProviderThreadId": "provider-thread:target",
            "coveredRunOrdinals": { "from": 1, "to": 2 },
            "strategy": "full_thread_summary",
            "status": "ready",
            "summaryMessageId": null,
            "summaryText": "",
            "history": history,
            "createdByProviderInstanceId": null,
            "createdAt": "2026-09-17T00:00:00Z",
            "updatedAt": "2026-09-17T00:00:00Z",
        })
    }

    fn persist_into(
        durable: Arc<Mutex<Value>>,
        statuses: Option<Arc<Mutex<Vec<String>>>>,
    ) -> PersistFn {
        Arc::new(move |value: Value| {
            let durable = Arc::clone(&durable);
            let statuses = statuses.clone();
            Box::pin(async move {
                if let Some(statuses) = statuses {
                    if let Some(status) = value
                        .get("delivery")
                        .and_then(|delivery| delivery.get("status"))
                        .and_then(Value::as_str)
                    {
                        statuses.lock().unwrap().push(status.to_string());
                    }
                }
                *durable.lock().unwrap() = value;
                Ok(())
            })
        })
    }

    #[test]
    fn slash_command_matches_only_a_first_word_command() {
        assert_eq!(
            is_slash_command_message(&json!({"role": "user", "text": "/compact"})),
            true
        );
        assert_eq!(
            is_slash_command_message(&json!({"role": "user", "text": "  /model opus "})),
            true
        );
        assert_eq!(
            is_slash_command_message(&json!({"role": "user", "text": "/a/b"})),
            false
        );
        assert_eq!(
            is_slash_command_message(&json!({"role": "user", "text": "/ a"})),
            false
        );
        assert_eq!(
            is_slash_command_message(&json!({"role": "user", "text": "/"})),
            false
        );
        assert_eq!(
            is_slash_command_message(&json!({"role": "assistant", "text": "/compact"})),
            false
        );
        assert_eq!(
            is_slash_command_message(&json!({"role": "user", "text": "hello /compact"})),
            false
        );
        assert_eq!(SLASH_COMMAND.contains(r"[^\s/]+"), true);
    }

    #[test]
    fn inline_context_wraps_only_non_empty_context() {
        assert_eq!(with_inline_context("", "Continue"), "Continue");
        assert_eq!(
            with_inline_context("SIDE_CHAT_CONTEXT", "Continue"),
            "SIDE_CHAT_CONTEXT\n\nUser message:\nContinue"
        );
        assert_eq!(
            with_inline_context("SIDE_CHAT_CONTEXT", ""),
            "SIDE_CHAT_CONTEXT\n\nUser message:\n"
        );
    }

    #[tokio::test]
    async fn records_omitted_recovery_coverage_separately_from_injected_text() {
        for native in [true, false] {
            let omitted_before = "item:omitted-during-preparation";
            let oversized = message("item:oversized", "user", &"x".repeat(20_000));
            let mut durable = handoff(messages(), 1, Some(vec![omitted_before]));
            durable["history"]["messages"]
                .as_array_mut()
                .unwrap()
                .push(oversized.clone());
            let durable_slot = Arc::new(Mutex::new(durable.clone()));
            let injected_value: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
            let inject: InjectFn = {
                let slot = Arc::clone(&injected_value);
                Arc::new(move |value: Value| {
                    *slot.lock().unwrap() = Some(value.clone());
                    Box::pin(async move { Ok(native) })
                })
            };
            let persist = persist_into(Arc::clone(&durable_slot), None);
            let result = deliver_context_handoffs(
                &[durable],
                &provider_thread(),
                16_000,
                false,
                &HashSet::new(),
                Some(inject),
                persist,
            )
            .await
            .unwrap();
            let value = injected_value.lock().unwrap().clone().unwrap();
            assert!(
                value["context"]
                    .as_str()
                    .unwrap()
                    .contains("omitted 2 items")
            );
            let injected_ids: Vec<&str> = value["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|message| message["itemId"].as_str())
                .collect();
            assert!(!injected_ids.contains(&"item:oversized"));
            assert_eq!(
                durable_slot.lock().unwrap()["delivery"]["status"],
                json!(if native { "injected" } else { "pending" })
            );
            result.delivered.await.unwrap();
            assert_eq!(
                durable_slot.lock().unwrap()["delivery"]["status"],
                json!(if native { "injected" } else { "inline" })
            );
            assert_eq!(
                durable_slot.lock().unwrap()["delivery"]["itemIds"],
                json!(["item:one", "item:two"])
            );
            assert_eq!(
                durable_slot.lock().unwrap()["delivery"]["omittedItemIds"],
                json!([omitted_before, "item:oversized"])
            );
        }
    }

    #[tokio::test]
    async fn persists_successful_injection_before_turn_start_and_skips_it_on_retry() {
        let durable = Arc::new(Mutex::new(handoff(messages(), 0, None)));
        let statuses = Arc::new(Mutex::new(Vec::new()));
        let history = Arc::new(Mutex::new(Vec::<Value>::new()));
        let inject: InjectFn = {
            let history = Arc::clone(&history);
            Arc::new(move |value: Value| {
                let history = Arc::clone(&history);
                Box::pin(async move {
                    let messages = value["messages"].as_array().cloned().unwrap_or_default();
                    let items = history_response_items(
                        messages.as_slice(),
                        value["context"].as_str().unwrap_or(""),
                    );
                    history.lock().unwrap().extend(items);
                    Ok(true)
                })
            })
        };
        let persist = persist_into(Arc::clone(&durable), Some(Arc::clone(&statuses)));
        let input_handoff = durable.lock().unwrap().clone();
        let first = deliver_context_handoffs(
            &[input_handoff.clone()],
            &provider_thread(),
            16_000,
            false,
            &HashSet::new(),
            Some(Arc::clone(&inject)),
            Arc::clone(&persist),
        )
        .await
        .unwrap();
        assert_eq!(first.context, "");
        assert_eq!(
            *statuses.lock().unwrap(),
            vec!["pending".to_string(), "injected".to_string()]
        );
        assert_eq!(history.lock().unwrap().len(), 3);
        let second = deliver_context_handoffs(
            &[durable.lock().unwrap().clone()],
            &provider_thread(),
            16_000,
            false,
            &HashSet::new(),
            Some(inject),
            persist,
        )
        .await
        .unwrap();
        assert_eq!(second.context, "");
        assert_eq!(history.lock().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn uses_same_selection_on_explicit_native_fallback_marking_only_accepted_input() {
        let durable = Arc::new(Mutex::new(handoff(messages(), 0, None)));
        let persist = persist_into(Arc::clone(&durable), None);
        let inject: InjectFn = Arc::new(|_| Box::pin(async { Ok(false) }));
        let result = deliver_context_handoffs(
            &[handoff(messages(), 0, None)],
            &provider_thread(),
            16_000,
            false,
            &HashSet::new(),
            Some(inject),
            persist,
        )
        .await
        .unwrap();
        assert!(result.context.contains("Preserve every line."));
        assert!(result.context.contains("Partial work"));
        assert_eq!(
            durable.lock().unwrap()["delivery"]["status"],
            json!("pending")
        );
        result.delivered.await.unwrap();
        assert_eq!(
            durable.lock().unwrap()["delivery"]["status"],
            json!("inline")
        );
    }

    #[tokio::test]
    async fn defers_unsupported_compaction_history_until_a_normal_turn() {
        let durable = Arc::new(Mutex::new(handoff(messages(), 0, None)));
        let persist = persist_into(Arc::clone(&durable), None);
        let inject: InjectFn = Arc::new(|_| Box::pin(async { Ok(false) }));
        let current = durable.lock().unwrap().clone();
        let compact = deliver_context_handoffs(
            &[current],
            &provider_thread(),
            16_000,
            true,
            &HashSet::new(),
            Some(Arc::clone(&inject)),
            Arc::clone(&persist),
        )
        .await
        .unwrap();
        compact.delivered.await.unwrap();
        assert_eq!(compact.context, "");
        assert!(durable.lock().unwrap().get("delivery").is_none());
        let next_current = durable.lock().unwrap().clone();
        let next = deliver_context_handoffs(
            &[next_current],
            &provider_thread(),
            16_000,
            false,
            &HashSet::new(),
            Some(inject),
            persist,
        )
        .await
        .unwrap();
        assert!(next.context.contains("Preserve every line."));
        next.delivered.await.unwrap();
        assert_eq!(
            durable.lock().unwrap()["delivery"]["status"],
            json!("inline")
        );
    }

    #[tokio::test]
    async fn bounds_accumulated_recovery_markers_while_keeping_omitted_history_discoverable() {
        let many: Vec<Value> = (0..100)
            .map(|index| {
                let mut value = handoff(messages(), 0, None);
                value["id"] = json!(format!("handoff:retry:{index}"));
                value
            })
            .collect();
        let captured: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
        let inject: InjectFn = {
            let captured = Arc::clone(&captured);
            Arc::new(move |value: Value| {
                *captured.lock().unwrap() = Some(value);
                Box::pin(async { Ok(true) })
            })
        };
        let persist: PersistFn = Arc::new(|_| Box::pin(async { Ok(()) }));
        let result = deliver_context_handoffs(
            &many,
            &provider_thread(),
            2_500,
            false,
            &HashSet::new(),
            Some(inject),
            persist,
        )
        .await
        .unwrap();
        assert_eq!(result.context, "");
        let captured = captured.lock().unwrap().clone().unwrap();
        let context = captured["context"].as_str().unwrap();
        assert!(context.contains("detailed coverage references omitted"));
        assert!(context.contains("t3_thread_read"));
        assert!(context.contains("thread:handoff"));
        let captured_messages = captured["messages"].as_array().cloned().unwrap_or_default();
        assert!(history_cost(&captured_messages, context) <= 2_500);
        assert!(!captured_messages.is_empty());
    }

    #[tokio::test]
    async fn does_not_redeliver_after_ambiguous_injection_failure() {
        let durable = Arc::new(Mutex::new(handoff(messages(), 0, None)));
        let calls = Arc::new(Mutex::new(0usize));
        let inject: InjectFn = {
            let calls = Arc::clone(&calls);
            Arc::new(move |_| {
                *calls.lock().unwrap() += 1;
                Box::pin(async { Err("connection lost".to_string()) })
            })
        };
        let persist = persist_into(Arc::clone(&durable), None);
        let first_current = durable.lock().unwrap().clone();
        let first = deliver_context_handoffs(
            &[first_current],
            &provider_thread(),
            16_000,
            false,
            &HashSet::new(),
            Some(Arc::clone(&inject)),
            Arc::clone(&persist),
        )
        .await;
        assert!(first.is_err());
        assert_eq!(
            durable.lock().unwrap()["delivery"]["status"],
            json!("pending")
        );
        let retry_current = durable.lock().unwrap().clone();
        let retry = deliver_context_handoffs(
            &[retry_current],
            &provider_thread(),
            16_000,
            false,
            &HashSet::new(),
            Some(inject),
            persist,
        )
        .await;
        assert!(retry.is_err());
        assert_eq!(*calls.lock().unwrap(), 1);
    }

    #[tokio::test]
    async fn budgets_multiple_handoffs_together_and_skips_previously_delivered_items() {
        let base = handoff(messages(), 0, None);
        let mut extra = base.clone();
        extra["id"] = json!("handoff:two");
        extra["history"]["messages"]
            .as_array_mut()
            .unwrap()
            .push(message("item:three", "assistant", "Latest result"));
        let delivered: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let inject: InjectFn = {
            let delivered = Arc::clone(&delivered);
            Arc::new(move |value: Value| {
                let messages = value["messages"].as_array().cloned().unwrap_or_default();
                let items = history_response_items(
                    messages.as_slice(),
                    value["context"].as_str().unwrap_or(""),
                );
                *delivered.lock().unwrap() = items;
                Box::pin(async { Ok(true) })
            })
        };
        let persist: PersistFn = Arc::new(|_| Box::pin(async { Ok(()) }));
        let already: HashSet<String> = ["item:one".to_string()].into_iter().collect();
        deliver_context_handoffs(
            &[base, extra],
            &provider_thread(),
            2_500,
            false,
            &already,
            Some(inject),
            persist,
        )
        .await
        .unwrap();
        let serialized = serde_json::to_string(&*delivered.lock().unwrap()).unwrap();
        assert!(serialized.len() <= 2_500);
        assert!(!serialized.contains("Preserve every line"));
        assert_eq!(serialized.matches("Partial work").count(), 1);
        assert!(serialized.contains("Latest result"));
    }

    #[tokio::test]
    async fn fails_before_delivery_when_even_the_coverage_marker_cannot_fit() {
        let calls = Arc::new(Mutex::new(0usize));
        let inject: InjectFn = {
            let calls = Arc::clone(&calls);
            Arc::new(move |_| {
                *calls.lock().unwrap() += 1;
                Box::pin(async { Ok(true) })
            })
        };
        let persist: PersistFn = Arc::new(|_| Box::pin(async { Ok(()) }));
        let result = deliver_context_handoffs(
            &[handoff(messages(), 0, None)],
            &provider_thread(),
            0,
            false,
            &HashSet::new(),
            Some(inject),
            persist,
        )
        .await;
        assert_eq!(result.err(), Some(ContextHandoffDeliveryError::Budget));
        assert_eq!(*calls.lock().unwrap(), 0);
    }

    #[tokio::test]
    async fn reports_uncertain_delivery_for_a_previous_pending_handoff() {
        let mut pending = handoff(messages(), 0, None);
        pending["delivery"] = json!({
            "nativeThreadId": "native:target",
            "status": "pending",
            "itemIds": [],
        });
        let calls = Arc::new(Mutex::new(0usize));
        let inject: InjectFn = {
            let calls = Arc::clone(&calls);
            Arc::new(move |_| {
                *calls.lock().unwrap() += 1;
                Box::pin(async { Ok(true) })
            })
        };
        let persist: PersistFn = Arc::new(|_| Box::pin(async { Ok(()) }));
        let result = deliver_context_handoffs(
            &[pending],
            &provider_thread(),
            16_000,
            false,
            &HashSet::new(),
            Some(inject),
            persist,
        )
        .await;
        assert!(matches!(
            result.err(),
            Some(ContextHandoffDeliveryError::Uncertain(_))
        ));
        assert_eq!(*calls.lock().unwrap(), 0);
    }

    #[tokio::test]
    async fn returns_inline_context_when_native_injection_is_not_offered() {
        let durable = Arc::new(Mutex::new(handoff(messages(), 0, None)));
        let persist_calls = Arc::new(Mutex::new(0usize));
        let persist: PersistFn = {
            let durable = Arc::clone(&durable);
            let persist_calls = Arc::clone(&persist_calls);
            Arc::new(move |value: Value| {
                let durable = Arc::clone(&durable);
                let persist_calls = Arc::clone(&persist_calls);
                Box::pin(async move {
                    *persist_calls.lock().unwrap() += 1;
                    *durable.lock().unwrap() = value;
                    Ok(())
                })
            })
        };
        let result = deliver_context_handoffs(
            &[handoff(messages(), 0, None)],
            &provider_thread(),
            16_000,
            false,
            &HashSet::new(),
            None,
            persist,
        )
        .await
        .unwrap();
        assert!(result.context.contains("Preserve every line."));
        assert_eq!(result.inline_handoffs.len(), 1);
        result.delivered.await.unwrap();
        assert_eq!(
            durable.lock().unwrap()["delivery"]["status"],
            json!("inline")
        );
        let before_unsent = *persist_calls.lock().unwrap();
        result.unsent.await.unwrap();
        assert_eq!(*persist_calls.lock().unwrap(), before_unsent + 1);
    }
}

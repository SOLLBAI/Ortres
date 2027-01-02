//! Port of `apps/server/src/orchestration-v2/ContextHandoffDelivery.ts`.
//!
//! Handoffs, provider threads and historical messages are the contract's JSON.

use std::collections::HashSet;
use std::sync::Arc;

use futures::future::{BoxFuture, FutureExt};
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2HistoricalContext;
use ortres_provider::provider_failure::CONTEXT_HANDOFF_BUDGET_MESSAGE;
use ortres_provider::server_handoff_budget::{history_cost, render_history, select_history};
use ortres_shared::js_text::{is_js_space, js_trim_start};
use serde_json::{Value, json};

/// `SLASH_COMMAND`: `/^\s*\/[^\s/]+(?:\s|$)/u`. A first word with a second slash is a path, not a
/// command.
fn slash_command(text: &str) -> bool {
    js_trim_start(text)
        .strip_prefix('/')
        .and_then(|rest| rest.split(is_js_space).next())
        .is_some_and(|word| !word.is_empty() && !word.contains('/'))
}

/// `isSlashCommandMessage`. Providers only run a native command that opens the prompt, so its turn
/// defers inline context to the next one.
pub fn is_slash_command_message(role: &str, text: &str) -> bool {
    role == "user" && slash_command(text)
}

/// `withInlineContext`: the provider prompt for a turn that carries inline context ahead of the
/// user's text.
pub fn with_inline_context(context: &str, user_text: &str) -> String {
    if context.is_empty() {
        user_text.to_owned()
    } else {
        format!("{context}\n\nUser message:\n{user_text}")
    }
}

/// `ContextHandoffDeliveryUncertainError`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextHandoffDeliveryUncertainError;

impl std::fmt::Display for ContextHandoffDeliveryUncertainError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            "Historical context delivery is uncertain; replace the native thread before retrying.",
        )
    }
}

impl std::error::Error for ContextHandoffDeliveryUncertainError {}

/// The error channel of `deliverContextHandoffs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeliverContextHandoffsError<E> {
    /// `ContextHandoffBudgetError`.
    Budget,
    Uncertain(ContextHandoffDeliveryUncertainError),
    /// `InjectError | PersistError | BudgetError`: what a callback of the caller failed with.
    Callback(E),
}

impl<E: std::fmt::Display> std::fmt::Display for DeliverContextHandoffsError<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Budget => f.write_str(CONTEXT_HANDOFF_BUDGET_MESSAGE),
            Self::Uncertain(error) => error.fmt(f),
            Self::Callback(error) => error.fmt(f),
        }
    }
}

impl<E: std::error::Error> std::error::Error for DeliverContextHandoffsError<E> {}

/// `input.budget`; `Effect` runs only when there is something to deliver.
pub enum ContextHandoffBudget<'a, E> {
    Tokens(i64),
    Effect(BoxFuture<'a, Result<i64, E>>),
}

/// `input.inject`: `true` when the provider took the history natively.
pub type InjectHistory<'a, E> = Box<
    dyn FnOnce(ProviderAdapterV2HistoricalContext) -> BoxFuture<'a, Result<bool, E>> + Send + 'a,
>;

/// `input.persist`.
pub type PersistContextHandoff<'a, E> =
    Arc<dyn Fn(Value) -> BoxFuture<'a, Result<(), E>> + Send + Sync + 'a>;

/// `'i` is borrowed only until the call returns; the callbacks live on in the delivery.
pub struct DeliverContextHandoffsInput<'i, 'a, E> {
    pub handoffs: &'i [Value],
    pub provider_thread: &'i Value,
    pub budget: ContextHandoffBudget<'a, E>,
    pub defer_inline: bool,
    pub already_delivered_item_ids: &'i HashSet<String>,
    pub inject: Option<InjectHistory<'a, E>>,
    pub persist: PersistContextHandoff<'a, E>,
}

pub struct ContextHandoffDelivery<'a, E> {
    pub context: String,
    /// Await once the provider accepted the prompt that carries `context`.
    pub delivered: BoxFuture<'a, Result<(), E>>,
    /// Await if the turn was refused before the provider consumed the prompt.
    pub unsent: BoxFuture<'a, Result<(), E>>,
    pub inline_handoffs: Vec<Value>,
}

impl<E: Send + 'static> ContextHandoffDelivery<'_, E> {
    fn nothing_inline() -> Self {
        Self {
            context: String::new(),
            delivered: futures::future::ready(Ok(())).boxed(),
            unsent: futures::future::ready(Ok(())).boxed(),
            inline_handoffs: Vec::new(),
        }
    }
}

async fn persist_all<E>(
    persist: PersistContextHandoff<'_, E>,
    handoffs: Vec<Value>,
) -> Result<(), E> {
    for handoff in handoffs {
        persist(handoff).await?;
    }
    Ok(())
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn items<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// `handoff.delivery.status` when that delivery went to `native_thread_id`.
fn delivery_status<'a>(handoff: &'a Value, native_thread_id: &str) -> Option<&'a str> {
    let delivery = handoff.get("delivery")?;
    (delivery.get("nativeThreadId")?.as_str()? == native_thread_id)
        .then(|| text(delivery, "status"))
}

fn coverage_of(handoff: &Value) -> String {
    let strategy = match text(handoff, "strategy") {
        "fork_delta_summary" => "merge_back / fork_delta_summary",
        strategy => strategy,
    };
    let coverage = handoff
        .get("history")
        .and_then(|history| history.get("coverage")?.as_str())
        .map_or_else(
            || {
                let covered = &handoff["coveredRunOrdinals"];
                format!(
                    "From thread {}, runs {}-{}. Recover history with t3_thread_read, view=activity, afterPosition=-1; paginate with afterPosition=nextPosition, and use itemId/textOffset for long items.",
                    text(handoff, "threadId"),
                    covered["from"],
                    covered["to"]
                )
            },
            str::to_owned,
        );
    format!("Context handoff ({strategy}):\n{coverage}")
}

fn short_coverage(pending: &[Value], provider_thread: &Value) -> String {
    let mut strategies: Vec<&str> = Vec::new();
    for strategy in pending.iter().map(|handoff| text(handoff, "strategy")) {
        if !strategies.contains(&strategy) {
            strategies.push(strategy);
        }
    }
    let thread_id = provider_thread
        .get("appThreadId")
        .and_then(Value::as_str)
        .or_else(|| pending.first().map(|handoff| text(handoff, "threadId")))
        .unwrap_or_default();
    format!(
        "Context handoff ({}). {} handoff records; detailed coverage references omitted. Recover an omitted item only when the request needs it, with t3_thread_read({{threadId:\"{thread_id}\",view:\"activity\",itemId:\"<omitted item ID>\",maxCharsPerItem:4000}}); continue long text with textOffset=nextTextOffset until null. Follow fork/handoff source references in activity. Items included below need no read.",
        strategies.join(", "),
        pending.len()
    )
}

fn cost(messages: &[Value], context: &str) -> i64 {
    i64::try_from(history_cost(messages, context)).unwrap_or(i64::MAX)
}

/// The handoffs with their `delivery` to `native_thread_id` set to `status`.
fn with_delivery(
    pending: &[Value],
    native_thread_id: Option<&str>,
    selected: &Value,
    status: &str,
) -> Vec<Value> {
    let Some(native_thread_id) = native_thread_id else {
        return pending.to_vec();
    };
    let omitted: HashSet<&str> = items(selected, "omittedItemIds")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    pending
        .iter()
        .map(|handoff| {
            let history = &handoff["history"];
            let own: Vec<&str> = items(history, "messages")
                .iter()
                .map(|message| text(message, "itemId"))
                .collect();
            let omitted_item_ids: Vec<&str> = items(history, "omittedItemIds")
                .iter()
                .filter_map(Value::as_str)
                .chain(own.iter().copied().filter(|id| omitted.contains(id)))
                .collect();
            let item_ids: Vec<&str> = items(selected, "messages")
                .iter()
                .map(|message| text(message, "itemId"))
                .filter(|id| own.contains(id))
                .collect();
            let mut handoff = handoff.clone();
            if let Some(fields) = handoff.as_object_mut() {
                fields.insert(
                    "delivery".to_owned(),
                    json!({
                        "nativeThreadId": native_thread_id,
                        "status": status,
                        "omittedItemIds": omitted_item_ids,
                        "itemIds": item_ids,
                    }),
                );
            }
            handoff
        })
        .collect()
}

/// `deliverContextHandoffs`. Persist around injection; ambiguous delivery requires a fresh native
/// thread. Await `unsent` if refused before prompt consumption.
pub async fn deliver_context_handoffs<'a, E: Send + 'static>(
    input: DeliverContextHandoffsInput<'_, 'a, E>,
) -> Result<ContextHandoffDelivery<'a, E>, DeliverContextHandoffsError<E>> {
    let native_thread_id = input
        .provider_thread
        .get("nativeThreadRef")
        .and_then(|native| native.get("nativeId")?.as_str());
    let pending: Vec<Value> = input
        .handoffs
        .iter()
        .filter(|handoff| {
            native_thread_id.is_none_or(|native_thread_id| {
                delivery_status(handoff, native_thread_id).is_none_or(|status| status == "pending")
            })
        })
        .cloned()
        .collect();
    if pending.is_empty() || (input.defer_inline && input.inject.is_none()) {
        return Ok(ContextHandoffDelivery::nothing_inline());
    }
    let budget = match input.budget {
        ContextHandoffBudget::Tokens(budget) => budget,
        ContextHandoffBudget::Effect(budget) => budget
            .await
            .map_err(DeliverContextHandoffsError::Callback)?,
    };

    let mut coverage = pending
        .iter()
        .map(coverage_of)
        .collect::<Vec<_>>()
        .join("\n");
    let coverage_cost = cost(&[], &coverage);
    // `historyCost > budget / 2`, which is not an integer division in TypeScript.
    if coverage_cost > 4_000 || coverage_cost.saturating_mul(2) > budget {
        coverage = short_coverage(&pending, input.provider_thread);
    }
    let mut seen: HashSet<&str> = input
        .already_delivered_item_ids
        .iter()
        .map(String::as_str)
        .collect();
    let messages: Vec<&Value> = pending
        .iter()
        .flat_map(|handoff| items(&handoff["history"], "messages"))
        .filter(|message| seen.insert(text(message, "itemId")))
        .collect();
    let old_context = pending
        .iter()
        .filter(|handoff| handoff.get("history").is_none())
        .map(|handoff| text(handoff, "summaryText"))
        .collect::<Vec<_>>()
        .join("\n\n");
    if !old_context.is_empty() {
        let full_coverage = format!("{coverage}\n{old_context}");
        if cost(&[], &full_coverage) + 512 <= budget {
            coverage = full_coverage;
        }
    }
    let selected = select_history(&json!({
        "messages": messages,
        "coverage": coverage,
        "omittedItems": pending
            .iter()
            .filter_map(|handoff| handoff["history"]["omittedItems"].as_i64())
            .sum::<i64>(),
        "omittedItemIds": pending
            .iter()
            .flat_map(|handoff| items(&handoff["history"], "omittedItemIds"))
            .collect::<Vec<_>>(),
        "budget": budget,
    }));
    let selected_messages = items(&selected, "messages");
    let selected_context = text(&selected, "context");
    if cost(selected_messages, selected_context) > budget {
        if input.defer_inline {
            return Ok(ContextHandoffDelivery::nothing_inline());
        }
        return Err(DeliverContextHandoffsError::Budget);
    }

    let persist = |handoffs: Vec<Value>| persist_all(Arc::clone(&input.persist), handoffs);
    let mark = |status: &str| with_delivery(&pending, native_thread_id, &selected, status);
    match (input.inject, native_thread_id) {
        (Some(inject), Some(native_thread_id)) => {
            if pending
                .iter()
                .any(|handoff| delivery_status(handoff, native_thread_id) == Some("pending"))
            {
                return Err(DeliverContextHandoffsError::Uncertain(
                    ContextHandoffDeliveryUncertainError,
                ));
            }
            persist(mark("pending"))
                .await
                .map_err(DeliverContextHandoffsError::Callback)?;
            let injected = inject(ProviderAdapterV2HistoricalContext {
                messages: selected_messages.to_vec(),
                context: selected_context.to_owned(),
            })
            .await
            .map_err(DeliverContextHandoffsError::Callback)?;
            if injected {
                persist(mark("injected"))
                    .await
                    .map_err(DeliverContextHandoffsError::Callback)?;
                return Ok(ContextHandoffDelivery::nothing_inline());
            }
        }
        _ => persist(mark("pending"))
            .await
            .map_err(DeliverContextHandoffsError::Callback)?,
    }
    if input.defer_inline {
        // Compaction cannot carry inline transcripts; retain for the next turn if native injection
        // is unsupported.
        persist(pending)
            .await
            .map_err(DeliverContextHandoffsError::Callback)?;
        return Ok(ContextHandoffDelivery::nothing_inline());
    }
    let delivered = mark("inline");
    Ok(ContextHandoffDelivery {
        context: render_history(selected_messages, selected_context),
        delivered: persist_all(Arc::clone(&input.persist), delivered).boxed(),
        unsent: persist_all(Arc::clone(&input.persist), pending.clone()).boxed(),
        inline_handoffs: pending,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::{Mutex, PoisonError};

    use ortres_provider::server_handoff_budget::history_response_items;
    use pretty_assertions::assert_eq;

    use super::*;

    const THREAD_ID: &str = "thread:handoff";
    const NOW: &str = "2026-09-17T00:00:00.000Z";

    fn provider_thread() -> Value {
        json!({
            "id": "provider-thread:target",
            "driver": "codex",
            "providerInstanceId": "codex",
            "providerSessionId": null,
            "appThreadId": THREAD_ID,
            "ownerNodeId": null,
            "nativeThreadRef": {
                "driver": "codex", "strength": "strong", "nativeId": "native:target",
            },
            "nativeConversationHeadRef": null,
            "status": "idle",
            "firstRunOrdinal": null,
            "lastRunOrdinal": null,
            "handoffIds": [],
            "forkedFrom": null,
            "createdAt": NOW,
            "updatedAt": NOW,
        })
    }

    fn message(id: &str, role: &str, text: &str) -> Value {
        json!({
            "itemId": id,
            "role": role,
            "text": text,
            "threadId": THREAD_ID,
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
                &format!("Partial work: 日本語 🧪 مرحبا\n{}", "x".repeat(600)),
            ),
        ]
    }

    fn handoff() -> Value {
        json!({
            "id": "handoff:one",
            "threadId": THREAD_ID,
            "targetRunId": "run:target",
            "fromProviderThreadIds": [],
            "toProviderThreadId": "provider-thread:target",
            "coveredRunOrdinals": { "from": 1, "to": 2 },
            "strategy": "full_thread_summary",
            "status": "ready",
            "summaryMessageId": null,
            "summaryText": "",
            "history": {
                "messages": messages(),
                "coverage": "Historical context; retrieve thread:handoff with t3_thread_read.",
                "omittedItems": 0,
            },
            "createdByProviderInstanceId": null,
            "createdAt": NOW,
            "updatedAt": NOW,
        })
    }

    /// The durable record of the tests, and every value it was given.
    #[derive(Clone, Default)]
    struct Durable(Arc<Mutex<Vec<Value>>>);

    impl Durable {
        fn persist(&self) -> PersistContextHandoff<'static, String> {
            let durable = self.clone();
            Arc::new(move |handoff| {
                durable.values().push(handoff);
                futures::future::ready(Ok(())).boxed()
            })
        }

        fn values(&self) -> std::sync::MutexGuard<'_, Vec<Value>> {
            self.0.lock().unwrap_or_else(PoisonError::into_inner)
        }

        fn last(&self) -> Value {
            self.values().last().expect("persisted").clone()
        }

        fn statuses(&self) -> Vec<Value> {
            let status = |handoff: &Value| handoff["delivery"]["status"].clone();
            self.values().iter().map(status).collect()
        }
    }

    type Injected = Arc<Mutex<Vec<ProviderAdapterV2HistoricalContext>>>;

    fn inject(
        injected: &Injected,
        result: Result<bool, &str>,
    ) -> Option<InjectHistory<'static, String>> {
        let injected = Arc::clone(injected);
        let result = result.map_err(str::to_owned);
        Some(Box::new(move |history| {
            injected.lock().expect("injected").push(history);
            futures::future::ready(result).boxed()
        }))
    }

    struct Call<'a> {
        handoffs: &'a [Value],
        provider_thread: Value,
        budget: i64,
        defer_inline: bool,
        already_delivered: &'a [&'a str],
        inject: Option<InjectHistory<'static, String>>,
        durable: &'a Durable,
    }

    impl<'a> Call<'a> {
        fn new(
            handoffs: &'a [Value],
            durable: &'a Durable,
            inject: Option<InjectHistory<'static, String>>,
        ) -> Self {
            Self {
                handoffs,
                provider_thread: provider_thread(),
                budget: 16_000,
                defer_inline: false,
                already_delivered: &[],
                inject,
                durable,
            }
        }

        async fn run(self, then: Then) -> Result<Delivered, DeliverContextHandoffsError<String>> {
            let already_delivered = self
                .already_delivered
                .iter()
                .map(|id| (*id).to_owned())
                .collect();
            let delivery = deliver_context_handoffs(DeliverContextHandoffsInput {
                handoffs: self.handoffs,
                provider_thread: &self.provider_thread,
                budget: ContextHandoffBudget::Tokens(self.budget),
                defer_inline: self.defer_inline,
                already_delivered_item_ids: &already_delivered,
                inject: self.inject,
                persist: self.durable.persist(),
            })
            .await?;
            let before = self.durable.statuses();
            match then {
                Then::Nothing => {}
                Then::Delivered => delivery.delivered.await.expect("delivered"),
                Then::Unsent => delivery.unsent.await.expect("unsent"),
            }
            Ok(Delivered {
                context: delivery.context,
                inline_handoffs: delivery.inline_handoffs,
                statuses_before: before,
            })
        }
    }

    enum Then {
        Nothing,
        Delivered,
        Unsent,
    }

    #[derive(Debug)]
    struct Delivered {
        context: String,
        inline_handoffs: Vec<Value>,
        statuses_before: Vec<Value>,
    }

    fn message_text(index: usize) -> String {
        messages()[index]["text"].as_str().expect("text").to_owned()
    }

    async fn records_omitted_recovery_coverage(native: bool) {
        let mut oversized = message("item:oversized", "assistant", &"x".repeat(20_000));
        oversized["kind"] = json!("command_execution");
        let mut prepared = handoff();
        let mut all = messages();
        all.push(oversized);
        prepared["history"]["messages"] = Value::Array(all);
        prepared["history"]["omittedItems"] = json!(1);
        prepared["history"]["omittedItemIds"] = json!(["item:omitted-during-preparation"]);
        let (durable, injected) = (Durable::default(), Injected::default());
        let handoffs = [prepared];
        let result = Call::new(&handoffs, &durable, inject(&injected, Ok(native)))
            .run(Then::Delivered)
            .await
            .unwrap();
        {
            let injected = injected.lock().unwrap();
            assert!(injected[0].context.contains("omitted 2 items"));
            assert!(
                injected[0]
                    .messages
                    .iter()
                    .all(|message| message["itemId"] != "item:oversized")
            );
        }
        let (before, after) = if native {
            ("injected", "injected")
        } else {
            ("pending", "inline")
        };
        assert_eq!(result.statuses_before.last().unwrap(), before);
        assert_eq!(
            durable.last()["delivery"],
            json!({
                "nativeThreadId": "native:target",
                "status": after,
                "itemIds": ["item:one", "item:two"],
                "omittedItemIds": ["item:omitted-during-preparation", "item:oversized"],
            })
        );
    }

    #[tokio::test]
    async fn records_omitted_recovery_coverage_separately_from_injected_text() {
        records_omitted_recovery_coverage(true).await;
    }

    #[tokio::test]
    async fn records_omitted_recovery_coverage_separately_from_inline_text() {
        records_omitted_recovery_coverage(false).await;
    }

    #[tokio::test]
    async fn persists_successful_injection_before_turn_start_and_skips_it_on_retry() {
        let (durable, injected) = (Durable::default(), Injected::default());
        let first = Call::new(&[handoff()], &durable, inject(&injected, Ok(true)))
            .run(Then::Nothing)
            .await
            .unwrap();
        assert_eq!(first.context, "");
        assert_eq!(durable.statuses(), ["pending", "injected"]);
        let sent = {
            let injected = injected.lock().unwrap();
            history_response_items(&injected[0].messages, &injected[0].context).len()
        };
        assert_eq!(sent, 3);
        let retry = [durable.last()];
        let second = Call::new(&retry, &durable, inject(&injected, Ok(true)))
            .run(Then::Nothing)
            .await
            .unwrap();
        assert_eq!(second.context, "");
        assert_eq!(injected.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn uses_the_same_selection_on_native_fallback_marking_only_accepted_input() {
        let (durable, injected) = (Durable::default(), Injected::default());
        let result = Call::new(&[handoff()], &durable, inject(&injected, Ok(false)))
            .run(Then::Delivered)
            .await
            .unwrap();
        assert!(result.context.contains(&message_text(0)));
        assert!(result.context.contains(&message_text(1)));
        assert_eq!(result.statuses_before, ["pending"]);
        assert_eq!(durable.last()["delivery"]["status"], "inline");
    }

    #[tokio::test]
    async fn defers_unsupported_compaction_history_until_a_normal_turn() {
        let (durable, injected) = (Durable::default(), Injected::default());
        let handoffs = [handoff()];
        let mut compact = Call::new(&handoffs, &durable, inject(&injected, Ok(false)));
        compact.defer_inline = true;
        let compact = compact.run(Then::Delivered).await.unwrap();
        assert_eq!(compact.context, "");
        assert_eq!(durable.last().get("delivery"), None);
        let retained = [durable.last()];
        let next = Call::new(&retained, &durable, inject(&injected, Ok(false)))
            .run(Then::Delivered)
            .await
            .unwrap();
        assert!(next.context.contains(&message_text(0)));
        assert_eq!(durable.last()["delivery"]["status"], "inline");
    }

    #[tokio::test]
    async fn bounds_accumulated_recovery_markers_while_keeping_omitted_history_discoverable() {
        let many: Vec<Value> = (0..100)
            .map(|index| {
                let mut handoff = handoff();
                handoff["id"] = json!(format!("handoff:retry:{index}"));
                handoff
            })
            .collect();
        let (durable, injected) = (Durable::default(), Injected::default());
        let mut call = Call::new(&many, &durable, inject(&injected, Ok(true)));
        call.budget = 2_500;
        assert_eq!(call.run(Then::Nothing).await.unwrap().context, "");
        let captured = injected.lock().unwrap().remove(0);
        for expected in [
            "detailed coverage references omitted",
            "t3_thread_read",
            THREAD_ID,
        ] {
            assert!(captured.context.contains(expected), "{expected}");
        }
        assert!(history_cost(&captured.messages, &captured.context) <= 2_500);
        assert!(!captured.messages.is_empty());
    }

    #[tokio::test]
    async fn does_not_redeliver_after_ambiguous_injection_failure() {
        let (durable, injected) = (Durable::default(), Injected::default());
        let first = Call::new(
            &[handoff()],
            &durable,
            inject(&injected, Err("connection lost")),
        )
        .run(Then::Nothing)
        .await;
        assert_eq!(
            first.unwrap_err(),
            DeliverContextHandoffsError::Callback("connection lost".to_owned())
        );
        assert_eq!(durable.last()["delivery"]["status"], "pending");
        let handoffs = [durable.last()];
        let retry = Call::new(
            &handoffs,
            &durable,
            inject(&injected, Err("connection lost")),
        )
        .run(Then::Nothing)
        .await
        .unwrap_err();
        assert_eq!(
            retry.to_string(),
            "Historical context delivery is uncertain; replace the native thread before retrying."
        );
        assert_eq!(injected.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn budgets_multiple_handoffs_together_and_skips_previously_delivered_items() {
        let mut extra = handoff();
        extra["id"] = json!("handoff:two");
        let mut all = messages();
        all.push(message("item:three", "assistant", "Latest result"));
        extra["history"]["messages"] = Value::Array(all);
        let handoffs = [handoff(), extra];
        let (durable, injected) = (Durable::default(), Injected::default());
        let mut call = Call::new(&handoffs, &durable, inject(&injected, Ok(true)));
        call.budget = 2_500;
        call.already_delivered = &["item:one"];
        call.run(Then::Nothing).await.unwrap();
        let captured = injected.lock().unwrap().remove(0);
        let serialized = serde_json::to_string(&history_response_items(
            &captured.messages,
            &captured.context,
        ))
        .unwrap();
        assert!(serialized.len() <= 2_500);
        assert!(!serialized.contains("Preserve every line"));
        assert_eq!(serialized.matches("Partial work").count(), 1);
        assert!(serialized.contains("Latest result"));
    }

    #[tokio::test]
    async fn fails_before_delivery_when_even_the_coverage_marker_cannot_fit() {
        let (durable, injected) = (Durable::default(), Injected::default());
        let handoffs = [handoff()];
        let mut call = Call::new(&handoffs, &durable, inject(&injected, Ok(true)));
        call.budget = 0;
        let error = call.run(Then::Nothing).await.unwrap_err();
        assert_eq!(error, DeliverContextHandoffsError::Budget);
        assert_eq!(error.to_string(), CONTEXT_HANDOFF_BUDGET_MESSAGE);
        assert!(injected.lock().unwrap().is_empty());
        assert!(durable.values().is_empty());

        let mut deferred = Call::new(&handoffs, &durable, inject(&injected, Ok(true)));
        deferred.budget = 0;
        deferred.defer_inline = true;
        assert_eq!(deferred.run(Then::Nothing).await.unwrap().context, "");
        assert!(durable.values().is_empty());
    }

    #[tokio::test]
    async fn an_unsent_prompt_puts_the_handoffs_back_as_they_were() {
        let durable = Durable::default();
        let result = Call::new(&[handoff()], &durable, None)
            .run(Then::Unsent)
            .await
            .unwrap();
        assert_eq!(result.statuses_before, ["pending"]);
        assert_eq!(result.inline_handoffs, [handoff()]);
        assert_eq!(durable.last(), handoff());
    }

    #[tokio::test]
    async fn without_a_native_thread_nothing_is_recorded_or_injected() {
        let (durable, injected) = (Durable::default(), Injected::default());
        let handoffs = [handoff()];
        let mut call = Call::new(&handoffs, &durable, inject(&injected, Ok(true)));
        call.provider_thread["nativeThreadRef"] = Value::Null;
        let result = call.run(Then::Delivered).await.unwrap();
        assert!(result.context.contains(&message_text(0)));
        assert!(injected.lock().unwrap().is_empty());
        assert_eq!(*durable.values(), [handoff(), handoff()]);
    }

    #[tokio::test]
    async fn handoffs_without_history_carry_their_summary_and_a_recovery_reference() {
        let durable = Durable::default();
        let mut old = handoff();
        old.as_object_mut().unwrap().shift_remove("history");
        old["strategy"] = json!("fork_delta_summary");
        old["summaryText"] = json!("What happened before.");
        let handoffs = [old];
        let result = Call::new(&handoffs, &durable, None)
            .run(Then::Nothing)
            .await
            .unwrap();
        assert!(result.context.starts_with(
            "Context handoff (merge_back / fork_delta_summary):\nFrom thread thread:handoff, runs 1-2. Recover history with t3_thread_read, view=activity, afterPosition=-1; paginate with afterPosition=nextPosition, and use itemId/textOffset for long items.\nWhat happened before.\nSelected 0 intact items; omitted 0 items."
        ));

        // A summary that leaves no room is dropped; the reference stays.
        let mut long = handoffs;
        long[0]["summaryText"] = json!("s".repeat(2_000));
        let mut tight = Call::new(&long, &durable, None);
        tight.budget = 2_000;
        let tight = tight.run(Then::Nothing).await.unwrap();
        assert!(
            tight
                .context
                .contains("Recover history with t3_thread_read")
        );
        assert!(!tight.context.contains("sss"));
    }

    #[tokio::test]
    async fn the_budget_effect_runs_only_when_something_is_pending() {
        let durable = Durable::default();
        let provider_thread = provider_thread();
        let already_delivered = HashSet::new();
        let handoffs = [handoff()];
        let input = |handoffs| DeliverContextHandoffsInput {
            handoffs,
            provider_thread: &provider_thread,
            budget: ContextHandoffBudget::Effect(
                futures::future::ready(Err("no budget".to_owned())).boxed(),
            ),
            defer_inline: false,
            already_delivered_item_ids: &already_delivered,
            inject: None,
            persist: durable.persist(),
        };
        let none = deliver_context_handoffs(input(&[])).await.ok().unwrap();
        assert_eq!(none.context, "");
        let error = deliver_context_handoffs(input(&handoffs)).await.err();
        assert_eq!(
            error,
            Some(DeliverContextHandoffsError::Callback(
                "no budget".to_owned()
            ))
        );
    }

    #[test]
    fn only_a_first_word_without_a_second_slash_is_a_command() {
        for text in [
            "/compact",
            "/compact now",
            " \n/compact",
            "\u{feff}/compact",
            "/é\u{a0}x",
        ] {
            assert!(is_slash_command_message("user", text), "{text:?}");
        }
        for text in ["", "/", "/ compact", "//x", "/usr/bin", "run /compact"] {
            assert!(!is_slash_command_message("user", text), "{text:?}");
        }
        assert!(!is_slash_command_message("assistant", "/compact"));
    }

    #[test]
    fn inline_context_goes_ahead_of_the_users_text() {
        assert_eq!(with_inline_context("", "continue"), "continue");
        assert_eq!(
            with_inline_context("history", "continue"),
            "history\n\nUser message:\ncontinue"
        );
    }
}

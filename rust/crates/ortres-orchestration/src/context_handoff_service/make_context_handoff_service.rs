//! Port of `apps/server/src/orchestration-v2/ContextHandoffService.ts` lines 357–629: the service
//! that prepares each kind of context handoff.
#![allow(clippy::result_large_err)]

use std::collections::HashMap;
use std::sync::Arc;

use ortres_provider::provider_core::server_id_allocator::{IdAllocatorV2, allocate};
use ortres_provider::server_handoff_budget::{
    handoff_coverage, handoff_token_cap_config, historical_message, render_history, select_history,
};
use serde_json::{Value, json};

use super::{
    BoxFuture, ContextHandoffPrepareError, ContextHandoffServiceV2, CoveredRunOrdinals,
    PrepareForkDeltaInput, PrepareLegacyImportInput, PrepareProviderHandoffInput,
    PrepareSideChatContextInput, PreparedHandoff, SideChatDigestEntry, make_fork_delta_summary,
    make_legacy_import_summary, make_side_chat_context,
};

/// `IdAllocator.IdAllocatorV2`, the member the service uses.
pub trait ContextHandoffIds: Send + Sync {
    fn context_handoff<'a>(
        &'a self,
        thread_id: &'a str,
        from_provider_instance_id: &'a str,
        to_provider_instance_id: &'a str,
    ) -> BoxFuture<'a, Result<String, String>>;
}

impl ContextHandoffIds for IdAllocatorV2 {
    fn context_handoff<'a>(
        &'a self,
        thread_id: &'a str,
        from_provider_instance_id: &'a str,
        to_provider_instance_id: &'a str,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(std::future::ready(Ok(allocate::context_handoff(
            thread_id,
            from_provider_instance_id,
            to_provider_instance_id,
        ))))
    }
}

struct ContextHandoffService {
    id_allocator: Arc<dyn ContextHandoffIds>,
    token_cap: i64,
}

/// `makeContextHandoffService`. `token_cap` is the raw `ORTRES_CONTEXT_HANDOFF_TOKEN_CAP`.
pub fn make_context_handoff_service(
    id_allocator: Arc<dyn ContextHandoffIds>,
    token_cap: Option<&str>,
) -> Arc<dyn ContextHandoffServiceV2> {
    Arc::new(ContextHandoffService {
        id_allocator,
        token_cap: handoff_token_cap_config(token_cap),
    })
}

/// `layer`.
pub fn layer(id_allocator: Arc<dyn ContextHandoffIds>) -> Arc<dyn ContextHandoffServiceV2> {
    let token_cap = std::env::var("ORTRES_CONTEXT_HANDOFF_TOKEN_CAP").ok();
    make_context_handoff_service(id_allocator, token_cap.as_deref())
}

/// The fields every handoff shares.
struct Target<'a> {
    thread_id: &'a str,
    target_run_id: &'a str,
    from_provider_thread_ids: &'a [String],
    to_provider_thread_id: &'a str,
}

fn coverage_of(thread_id: &str, covered: CoveredRunOrdinals, items: &[Value]) -> String {
    handoff_coverage(&json!({
        "threadId": thread_id,
        "coveredRunOrdinals": { "from": covered.from, "to": covered.to },
        "items": items,
    }))
}

impl ContextHandoffService {
    async fn handoff_id(
        &self,
        target: &Target<'_>,
        from_provider_instance_id: &str,
        to_provider_instance_id: &str,
    ) -> Result<String, ContextHandoffPrepareError> {
        self.id_allocator
            .context_handoff(
                target.thread_id,
                from_provider_instance_id,
                to_provider_instance_id,
            )
            .await
            .map_err(|cause| ContextHandoffPrepareError {
                thread_id: target.thread_id.to_owned(),
                target_run_id: target.target_run_id.to_owned(),
                from_provider_thread_ids: target.from_provider_thread_ids.to_vec(),
                to_provider_thread_id: target.to_provider_thread_id.to_owned(),
                cause: Some(cause),
            })
    }

    /// `selectHistory` of the messages within the cap: the handoff's `history` and the text that
    /// introduces it.
    fn selected(&self, messages: Vec<Value>, coverage: String) -> (Value, String) {
        let mut selected = select_history(&json!({
            "messages": messages,
            "coverage": coverage,
            "budget": self.token_cap,
        }));
        let context = selected["context"].as_str().unwrap_or_default().to_owned();
        let history = json!({
            "messages": selected["messages"].take(),
            "coverage": coverage,
            "omittedItems": selected["omittedItems"].take(),
            "omittedItemIds": selected["omittedItemIds"].take(),
        });
        (history, context)
    }
}

/// An `OrchestrationV2ContextHandoff` that is ready to deliver.
#[allow(clippy::too_many_arguments)]
fn ready_handoff(
    id: String,
    target: &Target<'_>,
    transfer_id: Option<&str>,
    covered: CoveredRunOrdinals,
    strategy: &str,
    summary_text: String,
    history: Option<Value>,
    created_at: &str,
) -> Value {
    let mut handoff = json!({
        "id": id,
        "transferId": transfer_id,
        "threadId": target.thread_id,
        "targetRunId": target.target_run_id,
        "fromProviderThreadIds": target.from_provider_thread_ids,
        "toProviderThreadId": target.to_provider_thread_id,
        "coveredRunOrdinals": { "from": covered.from, "to": covered.to },
        "strategy": strategy,
        "status": "ready",
        "summaryMessageId": null,
        "summaryText": summary_text,
        "createdByProviderInstanceId": null,
        "createdAt": created_at,
        "updatedAt": created_at,
    });
    if let Some(history) = history {
        handoff["history"] = history;
    }
    handoff
}

impl ContextHandoffServiceV2 for ContextHandoffService {
    fn prepare_legacy_import(&self, input: PrepareLegacyImportInput) -> PreparedHandoff<'_> {
        Box::pin(async move {
            let target = Target {
                thread_id: &input.thread_id,
                target_run_id: &input.target_run_id,
                from_provider_thread_ids: &[],
                to_provider_thread_id: &input.to_provider_thread_id,
            };
            let id = self
                .handoff_id(&target, "legacy", &input.to_provider_instance_id)
                .await?;
            let covered = CoveredRunOrdinals { from: 1, to: 1 };
            let coverage = coverage_of(&input.thread_id, covered, &input.items);
            let messages = input.items.iter().filter_map(historical_message).collect();
            let (history, _) = self.selected(messages, coverage);
            Ok(ready_handoff(
                id,
                &target,
                None,
                covered,
                "manual_context",
                make_legacy_import_summary(&input.items),
                Some(history),
                &input.created_at,
            ))
        })
    }

    fn prepare_fork_delta(&self, input: PrepareForkDeltaInput) -> PreparedHandoff<'_> {
        Box::pin(async move {
            let target = Target {
                thread_id: &input.target_thread_id,
                target_run_id: &input.target_run_id,
                from_provider_thread_ids: &input.from_provider_thread_ids,
                to_provider_thread_id: &input.to_provider_thread_id,
            };
            let id = self
                .handoff_id(
                    &target,
                    &input.from_provider_instance_id,
                    &input.to_provider_instance_id,
                )
                .await?;
            let covered = input.covered_run_ordinals;
            let coverage = coverage_of(&input.source_thread_id, covered, &input.delta_items);
            let messages = input
                .delta_items
                .iter()
                .filter_map(historical_message)
                .collect();
            let (history, _) = self.selected(messages, coverage);
            let summary = make_fork_delta_summary(
                &input.source_thread_id,
                &input.target_thread_id,
                covered,
                &input.delta_items,
            );
            Ok(ready_handoff(
                id,
                &target,
                input.transfer_id.as_deref(),
                covered,
                "fork_delta_summary",
                summary,
                Some(history),
                &input.created_at,
            ))
        })
    }

    fn prepare_provider_handoff(&self, input: PrepareProviderHandoffInput) -> PreparedHandoff<'_> {
        Box::pin(async move {
            let target = Target {
                thread_id: &input.thread_id,
                target_run_id: &input.target_run_id,
                from_provider_thread_ids: &input.from_provider_thread_ids,
                to_provider_thread_id: &input.to_provider_thread_id,
            };
            let id = self
                .handoff_id(
                    &target,
                    &input.from_provider_instance_id,
                    &input.to_provider_instance_id,
                )
                .await?;
            let run_statuses: HashMap<&str, &Value> = input
                .runs
                .iter()
                .flatten()
                .filter_map(|run| Some((run["id"].as_str()?, &run["status"])))
                .collect();
            let covered = input.covered_run_ordinals;
            let source = input.source_thread_id.as_ref().unwrap_or(&input.thread_id);
            let coverage = coverage_of(source, covered, &input.items);
            let messages = input
                .items
                .iter()
                .filter_map(|item| {
                    let mut message = historical_message(item)?;
                    if let Some(status) = item["runId"]
                        .as_str()
                        .and_then(|run_id| run_statuses.get(run_id))
                    {
                        message["runStatus"] = (*status).clone();
                    }
                    Some(message)
                })
                .collect();
            let (history, context) = self.selected(messages, coverage);
            let kept = history["messages"].as_array().cloned().unwrap_or_default();
            Ok(ready_handoff(
                id,
                &target,
                input.transfer_id.as_deref(),
                covered,
                input.strategy.as_str(),
                render_history(&kept, &context),
                Some(history),
                &input.created_at,
            ))
        })
    }

    fn prepare_side_chat_context(&self, input: PrepareSideChatContextInput) -> PreparedHandoff<'_> {
        Box::pin(async move {
            let target = Target {
                thread_id: &input.thread_id,
                target_run_id: &input.target_run_id,
                from_provider_thread_ids: &[],
                to_provider_thread_id: &input.to_provider_thread_id,
            };
            let id = self
                .handoff_id(
                    &target,
                    &input.from_provider_instance_id,
                    &input.to_provider_instance_id,
                )
                .await?;
            let digest: Vec<_> = input
                .parent_items
                .iter()
                .map(SideChatDigestEntry::Item)
                .collect();
            Ok(ready_handoff(
                id,
                &target,
                Some(&input.transfer_id),
                input.covered_run_ordinals,
                "manual_context",
                make_side_chat_context(&input.parent_thread_id, &digest),
                None,
                &input.created_at,
            ))
        })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::super::ProviderHandoffStrategy;
    use super::*;

    /// Ids built from what was asked for; `None` fails the allocation.
    struct Ids(Option<&'static str>);

    impl ContextHandoffIds for Ids {
        fn context_handoff<'a>(
            &'a self,
            thread_id: &'a str,
            from_provider_instance_id: &'a str,
            to_provider_instance_id: &'a str,
        ) -> BoxFuture<'a, Result<String, String>> {
            let result = self
                .0
                .map(|prefix| {
                    format!(
                        "{prefix}:{thread_id}:{from_provider_instance_id}:{to_provider_instance_id}"
                    )
                })
                .ok_or_else(|| "no ids".to_owned());
            Box::pin(std::future::ready(result))
        }
    }

    fn service() -> Arc<dyn ContextHandoffServiceV2> {
        make_context_handoff_service(Arc::new(Ids(Some("context-handoff"))), None)
    }

    fn imported_item(role: &str, id: &str, text: &str, ordinal: i64) -> Value {
        json!({
            "id": format!("turn-item:{id}"),
            "threadId": "thread:legacy-context",
            "runId": null,
            "nodeId": null,
            "ordinal": ordinal,
            "status": "completed",
            "messageId": format!("message:{id}"),
            "type": format!("{role}_message"),
            "text": text,
        })
    }

    async fn import(items: Vec<Value>) -> Value {
        service()
            .prepare_legacy_import(PrepareLegacyImportInput {
                thread_id: "thread:legacy-context".to_owned(),
                target_run_id: "run:first-v2".to_owned(),
                to_provider_thread_id: "provider-thread:first-v2".to_owned(),
                to_provider_instance_id: "codex".to_owned(),
                items,
                created_at: "2026-01-02T00:00:00.000Z".to_owned(),
            })
            .await
            .expect("handoff")
    }

    fn summary(handoff: &Value) -> &str {
        handoff["summaryText"].as_str().expect("summary")
    }

    fn utf16_length(text: &str) -> usize {
        text.encode_utf16().count()
    }

    #[tokio::test]
    async fn the_servers_id_allocator_names_the_thread_and_both_instances() {
        let ids = IdAllocatorV2::default();
        let id = ids
            .context_handoff("thread:1", "codex", "claude")
            .await
            .expect("id");
        assert!(id.starts_with("context-handoff:thread:"));
        assert!(id.contains(":from-provider-instance:codex:to-provider-instance:claude:"));
    }

    // ContextHandoffService.test.ts:75
    #[tokio::test]
    async fn prepares_imported_history_for_the_first_native_v2_turn() {
        let handoff = import(vec![
            imported_item("user", "one", "What did we decide?", 1),
            imported_item(
                "assistant",
                "two",
                "We decided to keep the migration lightweight.",
                2,
            ),
        ])
        .await;
        assert_eq!(handoff["strategy"], "manual_context");
        assert_eq!(handoff["fromProviderThreadIds"], json!([]));
        assert!(summary(&handoff).contains("What did we decide?"));
        assert!(summary(&handoff).contains("keep the migration lightweight"));
    }

    // ContextHandoffService.test.ts:102
    #[tokio::test]
    async fn preserves_role_attribution_when_truncating_imported_history() {
        let long = format!("{} retained final words", "x".repeat(35_000));
        let handoff = import(vec![imported_item("user", "long", &long, 1)]).await;
        assert!(utf16_length(summary(&handoff)) <= 32_000);
        assert!(summary(&handoff).contains("User:\n... retained final words"));
        assert!(!summary(&handoff).contains("x retained final words"));
    }

    // ContextHandoffService.test.ts:127
    #[tokio::test]
    async fn retains_the_newest_oversized_import_even_when_it_has_no_whitespace() {
        let long = format!("{}LATEST_SINGLE_TOKEN", "🧪".repeat(20_000));
        let handoff = import(vec![
            imported_item("assistant", "older", "older message", 1),
            imported_item("user", "long-single-token", &long, 2),
        ])
        .await;
        let omitted = handoff["history"]["omittedItemIds"]
            .as_array()
            .expect("omitted");
        // The shortened newest message takes all the room there is.
        assert_eq!(omitted, &[json!("turn-item:older")]);
        let kept = handoff["history"]["messages"].as_array().expect("messages");
        let retained = kept
            .iter()
            .find(|message| message["itemId"] == json!("turn-item:long-single-token"))
            .expect("retained newest import");
        let retained_text = retained["text"].as_str().expect("text");
        assert!(retained_text.contains("truncated:"));
        assert!(retained_text.ends_with("LATEST_SINGLE_TOKEN"));
        assert!(utf16_length(summary(&handoff)) <= 32_000);
        assert!(summary(&handoff).contains("User:\n... "));
        assert!(summary(&handoff).contains("LATEST_SINGLE_TOKEN"));
        assert!(!summary(&handoff).contains('\u{fffd}'));
    }

    // ContextHandoffService.test.ts:164. The block's text helpers are covered in part 1.
    #[tokio::test]
    async fn caps_the_side_chat_context_block() {
        const PARENT: &str = "thread:side-chat-parent";
        let parent_items = (0..60)
            .map(|index| {
                let role = if index % 2 == 0 { "user" } else { "assistant" };
                let text = format!("item-{index} {}😀{}", "x".repeat(228), "x".repeat(70));
                imported_item(role, &format!("parent-{index}"), &text, index)
            })
            .collect();
        let handoff = service()
            .prepare_side_chat_context(PrepareSideChatContextInput {
                thread_id: "thread:side-chat".to_owned(),
                parent_thread_id: PARENT.to_owned(),
                target_run_id: "run:side-chat".to_owned(),
                transfer_id: "transfer:side-chat".to_owned(),
                to_provider_thread_id: "provider-thread:side-chat".to_owned(),
                from_provider_instance_id: "codex".to_owned(),
                to_provider_instance_id: "codex".to_owned(),
                covered_run_ordinals: CoveredRunOrdinals { from: 1, to: 1 },
                parent_items,
                created_at: "1970-01-01T00:00:00.000Z".to_owned(),
            })
            .await
            .expect("handoff");
        let context = summary(&handoff);
        assert!(context.contains("- Earlier items truncated."));
        assert!(!context.contains("item-0 "));
        assert!(context.contains("- Assistant: item-59 "));
        assert!(utf16_length(context) <= 8_000);
        assert!(context.ends_with(&format!(
            "Use t3_thread_read on thread {PARENT} to see the main thread's live state."
        )));
        assert!(handoff.get("history").is_none());
    }

    #[tokio::test]
    async fn a_provider_handoff_marks_each_message_with_its_runs_status() {
        let mut item = imported_item("user", "one", "stopped halfway", 1);
        item["runId"] = json!("run:1");
        let input = PrepareProviderHandoffInput {
            thread_id: "thread:fork".to_owned(),
            source_thread_id: Some("thread:source".to_owned()),
            target_run_id: "run:2".to_owned(),
            transfer_id: None,
            from_provider_thread_ids: vec!["provider-thread:1".to_owned()],
            to_provider_thread_id: "provider-thread:2".to_owned(),
            from_provider_instance_id: "codex".to_owned(),
            to_provider_instance_id: "claude".to_owned(),
            covered_run_ordinals: CoveredRunOrdinals { from: 1, to: 1 },
            runs: Some(vec![json!({ "id": "run:1", "status": "interrupted" })]),
            strategy: ProviderHandoffStrategy::FullThreadSummary,
            items: vec![item],
            created_at: "2026-01-02T00:00:00.000Z".to_owned(),
        };
        let handoff = service()
            .prepare_provider_handoff(input.clone())
            .await
            .expect("handoff");
        assert_eq!(handoff["id"], "context-handoff:thread:fork:codex:claude");
        assert_eq!(handoff["strategy"], "full_thread_summary");
        assert_eq!(
            handoff["history"]["messages"][0]["runStatus"],
            "interrupted"
        );
        assert!(summary(&handoff).contains("Thread: thread:source."));
        assert!(summary(&handoff).contains("stopped halfway"));

        let failing = make_context_handoff_service(Arc::new(Ids(None)), None);
        let error = failing
            .prepare_provider_handoff(input)
            .await
            .expect_err("no id");
        assert_eq!(error.from_provider_thread_ids, ["provider-thread:1"]);
        assert_eq!(error.cause.as_deref(), Some("no ids"));
    }

    #[tokio::test]
    async fn a_fork_delta_keeps_its_transfer_and_summarizes_the_delta() {
        let handoff = service()
            .prepare_fork_delta(PrepareForkDeltaInput {
                source_thread_id: "fork".to_owned(),
                target_thread_id: "main".to_owned(),
                target_run_id: "run:main".to_owned(),
                transfer_id: Some("transfer:1".to_owned()),
                from_provider_thread_ids: vec![],
                to_provider_thread_id: "provider-thread:main".to_owned(),
                from_provider_instance_id: "codex".to_owned(),
                to_provider_instance_id: "codex".to_owned(),
                covered_run_ordinals: CoveredRunOrdinals { from: 2, to: 5 },
                delta_items: vec![imported_item("user", "one", "hi", 1)],
                created_at: "2026-01-02T00:00:00.000Z".to_owned(),
            })
            .await
            .expect("handoff");
        assert_eq!(handoff["strategy"], "fork_delta_summary");
        assert_eq!(handoff["threadId"], "main");
        assert_eq!(handoff["transferId"], "transfer:1");
        assert!(summary(&handoff).ends_with("Fork delta:\n- User: hi"));
    }
}

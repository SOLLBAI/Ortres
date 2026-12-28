//! `orchestration-v2/IdleCompaction.ts`.

use ortres_shared::agent_awareness::is_listed_thread_lineage;
use ortres_shared::claude_compaction::COMPACTION_SUGGESTION_MIN_TOKENS;
use ortres_shared::date_parse::date_parse;
use ortres_shared::js_text::js_trim;
use ortres_store::thread_records::records::ThreadRecords;
use serde_json::Value;

use crate::orchestrator::helpers::{find, text};
use crate::orchestrator::stop::has_pending_background_work;

/// Start this long before the cache expires: enough for the session to resume and send the
/// compaction while the cache is still warm.
const LEAD_MS: i64 = 2 * 60_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct IdleCompactionWindow {
    pub(super) run_id: String,
    pub(super) start_ms: i64,
    pub(super) end_ms: i64,
}

/// The run with the highest ordinal. A removed or steered queued message leaves a cancelled run
/// that never started, which does not count.
pub(super) fn latest_run(runs: &[Value]) -> Option<&Value> {
    runs.iter()
        .filter(|run| run["status"] != "cancelled" || !run["startedAt"].is_null())
        .reduce(|latest, run| {
            if run["ordinal"].as_i64() > latest["ordinal"].as_i64() {
                run
            } else {
                latest
            }
        })
}

fn is_pending(row: &Value) -> bool {
    row["status"] == "pending"
}

/// `idleCompactionWindow`: when an idle Claude thread should compact, or `None` when it should not.
/// The window ends when the prompt cache of Claude's last request expires (1h on subscriptions, 5m
/// on API keys); compacting after that pays a full uncached read.
pub(super) fn idle_compaction_window(
    records: &ThreadRecords,
    now_ms: i64,
) -> Option<IdleCompactionWindow> {
    let thread = &records.thread;
    let snoozed = text(thread, "snoozedUntil")
        .and_then(date_parse)
        .is_some_and(|until| until > now_ms);
    if !thread["deletedAt"].is_null()
        || !thread["archivedAt"].is_null()
        || !thread["settledAt"].is_null()
        || thread["settledOverride"] == "settled"
        || snoozed
        || !is_listed_thread_lineage(thread.get("lineage"))
    {
        return None;
    }
    let latest_run = latest_run(&records.runs)?;
    if latest_run["status"] != "completed" || latest_run["completedAt"].is_null() {
        return None;
    }
    let message = find(&records.messages, text(latest_run, "userMessageId"))?;
    // Never compact a compaction, so one idle spell compacts at most once.
    if js_trim(text(message, "text")?).to_lowercase() == "/compact" {
        return None;
    }
    // A pending merge-back belongs to the user's next message.
    let has_merge_back = records.context_transfers.iter().any(|transfer| {
        transfer["type"] == "merge_back"
            && transfer["targetThreadId"] == thread["id"]
            && is_pending(transfer)
    });
    if records.runtime_requests.iter().any(is_pending)
        || has_merge_back
        || awaits_background_work(records, latest_run)
    {
        return None;
    }
    let active_id = text(thread, "activeProviderThreadId");
    let provider_thread = find(&records.provider_threads, active_id)?;
    // The thread's current selection receives the /compact, so it must still be this Claude
    // session.
    if provider_thread["driver"] != "claudeAgent"
        || provider_thread["id"] != latest_run["providerThreadId"]
        || provider_thread["providerInstanceId"] != thread["providerInstanceId"]
        || latest_run["providerInstanceId"] != thread["providerInstanceId"]
    {
        return None;
    }
    let updated_at = |usage: &Value| text(usage, "updatedAt").and_then(date_parse);
    let usage = records
        .provider_turns
        .iter()
        .filter(|turn| turn["providerThreadId"] == provider_thread["id"])
        .filter_map(|turn| turn.get("tokenUsage"))
        .reduce(|latest, usage| {
            if updated_at(usage) > updated_at(latest) {
                usage
            } else {
                latest
            }
        })?;
    if usage["usedTokens"].as_u64().unwrap_or(0) < COMPACTION_SUGGESTION_MIN_TOKENS {
        return None;
    }
    // A request served fully from cache creates no cache entry and reports no TTL, but it still
    // refreshes the cache. Treat it as unknown and skip.
    let end_ms = date_parse(text(usage, "promptCacheExpiresAt")?)?;
    if now_ms >= end_ms {
        return None;
    }
    Some(IdleCompactionWindow {
        run_id: text(latest_run, "id")?.to_owned(),
        start_ms: end_ms - LEAD_MS,
        end_ms,
    })
}

/// Background work reports into the next turn; compaction would swallow it. A delegated child's
/// result arrives later as its own message, so it does not count.
fn awaits_background_work(records: &ThreadRecords, latest_run: &Value) -> bool {
    let is_delegated = |item: &Value| item["type"] == "subagent" && item["origin"] == "app_owned";
    let items = records.turn_items.iter();
    let without_delegated = ThreadRecords {
        thread: records.thread.clone(),
        runs: records.runs.clone(),
        provider_threads: records.provider_threads.clone(),
        turn_items: items.filter(|item| !is_delegated(item)).cloned().collect(),
        ..ThreadRecords::default()
    };
    has_pending_background_work(&without_delegated, Some(latest_run))
}

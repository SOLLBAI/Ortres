//! `orchestration-v2/IdleCompaction.ts`.

use ortres_shared::agent_awareness::is_listed_thread_lineage;
use ortres_shared::claude_compaction::COMPACTION_SUGGESTION_MIN_TOKENS;
use ortres_shared::date_parse::date_parse;
use ortres_shared::js_text::js_trim;
use ortres_store::thread_records::records::ThreadRecords;
use serde_json::{Value, json};

use crate::orchestrator::helpers::{find, pending_background_turn_items, text};

/// Start this long before the cache expires: enough for the session to resume and send the
/// compaction while the cache is still warm.
const LEAD_MS: i64 = 2 * 60_000;
const CLAUDE_SESSION_CRON_TASK_PREFIX: &str = "claude-session-cron:";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct IdleCompactionWindow {
    pub(super) run_id: String,
    pub(super) start_ms: i64,
    pub(super) end_ms: i64,
    pub(super) has_native_background_work: bool,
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
    // Delegated children report later as their own message, so they never count as native work.
    let pending_background_work = pending_native_background_work(records);
    if records.runtime_requests.iter().any(is_pending)
        || has_merge_back
        || pending_background_work.iter().any(blocks_idle_compaction)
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
        has_native_background_work: !pending_background_work.is_empty(),
    })
}

/// ScheduleWakeup and session crons live only in the Claude process without blocking process
/// replacement. An owed subagent wake is a background_task too; owed command and monitor wakes
/// keep their kind, so the service asks the live session before compacting.
fn blocks_idle_compaction(task: &Value) -> bool {
    let kind = text(task, "kind").unwrap_or("background_task");
    kind == "background_task"
        || (kind == "command"
            && text(task, "taskId")
                .is_some_and(|id| id.starts_with(CLAUDE_SESSION_CRON_TASK_PREFIX)))
}

/// Native background work a Claude session is running. A delegated child's result arrives later as
/// its own message, so it does not count.
fn pending_native_background_work(records: &ThreadRecords) -> Vec<Value> {
    let active_id = text(&records.thread, "activeProviderThreadId");
    let mut tasks = Vec::new();
    for thread in &records.provider_threads {
        if active_id.is_some_and(|id| text(thread, "id") != Some(id)) {
            continue;
        }
        if let Some(pending) = thread["pendingBackgroundTasks"].as_array() {
            tasks.extend(pending.iter().cloned());
        }
    }
    for item in pending_background_turn_items(&records.turn_items, &records.runs) {
        if item["type"] == "subagent" && item["origin"] == "app_owned" {
            continue;
        }
        let kind = match item["type"].as_str() {
            Some("command_execution") => {
                if item["input"]["monitor"].as_bool() == Some(true) {
                    "monitor"
                } else {
                    "command"
                }
            }
            Some("subagent") => "subagent",
            _ => "background_task",
        };
        tasks.push(json!({ "kind": kind }));
    }
    tasks
}

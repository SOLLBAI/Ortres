//! Which provider conversation a run continues, and what it takes over from others.

use std::collections::HashSet;

use ortres_store::thread_records::records::ThreadRecords;
use serde_json::{Value, json};

use super::values::{find, millis, number, spread, text};
use crate::context_boundary::{context_boundary_ordinal, is_scheduled_fresh_run};

/// `contextSourcePointForRun`.
pub fn context_source_point_for_run(projection: &ThreadRecords, run: &Value) -> Value {
    let provider_thread = super::provider_thread_for_run(&projection.provider_threads, run);
    let provider_turn = super::provider_turn_for_run(projection, run);
    let mut point = json!({ "threadId": projection.thread["id"], "runId": run["id"] });
    let mut set = |key: &str, value: Option<&Value>| {
        if let Some(value) = value.filter(|value| !value.is_null()) {
            point[key] = value.clone();
        }
    };
    set("checkpointId", run.get("checkpointId"));
    set(
        "providerThreadRef",
        provider_thread.and_then(|thread| thread.get("nativeThreadRef")),
    );
    set(
        "providerTurnRef",
        provider_turn.and_then(|turn| turn.get("nativeTurnRef")),
    );
    point
}

fn pending_transfers<'a>(
    projection: &'a ThreadRecords,
    transfer_type: &'a str,
) -> impl Iterator<Item = &'a Value> {
    projection.context_transfers.iter().filter(move |transfer| {
        text(transfer, "type") == Some(transfer_type)
            && transfer["targetThreadId"] == projection.thread["id"]
            && text(transfer, "status") == Some("pending")
    })
}

/// `pendingForkTransferForThread`.
pub fn pending_fork_transfer_for_thread(projection: &ThreadRecords) -> Option<&Value> {
    pending_transfers(projection, "fork").next()
}

/// `pendingMergeBackTransfersForThread`.
pub fn pending_merge_back_transfers_for_thread(projection: &ThreadRecords) -> Vec<&Value> {
    pending_transfers(projection, "merge_back").collect()
}

/// `forkTransferSupersededEvent`, without its id: a fork transfer still pending when a fresh run
/// starts would bring the parent's context back.
pub fn fork_transfer_superseded_event(
    transfer: &Value,
    run_id: &str,
    provider_instance_id: &str,
    now: &str,
) -> Value {
    json!({
        "type": "context-transfer.updated",
        "threadId": transfer["targetThreadId"],
        "runId": run_id,
        "providerInstanceId": provider_instance_id,
        "occurredAt": now,
        "payload": spread(transfer, json!({
            "status": "superseded",
            "error": "Superseded by a fresh session.",
            "updatedAt": now,
        })),
    })
}

/// `latestContextTransfer`: the last of the newest.
pub fn latest_context_transfer<'a>(
    transfers: impl IntoIterator<Item = &'a Value>,
) -> Option<&'a Value> {
    transfers
        .into_iter()
        .max_by_key(|transfer| millis(transfer, "updatedAt"))
}

/// `shouldPrepareLegacyImportHandoff`.
pub fn should_prepare_legacy_import_handoff(
    has_native_history: bool,
    has_completed_run: bool,
    history_origin: Option<&str>,
    legacy_import_item_count: usize,
) -> bool {
    history_origin == Some("v1_import")
        && !has_native_history
        && !has_completed_run
        && legacy_import_item_count > 0
}

/// `appendContextHandoffId`.
pub fn append_context_handoff_id(handoff_ids: &[Value], handoff_id: Option<&str>) -> Vec<Value> {
    let Some(handoff_id) = handoff_id else {
        return handoff_ids.to_vec();
    };
    let mut seen = HashSet::new();
    handoff_ids
        .iter()
        .cloned()
        .chain([Value::from(handoff_id)])
        .filter(|id| seen.insert(id.as_str().unwrap_or_default().to_owned()))
        .collect()
}

/// `providerThreadPredatesBoundary`: a thread with no started run never crosses it.
pub fn provider_thread_predates_boundary(provider_thread: &Value, boundary: i64) -> bool {
    boundary > 0
        && provider_thread["firstRunOrdinal"]
            .as_i64()
            .is_none_or(|ordinal| ordinal < boundary)
}

fn active_provider_thread(projection: &ThreadRecords) -> Option<&Value> {
    find(
        &projection.provider_threads,
        text(&projection.thread, "activeProviderThreadId"),
    )
}

/// The provider threads of the thread's own conversation since the latest fresh start.
fn own_provider_threads(projection: &ThreadRecords, boundary: i64) -> impl Iterator<Item = &Value> {
    projection.provider_threads.iter().filter(move |candidate| {
        candidate["appThreadId"] == projection.thread["id"]
            && candidate["ownerNodeId"].is_null()
            && !provider_thread_predates_boundary(candidate, boundary)
    })
}

/// `conversationProviderThread`: the active one, unless a fresh-session schedule run started it or
/// it predates the latest fresh start.
pub fn conversation_provider_thread(projection: &ThreadRecords) -> Option<&Value> {
    let started_by_scheduled_fresh_run = |provider_thread: &Value| {
        projection.runs.iter().any(|run| {
            run["ordinal"] == provider_thread["firstRunOrdinal"]
                && is_scheduled_fresh_run(run, &projection.turn_items)
        })
    };
    let active = active_provider_thread(projection)?;
    let boundary = context_boundary_ordinal(&projection.runs, &projection.turn_items);
    // A pre-clear session that is still alive can become active again on its updates.
    if !started_by_scheduled_fresh_run(active)
        && !provider_thread_predates_boundary(active, boundary)
    {
        return Some(active);
    }
    let mut candidates: Vec<&Value> = own_provider_threads(projection, boundary)
        .filter(|candidate| {
            !candidate["lastRunOrdinal"].is_null() && !started_by_scheduled_fresh_run(candidate)
        })
        .collect();
    candidates.sort_by_key(|candidate| std::cmp::Reverse(number(candidate, "lastRunOrdinal")));
    Some(candidates.first().copied().unwrap_or(active))
}

/// `dispatchProviderThread`: wakes and fresh starts act on the active session; a message continues
/// the conversation.
pub fn dispatch_provider_thread<'a>(
    projection: &'a ThreadRecords,
    message: &Value,
    fresh_context: bool,
) -> Option<&'a Value> {
    if fresh_context
        || message.get("notification").is_some()
        || message.get("delegatedCompletion").is_some()
    {
        active_provider_thread(projection)
    } else {
        conversation_provider_thread(projection)
    }
}

/// `sessionsReleasedByFreshContext`: a provider that hosts one native thread per session keeps the
/// old conversation alive otherwise.
pub fn sessions_released_by_fresh_context<'a>(
    provider_sessions: &'a [Value],
    active_provider_thread: Option<&Value>,
) -> Vec<&'a Value> {
    let session_id = active_provider_thread.and_then(|thread| text(thread, "providerSessionId"));
    provider_sessions
        .iter()
        .filter(|session| {
            session_id.is_some()
                && text(session, "id") == session_id
                && !matches!(text(session, "status"), Some("stopped" | "error"))
                && session["capabilities"]["sessions"]["supportsMultipleProviderThreadsPerSession"]
                    != true
        })
        .collect()
}

/// `uniqueSessions`: each id once, where it first appeared, as it last read.
pub fn unique_sessions<'a>(sessions: impl IntoIterator<Item = &'a Value>) -> Vec<&'a Value> {
    let mut unique: Vec<&Value> = Vec::new();
    for session in sessions {
        match unique.iter_mut().find(|known| known["id"] == session["id"]) {
            Some(known) => *known = session,
            None => unique.push(session),
        }
    }
    unique
}

/// `rootProviderThreadsForProvider`: the newest first.
pub fn root_provider_threads_for_provider<'a>(
    projection: &'a ThreadRecords,
    provider_instance_id: &str,
) -> Vec<&'a Value> {
    let boundary = context_boundary_ordinal(&projection.runs, &projection.turn_items);
    let mut threads: Vec<&Value> = own_provider_threads(projection, boundary)
        .filter(|thread| text(thread, "providerInstanceId") == Some(provider_instance_id))
        .collect();
    threads.sort_by_key(|thread| {
        std::cmp::Reverse((
            number(thread, "lastRunOrdinal"),
            millis(thread, "updatedAt"),
        ))
    });
    threads
}

/// `isHandoffSourceRun`: a queued request cancelled before it started reached no provider.
pub fn is_handoff_source_run(run: &Value) -> bool {
    match text(run, "status") {
        Some("completed" | "failed" | "interrupted") => true,
        Some("cancelled") => !run["startedAt"].is_null(),
        _ => false,
    }
}

/// `lastDeliveredRunForProviderThread`.
pub fn last_delivered_run_for_provider_thread<'a>(
    projection: &'a ThreadRecords,
    provider_thread_id: &str,
) -> Option<&'a Value> {
    projection.runs.iter().rev().find(|run| {
        is_handoff_source_run(run)
            && text(run, "providerThreadId") == Some(provider_thread_id)
            && (text(run, "status") == Some("completed")
                || projection.provider_turns.iter().any(|turn| {
                    turn["runAttemptId"] == run["activeAttemptId"]
                        && super::is_delivered_provider_turn(turn)
                }))
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn thread(id: &str, first: i64, last: i64) -> Value {
        json!({ "id": id, "appThreadId": "thread", "ownerNodeId": null, "firstRunOrdinal": first,
            "lastRunOrdinal": last, "providerInstanceId": "codex",
            "updatedAt": "2026-10-06T14:00:00.000Z" })
    }

    #[test]
    fn a_message_continues_past_a_scheduled_fresh_run_and_a_wake_does_not() {
        let projection = ThreadRecords {
            thread: json!({ "id": "thread", "activeProviderThreadId": "scheduled" }),
            provider_threads: vec![
                thread("old", 1, 1),
                thread("own", 2, 2),
                thread("scheduled", 3, 3),
            ],
            runs: vec![json!({ "id": "run:3", "ordinal": 3, "freshContext": true,
                "status": "completed", "startedAt": "2026-10-06T14:00:00.000Z" })],
            turn_items: vec![
                json!({ "type": "user_message", "runId": "run:3", "ordinal": 1,
                "scheduledTaskId": "task" }),
            ],
            ..Default::default()
        };
        let message = dispatch_provider_thread(&projection, &json!({}), false).unwrap();
        assert_eq!(message["id"], "own");
        let wake = json!({ "notification": {} });
        let woken = dispatch_provider_thread(&projection, &wake, false).unwrap();
        assert_eq!(woken["id"], "scheduled");
        let ids: Vec<_> = root_provider_threads_for_provider(&projection, "codex")
            .iter()
            .map(|thread| thread["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["scheduled", "own", "old"]);
    }

    #[test]
    fn releases_only_the_live_single_thread_session_of_the_active_thread() {
        let session = |id: &str, status: &str, shares: bool| {
            json!({ "id": id, "status": status, "capabilities": { "sessions": {
                "supportsMultipleProviderThreadsPerSession": shares } } })
        };
        let active = json!({ "providerSessionId": "one" });
        let released =
            |sessions: &[Value]| sessions_released_by_fresh_context(sessions, Some(&active)).len();
        assert_eq!(released(&[session("one", "ready", false)]), 1);
        assert_eq!(released(&[session("one", "stopped", false)]), 0);
        assert_eq!(released(&[session("one", "ready", true)]), 0);
        assert_eq!(released(&[session("two", "ready", false)]), 0);
        let (first, other, last) = (
            session("a", "ready", false),
            session("b", "ready", false),
            session("a", "error", false),
        );
        assert_eq!(unique_sessions([&first, &other, &last]), [&last, &other]);
    }

    #[test]
    fn takes_over_from_pending_transfers_and_delivered_runs() {
        let transfer = |id: &str, kind: &str, at: &str| {
            json!({ "id": id, "type": kind, "targetThreadId": "thread", "status": "pending",
                "updatedAt": at })
        };
        let projection = ThreadRecords {
            thread: json!({ "id": "thread" }),
            context_transfers: vec![
                transfer("fork", "fork", "2026-10-06T14:00:00.000Z"),
                transfer("one", "merge_back", "2026-10-06T14:00:00.000Z"),
                transfer("two", "merge_back", "2026-10-06T14:00:00.000Z"),
            ],
            runs: vec![
                json!({ "id": "failed", "status": "failed", "providerThreadId": "p",
                    "activeAttemptId": "attempt" }),
                json!({ "id": "cancelled", "status": "cancelled", "providerThreadId": "p",
                    "startedAt": null }),
            ],
            provider_turns: vec![json!({ "runAttemptId": "attempt" })],
            ..Default::default()
        };
        assert_eq!(
            pending_fork_transfer_for_thread(&projection).unwrap()["id"],
            "fork"
        );
        let merges = pending_merge_back_transfers_for_thread(&projection);
        assert_eq!(latest_context_transfer(merges).unwrap()["id"], "two");
        assert_eq!(
            last_delivered_run_for_provider_thread(&projection, "p").unwrap()["id"],
            "failed"
        );
        let event =
            fork_transfer_superseded_event(&projection.context_transfers[0], "run", "codex", "now");
        assert_eq!(event["payload"]["status"], "superseded");
        assert_eq!(event["payload"]["error"], "Superseded by a fresh session.");
        let ids = append_context_handoff_id(&[json!("a"), json!("b")], Some("a"));
        assert_eq!(ids, [json!("a"), json!("b")]);
        assert!(should_prepare_legacy_import_handoff(
            false,
            false,
            Some("v1_import"),
            1
        ));
        assert!(!should_prepare_legacy_import_handoff(
            false,
            true,
            Some("v1_import"),
            1
        ));
    }

    // Orchestrator.migration.test.ts
    #[test]
    fn reissues_imported_context_until_a_v2_run_completes() {
        let prepares = |native, completed, origin, items| {
            should_prepare_legacy_import_handoff(native, completed, origin, items)
        };
        assert!(prepares(false, false, Some("v1_import"), 2));
        assert!(!prepares(true, false, Some("v1_import"), 2));
        assert!(!prepares(false, true, Some("v1_import"), 2));
        assert!(!prepares(false, false, None, 2));
        assert!(!prepares(false, false, Some("v1_import"), 0));
    }
}

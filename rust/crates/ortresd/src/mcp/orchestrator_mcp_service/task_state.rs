//! What the thread and task tools read of runs and delegated tasks, and the ids their writes use.

use std::collections::{HashMap, HashSet};

use ortres_orchestration::placeholder_thread_title::placeholder_thread_title;
use ortres_orchestration::restart_background_note::{Run, run_outcome};
use ortres_orchestration::thread_management_service::is_terminal_run_status;
use ortres_shared::agent_awareness::encode_uri_component;
use ortres_shared::js_text::js_trim;
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::run_ran_after;
use serde_json::{Value, json};

use super::{OrchestratorMcpError, Result, field, text_of, unset};
use crate::mcp::mcp_invocation_context::McpInvocationScope;

/// `taskStatusForRun`, over an encoded run.
pub fn task_status_for_run(run: Option<&Value>) -> Result<&'static str> {
    let Some(run) = run else {
        return Ok("running");
    };
    let decoded: Run = serde_json::from_value(run.clone())
        .map_err(|error| OrchestratorMcpError::Defect(error.to_string()))?;
    Ok(match run_outcome(&decoded).as_str() {
        "queued" => "queued",
        "starting" => "starting",
        "waiting" => "waiting",
        "completed" => "completed",
        "failed" => "failed",
        "cancelled" | "rolled_back" => "cancelled",
        "interrupted" => "interrupted",
        _ => "running",
    })
}

/// `isTerminalTaskStatus`.
pub fn is_terminal_task_status(status: &str) -> bool {
    matches!(status, "completed" | "failed" | "cancelled" | "interrupted")
}

/// `endsTaskWait`, over an encoded task result.
pub fn ends_task_wait(result: &Value) -> bool {
    result["hasPendingQuestion"] == true
        || !unset(result, "pendingApproval")
        || is_terminal_task_status(text_of(result, "status"))
}

fn run_by_id<'a>(runs: &'a [Value], id: &str) -> Option<&'a Value> {
    runs.iter().find(|run| field(run, "id") == Some(id))
}

/// `delegatedTaskRun`: the run of `child` that the task started.
pub fn delegated_task_run<'a>(child: &'a ThreadRecords, task: &Value) -> Option<&'a Value> {
    let task_id = text_of(task, "id");
    let own = child
        .runs
        .iter()
        .find(|run| field(run, "delegatedTaskId") == Some(task_id));
    if own.is_some() {
        return own;
    }
    let spawn = child.context_transfers.iter().find(|transfer| {
        field(transfer, "type") == Some("subagent_spawn")
            && field(transfer, "sourceThreadId") == field(task, "threadId")
            && field(transfer, "targetThreadId") == field(task, "childThreadId")
    });
    match spawn {
        None => child.runs.first(),
        Some(transfer) => run_by_id(&child.runs, field(transfer, "targetRunId")?),
    }
}

fn ordinal(run: &Value) -> i64 {
    run["ordinal"].as_i64().unwrap_or_default()
}

/// `hasPendingChildRuns`.
pub fn has_pending_child_runs(child: &ThreadRecords, delegated_run: Option<&Value>) -> bool {
    child.runs.iter().any(|run| {
        !is_terminal_run_status(text_of(run, "status"))
            && !(run["status"] == "queued" && run["queueHeld"] == true)
            && delegated_run.is_none_or(|delegated| ordinal(run) > ordinal(delegated))
    })
}

/// `pendingTaskApproval`: the oldest approval the task waits for, or `null`.
pub fn pending_task_approval(
    child: &ThreadRecords,
    task_id: &str,
    original_run: Option<&Value>,
) -> Value {
    let original = original_run.and_then(|run| field(run, "id"));
    let task_runs: HashSet<&str> = child
        .runs
        .iter()
        .filter(|run| {
            !is_terminal_run_status(text_of(run, "status"))
                && (field(run, "delegatedTaskId") == Some(task_id)
                    // Legacy tasks own only their original run, not later turns in the child thread.
                    || (run.get("delegatedTaskId").is_none() && field(run, "id") == original))
        })
        .filter_map(|run| field(run, "id"))
        .collect();
    let mut oldest: Option<(&str, Value)> = None;
    for request in &child.runtime_requests {
        let kind = text_of(request, "kind");
        if request["status"] != "pending"
            || request["responseCapability"]["type"] != "live"
            || !matches!(
                kind,
                "command" | "file-read" | "file-change" | "mcp-elicitation" | "permission"
            )
        {
            continue;
        }
        let node = child
            .nodes
            .iter()
            .find(|node| field(node, "id") == field(request, "nodeId"));
        let Some(run_id) = node
            .and_then(|node| field(node, "runId"))
            .filter(|run_id| task_runs.contains(run_id))
        else {
            continue;
        };
        let created_at = text_of(request, "createdAt");
        if oldest
            .as_ref()
            .is_none_or(|(oldest, _)| created_at < *oldest)
        {
            let approval = json!({ "requestId": request["id"], "kind": kind, "runId": run_id });
            oldest = Some((created_at, approval));
        }
    }
    oldest.map_or(Value::Null, |(_, approval)| approval)
}

/// `taskResultTransfer`: the child's transfers include the results it sent.
pub fn task_result_transfer<'a>(
    parent_thread_id: &str,
    child: &'a ThreadRecords,
    task: &Value,
) -> Option<&'a Value> {
    let original = delegated_task_run(child, task);
    let legacy = original.is_none_or(|run| run.get("delegatedTaskId").is_none());
    let task_id = text_of(task, "id");
    let mut result_runs: HashSet<&str> = child
        .runs
        .iter()
        .filter(|run| {
            field(run, "delegatedTaskId") == Some(task_id)
                || (legacy && run.get("delegatedTaskId").is_none())
        })
        .filter_map(|run| field(run, "id"))
        .collect();
    result_runs.extend(original.and_then(|run| field(run, "id")));
    child.context_transfers.iter().find(|transfer| {
        field(transfer, "type") == Some("subagent_result")
            && field(transfer, "sourceThreadId") == field(task, "childThreadId")
            && field(transfer, "targetThreadId") == Some(parent_thread_id)
            && match field(&transfer["sourcePoint"], "runId") {
                Some(run_id) => result_runs.contains(run_id),
                None => legacy,
            }
    })
}

/// `latestTerminalResultRun`.
pub fn latest_terminal_result_run<'a>(
    records: &'a ThreadRecords,
    delegated_run: Option<&Value>,
    awaiting_continuation_run: Option<&Value>,
) -> Option<&'a Value> {
    let monitor_runs: HashSet<&str> = records
        .messages
        .iter()
        .filter(|message| message["notification"]["source"]["kind"] == "monitor")
        .filter_map(|message| field(message, "runId"))
        .collect();
    // A restart-cut run, and each cut run before it in the chain, has no outcome while a
    // continuation is pending, live, or ran to a result.
    let by_id: HashMap<&str, &Value> = records
        .runs
        .iter()
        .filter_map(|run| Some((field(run, "id")?, run)))
        .collect();
    let mut superseded: HashSet<&str> = HashSet::new();
    let awaiting = awaiting_continuation_run.and_then(|run| field(run, "id"));
    let awaiting = awaiting.and_then(|id| by_id.get_key_value(id).map(|(&id, _)| id));
    let cut = records
        .runs
        .iter()
        .filter(|run| {
            !is_terminal_run_status(text_of(run, "status"))
                || (run["status"] != "rolled_back" && !run["startedAt"].is_null())
        })
        .filter_map(|run| field(run, "restartContinuationOfRunId"));
    for start in awaiting.into_iter().chain(cut) {
        let mut id = Some(start);
        while let Some(current) = id {
            if !superseded.insert(current) {
                break;
            }
            id = by_id
                .get(current)
                .and_then(|run| field(run, "restartContinuationOfRunId"));
        }
    }
    let delegated = delegated_run.and_then(|run| field(run, "id"));
    records
        .runs
        .iter()
        .filter(|run| {
            let status = text_of(run, "status");
            let id = text_of(run, "id");
            is_terminal_run_status(status)
                && !monitor_runs.contains(id)
                && !superseded.contains(id)
                && status != "rolled_back"
                && (Some(id) == delegated || !run["startedAt"].is_null())
        })
        .reduce(|latest, run| {
            if run_ran_after(run, latest) {
                run
            } else {
                latest
            }
        })
}

/// `canExposeTaskRunResult`.
pub fn can_expose_task_run_result(run: Option<&Value>) -> Result<bool> {
    let Some(run) = run else {
        return Ok(false);
    };
    Ok(run["status"] != "rolled_back" && is_terminal_task_status(task_status_for_run(Some(run))?))
}

/// `runExecutedModel`.
pub fn run_executed_model(records: &ThreadRecords, run: Option<&Value>) -> Value {
    run.and_then(|run| field(run, "activeAttemptId"))
        .and_then(|attempt| {
            records
                .provider_turns
                .iter()
                .filter(|turn| field(turn, "runAttemptId") == Some(attempt))
                .reduce(|latest, turn| {
                    if ordinal(turn) > ordinal(latest) {
                        turn
                    } else {
                        latest
                    }
                })
        })
        .and_then(|turn| turn.get("model").cloned())
        .unwrap_or(Value::Null)
}

fn stable_id(scope: &McpInvocationScope, kind: &str, parts: &[&str]) -> String {
    let mut id = format!(
        "{kind}:mcp:{}",
        encode_uri_component(&scope.request_namespace)
    );
    for part in parts {
        id.push(':');
        id.push_str(&encode_uri_component(part));
    }
    id
}

/// `stableThreadId`.
pub fn stable_thread_id(scope: &McpInvocationScope, request_key: &str, index: usize) -> String {
    stable_id(scope, "thread", &[request_key, &index.to_string()])
}

/// `stableMessageId`.
pub fn stable_message_id(scope: &McpInvocationScope, request_key: &str, index: usize) -> String {
    stable_id(scope, "message", &[request_key, &index.to_string()])
}

/// `stableOperationMessageId`.
pub fn stable_operation_message_id(
    scope: &McpInvocationScope,
    request_key: &str,
    operation: &str,
) -> String {
    stable_id(scope, "message", &[operation, request_key])
}

/// `threadTitle`: at most 80 UTF-16 units.
pub fn thread_title(
    parent_title: &str,
    prompt: Option<&str>,
    title: Option<&str>,
    index: i64,
) -> String {
    let detail = [title, prompt]
        .into_iter()
        .flatten()
        .map(js_trim)
        .find(|detail| !detail.is_empty());
    let Some(detail) = detail else {
        return placeholder_thread_title(parent_title, index);
    };
    if detail.encode_utf16().count() <= 80 {
        return detail.to_owned();
    }
    let mut units = 0;
    let kept: String = detail
        .chars()
        .take_while(|character| {
            units += character.len_utf16();
            units <= 77
        })
        .collect();
    format!("{kept}...")
}

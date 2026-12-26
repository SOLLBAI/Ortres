#![allow(dead_code)]
//! Port of `packages/provider-core/src/server/subagentProjection.ts` lines 309-620.
//!
//! Contract structs are represented as JSON `Value` shapes, matching part 1 (`mod.rs`).
//!
//! `latestProviderTurnForAttempt` (contracts) and `backgroundWorkHoldsCompletion`
//! (`shared/orchestrationV2PendingBackgroundWork`) are listed as already available in the issue,
//! but their Rust ports are not public anywhere on `main` (only private copies in
//! `ortres-orchestration` / `ortres-shared::agent_awareness`). Local private helpers with the
//! same names are included below so this part is complete; see report QUESTIONS.

use std::collections::HashSet;

use serde_json::{Map, Value, json};

use super::{parse_iso_to_epoch_millis, run_ran_after, with_executed_model_note, with_stop_notice};

fn as_object(value: &Value) -> Option<&Map<String, Value>> {
    value.as_object()
}

fn string_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn is_null_or_missing(value: &Value, key: &str) -> bool {
    match value.get(key) {
        None | Some(Value::Null) => true,
        Some(_) => false,
    }
}

fn is_work_active(value: &Value) -> bool {
    string_field(value, "status")
        .is_some_and(ortres_shared::orchestration_timing::is_orchestration_v2_work_active)
}

/// Contracts `latestProviderTurnForAttempt`: highest-ordinal turn of `attempt_id` (first on tie).
fn latest_provider_turn_for_attempt<'a>(
    provider_turns: &'a [Value],
    attempt_id: Option<&str>,
) -> Option<&'a Value> {
    let attempt_id = attempt_id?;
    let mut latest: Option<&'a Value> = None;
    for turn in provider_turns {
        if string_field(turn, "runAttemptId") != Some(attempt_id) {
            continue;
        }
        let ordinal = turn.get("ordinal").and_then(Value::as_i64).unwrap_or(0);
        let latest_ordinal = latest
            .and_then(|current| current.get("ordinal"))
            .and_then(Value::as_i64)
            .unwrap_or(0);
        if latest.is_none() || ordinal > latest_ordinal {
            latest = Some(turn);
        }
    }
    latest
}

/// `backgroundWorkHoldsCompletion` from `orchestrationV2PendingBackgroundWork.ts`.
fn background_work_holds_completion(tasks: &[Value]) -> bool {
    tasks.iter().any(|task| {
        task.get("awaited").and_then(Value::as_bool) == Some(true)
            || matches!(
                string_field(task, "kind"),
                Some("subagent" | "background_task")
            )
    })
}

/// The record lists `resultOfRun` reads, borrowed from wherever the caller keeps them.
#[derive(Clone, Copy)]
pub struct RunRecordSlices<'a> {
    pub runs: &'a [Value],
    pub messages: &'a [Value],
    pub turn_items: &'a [Value],
    pub provider_turns: &'a [Value],
}

impl<'a> RunRecordSlices<'a> {
    pub(super) fn of(projection: &'a Value) -> Self {
        let list = |key: &str| {
            projection
                .get(key)
                .and_then(Value::as_array)
                .map_or(&[][..], Vec::as_slice)
        };
        Self {
            runs: list("runs"),
            messages: list("messages"),
            turn_items: list("turnItems"),
            provider_turns: list("providerTurns"),
        }
    }
}

/// `resultOfRun`. Returns the TS result object `{ text, messageId, turnItemId }`.
pub fn result_of_run(projection: &Value, run: &Value) -> Value {
    result_of_run_records(RunRecordSlices::of(projection), run)
}

pub fn result_of_run_records(records: RunRecordSlices<'_>, run: &Value) -> Value {
    let turn_items = records.turn_items;
    let messages_all = records.messages;
    let run_id = string_field(run, "id");

    let mut assistant_items: Vec<&Value> = turn_items
        .iter()
        .filter(|candidate| {
            string_field(candidate, "runId") == run_id
                && string_field(candidate, "type") == Some("assistant_message")
                && string_field(candidate, "text").is_some_and(|text| !text.trim().is_empty())
        })
        .collect();
    assistant_items.sort_by(|left, right| {
        let left_ordinal = left.get("ordinal").and_then(Value::as_i64).unwrap_or(0);
        let right_ordinal = right.get("ordinal").and_then(Value::as_i64).unwrap_or(0);
        right_ordinal.cmp(&left_ordinal)
    });
    let turn_item = assistant_items.first().copied();

    let messages: Vec<&Value> = messages_all
        .iter()
        .filter(|candidate| {
            string_field(candidate, "runId") == run_id
                && string_field(candidate, "role") == Some("assistant")
                && string_field(candidate, "text").is_some_and(|text| !text.trim().is_empty())
        })
        .collect();
    let message = turn_item
        .and_then(|item| string_field(item, "messageId"))
        .and_then(|message_id| {
            messages
                .iter()
                .copied()
                .find(|candidate| string_field(candidate, "id") == Some(message_id))
        })
        .or_else(|| {
            let mut sorted = messages.clone();
            sorted.sort_by(|left, right| {
                let timestamp = |candidate: &Value, key: &str| {
                    string_field(candidate, key)
                        .and_then(parse_iso_to_epoch_millis)
                        .unwrap_or(0)
                };
                let updated = timestamp(right, "updatedAt").cmp(&timestamp(left, "updatedAt"));
                if updated != std::cmp::Ordering::Equal {
                    return updated;
                }
                timestamp(right, "createdAt").cmp(&timestamp(left, "createdAt"))
            });
            sorted.first().copied()
        });

    let failure = if string_field(run, "status") == Some("failed") {
        let mut errors: Vec<&Value> = turn_items
            .iter()
            .filter(|item| {
                string_field(item, "runId") == run_id && string_field(item, "type") == Some("error")
            })
            .collect();
        errors.sort_by(|left, right| {
            let left_ordinal = left.get("ordinal").and_then(Value::as_i64).unwrap_or(0);
            let right_ordinal = right.get("ordinal").and_then(Value::as_i64).unwrap_or(0);
            right_ordinal.cmp(&left_ordinal)
        });
        errors.first().copied()
    } else {
        None
    };

    let report_before_failure = match (failure, turn_item) {
        (Some(failure), Some(turn_item)) => {
            let failure_ordinal = failure.get("ordinal").and_then(Value::as_i64).unwrap_or(0);
            let turn_item_ordinal = turn_item
                .get("ordinal")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            if turn_item_ordinal < failure_ordinal {
                message
                    .and_then(|message| string_field(message, "text"))
                    .or_else(|| string_field(turn_item, "text"))
                    .map(str::to_owned)
            } else {
                None
            }
        }
        _ => None,
    };
    let report = message
        .and_then(|message| string_field(message, "text"))
        .or_else(|| turn_item.and_then(|item| string_field(item, "text")))
        .map(str::to_owned);

    let failure_text = failure.map(|failure| {
        let failure_message = failure
            .get("failure")
            .and_then(|inner| string_field(inner, "message"))
            .unwrap_or("");
        match &report_before_failure {
            Some(before) => format!(
                "{failure_message}\n\nLast assistant message before the run failed:\n\n{before}"
            ),
            None => failure_message.to_owned(),
        }
    });
    let text = match failure_text {
        Some(text) => text,
        None => {
            let fallback = report.unwrap_or_else(|| {
                if string_field(run, "status") == Some("completed") {
                    "Child task completed without an assistant result.".to_owned()
                } else {
                    [
                        "Child task ended with status ",
                        string_field(run, "status").unwrap_or(""),
                        ".",
                    ]
                    .concat()
                }
            });
            with_stop_notice(records.turn_items, run, &fallback)
        }
    };

    let provider_turns = records.provider_turns;
    let executed_model =
        latest_provider_turn_for_attempt(provider_turns, string_field(run, "activeAttemptId"))
            .and_then(|turn| string_field(turn, "model"));
    let text = match executed_model {
        Some(executed_model) => with_executed_model_note(
            &text,
            run.get("modelSelection")
                .and_then(|selection| string_field(selection, "model"))
                .unwrap_or(""),
            Some(executed_model),
        ),
        None => text,
    };

    let message_id = if failure.is_none() {
        message
            .and_then(|message| string_field(message, "id"))
            .or_else(|| turn_item.and_then(|item| string_field(item, "messageId")))
    } else {
        None
    };
    let turn_item_id = failure
        .and_then(|failure| string_field(failure, "id"))
        .or_else(|| turn_item.and_then(|item| string_field(item, "id")));

    json!({
        "text": text,
        "messageId": message_id,
        "turnItemId": turn_item_id,
    })
}

/// `subagentHoldsCompletion`.
pub fn subagent_holds_completion(task: &Value) -> bool {
    let status = string_field(task, "status").unwrap_or("");
    is_work_active(task)
        || (status != "idle"
            && task
                .get("completionDelivery")
                .and_then(|delivery| string_field(delivery, "state"))
                .is_some_and(|state| state == "pending" || state == "claimed"))
}

fn is_terminal(status: &str) -> bool {
    [
        "completed",
        "failed",
        "cancelled",
        "interrupted",
        "rolled_back",
    ]
    .contains(&status)
}

fn is_held(run: &Value) -> bool {
    string_field(run, "status") == Some("queued")
        && run.get("queueHeld").and_then(Value::as_bool) == Some(true)
}

/// `delegatedTaskProgress`.
pub fn delegated_task_progress(projection: &Value) -> Value {
    let empty: Vec<Value> = Vec::new();
    let runs = projection
        .get("runs")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let messages = projection
        .get("messages")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let subagents = projection
        .get("subagents")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let provider_threads = projection
        .get("providerThreads")
        .and_then(Value::as_array)
        .unwrap_or(&empty);

    let monitor_runs = super::monitor_update_run_ids(messages);
    let work_runs: Vec<&Value> = runs
        .iter()
        .filter(|run| {
            !string_field(run, "id").is_some_and(|id| monitor_runs.contains(id))
                && string_field(run, "status") != Some("rolled_back")
        })
        .collect();
    let active = work_runs.iter().any(|run| {
        let status = string_field(run, "status").unwrap_or("");
        !is_terminal(status) && !is_held(run)
    });

    let mut user_run_ids: HashSet<String> = HashSet::new();
    for message in messages {
        if string_field(message, "createdBy") != Some("user") {
            continue;
        }
        if as_object(message).is_none_or(|object| object.contains_key("notification")) {
            continue;
        }
        if let Some(run_id) = string_field(message, "runId") {
            user_run_ids.insert(run_id.to_owned());
        }
    }
    let awaits_user_run = work_runs.iter().any(|run| {
        is_held(run) && string_field(run, "id").is_some_and(|id| user_run_ids.contains(id))
    });

    let children = subagents.iter().any(subagent_holds_completion)
        || provider_threads.iter().any(|thread| {
            let tasks = thread
                .get("pendingBackgroundTasks")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            background_work_holds_completion(tasks)
        });

    let mut terminal_runs: Vec<&Value> = work_runs
        .iter()
        .copied()
        .filter(|run| {
            let status = string_field(run, "status").unwrap_or("");
            let started = run.get("startedAt").is_none_or(|value| !value.is_null());
            let ordinal = run.get("ordinal").and_then(Value::as_i64);
            is_terminal(status) && (started || ordinal == Some(1))
        })
        .collect();
    terminal_runs.sort_by(|left, right| {
        if run_ran_after(left, right) {
            std::cmp::Ordering::Less
        } else if run_ran_after(right, left) {
            std::cmp::Ordering::Greater
        } else {
            std::cmp::Ordering::Equal
        }
    });
    let result_run = terminal_runs.first().copied();

    let state = if active || awaits_user_run || result_run.is_none() {
        "working"
    } else if children {
        "waiting_for_children"
    } else {
        "result_available"
    };
    json!({
        "state": state,
        "resultRun": result_run.cloned().unwrap_or(Value::Null),
        "onlyAwaitsUserRun": awaits_user_run && !active && result_run.is_some(),
    })
}

fn written_ids(emitted: &[Value], event_type: &str) -> HashSet<String> {
    emitted
        .iter()
        .filter(|event| string_field(event, "type") == Some(event_type))
        .filter_map(|event| {
            event
                .get("payload")
                .and_then(|payload| string_field(payload, "id"))
                .map(str::to_owned)
        })
        .collect()
}

fn event_scope(
    thread_id: Option<&str>,
    run_id: Option<&str>,
    node_id: Option<&str>,
    provider_instance_id: Option<&str>,
    occurred_at: &str,
) -> Map<String, Value> {
    let mut scope = Map::new();
    if let Some(thread_id) = thread_id {
        scope.insert("threadId".to_owned(), Value::String(thread_id.to_owned()));
    }
    if let Some(run_id) = run_id {
        scope.insert("runId".to_owned(), Value::String(run_id.to_owned()));
    }
    if let Some(node_id) = node_id {
        scope.insert("nodeId".to_owned(), Value::String(node_id.to_owned()));
    }
    if let Some(provider_instance_id) = provider_instance_id {
        scope.insert(
            "providerInstanceId".to_owned(),
            Value::String(provider_instance_id.to_owned()),
        );
    }
    scope.insert(
        "occurredAt".to_owned(),
        Value::String(occurred_at.to_owned()),
    );
    scope
}

fn payload_with_status(
    base: &Value,
    status: &str,
    completed_at: &str,
    updated_at: Option<&str>,
    result: Option<Option<&str>>,
) -> Value {
    let mut payload = base.as_object().cloned().unwrap_or_default();
    payload.insert("status".to_owned(), Value::String(status.to_owned()));
    payload.insert(
        "completedAt".to_owned(),
        Value::String(completed_at.to_owned()),
    );
    if let Some(updated_at) = updated_at {
        payload.insert("updatedAt".to_owned(), Value::String(updated_at.to_owned()));
    }
    if let Some(result) = result {
        payload.insert(
            "result".to_owned(),
            result
                .map(|value| Value::String(value.to_owned()))
                .unwrap_or(Value::Null),
        );
    }
    Value::Object(payload)
}

/// `endOrphanedNativeSubagent`.
#[allow(clippy::too_many_arguments)]
pub fn end_orphaned_native_subagent<E>(
    projection: &Value,
    subagent_id: &str,
    status: &str,
    completed_at: Option<&str>,
    result: Option<Option<&str>>,
    now: &str,
    emitted: &[Value],
    mut allocate_event_id: impl FnMut() -> Result<String, E>,
) -> Result<Vec<Value>, E> {
    let completed_at = completed_at.unwrap_or(now);
    let empty: Vec<Value> = Vec::new();
    let subagents = projection
        .get("subagents")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let Some(subagent) = subagents
        .iter()
        .find(|entry| string_field(entry, "id") == Some(subagent_id))
    else {
        return Ok(Vec::new());
    };
    if string_field(subagent, "origin") != Some("provider_native") {
        return Ok(Vec::new());
    }
    let nodes = projection
        .get("nodes")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let turn_items = projection
        .get("turnItems")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let node = nodes
        .iter()
        .find(|entry| string_field(entry, "id") == Some(subagent_id));
    let item = turn_items.iter().find(|entry| {
        string_field(entry, "type") == Some("subagent")
            && string_field(entry, "subagentId") == Some(subagent_id)
    });
    let scope = event_scope(
        string_field(subagent, "threadId"),
        string_field(subagent, "runId"),
        Some(subagent_id),
        string_field(subagent, "providerInstanceId"),
        now,
    );
    let mut events = Vec::new();

    if is_work_active(subagent) && !written_ids(emitted, "subagent.updated").contains(subagent_id) {
        let mut event = scope.clone();
        event.insert("id".to_owned(), Value::String(allocate_event_id()?));
        event.insert(
            "type".to_owned(),
            Value::String("subagent.updated".to_owned()),
        );
        if let Some(driver) = subagent.get("driver") {
            event.insert("driver".to_owned(), driver.clone());
        }
        event.insert(
            "payload".to_owned(),
            payload_with_status(subagent, status, completed_at, Some(now), result),
        );
        events.push(Value::Object(event));
    }
    if let Some(node) = node
        && is_work_active(node)
        && !written_ids(emitted, "node.updated").contains(subagent_id)
    {
        let mut event = scope.clone();
        event.insert("id".to_owned(), Value::String(allocate_event_id()?));
        event.insert("type".to_owned(), Value::String("node.updated".to_owned()));
        event.insert(
            "payload".to_owned(),
            payload_with_status(node, status, completed_at, None, None),
        );
        events.push(Value::Object(event));
    }
    if let Some(item) = item
        && is_work_active(item)
        && !string_field(item, "id")
            .is_some_and(|id| written_ids(emitted, "turn-item.updated").contains(id))
    {
        let mut event = scope.clone();
        event.insert("id".to_owned(), Value::String(allocate_event_id()?));
        event.insert(
            "type".to_owned(),
            Value::String("turn-item.updated".to_owned()),
        );
        event.insert(
            "payload".to_owned(),
            payload_with_status(item, status, completed_at, Some(now), result),
        );
        events.push(Value::Object(event));
    }
    Ok(events)
}

/// `endRunlessRootTurns`.
#[allow(clippy::too_many_arguments)]
pub fn end_runless_root_turns<E>(
    thread_id: &str,
    provider_instance_id: &str,
    projection: &Value,
    status: &str,
    completed_at: Option<&str>,
    now: &str,
    emitted: &[Value],
    mut allocate_event_id: impl FnMut() -> Result<String, E>,
) -> Result<Vec<Value>, E> {
    let completed_at = completed_at.unwrap_or(now);
    let ended_node_ids = written_ids(emitted, "node.updated");
    let ended_item_ids = written_ids(emitted, "turn-item.updated");
    let ended_provider_turn_ids = written_ids(emitted, "provider-turn.updated");
    let empty: Vec<Value> = Vec::new();
    let nodes = projection
        .get("nodes")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let turn_items = projection
        .get("turnItems")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let provider_turns = projection
        .get("providerTurns")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let scope = event_scope(Some(thread_id), None, None, Some(provider_instance_id), now);
    let mut events = Vec::new();

    for node in nodes {
        if string_field(node, "kind") != Some("root_turn")
            || !is_null_or_missing(node, "runId")
            || !is_work_active(node)
        {
            continue;
        }
        let node_id = string_field(node, "id");
        if !node_id.is_some_and(|id| ended_node_ids.contains(id)) {
            let mut event = scope.clone();
            event.insert("id".to_owned(), Value::String(allocate_event_id()?));
            event.insert("type".to_owned(), Value::String("node.updated".to_owned()));
            if let Some(node_id) = node_id {
                event.insert("nodeId".to_owned(), Value::String(node_id.to_owned()));
            }
            event.insert(
                "payload".to_owned(),
                payload_with_status(node, status, completed_at, None, None),
            );
            events.push(Value::Object(event));
        }
        for item in turn_items {
            if string_field(item, "nodeId") != node_id
                || !is_null_or_missing(item, "runId")
                || !is_work_active(item)
                || string_field(item, "id").is_some_and(|id| ended_item_ids.contains(id))
            {
                continue;
            }
            let item_type = string_field(item, "type");
            let item_status = if status == "completed"
                && matches!(item_type, Some("command_execution" | "dynamic_tool"))
            {
                "failed"
            } else {
                status
            };
            let mut payload = item.as_object().cloned().unwrap_or_default();
            payload.insert("status".to_owned(), Value::String(item_status.to_owned()));
            payload.insert(
                "completedAt".to_owned(),
                Value::String(completed_at.to_owned()),
            );
            payload.insert("updatedAt".to_owned(), Value::String(now.to_owned()));
            if matches!(item_type, Some("reasoning" | "assistant_message")) {
                payload.insert("streaming".to_owned(), Value::Bool(false));
            }
            let mut event = scope.clone();
            event.insert("id".to_owned(), Value::String(allocate_event_id()?));
            event.insert(
                "type".to_owned(),
                Value::String("turn-item.updated".to_owned()),
            );
            if let Some(node_id) = node_id {
                event.insert("nodeId".to_owned(), Value::String(node_id.to_owned()));
            }
            event.insert("payload".to_owned(), Value::Object(payload));
            events.push(Value::Object(event));
        }
        for provider_turn in provider_turns {
            if string_field(provider_turn, "nodeId") != node_id
                || !is_null_or_missing(provider_turn, "runAttemptId")
                || !is_work_active(provider_turn)
                || string_field(provider_turn, "id")
                    .is_some_and(|id| ended_provider_turn_ids.contains(id))
            {
                continue;
            }
            let mut event = scope.clone();
            event.insert("id".to_owned(), Value::String(allocate_event_id()?));
            event.insert(
                "type".to_owned(),
                Value::String("provider-turn.updated".to_owned()),
            );
            if let Some(node_id) = node_id {
                event.insert("nodeId".to_owned(), Value::String(node_id.to_owned()));
            }
            event.insert(
                "payload".to_owned(),
                payload_with_status(provider_turn, status, completed_at, None, None),
            );
            events.push(Value::Object(event));
        }
    }
    Ok(events)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn allocator() -> impl FnMut() -> Result<String, ()> {
        let mut counter = 0usize;
        move || {
            counter += 1;
            Ok(format!("event-{counter}"))
        }
    }

    #[test]
    fn result_of_run_uses_latest_assistant_item_and_reports_failure_context() {
        let projection = json!({
            "messages": [
                {"id": "msg:1", "runId": "run:1", "role": "assistant", "text": "First", "updatedAt": "2026-01-01T00:00:01Z", "createdAt": "2026-01-01T00:00:01Z"},
                {"id": "msg:2", "runId": "run:1", "role": "assistant", "text": "Second", "updatedAt": "2026-01-01T00:00:02Z", "createdAt": "2026-01-01T00:00:02Z"}
            ],
            "turnItems": [
                {"id": "ti:2", "runId": "run:1", "type": "assistant_message", "text": "Second", "ordinal": 2, "messageId": "msg:2"},
                {"id": "ti:1", "runId": "run:1", "type": "assistant_message", "text": "First", "ordinal": 1, "messageId": "msg:1"},
                {"id": "err", "runId": "run:1", "type": "error", "ordinal": 3, "failure": {"message": "boom"}}
            ],
            "providerTurns": []
        });
        let run = json!({
            "id": "run:1",
            "status": "failed",
            "activeAttemptId": "attempt:1",
            "modelSelection": {"model": "requested"}
        });
        let result = result_of_run(&projection, &run);
        assert_eq!(
            result["text"],
            "boom\n\nLast assistant message before the run failed:\n\nSecond"
        );
        assert_eq!(result["messageId"], Value::Null);
        assert_eq!(result["turnItemId"], "err");

        let completed = json!({
            "messages": [],
            "turnItems": [
                {"id": "ti", "runId": "run:1", "type": "assistant_message", "text": "Done", "ordinal": 1, "messageId": "msg:done"}
            ],
            "providerTurns": [
                {"runAttemptId": "attempt:1", "ordinal": 1, "model": "other"}
            ]
        });
        let run = json!({
            "id": "run:1",
            "status": "completed",
            "activeAttemptId": "attempt:1",
            "modelSelection": {"model": "requested"}
        });
        let result = result_of_run(&completed, &run);
        assert_eq!(
            result["text"],
            "Requested model requested; the provider reported running other.\n\nDone"
        );
        assert_eq!(result["messageId"], "msg:done");
        assert_eq!(result["turnItemId"], "ti");

        let fallback = result_of_run(
            &json!({"messages": [], "turnItems": [], "providerTurns": []}),
            &json!({"id": "run:2", "status": "completed", "modelSelection": {"model": "m"}}),
        );
        assert_eq!(
            fallback["text"],
            "Child task completed without an assistant result."
        );
        let ended = result_of_run(
            &json!({"messages": [], "turnItems": [], "providerTurns": []}),
            &json!({"id": "run:3", "status": "cancelled", "modelSelection": {"model": "m"}}),
        );
        assert_eq!(ended["text"], "Child task ended with status cancelled.");
    }

    #[test]
    fn subagent_holds_completion_checks_active_or_delivery_state() {
        assert!(subagent_holds_completion(&json!({"status": "running"})));
        assert!(subagent_holds_completion(&json!({
            "status": "completed",
            "completionDelivery": {"state": "pending"}
        })));
        assert!(subagent_holds_completion(&json!({
            "status": "failed",
            "completionDelivery": {"state": "claimed"}
        })));
        assert!(!subagent_holds_completion(&json!({
            "status": "idle",
            "completionDelivery": {"state": "pending"}
        })));
        assert!(!subagent_holds_completion(&json!({
            "status": "completed",
            "completionDelivery": {"state": "delivered"}
        })));
    }

    #[test]
    fn delegated_task_progress_covers_working_waiting_and_result_available() {
        let working = delegated_task_progress(&json!({
            "runs": [{"id": "run:1", "status": "running"}],
            "messages": [],
            "subagents": [],
            "providerThreads": []
        }));
        assert_eq!(working["state"], "working");
        assert_eq!(working["resultRun"], Value::Null);
        assert_eq!(working["onlyAwaitsUserRun"], false);

        let waiting = delegated_task_progress(&json!({
            "runs": [{"id": "run:1", "status": "completed", "startedAt": "2026-01-01T00:00:00Z"}],
            "messages": [],
            "subagents": [{"status": "running"}],
            "providerThreads": []
        }));
        assert_eq!(waiting["state"], "waiting_for_children");
        assert_eq!(waiting["resultRun"]["id"], "run:1");

        let available = delegated_task_progress(&json!({
            "runs": [
                {"id": "run:1", "status": "completed", "startedAt": "2026-01-01T00:00:00Z", "ordinal": 1},
                {"id": "run:2", "status": "failed", "startedAt": "2026-01-01T00:01:00Z", "ordinal": 2}
            ],
            "messages": [],
            "subagents": [],
            "providerThreads": []
        }));
        assert_eq!(available["state"], "result_available");
        assert_eq!(available["resultRun"]["id"], "run:2");
        assert_eq!(available["onlyAwaitsUserRun"], false);

        let user_held = delegated_task_progress(&json!({
            "runs": [
                {"id": "run:global", "status": "completed", "startedAt": "2026-01-01T00:00:00Z", "ordinal": 1},
                {"id": "run:held", "status": "queued", "queueHeld": true, "startedAt": null, "ordinal": 2}
            ],
            "messages": [{"runId": "run:held", "createdBy": "user"}],
            "subagents": [],
            "providerThreads": []
        }));
        assert_eq!(user_held["state"], "working");
        assert_eq!(user_held["onlyAwaitsUserRun"], true);
    }

    #[test]
    fn end_orphaned_native_subagent_emits_only_active_provider_native_entities() {
        let projection = json!({
            "subagents": [{
                "id": "sub:1",
                "threadId": "thread:1",
                "runId": "run:1",
                "providerInstanceId": "provider:1",
                "driver": "claude",
                "origin": "provider_native",
                "status": "running"
            }],
            "nodes": [{"id": "sub:1", "status": "waiting"}],
            "turnItems": [{"id": "ti:1", "type": "subagent", "subagentId": "sub:1", "status": "pending"}]
        });
        let events = end_orphaned_native_subagent(
            &projection,
            "sub:1",
            "completed",
            None,
            Some(Some("finished")),
            "2026-01-02T00:00:00Z",
            &[],
            allocator(),
        )
        .unwrap();
        assert_eq!(events.len(), 3);
        assert_eq!(events[0]["type"], "subagent.updated");
        assert_eq!(events[0]["payload"]["result"], "finished");
        assert_eq!(events[1]["type"], "node.updated");
        assert_eq!(events[2]["type"], "turn-item.updated");
        assert_eq!(events[0]["runId"], "run:1");
        assert_eq!(events[0]["id"], "event-1");

        let non_native = json!({"subagents": [{"id": "sub:1", "origin": "agent"}], "nodes": [], "turnItems": []});
        let none = end_orphaned_native_subagent(
            &non_native,
            "sub:1",
            "failed",
            None,
            None,
            "2026-01-02T00:00:00Z",
            &[],
            allocator(),
        )
        .unwrap();
        assert!(none.is_empty());

        let already = vec![json!({"type": "subagent.updated", "payload": {"id": "sub:1"}})];
        let skipped = end_orphaned_native_subagent(
            &projection,
            "sub:1",
            "failed",
            Some("2026-01-01T00:00:00Z"),
            None,
            "2026-01-02T00:00:00Z",
            &already,
            allocator(),
        )
        .unwrap();
        assert_eq!(skipped.len(), 2);
        assert_eq!(skipped[0]["type"], "node.updated");
    }

    #[test]
    fn end_runless_root_turns_ends_root_nodes_items_and_provider_turns() {
        let projection = json!({
            "nodes": [
                {"id": "node:root", "kind": "root_turn", "runId": null, "status": "running"},
                {"id": "node:run", "kind": "root_turn", "runId": "run:1", "status": "running"}
            ],
            "turnItems": [
                {"id": "item:command", "nodeId": "node:root", "runId": null, "status": "running", "type": "command_execution"},
                {"id": "item:text", "nodeId": "node:root", "runId": null, "status": "running", "type": "assistant_message"},
                {"id": "item:done", "nodeId": "node:root", "runId": null, "status": "completed", "type": "assistant_message"}
            ],
            "providerTurns": [
                {"id": "turn:1", "nodeId": "node:root", "runAttemptId": null, "status": "running"},
                {"id": "turn:2", "nodeId": "node:root", "runAttemptId": "attempt:1", "status": "running"}
            ]
        });
        let events = end_runless_root_turns(
            "thread:1",
            "provider:1",
            &projection,
            "completed",
            None,
            "2026-01-02T00:00:00Z",
            &[],
            allocator(),
        )
        .unwrap();
        assert_eq!(events.len(), 4);
        let types: Vec<&str> = events
            .iter()
            .map(|event| event["type"].as_str().unwrap())
            .collect();
        assert_eq!(
            types,
            vec![
                "node.updated",
                "turn-item.updated",
                "turn-item.updated",
                "provider-turn.updated"
            ]
        );
        assert_eq!(events[1]["payload"]["status"], "failed");
        assert_eq!(events[2]["payload"]["status"], "completed");
        assert_eq!(events[2]["payload"]["streaming"], false);
        assert_eq!(events[0]["scope"], Value::Null);

        let finished = end_runless_root_turns(
            "thread:1",
            "provider:1",
            &json!({"nodes": [], "turnItems": [], "providerTurns": []}),
            "completed",
            Some("2026-01-01T00:00:00Z"),
            "2026-01-02T00:00:00Z",
            &[],
            allocator(),
        )
        .unwrap();
        assert!(finished.is_empty());
    }
}

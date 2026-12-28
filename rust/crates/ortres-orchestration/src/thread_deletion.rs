#![allow(dead_code)]

//! Port of `apps/server/src/orchestration-v2/ThreadDeletion.ts`: plan the events and pending
//! effects for `thread.delete` over JSON-shaped command and projection values.

use serde_json::{Map, Value, json};

#[derive(Debug, Clone, PartialEq)]
pub struct ThreadDeletionPlan {
    pub events: Vec<Value>,
    pub effects: Vec<Value>,
}

fn object_map(value: &Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map.clone(),
        _ => Map::new(),
    }
}

fn string_field(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn array_field(value: &Value, key: &str) -> Vec<Value> {
    match value.get(key) {
        Some(Value::Array(items)) => items.clone(),
        _ => Vec::new(),
    }
}

fn merged(base: &Value, updates: &[(&str, Value)]) -> Value {
    let mut map = object_map(base);
    for (key, value) in updates {
        map.insert((*key).to_string(), value.clone());
    }
    Value::Object(map)
}

fn event_map(kind: &str, thread_id: &str) -> Map<String, Value> {
    let mut event = Map::new();
    event.insert("type".to_string(), Value::String(kind.to_string()));
    event.insert("threadId".to_string(), Value::String(thread_id.to_string()));
    event
}

fn emit_event(
    mut event: Map<String, Value>,
    command_id: &str,
    allocate_event: &mut impl FnMut(&str, &str) -> Result<String, String>,
    events: &mut Vec<Value>,
    current_runs: &mut [Value],
    current_subagents: &mut [Value],
) -> Result<(), String> {
    let thread_id = event
        .get("threadId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let id = allocate_event(&thread_id, command_id)?;
    event.insert("id".to_string(), Value::String(id));
    let value = Value::Object(event);
    match value.get("type").and_then(Value::as_str) {
        Some("run.updated") => {
            let payload = value.get("payload").cloned().unwrap_or(Value::Null);
            let payload_id = payload
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_string);
            if let Some(payload_id) = payload_id {
                for run in current_runs.iter_mut() {
                    if run.get("id").and_then(Value::as_str) == Some(payload_id.as_str()) {
                        *run = payload.clone();
                    }
                }
            }
        }
        Some("subagent.updated") => {
            let payload = value.get("payload").cloned().unwrap_or(Value::Null);
            let payload_id = payload
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_string);
            if let Some(payload_id) = payload_id {
                for task in current_subagents.iter_mut() {
                    if task.get("id").and_then(Value::as_str) == Some(payload_id.as_str()) {
                        *task = payload.clone();
                    }
                }
            }
        }
        _ => {}
    }
    events.push(value);
    Ok(())
}

fn is_active_run_status(status: &str) -> bool {
    matches!(
        status,
        "preparing" | "queued" | "starting" | "running" | "waiting"
    )
}

fn find_by_id<'a>(items: &'a [Value], id: &str) -> Option<&'a Value> {
    items
        .iter()
        .find(|item| item.get("id").and_then(Value::as_str) == Some(id))
}

/// `planThreadDeletion`. `now` is copied into every timestamp field as given (a JSON string
/// or any `Into<Value>`); `allocate_event(threadId, commandId)` plays `idAllocator.allocate.event`.
pub fn plan_thread_deletion<F, N>(
    command: &Value,
    projection: &Value,
    attachment_ids: &[String],
    now: N,
    mut allocate_event: F,
) -> Result<ThreadDeletionPlan, String>
where
    F: FnMut(&str, &str) -> Result<String, String>,
    N: Into<Value>,
{
    let now: Value = now.into();
    let command_id = string_field(command, "commandId");
    let command_thread_id = string_field(command, "threadId");
    let mut events: Vec<Value> = Vec::new();
    let mut effects: Vec<Value> = Vec::new();
    let initial_runs = array_field(projection, "runs");
    let mut current_runs = initial_runs.clone();
    let mut current_subagents = array_field(projection, "subagents");

    let thread = projection
        .get("thread")
        .cloned()
        .unwrap_or(Value::Object(Map::new()));
    let thread_deleted_at = match thread.get("deletedAt") {
        Some(value) if !value.is_null() => value.clone(),
        _ => now.clone(),
    };
    let deleted_payload = merged(
        &thread,
        &[
            ("deletedAt", thread_deleted_at),
            ("titleRegeneration", Value::Null),
            ("updatedAt", now.clone()),
        ],
    );
    let mut deleted_event = event_map("thread.deleted", &command_thread_id);
    deleted_event.insert(
        "providerInstanceId".to_string(),
        thread
            .get("providerInstanceId")
            .cloned()
            .unwrap_or(Value::Null),
    );
    deleted_event.insert("occurredAt".to_string(), now.clone());
    deleted_event.insert("payload".to_string(), deleted_payload);
    emit_event(
        deleted_event,
        &command_id,
        &mut allocate_event,
        &mut events,
        &mut current_runs,
        &mut current_subagents,
    )?;

    let active_runs: Vec<Value> = initial_runs
        .iter()
        .filter(|run| {
            run.get("status")
                .and_then(Value::as_str)
                .is_some_and(is_active_run_status)
        })
        .cloned()
        .collect();
    for run in &active_runs {
        let payload = merged(
            run,
            &[
                ("status", Value::String("cancelled".to_string())),
                ("queuePosition", Value::Null),
                ("completedAt", now.clone()),
            ],
        );
        let mut event = event_map("run.updated", &command_thread_id);
        event.insert(
            "runId".to_string(),
            run.get("id").cloned().unwrap_or(Value::Null),
        );
        event.insert(
            "providerInstanceId".to_string(),
            run.get("providerInstanceId")
                .cloned()
                .unwrap_or(Value::Null),
        );
        event.insert("occurredAt".to_string(), now.clone());
        event.insert("payload".to_string(), payload);
        emit_event(
            event,
            &command_id,
            &mut allocate_event,
            &mut events,
            &mut current_runs,
            &mut current_subagents,
        )?;
    }

    for attempt in array_field(projection, "attempts") {
        let run_id = attempt
            .get("runId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let Some(run) = find_by_id(&active_runs, &run_id) else {
            continue;
        };
        let status = attempt.get("status").and_then(Value::as_str).unwrap_or("");
        if status != "pending" && status != "running" {
            continue;
        }
        let payload = merged(
            &attempt,
            &[
                ("status", Value::String("cancelled".to_string())),
                ("completedAt", now.clone()),
            ],
        );
        let mut event = event_map("run-attempt.updated", &command_thread_id);
        event.insert(
            "runId".to_string(),
            attempt.get("runId").cloned().unwrap_or(Value::Null),
        );
        event.insert(
            "nodeId".to_string(),
            attempt.get("rootNodeId").cloned().unwrap_or(Value::Null),
        );
        event.insert(
            "providerInstanceId".to_string(),
            run.get("providerInstanceId")
                .cloned()
                .unwrap_or(Value::Null),
        );
        event.insert("occurredAt".to_string(), now.clone());
        event.insert("payload".to_string(), payload);
        emit_event(
            event,
            &command_id,
            &mut allocate_event,
            &mut events,
            &mut current_runs,
            &mut current_subagents,
        )?;
    }

    for node in array_field(projection, "nodes") {
        let run = match node.get("runId") {
            Some(Value::Null) | None => None,
            Some(value) => value.as_str().and_then(|id| find_by_id(&active_runs, id)),
        };
        let Some(run) = run else {
            continue;
        };
        let status = node.get("status").and_then(Value::as_str).unwrap_or("");
        if !matches!(status, "pending" | "running" | "waiting") {
            continue;
        }
        let payload = merged(
            &node,
            &[
                ("status", Value::String("cancelled".to_string())),
                ("completedAt", now.clone()),
            ],
        );
        let mut event = event_map("node.updated", &command_thread_id);
        event.insert(
            "runId".to_string(),
            run.get("id").cloned().unwrap_or(Value::Null),
        );
        event.insert(
            "nodeId".to_string(),
            node.get("id").cloned().unwrap_or(Value::Null),
        );
        event.insert(
            "providerInstanceId".to_string(),
            run.get("providerInstanceId")
                .cloned()
                .unwrap_or(Value::Null),
        );
        event.insert("occurredAt".to_string(), now.clone());
        event.insert("payload".to_string(), payload);
        emit_event(
            event,
            &command_id,
            &mut allocate_event,
            &mut events,
            &mut current_runs,
            &mut current_subagents,
        )?;
    }

    for request in array_field(projection, "runtimeRequests") {
        if request.get("status").and_then(Value::as_str) != Some("pending") {
            continue;
        }
        let payload = merged(
            &request,
            &[
                ("status", Value::String("cancelled".to_string())),
                (
                    "responseCapability",
                    json!({"type": "not_resumable", "reason": "The thread was deleted."}),
                ),
                ("resolvedAt", now.clone()),
            ],
        );
        let mut event = event_map("runtime-request.updated", &command_thread_id);
        event.insert(
            "nodeId".to_string(),
            request.get("nodeId").cloned().unwrap_or(Value::Null),
        );
        event.insert("occurredAt".to_string(), now.clone());
        event.insert("payload".to_string(), payload);
        emit_event(
            event,
            &command_id,
            &mut allocate_event,
            &mut events,
            &mut current_runs,
            &mut current_subagents,
        )?;
    }

    let mut cohort_run_ids: Vec<String> = Vec::new();
    for run in &current_runs {
        if run.get("delegatedCompletion").is_some()
            && let Some(id) = run.get("id").and_then(Value::as_str)
            && !cohort_run_ids.iter().any(|existing| existing == id)
        {
            cohort_run_ids.push(id.to_string());
        }
    }
    for task in &current_subagents {
        if task.get("origin").and_then(Value::as_str) != Some("app_owned") {
            continue;
        }
        if let Some(id) = task.get("runId").and_then(Value::as_str)
            && !cohort_run_ids.iter().any(|existing| existing == id)
        {
            cohort_run_ids.push(id.to_string());
        }
    }
    for parent_run_id in &cohort_run_ids {
        let Some(parent_run) = current_runs
            .iter()
            .find(|run| run.get("id").and_then(Value::as_str) == Some(parent_run_id.as_str()))
            .cloned()
        else {
            continue;
        };
        let next_generation = parent_run
            .get("delegatedCompletion")
            .and_then(|cohort| cohort.get("nextGeneration"))
            .filter(|value| !value.is_null())
            .cloned()
            .unwrap_or_else(|| Value::Number(1.into()));
        let tasks: Vec<Value> = current_subagents
            .iter()
            .filter(|task| {
                task.get("origin").and_then(Value::as_str) == Some("app_owned")
                    && task.get("runId").and_then(Value::as_str) == Some(parent_run_id.as_str())
            })
            .cloned()
            .collect();
        let payload = merged(
            &parent_run,
            &[(
                "delegatedCompletion",
                json!({
                    "disposition": "disposed",
                    "nextGeneration": next_generation,
                    "delivery": null
                }),
            )],
        );
        let parent_thread_id = string_field(&parent_run, "threadId");
        let mut event = event_map("run.updated", &parent_thread_id);
        event.insert(
            "runId".to_string(),
            parent_run.get("id").cloned().unwrap_or(Value::Null),
        );
        if let Some(root_node_id) = parent_run.get("rootNodeId")
            && !root_node_id.is_null()
        {
            event.insert("nodeId".to_string(), root_node_id.clone());
        }
        event.insert(
            "providerInstanceId".to_string(),
            parent_run
                .get("providerInstanceId")
                .cloned()
                .unwrap_or(Value::Null),
        );
        event.insert("occurredAt".to_string(), now.clone());
        event.insert("payload".to_string(), payload);
        emit_event(
            event,
            &command_id,
            &mut allocate_event,
            &mut events,
            &mut current_runs,
            &mut current_subagents,
        )?;
        for task in &tasks {
            let delivery_state = task
                .get("completionDelivery")
                .and_then(|delivery| delivery.get("state"))
                .and_then(Value::as_str);
            if matches!(
                delivery_state,
                Some("acknowledged" | "delivered" | "disposed")
            ) {
                continue;
            }
            let payload = merged(
                task,
                &[
                    (
                        "completionDelivery",
                        json!({"state": "disposed", "observedByRunId": null}),
                    ),
                    ("updatedAt", now.clone()),
                ],
            );
            let mut event = event_map("subagent.updated", &parent_thread_id);
            if let Some(run_id) = task.get("runId")
                && !run_id.is_null()
            {
                event.insert("runId".to_string(), run_id.clone());
            }
            event.insert(
                "nodeId".to_string(),
                task.get("id").cloned().unwrap_or(Value::Null),
            );
            event.insert(
                "driver".to_string(),
                task.get("driver").cloned().unwrap_or(Value::Null),
            );
            event.insert(
                "providerInstanceId".to_string(),
                task.get("providerInstanceId")
                    .cloned()
                    .unwrap_or(Value::Null),
            );
            event.insert("occurredAt".to_string(), now.clone());
            event.insert("payload".to_string(), payload);
            emit_event(
                event,
                &command_id,
                &mut allocate_event,
                &mut events,
                &mut current_runs,
                &mut current_subagents,
            )?;
        }
    }

    for session in array_field(projection, "providerSessions") {
        let session_id = string_field(&session, "id");
        let mut event = event_map("provider-session.detached", &command_thread_id);
        event.insert(
            "driver".to_string(),
            session.get("driver").cloned().unwrap_or(Value::Null),
        );
        event.insert(
            "providerInstanceId".to_string(),
            session
                .get("providerInstanceId")
                .cloned()
                .unwrap_or(Value::Null),
        );
        event.insert("occurredAt".to_string(), now.clone());
        event.insert(
            "payload".to_string(),
            json!({
                "providerSessionId": session_id,
                "detachedAt": now,
                "reason": "Thread deleted."
            }),
        );
        emit_event(
            event,
            &command_id,
            &mut allocate_event,
            &mut events,
            &mut current_runs,
            &mut current_subagents,
        )?;
        effects.push(json!({
            "id": format!("effect:{command_id}:provider-session.detach:{session_id}"),
            "commandId": command_id,
            "threadId": command_thread_id,
            "request": {
                "type": "provider-session.detach",
                "providerSessionId": session_id,
                "detail": "Thread deleted.",
                "revokeMcpCredential": true
            }
        }));
    }
    if command.get("deleteProviderHistory") == Some(&Value::Bool(true)) {
        // After the detaches above, so the provider has let go of each thread it deletes.
        let mut queued: Vec<String> = Vec::new();
        for provider_thread in array_field(projection, "providerThreads") {
            let Some(native_ref) = provider_thread.get("nativeThreadRef") else {
                continue;
            };
            let Some(native_id) = native_ref.get("nativeId").and_then(Value::as_str) else {
                continue;
            };
            // Only an id the provider confirmed: a guessed one could name another conversation.
            if native_ref.get("strength").and_then(Value::as_str) != Some("strong") {
                continue;
            }
            let instance_id = string_field(&provider_thread, "providerInstanceId");
            let key = format!("{instance_id}/{native_id}");
            if queued.contains(&key) {
                continue;
            }
            effects.push(json!({
                "id": format!("effect:{command_id}:provider-thread.delete-native:{key}"),
                "commandId": command_id,
                "threadId": command_thread_id,
                "request": {
                    "type": "provider-thread.delete-native",
                    "providerInstanceId": instance_id,
                    "nativeThreadId": native_id
                }
            }));
            queued.push(key);
        }
    }
    effects.push(json!({
        "id": format!("effect:{command_id}:scheduled-tasks.cleanup"),
        "commandId": command_id,
        "threadId": command_thread_id,
        "request": {"type": "scheduled-tasks.cleanup"}
    }));
    effects.push(json!({
        "id": format!("effect:{command_id}:terminal.cleanup"),
        "commandId": command_id,
        "threadId": command_thread_id,
        "request": {"type": "terminal.cleanup"}
    }));
    effects.push(json!({
        "id": format!("effect:{command_id}:preview.cleanup"),
        "commandId": command_id,
        "threadId": command_thread_id,
        "request": {"type": "preview.cleanup"}
    }));
    let mut unique_attachment_ids: Vec<String> = Vec::new();
    for id in attachment_ids {
        if !unique_attachment_ids.contains(id) {
            unique_attachment_ids.push(id.clone());
        }
    }
    if !unique_attachment_ids.is_empty() {
        effects.push(json!({
            "id": format!("effect:{command_id}:attachment.cleanup"),
            "commandId": command_id,
            "threadId": command_thread_id,
            "request": {
                "type": "attachment.cleanup",
                "attachmentIds": unique_attachment_ids
            }
        }));
    }

    Ok(ThreadDeletionPlan { events, effects })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    const CREATED_AT: &str = "2026-09-01T00:00:00.000Z";
    const DELETED_AT: &str = "2026-09-04T00:00:00.000Z";

    fn make_projection() -> Value {
        let statuses = [
            "preparing",
            "queued",
            "starting",
            "running",
            "waiting",
            "completed",
        ];
        let runs: Vec<Value> = statuses
            .iter()
            .enumerate()
            .map(|(index, status)| {
                json!({
                    "id": format!("run:delete-plan:{status}"),
                    "threadId": "thread:delete-plan",
                    "ordinal": index + 1,
                    "providerInstanceId": "codex",
                    "modelSelection": {"instanceId": "codex", "model": "gpt-5.4"},
                    "providerThreadId": "provider-thread:delete-plan",
                    "userMessageId": format!("message:delete-plan:{status}"),
                    "rootNodeId": format!("node:delete-plan:{status}"),
                    "activeAttemptId": format!("attempt:delete-plan:{status}"),
                    "status": status,
                    "queuePosition": if *status == "queued" { json!(1) } else { Value::Null },
                    "requestedAt": CREATED_AT,
                    "startedAt": CREATED_AT,
                    "completedAt": if *status == "completed" { json!(CREATED_AT) } else { Value::Null },
                    "checkpointId": null,
                    "contextHandoffId": null
                })
            })
            .collect();
        let attempts: Vec<Value> = runs
            .iter()
            .map(|run| {
                json!({
                    "id": run["activeAttemptId"],
                    "runId": run["id"],
                    "attemptOrdinal": 1,
                    "rootNodeId": run["rootNodeId"],
                    "providerInstanceId": "codex",
                    "providerThreadId": "provider-thread:delete-plan",
                    "providerTurnId": null,
                    "reason": "initial",
                    "status": if run["status"] == "completed" { "completed" } else { "running" },
                    "startedAt": CREATED_AT,
                    "completedAt": run["completedAt"]
                })
            })
            .collect();
        let nodes: Vec<Value> = runs
            .iter()
            .map(|run| {
                json!({
                    "id": run["rootNodeId"],
                    "threadId": "thread:delete-plan",
                    "runId": run["id"],
                    "parentNodeId": null,
                    "rootNodeId": run["rootNodeId"],
                    "kind": "root_turn",
                    "status": if run["status"] == "completed" { "completed" } else { "waiting" },
                    "countsForRun": true,
                    "providerThreadId": "provider-thread:delete-plan",
                    "providerTurnId": null,
                    "nativeItemRef": null,
                    "runtimeRequestId": null,
                    "checkpointScopeId": null,
                    "startedAt": CREATED_AT,
                    "completedAt": run["completedAt"]
                })
            })
            .collect();
        let runtime_requests: Vec<Value> = ["pending", "resolved"]
            .iter()
            .map(|status| {
                json!({
                    "id": format!("request:delete-plan:{status}"),
                    "nodeId": runs[3]["rootNodeId"],
                    "providerTurnId": null,
                    "nativeRequestRef": null,
                    "kind": "user_input",
                    "status": if *status == "pending" { "pending" } else { "resolved" },
                    "responseCapability": {"type": "message"},
                    "createdAt": CREATED_AT,
                    "resolvedAt": if *status == "resolved" { json!(CREATED_AT) } else { Value::Null }
                })
            })
            .collect();
        json!({
            "thread": {
                "id": "thread:delete-plan",
                "createdBy": "user",
                "creationSource": "web",
                "projectId": "project:delete-plan",
                "title": "Delete the thread",
                "providerInstanceId": "codex",
                "modelSelection": {"instanceId": "codex", "model": "gpt-5.4"},
                "runtimeMode": "full-access",
                "interactionMode": "default",
                "branch": "feature",
                "worktreePath": "/workspace/feature",
                "activeProviderThreadId": null,
                "lineage": {"parentThreadId": null, "relationshipToParent": null, "rootThreadId": "thread:delete-plan"},
                "forkedFrom": null,
                "createdAt": CREATED_AT,
                "updatedAt": CREATED_AT,
                "archivedAt": null,
                "settledOverride": null,
                "settledAt": null,
                "lastVisitedAt": null,
                "deletedAt": null
            },
            "runs": runs,
            "attempts": attempts,
            "nodes": nodes,
            "runtimeRequests": runtime_requests,
            "subagents": [],
            "providerSessions": [],
            "messages": []
        })
    }

    fn allocator() -> impl FnMut(&str, &str) -> Result<String, String> {
        let mut counter = 0_usize;
        move |_thread_id: &str, _command_id: &str| {
            counter += 1;
            Ok(format!("event:test:{counter}"))
        }
    }

    fn replace_in_array(projection: &mut Value, key: &str, payload: &Value) {
        let Some(items) = projection.get_mut(key).and_then(Value::as_array_mut) else {
            return;
        };
        let payload_id = payload.get("id").and_then(Value::as_str).unwrap_or("");
        for item in items.iter_mut() {
            if item.get("id").and_then(Value::as_str) == Some(payload_id) {
                *item = payload.clone();
            }
        }
    }

    fn apply_events(mut projection: Value, events: &[Value]) -> Value {
        for event in events {
            let kind = event.get("type").and_then(Value::as_str).unwrap_or("");
            let payload = event.get("payload").cloned().unwrap_or(Value::Null);
            match kind {
                "thread.deleted" => {
                    if let Some(map) = projection.as_object_mut() {
                        map.insert("thread".to_string(), payload);
                    }
                }
                "run.updated" => replace_in_array(&mut projection, "runs", &payload),
                "run-attempt.updated" => replace_in_array(&mut projection, "attempts", &payload),
                "node.updated" => replace_in_array(&mut projection, "nodes", &payload),
                "runtime-request.updated" => {
                    replace_in_array(&mut projection, "runtimeRequests", &payload);
                }
                "subagent.updated" => replace_in_array(&mut projection, "subagents", &payload),
                "provider-session.detached" => {
                    let session_id = payload
                        .get("providerSessionId")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    if let Some(items) = projection
                        .get_mut("providerSessions")
                        .and_then(Value::as_array_mut)
                    {
                        items.retain(|session| {
                            session.get("id").and_then(Value::as_str) != Some(session_id.as_str())
                        });
                    }
                }
                _ => {}
            }
        }
        projection
    }

    #[test]
    fn cancels_active_work_without_reviving_a_run_while_disposing_delegated_completion() {
        let command = json!({
            "type": "thread.delete",
            "commandId": "command:delete-plan",
            "threadId": "thread:delete-plan"
        });
        let base = make_projection();
        let parent_run = base["runs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|run| run["status"] == "running")
            .unwrap()
            .clone();
        let queued_run = base["runs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|run| run["status"] == "queued")
            .unwrap()
            .clone();
        let parent_run_id = parent_run["id"].as_str().unwrap().to_string();
        let queued_run_id = queued_run["id"].as_str().unwrap().to_string();
        let task_id = "task:delete-plan";
        let mut projection = base.clone();
        for run in projection["runs"].as_array_mut().unwrap() {
            if run["id"] == parent_run["id"] {
                run["delegatedCompletion"] = json!({
                    "disposition": "open",
                    "nextGeneration": 3,
                    "delivery": {
                        "generation": 2,
                        "messageId": queued_run["userMessageId"],
                        "taskIds": [task_id]
                    }
                });
            }
        }
        projection["subagents"] = json!([{
            "id": task_id,
            "threadId": "thread:delete-plan",
            "runId": parent_run["id"],
            "parentNodeId": parent_run["rootNodeId"],
            "origin": "app_owned",
            "createdBy": "agent",
            "driver": "codex",
            "providerInstanceId": "codex",
            "providerThreadId": null,
            "childThreadId": null,
            "nativeTaskRef": null,
            "prompt": "Inspect the project",
            "title": null,
            "model": null,
            "completionDelivery": {"state": "claimed", "observedByRunId": null},
            "status": "completed",
            "result": "done",
            "startedAt": CREATED_AT,
            "completedAt": CREATED_AT,
            "updatedAt": CREATED_AT
        }]);
        let attachment_ids: Vec<String> = projection["messages"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|message| {
                message["attachments"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|attachment| attachment["id"].as_str().unwrap().to_string())
                    .collect::<Vec<_>>()
            })
            .collect();
        let plan = plan_thread_deletion(
            &command,
            &projection,
            &attachment_ids,
            DELETED_AT,
            allocator(),
        )
        .unwrap();
        let deleted = apply_events(projection.clone(), &plan.events);
        assert_eq!(deleted["thread"]["deletedAt"], json!(DELETED_AT));
        assert_eq!(
            deleted["thread"]["worktreePath"],
            json!("/workspace/feature")
        );
        assert!(projection["thread"]["deletedAt"].is_null());
        for run in deleted["runs"].as_array().unwrap() {
            let id = run["id"].as_str().unwrap();
            if id.ends_with(":completed") {
                assert_eq!(run["status"], json!("completed"));
                assert_eq!(run["completedAt"], json!(CREATED_AT));
            } else {
                assert_eq!(run["status"], json!("cancelled"));
                assert_eq!(run["completedAt"], json!(DELETED_AT));
            }
        }
        for attempt in deleted["attempts"].as_array().unwrap() {
            let run_id = attempt["runId"].as_str().unwrap();
            assert_eq!(
                attempt["status"],
                json!(if run_id.ends_with(":completed") {
                    "completed"
                } else {
                    "cancelled"
                })
            );
        }
        for node in deleted["nodes"].as_array().unwrap() {
            let run_id = node["runId"].as_str().unwrap();
            assert_eq!(
                node["status"],
                json!(if run_id.ends_with(":completed") {
                    "completed"
                } else {
                    "cancelled"
                })
            );
        }
        let pending = deleted["runtimeRequests"]
            .as_array()
            .unwrap()
            .iter()
            .find(|request| request["id"].as_str().unwrap().ends_with(":pending"))
            .unwrap();
        assert_eq!(pending["status"], json!("cancelled"));
        assert_eq!(
            pending["responseCapability"],
            json!({"type": "not_resumable", "reason": "The thread was deleted."})
        );
        assert_eq!(
            deleted["runtimeRequests"][1],
            projection["runtimeRequests"][1]
        );
        let parent_after = deleted["runs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|run| run["id"] == parent_run["id"])
            .unwrap();
        assert_eq!(
            parent_after["delegatedCompletion"],
            json!({"disposition": "disposed", "nextGeneration": 3, "delivery": null})
        );
        let task_after = &deleted["subagents"][0];
        assert_eq!(task_after["completionDelivery"]["state"], json!("disposed"));
        let queued_run_updates: Vec<&Value> = plan
            .events
            .iter()
            .filter(|event| {
                event["type"] == "run.updated" && event["payload"]["id"] == queued_run["id"]
            })
            .collect();
        assert_eq!(queued_run_updates.len(), 1);
        let _ = (parent_run_id, queued_run_id);
    }

    #[test]
    fn queues_provider_and_resource_cleanup_and_preserves_earlier_deletion_timestamp() {
        let command = json!({
            "type": "thread.delete",
            "commandId": "command:delete-plan",
            "threadId": "thread:delete-plan"
        });
        let base = make_projection();
        let mut projection = base.clone();
        projection["thread"]["deletedAt"] = json!(CREATED_AT);
        let provider_sessions: Vec<Value> = ["running", "stopped", "error"]
            .iter()
            .map(|status| {
                json!({
                    "id": format!("session:delete-plan:{status}"),
                    "driver": "codex",
                    "providerInstanceId": "codex",
                    "status": status,
                    "cwd": "/workspace/feature",
                    "model": null,
                    "capabilities": {},
                    "createdAt": CREATED_AT,
                    "updatedAt": CREATED_AT,
                    "lastError": null
                })
            })
            .collect();
        projection["providerSessions"] = Value::Array(provider_sessions);
        projection["messages"] = Value::Array(
            [0, 1]
                .iter()
                .map(|index| {
                    json!({
                        "id": format!("message:attachment:{index}"),
                        "threadId": "thread:delete-plan",
                        "createdBy": "user",
                        "creationSource": "web",
                        "runId": null,
                        "nodeId": null,
                        "role": "user",
                        "text": "Inspect this file",
                        "attachments": [{
                            "type": "file",
                            "id": "shared_file",
                            "name": "input.txt",
                            "mimeType": "text/plain",
                            "sizeBytes": 10
                        }],
                        "streaming": false,
                        "createdAt": CREATED_AT,
                        "updatedAt": CREATED_AT
                    })
                })
                .collect(),
        );
        let attachment_ids: Vec<String> = projection["messages"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|message| {
                message["attachments"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|attachment| attachment["id"].as_str().unwrap().to_string())
                    .collect::<Vec<_>>()
            })
            .collect();
        let plan = plan_thread_deletion(
            &command,
            &projection,
            &attachment_ids,
            DELETED_AT,
            allocator(),
        )
        .unwrap();
        let deleted = apply_events(projection.clone(), &plan.events);
        assert_eq!(deleted["thread"]["deletedAt"], json!(CREATED_AT));
        assert_eq!(deleted["providerSessions"], json!([]));
        let requests: Vec<Value> = plan
            .effects
            .iter()
            .map(|effect| effect["request"].clone())
            .collect();
        assert_eq!(
            requests,
            vec![
                json!({
                    "type": "provider-session.detach",
                    "providerSessionId": "session:delete-plan:running",
                    "detail": "Thread deleted.",
                    "revokeMcpCredential": true
                }),
                json!({
                    "type": "provider-session.detach",
                    "providerSessionId": "session:delete-plan:stopped",
                    "detail": "Thread deleted.",
                    "revokeMcpCredential": true
                }),
                json!({
                    "type": "provider-session.detach",
                    "providerSessionId": "session:delete-plan:error",
                    "detail": "Thread deleted.",
                    "revokeMcpCredential": true
                }),
                json!({"type": "scheduled-tasks.cleanup"}),
                json!({"type": "terminal.cleanup"}),
                json!({"type": "preview.cleanup"}),
                json!({"type": "attachment.cleanup", "attachmentIds": ["shared_file"]})
            ]
        );
        let _ = base;
    }

    #[test]
    fn deletes_the_providers_own_copies_only_when_asked_and_only_confirmed_ones() {
        let provider_thread = |id: &str, native_thread_ref: Value| {
            json!({
                "id": id,
                "driver": "codex",
                "providerInstanceId": "codex",
                "nativeThreadRef": native_thread_ref
            })
        };
        let native = |id: &str, strength: &str| json!({"driver": "codex", "nativeId": id, "strength": strength});
        let mut projection = make_projection();
        projection["providerThreads"] = json!([
            provider_thread("provider-thread:a", native("native-a", "strong")),
            // A replacement session for the same conversation names the same native thread.
            provider_thread("provider-thread:b", native("native-a", "strong")),
            provider_thread("provider-thread:guess", native("native-g", "weak")),
            provider_thread("provider-thread:none", Value::Null),
        ]);
        let delete_native = |delete_provider_history: Option<bool>| -> Vec<Value> {
            let mut command = json!({
                "type": "thread.delete",
                "commandId": "command:delete-plan",
                "threadId": "thread:delete-plan"
            });
            if let Some(asked) = delete_provider_history {
                command["deleteProviderHistory"] = json!(asked);
            }
            let plan =
                plan_thread_deletion(&command, &projection, &[], DELETED_AT, allocator()).unwrap();
            let requests = plan.effects.iter().map(|effect| effect["request"].clone());
            requests
                .filter(|request| request["type"] == "provider-thread.delete-native")
                .collect()
        };

        assert_eq!(delete_native(None), Vec::<Value>::new());
        assert_eq!(
            delete_native(Some(true)),
            [json!({
                "type": "provider-thread.delete-native",
                "providerInstanceId": "codex",
                "nativeThreadId": "native-a"
            })]
        );
    }
}

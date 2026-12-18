#![allow(dead_code)]

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use super::thread_history_turn_starts::{
    is_retained_dependency, local_turn_items_for_visible_window, messages_for_bounded_projection,
    pending_request_ids_of, retained_interrupt_request_turn_items, select_recent_timeline_window,
};
use super::{
    BoundedProjectionResult, HistoryRow, TEAM_SESSION_HISTORY_PAGE_POLICY,
    THREAD_HISTORY_PAGE_POLICY, ThreadHistoryPagePolicy, bytes_of_json,
    projected_row_bounded_snapshot_encoded_bytes, renumber_positions,
};

const TEAM_SESSION_THREAD_TAG: &str = "agents-team-session";

fn js_string(value: Option<&Value>) -> String {
    match value {
        None => "undefined".to_owned(),
        Some(Value::Null) => "null".to_owned(),
        Some(Value::String(value)) => value.clone(),
        Some(Value::Bool(value)) => value.to_string(),
        Some(Value::Number(value)) => value.to_string(),
        Some(Value::Array(values)) => values
            .iter()
            .map(|value| match value {
                Value::Null => String::new(),
                other => js_string(Some(other)),
            })
            .collect::<Vec<_>>()
            .join(","),
        Some(Value::Object(_)) => "[object Object]".to_owned(),
    }
}

fn ordinal_of(value: &Value) -> Option<i64> {
    let ordinal = value.get("ordinal")?;
    if let Some(integer) = ordinal.as_i64() {
        return Some(integer);
    }
    if let Some(integer) = ordinal.as_u64() {
        return i64::try_from(integer).ok();
    }
    let float = ordinal.as_f64()?;
    (float.is_finite()
        && float.fract() == 0.0
        && float >= i64::MIN as f64
        && float <= i64::MAX as f64)
        .then_some(float as i64)
}

pub fn compute_latest_local_turn_ordinal(turn_items: &[Value]) -> Option<i64> {
    let mut latest: Option<i64> = None;
    for item in turn_items {
        let Some(ordinal) = ordinal_of(item) else {
            continue;
        };
        if latest.is_none_or(|latest| ordinal > latest) {
            latest = Some(ordinal);
        }
    }
    latest
}

pub fn bounded_timeline_encoded_bytes(input: &Value) -> usize {
    let mut total = 0usize;
    if let Some(rows) = input.get("visibleTurnItems").and_then(Value::as_array) {
        for row in rows {
            total = total.saturating_add(bytes_of_json(row));
        }
    }
    if let Some(items) = input.get("turnItems").and_then(Value::as_array) {
        for item in items {
            total = total.saturating_add(bytes_of_json(item));
        }
    }
    total
}

fn array_of<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

pub fn build_bounded_thread_projection(
    projection: &Value,
    snapshot_sequence: i64,
    policy: Option<&ThreadHistoryPagePolicy>,
) -> BoundedProjectionResult {
    let thread = projection.get("thread").cloned().unwrap_or(Value::Null);
    let tags = array_of(&thread, "tags");
    let is_team_session = tags
        .iter()
        .any(|tag| tag.as_str() == Some(TEAM_SESSION_THREAD_TAG));
    let policy = policy.cloned().unwrap_or(if is_team_session {
        TEAM_SESSION_HISTORY_PAGE_POLICY
    } else {
        THREAD_HISTORY_PAGE_POLICY
    });
    let thread_id = js_string(thread.get("id"));
    let runs = array_of(projection, "runs");
    let mut run_ordinals: HashMap<String, i64> = HashMap::new();
    for run in runs {
        if let Some(ordinal) = ordinal_of(run) {
            run_ordinals.insert(js_string(run.get("id")), ordinal);
        }
    }
    let plans_source = array_of(projection, "plans");
    let mut latest_todo_list: Option<&Value> = None;
    let mut latest_todo_list_ordinal = -1i64;
    for plan in plans_source {
        let ordinal = plan
            .get("runId")
            .filter(|value| !value.is_null())
            .and_then(|run_id| run_ordinals.get(&js_string(Some(run_id))).copied());
        if plan.get("kind").and_then(Value::as_str) == Some("todo_list")
            && plan.get("status").and_then(Value::as_str) != Some("superseded")
            && ordinal.is_some_and(|ordinal| ordinal >= latest_todo_list_ordinal)
        {
            latest_todo_list = Some(plan);
            latest_todo_list_ordinal = ordinal.unwrap_or(-1);
        }
    }
    let latest_todo_list_id = latest_todo_list.map(|plan| js_string(plan.get("id")));

    let mut control_projection = projection.clone();
    if let Some(object) = control_projection.as_object_mut() {
        let context_handoffs = array_of(projection, "contextHandoffs");
        let control_handoffs: Vec<Value> = context_handoffs
            .iter()
            .filter(|handoff| {
                matches!(
                    handoff.get("status").and_then(Value::as_str),
                    Some("pending" | "ready")
                )
            })
            .cloned()
            .collect();
        object.insert("contextHandoffs".to_owned(), Value::Array(control_handoffs));
        let control_plans: Vec<Value> = plans_source
            .iter()
            .filter(|plan| {
                plan.get("status").and_then(Value::as_str) == Some("active")
                    || latest_todo_list_id.as_deref() == Some(&js_string(plan.get("id")))
            })
            .cloned()
            .collect();
        object.insert("plans".to_owned(), Value::Array(control_plans));
    }

    let projection_turn_items = array_of(projection, "turnItems");
    let latest_local_turn_ordinal = compute_latest_local_turn_ordinal(projection_turn_items);

    let pending_request_ids = pending_request_ids_of(&control_projection);
    let dependency_reserve: usize = array_of(&control_projection, "turnItems")
        .iter()
        .filter(|item| is_retained_dependency(item, &pending_request_ids))
        .map(bytes_of_json)
        .sum();

    let mut control_for_bytes = control_projection.clone();
    if let Some(object) = control_for_bytes.as_object_mut() {
        object.insert("messages".to_owned(), Value::Array(Vec::new()));
        object.insert("turnItems".to_owned(), Value::Array(Vec::new()));
        object.insert("visibleTurnItems".to_owned(), Value::Array(Vec::new()));
    }
    let control_bytes = bytes_of_json(&control_for_bytes);
    let policy_max_bytes = policy.max_encoded_bytes as i64;
    let dependency_reserve_i64 = dependency_reserve as i64;
    let control_bytes_i64 = control_bytes as i64;
    let window_budget = std::cmp::max(
        std::cmp::max(policy_max_bytes / 2 - dependency_reserve_i64, 0),
        policy_max_bytes - dependency_reserve_i64 - control_bytes_i64 - 1024,
    );
    let mut window_policy = policy;
    window_policy.max_encoded_bytes = window_budget.max(0) as usize;

    let visible_source = array_of(&control_projection, "visibleTurnItems");
    let window_items: Vec<HistoryRow> = visible_source
        .iter()
        .filter_map(|row| serde_json::from_value::<HistoryRow>(row.clone()).ok())
        .collect();
    let projected_row_cost = |row: &HistoryRow| -> usize {
        serde_json::to_value(row).map_or(0, |value| {
            projected_row_bounded_snapshot_encoded_bytes(&value, &thread_id)
        })
    };
    let window = select_recent_timeline_window(
        &window_items,
        snapshot_sequence,
        Some(&window_policy),
        Some(&projected_row_cost),
    );
    let visible_turn_items_rows = renumber_positions(&window.items);
    let visible_turn_items: Vec<Value> = visible_turn_items_rows
        .iter()
        .map(|row| serde_json::to_value(row).unwrap_or(Value::Null))
        .collect();
    let window_turn_items =
        local_turn_items_for_visible_window(&control_projection, &visible_turn_items_rows);
    let dependency_turn_items =
        retained_interrupt_request_turn_items(&control_projection, &visible_turn_items_rows);
    let mut turn_item_entries: Vec<(String, Value)> = Vec::new();
    for item in window_turn_items.iter().chain(dependency_turn_items.iter()) {
        let key = js_string(item.get("id"));
        if let Some(existing) = turn_item_entries
            .iter_mut()
            .find(|(existing_key, _)| existing_key == &key)
        {
            existing.1 = item.clone();
        } else {
            turn_item_entries.push((key, item.clone()));
        }
    }
    let turn_items: Vec<Value> = turn_item_entries
        .into_iter()
        .map(|(_, item)| item)
        .collect();

    let mut visible_plan_ids: HashSet<String> = HashSet::new();
    let mut visible_handoff_ids: HashSet<String> = HashSet::new();
    for item in &turn_items {
        match item.get("type").and_then(Value::as_str) {
            Some("proposed_plan" | "todo_list") => {
                visible_plan_ids.insert(js_string(item.get("planId")));
            }
            Some("handoff") => {
                visible_handoff_ids.insert(js_string(item.get("contextHandoffId")));
            }
            _ => {}
        }
    }

    let plans: Vec<Value> = plans_source
        .iter()
        .filter(|plan| {
            plan.get("status").and_then(Value::as_str) == Some("active")
                || latest_todo_list_id.as_deref() == Some(&js_string(plan.get("id")))
                || visible_plan_ids.contains(&js_string(plan.get("id")))
        })
        .map(|plan| {
            let id = js_string(plan.get("id"));
            if plan.get("status").and_then(Value::as_str) == Some("active")
                || latest_todo_list_id.as_deref() == Some(&id)
            {
                return plan.clone();
            }
            let mut projected = plan.clone();
            if let Some(object) = projected.as_object_mut() {
                if plan.get("kind").and_then(Value::as_str) == Some("proposed_plan") {
                    object.insert("markdown".to_owned(), Value::String(String::new()));
                } else {
                    object.remove("explanation");
                }
                object.insert("detailInTurnItem".to_owned(), Value::Bool(true));
            }
            projected
        })
        .collect();

    let context_handoffs: Vec<Value> = array_of(projection, "contextHandoffs")
        .iter()
        .filter(|handoff| {
            matches!(
                handoff.get("status").and_then(Value::as_str),
                Some("pending" | "ready")
            ) || visible_handoff_ids.contains(&js_string(handoff.get("id")))
        })
        .map(|handoff| {
            if matches!(
                handoff.get("status").and_then(Value::as_str),
                Some("pending" | "ready")
            ) {
                return handoff.clone();
            }
            let mut projected = handoff.clone();
            if let Some(object) = projected.as_object_mut() {
                object.insert("summaryText".to_owned(), Value::String(String::new()));
                object.insert("detailInTurnItem".to_owned(), Value::Bool(true));
            }
            projected
        })
        .collect();

    let messages = messages_for_bounded_projection(&control_projection, &turn_items);
    let mut output_projection = control_projection.clone();
    if let Some(object) = output_projection.as_object_mut() {
        object.insert("plans".to_owned(), Value::Array(plans));
        object.insert("contextHandoffs".to_owned(), Value::Array(context_handoffs));
        object.insert("messages".to_owned(), Value::Array(messages));
        object.insert("turnItems".to_owned(), Value::Array(turn_items));
        object.insert(
            "visibleTurnItems".to_owned(),
            Value::Array(visible_turn_items),
        );
    }

    BoundedProjectionResult {
        projection: output_projection,
        history_cursor: window.next_cursor,
        has_more_history: window.has_more_history,
        latest_local_turn_ordinal,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::too_many_lines)]
mod tests {
    use std::cell::Cell;
    use std::collections::HashSet;

    use super::super::thread_history_turn_starts::*;
    use super::super::*;
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    const NOW: &str = "2026-06-20T00:00:00.000Z";
    const THREAD: &str = "thread-1";
    const RUN: &str = "run-interrupt-1";
    const NODE: &str = "node-interrupt-1";

    fn row_value(row: &HistoryRow) -> Value {
        serde_json::to_value(row).expect("row value")
    }

    fn rows_values(rows: &[HistoryRow]) -> Vec<Value> {
        rows.iter().map(row_value).collect()
    }

    fn make_row_with_output(index: usize, output_bytes: Option<usize>) -> HistoryRow {
        let output = match output_bytes {
            Some(bytes) => "x".repeat(bytes),
            None => format!("output-{index}"),
        };
        HistoryRow {
            position: index,
            visibility: "local".to_owned(),
            source_thread_id: THREAD.to_owned(),
            source_item_id: format!("item-{index}"),
            item: json!({
                "id": format!("item-{index}"),
                "type": "command_execution",
                "threadId": THREAD,
                "runId": null,
                "nodeId": null,
                "providerThreadId": null,
                "providerTurnId": null,
                "nativeItemRef": null,
                "parentItemId": null,
                "ordinal": index + 1,
                "status": "completed",
                "title": format!("Command {index}"),
                "input": format!("cmd-{index}"),
                "output": output,
                "exitCode": 0,
                "startedAt": NOW,
                "completedAt": NOW,
                "updatedAt": NOW,
            }),
            extra: serde_json::Map::new(),
        }
    }

    fn make_row(index: usize) -> HistoryRow {
        make_row_with_output(index, None)
    }

    fn make_turn_start(index: usize, created_by: &str) -> HistoryRow {
        let mut row = make_row(index);
        let item = row.item.as_object_mut().expect("item object");
        item.insert("type".to_owned(), json!("user_message"));
        item.insert("createdBy".to_owned(), json!(created_by));
        item.insert("creationSource".to_owned(), json!("provider"));
        item.insert("inputIntent".to_owned(), json!("turn_start"));
        item.insert("messageId".to_owned(), json!(format!("prompt-{index}")));
        item.insert("text".to_owned(), json!(format!("Prompt {index}")));
        item.insert("attachments".to_owned(), json!([]));
        row
    }

    fn make_web_turn_start(index: usize, message_id: &str, text: &str) -> HistoryRow {
        let mut row = make_turn_start(index, "user");
        let item = row.item.as_object_mut().expect("item object");
        item.insert("creationSource".to_owned(), json!("web"));
        item.insert("messageId".to_owned(), json!(message_id));
        item.insert("text".to_owned(), json!(text));
        row
    }

    fn interrupt_item(id: &str, item_type: &str, ordinal: usize) -> Value {
        json!({
            "id": id,
            "type": item_type,
            "threadId": THREAD,
            "runId": RUN,
            "nodeId": NODE,
            "providerThreadId": null,
            "providerTurnId": null,
            "nativeItemRef": null,
            "parentItemId": null,
            "ordinal": ordinal,
            "status": "completed",
            "title": item_type,
            "message": if item_type == "run_interrupt_request" { "Stopping" } else { "Stopped" },
            "startedAt": NOW,
            "completedAt": NOW,
            "updatedAt": NOW,
        })
    }

    fn interrupt_row(index: usize, item_type: &str) -> HistoryRow {
        let id = if item_type == "run_interrupt_request" {
            "interrupt-req"
        } else {
            "interrupt-res"
        };
        let item = interrupt_item(id, item_type, index + 1);
        HistoryRow {
            position: index,
            visibility: "local".to_owned(),
            source_thread_id: THREAD.to_owned(),
            source_item_id: id.to_owned(),
            item,
            extra: serde_json::Map::new(),
        }
    }

    fn make_projection(visible_turn_items: &[HistoryRow]) -> Value {
        let turn_items: Vec<Value> = visible_turn_items
            .iter()
            .map(|row| row.item.clone())
            .collect();
        json!({
            "thread": {
                "id": THREAD,
                "projectId": "project-1",
                "title": "Thread",
                "providerInstanceId": "codex",
                "modelSelection": {"instanceId": "codex", "model": "gpt-5"},
                "runtimeMode": "full-access",
                "interactionMode": "default",
                "branch": null,
                "worktreePath": null,
                "activeProviderThreadId": null,
                "lineage": {
                    "parentThreadId": null,
                    "relationshipToParent": null,
                    "rootThreadId": THREAD,
                },
                "forkedFrom": null,
                "createdBy": "user",
                "creationSource": "web",
                "createdAt": NOW,
                "updatedAt": NOW,
                "archivedAt": null,
                "deletedAt": null,
                "settledOverride": null,
                "settledAt": null,
            },
            "runs": [{"id": "run-1"}],
            "attempts": [{"id": "attempt-1"}],
            "nodes": [],
            "subagents": [],
            "providerSessions": [],
            "providerThreads": [],
            "providerTurns": [],
            "runtimeRequests": [{"id": "req-1"}],
            "messages": [],
            "plans": [],
            "turnItems": turn_items,
            "checkpointScopes": [],
            "checkpoints": [],
            "contextHandoffs": [],
            "contextTransfers": [],
            "visibleTurnItems": rows_values(visible_turn_items),
            "updatedAt": NOW,
        })
    }

    fn policy(
        max_user_turns: Option<usize>,
        max_items: usize,
        max_turn_items: Option<usize>,
        max_encoded_bytes: usize,
    ) -> ThreadHistoryPagePolicy {
        ThreadHistoryPagePolicy {
            max_user_turns,
            max_items,
            max_turn_items,
            max_encoded_bytes,
        }
    }

    fn default_policy() -> ThreadHistoryPagePolicy {
        THREAD_HISTORY_PAGE_POLICY
    }

    fn ids(rows: &[HistoryRow]) -> Vec<String> {
        rows.iter().map(|row| row.source_item_id.clone()).collect()
    }

    #[test]
    fn keeps_a_human_turn_whole_up_to_the_turn_row_budget_and_pages_a_longer_one_from_inside() {
        let human_turn = |length: usize| {
            let mut items: Vec<HistoryRow> = (0..length).map(make_row).collect();
            items[0] = make_web_turn_start(0, "long-human-turn", "Continue");
            items
        };
        let whole = select_recent_timeline_window(&human_turn(180), 1, None, None);
        assert_eq!(whole.items.len(), 180);
        assert!(!whole.has_more_history);

        let items = human_turn(THREAD_HISTORY_PAGE_POLICY.max_turn_items.unwrap() + 100);
        let recent = select_recent_timeline_window(&items, 1, None, None);
        assert_eq!(recent.items.len(), THREAD_HISTORY_PAGE_POLICY.max_items);
        let mut loaded = recent.items.clone();
        let mut cursor = recent.next_cursor.clone();
        let mut pages = 0usize;
        while let Some(current) = cursor.clone() {
            assert!(pages < items.len());
            let page =
                select_history_page_from_cursor(&items, &current, 1, None, None, None, None, None)
                    .expect("page");
            assert!(!page.items.is_empty());
            let max =
                if page.items[0].item.get("type").and_then(Value::as_str) == Some("user_message") {
                    THREAD_HISTORY_PAGE_POLICY.max_turn_items.unwrap()
                } else {
                    THREAD_HISTORY_PAGE_POLICY.max_items
                };
            assert!(page.items.len() <= max);
            let mut combined = page.items;
            combined.extend(loaded);
            loaded = combined;
            cursor = page.next_cursor;
            pages += 1;
        }
        assert_eq!(ids(&loaded), ids(&items));

        let large: Vec<HistoryRow> = items
            .iter()
            .take(12)
            .map(|row| {
                let mut next = row.clone();
                if next.item.get("type").and_then(Value::as_str) == Some("command_execution") {
                    next.item
                        .as_object_mut()
                        .expect("item")
                        .insert("output".to_owned(), json!("x".repeat(200_000)));
                }
                next
            })
            .collect();
        let bounded = build_bounded_thread_projection(&make_projection(&large), 1, None);
        let visible = bounded
            .projection
            .get("visibleTurnItems")
            .and_then(Value::as_array)
            .expect("visible");
        assert!(visible.len() < large.len());
        assert!(
            bounded_timeline_encoded_bytes(&bounded.projection)
                <= THREAD_HISTORY_PAGE_POLICY.max_encoded_bytes
        );
    }

    #[test]
    fn sends_a_team_members_session_from_its_latest_rows_not_whole_turns() {
        let mut turn: Vec<HistoryRow> = (0..180).map(make_row).collect();
        turn[0] = make_web_turn_start(0, "hand-off", "Fix the issue");
        let chat = make_projection(&turn);
        let mut member = chat.clone();
        member["thread"]["tags"] = json!(["agents-team-session"]);
        let whole = build_bounded_thread_projection(&chat, 1, None);
        assert_eq!(
            whole.projection["visibleTurnItems"]
                .as_array()
                .expect("visible")
                .len(),
            180
        );
        let latest = build_bounded_thread_projection(&member, 1, None);
        assert_eq!(
            latest.projection["visibleTurnItems"]
                .as_array()
                .expect("visible")
                .len(),
            THREAD_HISTORY_PAGE_POLICY.max_items
        );
        assert!(latest.has_more_history);
    }

    #[test]
    fn caps_a_team_members_first_window_by_bytes_as_well_as_rows() {
        let mut turn: Vec<HistoryRow> = (0..180)
            .map(|index| make_row_with_output(index, Some(4_000)))
            .collect();
        turn[0] = make_web_turn_start(0, "hand-off", "Fix the issue");
        let mut member = make_projection(&turn);
        member["thread"]["tags"] = json!(["agents-team-session"]);
        let latest = build_bounded_thread_projection(&member, 1, None);
        assert!(
            latest.projection["visibleTurnItems"]
                .as_array()
                .expect("visible")
                .len()
                <= THREAD_HISTORY_PAGE_POLICY.max_items
        );
        assert!(bounded_timeline_encoded_bytes(&latest.projection) <= 256 * 1_024);
        assert!(latest.has_more_history);
    }

    #[test]
    fn keeps_background_turns_with_user_turns_with_mains_150_turn_fan_out_ceiling() {
        let mut items: Vec<HistoryRow> = Vec::new();
        for turn in 0..161usize {
            let row = make_row(turn * 2);
            let mut prompt = row.clone();
            {
                let item = prompt.item.as_object_mut().expect("item");
                item.insert("type".to_owned(), json!("user_message"));
                item.insert(
                    "createdBy".to_owned(),
                    if turn == 0 {
                        json!("user")
                    } else {
                        json!("agent")
                    },
                );
                item.insert("creationSource".to_owned(), json!("provider"));
                item.insert("inputIntent".to_owned(), json!("turn_start"));
                item.insert("messageId".to_owned(), json!(format!("prompt-{turn}")));
                item.insert("text".to_owned(), json!(format!("Prompt {turn}")));
                item.insert("attachments".to_owned(), json!([]));
            }
            items.push(prompt);
            items.push(make_row(turn * 2 + 1));
        }
        let test_policy = policy(Some(10), 1_000, Some(500), 10_000_000);
        let first = select_recent_timeline_window(&items, 1, Some(&test_policy), None);
        assert_eq!(first.items.len(), 300);
        assert_eq!(first.items[0].source_item_id, "item-22");
        let older = select_history_page_from_cursor(
            &items,
            first.next_cursor.as_deref().expect("cursor"),
            1,
            Some(&test_policy),
            None,
            None,
            None,
            None,
        )
        .expect("older");
        assert_eq!(older.items.len(), 22);
        assert!(!older.has_more_history);
        let mut combined = older.items.clone();
        combined.extend(first.items.clone());
        assert_eq!(ids(&combined), ids(&items));
    }

    #[test]
    fn counts_runs_that_a_notification_started_toward_the_150_turn_ceiling() {
        let in_run = |index: usize, run: usize, overrides: Option<Value>| {
            let mut row = make_row(index);
            let item = row.item.as_object_mut().expect("item");
            item.insert("runId".to_owned(), json!(format!("run-{run}")));
            if let Some(Value::Object(extra)) = overrides {
                for (key, value) in extra {
                    item.insert(key, value);
                }
            }
            row
        };
        let notification = |summary: &str| {
            json!({
                "type": "notification",
                "source": {"kind": "monitor"},
                "outcome": "completed",
                "summary": summary,
            })
        };
        let mut items: Vec<HistoryRow> = Vec::new();
        for run in 0..161usize {
            items.push(in_run(run * 4, run, None));
            let second = if run == 0 {
                json!({
                    "type": "user_message",
                    "createdBy": "user",
                    "creationSource": "web",
                    "inputIntent": "turn_start",
                    "messageId": "prompt-0",
                    "text": "Prompt 0",
                    "attachments": [],
                })
            } else {
                notification(&format!("Wake {run}"))
            };
            items.push(in_run(run * 4 + 1, run, Some(second)));
            items.push(in_run(
                run * 4 + 2,
                run,
                Some(notification(&format!("Steer {run}"))),
            ));
            items.push(in_run(run * 4 + 3, run, None));
        }
        let test_policy = policy(Some(10), 1_000, Some(1_000), 10_000_000);
        let first = select_recent_timeline_window(&items, 1, Some(&test_policy), None);
        assert_eq!(first.items.len(), 150 * 4 - 1);
        assert_eq!(
            first.items[0].source_item_id,
            format!("item-{}", 11 * 4 + 1)
        );
        let older = select_history_page_from_cursor(
            &items,
            first.next_cursor.as_deref().expect("cursor"),
            1,
            Some(&test_policy),
            None,
            None,
            None,
            None,
        )
        .expect("older");
        let mut combined = older.items.clone();
        combined.extend(first.items.clone());
        assert_eq!(ids(&combined), ids(&items));

        let mut late = items.clone();
        late[402] = in_run(402, 3, Some(notification("Late")));
        let cursor = encode_thread_history_cursor(
            1,
            THREAD,
            &late.last().expect("last").source_item_id,
            (late.len() - 1) as i64,
            false,
        );
        let prefix = ThreadHistoryPrefix {
            has_user_turn: true,
            started_runs: HashSet::from(["run-3".to_owned()]),
        };
        let whole = select_history_page_from_cursor(
            &late,
            &cursor,
            1,
            Some(&test_policy),
            None,
            None,
            None,
            None,
        )
        .expect("whole");
        assert_eq!(
            whole.items[0].source_item_id,
            format!("item-{}", 11 * 4 + 1)
        );
        let partial = select_history_page_from_cursor(
            &late[22..],
            &cursor,
            1,
            Some(&test_policy),
            None,
            None,
            None,
            Some(&prefix),
        )
        .expect("partial");
        assert_eq!(partial.items, whole.items);
        assert_eq!(partial.next_cursor, whole.next_cursor);
        assert_eq!(partial.has_more_history, whole.has_more_history);
        assert_eq!(partial.oldest_scanned, Some(late[45].clone()));
        let later = select_history_page_from_cursor(
            &late[60..],
            &cursor,
            1,
            Some(&test_policy),
            None,
            None,
            None,
            Some(&prefix),
        )
        .expect("later");
        assert_eq!(later.oldest_scanned, Some(late[60].clone()));
    }

    #[test]
    fn pages_agent_only_child_transcripts_instead_of_dropping_their_earlier_activity() {
        let command_rows: Vec<HistoryRow> = (0..90).map(|index| make_row(index + 1)).collect();
        let first = make_row(0);
        let mut prompt = first.clone();
        {
            let item = prompt.item.as_object_mut().expect("item");
            item.insert("type".to_owned(), json!("user_message"));
            item.insert("createdBy".to_owned(), json!("agent"));
            item.insert("creationSource".to_owned(), json!("provider"));
            item.insert("inputIntent".to_owned(), json!("turn_start"));
            item.insert("messageId".to_owned(), json!("child-prompt"));
            item.insert("text".to_owned(), json!("Inspect this project"));
            item.insert("attachments".to_owned(), json!([]));
        }
        let mut items = vec![prompt];
        items.extend(command_rows);
        let recent = select_recent_timeline_window(&items, 1, None, None);
        assert_eq!(recent.items.len(), THREAD_HISTORY_PAGE_POLICY.max_items);
        assert!(recent.has_more_history);
        let older = select_history_page_from_cursor(
            &items,
            recent.next_cursor.as_deref().expect("cursor"),
            1,
            None,
            None,
            None,
            None,
            None,
        )
        .expect("older");
        assert_eq!(
            older.items[0].item.get("type").and_then(Value::as_str),
            Some("user_message")
        );
        assert_eq!(older.items.len() + recent.items.len(), items.len());
    }

    #[test]
    fn always_includes_at_least_one_pathological_oversized_item() {
        for human_turn in [false, true] {
            let oversized_row = make_row_with_output(0, Some(2_000_000));
            let oversized = if human_turn {
                let mut row = oversized_row;
                {
                    let item = row.item.as_object_mut().expect("item");
                    item.insert("type".to_owned(), json!("user_message"));
                    item.insert("createdBy".to_owned(), json!("user"));
                    item.insert("creationSource".to_owned(), json!("web"));
                    item.insert("inputIntent".to_owned(), json!("turn_start"));
                    item.insert("messageId".to_owned(), json!("oversized-human-turn"));
                    item.insert("text".to_owned(), json!("x".repeat(2_000_000)));
                    item.insert("attachments".to_owned(), json!([]));
                }
                row
            } else {
                oversized_row
            };
            let items = vec![oversized, make_row_with_output(1, Some(10))];
            let test_policy = policy(Some(10), 50, Some(500), 1_024);
            let page = select_recent_timeline_window(&items, 1, Some(&test_policy), None);
            assert_eq!(page.items.len(), 1);
            assert_eq!(page.items[0].source_item_id, "item-1");
            assert!(page.has_more_history);
            let older = select_history_page_from_cursor(
                &items,
                page.next_cursor.as_deref().expect("cursor"),
                1,
                Some(&test_policy),
                None,
                None,
                None,
                None,
            )
            .expect("older");
            assert_eq!(older.items.len(), 1);
            assert_eq!(older.items[0].source_item_id, "item-0");
            assert!(!older.has_more_history);
            assert_eq!(older.next_cursor, None);
            let mut combined = older.items.clone();
            combined.extend(page.items.clone());
            assert_eq!(ids(&combined), ids(&items));
        }
    }

    fn measures_only_needed_rows(
        items: &[HistoryRow],
        test_policy: ThreadHistoryPagePolicy,
        admitted: usize,
        measured_expected: usize,
    ) {
        let measured = Cell::new(0usize);
        let row_cost = |_row: &HistoryRow| -> usize {
            measured.set(measured.get() + 1);
            10
        };
        let page = select_recent_timeline_window(items, 1, Some(&test_policy), Some(&row_cost));
        let expected_ids: Vec<String> = ids(&items[items.len() - admitted..]);
        assert_eq!(ids(&page.items), expected_ids);
        assert_eq!(measured.get(), measured_expected);
        assert!(page.has_more_history);
        let cursor = decode_thread_history_cursor(page.next_cursor.as_deref().expect("cursor"))
            .expect("decode");
        assert_eq!(cursor.si, page.items[0].source_item_id);
    }

    #[test]
    fn measures_only_the_rows_needed_to_stop_at_item_ceiling() {
        let items: Vec<HistoryRow> = (0..5).map(make_row).collect();
        measures_only_needed_rows(&items, policy(Some(10), 3, Some(500), 1_000), 3, 3);
    }

    #[test]
    fn measures_only_the_rows_needed_to_stop_at_user_turn_ceiling() {
        let items = vec![make_row(0), make_turn_start(1, "user"), make_row(2)];
        measures_only_needed_rows(&items, policy(Some(1), 100, None, 1_000), 2, 2);
    }

    #[test]
    fn measures_only_the_rows_needed_to_stop_at_raw_turn_ceiling() {
        let mut items = vec![make_turn_start(0, "user")];
        for index in 0..151 {
            items.push(make_turn_start(index + 1, "agent"));
        }
        measures_only_needed_rows(
            &items,
            policy(Some(10), 1_000, Some(500), 1_000_000),
            150,
            150,
        );
    }

    #[test]
    fn measures_only_the_rows_needed_to_stop_at_byte_budget_exact_fit() {
        let items: Vec<HistoryRow> = (0..5).map(make_row).collect();
        measures_only_needed_rows(&items, policy(Some(10), 100, Some(500), 20), 2, 3);
    }

    #[test]
    fn measures_only_the_rows_needed_to_stop_at_byte_budget_oversized_first_row() {
        let items: Vec<HistoryRow> = (0..5).map(make_row).collect();
        measures_only_needed_rows(&items, policy(Some(10), 100, Some(500), 5), 1, 2);
    }

    #[test]
    fn recovers_identity_miss_cursors_when_position_is_past_a_shrunken_timeline() {
        let items: Vec<HistoryRow> = (0..5).map(make_row).collect();
        let cursor = encode_thread_history_cursor(3, THREAD, "item-deleted-long-ago", 40, false);
        let page = select_history_page_from_cursor(
            &items,
            &cursor,
            3,
            Some(&policy(None, 2, None, 10_000_000)),
            None,
            None,
            None,
            None,
        )
        .expect("page");
        assert_eq!(ids(&page.items), vec!["item-3", "item-4"]);
        assert!(page.has_more_history);
        assert!(page.next_cursor.is_some());

        let sparse = vec![make_row(0), make_row(10), make_row(20)];
        let middle_cursor = encode_thread_history_cursor(3, THREAD, "item-hidden", 15, false);
        let middle = select_history_page_from_cursor(
            &sparse,
            &middle_cursor,
            3,
            None,
            None,
            None,
            None,
            None,
        )
        .expect("middle");
        assert_eq!(ids(&middle.items), vec!["item-0", "item-10"]);

        let work: Vec<HistoryRow> = (0..80)
            .map(|index| {
                let mut row = make_row(index);
                let item = row.item.as_object_mut().expect("item");
                item.insert("runId".to_owned(), json!(RUN));
                item.insert("ordinal".to_owned(), json!(index + 100));
                row
            })
            .collect();
        let tail = work[75].clone();
        let filtered: Vec<HistoryRow> = work
            .iter()
            .filter(|row| row.source_item_id != tail.source_item_id)
            .enumerate()
            .map(|(position, row)| {
                let mut next = row.clone();
                next.position = position;
                next
            })
            .collect();
        let tail_cursor = encode_thread_history_cursor(
            3,
            THREAD,
            &tail.source_item_id,
            tail.item
                .get("ordinal")
                .and_then(Value::as_i64)
                .expect("ordinal"),
            true,
        );
        let deferred = select_deferred_work_page(&filtered, &tail_cursor, Some("item-0"), 3, None)
            .expect("deferred");
        assert_eq!(ids(&deferred.items), ids(&work[0..75]));
        assert_eq!(deferred.next_cursor, None);
    }

    #[test]
    fn keeps_cursor_resolution_stable_when_newer_items_append() {
        let initial: Vec<HistoryRow> = (0..20).map(make_row).collect();
        let recent = select_recent_timeline_window(
            &initial,
            2,
            Some(&policy(None, 5, None, 10_000_000)),
            None,
        );
        let cursor = recent.next_cursor.clone().expect("cursor");
        let mut grown = initial.clone();
        grown.push(make_row(20));
        grown.push(make_row(21));
        let older = select_history_page_from_cursor(
            &grown,
            &cursor,
            5,
            Some(&policy(None, 5, None, 10_000_000)),
            None,
            None,
            None,
            None,
        )
        .expect("older");
        assert_eq!(
            ids(&older.items),
            vec!["item-10", "item-11", "item-12", "item-13", "item-14"]
        );
        assert!(older.has_more_history);
    }

    #[test]
    fn builds_a_bounded_projection_that_preserves_non_timeline_control_state() {
        let full = make_projection(&(0..40).map(make_row).collect::<Vec<_>>());
        let bounded =
            build_bounded_thread_projection(&full, 7, Some(&policy(None, 5, None, 10_000_000)));
        assert_eq!(bounded.projection["runs"], full["runs"]);
        assert_eq!(
            bounded.projection["runtimeRequests"],
            full["runtimeRequests"]
        );
        assert_eq!(bounded.projection["attempts"], full["attempts"]);
        let visible = bounded.projection["visibleTurnItems"]
            .as_array()
            .expect("visible");
        assert_eq!(visible.len(), 5);
        assert_eq!(
            bounded.projection["turnItems"]
                .as_array()
                .expect("turn")
                .len(),
            5
        );
        assert!(bounded.has_more_history);
        assert!(bounded.history_cursor.is_some());
        let positions: Vec<i64> = visible
            .iter()
            .map(|row| row["position"].as_i64().expect("position"))
            .collect();
        assert_eq!(positions, vec![0, 1, 2, 3, 4]);
        assert_eq!(bounded.latest_local_turn_ordinal, Some(40));
        assert_eq!(
            compute_latest_local_turn_ordinal(full["turnItems"].as_array().expect("turn")),
            Some(40)
        );
    }

    #[test]
    fn carries_a_full_projection_watermark_when_the_bounded_window_is_inherited_only() {
        let local_older = make_row(0);
        let local_mid = make_row(1);
        let mut inherited = make_row(2);
        inherited.visibility = "inherited".to_owned();
        inherited.source_thread_id = "parent-thread".to_owned();
        inherited
            .item
            .as_object_mut()
            .expect("item")
            .insert("threadId".to_owned(), json!("parent-thread"));
        let full = make_projection(&[local_older.clone(), local_mid.clone(), inherited.clone()]);
        let mut inherited_only = full.clone();
        inherited_only["visibleTurnItems"] = json!([row_value(&inherited)]);
        inherited_only["turnItems"] = json!([local_older.item.clone(), local_mid.item.clone()]);
        let bounded = build_bounded_thread_projection(
            &inherited_only,
            2,
            Some(&policy(None, 1, None, 10_000_000)),
        );
        let visible_ids: Vec<String> = bounded.projection["visibleTurnItems"]
            .as_array()
            .expect("visible")
            .iter()
            .map(|row| row["sourceItemId"].as_str().expect("id").to_owned())
            .collect();
        assert_eq!(visible_ids, vec![inherited.source_item_id]);
        assert_eq!(bounded.latest_local_turn_ordinal, Some(2));
        assert_eq!(compute_latest_local_turn_ordinal(&[]), None);
    }

    #[test]
    fn retains_an_out_of_window_run_interrupt_request_needed_by_a_visible_result() {
        let request = interrupt_row(0, "run_interrupt_request");
        let filler = make_row(1);
        let result = interrupt_row(2, "run_interrupt_result");
        let full = make_projection(&[request, filler, result]);
        let bounded =
            build_bounded_thread_projection(&full, 3, Some(&policy(None, 1, None, 10_000_000)));
        let visible_ids: Vec<String> = bounded.projection["visibleTurnItems"]
            .as_array()
            .expect("visible")
            .iter()
            .map(|row| row["sourceItemId"].as_str().expect("id").to_owned())
            .collect();
        assert_eq!(visible_ids, vec!["interrupt-res"]);
        let mut turn_ids: Vec<String> = bounded.projection["turnItems"]
            .as_array()
            .expect("turn")
            .iter()
            .map(|item| item["id"].as_str().expect("id").to_owned())
            .collect();
        turn_ids.sort();
        assert_eq!(turn_ids, vec!["interrupt-req", "interrupt-res"]);
        assert!(bounded.has_more_history);
    }

    #[test]
    fn charges_local_row_item_duplication_when_measuring_bounded_timeline_bytes() {
        let rows: Vec<HistoryRow> = (0..8)
            .map(|index| make_row_with_output(index, Some(2_000)))
            .collect();
        let full = make_projection(&rows);
        let max_encoded_bytes = 12_000;
        let bounded = build_bounded_thread_projection(
            &full,
            1,
            Some(&policy(None, 50, None, max_encoded_bytes)),
        );
        let contribution = bounded_timeline_encoded_bytes(&bounded.projection);
        assert!(contribution <= max_encoded_bytes);
        let visible_len = bounded.projection["visibleTurnItems"]
            .as_array()
            .expect("visible")
            .len();
        assert!(visible_len > 0);
        assert!(visible_len < rows.len());

        let history_page = select_recent_timeline_window(
            &rows,
            1,
            Some(&policy(None, 50, None, max_encoded_bytes)),
            None,
        );
        let history_bytes: usize = history_page
            .items
            .iter()
            .map(projected_row_encoded_bytes)
            .sum();
        assert!(history_bytes <= max_encoded_bytes);
        assert!(history_page.items.len() > visible_len);
        let sample = row_value(&rows[0]);
        assert!(
            projected_row_bounded_snapshot_encoded_bytes(&sample, THREAD)
                > projected_row_encoded_bytes(&rows[0])
        );
    }

    #[test]
    fn does_not_carry_the_full_duplicated_message_table_into_a_bounded_snapshot() {
        let mut full = make_projection(&(0..120).map(make_row).collect::<Vec<_>>());
        let messages: Vec<Value> = (0..2_000)
            .map(|index| {
                json!({
                    "id": format!("message-{index}"),
                    "threadId": THREAD,
                    "runId": format!("old-run-{index}"),
                    "nodeId": null,
                    "role": "assistant",
                    "text": "x".repeat(1_000),
                    "attachments": [],
                    "streaming": false,
                    "createdBy": "agent",
                    "creationSource": "provider",
                    "createdAt": NOW,
                    "updatedAt": NOW,
                })
            })
            .collect();
        full["messages"] = Value::Array(messages);
        let bounded = build_bounded_thread_projection(&full, 9, None);
        assert_eq!(bounded.projection["messages"], json!([]));
        assert!(
            bytes_of_json(&bounded.projection)
                < THREAD_HISTORY_PAGE_POLICY.max_encoded_bytes + 100_000
        );
    }

    #[test]
    fn keeps_a_workflow_coordinators_script_outside_the_bounded_window() {
        let mut projection = make_projection(&(0..120).map(make_row).collect::<Vec<_>>());
        let message = |index: usize, workflow_script: Option<bool>| {
            let mut object = serde_json::Map::new();
            object.insert("id".to_owned(), json!(format!("message-{index}")));
            object.insert("threadId".to_owned(), json!(THREAD));
            object.insert("runId".to_owned(), json!(format!("old-run-{index}")));
            object.insert("nodeId".to_owned(), Value::Null);
            object.insert("role".to_owned(), json!("user"));
            object.insert("text".to_owned(), json!(format!("message {index}")));
            object.insert("attachments".to_owned(), json!([]));
            object.insert("streaming".to_owned(), json!(false));
            object.insert("createdBy".to_owned(), json!("agent"));
            object.insert("creationSource".to_owned(), json!("provider"));
            object.insert("createdAt".to_owned(), json!(NOW));
            object.insert("updatedAt".to_owned(), json!(NOW));
            if let Some(workflow_script) = workflow_script {
                object.insert("workflowScript".to_owned(), json!(workflow_script));
            }
            Value::Object(object)
        };
        projection["messages"] = json!([
            message(0, Some(true)),
            message(1, Some(false)),
            message(2, None),
        ]);
        let bounded = build_bounded_thread_projection(&projection, 9, None);
        let ids: Vec<String> = bounded.projection["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .map(|message| message["id"].as_str().expect("id").to_owned())
            .collect();
        assert_eq!(ids, vec!["message-0"]);
    }

    #[test]
    fn omits_historical_control_details_that_remain_available_from_history_items() {
        let mut populated = make_projection(&(0..200).map(make_row).collect::<Vec<_>>());
        populated["plans"] = Value::Array(
            (0..120)
                .map(|index| {
                    json!({
                        "id": format!("plan-{index}"),
                        "threadId": THREAD,
                        "runId": null,
                        "nodeId": format!("node-{index}"),
                        "status": "completed",
                        "kind": "proposed_plan",
                        "markdown": "p".repeat(2_097_152),
                    })
                })
                .collect(),
        );
        populated["contextHandoffs"] = Value::Array(
            (0..120)
                .map(|index| {
                    json!({
                        "id": format!("handoff-{index}"),
                        "threadId": THREAD,
                        "targetRunId": "run-1",
                        "fromProviderThreadIds": [],
                        "toProviderThreadId": "provider-thread-1",
                        "coveredRunOrdinals": {"from": 1, "to": 1},
                        "strategy": "manual_context",
                        "status": "superseded",
                        "summaryMessageId": null,
                        "summaryText": "h".repeat(2_097_152),
                        "createdByProviderInstanceId": null,
                        "createdAt": NOW,
                        "updatedAt": NOW,
                    })
                })
                .collect(),
        );
        let bounded = build_bounded_thread_projection(&populated, 9, None);
        assert!(bytes_of_json(&bounded.projection) <= THREAD_HISTORY_PAGE_POLICY.max_encoded_bytes);
        assert_eq!(bounded.projection["plans"], json!([]));
        assert_eq!(bounded.projection["contextHandoffs"], json!([]));
        assert_eq!(populated["plans"].as_array().expect("plans").len(), 120);
        assert_eq!(
            populated["plans"][0]["markdown"]
                .as_str()
                .expect("markdown")
                .len(),
            2_097_152
        );
    }

    fn reserves_pending_question_cards(question_bytes: usize) {
        let rows: Vec<HistoryRow> = (0..20)
            .map(|index| make_row_with_output(index + 1, Some(1_500)))
            .collect();
        let card = json!({
            "id": "pending-question-card",
            "type": "user_input_request",
            "threadId": THREAD,
            "runId": null,
            "nodeId": NODE,
            "providerThreadId": null,
            "providerTurnId": null,
            "nativeItemRef": null,
            "parentItemId": null,
            "ordinal": 1,
            "status": "completed",
            "title": null,
            "requestId": "pending-question",
            "responseMode": "message",
            "questions": [{
                "id": "scope",
                "header": "Scope",
                "question": "q".repeat(question_bytes),
                "options": [],
            }],
            "startedAt": NOW,
            "completedAt": NOW,
            "updatedAt": NOW,
        });
        let mut projection = make_projection(&rows);
        let mut turn_items = vec![card.clone()];
        turn_items.extend(rows.iter().map(|row| row.item.clone()));
        projection["turnItems"] = Value::Array(turn_items);
        projection["runtimeRequests"] = json!([{
            "id": "pending-question",
            "nodeId": NODE,
            "providerTurnId": null,
            "nativeRequestRef": null,
            "kind": "user_input",
            "status": "pending",
            "responseCapability": {"type": "message"},
            "createdAt": NOW,
            "resolvedAt": null,
        }]);
        let test_policy = policy(Some(10), 75, Some(500), 64_000);
        let bounded = build_bounded_thread_projection(&projection, 9, Some(&test_policy));
        assert!(
            bounded.projection["turnItems"]
                .as_array()
                .expect("turn")
                .contains(&card)
        );
        let visible_len = bounded.projection["visibleTurnItems"]
            .as_array()
            .expect("visible")
            .len();
        assert!(visible_len > 0);
        assert!(bounded.has_more_history);
        if question_bytes < test_policy.max_encoded_bytes {
            assert!(bytes_of_json(&bounded.projection) <= test_policy.max_encoded_bytes);
        } else {
            assert_eq!(visible_len, 1);
        }
    }

    #[test]
    fn reserves_pending_question_cards_before_visible_history_40k() {
        reserves_pending_question_cards(40_000);
    }

    #[test]
    fn reserves_pending_question_cards_before_visible_history_80k() {
        reserves_pending_question_cards(80_000);
    }

    #[test]
    fn preserves_oversized_actionable_state() {
        let mut actionable = make_projection(&[make_row(0)]);
        actionable["plans"] = json!([{
            "id": "plan-actionable",
            "threadId": THREAD,
            "runId": null,
            "nodeId": "node-actionable",
            "status": "active",
            "kind": "proposed_plan",
            "markdown": "a".repeat(2_097_152),
        }]);
        let bounded = build_bounded_thread_projection(&actionable, 9, None);
        assert_eq!(bounded.projection["plans"][0], actionable["plans"][0]);
        assert_eq!(
            bounded.projection["visibleTurnItems"],
            actionable["visibleTurnItems"]
        );
    }

    fn keeps_agent_only_turns_visible_when_checkpoint_files_fill_budget(
        with_interrupt_request: bool,
    ) {
        let mut items: Vec<HistoryRow> = Vec::new();
        for turn in 0..3usize {
            let mut prompt = make_row(turn * 5);
            {
                let item = prompt.item.as_object_mut().expect("item");
                item.insert("type".to_owned(), json!("user_message"));
                item.insert("createdBy".to_owned(), json!("agent"));
                item.insert("creationSource".to_owned(), json!("provider"));
                item.insert("inputIntent".to_owned(), json!("turn_start"));
                item.insert(
                    "messageId".to_owned(),
                    json!(format!("agent-prompt-{turn}")),
                );
                item.insert("text".to_owned(), json!(format!("Step {turn}")));
                item.insert("attachments".to_owned(), json!([]));
            }
            items.push(prompt);
            for index in 0..4usize {
                items.push(make_row(turn * 5 + index + 1));
            }
        }
        let files: Vec<Value> = (0..15_000usize)
            .map(|index| {
                json!(format!(
                    "work/ws-{}/.jj/repo/store/extra/{:0>40x}",
                    index % 40,
                    index
                ))
            })
            .collect();
        let base = make_projection(&items);
        let mut projection = base.clone();
        if with_interrupt_request {
            let mut turn_items = vec![interrupt_item(
                "old-interrupt-req",
                "run_interrupt_request",
                0,
            )];
            turn_items.extend(base["turnItems"].as_array().expect("turn").clone());
            projection["turnItems"] = Value::Array(turn_items);
        }
        projection["checkpoints"] = json!([{"id": "checkpoint-1", "files": files}]);
        let bounded = build_bounded_thread_projection(&projection, 1, None);
        assert_eq!(
            bounded.projection["visibleTurnItems"]
                .as_array()
                .expect("visible")
                .len(),
            items.len()
        );
        assert!(!bounded.has_more_history);
    }

    #[test]
    fn keeps_agent_only_turns_visible_without_stored_interrupt_request() {
        keeps_agent_only_turns_visible_when_checkpoint_files_fill_budget(false);
    }

    #[test]
    fn keeps_agent_only_turns_visible_with_stored_interrupt_request() {
        keeps_agent_only_turns_visible_when_checkpoint_files_fill_budget(true);
    }

    #[test]
    fn byte_budget_treats_float_encoded_whole_numbers_like_javascript() {
        assert_eq!(
            bytes_of_json(&json!({"n": 1.0})),
            bytes_of_json(&json!({"n": 1}))
        );
        let mut base = make_row(0);
        base.item
            .as_object_mut()
            .expect("item")
            .insert("weight".to_owned(), json!(1.0));
        let items: Vec<HistoryRow> = (0..3)
            .map(|index| {
                let mut row = base.clone();
                row.position = index;
                row.source_item_id = format!("item-{index}");
                let item = row.item.as_object_mut().expect("item");
                item.insert("id".to_owned(), json!(format!("item-{index}")));
                item.insert("ordinal".to_owned(), json!(index + 1));
                row
            })
            .collect();
        let row_bytes = bytes_of_json(&serde_json::to_value(&items[0]).expect("row"));
        assert!(
            serde_json::to_string(&serde_json::to_value(&items[0]).expect("row"))
                .expect("json")
                .contains("1.0")
        );
        assert_eq!(projected_row_encoded_bytes(&items[0]), row_bytes);
        let max_encoded_bytes = row_bytes * 2;
        let page = select_recent_timeline_window(
            &items,
            1,
            Some(&policy(None, 100, None, max_encoded_bytes)),
            None,
        );
        assert_eq!(ids(&page.items), vec!["item-1", "item-2"]);
        assert!(page.has_more_history);
        assert_eq!(
            page.items
                .iter()
                .map(projected_row_encoded_bytes)
                .sum::<usize>(),
            max_encoded_bytes
        );
        let cursor = decode_thread_history_cursor(page.next_cursor.as_deref().expect("cursor"))
            .expect("decode");
        assert_eq!(cursor.si, items[1].source_item_id);
    }

    #[test]
    fn keeps_paged_historical_plan_detail_in_the_turn_item_and_only_status_in_its_artifact() {
        let detail = "Implement the historical plan exactly.\n".repeat(1_000);
        let base_row = make_row(0);
        let mut item = base_row.item.clone();
        {
            let object = item.as_object_mut().expect("item");
            object.insert("type".to_owned(), json!("proposed_plan"));
            object.insert("planId".to_owned(), json!("plan-historical-visible"));
            object.insert("markdown".to_owned(), json!(detail));
            object.insert("streaming".to_owned(), json!(false));
        }
        let row = HistoryRow {
            position: base_row.position,
            visibility: base_row.visibility,
            source_thread_id: base_row.source_thread_id,
            source_item_id: item["id"].as_str().expect("id").to_owned(),
            item,
            extra: base_row.extra,
        };
        let mut projection = make_projection(&[row]);
        projection["plans"] = json!([{
            "id": "plan-historical-visible",
            "threadId": THREAD,
            "runId": null,
            "nodeId": "node-historical-visible",
            "status": "completed",
            "kind": "proposed_plan",
            "markdown": detail,
        }]);
        let bounded = build_bounded_thread_projection(&projection, 9, None);
        assert_eq!(
            bounded.projection["visibleTurnItems"][0]["item"]["type"],
            json!("proposed_plan")
        );
        assert_eq!(
            bounded.projection["visibleTurnItems"][0]["item"]["markdown"],
            json!(detail)
        );
        assert_eq!(bounded.projection["plans"][0]["status"], json!("completed"));
        assert_eq!(bounded.projection["plans"][0]["markdown"], json!(""));
        assert_eq!(
            bounded.projection["plans"][0]["detailInTurnItem"],
            json!(true)
        );
    }
}

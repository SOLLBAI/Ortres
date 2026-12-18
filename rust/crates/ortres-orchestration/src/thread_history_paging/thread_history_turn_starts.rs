#![allow(dead_code)]

use std::collections::HashSet;

use serde_json::Value;

use super::{
    HistoryRow, InvalidThreadHistoryCursorError, OLDER_THREAD_USER_TURN_LIMIT,
    SelectTimelinePageResult, THREAD_HISTORY_MAX_RAW_TURNS, THREAD_HISTORY_PAGE_POLICY,
    ThreadHistoryCursorPayload, ThreadHistoryPagePolicy, ThreadHistoryPrefix,
    decode_thread_history_cursor, encode_thread_history_cursor, is_deferrable_work_item,
    is_thread_history_turn_start, item_ordinal_or_position, projected_row_encoded_bytes,
    renumber_positions,
};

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

pub fn thread_history_turn_starts(
    items: &[Value],
    earlier_runs: Option<&HashSet<String>>,
) -> Vec<bool> {
    let mut started_runs: HashSet<String> = earlier_runs.cloned().unwrap_or_default();
    items
        .iter()
        .map(|item| {
            let item_type = item.get("type").and_then(Value::as_str);
            if item_type != Some("user_message") && item_type != Some("notification") {
                return false;
            }
            let run_id = item.get("runId").filter(|value| !value.is_null());
            let run_key = run_id.map(|value| js_string(Some(value)));
            let first_input = run_key
                .as_ref()
                .is_some_and(|run_id| !started_runs.contains(run_id));
            if let Some(run_id) = run_key {
                started_runs.insert(run_id);
            }
            if item_type == Some("notification") {
                first_input
            } else {
                is_thread_history_turn_start(item)
            }
        })
        .collect()
}

pub fn is_thread_history_user_turn(item: &Value) -> bool {
    is_thread_history_turn_start(item)
        && item.get("type").and_then(Value::as_str) == Some("user_message")
        && item.get("createdBy").and_then(Value::as_str) == Some("user")
}

pub fn select_older_timeline_page(
    items: &[HistoryRow],
    exclusive_end_index: i64,
    snapshot_sequence: i64,
    policy: Option<&ThreadHistoryPagePolicy>,
    row_encoded_bytes: Option<&dyn Fn(&HistoryRow) -> usize>,
    prefix: Option<&ThreadHistoryPrefix>,
) -> SelectTimelinePageResult<HistoryRow> {
    let default_policy = THREAD_HISTORY_PAGE_POLICY;
    let policy = policy.unwrap_or(&default_policy);
    let row_cost = row_encoded_bytes.unwrap_or(&projected_row_encoded_bytes);
    let end = exclusive_end_index.clamp(0, items.len() as i64) as usize;
    if end == 0 {
        return SelectTimelinePageResult {
            items: Vec::new(),
            next_cursor: None,
            has_more_history: false,
            oldest_scanned: None,
        };
    }

    let mut selected: Vec<HistoryRow> = Vec::new();
    let mut encoded_bytes = 0usize;
    let mut user_turns = 0usize;
    let mut raw_turns = 0usize;
    let candidates = &items[..end];
    let candidate_items: Vec<Value> = candidates.iter().map(|row| row.item.clone()).collect();
    let turn_starts =
        thread_history_turn_starts(&candidate_items, prefix.map(|prefix| &prefix.started_runs));
    let turn_limit = if prefix.is_some_and(|prefix| prefix.has_user_turn)
        || candidates
            .iter()
            .any(|row| is_thread_history_user_turn(&row.item))
    {
        policy.max_user_turns
    } else {
        None
    };
    let max_items = match turn_limit {
        None => policy.max_items,
        Some(_) => policy.max_turn_items.unwrap_or(policy.max_items),
    };
    for index in (0..end).rev() {
        let row = &items[index];
        if !selected.is_empty()
            && (selected.len() >= max_items
                || turn_limit.is_some_and(|limit| {
                    user_turns >= limit || raw_turns >= THREAD_HISTORY_MAX_RAW_TURNS
                }))
        {
            break;
        }
        let row_bytes = row_cost(row);
        if !selected.is_empty()
            && encoded_bytes.saturating_add(row_bytes) > policy.max_encoded_bytes
        {
            break;
        }
        selected.push(row.clone());
        encoded_bytes = encoded_bytes.saturating_add(row_bytes);
        if is_thread_history_user_turn(&row.item) {
            user_turns += 1;
        }
        if turn_starts[index] {
            raw_turns += 1;
        }
    }
    let oldest_scanned = selected.last().cloned();
    if user_turns == 0 {
        selected.truncate(policy.max_items);
    }
    selected.reverse();

    let oldest = selected.first().cloned();
    let oldest_index = oldest
        .as_ref()
        .and_then(|oldest| {
            items.iter().position(|row| {
                row.source_thread_id == oldest.source_thread_id
                    && row.source_item_id == oldest.source_item_id
            })
        })
        .map_or(-1i64, |index| index as i64);
    let has_more_history = oldest_index > 0;
    let next_cursor = if has_more_history {
        oldest.as_ref().map(|oldest| {
            encode_thread_history_cursor(
                snapshot_sequence,
                &oldest.source_thread_id,
                &oldest.source_item_id,
                oldest.position as i64,
                false,
            )
        })
    } else {
        None
    };

    SelectTimelinePageResult {
        items: renumber_positions(&selected),
        next_cursor,
        has_more_history,
        oldest_scanned: prefix.and(oldest_scanned),
    }
}

pub fn select_recent_timeline_window(
    items: &[HistoryRow],
    snapshot_sequence: i64,
    policy: Option<&ThreadHistoryPagePolicy>,
    row_encoded_bytes: Option<&dyn Fn(&HistoryRow) -> usize>,
) -> SelectTimelinePageResult<HistoryRow> {
    select_older_timeline_page(
        items,
        items.len() as i64,
        snapshot_sequence,
        policy,
        row_encoded_bytes,
        None,
    )
}

pub fn find_cursor_end_index(items: &[HistoryRow], cursor: &ThreadHistoryCursorPayload) -> usize {
    let by_identity = items
        .iter()
        .position(|row| row.source_thread_id == cursor.st && row.source_item_id == cursor.si);
    if let Some(index) = by_identity {
        return index + usize::from(cursor.inclusive == Some(true));
    }
    let by_position = items.iter().position(|row| {
        if cursor.inclusive == Some(true) {
            row.source_thread_id == cursor.st && item_ordinal_or_position(row) > cursor.p
        } else {
            row.position as i64 >= cursor.p
        }
    });
    by_position.unwrap_or(items.len())
}

pub fn older_history_page_policy(
    items: &[HistoryRow],
    cursor: &str,
    policy: Option<&ThreadHistoryPagePolicy>,
    through_entry_id: Option<&str>,
) -> Result<ThreadHistoryPagePolicy, InvalidThreadHistoryCursorError> {
    let mut policy = policy.cloned().unwrap_or(ThreadHistoryPagePolicy {
        max_user_turns: Some(OLDER_THREAD_USER_TURN_LIMIT),
        max_items: THREAD_HISTORY_PAGE_POLICY.max_items,
        max_turn_items: THREAD_HISTORY_PAGE_POLICY.max_turn_items,
        max_encoded_bytes: THREAD_HISTORY_PAGE_POLICY.max_encoded_bytes,
    });
    let Some(through_entry_id) = through_entry_id else {
        return Ok(policy);
    };
    let decoded = decode_thread_history_cursor(cursor)?;
    let anchor_index = find_cursor_end_index(items, &decoded);
    let target_index = items.iter().position(|row| {
        let message_id = row.item.get("messageId").filter(|value| !value.is_null());
        let id = row.item.get("id");
        js_string(message_id.or(id)) == through_entry_id
    });
    let Some(target_index) = target_index else {
        return Ok(policy);
    };
    if target_index >= anchor_index {
        return Ok(policy);
    }
    let turns = items[target_index..anchor_index]
        .iter()
        .filter(|row| is_thread_history_user_turn(&row.item))
        .count();
    let target_is_user_turn = is_thread_history_user_turn(&items[target_index].item);
    policy.max_user_turns = Some(
        (OLDER_THREAD_USER_TURN_LIMIT * 2)
            .min(OLDER_THREAD_USER_TURN_LIMIT.max(turns + usize::from(!target_is_user_turn))),
    );
    let max_items = policy.max_items;
    policy.max_turn_items = Some(policy.max_turn_items.unwrap_or(max_items) * 2);
    policy.max_items = max_items * 2;
    Ok(policy)
}

#[allow(clippy::too_many_arguments)]
pub fn select_history_page_from_cursor(
    items: &[HistoryRow],
    cursor: &str,
    snapshot_sequence: i64,
    policy: Option<&ThreadHistoryPagePolicy>,
    row_encoded_bytes: Option<&dyn Fn(&HistoryRow) -> usize>,
    through_entry_id: Option<&str>,
    exclusive_end_index: Option<i64>,
    prefix: Option<&ThreadHistoryPrefix>,
) -> Result<SelectTimelinePageResult<HistoryRow>, InvalidThreadHistoryCursorError> {
    let decoded = decode_thread_history_cursor(cursor)?;
    let effective_policy = older_history_page_policy(items, cursor, policy, through_entry_id)?;
    let end = exclusive_end_index.unwrap_or_else(|| find_cursor_end_index(items, &decoded) as i64);
    Ok(select_older_timeline_page(
        items,
        end,
        snapshot_sequence,
        Some(&effective_policy),
        row_encoded_bytes,
        prefix,
    ))
}

pub fn missing_interrupt_requests(items: &[HistoryRow], page: &[HistoryRow]) -> Vec<HistoryRow> {
    let mut runs: HashSet<String> = HashSet::new();
    for row in page {
        if row.item.get("type").and_then(Value::as_str) == Some("run_interrupt_result")
            && let Some(run_id) = row.item.get("runId").filter(|value| !value.is_null())
        {
            runs.insert(js_string(Some(run_id)));
        }
    }
    for row in page {
        if row.item.get("type").and_then(Value::as_str) == Some("run_interrupt_request")
            && let Some(run_id) = row.item.get("runId").filter(|value| !value.is_null())
        {
            runs.remove(&js_string(Some(run_id)));
        }
    }
    if runs.is_empty() {
        return Vec::new();
    }
    items
        .iter()
        .filter(|row| {
            row.item.get("type").and_then(Value::as_str) == Some("run_interrupt_request")
                && row
                    .item
                    .get("runId")
                    .filter(|value| !value.is_null())
                    .is_some_and(|run_id| runs.contains(&js_string(Some(run_id))))
        })
        .cloned()
        .collect()
}

pub fn is_local_projected_row(projection: &Value, row: &HistoryRow) -> bool {
    row.visibility == "local"
        || js_string(projection.get("thread").and_then(|thread| thread.get("id")))
            == row.source_thread_id
}

pub fn pending_request_ids_of(projection: &Value) -> HashSet<String> {
    let mut pending = HashSet::new();
    if let Some(requests) = projection.get("runtimeRequests").and_then(Value::as_array) {
        for request in requests {
            if request.get("status").and_then(Value::as_str) == Some("pending") {
                pending.insert(js_string(request.get("id")));
            }
        }
    }
    pending
}

pub fn is_retained_dependency(item: &Value, pending_request_ids: &HashSet<String>) -> bool {
    let item_type = item.get("type").and_then(Value::as_str);
    item_type == Some("run_interrupt_request")
        || (matches!(item_type, Some("user_input_request" | "approval_request"))
            && pending_request_ids.contains(&js_string(item.get("requestId"))))
}

pub fn retained_interrupt_request_turn_items(
    projection: &Value,
    visible: &[HistoryRow],
) -> Vec<Value> {
    let mut visible_local_ids: HashSet<String> = HashSet::new();
    for row in visible {
        if is_local_projected_row(projection, row) {
            visible_local_ids.insert(row.source_item_id.clone());
        }
    }
    let pending_request_ids = pending_request_ids_of(projection);
    let mut retained = Vec::new();
    if let Some(turn_items) = projection.get("turnItems").and_then(Value::as_array) {
        for item in turn_items {
            if !is_retained_dependency(item, &pending_request_ids) {
                continue;
            }
            if visible_local_ids.contains(&js_string(item.get("id"))) {
                continue;
            }
            retained.push(item.clone());
        }
    }
    retained
}

pub fn local_turn_items_for_visible_window(
    projection: &Value,
    visible: &[HistoryRow],
) -> Vec<Value> {
    visible
        .iter()
        .filter(|row| is_local_projected_row(projection, row))
        .map(|row| row.item.clone())
        .collect()
}

pub fn messages_for_bounded_projection(projection: &Value, turn_items: &[Value]) -> Vec<Value> {
    let mut retained_message_ids: HashSet<String> = HashSet::new();
    for item in turn_items {
        if item.get("messageId").is_some() {
            retained_message_ids.insert(js_string(item.get("messageId")));
        }
    }

    let runs: Vec<Value> = projection
        .get("runs")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let latest_run = runs.iter().fold(None::<&Value>, |latest, run| {
        let candidate_ordinal = run
            .get("ordinal")
            .and_then(Value::as_f64)
            .unwrap_or(f64::NEG_INFINITY);
        let latest_ordinal = latest
            .and_then(|latest: &Value| latest.get("ordinal"))
            .and_then(Value::as_f64)
            .unwrap_or(f64::NEG_INFINITY);
        if latest.is_none() || candidate_ordinal > latest_ordinal {
            Some(run)
        } else {
            latest
        }
    });
    let latest_run_id = latest_run.map(|run| js_string(run.get("id")));
    let mut retained_run_ids: HashSet<String> = HashSet::new();
    for run in &runs {
        let run_id = js_string(run.get("id"));
        let status = run.get("status").and_then(Value::as_str);
        if Some(&run_id) == latest_run_id.as_ref()
            || matches!(
                status,
                Some("preparing" | "starting" | "running" | "waiting" | "queued")
            )
        {
            retained_run_ids.insert(run_id);
            retained_message_ids.insert(js_string(run.get("userMessageId")));
        }
    }

    let messages = projection
        .get("messages")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    messages
        .into_iter()
        .filter(|message| {
            let run_id = message.get("runId");
            retained_message_ids.contains(&js_string(message.get("id")))
                || (run_id.is_none_or(|value| !value.is_null())
                    && retained_run_ids.contains(&js_string(run_id)))
                || message.get("delegatedCompletion").is_some()
                || message.get("workflowScript") == Some(&Value::Bool(true))
        })
        .collect()
}

pub fn select_deferred_work_page(
    items: &[HistoryRow],
    cursor: &str,
    through_entry_id: Option<&str>,
    snapshot_sequence: i64,
    row_encoded_bytes: Option<&dyn Fn(&HistoryRow) -> usize>,
) -> Result<SelectTimelinePageResult<HistoryRow>, InvalidThreadHistoryCursorError> {
    let decoded = decode_thread_history_cursor(cursor)?;
    let end = find_cursor_end_index(items, &decoded);
    let start = through_entry_id
        .and_then(|through| items.iter().position(|row| row.source_item_id == through));
    let Some(start) = start else {
        return Err(InvalidThreadHistoryCursorError);
    };
    if start >= end {
        return Err(InvalidThreadHistoryCursorError);
    }
    let anchor = &items[start];
    let filtered: Vec<HistoryRow> = items[start..end]
        .iter()
        .filter(|row| {
            row.source_thread_id == anchor.source_thread_id
                && row.item.get("runId") == anchor.item.get("runId")
                && row.item.get("attemptId") == anchor.item.get("attemptId")
                && is_deferrable_work_item(&row.item)
        })
        .cloned()
        .collect();
    Ok(select_older_timeline_page(
        &filtered,
        filtered.len() as i64,
        snapshot_sequence,
        Some(&THREAD_HISTORY_PAGE_POLICY),
        row_encoded_bytes,
        None,
    ))
}

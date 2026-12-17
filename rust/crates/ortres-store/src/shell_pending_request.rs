use serde_json::Value;

use crate::payload_scalars::{iso_millis, iso_time};
use crate::runtime_request_payload::{
    decode_shell_runtime_request, pending_runtime_request_summary,
};
use crate::shell_thread_rows::ShellThreadRow;
use crate::shell_turn_item::{
    ShellTurnItem, decode_shell_turn_item, link_card_still_asks, secret_request_as_pending_input,
};

/// The shell's `pendingRuntimeRequest`: `Some(Value::Null)` when there is none,
/// `None` when a payload column does not decode (Node fails the whole read then).
pub fn pending_runtime_request(row: &ShellThreadRow) -> Option<Value> {
    let latest_user_authored_message_at = match row.latest_user_authored_message_at.as_deref() {
        None => None,
        Some(text) => Some(iso_time(&Value::String(text.to_owned()))?),
    };
    let mut cards: Vec<ShellTurnItem> = Vec::new();
    if let Some(payload) = row.pending_secret_request_payload_json.as_deref() {
        cards.push(decode_shell_turn_item(payload)?);
    }
    if let Some(payload) = row.pending_link_request_payload_json.as_deref() {
        cards.push(decode_shell_turn_item(payload)?);
    }
    cards.retain(|card| {
        card.item_type != "link_request"
            || link_card_still_asks(card, latest_user_authored_message_at.as_deref())
    });

    let request = match row.pending_request_payload_json.as_deref() {
        Some(payload) => {
            let decoded = decode_shell_runtime_request(payload)?;
            Some(pending_runtime_request_summary(&decoded))
        }
        None => None,
    };

    let request_is_user_input = request
        .as_ref()
        .is_some_and(|value| value.get("kind").and_then(Value::as_str) == Some("user_input"));
    if (request.is_none() || request_is_user_input) && !cards.is_empty() {
        let mut selected: Option<&ShellTurnItem> = None;
        let mut selected_millis = i64::MIN;
        for card in &cards {
            let card_millis = iso_millis(&card.updated_at).unwrap_or(i64::MIN);
            if selected.is_none() || card_millis > selected_millis {
                selected = Some(card);
                selected_millis = card_millis;
            }
        }
        if let Some(card) = selected.and_then(secret_request_as_pending_input) {
            let card_wins = match request.as_ref() {
                None => true,
                Some(request) => {
                    let card_millis = card
                        .get("createdAt")
                        .and_then(Value::as_str)
                        .and_then(iso_millis);
                    let request_millis = request
                        .get("createdAt")
                        .and_then(Value::as_str)
                        .and_then(iso_millis);
                    matches!((card_millis, request_millis), (Some(card), Some(request)) if card >= request)
                }
            };
            if card_wins {
                return Some(card);
            }
        }
    }

    Some(request.unwrap_or(Value::Null))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    fn text(columns: &Value, key: &str) -> Option<String> {
        columns.get(key).and_then(Value::as_str).map(str::to_string)
    }

    fn row(columns: Value) -> ShellThreadRow {
        ShellThreadRow {
            thread_id: "x".to_owned(),
            payload_json: "{}".to_owned(),
            forked_from_run_source_thread_id: text(&columns, "forked_from_run_source_thread_id"),
            worktree_path: text(&columns, "worktree_path"),
            latest_run_id: text(&columns, "latest_run_id"),
            latest_run_status: text(&columns, "latest_run_status"),
            latest_run_requested_at: text(&columns, "latest_run_requested_at"),
            latest_run_started_at: text(&columns, "latest_run_started_at"),
            latest_run_completed_at: text(&columns, "latest_run_completed_at"),
            latest_run_stop_requested: 0,
            latest_run_background_wake: 0,
            active_run_id: text(&columns, "active_run_id"),
            active_run_status: text(&columns, "active_run_status"),
            activity_run_status: text(&columns, "activity_run_status"),
            activity_run_started_at: text(&columns, "activity_run_started_at"),
            last_error: text(&columns, "last_error"),
            terminal_failure_payload_json: text(&columns, "terminal_failure_payload_json"),
            blocking_run_id: text(&columns, "blocking_run_id"),
            blocking_run_requested_at: text(&columns, "blocking_run_requested_at"),
            blocking_run_started_at: text(&columns, "blocking_run_started_at"),
            blocking_run_completed_at: text(&columns, "blocking_run_completed_at"),
            blocking_run_stop_requested: 0,
            blocking_run_background_wake: 0,
            blocking_failure_payload_json: text(&columns, "blocking_failure_payload_json"),
            pending_request_payload_json: text(&columns, "pending_request_payload_json"),
            pending_secret_request_payload_json: text(
                &columns,
                "pending_secret_request_payload_json",
            ),
            pending_link_request_payload_json: text(&columns, "pending_link_request_payload_json"),
            latest_user_message_at: text(&columns, "latest_user_message_at"),
            latest_user_authored_message_at: text(&columns, "latest_user_authored_message_at"),
            has_actionable_proposed_plan: 0,
        }
    }

    fn assert_json(columns: Value, expected: &str) {
        let result = pending_runtime_request(&row(columns)).expect("decoded request");
        assert_eq!(serde_json::to_string(&result).unwrap(), expected);
    }

    #[test]
    fn cases() {
        assert_json(
            json!({"latest_user_authored_message_at": "2026-01-01T00:10:00.000Z"}),
            "null",
        );

        assert_json(
            json!({"pending_request_payload_json": "{\"id\":\"qb2\",\"nodeId\":\"nb1\",\"providerTurnId\":null,\"nativeRequestRef\":null,\"kind\":\"command\",\"status\":\"pending\",\"responseCapability\":{\"type\":\"live\",\"providerSessionId\":\"ps-b\"},\"createdAt\":\"2026-01-01T01:25:00.000Z\",\"resolvedAt\":null}"}),
            "{\"id\":\"qb2\",\"kind\":\"command\",\"createdAt\":\"2026-01-01T01:25:00.000Z\",\"blocking\":true}",
        );

        assert_json(
            json!({"pending_request_payload_json":"{\"id\":\"qd1\",\"nodeId\":\"nd1\",\"providerTurnId\":null,\"nativeRequestRef\":null,\"kind\":\"user_input\",\"status\":\"pending\",\"responseCapability\":{\"type\":\"message\"},\"createdAt\":\"2026-01-01T03:14:00.000Z\",\"resolvedAt\":null}","pending_link_request_payload_json":"{\"threadId\":\"d\",\"runId\":null,\"nodeId\":\"nd1\",\"providerThreadId\":null,\"providerTurnId\":null,\"nativeItemRef\":null,\"parentItemId\":null,\"ordinal\":1,\"status\":\"waiting\",\"title\":null,\"startedAt\":\"2026-01-01T03:15:00.000Z\",\"completedAt\":null,\"id\":\"id1\",\"updatedAt\":\"2026-01-01T03:16:00.000Z\",\"type\":\"link_request\",\"reason\":\"Link the VPS\",\"linkStatus\":\"pending\"}","latest_user_authored_message_at":"2026-01-01T03:05:00.000Z"}),
            "{\"id\":\"id1\",\"kind\":\"user_input\",\"createdAt\":\"2026-01-01T03:15:00.000Z\",\"blocking\":true,\"userOnly\":true}",
        );

        assert_json(
            json!({"pending_request_payload_json":"{\"id\":\"q-p1\",\"nodeId\":\"n-p1\",\"providerTurnId\":null,\"nativeRequestRef\":null,\"kind\":\"user_input\",\"status\":\"pending\",\"responseCapability\":{\"type\":\"message\"},\"createdAt\":\"2026-01-01T01:00:00.000Z\",\"resolvedAt\":null}","pending_secret_request_payload_json":"{\"threadId\":\"p1\",\"runId\":\"r-p1\",\"nodeId\":\"n-p1\",\"providerThreadId\":null,\"providerTurnId\":null,\"nativeItemRef\":null,\"parentItemId\":null,\"ordinal\":1,\"status\":\"waiting\",\"title\":null,\"startedAt\":null,\"completedAt\":null,\"id\":\"s-p1\",\"updatedAt\":\"2026-01-01T00:30:00.000Z\",\"type\":\"secret_request\",\"label\":\"API key\",\"reason\":\"Needed\",\"secretStatus\":\"pending\"}"}),
            "{\"id\":\"q-p1\",\"kind\":\"user_input\",\"createdAt\":\"2026-01-01T01:00:00.000Z\",\"blocking\":false}",
        );

        assert_json(
            json!({"pending_request_payload_json":"{\"id\":\"q-p2\",\"nodeId\":\"n-p2\",\"providerTurnId\":null,\"nativeRequestRef\":null,\"kind\":\"user_input\",\"status\":\"pending\",\"responseCapability\":{\"type\":\"message\"},\"createdAt\":\"2026-01-01T01:00:00.000Z\",\"resolvedAt\":null}","pending_secret_request_payload_json":"{\"threadId\":\"p2\",\"runId\":\"r-p2\",\"nodeId\":\"n-p2\",\"providerThreadId\":null,\"providerTurnId\":null,\"nativeItemRef\":null,\"parentItemId\":null,\"ordinal\":1,\"status\":\"waiting\",\"title\":null,\"startedAt\":\"2026-01-01T01:00:00.000Z\",\"completedAt\":null,\"id\":\"s-p2\",\"updatedAt\":\"2026-01-01T02:00:00.000Z\",\"type\":\"secret_request\",\"label\":\"API key\",\"reason\":\"Needed\",\"secretStatus\":\"pending\"}"}),
            "{\"id\":\"s-p2\",\"kind\":\"user_input\",\"createdAt\":\"2026-01-01T01:00:00.000Z\",\"blocking\":true,\"userOnly\":true}",
        );

        assert_json(
            json!({"pending_secret_request_payload_json":"{\"threadId\":\"p3\",\"runId\":\"r-p3\",\"nodeId\":\"n-p3\",\"providerThreadId\":null,\"providerTurnId\":null,\"nativeItemRef\":null,\"parentItemId\":null,\"ordinal\":1,\"status\":\"waiting\",\"title\":null,\"startedAt\":null,\"completedAt\":null,\"id\":\"s-p3\",\"updatedAt\":\"2026-01-01T01:10:00.000Z\",\"type\":\"secret_request\",\"label\":\"API key\",\"reason\":\"Needed\",\"secretStatus\":\"pending\"}","pending_link_request_payload_json":"{\"threadId\":\"p3\",\"runId\":null,\"nodeId\":\"n-p3\",\"providerThreadId\":null,\"providerTurnId\":null,\"nativeItemRef\":null,\"parentItemId\":null,\"ordinal\":1,\"status\":\"waiting\",\"title\":null,\"startedAt\":\"2026-01-01T01:35:00.000Z\",\"completedAt\":null,\"id\":\"l-p3\",\"updatedAt\":\"2026-01-01T01:50:00.000Z\",\"type\":\"link_request\",\"reason\":\"Link\",\"linkStatus\":\"pending\"}","latest_user_authored_message_at":"2026-01-01T01:40:00.000Z"}),
            "{\"id\":\"s-p3\",\"kind\":\"user_input\",\"createdAt\":\"2026-01-01T01:10:00.000Z\",\"blocking\":true,\"userOnly\":true}",
        );

        assert_json(
            json!({"pending_secret_request_payload_json":"{\"threadId\":\"p4\",\"runId\":\"r-p4\",\"nodeId\":null,\"providerThreadId\":null,\"providerTurnId\":null,\"nativeItemRef\":null,\"parentItemId\":null,\"ordinal\":1,\"status\":\"waiting\",\"title\":null,\"startedAt\":null,\"completedAt\":null,\"id\":\"s-p4\",\"updatedAt\":\"2026-01-01T01:10:00.000Z\",\"type\":\"secret_request\",\"label\":\"API key\",\"reason\":\"Needed\",\"secretStatus\":\"pending\"}"}),
            "null",
        );

        assert_json(
            json!({"pending_request_payload_json":"{\"id\":\"q-p5\",\"nodeId\":\"n-p5\",\"providerTurnId\":null,\"nativeRequestRef\":null,\"kind\":\"command\",\"status\":\"pending\",\"responseCapability\":{\"type\":\"not_resumable\",\"reason\":\"restart\"},\"createdAt\":\"2026-01-01T01:00:00.000Z\",\"resolvedAt\":null}","pending_secret_request_payload_json":"{\"threadId\":\"p5\",\"runId\":\"r-p5\",\"nodeId\":\"n-p5\",\"providerThreadId\":null,\"providerTurnId\":null,\"nativeItemRef\":null,\"parentItemId\":null,\"ordinal\":1,\"status\":\"waiting\",\"title\":null,\"startedAt\":null,\"completedAt\":null,\"id\":\"s-p5\",\"updatedAt\":\"2026-01-01T03:00:00.000Z\",\"type\":\"secret_request\",\"label\":\"API key\",\"reason\":\"Needed\",\"secretStatus\":\"pending\"}"}),
            "{\"id\":\"q-p5\",\"kind\":\"command\",\"createdAt\":\"2026-01-01T01:00:00.000Z\",\"blocking\":true}",
        );

        assert_json(
            json!({"pending_secret_request_payload_json":"{\"threadId\":\"p6\",\"runId\":\"r-p6\",\"nodeId\":\"n-p6\",\"providerThreadId\":null,\"providerTurnId\":null,\"nativeItemRef\":null,\"parentItemId\":null,\"ordinal\":1,\"status\":\"waiting\",\"title\":null,\"startedAt\":null,\"completedAt\":null,\"id\":\"s-p6\",\"updatedAt\":\"2026-01-01T02:00:00.000Z\",\"type\":\"secret_request\",\"label\":\"API key\",\"reason\":\"Needed\",\"secretStatus\":\"pending\"}","pending_link_request_payload_json":"{\"threadId\":\"p6\",\"runId\":null,\"nodeId\":\"n-p6\",\"providerThreadId\":null,\"providerTurnId\":null,\"nativeItemRef\":null,\"parentItemId\":null,\"ordinal\":1,\"status\":\"waiting\",\"title\":null,\"startedAt\":\"2026-01-01T01:59:00.000Z\",\"completedAt\":null,\"id\":\"l-p6\",\"updatedAt\":\"2026-01-01T02:00:00.000Z\",\"type\":\"link_request\",\"reason\":\"Link\",\"linkStatus\":\"pending\"}"}),
            "{\"id\":\"s-p6\",\"kind\":\"user_input\",\"createdAt\":\"2026-01-01T02:00:00.000Z\",\"blocking\":true,\"userOnly\":true}",
        );

        assert_eq!(
            pending_runtime_request(&row(
                json!({"pending_request_payload_json":"{\"id\":\"q\"}"})
            )),
            None
        );

        assert_eq!(
            pending_runtime_request(&row(
                json!({"latest_user_authored_message_at":"not-a-time"})
            )),
            None
        );
    }
}

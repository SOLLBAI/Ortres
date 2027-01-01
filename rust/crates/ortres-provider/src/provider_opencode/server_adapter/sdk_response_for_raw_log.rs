#![allow(dead_code)]

//! Port of `packages/provider-opencode/src/server/adapter.ts` lines 606–910 (part 3): the raw log
//! view of an SDK response, the fork boundary and the readers of a `ToolPart`.
//!
//! The permission functions of these lines are in `server_open_code_runtime_permissions`.

use serde_json::{Value, json};

use super::active_open_code_turn::{date_time_from_epoch, record_string};
use crate::provider_opencode::server_tool_items::open_code_command_failed;

/// `sdkResponseForRawLog`. An event subscription's `stream` has no JSON form; callers pass an
/// object with that key.
pub fn sdk_response_for_raw_log(value: &Value) -> Value {
    let Some(fields) = value.as_object() else {
        return value.clone();
    };
    if let Some(data) = fields.get("data") {
        return json!({ "data": data });
    }
    if fields.contains_key("stream") {
        return json!({ "subscribed": true });
    }
    value.clone()
}

/// `openCodeBoundaryAfterProviderTurn`. Boundaries are exclusive: use the next user message, or
/// omit at head to retain the selected turn.
pub fn open_code_boundary_after_provider_turn(
    provider_turns: &[Value],
    selected_provider_turn_id: &str,
) -> Option<String> {
    let ordinal = |turn: &Value| turn["ordinal"].as_i64().unwrap_or_default();
    let selected = provider_turns
        .iter()
        .find(|turn| turn["id"] == selected_provider_turn_id)?;
    let mut later: Vec<&Value> = provider_turns
        .iter()
        .filter(|turn| ordinal(turn) > ordinal(selected))
        .collect();
    later.sort_by_key(|turn| ordinal(turn));
    later
        .into_iter()
        .find_map(|turn| turn["nativeTurnRef"]["nativeId"].as_str())
        .map(str::to_owned)
}

fn state_status(part: &Value) -> &str {
    part["state"]["status"].as_str().unwrap_or_default()
}

/// `toolStatus`: the status of the tool's execution node and of its turn item.
pub fn tool_status(part: &Value) -> (&'static str, &'static str) {
    let state = &part["state"];
    let tool = part["tool"].as_str().unwrap_or_default();
    let status = match state_status(part) {
        "running" => "running",
        "completed" if open_code_command_failed(tool, state.get("metadata")) => "failed",
        "completed" => "completed",
        // Stop marks in-flight tools this way; OpenCode's own UI shows them as cancelled.
        "error"
            if state["metadata"]["interrupted"] == true
                || state["error"] == "Tool execution aborted"
                || (tool == "task" && state["error"] == "Task cancelled") =>
        {
            "interrupted"
        }
        "error" => "failed",
        _ => "pending",
    };
    (status, status)
}

/// `toolInput`.
pub fn tool_input(part: &Value) -> Value {
    part["state"]["input"].clone()
}

/// `toolOutput`, without the NULs of a Windows program that writes UTF-16.
pub fn tool_output(part: &Value) -> Option<String> {
    let output = match state_status(part) {
        "completed" => &part["state"]["output"],
        "error" => &part["state"]["error"],
        _ => return None,
    };
    output.as_str().map(|output| output.replace('\0', ""))
}

/// `toolStartedAt`, over ISO times.
pub fn tool_started_at(part: &Value, now: &str) -> String {
    let start = part["state"]["time"].get("start");
    date_time_from_epoch(start.filter(|_| state_status(part) != "pending"), now)
}

/// `toolCompletedAt`, over ISO times.
pub fn tool_completed_at(part: &Value, now: &str) -> Option<String> {
    matches!(state_status(part), "completed" | "error")
        .then(|| date_time_from_epoch(part["state"]["time"].get("end"), now))
}

/// `toolTitle`.
pub fn tool_title(part: &Value) -> Option<String> {
    match state_status(part) {
        "running" | "completed" => part["state"]["title"].as_str().map(str::to_owned),
        _ => None,
    }
}

/// The metadata of a tool that has started.
pub(super) fn started_metadata(part: &Value) -> &Value {
    match state_status(part) {
        "running" | "completed" | "error" => &part["state"]["metadata"],
        _ => &Value::Null,
    }
}

/// `toolModel`.
pub fn tool_model(part: &Value) -> Option<String> {
    let model = &started_metadata(part)["model"];
    let provider_id = record_string(model, &["providerID", "providerId"])?;
    let model_id = record_string(model, &["modelID", "modelId", "id"])?;
    Some(format!("{provider_id}/{model_id}"))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    const NOW: &str = "2026-01-01T00:00:00.000Z";

    #[test]
    fn raw_logs_keep_only_the_data_of_a_response() {
        assert_eq!(
            sdk_response_for_raw_log(&json!({ "data": [1], "request": {}, "response": {} })),
            json!({ "data": [1] })
        );
        assert_eq!(
            sdk_response_for_raw_log(&json!({ "stream": {} })),
            json!({ "subscribed": true })
        );
        assert_eq!(
            sdk_response_for_raw_log(&json!({ "error": "x" })),
            json!({ "error": "x" })
        );
        assert_eq!(sdk_response_for_raw_log(&json!("text")), json!("text"));
    }

    fn provider_turn(id: &str, ordinal: i64, native_id: Option<&str>) -> Value {
        json!({
            "id": id,
            "nativeTurnRef": native_id.map(|native_id| json!({
                "driver": "opencode",
                "nativeId": native_id,
                "strength": "weak",
            })),
            "ordinal": ordinal,
            "status": "completed",
        })
    }

    // adapter.test.ts:5276
    #[test]
    fn uses_the_next_native_user_message_as_the_exclusive_fork_and_revert_boundary() {
        let first = provider_turn("turn:first", 1, Some("msg-user-1"));
        let synthetic = provider_turn("turn:synthetic", 2, None);
        let third = provider_turn("turn:third", 3, Some("msg-user-3"));

        assert_eq!(
            open_code_boundary_after_provider_turn(
                &[third.clone(), first.clone(), synthetic.clone()],
                "turn:first"
            )
            .as_deref(),
            Some("msg-user-3")
        );
        let turns = [first, synthetic, third];
        assert_eq!(
            open_code_boundary_after_provider_turn(&turns, "turn:third"),
            None
        );
        assert_eq!(
            open_code_boundary_after_provider_turn(&turns, "turn:unknown"),
            None
        );
    }

    fn part(tool: &str, state: Value) -> Value {
        json!({ "type": "tool", "tool": tool, "state": state })
    }

    #[test]
    fn tool_statuses() {
        for (tool, state, expected) in [
            ("bash", json!({ "status": "pending" }), "pending"),
            ("bash", json!({ "status": "running" }), "running"),
            ("bash", json!({ "status": "completed" }), "completed"),
            (
                "bash",
                json!({ "status": "completed", "metadata": { "exit": 1 } }),
                "failed",
            ),
            (
                "read",
                json!({ "status": "completed", "metadata": { "exit": 1 } }),
                "completed",
            ),
            ("bash", json!({ "status": "error", "error": "x" }), "failed"),
            (
                "bash",
                json!({ "status": "error", "error": "x", "metadata": { "interrupted": true } }),
                "interrupted",
            ),
            (
                "bash",
                json!({ "status": "error", "error": "Tool execution aborted" }),
                "interrupted",
            ),
            (
                "task",
                json!({ "status": "error", "error": "Task cancelled" }),
                "interrupted",
            ),
            (
                "bash",
                json!({ "status": "error", "error": "Task cancelled" }),
                "failed",
            ),
        ] {
            let status = tool_status(&part(tool, state.clone()));
            assert_eq!(status, (expected, expected), "{state}");
        }
    }

    #[test]
    fn tool_fields_depend_on_the_state() {
        let state = |status: &str| {
            part(
                "task",
                json!({
                    "status": status,
                    "input": { "prompt": "go" },
                    "output": "done",
                    "error": "broken",
                    "title": "Task",
                    "time": { "start": 1000, "end": 2000 },
                    "metadata": { "model": { "providerId": "anthropic", "id": "opus" } },
                }),
            )
        };
        let start = "1970-01-01T00:00:01.000Z";
        let end = Some("1970-01-01T00:00:02.000Z".to_owned());
        let model = Some("anthropic/opus".to_owned());

        let pending = state("pending");
        assert_eq!(tool_input(&pending), json!({ "prompt": "go" }));
        assert_eq!(tool_output(&pending), None);
        assert_eq!(tool_started_at(&pending, NOW), NOW);
        assert_eq!(tool_completed_at(&pending, NOW), None);
        assert_eq!(tool_title(&pending), None);
        assert_eq!(tool_model(&pending), None);

        let running = state("running");
        assert_eq!(tool_output(&running), None);
        assert_eq!(tool_started_at(&running, NOW), start);
        assert_eq!(tool_completed_at(&running, NOW), None);
        assert_eq!(tool_title(&running).as_deref(), Some("Task"));
        assert_eq!(tool_model(&running), model);

        let completed = state("completed");
        assert_eq!(tool_output(&completed).as_deref(), Some("done"));
        assert_eq!(tool_completed_at(&completed, NOW), end);
        assert_eq!(tool_title(&completed).as_deref(), Some("Task"));

        let error = state("error");
        assert_eq!(tool_output(&error).as_deref(), Some("broken"));
        assert_eq!(tool_completed_at(&error, NOW), end);
        assert_eq!(tool_title(&error), None);
        assert_eq!(tool_model(&error), model);
    }
}

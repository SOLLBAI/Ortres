use std::collections::{HashMap, HashSet};

use serde::Serialize;
use serde_json::Value;

pub const CLAUDE_SCHEDULED_WAKEUP_EARLY_FIRE_MARGIN_MS: u64 = 120_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingBackgroundTaskKind {
    Command,
    Monitor,
    BackgroundTask,
}

/// The fields of `OrchestrationV2PendingBackgroundTask` that Claude fills, in wire order
/// (`kind` last). Serializes like Node's `Schema.encodeSync(OrchestrationV2PendingBackgroundTask)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingBackgroundTask {
    pub task_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_task_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_item_id: Option<String>,
    /// Only ever `Some(true)`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub awaited: Option<bool>,
    pub kind: PendingBackgroundTaskKind,
}

/// JavaScript's `trim()` whitespace.
fn is_js_trim_space(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'..='\u{000D}'
            | '\u{0020}'
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
            | '\u{FEFF}'
    )
}

fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_trim_space)
}

pub fn claude_scheduled_wakeup_task() -> PendingBackgroundTask {
    PendingBackgroundTask {
        task_id: "claude-scheduled-wakeup".to_string(),
        description: Some("Scheduled wakeup".to_string()),
        parent_task_id: None,
        native_item_id: None,
        awaited: None,
        kind: PendingBackgroundTaskKind::BackgroundTask,
    }
}

pub fn is_claude_opaque_background_task_type(task_type: Option<&str>) -> bool {
    task_type == Some("local_bash")
}

pub fn claude_pending_background_task(
    task_id: &str,
    task_type: Option<&str>,
    started_by_monitor: bool,
    description: Option<&str>,
    parent_task_id: Option<&Value>,
    tool_use_id: Option<&str>,
) -> PendingBackgroundTask {
    let kind = if started_by_monitor {
        PendingBackgroundTaskKind::Monitor
    } else if is_claude_opaque_background_task_type(task_type) {
        PendingBackgroundTaskKind::Command
    } else {
        PendingBackgroundTaskKind::BackgroundTask
    };
    PendingBackgroundTask {
        task_id: task_id.to_string(),
        description: description
            .filter(|description| !js_trim(description).is_empty())
            .map(str::to_string),
        parent_task_id: parent_task_id
            .and_then(Value::as_str)
            .filter(|parent| !js_trim(parent).is_empty())
            .map(str::to_string),
        native_item_id: tool_use_id.map(str::to_string),
        awaited: None,
        kind,
    }
}

pub fn claude_task_type_from_sdk_message(message: &Value) -> Option<String> {
    message
        .get("task_type")
        .and_then(Value::as_str)
        .map(str::to_string)
}

pub fn is_claude_non_subagent_task(message: &Value) -> bool {
    is_claude_opaque_background_task_type(claude_task_type_from_sdk_message(message).as_deref())
}

pub fn is_claude_background_tasks_changed_message(message: &Value) -> bool {
    message.get("type").and_then(Value::as_str) == Some("system")
        && message.get("subtype").and_then(Value::as_str) == Some("background_tasks_changed")
}

pub fn is_claude_turn_start_message(message: &Value) -> bool {
    message.get("type").and_then(Value::as_str) == Some("system")
        && message.get("subtype").and_then(Value::as_str) == Some("init")
}

pub fn is_claude_root_turn_frame(message: &Value) -> bool {
    if is_claude_turn_start_message(message) {
        return true;
    }
    let kind = message.get("type").and_then(Value::as_str);
    (kind == Some("user") || kind == Some("assistant") || kind == Some("stream_event"))
        && message.get("parent_tool_use_id").is_none_or(Value::is_null)
}

pub fn is_claude_local_command_echo(message: &Value) -> bool {
    if message.get("type").and_then(Value::as_str) != Some("user") {
        return false;
    }
    if message.get("isReplay").and_then(Value::as_bool) != Some(true) {
        return false;
    }
    message
        .get("message")
        .and_then(|message| message.get("content"))
        .and_then(Value::as_str)
        .is_some_and(|content| content.starts_with("<local-command-stdout>"))
}

/// `roster` in insertion order.
pub fn claude_pending_background_tasks_from_roster(
    roster: &[PendingBackgroundTask],
    awaited_task_ids: &HashSet<String>,
) -> Vec<PendingBackgroundTask> {
    roster
        .iter()
        .map(|task| {
            if awaited_task_ids.contains(&task.task_id) {
                let mut awaited = task.clone();
                awaited.awaited = Some(true);
                awaited
            } else {
                task.clone()
            }
        })
        .collect()
}

/// `monitor_tasks`: task ids a `Monitor` tool started; `tool_use_ids`: task id → tool use id.
pub fn parse_claude_background_task_entry(
    entry: &Value,
    monitor_tasks: &HashSet<String>,
    tool_use_ids: &HashMap<String, String>,
) -> Option<PendingBackgroundTask> {
    let object = entry.as_object()?;
    let task_id = object
        .get("task_id")
        .and_then(Value::as_str)
        .filter(|task_id| !task_id.is_empty())?;
    let task_type = object.get("task_type").and_then(Value::as_str);
    if !is_claude_opaque_background_task_type(task_type) {
        return None;
    }
    let description = object.get("description").and_then(Value::as_str);
    Some(claude_pending_background_task(
        task_id,
        task_type,
        monitor_tasks.contains(task_id),
        description,
        object.get("parent_task_id"),
        tool_use_ids.get(task_id).map(String::as_str),
    ))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    fn monitor_tasks() -> HashSet<String> {
        HashSet::from(["b2".to_string()])
    }

    fn tool_use_ids() -> HashMap<String, String> {
        HashMap::from([
            ("b1".to_string(), "toolu_1".to_string()),
            ("b2".to_string(), "toolu_2".to_string()),
        ])
    }

    fn encoded(entry: Value) -> Option<String> {
        parse_claude_background_task_entry(&entry, &monitor_tasks(), &tool_use_ids())
            .map(|task| serde_json::to_string(&task).expect("encode entry"))
    }

    #[test]
    fn parses_background_task_entries() {
        let cases: &[(Value, Option<&str>)] = &[
            (
                json!({"task_id":"b1","task_type":"local_bash","description":"npm test","parent_task_id":"agent-1"}),
                Some(
                    r#"{"taskId":"b1","description":"npm test","parentTaskId":"agent-1","nativeItemId":"toolu_1","kind":"command"}"#,
                ),
            ),
            (
                json!({"task_id":"b2","task_type":"local_bash","description":"  ","parent_task_id":"  "}),
                Some(r#"{"taskId":"b2","nativeItemId":"toolu_2","kind":"monitor"}"#),
            ),
            (
                json!({"task_id":"b3","task_type":"local_bash","description":5}),
                Some(r#"{"taskId":"b3","kind":"command"}"#),
            ),
            (json!({"task_id":"b4","task_type":"local_agent"}), None),
            (json!({"task_id":"","task_type":"local_bash"}), None),
            (json!({"task_type":"local_bash"}), None),
            (json!(null), None),
            (json!("x"), None),
        ];
        for (entry, expected) in cases {
            assert_eq!(
                encoded(entry.clone()).as_deref(),
                *expected,
                "entry: {entry:?}"
            );
        }
        assert_eq!(
            encoded(json!({"task_id":"b5","task_type":"local_bash","description":"  hi  "}))
                .as_deref(),
            Some(r#"{"taskId":"b5","description":"  hi  ","kind":"command"}"#)
        );
    }

    #[test]
    fn builds_roster_with_awaited_flags() {
        let b1 = parse_claude_background_task_entry(
            &json!({"task_id":"b1","task_type":"local_bash","description":"npm test","parent_task_id":"agent-1"}),
            &monitor_tasks(),
            &tool_use_ids(),
        )
        .expect("b1");
        let b2 = parse_claude_background_task_entry(
            &json!({"task_id":"b2","task_type":"local_bash","description":"  ","parent_task_id":"  "}),
            &monitor_tasks(),
            &tool_use_ids(),
        )
        .expect("b2");
        let awaited = HashSet::from(["b2".to_string()]);
        let roster = claude_pending_background_tasks_from_roster(&[b1, b2], &awaited);
        assert_eq!(
            roster
                .iter()
                .map(|task| serde_json::to_string(task).expect("encode roster"))
                .collect::<Vec<_>>(),
            vec![
                r#"{"taskId":"b1","description":"npm test","parentTaskId":"agent-1","nativeItemId":"toolu_1","kind":"command"}"#.to_string(),
                r#"{"taskId":"b2","nativeItemId":"toolu_2","awaited":true,"kind":"monitor"}"#.to_string(),
            ]
        );
    }

    #[test]
    fn encodes_scheduled_wakeup_task() {
        assert_eq!(
            serde_json::to_string(&claude_scheduled_wakeup_task()).expect("encode wakeup"),
            r#"{"taskId":"claude-scheduled-wakeup","description":"Scheduled wakeup","kind":"background_task"}"#
        );
        assert_eq!(CLAUDE_SCHEDULED_WAKEUP_EARLY_FIRE_MARGIN_MS, 120_000);
    }

    #[test]
    fn checks_sdk_messages() {
        // (turn start, tasks changed, non-subagent task, root frame, local-command echo, task type)
        type Expected = (bool, bool, bool, bool, bool, Option<&'static str>);
        let cases: Vec<(Value, Expected)> = vec![
            (
                json!({"type":"system","subtype":"init"}),
                (true, false, false, true, false, None),
            ),
            (
                json!({"type":"system","subtype":"background_tasks_changed"}),
                (false, true, false, false, false, None),
            ),
            (
                json!({"type":"system","subtype":"task_started","task_type":"local_bash"}),
                (false, false, true, false, false, Some("local_bash")),
            ),
            (
                json!({"type":"system","subtype":"task_started","task_type":"local_agent"}),
                (false, false, false, false, false, Some("local_agent")),
            ),
            (
                json!({"type":"user","parent_tool_use_id":null,"message":{"content":"hi"}}),
                (false, false, false, true, false, None),
            ),
            (
                json!({"type":"user","message":{"content":"hi"}}),
                (false, false, false, true, false, None),
            ),
            (
                json!({"type":"assistant","parent_tool_use_id":"p","message":{"content":[]}}),
                (false, false, false, false, false, None),
            ),
            (
                json!({"type":"stream_event","parent_tool_use_id":null}),
                (false, false, false, true, false, None),
            ),
            (
                json!({"type":"result"}),
                (false, false, false, false, false, None),
            ),
            (
                json!({"type":"user","isReplay":true,"message":{"content":"<local-command-stdout>Set model</local-command-stdout>"}}),
                (false, false, false, true, true, None),
            ),
            (
                json!({"type":"user","isReplay":false,"message":{"content":"<local-command-stdout>x"}}),
                (false, false, false, true, false, None),
            ),
            (
                json!({"type":"user","isReplay":true,"message":{"content":[{"type":"text","text":"<local-command-stdout>"}]}}),
                (false, false, false, true, false, None),
            ),
        ];
        for (message, expected) in cases {
            let actual = (
                is_claude_turn_start_message(&message),
                is_claude_background_tasks_changed_message(&message),
                is_claude_non_subagent_task(&message),
                is_claude_root_turn_frame(&message),
                is_claude_local_command_echo(&message),
                claude_task_type_from_sdk_message(&message)
                    .as_deref()
                    .map(str::to_string),
            );
            // Compare the task type separately to keep the tuple types simple.
            let actual = (
                actual.0,
                actual.1,
                actual.2,
                actual.3,
                actual.4,
                actual.5.as_deref(),
            );
            assert_eq!(actual, expected, "message: {message:?}");
        }
    }
}

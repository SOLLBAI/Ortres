use std::cmp::Ordering;
use std::collections::HashSet;

use serde_json::Value;

use crate::semver::compare_semver_versions;

pub const CONTEXT_WINDOW_FULL_ERROR: &str = "Claude stopped: the prompt exceeds the model's context window. Run /compact or start a new thread.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaudeTerminalStatus {
    Completed,
    Interrupted,
    Failed,
    Cancelled,
}

impl ClaudeTerminalStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            ClaudeTerminalStatus::Completed => "completed",
            ClaudeTerminalStatus::Interrupted => "interrupted",
            ClaudeTerminalStatus::Failed => "failed",
            ClaudeTerminalStatus::Cancelled => "cancelled",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaudePromptEchoMode {
    Unknown,
    Acknowledged,
    Early,
    ResultOnly,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudePromptLifecycle {
    pub uuid: String,
    pub state: String,
}

fn string_field<'a>(message: &'a Value, key: &str) -> Option<&'a str> {
    message.get(key).and_then(Value::as_str)
}

fn reason(message: &Value) -> Option<&str> {
    string_field(message, "terminal_reason")
}

fn is_success(message: &Value) -> bool {
    string_field(message, "subtype") == Some("success")
}

fn is_error_true(message: &Value) -> bool {
    message.get("is_error") == Some(&Value::Bool(true))
}

fn number_equals(value: Option<&Value>, expected: f64) -> bool {
    value.and_then(Value::as_f64) == Some(expected)
}

fn errors_array(message: &Value) -> &[Value] {
    message
        .get("errors")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn js_value_string(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "null".to_owned(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => number.to_string(),
        Value::Array(items) => items
            .iter()
            .map(|item| {
                if item.is_null() {
                    String::new()
                } else {
                    js_value_string(item)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_owned(),
    }
}

/// `message` is always the whole SDK message JSON.
pub fn result_user_facing_error(message: &Value) -> Option<String> {
    let errors = errors_array(message);
    if is_success(message) && !is_error_true(message) {
        return None;
    }
    errors.iter().find_map(|error| {
        let text = error.as_str()?;
        if text.starts_with("[ede_diagnostic]") {
            None
        } else {
            Some(text.to_owned())
        }
    })
}

pub fn terminal_result_error(reason: Option<&str>, failure_hint: Option<&str>) -> Option<String> {
    let text = match reason {
        Some("api_error") => failure_hint.unwrap_or("Claude gave up after repeated API errors."),
        Some("malformed_tool_use_exhausted") => {
            "Claude gave up after repeated malformed tool calls."
        }
        Some("budget_exhausted") => "Claude stopped: the turn's token budget was exhausted.",
        Some("structured_output_retry_exhausted") => {
            "Claude could not produce the requested structured output."
        }
        Some("tool_deferred_unavailable") => {
            "Claude could not resume a deferred tool call: the tool is no longer available."
        }
        Some("turn_setup_failed") => "Claude could not start the turn.",
        Some("blocking_limit") => failure_hint.unwrap_or(CONTEXT_WINDOW_FULL_ERROR),
        Some("rapid_refill_breaker") => {
            "Claude stopped: the context refilled too quickly after compaction."
        }
        Some("prompt_too_long") => CONTEXT_WINDOW_FULL_ERROR,
        Some("image_error") => {
            "Claude stopped: an image in the conversation could not be processed."
        }
        Some("model_error") => "Claude stopped: the model returned an error.",
        _ => return None,
    };
    Some(text.to_owned())
}

pub fn is_overloaded_result(message: &Value) -> bool {
    is_success(message) && number_equals(message.get("api_error_status"), 529.0)
}

pub fn terminal_status_from_result(
    message: &Value,
    failure_hint: Option<&str>,
) -> ClaudeTerminalStatus {
    if matches!(reason(message), Some("aborted_tools" | "aborted_streaming")) {
        return ClaudeTerminalStatus::Interrupted;
    }
    if is_success(message) {
        let failed = is_overloaded_result(message)
            || number_equals(message.get("api_error_status"), 429.0)
            || terminal_result_error(reason(message), failure_hint).is_some()
            || (is_error_true(message) && failure_hint.is_some());
        return if failed {
            ClaudeTerminalStatus::Failed
        } else {
            ClaudeTerminalStatus::Completed
        };
    }
    let error_text = errors_array(message)
        .iter()
        .map(js_value_string)
        .collect::<Vec<_>>()
        .join("\n")
        .to_lowercase();
    if error_text.contains("interrupt") {
        ClaudeTerminalStatus::Interrupted
    } else if error_text.contains("cancel") {
        ClaudeTerminalStatus::Cancelled
    } else {
        ClaudeTerminalStatus::Failed
    }
}

pub fn is_claude_active_steering_abort_result(message: &Value) -> bool {
    matches!(reason(message), Some("aborted_streaming" | "aborted_tools"))
}

pub fn is_claude_prompt_echo_gated_frame(message: &Value) -> bool {
    match string_field(message, "type") {
        Some("assistant" | "stream_event" | "user") => {
            message.get("parent_tool_use_id") == Some(&Value::Null)
        }
        Some("result") => true,
        _ => false,
    }
}

pub fn claude_frame_tool_use_ids(message: &Value) -> Vec<String> {
    let mut ids = Vec::new();
    if let Some(parent) = string_field(message, "parent_tool_use_id") {
        ids.push(parent.to_owned());
    }
    if string_field(message, "type") == Some("system")
        && let Some(tool_use_id) = string_field(message, "tool_use_id")
    {
        ids.push(tool_use_id.to_owned());
    }
    ids
}

pub fn claude_echoed_prompt_uuids(message: &Value) -> Vec<String> {
    if let Some(Value::Array(entries)) = message.get("user_message_uuids") {
        return entries
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
    }
    match string_field(message, "user_message_uuid") {
        Some(uuid) => vec![uuid.to_owned()],
        None => Vec::new(),
    }
}

pub fn claude_prompt_lifecycle(message: &Value) -> Option<ClaudePromptLifecycle> {
    if string_field(message, "type") != Some("command_lifecycle") {
        return None;
    }
    let uuid = string_field(message, "command_uuid")?;
    let state = string_field(message, "state")?;
    Some(ClaudePromptLifecycle {
        uuid: uuid.to_owned(),
        state: state.to_owned(),
    })
}

fn origin_kind(message: &Value) -> Option<&str> {
    let origin = message.get("origin")?.as_object()?;
    origin.get("kind").and_then(Value::as_str)
}

pub fn is_claude_result_for_other_turn(
    message: &Value,
    prompt_uuid: &str,
    steer_uuids: &HashSet<String>,
    prompt_echo_mode: ClaudePromptEchoMode,
) -> bool {
    let echoed = claude_echoed_prompt_uuids(message);
    if !echoed.is_empty() {
        return !echoed
            .iter()
            .any(|uuid| uuid == prompt_uuid || steer_uuids.contains(uuid));
    }
    prompt_echo_mode != ClaudePromptEchoMode::Unknown
        && matches!(message.get("origin"), Some(Value::Object(origin)) if origin.get("kind").and_then(Value::as_str) != Some("human"))
}

pub fn is_claude_task_notification_origin_result(message: &Value) -> bool {
    string_field(message, "type") == Some("result")
        && origin_kind(message) == Some("task-notification")
}

pub fn is_claude_empty_task_notification_success(message: &Value) -> bool {
    is_claude_task_notification_origin_result(message)
        && is_success(message)
        && !is_error_true(message)
        && number_equals(message.get("num_turns"), 0.0)
        && string_field(message, "result") == Some("")
        && terminal_status_from_result(message, None) == ClaudeTerminalStatus::Completed
}

fn js_is_space(c: char) -> bool {
    matches!(
        c,
        '\u{9}'..='\u{d}'
            | '\u{20}'
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

fn js_trim(text: &str) -> &str {
    text.trim_matches(js_is_space)
}

fn take_version(input: &str) -> Option<(&str, &str)> {
    let bytes = input.as_bytes();
    let mut at = 0usize;
    for part in 0..3 {
        let start = at;
        while at < bytes.len() && bytes[at].is_ascii_digit() {
            at += 1;
        }
        if at == start {
            return None;
        }
        if part < 2 && bytes.get(at) != Some(&b'.') {
            return None;
        }
        if part < 2 {
            at += 1;
        }
    }
    let version = input.get(..at)?;
    let rest = input.get(at..)?;
    Some((version, rest))
}

pub fn claude_rewritten_version(message: &Value, session_version: Option<&str>) -> Option<String> {
    if !is_success(message) || reason(message) != Some("api_error") {
        return None;
    }
    let result = string_field(message, "result")?;
    let trimmed = js_trim(result);
    let rest = trimmed.strip_prefix("API Error: 400 Claude Code ")?;
    let (reported, rest) = take_version(rest)?;
    let rest = rest.strip_prefix(" does not support this model; version ")?;
    let (required, rest) = take_version(rest)?;
    rest.strip_prefix(" or newer is required.")?;
    let session = session_version?;
    if compare_semver_versions(reported, session) == Ordering::Less
        && compare_semver_versions(session, required) != Ordering::Less
    {
        Some(reported.to_owned())
    } else {
        None
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn merge(base: &mut Value, extra: Value) {
        if let (Some(target), Some(source)) = (base.as_object_mut(), extra.as_object()) {
            for (key, value) in source {
                target.insert(key.clone(), value.clone());
            }
        }
    }

    fn ok(extra: Value) -> Value {
        let mut base = json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "result": "done",
            "num_turns": 1,
        });
        merge(&mut base, extra);
        base
    }

    fn err(extra: Value) -> Value {
        let mut base = json!({
            "type": "result",
            "subtype": "error_during_execution",
            "is_error": true,
            "errors": [],
            "num_turns": 1,
        });
        merge(&mut base, extra);
        base
    }

    fn tn(extra: Value) -> Value {
        let mut overrides = json!({
            "origin": {"kind": "task-notification"},
            "num_turns": 0,
            "result": "",
        });
        merge(&mut overrides, extra);
        ok(overrides)
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    fn check_status(
        message: Value,
        hint: Option<&str>,
        status: ClaudeTerminalStatus,
        user_facing: Option<&str>,
        terminal_error: Option<&str>,
    ) {
        assert_eq!(terminal_status_from_result(&message, hint), status);
        assert_eq!(
            result_user_facing_error(&message),
            user_facing.map(str::to_owned)
        );
        assert_eq!(
            terminal_result_error(reason(&message), hint),
            terminal_error.map(str::to_owned)
        );
    }

    #[test]
    fn status_table_matches_node() {
        check_status(
            ok(json!({})),
            None,
            ClaudeTerminalStatus::Completed,
            None,
            None,
        );
        check_status(
            ok(json!({"terminal_reason": "aborted_tools"})),
            None,
            ClaudeTerminalStatus::Interrupted,
            None,
            None,
        );
        check_status(
            err(json!({"terminal_reason": "aborted_streaming", "errors": ["boom"]})),
            None,
            ClaudeTerminalStatus::Interrupted,
            Some("boom"),
            None,
        );
        check_status(
            ok(json!({"api_error_status": 529})),
            None,
            ClaudeTerminalStatus::Failed,
            None,
            None,
        );
        check_status(
            ok(json!({
                "api_error_status": 429,
                "is_error": true,
                "result": "API Error: 429 {}",
            })),
            None,
            ClaudeTerminalStatus::Failed,
            None,
            None,
        );
        let api_error = ok(json!({
            "terminal_reason": "api_error",
            "is_error": true,
            "result": "API Error: 500 Internal",
        }));
        check_status(
            api_error.clone(),
            None,
            ClaudeTerminalStatus::Failed,
            None,
            Some("Claude gave up after repeated API errors."),
        );
        check_status(
            api_error,
            Some("Hinted failure"),
            ClaudeTerminalStatus::Failed,
            None,
            Some("Hinted failure"),
        );
        check_status(
            ok(json!({"terminal_reason": "blocking_limit"})),
            None,
            ClaudeTerminalStatus::Failed,
            None,
            Some(CONTEXT_WINDOW_FULL_ERROR),
        );
        check_status(
            ok(json!({"is_error": true})),
            Some("hint"),
            ClaudeTerminalStatus::Failed,
            None,
            None,
        );
        check_status(
            ok(json!({"is_error": true, "result": "weird"})),
            None,
            ClaudeTerminalStatus::Completed,
            None,
            None,
        );
        check_status(
            ok(json!({"terminal_reason": "completed"})),
            None,
            ClaudeTerminalStatus::Completed,
            None,
            None,
        );
        check_status(
            err(json!({"errors": ["Request was Interrupted by user"]})),
            None,
            ClaudeTerminalStatus::Interrupted,
            Some("Request was Interrupted by user"),
            None,
        );
        check_status(
            err(json!({"errors": ["x", "Cancelled"]})),
            None,
            ClaudeTerminalStatus::Cancelled,
            Some("x"),
            None,
        );
        check_status(
            err(json!({"errors": ["[ede_diagnostic] internal", "Real error"]})),
            None,
            ClaudeTerminalStatus::Failed,
            Some("Real error"),
            None,
        );
        check_status(
            err(json!({
                "errors": ["[ede_diagnostic] internal"],
                "subtype": "error_max_turns",
            })),
            None,
            ClaudeTerminalStatus::Failed,
            None,
            None,
        );
        check_status(
            ok(json!({"terminal_reason": "budget_exhausted"})),
            None,
            ClaudeTerminalStatus::Failed,
            None,
            Some("Claude stopped: the turn's token budget was exhausted."),
        );
    }

    #[test]
    fn every_terminal_reason_maps() {
        let cases: &[(&str, &str, &str)] = &[
            (
                "api_error",
                "Claude gave up after repeated API errors.",
                "H",
            ),
            (
                "malformed_tool_use_exhausted",
                "Claude gave up after repeated malformed tool calls.",
                "Claude gave up after repeated malformed tool calls.",
            ),
            (
                "budget_exhausted",
                "Claude stopped: the turn's token budget was exhausted.",
                "Claude stopped: the turn's token budget was exhausted.",
            ),
            (
                "structured_output_retry_exhausted",
                "Claude could not produce the requested structured output.",
                "Claude could not produce the requested structured output.",
            ),
            (
                "tool_deferred_unavailable",
                "Claude could not resume a deferred tool call: the tool is no longer available.",
                "Claude could not resume a deferred tool call: the tool is no longer available.",
            ),
            (
                "turn_setup_failed",
                "Claude could not start the turn.",
                "Claude could not start the turn.",
            ),
            ("blocking_limit", CONTEXT_WINDOW_FULL_ERROR, "H"),
            (
                "rapid_refill_breaker",
                "Claude stopped: the context refilled too quickly after compaction.",
                "Claude stopped: the context refilled too quickly after compaction.",
            ),
            (
                "prompt_too_long",
                CONTEXT_WINDOW_FULL_ERROR,
                CONTEXT_WINDOW_FULL_ERROR,
            ),
            (
                "image_error",
                "Claude stopped: an image in the conversation could not be processed.",
                "Claude stopped: an image in the conversation could not be processed.",
            ),
            (
                "model_error",
                "Claude stopped: the model returned an error.",
                "Claude stopped: the model returned an error.",
            ),
        ];
        for (reason_text, default, hinted) in cases {
            assert_eq!(
                terminal_result_error(Some(reason_text), None),
                Some((*default).to_owned()),
                "reason={reason_text}"
            );
            assert_eq!(
                terminal_result_error(Some(reason_text), Some("H")),
                Some((*hinted).to_owned()),
                "reason={reason_text}"
            );
        }
        assert_eq!(terminal_result_error(Some("completed"), None), None);
        assert_eq!(terminal_result_error(Some("completed"), Some("H")), None);
        assert_eq!(terminal_result_error(None, None), None);
        assert_eq!(terminal_result_error(None, Some("H")), None);
    }

    #[test]
    fn small_checks_match_node() {
        assert!(is_claude_active_steering_abort_result(&ok(
            json!({"terminal_reason": "aborted_streaming"})
        )));
        assert!(is_claude_active_steering_abort_result(&ok(
            json!({"terminal_reason": "aborted_tools"})
        )));
        assert!(!is_claude_active_steering_abort_result(&ok(json!({}))));

        assert!(is_claude_empty_task_notification_success(&tn(json!({}))));
        assert!(!is_claude_empty_task_notification_success(&tn(
            json!({"num_turns": 1})
        )));
        assert!(!is_claude_empty_task_notification_success(&tn(
            json!({"result": "x"})
        )));
        assert!(!is_claude_empty_task_notification_success(&tn(
            json!({"is_error": true})
        )));
        assert!(!is_claude_empty_task_notification_success(&tn(
            json!({"terminal_reason": "budget_exhausted"})
        )));
        assert!(!is_claude_empty_task_notification_success(&tn(
            json!({"origin": {"kind": "human"}})
        )));
        assert!(!is_claude_empty_task_notification_success(&json!({
            "type": "assistant",
            "origin": {"kind": "task-notification"},
        })));

        assert!(is_claude_task_notification_origin_result(&tn(json!({}))));
        assert!(!is_claude_task_notification_origin_result(&ok(json!({}))));
        assert!(!is_claude_task_notification_origin_result(&json!({
            "type": "user",
            "origin": {"kind": "task-notification"},
        })));

        assert!(is_claude_prompt_echo_gated_frame(&json!({
            "type": "assistant",
            "parent_tool_use_id": null,
        })));
        assert!(!is_claude_prompt_echo_gated_frame(&json!({
            "type": "assistant",
            "parent_tool_use_id": "x",
        })));
        assert!(is_claude_prompt_echo_gated_frame(&json!({
            "type": "stream_event",
            "parent_tool_use_id": null,
        })));
        assert!(!is_claude_prompt_echo_gated_frame(&json!({"type": "user"})));
        assert!(is_claude_prompt_echo_gated_frame(
            &json!({"type": "result"})
        ));
        assert!(!is_claude_prompt_echo_gated_frame(
            &json!({"type": "system"})
        ));

        assert_eq!(
            claude_frame_tool_use_ids(&json!({"type": "user", "parent_tool_use_id": "p"})),
            strings(&["p"])
        );
        assert_eq!(
            claude_frame_tool_use_ids(&json!({
                "type": "system",
                "tool_use_id": "t",
                "parent_tool_use_id": "p",
            })),
            strings(&["p", "t"])
        );
        assert_eq!(
            claude_frame_tool_use_ids(&json!({"type": "assistant", "tool_use_id": "t"})),
            Vec::<String>::new()
        );
        assert_eq!(
            claude_frame_tool_use_ids(&json!({"type": "system", "tool_use_id": 5})),
            Vec::<String>::new()
        );

        assert_eq!(
            claude_echoed_prompt_uuids(&json!({
                "user_message_uuids": ["a", 1, "b"],
                "user_message_uuid": "c",
            })),
            strings(&["a", "b"])
        );
        assert_eq!(
            claude_echoed_prompt_uuids(&json!({"user_message_uuid": "c"})),
            strings(&["c"])
        );
        assert_eq!(
            claude_echoed_prompt_uuids(&json!({"user_message_uuids": "a"})),
            Vec::<String>::new()
        );
        assert_eq!(claude_echoed_prompt_uuids(&json!({})), Vec::<String>::new());

        assert_eq!(
            claude_prompt_lifecycle(&json!({
                "type": "command_lifecycle",
                "command_uuid": "u",
                "state": "started",
            })),
            Some(ClaudePromptLifecycle {
                uuid: "u".to_owned(),
                state: "started".to_owned(),
            })
        );
        assert_eq!(
            claude_prompt_lifecycle(&json!({
                "type": "command_lifecycle",
                "command_uuid": "u",
            })),
            None
        );
        assert_eq!(
            claude_prompt_lifecycle(&json!({
                "type": "x",
                "command_uuid": "u",
                "state": "s",
            })),
            None
        );

        assert!(is_overloaded_result(&ok(json!({"api_error_status": 529}))));
        assert!(is_claude_task_notification_origin_result(&tn(json!({}))));
        assert!(!is_overloaded_result(&ok(json!({
            "api_error_status": 529,
            "subtype": "error_during_execution",
        }))));
        assert!(!is_overloaded_result(&ok(json!({}))));
    }

    #[test]
    fn detects_results_for_other_turns() {
        let no_steers = HashSet::new();
        let mut steers = HashSet::new();
        steers.insert("s1".to_owned());
        assert!(!is_claude_result_for_other_turn(
            &ok(json!({"user_message_uuids": ["p1"]})),
            "p1",
            &no_steers,
            ClaudePromptEchoMode::Acknowledged
        ));
        assert!(is_claude_result_for_other_turn(
            &ok(json!({"user_message_uuids": ["zz"]})),
            "p1",
            &no_steers,
            ClaudePromptEchoMode::Acknowledged
        ));
        assert!(!is_claude_result_for_other_turn(
            &ok(json!({"user_message_uuids": ["s1"]})),
            "p1",
            &steers,
            ClaudePromptEchoMode::Acknowledged
        ));
        assert!(is_claude_result_for_other_turn(
            &ok(json!({"origin": {"kind": "task-notification"}})),
            "p1",
            &no_steers,
            ClaudePromptEchoMode::Acknowledged
        ));
        assert!(!is_claude_result_for_other_turn(
            &ok(json!({"origin": {"kind": "task-notification"}})),
            "p1",
            &no_steers,
            ClaudePromptEchoMode::Unknown
        ));
        assert!(!is_claude_result_for_other_turn(
            &ok(json!({"origin": {"kind": "human"}})),
            "p1",
            &no_steers,
            ClaudePromptEchoMode::Acknowledged
        ));
        assert!(!is_claude_result_for_other_turn(
            &ok(json!({})),
            "p1",
            &no_steers,
            ClaudePromptEchoMode::Acknowledged
        ));
        assert!(!is_claude_result_for_other_turn(
            &ok(json!({
                "user_message_uuid": "p1",
                "origin": {"kind": "peer"},
            })),
            "p1",
            &no_steers,
            ClaudePromptEchoMode::Acknowledged
        ));
    }

    #[test]
    fn detects_rewritten_versions() {
        let txt = "API Error: 400 Claude Code 2.1.100 does not support this model; version 2.1.200 or newer is required. Update.";
        let v = |value: &str| {
            ok(json!({
                "terminal_reason": "api_error",
                "is_error": true,
                "result": value,
            }))
        };
        assert_eq!(
            claude_rewritten_version(&v(txt), Some("2.1.250")),
            Some("2.1.100".to_owned())
        );
        assert_eq!(claude_rewritten_version(&v(txt), Some("2.1.150")), None);
        assert_eq!(
            claude_rewritten_version(&v(txt), Some("2.1.200")),
            Some("2.1.100".to_owned())
        );
        assert_eq!(claude_rewritten_version(&v(txt), Some("2.1.100")), None);
        assert_eq!(claude_rewritten_version(&v(txt), None), None);
        let spaced = format!("  {txt}  ");
        assert_eq!(
            claude_rewritten_version(&v(&spaced), Some("2.1.300")),
            Some("2.1.100".to_owned())
        );
        assert_eq!(
            claude_rewritten_version(
                &ok(json!({
                    "terminal_reason": "api_error",
                    "result": txt,
                })),
                Some("2.1.300")
            ),
            Some("2.1.100".to_owned())
        );
        let without_dot = txt.replace("required.", "required");
        assert_eq!(
            claude_rewritten_version(&v(&without_dot), Some("2.1.300")),
            None
        );
        assert_eq!(
            claude_rewritten_version(
                &json!({
                    "type": "result",
                    "subtype": "error_during_execution",
                    "terminal_reason": "api_error",
                    "errors": [],
                    "result": txt,
                }),
                Some("2.1.300")
            ),
            None
        );
    }
}

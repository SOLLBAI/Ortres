#![allow(dead_code)]

use serde_json::{Map, Value};

pub const X_AI_RATE_LIMITED_ERROR_CODE: i64 = -32003;
pub const XAI_SESSION_NOTIFICATION_METHODS: [&str; 3] = [
    "x.ai/session_notification",
    "_x.ai/session_notification",
    "_x.ai/session/update",
];
pub const XAI_TASK_COMPLETED_PROMPT_ID_PREFIX: &str = "task-completed-";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XAiTaskStatus {
    Running,
    Completed,
    Failed,
}

/// The four lifecycle methods and the status each one means, in Node's order:
/// x.ai/task_backgrounded, _x.ai/task_backgrounded (Running), x.ai/task_completed, _x.ai/task_completed (Completed).
pub const XAI_TASK_LIFECYCLE_METHODS: [(&str, XAiTaskStatus); 4] = [
    ("x.ai/task_backgrounded", XAiTaskStatus::Running),
    ("_x.ai/task_backgrounded", XAiTaskStatus::Running),
    ("x.ai/task_completed", XAiTaskStatus::Completed),
    ("_x.ai/task_completed", XAiTaskStatus::Completed),
];

/// `XAiPromptCompleteNotification`. `agent_result` is `Some(Value::Null)` when the update sent `null`.
#[derive(Debug, Clone, PartialEq)]
pub struct XAiPromptComplete {
    pub session_id: String,
    pub prompt_id: Option<String>,
    pub stop_reason: Option<String>,
    pub agent_result: Option<Value>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum XAiBackgroundTaskReport {
    Command {
        label: Option<String>,
        exit_code: Option<f64>,
    },
    Monitor {
        label: Option<String>,
    },
}

/// `XAiBackgroundTaskLifecycleMutation`.
#[derive(Debug, Clone, PartialEq)]
pub struct XAiBackgroundTaskLifecycleMutation {
    pub session_id: String,
    pub task_id: String,
    pub status: XAiTaskStatus,
    pub output: Option<String>,
    pub report: Option<XAiBackgroundTaskReport>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XAiSubagentFinishedStatus {
    Completed,
    Failed,
    Cancelled,
}

/// `XAiSubagentFinishedNotice`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XAiSubagentFinishedNotice {
    pub session_id: String,
    pub child_session_id: String,
    pub status: XAiSubagentFinishedStatus,
    pub result: Option<String>,
}

/// `XAiAcpBackgroundToolMutation`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XAiAcpBackgroundToolMutation {
    pub task_id: String,
    pub status: XAiTaskStatus,
    pub append_output: String,
}

/// `XAiAcpSubagentEndNotice` (status is only Completed or Failed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XAiAcpSubagentEndNotice {
    pub child_session_id: String,
    pub status: XAiTaskStatus,
}

pub(crate) fn is_js_space(c: char) -> bool {
    (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}'
}

pub(crate) fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_space)
}

/// `nonEmptyString`: a string whose trim is non-empty, trimmed.
pub(crate) fn non_empty_string(value: Option<&Value>) -> Option<String> {
    let string = value.and_then(Value::as_str)?;
    let trimmed = js_trim(string);
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// ASCII case-insensitive search for `needle` (ASCII) in `haystack` from byte `from`.
pub(crate) fn find_ci(haystack: &str, needle: &str, from: usize) -> Option<usize> {
    let hay = haystack.as_bytes();
    let needle_bytes = needle.as_bytes();
    if from > hay.len() {
        return None;
    }
    if needle_bytes.is_empty() {
        return haystack.is_char_boundary(from).then_some(from);
    }
    if needle_bytes.len() > hay.len() {
        return None;
    }
    for start in from..=hay.len() - needle_bytes.len() {
        if !haystack.is_char_boundary(start) {
            continue;
        }
        if hay[start..start + needle_bytes.len()].eq_ignore_ascii_case(needle_bytes) {
            return Some(start);
        }
    }
    None
}

fn is_ascii_hex(byte: u8) -> bool {
    byte.is_ascii_hexdigit()
}

/// True when `s[at..]` starts with an `XAI_UUID_RE` match (36 bytes).
pub(crate) fn xai_uuid_at(s: &str, at: usize) -> bool {
    let Some(bytes) = at.checked_add(36).and_then(|end| s.as_bytes().get(at..end)) else {
        return false;
    };
    let hex = |range: std::ops::Range<usize>| bytes[range].iter().all(|byte| is_ascii_hex(*byte));
    hex(0..8)
        && bytes[8] == b'-'
        && hex(9..13)
        && bytes[13] == b'-'
        && hex(14..18)
        && bytes[18] == b'-'
        && hex(19..23)
        && bytes[23] == b'-'
        && hex(24..36)
}

/// `^XAI_UUID_RE$` with the `i` flag.
pub(crate) fn is_xai_uuid(s: &str) -> bool {
    s.len() == 36 && xai_uuid_at(s, 0)
}

fn is_string_or_null(value: &Value) -> bool {
    value.is_string() || value.is_null()
}

fn validate_optional_string(object: &Map<String, Value>, key: &str) -> Option<()> {
    if let Some(value) = object.get(key) {
        value.as_str()?;
    }
    Some(())
}

fn validate_optional_string_or_null(object: &Map<String, Value>, key: &str) -> Option<()> {
    if let Some(value) = object.get(key)
        && !is_string_or_null(value)
    {
        return None;
    }
    Some(())
}

struct SessionUpdateView<'a> {
    session_id: &'a str,
    update: &'a Map<String, Value>,
}

fn decode_session_update_notification(notification: &Value) -> Option<SessionUpdateView<'_>> {
    let root = notification.as_object()?;
    let session_id = root.get("sessionId")?.as_str()?;
    let update = root.get("update")?.as_object()?;
    update.get("sessionUpdate")?.as_str()?;
    for key in [
        "prompt_id",
        "promptId",
        "stop_reason",
        "stopReason",
        "child_session_id",
        "status",
    ] {
        validate_optional_string(update, key)?;
    }
    validate_optional_string_or_null(update, "output")?;
    validate_optional_string_or_null(update, "error")?;
    Some(SessionUpdateView { session_id, update })
}

struct TaskLifecycleView<'a> {
    session_id: &'a str,
    update: &'a Map<String, Value>,
    snapshot: Option<&'a Map<String, Value>>,
}

fn decode_task_lifecycle_notification(notification: &Value) -> Option<TaskLifecycleView<'_>> {
    let root = notification.as_object()?;
    let session_id = root.get("sessionId")?.as_str()?;
    let update = root.get("update")?.as_object()?;
    update.get("sessionUpdate")?.as_str()?;
    for key in ["task_id", "tool_call_id", "command"] {
        validate_optional_string(update, key)?;
    }
    for key in ["description", "monitor_description"] {
        validate_optional_string_or_null(update, key)?;
    }
    let snapshot = match update.get("task_snapshot") {
        None => None,
        Some(value) => {
            let snapshot = value.as_object()?;
            for key in ["task_id", "output", "command", "kind"] {
                validate_optional_string(snapshot, key)?;
            }
            for key in ["display_command", "description"] {
                validate_optional_string_or_null(snapshot, key)?;
            }
            if let Some(exit_code) = snapshot.get("exit_code")
                && !(exit_code.is_number() || exit_code.is_null())
            {
                return None;
            }
            Some(snapshot)
        }
    };
    Some(TaskLifecycleView {
        session_id,
        update,
        snapshot,
    })
}

/// `notification` is the params object of an `xAiSessionNotificationMethods` notification.
/// `None` when it does not decode or is not a matching turn completion.
pub fn xai_prompt_complete_from_session_update(notification: &Value) -> Option<XAiPromptComplete> {
    let view = decode_session_update_notification(notification)?;
    if view.update.get("sessionUpdate").and_then(Value::as_str) != Some("turn_completed") {
        return None;
    }
    let prompt_id = non_empty_string(view.update.get("prompt_id"))
        .or_else(|| non_empty_string(view.update.get("promptId")))?;
    if prompt_id.starts_with(XAI_TASK_COMPLETED_PROMPT_ID_PREFIX) {
        return None;
    }
    let stop_reason = non_empty_string(view.update.get("stop_reason"))
        .or_else(|| non_empty_string(view.update.get("stopReason")));
    Some(XAiPromptComplete {
        session_id: view.session_id.to_string(),
        prompt_id: Some(prompt_id),
        stop_reason,
        agent_result: view.update.get("agent_result").cloned(),
    })
}

/// `notification` is an ACP `session/update` params object.
pub fn is_xai_task_completed_wake_notification(notification: &Value) -> bool {
    notification
        .get("_meta")
        .and_then(Value::as_object)
        .and_then(|meta| meta.get("promptId"))
        .and_then(Value::as_str)
        .is_some_and(|prompt_id| prompt_id.starts_with(XAI_TASK_COMPLETED_PROMPT_ID_PREFIX))
}

fn strip_monitor_prefix(display_command: &str) -> String {
    let rest = display_command
        .strip_prefix("[monitor]")
        .unwrap_or(display_command);
    rest.trim_start_matches(is_js_space).to_string()
}

fn xai_background_task_report(
    update: &Map<String, Value>,
    snapshot: Option<&Map<String, Value>>,
) -> Option<XAiBackgroundTaskReport> {
    let monitor_description = non_empty_string(update.get("monitor_description"));
    let display_command =
        non_empty_string(snapshot.and_then(|snapshot| snapshot.get("display_command")));
    let snapshot_kind = snapshot
        .and_then(|snapshot| snapshot.get("kind"))
        .and_then(Value::as_str);
    let is_monitor = snapshot_kind == Some("monitor")
        || monitor_description.is_some()
        || display_command
            .as_deref()
            .is_some_and(|command| command.starts_with("[monitor]"));
    let is_command = snapshot_kind == Some("bash")
        || snapshot.is_some_and(|snapshot| snapshot.contains_key("command"))
        || update.contains_key("command");
    if !is_monitor && !is_command {
        return None;
    }
    let label = monitor_description
        .or_else(|| non_empty_string(snapshot.and_then(|snapshot| snapshot.get("description"))))
        .or_else(|| non_empty_string(update.get("description")))
        .or_else(|| display_command.as_deref().map(strip_monitor_prefix))
        .or_else(|| non_empty_string(snapshot.and_then(|snapshot| snapshot.get("command"))))
        .or_else(|| non_empty_string(update.get("command")));
    if is_monitor {
        return Some(XAiBackgroundTaskReport::Monitor { label });
    }
    let exit_code = snapshot
        .and_then(|snapshot| snapshot.get("exit_code"))
        .and_then(Value::as_f64);
    Some(XAiBackgroundTaskReport::Command { label, exit_code })
}

/// `status` is Running or Completed (the method's status from `XAI_TASK_LIFECYCLE_METHODS`).
pub fn xai_background_task_lifecycle_mutation(
    notification: &Value,
    status: XAiTaskStatus,
) -> Option<XAiBackgroundTaskLifecycleMutation> {
    let view = decode_task_lifecycle_notification(notification)?;
    let task_id = non_empty_string(view.snapshot.and_then(|snapshot| snapshot.get("task_id")))
        .or_else(|| non_empty_string(view.update.get("task_id")))
        .or_else(|| non_empty_string(view.update.get("tool_call_id")))?;
    let exit_code = view
        .snapshot
        .and_then(|snapshot| snapshot.get("exit_code"))
        .and_then(Value::as_f64);
    let status = if status == XAiTaskStatus::Completed
        && exit_code.is_some_and(|exit_code| exit_code != 0.0)
    {
        XAiTaskStatus::Failed
    } else {
        status
    };
    let output = view
        .snapshot
        .and_then(|snapshot| snapshot.get("output"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let report = xai_background_task_report(view.update, view.snapshot);
    Some(XAiBackgroundTaskLifecycleMutation {
        session_id: view.session_id.to_string(),
        task_id,
        status,
        output,
        report,
    })
}

pub fn xai_subagent_finished_notice(notification: &Value) -> Option<XAiSubagentFinishedNotice> {
    let view = decode_session_update_notification(notification)?;
    if view.update.get("sessionUpdate").and_then(Value::as_str) != Some("subagent_finished") {
        return None;
    }
    let child_session_id = non_empty_string(view.update.get("child_session_id"))?;
    let status = match view.update.get("status").and_then(Value::as_str)? {
        "completed" => XAiSubagentFinishedStatus::Completed,
        "failed" => XAiSubagentFinishedStatus::Failed,
        "cancelled" => XAiSubagentFinishedStatus::Cancelled,
        _ => return None,
    };
    let result = if status == XAiSubagentFinishedStatus::Completed {
        non_empty_string(view.update.get("output"))
    } else {
        non_empty_string(view.update.get("error"))
    };
    Some(XAiSubagentFinishedNotice {
        session_id: view.session_id.to_string(),
        child_session_id,
        status,
        result,
    })
}

fn char_at(text: &str, index: usize) -> Option<char> {
    text.get(index..).and_then(|rest| rest.chars().next())
}

fn skip_js_spaces(text: &str, mut index: usize) -> usize {
    while let Some(c) = char_at(text, index) {
        if !is_js_space(c) {
            break;
        }
        index += c.len_utf8();
    }
    index
}

fn skip_optional_quote(text: &str, index: usize) -> usize {
    match char_at(text, index) {
        Some('"') | Some('\'') => index + 1,
        _ => index,
    }
}

fn starts_with_ci(text: &str, index: usize, needle: &str) -> bool {
    text.as_bytes()
        .get(index..index.saturating_add(needle.len()))
        .is_some_and(|bytes| bytes.eq_ignore_ascii_case(needle.as_bytes()))
}

fn parse_monitor_event_at(
    text: &str,
    start: usize,
) -> Option<(XAiAcpBackgroundToolMutation, usize)> {
    let mut index = start + "<monitor-event".len();
    let space_start = index;
    index = skip_js_spaces(text, index);
    if index == space_start {
        return None;
    }
    if !starts_with_ci(text, index, "task_id=") {
        return None;
    }
    index += "task_id=".len();
    index = skip_optional_quote(text, index);
    if !xai_uuid_at(text, index) {
        return None;
    }
    let uuid_start = index;
    index += 36;
    index = skip_optional_quote(text, index);
    index = skip_js_spaces(text, index);
    if text.as_bytes().get(index) != Some(&b'>') {
        return None;
    }
    index += 1;
    let close = find_ci(text, "</monitor-event>", index)?;
    let body = text.get(index..close)?;
    let line = js_trim(body);
    let append_output = if line.is_empty() {
        String::new()
    } else {
        format!("{line}\n")
    };
    let task_id = text.get(uuid_start..uuid_start + 36)?.to_string();
    Some((
        XAiAcpBackgroundToolMutation {
            task_id,
            status: XAiTaskStatus::Running,
            append_output,
        },
        close + "</monitor-event>".len(),
    ))
}

fn parse_monitor_batched_at(
    text: &str,
    start: usize,
) -> Option<(XAiAcpBackgroundToolMutation, usize)> {
    let mut index = start + "<monitor".len();
    let space = char_at(text, index)?;
    if !is_js_space(space) {
        return None;
    }
    index += space.len_utf8();
    let tag_end = index + text.get(index..)?.find('>')?;
    let tag = text.get(index..tag_end)?;
    let mut search = 0;
    let mut last_uuid: Option<usize> = None;
    while let Some(relative) = find_ci(tag, "task_id=", search) {
        let after = relative + "task_id=".len();
        let after_quote = skip_optional_quote(tag, after);
        if xai_uuid_at(tag, after_quote) {
            last_uuid = Some(after_quote);
        }
        search = relative + 1;
    }
    let uuid_start = last_uuid?;
    let task_id = tag.get(uuid_start..uuid_start + 36)?.to_string();
    let body_start = tag_end + 1;
    let close = find_ci(text, "</monitor>", body_start)?;
    let body = text.get(body_start..close)?;
    let lines = js_trim(body);
    let append_output = if lines.is_empty() {
        String::new()
    } else {
        format!("{lines}\n")
    };
    Some((
        XAiAcpBackgroundToolMutation {
            task_id,
            status: XAiTaskStatus::Running,
            append_output,
        },
        close + "</monitor>".len(),
    ))
}

fn has_exited_zero(lower_outcome: &str) -> bool {
    let mut search = 0;
    while let Some(relative) = find_ci(lower_outcome, "exited", search) {
        let mut index = skip_js_spaces(lower_outcome, relative + "exited".len());
        let mut matched = false;
        if lower_outcome.as_bytes().get(index) == Some(&b'(') {
            index = skip_js_spaces(lower_outcome, index + 1);
            if starts_with_ci(lower_outcome, index, "code") {
                index = skip_js_spaces(lower_outcome, index + "code".len());
                if lower_outcome.as_bytes().get(index) == Some(&b'0') {
                    index = skip_js_spaces(lower_outcome, index + 1);
                    matched = lower_outcome.as_bytes().get(index) == Some(&b')');
                }
            }
        }
        if matched {
            return true;
        }
        search = relative + 1;
    }
    false
}

fn strip_system_reminders(text: &str) -> String {
    const OPEN: &str = "<system-reminder>";
    const CLOSE: &str = "</system-reminder>";
    let mut result = String::new();
    let mut position = 0;
    loop {
        let open = find_ci(text, OPEN, position);
        let close = find_ci(text, CLOSE, position);
        let (index, len) = match (open, close) {
            (Some(open_index), Some(close_index)) if open_index < close_index => {
                (open_index, OPEN.len())
            }
            (Some(_), Some(close_index)) => (close_index, CLOSE.len()),
            (Some(open_index), None) => (open_index, OPEN.len()),
            (None, Some(close_index)) => (close_index, CLOSE.len()),
            (None, None) => {
                if let Some(rest) = text.get(position..) {
                    result.push_str(rest);
                }
                break;
            }
        };
        if let Some(prefix) = text.get(position..index) {
            result.push_str(prefix);
        }
        position = index + len;
    }
    js_trim(&result).to_string()
}

fn parse_monitor_ended_at(
    text: &str,
    start: usize,
    summary: &str,
) -> Option<(XAiAcpBackgroundToolMutation, usize)> {
    let mut index = start + "monitor".len();
    let space_start = index;
    index = skip_js_spaces(text, index);
    if index == space_start {
        return None;
    }
    index = skip_optional_quote(text, index);
    if !xai_uuid_at(text, index) {
        return None;
    }
    let uuid_start = index;
    index += 36;
    index = skip_optional_quote(text, index);
    let space_start = index;
    index = skip_js_spaces(text, index);
    if index == space_start || !starts_with_ci(text, index, "ended") {
        return None;
    }
    index += "ended".len();
    let match_end = index;
    let outcome_clause = js_trim(text.get(start..match_end)?);
    let outcome_tail = text
        .get(match_end..)
        .and_then(|rest| rest.split('\n').next())
        .unwrap_or("");
    let outcome = format!("{outcome_clause}{outcome_tail}");
    let lower_outcome = outcome.to_ascii_lowercase();
    let status = if has_exited_zero(&lower_outcome) || lower_outcome.contains("ended cleanly") {
        XAiTaskStatus::Completed
    } else if ["exited", "failed", "error", "signal"]
        .iter()
        .any(|needle| lower_outcome.contains(needle))
    {
        XAiTaskStatus::Failed
    } else {
        XAiTaskStatus::Completed
    };
    let append_output = if summary.is_empty() {
        "Monitor ended.\n".to_string()
    } else {
        format!("{summary}\n")
    };
    let task_id = text.get(uuid_start..uuid_start + 36)?.to_string();
    Some((
        XAiAcpBackgroundToolMutation {
            task_id,
            status,
            append_output,
        },
        match_end,
    ))
}

pub fn extract_xai_acp_background_tool_mutation(text: &str) -> Vec<XAiAcpBackgroundToolMutation> {
    let mut mutations = Vec::new();

    let mut search = 0;
    while let Some(start) = find_ci(text, "<monitor-event", search) {
        match parse_monitor_event_at(text, start) {
            Some((mutation, end)) => {
                mutations.push(mutation);
                search = end;
            }
            None => search = start + 1,
        }
    }

    search = 0;
    while let Some(start) = find_ci(text, "<monitor", search) {
        match parse_monitor_batched_at(text, start) {
            Some((mutation, end)) => {
                mutations.push(mutation);
                search = end;
            }
            None => search = start + 1,
        }
    }

    let summary = strip_system_reminders(text);
    search = 0;
    while let Some(start) = find_ci(text, "monitor", search) {
        match parse_monitor_ended_at(text, start, &summary) {
            Some((mutation, end)) => {
                mutations.push(mutation);
                search = end;
            }
            None => search = start + 1,
        }
    }

    mutations
}

fn is_ascii_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn has_whole_word_ci(haystack: &str, phrase: &str) -> bool {
    let mut search = 0;
    while let Some(index) = find_ci(haystack, phrase, search) {
        let before_boundary = index == 0
            || haystack
                .as_bytes()
                .get(index - 1)
                .is_some_and(|byte| !is_ascii_word_byte(*byte));
        let after_index = index + phrase.len();
        let after_boundary = after_index == haystack.len()
            || haystack
                .as_bytes()
                .get(after_index)
                .is_some_and(|byte| !is_ascii_word_byte(*byte));
        if before_boundary && after_boundary {
            return true;
        }
        search = index + 1;
    }
    false
}

fn strip_leading_balanced_paren_group(text: &str) -> String {
    let trimmed = text.trim_start_matches(is_js_space);
    if !trimmed.starts_with('(') {
        return trimmed.to_string();
    }
    let mut depth = 0i32;
    for (index, c) in trimmed.char_indices() {
        if c == '(' {
            depth += 1;
        } else if c == ')' {
            depth -= 1;
            if depth == 0 {
                return trimmed
                    .get(index + 1..)
                    .unwrap_or("")
                    .trim_start_matches(is_js_space)
                    .to_string();
            }
        }
    }
    trimmed.to_string()
}

fn parse_subagent_end_at(text: &str, start: usize) -> Option<(XAiAcpSubagentEndNotice, usize)> {
    let mut index = start + "background subagent".len();
    let space_start = index;
    index = skip_js_spaces(text, index);
    if index == space_start {
        return None;
    }
    index = skip_optional_quote(text, index);
    if !xai_uuid_at(text, index) {
        return None;
    }
    let uuid_start = index;
    index += 36;
    index = skip_optional_quote(text, index);
    let child_session_id = text.get(uuid_start..uuid_start + 36)?.to_string();
    let tail = strip_leading_balanced_paren_group(text.get(index..)?);
    let lower_tail = tail.to_ascii_lowercase();
    let status = if lower_tail.contains("completed successfully") {
        XAiTaskStatus::Completed
    } else if [
        "failed",
        "errored",
        "error",
        "crashed",
        "cancelled",
        "canceled",
        "interrupted",
        "timed out",
    ]
    .iter()
    .any(|phrase| has_whole_word_ci(&tail, phrase))
    {
        XAiTaskStatus::Failed
    } else if ["completed", "finished", "ended"]
        .iter()
        .any(|phrase| has_whole_word_ci(&tail, phrase))
    {
        XAiTaskStatus::Completed
    } else {
        return None;
    };
    Some((
        XAiAcpSubagentEndNotice {
            child_session_id,
            status,
        },
        index,
    ))
}

pub fn extract_xai_acp_subagent_end_notice(text: &str) -> Option<XAiAcpSubagentEndNotice> {
    let mut search = 0;
    while let Some(start) = find_ci(text, "background subagent", search) {
        if let Some((notice, _)) = parse_subagent_end_at(text, start) {
            return Some(notice);
        }
        search = start + 1;
    }
    None
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    const U1: &str = "0b1f2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d";
    const U2: &str = "AABBCCDD-1111-2222-3333-444455556666";

    fn mutation(
        task_id: &str,
        status: XAiTaskStatus,
        append_output: &str,
    ) -> XAiAcpBackgroundToolMutation {
        XAiAcpBackgroundToolMutation {
            task_id: task_id.to_string(),
            status,
            append_output: append_output.to_string(),
        }
    }

    #[test]
    fn prompt_complete_from_session_update() {
        let first = xai_prompt_complete_from_session_update(&json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "turn_completed",
                "prompt_id": " p-1 ",
                "stop_reason": " end_turn ",
                "agent_result": null
            }
        }))
        .expect("first prompt complete");
        assert_eq!(
            first,
            XAiPromptComplete {
                session_id: "s1".to_string(),
                prompt_id: Some("p-1".to_string()),
                stop_reason: Some("end_turn".to_string()),
                agent_result: Some(Value::Null),
            }
        );

        let second = xai_prompt_complete_from_session_update(&json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "turn_completed",
                "prompt_id": "  ",
                "promptId": "p2",
                "stopReason": "rate_limit",
                "agent_result": "boom"
            }
        }))
        .expect("second prompt complete");
        assert_eq!(
            second,
            XAiPromptComplete {
                session_id: "s1".to_string(),
                prompt_id: Some("p2".to_string()),
                stop_reason: Some("rate_limit".to_string()),
                agent_result: Some(json!("boom")),
            }
        );

        for notification in [
            json!({"sessionId":"s1","update":{"sessionUpdate":"turn_completed","promptId":"task-completed-abc"}}),
            json!({"sessionId":"s1","update":{"sessionUpdate":"turn_completed"}}),
            json!({"sessionId":"s1","update":{"sessionUpdate":"agent_message","prompt_id":"p"}}),
            json!({"sessionId":"s1","update":{"sessionUpdate":"turn_completed","prompt_id":5}}),
        ] {
            assert_eq!(xai_prompt_complete_from_session_update(&notification), None);
        }
    }

    #[test]
    fn task_completed_wake_notification() {
        assert!(is_xai_task_completed_wake_notification(
            &json!({"_meta":{"promptId":"task-completed-1"}})
        ));
        assert!(!is_xai_task_completed_wake_notification(
            &json!({"_meta":{"promptId":" task-completed-1"}})
        ));
        assert!(!is_xai_task_completed_wake_notification(&json!({})));
    }

    #[test]
    fn background_task_lifecycle_mutation() {
        let cases: Vec<(
            Value,
            XAiTaskStatus,
            Option<XAiBackgroundTaskLifecycleMutation>,
        )> = vec![
            (
                json!({"task_id":" t1 ","command":"npm test","task_snapshot":{"output":"ok\n","exit_code":2,"command":"npm test","description":"  Run tests "}}),
                XAiTaskStatus::Completed,
                Some(XAiBackgroundTaskLifecycleMutation {
                    session_id: "s1".to_string(),
                    task_id: "t1".to_string(),
                    status: XAiTaskStatus::Failed,
                    output: Some("ok\n".to_string()),
                    report: Some(XAiBackgroundTaskReport::Command {
                        label: Some("Run tests".to_string()),
                        exit_code: Some(2.0),
                    }),
                }),
            ),
            (
                json!({"tool_call_id":"c1","monitor_description":"Watch logs","task_snapshot":{"task_id":"  ","kind":"monitor","exit_code":0}}),
                XAiTaskStatus::Completed,
                Some(XAiBackgroundTaskLifecycleMutation {
                    session_id: "s1".to_string(),
                    task_id: "c1".to_string(),
                    status: XAiTaskStatus::Completed,
                    output: None,
                    report: Some(XAiBackgroundTaskReport::Monitor {
                        label: Some("Watch logs".to_string()),
                    }),
                }),
            ),
            (
                json!({"task_id":"t3","task_snapshot":{"display_command":"[monitor]  tail -f x","exit_code":1}}),
                XAiTaskStatus::Running,
                Some(XAiBackgroundTaskLifecycleMutation {
                    session_id: "s1".to_string(),
                    task_id: "t3".to_string(),
                    status: XAiTaskStatus::Running,
                    output: None,
                    report: Some(XAiBackgroundTaskReport::Monitor {
                        label: Some("tail -f x".to_string()),
                    }),
                }),
            ),
            (
                json!({"task_id":"t4","task_snapshot":{"display_command":" [monitor] "}}),
                XAiTaskStatus::Completed,
                Some(XAiBackgroundTaskLifecycleMutation {
                    session_id: "s1".to_string(),
                    task_id: "t4".to_string(),
                    status: XAiTaskStatus::Completed,
                    output: None,
                    report: Some(XAiBackgroundTaskReport::Monitor {
                        label: Some(String::new()),
                    }),
                }),
            ),
            (
                json!({"task_id":"t5","command":""}),
                XAiTaskStatus::Completed,
                Some(XAiBackgroundTaskLifecycleMutation {
                    session_id: "s1".to_string(),
                    task_id: "t5".to_string(),
                    status: XAiTaskStatus::Completed,
                    output: None,
                    report: Some(XAiBackgroundTaskReport::Command {
                        label: None,
                        exit_code: None,
                    }),
                }),
            ),
            (
                json!({"task_id":"t6"}),
                XAiTaskStatus::Running,
                Some(XAiBackgroundTaskLifecycleMutation {
                    session_id: "s1".to_string(),
                    task_id: "t6".to_string(),
                    status: XAiTaskStatus::Running,
                    output: None,
                    report: None,
                }),
            ),
            (
                json!({"task_id":"t8","task_snapshot":{"exit_code":null,"display_command":null}}),
                XAiTaskStatus::Completed,
                Some(XAiBackgroundTaskLifecycleMutation {
                    session_id: "s1".to_string(),
                    task_id: "t8".to_string(),
                    status: XAiTaskStatus::Completed,
                    output: None,
                    report: None,
                }),
            ),
            (json!({"task_id":" "}), XAiTaskStatus::Completed, None),
            (
                json!({"task_id":"t7","command":null}),
                XAiTaskStatus::Completed,
                None,
            ),
        ];
        for (update, status, expected) in cases {
            let mut update_object = update.as_object().expect("update object").clone();
            update_object.insert("sessionUpdate".to_string(), json!("task_completed"));
            let notification = json!({"sessionId": "s1", "update": Value::Object(update_object)});
            assert_eq!(
                xai_background_task_lifecycle_mutation(&notification, status),
                expected,
                "update: {update:?}"
            );
        }
    }

    #[test]
    fn subagent_finished_notice_cases() {
        let notice = |update: Value| {
            let mut update_object = update.as_object().expect("update object").clone();
            update_object.insert("sessionUpdate".to_string(), json!("subagent_finished"));
            xai_subagent_finished_notice(
                &json!({"sessionId": "p", "update": Value::Object(update_object)}),
            )
        };
        assert_eq!(
            notice(
                json!({"child_session_id":" c1 ","status":"completed","output":" done ","error":"x"})
            ),
            Some(XAiSubagentFinishedNotice {
                session_id: "p".to_string(),
                child_session_id: "c1".to_string(),
                status: XAiSubagentFinishedStatus::Completed,
                result: Some("done".to_string()),
            })
        );
        assert_eq!(
            notice(json!({"child_session_id":"c2","status":"failed","output":"o","error":null})),
            Some(XAiSubagentFinishedNotice {
                session_id: "p".to_string(),
                child_session_id: "c2".to_string(),
                status: XAiSubagentFinishedStatus::Failed,
                result: None,
            })
        );
        assert_eq!(
            notice(json!({"child_session_id":"c3","status":"cancelled","error":" stopped "})),
            Some(XAiSubagentFinishedNotice {
                session_id: "p".to_string(),
                child_session_id: "c3".to_string(),
                status: XAiSubagentFinishedStatus::Cancelled,
                result: Some("stopped".to_string()),
            })
        );
        assert_eq!(
            notice(json!({"child_session_id":"c4","status":"running"})),
            None
        );
        assert_eq!(
            notice(json!({"child_session_id":" ","status":"completed"})),
            None
        );
    }

    #[test]
    fn monitor_event_scan() {
        let text = format!(
            "<monitor-event task_id=\"{U1}\">  line one  </monitor-event>\n<MONITOR-EVENT TASK_ID={U2}></monitor-event>"
        );
        assert_eq!(
            extract_xai_acp_background_tool_mutation(&text),
            vec![
                mutation(U1, XAiTaskStatus::Running, "line one\n"),
                mutation(U2, XAiTaskStatus::Running, ""),
            ]
        );
    }

    #[test]
    fn monitor_batched_scan() {
        let text = format!(
            "<monitor kind=\"x\" task_id='{U1}' n=\"2\">\n a\n b \n</monitor><monitor task_id={U1}>no close"
        );
        assert_eq!(
            extract_xai_acp_background_tool_mutation(&text),
            vec![mutation(U1, XAiTaskStatus::Running, "a\n b\n")]
        );
    }

    #[test]
    fn monitor_ended_scan() {
        let text = format!(
            "<system-reminder>Monitor \"{U1}\" ended: exited (code 0)\nlast line</system-reminder>"
        );
        assert_eq!(
            extract_xai_acp_background_tool_mutation(&text),
            vec![mutation(
                U1,
                XAiTaskStatus::Completed,
                &format!("Monitor \"{U1}\" ended: exited (code 0)\nlast line\n"),
            )]
        );
        let text = format!("Monitor {U2} ended with signal SIGTERM\nerror text");
        assert_eq!(
            extract_xai_acp_background_tool_mutation(&text),
            vec![mutation(
                U2,
                XAiTaskStatus::Failed,
                &format!("Monitor {U2} ended with signal SIGTERM\nerror text\n"),
            )]
        );
        let text = format!("monitor {U1} ended\nerror later");
        assert_eq!(
            extract_xai_acp_background_tool_mutation(&text),
            vec![mutation(
                U1,
                XAiTaskStatus::Completed,
                &format!("monitor {U1} ended\nerror later\n"),
            )]
        );
        assert_eq!(
            extract_xai_acp_background_tool_mutation(&format!(
                "Monitor {U1} ended cleanly after exited"
            ))[0]
                .status,
            XAiTaskStatus::Completed
        );
        assert_eq!(
            extract_xai_acp_background_tool_mutation(&format!(
                "Monitor {U1}  ended (exited code 3)"
            ))[0]
                .status,
            XAiTaskStatus::Failed
        );
    }

    #[test]
    fn mixed_monitor_output() {
        let text = format!("<monitor-event task_id=\"{U1}\">a</monitor-event> Monitor {U2} ended");
        assert_eq!(
            extract_xai_acp_background_tool_mutation(&text),
            vec![
                mutation(U1, XAiTaskStatus::Running, "a\n"),
                mutation(
                    U2,
                    XAiTaskStatus::Completed,
                    &format!(
                        "<monitor-event task_id=\"{U1}\">a</monitor-event> Monitor {U2} ended\n"
                    ),
                ),
            ]
        );
        let text = format!("<system-reminder></system-reminder>Monitor {U1} ended");
        assert_eq!(
            extract_xai_acp_background_tool_mutation(&text),
            vec![mutation(
                U1,
                XAiTaskStatus::Completed,
                &format!("Monitor {U1} ended\n"),
            )]
        );
        assert_eq!(
            extract_xai_acp_background_tool_mutation("nothing"),
            Vec::new()
        );
    }

    #[test]
    fn subagent_end_notice_cases() {
        let notice = |text: &str| extract_xai_acp_subagent_end_notice(text);
        assert_eq!(
            notice(&format!("Background subagent {U1} completed successfully.")),
            Some(XAiAcpSubagentEndNotice {
                child_session_id: U1.to_string(),
                status: XAiTaskStatus::Completed,
            })
        );
        assert_eq!(
            notice(&format!(
                "Background subagent \"{U2}\" (Fix the failed build (retry)) finished"
            )),
            Some(XAiAcpSubagentEndNotice {
                child_session_id: U2.to_string(),
                status: XAiTaskStatus::Completed,
            })
        );
        assert_eq!(
            notice(&format!("background SUBAGENT '{U1}' timed out")),
            Some(XAiAcpSubagentEndNotice {
                child_session_id: U1.to_string(),
                status: XAiTaskStatus::Failed,
            })
        );
        assert_eq!(
            notice(&format!("Background subagent {U1} (desc) errored: x")),
            Some(XAiAcpSubagentEndNotice {
                child_session_id: U1.to_string(),
                status: XAiTaskStatus::Failed,
            })
        );
        assert_eq!(
            notice(&format!("Background subagent {U1} is still running")),
            None
        );
        assert_eq!(
            notice(&format!("Background subagent {U1} (unbalanced completed")),
            Some(XAiAcpSubagentEndNotice {
                child_session_id: U1.to_string(),
                status: XAiTaskStatus::Completed,
            })
        );
        assert_eq!(
            notice(&format!("Background subagent {U1} timed  out")),
            None
        );
        assert_eq!(
            notice(&format!("Background subagent {U1} errorless finished")),
            Some(XAiAcpSubagentEndNotice {
                child_session_id: U1.to_string(),
                status: XAiTaskStatus::Completed,
            })
        );
        assert_eq!(notice("Background subagent abc completed"), None);
    }

    #[test]
    fn shared_helpers_and_constants() {
        assert_eq!(X_AI_RATE_LIMITED_ERROR_CODE, -32003);
        assert_eq!(
            XAI_SESSION_NOTIFICATION_METHODS,
            [
                "x.ai/session_notification",
                "_x.ai/session_notification",
                "_x.ai/session/update"
            ]
        );
        assert!(is_js_space('\u{feff}'));
        assert!(!is_js_space('\u{85}'));
        assert_eq!(js_trim("\u{a0} hi \u{feff}"), "hi");
        assert_eq!(non_empty_string(Some(&json!("  "))), None);
        assert_eq!(non_empty_string(Some(&json!(" x "))), Some("x".to_string()));
        assert!(is_xai_uuid(U2));
        assert!(!is_xai_uuid("short"));
        assert_eq!(find_ci("aBcDeF", "cde", 0), Some(2));
        assert!(xai_uuid_at(&format!("x{U1}"), 1));
        assert!(!xai_uuid_at(U1, 1));
    }
}

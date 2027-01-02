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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_thread_id: Option<String>,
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
        command: None,
        item_id: None,
        source_thread_id: None,
        task_id: "claude-scheduled-wakeup".to_string(),
        description: Some("Scheduled wakeup".to_string()),
        parent_task_id: None,
        native_item_id: None,
        awaited: None,
        kind: PendingBackgroundTaskKind::BackgroundTask,
    }
}

/// One job Claude Code reports through its Stop hook's `session_crons`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeSessionCron {
    pub id: String,
    pub schedule: String,
}

/// `claudeSessionCronTask`: a command, not a background task, so it is listed and stoppable
/// without holding the thread Working between runs.
pub fn claude_session_cron_task(cron: &ClaudeSessionCron) -> PendingBackgroundTask {
    PendingBackgroundTask {
        command: None,
        item_id: None,
        source_thread_id: None,
        task_id: format!("claude-session-cron:{}", cron.id),
        description: Some(format!("Scheduled job ({})", cron.schedule)),
        parent_task_id: None,
        native_item_id: None,
        awaited: None,
        kind: PendingBackgroundTaskKind::Command,
    }
}

/// The jobs a Stop hook's `session_crons` lists; entries without an id or schedule are skipped.
pub fn claude_session_crons_from_value(value: &Value) -> Vec<ClaudeSessionCron> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let id = entry.get("id")?.as_str().filter(|id| !id.is_empty())?;
            let schedule = entry.get("schedule")?.as_str()?;
            Some(ClaudeSessionCron {
                id: id.to_owned(),
                schedule: schedule.to_owned(),
            })
        })
        .collect()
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
        command: None,
        item_id: None,
        source_thread_id: None,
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

/// The length in characters of a `sleep` duration at the start of `text`: a number, an arithmetic
/// expansion of literals, `${name:-5}` or `$name`.
fn sleep_duration_len(text: &[char]) -> Option<usize> {
    let word = |c: &char| c.is_ascii_alphanumeric() || *c == '_';
    let number_len = |text: &[char]| -> Option<usize> {
        match text.first()? {
            c if c.is_ascii_digit() => {}
            '.' if text.get(1).is_some_and(|c| c.is_ascii_digit()) => {}
            _ => return None,
        }
        Some(text.iter().take_while(|c| word(c) || **c == '.').count())
    };
    let words = |text: &[char]| text.iter().take_while(|c| word(c)).count();
    if let Some(length) = number_len(text) {
        return Some(length);
    }
    if text.first() != Some(&'$') {
        return None;
    }
    if text.starts_with(&['$', '(', '(']) {
        let inner = text[3..]
            .iter()
            .take_while(|c| c.is_ascii_digit() || is_js_trim_space(**c) || "+*/%-".contains(**c))
            .count();
        return (inner > 0 && text[3 + inner..].starts_with(&[')', ')'])).then_some(inner + 5);
    }
    if text.get(1) == Some(&'{') {
        let name = words(&text[2..]);
        if name == 0 {
            return None;
        }
        let mut end = 2 + name;
        if text.get(end) != Some(&'}') {
            if text.get(end) == Some(&':') {
                end += 1;
            }
            if !matches!(text.get(end), Some('-' | '=')) {
                return None;
            }
            end += 1;
            end += number_len(&text[end..])?;
        }
        return (text.get(end) == Some(&'}')).then_some(end + 1);
    }
    let name = words(&text[1..]);
    (name > 0).then_some(name + 1)
}

/// What follows the `sleep <duration>` a command starts with, past its separator.
fn after_sleep(command: &[char]) -> Option<&[char]> {
    let blank = |text: &[char]| text.iter().take_while(|c| matches!(c, ' ' | '\t')).count();
    let start = command
        .iter()
        .take_while(|c| matches!(c, ' ' | '\t' | '\n'))
        .count();
    let rest = command[start..].strip_prefix(&['s', 'l', 'e', 'e', 'p'])?;
    let gap = blank(rest);
    if gap == 0 {
        return None;
    }
    let rest = &rest[gap..];
    let duration_len = |rest: &[char]| -> Option<usize> {
        match rest.first()? {
            quote @ ('"' | '\'') => {
                if *quote == '\'' {
                    let first = rest.get(1)?;
                    let fraction = rest.get(2).is_some_and(|c| c.is_ascii_digit());
                    if !(first.is_ascii_digit() || (*first == '.' && fraction)) {
                        return None;
                    }
                }
                let inner = sleep_duration_len(&rest[1..])?;
                (rest.get(inner + 1) == Some(quote)).then_some(inner + 2)
            }
            _ => sleep_duration_len(rest),
        }
    };
    let length = duration_len(rest)?;
    let mut rest = &rest[length..];
    loop {
        let candidate = &rest[blank(rest)..];
        match duration_len(candidate) {
            Some(length) => rest = &candidate[length..],
            None => {
                rest = candidate;
                break;
            }
        }
    }
    match rest {
        [] => Some(rest),
        [';' | '\n', tail @ ..] | ['&', '&', tail @ ..] => Some(tail),
        _ => None,
    }
}

/// Splits at unquoted `;`, `&&` and newlines. Gives up on anything a report never needs that could
/// run or hide another command: pipes, `||`, a lone `&`, subshells, heredocs, substitutions, `${…}`,
/// `$'…'`, comments, and unbalanced quotes or escapes.
fn split_sleep_timer_steps(tail: &[char]) -> Option<Vec<String>> {
    let mut steps = Vec::new();
    let mut step = String::new();
    let mut quote: Option<char> = None;
    let mut index = 0;
    while let Some(&char) = tail.get(index) {
        let next = tail.get(index + 1).copied();
        if quote == Some('\'') {
            if char == '\'' {
                quote = None;
            }
            step.push(char);
            index += 1;
            continue;
        }
        if char == '\\' {
            step.push(char);
            step.push(next?);
            index += 2;
            continue;
        }
        if char == '`' || (char == '$' && matches!(next, Some('(' | '{' | '\'' | '"'))) {
            return None;
        }
        if quote == Some('"') {
            if char == '"' {
                quote = None;
            }
            step.push(char);
            index += 1;
            continue;
        }
        match char {
            '\'' | '"' => quote = Some(char),
            ';' | '\n' => {
                steps.push(std::mem::take(&mut step));
                index += 1;
                continue;
            }
            '&' if next == Some('&') => {
                steps.push(std::mem::take(&mut step));
                index += 2;
                continue;
            }
            '&' if next != Some('>') && (index == 0 || tail[index - 1] != '>') => return None,
            '|' | '(' | ')' | '<' | '#' => return None,
            _ => {}
        }
        step.push(char);
        index += 1;
    }
    if quote.is_some() {
        return None;
    }
    steps.push(step);
    Some(steps)
}

/// `isClaudeSleepTimer`: a background command that only sleeps for a finite time, then at most
/// prints the time or a note, is a timer the agent set to check back. Any other step
/// (`sleep 5 && npm run dev`) may never end.
pub fn is_claude_sleep_timer(command: &str) -> bool {
    let command: Vec<char> = command.chars().collect();
    after_sleep(&command)
        .and_then(split_sleep_timer_steps)
        .is_some_and(|steps| {
            steps.iter().all(|step| {
                // Bash separates words only with spaces and tabs, so `true\rnpm` is not `true`.
                let step = step.trim_start_matches([' ', '\t']);
                step.is_empty()
                    || ["date", "echo", "printf", "true", ":"]
                        .iter()
                        .any(|report| {
                            step.strip_prefix(report).is_some_and(|rest| {
                                rest.is_empty() || rest.starts_with([' ', '\t'])
                            })
                        })
            })
        })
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
    fn recognises_sleep_timers_with_multiple_durations_and_leading_dots() {
        for (command, expected) in [
            ("sleep 1m 30s && printf done", true),
            ("sleep 0.01s 0.02s; date", true),
            ("sleep .5; date", true),
            ("sleep '.5m'; date", true),
            (r#"sleep ".5m" && date"#, true),
            ("sleep 5 && npm run dev", false),
            ("sleep 1m 30s && npm run dev", false),
            ("sleep .5 && npm run dev", false),
            ("sleep .", false),
        ] {
            assert_eq!(is_claude_sleep_timer(command), expected, "{command}");
        }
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
    fn encodes_session_cron_tasks() {
        let cron = ClaudeSessionCron {
            id: "35f28405".to_string(),
            schedule: "7 */3 * * *".to_string(),
        };
        assert_eq!(
            serde_json::to_string(&claude_session_cron_task(&cron)).expect("encode cron"),
            r#"{"taskId":"claude-session-cron:35f28405","description":"Scheduled job (7 */3 * * *)","kind":"command"}"#
        );
        assert_eq!(
            claude_session_crons_from_value(&json!([
                { "id": "a", "schedule": "*/5 * * * *", "recurring": true, "prompt": "check" },
                { "id": "", "schedule": "* * * * *" },
                { "id": "b" },
                null,
            ])),
            vec![ClaudeSessionCron {
                id: "a".to_string(),
                schedule: "*/5 * * * *".to_string(),
            }]
        );
        assert!(claude_session_crons_from_value(&json!([])).is_empty());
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

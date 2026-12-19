#![allow(dead_code)]
//! Provider notifications, ported from
//! `packages/provider-core/src/server/notification.ts`.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NotificationOutcome {
    Failed,
    Cancelled,
    Updated,
    Completed,
    Unknown,
}

impl NotificationOutcome {
    fn as_str(self) -> &'static str {
        match self {
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Updated => "updated",
            Self::Completed => "completed",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackgroundWork {
    pub kind: String,
    pub label: Option<String>,
    pub child_thread_id: Option<String>,
    pub exit_code: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackgroundWorkReport {
    pub kind: String,
    pub label: Option<String>,
    pub child_thread_id: Option<String>,
    pub exit_code: Option<i64>,
    pub outcome: NotificationOutcome,
}

const LABEL_MAX_LENGTH: usize = 80;

fn is_js_space(ch: char) -> bool {
    matches!(
        ch,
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

fn js_trim(value: &str) -> &str {
    value.trim_matches(is_js_space)
}

/// `reportLabel`: the first line, trimmed, capped at `LABEL_MAX_LENGTH` UTF-16 units.
pub fn report_label(label: Option<&str>) -> Option<String> {
    let label = label?;
    let trimmed = js_trim(label);
    let first_line = js_trim(trimmed.split('\n').next().unwrap_or(""));
    if first_line.is_empty() {
        return None;
    }
    let units: Vec<u16> = first_line.encode_utf16().collect();
    if units.len() <= LABEL_MAX_LENGTH {
        return Some(first_line.to_owned());
    }
    let mut end = LABEL_MAX_LENGTH - 1;
    let previous = units.get(end.saturating_sub(1)).copied().unwrap_or(0);
    let next = units.get(end).copied().unwrap_or(0);
    if (0xd800..=0xdbff).contains(&previous) && (0xdc00..=0xdfff).contains(&next) {
        end -= 1;
    }
    Some(format!("{}…", String::from_utf16_lossy(&units[..end])))
}

const KIND_NOUN: [(&str, &str, &str); 4] = [
    ("subagent", "Subagent", "subagents"),
    ("command", "Command", "commands"),
    ("monitor", "Monitor", "monitors"),
    ("background_task", "Background task", "background tasks"),
];

fn kind_noun(kind: &str) -> (&str, &str) {
    let entry = KIND_NOUN
        .iter()
        .find(|(candidate, _, _)| *candidate == kind)
        .unwrap_or(&("background_task", "Background task", "background tasks"));
    (entry.1, entry.2)
}

fn outcome_verb(kind: &str, outcome: NotificationOutcome) -> &'static str {
    match outcome {
        NotificationOutcome::Failed => "failed",
        NotificationOutcome::Cancelled => "was stopped",
        NotificationOutcome::Updated => {
            if kind == "monitor" {
                "reported new output"
            } else {
                "updated"
            }
        }
        NotificationOutcome::Completed | NotificationOutcome::Unknown => "finished",
    }
}

fn combined_outcome(outcomes: &[NotificationOutcome]) -> NotificationOutcome {
    if outcomes.contains(&NotificationOutcome::Failed) {
        return NotificationOutcome::Failed;
    }
    if outcomes.contains(&NotificationOutcome::Cancelled) {
        return NotificationOutcome::Cancelled;
    }
    if !outcomes.is_empty()
        && outcomes
            .iter()
            .all(|outcome| *outcome == NotificationOutcome::Completed)
    {
        return NotificationOutcome::Completed;
    }
    if outcomes.contains(&NotificationOutcome::Updated) {
        NotificationOutcome::Updated
    } else {
        NotificationOutcome::Unknown
    }
}

fn exit_suffix(report: &BackgroundWorkReport) -> String {
    if report.kind == "command"
        && let Some(exit_code) = report.exit_code
    {
        format!(" (exit {exit_code})")
    } else {
        String::new()
    }
}

fn named_report(report: &BackgroundWorkReport, capitalize: bool, verb: Option<&str>) -> String {
    let (noun, _) = kind_noun(&report.kind);
    let label = report_label(report.label.as_deref());
    let noun = if capitalize {
        noun.to_owned()
    } else {
        noun.to_lowercase()
    };
    let label_part = match label {
        Some(label) => format!(" \"{label}\""),
        None => String::new(),
    };
    let verb_part = match verb {
        Some(verb) => format!(" {verb}"),
        None => String::new(),
    };
    format!("{noun}{label_part}{verb_part}{}", exit_suffix(report))
}

const OUTCOME_GROUPS: [NotificationOutcome; 4] = [
    NotificationOutcome::Failed,
    NotificationOutcome::Cancelled,
    NotificationOutcome::Updated,
    NotificationOutcome::Completed,
];

fn normalized_outcome(outcome: NotificationOutcome) -> NotificationOutcome {
    if outcome == NotificationOutcome::Unknown {
        NotificationOutcome::Completed
    } else {
        outcome
    }
}

fn group_verb(group: NotificationOutcome, count: usize) -> &'static str {
    match group {
        NotificationOutcome::Failed => "failed",
        NotificationOutcome::Cancelled => {
            if count == 1 {
                "was stopped"
            } else {
                "were stopped"
            }
        }
        NotificationOutcome::Updated => "updated",
        NotificationOutcome::Completed => "finished",
        NotificationOutcome::Unknown => "unknown",
    }
}

fn join_names(names: &[String]) -> String {
    if names.len() <= 1 {
        return names.join("");
    }
    let last = names.last().map(String::as_str).unwrap_or("");
    format!("{} and {last}", names[..names.len() - 1].join(", "))
}

fn reports_summary(reports: &[BackgroundWorkReport]) -> String {
    let Some(first) = reports.first() else {
        return String::new();
    };
    if reports.len() == 1 {
        let label = report_label(first.label.as_deref());
        let (noun, _) = kind_noun(&first.kind);
        let label_part = match label {
            Some(label) => format!(" \"{label}\""),
            None => String::new(),
        };
        return format!(
            "{noun}{label_part} {}{}",
            outcome_verb(&first.kind, first.outcome),
            exit_suffix(first)
        );
    }
    let groups: Vec<(NotificationOutcome, usize)> = OUTCOME_GROUPS
        .iter()
        .filter_map(|group| {
            let count = reports
                .iter()
                .filter(|report| normalized_outcome(report.outcome) == *group)
                .count();
            (count > 0).then_some((*group, count))
        })
        .collect();
    if reports.len() > 3
        || reports
            .iter()
            .all(|report| report_label(report.label.as_deref()).is_none())
    {
        let kinds: HashSet<&str> = reports.iter().map(|report| report.kind.as_str()).collect();
        let (noun, nouns) = if kinds.len() == 1 {
            kind_noun(&first.kind)
        } else {
            kind_noun("background_task")
        };
        let parts: Vec<String> = groups
            .iter()
            .enumerate()
            .map(|(index, (group, count))| {
                if index == 0 {
                    let word = if *count == 1 {
                        noun.to_lowercase()
                    } else {
                        nouns.to_owned()
                    };
                    format!("{count} {word} {}", group_verb(*group, *count))
                } else {
                    format!("{count} {}", group_verb(*group, *count))
                }
            })
            .collect();
        return join_names(&parts);
    }
    if groups.len() > 1 {
        let parts: Vec<String> = reports
            .iter()
            .enumerate()
            .map(|(index, report)| {
                named_report(
                    report,
                    index == 0,
                    Some(outcome_verb(&report.kind, report.outcome)),
                )
            })
            .collect();
        return join_names(&parts);
    }
    let group = groups
        .first()
        .map(|(group, _)| *group)
        .unwrap_or(NotificationOutcome::Unknown);
    let names: Vec<String> = reports
        .iter()
        .enumerate()
        .map(|(index, report)| named_report(report, index == 0, None))
        .collect();
    format!(
        "{} {}",
        join_names(&names),
        group_verb(group, reports.len())
    )
}

fn reports_source(reports: &[BackgroundWorkReport]) -> Value {
    let Some(first) = reports.first() else {
        return json!({"kind": "background_task"});
    };
    let rest = &reports[1..];
    if rest.iter().any(|report| report.kind != first.kind) {
        return json!({"kind": "background_task"});
    }
    match first.kind.as_str() {
        "subagent" => {
            if rest.is_empty()
                && let Some(child_thread_id) = &first.child_thread_id
            {
                return json!({"kind": "subagent", "childThreadId": child_thread_id});
            }
            json!({"kind": "subagent"})
        }
        "command" | "monitor" | "background_task" => json!({"kind": first.kind}),
        _ => json!({"kind": "background_task"}),
    }
}

/// `backgroundWorkNotification`.
pub fn background_work_notification(reports: &[BackgroundWorkReport]) -> Option<Value> {
    let first = reports.first()?;
    let _ = first;
    let outcomes: Vec<NotificationOutcome> = reports.iter().map(|report| report.outcome).collect();
    let outcome = combined_outcome(&outcomes);
    Some(json!({
        "source": reports_source(reports),
        "outcome": outcome.as_str(),
        "summary": reports_summary(reports),
    }))
}

fn delegated_task_report(task: Option<&Value>) -> BackgroundWorkReport {
    let status = task
        .and_then(|task| task.get("status"))
        .and_then(Value::as_str);
    let outcome = match status {
        Some("failed") => NotificationOutcome::Failed,
        Some("cancelled") | Some("interrupted") => NotificationOutcome::Cancelled,
        Some("completed") => NotificationOutcome::Completed,
        _ => NotificationOutcome::Unknown,
    };
    let label = task.and_then(|task| {
        let title = task
            .get("title")
            .and_then(Value::as_str)
            .map(js_trim)
            .filter(|title| !title.is_empty());
        title.map(str::to_owned).or_else(|| {
            task.get("prompt")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
    });
    let child_thread_id = task
        .and_then(|task| task.get("childThreadId"))
        .filter(|value| !value.is_null())
        .and_then(Value::as_str)
        .map(str::to_owned);
    BackgroundWorkReport {
        kind: "subagent".to_owned(),
        label,
        child_thread_id,
        exit_code: None,
        outcome,
    }
}

fn delegated_completion_notification(completion: &Value, tasks: &[Value]) -> Value {
    let task_ids: Vec<Value> = completion
        .get("taskIds")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let reports: Vec<BackgroundWorkReport> = task_ids
        .iter()
        .map(|task_id| {
            let id = task_id.as_str().unwrap_or("");
            delegated_task_report(
                tasks
                    .iter()
                    .find(|task| task.get("id").and_then(Value::as_str) == Some(id)),
            )
        })
        .collect();
    let parent_run_id = completion.get("parentRunId").and_then(Value::as_str);
    let delegated_by_run = tasks
        .iter()
        .filter(|task| {
            task.get("origin").and_then(Value::as_str) == Some("app_owned")
                && task.get("runId").and_then(Value::as_str) == parent_run_id
        })
        .count();
    let outcomes: Vec<NotificationOutcome> = reports.iter().map(|report| report.outcome).collect();
    let outcome = combined_outcome(&outcomes);
    let verb = if outcome == NotificationOutcome::Failed {
        "failed"
    } else if outcome == NotificationOutcome::Cancelled {
        "stopped"
    } else {
        "finished"
    };
    if reports.len() == 1
        && let Some(only) = reports.first()
    {
        let label = report_label(only.label.as_deref());
        let label_part = match label {
            Some(label) => format!(" \"{label}\""),
            None => String::new(),
        };
        let mut source = Map::new();
        source.insert(
            "kind".to_owned(),
            Value::String("delegated_task".to_owned()),
        );
        source.insert("taskIds".to_owned(), Value::Array(task_ids));
        if let Some(child_thread_id) = &only.child_thread_id {
            source.insert(
                "childThreadId".to_owned(),
                Value::String(child_thread_id.clone()),
            );
        }
        return json!({
            "source": Value::Object(source),
            "outcome": outcome.as_str(),
            "summary": format!("Delegated task{label_part} {verb}"),
        });
    }
    let labels: Vec<String> = reports
        .iter()
        .filter_map(|report| report_label(report.label.as_deref()))
        .collect();
    let count = if delegated_by_run > task_ids.len() {
        format!("{} of {delegated_by_run}", task_ids.len())
    } else {
        task_ids.len().to_string()
    };
    let labels_part = if labels.is_empty() {
        String::new()
    } else {
        format!(": {}", labels.join(", "))
    };
    json!({
        "source": {"kind": "delegated_task", "taskIds": task_ids},
        "outcome": outcome.as_str(),
        "summary": format!("{count} delegated tasks {verb}{labels_part}"),
    })
}

const STRIPPED_TURN_ITEM_KEYS: [&str; 9] = [
    "type",
    "messageId",
    "inputIntent",
    "text",
    "attachments",
    "createdBy",
    "creationSource",
    "scheduledTaskId",
    "modelSwitch",
];

/// `notificationTurnItem`.
pub fn notification_turn_item(item: &Value, message: &Value, tasks: &[Value]) -> Value {
    if item.get("type").and_then(Value::as_str) != Some("user_message") {
        return item.clone();
    }
    let notification = if let Some(completion) = message
        .get("delegatedCompletion")
        .filter(|value| !value.is_null())
    {
        delegated_completion_notification(completion, tasks)
    } else if let Some(notification) = message.get("notification").filter(|value| !value.is_null())
    {
        notification.clone()
    } else {
        return item.clone();
    };
    let Some(base) = item.as_object() else {
        return item.clone();
    };
    let mut out = Map::new();
    for (key, value) in base {
        if !STRIPPED_TURN_ITEM_KEYS.contains(&key.as_str()) {
            out.insert(key.clone(), value.clone());
        }
    }
    out.insert("type".to_owned(), Value::String("notification".to_owned()));
    if let Some(notification) = notification.as_object() {
        for (key, value) in notification {
            out.insert(key.clone(), value.clone());
        }
    }
    Value::Object(out)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn report(
        kind: &str,
        label: Option<&str>,
        outcome: NotificationOutcome,
        exit_code: Option<i64>,
        child_thread_id: Option<&str>,
    ) -> BackgroundWorkReport {
        BackgroundWorkReport {
            kind: kind.to_owned(),
            label: label.map(str::to_owned),
            child_thread_id: child_thread_id.map(str::to_owned),
            exit_code,
            outcome,
        }
    }

    #[test]
    fn names_one_piece_of_work_and_the_thread_of_a_subagent() {
        assert_eq!(
            background_work_notification(&[report(
                "subagent",
                Some("Review src/math.ts"),
                NotificationOutcome::Completed,
                None,
                Some("thread:child")
            )]),
            Some(json!({
                "source": {"kind": "subagent", "childThreadId": "thread:child"},
                "outcome": "completed",
                "summary": "Subagent \"Review src/math.ts\" finished",
            }))
        );
        assert_eq!(
            background_work_notification(&[report(
                "command",
                Some("npm test\nnpm run lint"),
                NotificationOutcome::Failed,
                Some(1),
                None
            )])
            .unwrap()["summary"],
            "Command \"npm test\" failed (exit 1)"
        );
        assert_eq!(
            background_work_notification(&[report(
                "monitor",
                Some("Three ticks"),
                NotificationOutcome::Updated,
                None,
                None
            )])
            .unwrap()["summary"],
            "Monitor \"Three ticks\" reported new output"
        );
        let long_label = format!("{}😀 and more", "a".repeat(78));
        assert_eq!(
            background_work_notification(&[report(
                "command",
                Some(&long_label),
                NotificationOutcome::Completed,
                None,
                None
            )])
            .unwrap()["summary"],
            format!("Command \"{}…\" finished", "a".repeat(78))
        );
    }

    #[test]
    fn names_every_piece_of_work_that_ended_together_without_opening_one_of_them() {
        let notification = background_work_notification(&[
            report(
                "subagent",
                Some("Agent B"),
                NotificationOutcome::Cancelled,
                None,
                Some("thread:child"),
            ),
            report(
                "command",
                Some("Sleep 60 seconds"),
                NotificationOutcome::Cancelled,
                None,
                None,
            ),
        ]);
        assert_eq!(
            notification,
            Some(json!({
                "source": {"kind": "background_task"},
                "outcome": "cancelled",
                "summary": "Subagent \"Agent B\" and command \"Sleep 60 seconds\" were stopped",
            }))
        );
        let two = background_work_notification(&[
            report(
                "command",
                Some("npm test"),
                NotificationOutcome::Completed,
                Some(0),
                None,
            ),
            report(
                "command",
                Some("npm run lint"),
                NotificationOutcome::Failed,
                Some(1),
                None,
            ),
        ])
        .unwrap();
        assert_eq!(two["outcome"], "failed");
        assert_eq!(
            two["summary"],
            "Command \"npm test\" finished (exit 0) and command \"npm run lint\" failed (exit 1)"
        );
    }

    #[test]
    fn counts_work_it_cannot_list() {
        let mut reports: Vec<BackgroundWorkReport> = ["a", "b", "c", "d"]
            .iter()
            .map(|label| {
                report(
                    "subagent",
                    Some(label),
                    NotificationOutcome::Completed,
                    None,
                    None,
                )
            })
            .collect();
        assert_eq!(
            background_work_notification(&reports),
            Some(json!({
                "source": {"kind": "subagent"},
                "outcome": "completed",
                "summary": "4 subagents finished",
            }))
        );
        reports[0].outcome = NotificationOutcome::Failed;
        assert_eq!(
            background_work_notification(&reports),
            Some(json!({
                "source": {"kind": "subagent"},
                "outcome": "failed",
                "summary": "1 subagent failed and 3 finished",
            }))
        );
    }

    #[test]
    fn opens_the_child_thread_of_a_single_delegated_task() {
        let user_message = json!({
            "id": "item:delivery",
            "threadId": "thread:parent",
            "runId": "run:delivery",
            "nodeId": null,
            "providerThreadId": null,
            "providerTurnId": null,
            "nativeItemRef": null,
            "parentItemId": null,
            "ordinal": 1,
            "status": "completed",
            "title": null,
            "startedAt": "2026-09-27T00:00:00.000Z",
            "completedAt": "2026-09-27T00:00:00.000Z",
            "updatedAt": "2026-09-27T00:00:00.000Z",
            "type": "user_message",
            "messageId": "message:delivery",
            "inputIntent": "turn_start",
            "text": "Delegated tasks reached terminal states.",
            "attachments": [],
            "createdBy": "agent",
            "creationSource": "server",
        });
        let task = |id: &str, title: &str, status: &str| {
            json!({
                "id": id,
                "runId": "run:parent",
                "origin": "app_owned",
                "title": title,
                "prompt": format!("{title} prompt"),
                "status": status,
                "childThreadId": format!("thread:{id}"),
            })
        };
        let tasks = vec![
            task("a", "Review src/math.ts", "completed"),
            task("b", "Write tests", "completed"),
            task("c", "Update docs", "running"),
        ];
        let delivery = json!({
            "delegatedCompletion": {
                "parentRunId": "run:parent",
                "generation": 1,
                "taskIds": ["a"],
            }
        });
        let item = notification_turn_item(&user_message, &delivery, &tasks);
        assert_eq!(item["type"], "notification");
        assert_eq!(
            item["summary"],
            "Delegated task \"Review src/math.ts\" finished"
        );
        assert_eq!(
            item["source"],
            json!({"kind": "delegated_task", "taskIds": ["a"], "childThreadId": "thread:a"})
        );
        assert_eq!(item["id"], "item:delivery");
        assert!(item.get("messageId").is_none());
        assert!(item.get("text").is_none());
    }
}

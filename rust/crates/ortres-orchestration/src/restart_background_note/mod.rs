#![allow(dead_code)]

//! Port of `apps/server/src/orchestration-v2/RestartBackgroundNote.ts` lines 1–303 (part 1 of 2).
//!
//! Shared types and the first half of the module: work/attempt aliases,
//! `MAX_LABEL_LENGTH`, `compactLabel`, `labelWithId`, `cancelledTurnItemWork`,
//! `awaitingProviderThreadId`, `restartWorkKind`, `cancelledRosterTaskWork`,
//! `MAX_NOTE_ENTRIES`, `BackgroundWorkLossCause`, `restartCancelledBackgroundWorkNote`,
//! `pendingStoppedDelegatedTasks`, `stoppedDelegatedTasksNote`, `ProviderTurnState`,
//! `isRestartNoteSource`. Depends on the `subagentProjection` ports (#1916, #2087);
//! the remaining declarations (lines 304–606) belong to part 2.
//!
//! The `@ortres/contracts` orchestration types are not generated into
//! `ortres-types` yet, so the fields this part reads/returns are modelled
//! locally with the same JSON field names.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// `Work = OrchestrationV2RestartCancelledBackgroundWork`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Work {
    pub kind: WorkKind,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub awaited: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// `Work["kind"]`: `"subagent" | "shell" | "monitor" | "task"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkKind {
    Subagent,
    Shell,
    Monitor,
    Task,
}

impl WorkKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Subagent => "subagent",
            Self::Shell => "shell",
            Self::Monitor => "monitor",
            Self::Task => "task",
        }
    }
}

/// `Attempt = Pick<OrchestrationV2RunAttempt, "id" | "runId">`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attempt {
    pub id: String,
    pub run_id: String,
}

pub const MAX_LABEL_LENGTH: usize = 160;

/// JS `String.prototype.trim` whitespace set.
fn is_js_space(character: char) -> bool {
    matches!(
        character,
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

/// `compactLabel`: collapse whitespace runs to single spaces, trim, and cap at
/// `max_length` UTF-16 code units with a `…` suffix, never splitting a surrogate pair.
pub fn compact_label(value: Option<&str>, max_length: usize) -> Option<String> {
    let value = value?;
    let mut collapsed = String::new();
    let mut in_space = false;
    for character in value.chars() {
        if is_js_space(character) {
            if !in_space {
                collapsed.push(' ');
                in_space = true;
            }
        } else {
            collapsed.push(character);
            in_space = false;
        }
    }
    let text = collapsed.trim_matches(is_js_space);
    if text.is_empty() {
        return None;
    }
    if utf16_len(text) <= max_length {
        return Some(text.to_string());
    }
    // Half an emoji serializes to a lone surrogate escape, which provider JSON parsers reject.
    let units: Vec<u16> = text.encode_utf16().collect();
    let at = if max_length >= 2 {
        units.get(max_length - 2).copied()
    } else {
        None
    };
    let end = if matches!(at, Some(0xd800..=0xdbff)) {
        max_length - 2
    } else {
        max_length.saturating_sub(1)
    };
    let prefix_units = &units[..end.min(units.len())];
    let prefix = String::from_utf16_lossy(prefix_units);
    Some(format!("{prefix}…"))
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// A bounded label that keeps its id suffix whole whenever it fits.
fn label_with_id(name: Option<&str>, fallback: &str, suffix: &str) -> String {
    let suffix_len = utf16_len(suffix);
    let budget = MAX_LABEL_LENGTH.saturating_sub(suffix_len);
    if budget < 2 {
        return compact_label(Some(&format!("{fallback}{suffix}")), MAX_LABEL_LENGTH)
            .unwrap_or_else(|| fallback.to_string());
    }
    let label = compact_label(name, budget)
        .or_else(|| compact_label(Some(fallback), budget))
        .unwrap_or_else(|| fallback.to_string());
    format!("{label}{suffix}")
}

/// `OrchestrationV2ProviderRef` (fields this part reads).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderRef {
    pub driver: String,
    #[serde(rename = "nativeId")]
    pub native_id: Option<String>,
}

/// `OrchestrationV2TurnItem` (variants this part reads).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum TurnItem {
    #[serde(rename = "subagent")]
    Subagent {
        id: String,
        #[serde(rename = "runId")]
        run_id: Option<String>,
        #[serde(rename = "providerThreadId")]
        provider_thread_id: Option<String>,
        #[serde(rename = "nativeItemRef", default)]
        native_item_ref: Option<ProviderRef>,
        origin: String,
        title: Option<String>,
        prompt: String,
    },
    #[serde(rename = "command_execution")]
    CommandExecution {
        id: String,
        #[serde(rename = "runId")]
        run_id: Option<String>,
        #[serde(rename = "providerThreadId")]
        provider_thread_id: Option<String>,
        title: Option<String>,
        input: String,
        #[serde(default)]
        monitor: bool,
        #[serde(rename = "completionWake", default)]
        completion_wake: Option<String>,
    },
    #[serde(rename = "dynamic_tool")]
    DynamicTool {
        id: String,
        #[serde(rename = "runId")]
        run_id: Option<String>,
        #[serde(rename = "providerThreadId")]
        provider_thread_id: Option<String>,
        title: Option<String>,
        #[serde(rename = "toolName", default)]
        tool_name: Option<String>,
        #[serde(default)]
        input: Value,
    },
    #[serde(other)]
    Other,
}

impl TurnItem {
    pub fn id(&self) -> &str {
        match self {
            Self::Subagent { id, .. }
            | Self::CommandExecution { id, .. }
            | Self::DynamicTool { id, .. } => id,
            Self::Other => "",
        }
    }

    pub fn run_id(&self) -> Option<&str> {
        match self {
            Self::Subagent { run_id, .. }
            | Self::CommandExecution { run_id, .. }
            | Self::DynamicTool { run_id, .. } => run_id.as_deref(),
            Self::Other => None,
        }
    }

    pub fn provider_thread_id(&self) -> Option<&str> {
        match self {
            Self::Subagent {
                provider_thread_id, ..
            }
            | Self::CommandExecution {
                provider_thread_id, ..
            }
            | Self::DynamicTool {
                provider_thread_id, ..
            } => provider_thread_id.as_deref(),
            Self::Other => None,
        }
    }
}

/// Resume id overrides the item id for native resume, such as Codex's child provider-thread id.
pub fn cancelled_turn_item_work(item: &TurnItem, resume_id: Option<&str>) -> Option<Work> {
    match item {
        TurnItem::Subagent {
            id,
            origin,
            title,
            prompt,
            native_item_ref,
            ..
        } => {
            let native_id = if origin == "provider_native" {
                resume_id.or_else(|| {
                    native_item_ref
                        .as_ref()
                        .and_then(|r| r.native_id.as_deref())
                })
            } else {
                None
            };
            let suffix = match native_id {
                None => String::new(),
                Some(native_id)
                    if native_item_ref
                        .as_ref()
                        .is_some_and(|r| r.driver == "claudeAgent") =>
                {
                    format!(" (id {native_id}; resume it with SendMessage to '{native_id}')")
                }
                Some(native_id) => format!(" (id {native_id})"),
            };
            let label_source = if compact_label(title.as_deref(), MAX_LABEL_LENGTH).is_some() {
                title.as_deref()
            } else {
                Some(prompt.as_str())
            };
            Some(Work {
                kind: WorkKind::Subagent,
                label: label_with_id(label_source, "subagent", &suffix),
                id: Some(id.clone()),
                awaited: false,
            })
        }
        TurnItem::CommandExecution {
            id,
            input,
            title,
            monitor,
            completion_wake,
            ..
        } => Some(Work {
            kind: if *monitor {
                WorkKind::Monitor
            } else {
                WorkKind::Shell
            },
            label: compact_label(Some(input), MAX_LABEL_LENGTH)
                .or_else(|| compact_label(title.as_deref(), MAX_LABEL_LENGTH))
                .unwrap_or_else(|| "background command".to_string()),
            id: Some(id.clone()),
            awaited: completion_wake.as_deref() == Some("always"),
        }),
        TurnItem::DynamicTool {
            id,
            title,
            tool_name,
            input,
            ..
        } => {
            let monitor = input
                .as_object()
                .is_some_and(|object| object.get("persistent") == Some(&Value::Bool(true)));
            Some(Work {
                kind: if monitor {
                    WorkKind::Monitor
                } else {
                    WorkKind::Task
                },
                label: compact_label(title.as_deref(), MAX_LABEL_LENGTH)
                    .or_else(|| compact_label(tool_name.as_deref(), MAX_LABEL_LENGTH))
                    .unwrap_or_else(|| "background tool".to_string()),
                id: Some(id.clone()),
                awaited: false,
            })
        }
        TurnItem::Other => None,
    }
}

/// `Pick<OrchestrationV2Run, "id" | "providerThreadId">`.
#[derive(Debug, Clone, PartialEq)]
pub struct RunProviderThreadRef {
    pub id: String,
    pub provider_thread_id: Option<String>,
}

/// Returns the awaiting provider thread; native subagents can run on children while their launching turn awaits them.
pub fn awaiting_provider_thread_id<'a>(
    item: &'a TurnItem,
    runs: &'a [RunProviderThreadRef],
) -> Option<&'a str> {
    let run_provider_thread_id = runs
        .iter()
        .find(|run| Some(run.id.as_str()) == item.run_id())
        .and_then(|run| run.provider_thread_id.as_deref());
    let is_native_subagent = matches!(
        item,
        TurnItem::Subagent { origin, .. } if origin == "provider_native"
    );
    if is_native_subagent {
        run_provider_thread_id.or_else(|| item.provider_thread_id())
    } else {
        item.provider_thread_id().or(run_provider_thread_id)
    }
}

/// `OrchestrationV2PendingBackgroundTask` (fields this part reads).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PendingBackgroundTask {
    pub kind: String,
    #[serde(rename = "taskId")]
    pub task_id: String,
    #[serde(rename = "description", default)]
    pub description: Option<String>,
    #[serde(rename = "parentTaskId", default)]
    pub parent_task_id: Option<String>,
    #[serde(default)]
    pub awaited: bool,
}

fn restart_work_kind(task: &PendingBackgroundTask) -> WorkKind {
    match task.kind.as_str() {
        "command" => WorkKind::Shell,
        "subagent" => WorkKind::Subagent,
        "monitor" => WorkKind::Monitor,
        "background_task" => WorkKind::Task,
        _ => WorkKind::Task,
    }
}

pub fn cancelled_roster_task_work(task: &PendingBackgroundTask) -> Work {
    if let Some(parent_task_id) = &task.parent_task_id {
        return Work {
            kind: WorkKind::Subagent,
            label: label_with_id(
                task.description.as_deref(),
                "background task",
                &format!(" (subagent {parent_task_id})"),
            ),
            id: Some(parent_task_id.clone()),
            awaited: false,
        };
    }
    let kind = restart_work_kind(task);
    let description = compact_label(task.description.as_deref(), MAX_LABEL_LENGTH);
    let label_source = match &description {
        Some(description) => format!("{description} (id {})", task.task_id),
        None => task.task_id.clone(),
    };
    Work {
        kind,
        label: compact_label(Some(&label_source), MAX_LABEL_LENGTH)
            .unwrap_or_else(|| "background task".to_string()),
        id: Some(task.task_id.clone()),
        awaited: task.awaited,
    }
}

pub const MAX_NOTE_ENTRIES: usize = 10;

/// Why background work stopped: an Ortres server restart, or the provider process exiting under a live server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundWorkLossCause {
    ServerRestart,
    ProviderExit,
}

/// Bounds entries and labels to protect the context budget.
pub fn restart_cancelled_background_work_note(
    work: &[Work],
    cause: BackgroundWorkLossCause,
) -> String {
    let omitted = work.len().saturating_sub(MAX_NOTE_ENTRIES);
    let mut lines = vec![format!(
        "Note: {}, and this background work was cancelled before it finished. It will not report back on its own, so resume or restart what you still need and wait for its result:",
        if cause == BackgroundWorkLossCause::ProviderExit {
            "the agent runtime process exited"
        } else {
            "the Ortres server restarted"
        }
    )];
    for entry in work.iter().take(MAX_NOTE_ENTRIES) {
        lines.push(format!("- {}: {}", entry.kind.as_str(), entry.label));
    }
    if omitted > 0 {
        lines.push(format!("- and {omitted} more"));
    }
    lines.join("\n")
}

/// `OrchestrationV2Run` (fields this part reads).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Run {
    pub id: String,
    #[serde(rename = "providerThreadId", default)]
    pub provider_thread_id: Option<String>,
    #[serde(rename = "userMessageId")]
    pub user_message_id: String,
    #[serde(rename = "activeAttemptId", default)]
    pub active_attempt_id: Option<String>,
    pub status: String,
    #[serde(rename = "requestedAt", default)]
    pub requested_at: String,
    #[serde(rename = "delegatedCompletion", default)]
    pub delegated_completion: Option<DelegatedCompletionCohort>,
    #[serde(rename = "restartCancelledBackgroundWork", default)]
    pub restart_cancelled_background_work: Option<Vec<Work>>,
}

/// `OrchestrationV2DelegatedCompletionCohort` (fields this part reads).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DelegatedCompletionCohort {
    pub disposition: String,
}

/// `OrchestrationV2DelegatedCompletionTaskDelivery` (fields this part reads).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DelegatedCompletionTaskDelivery {
    pub state: String,
}

/// `OrchestrationV2Subagent` (fields this part reads).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Subagent {
    pub id: String,
    #[serde(rename = "runId", default)]
    pub run_id: Option<String>,
    pub origin: String,
    pub prompt: String,
    pub title: Option<String>,
    pub status: String,
    #[serde(rename = "cancelledRunId", default)]
    pub cancelled_run_id: Option<String>,
    #[serde(rename = "completionDelivery", default)]
    pub completion_delivery: Option<DelegatedCompletionTaskDelivery>,
    #[serde(rename = "completedAt", default)]
    pub completed_at: Option<String>,
}

/// `ProviderTurnState = Pick<OrchestrationV2ProviderTurn, "runAttemptId" | "providerThreadId" | "status" | "promptDropped">`.
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderTurnState {
    pub run_attempt_id: String,
    pub provider_thread_id: Option<String>,
    pub status: String,
    pub prompt_dropped: bool,
}

/// `isDeliveredProviderTurn` from `@ortres/contracts`.
pub fn is_delivered_provider_turn(turn: &ProviderTurnState) -> bool {
    !turn.prompt_dropped
}

/// Input to `pendingStoppedDelegatedTasks`.
pub struct PendingStoppedDelegatedTasksInput<'a> {
    pub provider_thread_id: Option<&'a str>,
    pub runs: &'a [Run],
    pub provider_turns: &'a [ProviderTurnState],
    pub attempts: &'a [Attempt],
    pub subagents: &'a [Subagent],
    pub compaction_message_ids: &'a HashSet<String>,
}

/// Delegated tasks a Stop on this provider thread interrupted, until a turn requested after they
/// ended completes. A run's turn start reads tasks after its request, but can record startedAt
/// later. A fresh context starts a new provider thread, so it never inherits the note.
pub fn pending_stopped_delegated_tasks(
    input: &PendingStoppedDelegatedTasksInput<'_>,
) -> Vec<Subagent> {
    let stopped_run_ids: HashSet<&str> = input
        .runs
        .iter()
        .filter(|run| {
            run.provider_thread_id.as_deref() == input.provider_thread_id
                && run
                    .delegated_completion
                    .as_ref()
                    .is_some_and(|c| c.disposition == "stopped")
        })
        .map(|run| run.id.as_str())
        .collect();
    if stopped_run_ids.is_empty() {
        return Vec::new();
    }
    let completed_attempt_ids: HashSet<&str> = input
        .provider_turns
        .iter()
        .filter(|turn| turn.status == "completed")
        .map(|turn| turn.run_attempt_id.as_str())
        .collect();
    let told_run_requests: Vec<u64> = input
        .runs
        .iter()
        .filter(|run| {
            run.provider_thread_id.as_deref() == input.provider_thread_id
                && !input.compaction_message_ids.contains(&run.user_message_id)
                && input.attempts.iter().any(|attempt| {
                    attempt.run_id == run.id && completed_attempt_ids.contains(attempt.id.as_str())
                })
        })
        .map(|run| epoch_millis(&run.requested_at))
        .collect();
    input
        .subagents
        .iter()
        .filter(|task| {
            task.origin == "app_owned"
                && task
                    .run_id
                    .as_ref()
                    .is_some_and(|id| stopped_run_ids.contains(id.as_str()))
                && task.status == "interrupted"
                && task.cancelled_run_id.is_none()
                && task
                    .completion_delivery
                    .as_ref()
                    .is_some_and(|d| d.state == "disposed")
                && task.completed_at.is_some()
                && !told_run_requests.iter().any(|&requested| {
                    requested > epoch_millis(task.completed_at.as_deref().unwrap_or(""))
                })
        })
        .cloned()
        .collect()
}

fn epoch_millis(iso: &str) -> u64 {
    // DateTimeUtc wire values are ISO-8601 UTC with millisecond precision.
    parse_iso_millis(iso).unwrap_or(0)
}

fn parse_iso_millis(iso: &str) -> Option<u64> {
    let bytes = iso.as_bytes();
    if bytes.len() < 19 {
        return None;
    }
    let year: i64 = iso.get(0..4)?.parse().ok()?;
    let month: u32 = iso.get(5..7)?.parse().ok()?;
    let day: u32 = iso.get(8..10)?.parse().ok()?;
    let hour: u32 = iso.get(11..13)?.parse().ok()?;
    let minute: u32 = iso.get(14..16)?.parse().ok()?;
    let second: u32 = iso.get(17..19)?.parse().ok()?;
    let millis: u32 = if bytes.len() > 20 && bytes[19] == b'.' {
        let frac = &iso[20..];
        let digits: String = frac.chars().take_while(char::is_ascii_digit).collect();
        let mut padded = digits;
        while padded.len() < 3 {
            padded.push('0');
        }
        padded.truncate(3);
        padded.parse().ok()?
    } else {
        0
    };
    let days = days_from_civil(year, month, day)?;
    (days as u64).checked_mul(86_400_000)?.checked_add(
        (hour as u64) * 3_600_000
            + (minute as u64) * 60_000
            + (second as u64) * 1000
            + millis as u64,
    )
}

fn days_from_civil(year: i64, month: u32, day: u32) -> Option<i64> {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 } as i64;
    let doy = (153 * mp + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

pub fn stopped_delegated_tasks_note(tasks: &[Subagent]) -> String {
    let omitted = tasks.len().saturating_sub(MAX_NOTE_ENTRIES);
    let mut lines = vec![
        "Note: Stop on this thread also stopped these delegated tasks before they finished. They will not report back on their own, so check them with task_status and start again what you still need:"
            .to_string(),
    ];
    for task in tasks.iter().take(MAX_NOTE_ENTRIES) {
        let label_source = if compact_label(task.title.as_deref(), MAX_LABEL_LENGTH).is_some() {
            task.title.as_deref()
        } else {
            Some(task.prompt.as_str())
        };
        lines.push(format!(
            "- {}",
            label_with_id(
                label_source,
                "delegated task",
                &format!(" (task {})", task.id)
            )
        ));
    }
    if omitted > 0 {
        lines.push(format!("- and {omitted} more"));
    }
    lines.join("\n")
}

/// `Pick<OrchestrationV2Run, "status" | "activeAttemptId" | "restartCancelledBackgroundWork">`.
#[derive(Debug, Clone, PartialEq)]
pub struct RestartNoteSource {
    pub status: String,
    pub active_attempt_id: Option<String>,
    pub restart_cancelled_background_work: Option<Vec<Work>>,
}

pub fn is_restart_note_source<F>(source: &RestartNoteSource, attempt_cancelled: F) -> bool
where
    F: Fn(Option<&str>) -> bool,
{
    is_note_source(source, &attempt_cancelled)
}

fn is_note_source<F>(source: &RestartNoteSource, attempt_cancelled: &F) -> bool
where
    F: Fn(Option<&str>) -> bool,
{
    // Failed and interrupted turns never continue; recovery-cancelled waiting runs still qualify.
    (source.status == "completed" || source.status == "waiting" || source.status == "cancelled")
        && source
            .restart_cancelled_background_work
            .as_ref()
            .is_some_and(|work| !work.is_empty())
        && !attempt_cancelled(source.active_attempt_id.as_deref())
}

impl RestartNoteSource {
    pub fn from_run(run: &Run) -> Self {
        Self {
            status: run.status.clone(),
            active_attempt_id: run.active_attempt_id.clone(),
            restart_cancelled_background_work: run.restart_cancelled_background_work.clone(),
        }
    }
}

/// TS-shaped wrapper: `isRestartNoteSource(source, providerTurns)`.
pub fn is_restart_note_source_for_turns(
    source: &RestartNoteSource,
    provider_turns: &[ProviderTurnState],
) -> bool {
    is_note_source(source, &|attempt_id: Option<&str>| {
        provider_turns.iter().any(|turn| {
            Some(turn.run_attempt_id.as_str()) == attempt_id && turn.status == "cancelled"
        })
    })
}

fn is_awaited_work(work: &Work) -> bool {
    work.awaited || (work.kind != WorkKind::Shell && work.kind != WorkKind::Monitor)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn work(kind: WorkKind, label: &str) -> Work {
        Work {
            kind,
            label: label.to_string(),
            id: None,
            awaited: false,
        }
    }

    fn task(kind: &str, task_id: &str) -> PendingBackgroundTask {
        PendingBackgroundTask {
            kind: kind.to_string(),
            task_id: task_id.to_string(),
            description: None,
            parent_task_id: None,
            awaited: false,
        }
    }

    // TS: "names a lost subagent by the id the agent resumes it with" (in-scope parts)
    #[test]
    fn names_a_lost_subagent_by_the_id_the_agent_resumes_it_with() {
        let mut own_shell = task("command", "shell-1");
        own_shell.description = Some("sleep 150".to_string());
        own_shell.parent_task_id = Some("agent-1".to_string());
        let own_shell_work = cancelled_roster_task_work(&own_shell);
        assert_eq!(
            own_shell_work,
            Work {
                kind: WorkKind::Subagent,
                label: "sleep 150 (subagent agent-1)".to_string(),
                id: Some("agent-1".to_string()),
                awaited: false,
            }
        );
        assert!(is_awaited_work(&own_shell_work));

        let mut long = task("command", "shell-1");
        long.description = Some("d".repeat(400));
        long.parent_task_id = Some("agent-1".to_string());
        let long_label = cancelled_roster_task_work(&long).label;
        assert_eq!(utf16_len(&long_label), 160);
        assert!(long_label.ends_with("(subagent agent-1)"));

        let mut long_id = task("command", "shell-1");
        long_id.parent_task_id = Some("a".repeat(400));
        assert_eq!(utf16_len(&cancelled_roster_task_work(&long_id).label), 160);

        let mut emoji = task("command", "shell-1");
        emoji.description = Some(format!("{}🚀 deploy", "d".repeat(158)));
        let emoji_label = cancelled_roster_task_work(&emoji).label;
        assert!(emoji_label.is_char_boundary(emoji_label.len()));

        assert!(!is_awaited_work(&cancelled_roster_task_work(&task(
            "command", "shell-2"
        ))));
        let mut awaited_task = task("command", "tests");
        awaited_task.awaited = true;
        assert!(is_awaited_work(&cancelled_roster_task_work(&awaited_task)));
        assert!(!is_awaited_work(&cancelled_roster_task_work(&task(
            "monitor", "watchdog"
        ))));
        let mut awaited_monitor = task("monitor", "ci");
        awaited_monitor.awaited = true;
        assert!(is_awaited_work(&cancelled_roster_task_work(
            &awaited_monitor
        )));

        let codex_command = TurnItem::CommandExecution {
            id: "item-2".to_string(),
            run_id: None,
            provider_thread_id: None,
            title: None,
            input: "sleep 180".to_string(),
            monitor: false,
            completion_wake: None,
        };
        assert!(!is_awaited_work(
            &cancelled_turn_item_work(&codex_command, None).expect("work")
        ));
        let awaited_command = TurnItem::CommandExecution {
            id: "item-2".to_string(),
            run_id: None,
            provider_thread_id: None,
            title: None,
            input: "sleep 180".to_string(),
            monitor: false,
            completion_wake: Some("always".to_string()),
        };
        assert!(is_awaited_work(
            &cancelled_turn_item_work(&awaited_command, None).expect("work")
        ));

        let claude_subagent = TurnItem::Subagent {
            id: "item-1".to_string(),
            run_id: None,
            provider_thread_id: None,
            native_item_ref: Some(ProviderRef {
                driver: "claudeAgent".to_string(),
                native_id: Some("agent-1".to_string()),
            }),
            origin: "provider_native".to_string(),
            title: Some("Review".to_string()),
            prompt: String::new(),
        };
        assert_eq!(
            cancelled_turn_item_work(&claude_subagent, None)
                .expect("work")
                .label,
            "Review (id agent-1; resume it with SendMessage to 'agent-1')"
        );

        let codex_subagent = TurnItem::Subagent {
            id: "item-2".to_string(),
            run_id: None,
            provider_thread_id: None,
            native_item_ref: Some(ProviderRef {
                driver: "codex".to_string(),
                native_id: Some("call_1:agent".to_string()),
            }),
            origin: "provider_native".to_string(),
            title: Some("Audit".to_string()),
            prompt: String::new(),
        };
        assert_eq!(
            cancelled_turn_item_work(&codex_subagent, Some("agent-thread"))
                .expect("work")
                .label,
            "Audit (id agent-thread)"
        );

        let null_native = TurnItem::Subagent {
            id: "item-3".to_string(),
            run_id: None,
            provider_thread_id: None,
            native_item_ref: Some(ProviderRef {
                driver: "claudeAgent".to_string(),
                native_id: None,
            }),
            origin: "provider_native".to_string(),
            title: Some("Lost".to_string()),
            prompt: String::new(),
        };
        assert_eq!(
            cancelled_turn_item_work(&null_native, None)
                .expect("work")
                .label,
            "Lost"
        );
    }

    // TS: "tells the next completed turn about delegated tasks its Stop interrupted, once" (in-scope parts)
    #[test]
    fn tells_the_next_turn_about_stopped_delegated_tasks_once() {
        let at = |minute: u32| format!("2026-10-03T10:0{minute}:00.000Z");
        let claude_thread = "provider-thread:claude";
        let codex_thread = "provider-thread:codex";
        let spawning = Run {
            id: "run:1".to_string(),
            provider_thread_id: Some(claude_thread.to_string()),
            user_message_id: "message:1".to_string(),
            active_attempt_id: Some("attempt:1".to_string()),
            status: "completed".to_string(),
            requested_at: at(0),
            delegated_completion: Some(DelegatedCompletionCohort {
                disposition: "stopped".to_string(),
            }),
            restart_cancelled_background_work: None,
        };
        let make_task = |id: &str, title: Option<&str>| Subagent {
            id: id.to_string(),
            run_id: Some("run:1".to_string()),
            origin: "app_owned".to_string(),
            prompt: format!("Run {id}."),
            title: title.map(str::to_string),
            status: "interrupted".to_string(),
            cancelled_run_id: None,
            completion_delivery: Some(DelegatedCompletionTaskDelivery {
                state: "disposed".to_string(),
            }),
            completed_at: Some(at(1)),
        };
        let stopped = make_task("stopped", Some("Build A"));
        let mut cancelled = make_task("cancelled", None);
        cancelled.cancelled_run_id = Some("run:child".to_string());
        let mut finished = make_task("finished", None);
        finished.status = "completed".to_string();
        let mut delivered = make_task("delivered", None);
        delivered.completion_delivery = Some(DelegatedCompletionTaskDelivery {
            state: "delivered".to_string(),
        });
        let subagents = vec![stopped.clone(), cancelled, finished, delivered];

        let pending = |runs: &[Run], thread: &str| -> Vec<Subagent> {
            let turns: Vec<ProviderTurnState> = runs
                .iter()
                .map(|run| ProviderTurnState {
                    run_attempt_id: run.active_attempt_id.clone().unwrap_or_default(),
                    provider_thread_id: run.provider_thread_id.clone(),
                    status: "completed".to_string(),
                    prompt_dropped: false,
                })
                .collect();
            let attempts: Vec<Attempt> = runs
                .iter()
                .map(|run| Attempt {
                    id: run.active_attempt_id.clone().unwrap_or_default(),
                    run_id: run.id.clone(),
                })
                .collect();
            pending_stopped_delegated_tasks(&PendingStoppedDelegatedTasksInput {
                provider_thread_id: Some(thread),
                runs,
                provider_turns: &turns,
                attempts: &attempts,
                subagents: &subagents,
                compaction_message_ids: &HashSet::new(),
            })
        };

        assert_eq!(
            pending(std::slice::from_ref(&spawning), claude_thread),
            vec![stopped.clone()]
        );
        assert_eq!(
            pending(std::slice::from_ref(&spawning), codex_thread),
            Vec::<Subagent>::new()
        );
        assert_eq!(
            stopped_delegated_tasks_note(std::slice::from_ref(&stopped))
                .split('\n')
                .nth(1),
            Some("- Build A (task stopped)")
        );
        let racing = Run {
            id: "run:2".to_string(),
            provider_thread_id: Some(claude_thread.to_string()),
            user_message_id: "message:2".to_string(),
            active_attempt_id: Some("attempt:2".to_string()),
            status: "completed".to_string(),
            requested_at: at(0),
            delegated_completion: None,
            restart_cancelled_background_work: None,
        };
        assert_eq!(
            pending(&[spawning.clone(), racing.clone()], claude_thread),
            vec![stopped.clone()]
        );
        let later_claude = Run {
            id: "run:3".to_string(),
            provider_thread_id: Some(claude_thread.to_string()),
            user_message_id: "message:3".to_string(),
            active_attempt_id: Some("attempt:3".to_string()),
            status: "completed".to_string(),
            requested_at: at(2),
            delegated_completion: None,
            restart_cancelled_background_work: None,
        };
        assert_eq!(
            pending(
                &[spawning.clone(), racing.clone(), later_claude],
                claude_thread
            ),
            Vec::<Subagent>::new()
        );
        let later_codex = Run {
            id: "run:3-codex".to_string(),
            provider_thread_id: Some(codex_thread.to_string()),
            user_message_id: "message:3-codex".to_string(),
            active_attempt_id: Some("attempt:3-codex".to_string()),
            status: "completed".to_string(),
            requested_at: at(2),
            delegated_completion: None,
            restart_cancelled_background_work: None,
        };
        assert_eq!(
            pending(&[spawning, later_codex], claude_thread),
            vec![stopped]
        );
    }

    #[test]
    fn note_bounds_entries_and_names_the_cause() {
        let entries: Vec<Work> = (0..12)
            .map(|i| work(WorkKind::Shell, &format!("job {i}")))
            .collect();
        let note = restart_cancelled_background_work_note(
            &entries,
            BackgroundWorkLossCause::ServerRestart,
        );
        let lines: Vec<&str> = note.split('\n').collect();
        assert_eq!(lines.len(), 12);
        assert!(lines[0].starts_with("Note: the Ortres server restarted,"));
        assert_eq!(lines[1], "- shell: job 0");
        assert_eq!(lines[11], "- and 2 more");
        let provider_note =
            restart_cancelled_background_work_note(&entries, BackgroundWorkLossCause::ProviderExit);
        assert!(provider_note.starts_with("Note: the agent runtime process exited,"));
    }

    #[test]
    fn is_restart_note_source_checks_status_work_and_cancelled_attempt() {
        let source = RestartNoteSource {
            status: "completed".to_string(),
            active_attempt_id: Some("attempt:1".to_string()),
            restart_cancelled_background_work: Some(vec![work(WorkKind::Subagent, "lost")]),
        };
        let turns = [ProviderTurnState {
            run_attempt_id: "attempt:1".to_string(),
            provider_thread_id: None,
            status: "completed".to_string(),
            prompt_dropped: false,
        }];
        assert!(is_restart_note_source_for_turns(&source, &turns));
        let cancelled_turns = [ProviderTurnState {
            run_attempt_id: "attempt:1".to_string(),
            provider_thread_id: None,
            status: "cancelled".to_string(),
            prompt_dropped: false,
        }];
        assert!(!is_restart_note_source_for_turns(&source, &cancelled_turns));
        let failed = RestartNoteSource {
            status: "failed".to_string(),
            ..source.clone()
        };
        assert!(!is_restart_note_source_for_turns(&failed, &turns));
    }
}

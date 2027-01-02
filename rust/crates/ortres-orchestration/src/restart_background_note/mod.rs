#![allow(dead_code)]

//! Port of `apps/server/src/orchestration-v2/RestartBackgroundNote.ts` in full (parts 1–2).
//!
//! Shared types and the first half of the module: work/attempt aliases,
//! `MAX_LABEL_LENGTH`, `compactLabel`, `labelWithId`, `cancelledTurnItemWork`,
//! `awaitingProviderThreadId`, `restartWorkKind`, `cancelledRosterTaskWork`,
//! `MAX_NOTE_ENTRIES`, `BackgroundWorkLossCause`, `restartCancelledBackgroundWorkNote`,
//! `pendingStoppedDelegatedTasks`, `stoppedDelegatedTasksNote`, `ProviderTurnState`,
//! `isRestartNoteSource` (part 1, #2153). Part 2 (#2234): `delegatedTaskRuns`,
//! `delegatedTaskAwaitsWork`, `delegatedTaskResultRun`, `continuationFailedBeforePrompt`,
//! `continuationStartRetryDelayMs`, `isRestartContinuationSource`, `restartContinuationNote`,
//! `isRestartNoteContinuation`, `pendingRestartCancelledBackgroundWork`,
//! `mergeRestartCancelledBackgroundWork`, plus the `isAwaitedWork` / `runOutcome` /
//! `latestStartedRun` / `neverStarted` / `cancelledBeforeStart` helpers that part 2 uses
//! (TS lines 258–301). Depends on the `subagentProjection` ports (#1916, #2087).
//!
//! The `@ortres/contracts` orchestration types are not generated into
//! `ortres-types` yet, so the fields this part reads/returns are modelled
//! locally with the same JSON field names.

use std::collections::{HashMap, HashSet};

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
    #[serde(rename = "providerInstanceId", default)]
    pub provider_instance_id: Option<String>,
    #[serde(rename = "runId", default)]
    pub run_id: Option<String>,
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
    #[serde(default)]
    pub ordinal: i64,
    #[serde(rename = "completedAt", default)]
    pub completed_at: Option<String>,
    #[serde(rename = "startedAt", default)]
    pub started_at: Option<String>,
    #[serde(rename = "queueHeld", default)]
    pub queue_held: bool,
    #[serde(rename = "restartContinuationOfRunId", default)]
    pub restart_continuation_of_run_id: Option<String>,
    #[serde(rename = "delegatedTaskId", default)]
    pub delegated_task_id: Option<String>,
    #[serde(rename = "rootNodeId", default)]
    pub root_node_id: Option<String>,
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
    pub run_attempt_id: Option<String>,
    pub provider_thread_id: Option<String>,
    pub status: String,
    pub prompt_dropped: bool,
}

/// `isDeliveredProviderTurn` from `@ortres/contracts`.
pub fn is_delivered_provider_turn(turn: &ProviderTurnState) -> bool {
    !turn.prompt_dropped
}

/// `ThreadPullRequestWatch` (fields this part reads).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PullRequestWatch {
    #[serde(rename = "stoppedAt", default)]
    pub stopped_at: Option<String>,
}

/// `ThreadPullRequestSnapshot` (fields this part reads).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PullRequestSnapshot {
    #[serde(default)]
    pub state: Option<String>,
}

/// `ThreadPullRequestLink` (fields this part reads).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PullRequestLink {
    pub number: i64,
    pub url: String,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub snapshot: Option<PullRequestSnapshot>,
    #[serde(default)]
    pub watch: Option<Value>,
    #[serde(rename = "endedWatch", default)]
    pub ended_watch: Option<PullRequestWatch>,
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

/// The latest request start a completed non-compaction turn told on this provider thread.
fn last_completed_turn_request_ms(
    provider_thread_id: Option<&str>,
    runs: &[Run],
    provider_turns: &[ProviderTurnState],
    attempts: &[Attempt],
    compaction_message_ids: &HashSet<String>,
) -> u64 {
    let completed_attempt_ids: HashSet<Option<&str>> = provider_turns
        .iter()
        .filter(|turn| turn.status == "completed")
        .map(|turn| turn.run_attempt_id.as_deref())
        .collect();
    runs.iter()
        .filter(|run| {
            run.provider_thread_id.as_deref() == provider_thread_id
                && !compaction_message_ids.contains(&run.user_message_id)
                && attempts.iter().any(|attempt| {
                    attempt.run_id == run.id
                        && completed_attempt_ids.contains(&Some(attempt.id.as_str()))
                })
        })
        .map(|run| epoch_millis(&run.requested_at))
        .max()
        .unwrap_or(0)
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
    let told_request = last_completed_turn_request_ms(
        input.provider_thread_id,
        input.runs,
        input.provider_turns,
        input.attempts,
        input.compaction_message_ids,
    );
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
                && told_request <= epoch_millis(task.completed_at.as_deref().unwrap_or(""))
        })
        .cloned()
        .collect()
}

/// Input to `pendingStoppedPullRequestWatches`.
pub struct PendingStoppedPullRequestWatchesInput<'a> {
    pub provider_thread_id: Option<&'a str>,
    pub runs: &'a [Run],
    pub provider_turns: &'a [ProviderTurnState],
    pub attempts: &'a [Attempt],
    pub pull_requests: &'a [PullRequestLink],
    pub compaction_message_ids: &'a HashSet<String>,
}

/// Pull request watches a Stop on this provider thread ended, until a turn requested after Stop
/// completes. A fresh context starts a new provider thread, so it never inherits the note.
pub fn pending_stopped_pull_request_watches(
    input: &PendingStoppedPullRequestWatchesInput<'_>,
) -> Vec<PullRequestLink> {
    let candidates: Vec<PullRequestLink> = input
        .pull_requests
        .iter()
        .filter(|link| {
            link.watch.is_none()
                && link.source.as_deref() != Some("stack-dismissed")
                && link
                    .snapshot
                    .as_ref()
                    .and_then(|snapshot| snapshot.state.as_deref())
                    .is_none_or(|state| !matches!(state, "merged" | "closed"))
                && link
                    .ended_watch
                    .as_ref()
                    .and_then(|watch| watch.stopped_at.as_deref())
                    .is_some()
        })
        .cloned()
        .collect();
    if candidates.is_empty() {
        return Vec::new();
    }
    let earliest_request = input
        .runs
        .iter()
        .filter(|run| {
            run.provider_thread_id.as_deref() == input.provider_thread_id
                && run.status != "rolled_back"
        })
        .map(|run| epoch_millis(&run.requested_at))
        .min();
    let Some(earliest_request) = earliest_request else {
        return Vec::new();
    };
    let told_request = last_completed_turn_request_ms(
        input.provider_thread_id,
        input.runs,
        input.provider_turns,
        input.attempts,
        input.compaction_message_ids,
    );
    candidates
        .into_iter()
        .filter(|link| {
            let Some(stopped_at) = link
                .ended_watch
                .as_ref()
                .and_then(|watch| watch.stopped_at.as_deref())
            else {
                return false;
            };
            let Some(stopped_at) = parse_iso_millis(stopped_at) else {
                return false;
            };
            earliest_request <= stopped_at && told_request <= stopped_at
        })
        .collect()
}

pub fn stopped_pull_request_watches_note(links: &[PullRequestLink]) -> String {
    let omitted = links.len().saturating_sub(MAX_NOTE_ENTRIES);
    let mut lines = vec![
        "Note: Stop on this thread also stopped watching these pull requests. Ortres will not wake you on their changes unless you call watch_pull_request again:"
            .to_string(),
    ];
    for link in links.iter().take(MAX_NOTE_ENTRIES) {
        lines.push(format!("- #{} ({})", link.number, link.url));
    }
    if omitted > 0 {
        lines.push(format!("- and {omitted} more"));
    }
    lines.join("\n")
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
        provider_turns
            .iter()
            .any(|turn| turn.run_attempt_id.as_deref() == attempt_id && turn.status == "cancelled")
    })
}

/// `isAwaitedWork` (TS line 258): a shell/monitor wakes the note only when awaited.
pub fn is_awaited_work(work: &Work) -> bool {
    work.awaited || (work.kind != WorkKind::Shell && work.kind != WorkKind::Monitor)
}

/// `runOutcome` (TS line 262): completed/cancelled runs with awaited lost work present as interrupted.
pub fn run_outcome(run: &Run) -> String {
    if (run.status == "completed" || run.status == "cancelled")
        && run
            .restart_cancelled_background_work
            .as_deref()
            .is_some_and(|work| work.iter().any(is_awaited_work))
    {
        "interrupted".to_string()
    } else {
        run.status.clone()
    }
}

/// Partial run view for `neverStarted` / `cancelledBeforeStart` / `latestStartedRun`.
#[derive(Debug, Clone, PartialEq)]
pub struct RunStartState<'a> {
    pub status: &'a str,
    pub started_at: Option<&'a str>,
    pub restart_continuation_of_run_id: Option<&'a str>,
}

impl<'a> From<&'a Run> for RunStartState<'a> {
    fn from(run: &'a Run) -> Self {
        Self {
            status: &run.status,
            started_at: run.started_at.as_deref(),
            restart_continuation_of_run_id: run.restart_continuation_of_run_id.as_deref(),
        }
    }
}

/// `neverStarted` (TS line 290).
pub fn never_started(state: &RunStartState<'_>) -> bool {
    state.started_at.is_none() && state.restart_continuation_of_run_id.is_none()
}

/// `cancelledBeforeStart` (TS line 297).
pub fn cancelled_before_start(state: &RunStartState<'_>) -> bool {
    state.status == "cancelled" && never_started(state)
}

/// `runRanAfter` (`@ortres/shared` orchestrationV2ThreadError): unfinished runs (`completedAt` unset) sort latest; ties break on ordinal.
pub fn run_ran_after(a: &Run, b: &Run) -> bool {
    ran_after(
        a.completed_at.as_deref(),
        a.ordinal,
        b.completed_at.as_deref(),
        b.ordinal,
    )
}

fn ran_after(
    a_completed: Option<&str>,
    a_ordinal: i64,
    b_completed: Option<&str>,
    b_ordinal: i64,
) -> bool {
    let end = |completed: Option<&str>| -> Option<u64> { completed.map(epoch_millis) };
    match (end(a_completed), end(b_completed)) {
        (None, None) => a_ordinal > b_ordinal,
        (None, Some(_)) => true,
        (Some(_), None) => false,
        (Some(a_end), Some(b_end)) => {
            if a_end == b_end {
                a_ordinal > b_ordinal
            } else {
                a_end > b_end
            }
        }
    }
}

/// `latestStartedRun` (TS line 272): latest non-queued, non-rolled-back, started run on a provider thread.
pub fn latest_started_run<'a>(
    runs: &'a [Run],
    provider_thread_id: Option<&str>,
) -> Option<&'a Run> {
    runs.iter().fold(None::<&Run>, |latest, run| {
        if run.provider_thread_id.as_deref() == provider_thread_id
            && run.status != "queued"
            && run.status != "rolled_back"
            && !never_started(&RunStartState::from(run))
            && latest.is_none_or(|current| run_ran_after(run, current))
        {
            Some(run)
        } else {
            latest
        }
    })
}

// ---- Part 2 (TS lines 304-606, #2234) ----

/// `Pick<OrchestrationV2ConversationMessage, "runId" | "delegatedCompletion">` (fields part 2 reads).
#[derive(Debug, Clone, PartialEq)]
pub struct MessageDelegatedCompletion {
    pub parent_run_id: String,
}

/// `Pick<OrchestrationV2ConversationMessage, "runId" | "delegatedCompletion">`.
#[derive(Debug, Clone, PartialEq)]
pub struct ConversationMessageRef {
    pub run_id: Option<String>,
    pub delegated_completion: Option<MessageDelegatedCompletion>,
}

/// `delegatedTaskRuns` (TS line 304).
pub fn delegated_task_runs<'a>(
    runs: &'a [Run],
    messages: &[ConversationMessageRef],
    task_id: &str,
) -> Vec<&'a Run> {
    let mut owned: HashSet<&str> = runs
        .iter()
        .filter(|run| run.delegated_task_id.as_deref() == Some(task_id))
        .map(|run| run.id.as_str())
        .collect();
    let untagged: HashSet<&str> = runs
        .iter()
        .filter(|run| run.delegated_task_id.is_none())
        .map(|run| run.id.as_str())
        .collect();
    let mut grew = !owned.is_empty();
    while grew {
        grew = false;
        for message in messages {
            let Some(run_id) = message.run_id.as_deref() else {
                continue;
            };
            if !untagged.contains(run_id) || owned.contains(run_id) {
                continue;
            }
            let Some(completion) = &message.delegated_completion else {
                continue;
            };
            if !owned.contains(completion.parent_run_id.as_str()) {
                continue;
            }
            owned.insert(run_id);
            grew = true;
        }
    }
    runs.iter()
        .filter(|run| owned.contains(run.id.as_str()))
        .collect()
}

/// `subagentHoldsCompletion` (`@ortres/provider-core` subagentProjection port, #1916/#2087 contract).
pub fn subagent_holds_completion(task: &Subagent) -> bool {
    ortres_shared::orchestration_timing::is_orchestration_v2_work_active(&task.status)
        || (task.status != "idle"
            && task
                .completion_delivery
                .as_ref()
                .is_some_and(|d| d.state == "pending" || d.state == "claimed"))
}

/// `backgroundWorkHoldsCompletion` (`@ortres/shared` orchestrationV2PendingBackgroundWork).
pub fn background_work_holds_completion(tasks: &[PendingBackgroundTask]) -> bool {
    tasks
        .iter()
        .any(|task| task.awaited || matches!(task.kind.as_str(), "subagent" | "background_task"))
}

/// `OrchestrationV2ProviderThread` (fields part 2 reads).
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderThreadRef {
    pub pending_background_tasks: Option<Vec<PendingBackgroundTask>>,
}

/// `delegatedTaskAwaitsWork` (TS line 341).
pub fn delegated_task_awaits_work(
    runs: &[Run],
    subagents: &[Subagent],
    provider_threads: &[ProviderThreadRef],
) -> bool {
    let run_ids: HashSet<&str> = runs.iter().map(|run| run.id.as_str()).collect();
    subagents.iter().any(|task| {
        task.run_id
            .as_ref()
            .is_some_and(|id| run_ids.contains(id.as_str()))
            && subagent_holds_completion(task)
    }) || provider_threads.iter().any(|thread| {
        let filtered: Vec<PendingBackgroundTask> = thread
            .pending_background_tasks
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .filter(|task| {
                task.run_id
                    .as_ref()
                    .is_some_and(|id| run_ids.contains(id.as_str()))
            })
            .cloned()
            .collect();
        background_work_holds_completion(&filtered)
    })
}

/// `delegatedTaskResultRun` (TS line 366).
pub fn delegated_task_result_run(runs: &[Run]) -> Option<&Run> {
    let mut task_runs: Vec<&Run> = runs.iter().collect();
    task_runs.sort_by_key(|run| std::cmp::Reverse(run.ordinal));
    let awaited: Vec<&Run> = task_runs
        .iter()
        .copied()
        .filter(|run| {
            !cancelled_before_start(&RunStartState::from(*run))
                && !(run.status == "queued" && run.queue_held)
        })
        .collect();
    awaited
        .iter()
        .copied()
        .find(|run| {
            matches!(
                run.status.as_str(),
                "preparing" | "starting" | "running" | "waiting"
            )
        })
        .or_else(|| awaited.iter().copied().find(|run| run.status == "queued"))
        .or_else(|| awaited.first().copied())
        .or_else(|| task_runs.first().copied())
}

/// `continuationFailedBeforePrompt` (TS line 381).
pub fn continuation_failed_before_prompt(run: &Run, provider_turns: &[ProviderTurnState]) -> bool {
    run.status == "failed"
        && run.restart_continuation_of_run_id.is_some()
        && !provider_turns.iter().any(|turn| {
            turn.run_attempt_id == run.active_attempt_id && is_delivered_provider_turn(turn)
        })
}

/// Error turn item fields read by `latestRootProviderFailure`.
#[derive(Debug, Clone, PartialEq)]
pub struct ErrorTurnItemRef {
    pub id: String,
    pub run_id: Option<String>,
    pub node_id: Option<String>,
    pub status: String,
    pub ordinal: i64,
    pub updated_at: String,
    pub failure_class: Option<String>,
}

/// `latestRootProviderFailure` (`@ortres/shared` orchestrationV2ThreadError): latest failed error item on the run's root node.
pub fn latest_root_provider_failure<'a>(
    run: &Run,
    turn_items: &'a [ErrorTurnItemRef],
) -> Option<&'a ErrorTurnItemRef> {
    if run.status != "failed" {
        return None;
    }
    let mut latest: Option<&ErrorTurnItemRef> = None;
    for item in turn_items {
        if item.status != "failed"
            || item.run_id.as_deref() != Some(run.id.as_str())
            || item.node_id != run.root_node_id
        {
            continue;
        }
        let replace = match latest {
            None => true,
            Some(current) => {
                let item_ms = epoch_millis(&item.updated_at);
                let current_ms = epoch_millis(&current.updated_at);
                item_ms > current_ms
                    || (item_ms == current_ms
                        && (item.ordinal > current.ordinal
                            || (item.ordinal == current.ordinal && item.id > current.id)))
            }
        };
        if replace {
            latest = Some(item);
        }
    }
    latest
}

pub const CONTINUATION_START_RETRY_DELAYS_MS: [u64; 2] = [60_000, 180_000];

/// `continuationStartRetryDelayMs` (TS line 397).
pub fn continuation_start_retry_delay_ms(
    run: &Run,
    runs: &[Run],
    provider_turns: &[ProviderTurnState],
    turn_items: &[ErrorTurnItemRef],
) -> Option<u64> {
    if !continuation_failed_before_prompt(run, provider_turns) {
        return None;
    }
    // These fail the same way however often they start.
    let failure_class = latest_root_provider_failure(run, turn_items)
        .and_then(|item| item.failure_class.as_deref());
    if matches!(
        failure_class,
        Some("usage_limit" | "permission_error" | "validation_error")
    ) {
        return None;
    }
    let mut failed_starts: usize = 0;
    let mut current: Option<&Run> = Some(run);
    while let Some(run_ref) = current {
        if !continuation_failed_before_prompt(run_ref, provider_turns) {
            break;
        }
        failed_starts += 1;
        let parent_id = run_ref.restart_continuation_of_run_id.as_deref();
        current = parent_id.and_then(|id| runs.iter().find(|candidate| candidate.id == id));
    }
    CONTINUATION_START_RETRY_DELAYS_MS
        .get(failed_starts - 1)
        .copied()
}

pub const DELEGATED_DELIVERY_START_RETRY_DELAYS_MS: [u64; 2] = [5_000, 30_000];

/// `DelegatedDeliveryStartRetryPlan`.
#[derive(Debug, Clone, PartialEq)]
pub struct DelegatedDeliveryStartRetryPlan {
    pub retry_task_ids: HashSet<String>,
    pub delay_ms: u64,
}

/// `delegatedDeliveryFailedBeforePrompt`: failed before the provider accepted the prompt, or
/// interrupted after it explicitly reported the prompt dropped.
pub fn delegated_delivery_failed_before_prompt(
    run: &Run,
    provider_turns: &[ProviderTurnState],
) -> bool {
    if run.status == "failed" {
        return !provider_turns.iter().any(|turn| {
            turn.run_attempt_id == run.active_attempt_id && is_delivered_provider_turn(turn)
        });
    }
    run.status == "interrupted"
        && provider_turns
            .iter()
            .any(|turn| turn.run_attempt_id == run.active_attempt_id && turn.prompt_dropped)
}

/// A message's delegated completion cohort fields, as `delegatedDeliveryStartRetry` reads them.
#[derive(Debug, Clone, PartialEq)]
pub struct DelegatedCompletionMessageRef {
    pub id: String,
    pub parent_run_id: String,
    pub task_ids: Vec<String>,
}

/// Backoff and remaining retryable tasks for a delegated completion wake that failed before its
/// prompt landed.
pub fn delegated_delivery_start_retry(
    delivery_run: &Run,
    parent_run_id: &str,
    delivery_task_ids: &[String],
    messages: &[DelegatedCompletionMessageRef],
    runs: &[Run],
    provider_turns: &[ProviderTurnState],
    turn_items: &[ErrorTurnItemRef],
) -> Option<DelegatedDeliveryStartRetryPlan> {
    if !delegated_delivery_failed_before_prompt(delivery_run, provider_turns) {
        return None;
    }
    // These fail the same way however often they start.
    let failure_class = latest_root_provider_failure(delivery_run, turn_items)
        .and_then(|item| item.failure_class.as_deref());
    if matches!(
        failure_class,
        Some("usage_limit" | "permission_error" | "validation_error")
    ) {
        return None;
    }
    let message_task_ids: HashMap<&str, HashSet<&str>> = messages
        .iter()
        .filter(|message| message.parent_run_id == parent_run_id)
        .map(|message| {
            (
                message.id.as_str(),
                message.task_ids.iter().map(String::as_str).collect(),
            )
        })
        .collect();
    let mut failed_starts_by_task: HashMap<&str, usize> = HashMap::new();
    for candidate in runs {
        if candidate.ordinal > delivery_run.ordinal
            || !delegated_delivery_failed_before_prompt(candidate, provider_turns)
        {
            continue;
        }
        let Some(task_ids) = message_task_ids.get(candidate.user_message_id.as_str()) else {
            continue;
        };
        for task_id in task_ids {
            *failed_starts_by_task.entry(task_id).or_default() += 1;
        }
    }
    let mut retry_task_ids = HashSet::new();
    let mut delay_ms = 0;
    for task_id in delivery_task_ids {
        let failed_starts = failed_starts_by_task
            .get(task_id.as_str())
            .copied()
            .unwrap_or(0);
        let Some(&task_delay) = failed_starts
            .checked_sub(1)
            .and_then(|index| DELEGATED_DELIVERY_START_RETRY_DELAYS_MS.get(index))
        else {
            continue;
        };
        retry_task_ids.insert(task_id.clone());
        if task_delay > delay_ms {
            delay_ms = task_delay;
        }
    }
    (!retry_task_ids.is_empty()).then_some(DelegatedDeliveryStartRetryPlan {
        retry_task_ids,
        delay_ms,
    })
}

/// `isRestartContinuationSource` (TS line 428).
pub fn is_restart_continuation_source(
    source: &RestartNoteSource,
    provider_turns: &[ProviderTurnState],
) -> bool {
    if is_restart_note_source_for_turns(source, provider_turns) {
        source
            .restart_cancelled_background_work
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .any(is_awaited_work)
    } else {
        source.status == "cancelled"
    }
}

/// Built once per call so long threads are read a bounded number of times, not once per run.
struct ContinuationLookup<'a> {
    runs_by_id: std::collections::HashMap<&'a str, &'a Run>,
    completed_attempts: HashSet<Option<&'a str>>,
    cancelled_attempts: HashSet<Option<&'a str>>,
    completed_runs: HashSet<&'a str>,
}

fn continuation_lookup<'a>(
    runs: &'a [Run],
    provider_turns: &'a [ProviderTurnState],
    attempts: &'a [Attempt],
) -> ContinuationLookup<'a> {
    let mut runs_by_id = std::collections::HashMap::new();
    for run in runs {
        runs_by_id.entry(run.id.as_str()).or_insert(run);
    }
    let mut completed_attempts = HashSet::new();
    let mut cancelled_attempts = HashSet::new();
    for turn in provider_turns {
        if turn.status == "completed" {
            completed_attempts.insert(turn.run_attempt_id.as_deref());
        } else if turn.status == "cancelled" {
            cancelled_attempts.insert(turn.run_attempt_id.as_deref());
        }
    }
    let completed_runs: HashSet<&str> = attempts
        .iter()
        .filter(|attempt| completed_attempts.contains(&Some(attempt.id.as_str())))
        .map(|attempt| attempt.run_id.as_str())
        .collect();
    ContinuationLookup {
        runs_by_id,
        completed_attempts,
        cancelled_attempts,
        completed_runs,
    }
}

/// Running does not prove prompt acceptance; carry continuation notes until a completed turn proves delivery.
fn continuation_note<'a>(source: &'a Run, lookup: &ContinuationLookup<'a>) -> (Vec<Work>, bool) {
    let mut current = source;
    let mut work: Vec<Work> = current
        .restart_cancelled_background_work
        .clone()
        .unwrap_or_default();
    let mut visited: HashSet<&str> = HashSet::from([current.id.as_str()]);
    while current.restart_continuation_of_run_id.is_some()
        && !lookup.completed_runs.contains(current.id.as_str())
        && !(current.active_attempt_id.is_some()
            && lookup
                .completed_attempts
                .contains(&current.active_attempt_id.as_deref()))
    {
        let parent_id = current
            .restart_continuation_of_run_id
            .as_deref()
            .unwrap_or("");
        let Some(previous) = lookup.runs_by_id.get(parent_id).copied() else {
            break;
        };
        if visited.contains(previous.id.as_str()) {
            break;
        }
        visited.insert(previous.id.as_str());
        current = previous;
        work = merge_restart_cancelled_background_work(
            &(current
                .restart_cancelled_background_work
                .clone()
                .unwrap_or_default()),
            &work,
        );
    }
    let settled = is_note_source(
        &RestartNoteSource::from_run(current),
        &|attempt_id: Option<&str>| lookup.cancelled_attempts.contains(&attempt_id),
    );
    (work, settled)
}

/// `restartContinuationNote` (TS line 460).
pub fn restart_continuation_note(
    source: &Run,
    runs: &[Run],
    provider_turns: &[ProviderTurnState],
    attempts: &[Attempt],
) -> (Vec<Work>, bool) {
    continuation_note(source, &continuation_lookup(runs, provider_turns, attempts))
}

fn is_note_continuation(run: &Run, lookup: &ContinuationLookup<'_>) -> bool {
    let Some(parent_id) = run.restart_continuation_of_run_id.as_deref() else {
        return false;
    };
    lookup
        .runs_by_id
        .get(parent_id)
        .is_some_and(|source| !continuation_note(source, lookup).0.is_empty())
}

/// `isRestartNoteContinuation` (TS line 493).
pub fn is_restart_note_continuation(
    run: &Run,
    runs: &[Run],
    provider_turns: &[ProviderTurnState],
    attempts: &[Attempt],
) -> bool {
    run.restart_continuation_of_run_id.is_some()
        && is_note_continuation(run, &continuation_lookup(runs, provider_turns, attempts))
}

/// Input to `pendingRestartCancelledBackgroundWork`.
pub struct PendingRestartInput<'a> {
    pub runs: &'a [Run],
    pub provider_turns: &'a [ProviderTurnState],
    pub compaction_message_ids: &'a HashSet<String>,
    pub run: &'a Run,
    pub attempts: &'a [Attempt],
}

/// `pendingRestartCancelledBackgroundWork` (TS line 517): derive delivery from later completed turns on the same provider thread, excluding compactions, resumes, and rolled-back runs.
pub fn pending_restart_cancelled_background_work(input: &PendingRestartInput<'_>) -> Vec<Work> {
    let run = input.run;
    if run.provider_thread_id.is_none() || run.restart_continuation_of_run_id.is_some() {
        return Vec::new();
    }
    let provider_thread_id = run.provider_thread_id.as_deref().unwrap_or("");
    let same_thread: Vec<&Run> = input
        .runs
        .iter()
        .filter(|candidate| candidate.provider_thread_id.as_deref() == Some(provider_thread_id))
        .collect();
    let sources: Vec<&Run> = same_thread
        .iter()
        .copied()
        .filter(|source| {
            source
                .restart_cancelled_background_work
                .as_ref()
                .is_some_and(|work| !work.is_empty())
                && run_ran_after(run, source)
        })
        .collect();
    // Threads whose server never restarted carry no notes; skip every other lookup for them.
    if sources.is_empty() {
        return Vec::new();
    }
    let is_compaction = |candidate: &Run| {
        input
            .compaction_message_ids
            .contains(&candidate.user_message_id)
    };
    if is_compaction(run) {
        return Vec::new();
    }
    let delivered_attempt_ids: HashSet<Option<&str>> = input
        .provider_turns
        .iter()
        .filter(|turn| {
            turn.provider_thread_id.as_deref() == Some(provider_thread_id)
                && turn.status == "completed"
        })
        .map(|turn| turn.run_attempt_id.as_deref())
        .collect();
    // Earlier attempts may already have delivered the note; a steer's replacement attempt must not repeat it.
    let already_delivered = input.attempts.iter().any(|attempt| {
        attempt.run_id == run.id
            && Some(attempt.id.as_str()) != run.active_attempt_id.as_deref()
            && delivered_attempt_ids.contains(&Some(attempt.id.as_str()))
    });
    if already_delivered {
        return Vec::new();
    }
    let delivered_run_ids: HashSet<&str> = input
        .attempts
        .iter()
        .filter(|attempt| delivered_attempt_ids.contains(&Some(attempt.id.as_str())))
        .map(|attempt| attempt.run_id.as_str())
        .collect();
    let mut lookup: Option<ContinuationLookup<'_>> = None;
    // runRanAfter is a total order, so a source precedes some prompted run iff it precedes the latest one.
    let mut latest_prompted: Option<&Run> = None;
    for candidate in &same_thread {
        if candidate.id == run.id
            || candidate.active_attempt_id.is_none()
            || candidate.status == "rolled_back"
        {
            continue;
        }
        if !(delivered_attempt_ids.contains(&candidate.active_attempt_id.as_deref())
            || delivered_run_ids.contains(candidate.id.as_str()))
        {
            continue;
        }
        if is_compaction(candidate) {
            continue;
        }
        if candidate.restart_continuation_of_run_id.is_some() {
            let active_lookup = lookup.get_or_insert_with(|| {
                continuation_lookup(input.runs, input.provider_turns, input.attempts)
            });
            if !is_note_continuation(candidate, active_lookup) {
                continue;
            }
        }
        if latest_prompted.is_none_or(|latest| run_ran_after(candidate, latest)) {
            latest_prompted = Some(candidate);
        }
    }
    sources
        .iter()
        .filter(|source| latest_prompted.is_none_or(|latest| !run_ran_after(latest, source)))
        .fold(Vec::new(), |work, source| {
            merge_restart_cancelled_background_work(
                &work,
                source
                    .restart_cancelled_background_work
                    .as_deref()
                    .unwrap_or(&[]),
            )
        })
}

/// `mergeRestartCancelledBackgroundWork` (TS line 592).
pub fn merge_restart_cancelled_background_work(current: &[Work], added: &[Work]) -> Vec<Work> {
    fn identity(entry: &Work) -> String {
        entry
            .id
            .clone()
            .unwrap_or_else(|| format!("{}\u{0}{}", entry.kind.as_str(), entry.label))
    }
    let mut seen: HashSet<String> = current.iter().map(identity).collect();
    let mut merged: Vec<Work> = current.to_vec();
    for entry in added {
        let key = identity(entry);
        if seen.contains(&key) {
            continue;
        }
        seen.insert(key);
        merged.push(entry.clone());
    }
    merged
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::collections::{HashMap, HashSet};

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
            provider_instance_id: None,
            run_id: None,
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
            ordinal: 0,
            completed_at: None,
            started_at: None,
            queue_held: false,
            restart_continuation_of_run_id: None,
            delegated_task_id: None,
            root_node_id: None,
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
                    run_attempt_id: run.active_attempt_id.clone(),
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
            ordinal: 0,
            completed_at: None,
            started_at: None,
            queue_held: false,
            restart_continuation_of_run_id: None,
            delegated_task_id: None,
            root_node_id: None,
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
            ordinal: 0,
            completed_at: None,
            started_at: None,
            queue_held: false,
            restart_continuation_of_run_id: None,
            delegated_task_id: None,
            root_node_id: None,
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
            ordinal: 0,
            completed_at: None,
            started_at: None,
            queue_held: false,
            restart_continuation_of_run_id: None,
            delegated_task_id: None,
            root_node_id: None,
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
            run_attempt_id: Some("attempt:1".to_string()),
            provider_thread_id: None,
            status: "completed".to_string(),
            prompt_dropped: false,
        }];
        assert!(is_restart_note_source_for_turns(&source, &turns));
        let cancelled_turns = [ProviderTurnState {
            run_attempt_id: Some("attempt:1".to_string()),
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

    fn part2_run(ordinal: i64, thread: &str) -> Run {
        Run {
            id: format!("run:{ordinal}"),
            provider_thread_id: Some(thread.to_string()),
            user_message_id: format!("message:{ordinal}"),
            active_attempt_id: Some(format!("attempt:{ordinal}")),
            status: "completed".to_string(),
            requested_at: String::new(),
            delegated_completion: None,
            restart_cancelled_background_work: None,
            ordinal,
            completed_at: None,
            started_at: None,
            queue_held: false,
            restart_continuation_of_run_id: None,
            delegated_task_id: None,
            root_node_id: None,
        }
    }

    fn lost_work() -> Vec<Work> {
        vec![Work {
            kind: WorkKind::Subagent,
            label: "Background subagent test".to_string(),
            id: None,
            awaited: false,
        }]
    }

    fn turn_for(run: &Run) -> ProviderTurnState {
        ProviderTurnState {
            run_attempt_id: run.active_attempt_id.clone(),
            provider_thread_id: run.provider_thread_id.clone(),
            status: "completed".to_string(),
            prompt_dropped: false,
        }
    }

    fn pending_for(
        target: &Run,
        runs: &[Run],
        turns: &[ProviderTurnState],
        attempts: &[Attempt],
    ) -> Vec<Work> {
        pending_restart_cancelled_background_work(&PendingRestartInput {
            runs,
            provider_turns: turns,
            compaction_message_ids: &HashSet::new(),
            run: target,
            attempts,
        })
    }

    // TS: "keeps the note for the provider thread that lost the work across a provider switch"
    #[test]
    fn keeps_note_for_provider_thread_across_switch() {
        let claude = "provider-thread:claude";
        let codex = "provider-thread:codex";
        let mut root = part2_run(1, claude);
        root.restart_cancelled_background_work = Some(lost_work());
        let on_codex = part2_run(2, codex);
        let back = part2_run(3, claude);
        let later = part2_run(4, claude);
        let attempts_of = |run: &Run| {
            vec![Attempt {
                id: run.active_attempt_id.clone().unwrap_or_default(),
                run_id: run.id.clone(),
            }]
        };
        let turns_for = |runs: &[Run], target: &Run| -> Vec<ProviderTurnState> {
            runs.iter()
                .filter(|run| run.id != target.id)
                .map(turn_for)
                .collect()
        };
        assert_eq!(
            pending_for(
                &on_codex,
                &[root.clone(), on_codex.clone()],
                &turns_for(&[root.clone(), on_codex.clone()], &on_codex),
                &attempts_of(&on_codex)
            ),
            Vec::new()
        );
        assert_eq!(
            pending_for(
                &back,
                &[root.clone(), on_codex.clone(), back.clone()],
                &turns_for(&[root.clone(), on_codex.clone(), back.clone()], &back),
                &attempts_of(&back)
            ),
            lost_work()
        );
        assert_eq!(
            pending_for(
                &later,
                &[root.clone(), on_codex, back.clone(), later.clone()],
                &turns_for(&[root, back.clone(), later.clone()], &later),
                &attempts_of(&later)
            ),
            Vec::new()
        );
    }

    // TS: "delivers a resumed queued run's note even after a higher-ordinal run"
    #[test]
    fn delivers_resumed_queued_run_note_after_higher_ordinal() {
        let claude = "provider-thread:claude";
        let mut ran_first = part2_run(3, claude);
        ran_first.completed_at = Some("2026-10-03T10:00:00.000Z".to_string());
        let mut resumed = part2_run(2, claude);
        resumed.completed_at = Some("2026-10-03T10:05:00.000Z".to_string());
        resumed.restart_cancelled_background_work = Some(lost_work());
        let next = part2_run(4, claude);
        let runs = vec![resumed.clone(), ran_first.clone(), next.clone()];
        let turns = vec![turn_for(&resumed), turn_for(&ran_first)];
        let attempts = vec![Attempt {
            id: next.active_attempt_id.clone().unwrap_or_default(),
            run_id: next.id.clone(),
        }];
        assert_eq!(pending_for(&next, &runs, &turns, &attempts), lost_work());
    }

    // TS: "keeps separate cancelled tasks that share a kind and label"
    #[test]
    fn merge_keeps_separate_tasks_sharing_kind_and_label() {
        let first = Work {
            kind: WorkKind::Shell,
            label: "sleep 20".to_string(),
            id: Some("item-1".to_string()),
            awaited: false,
        };
        let second = Work {
            kind: WorkKind::Shell,
            label: "sleep 20".to_string(),
            id: Some("item-2".to_string()),
            awaited: false,
        };
        assert_eq!(
            merge_restart_cancelled_background_work(
                std::slice::from_ref(&first),
                &[second.clone(), first.clone()]
            ),
            vec![first.clone(), second]
        );
        let legacy = Work {
            kind: WorkKind::Shell,
            label: "sleep 20".to_string(),
            id: None,
            awaited: false,
        };
        assert_eq!(
            merge_restart_cancelled_background_work(
                std::slice::from_ref(&legacy),
                std::slice::from_ref(&legacy)
            ),
            vec![legacy]
        );
    }

    // TS: "does not repeat the note when a steer restarts the run on a new attempt"
    #[test]
    fn does_not_repeat_note_when_steer_restarts_run() {
        let claude = "provider-thread:claude";
        let mut root = part2_run(1, claude);
        root.restart_cancelled_background_work = Some(lost_work());
        let mut steered = part2_run(2, claude);
        steered.active_attempt_id = Some("attempt:2b".to_string());
        let first_attempt = "attempt:2a".to_string();
        let attempts = vec![
            Attempt {
                id: first_attempt.clone(),
                run_id: steered.id.clone(),
            },
            Attempt {
                id: "attempt:2b".to_string(),
                run_id: steered.id.clone(),
            },
        ];
        let mut delivered_turns = vec![turn_for(&root)];
        delivered_turns.push(ProviderTurnState {
            run_attempt_id: Some(first_attempt.clone()),
            provider_thread_id: Some(claude.to_string()),
            status: "completed".to_string(),
            prompt_dropped: false,
        });
        assert_eq!(
            pending_for(
                &steered,
                &[root.clone(), steered.clone()],
                &delivered_turns,
                &attempts
            ),
            Vec::new()
        );
        assert_eq!(
            pending_for(
                &steered,
                &[root, steered.clone()],
                &[turn_for(&part2_run(1, claude))],
                &attempts
            ),
            lost_work()
        );
    }

    // TS: "counts a prompted mid-turn or chained continuation as delivering the note"
    #[test]
    fn counts_prompted_or_chained_continuation_as_delivering() {
        let claude = "provider-thread:claude";
        let mut cut = part2_run(1, claude);
        cut.status = "cancelled".to_string();
        cut.restart_cancelled_background_work = Some(lost_work());
        let mut cut_turn = turn_for(&cut);
        cut_turn.status = "cancelled".to_string();
        let mut continuation = part2_run(2, claude);
        continuation.restart_continuation_of_run_id = Some(cut.id.clone());
        assert!(is_restart_note_continuation(
            &continuation,
            &[cut.clone(), continuation.clone()],
            &[cut_turn.clone()],
            &[]
        ));
        let mut empty_cut = cut.clone();
        empty_cut.restart_cancelled_background_work = Some(Vec::new());
        assert!(!is_restart_note_continuation(
            &continuation,
            &[empty_cut, continuation.clone()],
            &[cut_turn.clone()],
            &[]
        ));

        let later = part2_run(3, claude);
        let delivered_turns = vec![cut_turn.clone(), turn_for(&continuation)];
        let attempts = vec![Attempt {
            id: later.active_attempt_id.clone().unwrap_or_default(),
            run_id: later.id.clone(),
        }];
        assert_eq!(
            pending_for(
                &later,
                &[cut.clone(), continuation.clone(), later.clone()],
                &delivered_turns,
                &attempts
            ),
            Vec::new()
        );
        assert_eq!(
            pending_for(
                &later,
                &[cut.clone(), continuation.clone(), later.clone()],
                &[cut_turn.clone()],
                &attempts
            ),
            lost_work()
        );

        let mut unstarted = continuation.clone();
        unstarted.status = "cancelled".to_string();
        let mut chained = part2_run(3, claude);
        chained.restart_continuation_of_run_id = Some(unstarted.id.clone());
        let (note_work, settled) = restart_continuation_note(
            &unstarted,
            &[cut.clone(), unstarted.clone()],
            &[cut_turn.clone()],
            &[],
        );
        assert_eq!(note_work, lost_work());
        assert!(!settled);
        assert!(is_restart_note_continuation(
            &chained,
            &[cut.clone(), unstarted.clone(), chained.clone()],
            &[cut_turn.clone()],
            &[]
        ));
        for status in ["running", "cancelled"] {
            let mut unstarted_turn = turn_for(&unstarted);
            unstarted_turn.status = status.to_string();
            let turns = vec![cut_turn.clone(), unstarted_turn];
            let (work, settled) = restart_continuation_note(
                &unstarted,
                &[cut.clone(), unstarted.clone()],
                &turns,
                &[],
            );
            assert_eq!(work, lost_work());
            assert!(!settled);
            assert_eq!(
                pending_for(
                    &later,
                    &[cut.clone(), unstarted.clone(), later.clone()],
                    &turns,
                    &attempts
                ),
                lost_work()
            );
        }

        let mut steered = unstarted.clone();
        steered.active_attempt_id = Some("attempt:replacement".to_string());
        let steer_attempts = vec![Attempt {
            id: unstarted.active_attempt_id.clone().unwrap_or_default(),
            run_id: steered.id.clone(),
        }];
        let mut replacement_turn = turn_for(&steered);
        replacement_turn.status = "cancelled".to_string();
        let steer_turns = vec![cut_turn.clone(), turn_for(&unstarted), replacement_turn];
        assert_eq!(
            restart_continuation_note(
                &steered,
                &[cut.clone(), steered.clone()],
                &steer_turns,
                &steer_attempts
            )
            .0,
            Vec::new()
        );
        assert!(!is_restart_note_continuation(
            &chained,
            &[cut.clone(), steered.clone(), chained.clone()],
            &steer_turns,
            &steer_attempts
        ));
        assert_eq!(
            pending_for(
                &later,
                &[cut, steered, later.clone()],
                &steer_turns,
                &steer_attempts
            ),
            Vec::new()
        );
    }

    #[test]
    fn delegated_task_and_continuation_helpers() {
        let mut parent = part2_run(1, "provider-thread:claude");
        parent.delegated_task_id = Some("task-1".to_string());
        let mut wake = part2_run(2, "provider-thread:claude");
        wake.id = "run:wake".to_string();
        let runs = vec![parent.clone(), wake.clone()];
        let messages = vec![ConversationMessageRef {
            run_id: Some("run:wake".to_string()),
            delegated_completion: Some(MessageDelegatedCompletion {
                parent_run_id: "run:1".to_string(),
            }),
        }];
        let found = delegated_task_runs(&runs, &messages, "task-1");
        assert_eq!(found.len(), 2);
        assert!(delegated_task_result_run(&runs).is_some());

        let mut result = part2_run(1, "provider-thread:claude");
        result.status = "failed".to_string();
        result.restart_continuation_of_run_id = Some("run:0".to_string());
        result.root_node_id = Some("node-1".to_string());
        assert!(continuation_failed_before_prompt(&result, &[]));
        let items = vec![ErrorTurnItemRef {
            id: "err-1".to_string(),
            run_id: Some("run:1".to_string()),
            node_id: Some("node-1".to_string()),
            status: "failed".to_string(),
            ordinal: 1,
            updated_at: "2026-10-03T10:00:00.000Z".to_string(),
            failure_class: Some("provider_error".to_string()),
        }];
        assert_eq!(
            continuation_start_retry_delay_ms(&result, &runs, &[], &items),
            Some(60_000)
        );
    }

    #[test]
    fn computes_per_task_bounded_backoff_for_delegated_completion_wakes_that_fail_before_prompt() {
        let parent = part2_run(1, "provider-thread:claude");
        let task_a = "node:delegated-task:a".to_string();
        let task_b = "node:delegated-task:b".to_string();
        let task_c = "node:delegated-task:c".to_string();
        let delivery_run = |ordinal: i64, status: &str| {
            let mut run = part2_run(ordinal, "provider-thread:claude");
            run.status = status.to_string();
            run.root_node_id = None;
            run
        };
        let delivery_message =
            |ordinal: i64, generation: i64, task_ids: &[&str]| DelegatedCompletionMessageRef {
                id: format!("message:{ordinal}"),
                parent_run_id: parent.id.clone(),
                task_ids: task_ids.iter().map(|id| (*id).to_owned()).collect(),
            };
        let error_item = |run: &Run, failure_class: &str| ErrorTurnItemRef {
            id: format!("item:err:{}", run.id),
            run_id: Some(run.id.clone()),
            node_id: None,
            status: "failed".to_string(),
            ordinal: 1,
            updated_at: "1970-01-01T00:00:01.000Z".to_string(),
            failure_class: Some(failure_class.to_string()),
        };
        let task = |id: &str| id.to_owned();

        let attempt1 = delivery_run(2, "failed");
        let attempt2 = delivery_run(3, "failed");
        let attempt3 = delivery_run(4, "failed");
        let a = task(&task_a);
        let messages = [
            delivery_message(2, 1, &[&task_a]),
            delivery_message(3, 2, &[&task_a]),
            delivery_message(4, 3, &[&task_a]),
        ];

        assert!(delegated_delivery_failed_before_prompt(&attempt1, &[]));
        assert_eq!(
            delegated_delivery_start_retry(
                &attempt1,
                &parent.id,
                std::slice::from_ref(&a),
                &messages,
                &[parent.clone(), attempt1.clone()],
                &[],
                &[error_item(&attempt1, "provider_error")],
            ),
            Some(DelegatedDeliveryStartRetryPlan {
                retry_task_ids: HashSet::from([a.clone()]),
                delay_ms: 5_000,
            })
        );
        let dropped_turn = |run: &Run| ProviderTurnState {
            run_attempt_id: run.active_attempt_id.clone(),
            provider_thread_id: None,
            status: "failed".to_string(),
            prompt_dropped: true,
        };
        assert_eq!(
            delegated_delivery_start_retry(
                &attempt2,
                &parent.id,
                std::slice::from_ref(&a),
                &messages,
                &[parent.clone(), attempt1.clone(), attempt2.clone()],
                &[dropped_turn(&attempt2)],
                &[error_item(&attempt2, "provider_error")],
            ),
            Some(DelegatedDeliveryStartRetryPlan {
                retry_task_ids: HashSet::from([a.clone()]),
                delay_ms: 30_000,
            })
        );
        assert_eq!(
            delegated_delivery_start_retry(
                &attempt3,
                &parent.id,
                std::slice::from_ref(&a),
                &messages,
                &[
                    parent.clone(),
                    attempt1.clone(),
                    attempt2.clone(),
                    attempt3.clone()
                ],
                &[],
                &[error_item(&attempt3, "provider_error")],
            ),
            None
        );

        let interrupted_run = delivery_run(2, "interrupted");
        assert!(!delegated_delivery_failed_before_prompt(
            &interrupted_run,
            &[]
        ));
        assert!(!delegated_delivery_failed_before_prompt(
            &interrupted_run,
            &[ProviderTurnState {
                run_attempt_id: interrupted_run.active_attempt_id.clone(),
                provider_thread_id: None,
                status: "interrupted".to_string(),
                prompt_dropped: false,
            }]
        ));
        assert!(delegated_delivery_failed_before_prompt(
            &interrupted_run,
            &[dropped_turn(&interrupted_run)]
        ));
        let delivered_turn = |run: &Run| ProviderTurnState {
            run_attempt_id: run.active_attempt_id.clone(),
            provider_thread_id: None,
            status: "failed".to_string(),
            prompt_dropped: false,
        };
        assert!(!delegated_delivery_failed_before_prompt(
            &attempt1,
            &[delivered_turn(&attempt1)]
        ));
        assert_eq!(
            delegated_delivery_start_retry(
                &attempt1,
                &parent.id,
                std::slice::from_ref(&a),
                &messages,
                &[parent.clone(), attempt1.clone()],
                &[delivered_turn(&attempt1)],
                &[],
            ),
            None
        );
        for failure_class in ["usage_limit", "permission_error", "validation_error"] {
            assert_eq!(
                delegated_delivery_start_retry(
                    &attempt1,
                    &parent.id,
                    std::slice::from_ref(&a),
                    &messages,
                    &[parent.clone(), attempt1.clone()],
                    &[],
                    &[error_item(&attempt1, failure_class)],
                ),
                None
            );
        }

        let shared = delivery_run(4, "failed");
        let b = task(&task_b);
        assert_eq!(
            delegated_delivery_start_retry(
                &shared,
                &parent.id,
                &[a.clone(), b.clone()],
                &[
                    delivery_message(2, 1, &[&task_a]),
                    delivery_message(3, 2, &[&task_a]),
                    delivery_message(4, 3, &[&task_a, &task_b]),
                ],
                &[
                    parent.clone(),
                    attempt1.clone(),
                    attempt2.clone(),
                    shared.clone()
                ],
                &[],
                &[error_item(&shared, "provider_error")],
            ),
            Some(DelegatedDeliveryStartRetryPlan {
                retry_task_ids: HashSet::from([b]),
                delay_ms: 5_000,
            })
        );

        let mixed1 = delivery_run(5, "failed");
        let mixed2 = delivery_run(6, "failed");
        let c = task(&task_c);
        assert_eq!(
            delegated_delivery_start_retry(
                &mixed2,
                &parent.id,
                &[task(&task_b), c.clone()],
                &[
                    delivery_message(5, 4, &[&task_c]),
                    delivery_message(6, 5, &[&task_b, &task_c]),
                ],
                &[parent, mixed1, mixed2.clone()],
                &[],
                &[error_item(&mixed2, "provider_error")],
            ),
            Some(DelegatedDeliveryStartRetryPlan {
                retry_task_ids: HashSet::from([task(&task_b), c]),
                delay_ms: 30_000,
            })
        );
    }

    /// `null === null`: a turn without an attempt is one of a run without one.
    #[test]
    fn a_turn_without_an_attempt_belongs_to_a_run_without_one() {
        let turn = |status: &str| ProviderTurnState {
            run_attempt_id: None,
            provider_thread_id: None,
            status: status.to_string(),
            prompt_dropped: false,
        };
        let mut continuation = part2_run(2, "provider-thread:claude");
        continuation.status = "failed".to_string();
        continuation.active_attempt_id = None;
        continuation.restart_continuation_of_run_id = Some("run:1".to_string());
        assert!(continuation_failed_before_prompt(&continuation, &[]));
        let taken = [turn("failed")];
        assert!(!continuation_failed_before_prompt(&continuation, &taken));

        let mut source = part2_run(1, "provider-thread:claude");
        source.active_attempt_id = None;
        source.restart_cancelled_background_work = Some(lost_work());
        let settled = |turn: ProviderTurnState| {
            let runs = [source.clone()];
            restart_continuation_note(&source, &runs, &[turn], &[]).1
        };
        assert!(settled(turn("completed")));
        assert!(!settled(turn("cancelled")));
    }
    #[test]
    fn tells_the_next_turn_about_stopped_pull_request_watches_once() {
        let at = |minute: u32| format!("2026-10-03T10:0{minute}:00.000Z");
        let link = |number: i64, extra: Value| -> PullRequestLink {
            let mut value = json!({
                "number": number,
                "url": format!("https://github.com/acme/app/pull/{number}"),
                "source": "created",
                "snapshot": null,
                "endedWatch": { "stoppedAt": at(1) },
            });
            if let (Some(map), Some(extra)) = (value.as_object_mut(), extra.as_object()) {
                for (key, item) in extra {
                    map.insert(key.clone(), item.clone());
                }
            }
            serde_json::from_value(value).unwrap()
        };
        let stopped = link(147, json!({}));
        let pull_requests = vec![
            stopped.clone(),
            link(148, json!({"endedWatch": {}})),
            link(
                149,
                json!({"watch": {}, "endedWatch": { "stoppedAt": at(1) }}),
            ),
            link(
                150,
                json!({"snapshot": {"state": "merged"}, "endedWatch": { "stoppedAt": at(1) }}),
            ),
            link(
                151,
                json!({"source": "stack-dismissed", "endedWatch": { "stoppedAt": at(1) }}),
            ),
        ];
        let initial = Run {
            id: "run:1".to_string(),
            provider_thread_id: Some("provider-thread:claude".to_string()),
            user_message_id: "message:1".to_string(),
            active_attempt_id: Some("attempt:1".to_string()),
            status: "completed".to_string(),
            requested_at: at(0),
            delegated_completion: None,
            restart_cancelled_background_work: None,
            ordinal: 0,
            completed_at: None,
            started_at: None,
            queue_held: false,
            restart_continuation_of_run_id: None,
            delegated_task_id: None,
            root_node_id: None,
        };
        let pending = |runs: &[Run], thread: &str| -> Vec<PullRequestLink> {
            let turns: Vec<ProviderTurnState> = runs
                .iter()
                .map(|run| ProviderTurnState {
                    run_attempt_id: run.active_attempt_id.clone(),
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
            pending_stopped_pull_request_watches(&PendingStoppedPullRequestWatchesInput {
                provider_thread_id: Some(thread),
                runs,
                provider_turns: &turns,
                attempts: &attempts,
                pull_requests: &pull_requests,
                compaction_message_ids: &HashSet::new(),
            })
        };
        assert_eq!(
            pending(std::slice::from_ref(&initial), "provider-thread:claude"),
            vec![stopped.clone()]
        );
        assert_eq!(
            pending(std::slice::from_ref(&initial), "provider-thread:codex"),
            Vec::new()
        );
        let note = stopped_pull_request_watches_note(&[stopped.clone(), link(152, json!({}))]);
        assert_eq!(
            note.split('\n').nth(1),
            Some("- #147 (https://github.com/acme/app/pull/147)")
        );
        let later = Run {
            id: "run:2".to_string(),
            user_message_id: "message:2".to_string(),
            active_attempt_id: Some("attempt:2".to_string()),
            requested_at: at(2),
            ..initial.clone()
        };
        assert_eq!(
            pending(&[initial, later], "provider-thread:claude"),
            Vec::new()
        );
    }
}

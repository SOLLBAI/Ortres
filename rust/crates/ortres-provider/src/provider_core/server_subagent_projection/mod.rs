#![allow(dead_code)]

//! Port of `packages/provider-core/src/server/subagentProjection.ts` lines 1-308.
//!
//! Contract structs (`OrchestrationV2AppThread`, `OrchestrationV2Run`,
//! `OrchestrationV2ThreadProjection`, `OrchestrationV2TurnItem`, ...) are not generated in
//! `ortres-types` yet, so those inputs and outputs are represented with their JSON shapes.
//!
//! `subagentResultForRun` is not ported here: it calls `resultOfRun`, which is defined at line 309
//! (outside this part's lines); see NOT DONE in the report.

use std::collections::HashSet;

use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value, json};

use self::result_of_run::RunRecordSlices;

pub mod result_of_run;

/// `trimmed`: trimmed non-empty text, else `None`.
pub fn trimmed(value: Option<&str>) -> Option<&str> {
    let result = js_trim(value?);
    (!result.is_empty()).then_some(result)
}

/// Parameter object of `subagentThreadTitle`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentThreadTitleInput {
    pub parent_title: String,
    pub title: Option<String>,
    pub prompt: String,
    pub ordinal: i64,
}

/// `subagentThreadTitle`: the chosen title clipped to 72 UTF-16 units with an ellipsis,
/// without splitting a surrogate pair.
pub fn subagent_thread_title(input: &SubagentThreadTitleInput) -> String {
    let detail = trimmed(input.title.as_deref()).or_else(|| trimmed(Some(&input.prompt)));
    let Some(detail) = detail else {
        return format!("{} subagent {}", input.parent_title, input.ordinal);
    };
    let units: Vec<u16> = detail.encode_utf16().collect();
    if units.len() <= 72 {
        return detail.to_string();
    }
    let mut end = 69usize;
    let previous = units[end - 1];
    let next = units[end];
    if (0xd800..=0xdbff).contains(&previous) && (0xdc00..=0xdfff).contains(&next) {
        end -= 1;
    }
    format!("{}...", String::from_utf16_lossy(&units[..end]))
}

/// Parameter object of `makeSubagentChildThread`.
#[derive(Debug, Clone)]
pub struct MakeSubagentChildThreadInput {
    pub parent_thread: Value,
    pub child_thread_id: String,
    pub parent_node_id: String,
    pub active_provider_thread_id: Option<String>,
    pub provider_instance_id: String,
    pub model_selection: Value,
    pub title: String,
    pub now: Value,
    pub created_by: Value,
    pub creation_source: Value,
}

/// `makeSubagentChildThread`: clone the parent thread for a child run, dropping
/// `delegatedFrom` and resetting child-only fields.
pub fn make_subagent_child_thread(input: &MakeSubagentChildThreadInput) -> Value {
    let mut thread = input.parent_thread.as_object().cloned().unwrap_or_default();
    thread.remove("delegatedFrom");
    let parent_id = input
        .parent_thread
        .get("id")
        .cloned()
        .unwrap_or(Value::Null);
    let root_thread_id = input
        .parent_thread
        .get("lineage")
        .and_then(|lineage| lineage.get("rootThreadId"))
        .cloned()
        .unwrap_or(Value::Null);
    let set = |thread: &mut Map<String, Value>, key: &str, value: Value| {
        thread.insert(key.to_string(), value);
    };
    set(&mut thread, "createdBy", input.created_by.clone());
    set(&mut thread, "creationSource", input.creation_source.clone());
    set(
        &mut thread,
        "id",
        Value::String(input.child_thread_id.clone()),
    );
    set(&mut thread, "title", Value::String(input.title.clone()));
    set(&mut thread, "titleRegeneration", Value::Null);
    set(&mut thread, "titleRenamed", Value::Bool(false));
    set(&mut thread, "linkedPullRequest", Value::Null);
    set(&mut thread, "pullRequests", json!([]));
    thread.remove("historyOrigin");
    set(
        &mut thread,
        "providerInstanceId",
        Value::String(input.provider_instance_id.clone()),
    );
    set(&mut thread, "modelSelection", input.model_selection.clone());
    set(
        &mut thread,
        "activeProviderThreadId",
        input
            .active_provider_thread_id
            .clone()
            .map(Value::String)
            .unwrap_or(Value::Null),
    );
    set(
        &mut thread,
        "lineage",
        json!({
            "parentThreadId": parent_id,
            "relationshipToParent": "subagent",
            "rootThreadId": root_thread_id,
        }),
    );
    set(
        &mut thread,
        "forkedFrom",
        json!({ "type": "node", "nodeId": input.parent_node_id }),
    );
    set(&mut thread, "createdAt", input.now.clone());
    set(&mut thread, "updatedAt", input.now.clone());
    for key in [
        "archivedAt",
        "settledOverride",
        "settledAt",
        "snoozedUntil",
        "snoozedAt",
        "pinnedAt",
        "pinOrderKey",
        "autoSettleDisabledAt",
        "guestShare",
        "lastVisitedAt",
        "deletedAt",
    ] {
        set(&mut thread, key, Value::Null);
    }
    Value::Object(thread)
}

/// `role` of a projected conversation message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConversationRole {
    User,
    Assistant,
}

impl ConversationRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
        }
    }
}

/// Parameter object of `makeSubagentConversationArtifacts`.
#[derive(Debug, Clone)]
pub struct MakeSubagentConversationArtifactsInput {
    pub message_id: String,
    pub sender_thread_id: Option<String>,
    pub turn_item_id: String,
    pub thread_id: String,
    pub root_node_id: String,
    pub provider_thread_id: Option<String>,
    pub provider_turn_id: Option<String>,
    pub native_item_ref: Option<Value>,
    pub role: ConversationRole,
    pub text: String,
    pub workflow_script: Option<bool>,
    pub ordinal: i64,
    pub now: Value,
}

/// Result of `makeSubagentConversationArtifacts`.
#[derive(Debug, Clone, PartialEq)]
pub struct SubagentConversationArtifacts {
    pub message: Value,
    pub turn_item: Value,
}

/// `makeSubagentConversationArtifacts`: the conversation message and turn item for a subagent
/// user or assistant message.
pub fn make_subagent_conversation_artifacts(
    input: &MakeSubagentConversationArtifactsInput,
) -> SubagentConversationArtifacts {
    let mut message = Map::new();
    message.insert("createdBy".into(), json!("agent"));
    message.insert("creationSource".into(), json!("provider"));
    message.insert("id".into(), Value::String(input.message_id.clone()));
    message.insert("threadId".into(), Value::String(input.thread_id.clone()));
    message.insert("runId".into(), Value::Null);
    message.insert("nodeId".into(), Value::String(input.root_node_id.clone()));
    message.insert("role".into(), json!(input.role.as_str()));
    if input.role == ConversationRole::User
        && let Some(sender_thread_id) = &input.sender_thread_id
    {
        message.insert(
            "senderThreadId".into(),
            Value::String(sender_thread_id.clone()),
        );
    }
    if input.role == ConversationRole::User
        && let Some(workflow_script) = input.workflow_script
    {
        message.insert("workflowScript".into(), Value::Bool(workflow_script));
    }
    message.insert("text".into(), Value::String(input.text.clone()));
    message.insert("attachments".into(), json!([]));
    message.insert("streaming".into(), Value::Bool(false));
    message.insert("createdAt".into(), input.now.clone());
    message.insert("updatedAt".into(), input.now.clone());

    let mut base = Map::new();
    base.insert("id".into(), Value::String(input.turn_item_id.clone()));
    base.insert("threadId".into(), Value::String(input.thread_id.clone()));
    base.insert("runId".into(), Value::Null);
    base.insert("nodeId".into(), Value::String(input.root_node_id.clone()));
    base.insert(
        "providerThreadId".into(),
        input
            .provider_thread_id
            .clone()
            .map(Value::String)
            .unwrap_or(Value::Null),
    );
    base.insert(
        "providerTurnId".into(),
        input
            .provider_turn_id
            .clone()
            .map(Value::String)
            .unwrap_or(Value::Null),
    );
    base.insert(
        "nativeItemRef".into(),
        input.native_item_ref.clone().unwrap_or(Value::Null),
    );
    base.insert("parentItemId".into(), Value::Null);
    base.insert("ordinal".into(), json!(input.ordinal));
    base.insert("status".into(), json!("completed"));
    base.insert("title".into(), Value::Null);
    base.insert("startedAt".into(), input.now.clone());
    base.insert("completedAt".into(), input.now.clone());
    base.insert("updatedAt".into(), input.now.clone());
    base.insert("messageId".into(), Value::String(input.message_id.clone()));
    base.insert("text".into(), Value::String(input.text.clone()));

    let turn_item = match input.role {
        ConversationRole::User => {
            base.insert("createdBy".into(), json!("agent"));
            base.insert("creationSource".into(), json!("provider"));
            base.insert("type".into(), json!("user_message"));
            if let Some(sender_thread_id) = &input.sender_thread_id {
                base.insert(
                    "senderThreadId".into(),
                    Value::String(sender_thread_id.clone()),
                );
            }
            if let Some(workflow_script) = input.workflow_script {
                base.insert("workflowScript".into(), Value::Bool(workflow_script));
            }
            base.insert("inputIntent".into(), json!("turn_start"));
            base.insert("attachments".into(), json!([]));
            Value::Object(base)
        }
        ConversationRole::Assistant => {
            base.insert("type".into(), json!("assistant_message"));
            base.insert("streaming".into(), Value::Bool(false));
            Value::Object(base)
        }
    };

    SubagentConversationArtifacts {
        message: Value::Object(message),
        turn_item,
    }
}

/// `withExecutedModelNote`: prefix a note when the provider ran another model than requested.
pub fn with_executed_model_note(
    result: &str,
    requested_model: &str,
    executed_model: Option<&str>,
) -> String {
    match executed_model {
        None => result.to_string(),
        Some(executed_model) if executed_model == requested_model => result.to_string(),
        Some(executed_model) => format!(
            "Requested model {requested_model}; the provider reported running {executed_model}.\n\n{result}"
        ),
    }
}

/// `PROVIDER_STOP_REASON_SIGNAL`.
pub const PROVIDER_STOP_REASON_SIGNAL: &str = "provider-stop-reason";

/// `SUBAGENT_RESULT_TURN_ITEM_TYPES`.
pub const SUBAGENT_RESULT_TURN_ITEM_TYPES: &[&str] = &[
    "assistant_message",
    "error",
    "system_notice",
    "run_interrupt_result",
];

fn is_uri_component_unreserved(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
        )
}

fn encode_part(part: &str) -> String {
    let mut encoded = String::new();
    for &byte in part.as_bytes() {
        if is_uri_component_unreserved(byte) {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// `derive.runSignalTurnItem` from `IdAllocator.ts`:
/// `joinId("turn-item", "run", runId, "signal", signal)`.
fn run_signal_turn_item_id(run_id: &str, signal: &str) -> String {
    format!(
        "turn-item:run:{}:signal:{}",
        encode_part(run_id),
        encode_part(signal)
    )
}

/// `subagentStopNotice`: the system notice or interrupt result carrying the run's stop reason.
pub fn subagent_stop_notice<'a>(projection: &'a Value, run: &Value) -> Option<&'a Value> {
    stop_notice_among(RunRecordSlices::of(projection).turn_items, run)
}

pub fn stop_notice_among<'a>(turn_items: &'a [Value], run: &Value) -> Option<&'a Value> {
    let run_id = run.get("id")?.as_str()?;
    let ids = [
        run_signal_turn_item_id(run_id, PROVIDER_STOP_REASON_SIGNAL),
        run_signal_turn_item_id(run_id, "interrupt-result"),
    ];
    turn_items.iter().find(|item| {
        let id = item.get("id").and_then(Value::as_str);
        let item_type = item.get("type").and_then(Value::as_str);
        id.is_some_and(|id| ids.iter().any(|candidate| candidate == id))
            && matches!(item_type, Some("system_notice" | "run_interrupt_result"))
    })
}

fn with_stop_notice(turn_items: &[Value], run: &Value, text: &str) -> String {
    match stop_notice_among(turn_items, run).and_then(|notice| notice.get("message")) {
        Some(Value::String(message)) => format!("{text}\n\n{message}"),
        _ => text.to_string(),
    }
}

/// `MonitorNotice`: the fields read from a conversation message.
pub type MonitorNotice = Value;

/// `monitorUpdateRunIds`: runs that only acknowledge a monitor update, which are never a task's
/// work.
pub fn monitor_update_run_ids(messages: &[MonitorNotice]) -> HashSet<String> {
    messages
        .iter()
        .filter(|message| {
            let notification = message.get("notification");
            notification
                .and_then(|value| value.get("source"))
                .and_then(|source| source.get("kind"))
                .and_then(Value::as_str)
                == Some("monitor")
                && notification
                    .and_then(|value| value.get("outcome"))
                    .and_then(Value::as_str)
                    == Some("updated")
        })
        .filter_map(|message| message.get("runId").and_then(Value::as_str))
        .map(str::to_owned)
        .collect()
}

fn parse_iso_to_epoch_millis(value: &str) -> Option<i64> {
    let value = value.trim();
    let bytes = value.as_bytes();
    if bytes.len() < 19 {
        return None;
    }
    let year: i64 = value.get(0..4)?.parse().ok()?;
    let month: i64 = value.get(5..7)?.parse().ok()?;
    let day: i64 = value.get(8..10)?.parse().ok()?;
    let hour: i64 = value.get(11..13)?.parse().ok()?;
    let minute: i64 = value.get(14..16)?.parse().ok()?;
    let second: i64 = value.get(17..19)?.parse().ok()?;
    let mut millis: i64 = 0;
    let mut rest = &value[19..];
    if let Some(fraction) = rest.strip_prefix('.') {
        let digits: String = fraction.chars().take_while(char::is_ascii_digit).collect();
        rest = &fraction[digits.len()..];
        let padded = format!("{digits:0<3}");
        millis = padded.get(0..3)?.parse().ok()?;
    }
    let offset_seconds = match rest {
        "Z" | "z" | "" => 0,
        _ if rest.len() == 6 && (rest.starts_with('+') || rest.starts_with('-')) => {
            let sign = if rest.starts_with('-') { -1 } else { 1 };
            let offset_hours: i64 = rest.get(1..3)?.parse().ok()?;
            let offset_minutes: i64 = rest.get(4..6)?.parse().ok()?;
            sign * (offset_hours * 3600 + offset_minutes * 60)
        }
        _ => return None,
    };
    // Days from civil date (Howard Hinnant's algorithm).
    let adjusted_year = if month <= 2 { year - 1 } else { year };
    let era = if adjusted_year >= 0 {
        adjusted_year
    } else {
        adjusted_year - 399
    } / 400;
    let year_of_era = adjusted_year - era * 400;
    let month_prime = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * month_prime + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    let seconds = days * 86_400 + hour * 3600 + minute * 60 + second - offset_seconds;
    Some(seconds * 1000 + millis)
}

/// `runRanAfter` from `orchestrationV2ThreadError.ts`.
fn run_ran_after(run: &Value, other: &Value) -> bool {
    let end = |candidate: &Value| -> Option<i64> {
        candidate
            .get("completedAt")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .and_then(parse_iso_to_epoch_millis)
    };
    let run_end = end(run);
    let other_end = end(other);
    let run_ordinal = run.get("ordinal").and_then(Value::as_i64).unwrap_or(0);
    let other_ordinal = other.get("ordinal").and_then(Value::as_i64).unwrap_or(0);
    match (run_end, other_end) {
        (None, None) => run_ordinal > other_ordinal,
        (None, Some(_)) => true,
        (Some(_), None) => false,
        (Some(run_ms), Some(other_ms)) => {
            if run_ms == other_ms {
                run_ordinal > other_ordinal
            } else {
                run_ms > other_ms
            }
        }
    }
}

/// `delegatedTaskReportRuns`: the same task's completed runs before `run`, latest first, ending
/// at another task's run or any other outcome.
pub fn delegated_task_report_runs(projection: &Value, run: &Value) -> Vec<Value> {
    let records = RunRecordSlices::of(projection);
    report_runs_among(records.runs, records.messages, run)
        .into_iter()
        .cloned()
        .collect()
}

pub fn report_runs_among<'a>(runs: &'a [Value], messages: &[Value], run: &Value) -> Vec<&'a Value> {
    if run.get("status").and_then(Value::as_str) != Some("completed") {
        return Vec::new();
    }
    let monitor_runs = monitor_update_run_ids(messages);
    let run_id = run.get("id").and_then(Value::as_str);
    let mut earlier: Vec<&Value> = runs
        .iter()
        .filter(|candidate| {
            let candidate_id = candidate.get("id").and_then(Value::as_str);
            candidate_id != run_id
                && candidate
                    .get("startedAt")
                    .is_some_and(|started_at| !started_at.is_null())
                && candidate.get("status").and_then(Value::as_str) != Some("rolled_back")
                && !candidate_id.is_some_and(|id| monitor_runs.contains(id))
                && run_ran_after(run, candidate)
        })
        .collect();
    earlier.sort_by(|left, right| {
        if run_ran_after(left, right) {
            std::cmp::Ordering::Less
        } else {
            std::cmp::Ordering::Greater
        }
    });
    let delegated_task_id = run.get("delegatedTaskId");
    let end = earlier.iter().position(|candidate| {
        candidate.get("status").and_then(Value::as_str) != Some("completed")
            || candidate.get("delegatedTaskId") != delegated_task_id
    });
    if let Some(end) = end {
        earlier.truncate(end);
    }
    earlier
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn title(prompt: &str) -> String {
        subagent_thread_title(&SubagentThreadTitleInput {
            parent_title: "Parent".to_string(),
            title: None,
            prompt: prompt.to_string(),
            ordinal: 1,
        })
    }

    #[test]
    fn trims_what_javascript_trims() {
        assert_eq!(trimmed(Some("\u{feff} title\n")), Some("title"));
        assert_eq!(trimmed(Some("\u{85}title")), Some("\u{85}title"));
        assert_eq!(trimmed(Some("\u{feff}")), None);
    }

    #[test]
    fn clips_a_long_prompt_without_splitting_a_surrogate_pair() {
        // Ported from subagentProjection.test.ts.
        let emoji = "\u{1F600}";
        assert_eq!(
            title(&format!("{}{emoji} and more work.", "a".repeat(68))),
            format!("{}...", "a".repeat(68))
        );
        assert_eq!(
            title(&format!("{}{emoji} and more work.", "a".repeat(67))),
            format!("{}{}...", "a".repeat(67), emoji)
        );
    }

    #[test]
    fn chooses_title_then_prompt_then_parent_fallback() {
        let input = SubagentThreadTitleInput {
            parent_title: "Parent".to_string(),
            title: Some("  custom title  ".to_string()),
            prompt: "prompt".to_string(),
            ordinal: 3,
        };
        assert_eq!(subagent_thread_title(&input), "custom title");
        let blank_title = SubagentThreadTitleInput {
            title: Some("   ".to_string()),
            ..input.clone()
        };
        assert_eq!(subagent_thread_title(&blank_title), "prompt");
        let blank = SubagentThreadTitleInput {
            title: None,
            prompt: "   ".to_string(),
            parent_title: "Parent".to_string(),
            ordinal: 3,
        };
        assert_eq!(subagent_thread_title(&blank), "Parent subagent 3");
        assert_eq!(trimmed(Some("  ")), None);
        assert_eq!(trimmed(Some(" x ")), Some("x"));
    }

    #[test]
    fn child_thread_inherits_parent_and_resets_identity_fields() {
        let parent = json!({
            "id": "thread:parent",
            "title": "Parent",
            "delegatedFrom": {"threadId": "remote"},
            "historyOrigin": "imported",
            "lineage": {"rootThreadId": "thread:root"},
            "archivedAt": "2026-01-01T00:00:00.000Z",
            "guestShare": {"id": "share"},
        });
        let child = make_subagent_child_thread(&MakeSubagentChildThreadInput {
            parent_thread: parent,
            child_thread_id: "thread:child".to_string(),
            parent_node_id: "node:parent".to_string(),
            active_provider_thread_id: Some("provider-thread:1".to_string()),
            provider_instance_id: "instance:1".to_string(),
            model_selection: json!({"model": "m"}),
            title: "Child".to_string(),
            now: json!("2026-01-02T00:00:00.000Z"),
            created_by: json!("agent"),
            creation_source: json!("provider"),
        });
        assert!(child.get("delegatedFrom").is_none());
        assert!(child.get("historyOrigin").is_none());
        assert_eq!(child["id"], "thread:child");
        assert_eq!(child["title"], "Child");
        assert_eq!(child["createdBy"], "agent");
        assert_eq!(child["creationSource"], "provider");
        assert_eq!(child["titleRenamed"], false);
        assert_eq!(child["pullRequests"], json!([]));
        assert_eq!(
            child["lineage"],
            json!({"parentThreadId": "thread:parent", "relationshipToParent": "subagent", "rootThreadId": "thread:root"})
        );
        assert_eq!(
            child["forkedFrom"],
            json!({"type": "node", "nodeId": "node:parent"})
        );
        assert_eq!(child["activeProviderThreadId"], "provider-thread:1");
        assert_eq!(child["archivedAt"], Value::Null);
        assert_eq!(child["guestShare"], Value::Null);
    }

    #[test]
    fn conversation_artifacts_for_user_and_assistant() {
        let base = MakeSubagentConversationArtifactsInput {
            message_id: "message:1".to_string(),
            sender_thread_id: Some("thread:sender".to_string()),
            turn_item_id: "turn-item:1".to_string(),
            thread_id: "thread:child".to_string(),
            root_node_id: "node:root".to_string(),
            provider_thread_id: Some("provider-thread:1".to_string()),
            provider_turn_id: None,
            native_item_ref: Some(json!({"itemId": "native"})),
            role: ConversationRole::User,
            text: "hello".to_string(),
            workflow_script: Some(true),
            ordinal: 4,
            now: json!("2026-01-02T00:00:00.000Z"),
        };
        let artifacts = make_subagent_conversation_artifacts(&base);
        assert_eq!(artifacts.message["role"], "user");
        assert_eq!(artifacts.message["senderThreadId"], "thread:sender");
        assert_eq!(artifacts.message["workflowScript"], true);
        assert_eq!(artifacts.turn_item["type"], "user_message");
        assert_eq!(artifacts.turn_item["inputIntent"], "turn_start");
        assert_eq!(artifacts.turn_item["senderThreadId"], "thread:sender");
        assert_eq!(artifacts.turn_item["workflowScript"], true);
        assert_eq!(artifacts.turn_item["providerTurnId"], Value::Null);
        assert_eq!(artifacts.turn_item["status"], "completed");

        let assistant =
            make_subagent_conversation_artifacts(&MakeSubagentConversationArtifactsInput {
                role: ConversationRole::Assistant,
                ..base
            });
        assert_eq!(assistant.message["role"], "assistant");
        assert!(assistant.message.get("senderThreadId").is_none());
        assert!(assistant.message.get("workflowScript").is_none());
        assert_eq!(assistant.turn_item["type"], "assistant_message");
        assert_eq!(assistant.turn_item["streaming"], false);
        assert!(assistant.turn_item.get("senderThreadId").is_none());
    }

    #[test]
    fn executed_model_note_and_constants() {
        assert_eq!(with_executed_model_note("done", "a", None), "done");
        assert_eq!(with_executed_model_note("done", "a", Some("a")), "done");
        assert_eq!(
            with_executed_model_note("done", "a", Some("b")),
            "Requested model a; the provider reported running b.\n\ndone"
        );
        assert_eq!(PROVIDER_STOP_REASON_SIGNAL, "provider-stop-reason");
        assert_eq!(
            SUBAGENT_RESULT_TURN_ITEM_TYPES,
            &[
                "assistant_message",
                "error",
                "system_notice",
                "run_interrupt_result"
            ]
        );
    }

    #[test]
    fn stop_notice_matches_signal_and_interrupt_item_ids() {
        let projection = json!({
            "turnItems": [
                {"id": "turn-item:run:run%3A1:signal:provider-stop-reason", "type": "system_notice", "message": "stopped"},
                {"id": "turn-item:run:run%3A1:signal:interrupt-result", "type": "run_interrupt_result", "message": "interrupted"},
                {"id": "other", "type": "system_notice", "message": "not this"}
            ]
        });
        let run = json!({"id": "run:1"});
        let notice = subagent_stop_notice(&projection, &run).unwrap();
        assert_eq!(notice["message"], "stopped");
        assert_eq!(
            with_stop_notice(RunRecordSlices::of(&projection).turn_items, &run, "text"),
            "text\n\nstopped"
        );
        assert_eq!(with_stop_notice(&[], &run, "text"), "text");
        assert_eq!(
            run_signal_turn_item_id("run:1", "provider-stop-reason"),
            "turn-item:run:run%3A1:signal:provider-stop-reason"
        );
    }

    #[test]
    fn monitor_run_ids_and_delegated_report_runs() {
        let messages = vec![
            json!({"runId": "run:monitor", "notification": {"source": {"kind": "monitor"}, "outcome": "updated"}}),
            json!({"runId": "run:work", "notification": {"source": {"kind": "monitor"}, "outcome": "completed"}}),
            json!({"runId": "run:other", "notification": {"source": {"kind": "other"}, "outcome": "updated"}}),
        ];
        let monitor = monitor_update_run_ids(&messages);
        assert_eq!(monitor.len(), 1);
        assert!(monitor.contains("run:monitor"));

        let projection = json!({
            "messages": messages,
            "runs": [
                {"id": "run:monitor", "status": "completed", "startedAt": "2026-01-01T00:00:00Z", "completedAt": "2026-01-01T00:03:00Z", "ordinal": 4, "delegatedTaskId": "task"},
                {"id": "run:work", "status": "completed", "startedAt": "2026-01-01T00:00:00Z", "completedAt": "2026-01-01T00:01:00Z", "ordinal": 1, "delegatedTaskId": "task"},
                {"id": "run:task2", "status": "completed", "startedAt": "2026-01-01T00:00:00Z", "completedAt": "2026-01-01T00:02:00Z", "ordinal": 2, "delegatedTaskId": "other"},
                {"id": "run:failed", "status": "failed", "startedAt": "2026-01-01T00:00:00Z", "completedAt": "2026-01-01T00:02:30Z", "ordinal": 5, "delegatedTaskId": "task"},
                {"id": "run:current", "status": "completed", "startedAt": "2026-01-01T00:00:00Z", "completedAt": "2026-01-01T00:04:00Z", "ordinal": 6, "delegatedTaskId": "task"},
            ]
        });
        let current = &projection["runs"][4];
        let earlier = delegated_task_report_runs(&projection, current);
        // Latest first: the failed run ends the same task's report scan immediately.
        assert!(earlier.is_empty());

        let projection2 = json!({
            "messages": [],
            "runs": [
                {"id": "run:a", "status": "completed", "startedAt": "2026-01-01T00:00:00Z", "completedAt": "2026-01-01T00:01:00Z", "ordinal": 1, "delegatedTaskId": "task"},
                {"id": "run:b", "status": "completed", "startedAt": "2026-01-01T00:00:00Z", "completedAt": "2026-01-01T00:02:00Z", "ordinal": 2, "delegatedTaskId": "task"},
                {"id": "run:c", "status": "completed", "startedAt": "2026-01-01T00:00:00Z", "completedAt": "2026-01-01T00:03:00Z", "ordinal": 3, "delegatedTaskId": "task"},
            ]
        });
        let ids: Vec<_> = delegated_task_report_runs(&projection2, &projection2["runs"][2])
            .iter()
            .map(|run| run["id"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(ids, ["run:b", "run:a"]);
        assert!(
            delegated_task_report_runs(&projection2, &json!({"id": "x", "status": "failed"}))
                .is_empty()
        );
    }
}

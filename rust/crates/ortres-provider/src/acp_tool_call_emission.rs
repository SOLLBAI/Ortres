use serde_json::{Map, Value};

use crate::acp_content::utf16_len;
use crate::acp_tool_call::{AcpToolCallState, AcpToolCallStatus, make_tool_call_state};
use crate::acp_tool_fields::normalize_tool_kind;
use crate::acp_tool_output::{RAW_OUTPUT_TEXT_FIELDS, tool_call_content_text};

pub const TOOL_CALL_UPDATE_MIN_DETAIL_GROWTH_CHARS: usize = 256;
pub const TOOL_CALL_UPDATE_COALESCE_LIMIT: u32 = 10;

#[derive(Debug, Clone, Copy)]
pub struct AcpToolCallEmitDecisionInput<'a> {
    pub previous: Option<&'a AcpToolCallState>,
    pub next: &'a AcpToolCallState,
    /// The unmerged update that produced `next` with `merge_tool_call_state(previous, update)`
    /// (`event.toolCall` in AcpSessionRuntime.ts). `None` when `next` was built some other way.
    pub update: Option<&'a AcpToolCallState>,
    pub last_emitted_detail_length: Option<usize>,
    pub skipped_since_emit: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AcpToolCallEmitDecision {
    pub emit: bool,
    pub skipped_since_emit: u32,
}

fn primitive_equal(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::String(left), Value::String(right)) => left == right,
        (Value::Bool(left), Value::Bool(right)) => left == right,
        (Value::Number(left), Value::Number(right)) => match (left.as_f64(), right.as_f64()) {
            (Some(left), Some(right)) => left == right,
            _ => false,
        },
        _ => false,
    }
}

fn output_key_unchanged(
    previous: &AcpToolCallState,
    next: &AcpToolCallState,
    update: Option<&AcpToolCallState>,
    key: &str,
) -> bool {
    if update.is_some_and(|state| !state.data.contains_key(key)) {
        return true;
    }
    match (previous.data.get(key), next.data.get(key)) {
        (None, None) => true,
        (Some(before), Some(after)) => primitive_equal(before, after),
        _ => false,
    }
}

pub fn tool_call_output_unchanged(
    previous: &AcpToolCallState,
    next: &AcpToolCallState,
    update: Option<&AcpToolCallState>,
) -> bool {
    ["content", "rawOutput"]
        .into_iter()
        .all(|key| output_key_unchanged(previous, next, update, key))
}

/// In UTF-16 code units.
pub fn tool_call_progress_length(state: &AcpToolCallState) -> usize {
    let detail_chars = state.detail.as_deref().map(utf16_len).unwrap_or(0);
    let mut content_chars = 0usize;
    if let Some(Value::Array(entries)) = state.data.get("content") {
        for entry in entries {
            if entry.is_object()
                && let Some(text) = tool_call_content_text(entry)
            {
                content_chars += utf16_len(text);
            }
        }
    }
    let mut raw_output_chars = 0usize;
    if let Some(Value::Object(raw_output)) = state.data.get("rawOutput") {
        for field in RAW_OUTPUT_TEXT_FIELDS {
            if let Some(Value::String(value)) = raw_output.get(field) {
                raw_output_chars += utf16_len(value);
            }
        }
    }
    detail_chars.max(content_chars).max(raw_output_chars)
}

fn tool_call_content_texts(state: &AcpToolCallState) -> String {
    let Some(Value::Array(entries)) = state.data.get("content") else {
        return String::new();
    };
    let texts: Vec<&str> = entries
        .iter()
        .map(|entry| {
            if entry.is_object() {
                tool_call_content_text(entry).unwrap_or("")
            } else {
                ""
            }
        })
        .collect();
    texts.join("\0")
}

fn field_json(state: &AcpToolCallState, key: &str) -> Option<String> {
    state
        .data
        .get(key)
        .and_then(|value| serde_json::to_string(value).ok())
}

fn tool_call_locations_changed(previous: &AcpToolCallState, next: &AcpToolCallState) -> bool {
    field_json(previous, "locations") != field_json(next, "locations")
}

pub fn tool_call_visible_output_changed(
    previous: &AcpToolCallState,
    next: &AcpToolCallState,
) -> bool {
    previous.detail != next.detail
        || tool_call_locations_changed(previous, next)
        || tool_call_content_texts(previous) != tool_call_content_texts(next)
        || field_json(previous, "rawOutput") != field_json(next, "rawOutput")
}

pub fn decide_tool_call_update_emission(
    input: &AcpToolCallEmitDecisionInput,
) -> AcpToolCallEmitDecision {
    let emit = AcpToolCallEmitDecision {
        emit: true,
        skipped_since_emit: 0,
    };
    if matches!(
        input.next.status,
        Some(AcpToolCallStatus::Completed | AcpToolCallStatus::Failed)
    ) {
        return emit;
    }
    let previous = match input.previous {
        Some(previous) => {
            if previous.title != input.next.title
                || previous.status != input.next.status
                || tool_call_locations_changed(previous, input.next)
            {
                return emit;
            }
            previous
        }
        None => return emit,
    };
    if previous.detail == input.next.detail
        && tool_call_output_unchanged(previous, input.next, input.update)
    {
        return AcpToolCallEmitDecision {
            emit: false,
            skipped_since_emit: input.skipped_since_emit,
        };
    }
    let progress = tool_call_progress_length(input.next);
    let grew_meaningfully = match input.last_emitted_detail_length {
        None => true,
        Some(last) => progress.abs_diff(last) >= TOOL_CALL_UPDATE_MIN_DETAIL_GROWTH_CHARS,
    };
    if grew_meaningfully
        || input.skipped_since_emit.saturating_add(1) >= TOOL_CALL_UPDATE_COALESCE_LIMIT
    {
        return emit;
    }
    AcpToolCallEmitDecision {
        emit: false,
        skipped_since_emit: input.skipped_since_emit.saturating_add(1),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AcpPermissionRequest {
    /// The normalized ACP tool kind, or "unknown".
    pub kind: String,
    pub detail: Option<String>,
    pub tool_call: Option<AcpToolCallState>,
}

impl AcpPermissionRequest {
    /// `{"kind":..,"detail"?:..,"toolCall"?:<AcpToolCallState::to_json>}`.
    pub fn to_json(&self) -> Value {
        let mut map = Map::new();
        map.insert("kind".to_owned(), Value::String(self.kind.clone()));
        if let Some(detail) = &self.detail {
            map.insert("detail".to_owned(), Value::String(detail.clone()));
        }
        if let Some(tool_call) = &self.tool_call {
            map.insert("toolCall".to_owned(), tool_call.to_json());
        }
        Value::Object(map)
    }
}

/// `params` is a normalized `RequestPermissionRequest` (`{"sessionId","toolCall",...}`).
pub fn parse_permission_request(params: &Value) -> AcpPermissionRequest {
    let tool_call_object = params.get("toolCall").and_then(Value::as_object);
    let mut filtered = Map::new();
    if let Some(source) = tool_call_object {
        for key in [
            "toolCallId",
            "title",
            "kind",
            "status",
            "rawInput",
            "rawOutput",
            "content",
            "locations",
        ] {
            if let Some(value) = source.get(key) {
                filtered.insert(key.to_owned(), value.clone());
            }
        }
    }
    let tool_call = make_tool_call_state(&filtered, Some("pending"));
    let null = Value::Null;
    let kind = normalize_tool_kind(
        tool_call_object
            .and_then(|source| source.get("kind"))
            .unwrap_or(&null),
    )
    .unwrap_or_else(|| "unknown".to_owned());
    let detail = tool_call
        .as_ref()
        .and_then(|state| {
            [
                state.command.as_deref(),
                state.title.as_deref(),
                state.detail.as_deref(),
            ]
            .into_iter()
            .flatten()
            .find(|text| !text.is_empty())
            .map(str::to_owned)
        })
        .or_else(|| {
            params
                .get("sessionId")
                .and_then(Value::as_str)
                .map(|session_id| format!("Session {session_id}"))
        });
    AcpPermissionRequest {
        kind,
        detail,
        tool_call,
    }
}

pub fn with_tracked_permission_tool_call(
    params: &Value,
    tracked: Option<&AcpToolCallState>,
) -> Value {
    let Some(tracked) = tracked else {
        return params.clone();
    };
    let mut result = params.clone();
    if let Some(tool_call) = result
        .as_object_mut()
        .and_then(|params_object| params_object.get_mut("toolCall"))
        .and_then(Value::as_object_mut)
    {
        if !tool_call.contains_key("title")
            && let Some(Value::String(title)) = tracked.data.get("title")
        {
            tool_call.insert("title".to_owned(), Value::String(title.clone()));
        }
        if !tool_call.contains_key("kind") && tracked.kind.as_deref() == Some("execute") {
            tool_call.insert("kind".to_owned(), Value::String("execute".to_owned()));
        }
        if !tool_call.contains_key("rawInput")
            && let Some(raw_input) = tracked.data.get("rawInput")
        {
            tool_call.insert("rawInput".to_owned(), raw_input.clone());
        }
    }
    result
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbeddedTerminalIds {
    pub tool_call_id: String,
    pub terminal_ids: Vec<String>,
}

/// `notification` is a normalized `SessionNotification`.
pub fn embedded_terminal_ids_from_session_update(
    notification: &Value,
) -> Option<EmbeddedTerminalIds> {
    let update = notification.get("update")?;
    let session_update = update.get("sessionUpdate")?.as_str()?;
    if session_update != "tool_call" && session_update != "tool_call_update" {
        return None;
    }
    let mut terminal_ids = Vec::new();
    if let Some(Value::Array(entries)) = update.get("content") {
        for entry in entries {
            if entry.get("type").and_then(Value::as_str) == Some("terminal")
                && let Some(terminal_id) = entry.get("terminalId").and_then(Value::as_str)
            {
                terminal_ids.push(terminal_id.to_owned());
            }
        }
    }
    if terminal_ids.is_empty() {
        return None;
    }
    let tool_call_id = update.get("toolCallId").and_then(Value::as_str)?.to_owned();
    Some(EmbeddedTerminalIds {
        tool_call_id,
        terminal_ids,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::acp_tool_call::merge_tool_call_state;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    fn object(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    fn make(value: Value) -> AcpToolCallState {
        make_tool_call_state(&object(value), None).expect("state")
    }

    fn state_with(detail: Option<&str>, data: Value) -> AcpToolCallState {
        AcpToolCallState {
            tool_call_id: "tool-1".to_owned(),
            kind: None,
            title: None,
            status: None,
            command: None,
            detail: detail.map(str::to_owned),
            data: object(data),
        }
    }

    fn text_entry(text: &str) -> Value {
        json!({
            "type": "content",
            "content": {"type": "text", "text": text},
        })
    }

    fn tc(detail: Option<&str>, status: AcpToolCallStatus) -> AcpToolCallState {
        AcpToolCallState {
            tool_call_id: "tool-1".to_owned(),
            kind: None,
            title: Some("Grok Tool".to_owned()),
            status: Some(status),
            command: None,
            detail: detail.map(str::to_owned),
            data: Map::new(),
        }
    }

    fn decision_tuple(decision: AcpToolCallEmitDecision) -> (bool, u32) {
        (decision.emit, decision.skipped_since_emit)
    }

    #[test]
    fn coalesces_1000_rapid_cumulative_updates() {
        let mut buffer = String::new();
        let mut previous: Option<AcpToolCallState> = None;
        let mut last_emitted_detail_length: Option<usize> = None;
        let mut skipped_since_emit = 0u32;
        let mut emitted_count = 0usize;
        let mut emitted_indices = Vec::new();
        let mut final_detail = None;

        for i in 0..1_000 {
            buffer.push_str(&format!("frame {i}: {}\n", "#".repeat(50)));
            let status = if i == 999 { "completed" } else { "in_progress" };
            let update = make(json!({
                "toolCallId": "tool-1",
                "kind": "other",
                "status": status,
                "content": [{
                    "type": "content",
                    "content": {"type": "text", "text": buffer.clone()},
                }],
            }));
            let next = merge_tool_call_state(previous.as_ref(), &update);
            let decision = decide_tool_call_update_emission(&AcpToolCallEmitDecisionInput {
                previous: previous.as_ref(),
                next: &next,
                update: Some(&update),
                last_emitted_detail_length,
                skipped_since_emit,
            });
            skipped_since_emit = decision.skipped_since_emit;
            if decision.emit {
                emitted_count += 1;
                if emitted_indices.len() < 12 {
                    emitted_indices.push(i);
                }
                last_emitted_detail_length =
                    Some(next.detail.as_deref().map(utf16_len).unwrap_or(0));
                final_detail = next.detail.clone();
            }
            previous = Some(next);
        }

        assert_eq!(emitted_count, 114);
        assert_eq!(
            emitted_indices,
            vec![0, 5, 10, 15, 20, 25, 30, 35, 40, 45, 50, 55]
        );
        let detail = final_detail.expect("final detail");
        assert_eq!(utf16_len(&detail), 8_028);
        assert!(detail.ends_with(&format!("frame 999: {}", "#".repeat(50))));
    }

    #[test]
    fn decides_reference_rule_with_update() {
        let base = merge_tool_call_state(
            None,
            &make(json!({
                "toolCallId": "t",
                "title": "Grok Tool",
                "kind": "other",
                "status": "in_progress",
                "content": [{
                    "type": "content",
                    "content": {"type": "text", "text": "abc"},
                }],
                "rawOutput": "r",
            })),
        );
        let cases: Vec<(Value, (bool, u32))> = vec![
            (
                json!({"toolCallId": "t", "status": "in_progress"}),
                (false, 4),
            ),
            (
                json!({
                    "toolCallId": "t",
                    "status": "in_progress",
                    "content": [{
                        "type": "content",
                        "content": {"type": "text", "text": "abc"},
                    }],
                }),
                (false, 5),
            ),
            (
                json!({"toolCallId": "t", "status": "in_progress", "rawOutput": "r"}),
                (false, 4),
            ),
            (
                json!({"toolCallId": "t", "status": "in_progress", "rawOutput": "s"}),
                (false, 5),
            ),
            (
                json!({"toolCallId": "t", "status": "in_progress", "rawOutput": {"a": 1}}),
                (false, 5),
            ),
            (
                json!({"toolCallId": "t", "status": "in_progress", "content": null}),
                (false, 5),
            ),
            (
                json!({"toolCallId": "t", "status": "in_progress", "rawOutput": null}),
                (false, 5),
            ),
            (
                json!({
                    "toolCallId": "t",
                    "status": "in_progress",
                    "content": [{
                        "type": "content",
                        "content": {"type": "text", "text": "x".repeat(300)},
                    }],
                }),
                (true, 0),
            ),
            (json!({"toolCallId": "t", "status": "pending"}), (true, 0)),
            (json!({"toolCallId": "t", "title": "Other"}), (true, 0)),
            (
                json!({
                    "toolCallId": "t",
                    "status": "in_progress",
                    "locations": [{"path": "a"}],
                }),
                (true, 0),
            ),
        ];
        for (value, expected) in cases {
            let update = make(value.clone());
            let next = merge_tool_call_state(Some(&base), &update);
            let decision = decide_tool_call_update_emission(&AcpToolCallEmitDecisionInput {
                previous: Some(&base),
                next: &next,
                update: Some(&update),
                last_emitted_detail_length: Some(3),
                skipped_since_emit: 4,
            });
            assert_eq!(decision_tuple(decision), expected, "update {value}");
        }

        let base2 = merge_tool_call_state(
            None,
            &make(json!({"toolCallId": "t", "title": "T", "status": "in_progress"})),
        );
        for (value, expected) in [
            (
                json!({"toolCallId": "t", "status": "in_progress", "content": null}),
                (false, 0),
            ),
            (
                json!({"toolCallId": "t", "status": "in_progress", "rawOutput": 5}),
                (true, 0),
            ),
        ] {
            let update = make(value.clone());
            let next = merge_tool_call_state(Some(&base2), &update);
            let decision = decide_tool_call_update_emission(&AcpToolCallEmitDecisionInput {
                previous: Some(&base2),
                next: &next,
                update: Some(&update),
                last_emitted_detail_length: None,
                skipped_since_emit: 0,
            });
            assert_eq!(decision_tuple(decision), expected, "base2 update {value}");
        }
    }

    #[test]
    fn decides_hand_built_states() {
        let in_progress = AcpToolCallStatus::InProgress;
        let same_progress = decide_tool_call_update_emission(&AcpToolCallEmitDecisionInput {
            previous: Some(&tc(Some("same"), in_progress)),
            next: &tc(Some("same"), AcpToolCallStatus::Completed),
            update: None,
            last_emitted_detail_length: Some(4),
            skipped_since_emit: 0,
        });
        assert_eq!(decision_tuple(same_progress), (true, 0));
        let same_failed = decide_tool_call_update_emission(&AcpToolCallEmitDecisionInput {
            previous: Some(&tc(Some("same"), in_progress)),
            next: &tc(Some("same"), AcpToolCallStatus::Failed),
            update: None,
            last_emitted_detail_length: Some(4),
            skipped_since_emit: 3,
        });
        assert_eq!(decision_tuple(same_failed), (true, 0));

        let command_call = |stdout: String| AcpToolCallState {
            tool_call_id: "tool-1".to_owned(),
            kind: None,
            title: Some("Ran command".to_owned()),
            status: Some(in_progress),
            command: Some("ls".to_owned()),
            detail: Some("ls".to_owned()),
            data: object(json!({
                "command": "ls",
                "content": [{
                    "type": "content",
                    "content": {"type": "text", "text": stdout},
                }],
            })),
        };
        let mut previous: Option<AcpToolCallState> = None;
        let mut last: Option<usize> = None;
        let mut skipped = 0u32;
        let mut emitted_indices = Vec::new();
        for i in 1..=12 {
            let next = command_call("x".repeat(i));
            let decision = decide_tool_call_update_emission(&AcpToolCallEmitDecisionInput {
                previous: previous.as_ref(),
                next: &next,
                update: None,
                last_emitted_detail_length: last,
                skipped_since_emit: skipped,
            });
            skipped = decision.skipped_since_emit;
            if decision.emit {
                emitted_indices.push(i);
                last = Some(tool_call_progress_length(&next));
            }
            previous = Some(next);
        }
        assert_eq!(emitted_indices, vec![1, 11]);

        let mut last: Option<usize> = Some(0);
        let mut skipped = 0u32;
        let mut previous: Option<AcpToolCallState> = None;
        let mut emitted_indices = Vec::new();
        for i in 1..=12 {
            let next = tc(Some(&"x".repeat(i)), in_progress);
            let decision = decide_tool_call_update_emission(&AcpToolCallEmitDecisionInput {
                previous: previous.as_ref(),
                next: &next,
                update: None,
                last_emitted_detail_length: last,
                skipped_since_emit: skipped,
            });
            skipped = decision.skipped_since_emit;
            if decision.emit {
                emitted_indices.push(i);
                last = Some(utf16_len(next.detail.as_deref().unwrap_or("")));
            }
            previous = Some(next);
        }
        assert_eq!(emitted_indices, vec![1, 11]);

        let mut previous = tc(Some("frame-a"), in_progress);
        let mut skipped = 0u32;
        for (detail, expected) in [("frame-b", (false, 1)), ("frame-c", (false, 2))] {
            let next = merge_tool_call_state(Some(&previous), &tc(Some(detail), in_progress));
            let decision = decide_tool_call_update_emission(&AcpToolCallEmitDecisionInput {
                previous: Some(&previous),
                next: &next,
                update: None,
                last_emitted_detail_length: Some(7),
                skipped_since_emit: skipped,
            });
            assert_eq!(decision_tuple(decision), expected);
            skipped = decision.skipped_since_emit;
            previous = next;
        }
        let completed =
            merge_tool_call_state(Some(&previous), &tc(None, AcpToolCallStatus::Completed));
        assert_eq!(completed.detail.as_deref(), Some("frame-c"));
        let decision = decide_tool_call_update_emission(&AcpToolCallEmitDecisionInput {
            previous: Some(&previous),
            next: &completed,
            update: None,
            last_emitted_detail_length: Some(7),
            skipped_since_emit: skipped,
        });
        assert_eq!(decision_tuple(decision), (true, 0));
    }

    #[test]
    fn measures_progress_in_utf16_units() {
        let s1 = state_with(
            Some("abcd"),
            json!({
                "content": [
                    {"type": "content", "content": {"type": "text", "text": "x".repeat(10)}},
                    {"type": "diff"},
                    "str",
                    {"type": "content", "content": {"type": "text", "text": "😀"}},
                ],
                "rawOutput": {
                    "stdout": "1234567",
                    "stderr": "12345",
                    "exitCode": 3,
                    "output": 7,
                },
            }),
        );
        assert_eq!(tool_call_progress_length(&s1), 12);
        let emoji = state_with(Some("😀😀"), json!({}));
        assert_eq!(tool_call_progress_length(&emoji), 4);
        let not_containers =
            state_with(None, json!({"content": "notarray", "rawOutput": "string"}));
        assert_eq!(tool_call_progress_length(&not_containers), 0);
    }

    #[test]
    fn detects_visible_output_changes() {
        let s1 = state_with(
            Some("abcd"),
            json!({
                "content": [
                    {"type": "content", "content": {"type": "text", "text": "x".repeat(10)}},
                    {"type": "diff"},
                    "str",
                    {"type": "content", "content": {"type": "text", "text": "😀"}},
                ],
                "rawOutput": {
                    "stdout": "1234567",
                    "stderr": "12345",
                    "exitCode": 3,
                    "output": 7,
                },
            }),
        );
        assert!(!tool_call_visible_output_changed(&s1, &s1));
        let changed_detail = AcpToolCallState {
            detail: Some("x".to_owned()),
            ..s1.clone()
        };
        assert!(tool_call_visible_output_changed(&s1, &changed_detail));
        let mut reordered_raw = s1.clone();
        reordered_raw.data.insert(
            "rawOutput".to_owned(),
            json!({"stderr": "12345", "stdout": "1234567", "exitCode": 3, "output": 7}),
        );
        assert!(tool_call_visible_output_changed(&s1, &reordered_raw));

        let located = state_with(None, json!({"locations": [{"path": "a"}]}));
        let located_copy = state_with(None, json!({"locations": [{"path": "a"}]}));
        assert!(!tool_call_visible_output_changed(&located, &located_copy));
        let no_locations = state_with(None, json!({}));
        let empty_locations = state_with(None, json!({"locations": []}));
        assert!(tool_call_visible_output_changed(
            &no_locations,
            &empty_locations
        ));

        let with_diff = state_with(
            None,
            json!({"content": [text_entry("a"), {"type": "diff"}]}),
        );
        let text_only = state_with(None, json!({"content": [text_entry("a")]}));
        assert!(tool_call_visible_output_changed(&with_diff, &text_only));
        let with_terminal = state_with(
            None,
            json!({"content": [{"type": "terminal"}, text_entry("a")]}),
        );
        assert!(tool_call_visible_output_changed(&text_only, &with_terminal));
    }

    #[test]
    fn parses_permission_request_like_node() {
        let parsed = parse_permission_request(&json!({
            "sessionId": "session-1",
            "options": [{"optionId": "allow-once", "name": "Allow once", "kind": "allow_once"}],
            "toolCall": {
                "toolCallId": "tool-1",
                "title": "`cat package.json`",
                "kind": "execute",
                "status": "pending",
                "content": [{
                    "type": "content",
                    "content": {"type": "text", "text": "Not in allowlist"},
                }],
            },
        }));
        assert_eq!(
            serde_json::to_string(&parsed.to_json()).unwrap(),
            r#"{"kind":"execute","detail":"cat package.json","toolCall":{"toolCallId":"tool-1","kind":"execute","title":"Ran command","status":"pending","command":"cat package.json","detail":"cat package.json","data":{"toolCallId":"tool-1","kind":"execute","title":"`cat package.json`","command":"cat package.json","content":[{"type":"content","content":{"type":"text","text":"Not in allowlist"}}]}}}"#
        );
    }

    #[test]
    fn tracks_permission_tool_call_fields_only_when_absent() {
        let tracked = AcpToolCallState {
            tool_call_id: "tool-1".to_owned(),
            kind: Some("execute".to_owned()),
            title: None,
            status: None,
            command: None,
            detail: None,
            data: object(json!({
                "toolCallId": "tool-1",
                "title": "git status",
                "rawInput": {"command": "git status"},
            })),
        };
        let adjusted = with_tracked_permission_tool_call(
            &json!({
                "sessionId": "session-1",
                "options": [{"optionId": "allow-once", "name": "Allow once", "kind": "allow_once"}],
                "toolCall": {"toolCallId": "tool-1", "kind": "read"},
            }),
            Some(&tracked),
        );
        assert_eq!(
            serde_json::to_string(&adjusted["toolCall"]).unwrap(),
            r#"{"toolCallId":"tool-1","kind":"read","title":"git status","rawInput":{"command":"git status"}}"#
        );
        assert_eq!(
            serde_json::to_string(&parse_permission_request(&adjusted).to_json()).unwrap(),
            r#"{"kind":"read","detail":"git status","toolCall":{"toolCallId":"tool-1","kind":"read","title":"Read file","status":"pending","command":"git status","data":{"toolCallId":"tool-1","kind":"read","title":"git status","command":"git status","rawInput":{"command":"git status"}}}}"#
        );

        let cleared = json!({
            "sessionId": "session-1",
            "options": [],
            "toolCall": {
                "toolCallId": "tool-1",
                "kind": null,
                "title": null,
                "rawInput": null,
            },
        });
        let unchanged = with_tracked_permission_tool_call(&cleared, Some(&tracked));
        assert_eq!(unchanged, cleared);
        assert_eq!(
            serde_json::to_string(&parse_permission_request(&unchanged).to_json()).unwrap(),
            r#"{"kind":"unknown","detail":"Session session-1","toolCall":{"toolCallId":"tool-1","status":"pending","data":{"toolCallId":"tool-1","title":null,"kind":null,"rawInput":null}}}"#
        );

        let minimal = json!({
            "sessionId": "s",
            "options": [],
            "toolCall": {"toolCallId": "tool-1"},
        });
        let filled = with_tracked_permission_tool_call(&minimal, Some(&tracked));
        assert_eq!(
            serde_json::to_string(&filled["toolCall"]).unwrap(),
            r#"{"toolCallId":"tool-1","title":"git status","kind":"execute","rawInput":{"command":"git status"}}"#
        );
        let parsed = parse_permission_request(&filled);
        assert_eq!(parsed.kind, "execute");
        assert_eq!(parsed.detail.as_deref(), Some("git status"));

        assert_eq!(with_tracked_permission_tool_call(&minimal, None), minimal);
        let ignored = AcpToolCallState {
            tool_call_id: "tool-1".to_owned(),
            kind: Some("read".to_owned()),
            title: None,
            status: None,
            command: None,
            detail: None,
            data: object(json!({"title": 5})),
        };
        let untouched = json!({"sessionId": "s", "options": [], "toolCall": {"toolCallId": "z"}});
        assert_eq!(
            with_tracked_permission_tool_call(&untouched, Some(&ignored)),
            untouched
        );
    }

    #[test]
    fn permission_edge_cases() {
        assert_eq!(
            serde_json::to_string(
                &parse_permission_request(&json!({
                    "sessionId": "s-9",
                    "options": [],
                    "toolCall": {"toolCallId": "  "},
                }))
                .to_json()
            )
            .unwrap(),
            r#"{"kind":"unknown","detail":"Session s-9"}"#
        );
        assert_eq!(
            serde_json::to_string(
                &parse_permission_request(&json!({
                    "sessionId": "s-9",
                    "options": [],
                    "toolCall": {
                        "toolCallId": "t",
                        "name": "n",
                        "_meta": {"a": 1},
                        "kind": "  ",
                    },
                }))
                .to_json()
            )
            .unwrap(),
            r#"{"kind":"unknown","detail":"Session s-9","toolCall":{"toolCallId":"t","status":"pending","data":{"toolCallId":"t"}}}"#
        );
        assert_eq!(
            serde_json::to_string(
                &parse_permission_request(&json!({
                    "options": [],
                    "toolCall": {"toolCallId": " "},
                }))
                .to_json()
            )
            .unwrap(),
            r#"{"kind":"unknown"}"#
        );
    }

    #[test]
    fn collects_embedded_terminal_ids() {
        assert_eq!(
            embedded_terminal_ids_from_session_update(&json!({
                "sessionId": "s",
                "update": {
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "call_1",
                    "status": "in_progress",
                    "content": [
                        {"type": "terminal", "terminalId": "t3-term-9"},
                        {
                            "type": "content",
                            "content": {"type": "text", "text": "noise"},
                        },
                        {"type": "terminal", "terminalId": "t2"},
                    ],
                },
            })),
            Some(EmbeddedTerminalIds {
                tool_call_id: "call_1".to_owned(),
                terminal_ids: vec!["t3-term-9".to_owned(), "t2".to_owned()],
            })
        );
        assert_eq!(
            embedded_terminal_ids_from_session_update(&json!({
                "sessionId": "s",
                "update": {"sessionUpdate": "tool_call", "toolCallId": "call_2"},
            })),
            None
        );
        assert_eq!(
            embedded_terminal_ids_from_session_update(&json!({
                "update": {"sessionUpdate": "plan", "entries": []},
            })),
            None
        );
    }
}

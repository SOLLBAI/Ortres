#![allow(dead_code)]

//! Port of `handleSessionUpdate` and its helpers in
//! `packages/provider-acp/src/server/AcpSessionRuntime.ts`. The TypeScript refs are the fields of
//! one state object, and the events come back in the order the TypeScript queue gets them.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use serde_json::{Value, json};

use crate::acp_session_config::{AcpSessionModeState, js_trim, parse_session_mode_state};
use crate::acp_session_update::{AcpParsedSessionEvent, parse_session_update_event};
use crate::acp_tool_call::{AcpToolCallState, AcpToolCallStatus, merge_tool_call_state};
use crate::acp_tool_call_emission::{
    AcpToolCallEmitDecisionInput, decide_tool_call_update_emission, tool_call_progress_length,
};

const MAX_SHOWN_TOOL_CALL_IDS: usize = 256;

/// `AcpToolCallTrackedState`.
#[derive(Debug, Clone, PartialEq)]
pub struct AcpToolCallTrackedState {
    pub state: AcpToolCallState,
    pub last_emitted_detail_length: Option<usize>,
    pub skipped_since_emit: u32,
}

/// `AcpAssistantSegmentState`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AcpAssistantSegmentState {
    pub next_segment_index: u64,
    pub active_item_id: Option<String>,
}

/// `formatConfigOptionValue`. `value` is a string or a boolean.
pub fn format_config_option_value(value: &Value) -> String {
    value.to_string()
}

/// What `handleSessionUpdate` reads and writes, one per runtime.
#[derive(Debug, Clone)]
pub struct AcpSessionUpdateState {
    /// `modeStateRef`.
    pub mode_state: Option<AcpSessionModeState>,
    /// `configOptionsRef`. Every write makes a new `Arc`, so `Arc::ptr_eq` tells if it was written.
    pub config_options: Arc<Vec<Value>>,
    /// `toolCallsRef`.
    pub tool_calls: HashMap<String, AcpToolCallTrackedState>,
    /// `assistantSegmentRef`.
    pub assistant_segment: AcpAssistantSegmentState,
    /// Oldest first.
    shown_tool_call_ids: VecDeque<String>,
    assistant_item_runtime_id: String,
}

impl AcpSessionUpdateState {
    pub fn new(assistant_item_runtime_id: impl Into<String>) -> Self {
        Self {
            mode_state: None,
            config_options: Arc::default(),
            tool_calls: HashMap::new(),
            assistant_segment: AcpAssistantSegmentState::default(),
            shown_tool_call_ids: VecDeque::new(),
            assistant_item_runtime_id: assistant_item_runtime_id.into(),
        }
    }

    /// `handleSessionUpdate`. `params` is a normalized `SessionNotification`.
    pub fn handle_session_update(&mut self, params: &Value) -> Vec<AcpParsedSessionEvent> {
        let update = &params["update"];
        if update["sessionUpdate"] == "config_option_update" {
            let config_options = update["configOptions"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            let mode_state = parse_session_mode_state(&json!({ "configOptions": &config_options }));
            self.config_options = Arc::new(config_options);
            if mode_state.is_some() {
                self.mode_state = mode_state;
            }
        }
        let parsed = parse_session_update_event(params);
        if let Some(mode_id) = parsed.mode_id.as_deref().filter(|id| !id.is_empty()) {
            if let Some(mode_state) = &mut self.mode_state {
                update_mode_state(mode_state, mode_id);
            }
            self.refresh_mode_config_option(mode_id);
        }

        let session_id = params["sessionId"].as_str().unwrap_or_default();
        let mut events = Vec::with_capacity(parsed.events.len());
        for event in parsed.events {
            match event {
                AcpParsedSessionEvent::ToolCallUpdated {
                    tool_call,
                    raw_payload,
                } => self.handle_tool_call_update(&tool_call, raw_payload, &mut events),
                AcpParsedSessionEvent::ContentDelta {
                    message_id,
                    text,
                    raw_payload,
                    ..
                } => {
                    if js_trim(&text).is_empty() && self.assistant_segment.active_item_id.is_none()
                    {
                        continue;
                    }
                    let item_id = self.ensure_active_assistant_segment(session_id, &mut events);
                    events.push(AcpParsedSessionEvent::ContentDelta {
                        item_id: Some(item_id),
                        message_id,
                        text,
                        raw_payload,
                    });
                }
                event => events.push(event),
            }
        }
        events
    }

    /// `closeActiveAssistantSegment`.
    pub fn close_active_assistant_segment(&mut self) -> Option<AcpParsedSessionEvent> {
        self.assistant_segment
            .active_item_id
            .take()
            .map(|item_id| AcpParsedSessionEvent::AssistantItemCompleted { item_id })
    }

    /// A mode-only update would otherwise leave the mode option showing the old mode.
    fn refresh_mode_config_option(&mut self, mode_id: &str) {
        let is_mode_select =
            |option: &Value| option["category"] == "mode" && option["type"] == "select";
        if !self
            .config_options
            .iter()
            .any(|option| is_mode_select(option) && option["currentValue"] != mode_id)
        {
            return;
        }
        let mut config_options = self.config_options.as_ref().clone();
        for option in &mut config_options {
            if is_mode_select(option) {
                option["currentValue"] = Value::String(mode_id.to_owned());
            }
        }
        self.config_options = Arc::new(config_options);
    }

    fn handle_tool_call_update(
        &mut self,
        update: &AcpToolCallState,
        raw_payload: Value,
        events: &mut Vec<AcpParsedSessionEvent>,
    ) {
        let tracked = self.tool_calls.remove(&update.tool_call_id);
        let active = tracked.is_some();
        let previous = tracked.as_ref().map(|tracked| &tracked.state);
        let last_emitted_detail_length = tracked
            .as_ref()
            .and_then(|tracked| tracked.last_emitted_detail_length);
        let merged = merge_tool_call_state(previous, update);
        let decision = decide_tool_call_update_emission(&AcpToolCallEmitDecisionInput {
            previous,
            next: &merged,
            update: Some(update),
            last_emitted_detail_length,
            skipped_since_emit: tracked
                .as_ref()
                .map_or(0, |tracked| tracked.skipped_since_emit),
        });
        if !matches!(
            merged.status,
            Some(AcpToolCallStatus::Completed | AcpToolCallStatus::Failed)
        ) {
            self.tool_calls.insert(
                merged.tool_call_id.clone(),
                AcpToolCallTrackedState {
                    last_emitted_detail_length: if decision.emit {
                        Some(tool_call_progress_length(&merged))
                    } else {
                        last_emitted_detail_length
                    },
                    state: merged.clone(),
                    skipped_since_emit: decision.skipped_since_emit,
                },
            );
        }
        if !decision.emit {
            return;
        }
        if !self.shown_tool_call_ids.contains(&merged.tool_call_id) {
            self.shown_tool_call_ids
                .push_back(merged.tool_call_id.clone());
            if self.shown_tool_call_ids.len() > MAX_SHOWN_TOOL_CALL_IDS {
                self.shown_tool_call_ids.pop_front();
            }
            if !active {
                events.extend(self.close_active_assistant_segment());
            }
        }
        events.push(AcpParsedSessionEvent::ToolCallUpdated {
            tool_call: merged,
            raw_payload,
        });
    }

    fn ensure_active_assistant_segment(
        &mut self,
        session_id: &str,
        events: &mut Vec<AcpParsedSessionEvent>,
    ) -> String {
        if let Some(item_id) = &self.assistant_segment.active_item_id {
            return item_id.clone();
        }
        let item_id = assistant_item_id(
            session_id,
            &self.assistant_item_runtime_id,
            self.assistant_segment.next_segment_index,
        );
        self.assistant_segment.next_segment_index += 1;
        self.assistant_segment.active_item_id = Some(item_id.clone());
        events.push(AcpParsedSessionEvent::AssistantItemStarted {
            item_id: item_id.clone(),
        });
        item_id
    }
}

/// `isStartupMetadataUpdate`. `params` is a normalized `SessionNotification`.
pub fn is_startup_metadata_update(params: &Value) -> bool {
    matches!(
        params["update"]["sessionUpdate"].as_str(),
        Some("current_mode_update" | "config_option_update" | "available_commands_update")
    )
}

/// `updateModeState`. A mode the agent does not list changes nothing.
pub fn update_mode_state(mode_state: &mut AcpSessionModeState, next_mode_id: &str) {
    let normalized = js_trim(next_mode_id);
    if !normalized.is_empty()
        && mode_state
            .available_modes
            .iter()
            .any(|mode| mode.id == normalized)
    {
        mode_state.current_mode_id = normalized.to_owned();
    }
}

fn assistant_item_id(session_id: &str, runtime_id: &str, segment_index: u64) -> String {
    format!("assistant:{session_id}:runtime:{runtime_id}:segment:{segment_index}")
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn update(update: Value) -> Value {
        json!({ "sessionId": "mock-session-1", "update": update })
    }

    fn text(text: &str) -> Value {
        update(json!({
            "sessionUpdate": "agent_message_chunk",
            "content": { "type": "text", "text": text },
        }))
    }

    fn tool(id: &str, status: &str) -> Value {
        update(json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": id,
            "title": "Terminal",
            "kind": "execute",
            "status": status,
        }))
    }

    fn run(state: &mut AcpSessionUpdateState, updates: &[Value]) -> Vec<AcpParsedSessionEvent> {
        updates
            .iter()
            .flat_map(|update| state.handle_session_update(update))
            .collect()
    }

    fn tags(events: &[AcpParsedSessionEvent]) -> Vec<String> {
        events
            .iter()
            .map(|event| event.to_json()["_tag"].as_str().unwrap().to_owned())
            .collect()
    }

    fn item_ids(events: &[AcpParsedSessionEvent]) -> Vec<String> {
        events
            .iter()
            .filter_map(|event| event.to_json()["itemId"].as_str().map(str::to_owned))
            .collect()
    }

    fn mode_option(current: &str) -> Value {
        json!({
            "id": "mode",
            "name": "Mode",
            "category": "mode",
            "type": "select",
            "currentValue": current,
            "options": [
                { "value": "ask", "name": "Ask" },
                { "value": "code", "name": "Code" },
            ],
        })
    }

    fn model_option() -> Value {
        json!({
            "id": "model",
            "name": "Model",
            "category": "model",
            "type": "select",
            "currentValue": "default",
            "options": [{ "value": "default", "name": "Default" }],
        })
    }

    // apps/server/src/provider/acp/AcpJsonRpcConnection.test.ts:841
    #[test]
    fn keeps_assistant_item_ids_unique_when_a_provider_session_restarts() {
        let first = run(&mut AcpSessionUpdateState::new("run-1"), &[text("hello")]);
        let second = run(&mut AcpSessionUpdateState::new("run-2"), &[text("hello")]);
        assert_eq!(
            first[0],
            AcpParsedSessionEvent::AssistantItemStarted {
                item_id: "assistant:mock-session-1:runtime:run-1:segment:0".to_owned(),
            }
        );
        assert_ne!(item_ids(&first)[0], item_ids(&second)[0]);
    }

    // apps/server/src/provider/acp/AcpJsonRpcConnection.test.ts:922, updates from
    // apps/server/scripts/acp-mock-agent.ts (emitInterleavedAssistantToolCalls)
    #[test]
    fn segments_assistant_text_around_acp_tool_calls() {
        let message = |text: &str| {
            update(json!({
                "sessionUpdate": "agent_message_chunk",
                "messageId": "mock-agent-message",
                "content": { "type": "text", "text": text },
            }))
        };
        let events = run(
            &mut AcpSessionUpdateState::new("run"),
            &[
                message("before tool"),
                update(json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "tool-call-1",
                    "title": "Terminal",
                    "kind": "execute",
                    "status": "pending",
                    "rawInput": { "command": ["echo", "hello"] },
                })),
                update(json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "tool-call-1",
                    "status": "completed",
                    "rawOutput": { "exitCode": 0, "stdout": "hello", "stderr": "" },
                })),
                message("after tool"),
            ],
        );
        assert_eq!(
            tags(&events),
            [
                "AssistantItemStarted",
                "ContentDelta",
                "AssistantItemCompleted",
                "ToolCallUpdated",
                "ToolCallUpdated",
                "AssistantItemStarted",
                "ContentDelta",
            ]
        );
        let first = "assistant:mock-session-1:runtime:run:segment:0";
        let second = "assistant:mock-session-1:runtime:run:segment:1";
        assert_eq!(item_ids(&events), [first, first, first, second, second]);
        assert_eq!(events[1].to_json()["messageId"], "mock-agent-message");
    }

    // apps/server/src/provider/acp/AcpJsonRpcConnection.test.ts:983, updates from
    // apps/server/scripts/acp-mock-agent.ts (emitBackgroundToolDuringAnswer)
    #[test]
    fn keeps_one_answer_when_an_earlier_tool_reports_progress_mid_stream() {
        let progress = |status: &str, stdout: &str| {
            update(json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "background-1",
                "status": status,
                "rawOutput": { "stdout": stdout },
            }))
        };
        let mut state = AcpSessionUpdateState::new("run");
        let mut events = run(
            &mut state,
            &[
                update(json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "background-1",
                    "title": "Terminal",
                    "kind": "execute",
                    "status": "in_progress",
                    "rawInput": { "command": "sleep 3 && echo done" },
                })),
                text("| a | b |\n|---|---|\n| 1 "),
                progress("in_progress", "."),
                text("| x |\n"),
                progress("completed", "done"),
                text("| 2 | y |\n"),
                progress("completed", "done"),
                text("| 3 | z |"),
            ],
        );
        events.extend(state.close_active_assistant_segment());
        assert_eq!(
            tags(&events),
            [
                "ToolCallUpdated",
                "AssistantItemStarted",
                "ContentDelta",
                "ContentDelta",
                "ToolCallUpdated",
                "ContentDelta",
                "ToolCallUpdated",
                "ContentDelta",
                "AssistantItemCompleted",
            ]
        );
        let mut ids = item_ids(&events);
        ids.dedup();
        assert_eq!(ids.len(), 1);
    }

    // apps/server/src/provider/acp/AcpJsonRpcConnection.test.ts:1029, updates from
    // apps/server/scripts/acp-mock-agent.ts (emitGenericToolPlaceholders)
    #[test]
    fn emits_status_only_tool_updates_through_completion() {
        let status = |status: &str| {
            json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "tool-call-generic-1",
                "status": status,
            })
        };
        let mut pending = status("pending");
        pending["title"] = json!("Read File");
        pending["kind"] = json!("read");
        pending["rawInput"] = json!({});
        let mut completed = status("completed");
        completed["rawOutput"] = json!({ "content": "package.json\n" });
        let mut state = AcpSessionUpdateState::new("run");
        let events = run(
            &mut state,
            &[
                update(pending),
                update(status("in_progress")),
                update(completed),
            ],
        );
        let tool_calls: Vec<Value> = events
            .iter()
            .map(|event| event.to_json()["toolCall"].clone())
            .collect();
        let statuses: Vec<&Value> = tool_calls.iter().map(|call| &call["status"]).collect();
        assert_eq!(statuses, ["pending", "inProgress", "completed"]);
        assert!(tool_calls.iter().all(|call| call["title"] == "Read file"));
        assert!(state.tool_calls.is_empty());
    }

    #[test]
    fn blank_text_opens_no_segment_but_stays_inside_an_open_one() {
        let mut state = AcpSessionUpdateState::new("run");
        assert_eq!(run(&mut state, &[text(" \n")]), []);
        assert_eq!(state.assistant_segment, AcpAssistantSegmentState::default());
        let events = run(&mut state, &[text("a"), text("\n\n"), text("b")]);
        assert_eq!(
            tags(&events),
            [
                "AssistantItemStarted",
                "ContentDelta",
                "ContentDelta",
                "ContentDelta"
            ]
        );
        assert_eq!(events[2].to_json()["text"], "\n\n");
    }

    #[test]
    fn closes_a_segment_only_once() {
        let mut state = AcpSessionUpdateState::new("run");
        assert_eq!(state.close_active_assistant_segment(), None);
        run(&mut state, &[text("a")]);
        assert_eq!(
            state.close_active_assistant_segment(),
            Some(AcpParsedSessionEvent::AssistantItemCompleted {
                item_id: "assistant:mock-session-1:runtime:run:segment:0".to_owned(),
            })
        );
        assert_eq!(state.close_active_assistant_segment(), None);
        assert_eq!(state.assistant_segment.next_segment_index, 1);
    }

    #[test]
    fn a_skipped_update_is_counted_and_keeps_the_emitted_length() {
        let output = |stdout: &str| {
            update(json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "call",
                "status": "in_progress",
                "rawOutput": { "stdout": stdout },
            }))
        };
        let mut state = AcpSessionUpdateState::new("run");
        run(&mut state, &[tool("call", "in_progress")]);
        let emitted = state.tool_calls["call"].last_emitted_detail_length;
        assert_eq!(run(&mut state, &[output("."), output("..")]), []);
        let tracked = &state.tool_calls["call"];
        assert_eq!(tracked.skipped_since_emit, 2);
        assert_eq!(tracked.last_emitted_detail_length, emitted);
        assert_eq!(tracked.state.data["rawOutput"]["stdout"], "..");

        let events = run(&mut state, &[output(&"x".repeat(1000))]);
        assert_eq!(tags(&events), ["ToolCallUpdated"]);
        assert_eq!(state.tool_calls["call"].skipped_since_emit, 0);
    }

    #[test]
    fn forgets_the_oldest_shown_tool_call_after_256() {
        let mut state = AcpSessionUpdateState::new("run");
        let calls: Vec<Value> = (0..MAX_SHOWN_TOOL_CALL_IDS)
            .map(|index| tool(&format!("call-{index}"), "completed"))
            .collect();
        run(&mut state, &calls);
        run(&mut state, &[text("answer")]);
        assert_eq!(
            tags(&run(&mut state, &[tool("call-0", "completed")])),
            ["ToolCallUpdated"]
        );
        assert_eq!(
            tags(&run(&mut state, &[tool("one-more", "completed")])),
            ["AssistantItemCompleted", "ToolCallUpdated"]
        );
        assert_eq!(state.shown_tool_call_ids.len(), MAX_SHOWN_TOOL_CALL_IDS);
        run(&mut state, &[text("answer")]);
        assert_eq!(
            tags(&run(&mut state, &[tool("call-0", "completed")])),
            ["AssistantItemCompleted", "ToolCallUpdated"]
        );
    }

    #[test]
    fn a_config_update_sets_the_options_and_the_mode_state() {
        let mut state = AcpSessionUpdateState::new("run");
        let events = run(
            &mut state,
            &[update(json!({
                "sessionUpdate": "config_option_update",
                "configOptions": [model_option(), mode_option("code")],
            }))],
        );
        assert_eq!(tags(&events), ["ModeChanged", "ConfigOptionsUpdated"]);
        assert_eq!(
            *state.config_options,
            vec![model_option(), mode_option("code")]
        );
        assert_eq!(state.mode_state.as_ref().unwrap().current_mode_id, "code");

        run(
            &mut state,
            &[update(json!({
                "sessionUpdate": "config_option_update",
                "configOptions": [model_option()],
            }))],
        );
        assert_eq!(*state.config_options, vec![model_option()]);
        assert_eq!(state.mode_state.as_ref().unwrap().current_mode_id, "code");
    }

    #[test]
    fn a_mode_only_update_refreshes_the_mode_config_option() {
        let mode = |id: &str| {
            update(json!({
                "sessionUpdate": "current_mode_update",
                "currentModeId": id,
            }))
        };
        let mut state = AcpSessionUpdateState::new("run");
        run(
            &mut state,
            &[update(json!({
                "sessionUpdate": "config_option_update",
                "configOptions": [model_option(), mode_option("ask")],
            }))],
        );
        assert_eq!(
            run(&mut state, &[mode(" code ")]),
            [AcpParsedSessionEvent::ModeChanged {
                mode_id: "code".to_owned()
            }]
        );
        assert_eq!(state.mode_state.as_ref().unwrap().current_mode_id, "code");
        assert_eq!(
            *state.config_options,
            vec![model_option(), mode_option("code")]
        );

        let before = Arc::clone(&state.config_options);
        run(&mut state, &[mode("code")]);
        assert_eq!(run(&mut state, &[mode("  ")]), []);
        assert!(Arc::ptr_eq(&before, &state.config_options));
    }

    #[test]
    fn an_unlisted_mode_keeps_the_mode_state() {
        let mut mode_state =
            parse_session_mode_state(&json!({ "configOptions": [mode_option("ask")] })).unwrap();
        update_mode_state(&mut mode_state, "other");
        update_mode_state(&mut mode_state, " ");
        assert_eq!(mode_state.current_mode_id, "ask");
        update_mode_state(&mut mode_state, " code ");
        assert_eq!(mode_state.current_mode_id, "code");
    }

    #[test]
    fn other_events_pass_through() {
        let mut state = AcpSessionUpdateState::new("run");
        let events = run(
            &mut state,
            &[update(json!({
                "sessionUpdate": "agent_thought_chunk",
                "content": { "type": "text", "text": "hm" },
            }))],
        );
        assert_eq!(tags(&events), ["ThoughtDelta"]);
        assert_eq!(state.assistant_segment, AcpAssistantSegmentState::default());
    }

    #[test]
    fn formats_config_option_values_as_json() {
        assert_eq!(format_config_option_value(&json!(true)), "true");
        assert_eq!(format_config_option_value(&json!("a\"b")), r#""a\"b""#);
    }
}

use serde_json::{Map, Value, json};

use crate::acp_content::{acp_content_block_display_text, bounded_content_metadata, utf16_prefix};
use crate::acp_session_config::parse_session_mode_state;
use crate::acp_tool_call::{AcpToolCallState, make_tool_call_state, parse_typed_tool_call_state};
use crate::acp_tool_fields::normalize_plan_step_status;
use crate::acp_tool_output::bound_tool_call_raw_output;
use crate::tool_activity::js_trim;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpPlanStep {
    pub step: String,
    /// "pending", "inProgress", "completed" or "cancelled".
    pub status: &'static str,
}

/// `AcpPlanUpdate`. JSON: `{"nativePlanId", "kind", ...}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcpPlanUpdate {
    Items {
        native_plan_id: String,
        plan: Vec<AcpPlanStep>,
    },
    Markdown {
        native_plan_id: String,
        markdown: String,
    },
    File {
        native_plan_id: String,
        uri: String,
    },
    Unknown {
        native_plan_id: String,
        content_type: String,
    },
    Removed {
        native_plan_id: String,
    },
}

impl AcpPlanUpdate {
    pub fn to_json(&self) -> Value {
        let mut map = Map::new();
        match self {
            Self::Items {
                native_plan_id,
                plan,
            } => {
                map.insert(
                    "nativePlanId".to_owned(),
                    Value::String(native_plan_id.clone()),
                );
                map.insert("kind".to_owned(), Value::String("items".to_owned()));
                let steps = plan
                    .iter()
                    .map(|step| {
                        let mut entry = Map::new();
                        entry.insert("step".to_owned(), Value::String(step.step.clone()));
                        entry.insert("status".to_owned(), Value::String(step.status.to_owned()));
                        Value::Object(entry)
                    })
                    .collect();
                map.insert("plan".to_owned(), Value::Array(steps));
            }
            Self::Markdown {
                native_plan_id,
                markdown,
            } => {
                map.insert(
                    "nativePlanId".to_owned(),
                    Value::String(native_plan_id.clone()),
                );
                map.insert("kind".to_owned(), Value::String("markdown".to_owned()));
                map.insert("markdown".to_owned(), Value::String(markdown.clone()));
            }
            Self::File {
                native_plan_id,
                uri,
            } => {
                map.insert(
                    "nativePlanId".to_owned(),
                    Value::String(native_plan_id.clone()),
                );
                map.insert("kind".to_owned(), Value::String("file".to_owned()));
                map.insert("uri".to_owned(), Value::String(uri.clone()));
            }
            Self::Unknown {
                native_plan_id,
                content_type,
            } => {
                map.insert(
                    "nativePlanId".to_owned(),
                    Value::String(native_plan_id.clone()),
                );
                map.insert("kind".to_owned(), Value::String("unknown".to_owned()));
                map.insert(
                    "contentType".to_owned(),
                    Value::String(content_type.clone()),
                );
            }
            Self::Removed { native_plan_id } => {
                map.insert(
                    "nativePlanId".to_owned(),
                    Value::String(native_plan_id.clone()),
                );
                map.insert("kind".to_owned(), Value::String("removed".to_owned()));
            }
        }
        Value::Object(map)
    }
}

/// `AcpParsedSessionEvent`. `raw_payload` is the TS `rawPayload`.
#[derive(Debug, Clone, PartialEq)]
pub enum AcpParsedSessionEvent {
    ModeChanged {
        mode_id: String,
    },
    AvailableCommandsUpdated {
        available_commands: Value,
        raw_payload: Value,
    },
    ConfigOptionsUpdated {
        config_options: Value,
        raw_payload: Value,
    },
    AssistantItemStarted {
        item_id: String,
    },
    AssistantItemCompleted {
        item_id: String,
    },
    PlanUpdated {
        payload: AcpPlanUpdate,
        raw_payload: Value,
    },
    ToolCallUpdated {
        tool_call: AcpToolCallState,
        raw_payload: Value,
    },
    ContentDelta {
        item_id: Option<String>,
        message_id: Option<String>,
        text: String,
        raw_payload: Value,
    },
    ThoughtDelta {
        text: String,
        raw_payload: Value,
    },
    /// `usage` is a `ThreadTokenUsageSnapshot`: `{"usedTokens", "maxTokens"?, "cost"?}`.
    UsageUpdated {
        usage: Value,
        raw_payload: Value,
    },
    /// `metadata` is an `OrchestrationV2ProviderThreadNativeMetadata`: `{"title"?, "updatedAt"?}`.
    SessionInfoUpdated {
        metadata: Value,
        raw_payload: Value,
    },
    NoticeReceived {
        severity: String,
        title: String,
        description: Option<String>,
        raw_payload: Value,
    },
    UnknownUpdate {
        update_type: String,
        raw_payload: Value,
    },
}

impl AcpParsedSessionEvent {
    /// The TS object: `{"_tag": "<VariantName>", ...}` with the TS key names, in the order of the
    /// TS type, `None` fields left out, `toolCall` from `AcpToolCallState::to_json`.
    pub fn to_json(&self) -> Value {
        let mut map = Map::new();
        match self {
            Self::ModeChanged { mode_id } => {
                map.insert("_tag".to_owned(), Value::String("ModeChanged".to_owned()));
                map.insert("modeId".to_owned(), Value::String(mode_id.clone()));
            }
            Self::AvailableCommandsUpdated {
                available_commands,
                raw_payload,
            } => {
                map.insert(
                    "_tag".to_owned(),
                    Value::String("AvailableCommandsUpdated".to_owned()),
                );
                map.insert("availableCommands".to_owned(), available_commands.clone());
                map.insert("rawPayload".to_owned(), raw_payload.clone());
            }
            Self::ConfigOptionsUpdated {
                config_options,
                raw_payload,
            } => {
                map.insert(
                    "_tag".to_owned(),
                    Value::String("ConfigOptionsUpdated".to_owned()),
                );
                map.insert("configOptions".to_owned(), config_options.clone());
                map.insert("rawPayload".to_owned(), raw_payload.clone());
            }
            Self::AssistantItemStarted { item_id } => {
                map.insert(
                    "_tag".to_owned(),
                    Value::String("AssistantItemStarted".to_owned()),
                );
                map.insert("itemId".to_owned(), Value::String(item_id.clone()));
            }
            Self::AssistantItemCompleted { item_id } => {
                map.insert(
                    "_tag".to_owned(),
                    Value::String("AssistantItemCompleted".to_owned()),
                );
                map.insert("itemId".to_owned(), Value::String(item_id.clone()));
            }
            Self::PlanUpdated {
                payload,
                raw_payload,
            } => {
                map.insert("_tag".to_owned(), Value::String("PlanUpdated".to_owned()));
                map.insert("payload".to_owned(), payload.to_json());
                map.insert("rawPayload".to_owned(), raw_payload.clone());
            }
            Self::ToolCallUpdated {
                tool_call,
                raw_payload,
            } => {
                map.insert(
                    "_tag".to_owned(),
                    Value::String("ToolCallUpdated".to_owned()),
                );
                map.insert("toolCall".to_owned(), tool_call.to_json());
                map.insert("rawPayload".to_owned(), raw_payload.clone());
            }
            Self::ContentDelta {
                item_id,
                message_id,
                text,
                raw_payload,
            } => {
                map.insert("_tag".to_owned(), Value::String("ContentDelta".to_owned()));
                if let Some(item_id) = item_id {
                    map.insert("itemId".to_owned(), Value::String(item_id.clone()));
                }
                if let Some(message_id) = message_id {
                    map.insert("messageId".to_owned(), Value::String(message_id.clone()));
                }
                map.insert("text".to_owned(), Value::String(text.clone()));
                map.insert("rawPayload".to_owned(), raw_payload.clone());
            }
            Self::ThoughtDelta { text, raw_payload } => {
                map.insert("_tag".to_owned(), Value::String("ThoughtDelta".to_owned()));
                map.insert("text".to_owned(), Value::String(text.clone()));
                map.insert("rawPayload".to_owned(), raw_payload.clone());
            }
            Self::UsageUpdated { usage, raw_payload } => {
                map.insert("_tag".to_owned(), Value::String("UsageUpdated".to_owned()));
                map.insert("usage".to_owned(), usage.clone());
                map.insert("rawPayload".to_owned(), raw_payload.clone());
            }
            Self::SessionInfoUpdated {
                metadata,
                raw_payload,
            } => {
                map.insert(
                    "_tag".to_owned(),
                    Value::String("SessionInfoUpdated".to_owned()),
                );
                map.insert("metadata".to_owned(), metadata.clone());
                map.insert("rawPayload".to_owned(), raw_payload.clone());
            }
            Self::NoticeReceived {
                severity,
                title,
                description,
                raw_payload,
            } => {
                map.insert(
                    "_tag".to_owned(),
                    Value::String("NoticeReceived".to_owned()),
                );
                map.insert("severity".to_owned(), Value::String(severity.clone()));
                map.insert("title".to_owned(), Value::String(title.clone()));
                if let Some(description) = description {
                    map.insert("description".to_owned(), Value::String(description.clone()));
                }
                map.insert("rawPayload".to_owned(), raw_payload.clone());
            }
            Self::UnknownUpdate {
                update_type,
                raw_payload,
            } => {
                map.insert("_tag".to_owned(), Value::String("UnknownUpdate".to_owned()));
                map.insert("updateType".to_owned(), Value::String(update_type.clone()));
                map.insert("rawPayload".to_owned(), raw_payload.clone());
            }
        }
        Value::Object(map)
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ParsedSessionUpdate {
    pub mode_id: Option<String>,
    pub events: Vec<AcpParsedSessionEvent>,
}

impl ParsedSessionUpdate {
    /// `{"modeId"?: .., "events": [..]}`.
    pub fn to_json(&self) -> Value {
        let mut map = Map::new();
        if let Some(mode_id) = &self.mode_id {
            map.insert("modeId".to_owned(), Value::String(mode_id.clone()));
        }
        map.insert(
            "events".to_owned(),
            Value::Array(
                self.events
                    .iter()
                    .map(AcpParsedSessionEvent::to_json)
                    .collect(),
            ),
        );
        Value::Object(map)
    }
}

/// `params` is one normalized `SessionNotification`; `update` is `params["update"]`.
pub fn bound_tool_call_raw_payload(
    params: &Value,
    update: &Value,
    tool_call: &AcpToolCallState,
) -> Value {
    let content_bounded = matches!(update.get("content"), Some(Value::Array(_)));
    let raw_output_bounded = update
        .get("rawOutput")
        .is_some_and(|value| bound_tool_call_raw_output(value).is_some());
    if !content_bounded && !raw_output_bounded {
        return params.clone();
    }
    let mut payload = params.clone();
    if let Some(payload_object) = payload.as_object_mut()
        && let Some(Value::Object(update_object)) = payload_object.get_mut("update")
    {
        if content_bounded && let Some(content) = tool_call.data.get("content") {
            update_object.insert("content".to_owned(), content.clone());
        }
        if raw_output_bounded && let Some(raw_output) = tool_call.data.get("rawOutput") {
            update_object.insert("rawOutput".to_owned(), raw_output.clone());
        }
    }
    payload
}

fn plan_steps(entries: &[Value]) -> Vec<AcpPlanStep> {
    entries
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let content = entry
                .get("content")
                .and_then(Value::as_str)
                .map_or("", js_trim);
            let step = if content.is_empty() {
                format!("Step {}", index + 1)
            } else {
                content.to_owned()
            };
            let null = Value::Null;
            let status = normalize_plan_step_status(entry.get("status").unwrap_or(&null));
            AcpPlanStep { step, status }
        })
        .collect()
}

fn plan_update_payload(update: &Value) -> Option<AcpPlanUpdate> {
    let plan = update.get("plan").unwrap_or(&Value::Null);
    let native_plan_id = plan
        .get("planId")
        .and_then(Value::as_str)
        .map_or("", js_trim);
    if native_plan_id.is_empty() {
        return None;
    }
    let native_plan_id = native_plan_id.to_owned();
    let plan_type = plan.get("type").and_then(Value::as_str);
    if plan_type == Some("items")
        && let Some(entries) = plan.get("entries").and_then(Value::as_array)
    {
        let mut steps = Vec::new();
        for (index, entry) in entries.iter().enumerate() {
            let Some(entry_object) = entry.as_object() else {
                continue;
            };
            let Some(content) = entry_object.get("content").and_then(Value::as_str) else {
                continue;
            };
            let trimmed = js_trim(content);
            let step = if trimmed.is_empty() {
                format!("Step {}", index + 1)
            } else {
                trimmed.to_owned()
            };
            let status_text = entry_object
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("pending");
            let status = normalize_plan_step_status(&Value::String(status_text.to_owned()));
            steps.push(AcpPlanStep { step, status });
        }
        return Some(AcpPlanUpdate::Items {
            native_plan_id,
            plan: steps,
        });
    }
    if plan_type == Some("markdown")
        && let Some(markdown) = plan.get("content").and_then(Value::as_str)
    {
        return Some(AcpPlanUpdate::Markdown {
            native_plan_id,
            markdown: markdown.to_owned(),
        });
    }
    if plan_type == Some("file")
        && let Some(uri) = plan.get("uri").and_then(Value::as_str)
    {
        return Some(AcpPlanUpdate::File {
            native_plan_id,
            uri: uri.to_owned(),
        });
    }
    Some(AcpPlanUpdate::Unknown {
        native_plan_id,
        content_type: plan_type.unwrap_or("").to_owned(),
    })
}

fn compaction_summary(update: &Value) -> String {
    let entries = match update.get("summary") {
        Some(Value::Array(entries)) => entries.as_slice(),
        _ => return String::new(),
    };
    entries
        .iter()
        .filter_map(acp_content_block_display_text)
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn compact_tool_call(
    update: &Value,
    status: &str,
    raw_output: Option<Value>,
) -> Option<AcpToolCallState> {
    let compaction_id = update
        .get("compactionId")
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut input = Map::new();
    input.insert(
        "toolCallId".to_owned(),
        Value::String(format!("acp-compaction:{compaction_id}")),
    );
    input.insert(
        "title".to_owned(),
        Value::String("Compact context".to_owned()),
    );
    input.insert("kind".to_owned(), Value::String("think".to_owned()));
    input.insert("status".to_owned(), Value::String(status.to_owned()));
    if let Some(raw_output) = raw_output {
        input.insert("rawOutput".to_owned(), raw_output);
    }
    if let Some(meta) = update.get("_meta") {
        input.insert("_meta".to_owned(), meta.clone());
    }
    make_tool_call_state(&input, None)
}

/// `params` is one normalized `SessionNotification`; `update` is `params["update"]`.
pub fn parse_session_update_event(params: &Value) -> ParsedSessionUpdate {
    let null = Value::Null;
    let update = params.get("update").unwrap_or(&null);
    let update_type = update.get("sessionUpdate").and_then(Value::as_str);
    let mut events = Vec::new();
    let mut mode_id: Option<String> = None;

    match update_type {
        Some("config_option_update") => {
            let config_options = update.get("configOptions").cloned().unwrap_or(Value::Null);
            let response = json!({"configOptions": config_options.clone()});
            if let Some(modes) = parse_session_mode_state(&response) {
                mode_id = Some(modes.current_mode_id.clone());
                events.push(AcpParsedSessionEvent::ModeChanged {
                    mode_id: modes.current_mode_id,
                });
            }
            events.push(AcpParsedSessionEvent::ConfigOptionsUpdated {
                config_options,
                raw_payload: params.clone(),
            });
        }
        Some("available_commands_update") => {
            events.push(AcpParsedSessionEvent::AvailableCommandsUpdated {
                available_commands: update
                    .get("availableCommands")
                    .cloned()
                    .unwrap_or(Value::Null),
                raw_payload: params.clone(),
            });
        }
        Some("current_mode_update") => {
            let trimmed = update
                .get("currentModeId")
                .and_then(Value::as_str)
                .map_or("", js_trim)
                .to_owned();
            mode_id = Some(trimmed.clone());
            if !trimmed.is_empty() {
                events.push(AcpParsedSessionEvent::ModeChanged { mode_id: trimmed });
            }
        }
        Some("plan") => {
            let entries = update
                .get("entries")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            events.push(AcpParsedSessionEvent::PlanUpdated {
                payload: AcpPlanUpdate::Items {
                    native_plan_id: "legacy".to_owned(),
                    plan: plan_steps(entries),
                },
                raw_payload: params.clone(),
            });
        }
        Some("plan_update") => {
            if let Some(payload) = plan_update_payload(update) {
                events.push(AcpParsedSessionEvent::PlanUpdated {
                    payload,
                    raw_payload: params.clone(),
                });
            }
        }
        Some("plan_removed") => {
            let native_plan_id = update
                .get("planId")
                .and_then(Value::as_str)
                .map_or("", js_trim);
            if !native_plan_id.is_empty() {
                events.push(AcpParsedSessionEvent::PlanUpdated {
                    payload: AcpPlanUpdate::Removed {
                        native_plan_id: native_plan_id.to_owned(),
                    },
                    raw_payload: params.clone(),
                });
            }
        }
        Some("tool_call") => {
            if let Some(map) = update.as_object()
                && let Some(tool_call) = parse_typed_tool_call_state(map, Some("pending"))
            {
                let raw_payload = bound_tool_call_raw_payload(params, update, &tool_call);
                events.push(AcpParsedSessionEvent::ToolCallUpdated {
                    tool_call,
                    raw_payload,
                });
            }
        }
        Some("tool_call_update") => {
            if let Some(map) = update.as_object()
                && let Some(tool_call) = parse_typed_tool_call_state(map, None)
            {
                let raw_payload = bound_tool_call_raw_payload(params, update, &tool_call);
                events.push(AcpParsedSessionEvent::ToolCallUpdated {
                    tool_call,
                    raw_payload,
                });
            }
        }
        Some("agent_message_chunk") => {
            let text = acp_content_block_display_text(update.get("content").unwrap_or(&null));
            if let Some(text) = text.filter(|text| !text.is_empty()) {
                let message_id = update
                    .get("messageId")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                    .map(str::to_owned);
                events.push(AcpParsedSessionEvent::ContentDelta {
                    item_id: None,
                    message_id,
                    text,
                    raw_payload: params.clone(),
                });
            }
        }
        Some("agent_thought_chunk") => {
            let content = update.get("content").unwrap_or(&null);
            if content.get("type").and_then(Value::as_str) == Some("text")
                && let Some(text) = content.get("text").and_then(Value::as_str)
                && !text.is_empty()
            {
                events.push(AcpParsedSessionEvent::ThoughtDelta {
                    text: text.to_owned(),
                    raw_payload: params.clone(),
                });
            }
        }
        Some("compaction_update") => {
            let summary = compaction_summary(update);
            let status = match update.get("status").and_then(Value::as_str) {
                Some("completed") => "completed",
                Some("failed") | Some("cancelled") => "failed",
                _ => "inProgress",
            };
            let raw_output = update.get("summary").map(|_| {
                if summary.is_empty() {
                    Value::Null
                } else {
                    Value::String(summary.clone())
                }
            });
            if let Some(mut tool_call) = compact_tool_call(update, status, raw_output) {
                if let Some(error) = update.get("error") {
                    tool_call
                        .data
                        .insert("compactionError".to_owned(), error.clone());
                }
                events.push(AcpParsedSessionEvent::ToolCallUpdated {
                    tool_call,
                    raw_payload: params.clone(),
                });
            }
        }
        Some("compaction_summary_chunk") => {
            let text = acp_content_block_display_text(update.get("content").unwrap_or(&null));
            if let Some(tool_call) =
                compact_tool_call(update, "inProgress", text.map(Value::String))
            {
                events.push(AcpParsedSessionEvent::ToolCallUpdated {
                    tool_call,
                    raw_payload: params.clone(),
                });
            }
        }
        Some("usage_update") => {
            let mut usage = Map::new();
            usage.insert(
                "usedTokens".to_owned(),
                update.get("used").cloned().unwrap_or(Value::Null),
            );
            if let Some(size) = update.get("size")
                && size.as_f64().is_some_and(|value| value > 0.0)
            {
                usage.insert("maxTokens".to_owned(), size.clone());
            }
            if let Some(cost) = update.get("cost").and_then(Value::as_object) {
                let currency = cost
                    .get("currency")
                    .and_then(Value::as_str)
                    .map_or("", js_trim);
                let currency = utf16_prefix(currency, 32);
                if !currency.is_empty() {
                    let mut cost_value = Map::new();
                    cost_value.insert(
                        "amount".to_owned(),
                        cost.get("amount").cloned().unwrap_or(Value::Null),
                    );
                    cost_value.insert("currency".to_owned(), Value::String(currency.to_owned()));
                    usage.insert("cost".to_owned(), Value::Object(cost_value));
                }
            }
            events.push(AcpParsedSessionEvent::UsageUpdated {
                usage: Value::Object(usage),
                raw_payload: params.clone(),
            });
        }
        Some("session_info_update") => {
            let mut metadata = Map::new();
            match update.get("title") {
                Some(Value::Null) => {
                    metadata.insert("title".to_owned(), Value::Null);
                }
                Some(Value::String(title)) => {
                    let bounded = utf16_prefix(js_trim(title), 1024);
                    if !bounded.is_empty() {
                        metadata.insert("title".to_owned(), Value::String(bounded.to_owned()));
                    }
                }
                _ => {}
            }
            match update.get("updatedAt") {
                Some(Value::Null) => {
                    metadata.insert("updatedAt".to_owned(), Value::Null);
                }
                Some(Value::String(updated_at)) => {
                    let bounded = utf16_prefix(js_trim(updated_at), 128);
                    if !bounded.is_empty() {
                        metadata.insert("updatedAt".to_owned(), Value::String(bounded.to_owned()));
                    }
                }
                _ => {}
            }
            events.push(AcpParsedSessionEvent::SessionInfoUpdated {
                metadata: Value::Object(metadata),
                raw_payload: params.clone(),
            });
        }
        Some("notice") => {
            let title = update
                .get("title")
                .and_then(Value::as_str)
                .map_or("", js_trim);
            let title = utf16_prefix(title, 1024);
            if !title.is_empty() {
                let description = update
                    .get("description")
                    .and_then(Value::as_str)
                    .map(|value| utf16_prefix(js_trim(value), 4096).to_owned())
                    .filter(|value| !value.is_empty());
                let severity = bounded_content_metadata(update.get("severity"), 64);
                let severity = if severity.is_empty() {
                    "info".to_owned()
                } else {
                    severity
                };
                events.push(AcpParsedSessionEvent::NoticeReceived {
                    severity,
                    title: title.to_owned(),
                    description,
                    raw_payload: params.clone(),
                });
            }
        }
        Some("_t3_unknown") => {
            let update_type = bounded_content_metadata(update.get("originalSessionUpdate"), 128);
            let update_type = if update_type.is_empty() {
                "unknown".to_owned()
            } else {
                update_type
            };
            events.push(AcpParsedSessionEvent::UnknownUpdate {
                update_type,
                raw_payload: params.clone(),
            });
        }
        _ => {}
    }

    ParsedSessionUpdate { mode_id, events }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;
    use crate::acp_tool_call::merge_tool_call_state;

    fn params(update: Value) -> Value {
        json!({"sessionId": "session-1", "update": update})
    }

    fn p(update: Value) -> String {
        serde_json::to_string(&parse_session_update_event(&params(update)).to_json()).unwrap()
    }

    fn event_json(update: Value) -> Option<Value> {
        let parsed = parse_session_update_event(&params(update));
        parsed
            .events
            .into_iter()
            .next()
            .map(|event| event.to_json())
    }

    fn tool_call_of(update: Value) -> Option<AcpToolCallState> {
        let parsed = parse_session_update_event(&params(update));
        parsed.events.into_iter().find_map(|event| match event {
            AcpParsedSessionEvent::ToolCallUpdated { tool_call, .. } => Some(tool_call),
            _ => None,
        })
    }

    fn plan_payload(update: Value) -> Option<String> {
        let parsed = parse_session_update_event(&params(update));
        parsed.events.into_iter().find_map(|event| match event {
            AcpParsedSessionEvent::PlanUpdated { payload, .. } => {
                Some(serde_json::to_string(&payload.to_json()).unwrap())
            }
            _ => None,
        })
    }

    #[test]
    fn projects_tool_call_and_update() {
        let created = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "tool-1",
            "title": "Terminal",
            "kind": "execute",
            "status": "pending",
            "rawInput": {"executable": "bun", "args": ["run", "typecheck"]},
            "content": [{"type": "content", "content": {"type": "text", "text": "Running checks"}}],
        });
        assert_eq!(
            p(created),
            r#"{"events":[{"_tag":"ToolCallUpdated","toolCall":{"toolCallId":"tool-1","kind":"execute","title":"Ran command","status":"pending","command":"bun run typecheck","detail":"bun run typecheck","data":{"toolCallId":"tool-1","kind":"execute","title":"Terminal","command":"bun run typecheck","rawInput":{"executable":"bun","args":["run","typecheck"]},"content":[{"type":"content","content":{"type":"text","text":"Running checks"}}]}},"rawPayload":{"sessionId":"session-1","update":{"sessionUpdate":"tool_call","toolCallId":"tool-1","title":"Terminal","kind":"execute","status":"pending","rawInput":{"executable":"bun","args":["run","typecheck"]},"content":[{"type":"content","content":{"type":"text","text":"Running checks"}}]}}}]}"#
        );
        let update = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "tool-1",
            "status": "completed",
            "rawOutput": {"exitCode": 0},
        });
        assert_eq!(
            p(update),
            r#"{"events":[{"_tag":"ToolCallUpdated","toolCall":{"toolCallId":"tool-1","status":"completed","data":{"toolCallId":"tool-1","rawOutput":{"exitCode":0}}},"rawPayload":{"sessionId":"session-1","update":{"sessionUpdate":"tool_call_update","toolCallId":"tool-1","status":"completed","rawOutput":{"exitCode":0}}}}]}"#
        );
    }

    #[test]
    fn bounds_tool_call_raw_payload() {
        let stdout = "s".repeat(8001);
        let update = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "t",
            "content": [{"content": {"text": "hi", "type": "text", "annotations": null}, "type": "content", "_meta": {"a": 1}}],
            "rawOutput": {"stdout": stdout, "exitCode": 1},
            "_meta": {"m": 1},
        });
        let parsed = parse_session_update_event(&params(update));
        let event = parsed.events.into_iter().next().expect("event");
        let AcpParsedSessionEvent::ToolCallUpdated {
            tool_call,
            raw_payload,
        } = event
        else {
            return;
        };
        assert_eq!(tool_call.detail.as_deref(), Some("hi"));
        let keys: Vec<&str> = tool_call.data.keys().map(String::as_str).collect();
        assert_eq!(keys, vec!["toolCallId", "meta", "rawOutput", "content"]);
        let bounded = format!("[Earlier output truncated]\n\n{}", "s".repeat(8000));
        let expected = json!({
            "sessionId": "session-1",
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "t",
                "content": [{"type": "content", "content": {"type": "text", "text": "hi"}}],
                "rawOutput": {"stdout": bounded, "exitCode": 1},
                "_meta": {"m": 1},
            }
        });
        assert_eq!(
            serde_json::to_string(&raw_payload).unwrap(),
            serde_json::to_string(&expected).unwrap()
        );
    }

    #[test]
    fn tool_call_edge_cases() {
        assert_eq!(
            p(json!({"sessionUpdate": "tool_call", "toolCallId": "  "})),
            r#"{"events":[]}"#
        );
        assert_eq!(
            p(json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "t",
                "content": null,
                "rawOutput": "x",
            })),
            r#"{"events":[{"_tag":"ToolCallUpdated","toolCall":{"toolCallId":"t","status":"pending","data":{"toolCallId":"t","content":null,"rawOutput":"x"}},"rawPayload":{"sessionId":"session-1","update":{"sessionUpdate":"tool_call","toolCallId":"t","content":null,"rawOutput":"x"}}}]}"#
        );
    }

    #[test]
    fn bounds_large_tool_call_output() {
        let lines: Vec<String> = (0..2000)
            .map(|index| format!("line {index}: {}", "x".repeat(50)))
            .collect();
        let huge_text = lines.join("\n");
        let update = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "tool-1",
            "kind": "other",
            "status": "in_progress",
            "content": [{"type": "content", "content": {"type": "text", "text": huge_text}}],
        });
        let parsed = parse_session_update_event(&params(update));
        assert_eq!(parsed.events.len(), 1);
        let event = parsed.events.into_iter().next().expect("event");
        let AcpParsedSessionEvent::ToolCallUpdated {
            tool_call,
            raw_payload,
        } = event
        else {
            return;
        };
        let detail = tool_call.detail.expect("detail");
        assert_eq!(detail.encode_utf16().count(), 8028);
        assert!(detail.starts_with("[Earlier output truncated]"));
        assert!(detail.ends_with(&huge_text[huge_text.len() - 100..]));
        let raw_text = raw_payload["update"]["content"][0]["content"]["text"]
            .as_str()
            .expect("raw text");
        assert!(raw_text.encode_utf16().count() < 8100);

        let padded = format!("{}ok{}", " ".repeat(40_000), " ".repeat(40_000));
        let parsed = parse_session_update_event(&params(json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "tool-1",
            "content": [{"type": "content", "content": {"type": "text", "text": padded}}],
        })));
        let event = parsed.events.into_iter().next().expect("event");
        let AcpParsedSessionEvent::ToolCallUpdated {
            tool_call,
            raw_payload,
        } = event
        else {
            return;
        };
        assert_eq!(tool_call.detail.as_deref(), Some("ok"));
        assert_eq!(tool_call.data["content"][0]["content"]["text"], json!("ok"));
        assert_eq!(
            raw_payload["update"]["content"][0]["content"]["text"],
            json!("ok")
        );
    }

    #[test]
    fn plans_and_plan_updates() {
        assert_eq!(
            p(json!({
                "sessionUpdate": "plan",
                "entries": [
                    {"content": " Inspect state ", "priority": "high", "status": "completed"},
                    {"content": "", "priority": "medium", "status": "in_progress"},
                ],
            })),
            r#"{"events":[{"_tag":"PlanUpdated","payload":{"nativePlanId":"legacy","kind":"items","plan":[{"step":"Inspect state","status":"completed"},{"step":"Step 2","status":"inProgress"}]},"rawPayload":{"sessionId":"session-1","update":{"sessionUpdate":"plan","entries":[{"content":" Inspect state ","priority":"high","status":"completed"},{"content":"","priority":"medium","status":"in_progress"}]}}}]}"#
        );
        assert_eq!(
            plan_payload(json!({"sessionUpdate": "plan", "entries": []})).as_deref(),
            Some(r#"{"nativePlanId":"legacy","kind":"items","plan":[]}"#)
        );
        assert_eq!(
            plan_payload(json!({
                "sessionUpdate": "plan_update",
                "plan": {
                    "type": "items",
                    "planId": " plan-1 ",
                    "entries": [
                        {"content": " Inspect schema ", "priority": "high", "status": "completed"},
                        "bad",
                        {"content": 5},
                        {"content": "", "status": 7},
                        {"content": "Ship", "status": "in_progress"},
                    ],
                },
            }))
            .as_deref(),
            Some(
                r#"{"nativePlanId":"plan-1","kind":"items","plan":[{"step":"Inspect schema","status":"completed"},{"step":"Step 4","status":"pending"},{"step":"Ship","status":"inProgress"}]}"#
            )
        );
        assert_eq!(
            plan_payload(json!({
                "sessionUpdate": "plan_update",
                "plan": {"type": "markdown", "planId": "plan-markdown", "content": "# Ship it"},
            }))
            .as_deref(),
            Some(r##"{"nativePlanId":"plan-markdown","kind":"markdown","markdown":"# Ship it"}"##)
        );
        assert_eq!(
            plan_payload(json!({
                "sessionUpdate": "plan_update",
                "plan": {"type": "file", "planId": "plan-file", "uri": "file:///workspace/PLAN.md"},
            }))
            .as_deref(),
            Some(r#"{"nativePlanId":"plan-file","kind":"file","uri":"file:///workspace/PLAN.md"}"#)
        );
        assert_eq!(
            plan_payload(json!({
                "sessionUpdate": "plan_update",
                "plan": {"type": "diagram", "planId": "plan-future", "nodes": []},
            }))
            .as_deref(),
            Some(r#"{"nativePlanId":"plan-future","kind":"unknown","contentType":"diagram"}"#)
        );
        assert_eq!(
            plan_payload(json!({
                "sessionUpdate": "plan_update",
                "plan": {"type": "markdown", "planId": "p", "content": 5},
            }))
            .as_deref(),
            Some(r#"{"nativePlanId":"p","kind":"unknown","contentType":"markdown"}"#)
        );
        assert_eq!(
            p(json!({
                "sessionUpdate": "plan_update",
                "plan": {"type": "items", "planId": "  ", "entries": []},
            })),
            r#"{"events":[]}"#
        );
        assert_eq!(
            plan_payload(json!({"sessionUpdate": "plan_removed", "planId": "plan-1"})).as_deref(),
            Some(r#"{"nativePlanId":"plan-1","kind":"removed"}"#)
        );
        assert_eq!(
            p(json!({"sessionUpdate": "plan_removed", "planId": " "})),
            r#"{"events":[]}"#
        );
    }

    #[test]
    fn messages_and_thoughts() {
        assert_eq!(
            p(json!({
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": "hello from acp"},
            })),
            r#"{"events":[{"_tag":"ContentDelta","text":"hello from acp","rawPayload":{"sessionId":"session-1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"hello from acp"}}}}]}"#
        );
        assert_eq!(
            p(json!({
                "sessionUpdate": "agent_message_chunk",
                "messageId": "message-1",
                "content": {
                    "type": "resource_link",
                    "name": "report.txt",
                    "title": "Report",
                    "description": "Generated artifact",
                    "uri": "file:///workspace/report.txt",
                },
            })),
            r#"{"events":[{"_tag":"ContentDelta","messageId":"message-1","text":"Report: Generated artifact\nfile:///workspace/report.txt","rawPayload":{"sessionId":"session-1","update":{"sessionUpdate":"agent_message_chunk","messageId":"message-1","content":{"type":"resource_link","name":"report.txt","title":"Report","description":"Generated artifact","uri":"file:///workspace/report.txt"}}}}]}"#
        );
        assert_eq!(
            p(json!({
                "sessionUpdate": "agent_message_chunk",
                "messageId": "",
                "content": {"type": "text", "text": ""},
            })),
            r#"{"events":[]}"#
        );
        assert_eq!(
            p(json!({
                "sessionUpdate": "agent_message_chunk",
                "messageId": "",
                "content": {"type": "text", "text": " "},
            })),
            r#"{"events":[{"_tag":"ContentDelta","text":" ","rawPayload":{"sessionId":"session-1","update":{"sessionUpdate":"agent_message_chunk","messageId":"","content":{"type":"text","text":" "}}}}]}"#
        );
        assert_eq!(
            p(json!({
                "sessionUpdate": "agent_thought_chunk",
                "content": {"type": "text", "text": "thinking"},
            })),
            r#"{"events":[{"_tag":"ThoughtDelta","text":"thinking","rawPayload":{"sessionId":"session-1","update":{"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":"thinking"}}}}]}"#
        );
        assert_eq!(
            p(json!({
                "sessionUpdate": "agent_thought_chunk",
                "content": {"type": "image", "data": "AAA", "mimeType": "image/png"},
            })),
            r#"{"events":[]}"#
        );
        assert_eq!(
            p(json!({
                "sessionUpdate": "agent_message",
                "content": [{"type": "text", "text": "x"}],
            })),
            r#"{"events":[]}"#
        );
        assert_eq!(
            p(json!({"sessionUpdate": "state_update", "state": "idle"})),
            r#"{"events":[]}"#
        );
    }

    #[test]
    fn compaction_lifecycle() {
        assert_eq!(
            p(json!({
                "sessionUpdate": "compaction_update",
                "compactionId": "compact-1",
                "status": "in_progress",
            })),
            r#"{"events":[{"_tag":"ToolCallUpdated","toolCall":{"toolCallId":"acp-compaction:compact-1","kind":"think","title":"Compact context","status":"inProgress","data":{"toolCallId":"acp-compaction:compact-1","kind":"think","title":"Compact context"}},"rawPayload":{"sessionId":"session-1","update":{"sessionUpdate":"compaction_update","compactionId":"compact-1","status":"in_progress"}}}]}"#
        );
        let completed = tool_call_of(json!({
            "sessionUpdate": "compaction_update",
            "compactionId": "compact-1",
            "status": "completed",
            "summary": [
                {"type": "text", "text": "Retained the implementation decisions."},
                {"type": "text", "text": ""},
                {"type": "audio", "data": "x"},
            ],
        }))
        .expect("completed");
        assert_eq!(
            serde_json::to_string(&completed.to_json()).unwrap(),
            r#"{"toolCallId":"acp-compaction:compact-1","kind":"think","title":"Compact context","status":"completed","data":{"toolCallId":"acp-compaction:compact-1","kind":"think","title":"Compact context","rawOutput":"Retained the implementation decisions.\n[ACP audio (unknown type)]"}}"#
        );
        let cancelled = tool_call_of(json!({
            "sessionUpdate": "compaction_update",
            "compactionId": "c",
            "status": "cancelled",
            "summary": null,
            "error": "Budget exhausted",
            "_meta": {"k": 1},
        }))
        .expect("cancelled");
        assert_eq!(
            serde_json::to_string(&cancelled.to_json()).unwrap(),
            r#"{"toolCallId":"acp-compaction:c","kind":"think","title":"Compact context","status":"failed","data":{"toolCallId":"acp-compaction:c","kind":"think","title":"Compact context","meta":{"k":1},"rawOutput":null,"compactionError":"Budget exhausted"}}"#
        );
        let failed = tool_call_of(json!({
            "sessionUpdate": "compaction_update",
            "compactionId": "c",
            "status": "failed",
            "summary": [],
            "error": null,
        }))
        .expect("failed");
        assert_eq!(
            serde_json::to_string(&failed.to_json()).unwrap(),
            r#"{"toolCallId":"acp-compaction:c","kind":"think","title":"Compact context","status":"failed","data":{"toolCallId":"acp-compaction:c","kind":"think","title":"Compact context","rawOutput":null,"compactionError":null}}"#
        );
        let draft = tool_call_of(json!({
            "sessionUpdate": "compaction_summary_chunk",
            "compactionId": "compact-1",
            "content": {"type": "text", "text": "Draft summary"},
        }))
        .expect("draft");
        assert_eq!(
            serde_json::to_string(&draft.to_json()).unwrap(),
            r#"{"toolCallId":"acp-compaction:compact-1","kind":"think","title":"Compact context","status":"inProgress","data":{"toolCallId":"acp-compaction:compact-1","kind":"think","title":"Compact context","rawOutput":"Draft summary"}}"#
        );
        let no_output = tool_call_of(json!({
            "sessionUpdate": "compaction_summary_chunk",
            "compactionId": "compact-1",
            "content": {"type": "video"},
        }))
        .expect("video");
        assert!(!no_output.data.contains_key("rawOutput"));
        let empty_text = tool_call_of(json!({
            "sessionUpdate": "compaction_summary_chunk",
            "compactionId": "compact-1",
            "content": {"type": "text", "text": ""},
        }))
        .expect("empty text");
        assert_eq!(empty_text.data.get("rawOutput"), Some(&json!("")));
        assert_eq!(
            serde_json::to_string(&empty_text.to_json()).unwrap(),
            r#"{"toolCallId":"acp-compaction:compact-1","kind":"think","title":"Compact context","status":"inProgress","data":{"toolCallId":"acp-compaction:compact-1","kind":"think","title":"Compact context","rawOutput":""}}"#
        );
        let missing_content = tool_call_of(json!({
            "sessionUpdate": "compaction_summary_chunk",
            "compactionId": "compact-1",
        }))
        .expect("missing content");
        assert!(!missing_content.data.contains_key("rawOutput"));

        let without_summary_key = tool_call_of(json!({
            "sessionUpdate": "compaction_update",
            "compactionId": "compact-1",
            "status": "completed",
        }))
        .expect("without summary");
        let merged = merge_tool_call_state(Some(&draft), &without_summary_key);
        assert_eq!(merged.data.get("rawOutput"), Some(&json!("Draft summary")));
        for summary in [
            json!(null),
            json!([]),
            json!([{"type": "text", "text": ""}]),
        ] {
            let update = tool_call_of(json!({
                "sessionUpdate": "compaction_update",
                "compactionId": "compact-1",
                "status": "completed",
                "summary": summary,
            }))
            .expect("summary update");
            assert_eq!(update.data.get("rawOutput"), Some(&Value::Null));
            let merged = merge_tool_call_state(Some(&draft), &update);
            assert!(!merged.data.contains_key("rawOutput"));
        }
        let failed_update = tool_call_of(json!({
            "sessionUpdate": "compaction_update",
            "compactionId": "compact-1",
            "status": "failed",
            "error": "Budget exhausted",
        }))
        .expect("failed update");
        let merged_failed = merge_tool_call_state(Some(&draft), &failed_update);
        assert_eq!(
            merged_failed.data.get("rawOutput"),
            Some(&json!("Draft summary"))
        );
        assert_eq!(
            merged_failed.data.get("compactionError"),
            Some(&json!("Budget exhausted"))
        );
        let cleared_summary = tool_call_of(json!({
            "sessionUpdate": "compaction_update",
            "compactionId": "compact-1",
            "status": "failed",
            "summary": null,
        }))
        .expect("cleared summary");
        let merged_cleared = merge_tool_call_state(Some(&merged_failed), &cleared_summary);
        assert!(!merged_cleared.data.contains_key("rawOutput"));
        assert_eq!(
            merged_cleared.data.get("compactionError"),
            Some(&json!("Budget exhausted"))
        );
        let cleared_error = tool_call_of(json!({
            "sessionUpdate": "compaction_update",
            "compactionId": "compact-1",
            "status": "failed",
            "error": null,
        }))
        .expect("cleared error");
        let merged_cleared = merge_tool_call_state(Some(&merged_cleared), &cleared_error);
        assert!(!merged_cleared.data.contains_key("rawOutput"));
        assert!(!merged_cleared.data.contains_key("compactionError"));
    }

    #[test]
    fn usage_info_and_notices() {
        let usage = |update: Value| {
            let event = event_json(update).expect("usage");
            serde_json::to_string(&event["usage"]).unwrap()
        };
        assert_eq!(
            usage(json!({
                "sessionUpdate": "usage_update",
                "used": 2500,
                "size": 10000,
                "cost": {"amount": 0.42, "currency": "USD"},
            })),
            r#"{"usedTokens":2500,"maxTokens":10000,"cost":{"amount":0.42,"currency":"USD"}}"#
        );
        assert_eq!(
            usage(json!({
                "sessionUpdate": "usage_update",
                "used": 5,
                "size": 0,
                "cost": {"amount": 1, "currency": "  "},
            })),
            r#"{"usedTokens":5}"#
        );
        assert_eq!(
            usage(json!({
                "sessionUpdate": "usage_update",
                "used": 5,
                "size": -1,
                "cost": null,
            })),
            r#"{"usedTokens":5}"#
        );
        let currency = format!("{}E{}", " ", "E".repeat(40));
        assert_eq!(
            usage(json!({
                "sessionUpdate": "usage_update",
                "used": 5,
                "size": 9,
                "cost": {"amount": 2, "currency": currency},
            })),
            format!(
                r#"{{"usedTokens":5,"maxTokens":9,"cost":{{"amount":2,"currency":"{}"}}}}"#,
                "E".repeat(32)
            )
        );
        let metadata = |update: Value| {
            let event = event_json(update).expect("session info");
            assert_eq!(event["_tag"], "SessionInfoUpdated");
            serde_json::to_string(&event["metadata"]).unwrap()
        };
        assert_eq!(
            metadata(json!({
                "sessionUpdate": "session_info_update",
                "title": " Native session ",
                "updatedAt": " 2026-08-23T00:00:00Z ",
            })),
            r#"{"title":"Native session","updatedAt":"2026-08-23T00:00:00Z"}"#
        );
        assert_eq!(
            metadata(json!({
                "sessionUpdate": "session_info_update",
                "title": null,
                "updatedAt": "  ",
            })),
            r#"{"title":null}"#
        );
        assert_eq!(
            metadata(json!({"sessionUpdate": "session_info_update"})),
            r#"{}"#
        );
        assert_eq!(
            p(json!({
                "sessionUpdate": "notice",
                "severity": " warning ",
                "title": " Rate limited ",
                "description": " retry soon ",
            })),
            r#"{"events":[{"_tag":"NoticeReceived","severity":"warning","title":"Rate limited","description":"retry soon","rawPayload":{"sessionId":"session-1","update":{"sessionUpdate":"notice","severity":" warning ","title":" Rate limited ","description":" retry soon "}}}]}"#
        );
        assert_eq!(
            p(json!({
                "sessionUpdate": "notice",
                "severity": "",
                "title": "T",
                "description": "  ",
            })),
            r#"{"events":[{"_tag":"NoticeReceived","severity":"info","title":"T","rawPayload":{"sessionId":"session-1","update":{"sessionUpdate":"notice","severity":"","title":"T","description":"  "}}}]}"#
        );
        assert_eq!(
            p(json!({
                "sessionUpdate": "notice",
                "severity": "warning",
                "title": "  ",
            })),
            r#"{"events":[]}"#
        );
    }

    #[test]
    fn modes_commands_and_unknown() {
        assert_eq!(
            p(json!({"sessionUpdate": "current_mode_update", "currentModeId": " code "})),
            r#"{"modeId":"code","events":[{"_tag":"ModeChanged","modeId":"code"}]}"#
        );
        assert_eq!(
            p(json!({"sessionUpdate": "current_mode_update", "currentModeId": "  "})),
            r#"{"modeId":"","events":[]}"#
        );
        assert_eq!(
            p(json!({
                "sessionUpdate": "available_commands_update",
                "availableCommands": [{"name": "init", "description": "d", "input": null}],
            })),
            r#"{"events":[{"_tag":"AvailableCommandsUpdated","availableCommands":[{"name":"init","description":"d","input":null}],"rawPayload":{"sessionId":"session-1","update":{"sessionUpdate":"available_commands_update","availableCommands":[{"name":"init","description":"d","input":null}]}}}]}"#
        );
        let config_options = json!([{
            "id": "mode",
            "name": "Mode",
            "category": "mode",
            "type": "select",
            "currentValue": "ask",
            "options": [
                {"value": "ask", "name": "Ask"},
                {"value": "code", "name": "Code", "description": "Write"},
            ],
        }]);
        let update = json!({
            "sessionUpdate": "config_option_update",
            "configOptions": config_options,
        });
        let expected = json!({
            "modeId": "ask",
            "events": [
                {"_tag": "ModeChanged", "modeId": "ask"},
                {
                    "_tag": "ConfigOptionsUpdated",
                    "configOptions": config_options,
                    "rawPayload": {"sessionId": "session-1", "update": update.clone()},
                },
            ],
        });
        assert_eq!(
            serde_json::to_string(&parse_session_update_event(&params(update)).to_json()).unwrap(),
            serde_json::to_string(&expected).unwrap()
        );
        assert_eq!(
            p(json!({"sessionUpdate": "config_option_update", "configOptions": []})),
            r#"{"events":[{"_tag":"ConfigOptionsUpdated","configOptions":[],"rawPayload":{"sessionId":"session-1","update":{"sessionUpdate":"config_option_update","configOptions":[]}}}]}"#
        );
        assert_eq!(
            p(json!({
                "sessionUpdate": "_t3_unknown",
                "originalSessionUpdate": "timeline_update",
                "raw": {"sessionUpdate": "timeline_update", "entries": []},
            })),
            r#"{"events":[{"_tag":"UnknownUpdate","updateType":"timeline_update","rawPayload":{"sessionId":"session-1","update":{"sessionUpdate":"_t3_unknown","originalSessionUpdate":"timeline_update","raw":{"sessionUpdate":"timeline_update","entries":[]}}}}]}"#
        );
        assert_eq!(
            p(json!({
                "sessionUpdate": "_t3_unknown",
                "originalSessionUpdate": " ",
                "raw": {},
            })),
            r#"{"events":[{"_tag":"UnknownUpdate","updateType":"unknown","rawPayload":{"sessionId":"session-1","update":{"sessionUpdate":"_t3_unknown","originalSessionUpdate":" ","raw":{}}}}]}"#
        );
        let with_meta = json!({
            "sessionId": "session-1",
            "update": {"sessionUpdate": "plan", "entries": []},
            "_meta": {"isReplay": true},
        });
        assert_eq!(
            serde_json::to_string(&parse_session_update_event(&with_meta).to_json()).unwrap(),
            r#"{"events":[{"_tag":"PlanUpdated","payload":{"nativePlanId":"legacy","kind":"items","plan":[]},"rawPayload":{"sessionId":"session-1","update":{"sessionUpdate":"plan","entries":[]},"_meta":{"isReplay":true}}}]}"#
        );
    }
}

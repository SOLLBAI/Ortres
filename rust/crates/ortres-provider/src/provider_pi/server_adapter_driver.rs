#![allow(dead_code)]

//! What the Pi adapter in `server_adapter/` shares about tool calls: the call phase and the
//! output of an official `subagent` result.

use crate::server_adapter_tool_output::content_text;
use crate::server_rpc::{pi_record_field, pi_record_number, pi_record_string};
use serde_json::Value;

/// `emitToolItem` phase (line 1429).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PiToolPhase {
    Start,
    Update,
    End,
}

impl PiToolPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Update => "update",
            Self::End => "end",
        }
    }
}

/// `piSubagentOutput` (lines 4427–4446).
pub fn pi_subagent_output(result: &Value) -> String {
    let stop_reason = pi_record_string(result, "stopReason");
    let failed = pi_record_number(result, "exitCode").unwrap_or(0.0) != 0.0
        || stop_reason == Some("error")
        || stop_reason == Some("aborted");
    if failed
        && let Some(failure) = [
            pi_record_string(result, "errorMessage"),
            pi_record_string(result, "stderr"),
        ]
        .into_iter()
        .flatten()
        .find(|value| !value.is_empty())
    {
        return failure.to_string();
    }
    let Some(Value::Array(messages)) = pi_record_field(result, "messages") else {
        return String::new();
    };
    for message in messages.iter().rev() {
        if pi_record_string(message, "role") != Some("assistant") {
            continue;
        }
        let text = content_text(
            &pi_record_field(message, "content")
                .cloned()
                .unwrap_or(Value::Null),
        );
        if !text.is_empty() {
            return text;
        }
    }
    String::new()
}

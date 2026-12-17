#![allow(dead_code)]

//! Pure readers for Grok (xAI) ACP tool calls, ported from
//! `packages/provider-grok/src/server/xaiAcpExtension.ts`.

use serde_json::{Map, Value};

use crate::acp_tool_call::{AcpToolCallState, AcpToolCallStatus};
use crate::xai_notifications::{
    XAiAcpBackgroundToolMutation, XAiTaskStatus, find_ci, is_js_space, is_xai_uuid, js_trim,
    non_empty_string, xai_uuid_at,
};

/// `XAiAcpSubagentUpdate`. `suppress_normal_tool` is always `Some(true)` from this module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XAiAcpSubagentUpdate {
    pub native_task_id: String,
    pub prompt: String,
    pub title: Option<String>,
    pub model: Option<String>,
    pub status: XAiTaskStatus,
    pub child_session_id: Option<String>,
    pub result: Option<String>,
    pub suppress_normal_tool: Option<bool>,
}

const XAI_UUID_LEN: usize = 36;

fn unknown_record(value: Option<&Value>) -> Option<&Map<String, Value>> {
    match value? {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

fn nes(value: Option<&Value>) -> Option<String> {
    non_empty_string(value)
}

fn nes_lower(value: Option<&Value>) -> Option<String> {
    non_empty_string(value).map(|text| text.to_ascii_lowercase())
}

fn nes_str(value: Option<&str>) -> Option<String> {
    let text = js_trim(value?);
    if text.is_empty() {
        None
    } else {
        Some(text.to_owned())
    }
}

fn map_nes(map: Option<&Map<String, Value>>, key: &str) -> Option<String> {
    nes(map.and_then(|record| record.get(key)))
}

fn map_nes_lower(map: Option<&Map<String, Value>>, key: &str) -> Option<String> {
    nes_lower(map.and_then(|record| record.get(key)))
}

fn raw_input(tool_call: &AcpToolCallState) -> Option<&Map<String, Value>> {
    unknown_record(tool_call.data.get("rawInput"))
}

fn raw_output(tool_call: &AcpToolCallState) -> Option<&Map<String, Value>> {
    unknown_record(tool_call.data.get("rawOutput"))
}

fn title_key(tool_call: &AcpToolCallState) -> String {
    js_trim(tool_call.title.as_deref().unwrap_or_default()).to_ascii_lowercase()
}

fn decode_byte_text(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(text) => nes(Some(&Value::String(text.clone()))),
        Value::Array(entries) => {
            if entries.is_empty() {
                return None;
            }
            let mut bytes = Vec::with_capacity(entries.len());
            for entry in entries {
                let Value::Number(number) = entry else {
                    return None;
                };
                let number = number.as_f64().unwrap_or(0.0);
                let truncated = if number.is_finite() {
                    number.trunc()
                } else {
                    0.0
                };
                let byte = if truncated.is_finite() {
                    truncated.rem_euclid(256.0) as u8
                } else {
                    0
                };
                bytes.push(byte);
            }
            let decoded = String::from_utf8_lossy(&bytes).into_owned();
            let trimmed = js_trim(&decoded);
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            }
        }
        _ => None,
    }
}

/// `xAiToolOutputText`.
pub fn xai_tool_output_text(tool_call: &AcpToolCallState) -> Option<String> {
    let raw_output_value = tool_call.data.get("rawOutput");
    if let Some(output) = unknown_record(raw_output_value) {
        let direct = map_nes(Some(output), "text")
            .or_else(|| map_nes(Some(output), "output_for_prompt"))
            .or_else(|| decode_byte_text(output.get("output")));
        if let Some(text) = direct {
            return Some(text);
        }
        let result =
            unknown_record(output.get("Result")).or_else(|| unknown_record(output.get("result")));
        if let Some(result) = result {
            let nested = map_nes(Some(result), "output")
                .or_else(|| map_nes(Some(result), "text"))
                .or_else(|| decode_byte_text(result.get("output")));
            if let Some(text) = nested {
                return Some(text);
            }
        }
    }
    if let Some(Value::String(text)) = raw_output_value {
        return nes(Some(&Value::String(text.clone())));
    }
    let Value::Array(entries) = tool_call.data.get("content")? else {
        return None;
    };
    let mut parts: Vec<String> = Vec::new();
    for entry in entries {
        let Some(record) = unknown_record(Some(entry)) else {
            continue;
        };
        let nested = unknown_record(record.get("content"));
        let text = map_nes(nested, "text").or_else(|| map_nes(Some(record), "text"));
        if let Some(text) = text {
            parts.push(text);
        }
    }
    let joined = parts.join("\n");
    let trimmed = js_trim(&joined);
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn skip_js_space(text: &str, from: usize) -> usize {
    let mut position = from;
    for (index, character) in text[from..].char_indices() {
        if is_js_space(character) {
            position = from + index + character.len_utf8();
        } else {
            break;
        }
    }
    position
}

fn starts_with_ci_ascii(text: &str, at: usize, needle: &str) -> bool {
    let bytes = text.as_bytes();
    let needle_bytes = needle.as_bytes();
    match at.checked_add(needle_bytes.len()) {
        Some(end) if end <= bytes.len() => bytes[at..end].eq_ignore_ascii_case(needle_bytes),
        _ => false,
    }
}

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn word_boundary_after(text: &str, end: usize) -> bool {
    match text.as_bytes().get(end) {
        None => true,
        Some(byte) => !is_word_byte(*byte),
    }
}

fn uuid_with_boundary_at(text: &str, at: usize) -> Option<String> {
    if xai_uuid_at(text, at) && word_boundary_after(text, at + XAI_UUID_LEN) {
        Some(text[at..at + XAI_UUID_LEN].to_owned())
    } else {
        None
    }
}

fn extract_labelled_uuid(output: &str, label: &str) -> Option<String> {
    let mut starts: Vec<usize> = vec![0];
    for (index, byte) in output.bytes().enumerate() {
        if byte == b'\n' {
            starts.push(index);
        }
    }
    for start in starts {
        let position = skip_js_space(output, start);
        if !starts_with_ci_ascii(output, position, label) {
            continue;
        }
        let after_label = skip_js_space(output, position + label.len());
        if let Some(uuid) = uuid_with_boundary_at(output, after_label) {
            return Some(uuid);
        }
    }
    None
}

fn task_header_uuid(output: &str) -> Option<String> {
    let bytes = output.as_bytes();
    let mut index = 0usize;
    while index + 3 <= bytes.len() {
        if &bytes[index..index + 3] == b"===" {
            let after_equals = skip_js_space(output, index + 3);
            if starts_with_ci_ascii(output, after_equals, "task") {
                let after_task = after_equals + 4;
                let after_space = skip_js_space(output, after_task);
                if after_space > after_task && xai_uuid_at(output, after_space) {
                    let uuid_end = after_space + XAI_UUID_LEN;
                    let after_uuid = skip_js_space(output, uuid_end);
                    if bytes.get(after_uuid..after_uuid + 3) == Some(b"===") {
                        return Some(output[after_space..uuid_end].to_owned());
                    }
                }
            }
        }
        index += 1;
    }
    None
}

/// `extractXAiChildSessionId`.
fn extract_xai_child_session_id(output: Option<&str>) -> Option<String> {
    let output = output?;
    extract_labelled_uuid(output, "agent id:")
        .or_else(|| extract_labelled_uuid(output, "subagent_id:"))
        .or_else(|| task_header_uuid(output))
}

fn monitor_ack_from(output: &str, require_uuid: bool) -> Option<Option<String>> {
    let mut from = 0usize;
    while let Some(index) = find_ci(output, "monitor started", from) {
        let after_started = skip_js_space(output, index + "monitor started".len());
        if output.as_bytes().get(after_started) == Some(&b'(') {
            let after_paren = skip_js_space(output, after_started + 1);
            if starts_with_ci_ascii(output, after_paren, "task") {
                let after_task = after_paren + 4;
                let after_space = skip_js_space(output, after_task);
                if after_space > after_task {
                    if !require_uuid {
                        return Some(None);
                    }
                    if let Some(uuid) = uuid_with_boundary_at(output, after_space) {
                        return Some(Some(uuid));
                    }
                }
            }
        }
        from = index + 1;
    }
    None
}

fn is_xai_monitor_start_ack(output: Option<&str>) -> bool {
    match output {
        Some(output) => monitor_ack_from(output, false).is_some(),
        None => false,
    }
}

fn monitor_ack_uuid(output: &str) -> Option<String> {
    monitor_ack_from(output, true).flatten()
}

fn is_xai_async_spawn_ack(output: Option<&str>) -> bool {
    let Some(output) = output else {
        return false;
    };
    if find_ci(output, "subagent started in background", 0).is_some() {
        return true;
    }
    if find_ci(output, "get_command_or_subagent_output", 0).is_none() {
        return false;
    }
    let mut from = 0usize;
    while let Some(index) = find_ci(output, "subagent_id:", from) {
        let after_label = skip_js_space(output, index + "subagent_id:".len());
        if xai_uuid_at(output, after_label) {
            return true;
        }
        from = index + 1;
    }
    false
}

fn is_xai_spawn_or_task_tool(
    tool_call: &AcpToolCallState,
    input: Option<&Map<String, Value>>,
) -> bool {
    let title = title_key(tool_call);
    if title == "task" || title == "spawn_subagent" || title.contains("spawn subagent") {
        return true;
    }
    if let Some(variant) = map_nes_lower(input, "variant")
        && (variant == "cursortask" || variant == "task" || variant == "spawn_subagent")
    {
        return true;
    }
    map_nes(input, "subagent_type").is_some() || map_nes(input, "subagentType").is_some()
}

fn is_xai_get_subagent_output_tool(
    tool_call: &AcpToolCallState,
    input: Option<&Map<String, Value>>,
) -> bool {
    let title = title_key(tool_call);
    if title == "get_command_or_subagent_output"
        || title.contains("get_command_or_subagent_output")
        || title == "wait_commands_or_subagents"
    {
        return true;
    }
    if let Some(variant) = map_nes_lower(input, "variant")
        && (variant == "taskoutput" || variant == "task_output")
    {
        return true;
    }
    if let Some(output_type) = map_nes_lower(raw_output(tool_call), "type")
        && (output_type == "taskoutput" || output_type == "task_output")
    {
        return true;
    }
    title.starts_with("[subagent:")
        && matches!(
            input.and_then(|record| record.get("task_ids")),
            Some(Value::Array(_))
        )
}

pub fn is_xai_monitor_tool(tool_call: &AcpToolCallState) -> bool {
    let title = title_key(tool_call);
    if title == "monitor" || title.starts_with("monitor ") {
        return true;
    }
    if map_nes_lower(raw_input(tool_call), "variant").as_deref() == Some("monitor") {
        return true;
    }
    if map_nes_lower(raw_output(tool_call), "type").as_deref() == Some("monitor") {
        return true;
    }
    let output = xai_tool_output_text(tool_call);
    is_xai_monitor_start_ack(output.as_deref())
}

pub fn xai_background_shell_task_id(tool_call: &AcpToolCallState) -> Option<String> {
    let output = raw_output(tool_call)?;
    if nes(output.get("type")).as_deref() == Some("BackgroundTaskStarted") {
        map_nes(Some(output), "task_id")
    } else {
        None
    }
}

pub fn extract_xai_monitor_task_id(tool_call: &AcpToolCallState) -> Option<String> {
    if let Some(task_id) = xai_background_shell_task_id(tool_call) {
        return Some(task_id);
    }
    if !is_xai_monitor_tool(tool_call) {
        return None;
    }
    if let Some(output) = raw_output(tool_call)
        && map_nes_lower(Some(output), "type").as_deref() == Some("monitor")
        && let Some(task_id) =
            map_nes(Some(output), "taskId").or_else(|| map_nes(Some(output), "task_id"))
    {
        return Some(task_id);
    }
    let output_text = xai_tool_output_text(tool_call);
    if let Some(output_text) = output_text.as_deref()
        && let Some(task_id) = monitor_ack_uuid(output_text)
    {
        return Some(task_id);
    }
    let input = raw_input(tool_call);
    if let Some(task_id) = map_nes(input, "task_id").or_else(|| map_nes(input, "taskId")) {
        return Some(task_id);
    }
    let task_ids = input.and_then(|record| record.get("task_ids"))?;
    let Value::Array(entries) = task_ids else {
        return None;
    };
    nes(entries.first())
}

pub fn is_xai_persistent_monitor(tool_call: &AcpToolCallState) -> bool {
    if !is_xai_monitor_tool(tool_call) {
        return false;
    }
    if let Some(output) = raw_output(tool_call)
        && map_nes_lower(Some(output), "type").as_deref() == Some("monitor")
    {
        return output.get("persistent") == Some(&Value::Bool(true));
    }
    raw_input(tool_call).and_then(|record| record.get("persistent")) == Some(&Value::Bool(true))
}

fn structured_task_id_from_get_output_tool(tool_call: &AcpToolCallState) -> Option<String> {
    let output = raw_output(tool_call);
    let result = output
        .and_then(|record| unknown_record(record.get("Result")))
        .or_else(|| output.and_then(|record| unknown_record(record.get("result"))));
    map_nes(result, "task_id")
        .or_else(|| map_nes(result, "taskId"))
        .or_else(|| map_nes(output, "task_id"))
        .or_else(|| map_nes(output, "taskId"))
}

fn result_task_id_from_get_output_tool(
    tool_call: &AcpToolCallState,
    output: Option<&str>,
) -> Option<String> {
    if let Some(structured) = structured_task_id_from_get_output_tool(tool_call)
        && is_xai_uuid(&structured)
    {
        return Some(structured);
    }
    task_header_uuid(output?)
}

fn remove_case_insensitive_span(text: &str, open: &str, close: &str) -> String {
    let mut result = String::new();
    let mut position = 0usize;
    loop {
        let Some(open_index) = find_ci(text, open, position) else {
            result.push_str(&text[position..]);
            break;
        };
        result.push_str(&text[position..open_index]);
        let after_open = open_index + open.len();
        match find_ci(text, close, after_open) {
            Some(close_index) => {
                position = close_index + close.len();
            }
            None => {
                result.push_str(&text[open_index..]);
                break;
            }
        }
    }
    result
}

fn result_from_get_output_tool(
    tool_call: &AcpToolCallState,
    output: Option<&str>,
) -> Option<String> {
    let raw_output_record = raw_output(tool_call);
    let result = raw_output_record
        .and_then(|record| unknown_record(record.get("Result")))
        .or_else(|| raw_output_record.and_then(|record| unknown_record(record.get("result"))));
    let structured = map_nes(result, "output")
        .or_else(|| map_nes(result, "text"))
        .or_else(|| decode_byte_text(result.and_then(|record| record.get("output"))));
    if let Some(structured) = structured {
        let cleaned =
            remove_case_insensitive_span(&structured, "<subagent_meta>", "</subagent_meta>");
        let cleaned =
            remove_case_insensitive_span(&cleaned, "<subagent_result>", "</subagent_result>");
        let trimmed = js_trim(&cleaned);
        return if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_owned())
        };
    }
    let output = output?;
    let body = match find_ci(output, "=== output ===", 0) {
        Some(index) => {
            let start = skip_js_space(output, index + "=== output ===".len());
            &output[start..]
        }
        None => output,
    };
    let trimmed = js_trim(body);
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn contains_status_word(output: &str, word: &str) -> bool {
    let mut from = 0usize;
    while let Some(index) = find_ci(output, "status:", from) {
        let after_colon = skip_js_space(output, index + "status:".len());
        if starts_with_ci_ascii(output, after_colon, word) {
            return true;
        }
        from = index + 1;
    }
    false
}

fn contains_exit_code_failure(output: &str) -> bool {
    let bytes = output.as_bytes();
    let mut from = 0usize;
    while let Some(index) = find_ci(output, "exit code:", from) {
        let mut position = skip_js_space(output, index + "exit code:".len());
        if bytes.get(position) == Some(&b'-') {
            position += 1;
        }
        if let Some(&digit) = bytes.get(position)
            && digit.is_ascii_digit()
        {
            if digit != b'0' {
                return true;
            }
            if bytes
                .get(position + 1)
                .is_some_and(|next| is_word_byte(*next))
            {
                return true;
            }
        }
        from = index + 1;
    }
    false
}

fn status_from_get_output_tool(
    tool_call: &AcpToolCallState,
    output: Option<&str>,
) -> XAiTaskStatus {
    if tool_call.status == Some(AcpToolCallStatus::Failed) {
        return XAiTaskStatus::Failed;
    }
    let raw_output_record = raw_output(tool_call);
    let result = raw_output_record
        .and_then(|record| unknown_record(record.get("Result")))
        .or_else(|| raw_output_record.and_then(|record| unknown_record(record.get("result"))));
    if let Some(structured_status) = map_nes_lower(result, "status") {
        match structured_status.as_str() {
            "completed" | "success" => return XAiTaskStatus::Completed,
            "failed" | "error" => return XAiTaskStatus::Failed,
            "running" | "pending" => return XAiTaskStatus::Running,
            _ => {}
        }
    }
    if let Some(Value::Number(exit_code)) = result.and_then(|record| record.get("exit_code")) {
        return if exit_code.as_f64() == Some(0.0) {
            XAiTaskStatus::Completed
        } else {
            XAiTaskStatus::Failed
        };
    }
    if let Some(output) = output {
        if contains_status_word(output, "failed") || contains_exit_code_failure(output) {
            return XAiTaskStatus::Failed;
        }
        if contains_status_word(output, "completed") || contains_status_word(output, "success") {
            return XAiTaskStatus::Completed;
        }
        if contains_status_word(output, "running") || contains_status_word(output, "pending") {
            return XAiTaskStatus::Running;
        }
    }
    XAiTaskStatus::Running
}

fn push_unique(items: &mut Vec<String>, value: String) {
    if !items.contains(&value) {
        items.push(value);
    }
}

fn uuid_request_ids(input: Option<&Map<String, Value>>) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    let mut push = |value: Option<&Value>| {
        if let Some(id) = nes(value)
            && is_xai_uuid(&id)
        {
            push_unique(&mut ids, id);
        }
    };
    if let Some(Value::Array(entries)) = input.and_then(|record| record.get("task_ids")) {
        for entry in entries {
            push(Some(entry));
        }
    }
    push(input.and_then(|record| record.get("task_id")));
    push(input.and_then(|record| record.get("taskId")));
    ids
}

fn task_ids_from_get_output_tool(
    tool_call: &AcpToolCallState,
    input: Option<&Map<String, Value>>,
) -> Vec<String> {
    let mut ids = uuid_request_ids(input);
    let output = xai_tool_output_text(tool_call);
    if let Some(result_id) = result_task_id_from_get_output_tool(tool_call, output.as_deref()) {
        push_unique(&mut ids, result_id);
    }
    ids
}

fn background_mutation(
    task_id: String,
    status: XAiTaskStatus,
    append_output: String,
) -> XAiAcpBackgroundToolMutation {
    XAiAcpBackgroundToolMutation {
        task_id,
        status,
        append_output,
    }
}

pub fn extract_xai_background_task_completion(
    tool_call: &AcpToolCallState,
) -> Vec<XAiAcpBackgroundToolMutation> {
    let input = raw_input(tool_call);
    if !is_xai_get_subagent_output_tool(tool_call, input) {
        return Vec::new();
    }
    let text = xai_tool_output_text(tool_call);
    let status = status_from_get_output_tool(tool_call, text.as_deref());
    let append_output = result_from_get_output_tool(tool_call, text.as_deref()).unwrap_or_default();
    let result_task_id = structured_task_id_from_get_output_tool(tool_call)
        .or_else(|| result_task_id_from_get_output_tool(tool_call, text.as_deref()));
    if let Some(result_task_id) = result_task_id {
        return vec![background_mutation(result_task_id, status, append_output)];
    }
    uuid_request_ids(input)
        .into_iter()
        .map(|task_id| background_mutation(task_id, status, append_output.clone()))
        .collect()
}

pub fn extract_xai_killed_background_tasks(
    tool_call: &AcpToolCallState,
) -> Vec<XAiAcpBackgroundToolMutation> {
    let title = title_key(tool_call);
    let input = raw_input(tool_call);
    let output = raw_output(tool_call);
    let variant = map_nes_lower(input, "variant");
    let legacy = title.contains("kill_command_or_subagent") || variant.as_deref() == Some("kill");
    if !legacy
        && variant.as_deref() != Some("killtask")
        && output
            .and_then(|record| record.get("type"))
            .and_then(Value::as_str)
            != Some("KillTask")
    {
        return Vec::new();
    }
    if tool_call.status != Some(AcpToolCallStatus::Completed) {
        return Vec::new();
    }
    let outcome = match output {
        Some(record) => match record.get("outcome") {
            Some(value) => Some(value),
            None => unknown_record(record.get("Result")).and_then(|result| result.get("outcome")),
        },
        None => None,
    };
    if !legacy
        && let Some(outcome) = outcome
        && outcome.as_str() != Some("killed")
        && outcome.as_str() != Some("already_exited")
    {
        return Vec::new();
    }
    let mut ids: Vec<String> = Vec::new();
    let mut push = |value: Option<&Value>| {
        if let Some(id) = nes(value) {
            push_unique(&mut ids, id);
        }
    };
    if let Some(Value::Array(entries)) = input.and_then(|record| record.get("task_ids")) {
        for entry in entries {
            push(Some(entry));
        }
    }
    push(input.and_then(|record| record.get("task_id")));
    push(input.and_then(|record| record.get("taskId")));
    ids.into_iter()
        .map(|task_id| background_mutation(task_id, XAiTaskStatus::Completed, String::new()))
        .collect()
}

fn remove_label_lines(text: &str, label: &str) -> String {
    let bytes = text.as_bytes();
    let length = bytes.len();
    let mut result = String::new();
    let mut last_emitted = 0usize;
    let mut position = 0usize;
    loop {
        let mut candidate: Option<usize> = if position == 0 { Some(0) } else { None };
        if let Some(relative) = text[position..].find('\n') {
            let newline = position + relative;
            if candidate.is_none_or(|existing| newline < existing) {
                candidate = Some(newline);
            }
        }
        let Some(start) = candidate else {
            break;
        };
        let after_space = skip_js_space(text, start);
        let matched_end = if starts_with_ci_ascii(text, after_space, label) {
            let after_label = skip_js_space(text, after_space + label.len());
            if xai_uuid_at(text, after_label) {
                let mut end = after_label + XAI_UUID_LEN;
                while end < length && bytes[end] != b'\n' {
                    end += 1;
                }
                if end < length && bytes[end] == b'\n' {
                    end += 1;
                }
                Some(end)
            } else {
                None
            }
        } else {
            None
        };
        if let Some(end) = matched_end {
            result.push_str(&text[last_emitted..start]);
            result.push('\n');
            last_emitted = end;
            position = end;
        } else {
            let search_from = start + 1;
            if search_from >= length {
                break;
            }
            match text[search_from..].find('\n') {
                Some(relative) => position = search_from + relative,
                None => break,
            }
        }
    }
    result.push_str(&text[last_emitted..]);
    result
}

pub fn extract_xai_acp_subagent_update(
    tool_call: &AcpToolCallState,
) -> Option<XAiAcpSubagentUpdate> {
    let input = raw_input(tool_call);
    let output = xai_tool_output_text(tool_call);

    if is_xai_get_subagent_output_tool(tool_call, input) {
        if let Some(structured) = structured_task_id_from_get_output_tool(tool_call)
            && !is_xai_uuid(&structured)
        {
            return None;
        }
        let task_ids = task_ids_from_get_output_tool(tool_call, input);
        let child_session_id = result_task_id_from_get_output_tool(tool_call, output.as_deref())
            .or_else(|| task_ids.first().cloned())
            .or_else(|| extract_xai_child_session_id(output.as_deref()))?;
        return Some(XAiAcpSubagentUpdate {
            native_task_id: tool_call.tool_call_id.clone(),
            prompt: String::new(),
            title: None,
            model: None,
            status: status_from_get_output_tool(tool_call, output.as_deref()),
            child_session_id: Some(child_session_id),
            result: result_from_get_output_tool(tool_call, output.as_deref()),
            suppress_normal_tool: Some(true),
        });
    }

    if !is_xai_spawn_or_task_tool(tool_call, input) {
        return None;
    }

    let child_session_id = extract_xai_child_session_id(output.as_deref());
    let async_spawn_ack = is_xai_async_spawn_ack(output.as_deref());
    let legacy_result = output.as_deref().and_then(|output| {
        let without_agent = remove_label_lines(output, "agent id:");
        let without_subagent = remove_label_lines(&without_agent, "subagent_id:");
        let trimmed = js_trim(&without_subagent);
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_owned())
        }
    });

    let status = if tool_call.status == Some(AcpToolCallStatus::Failed) {
        XAiTaskStatus::Failed
    } else if async_spawn_ack {
        XAiTaskStatus::Running
    } else if tool_call.status == Some(AcpToolCallStatus::Completed) {
        XAiTaskStatus::Completed
    } else {
        XAiTaskStatus::Running
    };

    Some(XAiAcpSubagentUpdate {
        native_task_id: tool_call.tool_call_id.clone(),
        prompt: map_nes(input, "prompt").unwrap_or_default(),
        title: map_nes(input, "description"),
        model: map_nes(input, "model"),
        status,
        child_session_id,
        result: if async_spawn_ack { None } else { legacy_result },
        suppress_normal_tool: Some(true),
    })
}

fn is_generic_acp_tool_title(title: Option<&str>) -> bool {
    let key = js_trim(title.unwrap_or("")).to_ascii_lowercase();
    matches!(key.as_str(), "" | "tool" | "tool call" | "terminal")
}

fn truncate_command(command: &str) -> String {
    let units: Vec<u16> = command.encode_utf16().collect();
    if units.len() <= 80 {
        return command.to_owned();
    }
    let splits_pair = units.len() > 77
        && (0xD800..=0xDBFF).contains(&units[76])
        && (0xDC00..=0xDFFF).contains(&units[77]);
    let cut = if splits_pair { 76 } else { 77 };
    let mut result = String::from_utf16_lossy(&units[..cut]);
    result.push_str("...");
    result
}

fn resolve_xai_acp_tool_title(tool_call: &AcpToolCallState) -> Option<String> {
    if !is_generic_acp_tool_title(tool_call.title.as_deref()) {
        return nes_str(tool_call.title.as_deref());
    }
    let input = raw_input(tool_call);
    let description = map_nes(input, "description");
    let variant = map_nes_lower(input, "variant");
    if let Some(description) = description {
        if variant.as_deref() == Some("monitor")
            && !description.to_ascii_lowercase().starts_with("monitor")
        {
            return Some(format!("Monitor: {description}"));
        }
        return Some(description);
    }
    if let Some(variant) = variant {
        let resolved = match variant.as_str() {
            "monitor" => "Monitor",
            "task" | "cursortask" | "spawn_subagent" => "Task",
            "taskoutput" | "task_output" => "Task output",
            other => other,
        };
        return Some(resolved.to_owned());
    }
    let command = map_nes(input, "command").or_else(|| map_nes(raw_output(tool_call), "command"));
    if let Some(command) = command {
        return Some(truncate_command(&command));
    }
    nes_str(tool_call.title.as_deref())
}

fn normalize_xai_mcp_tool_call(tool_call: &AcpToolCallState) -> AcpToolCallState {
    let meta = unknown_record(tool_call.data.get("meta"));
    let input = raw_input(tool_call);
    let tool_name = map_nes(input, "tool_name").unwrap_or_default();
    let separator = tool_name.find("__");
    let is_use_tool = meta
        .and_then(|record| unknown_record(record.get("x.ai/tool")))
        .and_then(|tool| tool.get("name"))
        .and_then(Value::as_str)
        == Some("use_tool")
        && separator.is_some_and(|index| index > 0 && index + 2 < tool_name.len());
    let output = raw_output(tool_call);
    let result = output
        .filter(|record| record.get("type").and_then(Value::as_str) == Some("MCP"))
        .and_then(|record| unknown_record(record.get("output")));
    let error_text = result
        .and_then(|record| record.get("Error"))
        .and_then(Value::as_str);
    let okay_text = result
        .and_then(|record| record.get("OkayOutput"))
        .and_then(Value::as_str);
    let text = error_text.or(okay_text);
    if !is_use_tool && text.is_none() {
        return tool_call.clone();
    }
    let mut new_data = tool_call.data.clone();
    if is_use_tool && let (Some(separator), Some(meta)) = (separator, meta) {
        let mut new_meta = meta.clone();
        new_meta.insert("is_mcp_tool_call".to_owned(), Value::Bool(true));
        new_data.insert("meta".to_owned(), Value::Object(new_meta));
        let mut new_input = Map::new();
        new_input.insert(
            "server".to_owned(),
            Value::String(tool_name[..separator].to_owned()),
        );
        new_input.insert(
            "tool".to_owned(),
            Value::String(tool_name[separator + 2..].to_owned()),
        );
        let arguments = input
            .and_then(|record| unknown_record(record.get("tool_input")))
            .map(|record| Value::Object(record.clone()))
            .unwrap_or_else(|| Value::Object(Map::new()));
        new_input.insert("arguments".to_owned(), arguments);
        new_data.insert("rawInput".to_owned(), Value::Object(new_input));
    }
    if let Some(text) = text {
        let mut new_output = Map::new();
        if error_text.is_some() {
            new_output.insert("isError".to_owned(), Value::Bool(true));
        }
        let mut entry = Map::new();
        entry.insert("type".to_owned(), Value::String("text".to_owned()));
        entry.insert("text".to_owned(), Value::String(text.to_owned()));
        new_output.insert(
            "content".to_owned(),
            Value::Array(vec![Value::Object(entry)]),
        );
        new_data.insert("rawOutput".to_owned(), Value::Object(new_output));
    }
    let mut normalized = tool_call.clone();
    normalized.data = new_data;
    normalized
}

pub fn normalize_xai_acp_tool_call_state(incoming: &AcpToolCallState) -> AcpToolCallState {
    let mut tool_call = normalize_xai_mcp_tool_call(incoming);
    if let Some(resolved) = resolve_xai_acp_tool_title(&tool_call)
        && tool_call.title.as_deref() != Some(resolved.as_str())
    {
        tool_call.title = Some(resolved);
    }
    let output_type = map_nes_lower(raw_output(&tool_call), "type");
    let running = matches!(
        tool_call.status,
        Some(AcpToolCallStatus::InProgress) | Some(AcpToolCallStatus::Pending)
    );
    if output_type.as_deref() == Some("bash") && !running {
        let exit_code = raw_output(&tool_call).and_then(|output| {
            ["exit_code", "exitCode", "code"]
                .into_iter()
                .find_map(|key| match output.get(key) {
                    Some(Value::Number(number)) => {
                        let value = number.as_f64()?;
                        (value.is_finite() && value.fract() == 0.0).then_some(value)
                    }
                    _ => None,
                })
        });
        if let Some(exit_code) = exit_code {
            let output_empty = xai_tool_output_text(&tool_call)
                .map(|text| js_trim(&text).is_empty())
                .unwrap_or(true);
            if exit_code == 0.0 && output_empty {
                tool_call.status = Some(AcpToolCallStatus::InProgress);
            } else {
                tool_call.status = Some(if exit_code == 0.0 {
                    AcpToolCallStatus::Completed
                } else {
                    AcpToolCallStatus::Failed
                });
            }
            return tool_call;
        }
    }
    if xai_background_shell_task_id(&tool_call).is_some() {
        tool_call.status = Some(AcpToolCallStatus::InProgress);
        return tool_call;
    }
    if !is_xai_monitor_tool(&tool_call) {
        return tool_call;
    }
    if output_type.as_deref() == Some("monitor") {
        tool_call.status = Some(AcpToolCallStatus::InProgress);
        return tool_call;
    }
    let output = xai_tool_output_text(&tool_call);
    if tool_call.status == Some(AcpToolCallStatus::Completed)
        && is_xai_monitor_start_ack(output.as_deref())
    {
        tool_call.status = Some(AcpToolCallStatus::InProgress);
    }
    tool_call
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    const U1: &str = "0b1f2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d";
    const U2: &str = "aabbccdd-1111-2222-3333-444455556666";

    fn tc(title: Option<&str>, status: Option<AcpToolCallStatus>, data: Value) -> AcpToolCallState {
        let mut map = Map::new();
        map.insert("toolCallId".to_owned(), Value::String("call-1".to_owned()));
        if let Value::Object(object) = data {
            for (key, value) in object {
                map.insert(key, value);
            }
        }
        AcpToolCallState {
            tool_call_id: "call-1".to_owned(),
            title: title.map(str::to_owned),
            status,
            kind: None,
            command: None,
            detail: None,
            data: map,
        }
    }

    fn mutation(
        task_id: &str,
        status: XAiTaskStatus,
        append_output: &str,
    ) -> XAiAcpBackgroundToolMutation {
        XAiAcpBackgroundToolMutation {
            task_id: task_id.to_owned(),
            status,
            append_output: append_output.to_owned(),
        }
    }

    fn subagent(
        child_session_id: Option<&str>,
        status: XAiTaskStatus,
        result: Option<&str>,
    ) -> XAiAcpSubagentUpdate {
        XAiAcpSubagentUpdate {
            native_task_id: "call-1".to_owned(),
            prompt: String::new(),
            title: None,
            model: None,
            status,
            child_session_id: child_session_id.map(str::to_owned),
            result: result.map(str::to_owned),
            suppress_normal_tool: Some(true),
        }
    }

    #[test]
    fn monitor_start_ack_and_persistent_flag() {
        let call = tc(
            Some("monitor"),
            Some(AcpToolCallStatus::Completed),
            json!({
                "rawInput": {"variant": "Monitor", "persistent": true},
                "rawOutput": {"type": "Text", "text": format!("Monitor started (task {U1}) ok")}
            }),
        );
        assert!(is_xai_monitor_tool(&call));
        assert_eq!(xai_background_shell_task_id(&call), None);
        assert_eq!(extract_xai_monitor_task_id(&call), Some(U1.to_owned()));
        assert!(is_xai_persistent_monitor(&call));
        assert_eq!(extract_xai_background_task_completion(&call), Vec::new());
        assert_eq!(extract_xai_killed_background_tasks(&call), Vec::new());
        assert_eq!(extract_xai_acp_subagent_update(&call), None);
        assert_eq!(
            xai_tool_output_text(&call),
            Some(format!("Monitor started (task {U1}) ok"))
        );
    }

    #[test]
    fn structured_monitor_output() {
        let call = tc(
            Some("Tool"),
            Some(AcpToolCallStatus::Completed),
            json!({
                "rawOutput": {"type": "monitor", "taskId": " m-1 ", "persistent": false}
            }),
        );
        assert!(is_xai_monitor_tool(&call));
        assert_eq!(xai_background_shell_task_id(&call), None);
        assert_eq!(extract_xai_monitor_task_id(&call), Some("m-1".to_owned()));
        assert!(!is_xai_persistent_monitor(&call));
        assert_eq!(extract_xai_background_task_completion(&call), Vec::new());
        assert_eq!(extract_xai_killed_background_tasks(&call), Vec::new());
        assert_eq!(extract_xai_acp_subagent_update(&call), None);
    }

    #[test]
    fn background_shell_started_ack() {
        let call = tc(
            Some("bash"),
            Some(AcpToolCallStatus::Completed),
            json!({
                "rawOutput": {"type": "BackgroundTaskStarted", "task_id": " bg-1 "}
            }),
        );
        assert!(!is_xai_monitor_tool(&call));
        assert_eq!(xai_background_shell_task_id(&call), Some("bg-1".to_owned()));
        assert_eq!(extract_xai_monitor_task_id(&call), Some("bg-1".to_owned()));
        assert!(!is_xai_persistent_monitor(&call));
        assert_eq!(extract_xai_background_task_completion(&call), Vec::new());
        assert_eq!(extract_xai_killed_background_tasks(&call), Vec::new());
        assert_eq!(extract_xai_acp_subagent_update(&call), None);
    }

    #[test]
    fn monitor_ack_in_content_text() {
        let call = tc(
            Some("Running"),
            Some(AcpToolCallStatus::InProgress),
            json!({
                "rawInput": {"task_ids": [" t-9 "]},
                "content": [{
                    "type": "content",
                    "content": {"type": "text", "text": format!("monitor started( TASK  {U2})")}
                }]
            }),
        );
        assert!(is_xai_monitor_tool(&call));
        assert_eq!(xai_background_shell_task_id(&call), None);
        assert_eq!(extract_xai_monitor_task_id(&call), Some(U2.to_owned()));
        assert!(!is_xai_persistent_monitor(&call));
        assert_eq!(extract_xai_background_task_completion(&call), Vec::new());
        assert_eq!(extract_xai_killed_background_tasks(&call), Vec::new());
        assert_eq!(extract_xai_acp_subagent_update(&call), None);
    }

    #[test]
    fn get_output_tool_with_structured_result() {
        let call = tc(
            Some("get_command_or_subagent_output"),
            Some(AcpToolCallStatus::Completed),
            json!({
                "rawInput": {"task_ids": [U1, U1, "call-x-1", U2]},
                "rawOutput": {
                    "type": "TaskOutput",
                    "Result": {
                        "status": "Success",
                        "output": "<subagent_meta>m</subagent_meta> final answer <subagent_result>r</subagent_result>"
                    }
                }
            }),
        );
        assert!(!is_xai_monitor_tool(&call));
        assert_eq!(xai_background_shell_task_id(&call), None);
        assert_eq!(extract_xai_monitor_task_id(&call), None);
        assert!(!is_xai_persistent_monitor(&call));
        assert_eq!(
            extract_xai_background_task_completion(&call),
            vec![
                mutation(U1, XAiTaskStatus::Completed, "final answer"),
                mutation(U2, XAiTaskStatus::Completed, "final answer"),
            ]
        );
        assert_eq!(extract_xai_killed_background_tasks(&call), Vec::new());
        assert_eq!(
            extract_xai_acp_subagent_update(&call),
            Some(subagent(
                Some(U1),
                XAiTaskStatus::Completed,
                Some("final answer")
            ))
        );
    }

    #[test]
    fn wait_tool_with_string_output() {
        let call = tc(
            Some("wait_commands_or_subagents"),
            Some(AcpToolCallStatus::Completed),
            json!({
                "rawInput": {"task_id": U2},
                "rawOutput": format!("=== Task {U1} ===\nStatus: running\n=== Output ===\n  partial\n")
            }),
        );
        assert!(!is_xai_monitor_tool(&call));
        assert_eq!(xai_background_shell_task_id(&call), None);
        assert_eq!(extract_xai_monitor_task_id(&call), None);
        assert!(!is_xai_persistent_monitor(&call));
        assert_eq!(
            extract_xai_background_task_completion(&call),
            vec![mutation(U1, XAiTaskStatus::Running, "partial")]
        );
        assert_eq!(extract_xai_killed_background_tasks(&call), Vec::new());
        assert_eq!(
            extract_xai_acp_subagent_update(&call),
            Some(subagent(Some(U1), XAiTaskStatus::Running, Some("partial")))
        );
    }

    #[test]
    fn byte_array_output_and_non_uuid_result_id() {
        let call = tc(
            Some("x"),
            Some(AcpToolCallStatus::Completed),
            json!({
                "rawInput": {"variant": "task_output"},
                "rawOutput": {
                    "result": {
                        "task_id": "call-abc-0",
                        "exit_code": 3,
                        "output": [104, 105, 256, 1.9]
                    }
                }
            }),
        );
        assert!(!is_xai_monitor_tool(&call));
        assert_eq!(xai_background_shell_task_id(&call), None);
        assert_eq!(extract_xai_monitor_task_id(&call), None);
        assert!(!is_xai_persistent_monitor(&call));
        assert_eq!(
            extract_xai_background_task_completion(&call),
            vec![mutation(
                "call-abc-0",
                XAiTaskStatus::Failed,
                "hi\u{0}\u{1}"
            )]
        );
        assert_eq!(extract_xai_killed_background_tasks(&call), Vec::new());
        assert_eq!(extract_xai_acp_subagent_update(&call), None);
    }

    #[test]
    fn failed_subagent_poll() {
        let call = tc(
            Some("[subagent: a] poll"),
            Some(AcpToolCallStatus::Failed),
            json!({
                "rawInput": {"task_ids": [U2]},
                "rawOutput": {"text": "Exit Code: 0"}
            }),
        );
        assert!(!is_xai_monitor_tool(&call));
        assert_eq!(xai_background_shell_task_id(&call), None);
        assert_eq!(extract_xai_monitor_task_id(&call), None);
        assert!(!is_xai_persistent_monitor(&call));
        assert_eq!(
            extract_xai_background_task_completion(&call),
            vec![mutation(U2, XAiTaskStatus::Failed, "Exit Code: 0")]
        );
        assert_eq!(extract_xai_killed_background_tasks(&call), Vec::new());
        assert_eq!(
            extract_xai_acp_subagent_update(&call),
            Some(subagent(
                Some(U2),
                XAiTaskStatus::Failed,
                Some("Exit Code: 0")
            ))
        );
    }

    #[test]
    fn negative_exit_code_output_fails() {
        let call = tc(
            Some("y"),
            Some(AcpToolCallStatus::Completed),
            json!({
                "rawInput": {"variant": "TaskOutput", "task_id": U1},
                "rawOutput": {"output_for_prompt": "Exit Code: -05 done"}
            }),
        );
        assert!(!is_xai_monitor_tool(&call));
        assert_eq!(xai_background_shell_task_id(&call), None);
        assert_eq!(extract_xai_monitor_task_id(&call), None);
        assert!(!is_xai_persistent_monitor(&call));
        assert_eq!(
            extract_xai_background_task_completion(&call),
            vec![mutation(U1, XAiTaskStatus::Failed, "Exit Code: -05 done")]
        );
        assert_eq!(extract_xai_killed_background_tasks(&call), Vec::new());
        assert_eq!(
            extract_xai_acp_subagent_update(&call),
            Some(subagent(
                Some(U1),
                XAiTaskStatus::Failed,
                Some("Exit Code: -05 done")
            ))
        );
    }

    #[test]
    fn legacy_kill_reports_unique_task_ids() {
        let call = tc(
            Some("kill_command_or_subagent"),
            Some(AcpToolCallStatus::Completed),
            json!({
                "rawInput": {"task_ids": [" a ", "a", ""], "task_id": "b"},
                "rawOutput": {"outcome": "not_found"}
            }),
        );
        assert!(!is_xai_monitor_tool(&call));
        assert_eq!(xai_background_shell_task_id(&call), None);
        assert_eq!(extract_xai_monitor_task_id(&call), None);
        assert!(!is_xai_persistent_monitor(&call));
        assert_eq!(extract_xai_background_task_completion(&call), Vec::new());
        assert_eq!(
            extract_xai_killed_background_tasks(&call),
            vec![
                mutation("a", XAiTaskStatus::Completed, ""),
                mutation("b", XAiTaskStatus::Completed, ""),
            ]
        );
        assert_eq!(extract_xai_acp_subagent_update(&call), None);
    }

    #[test]
    fn kill_task_already_exited() {
        let call = tc(
            Some("Kill"),
            Some(AcpToolCallStatus::Completed),
            json!({
                "rawInput": {"variant": "KillTask", "taskId": "c"},
                "rawOutput": {"Result": {"outcome": "already_exited"}}
            }),
        );
        assert!(!is_xai_monitor_tool(&call));
        assert_eq!(xai_background_shell_task_id(&call), None);
        assert_eq!(extract_xai_monitor_task_id(&call), None);
        assert!(!is_xai_persistent_monitor(&call));
        assert_eq!(extract_xai_background_task_completion(&call), Vec::new());
        assert_eq!(
            extract_xai_killed_background_tasks(&call),
            vec![mutation("c", XAiTaskStatus::Completed, "")]
        );
        assert_eq!(extract_xai_acp_subagent_update(&call), None);
    }

    #[test]
    fn kill_task_failed_outcome_is_ignored() {
        let call = tc(
            Some("Kill"),
            Some(AcpToolCallStatus::Completed),
            json!({
                "rawInput": {"variant": "killtask", "taskId": "c"},
                "rawOutput": {"outcome": "failed"}
            }),
        );
        assert!(!is_xai_monitor_tool(&call));
        assert_eq!(xai_background_shell_task_id(&call), None);
        assert_eq!(extract_xai_monitor_task_id(&call), None);
        assert!(!is_xai_persistent_monitor(&call));
        assert_eq!(extract_xai_background_task_completion(&call), Vec::new());
        assert_eq!(extract_xai_killed_background_tasks(&call), Vec::new());
        assert_eq!(extract_xai_acp_subagent_update(&call), None);
    }

    #[test]
    fn kill_task_null_outcome_is_present_and_ignored() {
        let call = tc(
            Some("Kill"),
            Some(AcpToolCallStatus::Completed),
            json!({
                "rawInput": {"variant": "KillTask", "taskId": "c"},
                "rawOutput": {"outcome": null}
            }),
        );
        assert!(!is_xai_monitor_tool(&call));
        assert_eq!(xai_background_shell_task_id(&call), None);
        assert_eq!(extract_xai_monitor_task_id(&call), None);
        assert!(!is_xai_persistent_monitor(&call));
        assert_eq!(extract_xai_background_task_completion(&call), Vec::new());
        assert_eq!(extract_xai_killed_background_tasks(&call), Vec::new());
        assert_eq!(extract_xai_acp_subagent_update(&call), None);

        let with_nested = tc(
            Some("Kill"),
            Some(AcpToolCallStatus::Completed),
            json!({
                "rawInput": {"variant": "KillTask", "taskId": "c"},
                "rawOutput": {"outcome": null, "Result": {"outcome": "killed"}}
            }),
        );
        assert_eq!(
            extract_xai_killed_background_tasks(&with_nested),
            Vec::new()
        );
    }

    #[test]
    fn in_progress_kill_is_ignored() {
        let call = tc(
            Some("Kill"),
            Some(AcpToolCallStatus::InProgress),
            json!({
                "rawInput": {"variant": "kill", "task_id": "d"}
            }),
        );
        assert!(!is_xai_monitor_tool(&call));
        assert_eq!(xai_background_shell_task_id(&call), None);
        assert_eq!(extract_xai_monitor_task_id(&call), None);
        assert!(!is_xai_persistent_monitor(&call));
        assert_eq!(extract_xai_background_task_completion(&call), Vec::new());
        assert_eq!(extract_xai_killed_background_tasks(&call), Vec::new());
        assert_eq!(extract_xai_acp_subagent_update(&call), None);
    }

    #[test]
    fn task_spawn_keeps_second_agent_id_line() {
        let call = tc(
            Some("task"),
            Some(AcpToolCallStatus::Completed),
            json!({
                "rawInput": {
                    "prompt": " do it ",
                    "description": " Fix ",
                    "model": "grok-4",
                    "subagent_type": "general"
                },
                "rawOutput": {
                    "text": format!("Result line\n  Agent ID: {U1} (spawned)\nAgent ID: {U2}\nmore")
                }
            }),
        );
        assert!(!is_xai_monitor_tool(&call));
        assert_eq!(xai_background_shell_task_id(&call), None);
        assert_eq!(extract_xai_monitor_task_id(&call), None);
        assert!(!is_xai_persistent_monitor(&call));
        assert_eq!(extract_xai_background_task_completion(&call), Vec::new());
        assert_eq!(extract_xai_killed_background_tasks(&call), Vec::new());
        let mut expected = subagent(
            Some(U1),
            XAiTaskStatus::Completed,
            Some(&format!("Result line\nAgent ID: {U2}\nmore")),
        );
        expected.prompt = "do it".to_owned();
        expected.title = Some("Fix".to_owned());
        expected.model = Some("grok-4".to_owned());
        assert_eq!(extract_xai_acp_subagent_update(&call), Some(expected));
    }

    #[test]
    fn async_spawn_ack_stays_running() {
        let call = tc(
            Some("Tool"),
            Some(AcpToolCallStatus::Completed),
            json!({
                "rawInput": {"variant": "spawn_subagent", "prompt": "p"},
                "rawOutput": {
                    "text": format!("Subagent started in background.\nsubagent_id: {U2}")
                }
            }),
        );
        assert!(!is_xai_monitor_tool(&call));
        assert_eq!(xai_background_shell_task_id(&call), None);
        assert_eq!(extract_xai_monitor_task_id(&call), None);
        assert!(!is_xai_persistent_monitor(&call));
        assert_eq!(extract_xai_background_task_completion(&call), Vec::new());
        assert_eq!(extract_xai_killed_background_tasks(&call), Vec::new());
        let mut expected = subagent(Some(U2), XAiTaskStatus::Running, None);
        expected.prompt = "p".to_owned();
        assert_eq!(extract_xai_acp_subagent_update(&call), Some(expected));
    }

    #[test]
    fn in_progress_spawn_without_output() {
        let call = tc(
            Some("Tool"),
            Some(AcpToolCallStatus::InProgress),
            json!({
                "rawInput": {"subagentType": "x"}
            }),
        );
        assert!(!is_xai_monitor_tool(&call));
        assert_eq!(xai_background_shell_task_id(&call), None);
        assert_eq!(extract_xai_monitor_task_id(&call), None);
        assert!(!is_xai_persistent_monitor(&call));
        assert_eq!(extract_xai_background_task_completion(&call), Vec::new());
        assert_eq!(extract_xai_killed_background_tasks(&call), Vec::new());
        assert_eq!(
            extract_xai_acp_subagent_update(&call),
            Some(subagent(None, XAiTaskStatus::Running, None))
        );
    }

    #[test]
    fn get_output_non_uuid_structured_id_skips_subagent() {
        let call = tc(
            Some("get_command_or_subagent_output"),
            Some(AcpToolCallStatus::Completed),
            json!({
                "rawInput": {},
                "rawOutput": {"Result": {"task_id": "call-1-2", "status": "completed"}}
            }),
        );
        assert!(!is_xai_monitor_tool(&call));
        assert_eq!(xai_background_shell_task_id(&call), None);
        assert_eq!(extract_xai_monitor_task_id(&call), None);
        assert!(!is_xai_persistent_monitor(&call));
        assert_eq!(
            extract_xai_background_task_completion(&call),
            vec![mutation("call-1-2", XAiTaskStatus::Completed, "")]
        );
        assert_eq!(extract_xai_killed_background_tasks(&call), Vec::new());
        assert_eq!(extract_xai_acp_subagent_update(&call), None);
    }

    #[test]
    fn get_output_non_uuid_request_ids_produce_nothing() {
        let call = tc(
            Some("get_command_or_subagent_output"),
            Some(AcpToolCallStatus::Completed),
            json!({
                "rawInput": {"task_ids": ["nope"]},
                "rawOutput": {"text": "Status: completed"}
            }),
        );
        assert!(!is_xai_monitor_tool(&call));
        assert_eq!(xai_background_shell_task_id(&call), None);
        assert_eq!(extract_xai_monitor_task_id(&call), None);
        assert!(!is_xai_persistent_monitor(&call));
        assert_eq!(extract_xai_background_task_completion(&call), Vec::new());
        assert_eq!(extract_xai_killed_background_tasks(&call), Vec::new());
        assert_eq!(extract_xai_acp_subagent_update(&call), None);
    }

    #[test]
    fn spawn_failed_with_invalid_agent_id() {
        let call = tc(
            Some("Spawn Subagent now"),
            Some(AcpToolCallStatus::Failed),
            json!({
                "rawOutput": {"text": format!("Agent ID: {U1}x")}
            }),
        );
        assert!(!is_xai_monitor_tool(&call));
        assert_eq!(xai_background_shell_task_id(&call), None);
        assert_eq!(extract_xai_monitor_task_id(&call), None);
        assert!(!is_xai_persistent_monitor(&call));
        assert_eq!(extract_xai_background_task_completion(&call), Vec::new());
        assert_eq!(extract_xai_killed_background_tasks(&call), Vec::new());
        assert_eq!(
            extract_xai_acp_subagent_update(&call),
            Some(subagent(None, XAiTaskStatus::Failed, None))
        );
    }

    fn assert_normalized(
        call: &AcpToolCallState,
        title: Option<&str>,
        status: Option<AcpToolCallStatus>,
        expected_data: Option<&str>,
    ) {
        let normalized = normalize_xai_acp_tool_call_state(call);
        assert_eq!(normalized.title, title.map(str::to_owned));
        assert_eq!(normalized.status, status);
        let actual = serde_json::to_string(&normalized.data).unwrap();
        match expected_data {
            Some(expected) => assert_eq!(actual, expected),
            None => assert_eq!(actual, serde_json::to_string(&call.data).unwrap()),
        }
    }

    #[test]
    fn normalize_use_tool_mcp_success() {
        let call = tc(
            Some("Tool"),
            Some(AcpToolCallStatus::Completed),
            json!({
                "meta": {"x.ai/tool": {"name": "use_tool"}, "other": 1},
                "rawInput": {"tool_name": "t3-code__thread_list", "tool_input": {"a": 1}},
                "rawOutput": {"type": "MCP", "output": {"OkayOutput": "ok text"}}
            }),
        );
        assert_normalized(
            &call,
            Some("Tool"),
            Some(AcpToolCallStatus::Completed),
            Some(
                r#"{"toolCallId":"call-1","meta":{"x.ai/tool":{"name":"use_tool"},"other":1,"is_mcp_tool_call":true},"rawInput":{"server":"t3-code","tool":"thread_list","arguments":{"a":1}},"rawOutput":{"content":[{"type":"text","text":"ok text"}]}}"#,
            ),
        );
    }

    #[test]
    fn normalize_mcp_error_without_separator_keeps_input() {
        let call = tc(
            None,
            Some(AcpToolCallStatus::Completed),
            json!({
                "meta": {"x.ai/tool": {"name": "use_tool"}},
                "rawInput": {"tool_name": "__x"},
                "rawOutput": {"type": "MCP", "output": {"Error": "bad"}}
            }),
        );
        assert_normalized(
            &call,
            None,
            Some(AcpToolCallStatus::Completed),
            Some(
                r#"{"toolCallId":"call-1","meta":{"x.ai/tool":{"name":"use_tool"}},"rawInput":{"tool_name":"__x"},"rawOutput":{"isError":true,"content":[{"type":"text","text":"bad"}]}}"#,
            ),
        );
    }

    #[test]
    fn normalize_bash_exit_code_zero_with_empty_output_stays_running() {
        let call = tc(
            Some("terminal"),
            Some(AcpToolCallStatus::Completed),
            json!({
                "rawInput": {"description": "watch build", "variant": "Monitor"},
                "rawOutput": {"type": "bash", "exit_code": 0, "text": ""}
            }),
        );
        assert_normalized(
            &call,
            Some("Monitor: watch build"),
            Some(AcpToolCallStatus::InProgress),
            None,
        );
    }

    #[test]
    fn normalize_command_splitting_surrogate_pair_truncates_at_76() {
        let command = format!("{}😀{}", "a".repeat(76), "b".repeat(10));
        let title = format!("{}...", "a".repeat(76));
        let call = tc(
            Some("tool call"),
            Some(AcpToolCallStatus::Completed),
            json!({
                "rawInput": {"command": command},
                "rawOutput": {"type": "Bash", "exitCode": 2.0}
            }),
        );
        assert_normalized(&call, Some(&title), Some(AcpToolCallStatus::Failed), None);
    }

    #[test]
    fn normalize_command_keeps_astral_and_uses_fractional_skip() {
        let command = format!("{}😀{}", "a".repeat(75), "b".repeat(10));
        let title = format!("{}😀...", "a".repeat(75));
        let call = tc(
            Some(""),
            Some(AcpToolCallStatus::Completed),
            json!({
                "rawInput": {"command": command},
                "rawOutput": {"type": "bash", "code": 0, "exit_code": 1.5, "text": "out"}
            }),
        );
        assert_normalized(
            &call,
            Some(&title),
            Some(AcpToolCallStatus::Completed),
            None,
        );
    }

    #[test]
    fn normalize_cursor_task_title() {
        let call = tc(
            Some(" Tool "),
            Some(AcpToolCallStatus::Completed),
            json!({"rawInput": {"variant": "cursorTask"}}),
        );
        assert_normalized(
            &call,
            Some("Task"),
            Some(AcpToolCallStatus::Completed),
            None,
        );
    }

    #[test]
    fn normalize_monitor_ack_text_stays_running() {
        let call = tc(
            Some("Monitor logs"),
            Some(AcpToolCallStatus::Completed),
            json!({
                "rawOutput": {"type": "Text", "text": format!("monitor started (task {U1})")}
            }),
        );
        assert_normalized(
            &call,
            Some("Monitor logs"),
            Some(AcpToolCallStatus::InProgress),
            None,
        );
    }

    #[test]
    fn normalize_structured_monitor_stays_running() {
        let call = tc(
            Some("Monitor logs"),
            Some(AcpToolCallStatus::Completed),
            json!({"rawOutput": {"type": "monitor"}}),
        );
        assert_normalized(
            &call,
            Some("Monitor logs"),
            Some(AcpToolCallStatus::InProgress),
            None,
        );
    }

    #[test]
    fn normalize_pending_bash_keeps_status() {
        let call = tc(
            Some("TOOL"),
            Some(AcpToolCallStatus::Pending),
            json!({
                "rawInput": {"variant": "TaskOutput"},
                "rawOutput": {"type": "bash", "exit_code": 1}
            }),
        );
        assert_normalized(
            &call,
            Some("Task output"),
            Some(AcpToolCallStatus::Pending),
            None,
        );
    }

    #[test]
    fn normalize_background_task_title_from_command() {
        let call = tc(
            Some("Terminal"),
            Some(AcpToolCallStatus::Completed),
            json!({
                "rawOutput": {
                    "command": " ls -la ",
                    "type": "BackgroundTaskStarted",
                    "task_id": "z"
                }
            }),
        );
        assert_normalized(
            &call,
            Some("ls -la"),
            Some(AcpToolCallStatus::InProgress),
            None,
        );
    }

    #[test]
    fn normalize_monitor_description_without_double_prefix() {
        let call = tc(
            None,
            None,
            json!({"rawInput": {"description": "Monitor things", "variant": "monitor"}}),
        );
        assert_normalized(&call, Some("Monitor things"), None, None);
    }

    #[test]
    fn normalize_custom_variant_title() {
        let call = tc(None, None, json!({"rawInput": {"variant": "Custom_V"}}));
        assert_normalized(&call, Some("custom_v"), None, None);
    }
}

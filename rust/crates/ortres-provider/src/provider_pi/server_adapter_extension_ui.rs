#![allow(dead_code)]

//! Port of the `packages/provider-pi/src/server/adapter.ts` extension-UI
//! group (lines 105–110 status constants, 416–445 pending-prompt types and
//! `piApprovalRequestKind`, 828–882 extension-status updates, 1792–1845
//! system notice + queue clearing, 1847–2027 `handleExtensionUiRequest`,
//! 2029–2065 `emitExtensionError`, and 4448–4592 `piExtensionDisplayName`,
//! `piQuestion`, rpiv ask-user reconstruction). Slice 8 of #1432 (C8).
//! Events/records are JSON over injected emit/send slices; ids/clock and
//! the `ChildProcessSpawner` are later ports. The rest of `adapter.ts`
//! (4666 lines) is left for following sub-slices.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::{Value, json};

use crate::server_adapter_stream::{
    ActivePiTurn, PI_PROVIDER, PiIdDeriver, base_item_fields, emit_item_node, item_ordinal,
    provider_ref,
};
use crate::server_rpc::{pi_record_field, pi_record_number, pi_record_string};

/// `MAX_EXTENSION_STATUSES` (line 105).
pub const MAX_EXTENSION_STATUSES: usize = 32;
/// `MAX_EXTENSION_STATUS_KEY_LENGTH` (line 106).
pub const MAX_EXTENSION_STATUS_KEY_LENGTH: usize = 256;
/// `MAX_EXTENSION_STATUS_TEXT_LENGTH` (line 107).
pub const MAX_EXTENSION_STATUS_TEXT_LENGTH: usize = 4_096;
/// `PI_FILE_CHANGE_TOOLS` tool names that classify an approval as file-change
/// (`mcpExtensionSource.ts`); Pi's own tool names reaching `piApprovalRequestKind`.
pub const PI_FILE_CHANGE_TOOLS: &[&str] = &["edit", "write"];

/// `piApprovalRequestKind` (lines 439–445).
pub fn pi_approval_request_kind(title: &str) -> &'static str {
    let tool_name = {
        let trimmed = title
            .strip_prefix("Allow ")
            .and_then(|rest| rest.strip_suffix('?'));
        trimmed.filter(|name| !name.contains(char::is_whitespace))
    };
    match tool_name {
        Some(name) if PI_FILE_CHANGE_TOOLS.contains(&name) => "file-change",
        _ => "command",
    }
}

/// `piExtensionDisplayName` (lines 4448–4455).
pub fn pi_extension_display_name(extension_path: Option<&str>) -> String {
    let Some(path) = extension_path else {
        return "Pi extension".to_string();
    };
    let normalized = path.replace('\\', "/");
    let segments: Vec<&str> = normalized
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    let file_name = segments
        .last()
        .map(|name| {
            name.rsplit_once('.')
                .filter(|(_, ext)| !ext.is_empty())
                .map(|(stem, _)| stem)
                .unwrap_or(name)
                .to_string()
        })
        .unwrap_or_default();
    // Pi loads a directory extension from its index file; the folder names it.
    let name = if file_name == "index" {
        segments
            .iter()
            .nth_back(1)
            .map(|segment| segment.to_string())
            .unwrap_or(file_name)
    } else {
        file_name
    };
    if name.is_empty() {
        "Pi extension".to_string()
    } else {
        name
    }
}

fn js_trim(value: &str) -> &str {
    value.trim_matches(|c: char| {
        matches!(
            c,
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
    })
}

pub fn js_string_slice(value: &str, max_units: usize) -> String {
    // String.prototype.slice counts UTF-16 code units.
    let mut units = 0usize;
    let mut out = String::new();
    for character in value.chars() {
        let width = character.len_utf16();
        if units + width > max_units {
            break;
        }
        units += width;
        out.push(character);
    }
    out
}

/// `stripVTControlCharacters` (`node:util`) then `/\p{Cc}/gu` → space, then
/// trim, then slice (lines 846–854): control chars become single spaces.
fn sanitize_extension_status_text(raw: &str) -> String {
    let sliced = js_string_slice(raw, MAX_EXTENSION_STATUS_TEXT_LENGTH * 4);
    let cleaned: String = sliced
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    js_string_slice(js_trim(&cleaned), MAX_EXTENSION_STATUS_TEXT_LENGTH)
}

/// One extension status entry (`{key, text}`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionStatus {
    pub key: String,
    pub text: String,
}

/// `updateExtensionStatus` core (lines 828–876) over the session status list.
/// Returns `Ok(true)` when the list changed (caller emits `provider_session.updated`).
pub fn update_extension_statuses(
    statuses: &mut Vec<ExtensionStatus>,
    previous_reset_keys: &HashSet<String>,
    touched: &mut HashSet<String>,
    event: &Value,
    stopped: bool,
) -> bool {
    if stopped {
        return false;
    }
    let Some(key) = pi_record_string(event, "statusKey") else {
        return false;
    };
    let raw_text = pi_record_field(event, "statusText");
    if js_trim(key).is_empty()
        || key.chars().count() > MAX_EXTENSION_STATUS_KEY_LENGTH
        || matches!(raw_text, Some(value) if !value.is_string())
    {
        return false;
    }
    let text = match raw_text.and_then(Value::as_str) {
        Some(raw) => sanitize_extension_status_text(raw),
        None => String::new(),
    };
    if previous_reset_keys.contains(key) {
        touched.insert(key.to_string());
    }
    let index = statuses.iter().position(|status| status.key == key);
    match index {
        None => {
            if text.is_empty() || statuses.len() >= MAX_EXTENSION_STATUSES {
                return false;
            }
            statuses.push(ExtensionStatus {
                key: key.to_string(),
                text,
            });
            true
        }
        Some(position) => {
            if statuses[position].text == text {
                return false;
            }
            if text.is_empty() {
                statuses.remove(position);
            } else {
                statuses[position].text = text;
            }
            true
        }
    }
}

/// `clearExtensionStatuses` core (lines 878–882): reports whether it changed.
pub fn clear_extension_statuses(statuses: &mut Vec<ExtensionStatus>) -> bool {
    if statuses.is_empty() {
        return false;
    }
    statuses.clear();
    true
}

/// `piQuestion` (lines 4463–4500).
pub fn pi_question(question_id: &str, method: &str, title: &str, event: &Value) -> Value {
    let options: Vec<Value> = if method == "select"
        && let Some(Value::Array(raw_options)) = pi_record_field(event, "options")
    {
        raw_options
            .iter()
            .filter_map(Value::as_str)
            .map(|option| {
                let label = if option.is_empty() {
                    "Empty value"
                } else {
                    option
                };
                json!({"label": label, "description": label, "value": option})
            })
            .collect()
    } else if method == "editor" {
        Vec::new()
    } else {
        vec![json!({
            "label": "Submit empty value",
            "description": "Send an empty string to the extension.",
            "value": "",
        })]
    };
    // Pi's select and editor dialogs carry only a title, so show it once, as the question.
    // Extensions may send a blank placeholder, which is not a valid question.
    let detail = [
        pi_record_string(event, "message"),
        pi_record_string(event, "placeholder"),
    ]
    .into_iter()
    .flatten()
    .find(|value| !js_trim(value).is_empty());
    let question_title = if js_trim(title).is_empty() {
        "Question".to_string()
    } else {
        title.to_string()
    };
    let mut question = json!({
        "id": question_id,
        "header": if detail.is_none() { "Question" } else { question_title.as_str() },
        "question": match detail { Some(text) => text, None => question_title.as_str() },
        "options": options,
    });
    if method == "editor"
        && let Value::Object(map) = &mut question
    {
        map.insert(
            "initialAnswer".to_string(),
            json!(pi_record_string(event, "prefill").unwrap_or("")),
        );
    }
    question
}

fn rpiv_field(input: &Value, key: &str) -> Option<String> {
    pi_record_string(input, key).map(|value| value.replace("\r\n", "\n").replace('\r', ""))
}

/// `${rpivField(input, key)}`: the extension's own template prints a missing field the same way.
fn rpiv_text(input: &Value, key: &str) -> String {
    rpiv_field(input, key).unwrap_or_else(|| "undefined".to_string())
}

fn rpiv_option_line(option: &Value, index: usize) -> String {
    format!(
        "{}. {} — {}",
        index + 1,
        rpiv_text(option, "label"),
        rpiv_text(option, "description")
    )
}

/// The extension folds option previews into the select title, the only place clients show them.
fn rpiv_preview_block(options: &[Value]) -> String {
    let blocks: Vec<String> = options
        .iter()
        .enumerate()
        .filter_map(|(index, option)| {
            let preview = rpiv_field(option, "preview")?;
            if preview.is_empty() {
                return None;
            }
            Some(format!(
                "--- {}. {} preview ---\n{}",
                index + 1,
                rpiv_text(option, "label"),
                js_string_slice(&preview, 600)
            ))
        })
        .collect();
    if blocks.is_empty() {
        String::new()
    } else {
        format!("\n\n{}", blocks.join("\n\n"))
    }
}

/// Mirrors the extension's `prepareQuestionArguments`: some models JSON-encode nested args.
fn rpiv_decoded(value: &Value, expect_array: bool) -> Value {
    let Value::String(text) = value else {
        return value.clone();
    };
    let Ok(parsed) = serde_json::from_str::<Value>(text) else {
        return value.clone();
    };
    let matches = if expect_array {
        parsed.is_array()
    } else {
        parsed.is_object()
    };
    if matches { parsed } else { value.clone() }
}

/// `PiCustomAnswerRoute` (lines 433–437).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PiCustomAnswerRoute {
    pub lines: Vec<Value>,
    pub sentinel: String,
    pub follow_up_title_prefix: String,
}

/// `@juicesharp/rpiv-ask-user-question` single-select reconstruction
/// (`piAskUserSingleSelectQuestion`, lines 4538–4592).
pub fn pi_ask_user_single_select_question(
    question_id: &str,
    title: &str,
    event: &Value,
    tool_args: &serde_json::Map<String, Value>,
) -> Option<(Value, PiCustomAnswerRoute)> {
    let Value::Array(lines) = pi_record_field(event, "options")? else {
        return None;
    };
    if lines.len() < 2 {
        return None;
    }
    let sentinel = lines.last()?.as_str()?.to_string();
    for args in tool_args.values() {
        let Some(encoded_questions) = pi_record_field(args, "questions") else {
            continue;
        };
        let questions_value = rpiv_decoded(encoded_questions, true);
        let Value::Array(questions) = questions_value else {
            continue;
        };
        for entry in &questions {
            let question = rpiv_decoded(entry, false);
            if !question.is_object() {
                continue;
            }
            let Some(text) = rpiv_field(&question, "question") else {
                continue;
            };
            let header = rpiv_field(&question, "header").filter(|header| !header.is_empty());
            if pi_record_field(&question, "multiSelect") == Some(&Value::Bool(true))
                || js_trim(&text).is_empty()
            {
                continue;
            }
            let prefix = match &header {
                Some(header) => format!("[{header}] "),
                None => String::new(),
            };
            if !title.starts_with(&format!("{prefix}{text}")) {
                continue;
            }
            let options_value = pi_record_field(&question, "options")
                .cloned()
                .unwrap_or(Value::Null);
            let encoded = rpiv_decoded(&options_value, true);
            let Value::Array(encoded_options) = encoded else {
                continue;
            };
            if encoded_options.len() != lines.len() - 1 {
                continue;
            }
            let options: Vec<Value> = encoded_options
                .iter()
                .map(|option| rpiv_decoded(option, false))
                .collect();
            let body = format!("{text}{}", rpiv_preview_block(&options));
            if title != format!("{prefix}{body}") {
                continue;
            }
            if !options.iter().enumerate().all(|(index, option)| {
                lines[index].as_str() == Some(rpiv_option_line(option, index).as_str())
            }) {
                continue;
            }
            let question_value = json!({
                "id": question_id,
                "header": header.as_deref().map(js_trim).filter(|value| !value.is_empty()).unwrap_or("Question"),
                "question": js_trim(&body),
                "options": options.iter().enumerate().map(|(index, option)| {
                    let raw_label = rpiv_field(option, "label");
                    let label = raw_label.as_deref().map(js_trim).filter(|value| !value.is_empty())
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("Option {}", index + 1));
                    let description = rpiv_field(option, "description")
                        .as_deref()
                        .map(js_trim)
                        .filter(|value| !value.is_empty())
                        .map(str::to_string)
                        .unwrap_or_else(|| label.clone());
                    json!({
                        "label": label,
                        "description": description,
                        "value": rpiv_option_line(option, index),
                    })
                }).collect::<Vec<Value>>(),
            });
            let tail_lines: Vec<&str> = lines[..lines.len() - 1]
                .iter()
                .filter_map(Value::as_str)
                .collect();
            return Some((
                question_value,
                PiCustomAnswerRoute {
                    lines: lines.clone(),
                    sentinel,
                    follow_up_title_prefix: format!(
                        "{prefix}{text}\n\n{}\n\n",
                        tail_lines.join("\n")
                    ),
                },
            ));
        }
    }
    None
}

/// `piUiResponse` (lines 4594–4608).
pub fn pi_ui_response(
    method: &str,
    question_id: &str,
    decision: Option<&str>,
    answers: Option<&Value>,
) -> Value {
    if method == "confirm" {
        return match decision {
            Some("accept") | Some("acceptForSession") => json!({"confirmed": true}),
            Some("decline") => json!({"confirmed": false}),
            _ => json!({"cancelled": true}),
        };
    }
    let answer = answers.and_then(|value| pi_record_field(value, question_id));
    // RPC distinguishes empty dialog values from cancellation (undefined).
    match answer {
        Some(Value::String(text)) => json!({"value": text}),
        _ => json!({"cancelled": true}),
    }
}

/// Emit slice (`emit`): appends one provider-adapter event.
pub type EmitFn = Arc<dyn Fn(Value) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// Connection send slice (`connection.send`).
pub type SendRecordFn =
    Arc<dyn Fn(Value) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> + Send + Sync>;

/// Clock slice (`DateTime.now` ISO): injected for determinism.
pub type NowIsoFn = Arc<dyn Fn() -> String + Send + Sync>;

/// Runtime-request allocator slice (`idAllocator.allocate.runtimeRequest`).
pub type AllocateRuntimeRequestFn = Arc<dyn Fn(&str, Option<&str>, &str) -> String + Send + Sync>;

/// Approval-node / turn-item id derivation (slice 7 deriver + approval ids).
#[derive(Clone)]
pub struct PiUiIds {
    pub base: PiIdDeriver,
    pub allocate_runtime_request: AllocateRuntimeRequestFn,
    pub approval_node: Arc<dyn Fn(&str) -> String + Send + Sync>,
    pub approval_turn_item: Arc<dyn Fn(&str) -> String + Send + Sync>,
}

/// `emitSystemNotice` (lines 1792–1813).
pub async fn emit_system_notice(
    emit: &EmitFn,
    ids: &PiIdDeriver,
    turn: &mut ActivePiTurn,
    native_item_id: &str,
    message: &str,
    level: Option<&str>,
    now_iso: &NowIsoFn,
) {
    let emitted_at = now_iso();
    emit_item_node(
        emit,
        ids,
        turn,
        native_item_id,
        "system",
        "completed",
        &emitted_at,
        Some(&emitted_at),
        None,
    )
    .await;
    let mut turn_item = base_item_fields(ids, turn, native_item_id, &emitted_at, &emitted_at, None);
    if let Value::Object(map) = &mut turn_item {
        map.insert("status".to_string(), json!("completed"));
        map.insert("completedAt".to_string(), json!(emitted_at));
        map.insert("title".to_string(), json!(message));
        map.insert("type".to_string(), json!("system_notice"));
        map.insert("message".to_string(), json!(message));
        if let Some(level) = level {
            map.insert("level".to_string(), json!(level));
        }
    }
    emit(json!({
        "type": "turn_item.updated",
        "driver": PI_PROVIDER,
        "turnItem": turn_item,
    }))
    .await;
}

/// `clearNativeQueue` cleared-text collection (lines 1817–1828): steering and
/// followUp string arrays joined in order.
pub fn cleared_queue_texts(data: &Value) -> Vec<String> {
    ["steering", "followUp"]
        .iter()
        .flat_map(|key| match pi_record_field(data, key) {
            Some(Value::Array(texts)) => texts
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect::<Vec<_>>(),
            _ => Vec::new(),
        })
        .collect()
}

/// `clearNativeQueue` notice message (lines 1834–1841).
pub fn queue_cleared_message(cleared: &[String]) -> String {
    let mut parts = vec![format!(
        "Stop cleared {} queued {} Pi had not read:{}",
        cleared.len(),
        if cleared.len() == 1 {
            "message"
        } else {
            "messages"
        },
        ""
    )];
    // Image-only messages come back as empty text.
    parts.extend(cleared.iter().filter(|text| !text.is_empty()).cloned());
    js_string_slice(&parts.join("\n\n"), 2_000)
}

/// Extension-UI host state (thread/session pieces this group reads).
#[derive(Debug, Clone, Default)]
pub struct PiExtensionUiHost {
    pub active_turn_present: bool,
    pub session_approvals: HashSet<String>,
    pub custom_answer_follow_ups: HashMap<String, Vec<Value>>,
    pub subagent_async_present: bool,
}

/// Expiry for a pending prompt (lines 1910–1915): zero means no timeout,
/// negatives expire immediately.
pub fn pi_prompt_expires_at(timeout: Option<f64>, created_epoch_ms: i64) -> Option<i64> {
    match timeout {
        None | Some(0.0) => None,
        Some(value) => Some(created_epoch_ms + value.max(0.0) as i64),
    }
}

/// Decision for `handleExtensionUiRequest` (lines 1847–2027), as data so the
/// emission order stays in one place.
#[derive(Debug, Clone, PartialEq)]
pub enum PiExtensionUiAction {
    /// `notify` → system notice (text, level).
    Notify { text: String, level: String },
    /// `setWidget` subagent-async → update async subagents.
    UpdateAsyncSubagents,
    /// Unknown method: debug log and ignore.
    Ignore { method: String },
    /// Missing native request id.
    IgnoreMissingId,
    /// Queued custom-answer follow-up value.
    SendFollowUp { value: String },
    /// Duplicate confirm auto-accepts.
    SendConfirmed,
    /// New pending prompt (records built by `build_pending_prompt_events`).
    CreatePending { request_id: String },
}

/// `approvalKey` (line 1898): `${title.length}:${title}${message}`.
pub fn pi_approval_key(title: &str, message: &str) -> String {
    format!("{}:{title}{message}", title.chars().count())
}

/// Longest custom-answer follow-up prefix match (lines 1880–1889).
pub fn longest_follow_up_prefix<'a>(
    prefixes: &'a [String],
    input_title: &str,
) -> Option<&'a String> {
    prefixes
        .iter()
        .filter(|prefix| input_title.starts_with(prefix.as_str()))
        .max_by_key(|prefix| prefix.chars().count())
}

/// Classify an extension-UI request (pure part of lines 1847–1906).
pub fn classify_extension_ui_request(
    event: &Value,
    host: &PiExtensionUiHost,
    has_active_turn: bool,
) -> PiExtensionUiAction {
    let Some(method) = pi_record_string(event, "method") else {
        return PiExtensionUiAction::IgnoreMissingId;
    };
    if method == "notify" {
        let message = pi_record_string(event, "message").unwrap_or("");
        if !has_active_turn || message.is_empty() {
            return PiExtensionUiAction::IgnoreMissingId;
        }
        let notify_type = pi_record_string(event, "notifyType");
        let level = match notify_type {
            Some("warning") => "warning",
            Some("error") => "error",
            _ => "info",
        }
        .to_string();
        return PiExtensionUiAction::Notify {
            text: message.to_string(),
            level,
        };
    }
    if method == "setWidget" && pi_record_string(event, "widgetKey") == Some("subagent-async") {
        return PiExtensionUiAction::UpdateAsyncSubagents;
    }
    if !matches!(method, "select" | "confirm" | "input" | "editor") {
        return PiExtensionUiAction::Ignore {
            method: method.to_string(),
        };
    }
    if pi_record_string(event, "id").is_none() {
        return PiExtensionUiAction::IgnoreMissingId;
    }
    // The extension's follow-up input has an empty placeholder; its multi-select input does not.
    let input_title = if method == "input"
        && pi_record_field(event, "placeholder") == Some(&Value::String(String::new()))
    {
        pi_record_string(event, "title").unwrap_or("").to_string()
    } else {
        String::new()
    };
    let prefixes: Vec<String> = host.custom_answer_follow_ups.keys().cloned().collect();
    if let Some(prefix) = longest_follow_up_prefix(&prefixes, &input_title) {
        let queued = host
            .custom_answer_follow_ups
            .get(prefix)
            .cloned()
            .unwrap_or_default();
        let value = queued
            .first()
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        return PiExtensionUiAction::SendFollowUp { value };
    }
    let approval_title = pi_record_string(event, "title").unwrap_or("");
    let approval_key = pi_approval_key(
        approval_title,
        pi_record_string(event, "message").unwrap_or(""),
    );
    if method == "confirm" && host.session_approvals.contains(&approval_key) {
        return PiExtensionUiAction::SendConfirmed;
    }
    PiExtensionUiAction::CreatePending {
        request_id: String::new(),
    }
}

/// Pending prompt record (lines 1990–2001); nested shapes as JSON.
#[derive(Debug, Clone, PartialEq)]
pub struct PiPendingPrompt {
    pub native_request_id: String,
    pub method: String,
    pub question_id: String,
    pub approval_key: String,
    pub expires_at: Option<i64>,
    pub runtime_request: Value,
    pub node: Value,
    pub turn_item: Value,
    pub custom_answer_route: Option<PiCustomAnswerRoute>,
}

/// Build the pending-prompt records for a new select/confirm/input/editor
/// request (lines 1907–2001). `turn` supplies ids/ordinal when active.
#[allow(clippy::too_many_arguments)]
pub fn build_pending_prompt(
    ids: &PiUiIds,
    mut turn: Option<&mut ActivePiTurn>,
    tool_args: &serde_json::Map<String, Value>,
    event: &Value,
    thread_id_fallback: &str,
    app_thread_id: Option<&str>,
    provider_thread_id: Option<&str>,
    provider_session_id: &str,
    created_at: &str,
    created_epoch_ms: i64,
) -> PiPendingPrompt {
    let method = pi_record_string(event, "method").unwrap_or("").to_string();
    let native_request_id = pi_record_string(event, "id").unwrap_or("").to_string();
    let title = pi_record_string(event, "title")
        .unwrap_or(&method)
        .to_string();
    let thread_id = match (turn.as_ref(), app_thread_id) {
        (Some(turn), _) => turn.thread_id.clone(),
        (None, Some(app)) => app.to_string(),
        (None, None) => thread_id_fallback.to_string(),
    };
    let provider_turn_id = turn.as_ref().map(|turn| turn.provider_turn_id.clone());
    let request_id = (ids.allocate_runtime_request)(
        PI_PROVIDER,
        provider_turn_id.as_deref(),
        &native_request_id,
    );
    let node_id = (ids.approval_node)(&request_id);
    let timeout = pi_record_number(event, "timeout");
    let expires_at = pi_prompt_expires_at(timeout, created_epoch_ms);
    let runtime_request = json!({
        "id": request_id,
        "nodeId": node_id,
        "providerTurnId": provider_turn_id,
        "nativeRequestRef": provider_ref(&native_request_id, "strong"),
        "kind": if method == "confirm" { "command" } else { "user_input" },
        "status": "pending",
        "responseCapability": {"type": "live", "providerSessionId": provider_session_id},
        "createdAt": created_at,
        "resolvedAt": null,
    });
    let node = json!({
        "id": node_id,
        "threadId": thread_id,
        "runId": turn.as_ref().map(|turn| turn.run_id.clone()),
        "parentNodeId": turn.as_ref().map(|turn| turn.root_node_id.clone()),
        "rootNodeId": turn.as_ref().map(|turn| turn.root_node_id.clone()).unwrap_or_else(|| node_id.clone()),
        "kind": if method == "confirm" { "approval_request" } else { "user_input_request" },
        "status": "waiting",
        "countsForRun": false,
        "providerThreadId": provider_thread_id,
        "providerTurnId": provider_turn_id,
        "nativeItemRef": provider_ref(&native_request_id, "strong"),
        "runtimeRequestId": request_id,
        "checkpointScopeId": null,
        "startedAt": created_at,
        "completedAt": null,
    });
    let ordinal = match turn.as_mut() {
        Some(turn) => item_ordinal(turn, &native_request_id),
        None => 0,
    };
    let mut item_base = json!({
        "id": (ids.approval_turn_item)(&request_id),
        "threadId": thread_id,
        "runId": turn.as_ref().map(|turn| turn.run_id.clone()),
        "nodeId": node_id,
        "providerThreadId": provider_thread_id,
        "providerTurnId": provider_turn_id,
        "nativeItemRef": provider_ref(&native_request_id, "strong"),
        "parentItemId": null,
        "ordinal": ordinal,
        "status": "waiting",
        "title": title,
        "startedAt": created_at,
        "completedAt": null,
        "updatedAt": created_at,
    });
    let ask_user = if method == "select" && turn.is_some() {
        pi_ask_user_single_select_question(&native_request_id, &title, event, tool_args)
    } else {
        None
    };
    if method == "confirm" {
        if let Value::Object(map) = &mut item_base {
            map.insert("type".to_string(), json!("approval_request"));
            map.insert("requestId".to_string(), json!(request_id));
            map.insert(
                "requestKind".to_string(),
                json!(pi_approval_request_kind(&title)),
            );
            map.insert(
                "prompt".to_string(),
                json!(pi_record_string(event, "message").unwrap_or(&title)),
            );
        }
    } else {
        let question = match &ask_user {
            Some((question, _route)) => question.clone(),
            None => pi_question(&native_request_id, &method, &title, event),
        };
        if let Value::Object(map) = &mut item_base {
            map.insert("type".to_string(), json!("user_input_request"));
            map.insert("requestId".to_string(), json!(request_id));
            map.insert("questions".to_string(), json!([question]));
        }
    }
    PiPendingPrompt {
        native_request_id: native_request_id.clone(),
        method: method.clone(),
        question_id: native_request_id.clone(),
        approval_key: pi_approval_key(&title, pi_record_string(event, "message").unwrap_or("")),
        expires_at,
        runtime_request,
        node,
        turn_item: item_base,
        custom_answer_route: ask_user.map(|(_question, route)| route),
    }
}

/// `handleExtensionUiRequest` emission for a created pending prompt
/// (lines 2002–2026): runtime_request/node/turn_item updates in order.
pub async fn emit_pending_prompt(emit: &EmitFn, pending: &PiPendingPrompt, thread_id: &str) {
    emit(json!({
        "type": "runtime_request.updated",
        "driver": PI_PROVIDER,
        "threadId": thread_id,
        "runtimeRequest": pending.runtime_request,
    }))
    .await;
    emit(json!({
        "type": "node.updated",
        "driver": PI_PROVIDER,
        "node": pending.node,
    }))
    .await;
    emit(json!({
        "type": "turn_item.updated",
        "driver": PI_PROVIDER,
        "turnItem": pending.turn_item,
    }))
    .await;
}

/// `emitExtensionError` failure payload (lines 2040–2051): name/event/detail
/// joined; the typed `makeProviderFailure` port is a later slice.
pub fn extension_error_message(event: &Value) -> (String, String) {
    let extension_name = pi_extension_display_name(pi_record_string(event, "extensionPath"));
    let extension_event = pi_record_string(event, "event");
    let detail = pi_record_string(event, "error").map(js_trim);
    let mut message = format!(
        "{extension_name} failed{}.",
        extension_event
            .map(|event_name| format!(" during {event_name}"))
            .unwrap_or_default()
    );
    if let Some(detail) = detail
        && !detail.is_empty()
    {
        message.push_str("\n\n");
        message.push_str(&js_string_slice(detail, 2_000));
    }
    (extension_name, message)
}

/// `emitExtensionError` (lines 2029–2065) with the failure payload as JSON
/// `{message, class: "provider_error", retryable: false}`.
#[allow(clippy::too_many_arguments)]
pub async fn emit_extension_error(
    emit: &EmitFn,
    ids: &PiIdDeriver,
    turn: &mut ActivePiTurn,
    event: &Value,
    now_iso: &NowIsoFn,
    out_of_turn: &mut Vec<Value>,
) {
    let emitted_at = now_iso();
    let native_item_id = format!(
        "extension-error:{}:{}",
        turn.provider_turn_id, turn.next_item_ordinal
    );
    let (extension_name, message) = extension_error_message(event);
    let failure = json!({
        "message": message,
        "class": "provider_error",
        "retryable": false,
    });
    emit_item_node(
        emit,
        ids,
        turn,
        &native_item_id,
        "system",
        "failed",
        &emitted_at,
        Some(&emitted_at),
        None,
    )
    .await;
    let mut turn_item =
        base_item_fields(ids, turn, &native_item_id, &emitted_at, &emitted_at, None);
    if let Value::Object(map) = &mut turn_item {
        map.insert("status".to_string(), json!("failed"));
        map.insert("title".to_string(), json!(extension_name));
        map.insert("completedAt".to_string(), json!(emitted_at));
        map.insert("type".to_string(), json!("error"));
        map.insert("failure".to_string(), failure);
    }
    emit(json!({
        "type": "turn_item.updated",
        "driver": PI_PROVIDER,
        "turnItem": turn_item,
    }))
    .await;
    let _ = out_of_turn;
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::server_adapter_stream::PiIdDeriver as StreamIds;
    use serde_json::json;
    use std::sync::Mutex;

    fn test_ids() -> PiUiIds {
        PiUiIds {
            base: StreamIds {
                turn_item_from_provider_item: Arc::new(|d, n| format!("turn-item:{d}:{n}")),
                node_from_provider_item: Arc::new(|d, n| format!("node:{d}:{n}")),
                message_from_provider_item: Arc::new(|d, n| format!("message:{d}:{n}")),
            },
            allocate_runtime_request: Arc::new(|driver, _turn, native| {
                format!("runtime-request:{driver}:{native}")
            }),
            approval_node: Arc::new(|request| format!("approval-node:{request}")),
            approval_turn_item: Arc::new(|request| format!("approval-item:{request}")),
        }
    }

    fn recorder() -> (EmitFn, Arc<Mutex<Vec<Value>>>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&events);
        let emit: EmitFn = Arc::new(move |event| {
            let captured = Arc::clone(&captured);
            Box::pin(async move {
                captured.lock().expect("lock").push(event);
            })
        });
        (emit, events)
    }

    fn clock() -> NowIsoFn {
        Arc::new(|| "2026-01-01T00:00:00Z".to_string())
    }

    fn turn() -> ActivePiTurn {
        ActivePiTurn::new("thread-1", "run-1", "root-1", "provider-thread-1", "turn-1")
    }

    // TS: piApprovalRequestKind (lines 439-445).
    #[test]
    fn approval_kind_classification() {
        assert_eq!(pi_approval_request_kind("Allow edit?"), "file-change");
        assert_eq!(pi_approval_request_kind("Allow write?"), "file-change");
        assert_eq!(pi_approval_request_kind("Allow bash?"), "command");
        assert_eq!(pi_approval_request_kind("Run tests?"), "command");
        assert_eq!(pi_approval_request_kind("Allow two words?"), "command");
    }

    // TS: piExtensionDisplayName (lines 4448-4455).
    #[test]
    fn extension_display_names() {
        assert_eq!(pi_extension_display_name(None), "Pi extension");
        assert_eq!(
            pi_extension_display_name(Some("/home/u/.pi/agent/extensions/demo/index.ts")),
            "demo"
        );
        assert_eq!(
            pi_extension_display_name(Some("C:\\ext\\my-tool.ts")),
            "my-tool"
        );
        assert_eq!(pi_extension_display_name(Some("")), "Pi extension");
        assert_eq!(pi_extension_display_name(Some("/a/b.ts")), "b");
        assert_eq!(pi_extension_display_name(Some("index.ts")), "index");
        assert_eq!(pi_extension_display_name(Some("/a/foo.")), "foo.");
    }

    #[test]
    fn a_missing_option_field_reads_undefined() {
        let option = json!({"label": "One", "preview": "p"});
        assert_eq!(rpiv_option_line(&option, 0), "1. One — undefined");
        let unnamed = json!({"preview": "p"});
        assert_eq!(
            rpiv_preview_block(&[unnamed]),
            "\n\n--- 1. undefined preview ---\np"
        );
    }

    // TS: piQuestion select/editor/input shapes (lines 4463-4500).
    #[test]
    fn pi_question_shapes() {
        let select = json!({"options": ["a", "", "b"]});
        let question = pi_question("q1", "select", "Pick one", &select);
        // No detail: header defaults to "Question", question is the title (shown once).
        assert_eq!(question["header"], json!("Question"));
        assert_eq!(question["question"], json!("Pick one"));
        assert_eq!(question["options"][0]["value"], json!("a"));
        assert_eq!(question["options"][1]["label"], json!("Empty value"));

        let editor = json!({"message": "Edit it", "prefill": "draft"});
        let question = pi_question("q2", "editor", "", &editor);
        // Blank title falls back to "Question"; detail becomes the question text.
        // Detail exists, but blank title makes the header fall back to "Question".
        assert_eq!(question["header"], json!("Question"));
        assert_eq!(question["question"], json!("Edit it"));
        assert_eq!(question["initialAnswer"], json!("draft"));
        assert_eq!(question["options"], json!([]));

        let empty_detail = json!({"placeholder": "   "});
        let question = pi_question("q3", "input", "Name?", &empty_detail);
        assert_eq!(question["question"], json!("Name?"));
        assert_eq!(question["options"][0]["value"], json!(""));

        let blank_title = pi_question("q4", "input", "  ", &json!({}));
        assert_eq!(blank_title["question"], json!("Question"));
        assert_eq!(blank_title["header"], json!("Question"));
    }

    // TS: piUiResponse confirm/answer/cancel (lines 4594-4608).
    #[test]
    fn ui_response_shapes() {
        assert_eq!(
            pi_ui_response("confirm", "q", Some("accept"), None),
            json!({"confirmed": true})
        );
        assert_eq!(
            pi_ui_response("confirm", "q", Some("acceptForSession"), None),
            json!({"confirmed": true})
        );
        assert_eq!(
            pi_ui_response("confirm", "q", Some("decline"), None),
            json!({"confirmed": false})
        );
        assert_eq!(
            pi_ui_response("confirm", "q", None, None),
            json!({"cancelled": true})
        );
        let answers = json!({"q1": "typed"});
        assert_eq!(
            pi_ui_response("input", "q1", None, Some(&answers)),
            json!({"value": "typed"})
        );
        assert_eq!(
            pi_ui_response("input", "q1", None, Some(&json!({}))),
            json!({"cancelled": true})
        );
    }

    // TS: extension status sanitization + bounds (lines 828-876).
    #[test]
    fn extension_status_sanitization_and_bounds() {
        let mut statuses: Vec<ExtensionStatus> = Vec::new();
        let mut touched: HashSet<String> = HashSet::new();
        let previous: HashSet<String> = HashSet::new();
        let long_key = "k".repeat(MAX_EXTENSION_STATUS_KEY_LENGTH + 1);
        let rejected = json!({"statusKey": long_key, "statusText": "x"});
        assert!(!update_extension_statuses(
            &mut statuses,
            &previous,
            &mut touched,
            &rejected,
            false
        ));
        let messy = json!({"statusKey": "build", "statusText": "  compiling\u{1b}[0m ok  "});
        assert!(update_extension_statuses(
            &mut statuses,
            &previous,
            &mut touched,
            &messy,
            false
        ));
        assert_eq!(statuses.len(), 1);
        assert!(statuses[0].text.contains("ok"), "{}", statuses[0].text);
        // Same text is a no-op.
        assert!(!update_extension_statuses(
            &mut statuses,
            &previous,
            &mut touched,
            &messy,
            false
        ));
        // Empty text removes the entry.
        let cleared = json!({"statusKey": "build", "statusText": ""});
        assert!(update_extension_statuses(
            &mut statuses,
            &previous,
            &mut touched,
            &cleared,
            false
        ));
        assert!(statuses.is_empty());
        // Stopped sessions ignore updates.
        assert!(!update_extension_statuses(
            &mut statuses,
            &previous,
            &mut touched,
            &messy,
            true
        ));
        let mut one = vec![ExtensionStatus {
            key: "a".to_string(),
            text: "b".to_string(),
        }];
        assert!(clear_extension_statuses(&mut one));
        assert!(one.is_empty());
    }

    // TS: approvalKey + expiry (lines 1898, 1910-1915).
    #[test]
    fn approval_key_and_expiry() {
        assert_eq!(pi_approval_key("Title", "Body"), "5:TitleBody");
        assert_eq!(pi_prompt_expires_at(None, 1_000), None);
        assert_eq!(pi_prompt_expires_at(Some(0.0), 1_000), None);
        assert_eq!(pi_prompt_expires_at(Some(500.0), 1_000), Some(1_500));
        assert_eq!(pi_prompt_expires_at(Some(-5.0), 1_000), Some(1_000));
    }

    // TS: classifyExtensionUiRequest routing (lines 1847-1906).
    #[test]
    fn classify_extension_ui_routing() {
        let host = PiExtensionUiHost::default();
        // notify without an active turn is ignored; with one it notifies.
        let notify = json!({"method": "notify", "message": "hi", "notifyType": "error"});
        assert_eq!(
            classify_extension_ui_request(&notify, &host, false),
            PiExtensionUiAction::IgnoreMissingId
        );
        assert_eq!(
            classify_extension_ui_request(&notify, &host, true),
            PiExtensionUiAction::Notify {
                text: "hi".to_string(),
                level: "error".to_string(),
            }
        );
        // setWidget subagent-async routes to async subagents; other widgets ignored.
        let widget = json!({"method": "setWidget", "widgetKey": "subagent-async"});
        assert_eq!(
            classify_extension_ui_request(&widget, &host, true),
            PiExtensionUiAction::UpdateAsyncSubagents
        );
        let unknown = json!({"method": "frobnicate"});
        assert_eq!(
            classify_extension_ui_request(&unknown, &host, true),
            PiExtensionUiAction::Ignore {
                method: "frobnicate".to_string()
            }
        );
        // Duplicate confirm auto-accepts.
        let mut approved_host = PiExtensionUiHost::default();
        approved_host
            .session_approvals
            .insert(pi_approval_key("Allow?", "Body"));
        let confirm =
            json!({"method": "confirm", "id": "r1", "title": "Allow?", "message": "Body"});
        assert_eq!(
            classify_extension_ui_request(&confirm, &approved_host, true),
            PiExtensionUiAction::SendConfirmed
        );
        // Queued follow-up answers.
        let mut follow_host = PiExtensionUiHost::default();
        follow_host
            .custom_answer_follow_ups
            .insert("[Q] Pick".to_string(), vec![json!("1. a — alpha")]);
        let follow_up = json!({
            "method": "input",
            "id": "r2",
            "title": "[Q] Pick\n\nmore",
            "placeholder": "",
        });
        assert_eq!(
            classify_extension_ui_request(&follow_up, &follow_host, true),
            PiExtensionUiAction::SendFollowUp {
                value: "1. a — alpha".to_string(),
            }
        );
    }

    // TS: buildPendingPrompt confirm shape (lines 1938-2001).
    #[test]
    fn build_pending_confirm_prompt() {
        let ids = test_ids();
        let mut turn = self::turn();
        let tool_args = serde_json::Map::new();
        let event = json!({
            "method": "confirm",
            "id": "req-1",
            "title": "Allow edit?",
            "message": "Edit file?",
            "timeout": 0,
        });
        let pending = build_pending_prompt(
            &ids,
            Some(&mut turn),
            &tool_args,
            &event,
            "thread-fallback",
            None,
            Some("provider-thread-1"),
            "session-1",
            "2026-01-01T00:00:00Z",
            1_767_225_600_000,
        );
        assert_eq!(pending.expires_at, None);
        assert_eq!(pending.runtime_request["kind"], json!("command"));
        assert_eq!(pending.node["kind"], json!("approval_request"));
        assert_eq!(pending.turn_item["type"], json!("approval_request"));
        assert_eq!(pending.turn_item["requestKind"], json!("file-change"));
        assert_eq!(pending.turn_item["prompt"], json!("Edit file?"));
        assert_eq!(pending.turn_item["ordinal"], json!(0));
    }

    // TS: rpiv single-select reconstruction (lines 4538-4592).
    #[test]
    fn rpiv_single_select_reconstruction() {
        let options = vec![
            json!({"label": "Alpha", "description": "alpha desc"}),
            json!({"label": "Beta", "description": "beta desc"}),
        ];
        let lines: Vec<Value> = options
            .iter()
            .enumerate()
            .map(|(index, option)| {
                json!(format!(
                    "{}. {} — {}",
                    index + 1,
                    option["label"].as_str().expect("label"),
                    option["description"].as_str().expect("desc")
                ))
            })
            .chain(std::iter::once(json!("Type something.")))
            .collect();
        let title = "[Pick] Which one?";
        let event = json!({"method": "select", "id": "req-9", "title": title, "options": lines});
        let mut tool_args = serde_json::Map::new();
        tool_args.insert(
            "call-1".to_string(),
            json!({"questions": [{"header": "Pick", "question": "Which one?", "options": options}]}),
        );
        let (question, route) =
            pi_ask_user_single_select_question("req-9", title, &event, &tool_args)
                .expect("reconstructed");
        assert_eq!(question["header"], json!("Pick"));
        assert_eq!(question["question"], json!("Which one?"));
        assert_eq!(
            question["options"][0]["value"],
            json!("1. Alpha — alpha desc")
        );
        assert_eq!(question["options"][1]["label"], json!("Beta"));
        assert_eq!(route.sentinel, "Type something.");
        assert_eq!(
            route.follow_up_title_prefix,
            "[Pick] Which one?\n\n1. Alpha — alpha desc\n2. Beta — beta desc\n\n"
        );
        // Mismatched option lines do not reconstruct.
        let bad_event =
            json!({"method": "select", "id": "req-9", "title": title, "options": ["x", "y"]});
        assert!(
            pi_ask_user_single_select_question("req-9", title, &bad_event, &tool_args).is_none()
        );
    }

    // TS: emitExtensionError message + emission (lines 2029-2065).
    #[tokio::test]
    async fn extension_error_emission() {
        let (emit, events) = recorder();
        let ids = test_ids();
        let mut turn = self::turn();
        let mut out_of_turn: Vec<Value> = Vec::new();
        let event = json!({
            "extensionPath": "/ext/demo/index.ts",
            "event": "session_start",
            "error": "  boom  ",
        });
        emit_extension_error(
            &emit,
            &ids.base,
            &mut turn,
            &event,
            &clock(),
            &mut out_of_turn,
        )
        .await;
        let captured = events.lock().expect("lock").clone();
        assert_eq!(captured.len(), 2, "{captured:?}");
        assert_eq!(captured[1]["turnItem"]["type"], json!("error"));
        assert_eq!(captured[1]["turnItem"]["title"], json!("demo"));
        assert_eq!(
            captured[1]["turnItem"]["failure"]["message"],
            json!("demo failed during session_start.\n\nboom")
        );
        assert_eq!(
            captured[1]["turnItem"]["failure"]["class"],
            json!("provider_error")
        );
        assert!(out_of_turn.is_empty());
    }

    // TS: cleared queue texts + notice (lines 1817-1845).
    #[test]
    fn cleared_queue_message() {
        let data = json!({"steering": ["a", 1, "b"], "followUp": ["c"]});
        assert_eq!(cleared_queue_texts(&data), ["a", "b", "c"]);
        assert_eq!(
            queue_cleared_message(&["first".to_string()]),
            "Stop cleared 1 queued message Pi had not read:\n\nfirst"
        );
        assert_eq!(
            queue_cleared_message(&["one".to_string(), "two".to_string()]),
            "Stop cleared 2 queued messages Pi had not read:\n\none\n\ntwo"
        );
    }
}

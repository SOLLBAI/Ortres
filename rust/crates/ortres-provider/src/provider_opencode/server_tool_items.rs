#![allow(dead_code)]
//! Port of `packages/provider-opencode/src/server/toolItems.ts`.

use std::collections::HashSet;

use ortres_shared::grep_output::parse_grep_output;
use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value, json};

use crate::t3_mcp_tools::resolve_t3_mcp_tool_id;
use crate::tool_activity_presentation::{format_read_tool_label, format_search_tool_label};
use crate::tool_output::{MAX_TOOL_OUTPUT_IMAGES, read_tool_output_image};

/// `HTML_RENDER_TOOL_NAME` (`packages/shared/src/htmlRender.ts`): `"html_render"`.
const HTML_RENDER_TOOL_NAME: &str = "html_render";
/// `SEND_TO_USER_TOOL_NAME` (`packages/shared/src/toolOutput.ts`): `"send_to_user"`.
pub(super) const SEND_TO_USER_TOOL_NAME: &str = "send_to_user";

/// `openCodeToolOutput`: keeps inline raster images as content blocks beside the text output.
/// `None` is TS `undefined`; otherwise the output is either a string or `{ content: [...] }`.
pub fn open_code_tool_output(output: Option<&str>, files: &[Value]) -> Option<Value> {
    let mut images: Vec<Value> = Vec::new();
    for file in files {
        let Some(uri) = file.get("uri").and_then(Value::as_str) else {
            continue;
        };
        let Some(mime) = file.get("mime").and_then(Value::as_str) else {
            continue;
        };
        let Some((media_type, data)) = parse_data_image_uri(uri) else {
            continue;
        };
        if !media_type.eq_ignore_ascii_case(mime) {
            continue;
        }
        let block = json!({ "type": "image", "mimeType": mime, "data": data });
        let Some(image) = read_tool_output_image(&block) else {
            continue;
        };
        let mut entry = Map::new();
        entry.insert("type".to_string(), json!("image"));
        entry.insert("mimeType".to_string(), json!(image.mime_type));
        if let Some(data) = image.data {
            entry.insert("data".to_string(), json!(data));
        }
        images.push(Value::Object(entry));
        if images.len() == MAX_TOOL_OUTPUT_IMAGES {
            break;
        }
    }
    if images.is_empty() {
        return output.map(|text| json!(text));
    }
    let mut content: Vec<Value> = Vec::new();
    if let Some(text) = output.filter(|text| !text.is_empty()) {
        content.push(json!({ "type": "text", "text": text }));
    }
    content.extend(images);
    Some(json!({ "content": content }))
}

/// `/^data:(image\/[a-z0-9.+-]+);base64,([A-Za-z0-9+/]+={0,2})$/i`, returning the media type and
/// base64 data. Case-insensitive matching only matters for the scheme and `image/` prefix; the
/// classes already include both letter cases.
fn parse_data_image_uri(uri: &str) -> Option<(&str, &str)> {
    let uri_bytes = uri.as_bytes();
    if uri_bytes.len() < 5 || !uri_bytes[..5].eq_ignore_ascii_case(b"data:") {
        return None;
    }
    let rest = &uri[5..];
    let separator = find_ignore_ascii_case(rest, ";base64,")?;
    let media_type = &rest[..separator];
    let data = &rest[separator + ";base64,".len()..];
    let media_bytes = media_type.as_bytes();
    if media_bytes.len() < 6 || !media_bytes[..6].eq_ignore_ascii_case(b"image/") {
        return None;
    }
    let media = &media_type[6..];
    if media.is_empty()
        || !media
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'+' | b'-'))
    {
        return None;
    }
    let data_bytes = data.as_bytes();
    let mut base64_end = data_bytes.len();
    let mut padding = 0usize;
    while base64_end > 0 && padding < 2 && data_bytes[base64_end - 1] == b'=' {
        base64_end -= 1;
        padding += 1;
    }
    if base64_end == 0
        || !data_bytes[..base64_end]
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/'))
    {
        return None;
    }
    Some((media_type, data))
}

fn find_ignore_ascii_case(haystack: &str, needle: &str) -> Option<usize> {
    let haystack_bytes = haystack.as_bytes();
    let needle_bytes = needle.as_bytes();
    if needle_bytes.len() > haystack_bytes.len() {
        return None;
    }
    (0..=haystack_bytes.len() - needle_bytes.len()).find(|&index| {
        haystack_bytes[index..index + needle_bytes.len()].eq_ignore_ascii_case(needle_bytes)
    })
}

// Search results stay on the timeline wire, so keep their text a preview.
const SEARCH_PREVIEW_MAX_CHARS: usize = 8_000;

/// `ToolItemBase`: the turn item fields every OpenCode tool item spreads, as a JSON object with
/// the contract field order preserved.
pub type ToolItemBase = Map<String, Value>;

/// `openCodeToolProjectionKind`.
fn open_code_tool_projection_kind(tool_name: &str) -> &'static str {
    if tool_name.starts_with("mcp__") || resolve_t3_mcp_tool_id(Some(tool_name)).is_some() {
        return "dynamic_tool";
    }
    let normalized = tool_name.to_lowercase();
    if normalized == "todowrite" {
        return "dynamic_tool";
    }
    if normalized.contains("bash") || normalized.contains("shell") {
        return "command_execution";
    }
    if normalized.contains("edit") || normalized.contains("write") || normalized.contains("patch") {
        return "file_change";
    }
    if normalized.contains("web") || normalized == "codesearch" || normalized == "code_search" {
        return "web_search";
    }
    if normalized == "read" {
        return "dynamic_tool";
    }
    if normalized.contains("glob")
        || normalized.contains("grep")
        || normalized.contains("search")
        || normalized.contains("lsp")
    {
        return "file_search";
    }
    "dynamic_tool"
}

/// `recordString`: the first key holding a non-blank string, returned untrimmed.
fn record_string(input: Option<&Value>, keys: &[&str]) -> Option<String> {
    let object = input?.as_object()?;
    for key in keys {
        let Some(value) = object.get(*key) else {
            continue;
        };
        if let Some(text) = value.as_str()
            && !js_trim(text).is_empty()
        {
            return Some(text.to_string());
        }
    }
    None
}

/// `recordText`: the first key holding any string, including an empty one.
fn record_text(input: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    for key in keys {
        let Some(value) = input.get(*key) else {
            continue;
        };
        if let Some(text) = value.as_str() {
            return Some(text.to_string());
        }
    }
    None
}

/// `recordNumber`: the first key holding a finite number, as its JSON number.
fn record_number<'a>(input: Option<&'a Value>, keys: &[&str]) -> Option<&'a Value> {
    let object = input?.as_object()?;
    for key in keys {
        let Some(value) = object.get(*key) else {
            continue;
        };
        if value.as_f64().is_some_and(f64::is_finite) {
            return Some(value);
        }
    }
    None
}

/// `stableJson`.
fn stable_json(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => serde_json::to_string_pretty(other).unwrap_or_default(),
    }
}

/// `nativeReadOutput`.
fn native_read_output(output: &str) -> String {
    let Some((kind, header_len)) = native_header(output) else {
        return output.to_string();
    };
    let body = &output[header_len..];
    let envelope = if kind == "directory" {
        native_envelope(body, "<entries>", "</entries>", false)
    } else {
        native_envelope(body, "<content>", "</content>", true)
    };
    match envelope {
        None => output.to_string(),
        Some((inner, total_end)) => format!("{inner}{}", &body[total_end..]),
    }
}

fn native_header(output: &str) -> Option<(&'static str, usize)> {
    let rest = output.strip_prefix("<path>")?;
    let close = rest.rfind("</path>")?;
    let path = &rest[..close];
    if path.is_empty() || path.contains(['\r', '\n']) {
        return None;
    }
    let after = &rest[close + "</path>".len()..];
    let after = after
        .strip_prefix("\r\n")
        .or_else(|| after.strip_prefix('\n'))?;
    let after = after.strip_prefix("<type>")?;
    let (kind, after) = if let Some(rest) = after.strip_prefix("directory") {
        ("directory", rest)
    } else {
        ("file", after.strip_prefix("file")?)
    };
    let after = after.strip_prefix("</type>")?;
    let after = after
        .strip_prefix("\r\n")
        .or_else(|| after.strip_prefix('\n'))?;
    Some((kind, output.len() - after.len()))
}

fn find_close_envelope(rest: &str, close: &str) -> Option<(usize, usize)> {
    let mut search = 0usize;
    while let Some(position) = rest[search..].find(close) {
        let tag_start = search + position;
        let bytes = rest.as_bytes();
        let separator =
            if tag_start >= 2 && bytes[tag_start - 2] == b'\r' && bytes[tag_start - 1] == b'\n' {
                2
            } else if tag_start >= 1 && bytes[tag_start - 1] == b'\n' {
                1
            } else {
                0
            };
        if separator > 0 {
            let total_end = tag_start + close.len();
            let lookahead_ok = total_end == rest.len()
                || rest[total_end..].starts_with("\r\n")
                || rest[total_end..].starts_with('\n');
            if lookahead_ok {
                return Some((tag_start - separator, total_end));
            }
        }
        search = tag_start + 1;
    }
    None
}

fn native_envelope(
    body: &str,
    open: &str,
    close: &str,
    optional_newline: bool,
) -> Option<(String, usize)> {
    let after_open = body.strip_prefix(open)?;
    let open_len = body.len() - after_open.len();
    let try_from = |offset: usize| -> Option<(String, usize)> {
        let rest = &body[offset..];
        let (inner_end, total_end) = find_close_envelope(rest, close)?;
        Some((rest[..inner_end].to_string(), offset + total_end))
    };
    if optional_newline {
        if let Some(after_newline) = after_open
            .strip_prefix("\r\n")
            .or_else(|| after_open.strip_prefix('\n'))
        {
            let newline_len = after_open.len() - after_newline.len();
            if let Some(found) = try_from(open_len + newline_len) {
                return Some(found);
            }
        }
        try_from(open_len)
    } else {
        let after_newline = after_open
            .strip_prefix("\r\n")
            .or_else(|| after_open.strip_prefix('\n'))?;
        let newline_len = after_open.len() - after_newline.len();
        try_from(open_len + newline_len)
    }
}

/// OpenCode's shell tool succeeds when the command exits non-zero. `openCodeCommandFailed`.
pub fn open_code_command_failed(tool_name: &str, completed_metadata: Option<&Value>) -> bool {
    let exit_code =
        record_number(completed_metadata, &["exit", "exitCode"]).and_then(Value::as_f64);
    open_code_tool_projection_kind(tool_name) == "command_execution"
        && exit_code.is_some_and(|code| code != 0.0)
}

/// `openCodeCodeModeToolCalls`: `[{ index, input }]` for completed nested calls of one tool.
fn open_code_code_mode_tool_calls(
    completed_metadata: Option<&Value>,
    mcp_server_name: &str,
    tool_name: &str,
) -> Vec<Value> {
    let Some(metadata) = completed_metadata.and_then(Value::as_object) else {
        return Vec::new();
    };
    let Some(Value::Array(tool_calls)) = metadata.get("toolCalls") else {
        return Vec::new();
    };
    let expected_tool = format!("{mcp_server_name}.{tool_name}");
    let mut calls = Vec::new();
    for (index, call) in tool_calls.iter().enumerate() {
        let Some(call) = call.as_object() else {
            continue;
        };
        let matches_tool = call.get("tool").and_then(Value::as_str) == Some(expected_tool.as_str());
        let completed = call.get("status").and_then(Value::as_str) == Some("completed");
        let Some(input) = call.get("input") else {
            continue;
        };
        let input_is_record = matches!(input, Value::Object(_) | Value::Array(_));
        if matches_tool && completed && input_is_record {
            calls.push(json!({ "index": index, "input": input }));
        }
    }
    calls
}

/// Code Mode reports nested calls with their input but no result, so pages are found by input.
/// `openCodeCodeModeHtmlRenders`.
pub fn open_code_code_mode_html_renders(
    completed_metadata: Option<&Value>,
    mcp_server_name: &str,
) -> Vec<Value> {
    open_code_code_mode_tool_calls(completed_metadata, mcp_server_name, HTML_RENDER_TOOL_NAME)
}

/// Code Mode reports nested calls with their input but no result, so sent messages are found by
/// input. `openCodeCodeModeSentMessages`.
pub fn open_code_code_mode_sent_messages(
    completed_metadata: Option<&Value>,
    mcp_server_name: &str,
) -> Vec<Value> {
    open_code_code_mode_tool_calls(completed_metadata, mcp_server_name, SEND_TO_USER_TOOL_NAME)
}

const MAX_JSON_STRING_UNWRAP_DEPTH: usize = 4;

/// TS `{ changed: false } | { changed: true; text: string | undefined }`.
enum StripSentMessageResult {
    Unchanged,
    Changed(Option<String>),
}

/// `stripSentMessageFromJsonText`.
fn strip_sent_message_from_json_text(
    text: &str,
    seen: &HashSet<String>,
    depth: usize,
) -> StripSentMessageResult {
    if depth >= MAX_JSON_STRING_UNWRAP_DEPTH {
        return StripSentMessageResult::Unchanged;
    }
    let trimmed = js_trim(text);
    if !trimmed.starts_with('{') && !trimmed.starts_with('[') && !trimmed.starts_with('"') {
        return StripSentMessageResult::Unchanged;
    }
    let Ok(parsed) = serde_json::from_str::<Value>(trimmed) else {
        return StripSentMessageResult::Unchanged;
    };
    if let Value::String(inner_text) = &parsed {
        let inner = strip_sent_message_from_json_text(inner_text, seen, depth + 1);
        return match inner {
            StripSentMessageResult::Unchanged => StripSentMessageResult::Unchanged,
            StripSentMessageResult::Changed(inner_value) => StripSentMessageResult::Changed(
                inner_value.map(|value| serde_json::to_string(&value).unwrap_or_default()),
            ),
        };
    }
    let (stripped, changed) = strip_sent_message_from_value(&parsed, seen, depth + 1);
    if !changed {
        return StripSentMessageResult::Unchanged;
    }
    StripSentMessageResult::Changed(
        stripped.map(|value| serde_json::to_string(&value).unwrap_or_default()),
    )
}

/// `stripSentMessageFromValue`; returns the new value (or `None` for TS `undefined`) and whether
/// anything changed.
fn strip_sent_message_from_value(
    value: &Value,
    seen: &HashSet<String>,
    depth: usize,
) -> (Option<Value>, bool) {
    let Value::Object(record) = value else {
        if let Value::Array(entries) = value {
            let next: Vec<Value> = entries
                .iter()
                .filter_map(|entry| strip_sent_message_from_value(entry, seen, depth).0)
                .collect();
            if next.len() == entries.len() && next.iter().zip(entries).all(|(a, b)| a == b) {
                return (Some(value.clone()), false);
            }
            return (
                if next.is_empty() {
                    None
                } else {
                    Some(Value::Array(next))
                },
                true,
            );
        }
        return (Some(value.clone()), false);
    };
    if record.get("type").and_then(Value::as_str) == Some("text")
        && let Some(record_text) = record.get("text").and_then(Value::as_str)
    {
        return match strip_sent_message_from_json_text(record_text, seen, depth) {
            StripSentMessageResult::Unchanged => (Some(value.clone()), false),
            StripSentMessageResult::Changed(Some(stripped_text)) => {
                let mut next = Map::new();
                for (key, entry) in record {
                    if key == "text" {
                        next.insert(key.clone(), Value::String(stripped_text.clone()));
                    } else {
                        next.insert(key.clone(), entry.clone());
                    }
                }
                (Some(Value::Object(next)), true)
            }
            StripSentMessageResult::Changed(None) => {
                let has_siblings = record.keys().any(|key| key != "type" && key != "text");
                if !has_siblings {
                    return (None, true);
                }
                let mut next = Map::new();
                for (key, entry) in record {
                    if key == "text" {
                        next.insert(key.clone(), Value::String(String::new()));
                    } else {
                        next.insert(key.clone(), entry.clone());
                    }
                }
                (Some(Value::Object(next)), true)
            }
        };
    }
    let mut changed = false;
    let mut entries: Vec<(String, Option<Value>)> = Vec::new();
    for (key, entry) in record {
        if key == "sentMessage"
            && let Some(text) = entry.as_str()
            && seen.contains(text)
        {
            changed = true;
            continue;
        }
        let is_envelope_key = key == "structuredContent" || key == "result" || key == "content";
        // compactDynamicToolOutput decodes JSON strings under these keys, so suppression must too.
        let stripped_text = if is_envelope_key && let Some(text) = entry.as_str() {
            Some(strip_sent_message_from_json_text(text, seen, depth + 1))
        } else {
            None
        };
        let stripped = if let Some(StripSentMessageResult::Changed(text)) = stripped_text {
            text.map(Value::String)
        } else if is_envelope_key {
            strip_sent_message_from_value(entry, seen, depth).0
        } else {
            Some(entry.clone())
        };
        if stripped.as_ref() != Some(entry) {
            changed = true;
        }
        if let Some(stripped) = stripped {
            entries.push((key.clone(), Some(stripped)));
        }
    }
    if !changed {
        return (Some(value.clone()), false);
    }
    if entries.is_empty() {
        return (None, true);
    }
    let mut next = Map::new();
    for (key, entry) in entries {
        if let Some(entry) = entry {
            next.insert(key, entry);
        }
    }
    (Some(Value::Object(next)), true)
}

/// `OPENCODE_CODE_MODE_TOOL_NAME` from `packages/shared/src/toolOutput.ts`: `"execute"`.
const OPENCODE_CODE_MODE_TOOL_NAME: &str = "execute";
/// `SEND_TO_USER_MAX_LENGTH` from `packages/shared/src/toolOutput.ts`.
const SEND_TO_USER_MAX_LENGTH: usize = 4_000;
const MAX_PARSED_BYTES: i64 = 16_384;
const MAX_CONTENT_BLOCKS: usize = 32;
const MAX_ENVELOPE_DEPTH: usize = 4;
const MAX_ENVELOPE_NODES: i64 = 128;
/// Antigravity's terminal tool prefixes an `acp-mcp-call` result's stdout with timestamps and exit
/// status.
const TERMINAL_OUTPUT_MARKER: &str = "\nCommand output:\n";

/// `ResultReadBudget` from `packages/shared/src/toolOutput.ts`.
struct ResultReadBudget {
    remaining_bytes: i64,
    remaining_nodes: i64,
    exceeded: bool,
}

/// `ResultEnvelope` from `packages/shared/src/toolOutput.ts`.
struct ResultEnvelope {
    data: Option<Value>,
    failed: bool,
}

/// `readResult` from `packages/shared/src/toolOutput.ts`: unwraps stringified JSON, content
/// block arrays and MCP tool result envelopes within a byte/node/depth budget.
fn read_result(
    value: Option<&Value>,
    budget: &mut ResultReadBudget,
    depth: usize,
) -> ResultEnvelope {
    let remaining_nodes = budget.remaining_nodes;
    budget.remaining_nodes -= 1;
    if depth > MAX_ENVELOPE_DEPTH || remaining_nodes <= 0 {
        budget.exceeded = true;
        return ResultEnvelope {
            data: None,
            failed: false,
        };
    }
    match value {
        Some(Value::String(text)) => {
            let length = text.encode_utf16().count() as i64;
            if length > budget.remaining_bytes {
                budget.exceeded = true;
                return ResultEnvelope {
                    data: None,
                    failed: false,
                };
            }
            let bytes = text.len() as i64;
            if bytes > budget.remaining_bytes {
                budget.exceeded = true;
                return ResultEnvelope {
                    data: None,
                    failed: false,
                };
            }
            budget.remaining_bytes -= bytes;
            match serde_json::from_str::<Value>(text) {
                Ok(parsed) => read_result(Some(&parsed), budget, depth + 1),
                Err(_) => ResultEnvelope {
                    data: None,
                    failed: false,
                },
            }
        }
        Some(Value::Array(items)) => {
            if items.len() > MAX_CONTENT_BLOCKS {
                budget.exceeded = true;
                return ResultEnvelope {
                    data: None,
                    failed: false,
                };
            }
            let mut data: Option<Value> = None;
            let mut failed = false;
            for block in items {
                let text = block.as_object().and_then(|object| object.get("text"));
                let inner: Option<&Value> = match text {
                    Some(Value::Object(_)) => {
                        let nested = text
                            .and_then(|value| value.get("text"))
                            .filter(|value| !value.is_null());
                        match nested {
                            Some(value) => Some(value),
                            None => text,
                        }
                    }
                    other => other,
                };
                let result = read_result(inner, budget, depth + 1);
                if data.is_none() {
                    data = result.data;
                }
                failed = failed || result.failed;
                if budget.exceeded {
                    break;
                }
            }
            ResultEnvelope { data, failed }
        }
        Some(Value::Object(object)) => {
            let failed = object.get("isError") == Some(&Value::Bool(true))
                || object.get("is_error") == Some(&Value::Bool(true))
                || object.get("_tag").and_then(Value::as_str) == Some("OrchestratorMcpFailure")
                || object.get("error").is_some_and(|value| !value.is_null());
            let terminal = object.get("output").and_then(Value::as_str).unwrap_or("");
            let structured = object
                .get("structuredContent")
                .filter(|value| !value.is_null())
                .or_else(|| object.get("content").filter(|value| !value.is_null()));
            let marker_content;
            let content: Option<&Value> = if let Some(value) = structured {
                Some(value)
            } else if let Some(marker) = terminal.find(TERMINAL_OUTPUT_MARKER) {
                marker_content =
                    Value::String(terminal[marker + TERMINAL_OUTPUT_MARKER.len()..].to_string());
                Some(&marker_content)
            } else {
                None
            };
            if let Some(content) = content {
                let nested = read_result(Some(content), budget, depth + 1);
                ResultEnvelope {
                    data: nested.data,
                    failed: failed || nested.failed,
                }
            } else {
                ResultEnvelope {
                    data: Some(Value::Object(object.clone())),
                    failed,
                }
            }
        }
        _ => ResultEnvelope {
            data: None,
            failed: false,
        },
    }
}

/// TS `CompactToolOutput` subset used by `sentMessageFromToolItem`: whether the result reports an
/// error and the bounded `sentMessage` field from `compactDynamicToolOutput`.
struct CompactSentMessage {
    is_error: bool,
    sent_message: Option<String>,
}

/// The `isError` / `sentMessage` subset of `compactDynamicToolOutput` from
/// `packages/shared/src/toolOutput.ts` (the Rust `tool_output.rs` port does not include it yet).
fn compact_dynamic_sent_message(value: Option<&Value>) -> Option<CompactSentMessage> {
    let mut budget = ResultReadBudget {
        remaining_bytes: MAX_PARSED_BYTES,
        remaining_nodes: MAX_ENVELOPE_NODES,
        exceeded: false,
    };
    let result = read_result(value, &mut budget, 0);
    if result.failed {
        return Some(CompactSentMessage {
            is_error: true,
            sent_message: None,
        });
    }
    let data = if budget.exceeded { None } else { result.data };
    let data = data?;
    let sent_message = data
        .as_object()
        .and_then(|object| object.get("sentMessage"))
        .and_then(Value::as_str)
        .filter(|message| {
            !js_trim(message).is_empty()
                && message.encode_utf16().count() <= SEND_TO_USER_MAX_LENGTH
        })
        .map(str::to_string);
    sent_message.map(|sent_message| CompactSentMessage {
        is_error: false,
        sent_message: Some(sent_message),
    })
}

/// `sentMessageFromToolItem` from `packages/shared/src/toolOutput.ts`: the text `send_to_user`
/// showed the user (or `execute`'s Code Mode script returned), unless the result is an error.
pub(super) fn sent_message_from_tool_item(
    tool_name: Option<&str>,
    output: Option<&Value>,
) -> Option<String> {
    let tool_name = tool_name?;
    if tool_name != OPENCODE_CODE_MODE_TOOL_NAME
        && resolve_t3_mcp_tool_id(Some(tool_name)).as_deref() != Some(SEND_TO_USER_TOOL_NAME)
    {
        return None;
    }
    let compact = compact_dynamic_sent_message(output)?;
    if compact.is_error {
        return None;
    }
    compact.sent_message
}

/// Remove a duplicate returned sentMessage from Code Mode text output while preserving other
/// fields/images. `stripOpenCodeReturnedSentMessage`.
pub fn strip_open_code_returned_sent_message(
    tool_name: &str,
    output: Option<&str>,
    seen_sent_messages: &HashSet<String>,
) -> Option<String> {
    let output = output?;
    if seen_sent_messages.is_empty() {
        return Some(output.to_string());
    }
    let output_value = Value::String(output.to_string());
    let returned = sent_message_from_tool_item(Some(tool_name), Some(&output_value));
    match returned {
        Some(returned) if seen_sent_messages.contains(&returned) => {}
        _ => return Some(output.to_string()),
    }
    match strip_sent_message_from_json_text(output, seen_sent_messages, 0) {
        StripSentMessageResult::Changed(text) => text,
        StripSentMessageResult::Unchanged => Some(output.to_string()),
    }
}

fn utf16_prefix(text: &str, max_chars: usize) -> String {
    if text.encode_utf16().count() <= max_chars {
        return text.to_string();
    }
    let units: Vec<u16> = text.encode_utf16().take(max_chars).collect();
    String::from_utf16_lossy(&units)
}

fn input_value(tool: &Value) -> Value {
    tool.get("input")
        .filter(|input| input.is_object())
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()))
}

/// `openCodeToolTurnItem`: turns one OpenCode tool call into an orchestration turn item.
pub fn open_code_tool_turn_item(base: &ToolItemBase, tool: &Value) -> Value {
    let name = tool
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let input_source = input_value(tool);
    let input = input_source.as_object().cloned().unwrap_or_default();
    let output = tool.get("output").and_then(Value::as_str);
    let completed_metadata = tool.get("completedMetadata");
    let files: &[Value] = tool
        .get("files")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice);
    match open_code_tool_projection_kind(&name) {
        "command_execution" => {
            let exit_code = record_number(completed_metadata, &["exit", "exitCode"]).cloned();
            let mut item = base.clone();
            item.insert("type".to_string(), json!("command_execution"));
            let command_input = record_string(Some(&input_source), &["command", "cmd"])
                .map(Value::String)
                .unwrap_or_else(|| Value::String(stable_json(&input_source)));
            item.insert("input".to_string(), command_input);
            if let Some(output) = output {
                item.insert("output".to_string(), json!(output));
            }
            if let Some(exit_code) = exit_code {
                item.insert("exitCode".to_string(), exit_code);
            }
            Value::Object(item)
        }
        "file_change" => {
            let old_str = record_text(&input, &["oldString", "oldText"]);
            let new_str = record_text(&input, &["newString", "content", "newText"]);
            let failed_output = (base.get("status").and_then(Value::as_str) == Some("failed")
                && output.is_some_and(|text| !js_trim(text).is_empty()))
            .then_some(output)
            .flatten();
            let diff_str = record_string(completed_metadata, &["diff", "patch"])
                .or_else(|| failed_output.map(str::to_string));
            let mut item = base.clone();
            item.insert("type".to_string(), json!("file_change"));
            let file_name = record_string(Some(&input_source), &["filePath", "path", "file"])
                .unwrap_or_else(|| name.clone());
            item.insert("fileName".to_string(), json!(file_name));
            if let Some(old_str) = old_str {
                item.insert("oldStr".to_string(), json!(old_str));
            }
            if let Some(new_str) = new_str {
                item.insert("newStr".to_string(), json!(new_str));
            }
            if let Some(diff_str) = diff_str {
                item.insert("diffStr".to_string(), json!(diff_str));
            }
            Value::Object(item)
        }
        "file_search" => {
            let pattern = record_string(
                Some(&input_source),
                &["pattern", "query", "path", "filePath"],
            );
            let search_root = record_string(Some(&input_source), &["path", "filePath"])
                .or_else(|| pattern.clone())
                .map(|root| js_trim(&root).to_string());
            let mut label_data = Map::new();
            label_data.insert("input".to_string(), input_source.clone());
            if let Some(pattern) = &pattern {
                label_data.insert("pattern".to_string(), json!(pattern));
            }
            let label = format_search_tool_label(Some(&label_data));
            let mut item = base.clone();
            if let Some(title) = label {
                item.insert("title".to_string(), json!(title));
            }
            item.insert("type".to_string(), json!("file_search"));
            if let Some(pattern) = pattern {
                item.insert("pattern".to_string(), json!(pattern));
            }
            let output_text = output.filter(|text| !js_trim(text).is_empty());
            if let (Some(output_text), Some(search_root)) = (output_text, search_root) {
                let results: Vec<Value> = match parse_grep_output(
                    output_text,
                    &search_root,
                    std::path::Path::new(&search_root).is_file(),
                ) {
                    Some(results) => results.into_iter().map(|result| result.to_json()).collect(),
                    None => vec![json!({
                        "fileName": search_root,
                        "preview": utf16_prefix(output_text, SEARCH_PREVIEW_MAX_CHARS)
                    })],
                };
                item.insert("results".to_string(), Value::Array(results));
            }
            Value::Object(item)
        }
        "web_search" => {
            let pattern = record_string(Some(&input_source), &["query", "url", "pattern"]);
            let url =
                record_string(Some(&input_source), &["url"]).map(|url| js_trim(&url).to_string());
            let mut item = base.clone();
            item.insert("type".to_string(), json!("web_search"));
            if let Some(pattern) = pattern {
                item.insert("patterns".to_string(), json!([pattern]));
            }
            if let Some(output_text) = output.filter(|text| !js_trim(text).is_empty()) {
                let mut result = Map::new();
                if let Some(url) = url {
                    result.insert("url".to_string(), json!(url));
                }
                result.insert(
                    "snippet".to_string(),
                    json!(utf16_prefix(output_text, SEARCH_PREVIEW_MAX_CHARS)),
                );
                item.insert("results".to_string(), json!([Value::Object(result)]));
            }
            Value::Object(item)
        }
        _ => {
            let read_path = record_string(Some(&input_source), &["filePath", "path", "file"]);
            let cleaned_output = if name == "read" {
                output.map(native_read_output)
            } else {
                output.map(str::to_string)
            };
            let mut item = base.clone();
            if name.to_lowercase() == "read"
                && let Some(read_path) = &read_path
            {
                item.insert(
                    "title".to_string(),
                    json!(format_read_tool_label(read_path, 0)),
                );
            }
            item.insert("type".to_string(), json!("dynamic_tool"));
            item.insert("toolName".to_string(), json!(name));
            item.insert("input".to_string(), input_source);
            if (cleaned_output.is_some() || !files.is_empty())
                && let Some(value) = open_code_tool_output(cleaned_output.as_deref(), files)
            {
                item.insert("output".to_string(), value);
            }
            Value::Object(item)
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::tool_output::{
        MAX_TOOL_OUTPUT_IMAGE_BASE64_LENGTH, ToolOutputImage, tool_output_images,
    };

    // ---- ported TS cases ----

    #[test]
    fn preserves_inline_raster_file_content_and_leaves_other_files_unserved() {
        let files = vec![
            json!({ "uri": "https://example.com/preview.png", "mime": "image/png" }),
            json!({ "uri": "file:///tmp/preview.png", "mime": "image/png" }),
            json!({ "uri": "data:image/svg+xml;base64,AAAA", "mime": "image/svg+xml" }),
            json!({ "uri": "data:image/png;base64,AAAA", "mime": "image/jpeg" }),
            json!({ "uri": "data:image/png;base64,", "mime": "image/png" }),
            json!({ "uri": "data:image/png;base64,iVBORw0KGgo=", "mime": "image/png" }),
        ];
        let output = open_code_tool_output(Some("Preview complete"), &files).unwrap();
        assert_eq!(
            tool_output_images(&output),
            vec![ToolOutputImage {
                mime_type: "image/png".to_string(),
                data: Some("iVBORw0KGgo=".to_string()),
            }]
        );
        assert_eq!(
            output,
            json!({
                "content": [
                    { "type": "text", "text": "Preview complete" },
                    { "type": "image", "mimeType": "image/png", "data": "iVBORw0KGgo=" }
                ]
            })
        );
        assert_eq!(
            open_code_tool_output(Some("Text result"), &[]),
            Some(json!("Text result"))
        );

        let oversized = "A".repeat(MAX_TOOL_OUTPUT_IMAGE_BASE64_LENGTH + 4);
        let bounded_files: Vec<Value> = (0..MAX_TOOL_OUTPUT_IMAGES + 2)
            .map(|index| {
                let data = if index == 0 {
                    oversized.as_str()
                } else {
                    "AQ=="
                };
                json!({
                    "uri": format!("data:image/png;base64,{data}"),
                    "mime": "image/png"
                })
            })
            .collect();
        let bounded = open_code_tool_output(Some("Preview complete"), &bounded_files).unwrap();
        assert_eq!(
            bounded["content"].as_array().map(Vec::len),
            Some(MAX_TOOL_OUTPUT_IMAGES + 1)
        );
        let images = tool_output_images(&bounded);
        assert_eq!(
            images[0].data.as_ref().map(String::len),
            Some(oversized.len())
        );
        assert_eq!(images[1].data.as_deref(), Some("AQ=="));
    }

    fn base(tool_name: &str, id: &str) -> ToolItemBase {
        let mut base = Map::new();
        base.insert("id".to_string(), json!(id));
        base.insert("threadId".to_string(), json!("thread"));
        base.insert("runId".to_string(), Value::Null);
        base.insert("nodeId".to_string(), Value::Null);
        base.insert("providerThreadId".to_string(), Value::Null);
        base.insert("providerTurnId".to_string(), Value::Null);
        base.insert("nativeItemRef".to_string(), Value::Null);
        base.insert("parentItemId".to_string(), Value::Null);
        base.insert("ordinal".to_string(), json!(0));
        base.insert("status".to_string(), json!("completed"));
        base.insert("title".to_string(), json!(tool_name));
        base.insert("startedAt".to_string(), Value::Null);
        base.insert("completedAt".to_string(), Value::Null);
        base.insert("updatedAt".to_string(), json!("2026-11-04T00:00:00Z"));
        base
    }

    fn expect_file_change(tool_name: &str, input: Value, expected: Value) {
        let item = open_code_tool_turn_item(
            &base(tool_name, "tool-item"),
            &json!({
                "name": tool_name,
                "input": input,
                "output": Value::Null,
                "completedMetadata": Value::Null
            })
            .clone_without_nulls(),
        );
        assert_eq!(item["type"], json!("file_change"));
        assert_eq!(item["fileName"], json!("src/index.ts"));
        let expected = expected.as_object().unwrap();
        for (key, value) in expected {
            assert_eq!(item.get(key), Some(value), "key {key}");
        }
        for key in ["oldStr", "newStr"] {
            if !expected.contains_key(key) {
                assert_eq!(item.get(key), None, "key {key}");
            }
        }
    }

    trait CloneWithoutNulls {
        fn clone_without_nulls(&self) -> Value;
    }

    impl CloneWithoutNulls for Value {
        /// The TS fixtures pass `output: undefined` / `completedMetadata: undefined`; JSON has
        /// no undefined, so absent keys model them.
        fn clone_without_nulls(&self) -> Value {
            let mut value = self.clone();
            if let Some(object) = value.as_object_mut() {
                object.retain(|key, entry| {
                    !matches!(entry, Value::Null)
                        || !matches!(key.as_str(), "output" | "completedMetadata")
                });
            }
            value
        }
    }

    #[test]
    fn preserves_exact_file_content_for_deletion() {
        expect_file_change(
            "edit",
            json!({ "filePath": "src/index.ts", "oldString": "old\n", "newString": "", "newText": "fallback" }),
            json!({ "oldStr": "old\n", "newStr": "" }),
        );
    }

    #[test]
    fn preserves_exact_file_content_for_whitespace_replacement() {
        expect_file_change(
            "edit",
            json!({ "filePath": "src/index.ts", "oldString": " \t", "newString": "\n\t" }),
            json!({ "oldStr": " \t", "newStr": "\n\t" }),
        );
    }

    #[test]
    fn preserves_exact_file_content_for_empty_write() {
        expect_file_change(
            "write",
            json!({ "filePath": "src/index.ts", "content": "" }),
            json!({ "newStr": "" }),
        );
    }

    #[test]
    fn splits_grep_output_into_one_result_per_matched_line() {
        let item = open_code_tool_turn_item(
            &base("grep", "grep-item"),
            &json!({
                "name": "grep",
                "input": { "pattern": "export const \\w+", "path": "/repo/src" },
                "output": "Found 2 matches\n/repo/src/one.ts:\n  Line 1: export const heading = \"intro\";\n\n\n/repo/src/two.ts:\n  Line 1: export const second = 2;",
                "completedMetadata": Value::Null
            })
            .clone_without_nulls(),
        );
        assert_eq!(item["type"], json!("file_search"));
        assert_eq!(item["pattern"], json!("export const \\w+"));
        assert_eq!(
            item["results"],
            json!([
                { "fileName": "/repo/src/one.ts", "line": 1, "preview": "export const heading = \"intro\";" },
                { "fileName": "/repo/src/two.ts", "line": 1, "preview": "export const second = 2;" }
            ])
        );
    }

    // ---- branch tests ----

    fn tool(name: &str, input: Value) -> Value {
        json!({ "name": name, "input": input })
    }

    #[test]
    fn projection_kinds_classify_every_branch() {
        assert_eq!(
            open_code_tool_projection_kind("mcp__foo__bar"),
            "dynamic_tool"
        );
        assert_eq!(
            open_code_tool_projection_kind("t3_thread_read"),
            "dynamic_tool"
        );
        assert_eq!(open_code_tool_projection_kind("TodoWrite"), "dynamic_tool");
        assert_eq!(open_code_tool_projection_kind("Bash"), "command_execution");
        assert_eq!(
            open_code_tool_projection_kind("my_shell_tool"),
            "command_execution"
        );
        assert_eq!(open_code_tool_projection_kind("Edit"), "file_change");
        assert_eq!(open_code_tool_projection_kind("WriteFile"), "file_change");
        assert_eq!(open_code_tool_projection_kind("apply_patch"), "file_change");
        assert_eq!(open_code_tool_projection_kind("websearch"), "web_search");
        assert_eq!(open_code_tool_projection_kind("codeSearch"), "web_search");
        assert_eq!(open_code_tool_projection_kind("code_search"), "web_search");
        assert_eq!(open_code_tool_projection_kind("read"), "dynamic_tool");
        assert_eq!(open_code_tool_projection_kind("glob"), "file_search");
        assert_eq!(open_code_tool_projection_kind("grep"), "file_search");
        assert_eq!(
            open_code_tool_projection_kind("search_files"),
            "file_search"
        );
        assert_eq!(open_code_tool_projection_kind("lsp"), "file_search");
        assert_eq!(open_code_tool_projection_kind("other"), "dynamic_tool");
    }

    #[test]
    fn record_helpers_pick_the_first_matching_key() {
        let input = json!({ "command": "  ", "cmd": " ls ", "n": 4, "bad": true });
        assert_eq!(
            record_string(Some(&input), &["command", "cmd"]),
            Some(" ls ".to_string())
        );
        assert_eq!(record_string(Some(&input), &["missing"]), None);
        assert_eq!(record_string(None, &["cmd"]), None);
        assert_eq!(record_string(Some(&json!("text")), &["cmd"]), None);

        let map = input.as_object().unwrap();
        assert_eq!(
            record_text(map, &["missing", "cmd"]),
            Some(" ls ".to_string())
        );
        assert_eq!(record_text(map, &["missing"]), None);
        assert_eq!(
            record_text_map_string(&json!({ "a": 1, "b": "" })),
            Some(String::new())
        );

        assert_eq!(record_number(Some(&input), &["bad", "n"]), Some(&json!(4)));
        assert_eq!(record_number(Some(&input), &["missing"]), None);
        assert_eq!(record_number(Some(&json!(null)), &["n"]), None);
        assert_eq!(record_number(None, &["n"]), None);
    }

    fn record_text_map_string(value: &Value) -> Option<String> {
        record_text(value.as_object().unwrap_or(&Map::new()), &["a", "b"])
    }

    #[test]
    fn stable_json_returns_strings_verbatim_and_pretty_prints_other_values() {
        assert_eq!(stable_json(&json!("plain")), "plain");
        assert_eq!(
            stable_json(&json!({ "b": 1, "a": [2] })),
            "{\n  \"b\": 1,\n  \"a\": [\n    2\n  ]\n}"
        );
        assert_eq!(stable_json(&json!([])), "[]");
    }

    #[test]
    fn command_failed_checks_command_kind_and_non_zero_exit() {
        assert!(open_code_command_failed(
            "bash",
            Some(&json!({ "exit": 1 }))
        ));
        assert!(open_code_command_failed(
            "shell",
            Some(&json!({ "exitCode": -1 }))
        ));
        assert!(!open_code_command_failed(
            "bash",
            Some(&json!({ "exit": 0 }))
        ));
        assert!(!open_code_command_failed(
            "bash",
            Some(&json!({ "exit": "1" }))
        ));
        assert!(!open_code_command_failed(
            "bash",
            Some(&json!({ "exitCode": null }))
        ));
        assert!(!open_code_command_failed("bash", None));
        assert!(!open_code_command_failed(
            "edit",
            Some(&json!({ "exit": 1 }))
        ));
    }

    #[test]
    fn code_mode_lists_renders_and_sent_messages_from_completed_nested_calls() {
        let metadata = json!({
            "toolCalls": [
                { "tool": "t3.html_render", "status": "completed", "input": { "html": "<p>x</p>" } },
                { "tool": "t3.html_render", "status": "failed", "input": { "html": "bad" } },
                { "tool": "t3.send_to_user", "status": "completed", "input": { "message": "hi" } },
                { "tool": "t3.send_to_user", "status": "completed", "input": "nope" },
                "not a call",
                { "tool": "t3.send_to_user", "status": "completed", "input": ["array"] },
            ]
        });
        assert_eq!(
            open_code_code_mode_html_renders(Some(&metadata), "t3"),
            vec![json!({ "index": 0, "input": { "html": "<p>x</p>" } })]
        );
        assert_eq!(
            open_code_code_mode_sent_messages(Some(&metadata), "t3"),
            vec![
                json!({ "index": 2, "input": { "message": "hi" } }),
                json!({ "index": 5, "input": ["array"] }),
            ]
        );
        assert!(
            open_code_code_mode_html_renders(Some(&json!({ "toolCalls": {} })), "t3").is_empty()
        );
        assert!(open_code_code_mode_html_renders(Some(&json!("x")), "t3").is_empty());
        assert!(open_code_code_mode_html_renders(None, "t3").is_empty());
    }

    #[test]
    fn native_read_output_unwraps_file_and_directory_envelopes_and_keeps_suffixes() {
        let file = "<path>/repo/a.ts</path>\n<type>file</type>\n<content>\n1: one\n2: two\n</content>\n\nNote: read";
        assert_eq!(native_read_output(file), "1: one\n2: two\n\nNote: read");
        let crlf = "<path>/repo/a.ts</path>\r\n<type>file</type>\r\n<content>\r\n1: one\r\n</content>\r\ntrailing";
        assert_eq!(native_read_output(crlf), "1: one\r\ntrailing");
        let directory = "<path>/repo</path>\n<type>directory</type>\n<entries>\n- a.ts\n- b.ts\n</entries>\nRead next";
        assert_eq!(native_read_output(directory), "- a.ts\n- b.ts\nRead next");
        let no_envelope = "<path>/repo/a.ts</path>\n<type>file</type>\nplain";
        assert_eq!(native_read_output(no_envelope), no_envelope);
        let not_tagged = "<content>\nx\n</content>";
        assert_eq!(native_read_output(not_tagged), not_tagged);
        let empty_content = "<path>/repo/a.ts</path>\n<type>file</type>\n<content>\n</content>";
        assert_eq!(native_read_output(empty_content), "");
        let blank_path = "<path></path>\n<type>file</type>\n<content>\nx\n</content>";
        assert_eq!(native_read_output(blank_path), blank_path);
        let bad_kind = "<path>/repo/a.ts</path>\n<type>other</type>\n<content>\nx\n</content>";
        assert_eq!(native_read_output(bad_kind), bad_kind);
        let multiline_path =
            "<path>/repo\na.ts</path>\n<type>file</type>\n<content>\nx\n</content>";
        assert_eq!(native_read_output(multiline_path), multiline_path);
        let trailing_after_close =
            "<path>/repo/a.ts</path>\n<type>file</type>\n<content>\n1: x\n</content>x";
        assert_eq!(
            native_read_output(trailing_after_close),
            trailing_after_close
        );
    }

    #[test]
    fn tool_output_parses_data_images_case_insensitively_and_skips_invalid_ones() {
        assert_eq!(
            parse_data_image_uri("DATA:IMAGE/PNG;BASE64,AAAA"),
            Some(("IMAGE/PNG", "AAAA"))
        );
        assert_eq!(
            parse_data_image_uri("data:image/svg+xml;base64,AA=="),
            Some(("image/svg+xml", "AA=="))
        );
        for invalid in [
            "data:image/png;base64,",
            "data:image/png;base64,AAA===",
            "data:image/png;base64,A=B",
            "data:image/;base64,AAAA",
            "data:text/plain;base64,AAAA",
            "data:image/png,AAAA",
            "data:image/png;base64,AAA*",
            "http://x",
        ] {
            assert_eq!(parse_data_image_uri(invalid), None, "{invalid}");
        }
        // The original output survives when no file yields an image.
        assert_eq!(open_code_tool_output(None, &[]), None);
        assert_eq!(
            open_code_tool_output(Some(""), &[json!({ "uri": "bad", "mime": "image/png" })]),
            Some(json!(""))
        );
        // Without text only the image blocks are present.
        let image_only = open_code_tool_output(
            None,
            &[json!({ "uri": "data:image/png;base64,AAAA", "mime": "image/png" })],
        )
        .unwrap();
        assert_eq!(
            image_only,
            json!({ "content": [{ "type": "image", "mimeType": "image/png", "data": "AAAA" }] })
        );
    }

    #[test]
    fn command_execution_item_carries_input_output_and_exit_code() {
        let item = open_code_tool_turn_item(
            &base("bash", "cmd-item"),
            &json!({
                "name": "bash",
                "input": { "command": " ls -la ", "description": "list" },
                "output": "total 0\n",
                "completedMetadata": { "exitCode": 3 }
            }),
        );
        assert_eq!(item["type"], json!("command_execution"));
        assert_eq!(item["input"], json!(" ls -la "));
        assert_eq!(item["output"], json!("total 0\n"));
        assert_eq!(item["exitCode"], json!(3));
        assert_eq!(item["id"], json!("cmd-item"));

        let fallback = open_code_tool_turn_item(
            &base("bash", "cmd-item-2"),
            &json!({
                "name": "bash",
                "input": { "description": "no command" },
                "completedMetadata": { "exit": 0 }
            }),
        );
        assert_eq!(
            fallback["input"],
            json!("{\n  \"description\": \"no command\"\n}")
        );
        assert_eq!(fallback["exitCode"], json!(0));
        assert_eq!(fallback.get("output"), None);
    }

    #[test]
    fn file_change_item_prefers_metadata_diff_then_failed_output() {
        let with_diff = open_code_tool_turn_item(
            &base("edit", "edit-item"),
            &json!({
                "name": "edit",
                "input": { "oldText": "a", "content": "b" },
                "output": "ignored",
                "completedMetadata": { "diff": "--- a\n+++ b" }
            }),
        );
        assert_eq!(with_diff["diffStr"], json!("--- a\n+++ b"));
        assert_eq!(with_diff["oldStr"], json!("a"));
        assert_eq!(with_diff["newStr"], json!("b"));
        assert_eq!(with_diff["fileName"], json!("edit"));

        let mut failed_base = base("write", "write-item");
        failed_base.insert("status".to_string(), json!("failed"));
        let failed = open_code_tool_turn_item(
            &failed_base,
            &json!({
                "name": "write",
                "input": { "filePath": "src/a.ts", "newText": "x" },
                "output": "  disk full  ",
                "completedMetadata": {}
            }),
        );
        assert_eq!(failed["diffStr"], json!("  disk full  "));
        assert_eq!(failed["fileName"], json!("src/a.ts"));
        assert_eq!(failed.get("oldStr"), None);

        let completed = open_code_tool_turn_item(
            &base("write", "write-item-2"),
            &json!({
                "name": "write",
                "input": { "file": "src/b.ts" },
                "output": "ignored"
            }),
        );
        assert_eq!(completed.get("diffStr"), None);
        assert_eq!(completed["fileName"], json!("src/b.ts"));
    }

    #[test]
    fn file_search_item_falls_back_to_a_single_preview_and_sets_a_search_title() {
        let item = open_code_tool_turn_item(
            &base("grep", "search-item"),
            &json!({
                "name": "grep",
                "input": { "query": "needle", "filePath": "/repo/src" },
                "output": "not grep format"
            }),
        );
        assert_eq!(item["type"], json!("file_search"));
        assert_eq!(item["pattern"], json!("needle"));
        // `filePath` is not one of `SEARCH_TARGET_KEYS`, so the title names only the query.
        assert_eq!(item["title"], json!("Searched needle"));
        assert_eq!(
            item["results"],
            json!([{ "fileName": "/repo/src", "preview": "not grep format" }])
        );

        let blank_output = open_code_tool_turn_item(
            &base("grep", "search-item-2"),
            &json!({
                "name": "grep",
                "input": { "pattern": "only" },
                "output": "   \n"
            }),
        );
        assert_eq!(blank_output.get("results"), None);
        assert_eq!(blank_output["title"], json!("Searched only"));
        assert_eq!(blank_output.get("searchRoot"), None);

        let no_output = open_code_tool_turn_item(
            &base("glob", "search-item-3"),
            &json!({ "name": "glob", "input": { "filePath": "src" } }),
        );
        // `filePath` is the last fallback key of `recordString`, so it becomes the pattern.
        assert_eq!(no_output.get("pattern"), Some(&json!("src")));
        assert_eq!(no_output.get("results"), None);
        // With no query, glob or recognized target key the base title stays.
        assert_eq!(no_output["title"], json!("glob"));
    }

    #[test]
    fn web_search_item_carries_patterns_url_and_snippet() {
        let item = open_code_tool_turn_item(
            &base("websearch", "web-item"),
            &json!({
                "name": "websearch",
                "input": { "url": " https://example.com ", "pattern": "fallback" },
                "output": "result text"
            }),
        );
        assert_eq!(item["type"], json!("web_search"));
        assert_eq!(item["patterns"], json!([" https://example.com "]));
        assert_eq!(
            item["results"],
            json!([{ "url": "https://example.com", "snippet": "result text" }])
        );

        let blank = open_code_tool_turn_item(
            &base("websearch", "web-item-2"),
            &json!({ "name": "websearch", "input": { "query": "rust" }, "output": "  \n" }),
        );
        assert_eq!(blank["patterns"], json!(["rust"]));
        assert_eq!(blank.get("results"), None);
        assert_eq!(blank.get("url"), None);
    }

    #[test]
    fn dynamic_tool_item_formats_read_title_cleans_native_output_and_serves_images() {
        let read_item = open_code_tool_turn_item(
            &base("read", "read-item"),
            &json!({
                "name": "read",
                "input": { "filePath": "/repo/src/a.ts" },
                "output": "<path>/repo/src/a.ts</path>\n<type>file</type>\n<content>\n1: x\n</content>\n",
                "files": [{ "uri": "data:image/png;base64,AAAA", "mime": "image/png" }]
            }),
        );
        assert_eq!(read_item["type"], json!("dynamic_tool"));
        assert_eq!(read_item["title"], json!("Read /repo/src/a.ts"));
        assert_eq!(read_item["toolName"], json!("read"));
        assert_eq!(read_item["input"], json!({ "filePath": "/repo/src/a.ts" }));
        assert_eq!(
            read_item["output"],
            json!({
                "content": [
                    { "type": "text", "text": "1: x\n" },
                    { "type": "image", "mimeType": "image/png", "data": "AAAA" }
                ]
            })
        );

        let files_only = open_code_tool_turn_item(
            &base("read", "read-item-2"),
            &json!({
                "name": "read",
                "input": { "path": "/repo/b.ts" },
                "files": [{ "uri": "data:image/png;base64,AAAA", "mime": "image/png" }]
            }),
        );
        assert_eq!(
            files_only["output"],
            json!({ "content": [{ "type": "image", "mimeType": "image/png", "data": "AAAA" }] })
        );

        let generic = open_code_tool_turn_item(
            &base("mcp__tools__weather", "dyn-item"),
            &json!({ "name": "mcp__tools__weather", "input": { "city": "Hanoi" }, "output": "sunny" }),
        );
        assert_eq!(generic["title"], json!("mcp__tools__weather"));
        assert_eq!(generic["toolName"], json!("mcp__tools__weather"));
        assert_eq!(generic["output"], json!("sunny"));

        let nothing = open_code_tool_turn_item(
            &base("read", "read-item-3"),
            &json!({ "name": "read", "input": {} }),
        );
        assert_eq!(nothing["title"], json!("read"));
        assert_eq!(nothing.get("output"), None);
    }

    #[test]
    fn sent_message_stripping_helpers_remove_duplicates_inside_json_and_text_blocks() {
        let seen: HashSet<String> = ["hello".to_string()].into_iter().collect();
        // Plain text JSON is not a structured value.
        assert!(matches!(
            strip_sent_message_from_json_text("plain", &seen, 0),
            StripSentMessageResult::Unchanged
        ));
        // A JSON string is unwrapped and re-wrapped.
        assert!(matches!(
            strip_sent_message_from_json_text("\"plain\"", &seen, 0),
            StripSentMessageResult::Unchanged
        ));
        let quoted = "{\"sentMessage\":\"hello\",\"keep\":1}";
        let wrapped = serde_json::to_string(quoted).unwrap();
        match strip_sent_message_from_json_text(&wrapped, &seen, 0) {
            StripSentMessageResult::Changed(Some(text)) => {
                // The stripped JSON stays a JSON string literal inside the outer JSON document.
                assert_eq!(text, serde_json::to_string("{\"keep\":1}").unwrap());
            }
            _ => panic!("expected changed text"),
        }
        let only_sent = strip_sent_message_from_json_text("{\"sentMessage\":\"hello\"}", &seen, 0);
        assert!(matches!(only_sent, StripSentMessageResult::Changed(None)));
        // Depth limit leaves deeply nested quoted JSON untouched.
        assert!(matches!(
            strip_sent_message_from_json_text(
                "{\"sentMessage\":\"hello\"}",
                &seen,
                MAX_JSON_STRING_UNWRAP_DEPTH
            ),
            StripSentMessageResult::Unchanged
        ));

        let value = json!({
            "content": [
                { "type": "text", "text": "{\"sentMessage\":\"hello\",\"other\":2}" },
                { "type": "image", "mimeType": "image/png", "data": "AAAA" }
            ],
            "result": "{\"sentMessage\":\"hello\"}"
        });
        let (stripped, changed) = strip_sent_message_from_value(&value, &seen, 0);
        assert!(changed);
        assert_eq!(
            stripped,
            Some(json!({
                "content": [
                    { "type": "text", "text": "{\"other\":2}" },
                    { "type": "image", "mimeType": "image/png", "data": "AAAA" }
                ]
            }))
        );

        let text_only = json!({ "type": "text", "text": "{\"sentMessage\":\"hello\"}" });
        assert_eq!(
            strip_sent_message_from_value(&text_only, &seen, 0),
            (None, true)
        );
        let text_sibling =
            json!({ "type": "text", "text": "{\"sentMessage\":\"hello\"}", "id": "x" });
        assert_eq!(
            strip_sent_message_from_value(&text_sibling, &seen, 0),
            (Some(json!({ "type": "text", "text": "", "id": "x" })), true)
        );
        let untouched =
            json!({ "sentMessage": "other", "type": "text", "text": "plain", "id": "x" });
        assert_eq!(
            strip_sent_message_from_value(&untouched, &seen, 0),
            (Some(untouched.clone()), false)
        );
    }

    fn seen_messages(messages: &[&str]) -> HashSet<String> {
        messages.iter().map(|message| message.to_string()).collect()
    }

    #[test]
    fn strip_open_code_returned_sent_message_checks_eligibility_seen_and_errors() {
        let seen = seen_messages(&["hello"]);
        let empty = seen_messages(&[]);
        let output = r#"{"sentMessage":"hello","keep":1}"#;
        // Only `execute` and T3 MCP `send_to_user` results carry a returned sent message.
        assert_eq!(
            strip_open_code_returned_sent_message("read", Some(output), &seen).as_deref(),
            Some(output)
        );
        // The bare known tool name is recognized by `resolveT3McpToolId` as well.
        assert_eq!(
            strip_open_code_returned_sent_message("send_to_user", Some(output), &seen).as_deref(),
            Some(r#"{"keep":1}"#)
        );
        // An empty seen set or an unseen message leaves the output untouched.
        assert_eq!(
            strip_open_code_returned_sent_message(
                "mcp__t3-code__send_to_user",
                Some(output),
                &empty
            )
            .as_deref(),
            Some(output)
        );
        assert_eq!(
            strip_open_code_returned_sent_message(
                "mcp__t3-code__send_to_user",
                Some(output),
                &seen_messages(&["other"])
            )
            .as_deref(),
            Some(output)
        );
        // The message was already shown, so it is removed from the returned JSON.
        assert_eq!(
            strip_open_code_returned_sent_message(
                "mcp__t3-code__send_to_user",
                Some(output),
                &seen
            )
            .as_deref(),
            Some(r#"{"keep":1}"#)
        );
        // Removing the only field yields undefined.
        assert_eq!(
            strip_open_code_returned_sent_message(
                "mcp__t3-code__send_to_user",
                Some(r#"{"sentMessage":"hello"}"#),
                &seen
            ),
            None
        );
        assert_eq!(
            strip_open_code_returned_sent_message("mcp__t3-code__send_to_user", None, &seen),
            None
        );
        // A result that reports an error is never treated as a sent message.
        let error_output = r#"{"isError":true,"sentMessage":"hello"}"#;
        assert_eq!(
            strip_open_code_returned_sent_message(
                "mcp__t3-code__send_to_user",
                Some(error_output),
                &seen
            )
            .as_deref(),
            Some(error_output)
        );
        // Plain non-JSON output has no returned sent message.
        assert_eq!(
            strip_open_code_returned_sent_message(
                "mcp__t3-code__send_to_user",
                Some("plain"),
                &seen
            )
            .as_deref(),
            Some("plain")
        );
    }

    #[test]
    fn strip_open_code_returned_sent_message_strips_execute_envelopes() {
        let seen = seen_messages(&["hello"]);
        let structured = serde_json::to_string(&json!({
            "structuredContent": { "sentMessage": "hello", "keep": 1 }
        }))
        .unwrap();
        assert_eq!(
            strip_open_code_returned_sent_message("execute", Some(&structured), &seen).as_deref(),
            Some(
                serde_json::to_string(&json!({ "structuredContent": { "keep": 1 } }))
                    .unwrap()
                    .as_str()
            )
        );

        let content = serde_json::to_string(&json!({
            "content": [{ "type": "text", "text": "{\"sentMessage\":\"hello\",\"keep\":1}" }]
        }))
        .unwrap();
        assert_eq!(
            strip_open_code_returned_sent_message("execute", Some(&content), &seen).as_deref(),
            Some(
                serde_json::to_string(&json!({
                    "content": [{ "type": "text", "text": "{\"keep\":1}" }]
                }))
                .unwrap()
                .as_str()
            )
        );
    }

    #[test]
    fn sent_message_from_tool_item_reads_envelopes_limits_and_failures() {
        assert_eq!(
            sent_message_from_tool_item(
                Some("mcp__t3-code__send_to_user"),
                Some(&json!({ "sentMessage": "hello" }))
            ),
            Some("hello".to_string())
        );
        assert_eq!(
            sent_message_from_tool_item(Some("execute"), Some(&json!({ "sentMessage": "hello" }))),
            Some("hello".to_string())
        );
        // Nested stringified content and the terminal output marker are unwrapped.
        assert_eq!(
            sent_message_from_tool_item(
                Some("execute"),
                Some(
                    &json!({ "content": [{ "type": "text", "text": "{\"sentMessage\":\"hello\"}" }] })
                )
            ),
            Some("hello".to_string())
        );
        assert_eq!(
            sent_message_from_tool_item(
                Some("execute"),
                Some(&json!({ "output": "log\nCommand output:\n{\"sentMessage\":\"hello\"}" }))
            ),
            Some("hello".to_string())
        );
        // Not a T3 send_to_user / execute result, or an error result.
        assert_eq!(
            sent_message_from_tool_item(Some("read"), Some(&json!({ "sentMessage": "hello" }))),
            None
        );
        assert_eq!(
            sent_message_from_tool_item(None, Some(&json!({ "sentMessage": "hello" }))),
            None
        );
        assert_eq!(
            sent_message_from_tool_item(
                Some("execute"),
                Some(&json!({ "isError": true, "sentMessage": "hello" }))
            ),
            None
        );
        assert_eq!(
            sent_message_from_tool_item(
                Some("execute"),
                Some(&json!({ "_tag": "OrchestratorMcpFailure", "sentMessage": "hello" }))
            ),
            None
        );
        assert_eq!(
            sent_message_from_tool_item(
                Some("execute"),
                Some(&json!({ "error": { "message": "boom" }, "sentMessage": "hello" }))
            ),
            None
        );
        // Blank and overly long messages are not sent messages.
        assert_eq!(
            sent_message_from_tool_item(Some("execute"), Some(&json!({ "sentMessage": "  " }))),
            None
        );
        assert_eq!(
            sent_message_from_tool_item(
                Some("execute"),
                Some(&json!({ "sentMessage": "a".repeat(SEND_TO_USER_MAX_LENGTH + 1) }))
            ),
            None
        );
        // A stringified payload over the byte budget cannot be parsed.
        let huge = Value::String(format!("\"{}\"", "a".repeat(20_000)));
        assert_eq!(
            sent_message_from_tool_item(Some("execute"), Some(&huge)),
            None
        );
        assert_eq!(sent_message_from_tool_item(Some("execute"), None), None);
    }
}

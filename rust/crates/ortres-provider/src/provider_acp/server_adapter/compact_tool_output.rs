#![allow(dead_code)]

//! `compactDynamicToolOutput`, `htmlRenderFromToolItem`, `previewRecordingIdFromToolItem` and
//! `compactT3McpToolOutput` from `packages/shared/src/toolOutput.ts`, with
//! `readHtmlRenderReference` (`htmlRender.ts`) and `readMcpAppReference` (`mcpApp.ts`). String
//! lengths count UTF-16 units and byte budgets count UTF-8 bytes, as in JavaScript.
//!
//! `ortres-store` has the same reader in `tool_output_attachments.rs`, private to it; it depends
//! on this crate, so this copy cannot use that one.

use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value, json};

use crate::server_mcp_provider_sessions::HtmlRenderReference;
use crate::t3_mcp_tools::resolve_t3_mcp_tool_id;

const MAX_PARSED_BYTES: usize = 16_384;
const MAX_METADATA_BYTES: usize = 8_192;
const MAX_ID_LENGTH: usize = 256;
const MAX_REFUSAL_LENGTH: usize = 1_000;
const REFUSAL_PREFIX: &str = "Not sent: ";
const MAX_THREADS: usize = 100;
const MAX_CONTENT_BLOCKS: usize = 32;
const MAX_ENVELOPE_DEPTH: usize = 4;
const MAX_ENVELOPE_NODES: i64 = 128;
const TERMINAL_OUTPUT_MARKER: &str = "\nCommand output:\n";
/// `SEND_TO_USER_MAX_LENGTH`.
const SEND_TO_USER_MAX_LENGTH: usize = 4_000;
/// `OPENCODE_CODE_MODE_TOOL_NAME`.
const OPENCODE_CODE_MODE_TOOL_NAME: &str = "execute";
/// `HTML_RENDER_TOOL_NAME`.
pub const HTML_RENDER_TOOL_NAME: &str = "html_render";
const HTML_RENDER_MIN_HEIGHT: f64 = 80.0;
const HTML_RENDER_MAX_HEIGHT: f64 = 2000.0;
const HTML_RENDER_MAX_TITLE_LENGTH: usize = 200;
const MAX_MEASURED_HEIGHTS: usize = 24;
/// `MCP_APP_OUTPUT_KEY`.
const MCP_APP_OUTPUT_KEY: &str = "t3McpApp";
const MCP_APP_RESOURCE_SCHEME: &str = "ui://";
const MAX_DOMAINS: usize = 32;
const MAX_DOMAIN_LENGTH: usize = 256;
const MAX_NAME_LENGTH: usize = 256;
const MAX_RESOURCE_URI_LENGTH: usize = 4096;
const CSP_KEYS: [&str; 4] = [
    "connectDomains",
    "resourceDomains",
    "frameDomains",
    "baseUriDomains",
];
const PERMISSION_KEYS: [&str; 4] = ["camera", "microphone", "geolocation", "clipboardWrite"];

fn js_length(text: &str) -> usize {
    text.encode_utf16().count()
}

struct Budget {
    remaining_bytes: usize,
    remaining_nodes: i64,
    exceeded: bool,
}

impl Budget {
    fn new() -> Self {
        Self {
            remaining_bytes: MAX_PARSED_BYTES,
            remaining_nodes: MAX_ENVELOPE_NODES,
            exceeded: false,
        }
    }
}

/// `ResultEnvelope`: the data object found, if any, and whether a layer reported a failure.
struct Envelope {
    data: Option<Map<String, Value>>,
    failed: bool,
}

const EMPTY: Envelope = Envelope {
    data: None,
    failed: false,
};

/// `readResult`. `None` stands for `undefined`.
fn read_result(value: Option<&Value>, budget: &mut Budget, depth: usize) -> Envelope {
    if depth > MAX_ENVELOPE_DEPTH {
        budget.exceeded = true;
        return EMPTY;
    }
    let nodes = budget.remaining_nodes;
    budget.remaining_nodes -= 1;
    if nodes <= 0 {
        budget.exceeded = true;
        return EMPTY;
    }
    match value {
        Some(Value::String(text)) => {
            if js_length(text) > budget.remaining_bytes || text.len() > budget.remaining_bytes {
                budget.exceeded = true;
                return EMPTY;
            }
            budget.remaining_bytes -= text.len();
            match serde_json::from_str::<Value>(text) {
                Ok(parsed) => read_result(Some(&parsed), budget, depth + 1),
                Err(_) => EMPTY,
            }
        }
        Some(Value::Array(blocks)) => {
            if blocks.len() > MAX_CONTENT_BLOCKS {
                budget.exceeded = true;
                return EMPTY;
            }
            let mut data = None;
            let mut failed = false;
            for block in blocks {
                let text = block.as_object().and_then(|block| block.get("text"));
                let inner = match text {
                    Some(Value::Object(object)) => match object.get("text") {
                        None | Some(Value::Null) => text,
                        Some(nested) => Some(nested),
                    },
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
            Envelope { data, failed }
        }
        Some(Value::Object(object)) => {
            let failed = object.get("isError") == Some(&Value::Bool(true))
                || object.get("is_error") == Some(&Value::Bool(true))
                || object.get("_tag").and_then(Value::as_str) == Some("OrchestratorMcpFailure")
                || object.get("error").is_some_and(|error| !error.is_null());
            let terminal = object.get("output").and_then(Value::as_str).unwrap_or("");
            let present = |key: &str| object.get(key).filter(|value| !value.is_null());
            let tail;
            let content = match present("structuredContent").or_else(|| present("content")) {
                Some(content) => Some(content),
                None => match terminal.find(TERMINAL_OUTPUT_MARKER) {
                    None => None,
                    Some(marker) => {
                        tail = Value::String(
                            terminal[marker + TERMINAL_OUTPUT_MARKER.len()..].to_owned(),
                        );
                        Some(&tail)
                    }
                },
            };
            match content {
                Some(content) => {
                    let nested = read_result(Some(content), budget, depth + 1);
                    Envelope {
                        data: nested.data,
                        failed: failed || nested.failed,
                    }
                }
                None => Envelope {
                    data: Some(object.clone()),
                    failed,
                },
            }
        }
        _ => EMPTY,
    }
}

/// `boundedId`.
fn bounded_id(value: Option<&Value>) -> Option<String> {
    let text = value?.as_str()?;
    if js_length(text) > MAX_ID_LENGTH || js_trim(text).is_empty() {
        return None;
    }
    Some(text.to_owned())
}

/// `Number.isSafeInteger`.
fn safe_integer(value: &Value) -> Option<i64> {
    if let Some(integer) = value.as_i64() {
        return (integer.unsigned_abs() < (1u64 << 53)).then_some(integer);
    }
    let number = value.as_f64()?;
    (number.is_finite() && number.fract() == 0.0 && number.abs() <= 9_007_199_254_740_991.0)
        .then_some(number as i64)
}

/// `readRefusal`.
fn read_refusal(data: &Map<String, Value>) -> Option<String> {
    let parsed;
    let failure: Option<&Value> = match data.get("error") {
        Some(Value::String(error)) if js_length(error) <= MAX_REFUSAL_LENGTH * 2 => {
            parsed = serde_json::from_str::<Value>(error)
                .unwrap_or_else(|_| serde_json::json!({ "message": error }));
            Some(&parsed)
        }
        _ => None,
    };
    let message = match failure {
        Some(failure) => failure.as_object()?.get("message")?,
        None => data.get("message")?,
    };
    let message = message.as_str()?;
    (message.starts_with(REFUSAL_PREFIX) && js_length(message) <= MAX_REFUSAL_LENGTH)
        .then(|| message.to_owned())
}

/// JS `Math.round`.
fn js_round(value: f64) -> f64 {
    (value + 0.5).floor()
}

/// `clampHtmlRenderHeight`.
fn clamp_html_render_height(height: f64) -> i64 {
    js_round(height).clamp(HTML_RENDER_MIN_HEIGHT, HTML_RENDER_MAX_HEIGHT) as i64
}

/// `readMeasuredHeights`.
fn read_measured_heights(value: Option<&Value>) -> Option<Value> {
    let entries = value?.as_array()?;
    if entries.is_empty() || entries.len() > MAX_MEASURED_HEIGHTS {
        return None;
    }
    let mut heights: Vec<(i64, i64)> = Vec::with_capacity(entries.len());
    for entry in entries {
        let pair = entry.as_array()?;
        if pair.len() != 2 {
            return None;
        }
        let width = pair[0].as_f64()?;
        let height = pair[1].as_f64()?;
        if !width.is_finite()
            || width.fract() != 0.0
            || !(1.0..=10_000.0).contains(&width)
            || !height.is_finite()
        {
            return None;
        }
        heights.push((width as i64, clamp_html_render_height(height)));
    }
    heights.sort_by_key(|(width, _)| *width);
    Some(Value::Array(
        heights
            .into_iter()
            .map(|(width, height)| Value::Array(vec![Value::from(width), Value::from(height)]))
            .collect(),
    ))
}

/// `readHtmlRenderReference`. A title cut inside a surrogate pair ends in U+FFFD here.
fn read_html_render_reference(value: Option<&Value>) -> Option<Value> {
    let object = value?.as_object()?;
    let attachment_id = object.get("attachmentId")?.as_str()?;
    let title = object.get("title")?.as_str()?;
    let height = object.get("height")?.as_f64()?;
    let length = js_length(attachment_id);
    if length == 0 || length > 256 || !height.is_finite() {
        return None;
    }
    let mut units: Vec<u16> = js_trim(title).encode_utf16().collect();
    units.truncate(HTML_RENDER_MAX_TITLE_LENGTH);
    let title = if units.is_empty() {
        "HTML".to_owned()
    } else {
        String::from_utf16_lossy(&units)
    };
    let mut reference = json!({
        "attachmentId": attachment_id,
        "title": title,
        "height": clamp_html_render_height(height),
    });
    if let Some(heights) = read_measured_heights(object.get("heights")) {
        reference["heights"] = heights;
    }
    Some(reference)
}

/// `DOMAIN_PATTERN`: `^(?:https?|wss?)://(?:\*\.)?[a-z0-9-]+(?:\.[a-z0-9-]+)*(?::\d{1,5})?$`, case-insensitive.
fn is_csp_domain(domain: &str) -> bool {
    let lower = domain.to_ascii_lowercase();
    let Some(rest) = ["https://", "http://", "wss://", "ws://"]
        .iter()
        .find_map(|scheme| lower.strip_prefix(scheme))
    else {
        return false;
    };
    let rest = rest.strip_prefix("*.").unwrap_or(rest);
    let (host, port) = match rest.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (rest, None),
    };
    if let Some(port) = port
        && (port.is_empty() || port.len() > 5 || !port.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return false;
    }
    !host.is_empty()
        && host.split('.').all(|label| {
            !label.is_empty()
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        })
}

/// `readMcpAppCsp`.
fn read_mcp_app_csp(value: Option<&Value>) -> Option<Value> {
    let object = value?.as_object()?;
    let mut csp = Map::new();
    for key in CSP_KEYS {
        let Some(Value::Array(domains)) = object.get(key) else {
            continue;
        };
        let domains: Vec<Value> = domains
            .iter()
            .filter(|domain| {
                domain.as_str().is_some_and(|domain| {
                    js_length(domain) <= MAX_DOMAIN_LENGTH && is_csp_domain(domain)
                })
            })
            .take(MAX_DOMAINS)
            .cloned()
            .collect();
        if !domains.is_empty() {
            csp.insert(key.to_owned(), Value::Array(domains));
        }
    }
    (!csp.is_empty()).then_some(Value::Object(csp))
}

/// `readMcpAppPermissions`.
fn read_mcp_app_permissions(value: Option<&Value>) -> Option<Value> {
    let object = value?.as_object()?;
    let mut permissions = Map::new();
    for key in PERMISSION_KEYS {
        if object.get(key).is_some_and(Value::is_object) {
            permissions.insert(key.to_owned(), Value::Object(Map::new()));
        }
    }
    (!permissions.is_empty()).then_some(Value::Object(permissions))
}

/// `boundedName` in mcpApp.ts.
fn bounded_name(value: Option<&Value>) -> Option<String> {
    let text = value?.as_str()?;
    (!js_trim(text).is_empty() && js_length(text) <= MAX_NAME_LENGTH).then(|| text.to_owned())
}

/// `readMcpAppReference`.
fn read_mcp_app_reference(value: Option<&Value>) -> Option<Map<String, Value>> {
    let object = value?.as_object()?;
    let attachment_id = bounded_name(object.get("attachmentId"))?;
    let server = bounded_name(object.get("server"))?;
    let tool = bounded_name(object.get("tool"))?;
    let resource_uri = object.get("resourceUri")?.as_str()?;
    if js_length(resource_uri) > MAX_RESOURCE_URI_LENGTH
        || !resource_uri.starts_with(MCP_APP_RESOURCE_SCHEME)
    {
        return None;
    }
    let mut reference = Map::new();
    reference.insert("attachmentId".to_owned(), Value::String(attachment_id));
    reference.insert("server".to_owned(), Value::String(server));
    reference.insert("tool".to_owned(), Value::String(tool));
    reference.insert(
        "resourceUri".to_owned(),
        Value::String(resource_uri.to_owned()),
    );
    if let Some(csp) = read_mcp_app_csp(object.get("csp")) {
        reference.insert("csp".to_owned(), csp);
    }
    if let Some(permissions) = read_mcp_app_permissions(object.get("permissions")) {
        reference.insert("permissions".to_owned(), permissions);
    }
    if let Some(Value::Bool(prefers_border)) = object.get("prefersBorder") {
        reference.insert("prefersBorder".to_owned(), Value::Bool(*prefers_border));
    }
    Some(reference)
}

fn oversized(output: &Map<String, Value>) -> bool {
    serde_json::to_string(output).is_ok_and(|text| text.len() > MAX_METADATA_BYTES)
}

/// `compactDynamicToolOutput`; `None` for `undefined`.
pub fn compact_dynamic_tool_output(value: Option<&Value>) -> Option<Map<String, Value>> {
    let mut budget = Budget::new();
    let result = read_result(value, &mut budget, 0);
    let mut output = Map::new();
    if result.failed {
        output.insert("isError".to_owned(), Value::Bool(true));
    }
    let data = if budget.exceeded { None } else { result.data };
    if let Some(data) = &data {
        for key in ["threadId", "messageId", "taskId", "scheduledTaskId"] {
            if let Some(id) = bounded_id(data.get(key)) {
                output.insert(key.to_owned(), Value::String(id));
            }
        }
        if data.get("status").and_then(Value::as_str) == Some("rolled_back") {
            output.insert("status".to_owned(), Value::String("rolled_back".to_owned()));
        }
        for key in ["linkedCount", "unlinkedCount"] {
            if let Some(count) = data.get(key).and_then(safe_integer) {
                output.insert(key.to_owned(), Value::from(count));
            }
        }
        if let Some(Value::String(sent)) = data.get("sentMessage")
            && !js_trim(sent).is_empty()
            && js_length(sent) <= SEND_TO_USER_MAX_LENGTH
        {
            output.insert("sentMessage".to_owned(), Value::String(sent.clone()));
        }
        if result.failed
            && let Some(refusal) = read_refusal(data)
        {
            output.insert("refusal".to_owned(), Value::String(refusal));
        }
        if let Some(render) = read_html_render_reference(data.get("htmlRender")) {
            output.insert("htmlRender".to_owned(), render);
        }
        if let Some(app) = read_mcp_app_reference(data.get(MCP_APP_OUTPUT_KEY)) {
            output.insert(MCP_APP_OUTPUT_KEY.to_owned(), Value::Object(app));
        }
        if let Some(Value::Object(thread)) = data.get("thread")
            && let Some(thread_id) = bounded_id(thread.get("threadId"))
        {
            let mut nested = Map::new();
            nested.insert("threadId".to_owned(), Value::String(thread_id));
            output.insert("thread".to_owned(), Value::Object(nested));
        }
        if let Some(Value::Array(entries)) = data.get("threads") {
            let mut complete = entries.len() <= MAX_THREADS;
            let mut threads = Vec::new();
            if complete {
                for entry in entries {
                    let Some(entry) = entry.as_object() else {
                        complete = false;
                        break;
                    };
                    let thread_id = bounded_id(entry.get("threadId"));
                    let rolled_back =
                        entry.get("status").and_then(Value::as_str) == Some("rolled_back");
                    if thread_id.is_none() && !rolled_back {
                        complete = false;
                        break;
                    }
                    let mut thread = Map::new();
                    if let Some(thread_id) = thread_id {
                        thread.insert("threadId".to_owned(), Value::String(thread_id));
                    }
                    if rolled_back {
                        thread.insert("status".to_owned(), Value::String("rolled_back".to_owned()));
                    }
                    threads.push(Value::Object(thread));
                }
            }
            if complete {
                output.insert("threads".to_owned(), Value::Array(threads));
            } else {
                output.shift_remove("threadId");
                output.shift_remove("status");
            }
        }
    }
    if oversized(&output) {
        for key in ["threads", "threadId", "status"] {
            output.shift_remove(key);
        }
    }
    if oversized(&output)
        && let Some(Value::Object(app)) = output.get_mut(MCP_APP_OUTPUT_KEY)
    {
        app.shift_remove("csp");
    }
    if oversized(&output) {
        output.shift_remove(MCP_APP_OUTPUT_KEY);
    }
    (!output.is_empty()).then_some(output)
}

/// `compactDynamicToolOutput(value)?.isError === true`.
pub fn tool_output_is_error(value: Option<&Value>) -> bool {
    read_result(value, &mut Budget::new(), 0).failed
}

/// `htmlRenderFromToolItem`.
pub fn html_render_from_tool_item(
    tool_name: Option<&str>,
    output: Option<&Value>,
) -> Option<HtmlRenderReference> {
    if tool_name != Some(OPENCODE_CODE_MODE_TOOL_NAME)
        && resolve_t3_mcp_tool_id(tool_name).as_deref() != Some(HTML_RENDER_TOOL_NAME)
    {
        return None;
    }
    let output = compact_dynamic_tool_output(output)?;
    if output.contains_key("isError") {
        return None;
    }
    let render = output.get("htmlRender")?;
    Some(HtmlRenderReference {
        attachment_id: render["attachmentId"].as_str()?.to_owned(),
        title: render["title"].as_str()?.to_owned(),
        height: render["height"].as_f64()?,
        heights: render
            .get("heights")
            .and_then(Value::as_array)
            .map(|heights| {
                heights
                    .iter()
                    .filter_map(|pair| Some((pair[0].as_f64()?, pair[1].as_f64()?)))
                    .collect()
            }),
    })
}

fn js_number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 {
        json!(value as i64)
    } else {
        json!(value)
    }
}

/// An `HtmlRenderReference` as the JSON a turn item carries.
pub fn html_render_reference_json(reference: &HtmlRenderReference) -> Value {
    let mut json = json!({
        "attachmentId": reference.attachment_id,
        "title": reference.title,
        "height": js_number(reference.height),
    });
    if let Some(heights) = &reference.heights {
        json["heights"] = heights
            .iter()
            .map(|(width, height)| json!([js_number(*width), js_number(*height)]))
            .collect();
    }
    json
}

/// `previewRecordingIdFromToolItem`.
pub fn preview_recording_id_from_tool_item(
    tool_name: Option<&str>,
    output: Option<&Value>,
) -> Option<String> {
    if resolve_t3_mcp_tool_id(tool_name).as_deref() != Some("preview_recording_stop") {
        return None;
    }
    let mut budget = Budget::new();
    let result = read_result(output, &mut budget, 0);
    if result.failed || budget.exceeded {
        return None;
    }
    bounded_id(result.data?.get("id"))
}

/// `compactT3McpToolOutput`.
pub fn compact_t3_mcp_tool_output(
    tool_name: Option<&str>,
    value: Option<&Value>,
) -> Option<Map<String, Value>> {
    resolve_t3_mcp_tool_id(tool_name)?;
    let compact = compact_dynamic_tool_output(value);
    let is_error = compact
        .as_ref()
        .is_some_and(|compact| compact.contains_key("isError"));
    if !is_error && let Some(id) = preview_recording_id_from_tool_item(tool_name, value) {
        let mut compact = compact.unwrap_or_default();
        compact.insert("id".to_owned(), Value::String(id));
        return Some(compact);
    }
    compact
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn compact(value: Value) -> Value {
        compact_dynamic_tool_output(Some(&value)).map_or(Value::Null, Value::Object)
    }

    #[test]
    fn keeps_ids_and_drops_partial_batches() {
        let text = json!({ "threadId": "a", "status": "rolled_back", "other": 1 }).to_string();
        let wrapped = json!([{ "type": "text", "text": text }]);
        assert_eq!(
            compact(wrapped),
            json!({ "threadId": "a", "status": "rolled_back" })
        );
        assert_eq!(
            compact(json!({ "threadId": "a", "threads": [{ "threadId": "b" }, 1] })),
            Value::Null
        );
        assert_eq!(compact(json!("plain text")), Value::Null);
        assert_eq!(
            compact(json!({ "isError": true, "content": [{ "text": "boom" }] })),
            json!({ "isError": true })
        );
    }

    #[test]
    fn reads_a_page_only_from_the_render_tool() {
        let output = json!({ "htmlRender": {
            "attachmentId": "page", "title": "  ", "height": 12.4, "heights": [[640, 90.5], [320, 5000]],
        } });
        let page = html_render_from_tool_item(Some("t3-code.html_render"), Some(&output)).unwrap();
        assert_eq!(
            html_render_reference_json(&page),
            json!({
                "attachmentId": "page", "title": "HTML", "height": 80,
                "heights": [[320, 2000], [640, 91]],
            })
        );
        assert_eq!(
            html_render_from_tool_item(Some("other.tool"), Some(&output)),
            None
        );
    }

    #[test]
    fn a_recording_keeps_its_id() {
        let output = json!({ "id": "recording" });
        let tool = Some("t3-code.preview_recording_stop");
        assert_eq!(
            compact_t3_mcp_tool_output(tool, Some(&output)).map(Value::Object),
            Some(json!({ "id": "recording" }))
        );
        assert_eq!(
            compact_t3_mcp_tool_output(Some("other.tool"), Some(&output)),
            None
        );
    }
}

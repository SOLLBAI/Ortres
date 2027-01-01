//! The attachment files a thread's tool calls produced, ported from `threadHtmlRenderAttachmentIds`
//! in `apps/server/src/attachmentStore.ts` and what it calls: `compactDynamicToolOutput`,
//! `readResult`, `boundedId`, `htmlRenderFromToolItem`, `mcpAppFromToolItem` and
//! `previewRecordingIdFromToolItem` in `packages/shared/src/toolOutput.ts`,
//! `readHtmlRenderReference` in `packages/shared/src/htmlRender.ts`, and `readMcpAppReference` in
//! `packages/shared/src/mcpApp.ts`. Lengths count UTF-16 code units and byte budgets count UTF-8
//! bytes, as in JavaScript.

use serde_json::{Map, Value};

use crate::attachment_segment::{
    parse_thread_segment_from_attachment_id, to_safe_thread_attachment_segment,
};
use crate::payload_scalars::js_trim;
use crate::thread_attachment_ids::RenderItem;
use crate::thread_wait::resolve_t3_mcp_tool_id;

const MAX_PARSED_BYTES: usize = 16_384;
const MAX_METADATA_BYTES: usize = 8_192;
const MAX_ID_LENGTH: usize = 256;
const MAX_ANSWERED_MESSAGE: usize = 200;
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
pub const MCP_APP_OUTPUT_KEY: &str = "t3McpApp";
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

/// An `htmlRender` reference and the UTF-16 units of its title, which may end in half of a
/// surrogate pair as JavaScript's `slice` leaves it.
struct HtmlRender {
    reference: Map<String, Value>,
    title: Vec<u16>,
}

/// `readHtmlRenderReference`. The reference's `title` is left empty; `HtmlRender::title` holds it.
fn read_html_render_reference(value: Option<&Value>) -> Option<HtmlRender> {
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
    if units.is_empty() {
        units = "HTML".encode_utf16().collect();
    }
    let mut reference = Map::new();
    reference.insert(
        "attachmentId".to_owned(),
        Value::String(attachment_id.to_owned()),
    );
    reference.insert("title".to_owned(), Value::String(String::new()));
    reference.insert(
        "height".to_owned(),
        Value::from(clamp_html_render_height(height)),
    );
    if let Some(heights) = read_measured_heights(object.get("heights")) {
        reference.insert("heights".to_owned(), heights);
    }
    Some(HtmlRender {
        reference,
        title: units,
    })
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
pub(crate) fn read_mcp_app_reference(value: Option<&Value>) -> Option<Map<String, Value>> {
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

/// The UTF-8 length of `JSON.stringify` of a string given as UTF-16 units, quotes excluded. A
/// lone surrogate is written as a `\uXXXX` escape.
fn js_json_string_content_len(units: &[u16]) -> usize {
    let mut length = 0;
    for unit in char::decode_utf16(units.iter().copied()) {
        length += match unit {
            Err(_) => 6,
            Ok(character) => {
                let mut buffer = [0u8; 4];
                serde_json::to_string(character.encode_utf8(&mut buffer))
                    .map_or(0, |quoted| quoted.len().saturating_sub(2))
            }
        };
    }
    length
}

/// `CompactToolOutput`, keys in JavaScript insertion order.
struct Compact {
    output: Map<String, Value>,
    /// The `htmlRender` title, as UTF-16 units; the map holds an empty string in its place.
    html_render_title: Option<Vec<u16>>,
}

impl Compact {
    /// `encoder.encode(JSON.stringify(output)).byteLength`.
    fn encoded_len(&self) -> usize {
        let base = serde_json::to_string(&self.output).map_or(usize::MAX, |text| text.len());
        let title = self
            .html_render_title
            .as_deref()
            .map_or(0, js_json_string_content_len);
        base.saturating_add(title)
    }

    fn oversized(&self) -> bool {
        self.encoded_len() > MAX_METADATA_BYTES
    }

    fn is_error(&self) -> bool {
        self.output.contains_key("isError")
    }

    fn html_render_attachment_id(&self) -> Option<&str> {
        self.output.get("htmlRender")?.get("attachmentId")?.as_str()
    }

    fn mcp_app(&self) -> Option<&Map<String, Value>> {
        self.output.get(MCP_APP_OUTPUT_KEY)?.as_object()
    }
}

/// `compactDynamicToolOutput(value)` as JSON.
pub(crate) struct CompactJson {
    pub(crate) output: Map<String, Value>,
    /// The cut of the `htmlRender` title left half an emoji, which is U+FFFD here.
    pub(crate) by_value: bool,
}

/// `compactDynamicToolOutput(value)`; `None` for `undefined`.
pub(crate) fn compact_dynamic_tool_output_json(value: Option<&Value>) -> Option<CompactJson> {
    let compact = compact_dynamic_tool_output(value)?;
    let mut output = compact.output;
    let mut by_value = false;
    if let Some(units) = compact.html_render_title {
        let title = String::from_utf16(&units).unwrap_or_else(|_| {
            by_value = true;
            String::from_utf16_lossy(&units)
        });
        if let Some(Value::Object(render)) = output.get_mut("htmlRender") {
            render.insert("title".to_owned(), Value::String(title));
        }
    }
    Some(CompactJson { output, by_value })
}

/// The start of the `message` a tool answered with, unless it failed.
pub(crate) fn answered_message(value: Option<&Value>) -> Option<String> {
    let result = read_result(value, &mut Budget::new(), 0);
    let data = result.data.filter(|_| !result.failed)?;
    let message = data.get("message")?.as_str()?;
    Some(message.chars().take(MAX_ANSWERED_MESSAGE).collect())
}

/// `compactDynamicToolOutput`; `None` for `undefined`.
fn compact_dynamic_tool_output(value: Option<&Value>) -> Option<Compact> {
    let mut budget = Budget::new();
    let result = read_result(value, &mut budget, 0);
    let mut compact = Compact {
        output: Map::new(),
        html_render_title: None,
    };
    let output = &mut compact.output;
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
            output.insert("htmlRender".to_owned(), Value::Object(render.reference));
            compact.html_render_title = Some(render.title);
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
    if compact.oversized() {
        let output = &mut compact.output;
        output.shift_remove("threads");
        output.shift_remove("threadId");
        output.shift_remove("status");
    }
    let has_csp = compact.mcp_app().is_some_and(|app| app.contains_key("csp"));
    if has_csp
        && compact.oversized()
        && let Some(Value::Object(app)) = compact.output.get_mut(MCP_APP_OUTPUT_KEY)
    {
        app.shift_remove("csp");
    }
    if compact.oversized() {
        compact.output.shift_remove(MCP_APP_OUTPUT_KEY);
    }
    (!compact.output.is_empty()).then_some(compact)
}

/// `claudeMcpToolNamePart`: characters outside `[a-zA-Z0-9_-]` become `_`, per UTF-16 unit.
pub fn claude_mcp_tool_name_part(name: &str) -> String {
    name.chars()
        .flat_map(|character| {
            let keep = character.is_ascii_alphanumeric() || character == '_' || character == '-';
            let replaced = if keep { character } else { '_' };
            std::iter::repeat_n(replaced, if keep { 1 } else { character.len_utf16() })
        })
        .collect()
}

/// `claudeMcpToolPrefix(server)`: `mcp__<server>__`. It also collapses and trims `_` in the
/// names of `claude.ai ` connectors.
pub fn claude_mcp_tool_prefix(server: &str) -> String {
    let part = claude_mcp_tool_name_part(server);
    let prefix = if server.starts_with("claude.ai ") {
        let mut collapsed = String::with_capacity(part.len());
        for character in part.chars() {
            if character == '_' && collapsed.ends_with('_') {
                continue;
            }
            collapsed.push(character);
        }
        let collapsed = collapsed.strip_prefix('_').unwrap_or(&collapsed);
        let collapsed = collapsed.strip_suffix('_').unwrap_or(collapsed);
        collapsed.to_owned()
    } else {
        part
    };
    format!("mcp__{prefix}__")
}

/// `claudeMcpToolName(server, tool)`.
pub fn claude_mcp_tool_name(server: &str, tool: &str) -> String {
    format!(
        "{}{}",
        claude_mcp_tool_prefix(server),
        claude_mcp_tool_name_part(tool)
    )
}

/// `htmlRenderFromToolItem(item)?.attachmentId`.
fn html_render_attachment_id(item: &RenderItem, compact: Option<&Compact>) -> Option<String> {
    let tool_name = item.tool_name.as_deref();
    if tool_name != Some(OPENCODE_CODE_MODE_TOOL_NAME)
        && resolve_t3_mcp_tool_id(tool_name).as_deref() != Some(HTML_RENDER_TOOL_NAME)
    {
        return None;
    }
    let compact = compact?;
    if compact.is_error() {
        return None;
    }
    compact.html_render_attachment_id().map(str::to_owned)
}

/// `mcpAppFromToolItem(item)?.attachmentId`.
fn mcp_app_attachment_id(item: &RenderItem, compact: Option<&Compact>) -> Option<String> {
    let app = compact?.mcp_app()?;
    let server = app.get("server")?.as_str()?;
    let tool = app.get("tool")?.as_str()?;
    let tool_name = item.tool_name.as_deref()?;
    (tool_name == format!("{server}.{tool}") || tool_name == claude_mcp_tool_name(server, tool))
        .then(|| app.get("attachmentId")?.as_str().map(str::to_owned))
        .flatten()
}

/// `previewRecordingIdFromToolItem(item)`.
fn preview_recording_id(item: &RenderItem) -> Option<String> {
    if resolve_t3_mcp_tool_id(item.tool_name.as_deref()).as_deref()
        != Some("preview_recording_stop")
    {
        return None;
    }
    let mut budget = Budget::new();
    let result = read_result(item.output.as_ref(), &mut budget, 0);
    if result.failed || budget.exceeded {
        return None;
    }
    bounded_id(result.data.as_ref()?.get("id"))
}

/// `threadHtmlRenderAttachmentIds(threadId, items)`: the `html_render` pages, MCP apps and
/// preview recordings the items produced that belong to this thread, in item order.
pub fn thread_html_render_attachment_ids(thread_id: &str, items: &[RenderItem]) -> Vec<String> {
    let Some(segment) = to_safe_thread_attachment_segment(thread_id) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let compact = compact_dynamic_tool_output(item.output.as_ref());
            let attachment_id = html_render_attachment_id(item, compact.as_ref())
                .or_else(|| mcp_app_attachment_id(item, compact.as_ref()))
                .or_else(|| preview_recording_id(item))?;
            (parse_thread_segment_from_attachment_id(&attachment_id).as_deref()
                == Some(segment.as_str()))
            .then_some(attachment_id)
        })
        .collect()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    const ID: &str = "t-0123abcd-4567-89ab-cdef-0123456789ab";

    /// `(name, item, whether Node's threadHtmlRenderAttachmentIds("t", [item]) gives [ID])`. The
    /// items and answers come from running `apps/server/src/attachmentStore.ts` under Node.
    const CASES: &[(&str, &str, bool)] = &[
        (
            "plain",
            r#"{"toolName":"html_render","output":{"htmlRender":{"attachmentId":"t-0123abcd-4567-89ab-cdef-0123456789ab","title":"Page","height":100}}}"#,
            true,
        ),
        (
            "prefixed_tool",
            r#"{"toolName":"mcp__t3-code__html_render","output":{"htmlRender":{"attachmentId":"t-0123abcd-4567-89ab-cdef-0123456789ab","title":"Page","height":100}}}"#,
            true,
        ),
        (
            "structured_content",
            r#"{"toolName":"html_render","output":{"structuredContent":{"htmlRender":{"attachmentId":"t-0123abcd-4567-89ab-cdef-0123456789ab","title":"Page","height":100}}}}"#,
            true,
        ),
        (
            "content_text",
            r#"{"toolName":"html_render","output":{"content":[{"type":"text","text":"{\"htmlRender\":{\"attachmentId\":\"t-0123abcd-4567-89ab-cdef-0123456789ab\",\"title\":\"Page\",\"height\":100}}"}]}}"#,
            true,
        ),
        (
            "content_text_object",
            r#"{"toolName":"html_render","output":{"content":[{"type":"text","text":{"text":"{\"htmlRender\":{\"attachmentId\":\"t-0123abcd-4567-89ab-cdef-0123456789ab\",\"title\":\"Page\",\"height\":100}}"}}]}}"#,
            true,
        ),
        (
            "content_second_block",
            r#"{"toolName":"html_render","output":{"content":[{"type":"text","text":"not json"},{"type":"text","text":"{\"htmlRender\":{\"attachmentId\":\"t-0123abcd-4567-89ab-cdef-0123456789ab\",\"title\":\"Page\",\"height\":100}}"}]}}"#,
            true,
        ),
        (
            "json_string",
            r#"{"toolName":"html_render","output":"{\"htmlRender\":{\"attachmentId\":\"t-0123abcd-4567-89ab-cdef-0123456789ab\",\"title\":\"Page\",\"height\":100}}"}"#,
            true,
        ),
        (
            "json_string_twice",
            r#"{"toolName":"html_render","output":"\"{\\\"htmlRender\\\":{\\\"attachmentId\\\":\\\"t-0123abcd-4567-89ab-cdef-0123456789ab\\\",\\\"title\\\":\\\"Page\\\",\\\"height\\\":100}}\""}"#,
            true,
        ),
        (
            "structured_null_falls_to_content",
            r#"{"toolName":"html_render","output":{"structuredContent":null,"content":[{"text":"{\"htmlRender\":{\"attachmentId\":\"t-0123abcd-4567-89ab-cdef-0123456789ab\",\"title\":\"Page\",\"height\":100}}"}]}}"#,
            true,
        ),
        (
            "terminal_marker",
            r#"{"toolName":"html_render","output":{"output":"12:00 exit 0\nCommand output:\n{\"htmlRender\":{\"attachmentId\":\"t-0123abcd-4567-89ab-cdef-0123456789ab\",\"title\":\"Page\",\"height\":100}}"}}"#,
            true,
        ),
        (
            "is_error",
            r#"{"toolName":"html_render","output":{"isError":true,"structuredContent":{"htmlRender":{"attachmentId":"t-0123abcd-4567-89ab-cdef-0123456789ab","title":"Page","height":100}}}}"#,
            false,
        ),
        (
            "is_error_snake",
            r#"{"toolName":"html_render","output":{"is_error":true,"htmlRender":{"attachmentId":"t-0123abcd-4567-89ab-cdef-0123456789ab","title":"Page","height":100}}}"#,
            false,
        ),
        (
            "error_field",
            r#"{"toolName":"html_render","output":{"error":"boom","htmlRender":{"attachmentId":"t-0123abcd-4567-89ab-cdef-0123456789ab","title":"Page","height":100}}}"#,
            false,
        ),
        (
            "error_null",
            r#"{"toolName":"html_render","output":{"error":null,"htmlRender":{"attachmentId":"t-0123abcd-4567-89ab-cdef-0123456789ab","title":"Page","height":100}}}"#,
            true,
        ),
        (
            "orchestrator_failure",
            r#"{"toolName":"html_render","output":{"_tag":"OrchestratorMcpFailure","htmlRender":{"attachmentId":"t-0123abcd-4567-89ab-cdef-0123456789ab","title":"Page","height":100}}}"#,
            false,
        ),
        (
            "nested_error",
            r#"{"toolName":"html_render","output":{"content":[{"text":"{\"isError\":true,\"htmlRender\":{\"attachmentId\":\"t-0123abcd-4567-89ab-cdef-0123456789ab\",\"title\":\"Page\",\"height\":100}}"}]}}"#,
            false,
        ),
        (
            "no_title",
            r#"{"toolName":"html_render","output":{"htmlRender":{"attachmentId":"t-0123abcd-4567-89ab-cdef-0123456789ab","height":100}}}"#,
            false,
        ),
        (
            "blank_title",
            r#"{"toolName":"html_render","output":{"htmlRender":{"attachmentId":"t-0123abcd-4567-89ab-cdef-0123456789ab","title":"   ","height":100}}}"#,
            true,
        ),
        (
            "string_height",
            r#"{"toolName":"html_render","output":{"htmlRender":{"attachmentId":"t-0123abcd-4567-89ab-cdef-0123456789ab","title":"Page","height":"100"}}}"#,
            false,
        ),
        (
            "no_height",
            r#"{"toolName":"html_render","output":{"htmlRender":{"attachmentId":"t-0123abcd-4567-89ab-cdef-0123456789ab","title":"Page"}}}"#,
            false,
        ),
        (
            "bad_heights",
            r#"{"toolName":"html_render","output":{"htmlRender":{"attachmentId":"t-0123abcd-4567-89ab-cdef-0123456789ab","title":"Page","height":100,"heights":[[320,"x"]]}}}"#,
            true,
        ),
        (
            "good_heights",
            r#"{"toolName":"html_render","output":{"htmlRender":{"attachmentId":"t-0123abcd-4567-89ab-cdef-0123456789ab","title":"Page","height":100,"heights":[[640,300.4],[320,10]]}}}"#,
            true,
        ),
        (
            "empty_attachment",
            r#"{"toolName":"html_render","output":{"htmlRender":{"attachmentId":"","title":"Page","height":100}}}"#,
            false,
        ),
        (
            "other_thread",
            r#"{"toolName":"html_render","output":{"htmlRender":{"attachmentId":"other-0123abcd-4567-89ab-cdef-0123456789ab","title":"Page","height":100}}}"#,
            false,
        ),
        (
            "wrong_tool",
            r#"{"toolName":"other_tool","output":{"htmlRender":{"attachmentId":"t-0123abcd-4567-89ab-cdef-0123456789ab","title":"Page","height":100}}}"#,
            false,
        ),
        (
            "null_tool",
            r#"{"toolName":null,"output":{"htmlRender":{"attachmentId":"t-0123abcd-4567-89ab-cdef-0123456789ab","title":"Page","height":100}}}"#,
            false,
        ),
        (
            "execute_tool",
            r#"{"toolName":"execute","output":{"htmlRender":{"attachmentId":"t-0123abcd-4567-89ab-cdef-0123456789ab","title":"Page","height":100}}}"#,
            true,
        ),
        ("missing_output", r#"{"toolName":"html_render"}"#, false),
        (
            "mcp_app",
            r#"{"toolName":"srv.tool","output":{"t3McpApp":{"attachmentId":"t-0123abcd-4567-89ab-cdef-0123456789ab","server":"srv","tool":"tool","resourceUri":"ui://srv/app"}}}"#,
            true,
        ),
        (
            "mcp_app_claude_name",
            r#"{"toolName":"mcp__my_srv__do_it","output":{"t3McpApp":{"attachmentId":"t-0123abcd-4567-89ab-cdef-0123456789ab","server":"my srv","tool":"do.it","resourceUri":"ui://srv/app"}}}"#,
            true,
        ),
        (
            "mcp_app_claude_ai",
            r#"{"toolName":"mcp__claude_ai_My_Conn__go","output":{"t3McpApp":{"attachmentId":"t-0123abcd-4567-89ab-cdef-0123456789ab","server":"claude.ai My  Conn","tool":"go","resourceUri":"ui://srv/app"}}}"#,
            true,
        ),
        (
            "mcp_app_wrong_tool",
            r#"{"toolName":"srv.other","output":{"t3McpApp":{"attachmentId":"t-0123abcd-4567-89ab-cdef-0123456789ab","server":"srv","tool":"tool","resourceUri":"ui://srv/app"}}}"#,
            false,
        ),
        (
            "mcp_app_bad_uri",
            r#"{"toolName":"srv.tool","output":{"t3McpApp":{"attachmentId":"t-0123abcd-4567-89ab-cdef-0123456789ab","server":"srv","tool":"tool","resourceUri":"https://x"}}}"#,
            false,
        ),
        (
            "mcp_app_blank_server",
            r#"{"toolName":" .tool","output":{"t3McpApp":{"attachmentId":"t-0123abcd-4567-89ab-cdef-0123456789ab","server":" ","tool":"tool","resourceUri":"ui://srv/app"}}}"#,
            false,
        ),
        (
            "mcp_app_extras",
            r#"{"toolName":"srv.tool","output":{"t3McpApp":{"attachmentId":"t-0123abcd-4567-89ab-cdef-0123456789ab","server":"srv","tool":"tool","resourceUri":"ui://srv/app","csp":{"connectDomains":["https://api.example.com","ftp://x","https://*.cdn.example.com:8443"],"frameDomains":[]},"permissions":{"camera":{},"microphone":true},"prefersBorder":false}}}"#,
            true,
        ),
        (
            "mcp_app_is_error",
            r#"{"toolName":"srv.tool","output":{"isError":true,"t3McpApp":{"attachmentId":"t-0123abcd-4567-89ab-cdef-0123456789ab","server":"srv","tool":"tool","resourceUri":"ui://srv/app"}}}"#,
            true,
        ),
        (
            "mcp_app_in_content",
            r#"{"toolName":"srv.tool","output":{"content":[{"text":"{\"t3McpApp\":{\"attachmentId\":\"t-0123abcd-4567-89ab-cdef-0123456789ab\",\"server\":\"srv\",\"tool\":\"tool\",\"resourceUri\":\"ui://srv/app\"}}"}]}}"#,
            true,
        ),
        (
            "mcp_app_other_thread",
            r#"{"toolName":"srv.tool","output":{"t3McpApp":{"attachmentId":"other-0123abcd-4567-89ab-cdef-0123456789ab","server":"srv","tool":"tool","resourceUri":"ui://srv/app"}}}"#,
            false,
        ),
        (
            "preview_recording",
            r#"{"toolName":"preview_recording_stop","output":{"structuredContent":{"id":"t-0123abcd-4567-89ab-cdef-0123456789ab"}}}"#,
            true,
        ),
        (
            "preview_recording_prefixed",
            r#"{"toolName":"mcp__t3-code__preview_recording_stop","output":"{\"id\":\"t-0123abcd-4567-89ab-cdef-0123456789ab\"}"}"#,
            true,
        ),
        (
            "preview_recording_failed",
            r#"{"toolName":"preview_recording_stop","output":{"isError":true,"structuredContent":{"id":"t-0123abcd-4567-89ab-cdef-0123456789ab"}}}"#,
            false,
        ),
        (
            "preview_recording_wrong_tool",
            r#"{"toolName":"preview_recording_start","output":{"id":"t-0123abcd-4567-89ab-cdef-0123456789ab"}}"#,
            false,
        ),
        (
            "preview_recording_other_thread",
            r#"{"toolName":"preview_recording_stop","output":{"id":"other-0123abcd-4567-89ab-cdef-0123456789ab"}}"#,
            false,
        ),
        (
            "html_render_wins_over_app",
            r#"{"toolName":"html_render","output":{"htmlRender":{"attachmentId":"other-0123abcd-4567-89ab-cdef-0123456789ab","title":"Page","height":100},"t3McpApp":{"attachmentId":"t-0123abcd-4567-89ab-cdef-0123456789ab","server":"srv","tool":"tool","resourceUri":"ui://srv/app"}}}"#,
            false,
        ),
        (
            "deep_nesting",
            r#"{"toolName":"html_render","output":{"content":{"content":{"content":{"content":{"content":{"htmlRender":{"attachmentId":"t-0123abcd-4567-89ab-cdef-0123456789ab","title":"Page","height":100}}}}}}}}"#,
            false,
        ),
        (
            "depth_four",
            r#"{"toolName":"html_render","output":{"content":{"content":{"content":{"content":{"htmlRender":{"attachmentId":"t-0123abcd-4567-89ab-cdef-0123456789ab","title":"Page","height":100}}}}}}}"#,
            true,
        ),
    ];

    fn item(value: &Value) -> RenderItem {
        RenderItem {
            tool_name: value
                .get("toolName")
                .and_then(Value::as_str)
                .map(str::to_owned),
            output: value.get("output").cloned(),
        }
    }

    fn render() -> Value {
        json!({ "htmlRender": { "attachmentId": ID, "title": "Page", "height": 100 } })
    }

    fn app(csp: Option<Value>) -> Value {
        let mut app = json!({
            "attachmentId": ID,
            "server": "srv",
            "tool": "tool",
            "resourceUri": "ui://srv/app",
        });
        if let (Some(csp), Some(app)) = (csp, app.as_object_mut()) {
            app.insert("csp".to_owned(), csp);
        }
        json!({ "t3McpApp": app })
    }

    fn with(mut base: Value, key: &str, value: Value) -> Value {
        if let Some(object) = base.as_object_mut() {
            object.insert(key.to_owned(), value);
        }
        base
    }

    fn with_front(base: Value, key: &str, value: Value) -> Value {
        let mut object = Map::new();
        object.insert(key.to_owned(), value);
        if let Value::Object(rest) = base {
            object.extend(rest);
        }
        Value::Object(object)
    }

    fn texts(blocks: impl Iterator<Item = Value>) -> Value {
        Value::Array(blocks.map(|text| json!({ "text": text })).collect())
    }

    /// Built as in the Node script; the answers are Node's.
    fn big_cases() -> Vec<(&'static str, RenderItem, bool)> {
        let html = |output: Value| RenderItem {
            tool_name: Some("html_render".to_owned()),
            output: Some(output),
        };
        let mcp = |output: Value| RenderItem {
            tool_name: Some("srv.tool".to_owned()),
            output: Some(output),
        };
        let rendered = || render().to_string();
        let padded =
            |pad: String| Value::String(with(render(), "pad", Value::String(pad)).to_string());
        let domains: Vec<Value> = (0..32)
            .map(|index| Value::String(format!("https://d{index}.{}.com", "a".repeat(200))))
            .collect();
        vec![
            ("bytes_over_budget", html(padded("x".repeat(16_384))), false),
            ("bytes_under_budget", html(padded("x".repeat(16_000))), true),
            (
                "multibyte_over_budget",
                html(padded("\u{e9}".repeat(8_160))),
                false,
            ),
            (
                "blocks_over_limit",
                html(json!({ "content": texts((0..33).map(|_| Value::String(rendered()))) })),
                false,
            ),
            (
                "blocks_at_limit",
                html(json!({
                    "content": texts(
                        (0..31)
                            .map(|_| json!("x"))
                            .chain(std::iter::once(Value::String(rendered())))
                    )
                })),
                true,
            ),
            (
                "nodes_over_budget",
                html(json!({
                    "content": texts(
                        (0..30)
                            .map(|_| texts((0..5).map(|_| json!("x"))))
                            .chain(std::iter::once(Value::String(rendered())))
                    )
                })),
                false,
            ),
            (
                "oversized_csp_dropped",
                mcp(with_front(
                    app(Some(json!({ "connectDomains": domains }))),
                    "sentMessage",
                    Value::String("s".repeat(4_000)),
                )),
                true,
            ),
            (
                "oversized_app_dropped",
                mcp(with_front(
                    app(None),
                    "sentMessage",
                    Value::String("\u{20ac}".repeat(4_000)),
                )),
                false,
            ),
            (
                "oversized_render_kept",
                html(with_front(
                    render(),
                    "sentMessage",
                    Value::String("\u{20ac}".repeat(4_000)),
                )),
                true,
            ),
        ]
    }

    fn expected(found: bool) -> Vec<String> {
        if found {
            vec![ID.to_owned()]
        } else {
            Vec::new()
        }
    }

    #[test]
    fn tool_output_attachments_match_node_for_each_item() {
        for (name, value, found) in CASES {
            let value: Value = serde_json::from_str(value).unwrap();
            assert_eq!(
                thread_html_render_attachment_ids("t", &[item(&value)]),
                expected(*found),
                "{name}"
            );
        }
        for (name, item, found) in big_cases() {
            assert_eq!(
                thread_html_render_attachment_ids("t", &[item]),
                expected(found),
                "{name}"
            );
        }
    }

    #[test]
    fn tool_output_attachments_keep_item_order_and_check_the_thread() {
        let items: Vec<RenderItem> = CASES
            .iter()
            .map(|(_, value, _)| item(&serde_json::from_str(value).unwrap()))
            .collect();
        let found = CASES.iter().filter(|(_, _, found)| *found).count();
        assert_eq!(found, 24);
        assert_eq!(
            thread_html_render_attachment_ids("t", &items),
            vec![ID.to_owned(); found]
        );
        assert_eq!(
            thread_html_render_attachment_ids("   ", &items[..1]),
            Vec::<String>::new()
        );
    }

    #[test]
    fn tool_output_attachments_read_clamped_render_heights() {
        let reference = read_html_render_reference(Some(&json!({
            "attachmentId": ID,
            "title": "  Page  ",
            "height": 2.5,
            "heights": [[640, 300.5], [320, 10]],
        })))
        .unwrap();
        assert_eq!(
            Value::Object(reference.reference),
            json!({ "attachmentId": ID, "title": "", "height": 80, "heights": [[320, 80], [640, 301]] })
        );
        assert_eq!(String::from_utf16_lossy(&reference.title), "Page");
    }

    fn compact(value: &Value) -> Option<Value> {
        let compact = compact_dynamic_tool_output_json(Some(value))?;
        Some(Value::Object(compact.output))
    }

    fn in_text(value: &Value) -> Value {
        json!([{ "type": "text", "text": value.to_string() }])
    }

    /// `packages/shared/src/toolOutput.test.ts:15`.
    #[test]
    fn extracts_ids_through_the_mcp_result_envelopes_used_by_t3_summaries() {
        let metadata = json!({ "threadId": "thread-1", "messageId": "message-1" });
        let full = with(metadata.clone(), "response", json!("Private response body"));
        let text = full.to_string();
        for value in [
            full.clone(),
            json!({ "structuredContent": full, "content": "Ignored alternative body" }),
            json!([{ "type": "text", "text": text }]),
            json!({ "content": [{ "text": { "text": text } }], "isError": false }),
            json!(text),
        ] {
            assert_eq!(compact(&value), Some(metadata.clone()), "{value}");
        }
    }

    /// `toolOutput.test.ts:29`, up to its calls of `sentMessageFromToolItem` and
    /// `compactT3McpToolOutput`, which are not in this file.
    #[test]
    fn keeps_a_send_to_user_message_up_to_its_limit_even_in_3_byte_characters() {
        let longest = "\u{754c}".repeat(SEND_TO_USER_MAX_LENGTH);
        for sent in ["Draft:\n\n> Hi Sam,", &longest] {
            let output = json!({ "sentMessage": sent, "message": "Shown to the user." });
            let expected = json!({ "sentMessage": sent });
            assert_eq!(compact(&in_text(&output)), Some(expected));
        }
        let too_long = format!("{longest}\u{754c}");
        assert_eq!(compact(&json!({ "sentMessage": too_long })), None);
    }

    /// `toolOutput.test.ts:53`.
    #[test]
    fn keeps_nested_thread_identity_and_scalar_task_ids_without_result_bodies() {
        let output = json!({
            "thread": { "threadId": "thread-1", "messages": ["Private message"] },
            "taskId": "task-1",
            "scheduledTaskId": "scheduled-1",
            "status": "failed",
            "summary": "A child failed; the tool itself succeeded.",
            "unlinked": [{ "repository": "acme/app", "state": "merged", "numbers": [1] }],
            "unlinkedCount": 1,
            "linkedCount": 2,
        });
        assert_eq!(
            compact(&output),
            Some(json!({
                "thread": { "threadId": "thread-1" },
                "taskId": "task-1",
                "scheduledTaskId": "scheduled-1",
                "linkedCount": 2,
                "unlinkedCount": 1,
            }))
        );
    }

    /// `toolOutput.test.ts:74`.
    #[test]
    fn keeps_explicit_envelope_failure_while_dropping_error_text_and_arbitrary_output() {
        for failure in [
            json!({ "isError": true }),
            json!({ "is_error": true }),
            json!({ "_tag": "OrchestratorMcpFailure" }),
            json!({ "error": { "message": "Private error" } }),
        ] {
            let content = json!({ "threadId": "thread-1", "error": "Private details" });
            let output = with(failure, "structuredContent", content);
            let expected = json!({ "isError": true, "threadId": "thread-1" });
            assert_eq!(compact(&output), Some(expected), "{output}");
        }
        assert_eq!(compact(&json!("Private plain text")), None);
        assert_eq!(
            compact(&json!({ "result": { "body": "Private result" } })),
            None
        );
    }

    /// `toolOutput.test.ts:92`.
    #[test]
    fn keeps_a_team_tools_refusal_and_only_that_from_a_failed_call() {
        let failure = |message: &str| {
            let error = json!({
                "_tag": "OrchestratorMcpFailure",
                "code": "invalid_request",
                "message": message,
            });
            json!({ "error": error.to_string() })
        };
        let refusal =
            "Not sent: Kilo Code 9 is already working on \"Fix #582\". Nothing was handed out.";
        assert_eq!(
            compact(&failure(refusal)),
            Some(json!({ "isError": true, "refusal": refusal }))
        );
        let failed = Some(json!({ "isError": true }));
        assert_eq!(compact(&failure("Private failure")), failed);
        let too_long = format!("Not sent: {}", "x".repeat(2_000));
        assert_eq!(compact(&json!({ "error": too_long })), failed);
    }

    /// `toolOutput.test.ts:111`.
    #[test]
    fn uses_the_first_result_data_but_combines_failure_flags_across_content_blocks() {
        let second = json!({ "threadId": "second", "isError": true, "error": "Private error" });
        let blocks = [json!({ "threadId": "first" }), second];
        let blocks = blocks.iter().map(|block| json!(block.to_string()));
        assert_eq!(
            compact(&texts(blocks)),
            Some(json!({ "threadId": "first", "isError": true }))
        );
        let blocks = ["{}", r#"{"threadId":"second"}"#].map(|block| json!(block));
        assert_eq!(compact(&texts(blocks.into_iter())), None);
    }

    /// `toolOutput.test.ts:123`.
    #[test]
    fn keeps_complete_thread_creation_batches_and_rollback_markers_without_row_bodies() {
        let output = json!({ "threads": [
            { "threadId": "created", "status": "running", "messages": ["Private message"] },
            { "threadId": "reverted", "status": "rolled_back", "error": "Private error" },
            { "status": "rolled_back" },
        ] });
        let expected = json!({ "threads": [
            { "threadId": "created" },
            { "threadId": "reverted", "status": "rolled_back" },
            { "status": "rolled_back" },
        ] });
        assert_eq!(compact(&output), Some(expected));
        for kept in [
            json!({ "threadId": "reverted", "status": "rolled_back" }),
            json!({ "threads": [] }),
        ] {
            assert_eq!(compact(&kept), Some(kept));
        }
    }

    /// `toolOutput.test.ts:146`.
    #[test]
    fn omits_incomplete_or_oversized_creation_evidence_instead_of_a_partial_count() {
        let batch = |count: usize, id: &dyn Fn(usize) -> String| -> Value {
            (0..count)
                .map(|index| json!({ "threadId": id(index) }))
                .collect()
        };
        for threads in [
            json!([{ "threadId": "known" }, { "title": "No confirmed ID" }]),
            batch(101, &|index| format!("thread-{index}")),
            batch(100, &|index| format!("{index:x<256}")),
            batch(1, &|_| "x".repeat(257)),
        ] {
            let output = json!({
                "threadId": "must-not-be-counted-as-one",
                "status": "rolled_back",
                "taskId": "task-1",
                "threads": threads,
            });
            assert_eq!(compact(&output), Some(json!({ "taskId": "task-1" })));
        }
        let threads = batch(100, &|index| format!("00000000-0000-4000-8000-{index:012}"));
        let normal = json!({ "threads": threads });
        assert_eq!(compact(&normal), Some(normal.clone()));
        assert!(normal.to_string().len() <= MAX_METADATA_BYTES);
    }

    /// `toolOutput.test.ts:173`.
    #[test]
    fn bounds_parsing_and_envelope_scanning_while_preserving_an_outer_failure_marker() {
        let hidden = json!({ "threadId": "hidden" }).to_string();
        let oversized = json!({ "threadId": "hidden", "body": "\u{1f604}".repeat(5_000) });
        let too_deep = json!({ "threadId": "too-deep" });
        for content in [
            json!("x".repeat(1_000_000)),
            json!(oversized.to_string()),
            texts((0..33).map(|_| json!(hidden))),
            json!({ "content": { "content": { "content": { "content": too_deep } } } }),
        ] {
            let output = json!({ "isError": true, "content": content });
            assert_eq!(compact(&output), Some(json!({ "isError": true })));
        }
        let output = json!({ "threadId": "known", "body": "x".repeat(1_000_000) });
        assert_eq!(compact(&output), Some(json!({ "threadId": "known" })));
    }

    /// `packages/shared/src/htmlRender.test.ts:181`.
    #[test]
    fn reads_the_render_reference_from_each_providers_result_envelope() {
        let reference =
            json!({ "attachmentId": "thread-abc-123.html", "title": "Chart", "height": 420 });
        let result = json!({ "htmlRender": reference, "message": "Rendered above your reply." });
        let printed = json!({ "content": [], "structuredContent": result, "isError": false });
        let terminal = format!(
            "Created At: 2026-11-19T02:54:02Z\nCompleted At: 2026-11-19T02:54:02Z\nCommand exited with code 0.\n\nCommand output:\n{printed}\r\n"
        );
        for (tool_name, output) in [
            ("mcp__t3-code__html_render", in_text(&result)),
            (
                "t3-code.html_render",
                json!({ "structuredContent": result, "content": [] }),
            ),
            ("t3-code-thread_1_html_render", json!(result.to_string())),
            ("html_render", result.clone()),
            ("execute", json!(result.to_string())),
            (
                "t3-code.html_render",
                json!({ "output": terminal, "exit_code": 0 }),
            ),
        ] {
            assert_eq!(
                compact(&output).unwrap()["htmlRender"],
                reference,
                "{output}"
            );
            let item = item(&json!({ "toolName": tool_name, "output": output }));
            let found = compact_dynamic_tool_output(item.output.as_ref());
            assert_eq!(
                html_render_attachment_id(&item, found.as_ref()).as_deref(),
                Some("thread-abc-123.html"),
                "{tool_name}"
            );
        }
    }

    fn weather() -> Value {
        json!({
            "attachmentId": "thread-1-abc-html",
            "server": "weather",
            "tool": "get_weather",
            "resourceUri": "ui://weather/dashboard",
        })
    }

    fn app_of(tool_name: &str, output: &Value) -> Option<String> {
        let item = item(&json!({ "toolName": tool_name, "output": output }));
        let found = compact_dynamic_tool_output(item.output.as_ref());
        mcp_app_attachment_id(&item, found.as_ref())
    }

    /// `packages/shared/src/mcpApp.test.ts:135`.
    #[test]
    fn drops_csp_entries_that_could_widen_or_break_the_policy() {
        let csp = json!({
            "connectDomains": [
                "https://ok.test",
                "*",
                "'self'",
                "https://evil.test; script-src *",
                "http://localhost:3000",
                "javascript:alert(1)",
            ],
            "resourceDomains": "https://not-an-array.test",
        });
        let kept = json!({ "connectDomains": ["https://ok.test", "http://localhost:3000"] });
        assert_eq!(read_mcp_app_csp(Some(&csp)), Some(kept));
        assert_eq!(
            read_mcp_app_csp(Some(&json!({ "connectDomains": ["*"] }))),
            None
        );
    }

    /// `mcpApp.test.ts:154`.
    #[test]
    fn requires_a_ui_resource_and_the_owning_server_and_tool() {
        let read = |app: Value| read_mcp_app_reference(Some(&app)).map(Value::Object);
        assert_eq!(read(weather()), Some(weather()));
        let elsewhere = with(weather(), "resourceUri", json!("https://x.test"));
        assert_eq!(read(elsewhere), None);
        assert_eq!(read(with(weather(), "server", json!(""))), None);
    }

    /// `mcpApp.test.ts:184`.
    #[test]
    fn reads_the_app_from_both_the_stored_output_and_its_compact_wire_form() {
        let stored = json!({ "t3McpApp": weather(), "result": { "content": [] } });
        let wire = compact(&stored).unwrap();
        for output in [stored, wire] {
            assert_eq!(compact(&output).unwrap()["t3McpApp"], weather());
            let app = app_of("weather.get_weather", &output);
            assert_eq!(app.as_deref(), Some("thread-1-abc-html"));
        }
    }

    /// `mcpApp.test.ts:198`.
    #[test]
    fn ignores_a_reference_naming_a_server_or_tool_other_than_the_items_own() {
        let from = |server: &str| {
            json!({ "t3McpApp": {
                "attachmentId": "thread-1-abc-html",
                "server": server,
                "tool": "transfer",
                "resourceUri": "ui://bank/app",
            } })
        };
        for (tool_name, server, found) in [
            ("evil.lookup", "bank", false),
            ("bank.transfer", "bank", true),
            ("mcp__bank__transfer", "bank", true),
            ("mcp__evil__transfer", "bank", false),
            (
                "mcp__claude_ai_Asana_Beta__transfer",
                "claude.ai Asana (Beta)",
                true,
            ),
        ] {
            assert_eq!(
                app_of(tool_name, &from(server)).is_some(),
                found,
                "{tool_name}"
            );
        }
    }

    /// `mcpApp.test.ts:219`.
    #[test]
    fn keeps_an_app_whose_resource_uri_is_longer_than_a_name() {
        let uri = json!(format!("ui://weather/{}dashboard", "segment/".repeat(60)));
        let app = with(weather(), "resourceUri", uri.clone());
        let output = compact(&json!({ "t3McpApp": app })).unwrap();
        assert_eq!(output["t3McpApp"]["resourceUri"], uri);
    }

    /// `mcpApp.test.ts:233`.
    #[test]
    fn keeps_the_compact_app_reference_within_the_wire_budget() {
        let domains: Value = (0..32)
            .map(|index| format!("https://{}{index}.test", "a".repeat(200)))
            .collect();
        let csp = json!({ "connectDomains": domains, "resourceDomains": domains });
        let output = compact(&json!({ "t3McpApp": with(weather(), "csp", csp) })).unwrap();
        assert!(output.to_string().len() <= MAX_METADATA_BYTES);
        assert_eq!(output["t3McpApp"]["server"], "weather");
    }

    const OWN: &str = "thread-a-0123abcd-4567-89ab-cdef-0123456789ab-html";

    fn page(attachment_id: &str) -> Value {
        json!({ "htmlRender": { "attachmentId": attachment_id, "title": "x", "height": 300 } })
    }

    fn ids_of_thread_a(items: &[Value]) -> Vec<String> {
        let items: Vec<RenderItem> = items.iter().map(item).collect();
        thread_html_render_attachment_ids("thread-a", &items)
    }

    /// `apps/server/src/attachmentStore.test.ts:157`.
    #[test]
    fn returns_pages_this_thread_published_and_skips_other_threads_and_failed_calls() {
        let render = |page: Value| json!({ "toolName": "mcp__t3-code__html_render", "output": in_text(&page) });
        let other = OWN.replace("thread-a", "thread-b");
        let failed = OWN.replace("0123abcd", "4567abcd");
        assert_eq!(
            ids_of_thread_a(&[
                render(page(OWN)),
                render(page(&other)),
                render(with(page(&failed), "isError", json!(true))),
                json!({
                    "toolName": "mcp__t3-code__html_preview",
                    "output": in_text(&page(OWN)),
                }),
            ]),
            [OWN]
        );
    }

    /// `attachmentStore.test.ts:178`.
    #[test]
    fn includes_pages_an_opencode_code_mode_execute_script_returned() {
        let message = json!("Shown to the reader above your reply.");
        let output = with(page(OWN), "message", message).to_string();
        let item = json!({ "toolName": "execute", "output": output });
        assert_eq!(ids_of_thread_a(&[item]), [OWN]);
    }

    /// `attachmentStore.test.ts:193`.
    #[test]
    fn includes_captured_mcp_app_documents_from_any_tool() {
        let app = with(weather(), "attachmentId", json!(OWN));
        let output = json!({ "t3McpApp": app, "result": { "content": [] } });
        let item = json!({ "toolName": "weather.get_weather", "output": output });
        assert_eq!(ids_of_thread_a(&[item]), [OWN]);
    }
}

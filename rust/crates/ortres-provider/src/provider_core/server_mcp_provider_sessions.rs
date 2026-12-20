use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::server_mcp_session::McpProviderSessionConfig;
use crate::t3_mcp_tools::resolve_t3_mcp_tool_id;

pub const MAX_KEPT_HTML_RENDERS: usize = 64;
pub const MAX_KEPT_TOOL_RESULTS: usize = 64;
pub const BOUNDED_TEXT_MARKER: &str = "[Earlier output truncated]\n\n";
pub const KEPT_HTML_END_LENGTH: usize = 8_000;

#[derive(Debug, Clone, PartialEq)]
pub struct HtmlRenderReference {
    pub attachment_id: String,
    pub title: String,
    pub height: f64,
    pub heights: Option<Vec<(f64, f64)>>,
}

#[derive(Debug, Clone)]
struct KeptHtmlRender {
    path: Option<String>,
    title: String,
    height: f64,
    html_length: usize,
    html_hash: String,
    html_end: String,
    reference: HtmlRenderReference,
}

#[derive(Debug, Clone)]
struct KeptToolResult {
    tool_name: String,
    input_hash: String,
    output_json: String,
    output: Value,
}

#[derive(Debug, Clone, Default)]
struct ToolResultState {
    entries: HashMap<String, Vec<KeptToolResult>>,
    epochs: HashMap<String, u64>,
}

fn hash_text(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

pub fn hash_tool_input(input: &Value) -> String {
    let normalized = match input {
        Value::Object(_) => input.clone(),
        _ => json!({}),
    };
    hash_text(&ortres_shared::relay_signing::stable_stringify(&normalized))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Debug, Clone, Default)]
pub struct PageInput {
    pub html: Option<Value>,
    pub path: Option<Value>,
    pub title: Option<Value>,
    pub height: Option<Value>,
}

fn is_js_whitespace(character: char) -> bool {
    matches!(
        character,
        '\u{0009}'..='\u{000d}'
            | '\u{0020}'
            | '\u{00a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_whitespace)
}

fn radix_digit(byte: u8) -> Option<u32> {
    match byte {
        b'0'..=b'9' => Some(u32::from(byte - b'0')),
        b'a'..=b'f' => Some(u32::from(byte - b'a') + 10),
        b'A'..=b'F' => Some(u32::from(byte - b'A') + 10),
        _ => None,
    }
}

fn js_number_parse(text: &str) -> Option<f64> {
    let trimmed = js_trim(text);
    if trimmed.is_empty() {
        return Some(0.0);
    }
    for (prefix, radix) in [
        ("0x", 16.0),
        ("0X", 16.0),
        ("0b", 2.0),
        ("0B", 2.0),
        ("0o", 8.0),
        ("0O", 8.0),
    ] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            if rest.is_empty() {
                return None;
            }
            let mut value = 0.0;
            for byte in rest.bytes() {
                let digit = radix_digit(byte)?;
                if f64::from(digit) >= radix {
                    return None;
                }
                value = value * radix + f64::from(digit);
            }
            return Some(value);
        }
    }
    match trimmed {
        "Infinity" | "+Infinity" => return Some(f64::INFINITY),
        "-Infinity" => return Some(f64::NEG_INFINITY),
        _ => {}
    }
    let bytes = trimmed.as_bytes();
    let mut index = 0usize;
    if matches!(bytes.first(), Some(b'+' | b'-')) {
        index += 1;
    }
    let mut digits = 0usize;
    while index < bytes.len() && bytes[index].is_ascii_digit() {
        digits += 1;
        index += 1;
    }
    if index < bytes.len() && bytes[index] == b'.' {
        index += 1;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            digits += 1;
            index += 1;
        }
    }
    if digits == 0 {
        return None;
    }
    if index < bytes.len() && matches!(bytes[index], b'e' | b'E') {
        index += 1;
        if index < bytes.len() && matches!(bytes[index], b'+' | b'-') {
            index += 1;
        }
        let mut exponent_digits = 0usize;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            exponent_digits += 1;
            index += 1;
        }
        if exponent_digits == 0 {
            return None;
        }
    }
    if index != bytes.len() {
        return None;
    }
    trimmed.parse::<f64>().ok()
}

fn height_matches(page_height: f64, input_height: &Option<Value>) -> bool {
    if let Some(Value::String(text)) = input_height {
        if js_trim(text).is_empty() {
            return false;
        }
        return js_number_parse(text).is_some_and(|height| height == page_height);
    }
    match input_height {
        Some(Value::Number(number)) => number.as_f64() == Some(page_height),
        _ => false,
    }
}

fn title_matches(page_title: &str, input_title: &Option<Value>) -> bool {
    matches!(input_title, Some(Value::String(title)) if title == page_title)
}

fn matching_page_index(kept: &[KeptHtmlRender], input: &PageInput) -> isize {
    let same_frame = |page: &KeptHtmlRender| {
        title_matches(&page.title, &input.title) && height_matches(page.height, &input.height)
    };
    let path_present = input.path.as_ref().is_some_and(|value| !value.is_null());
    let html_present = input.html.as_ref().is_some_and(|value| !value.is_null());
    if path_present && html_present {
        return -1;
    }
    if let Some(Value::String(path)) = &input.path
        && !path.is_empty()
    {
        return kept
            .iter()
            .position(|page| page.path.as_deref() == Some(path.as_str()) && same_frame(page))
            .map_or(-1, |index| index as isize);
    }
    let Some(Value::String(html)) = &input.html else {
        return -1;
    };
    if html.is_empty() {
        return -1;
    }
    let html_hash = hash_text(html);
    let tail = html.strip_prefix(BOUNDED_TEXT_MARKER);
    let matches: Vec<usize> = kept
        .iter()
        .enumerate()
        .filter_map(|(index, page)| {
            let tail_match = tail.is_some_and(|tail| {
                let tail_length = tail.encode_utf16().count();
                page.path.is_none()
                    && tail_length > 0
                    && tail_length < page.html_length
                    && page.html_end.ends_with(tail)
            });
            if page.path.is_none()
                && same_frame(page)
                && (page.html_hash == html_hash || tail_match)
            {
                Some(index)
            } else {
                None
            }
        })
        .collect();
    if matches.len() > 1
        && matches.iter().all(|index| {
            kept.get(*index)
                .is_some_and(|page| page.html_hash == html_hash)
        })
    {
        return matches[0] as isize;
    }
    if matches.len() == 1 {
        return matches[0] as isize;
    }
    -1
}

fn matching_tool_result_index(
    kept: &[KeptToolResult],
    tool_name: &str,
    input: &Value,
    reported: Option<&Value>,
) -> isize {
    let input_hash = hash_tool_input(input);
    if let Some(reported) = reported {
        let reported_json = ortres_shared::relay_signing::stable_stringify(reported);
        return kept
            .iter()
            .position(|entry| {
                entry.tool_name == tool_name
                    && entry.input_hash == input_hash
                    && entry.output_json == reported_json
            })
            .map_or(-1, |index| index as isize);
    }
    let matches: Vec<usize> = kept
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| {
            if entry.tool_name == tool_name && entry.input_hash == input_hash {
                Some(index)
            } else {
                None
            }
        })
        .collect();
    if matches.is_empty() {
        return -1;
    }
    if matches.len() == 1 {
        return matches[0] as isize;
    }
    let first_output = kept
        .get(matches[0])
        .map(|entry| entry.output_json.as_str())
        .unwrap_or("");
    if matches.iter().all(|index| {
        kept.get(*index)
            .is_some_and(|entry| entry.output_json == first_output)
    }) {
        matches[0] as isize
    } else {
        -1
    }
}

fn clear_thread_tool_results(state: &ToolResultState, thread_id: &str) -> ToolResultState {
    let mut next = state.clone();
    next.entries.remove(thread_id);
    let next_epoch = state.epochs.get(thread_id).copied().unwrap_or(0) + 1;
    next.epochs.insert(thread_id.to_owned(), next_epoch);
    next
}

struct SessionStore {
    sessions: HashMap<String, McpProviderSessionConfig>,
    html_renders: HashMap<String, Vec<KeptHtmlRender>>,
    tool_result_state: ToolResultState,
}

#[derive(Clone)]
pub struct McpProviderSessions {
    inner: Arc<Mutex<SessionStore>>,
}

impl McpProviderSessions {
    fn new() -> Self {
        McpProviderSessions {
            inner: Arc::new(Mutex::new(SessionStore {
                sessions: HashMap::new(),
                html_renders: HashMap::new(),
                tool_result_state: ToolResultState::default(),
            })),
        }
    }

    pub fn set(&self, config: McpProviderSessionConfig) {
        let thread_id = config.thread_id.clone();
        let mut store = lock(&self.inner);
        let replaced = store
            .sessions
            .get(&thread_id)
            .is_none_or(|current| current.provider_session_id != config.provider_session_id);
        if replaced {
            store.html_renders.remove(&thread_id);
            store.tool_result_state =
                clear_thread_tool_results(&store.tool_result_state, &thread_id);
        }
        store.sessions.insert(thread_id, config);
    }

    pub fn read(&self, thread_id: &str) -> Option<McpProviderSessionConfig> {
        lock(&self.inner).sessions.get(thread_id).cloned()
    }

    pub fn clear(&self, thread_id: &str) {
        let mut store = lock(&self.inner);
        store.sessions.remove(thread_id);
        store.html_renders.remove(thread_id);
        store.tool_result_state = clear_thread_tool_results(&store.tool_result_state, thread_id);
    }

    pub fn record_html_render(
        &self,
        thread_id: &str,
        html: &str,
        path: Option<&str>,
        title: &str,
        height: f64,
        reference: HtmlRenderReference,
    ) {
        let units: Vec<u16> = html.encode_utf16().collect();
        let html_end = {
            let start = units.len().saturating_sub(KEPT_HTML_END_LENGTH);
            String::from_utf16_lossy(&units[start..])
        };
        let kept = KeptHtmlRender {
            path: path.map(str::to_owned),
            title: title.to_owned(),
            height,
            html_length: units.len(),
            html_hash: hash_text(html),
            html_end,
            reference,
        };
        let mut store = lock(&self.inner);
        let renders = store.html_renders.entry(thread_id.to_owned()).or_default();
        renders.push(kept);
        if renders.len() > MAX_KEPT_HTML_RENDERS {
            let overflow = renders.len() - MAX_KEPT_HTML_RENDERS;
            renders.drain(0..overflow);
        }
    }

    pub fn take_html_render(
        &self,
        thread_id: &str,
        input: &PageInput,
        reported: Option<&HtmlRenderReference>,
    ) -> Option<HtmlRenderReference> {
        let mut store = lock(&self.inner);
        let kept = store.html_renders.get(thread_id)?.clone();
        let index = match reported {
            Some(reported) => kept
                .iter()
                .position(|page| page.reference.attachment_id == reported.attachment_id)
                .map_or(-1, |index| index as isize),
            None => matching_page_index(&kept, input),
        };
        if index < 0 {
            return None;
        }
        let index = index as usize;
        let reference = kept.get(index)?.reference.clone();
        let rest: Vec<KeptHtmlRender> = kept
            .into_iter()
            .enumerate()
            .filter_map(|(kept_index, page)| (kept_index != index).then_some(page))
            .collect();
        if rest.is_empty() {
            store.html_renders.remove(thread_id);
        } else {
            store.html_renders.insert(thread_id.to_owned(), rest);
        }
        Some(reference)
    }

    pub fn tool_result_epoch(&self, thread_id: &str) -> u64 {
        lock(&self.inner)
            .tool_result_state
            .epochs
            .get(thread_id)
            .copied()
            .unwrap_or(0)
    }

    pub fn record_tool_result(
        &self,
        thread_id: &str,
        tool_name: &str,
        input: &Value,
        output: &Value,
        provider_session_id: Option<&str>,
        epoch: Option<u64>,
    ) {
        let mut store = lock(&self.inner);
        if let Some(provider_session_id) = provider_session_id
            && let Some(active) = store.sessions.get(thread_id)
            && active.provider_session_id != provider_session_id
        {
            return;
        }
        let canonical_tool =
            resolve_t3_mcp_tool_id(Some(tool_name)).unwrap_or_else(|| tool_name.to_owned());
        let entry = KeptToolResult {
            tool_name: canonical_tool,
            input_hash: hash_tool_input(input),
            output_json: ortres_shared::relay_signing::stable_stringify(output),
            output: output.clone(),
        };
        if let Some(expected_epoch) = epoch
            && store
                .tool_result_state
                .epochs
                .get(thread_id)
                .copied()
                .unwrap_or(0)
                != expected_epoch
        {
            return;
        }
        let entries = store
            .tool_result_state
            .entries
            .entry(thread_id.to_owned())
            .or_default();
        entries.push(entry);
        if entries.len() > MAX_KEPT_TOOL_RESULTS {
            let overflow = entries.len() - MAX_KEPT_TOOL_RESULTS;
            entries.drain(0..overflow);
        }
    }

    pub fn take_tool_result(
        &self,
        thread_id: &str,
        tool_name: &str,
        input: &Value,
        reported: Option<&Value>,
    ) -> Option<Value> {
        let canonical_tool =
            resolve_t3_mcp_tool_id(Some(tool_name)).unwrap_or_else(|| tool_name.to_owned());
        let mut store = lock(&self.inner);
        let kept = store
            .tool_result_state
            .entries
            .get(thread_id)
            .cloned()
            .unwrap_or_default();
        let index = matching_tool_result_index(&kept, &canonical_tool, input, reported);
        if index < 0 {
            return None;
        }
        let index = index as usize;
        let output = kept.get(index)?.output.clone();
        let rest: Vec<KeptToolResult> = kept
            .into_iter()
            .enumerate()
            .filter_map(|(kept_index, entry)| (kept_index != index).then_some(entry))
            .collect();
        if rest.is_empty() {
            store.tool_result_state.entries.remove(thread_id);
        } else {
            store
                .tool_result_state
                .entries
                .insert(thread_id.to_owned(), rest);
        }
        Some(output)
    }

    pub fn clear_tool_results(&self, thread_id: &str) {
        let mut store = lock(&self.inner);
        store.tool_result_state = clear_thread_tool_results(&store.tool_result_state, thread_id);
    }
}

pub fn make() -> McpProviderSessions {
    McpProviderSessions::new()
}

pub fn layer() -> McpProviderSessions {
    make()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn thread_config() -> McpProviderSessionConfig {
        McpProviderSessionConfig {
            environment_id: "env-tool-results".to_owned(),
            thread_id: "thread-tool-results".to_owned(),
            provider_session_id: "session-2".to_owned(),
            provider_instance_id: "codex".to_owned(),
            project_id: None,
            agent_profile_id: None,
            endpoint: "http://127.0.0.1/mcp".to_owned(),
            authorization_header: "Bearer token".to_owned(),
            browser_tools_available: false,
            capabilities: None,
            agent_device_environment: None,
            inference_gateway: None,
            has_pending_wake: None,
        }
    }

    #[test]
    fn requires_exact_tool_input_output_match_when_reported_and_refuses_ambiguous_differing_outputs()
     {
        let sessions = layer();
        let thread_id = "thread-tool-results";
        sessions.record_tool_result(
            thread_id,
            "send_to_user",
            &json!({"message": "A"}),
            &json!({"isError": true}),
            None,
            None,
        );
        sessions.record_tool_result(
            thread_id,
            "send_to_user",
            &json!({"message": "B"}),
            &json!({"sentMessage": "B"}),
            None,
            None,
        );
        assert_eq!(
            sessions.take_tool_result(
                thread_id,
                "send_to_user",
                &json!({"message": "B"}),
                Some(&json!({"isError": true})),
            ),
            None
        );
        assert_eq!(
            sessions.take_tool_result(
                thread_id,
                "send_to_user",
                &json!({"message": "A"}),
                Some(&json!({"isError": true})),
            ),
            Some(json!({"isError": true}))
        );
        assert_eq!(
            sessions.take_tool_result(thread_id, "send_to_user", &json!({"message": "B"}), None),
            Some(json!({"sentMessage": "B"}))
        );

        sessions.record_tool_result(
            thread_id,
            "send_to_user",
            &json!({"message": "Same"}),
            &json!({"sentMessage": "Same"}),
            None,
            None,
        );
        sessions.record_tool_result(
            thread_id,
            "send_to_user",
            &json!({"message": "Same"}),
            &json!({"sentMessage": "Same"}),
            None,
            None,
        );
        assert_eq!(
            sessions.take_tool_result(thread_id, "send_to_user", &json!({"message": "Same"}), None),
            Some(json!({"sentMessage": "Same"}))
        );
        assert_eq!(
            sessions.take_tool_result(thread_id, "send_to_user", &json!({"message": "Same"}), None),
            Some(json!({"sentMessage": "Same"}))
        );

        sessions.record_tool_result(
            thread_id,
            "delegate_task",
            &json!({"task": "Audit"}),
            &json!({"taskId": "task-1"}),
            None,
            None,
        );
        sessions.record_tool_result(
            thread_id,
            "delegate_task",
            &json!({"task": "Audit"}),
            &json!({"taskId": "task-2"}),
            None,
            None,
        );
        assert_eq!(
            sessions.take_tool_result(thread_id, "delegate_task", &json!({"task": "Audit"}), None),
            None
        );
        assert_eq!(
            sessions.take_tool_result(
                thread_id,
                "delegate_task",
                &json!({"task": "Audit"}),
                Some(&json!({"taskId": "task-2"})),
            ),
            Some(json!({"taskId": "task-2"}))
        );
        assert_eq!(
            sessions.take_tool_result(thread_id, "delegate_task", &json!({"task": "Audit"}), None),
            Some(json!({"taskId": "task-1"}))
        );
    }

    #[test]
    fn drops_stale_session_writes_and_clears_unconsumed_results_on_clear_tool_results() {
        let sessions = layer();
        let thread_id = "thread-tool-results";
        sessions.set(thread_config());
        sessions.record_tool_result(
            thread_id,
            "send_to_user",
            &json!({"message": "Old"}),
            &json!({"sentMessage": "Old"}),
            Some("session-1"),
            None,
        );
        assert_eq!(
            sessions.take_tool_result(thread_id, "send_to_user", &json!({"message": "Old"}), None),
            None
        );
        sessions.record_tool_result(
            thread_id,
            "send_to_user",
            &json!({"message": "Current"}),
            &json!({"sentMessage": "Current"}),
            Some("session-2"),
            None,
        );
        let turn1_epoch = sessions.tool_result_epoch(thread_id);
        sessions.clear_tool_results(thread_id);
        assert_eq!(
            sessions.take_tool_result(
                thread_id,
                "send_to_user",
                &json!({"message": "Current"}),
                None
            ),
            None
        );
        sessions.record_tool_result(
            thread_id,
            "send_to_user",
            &json!({"message": "Late from turn 1"}),
            &json!({"sentMessage": "Late from turn 1"}),
            Some("session-2"),
            Some(turn1_epoch),
        );
        assert_eq!(
            sessions.take_tool_result(
                thread_id,
                "send_to_user",
                &json!({"message": "Late from turn 1"}),
                None
            ),
            None
        );
    }

    #[test]
    fn js_number_parse_matches_number_conversion() {
        assert_eq!(js_number_parse("0x10"), Some(16.0));
        assert_eq!(js_number_parse(" 0X1f "), Some(31.0));
        assert_eq!(js_number_parse("0b101"), Some(5.0));
        assert_eq!(js_number_parse("0o17"), Some(15.0));
        assert_eq!(js_number_parse(" 16 "), Some(16.0));
        assert_eq!(js_number_parse("+16.5"), Some(16.5));
        assert_eq!(js_number_parse("-1e2"), Some(-100.0));
        assert_eq!(js_number_parse(""), Some(0.0));
        assert_eq!(js_number_parse(" \t\n"), Some(0.0));
        assert_eq!(js_number_parse("Infinity"), Some(f64::INFINITY));
        assert_eq!(js_number_parse("+Infinity"), Some(f64::INFINITY));
        assert_eq!(js_number_parse("-Infinity"), Some(f64::NEG_INFINITY));
        assert_eq!(js_number_parse("0x"), None);
        assert_eq!(js_number_parse("0xgg"), None);
        assert_eq!(js_number_parse("0b102"), None);
        assert_eq!(js_number_parse("infinity"), None);
        assert_eq!(js_number_parse("NaN"), None);
        assert_eq!(js_number_parse("16px"), None);
        assert_eq!(js_number_parse("+0x10"), None);
    }

    #[test]
    fn height_matches_uses_javascript_number_conversion() {
        let hex = Some(Value::String("0x10".to_owned()));
        assert!(height_matches(16.0, &hex));
        assert!(height_matches(
            16.0,
            &Some(Value::String(" 0x10 ".to_owned()))
        ));
        let page_from_hex = js_number_parse("0x10").unwrap();
        assert!(height_matches(page_from_hex, &hex));
        assert!(!height_matches(
            16.0,
            &Some(Value::String("0x11".to_owned()))
        ));
        assert!(!height_matches(
            16.0,
            &Some(Value::String("   ".to_owned()))
        ));

        let sessions = layer();
        let thread_id = "thread-height";
        let reference = HtmlRenderReference {
            attachment_id: "att-1".to_owned(),
            title: "Title".to_owned(),
            height: 16.0,
            heights: None,
        };
        sessions.record_html_render(
            thread_id,
            "<p>hi</p>",
            Some("/page"),
            "Title",
            16.0,
            reference.clone(),
        );
        let input = PageInput {
            html: None,
            path: Some(json!("/page")),
            title: Some(json!("Title")),
            height: hex,
        };
        assert_eq!(
            sessions.take_html_render(thread_id, &input, None),
            Some(reference)
        );
    }
}

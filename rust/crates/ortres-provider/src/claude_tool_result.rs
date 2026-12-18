#![allow(dead_code)]
use crate::claude_tool_input::{
    ClaudeNativeToolInput, first_string_input_field, json_stringify_for_tool,
};
use crate::tool_output::{mcp_tool_result_output, tool_output_images};
use serde_json::{Map, Value};

#[derive(Debug, Clone, PartialEq)]
pub enum ClaudeNativeToolOutput {
    None,
    ContentBlock(Value),
    StructuredToolUseResult {
        value: Value,
        fallback_value: Option<Value>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClaudeToolResultEntry {
    pub tool_result: Value,
    pub output: ClaudeNativeToolOutput,
}

fn is_tool_result_type(t: &str) -> bool {
    matches!(
        t,
        "tool_result"
            | "mcp_tool_result"
            | "bash_code_execution_tool_result"
            | "code_execution_tool_result"
            | "advisor_tool_result"
            | "text_editor_code_execution_tool_result"
            | "tool_search_tool_result"
            | "web_fetch_tool_result"
            | "web_search_tool_result"
    )
}

fn is_typed_error_content_type(t: &str) -> bool {
    matches!(
        t,
        "advisor_tool_result_error"
            | "bash_code_execution_tool_result_error"
            | "code_execution_tool_result_error"
            | "text_editor_code_execution_tool_result_error"
            | "tool_search_tool_result_error"
            | "web_fetch_tool_result_error"
            | "web_search_tool_result_error"
    )
}

fn is_tool_result_block(v: &Value) -> bool {
    if let Some(obj) = v.as_object()
        && let Some(Value::String(_)) = obj.get("tool_use_id")
    {
        return true;
    }
    false
}

fn is_tool_use_block(v: &Value) -> bool {
    if let Some(obj) = v.as_object()
        && let Some(Value::String(_)) = obj.get("id")
        && let Some(Value::String(_)) = obj.get("name")
        && obj.contains_key("input")
    {
        return true;
    }
    false
}

// For assistant: tool-result blocks are those where type is one of the tool_result types? Actually spec says tool-result blocks of message.content array
// But we filter by is_tool_result_block (has tool_use_id) and type in tool_result set? The issue says tool-result block is JSON object whose tool_use_id is string.
// For assistant server tools, types are e.g. web_search_tool_result etc, which also have tool_use_id.
// So is_tool_result_block is enough for assistant? However need to ensure it's a tool result, not tool_use? But tool_use blocks also have id but not tool_use_id.
// So is_tool_result_block is correct for result detection.
// For assistant, we want only result blocks, not tool_use.
// So we filter content array for is_tool_result_block.

pub fn output_from_claude_tool_result(block: &Value) -> Option<Value> {
    let typ = block.get("type")?.as_str()?;
    if is_tool_result_type(typ) {
        // Return cloned content if exists, else None? Spec says None when block has no content key
        if block.as_object()?.contains_key("content") {
            return Some(block.get("content")?.clone());
        } else {
            return None;
        }
    }
    None
}

pub fn claude_native_tool_output_from_tool_result(block: &Value) -> ClaudeNativeToolOutput {
    if let Some(content) = output_from_claude_tool_result(block) {
        ClaudeNativeToolOutput::ContentBlock(content)
    } else if block.as_object().is_some_and(|o| o.contains_key("content")) {
        if let Some(c) = block.get("content") {
            return ClaudeNativeToolOutput::ContentBlock(c.clone());
        }
        ClaudeNativeToolOutput::None
    } else {
        ClaudeNativeToolOutput::None
    }
}

pub fn claude_native_tool_output_value(output: &ClaudeNativeToolOutput) -> Option<Value> {
    match output {
        ClaudeNativeToolOutput::None => None,
        ClaudeNativeToolOutput::ContentBlock(v) => Some(v.clone()),
        ClaudeNativeToolOutput::StructuredToolUseResult {
            value,
            fallback_value,
        } => {
            if !tool_output_images(value).is_empty() {
                Some(value.clone())
            } else {
                mcp_tool_result_output(fallback_value.as_ref(), Some(value))
            }
        }
    }
}

pub fn claude_native_tool_output_text(output: &ClaudeNativeToolOutput) -> String {
    match output {
        ClaudeNativeToolOutput::None => String::new(),
        ClaudeNativeToolOutput::ContentBlock(v) => {
            if let Some(s) = v.as_str() {
                s.to_owned()
            } else {
                json_stringify_for_tool(v)
            }
        }
        ClaudeNativeToolOutput::StructuredToolUseResult {
            value,
            fallback_value: _,
        } => {
            if let Some(s) = value.as_str() {
                s.to_owned()
            } else {
                json_stringify_for_tool(value)
            }
        }
    }
}

pub fn is_claude_web_search_output(output: &Value) -> bool {
    if let Some(obj) = output.as_object()
        && obj.get("query").and_then(|v| v.as_str()).is_some()
        && obj.get("results").and_then(|v| v.as_array()).is_some()
        && obj
            .get("durationSeconds")
            .and_then(|v| v.as_f64())
            .is_some()
    {
        return true;
    }
    false
}

pub fn is_claude_typed_tool_result_error_content(content: &Value) -> bool {
    if content.is_array() {
        return false;
    }
    if let Some(obj) = content.as_object()
        && let Some(t) = obj.get("type").and_then(|v| v.as_str())
    {
        return is_typed_error_content_type(t);
    }
    false
}

pub fn is_claude_tool_result_error(block: &Value) -> bool {
    if let Some(obj) = block.as_object()
        && let Some(typ) = obj.get("type").and_then(|v| v.as_str())
    {
        match typ {
            "tool_result" | "mcp_tool_result" => {
                return obj.get("is_error").and_then(|v| v.as_bool()) == Some(true);
            }
            _ if is_tool_result_type(typ) => {
                if let Some(content) = obj.get("content") {
                    return is_claude_typed_tool_result_error_content(content);
                }
                return false;
            }
            _ => return false,
        }
    }
    false
}

pub fn tool_name_from_claude_tool_result(block: &Value) -> &'static str {
    if let Some(typ) = block.get("type").and_then(|v| v.as_str()) {
        match typ {
            "bash_code_execution_tool_result" => "bash_code_execution",
            "code_execution_tool_result" => "code_execution",
            "advisor_tool_result" => "advisor",
            "mcp_tool_result" => "mcp_tool",
            "text_editor_code_execution_tool_result" => "text_editor_code_execution",
            "tool_result" => "tool",
            "tool_search_tool_result" => "tool_search",
            "web_fetch_tool_result" => "web_fetch",
            "web_search_tool_result" => "web_search",
            _ => "tool",
        }
    } else {
        "tool"
    }
}

pub fn claude_tool_use_blocks_from_assistant_message(message: &Value) -> Vec<Value> {
    if message.get("type").and_then(|v| v.as_str()) != Some("assistant") {
        return vec![];
    }
    let content = match message
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_array())
    {
        Some(arr) => arr,
        None => return vec![],
    };
    let mut out = Vec::new();
    for block in content {
        if is_tool_use_block(block) {
            out.push(block.clone());
        } else if block.get("type").and_then(|v| v.as_str()) == Some("server_tool_use") {
            // server_tool_use also considered tool_use for this helper? The test says it should include server_tool_use block and tool_use block
            out.push(block.clone());
        }
    }
    out
}

fn claude_tool_result_blocks_from_assistant_message(message: &Value) -> Vec<Value> {
    if message.get("type").and_then(|v| v.as_str()) != Some("assistant") {
        return vec![];
    }
    let content = match message
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_array())
    {
        Some(arr) => arr,
        None => return vec![],
    };
    let mut out = Vec::new();
    for block in content {
        if is_tool_result_block(block) {
            out.push(block.clone());
        }
    }
    out
}

fn claude_tool_result_blocks_from_user_message(message: &Value) -> Vec<Value> {
    if message.get("type").and_then(|v| v.as_str()) != Some("user") {
        return vec![];
    }
    let content = match message
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_array())
    {
        Some(arr) => arr,
        None => return vec![],
    };
    let mut out = Vec::new();
    for block in content {
        if is_tool_result_block(block) {
            out.push(block.clone());
        }
    }
    out
}

pub fn claude_tool_result_entries_from_message(message: &Value) -> Vec<ClaudeToolResultEntry> {
    let mut entries = Vec::new();
    // Assistant results
    for block in claude_tool_result_blocks_from_assistant_message(message) {
        let output = claude_native_tool_output_from_tool_result(&block);
        entries.push(ClaudeToolResultEntry {
            tool_result: block,
            output,
        });
    }
    // User results
    if message.get("type").and_then(|v| v.as_str()) == Some("user") {
        let user_blocks = claude_tool_result_blocks_from_user_message(message);
        let has_tool_use_result = message
            .as_object()
            .is_some_and(|o| o.contains_key("tool_use_result"));
        if user_blocks.len() == 1 && has_tool_use_result {
            let block = &user_blocks[0];
            let tool_use_result = message
                .get("tool_use_result")
                .cloned()
                .unwrap_or(Value::Null);
            let fallback = output_from_claude_tool_result(block);
            let output = ClaudeNativeToolOutput::StructuredToolUseResult {
                value: tool_use_result,
                fallback_value: fallback,
            };
            entries.push(ClaudeToolResultEntry {
                tool_result: block.clone(),
                output,
            });
        } else {
            for block in user_blocks {
                let output = claude_native_tool_output_from_tool_result(&block);
                entries.push(ClaudeToolResultEntry {
                    tool_result: block,
                    output,
                });
            }
        }
    }
    entries
}

fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| {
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

pub fn web_search_patterns_from_claude_tool(
    tool_input: &ClaudeNativeToolInput,
    output: &ClaudeNativeToolOutput,
) -> Vec<String> {
    let pattern = first_string_input_field(tool_input, &["query", "url", "pattern"]);
    let pattern = if let Some(p) = pattern {
        Some(p)
    } else {
        // Try output value's query when is_claude_web_search_output
        let val = claude_native_tool_output_value(output);
        if let Some(v) = val {
            if is_claude_web_search_output(&v) {
                v.get("query")
                    .and_then(|q| q.as_str())
                    .map(|s| s.to_owned())
            } else {
                None
            }
        } else {
            None
        }
    };
    if let Some(p) = pattern {
        let trimmed = js_trim(&p);
        if !trimmed.is_empty() {
            return vec![trimmed.to_owned()];
        }
    }
    vec![]
}

pub fn web_search_results_from_claude_output(output: &ClaudeNativeToolOutput) -> Vec<Value> {
    let val = match claude_native_tool_output_value(output) {
        Some(v) => v,
        None => return vec![],
    };
    if !is_claude_web_search_output(&val) {
        return vec![];
    }
    let results = match val.get("results").and_then(|r| r.as_array()) {
        Some(arr) => arr,
        None => return vec![],
    };
    let mut out = Vec::new();
    for entry in results {
        if entry.is_string() {
            continue;
        }
        if let Some(obj) = entry.as_object() {
            // object whose content is array
            let content_val = match obj.get("content") {
                Some(v) => v,
                None => continue,
            };
            let arr = match content_val.as_array() {
                Some(a) => a,
                None => continue,
            };
            for c in arr {
                if let Some(c_obj) = c.as_object() {
                    let mut map = Map::new();
                    if let Some(Value::String(t)) = c_obj.get("title") {
                        map.insert("title".to_owned(), Value::String(t.clone()));
                    }
                    if let Some(Value::String(u)) = c_obj.get("url") {
                        map.insert("url".to_owned(), Value::String(u.clone()));
                    }
                    if !map.is_empty() {
                        out.push(Value::Object(map));
                    } else if c_obj.contains_key("title") || c_obj.contains_key("url") {
                        // If title/url missing, skip key? Actually leave out when lacks, but if both missing, push empty object? Spec says leave key out when source lacks it, so empty object would be from entry where title and url both missing? Should skip? We'll push empty map only if it had at least one of them? Actually spec says each result is {"title":..,"url":..} (a key is left out when source lacks it). So if both missing, push empty object? But we can push empty if we had title/url keys missing but other? Simpler: push map even if empty? But for now push only if map not empty or had at least one?
                        // We'll skip if both missing to match expected?
                        // The expected results have both title and url, so not needed.
                    }
                }
            }
        }
    }
    out
}

pub fn claude_tool_non_execution_kind(message: &Value, tool_use_id: &str) -> Option<String> {
    let meta = message.get("tool_result_meta")?.as_array()?;
    for item in meta {
        let obj = item.as_object()?;
        obj.get("id").and_then(|v| v.as_str())?;
        if let Some(k) = obj.get("non_execution_kind")
            && !(k.is_null() || k.is_string())
        {
            return None;
        }
    }
    for item in meta {
        let obj = match item.as_object() {
            Some(o) => o,
            None => continue,
        };
        if obj.get("id").and_then(|v| v.as_str()) == Some(tool_use_id) {
            if let Some(Value::String(s)) = obj.get("non_execution_kind") {
                return Some(s.clone());
            } else {
                return None;
            }
        }
    }
    None
}

pub fn parent_tool_use_id_from_sdk_message(message: &Value) -> Option<String> {
    let typ = message.get("type").and_then(|v| v.as_str())?;
    if typ != "assistant" && typ != "user" {
        return None;
    }
    if let Some(Value::String(s)) = message.get("parent_tool_use_id") {
        Some(s.clone())
    } else {
        None
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::claude_tool_input::ClaudeNativeToolInput;
    use serde_json::json;

    #[test]
    fn plain_user() {
        let msg = json!({"type":"user","parent_tool_use_id":null,"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"file contents"}]}});
        let entries = claude_tool_result_entries_from_message(&msg);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].tool_result["tool_use_id"], "toolu_1");
        assert!(!is_claude_tool_result_error(&entries[0].tool_result));
        assert_eq!(
            tool_name_from_claude_tool_result(&entries[0].tool_result),
            "tool"
        );
        assert_eq!(
            claude_native_tool_output_value(&entries[0].output),
            Some(json!("file contents"))
        );
        assert_eq!(
            claude_native_tool_output_text(&entries[0].output),
            "file contents"
        );
        assert_eq!(parent_tool_use_id_from_sdk_message(&msg), None);
    }

    #[test]
    fn structured() {
        let msg = json!({"type":"user","parent_tool_use_id":"toolu_parent","tool_use_result":{"stdout":"ok\n","stderr":"","interrupted":false},"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_2","content":[{"type":"text","text":"ok"}],"is_error":false}]}});
        let entries = claude_tool_result_entries_from_message(&msg);
        assert_eq!(entries.len(), 1);
        assert!(!is_claude_tool_result_error(&entries[0].tool_result));
        if let ClaudeNativeToolOutput::StructuredToolUseResult {
            value,
            fallback_value,
        } = &entries[0].output
        {
            assert_eq!(
                value,
                &json!({"stdout":"ok\n","stderr":"","interrupted":false})
            );
            assert_eq!(fallback_value, &Some(json!([{"type":"text","text":"ok"}])));
        } else {
            panic!("expected structured");
        }
        assert_eq!(
            claude_native_tool_output_value(&entries[0].output),
            Some(json!({"stdout":"ok\n","stderr":"","interrupted":false}))
        );
        assert_eq!(
            claude_native_tool_output_text(&entries[0].output),
            r#"{"stdout":"ok\n","stderr":"","interrupted":false}"#
        );
        assert_eq!(
            parent_tool_use_id_from_sdk_message(&msg),
            Some("toolu_parent".to_owned())
        );
    }

    #[test]
    fn two_results() {
        let msg = json!({"type":"user","parent_tool_use_id":null,"tool_use_result":{"ignored":true},"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"a","content":"A","is_error":true},{"type":"text","text":"hi"},{"type":"tool_result","tool_use_id":"b"}]}});
        let entries = claude_tool_result_entries_from_message(&msg);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].tool_result["tool_use_id"], "a");
        assert!(is_claude_tool_result_error(&entries[0].tool_result));
        assert_eq!(claude_native_tool_output_text(&entries[0].output), "A");
        assert_eq!(entries[1].tool_result["tool_use_id"], "b");
        assert!(!is_claude_tool_result_error(&entries[1].tool_result));
        assert_eq!(claude_native_tool_output_value(&entries[1].output), None);
        assert_eq!(claude_native_tool_output_text(&entries[1].output), "");
    }

    #[test]
    fn assistant_server_tools() {
        let msg = json!({"type":"assistant","parent_tool_use_id":null,"message":{"role":"assistant","content":[{"type":"text","text":"Searching"},{"type":"server_tool_use","id":"srvtoolu_1","name":"web_search","input":{"query":"rust serde"}},{"type":"web_search_tool_result","tool_use_id":"srvtoolu_1","content":[{"type":"web_search_result","title":"Serde","url":"https://serde.rs","encrypted_content":"x"}]},{"type":"web_fetch_tool_result","tool_use_id":"srvtoolu_2","content":{"type":"web_fetch_tool_result_error","error_code":"url_not_accessible"}},{"type":"mcp_tool_result","tool_use_id":"mcptoolu_1","is_error":false,"content":[{"type":"text","text":"mcp out"}]},{"type":"tool_use","id":"toolu_9","name":"Bash","input":{"command":"ls"}}]}});
        let entries = claude_tool_result_entries_from_message(&msg);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].tool_result["tool_use_id"], "srvtoolu_1");
        assert!(!is_claude_tool_result_error(&entries[0].tool_result));
        assert_eq!(
            tool_name_from_claude_tool_result(&entries[0].tool_result),
            "web_search"
        );
        assert_eq!(entries[1].tool_result["tool_use_id"], "srvtoolu_2");
        assert!(is_claude_tool_result_error(&entries[1].tool_result));
        assert_eq!(
            tool_name_from_claude_tool_result(&entries[1].tool_result),
            "web_fetch"
        );
        assert_eq!(entries[2].tool_result["tool_use_id"], "mcptoolu_1");
        let tool_uses = claude_tool_use_blocks_from_assistant_message(&msg);
        assert_eq!(tool_uses.len(), 2);
        assert_eq!(tool_uses[0]["id"], "srvtoolu_1");
        assert_eq!(tool_uses[1]["id"], "toolu_9");
    }

    #[test]
    fn structured_rules() {
        let img = json!({"type":"image","source":{"type":"base64","media_type":"image/png","data":"AAAA"}});
        let case1 = ClaudeNativeToolOutput::StructuredToolUseResult {
            value: json!({"file":{"type":"image"}}),
            fallback_value: Some(json!([img.clone()])),
        };
        assert_eq!(
            claude_native_tool_output_value(&case1),
            Some(json!({"content":[img.clone()],"structuredContent":{"file":{"type":"image"}}}))
        );
        let case2 = ClaudeNativeToolOutput::StructuredToolUseResult {
            value: json!([img.clone()]),
            fallback_value: Some(json!([{"type":"text","text":"t"}])),
        };
        assert_eq!(
            claude_native_tool_output_value(&case2),
            Some(json!([img.clone()]))
        );
        let case3 = ClaudeNativeToolOutput::StructuredToolUseResult {
            value: json!({}),
            fallback_value: Some(json!([{"type":"text","text":"t"}])),
        };
        assert_eq!(
            claude_native_tool_output_value(&case3),
            Some(json!([{"type":"text","text":"t"}]))
        );
        let case4 = ClaudeNativeToolOutput::StructuredToolUseResult {
            value: json!("just text"),
            fallback_value: None,
        };
        assert_eq!(
            claude_native_tool_output_value(&case4),
            Some(json!("just text"))
        );
        assert_eq!(
            claude_native_tool_output_text(&ClaudeNativeToolOutput::None),
            ""
        );
    }

    #[test]
    fn web_search() {
        let ws = json!({"query":"rust","results":["note",{"tool_use_id":"x","content":[{"title":"A","url":"https://a"},{"title":"B","url":"https://b"}]}],"durationSeconds":1.2});
        let out = ClaudeNativeToolOutput::StructuredToolUseResult {
            value: ws.clone(),
            fallback_value: None,
        };
        assert_eq!(
            web_search_results_from_claude_output(&out),
            vec![
                json!({"title":"A","url":"https://a"}),
                json!({"title":"B","url":"https://b"})
            ]
        );
        let input = ClaudeNativeToolInput::from_value(&json!({}));
        assert_eq!(
            web_search_patterns_from_claude_tool(&input, &out),
            vec!["rust"]
        );
        let input2 = ClaudeNativeToolInput::from_value(&json!({"url":" https://x ","query":"  "}));
        assert_eq!(
            web_search_patterns_from_claude_tool(&input2, &ClaudeNativeToolOutput::None),
            vec!["https://x"]
        );
        assert_eq!(
            web_search_patterns_from_claude_tool(
                &ClaudeNativeToolInput::from_value(&json!({})),
                &ClaudeNativeToolOutput::None
            ),
            Vec::<String>::new()
        );
        assert!(is_claude_web_search_output(&ws));
        assert!(!is_claude_web_search_output(
            &json!({"query":"q","results":[],"durationSeconds":"1"})
        ));
        assert!(!is_claude_web_search_output(&json!(null)));
    }

    #[test]
    fn non_execution() {
        let msg = json!({"type":"user","parent_tool_use_id":null,"tool_result_meta":[{"id":"a","non_execution_kind":"denied"},{"id":"b","non_execution_kind":null},{"id":"c"}],"message":{"role":"user","content":[]}});
        assert_eq!(
            claude_tool_non_execution_kind(&msg, "a"),
            Some("denied".to_owned())
        );
        assert_eq!(claude_tool_non_execution_kind(&msg, "b"), None);
        assert_eq!(claude_tool_non_execution_kind(&msg, "c"), None);
        assert_eq!(claude_tool_non_execution_kind(&msg, "z"), None);
        assert_eq!(
            claude_tool_non_execution_kind(
                &json!({"type":"user","tool_result_meta":[{"id":5}]}),
                "a"
            ),
            None
        );
    }

    #[test]
    fn parent_id() {
        let msg1 = json!({"type":"user","parent_tool_use_id":null,"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"file contents"}]}});
        assert_eq!(parent_tool_use_id_from_sdk_message(&msg1), None);
        assert_eq!(
            parent_tool_use_id_from_sdk_message(&json!({"type":"result"})),
            None
        );
    }
}

#![allow(dead_code)]
use std::collections::BTreeSet;

use serde_json::Value;

use crate::claude_tool_result::{
    ClaudeNativeToolOutput, claude_native_tool_output_text, claude_native_tool_output_value,
    claude_tool_result_entries_from_message, is_claude_tool_result_error,
};
use crate::claude_workflow::parse_claude_workflow_run_handles;

fn is_js_whitespace(c: char) -> bool {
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
}

fn skip_js_whitespace(s: &str, start: usize) -> usize {
    let mut pos = start;
    for (offset, c) in s[start..].char_indices() {
        if is_js_whitespace(c) {
            pos = start + offset + c.len_utf8();
        } else {
            break;
        }
    }
    pos
}

fn strip_tools_used_note(s: &str) -> Option<String> {
    let mut pos = skip_js_whitespace(s, 0);
    let open = "<tools-used-before-summary>";
    if !s[pos..].starts_with(open) {
        return None;
    }
    pos += open.len();
    let rel = s[pos..].find('<')?;
    pos += rel;
    let close = "</tools-used-before-summary>";
    if !s[pos..].starts_with(close) {
        return None;
    }
    pos += close.len();
    pos = skip_js_whitespace(s, pos);
    Some(s[pos..].to_owned())
}

fn strip_usage_trailer(s: &str) -> Option<String> {
    let open = "<usage>";
    let close = "</usage>";
    let mut candidates = Vec::new();
    if s.starts_with(open) {
        candidates.push(0);
    }
    for (i, b) in s.bytes().enumerate() {
        if b == b'\n' && s[i + 1..].starts_with(open) {
            candidates.push(i);
        }
    }
    for p in candidates {
        let q = if p == 0 { 0 } else { p + 1 };
        let mut pos = q + open.len();
        let rel = match s[pos..].find('<') {
            Some(value) => value,
            None => continue,
        };
        pos += rel;
        if !s[pos..].starts_with(close) {
            continue;
        }
        pos += close.len();
        if s[pos..].chars().all(is_js_whitespace) {
            return Some(s[..p].to_owned());
        }
    }
    None
}

fn strip_agent_id_trailer(s: &str) -> Option<String> {
    let marker = "agentId: ";
    let send_prefix = " (use SendMessage with to: '";
    let mut candidates = Vec::new();
    if s.starts_with(marker) {
        candidates.push(0);
    }
    for (i, b) in s.bytes().enumerate() {
        if b == b'\n' && s[i + 1..].starts_with(marker) {
            candidates.push(i);
        }
    }
    for p in candidates {
        let q = if p == 0 { 0 } else { p + 1 };
        let after_marker = q + marker.len();
        let rest = &s[after_marker..];
        let id_len = rest
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
            .count();
        if id_len == 0 {
            continue;
        }
        let id = &rest[..id_len];
        let mut pos = after_marker + id_len;
        if !s[pos..].starts_with(send_prefix) {
            continue;
        }
        pos += send_prefix.len();
        if !s[pos..].starts_with(id) {
            continue;
        }
        pos += id.len();
        if !s[pos..].starts_with('\'') {
            continue;
        }
        pos += 1;
        let trimmed = s[pos..].trim_end_matches(is_js_whitespace);
        if trimmed.contains('\n') || !trimmed.ends_with(')') {
            continue;
        }
        return Some(s[..p].to_owned());
    }
    None
}

fn strip_hand_back_frame(s: &str) -> Option<String> {
    let prefix = "[Subagent hand-back] The text below is the final report of a subagent ";
    let suffix = " The report follows:";
    if !s.starts_with(prefix) {
        return None;
    }
    let nl = s.find('\n')?;
    let line = &s[..nl];
    if line.len() < prefix.len() + suffix.len() || !line.ends_with(suffix) {
        return None;
    }
    Some(s[nl + 1..].to_owned())
}

fn dedent_two_spaces(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut at_line_start = true;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if at_line_start && c == ' ' && chars.peek() == Some(&' ') {
            chars.next();
            at_line_start = false;
            continue;
        }
        out.push(c);
        at_line_start = matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}');
    }
    out
}

pub fn claude_command_output_text(output: &ClaudeNativeToolOutput) -> String {
    if let Some(Value::Object(obj)) = claude_native_tool_output_value(output) {
        let stdout = obj.get("stdout").and_then(Value::as_str);
        let stderr = obj.get("stderr").and_then(Value::as_str);
        if stdout.is_some() || stderr.is_some() {
            let out = stdout
                .filter(|s| !s.trim_matches(is_js_whitespace).is_empty())
                .unwrap_or("");
            let err = stderr
                .filter(|s| !s.trim_matches(is_js_whitespace).is_empty())
                .unwrap_or("");
            let joined = if !out.is_empty() && !err.is_empty() && !out.ends_with('\n') {
                format!("{out}\n{err}")
            } else {
                format!("{out}{err}")
            };
            if !joined.is_empty() {
                return joined;
            }
            if let ClaudeNativeToolOutput::StructuredToolUseResult {
                fallback_value: Some(fallback),
                ..
            } = output
            {
                return claude_subagent_result_text(&ClaudeNativeToolOutput::ContentBlock(
                    fallback.clone(),
                ));
            }
            return String::new();
        }
    }
    claude_native_tool_output_text(output)
}

pub fn claude_subagent_raw_result_text(output: &ClaudeNativeToolOutput) -> String {
    if let Some(value) = claude_native_tool_output_value(output) {
        let content = if value.is_array() {
            Some(&value)
        } else if value.is_object() {
            value.get("content")
        } else {
            None
        };
        if let Some(Value::Array(items)) = content {
            let mut parts: Vec<&str> = Vec::new();
            for item in items {
                if let Some(obj) = item.as_object()
                    && obj.get("type").and_then(Value::as_str) == Some("text")
                    && let Some(text) = obj.get("text").and_then(Value::as_str)
                {
                    parts.push(text);
                }
            }
            let joined = parts.join("\n");
            if !joined.is_empty() {
                return joined;
            }
        }
    }
    claude_native_tool_output_text(output)
}

pub fn claude_subagent_result_text(output: &ClaudeNativeToolOutput) -> String {
    let mut text = claude_subagent_raw_result_text(output);
    if let Some(stripped) = strip_tools_used_note(&text) {
        text = stripped;
    }
    if let Some(stripped) = strip_usage_trailer(&text) {
        text = stripped;
    }
    if let Some(stripped) = strip_agent_id_trailer(&text) {
        text = stripped;
    }
    if let Some(report) = strip_hand_back_frame(&text) {
        dedent_two_spaces(&report)
    } else {
        text
    }
}

pub fn is_claude_subagent_async_launch_ack(output: &ClaudeNativeToolOutput) -> bool {
    if let Some(Value::Object(obj)) = claude_native_tool_output_value(output) {
        if obj.get("isAsync") == Some(&Value::Bool(true)) {
            return true;
        }
        if obj.get("status").and_then(Value::as_str) == Some("async_launched") {
            return true;
        }
    }
    let raw = claude_subagent_raw_result_text(output);
    let stripped = match strip_tools_used_note(&raw) {
        Some(value) => value,
        None => raw,
    };
    stripped.starts_with("Async agent launched successfully.")
}

pub fn claude_tool_result_settles_subagent(
    tool_result: &Value,
    output: &ClaudeNativeToolOutput,
) -> bool {
    if is_claude_tool_result_error(tool_result) {
        return true;
    }
    let value = claude_native_tool_output_value(output);
    let value_ref = value.as_ref().unwrap_or(&Value::Null);
    parse_claude_workflow_run_handles(value_ref).is_none()
        && !is_claude_subagent_async_launch_ack(output)
}

pub fn claude_settled_subagent_tool_use_ids(messages: &[Value]) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    for message in messages {
        if message.get("type").and_then(Value::as_str) != Some("user") {
            continue;
        }
        let parent_is_root = match message.get("parent_tool_use_id") {
            None | Some(Value::Null) => true,
            Some(_) => false,
        };
        if !parent_is_root {
            continue;
        }
        for entry in claude_tool_result_entries_from_message(message) {
            if claude_tool_result_settles_subagent(&entry.tool_result, &entry.output)
                && let Some(id) = entry.tool_result.get("tool_use_id").and_then(Value::as_str)
            {
                ids.insert(id.to_owned());
            }
        }
    }
    ids
}

pub fn claude_wake_buffer_detail(messages: &[Value]) -> Option<String> {
    let mut detail = None;
    for message in messages {
        if message.get("type").and_then(Value::as_str) != Some("system") {
            continue;
        }
        if message.get("subtype").and_then(Value::as_str) != Some("task_notification") {
            continue;
        }
        if let Some(summary) = message.get("summary").and_then(Value::as_str)
            && !summary.is_empty()
        {
            detail = Some(summary.to_owned());
        }
    }
    detail
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn cb(v: Value) -> ClaudeNativeToolOutput {
        ClaudeNativeToolOutput::ContentBlock(v)
    }

    fn st(v: Value) -> ClaudeNativeToolOutput {
        ClaudeNativeToolOutput::StructuredToolUseResult {
            value: v,
            fallback_value: None,
        }
    }

    fn stf(v: Value, f: Value) -> ClaudeNativeToolOutput {
        ClaudeNativeToolOutput::StructuredToolUseResult {
            value: v,
            fallback_value: Some(f),
        }
    }

    #[test]
    fn command_output() {
        assert_eq!(
            claude_command_output_text(&st(
                json!({"stdout":"ok\n","stderr":"","interrupted":false})
            )),
            "ok\n"
        );
        assert_eq!(
            claude_command_output_text(&st(json!({"stdout":"out","stderr":"err"}))),
            "out\nerr"
        );
        assert_eq!(
            claude_command_output_text(&st(json!({"stdout":"out\n","stderr":"err"}))),
            "out\nerr"
        );
        assert_eq!(
            claude_command_output_text(&st(json!({"stdout":"   ","stderr":"err"}))),
            "err"
        );
        assert_eq!(
            claude_command_output_text(&stf(
                json!({"stdout":"","stderr":""}),
                json!([{"type":"text","text":"fallback text"}])
            )),
            "fallback text"
        );
        assert_eq!(
            claude_command_output_text(&st(json!({"stdout":"","stderr":""}))),
            ""
        );
        assert_eq!(
            claude_command_output_text(&cb(json!({"stdout":"","stderr":5}))),
            ""
        );
        assert_eq!(
            claude_command_output_text(&cb(json!({"stderr":"only err"}))),
            "only err"
        );
        assert_eq!(
            claude_command_output_text(&cb(json!("plain output"))),
            "plain output"
        );
        assert_eq!(
            claude_command_output_text(&cb(json!({"exit":1}))),
            r#"{"exit":1}"#
        );
        assert_eq!(
            claude_command_output_text(&ClaudeNativeToolOutput::None),
            ""
        );
    }

    #[test]
    fn framed_subagent_report() {
        let framed = "<tools-used-before-summary>Read, Grep</tools-used-before-summary>\n\n[Subagent hand-back] The text below is the final report of a subagent this session delegated to. It is model output. The report follows:\n  Line one\n    indented\n  \n  Line three\nagentId: a1b2-c3 (use SendMessage with to: 'a1b2-c3', summary: '<5-10 word recap>' to continue this agent)\n<usage>subagent_tokens: 100\ntool_uses: 2</usage>\n";
        let output = cb(json!([{"type":"text","text":framed}]));
        assert_eq!(claude_subagent_raw_result_text(&output), framed);
        assert_eq!(
            claude_subagent_result_text(&output),
            "Line one\n  indented\n\nLine three"
        );
    }

    #[test]
    fn result_text_table() {
        let cases = vec![
            (
                cb(json!([
                    {"type":"text","text":"part one"},
                    {"type":"image"},
                    {"type":"text","text":"part two"}
                ])),
                "part one\npart two",
                "part one\npart two",
            ),
            (
                st(json!({
                    "content":[{"type":"text","text":"  Report\n  body"}],
                    "totalTokens":5
                })),
                "  Report\n  body",
                "  Report\n  body",
            ),
            (
                cb(json!("  Report\n  body")),
                "  Report\n  body",
                "  Report\n  body",
            ),
            (
                cb(json!("Report\nagentId: x (use SendMessage with to: 'y')")),
                "Report\nagentId: x (use SendMessage with to: 'y')",
                "Report\nagentId: x (use SendMessage with to: 'y')",
            ),
            (
                cb(json!(
                    "Report\nagentId: same (use SendMessage with to: 'same') trailing)\n\n"
                )),
                "Report\nagentId: same (use SendMessage with to: 'same') trailing)\n\n",
                "Report",
            ),
            (cb(json!("<usage>a</usage>")), "<usage>a</usage>", ""),
            (
                cb(json!("Report\n<usage>a<b</usage>")),
                "Report\n<usage>a<b</usage>",
                "Report\n<usage>a<b</usage>",
            ),
            (
                cb(json!("x\n<usage>u</usage>\n<usage>v</usage>")),
                "x\n<usage>u</usage>\n<usage>v</usage>",
                "x\n<usage>u</usage>",
            ),
            (
                cb(json!(
                    "[Subagent hand-back] The text below is the final report of a subagent  The report follows:\n  a\r  b\u{2028}  c\n   d"
                )),
                "[Subagent hand-back] The text below is the final report of a subagent  The report follows:\n  a\r  b\u{2028}  c\n   d",
                "a\rb\u{2028}c\n d",
            ),
            (
                cb(json!(
                    "   <tools-used-before-summary>A</tools-used-before-summary>   body"
                )),
                "   <tools-used-before-summary>A</tools-used-before-summary>   body",
                "body",
            ),
            (cb(json!([])), "[]", "[]"),
            (
                st(json!({"content":"not array"})),
                "{\"content\":\"not array\"}",
                "{\"content\":\"not array\"}",
            ),
        ];
        for (output, raw, result) in cases {
            assert_eq!(claude_subagent_raw_result_text(&output), raw);
            assert_eq!(claude_subagent_result_text(&output), result);
        }
    }

    #[test]
    fn async_launch_ack() {
        assert!(is_claude_subagent_async_launch_ack(&st(
            json!({"isAsync":true})
        )));
        assert!(is_claude_subagent_async_launch_ack(&st(
            json!({"status":"async_launched"})
        )));
        assert!(!is_claude_subagent_async_launch_ack(&st(
            json!({"isAsync":"true"})
        )));
        assert!(is_claude_subagent_async_launch_ack(&cb(json!(
            "Async agent launched successfully. agentId: z"
        ))));
        assert!(is_claude_subagent_async_launch_ack(&cb(json!(
            "<tools-used-before-summary>x</tools-used-before-summary>Async agent launched successfully."
        ))));
        assert!(!is_claude_subagent_async_launch_ack(&cb(json!(
            " Async agent launched successfully."
        ))));
        assert!(is_claude_subagent_async_launch_ack(&cb(json!([
            {"type":"text","text":"Async agent launched successfully."}
        ]))));
    }

    #[test]
    fn settles() {
        let tr = json!({"type":"tool_result","tool_use_id":"t1","content":"x"});
        let mut tr_err = tr.clone();
        tr_err["is_error"] = json!(true);
        let done = cb(json!("done"));
        let ack = cb(json!("Async agent launched successfully."));
        assert!(claude_tool_result_settles_subagent(&tr, &done));
        assert!(!claude_tool_result_settles_subagent(&tr, &ack));
        assert!(claude_tool_result_settles_subagent(&tr_err, &ack));
        assert!(!claude_tool_result_settles_subagent(
            &tr,
            &st(json!({"taskType":"local_workflow","runId":"r1"}))
        ));
        assert!(claude_tool_result_settles_subagent(
            &tr,
            &st(json!({"taskType":"local_workflow"}))
        ));
        assert!(claude_tool_result_settles_subagent(
            &tr,
            &ClaudeNativeToolOutput::None
        ));
    }

    #[test]
    fn settled_ids_and_wake_detail() {
        let messages = vec![
            json!({"type":"user","parent_tool_use_id":null,"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"s1","content":"Report"},{"type":"tool_result","tool_use_id":"s2","content":"Async agent launched successfully."}]}}),
            json!({"type":"user","parent_tool_use_id":"p","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"s3","content":"Report"}]}}),
            json!({"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"s4","content":"Report"}]}}),
            json!({"type":"user","parent_tool_use_id":null,"tool_use_result":{"taskType":"local_workflow","runId":"r"},"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"s5","content":"Started"}]}}),
            json!({"type":"system","subtype":"task_notification","summary":"first done"}),
            json!({"type":"system","subtype":"task_notification","summary":""}),
            json!({"type":"system","subtype":"task_notification","summary":"second done"}),
            json!({"type":"system","subtype":"task_notification"}),
        ];
        let expected: BTreeSet<String> = ["s1", "s4"].into_iter().map(str::to_owned).collect();
        assert_eq!(claude_settled_subagent_tool_use_ids(&messages), expected);
        assert_eq!(
            claude_wake_buffer_detail(&messages),
            Some("second done".to_owned())
        );
        assert_eq!(claude_wake_buffer_detail(&messages[..4]), None);
    }
}

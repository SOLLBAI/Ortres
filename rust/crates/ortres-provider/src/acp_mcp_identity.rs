use serde_json::{Map, Value};

use crate::acp_tool_call::AcpToolCallState;
use crate::t3_mcp_tools::{T3_MCP_TOOL_NAMES, is_t3_mcp_tool_name};

/// `AcpMcpToolCallIdentity`.
#[derive(Debug, Clone, PartialEq)]
pub struct AcpMcpToolCallIdentity {
    pub server: String,
    pub tool: String,
    pub input: Option<Map<String, Value>>,
}

fn js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{000B}' | '\u{000C}' | '\r' | ' ' | '\u{00A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

fn js_trim(s: &str) -> &str {
    s.trim_matches(js_space)
}

fn has_line_terminator(s: &str) -> bool {
    s.chars()
        .any(|c| matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}'))
}

fn starts_ci_at(s: &str, pos: usize, literal: &str) -> bool {
    let Some(end) = pos.checked_add(literal.len()) else {
        return false;
    };
    s.as_bytes()
        .get(pos..end)
        .is_some_and(|slice| slice.eq_ignore_ascii_case(literal.as_bytes()))
}

fn strip_ci_prefix<'a>(s: &'a str, literal: &str) -> Option<&'a str> {
    if starts_ci_at(s, 0, literal) {
        s.get(literal.len()..)
    } else {
        None
    }
}

fn trimmed_string_field(map: Option<&Map<String, Value>>, key: &str) -> String {
    map.and_then(|map| map.get(key))
        .and_then(Value::as_str)
        .map(|value| js_trim(value).to_string())
        .unwrap_or_default()
}

fn is_t3_server(value: &str) -> bool {
    ["t3code", "t3-code", "t3_code", "t3 code"]
        .iter()
        .any(|candidate| value.eq_ignore_ascii_case(candidate))
}

fn qualified(s: &str) -> Option<(&str, &str)> {
    if !starts_ci_at(s, 0, "mcp__") {
        return None;
    }
    let rest = s.get(5..)?;
    if has_line_terminator(rest) {
        return None;
    }
    for (index, _) in rest.char_indices() {
        if index == 0 {
            continue;
        }
        if rest.get(index..).is_some_and(|tail| tail.starts_with("__"))
            && let Some(after) = rest.get(index + 2..)
            && !after.is_empty()
        {
            return Some((rest.get(..index)?, after));
        }
    }
    None
}

fn is_editor_t3_code(value: &str) -> bool {
    let Some(rest) = value.strip_prefix("editor_t3") else {
        return false;
    };
    let rest = rest.strip_prefix('_').unwrap_or(rest);
    let Some(hex) = rest.strip_prefix("code_") else {
        return false;
    };
    hex.len() == 8
        && hex
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn title_call(s: &str) -> Option<&str> {
    let bytes = s.as_bytes();
    let mut pos = 0usize;
    if bytes.first() == Some(&b'@') {
        pos = 1;
    } else if starts_ci_at(s, 0, "mcp") {
        let mut cursor = 3usize;
        let mut separators = 0usize;
        while separators < 2
            && bytes
                .get(cursor)
                .is_some_and(|byte| matches!(*byte, b'-' | b'_'))
        {
            cursor += 1;
            separators += 1;
        }
        if separators > 0 {
            pos = cursor;
        }
    }
    if !starts_ci_at(s, pos, "t3") {
        return None;
    }
    pos += 2;
    if bytes
        .get(pos)
        .is_some_and(|byte| matches!(*byte, b'-' | b'_' | b' '))
    {
        pos += 1;
    }
    if !starts_ci_at(s, pos, "code") {
        return None;
    }
    pos += 4;
    let separator_start = pos;
    while bytes
        .get(pos)
        .is_some_and(|byte| matches!(*byte, b'-' | b'_' | b'.' | b':' | b'/' | b' '))
    {
        pos += 1;
    }
    let separator_len = pos - separator_start;
    if !(1..=3).contains(&separator_len) {
        return None;
    }
    if !bytes
        .get(pos)
        .is_some_and(|byte| byte.is_ascii_alphanumeric())
    {
        return None;
    }
    let tool_start = pos;
    pos += 1;
    while bytes
        .get(pos)
        .is_some_and(|byte| byte.is_ascii_alphanumeric() || matches!(*byte, b'_' | b'.' | b'-'))
    {
        pos += 1;
    }
    let tool = s.get(tool_start..pos)?;
    if pos == s.len() {
        return Some(tool);
    }
    if bytes.get(pos) == Some(&b':') {
        let rest = s.get(pos + 1..)?;
        if !has_line_terminator(rest) {
            return Some(tool);
        }
    }
    None
}

fn matches_server_suffix(r: &str) -> bool {
    let Some(rest) = strip_ci_prefix(r, " (t3") else {
        return false;
    };
    let mut rest = rest;
    if rest
        .as_bytes()
        .first()
        .is_some_and(|byte| matches!(*byte, b'-' | b'_' | b' '))
    {
        rest = &rest[1..];
    }
    let Some(rest) = strip_ci_prefix(rest, "code MCP Server)") else {
        return false;
    };
    rest.is_empty() || rest.starts_with(':')
}

fn matches_bare_suffix(r: &str) -> bool {
    let Some(first) = r.as_bytes().first().copied() else {
        return false;
    };
    if !matches!(first, b'-' | b'_' | b'.') {
        return false;
    }
    let Some(rest) = r.get(1..) else {
        return false;
    };
    let Some(rest) = strip_ci_prefix(rest, "t3") else {
        return false;
    };
    let mut rest = rest;
    if rest
        .as_bytes()
        .first()
        .is_some_and(|byte| matches!(*byte, b'-' | b'_' | b' '))
    {
        rest = &rest[1..];
    }
    let Some(rest) = strip_ci_prefix(rest, "code") else {
        return false;
    };
    rest.is_empty()
}

fn title_suffix_call(s: &str) -> Option<&str> {
    let first = *s.as_bytes().first()?;
    if !first.is_ascii_alphanumeric() {
        return None;
    }
    let prefix_len = s
        .bytes()
        .take_while(|byte| byte.is_ascii_alphanumeric() || matches!(*byte, b'_' | b'.' | b'-'))
        .count();
    for k in 1..=prefix_len {
        let rest = s.get(k..)?;
        if matches_server_suffix(rest) || matches_bare_suffix(rest) {
            return s.get(..k);
        }
    }
    None
}

fn bare_title_call(s: &str) -> Option<&str> {
    let tool_len = s
        .bytes()
        .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
        .count();
    if tool_len == 0 {
        return None;
    }
    let tool = s.get(..tool_len)?;
    let rest = s.get(tool_len..)?;
    if rest.is_empty() {
        return Some(tool);
    }
    let after_colon = rest.strip_prefix(':')?;
    let after_spaces = after_colon.trim_start_matches(js_space);
    after_spaces.starts_with('{').then_some(tool)
}

fn antigravity_name(s: &str) -> Option<&str> {
    let rest = if let Some(rest) = s.strip_prefix("Running ") {
        rest
    } else {
        s.strip_prefix("Run ")?
    };
    let name_end = rest
        .char_indices()
        .find(|(_, c)| js_space(*c) || *c == '?')
        .map(|(index, _)| index)
        .unwrap_or(rest.len());
    if name_end == 0 {
        return None;
    }
    let name = rest.get(..name_end)?;
    let after = rest.get(name_end..)?;
    (after.is_empty() || after == "?").then_some(name)
}

fn fallback_call(s: &str) -> Option<(String, Option<String>)> {
    for (p, _) in s.match_indices("acp-mcp-call") {
        let allowed_before = if p == 0 {
            true
        } else {
            s.get(..p)
                .and_then(|before| before.chars().next_back())
                .is_some_and(|c| js_space(c) || matches!(c, '"' | '\'' | '='))
        };
        if !allowed_before {
            continue;
        }
        let Some(rest) = s.get(p + "acp-mcp-call".len()..) else {
            continue;
        };
        let mut offset = 0usize;
        let mut count = 0usize;
        for (index, c) in rest.char_indices() {
            if js_space(c) || matches!(c, '"' | '\'') {
                offset = index + c.len_utf8();
                count += 1;
            } else {
                break;
            }
        }
        if count == 0 {
            continue;
        }
        let Some(rest) = rest.get(offset..) else {
            continue;
        };
        let tool_len = rest
            .bytes()
            .take_while(|byte| byte.is_ascii_alphanumeric() || matches!(*byte, b'_' | b'.' | b'-'))
            .count();
        if tool_len == 0 {
            continue;
        }
        let Some(tool) = rest.get(..tool_len) else {
            continue;
        };
        let Some(after) = rest.get(tool_len..) else {
            continue;
        };
        if after.chars().all(js_space) {
            return Some((tool.to_string(), None));
        }
        let Some(first) = after.chars().next() else {
            continue;
        };
        if !js_space(first) {
            continue;
        }
        let args = after
            .trim_start_matches(js_space)
            .trim_end_matches(js_space);
        if has_line_terminator(args) {
            continue;
        }
        return Some((tool.to_string(), Some(args.to_string())));
    }
    None
}

/// `acpMcpFallbackInput`.
pub fn acp_mcp_fallback_input(value: Option<&str>) -> Option<Map<String, Value>> {
    let value = value?;
    let trimmed = js_trim(value);
    let second = if trimmed.starts_with('\'') && trimmed.ends_with('\'') {
        Some(if trimmed.len() == 1 {
            ""
        } else {
            trimmed.get(1..trimmed.len() - 1).unwrap_or("")
        })
    } else {
        None
    };
    for candidate in std::iter::once(trimmed).chain(second) {
        let Ok(parsed) = serde_json::from_str::<Value>(candidate) else {
            continue;
        };
        let unwrapped = match parsed {
            Value::String(inner) => match serde_json::from_str::<Value>(&inner) {
                Ok(value) => value,
                Err(_) => continue,
            },
            other => other,
        };
        if let Value::Object(map) = unwrapped {
            return Some(map);
        }
    }
    None
}

fn identity_from_fallback_command(command: &str) -> Option<AcpMcpToolCallIdentity> {
    let (tool, args) = fallback_call(command)?;
    Some(AcpMcpToolCallIdentity {
        server: "t3-code".to_string(),
        tool,
        input: acp_mcp_fallback_input(args.as_deref()),
    })
}

/// `extractMcpToolCallIdentity(toolCall, { embeddedTerminalCommands })`.
pub fn extract_mcp_tool_call_identity(
    tool_call: &AcpToolCallState,
    embedded_terminal_commands: &[String],
) -> Option<AcpMcpToolCallIdentity> {
    let data = &tool_call.data;
    let raw_input = data.get("rawInput").and_then(Value::as_object);
    let meta = data.get("meta").and_then(Value::as_object);
    let server = trimmed_string_field(raw_input, "server");
    let tool = trimmed_string_field(raw_input, "tool");
    if meta
        .and_then(|map| map.get("is_mcp_tool_call"))
        .and_then(Value::as_bool)
        == Some(true)
        && !server.is_empty()
        && !tool.is_empty()
    {
        return Some(AcpMcpToolCallIdentity {
            server,
            tool,
            input: None,
        });
    }

    let proxied_server = trimmed_string_field(raw_input, "ServerName");
    let proxied_tool = trimmed_string_field(raw_input, "ToolName");
    if !proxied_server.is_empty() && !proxied_tool.is_empty() {
        let input = raw_input
            .and_then(|map| map.get("Arguments"))
            .and_then(Value::as_object)
            .cloned();
        return Some(AcpMcpToolCallIdentity {
            server: proxied_server,
            tool: proxied_tool,
            input,
        });
    }

    let kiro_server = meta
        .and_then(|map| map.get("kiro"))
        .and_then(Value::as_object)
        .and_then(|kiro| kiro.get("serverName"))
        .and_then(Value::as_str);
    let kiro_tool_id = trimmed_string_field(raw_input, "tool_id");
    if let Some(kiro_server) = kiro_server
        && !kiro_server.is_empty()
    {
        let prefix = format!("{kiro_server}::");
        if let Some(rest) = kiro_tool_id.strip_prefix(&prefix)
            && !rest.is_empty()
        {
            return Some(AcpMcpToolCallIdentity {
                server: kiro_server.to_string(),
                tool: rest.to_string(),
                input: None,
            });
        }
    }

    let claude_code = meta
        .and_then(|map| map.get("claudeCode"))
        .and_then(Value::as_object);
    let goose_tool_call = meta
        .and_then(|map| map.get("goose"))
        .and_then(Value::as_object)
        .and_then(|goose| goose.get("toolCall"))
        .and_then(Value::as_object);
    let meta_server_id = trimmed_string_field(meta, "serverId");
    let meta_tool_name = trimmed_string_field(meta, "toolName");

    if is_t3_server(&meta_server_id) && !meta_tool_name.is_empty() {
        for known in T3_MCP_TOOL_NAMES {
            if meta_tool_name == *known
                || meta_tool_name.strip_suffix(known).is_some_and(|prefix| {
                    prefix
                        .chars()
                        .next_back()
                        .is_some_and(|c| !c.is_ascii_alphanumeric())
                })
            {
                return Some(AcpMcpToolCallIdentity {
                    server: "t3-code".to_string(),
                    tool: (*known).to_string(),
                    input: None,
                });
            }
        }
    }

    let goose_extension = trimmed_string_field(goose_tool_call, "extensionName");
    let asserts_foreign_origin = (!meta_server_id.is_empty() && !is_t3_server(&meta_server_id))
        || (!goose_extension.is_empty() && !is_t3_server(&goose_extension));
    if asserts_foreign_origin {
        if meta_server_id.is_empty() || meta_tool_name.is_empty() {
            return None;
        }
        let first_prefix = format!("mcp__{meta_server_id}__");
        let second_prefix = format!("mcp::{meta_server_id}::");
        let stripped = meta_tool_name
            .strip_prefix(&first_prefix)
            .or_else(|| meta_tool_name.strip_prefix(&second_prefix));
        let tool = stripped.unwrap_or(meta_tool_name.as_str());
        if tool.is_empty() {
            return None;
        }
        return Some(AcpMcpToolCallIdentity {
            server: meta_server_id,
            tool: tool.to_string(),
            input: None,
        });
    }

    let device_path = raw_input
        .and_then(|map| map.get("path"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if let Some(rest) = device_path.strip_prefix("xd://")
        && let Some(content) = raw_input
            .and_then(|map| map.get("content"))
            .and_then(Value::as_str)
        && let Some(tool) = title_call(rest)
        && is_t3_mcp_tool_name(tool)
    {
        return Some(AcpMcpToolCallIdentity {
            server: "t3-code".to_string(),
            tool: tool.to_string(),
            input: acp_mcp_fallback_input(Some(content)),
        });
    }

    let candidates = [
        meta.and_then(|map| map.get("toolName"))
            .and_then(Value::as_str),
        claude_code
            .and_then(|map| map.get("toolName"))
            .and_then(Value::as_str),
        goose_tool_call
            .and_then(|map| map.get("toolName"))
            .and_then(Value::as_str),
        data.get("title").and_then(Value::as_str),
    ];
    for candidate in candidates.into_iter().flatten() {
        let trimmed = js_trim(candidate);
        if let Some((server_part, tool_part)) = qualified(trimmed) {
            if is_editor_t3_code(server_part) && is_t3_mcp_tool_name(tool_part) {
                return Some(AcpMcpToolCallIdentity {
                    server: "t3-code".to_string(),
                    tool: tool_part.to_string(),
                    input: None,
                });
            }
            if !is_t3_server(server_part) {
                return Some(AcpMcpToolCallIdentity {
                    server: server_part.to_string(),
                    tool: tool_part.to_string(),
                    input: None,
                });
            }
        }
        let name = antigravity_name(trimmed).unwrap_or(trimmed);
        let matched = title_call(name)
            .or_else(|| title_suffix_call(name))
            .or_else(|| bare_title_call(name));
        if let Some(tool) = matched
            && is_t3_mcp_tool_name(tool)
        {
            return Some(AcpMcpToolCallIdentity {
                server: "t3-code".to_string(),
                tool: tool.to_string(),
                input: None,
            });
        }
    }

    if let Some(command) = tool_call.command.as_deref()
        && let Some(identity) = identity_from_fallback_command(command)
    {
        return Some(identity);
    }
    if let Some(title) = data.get("title").and_then(Value::as_str)
        && let Some(identity) = identity_from_fallback_command(title)
    {
        return Some(identity);
    }
    for command in embedded_terminal_commands {
        if let Some(identity) = identity_from_fallback_command(command) {
            return Some(identity);
        }
    }
    None
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    fn state(command: Option<&str>, data: Value) -> AcpToolCallState {
        AcpToolCallState {
            tool_call_id: "t".to_string(),
            kind: None,
            title: None,
            status: None,
            command: command.map(str::to_string),
            detail: None,
            data: data.as_object().expect("data object").clone(),
        }
    }

    fn id(server: &str, tool: &str, input: Option<Value>) -> AcpMcpToolCallIdentity {
        AcpMcpToolCallIdentity {
            server: server.to_string(),
            tool: tool.to_string(),
            input: input.map(|value| value.as_object().expect("input object").clone()),
        }
    }

    fn extract(data: Value) -> Option<AcpMcpToolCallIdentity> {
        extract_mcp_tool_call_identity(&state(None, data), &[])
    }

    #[test]
    fn codex_tagged_execute_and_antigravity_calls() {
        assert_eq!(
            extract(json!({
                "title": "mcp.t3-code.orchestrator_capabilities",
                "rawInput": {
                    "server": "t3-code",
                    "tool": "orchestrator_capabilities",
                    "arguments": {}
                },
                "meta": {"is_mcp_tool_call": true}
            })),
            Some(id("t3-code", "orchestrator_capabilities", None))
        );
        assert_eq!(
            extract(json!({
                "title": "MCP Tool navigate_page",
                "rawInput": {
                    "ServerName": "chrome-devtools",
                    "ToolName": "navigate_page",
                    "Arguments": {"url": "https://example.com"}
                }
            })),
            Some(id(
                "chrome-devtools",
                "navigate_page",
                Some(json!({"url": "https://example.com"}))
            ))
        );
        assert_eq!(
            extract(json!({
                "rawInput": {
                    "ServerName": " s ",
                    "ToolName": " t ",
                    "Arguments": [1]
                }
            })),
            Some(id("s", "t", None))
        );
    }

    #[test]
    fn embedded_commands_and_title_conventions() {
        assert_eq!(
            extract_mcp_tool_call_identity(
                &state(None, json!({"title": "Ran command"})),
                &[
                    "/usr/bin/node /srv/t3/bin.ts acp-mcp-call delegate_task {\"task\":\"x\"}"
                        .to_string()
                ]
            ),
            Some(id("t3-code", "delegate_task", Some(json!({"task": "x"}))))
        );
        assert_eq!(
            extract(json!({
                "title": "\"$T3_ACP_MCP_NODE\" \"$T3_ACP_MCP_ENTRYPOINT\" acp-mcp-call orchestrator_capabilities '{}'",
                "rawInput": null
            })),
            Some(id("t3-code", "orchestrator_capabilities", Some(json!({}))))
        );
        for title in [
            "t3-code___delegate_task",
            "t3-code-delegate_task",
            "mcp__t3_code__delegate_task: {\"mode\":\"async\"}",
            "t3-code__delegate_task: {\"mode\":\"async\"}",
            "delegate_task_t3-code",
            "t3-code/delegate_task",
            "delegate_task",
            "delegate_task: {\"mode\":\"async\"}",
            "delegate_task: {\"mode\":\"async\",\"task\":\"Ru",
            "Running delegate_task",
            "Run mcp_t3-code_delegate_task",
            "Run mcp_t3-code_delegate_task?",
            "delegate_task (t3-code MCP Server): x",
            "mcp__t3-code__delegate_task",
        ] {
            assert_eq!(
                extract(json!({"title": title})),
                Some(id("t3-code", "delegate_task", None)),
                "{title}"
            );
        }
        assert_eq!(
            extract(json!({"title": "t3-code_orchestrator_capabilities"})),
            Some(id("t3-code", "orchestrator_capabilities", None))
        );
        assert_eq!(
            extract(json!({"title": "@t3-code/html_render"})),
            Some(id("t3-code", "html_render", None))
        );
        assert_eq!(
            extract(json!({"title": "html_render (T3 Code mcp server)"})),
            Some(id("t3-code", "html_render", None))
        );
    }

    #[test]
    fn titles_that_must_not_match() {
        for title in [
            "t3-code/README.md",
            "t3-code_not_a_real_tool",
            "Run mcp_t3-code_not_a_real_tool",
            "Run manage_task",
            "delegate_task: 1 tasks: Run the terminal command 'echo child-result-42'",
            "t3-code____delegate_task",
            "t3-code-._/html_render",
            "html_render: hello",
        ] {
            assert_eq!(extract(json!({"title": title})), None, "{title}");
        }
    }

    #[test]
    fn hermes_kiro_and_omp_metadata() {
        assert_eq!(
            extract(json!({"title": "mcp__editor_t3_code_f6129534__html_render"})),
            Some(id("t3-code", "html_render", None))
        );
        assert_eq!(
            extract(json!({"title": "mcp__editor_github_1234abcd__html_render"})),
            Some(id("editor_github_1234abcd", "html_render", None))
        );
        assert_eq!(
            extract(json!({"title": "mcp__editor_t3_code_F6129534__html_render"})),
            Some(id("editor_t3_code_F6129534", "html_render", None))
        );
        assert_eq!(
            extract(json!({
                "title": "something",
                "rawInput": {
                    "tool_id": "t3-code::t3_thread_read",
                    "arguments": {"threadId": "thread-1"}
                },
                "meta": {"kiro": {"serverName": "t3-code"}}
            })),
            Some(id("t3-code", "t3_thread_read", None))
        );
        assert_eq!(
            extract(json!({
                "rawInput": {"tool_id": "srv::"},
                "meta": {"kiro": {"serverName": "srv"}}
            })),
            None
        );
        assert_eq!(
            extract(json!({
                "title": "Rendering static SVG",
                "rawInput": {
                    "path": "xd://mcp__t3_code_html_render",
                    "content": "{\"html\":\"<p>x</p>\",\"title\":\"Static SVG\"}"
                }
            })),
            Some(id(
                "t3-code",
                "html_render",
                Some(json!({"html": "<p>x</p>", "title": "Static SVG"}))
            ))
        );
        assert_eq!(
            extract(json!({
                "title": "Reading html_render schema",
                "rawInput": {"path": "xd://mcp__t3_code_html_render"}
            })),
            None
        );
    }

    #[test]
    fn provider_metadata_matches() {
        assert_eq!(
            extract(json!({
                "title": "Checking on the delegated task",
                "meta": {"goose": {"toolCall": {
                    "toolName": "t3-code__task_status",
                    "extensionName": "t3-code"
                }, "messageId": "message-1"}}
            })),
            Some(id("t3-code", "task_status", None))
        );
        assert_eq!(
            extract(json!({
                "title": "unrelated display title",
                "meta": {
                    "toolName": "mcp::t3-code::t3_thread_send",
                    "serverId": "t3-code",
                    "provenance": "mcp"
                }
            })),
            Some(id("t3-code", "t3_thread_send", None))
        );
        assert_eq!(
            extract(json!({
                "title": "Checking the forecast",
                "meta": {"claudeCode": {"toolName": "mcp__weather__get_weather"}}
            })),
            Some(id("weather", "get_weather", None))
        );
        assert_eq!(
            extract(json!({
                "title": "Checking the forecast",
                "meta": {"toolName": "mcp::weather::get_weather", "serverId": "weather"}
            })),
            Some(id("weather", "get_weather", None))
        );
        assert_eq!(
            extract(json!({
                "title": "developer: shell",
                "meta": {"goose": {"toolCall": {
                    "toolName": "developer__shell",
                    "extensionName": "developer"
                }}}
            })),
            None
        );
        assert_eq!(
            extract(json!({
                "title": "t3-code_delegate_task",
                "meta": {"toolName": "delegate_task", "serverId": "other-orchestrator"}
            })),
            Some(id("other-orchestrator", "delegate_task", None))
        );
        assert_eq!(
            extract(json!({"meta": {"serverId": "T3_Code", "toolName": "x__send_to_user"}})),
            Some(id("t3-code", "send_to_user", None))
        );
        assert_eq!(
            extract(json!({"meta": {"serverId": "t3code", "toolName": "xsend_to_user"}})),
            None
        );
        assert_eq!(
            extract(json!({"meta": {
                "serverId": "t3-code",
                "toolName": "t3__link_pull_requests"
            }})),
            Some(id("t3-code", "link_pull_requests", None))
        );
        assert_eq!(extract(json!({"meta": {"serverId": "weather"}})), None);
        assert_eq!(
            extract(json!({"meta": {"serverId": "weather", "toolName": "mcp__weather__"}})),
            None
        );
    }

    #[test]
    fn no_provenance_and_fallback_commands() {
        assert_eq!(
            extract_mcp_tool_call_identity(
                &state(
                    Some("cat package.json"),
                    json!({
                        "title": "cat package.json",
                        "rawInput": {"command": "cat package.json"}
                    })
                ),
                &["bash -lc ls".to_string()]
            ),
            None
        );
        assert_eq!(
            extract(json!({
                "title": "Deploy",
                "rawInput": {"server": "production", "tool": "deploy"}
            })),
            None
        );
        assert_eq!(
            extract(json!({
                "rawInput": {"server": " ", "tool": "x"},
                "meta": {"is_mcp_tool_call": true}
            })),
            None
        );
        assert_eq!(
            extract_mcp_tool_call_identity(
                &state(
                    Some(r#"node e acp-mcp-call delegate_task "{\"a\":1}""#),
                    json!({})
                ),
                &[]
            ),
            Some(id("t3-code", "delegate_task", Some(json!({"a": 1}))))
        );
        assert_eq!(
            extract_mcp_tool_call_identity(
                &state(
                    Some(r#"acp-mcp-call task_status '"{\"id\":\"t\"}"'"#),
                    json!({})
                ),
                &[]
            ),
            Some(id("t3-code", "task_status", Some(json!({"id": "t"}))))
        );
        assert_eq!(
            extract_mcp_tool_call_identity(
                &state(Some(r#"acp-mcp-call delegate_task not-json  "#), json!({})),
                &[]
            ),
            Some(id("t3-code", "delegate_task", None))
        );
        assert_eq!(
            extract_mcp_tool_call_identity(
                &state(
                    Some(r#"acp-mcp-call delegate_task'x' && acp-mcp-call task_status {}"#),
                    json!({})
                ),
                &[]
            ),
            Some(id("t3-code", "task_status", Some(json!({}))))
        );
        assert_eq!(
            extract_mcp_tool_call_identity(
                &state(Some(r#"xacp-mcp-call delegate_task {}"#), json!({})),
                &[]
            ),
            None
        );
        assert_eq!(
            extract_mcp_tool_call_identity(
                &state(Some(r#"acp-mcp-call delegate_task [1]"#), json!({})),
                &[]
            ),
            Some(id("t3-code", "delegate_task", None))
        );
        assert_eq!(
            extract_mcp_tool_call_identity(
                &state(Some("acp-mcp-call delegate_task {\n}"), json!({})),
                &[]
            ),
            None
        );
        assert_eq!(
            extract_mcp_tool_call_identity(
                &state(Some("acp-mcp-call delegate_task {}\n"), json!({})),
                &[]
            ),
            Some(id("t3-code", "delegate_task", Some(json!({}))))
        );
    }
}

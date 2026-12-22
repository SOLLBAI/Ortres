//! What a tool's output says about how the call went, from `packages/shared/src/toolOutput.ts` and
//! `packages/client-runtime/src/t3ToolSummary.ts`.

use std::sync::OnceLock;

use regex::Regex;
use serde_json::{Map, Value};

const MAX_ENVELOPE_DEPTH: usize = 4;

/// `toolOutputIndicatesFailure`: some providers report completion although the output describes a
/// failure.
pub fn tool_output_indicates_failure(text: &str) -> bool {
    static PATTERNS: OnceLock<Option<[Regex; 3]>> = OnceLock::new();
    let patterns = PATTERNS.get_or_init(|| {
        Some([
            // Rejects most outputs in one scan.
            Regex::new(
                "(?i)enoent|no such|no files found|not found|commandnotfound|not recognized|cannot (?:find path|be found)|exit",
            )
            .ok()?,
            Regex::new(concat!(
                "(?i)file not found|no files found|enoent|no such file|commandnotfoundexception",
                "|command not found|is not recognized as the name of a cmdlet",
                "|a parameter cannot be found that matches parameter name",
                r"|exit(?:ed)? with exit code\s+[1-9][0-9]*|exit code\s*[:\s]\s*[1-9][0-9]*\b",
            ))
            .ok()?,
            Regex::new("(?i)cannot find path|because it does not exist|is not recognized|the term '")
                .ok()?,
        ])
    });
    let Some([hint, single, paired]) = patterns else {
        return false;
    };
    if !hint.is_match(text) {
        return false;
    }
    if single.is_match(text) {
        return true;
    }
    let found = |needle: &str| {
        paired
            .find_iter(text)
            .any(|found| found.as_str().eq_ignore_ascii_case(needle))
    };
    (found("cannot find path") && found("because it does not exist"))
        || (found("is not recognized") && found("the term '"))
}

#[derive(Debug, Default)]
pub struct ToolResult {
    pub data: Option<Map<String, Value>>,
    pub failed: bool,
}

/// `readResult`: unwraps the envelopes a tool result arrives in.
pub fn read_tool_result(value: &Value) -> ToolResult {
    read(value, 0)
}

fn read(value: &Value, depth: usize) -> ToolResult {
    if depth > MAX_ENVELOPE_DEPTH {
        return ToolResult::default();
    }
    match value {
        Value::String(text) => {
            // Anything else in a string is prose.
            if !text.trim_start().starts_with(['{', '[', '"']) {
                return ToolResult::default();
            }
            serde_json::from_str(text)
                .map(|value| read(&value, depth + 1))
                .unwrap_or_default()
        }
        Value::Array(blocks) => {
            let mut all = ToolResult::default();
            for block in blocks {
                let text = block
                    .get("text")
                    .or_else(|| block.get("content")?.get("text"));
                let Some(text) = text else { continue };
                let text = text.get("text").unwrap_or(text);
                let result = read(text, depth + 1);
                all.data = all.data.or(result.data);
                all.failed |= result.failed;
            }
            all
        }
        Value::Object(record) => {
            let is_true = |key: &str| record.get(key) == Some(&Value::Bool(true));
            let present = |key: &str| record.get(key).filter(|value| !value.is_null());
            let failed = is_true("isError")
                || is_true("is_error")
                || record
                    .get("_tag")
                    .and_then(Value::as_str)
                    .is_some_and(|tag| tag.ends_with("Error") || tag.ends_with("Failure"))
                || present("error").is_some();
            match present("structuredContent").or_else(|| present("content")) {
                Some(content) => {
                    let nested = read(content, depth + 1);
                    ToolResult {
                        data: nested.data,
                        failed: failed || nested.failed,
                    }
                }
                None => ToolResult {
                    data: Some(record.clone()),
                    failed,
                },
            }
        }
        _ => ToolResult::default(),
    }
}

/// The tool's own name when the call went to Ortres' MCP server
/// (`parseT3McpToolName`, for names that carry the server).
pub fn own_mcp_tool_name(name: &str) -> Option<&str> {
    static NAME: OnceLock<Option<Regex>> = OnceLock::new();
    NAME.get_or_init(|| {
        Regex::new(
            r"(?i)^(?:mcp__)?t3[-_]?code(?:[-_]direct)?(?:__|[.:/]|\s*·\s*)(?P<tool>[A-Za-z0-9_]+)$",
        )
        .ok()
    })
    .as_ref()?
    .captures(name.trim())?
    .name("tool")
    .map(|tool| tool.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_failures_out_of_output() {
        for text in [
            "bash: foo: command not found",
            "cat: a: No such file or directory",
            "Process exited with exit code 2",
            "Exit code: 1",
            "Get-Item : Cannot find path 'C:\\a' because it does not exist.",
            "foo : The term 'foo' is not recognized",
        ] {
            assert!(tool_output_indicates_failure(text), "{text}");
        }
        for text in [
            "",
            "all good",
            "exit code 0",
            "exited with exit code 0",
            "Cannot find path in the graph",
            "The page was not found in the index",
        ] {
            assert!(!tool_output_indicates_failure(text), "{text}");
        }
    }

    #[test]
    fn unwraps_result_envelopes() {
        let wrapped = json!({"content": [{"type": "text", "text": "{\"sentMessage\": \"Hi\"}"}]});
        let result = read_tool_result(&wrapped);
        assert!(!result.failed);
        assert_eq!(
            result
                .data
                .and_then(|data| data.get("sentMessage").cloned()),
            Some(json!("Hi"))
        );
        for failure in [
            json!({"isError": true, "content": []}),
            json!([{"type": "text", "text": "{\"_tag\": \"OrchestratorMcpFailure\"}"}]),
            json!("{\"error\": \"no\"}"),
        ] {
            assert!(read_tool_result(&failure).failed, "{failure}");
        }
        assert!(!read_tool_result(&json!("error: prose")).failed);
    }

    #[test]
    fn names_its_own_tools() {
        for name in [
            "mcp__t3-code__send_to_user",
            "t3-code.send_to_user",
            "T3_code/send_to_user",
        ] {
            assert_eq!(own_mcp_tool_name(name), Some("send_to_user"), "{name}");
        }
        for name in ["send_to_user", "mcp__other__send_to_user", "Bash"] {
            assert_eq!(own_mcp_tool_name(name), None, "{name}");
        }
    }
}

#![allow(dead_code)]

//! Port of `apps/server/src/mcp/McpServerInstructions.ts`. The guidance text itself is read from
//! the exported catalog (`mcp_tools::server_instructions`). The HTTP response is the server's, so
//! the bodies come in as bytes: a whole JSON body, or the chunks of an event stream.

use ortres_shared::js_json::stringify;
use ortres_shared::js_text::js_trim_start;
use serde_json::Value;

use crate::mcp::mcp_invocation_context::{McpCapability, McpInvocationScope};

/// `serverInstructionsFor`: the tool guidance a thread's session gets in its initialize result, if
/// its harness reads it.
pub fn server_instructions_for(scope: &McpInvocationScope) -> Option<&'static str> {
    if scope.thread.is_none()
        || !scope
            .capabilities
            .contains(&McpCapability::ServerInstructions)
    {
        return None;
    }
    crate::mcp_tools::server_instructions(
        scope.capabilities.contains(&McpCapability::Preview),
        scope.capabilities.contains(&McpCapability::Device),
    )
}

/// `mayOpenSession`: only `initialize` (sent without a session id) or `server/discover` can be
/// answered with server instructions. The two values are the `mcp-method` and `mcp-session-id`
/// headers.
pub fn may_open_session(method: &str, mcp_method: Option<&str>, session_id: Option<&str>) -> bool {
    if method != "POST" {
        return false;
    }
    match mcp_method {
        Some(mcp_method) => mcp_method == "initialize" || mcp_method == "server/discover",
        None => session_id.is_none(),
    }
}

/// Adds `instructions` to a JSON-RPC message answering initialize or server/discover.
fn with_instructions_in_message(message: &mut Value, instructions: &str) -> bool {
    let Some(result) = message.get_mut("result").and_then(Value::as_object_mut) else {
        return false;
    };
    let opens_session = result.get("capabilities").is_some_and(Value::is_object)
        && (result.get("serverInfo").is_some_and(Value::is_object)
            || result.get("supportedVersions").is_some_and(Value::is_array));
    if !opens_session || result.get("instructions").is_some_and(Value::is_string) {
        return false;
    }
    result.insert("instructions".to_owned(), Value::from(instructions));
    true
}

/// `patchJsonText`; `None` leaves the text as it is.
fn patch_json_text(text: &str, instructions: &str) -> Option<String> {
    let mut parsed: Value = serde_json::from_str(text).ok()?;
    if !with_instructions_in_message(&mut parsed, instructions) {
        return None;
    }
    stringify(&parsed).ok()
}

/// `patchSseLine`: patches an SSE line carrying a JSON-RPC message.
fn patch_sse_line(line: &str, instructions: &str) -> Option<String> {
    let data = js_trim_start(line.strip_prefix("data:")?);
    patch_json_text(data, instructions).map(|patched| format!("data: {patched}"))
}

/// `TextDecoder.decode`: invalid bytes are replaced, and a leading BOM is dropped.
fn decode_text(bytes: &[u8]) -> String {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    String::from_utf8_lossy(bytes).into_owned()
}

/// `withServerInstructions` for a whole body; `None` sends the response as it is.
pub fn with_server_instructions(body: &[u8], instructions: &str) -> Option<Vec<u8>> {
    patch_json_text(&decode_text(body), instructions).map(String::into_bytes)
}

/// Whether `withServerInstructions` patches a streamed body of this content type line by line.
pub fn is_event_stream(content_type: &str) -> bool {
    content_type.starts_with("text/event-stream")
}

/// `withServerInstructions` for an event stream: `decodeText`, `splitLines`, then each patched
/// line with a `\n`. Feed it every chunk, then [`Self::finish`].
pub struct SseInstructions<'a> {
    instructions: &'a str,
    line: Vec<u8>,
    /// A `\r` ended the last line, so a `\n` that follows belongs to it.
    after_return: bool,
    started: bool,
}

impl<'a> SseInstructions<'a> {
    pub fn new(instructions: &'a str) -> Self {
        Self {
            instructions,
            line: Vec::new(),
            after_return: false,
            started: false,
        }
    }

    fn end_line(&mut self, out: &mut Vec<u8>) {
        let line = if self.started {
            String::from_utf8_lossy(&self.line).into_owned()
        } else {
            decode_text(&self.line)
        };
        self.started = true;
        let patched = patch_sse_line(&line, self.instructions);
        out.extend_from_slice(patched.as_deref().unwrap_or(&line).as_bytes());
        out.push(b'\n');
        self.line.clear();
    }

    /// The bytes to send for the lines this chunk completes.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        for &byte in chunk {
            let after_return = std::mem::replace(&mut self.after_return, byte == b'\r');
            match byte {
                b'\n' if after_return => {}
                b'\n' | b'\r' => self.end_line(&mut out),
                _ => self.line.push(byte),
            }
        }
        out
    }

    /// The last line, when the stream ends without a line break.
    pub fn finish(mut self) -> Vec<u8> {
        let mut out = Vec::new();
        if !self.line.is_empty() {
            self.end_line(&mut out);
        }
        out
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::mcp::mcp_invocation_context::{ALL_MCP_CAPABILITIES, McpThreadCaller};

    fn golden() -> Value {
        serde_json::from_str(include_str!(
            "../../../../fixtures/golden/mcp_parts/mcp_server_instructions.json"
        ))
        .unwrap()
    }

    fn cases(golden: &Value, key: &str) -> Vec<Value> {
        let cases = golden[key].as_array().unwrap().clone();
        assert!(!cases.is_empty(), "{key}");
        cases
    }

    #[test]
    fn gives_each_caller_the_instructions_typescript_does() {
        for case in cases(&golden(), "instructions") {
            let capabilities = ALL_MCP_CAPABILITIES
                .into_iter()
                .filter(|capability| {
                    case["capabilities"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|name| name == capability.as_str())
                })
                .collect();
            let scope = McpInvocationScope {
                environment_id: "environment".to_owned(),
                capabilities,
                issued_at: 0.0,
                request_namespace: "provider".to_owned(),
                thread: (case["thread"] == true).then(|| McpThreadCaller {
                    thread_id: "thread:a".to_owned(),
                    provider_session_id: "s".to_owned(),
                    provider_instance_id: "codex".to_owned(),
                    subagent: false,
                }),
                client: None,
                linked_environments: None,
                runtime_mode_ceiling: None,
                workflows: false,
                origin: None,
                forge: None,
            };
            assert_eq!(
                server_instructions_for(&scope),
                case["output"].as_str(),
                "{}",
                case["capabilities"]
            );
        }
    }

    #[test]
    fn knows_which_request_may_open_a_session() {
        for case in cases(&golden(), "sessions") {
            assert_eq!(
                may_open_session(
                    case["method"].as_str().unwrap(),
                    case["mcpMethod"].as_str(),
                    case["sessionId"].as_str(),
                ),
                case["output"] == true,
                "{case}"
            );
        }
    }

    #[test]
    fn patches_a_whole_body_as_typescript_does() {
        for case in cases(&golden(), "whole") {
            let body = case["body"].as_str().unwrap();
            let patched = with_server_instructions(body.as_bytes(), "Use \"T3\".\nThen 🎉.")
                .map(|patched| String::from_utf8(patched).unwrap());
            assert_eq!(patched.as_deref(), case["output"].as_str(), "{body}");
        }
    }

    #[test]
    fn patches_an_event_stream_as_typescript_does() {
        for case in cases(&golden(), "streams") {
            let mut stream = SseInstructions::new("Use T3.");
            let mut out = Vec::new();
            for chunk in case["chunks"].as_array().unwrap() {
                let chunk: Vec<u8> = serde_json::from_value(chunk.clone()).unwrap();
                out.extend(stream.push(&chunk));
            }
            out.extend(stream.finish());
            assert_eq!(
                String::from_utf8(out).unwrap(),
                case["output"].as_str().unwrap(),
                "{}",
                case["chunks"]
            );
        }
    }
}

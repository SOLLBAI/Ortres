#![allow(dead_code)]
//! Port of `packages/provider-cursor/src/server/adapter.ts` lines 623–946: the tool calls a
//! subagent's saved steps hold, as the `ToolCall`s the SDK streams.

use serde_json::{Map, Value, json};

use super::native_thread_id::{nested_string, unknown_record};

type Record = Map<String, Value>;

fn string_or(record: &Record, key: &str, fallback: &str) -> Value {
    json!(record.get(key).and_then(Value::as_str).unwrap_or(fallback))
}

fn number_or_zero(record: &Record, key: &str) -> Value {
    record
        .get(key)
        .filter(|value| value.is_number())
        .cloned()
        .unwrap_or_else(|| json!(0))
}

/// A member's name and the check its value has to pass.
type CheckedMember<'a> = (&'a str, fn(&Value) -> bool);

/// Copies the members of `from` that pass their check.
fn copy_checked(from: &Record, members: &[CheckedMember<'_>], to: &mut Record) {
    for (key, check) in members {
        if let Some(value) = from.get(*key).filter(|value| check(value)) {
            to.insert((*key).to_owned(), value.clone());
        }
    }
}

/// `nestedToolResult`; `None` leaves `result` out of the tool call.
fn nested_tool_result(
    raw_result: Option<&Value>,
    map_success: impl FnOnce(&Record) -> Value,
) -> Option<Value> {
    let result = unknown_record(raw_result)?;
    if let Some(success) = unknown_record(result.get("success")) {
        return Some(json!({ "status": "success", "value": map_success(success) }));
    }
    let error = ["error", "permissionDenied"]
        .into_iter()
        .filter_map(|key| result.get(key))
        .find(|value| !value.is_null())
        .cloned()
        .unwrap_or_else(|| Value::Object(result.clone()));
    Some(json!({ "status": "error", "error": error }))
}

/// `nestedGrepWorkspaceResults`.
fn nested_grep_workspace_results(success: &Record) -> Value {
    let workspaces = unknown_record(success.get("workspaceResults"));
    let results = workspaces.into_iter().flatten().map(|(workspace, raw)| {
        let content = raw.get("content");
        let matches: Vec<Value> = nested_array(content.and_then(|content| content.get("matches")))
            .iter()
            .flat_map(nested_file_matches)
            .collect();
        let total = content
            .and_then(|content| content.get("totalMatchedLines"))
            .filter(|total| total.is_number())
            .cloned()
            .unwrap_or_else(|| json!(matches.len()));
        let result = json!({
            "type": "content",
            "output": { "matches": matches, "totalMatches": total },
        });
        (workspace.clone(), result)
    });
    Value::Object(results.collect())
}

fn nested_file_matches(file_match: &Value) -> Vec<Value> {
    let file = file_match
        .get("file")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if file.is_empty() {
        return Vec::new();
    }
    nested_array(file_match.get("matches"))
        .iter()
        .filter_map(|line_match| {
            let line = line_match.get("content")?.as_str()?;
            let mut result = Record::new();
            result.insert("file".to_owned(), json!(file));
            result.insert("line".to_owned(), json!(line));
            copy_checked(
                line_match.as_object()?,
                &[("lineNumber", Value::is_number)],
                &mut result,
            );
            Some(Value::Object(result))
        })
        .collect()
}

/// `nestedArray`.
fn nested_array(value: Option<&Value>) -> &[Value] {
    value.and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

/// `nestedLsDirectory`.
fn nested_ls_directory(raw_node: Option<&Value>) -> Value {
    let empty = Record::new();
    let node = unknown_record(raw_node).unwrap_or(&empty);
    let directories: Vec<Value> = nested_array(node.get("childrenDirs"))
        .iter()
        .map(|child| nested_ls_directory(Some(child)))
        .collect();
    let files: Vec<Value> = nested_array(node.get("childrenFiles"))
        .iter()
        .filter_map(|file| Some(json!({ "name": file.get("name")?.as_str()? })))
        .collect();
    let counts: Record = unknown_record(node.get("fullSubtreeExtensionCounts"))
        .into_iter()
        .flatten()
        .filter(|(_, count)| count.is_number())
        .map(|(extension, count)| (extension.clone(), count.clone()))
        .collect();
    json!({
        "absPath": string_or(node, "absPath", ""),
        "childrenDirs": directories,
        "childrenFiles": files,
        "childrenWereProcessed": node.get("childrenWereProcessed") == Some(&Value::Bool(true)),
        "fullSubtreeExtensionCounts": counts,
        "numFiles": number_or_zero(node, "numFiles"),
    })
}

/// A tool call and the id it has in its conversation.
#[derive(Debug, Clone, PartialEq)]
pub struct NestedToolCall {
    pub call_id: Option<String>,
    /// The SDK's `ToolCall`.
    pub tool_call: Value,
}

fn nested_shell_command(args: &Record, raw_result: Option<&Value>) -> Value {
    let denied = || {
        raw_result?
            .get("permissionDenied")?
            .get("command")?
            .as_str()
    };
    let command = args.get("command").and_then(Value::as_str);
    json!(command.or_else(denied).unwrap_or("<unknown command>"))
}

fn nested_read_path(args: &Record, raw_result: Option<&Value>) -> Value {
    let read = || raw_result?.get("success")?.get("path")?.as_str();
    let path = args.get("path").and_then(Value::as_str);
    json!(path.or_else(read).unwrap_or("<unknown path>"))
}

fn nested_file_diagnostics(raw_file: &Value) -> Value {
    let empty = Record::new();
    let file = raw_file.as_object().unwrap_or(&empty);
    let diagnostics: Vec<Value> = nested_array(file.get("diagnostics"))
        .iter()
        .filter_map(Value::as_object)
        .map(|raw| {
            let mut diagnostic = raw.clone();
            diagnostic.insert("message".to_owned(), string_or(raw, "message", ""));
            Value::Object(diagnostic)
        })
        .collect();
    json!({ "path": string_or(file, "path", ""), "diagnostics": diagnostics })
}

/// The `args` and `result` of the wrapped call named `wrapper_name`.
fn nested_args_and_result(
    wrapper_name: &str,
    args: &Record,
    raw: Option<&Value>,
) -> (Value, Option<Value>) {
    match wrapper_name {
        "readToolCall" => (
            json!({ "path": nested_read_path(args, raw) }),
            nested_tool_result(raw, |value| {
                json!({
                    "content": string_or(value, "content", ""),
                    "totalLines": number_or_zero(value, "totalLines"),
                    "fileSize": number_or_zero(value, "fileSize"),
                })
            }),
        ),
        "globToolCall" => {
            let mut mapped = Record::new();
            mapped.insert(
                "globPattern".to_owned(),
                string_or(args, "globPattern", "**/*"),
            );
            copy_checked(args, &[("targetDirectory", Value::is_string)], &mut mapped);
            let result = nested_tool_result(raw, |value| {
                let files: Vec<&Value> = nested_array(value.get("files"))
                    .iter()
                    .filter(|file| file.is_string())
                    .collect();
                json!({
                    "files": files,
                    "totalFiles": number_or_zero(value, "totalFiles"),
                    "clientTruncated": false,
                    "ripgrepTruncated": false,
                })
            });
            (Value::Object(mapped), result)
        }
        "grepToolCall" => {
            let mut mapped = Record::new();
            mapped.insert("pattern".to_owned(), string_or(args, "pattern", ""));
            copy_checked(
                args,
                &[
                    ("path", Value::is_string),
                    ("glob", Value::is_string),
                    ("outputMode", Value::is_string),
                    ("caseInsensitive", Value::is_boolean),
                    ("offset", Value::is_number),
                    ("multiline", Value::is_boolean),
                ],
                &mut mapped,
            );
            let result = nested_tool_result(
                raw,
                |value| json!({ "workspaceResults": nested_grep_workspace_results(value) }),
            );
            (Value::Object(mapped), result)
        }
        "shellToolCall" => (
            json!({ "command": nested_shell_command(args, raw) }),
            nested_tool_result(raw, |value| {
                json!({
                    "stdout": string_or(value, "stdout", ""),
                    "stderr": string_or(value, "stderr", ""),
                    "exitCode": number_or_zero(value, "exitCode"),
                    "signal": string_or(value, "signal", ""),
                    "executionTime": number_or_zero(value, "executionTime"),
                })
            }),
        ),
        "lsToolCall" => (
            json!({ "path": string_or(args, "path", "") }),
            nested_tool_result(
                raw,
                |value| json!({ "directoryTreeRoot": nested_ls_directory(value.get("directoryTreeRoot")) }),
            ),
        ),
        "readLintsToolCall" => {
            let paths: Vec<&Value> = nested_array(args.get("paths"))
                .iter()
                .filter(|path| path.is_string())
                .collect();
            let result = nested_tool_result(raw, |value| {
                let files: Vec<Value> = nested_array(value.get("fileDiagnostics"))
                    .iter()
                    .map(nested_file_diagnostics)
                    .collect();
                json!({
                    "fileDiagnostics": files,
                    "totalFiles": number_or_zero(value, "totalFiles"),
                    "totalDiagnostics": number_or_zero(value, "totalDiagnostics"),
                })
            });
            (json!({ "paths": paths }), result)
        }
        "mcpToolCall" => {
            let result = nested_tool_result(raw, |value| {
                let content: Vec<&Value> = nested_array(value.get("content"))
                    .iter()
                    .filter(|part| part.is_object())
                    .collect();
                json!({
                    "content": content,
                    "isError": value.get("isError") == Some(&Value::Bool(true)),
                })
            });
            (Value::Object(args.clone()), result)
        }
        _ => (
            Value::Object(args.clone()),
            nested_tool_result(raw, |value| Value::Object(value.clone())),
        ),
    }
}

/// `nestedToolCallFromEnvelope`.
pub fn nested_tool_call_from_envelope(envelope: &Map<String, Value>) -> Option<NestedToolCall> {
    let (wrapper_name, raw_call) = envelope.iter().find(|(key, _)| key.ends_with("ToolCall"))?;
    let call = raw_call.as_object()?;
    let empty = Record::new();
    let args = unknown_record(call.get("args")).unwrap_or(&empty);
    let call_id = envelope.get("toolCallId").and_then(Value::as_str);
    // Every wrapper is named after its tool's type.
    let kind = wrapper_name
        .strip_suffix("ToolCall")
        .unwrap_or(wrapper_name);
    let (args, result) = nested_args_and_result(wrapper_name, args, call.get("result"));
    let mut tool_call = Record::new();
    tool_call.insert("type".to_owned(), json!(kind));
    tool_call.insert("args".to_owned(), args);
    if let Some(result) = result {
        tool_call.insert("result".to_owned(), result);
    }
    Some(NestedToolCall {
        call_id: call_id.map(str::to_owned),
        tool_call: Value::Object(tool_call),
    })
}

/// `toolCallsFromConversationSteps`.
pub fn tool_calls_from_conversation_steps(steps: &[Value]) -> Vec<NestedToolCall> {
    steps
        .iter()
        .filter_map(|step| {
            let record = step.as_object()?;
            if record.get("type").and_then(Value::as_str) != Some("toolCall") {
                return nested_tool_call_from_envelope(record.get("toolCall")?.as_object()?);
            }
            let message = record.get("message")?;
            message.get("type")?.as_str()?;
            let call_id = record.get("callId").and_then(Value::as_str);
            Some(NestedToolCall {
                call_id: call_id.map(str::to_owned),
                tool_call: message.clone(),
            })
        })
        .collect()
}

/// `textFromAgentMessage`; `message` is the SDK's `AgentMessage`.
pub fn text_from_agent_message(message: &Value) -> String {
    let value = message.get("message").unwrap_or(&Value::Null);
    if let Some(text) = value.as_str() {
        return text.to_owned();
    }
    let paths: [&[&str]; 4] = [
        &["text"],
        &["message", "text"],
        &["userMessage", "text"],
        &["assistantMessage", "text"],
    ];
    if let Some(direct) = paths
        .into_iter()
        .find_map(|path| nested_string(value, path))
    {
        return direct.to_owned();
    }
    nested_array(value.get("content"))
        .iter()
        .filter_map(|part| part.get("text")?.as_str())
        .collect()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::provider_cursor::server_adapter::native_thread_id::{
        cursor_tool_name, cursor_tool_output, cursor_tool_search_pattern,
        cursor_tool_search_results,
    };

    // adapter.test.ts:3915
    #[test]
    fn preserves_failed_nested_read_calls_when_cursor_omits_their_path() {
        let envelope = json!({
            "toolCallId": "tool:failed-read",
            "readToolCall": {
                "args": {},
                "result": { "error": "File path was not provided." },
            },
        });
        assert_eq!(
            nested_tool_call_from_envelope(envelope.as_object().unwrap()),
            Some(NestedToolCall {
                call_id: Some("tool:failed-read".to_owned()),
                tool_call: json!({
                    "type": "read",
                    "args": { "path": "<unknown path>" },
                    "result": { "status": "error", "error": "File path was not provided." },
                }),
            })
        );
    }

    // The steps of adapter.test.ts:2062; the adapter itself runs that case.
    #[test]
    fn reads_steps_cursor_serialized_without_empty_lists() {
        let workspace = std::env::temp_dir().join("cursor-v2-task-ls");
        let source = workspace.join("src");
        let calls = tool_calls_from_conversation_steps(&[
            json!({ "toolCall": {
                "toolCallId": "tool:ls",
                "lsToolCall": {
                    "args": { "path": workspace },
                    "result": { "success": { "directoryTreeRoot": {
                        "absPath": workspace,
                        "childrenWereProcessed": true,
                        "childrenDirs": [{
                            "absPath": source,
                            "childrenFiles": [{ "name": "index.ts" }],
                            "childrenWereProcessed": true,
                            "numFiles": 1,
                        }],
                    } } },
                },
            } }),
            json!({ "toolCall": {
                "toolCallId": "tool:lints",
                "readLintsToolCall": { "args": {}, "result": { "success": {} } },
            } }),
            json!({ "toolCall": {
                "toolCallId": "tool:lints-clean-file",
                "readLintsToolCall": {
                    "args": {},
                    "result": { "success": { "fileDiagnostics": [{ "path": "src/clean.ts" }] } },
                },
            } }),
            json!({ "toolCall": {
                "toolCallId": "tool:mcp",
                "mcpToolCall": {
                    "args": {
                        "providerIdentifier": "docs",
                        "toolName": "lookup",
                        "args": { "query": "ls" },
                    },
                    "result": { "success": {} },
                },
            } }),
        ]);
        let ids: Vec<Option<&str>> = calls.iter().map(|call| call.call_id.as_deref()).collect();
        assert_eq!(
            ids,
            [
                Some("tool:ls"),
                Some("tool:lints"),
                Some("tool:lints-clean-file"),
                Some("tool:mcp")
            ]
        );
        assert_eq!(
            cursor_tool_search_results(&calls[0].tool_call),
            [json!({ "fileName": source.join("index.ts") })]
        );
        for lints in &calls[1..3] {
            let pattern = cursor_tool_search_pattern(&lints.tool_call);
            assert_eq!(pattern.as_deref(), Some(""));
            assert!(cursor_tool_search_results(&lints.tool_call).is_empty());
        }
        assert_eq!(cursor_tool_name(&calls[3].tool_call), "mcp__docs__lookup");
        assert_eq!(
            cursor_tool_output(&calls[3].tool_call),
            Some(json!({ "content": [], "isError": false }))
        );
    }

    #[test]
    fn keeps_streamed_steps_as_they_are() {
        let message = json!({ "type": "shell", "args": { "command": "ls" } });
        assert_eq!(
            tool_calls_from_conversation_steps(&[
                json!({ "type": "toolCall", "callId": "call-1", "message": message }),
                json!({ "type": "toolCall", "message": message }),
                json!({ "assistantMessage": { "text": "done" } }),
            ]),
            [
                NestedToolCall {
                    call_id: Some("call-1".to_owned()),
                    tool_call: message.clone(),
                },
                NestedToolCall {
                    call_id: None,
                    tool_call: message,
                },
            ]
        );
    }

    #[test]
    fn reads_the_text_of_every_agent_message_shape() {
        for (message, text) in [
            (json!("plain"), "plain"),
            (
                json!({ "text": "" , "content": [{ "text": "unused" }] }),
                "",
            ),
            (json!({ "message": { "text": "inner" } }), "inner"),
            (json!({ "userMessage": { "text": "asked" } }), "asked"),
            (
                json!({ "assistantMessage": { "text": "answered" } }),
                "answered",
            ),
            (
                json!({ "content": [{ "text": "a" }, { "image": {} }, "x", { "text": "b" }] }),
                "ab",
            ),
            (json!({ "content": "not a list" }), ""),
            (Value::Null, ""),
        ] {
            assert_eq!(
                text_from_agent_message(&json!({ "message": message })),
                text
            );
        }
    }
}

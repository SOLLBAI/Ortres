#![allow(dead_code)]
//! Port of `packages/provider-cursor/src/server/adapter.ts` lines 312–622: the agent options, the
//! model rejection, and how a tool call reads as text, a name, search results or plan steps.
//!
//! The SDK's `ToolCall` stays JSON, as in the `CursorAgentSdk` port.

use std::fmt;

use serde_json::{Map, Value, json};

use super::{
    CursorRuntimeAgentPolicy, cursor_mcp_servers, cursor_runtime_agent_policy,
    cursor_sdk_model_selection,
};
use crate::cursor_models::CursorSdkModel;
use crate::provider_adapter_error::ProviderAdapterV2Error;
use crate::provider_adapter_input::{
    ProviderAdapterV2RuntimePolicy, ProviderInteractionMode, RuntimeMode,
};
use crate::provider_core::server_library_assets::LibraryMcpServer;
use crate::provider_cursor::server_cursor_agent_sdk::{CURSOR_PROVIDER, CursorAgentSdkRunnerError};
use crate::provider_cursor::server_sdk::{
    CURSOR_SDK_ERROR_KIND, CursorSdkError, CursorSdkErrorKind, is_cursor_sdk_error,
};
use crate::server_mcp_session::McpProviderSessionConfig;

/// `nativeThreadId`.
pub fn native_thread_id(provider_thread: &Value) -> Result<String, ProviderAdapterV2Error> {
    provider_thread
        .get("nativeThreadRef")
        .and_then(|reference| reference.get("nativeId"))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| {
            let id = provider_thread
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            ProviderAdapterV2Error::Protocol {
                driver: CURSOR_PROVIDER.to_owned(),
                detail: format!("Provider thread {id} is missing its Cursor agent id."),
                reason: None,
                payload: None,
                cause: None,
            }
        })
}

/// The SDK loads no CLI settings unless `settingSources` is supplied.
pub const CURSOR_AGENT_SETTING_SOURCES: [&str; 5] = ["project", "user", "team", "mdm", "plugins"];

/// `cursorLoadsProjectConfig`: whether the checkout's own Cursor config (settings, hooks, MCP
/// servers) may load: only unrestricted turns.
pub fn cursor_loads_project_config(
    runtime_policy: &ProviderAdapterV2RuntimePolicy,
    platform: &str,
) -> bool {
    let CursorRuntimeAgentPolicy {
        auto_review,
        sandbox_enabled,
    } = cursor_runtime_agent_policy(runtime_policy, platform);
    runtime_policy.runtime_mode == RuntimeMode::FullAccess && !auto_review && !sandbox_enabled
}

/// The input of `makeCursorAgentOptions`.
pub struct MakeCursorAgentOptionsInput<'a> {
    pub api_key: Option<&'a str>,
    pub model_selection: &'a Value,
    pub models: &'a [Value],
    pub sdk_models: &'a [CursorSdkModel],
    pub runtime_policy: &'a ProviderAdapterV2RuntimePolicy,
    pub thread_id: &'a str,
    pub mcp_session: Option<&'a McpProviderSessionConfig>,
    pub library_mcp_servers: &'a [LibraryMcpServer],
    pub platform: &'a str,
}

/// `makeCursorAgentOptions`: the SDK's `AgentOptions`.
pub fn make_cursor_agent_options(input: &MakeCursorAgentOptionsInput<'_>) -> Value {
    let policy = cursor_runtime_agent_policy(input.runtime_policy, input.platform);
    let loads_project = cursor_loads_project_config(input.runtime_policy, input.platform);
    let mut local = Map::new();
    if let Some(cwd) = &input.runtime_policy.cwd {
        local.insert("cwd".to_owned(), json!(cwd));
    }
    if let Some(workspace) = &input.runtime_policy.workspace {
        local.insert("dirs".to_owned(), json!(workspace.extra_roots));
    }
    local.insert("autoReview".to_owned(), json!(policy.auto_review));
    let setting_sources: Vec<&str> = CURSOR_AGENT_SETTING_SOURCES
        .into_iter()
        .filter(|source| loads_project || *source != "project")
        .collect();
    local.insert("settingSources".to_owned(), json!(setting_sources));
    local.insert(
        "sandboxOptions".to_owned(),
        json!({ "enabled": policy.sandbox_enabled }),
    );
    local.insert("enableAgentRetries".to_owned(), json!(true));

    let plan = input.runtime_policy.interaction_mode == ProviderInteractionMode::Plan;
    let mut options = Map::new();
    options.insert(
        "model".to_owned(),
        cursor_sdk_model_selection(input.model_selection, input.models, input.sdk_models),
    );
    options.insert(
        "name".to_owned(),
        json!(format!("Ortres {}", input.thread_id)),
    );
    options.insert(
        "mode".to_owned(),
        json!(if plan { "plan" } else { "agent" }),
    );
    if let Some(api_key) = input.api_key {
        options.insert("apiKey".to_owned(), json!(api_key));
    }
    options.insert("local".to_owned(), Value::Object(local));
    if let Some(mcp_servers) = cursor_mcp_servers(input.mcp_session, input.library_mcp_servers) {
        options.insert("mcpServers".to_owned(), mcp_servers);
    }
    Value::Object(options)
}

/// `CursorModelUnavailableError`.
#[derive(Debug, Clone, PartialEq)]
pub struct CursorModelUnavailableError {
    pub model: String,
    pub cause: Value,
}

impl fmt::Display for CursorModelUnavailableError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "Cursor cannot run the model \"{}\". Cursor only runs models from your Cursor account. Choose one of those, or use OpenCode for OpenRouter and other API-key models.",
            self.model
        )
    }
}

impl std::error::Error for CursorModelUnavailableError {}

/// What `classifyCursorModelRejection` returns.
#[derive(Debug, Clone, PartialEq)]
pub enum CursorModelRejection {
    ModelUnavailable(CursorModelUnavailableError),
    Runner(CursorAgentSdkRunnerError),
}

impl fmt::Display for CursorModelRejection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ModelUnavailable(error) => error.fmt(formatter),
            Self::Runner(error) => error.fmt(formatter),
        }
    }
}

/// `classifyCursorModelRejection`. Uncoded SDK model rejections are identifiable only by message
/// prefix.
pub fn classify_cursor_model_rejection(
    model_selection: &Value,
    error: CursorAgentSdkRunnerError,
) -> CursorModelRejection {
    let Some(cause) = &error.cause_value else {
        return CursorModelRejection::Runner(error);
    };
    let text = |key: &str| cause.get(key).and_then(Value::as_str);
    let message = text("message").unwrap_or_default();
    let thrown = CursorSdkError {
        kind: text(CURSOR_SDK_ERROR_KIND).and_then(|kind| kind.parse().ok()),
        ..CursorSdkError::new(message)
    };
    if !is_cursor_sdk_error(Some(&thrown), CursorSdkErrorKind::ConfigurationError)
        || !message.starts_with("Cannot use this model:")
    {
        return CursorModelRejection::Runner(error);
    }
    let model = model_selection.get("model").and_then(Value::as_str);
    CursorModelRejection::ModelUnavailable(CursorModelUnavailableError {
        model: model.unwrap_or_default().to_owned(),
        cause: cause.clone(),
    })
}

/// `stableJson`.
pub fn stable_json(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
}

/// `unknownRecord`; `None` is `undefined`.
pub fn unknown_record(value: Option<&Value>) -> Option<&Map<String, Value>> {
    value.and_then(Value::as_object)
}

/// `nestedString`.
pub fn nested_string<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .try_fold(value, |current, key| current.as_object()?.get(*key))?
        .as_str()
}

fn tool_type(tool_call: &Value) -> &str {
    nested_string(tool_call, &["type"]).unwrap_or_default()
}

fn tool_arg<'a>(tool_call: &'a Value, name: &str) -> Option<&'a Value> {
    tool_call.get("args")?.get(name)
}

fn string_arg(tool_call: &Value, name: &str) -> Option<String> {
    tool_arg(tool_call, name)?.as_str().map(str::to_owned)
}

/// `toolCall.result.value` when `toolCall.result.status` is `"success"`.
fn success_value(tool_call: &Value) -> Option<&Value> {
    let result = tool_call.get("result")?;
    (result.get("status").and_then(Value::as_str) == Some("success"))
        .then(|| result.get("value"))
        .flatten()
}

fn items<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// `cursorToolFailed`.
pub fn cursor_tool_failed(tool_call: &Value) -> bool {
    if nested_string(tool_call, &["result", "status"]) == Some("error") {
        return true;
    }
    let Some(value) = success_value(tool_call) else {
        return false;
    };
    match tool_type(tool_call) {
        // The SDK reports a shell command that exits non-zero as a success.
        "shell" => value.get("exitCode").and_then(Value::as_f64) != Some(0.0),
        "mcp" => value.get("isError") == Some(&Value::Bool(true)),
        _ => false,
    }
}

/// The parts of an MCP result's `content` as MCP itself shapes them.
fn mcp_content(value: &Value) -> Vec<Value> {
    let mut content = Vec::new();
    for part in items(value, "content") {
        if let Some(text) = part.get("text") {
            content.push(json!({ "type": "text", "text": text.get("text") }));
        }
        if let Some(image) = part.get("image") {
            content.push(json!({
                "type": "image",
                "mimeType": image.get("mimeType"),
                "data": image.get("data"),
            }));
        }
    }
    content
}

/// `cursorToolOutput`.
pub fn cursor_tool_output(tool_call: &Value) -> Option<Value> {
    let result = tool_call.get("result")?;
    if nested_string(result, &["status"]) != Some("success") {
        return result.get("error").cloned();
    }
    let mut value = result.get("value").cloned()?;
    if tool_type(tool_call) == "mcp" {
        let content = mcp_content(&value);
        if let Some(fields) = value.as_object_mut() {
            fields.insert("content".to_owned(), Value::Array(content));
        }
    }
    Some(value)
}

/// `cursorToolOutputText`.
pub fn cursor_tool_output_text(tool_call: &Value) -> String {
    if let Some(value) = success_value(tool_call) {
        match tool_type(tool_call) {
            "shell" => {
                return ["stdout", "stderr"]
                    .into_iter()
                    .filter_map(|stream| value.get(stream)?.as_str())
                    .filter(|part| !part.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n");
            }
            "mcp" => {
                return items(value, "content")
                    .iter()
                    .filter_map(|part| nested_string(part, &["text", "text"]))
                    .collect::<Vec<_>>()
                    .join("\n");
            }
            _ => {}
        }
    }
    match cursor_tool_output(tool_call) {
        None => String::new(),
        Some(Value::String(output)) => output,
        Some(output) => stable_json(&output),
    }
}

/// `cursorToolName`.
pub fn cursor_tool_name(tool_call: &Value) -> String {
    let kind = tool_type(tool_call);
    if kind != "mcp" {
        return kind.to_owned();
    }
    let provider = nested_string(tool_call, &["args", "providerIdentifier"]).unwrap_or("mcp");
    let tool = nested_string(tool_call, &["args", "toolName"]).unwrap_or("unknown");
    format!("mcp__{provider}__{tool}")
}

/// `cursorToolFileName`.
pub fn cursor_tool_file_name(tool_call: &Value) -> String {
    match tool_type(tool_call) {
        "write" | "delete" | "read" | "edit" | "ls" => {
            string_arg(tool_call, "path").unwrap_or_default()
        }
        "generateImage" => {
            string_arg(tool_call, "filePath").unwrap_or_else(|| "generated-image".to_owned())
        }
        _ => cursor_tool_name(tool_call),
    }
}

/// `cursorToolSearchPattern`.
pub fn cursor_tool_search_pattern(tool_call: &Value) -> Option<String> {
    match tool_type(tool_call) {
        "glob" => string_arg(tool_call, "globPattern"),
        "grep" => string_arg(tool_call, "pattern"),
        "semSearch" => string_arg(tool_call, "query"),
        "ls" => string_arg(tool_call, "path"),
        "readLints" => {
            let paths = tool_arg(tool_call, "paths")?.as_array()?;
            let paths: Vec<&str> = paths.iter().filter_map(Value::as_str).collect();
            Some(paths.join(", "))
        }
        _ => None,
    }
}

/// `path.join(directory, name)`.
fn join_path(directory: &str, name: &str) -> String {
    let joined = match (directory.is_empty(), name.is_empty()) {
        (true, _) => name.to_owned(),
        (false, true) => directory.to_owned(),
        (false, false) => format!("{directory}/{name}"),
    };
    if cfg!(windows) {
        ortres_paths::normalize_win32_path(&joined)
    } else {
        ortres_paths::normalize_posix_path(&joined)
    }
}

/// `cursorLsSearchResults`; `node` is a `CursorLsDirectoryNode`.
fn cursor_ls_search_results(node: &Value) -> Vec<Value> {
    let directory = nested_string(node, &["absPath"]).unwrap_or_default();
    let files = items(node, "childrenFiles").iter().map(|file| {
        let name = nested_string(file, &["name"]).unwrap_or_default();
        json!({ "fileName": join_path(directory, name) })
    });
    files
        .chain(
            items(node, "childrenDirs")
                .iter()
                .flat_map(cursor_ls_search_results),
        )
        .collect()
}

/// A search result; members that are `None` are left out.
fn search_result(file_name: Option<&Value>, rest: [(&str, Option<Value>); 3]) -> Value {
    let mut result = Map::new();
    let file_name = file_name.cloned().unwrap_or_else(|| json!(""));
    result.insert("fileName".to_owned(), file_name);
    for (key, value) in rest {
        if let Some(value) = value {
            result.insert(key.to_owned(), value);
        }
    }
    Value::Object(result)
}

fn grep_search_results(result: &Value) -> Vec<Value> {
    let output = result.get("output").unwrap_or(&Value::Null);
    match nested_string(result, &["type"]) {
        Some("files") => items(output, "files")
            .iter()
            .map(|file| json!({ "fileName": file }))
            .collect(),
        Some("count") => items(output, "counts")
            .iter()
            .map(|entry| {
                let count = entry.get("count").unwrap_or(&Value::Null);
                let noun = if count.as_f64() == Some(1.0) {
                    "match"
                } else {
                    "matches"
                };
                let preview = json!(format!("{count} {noun}"));
                search_result(
                    entry.get("file"),
                    [("line", None), ("column", None), ("preview", Some(preview))],
                )
            })
            .collect(),
        _ => items(output, "matches")
            .iter()
            .map(|entry| {
                search_result(
                    entry.get("file"),
                    [
                        ("line", entry.get("lineNumber").cloned()),
                        ("column", None),
                        ("preview", entry.get("line").cloned()),
                    ],
                )
            })
            .collect(),
    }
}

/// A zero-based position as the one-based one a search result has.
fn one_based(position: Option<&Value>) -> Option<Value> {
    let position = position?.as_f64()?;
    (position >= 0.0 && position.fract() == 0.0).then(|| json!(position as u64 + 1))
}

fn lint_search_results(file: &Value) -> Vec<Value> {
    items(file, "diagnostics")
        .iter()
        .map(|diagnostic| {
            let start = diagnostic
                .get("range")
                .and_then(|range| range.get("start"))
                .unwrap_or(&Value::Null);
            let line = one_based(start.get("line"));
            let column = line
                .as_ref()
                .and_then(|_| one_based(start.get("character")));
            search_result(
                file.get("path"),
                [
                    ("line", line),
                    ("column", column),
                    ("preview", diagnostic.get("message").cloned()),
                ],
            )
        })
        .collect()
}

/// `cursorToolSearchResults`: `{ fileName, line?, column?, preview? }` each.
pub fn cursor_tool_search_results(tool_call: &Value) -> Vec<Value> {
    let Some(value) = success_value(tool_call) else {
        return Vec::new();
    };
    match tool_type(tool_call) {
        "glob" => items(value, "files")
            .iter()
            .map(|file| json!({ "fileName": file }))
            .collect(),
        "grep" => unknown_record(value.get("workspaceResults"))
            .into_iter()
            .flat_map(Map::values)
            .flat_map(grep_search_results)
            .collect(),
        "ls" => value
            .get("directoryTreeRoot")
            .map(cursor_ls_search_results)
            .unwrap_or_default(),
        "readLints" => items(value, "fileDiagnostics")
            .iter()
            .flat_map(lint_search_results)
            .collect(),
        "semSearch" => vec![search_result(
            Some(&json!("semantic-search")),
            [
                ("line", None),
                ("column", None),
                ("preview", value.get("results").cloned()),
            ],
        )],
        _ => Vec::new(),
    }
}

/// `cursorTodoSteps`: the `OrchestrationV2PlanStep`s of an `updateTodos` call.
pub fn cursor_todo_steps(tool_call: &Value) -> Vec<Value> {
    let source = success_value(tool_call).or_else(|| tool_call.get("args"));
    let todos = source.map_or(&[][..], |source| items(source, "todos"));
    todos
        .iter()
        .filter_map(|todo| {
            let status = nested_string(todo, &["status"]);
            let content = nested_string(todo, &["content"]).unwrap_or_default();
            let kept =
                status != Some("cancelled") && !ortres_shared::js_text::js_trim(content).is_empty();
            kept.then_some((content, status))
        })
        .enumerate()
        .map(|(index, (content, status))| {
            json!({
                "id": format!("todo-{}", index + 1),
                "text": content,
                "status": match status {
                    Some("inProgress") => "running",
                    Some("completed") => "completed",
                    _ => "pending",
                },
            })
        })
        .collect()
}

/// `assistantTextsFromConversationSteps`.
pub fn assistant_texts_from_conversation_steps(steps: &[Value]) -> Vec<String> {
    steps
        .iter()
        .filter_map(|step| {
            let keys = if nested_string(step, &["type"]) == Some("assistantMessage") {
                ["message", "text"]
            } else {
                ["assistantMessage", "text"]
            };
            nested_string(step, &keys)
        })
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::path::Path;

    use pretty_assertions::assert_eq;

    use super::*;
    use crate::provider_cursor::server_cursor_agent_sdk::cursor_agent_sdk_protocol_logger::logged_cursor_agent_options;

    fn policy(
        runtime_mode: RuntimeMode,
        approval_policy: Option<&str>,
        sandbox: Option<&str>,
    ) -> ProviderAdapterV2RuntimePolicy {
        ProviderAdapterV2RuntimePolicy {
            runtime_mode,
            interaction_mode: ProviderInteractionMode::Default,
            cwd: Some("/workspace".to_owned()),
            approval_policy: approval_policy.map(|value| json!(value)),
            sandbox_policy: sandbox.map(|kind| json!({ "type": kind })),
            max_runtime_mode: None,
            workspace: None,
        }
    }

    fn options(
        api_key: Option<&str>,
        runtime_policy: &ProviderAdapterV2RuntimePolicy,
        mcp_session: Option<&McpProviderSessionConfig>,
    ) -> Value {
        make_cursor_agent_options(&MakeCursorAgentOptionsInput {
            api_key,
            model_selection: &json!({ "instanceId": "cursor", "model": "composer-2.5" }),
            models: &[],
            sdk_models: &[],
            runtime_policy,
            thread_id: "thread-cursor-mcp",
            mcp_session,
            library_mcp_servers: &[],
            platform: "linux",
        })
    }

    // adapter.test.ts:3225
    #[test]
    fn injects_thread_scoped_mcp_credentials_without_logging_them() {
        let mcp_session = McpProviderSessionConfig {
            environment_id: "environment-cursor-mcp".to_owned(),
            thread_id: "thread-cursor-mcp".to_owned(),
            provider_session_id: "mcp-session-cursor".to_owned(),
            provider_instance_id: "cursor".to_owned(),
            project_id: None,
            agent_profile_id: None,
            endpoint: "http://127.0.0.1:43123/mcp".to_owned(),
            authorization_header: "Bearer secret-cursor-mcp-token".to_owned(),
            browser_tools_available: true,
            capabilities: None,
            agent_device_environment: None,
            inference_gateway: None,
            has_pending_wake: None,
        };
        let servers = json!({
            "t3-code": {
                "type": "http",
                "url": "http://127.0.0.1:43123/mcp",
                "headers": { "Authorization": "Bearer secret-cursor-mcp-token" },
            },
        });
        assert_eq!(
            cursor_mcp_servers(Some(&mcp_session), &[]).as_ref(),
            Some(&servers)
        );

        let full_access = policy(RuntimeMode::FullAccess, None, None);
        let options = options(
            Some("secret-cursor-api-key"),
            &full_access,
            Some(&mcp_session),
        );
        assert_eq!(options["apiKey"], "secret-cursor-api-key");
        assert_eq!(options["mcpServers"], servers);

        let logged = logged_cursor_agent_options(&options).to_string();
        assert!(!logged.contains("secret-cursor-api-key"));
        assert!(!logged.contains("secret-cursor-mcp-token"));
    }

    // adapter.test.ts:3269
    #[test]
    fn loads_project_settings_only_when_runtime_policy_permits_unrestricted_execution() {
        use RuntimeMode::{ApprovalRequired, Auto, AutoAcceptEdits, FullAccess};
        for (mode, approval, sandbox, loads) in [
            (ApprovalRequired, None, None, false),
            (Auto, None, None, false),
            (AutoAcceptEdits, None, None, false),
            (FullAccess, None, None, true),
            (
                AutoAcceptEdits,
                Some("never"),
                Some("dangerFullAccess"),
                false,
            ),
            (FullAccess, Some("on-request"), None, false),
            (FullAccess, None, Some("readOnly"), false),
        ] {
            let options = options(None, &policy(mode, approval, sandbox), None);
            let sources = options["local"]["settingSources"].as_array().unwrap();
            assert_eq!(
                sources.contains(&json!("project")),
                loads,
                "{mode:?} {approval:?} {sandbox:?}"
            );
        }
    }

    fn succeeded(kind: &str, args: Value, value: Value) -> Value {
        json!({ "type": kind, "args": args, "result": { "status": "success", "value": value } })
    }

    // The tool calls of adapter.test.ts:1580; the adapter itself runs that case.
    #[test]
    fn reads_directory_trees_grep_counts_and_lint_diagnostics_as_search_results() {
        let workspace = std::env::temp_dir().join("cursor-v2-search");
        let at = |path: &Path| path.to_string_lossy().into_owned();
        let tree = json!({
            "absPath": at(&workspace),
            "childrenFiles": [{ "name": "README.md" }],
            "childrenDirs": [{
                "absPath": at(&workspace.join("src")),
                "childrenFiles": [{ "name": "index.ts" }],
                "childrenDirs": [{
                    "absPath": at(&workspace.join("src").join("nested")),
                    "childrenFiles": [{ "name": "util.ts" }],
                    "childrenDirs": [],
                }],
            }],
        });
        let ls = succeeded(
            "ls",
            json!({ "path": at(&workspace) }),
            json!({ "directoryTreeRoot": tree }),
        );
        assert_eq!(cursor_tool_search_pattern(&ls), Some(at(&workspace)));
        assert_eq!(
            cursor_tool_search_results(&ls),
            [
                json!({ "fileName": at(&workspace.join("README.md")) }),
                json!({ "fileName": at(&workspace.join("src").join("index.ts")) }),
                json!({ "fileName": at(&workspace.join("src").join("nested").join("util.ts")) }),
            ]
        );

        let failed = json!({
            "type": "ls",
            "args": { "path": "missing" },
            "result": { "status": "error", "error": "ENOENT" },
        });
        assert!(cursor_tool_failed(&failed));
        assert_eq!(cursor_tool_output_text(&failed), "ENOENT");
        assert!(cursor_tool_search_results(&failed).is_empty());

        let counts =
            json!([{ "file": "src/a.ts", "count": 1 }, { "file": "src/b.ts", "count": 3 }]);
        let grep = succeeded(
            "grep",
            json!({ "pattern": "TODO", "outputMode": "count" }),
            json!({ "workspaceResults": {
                "/workspace": { "type": "count", "output": { "counts": counts, "total": 4 } },
            } }),
        );
        assert_eq!(cursor_tool_search_pattern(&grep).as_deref(), Some("TODO"));
        assert_eq!(
            cursor_tool_search_results(&grep),
            [
                json!({ "fileName": "src/a.ts", "preview": "1 match" }),
                json!({ "fileName": "src/b.ts", "preview": "3 matches" }),
            ]
        );

        let diagnostics = json!([
            {
                "path": "src/a.ts",
                "diagnostics": [
                    {
                        "message": "Unused variable",
                        "range": { "start": { "line": 0, "character": 4 } },
                    },
                    { "message": "Cannot find name", "range": { "start": { "line": 11 } } },
                ],
            },
            { "path": "src/b.ts", "diagnostics": [{ "message": "File-level diagnostic" }] },
        ]);
        let lints = succeeded(
            "readLints",
            json!({ "paths": ["src/a.ts", "src/b.ts"] }),
            json!({ "fileDiagnostics": diagnostics }),
        );
        assert_eq!(
            cursor_tool_search_pattern(&lints).as_deref(),
            Some("src/a.ts, src/b.ts")
        );
        assert_eq!(
            cursor_tool_search_results(&lints),
            [
                json!({ "fileName": "src/a.ts", "line": 1, "column": 5, "preview": "Unused variable" }),
                json!({ "fileName": "src/a.ts", "line": 12, "preview": "Cannot find name" }),
                json!({ "fileName": "src/b.ts", "preview": "File-level diagnostic" }),
            ]
        );
    }

    // The MCP call of adapter.test.ts:1580.
    #[test]
    fn shapes_mcp_results_as_mcp_content() {
        let mcp = succeeded(
            "mcp",
            json!({ "providerIdentifier": "weather", "toolName": "get_weather" }),
            json!({
                "content": [
                    { "text": { "text": "Preview complete" } },
                    { "image": { "data": "iVBORw0KGgo=", "mimeType": "image/png" } },
                ],
                "isError": false,
            }),
        );
        assert_eq!(cursor_tool_name(&mcp), "mcp__weather__get_weather");
        assert!(!cursor_tool_failed(&mcp));
        assert_eq!(cursor_tool_output_text(&mcp), "Preview complete");
        assert_eq!(
            cursor_tool_output(&mcp),
            Some(json!({
                "content": [
                    { "type": "text", "text": "Preview complete" },
                    { "type": "image", "mimeType": "image/png", "data": "iVBORw0KGgo=" },
                ],
                "isError": false,
            }))
        );
    }

    #[test]
    fn names_the_model_only_for_the_sdk_model_rejection() {
        let selection = json!({ "instanceId": "cursor", "model": "gpt-x" });
        let rejected = |message: &str, kind: &str| {
            let cause = json!({ "message": message, CURSOR_SDK_ERROR_KIND: kind });
            let error = CursorAgentSdkRunnerError {
                cause_value: Some(cause),
                ..CursorAgentSdkRunnerError::new("run.start", message)
            };
            classify_cursor_model_rejection(&selection, error)
        };
        let message = "Cannot use this model: gpt-x.";
        let CursorModelRejection::ModelUnavailable(error) = rejected(message, "ConfigurationError")
        else {
            panic!("not a model rejection");
        };
        assert_eq!(error.model, "gpt-x");
        assert!(
            error
                .to_string()
                .starts_with("Cursor cannot run the model \"gpt-x\".")
        );
        for other in [
            rejected("Other failure", "ConfigurationError"),
            rejected(message, "AuthenticationError"),
        ] {
            assert!(matches!(other, CursorModelRejection::Runner(_)));
        }
    }
}

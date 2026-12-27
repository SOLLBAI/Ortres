#![allow(dead_code)]

//! Port of `packages/provider-acp/src/server/adapter.ts` lines 1112–1442.

use std::collections::HashMap;

use ortres_shared::js_text::js_trim;
use ortres_shared::node_runtime::{SelfInvocation, self_invocation_args};
use serde_json::{Map, Value, json};

use crate::provider_adapter_error::ProviderAdapterV2Error;
use crate::provider_core::server_library_assets::LibraryMcpServer;
use crate::server_client_policy::unknown_record;
use crate::server_mcp_session::{MCP_TOOL_EXPOSURE_HEADER, McpProviderSessionConfig};
use crate::tool_output::mcp_tool_result_output;

/// `AcpMcpContext`; the servers are `McpServer` values.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AcpMcpContext {
    pub servers: Vec<Value>,
    pub acp_servers: Vec<Value>,
    pub http_servers: Vec<Value>,
    pub process_environment: Option<HashMap<String, String>>,
    pub endpoint: Option<String>,
    pub authorization: Option<String>,
}

// A GUI-subsystem executable (packaged Windows desktop) does not hold the console, so PowerShell
// neither waits for it nor captures its output or exit code; cmd.exe running a batch file does.
// cmd.exe decodes batch files with the console code page, so paths come from the (UTF-16)
// environment.
pub const ACP_MCP_CALL_LAUNCHER: &str = concat!(
    "@echo off\r\n",
    "setlocal EnableExtensions DisableDelayedExpansion\r\n",
    "set \"ELECTRON_RUN_AS_NODE=1\"\r\n",
    "if not defined T3_ACP_MCP_ENTRYPOINT goto packaged\r\n",
    "\"%T3_ACP_MCP_NODE%\" \"%T3_ACP_MCP_ENTRYPOINT%\" acp-mcp-call %*\r\n",
    "exit /b %errorlevel%\r\n",
    ":packaged\r\n",
    "\"%T3_ACP_MCP_NODE%\" acp-mcp-call %*\r\n",
);

/// `writeAcpMcpCallLauncher`; `is_windows` is `HostProcess.isWindows`.
pub async fn write_acp_mcp_call_launcher(state_dir: &str, is_windows: bool) -> Option<String> {
    if !is_windows {
        return None;
    }
    let dir = format!("{state_dir}\\acp");
    let launcher_path = format!("{dir}\\acp-mcp-call.cmd");
    let written = async {
        tokio::fs::create_dir_all(&dir).await?;
        tokio::fs::write(&launcher_path, ACP_MCP_CALL_LAUNCHER).await
    }
    .await;
    match written {
        Ok(()) => Some(launcher_path),
        Err(error) => {
            eprintln!("Could not write the ACP terminal tool launcher. {error}");
            None
        }
    }
}

fn name_value(entries: impl IntoIterator<Item = (String, String)>) -> Vec<Value> {
    entries
        .into_iter()
        .map(|(name, value)| json!({"name": name, "value": value}))
        .collect()
}

pub struct AcpLibraryMcpServers {
    pub stdio: Vec<Value>,
    pub http: Vec<Value>,
}

/// `libraryAcpMcpServers`.
pub fn library_acp_mcp_servers(servers: &[LibraryMcpServer]) -> AcpLibraryMcpServers {
    let mut stdio = Vec::new();
    let mut http = Vec::new();
    for server in servers {
        // The app's own server owns this name; a library entry cannot replace it.
        if server.name == "t3-code" {
            continue;
        }
        if server.transport == "stdio" {
            let Some(command) = &server.command else {
                continue;
            };
            stdio.push(json!({
                "name": server.name,
                "command": command,
                "args": server.args,
                "env": name_value(server.env.clone().unwrap_or_default()),
            }));
        } else if let Some(url) = &server.url {
            http.push(json!({
                "type": server.transport,
                "name": server.name,
                "url": url,
                "headers": name_value(server.headers.clone().unwrap_or_default()),
            }));
        }
    }
    AcpLibraryMcpServers { stdio, http }
}

/// `acpMcpContext`.
#[allow(clippy::too_many_arguments)]
pub fn acp_mcp_context(
    session: Option<&McpProviderSessionConfig>,
    this: &SelfInvocation,
    mcp_over_http: Option<bool>,
    defer_mcp_tools: Option<bool>,
    call_launcher: Option<&str>,
    shared_process: bool,
    native_bridge: Option<&str>,
    library_servers: &[LibraryMcpServer],
) -> AcpMcpContext {
    let library = library_acp_mcp_servers(library_servers);
    let Some(session) = session else {
        return AcpMcpContext {
            servers: library.stdio,
            http_servers: library.http,
            ..AcpMcpContext::default()
        };
    };
    let bridge_env = [
        json!({"name": "T3_ACP_MCP_ENDPOINT", "value": session.endpoint}),
        json!({"name": "T3_ACP_MCP_AUTHORIZATION", "value": session.authorization_header}),
    ];
    // codex-acp 1.2.0 and pi-acp drop injected HTTP servers, so HTTP is opt-in per flavor.
    let bridge = match native_bridge {
        None => {
            let mut env = vec![json!({"name": "ELECTRON_RUN_AS_NODE", "value": "1"})];
            env.extend(bridge_env);
            json!({
                "name": "t3-code",
                "command": this.command,
                "args": self_invocation_args(this, &["acp-mcp-bridge".to_owned()]),
                "env": env,
            })
        }
        Some(native_bridge) => json!({
            "name": "t3-code",
            "command": native_bridge,
            "args": [],
            "env": bridge_env,
        }),
    };
    let mut servers = vec![bridge];
    servers.extend(library.stdio);
    // A connection shared by several sessions routes `mcp/connect` to the thread's bridge by id.
    let server_id = if shared_process {
        format!("t3-code:{}", session.thread_id)
    } else {
        "t3-code".to_owned()
    };
    let mut http_servers = Vec::new();
    if mcp_over_http == Some(true) {
        let mut headers =
            vec![json!({"name": "Authorization", "value": session.authorization_header})];
        if defer_mcp_tools == Some(true) {
            headers.push(json!({"name": MCP_TOOL_EXPOSURE_HEADER, "value": "deferred"}));
        }
        http_servers.push(json!({
            "type": "http",
            "name": "t3-code",
            "url": session.endpoint,
            "headers": headers,
        }));
    }
    http_servers.extend(library.http);
    // The thread id every process the agent starts inherits, so a tool run from its shell can
    // find its Ortres thread. Claude and Codex sessions set the same variable.
    let mut environment: HashMap<String, String> = [
        ("ORTRES_THREAD_ID", &session.thread_id),
        ("T3_ACP_MCP_ENDPOINT", &session.endpoint),
        ("T3_ACP_MCP_AUTHORIZATION", &session.authorization_header),
        ("T3_ACP_MCP_NODE", &this.command),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_owned(), value.clone()))
    .collect();
    if let Some(entrypoint) = &this.entrypoint {
        environment.insert("T3_ACP_MCP_ENTRYPOINT".to_owned(), entrypoint.clone());
    }
    if let Some(call_launcher) = call_launcher {
        environment.insert("T3_ACP_MCP_CALL".to_owned(), call_launcher.to_owned());
    }
    AcpMcpContext {
        servers,
        acp_servers: vec![json!({"type": "acp", "name": "t3-code", "serverId": server_id})],
        http_servers,
        process_environment: Some(environment),
        endpoint: Some(session.endpoint.clone()),
        authorization: Some(session.authorization_header.clone()),
    }
}

pub struct AcpMcpActivation {
    pub mcp_servers: Vec<Value>,
    pub acp_mcp_servers: Vec<Value>,
    pub http_mcp_servers: Vec<Value>,
}

/// `acpMcpActivation`.
pub fn acp_mcp_activation(context: &AcpMcpContext) -> AcpMcpActivation {
    AcpMcpActivation {
        mcp_servers: context.servers.clone(),
        acp_mcp_servers: context.acp_servers.clone(),
        http_mcp_servers: context.http_servers.clone(),
    }
}

/// `nativeThreadId`; `thread` is an `OrchestrationV2ProviderThread`.
pub fn native_thread_id(driver: &str, thread: &Value) -> Result<String, ProviderAdapterV2Error> {
    let id = thread
        .get("nativeThreadRef")
        .and_then(|reference| reference.get("nativeId"))
        .and_then(Value::as_str)
        .filter(|id| !js_trim(id).is_empty());
    match id {
        Some(id) => Ok(id.to_owned()),
        None => Err(ProviderAdapterV2Error::Protocol {
            driver: driver.to_owned(),
            detail: format!(
                "Provider thread {} is missing its ACP session id",
                thread.get("id").and_then(Value::as_str).unwrap_or_default()
            ),
            reason: None,
            payload: None,
            cause: None,
        }),
    }
}

pub struct AcpProviderThreadInput<'a> {
    pub driver: &'a str,
    pub provider_instance_id: &'a str,
    pub app_thread_id: Value,
    pub provider_session_id: Value,
    pub native_thread_id: &'a str,
    pub owner_node_id: Option<&'a str>,
    pub forked_from: Option<Value>,
    pub item_identity_version: Option<u8>,
    pub now: &'a str,
}

/// `makeProviderThread`; `derive_provider_thread` is `idAllocator.derive.providerThread` with
/// `(driver, providerInstanceId, nativeThreadId)`.
pub fn make_provider_thread(
    input: AcpProviderThreadInput<'_>,
    derive_provider_thread: impl FnOnce(&str, &str, &str) -> String,
) -> Value {
    let id = derive_provider_thread(
        input.driver,
        input.provider_instance_id,
        input.native_thread_id,
    );
    json!({
        "id": id,
        "driver": input.driver,
        "providerInstanceId": input.provider_instance_id,
        "providerSessionId": input.provider_session_id,
        "appThreadId": input.app_thread_id,
        "ownerNodeId": input.owner_node_id,
        "nativeThreadRef": {
            "driver": input.driver,
            "nativeId": input.native_thread_id,
            "strength": "strong",
        },
        "nativeConversationHeadRef": null,
        "status": "idle",
        "firstRunOrdinal": null,
        "lastRunOrdinal": null,
        "handoffIds": [],
        "forkedFrom": input.forked_from,
        "contextUsage": null,
        "nativeMetadata": input
            .item_identity_version
            .map(|version| json!({"itemIdentityVersion": version})),
        "createdAt": input.now,
        "updatedAt": input.now,
    })
}

/// Stop reasons where the agent ended without finishing. ACP asks clients to show refusals.
pub fn acp_unfinished_stop_message(stop_reason: Option<&str>) -> Option<&'static str> {
    match stop_reason? {
        // `refusal` is also how ACP reports a provider content filter, not only an agent
        // choosing no.
        "refusal" => {
            Some("The provider blocked or refused this reply. Try again or switch the model.")
        }
        "max_tokens" => Some("The agent stopped because its reply reached the output token limit."),
        "max_turn_requests" => {
            Some("The agent stopped because it reached its request limit for this turn.")
        }
        _ => None,
    }
}

/// `appendToolContentText`.
pub fn append_tool_content_text(content: Option<&Value>, text: &str) -> Vec<Value> {
    let mut next = content
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let merged = next.last().and_then(|last| {
        let record = unknown_record(last)?;
        let content = unknown_record(record.get("content")?)?;
        if record.get("type")? != "content" || content.get("type")? != "text" {
            return None;
        }
        let previous = content.get("text")?.as_str()?;
        let mut content: Map<String, Value> = content.clone();
        content.insert(
            "text".to_owned(),
            Value::String(format!("{previous}{text}")),
        );
        let mut record = record.clone();
        record.insert("content".to_owned(), Value::Object(content));
        Some(Value::Object(record))
    });
    match (merged, next.last_mut()) {
        (Some(merged), Some(last)) => *last = merged,
        _ => next.push(json!({"type": "content", "content": {"type": "text", "text": text}})),
    }
    next
}

/// `acpMcpToolCallOutput`; `None` is a TS `undefined`.
pub fn acp_mcp_tool_call_output(raw_output: Option<&Value>) -> Option<Value> {
    let Some(record) = raw_output.and_then(unknown_record) else {
        return raw_output.cloned();
    };
    if !record.contains_key("result") && !record.contains_key("error") {
        return raw_output.cloned();
    }
    let result_output = record
        .get("result")
        .and_then(unknown_record)
        .and_then(|result| {
            mcp_tool_result_output(result.get("content"), result.get("structuredContent"))
        });
    let error_message = record
        .get("error")
        .and_then(unknown_record)
        .and_then(|error| error.get("message"))
        .and_then(Value::as_str);
    let Some(error_message) = error_message else {
        return result_output
            .filter(|output| !output.is_null())
            .or_else(|| raw_output.cloned());
    };
    Some(match result_output {
        None => json!({"error": error_message}),
        Some(result) => json!({"error": error_message, "result": result}),
    })
}

/// `nonEmptyText`.
pub fn non_empty_text(value: Option<&Value>, fallback: &str) -> String {
    value
        .and_then(Value::as_str)
        .map(js_trim)
        .filter(|text| !text.is_empty())
        .unwrap_or(fallback)
        .to_owned()
}

/// `decodeByteText`.
pub fn decode_byte_text(value: &Value) -> Option<String> {
    let entries = value.as_array().filter(|entries| !entries.is_empty())?;
    let bytes = entries
        .iter()
        .map(|entry| {
            let number = entry.as_f64().filter(|number| number.fract() == 0.0)?;
            // `Uint8Array.from` keeps the value modulo 256.
            Some(number.rem_euclid(256.0) as u8)
        })
        .collect::<Option<Vec<u8>>>()?;
    let decoded = String::from_utf8_lossy(&bytes);
    // `TextDecoder` drops a leading byte order mark.
    let text = decoded.strip_prefix('\u{feff}').unwrap_or(&decoded);
    (!text.is_empty()).then(|| text.to_owned())
}

/// `textFromUnknown`.
pub fn text_from_unknown(value: &Value) -> Option<String> {
    if let Value::String(text) = value {
        return Some(text.clone());
    }
    if let Some(text) = decode_byte_text(value) {
        return Some(text);
    }
    if let Value::Array(entries) = value {
        let parts: Vec<String> = entries
            .iter()
            .filter_map(text_from_unknown)
            .filter(|text| !text.is_empty())
            .collect();
        return (!parts.is_empty()).then(|| parts.join("\n"));
    }
    let record = unknown_record(value)?;
    for key in [
        "output_for_prompt",
        "stdout",
        "stderr",
        "output",
        "combinedOutput",
        "combined_output",
        "content",
        "text",
        "message",
    ] {
        let Some(direct) = record.get(key) else {
            continue;
        };
        if let Some(text) = text_from_unknown(direct).filter(|text| !text.is_empty()) {
            return Some(text);
        }
    }
    let nested = |key: &str| record.get(key).filter(|value| value.is_object());
    text_from_unknown(nested("Result").or_else(|| nested("result"))?)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn session() -> McpProviderSessionConfig {
        McpProviderSessionConfig {
            environment_id: "env".to_owned(),
            thread_id: "thread-a".to_owned(),
            provider_session_id: "session".to_owned(),
            provider_instance_id: "instance".to_owned(),
            project_id: None,
            agent_profile_id: None,
            endpoint: "http://127.0.0.1:1/mcp".to_owned(),
            authorization_header: "Bearer test".to_owned(),
            browser_tools_available: false,
            capabilities: None,
            agent_device_environment: None,
            inference_gateway: None,
            has_pending_wake: None,
        }
    }

    fn this() -> SelfInvocation {
        SelfInvocation {
            command: "/opt/m3/m3-code".to_owned(),
            entrypoint: Some("/opt/m3/bin.mjs".to_owned()),
        }
    }

    fn context(
        session: &McpProviderSessionConfig,
        shared: bool,
        native_bridge: Option<&str>,
    ) -> AcpMcpContext {
        acp_mcp_context(
            Some(session),
            &this(),
            Some(false),
            Some(false),
            None,
            shared,
            native_bridge,
            &[],
        )
    }

    #[test]
    fn gives_each_thread_its_own_server_id_on_a_shared_process() {
        let mut other = session();
        other.thread_id = "thread-b".to_owned();
        let server_id = |session: &McpProviderSessionConfig| {
            context(session, true, None).acp_servers[0]["serverId"].clone()
        };
        assert!(server_id(&session()).is_string());
        assert!(server_id(&session()) != server_id(&other));
    }

    #[test]
    fn spawns_the_native_binary_without_the_node_runtime_when_one_is_found() {
        let context = context(&session(), false, Some("/opt/m3/t3-acp-mcp-bridge"));
        assert_eq!(
            context.servers[0],
            json!({
                "name": "t3-code",
                "command": "/opt/m3/t3-acp-mcp-bridge",
                "args": [],
                "env": [
                    {"name": "T3_ACP_MCP_ENDPOINT", "value": "http://127.0.0.1:1/mcp"},
                    {"name": "T3_ACP_MCP_AUTHORIZATION", "value": "Bearer test"},
                ],
            })
        );
    }

    #[test]
    fn falls_back_to_the_node_acp_mcp_bridge_subcommand() {
        let context = context(&session(), false, None);
        let server = &context.servers[0];
        assert_eq!(server["command"], "/opt/m3/m3-code");
        assert_eq!(server["args"], json!(["/opt/m3/bin.mjs", "acp-mcp-bridge"]));
        assert_eq!(server["env"].as_array().map(Vec::len), Some(3));
        assert_eq!(
            server["env"][0],
            json!({"name": "ELECTRON_RUN_AS_NODE", "value": "1"})
        );
    }

    #[test]
    fn keeps_library_servers_but_not_one_named_like_the_apps() {
        let server = |name: &str, transport: &str| LibraryMcpServer {
            name: name.to_owned(),
            transport: transport.to_owned(),
            command: (transport == "stdio").then(|| "run".to_owned()),
            args: vec!["a".to_owned()],
            env: None,
            url: (transport != "stdio").then(|| "https://example.test/mcp".to_owned()),
            headers: None,
        };
        let servers = [
            server("t3-code", "stdio"),
            server("local", "stdio"),
            server("remote", "sse"),
        ];
        let context = acp_mcp_context(None, &this(), None, None, None, false, None, &servers);
        assert_eq!(
            context.servers,
            vec![json!({"name": "local", "command": "run", "args": ["a"], "env": []})]
        );
        assert_eq!(context.acp_servers, Vec::<Value>::new());
        assert_eq!(
            context.http_servers,
            vec![json!({
                "type": "sse", "name": "remote", "url": "https://example.test/mcp", "headers": [],
            })]
        );
        assert_eq!(context.process_environment, None);
    }

    #[test]
    fn names_each_unfinished_stop_reason() {
        assert_eq!(
            acp_unfinished_stop_message(Some("refusal")),
            Some("The provider blocked or refused this reply. Try again or switch the model.")
        );
        assert_eq!(
            acp_unfinished_stop_message(Some("max_tokens")),
            Some("The agent stopped because its reply reached the output token limit.")
        );
        assert_eq!(
            acp_unfinished_stop_message(Some("max_turn_requests")),
            Some("The agent stopped because it reached its request limit for this turn.")
        );
        assert_eq!(acp_unfinished_stop_message(Some("end_turn")), None);
        assert_eq!(acp_unfinished_stop_message(None), None);
    }

    #[tokio::test]
    async fn writes_the_launcher_only_on_windows() {
        let temp = tempfile::tempdir().unwrap();
        let state = temp.path().join("state");
        let state = state.to_str().unwrap();
        assert_eq!(write_acp_mcp_call_launcher(state, false).await, None);
        let path = write_acp_mcp_call_launcher(state, true).await.unwrap();
        assert_eq!(path, format!("{state}\\acp\\acp-mcp-call.cmd"));
        assert_eq!(
            tokio::fs::read_to_string(&path).await.unwrap(),
            ACP_MCP_CALL_LAUNCHER
        );
        assert!(ACP_MCP_CALL_LAUNCHER.ends_with("acp-mcp-call %*\r\n"));
    }

    #[test]
    fn requires_a_native_thread_id_and_builds_provider_threads() {
        let thread = make_provider_thread(
            AcpProviderThreadInput {
                driver: "kiro",
                provider_instance_id: "i",
                app_thread_id: json!("t"),
                provider_session_id: Value::Null,
                native_thread_id: "n",
                owner_node_id: None,
                forked_from: None,
                item_identity_version: Some(2),
                now: "2026-01-01T00:00:00.000Z",
            },
            |driver, instance, native| format!("{driver}/{instance}/{native}"),
        );
        assert_eq!(thread["id"], "kiro/i/n");
        assert_eq!(thread["nativeMetadata"], json!({"itemIdentityVersion": 2}));
        assert_eq!(native_thread_id("kiro", &thread).unwrap(), "n");
        let error = native_thread_id("kiro", &json!({"id": "p", "nativeThreadRef": null}));
        assert!(matches!(
            error,
            Err(ProviderAdapterV2Error::Protocol { detail, .. })
                if detail == "Provider thread p is missing its ACP session id"
        ));
    }

    #[test]
    fn appends_tool_text_to_a_trailing_text_block() {
        let first = append_tool_content_text(None, "a");
        let second = append_tool_content_text(Some(&Value::Array(first)), "b");
        assert_eq!(
            second,
            vec![json!({"type": "content", "content": {"type": "text", "text": "ab"}})]
        );
        let other = json!([{"type": "diff"}]);
        assert_eq!(append_tool_content_text(Some(&other), "c").len(), 2);
    }

    #[test]
    fn unwraps_mcp_tool_call_output() {
        let plain = json!({"stdout": "x"});
        assert_eq!(acp_mcp_tool_call_output(Some(&plain)), Some(plain.clone()));
        let wrapped = json!({"result": {"structuredContent": {"a": 1}}, "error": null});
        assert_eq!(
            acp_mcp_tool_call_output(Some(&wrapped)),
            Some(json!({"a": 1}))
        );
        let failed = json!({"result": {"content": [1]}, "error": {"message": "boom"}});
        assert_eq!(
            acp_mcp_tool_call_output(Some(&failed)),
            Some(json!({"error": "boom", "result": [1]}))
        );
        let bare = json!({"error": {"message": "boom"}});
        assert_eq!(
            acp_mcp_tool_call_output(Some(&bare)),
            Some(json!({"error": "boom"}))
        );
    }

    #[test]
    fn reads_text_from_bytes_arrays_and_records() {
        assert_eq!(decode_byte_text(&json!([104, 105])), Some("hi".to_owned()));
        assert_eq!(decode_byte_text(&json!([1.5])), None);
        assert_eq!(decode_byte_text(&json!([])), None);
        assert_eq!(
            text_from_unknown(&json!(["a", "", {"stderr": "b"}])),
            Some("a\nb".to_owned())
        );
        assert_eq!(
            text_from_unknown(&json!({"stdout": "", "Result": {"output": [104]}})),
            Some("h".to_owned())
        );
        assert_eq!(text_from_unknown(&json!({"other": "x"})), None);
        assert_eq!(non_empty_text(Some(&json!("  a ")), "f"), "a");
        assert_eq!(non_empty_text(Some(&json!("  ")), "f"), "f");
    }
}

//! MCP apps: the documents of finished tool calls (`captureClaudeMcpApp`), and what an app asks
//! its server for (`mcpApps` in `ClaudeAdapterV2.ts`). App requests never start a CLI; they reuse
//! the live process that ran the tool.

use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_provider::claude_query_runner_session::{
    ClaudeAgentSdkQueryRunnerError, ClaudePermissionRule, ClaudePermissionRuleBehavior,
};
use ortres_provider::claude_session_runtime::ClaudeMcpToolResult;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2McpApps, ProviderAdapterV2McpCallToolInput,
    ProviderAdapterV2McpCallToolResult, ProviderAdapterV2McpListToolsInput,
    ProviderAdapterV2McpReadResourceInput, ProviderAdapterV2McpResourceContents,
    ProviderAdapterV2McpTool,
};
use ortres_store::tool_output_attachments::{
    claude_mcp_tool_name, claude_mcp_tool_name_part, claude_mcp_tool_prefix,
};
use serde_json::{Map, Value, json};

use super::protocol;
use super::query::{LiveQuery, driver};
use super::selection::to_json;
use super::session::{Cause, SessionInner};
use crate::mcp_apps::mcp_app_snapshot::snapshot_mcp_app;

/// Without these, tools carry no `_meta.ui` and a model-shaped result would reach the app.
const APP_CAPABILITIES: [&str; 3] = [
    "mcp_tool_ui_meta_v1",
    "mcp_read_resource_v1",
    "mcp_call_result_not_for_model_v1",
];
/// A slow read delays the session's stream, and only this long.
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_RESOURCE_URI_LENGTH: usize = 4096;

type AdapterResult<T> = Result<T, ProviderAdapterV2Error>;

fn supports_mcp_apps(live: &LiveQuery) -> bool {
    APP_CAPABILITIES
        .iter()
        .all(|capability| live.has_capability(capability))
}

fn server_name(status: &Value) -> &str {
    status["name"].as_str().unwrap_or_default()
}

fn tools(status: &Value) -> impl Iterator<Item = &Value> {
    status["tools"].as_array().into_iter().flatten()
}

fn tool_name(tool: &Value) -> &str {
    tool["name"].as_str().unwrap_or_default()
}

/// Claude Code routes `mcp__a__b__tool` to server `a` even when `a__b` is connected, so either
/// prefix is ambiguous.
fn server_prefix_overlaps(statuses: &[Value], server: &str) -> bool {
    let prefix = claude_mcp_tool_prefix(server);
    statuses
        .iter()
        .map(server_name)
        .filter(|name| *name != server)
        .any(|name| {
            let other = claude_mcp_tool_prefix(name);
            other.starts_with(&prefix) || prefix.starts_with(&other)
        })
}

/// The one connected server and tool Claude gives this name.
fn find_mcp_tool<'a>(statuses: &'a [Value], name: &str) -> Option<(&'a str, &'a Value)> {
    let mut matches = statuses
        .iter()
        .filter(|status| status["status"] == "connected")
        .flat_map(|status| {
            let server = server_name(status);
            let part = name.strip_prefix(&claude_mcp_tool_prefix(server));
            tools(status)
                .filter(move |tool| {
                    part == Some(claude_mcp_tool_name_part(tool_name(tool)).as_str())
                })
                .map(move |tool| (server, tool))
        });
    let found = matches.next()?;
    (matches.next().is_none() && !server_prefix_overlaps(statuses, found.0)).then_some(found)
}

/// `mcpAppToolResourceUri`.
fn app_resource_uri(meta: &Value) -> Option<&str> {
    let uri = match &meta["ui"]["resourceUri"] {
        Value::Null => &meta["ui/resourceUri"],
        uri => uri,
    };
    uri.as_str().filter(|uri| {
        uri.starts_with("ui://") && uri.encode_utf16().count() <= MAX_RESOURCE_URI_LENGTH
    })
}

/// Broader than Claude's matcher: Claude also matches rules against server aliases we cannot
/// list, and an alias may contain `__`, so any `mcp__` rule or wildcard may cover any MCP tool. A
/// false match only refuses a card's call, or asks first.
fn rules_may_cover_mcp_tools(
    rules: &[ClaudePermissionRule],
    behaviors: &[ClaudePermissionRuleBehavior],
) -> bool {
    rules.iter().any(|entry| {
        let name = entry
            .rule
            .split_once('(')
            .map_or(entry.rule.as_str(), |(name, _)| name);
        behaviors.contains(&entry.behavior)
            && entry.not_in_effect != Some(true)
            && (name.starts_with("mcp__") || name.contains('*'))
    })
}

/// Claude names annotations `readOnly`, `destructive` and `openWorld`; apps expect MCP's `*Hint`
/// names. Card calls skip Claude's permission check, so `readOnlyHint`, which skips our prompt,
/// needs readable rules (`None` when not) with no ask or deny rule that may cover the tool.
fn tool_for_apps(tool: &Value, rules: Option<&[ClaudePermissionRule]>) -> ProviderAdapterV2McpTool {
    let reported = &tool["annotations"];
    let unprompted = rules.is_some_and(|rules| {
        !rules_may_cover_mcp_tools(
            rules,
            &[
                ClaudePermissionRuleBehavior::Ask,
                ClaudePermissionRuleBehavior::Deny,
            ],
        )
    });
    let mut annotations = Map::new();
    for (name, hint) in [
        ("readOnly", "readOnlyHint"),
        ("destructive", "destructiveHint"),
        ("openWorld", "openWorldHint"),
    ] {
        let Some(value) = reported.get(name) else {
            continue;
        };
        if name == "readOnly" && *value == Value::Bool(true) && !unprompted {
            continue;
        }
        annotations.insert(hint.to_owned(), value.clone());
    }
    ProviderAdapterV2McpTool {
        name: tool_name(tool).to_owned(),
        // The CLI reports no input schemas; apps require one.
        input_schema: json!({ "type": "object" }),
        _meta: tool.get("_meta").cloned(),
        annotations: Some(Value::Object(annotations)),
        rest: tool
            .get("description")
            .map(|description| ("description".to_owned(), description.clone()))
            .into_iter()
            .collect(),
    }
}

/// A model turn's `tool_use_result` flattens text `content` to a string; app calls return MCP's
/// raw `CallToolResult`.
fn call_tool_result(value: Option<&Value>) -> ProviderAdapterV2McpCallToolResult {
    let record = value.and_then(Value::as_object);
    let content = match record {
        Some(record) => record.get("content"),
        None => value,
    };
    let field = |name: &str| record.and_then(|record| record.get(name)).cloned();
    ProviderAdapterV2McpCallToolResult {
        content: match content {
            Some(Value::String(text)) => vec![json!({ "type": "text", "text": text })],
            Some(Value::Array(content)) => content.clone(),
            _ => Vec::new(),
        },
        structured_content: field("structuredContent"),
        is_error: (field("isError") == Some(Value::Bool(true))).then_some(true),
        _meta: field("_meta"),
    }
}

fn failed(
    detail: impl Into<String>,
    cause: ClaudeAgentSdkQueryRunnerError,
) -> ProviderAdapterV2Error {
    ProviderAdapterV2Error::Protocol {
        driver: driver(),
        detail: detail.into(),
        reason: None,
        payload: None,
        cause: Cause::from(cause).boxed(),
    }
}

impl SessionInner {
    /// Reads the documents of the apps this frame's tool results show, before the frame is
    /// handled. A plain tool row is the fallback.
    pub(super) async fn capture_mcp_apps(&self, live: &Arc<LiveQuery>, message: &Value) {
        if message["type"] != "user" || !supports_mcp_apps(live) {
            return;
        }
        for call in self.with_runtime(|runtime| runtime.finished_mcp_tools(message)) {
            let captured = tokio::time::timeout(CAPTURE_TIMEOUT, self.capture(live, &call)).await;
            let error = match captured {
                Ok(Ok(Some(output))) => {
                    self.with_runtime(|runtime| runtime.show_mcp_app(&call.tool_use_id, output));
                    continue;
                }
                Ok(Ok(None)) => continue,
                Ok(Err(error)) => error,
                Err(elapsed) => elapsed.to_string(),
            };
            tracing::warn!(%error, "Failed to capture an MCP app; showing a plain tool row.");
        }
    }

    async fn capture(
        &self,
        live: &LiveQuery,
        call: &ClaudeMcpToolResult,
    ) -> Result<Option<Value>, String> {
        let statuses = live
            .query
            .mcp_server_status()
            .await
            .map_err(|error| error.to_string())?;
        let Some((server, tool)) = find_mcp_tool(&statuses, &call.tool_name) else {
            return Ok(None);
        };
        let Some(uri) = app_resource_uri(&tool["_meta"]) else {
            return Ok(None);
        };
        let resource = live
            .query
            .read_mcp_resource(server, uri)
            .await
            .map_err(|error| error.to_string())?;
        let contents = resource["contents"]
            .as_array()
            .ok_or("The MCP resource has no contents.")?;
        let reference = snapshot_mcp_app(
            &self.state.input.attachments_dir,
            &live.served_thread(),
            server,
            tool_name(tool),
            uri,
            contents,
        )
        .await
        .map_err(|error| error.to_string())?;
        Ok(reference.map(|reference| {
            json!({
                "t3McpApp": reference,
                "result": to_json(&call_tool_result(call.output.as_ref())),
            })
        }))
    }

    /// The process an app's server runs in, and its servers. Servers can connect after the
    /// capture, and a forged app reference can name a colliding server.
    async fn mcp_app_servers(
        &self,
        provider_thread: &Value,
        server: &str,
    ) -> AdapterResult<(Arc<LiveQuery>, Vec<Value>)> {
        let live = self
            .live_for(provider_thread)
            .ok_or_else(|| ProviderAdapterV2Error::SessionStopped { driver: driver() })?;
        if !supports_mcp_apps(&live) {
            return Err(*protocol("This Claude process does not support MCP Apps."));
        }
        let statuses = live
            .query
            .mcp_server_status()
            .await
            .map_err(|error| failed("Failed to list Claude MCP tools.", error))?;
        if server_prefix_overlaps(&statuses, server) {
            return Err(*protocol(
                "Another MCP server's tool names overlap this app's server.",
            ));
        }
        Ok((live, statuses))
    }

    async fn call_mcp_tool(
        &self,
        call: &ProviderAdapterV2McpCallToolInput,
    ) -> AdapterResult<ProviderAdapterV2McpCallToolResult> {
        let (live, statuses) = self
            .mcp_app_servers(&call.provider_thread, &call.server)
            .await?;
        let tool = claude_mcp_tool_name(&call.server, &call.tool);
        // `refresh.weather` and `refresh_weather` reach Claude as one name, so the checked tool
        // may not be the one run.
        let same_name = statuses
            .iter()
            .find(|status| server_name(status) == call.server)
            .into_iter()
            .flat_map(tools)
            .filter(|candidate| claude_mcp_tool_name(&call.server, tool_name(candidate)) == tool)
            .count();
        if same_name > 1 {
            return Err(*protocol(
                "Another tool on this MCP server has the same Claude tool name.",
            ));
        }
        // An app's call skips Claude's permission check, so its deny rules are applied here.
        let rules = live.query.list_permission_rules().await.map_err(|error| {
            let detail =
                format!("Claude's permission rules could not be read, so {tool} was not called.");
            failed(detail, error)
        })?;
        if rules_may_cover_mcp_tools(&rules, &[ClaudePermissionRuleBehavior::Deny]) {
            return Err(*protocol(format!(
                "A Claude deny rule may cover {tool}, so it was not called."
            )));
        }
        let arguments = call.arguments.as_object().cloned().unwrap_or_default();
        let result = live
            .query
            .call_mcp_tool(&tool, &arguments)
            .await
            .map_err(|error| failed("Claude MCP tool call failed.", error))?;
        Ok(call_tool_result(Some(&result)))
    }
}

/// `mcpApps` of a session.
pub(super) struct McpApps(pub Arc<SessionInner>);

impl ProviderAdapterV2McpApps for McpApps {
    fn list_tools(
        &self,
        input: ProviderAdapterV2McpListToolsInput,
    ) -> BoxFuture<'static, AdapterResult<Vec<ProviderAdapterV2McpTool>>> {
        let session = Arc::clone(&self.0);
        async move {
            let (live, statuses) = session
                .mcp_app_servers(&input.provider_thread, &input.server)
                .await?;
            let rules = live.query.list_permission_rules().await.ok();
            Ok(statuses
                .iter()
                .find(|status| server_name(status) == input.server)
                .into_iter()
                .flat_map(tools)
                .map(|tool| tool_for_apps(tool, rules.as_deref()))
                .collect())
        }
        .boxed()
    }

    fn call_tool(
        &self,
        input: ProviderAdapterV2McpCallToolInput,
    ) -> BoxFuture<'static, AdapterResult<ProviderAdapterV2McpCallToolResult>> {
        let session = Arc::clone(&self.0);
        async move { session.call_mcp_tool(&input).await }.boxed()
    }

    fn read_resource(
        &self,
        input: ProviderAdapterV2McpReadResourceInput,
    ) -> BoxFuture<'static, AdapterResult<ProviderAdapterV2McpResourceContents>> {
        let session = Arc::clone(&self.0);
        async move {
            let (live, _) = session
                .mcp_app_servers(&input.provider_thread, &input.server)
                .await?;
            let resource = live
                .query
                .read_mcp_resource(&input.server, &input.uri)
                .await
                .map_err(|error| failed("Claude MCP resource read failed.", error))?;
            serde_json::from_value(resource)
                .map_err(|_| *protocol("Claude MCP resource read failed."))
        }
        .boxed()
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
#[path = "mcp_apps_tests.rs"]
mod tests;

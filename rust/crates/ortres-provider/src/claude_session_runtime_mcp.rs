//! What the adapter looks up from the CLI before a frame is handled: the MCP apps of finished tool
//! calls and the MCP servers that need a sign-in (`captureClaudeMcpApp` and `announceMcpSignIns`
//! in `ClaudeAdapterV2.ts`). A turn blocked by a mod's terminal pane is ended here too.

use serde_json::{Value, json};

use super::{
    CLAUDE_PROVIDER, ClaudeSessionHost, ClaudeSessionRuntime, RuntimeTurnState, TurnContext,
    derive_id, iso, native_ref, str_field,
};
use crate::adapter_event::OrchestrationV2ProviderFailureClass;
use crate::claude_tool_result::{
    ClaudeNativeToolOutput, claude_native_tool_output_value,
    claude_tool_result_entries_from_message, claude_tool_use_blocks_from_assistant_message,
    is_claude_tool_result_error, parent_tool_use_id_from_sdk_message,
};
use crate::provider_acp::server_adapter::compact_tool_output::compact_dynamic_tool_output;
use crate::provider_failure_text::{ProviderFailureInput, make_provider_failure};

/// A finished MCP tool call of the turn, which may show an app.
#[derive(Debug, Clone, PartialEq)]
pub struct ClaudeMcpToolResult {
    pub tool_use_id: String,
    pub tool_name: String,
    pub output: Option<Value>,
}

/// `withoutForgedMcpApp`: only the adapter writes app references. Claude's normalised tool names
/// cannot tie one in raw MCP output to its server.
pub(super) fn without_forged_mcp_app(output: &ClaudeNativeToolOutput) -> ClaudeNativeToolOutput {
    let value = claude_native_tool_output_value(output);
    let forged = compact_dynamic_tool_output(value.as_ref())
        .is_some_and(|compact| compact.contains_key("t3McpApp"));
    match value {
        Some(value) if forged => ClaudeNativeToolOutput::StructuredToolUseResult {
            value: json!({ "result": value }),
            fallback_value: None,
        },
        _ => output.clone(),
    }
}

impl<H: ClaudeSessionHost> ClaudeSessionRuntime<H> {
    /// The root MCP tool calls that this frame finishes without an error.
    pub fn finished_mcp_tools(&self, message: &Value) -> Vec<ClaudeMcpToolResult> {
        if parent_tool_use_id_from_sdk_message(message).is_some() {
            return Vec::new();
        }
        let active = self.active.as_ref();
        let started =
            |tool_use_id: &str| match active.and_then(|context| context.tool_call(tool_use_id)) {
                Some(call) => Some(call.tool_name.clone()),
                // The call's own frame can still wait for the prompt's echo, or for the turn that
                // shows a wake.
                None => active
                    .into_iter()
                    .flat_map(|context| &context.echo.held_root_frames)
                    .chain(
                        self.query
                            .iter()
                            .flat_map(|query| self.wakes.messages(&query.native_thread_id)),
                    )
                    .flat_map(claude_tool_use_blocks_from_assistant_message)
                    .find(|block| str_field(block, "id") == Some(tool_use_id))
                    .and_then(|block| str_field(&block, "name").map(str::to_owned)),
            };
        claude_tool_result_entries_from_message(message)
            .into_iter()
            .filter(|entry| !is_claude_tool_result_error(&entry.tool_result))
            .filter_map(|entry| {
                let tool_use_id = str_field(&entry.tool_result, "tool_use_id")?;
                let tool_name = started(tool_use_id).filter(|name| {
                    name.starts_with("mcp__") && !name.starts_with("mcp__t3-code__")
                })?;
                Some(ClaudeMcpToolResult {
                    tool_use_id: tool_use_id.to_owned(),
                    tool_name,
                    output: claude_native_tool_output_value(&entry.output),
                })
            })
            .collect()
    }

    /// The output the call's row shows instead, once its result is handled.
    pub fn show_mcp_app(&mut self, tool_use_id: &str, output: Value) {
        self.mcp_apps.insert(tool_use_id.to_owned(), output);
    }

    /// The servers the next result asks a sign-in for.
    pub fn announce_mcp_sign_ins(&mut self, servers: Vec<String>) {
        self.mcp_sign_ins.extend(servers);
    }

    /// The servers no result announced.
    pub fn take_mcp_sign_ins(&mut self) -> Vec<String> {
        std::mem::take(&mut self.mcp_sign_ins)
    }

    pub(super) fn emit_mcp_sign_ins(&mut self, context: &mut TurnContext) {
        for server in self.take_mcp_sign_ins() {
            let native_item_id = format!("mcp-sign-in:{}:{server}", context.provider_turn_id);
            let now = iso(self.now());
            let item = json!({
                "id": derive_id(&["turn-item", "provider", CLAUDE_PROVIDER, "native-item", &native_item_id]),
                "threadId": context.thread_id,
                "runId": context.run_id,
                "nodeId": context.root_node_id,
                "providerThreadId": context.provider_thread_id,
                "providerTurnId": context.provider_turn_id,
                "nativeItemRef": native_ref(&native_item_id, "weak"),
                "parentItemId": null,
                "ordinal": context.resolve_item_ordinal(&native_item_id),
                "type": "system_notice",
                "status": "completed",
                "title": format!("MCP server {server} needs a sign-in"),
                "message": format!("The {server} MCP server needs a sign-in before Claude can use it."),
                "mcpSignIn": { "server": server },
                "startedAt": now,
                "completedAt": now,
                "updatedAt": now,
            });
            self.emit_turn_item(item);
        }
    }

    /// Fails the turn of a mod that waits for input in a pane we cannot show. The process is
    /// closed rather than interrupted: the held CLI may never answer that.
    pub(super) fn fail_focused_pane(&mut self, plugin: &str) {
        if let Some(query) = self.query.as_mut() {
            query.stopping = true;
        }
        self.blocked_by_pane = true;
        let failure = make_provider_failure(&ProviderFailureInput {
            cause: None,
            message: Some(&format!(
                "The Claude Code mod \"{plugin}\" is waiting for input in its terminal pane, which Ortres cannot show. Disable the mod for sessions run from Ortres, or run the task in the Claude Code terminal."
            )),
            code: Some("claude_mod_ui_unsupported"),
            class: Some(OrchestrationV2ProviderFailureClass::ProviderError),
            retryable: None,
            reset_at: None,
        });
        let completed_at = self.now();
        self.finalize_active_turn(RuntimeTurnState::Failed, completed_at, Some(failure), None);
    }

    /// Whether a mod's pane just blocked the process, which the caller now closes.
    pub fn take_blocked_by_pane(&mut self) -> bool {
        std::mem::take(&mut self.blocked_by_pane)
    }
}

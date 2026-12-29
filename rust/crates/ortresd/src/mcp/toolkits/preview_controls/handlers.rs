//! Port of `apps/server/src/mcp/toolkits/previewControls/handlers.ts`: the preview tabs of the
//! caller's thread.

use futures::FutureExt as _;
use serde_json::{Map, Value, json};

use crate::mcp::mcp_invocation_context::{McpInvocationScope, McpThreadInvocationScope};
use crate::mcp::mcp_tool_access::Access;
use crate::mcp::preview_automation_broker::{
    PreviewAutomationBroker, PreviewAutomationInvokeInput, PreviewAutomationOperation, rpc,
};
use crate::mcp::thread_access::ThreadAccessReads;
use crate::mcp::tool_handler::{ToolCall, ToolHandler, ToolOutcome};
use crate::mcp::toolkits::preview::handlers::{Refused, admit};
use crate::mcp::toolkits::thread::handlers::{Arguments, id, text};
use crate::preview::manager::{
    PreviewCloseInput, PreviewListInput, PreviewManager, PreviewRuntime,
};
use crate::preview::sessions_rpc;

const DEFAULT_LIMIT: usize = 20;
const MAX_LIMIT: usize = 50;
const MAX_TAB_ID_LENGTH: usize = 128;

pub fn handler(tool: &str) -> Option<ToolHandler> {
    Some(match tool {
        "t3_preview_list" => |call| run(call, decode_list).boxed(),
        "t3_preview_close" => |call| run(call, decode_close).boxed(),
        _ => return None,
    })
}

#[derive(Debug, PartialEq)]
enum Input {
    List { cursor: usize, limit: usize },
    Close { tab_id: String },
}

/// A safe integer of at least `min`.
fn integer(min: f64) -> impl FnOnce(&Value) -> Option<usize> {
    move |value| {
        let number = value.as_f64()?;
        let fits = number.fract() == 0.0 && (min..=9_007_199_254_740_991.0).contains(&number);
        fits.then_some(number as usize)
    }
}

/// Node words the refusal of another argument.
fn takes_only(arguments: &Map<String, Value>, declared: &[&str]) -> bool {
    arguments
        .keys()
        .all(|name| declared.contains(&name.as_str()))
}

fn decode_list(arguments: &Map<String, Value>) -> Option<Input> {
    if !takes_only(arguments, &["cursor", "limit"]) {
        return None;
    }
    let arguments = Arguments(arguments);
    let cursor = arguments.optional("cursor", integer(0.0))?;
    let limit = arguments.optional("limit", integer(1.0))?;
    Some(Input::List {
        cursor: cursor.unwrap_or_default(),
        limit: limit.unwrap_or(DEFAULT_LIMIT).min(MAX_LIMIT),
    })
}

fn decode_close(arguments: &Map<String, Value>) -> Option<Input> {
    if !takes_only(arguments, &["tabId"]) {
        return None;
    }
    let tab_id = Arguments(arguments).required("tabId", |value| {
        id(value).and_then(|_| text(MAX_TAB_ID_LENGTH)(value))
    })?;
    Some(Input::Close { tab_id })
}

struct Controls<'a> {
    scope: &'a McpInvocationScope,
    threads: &'a dyn ThreadAccessReads,
    broker: &'a PreviewAutomationBroker,
    manager: PreviewManager,
    without_node: bool,
}

async fn run(call: ToolCall, decode: fn(&Map<String, Value>) -> Option<Input>) -> ToolOutcome {
    let (Some(running), Some(manager), Some(input)) = (
        call.host.threads(),
        sessions_rpc::manager(),
        decode(&call.arguments),
    ) else {
        return ToolOutcome::ToNode;
    };
    let broker = rpc::broker();
    let controls = Controls {
        scope: &call.scope,
        threads: &*running.runtime.threads,
        broker: &broker,
        manager,
        without_node: call.host.node.answers_here(),
    };
    controls.answer(input).await
}

impl Controls<'_> {
    async fn admit(
        &self,
        access: Access<'static>,
    ) -> Result<McpThreadInvocationScope<'_>, Refused> {
        admit(access, self.scope, self.threads, self.without_node).await
    }

    async fn answer(&self, input: Input) -> ToolOutcome {
        let answer = match input {
            Input::List { cursor, limit } => self.list(cursor, limit).await,
            Input::Close { tab_id } => self.close(tab_id).await,
        };
        match answer {
            Ok(value) => ToolOutcome::Success(value),
            Err(refused) => ToolOutcome::Failure(refused.encoded),
        }
    }

    async fn list(&self, cursor: usize, limit: usize) -> Result<Value, Refused> {
        let scope = self.admit(Access::ReadsAsCaller).await?;
        let listed = self.manager.list(PreviewListInput {
            thread_id: scope.thread.thread_id.clone(),
        });
        let end = cursor.saturating_add(limit);
        let sessions: Vec<_> = listed.sessions.iter().skip(cursor).take(limit).collect();
        Ok(json!({
            "sessions": sessions,
            "serverEpoch": listed.server_epoch,
            "revision": listed.revision,
            "nextCursor": (end < listed.sessions.len()).then_some(end),
        }))
    }

    async fn close(&self, tab_id: String) -> Result<Value, Refused> {
        let scope = self.admit(Access::ActsAsCaller).await?;
        let thread_id = scope.thread.thread_id.clone();
        let listed = self.manager.list(PreviewListInput {
            thread_id: thread_id.clone(),
        });
        let in_server_browser = listed.sessions.iter().any(|session| {
            session.tab_id == tab_id && session.runtime == Some(PreviewRuntime::Server)
        });
        if in_server_browser {
            self.close_in_browser(scope, tab_id).await?;
        } else {
            let tab_id = Some(tab_id);
            self.manager
                .close(PreviewCloseInput { thread_id, tab_id })
                .await;
        }
        Ok(json!({}))
    }

    async fn close_in_browser(
        &self,
        scope: McpThreadInvocationScope<'_>,
        tab_id: String,
    ) -> Result<(), Refused> {
        let closed = self
            .broker
            .invoke(PreviewAutomationInvokeInput {
                scope,
                operation: PreviewAutomationOperation::Close,
                input: json!({}),
                tab_id: Some(tab_id),
                timeout_ms: None,
                update_current_tab: None,
                on_target_tab: None,
            })
            .await;
        closed?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "handlers_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;

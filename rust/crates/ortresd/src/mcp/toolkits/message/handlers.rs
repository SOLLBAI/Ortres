//! Port of `apps/server/src/mcp/toolkits/message/handlers.ts`.

use futures::FutureExt as _;
use serde_json::{Map, Value, json};

use crate::mcp::mcp_invocation_context::McpInvocationScope;
use crate::mcp::mcp_tool_access::{Access, check_here};
use crate::mcp::thread_access::ThreadAccessReads;
use crate::mcp::tool_handler::{ToolCall, ToolHandler, ToolOutcome};

const TOOL: &str = "send_to_user";
/// `SEND_TO_USER_MAX_LENGTH`, in UTF-16 units.
const MAX_MESSAGE_LENGTH: usize = 4_000;

pub fn handler(tool: &str) -> Option<ToolHandler> {
    (tool == TOOL).then_some(|call| run(call).boxed())
}

async fn run(call: ToolCall) -> ToolOutcome {
    let Some(threads) = call.host.threads() else {
        return ToolOutcome::DeferredTool;
    };
    send(
        &call.scope,
        &call.arguments,
        threads.runtime.threads.as_ref(),
    )
    .await
}

async fn send(
    scope: &McpInvocationScope,
    arguments: &Map<String, Value>,
    threads: &dyn ThreadAccessReads,
) -> ToolOutcome {
    let message = arguments.get("message").and_then(Value::as_str);
    let Some(message) = message.filter(|message| {
        let length = message.encode_utf16().count();
        arguments.len() == 1 && (1..=MAX_MESSAGE_LENGTH).contains(&length)
    }) else {
        return ToolOutcome::DeferredTool;
    };
    if let Err(failure) = check_here(&Access::ActsAsCaller, scope, threads).await {
        return failure.into();
    }
    ToolOutcome::Success(json!({
        "sentMessage": message,
        "message": "Shown to the user. Don't repeat it.",
    }))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::mcp::thread_access::tests::{Threads, live_thread_shell};
    use crate::mcp::toolkits::tasks::handlers::tests::{failure_code, scope, success};

    async fn sent(arguments: Value) -> ToolOutcome {
        let threads = Threads::of([live_thread_shell("thread:tasks")]);
        let arguments = arguments.as_object().unwrap().clone();
        send(&scope(), &arguments, &threads).await
    }

    #[tokio::test]
    async fn shows_the_message_as_written() {
        let shown = success(sent(json!({ "message": "# Draft\n" })).await);
        assert_eq!(shown["sentMessage"], "# Draft\n");
        assert_eq!(shown["message"], "Shown to the user. Don't repeat it.");
    }

    #[tokio::test]
    async fn leaves_what_node_would_refuse_to_node() {
        for arguments in [
            json!({}),
            json!({ "message": "" }),
            json!({ "message": "😀".repeat(2_001) }),
            json!({ "message": 1 }),
            json!({ "message": "a", "other": true }),
        ] {
            assert!(matches!(sent(arguments).await, ToolOutcome::DeferredTool));
        }
    }

    #[tokio::test]
    async fn refuses_a_caller_whose_thread_is_gone() {
        let arguments = json!({ "message": "a" }).as_object().unwrap().clone();
        let outcome = send(&scope(), &arguments, &Threads::of([])).await;
        assert!(failure_code(outcome).is_some());
    }
}

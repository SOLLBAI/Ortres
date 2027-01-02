//! `request_secret` of `apps/server/src/mcp/toolkits/orchestrator/handlers.ts`. It logs no
//! argument: `value` is a secret.

use std::sync::Arc;

use futures::FutureExt as _;

use super::threads::{checked, decoded};
use crate::mcp::mcp_tool_access::Access;
use crate::mcp::orchestrator_mcp_service::{
    OrchestratorMcpError, RequestSecretInput, request_secret,
};
use crate::mcp::tool_handler::{ToolCall, ToolHandler, ToolOutcome};
use crate::orchestrator_runtime::card_methods::secret_requests;
use crate::secrets::secret_host::SECRETS;

pub fn handler(tool: &str) -> Option<ToolHandler> {
    (tool == "request_secret").then_some(|call| request(call).boxed())
}

async fn request(call: ToolCall) -> ToolOutcome {
    let declared = [
        "label",
        "reason",
        "url",
        "placeholder",
        "delivery",
        "fields",
        "value",
        "timeoutMs",
        "clientRequestId",
    ];
    let decoded = decoded(
        &call,
        "request_secret",
        &declared,
        RequestSecretInput::decode,
    );
    let (Some(decoded), Some(running)) = (decoded, call.host.threads()) else {
        return ToolOutcome::DeferredTool;
    };
    let secrets_dir = call.host.services.secrets_dir.as_deref();
    let (Some(secrets_dir), Some(host)) = (secrets_dir, SECRETS.get()) else {
        return ToolOutcome::DeferredTool;
    };
    let run = async {
        // Opening the secret store writes to it, so only after the access check.
        let secrets = secret_requests(&running, host, secrets_dir)
            .map_err(|_| OrchestratorMcpError::DeferredTool)?;
        let (_, parent) = decoded
            .service
            .load_thread_caller(&decoded.scope, "request_secret")
            .await?;
        let threads = Arc::clone(&decoded.service.threads);
        request_secret(
            threads,
            &secrets,
            &decoded.scope,
            &parent,
            decoded.input.clone(),
        )
        .await
    };
    checked(&decoded, Access::ActsAsCaller, run).await
}

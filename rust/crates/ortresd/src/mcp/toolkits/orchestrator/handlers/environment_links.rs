//! `t3_environment_links`, `t3_environment_link` and `t3_environment_unlink` of
//! `apps/server/src/mcp/toolkits/orchestrator/handlers.ts`, over the links this process owns.

use std::sync::Arc;

use futures::FutureExt as _;
use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value, json};

use super::threads::{checked, decoded};
use crate::mcp::link_origin::assert_not_linked;
use crate::mcp::mcp_invocation_context::{
    McpInvocationScope, OrchestratorMcpFailure, require_thread_scope,
};
use crate::mcp::mcp_tool_access::{Access, linked_environments_off};
use crate::mcp::thread_access::{ThreadAccessReads, read_caller};
use crate::mcp::tool_handler::{ToolCall, ToolHandler, ToolOutcome};
use crate::peer::peer_link_requests::{EnvironmentLinkInput, LinkAsker, PeerLinkRequests};
use crate::peer::peer_links::PeerLinksService;
use crate::peer::peer_mcp_client::{PeerLinkError, PeerLinks as _};
use crate::peer::rpc::owned;

const NOT_LISTED: &str =
    "Not listed: not linked yet. Call t3_environment_link with a hint from the user's words.";

pub fn handler(tool: &str) -> Option<ToolHandler> {
    match tool {
        "t3_environment_links" => Some(|call| links(call).boxed()),
        "t3_environment_link" => Some(|call| link(call).boxed()),
        "t3_environment_unlink" => Some(|call| unlink(call).boxed()),
        _ => None,
    }
}

/// The `environmentId` of a link is not a routing target, so these tools keep it.
const WRITES: Access<'static> = Access::WritesEnvironment {
    linked_callers_allowed: false,
};

fn storage_failure(error: PeerLinkError) -> OrchestratorMcpFailure {
    OrchestratorMcpFailure {
        code: "orchestration_error",
        message: error.message,
    }
}

/// `PeerForwarding.listLinks`.
async fn list_links<R: ThreadAccessReads + ?Sized>(
    threads: &R,
    peers: &PeerLinksService,
    scope: &McpInvocationScope,
) -> Result<Value, OrchestratorMcpFailure> {
    // `forwardingCaller`.
    let caller = read_caller(scope, threads).await?;
    assert_not_linked(scope, caller.shell.as_ref(), "use this environment's links")?;
    if !peers.enabled().await {
        return Err(linked_environments_off());
    }
    let listed = peers.list().await.map_err(storage_failure)?;
    let links: Vec<Value> = listed
        .iter()
        .map(|(link, status)| {
            let encoded = link.encode();
            json!({
                "environmentId": encoded["environmentId"],
                "label": encoded["label"],
                "status": status.as_str(),
                "access": encoded["access"],
                "expiresAt": encoded["expiresAt"],
                "lastError": encoded["lastError"],
            })
        })
        .collect();
    Ok(json!({
        "environmentId": scope.environment_id,
        "links": links,
        "notListed": NOT_LISTED,
    }))
}

/// `PeerLinkRequests.request`, for the calling thread.
async fn request_link(
    requests: Arc<PeerLinkRequests>,
    scope: &McpInvocationScope,
    input: EnvironmentLinkInput,
) -> Result<Value, OrchestratorMcpFailure> {
    let caller = require_thread_scope(scope, "t3_environment_link")?;
    let asker = LinkAsker {
        thread_id: caller.thread.thread_id.clone(),
        provider_instance_id: caller.thread.provider_instance_id.clone(),
        request_namespace: scope.request_namespace.clone(),
    };
    let unrecorded = || OrchestratorMcpFailure {
        code: "orchestration_error",
        message: "Unable to read the link request.".to_owned(),
    };
    // A card being recorded is recorded also when the caller goes away.
    let asked = tokio::spawn(async move { requests.request(&asker, input).await });
    let result = asked.await.map_err(|_| unrecorded())??;
    serde_json::to_value(result).map_err(|_| unrecorded())
}

/// `PeerLinks.unlink`.
async fn forget(
    peers: Arc<PeerLinksService>,
    environment_id: String,
) -> Result<Value, OrchestratorMcpFailure> {
    let id = environment_id.clone();
    // The row, its secret and the peer's session end together.
    let unlinked = tokio::spawn(async move { peers.unlink(&id).await });
    let unlinked = unlinked.await.map_err(|error| OrchestratorMcpFailure {
        code: "orchestration_error",
        message: error.to_string(),
    })?;
    let unlinked = unlinked.map_err(storage_failure)?;
    Ok(json!({
        "environmentId": environment_id,
        "removed": unlinked.removed,
        "endedThere": unlinked.ended_there,
    }))
}

/// `OrchestratorMcpEnvironmentLinkInput`.
fn decode_link(arguments: &Map<String, Value>) -> Option<EnvironmentLinkInput> {
    let text = |key: &str| match arguments.get(key) {
        None => Some(None),
        Some(value) => {
            let text = js_trim(value.as_str()?);
            (!text.is_empty()).then(|| Some(text.to_owned()))
        }
    };
    let requested_access = text("requestedAccess")?;
    if requested_access.as_deref().is_some_and(|access| {
        arguments.get("requestedAccess").and_then(Value::as_str) != Some(access)
            || crate::auth::pairing_grant_store::AuthMcpClientAccess::parse(access).is_none()
    }) {
        return None;
    }
    let client_request_id = text("clientRequestId")?;
    if client_request_id
        .as_deref()
        .is_some_and(|id| id.encode_utf16().count() > 256)
    {
        return None;
    }
    Some(EnvironmentLinkInput {
        environment_id: text("environmentId")?,
        url: text("url")?,
        hint: text("hint")?,
        reason: text("reason")?,
        requested_access,
        client_request_id,
    })
}

async fn links(call: ToolCall) -> ToolOutcome {
    let (Some(call), Some((peers, _))) = (
        decoded(&call, "t3_environment_links", &[], |_| Some(())),
        owned(),
    ) else {
        return ToolOutcome::DeferredTool;
    };
    let run = async {
        list_links(call.service.threads.as_ref(), &peers, &call.scope)
            .await
            .map_err(Into::into)
    };
    checked(&call, Access::Reads, run).await
}

async fn link(call: ToolCall) -> ToolOutcome {
    let declared = [
        "environmentId",
        "url",
        "hint",
        "reason",
        "requestedAccess",
        "clientRequestId",
    ];
    let (Some(call), Some((_, requests))) = (
        decoded(&call, "t3_environment_link", &declared, decode_link),
        owned(),
    ) else {
        return ToolOutcome::DeferredTool;
    };
    let run = async {
        request_link(requests, &call.scope, call.input.clone())
            .await
            .map_err(Into::into)
    };
    checked(&call, WRITES, run).await
}

async fn unlink(call: ToolCall) -> ToolOutcome {
    let decode = |arguments: &Map<String, Value>| {
        let id = js_trim(arguments.get("environmentId")?.as_str()?);
        (!id.is_empty()).then(|| id.to_owned())
    };
    let (Some(call), Some((peers, _))) = (
        decoded(&call, "t3_environment_unlink", &["environmentId"], decode),
        owned(),
    ) else {
        return ToolOutcome::DeferredTool;
    };
    let run = async { forget(peers, call.input.clone()).await.map_err(Into::into) };
    checked(&call, WRITES, run).await
}

#[cfg(test)]
#[path = "environment_links_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;

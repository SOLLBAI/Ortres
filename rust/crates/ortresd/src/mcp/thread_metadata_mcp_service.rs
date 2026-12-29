//! Port of `apps/server/src/mcp/ThreadMetadataMcpService.ts`.

#![allow(dead_code)]

use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_orchestration::orchestrator::{OrchestratorError, OrchestratorV2DispatchResult};
use ortres_orchestration::thread_management_service::{ThreadManagement, ThreadManagementFailure};
use ortres_provider::provider_core::server_random_uuid::random_uuid_v4;
use serde::Serialize;
use serde_json::{Value, json};

use crate::mcp::mcp_invocation_context::{
    McpCapability, McpInvocationScope, OrchestratorMcpFailure,
};
use crate::workspace::workspace_lease::ENDING;

/// The methods of `ThreadManagementService` that `update` calls.
pub trait ThreadMetadataThreads: Send + Sync {
    /// `getThreadShell`.
    fn get_thread_shell<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, OrchestratorError>>;

    /// `dispatch`.
    fn dispatch<'a>(
        &'a self,
        command: &'a Value,
    ) -> BoxFuture<'a, Result<OrchestratorV2DispatchResult, ThreadManagementFailure>>;
}

impl ThreadMetadataThreads for ThreadManagement {
    fn get_thread_shell<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, OrchestratorError>> {
        ThreadManagement::get_thread_shell(self, thread_id).boxed()
    }

    fn dispatch<'a>(
        &'a self,
        command: &'a Value,
    ) -> BoxFuture<'a, Result<OrchestratorV2DispatchResult, ThreadManagementFailure>> {
        ThreadManagement::dispatch(self, command).boxed()
    }
}

/// `threadNotFound` of `threadAccess.ts`, with its service and scope bound: the thread id and the
/// message.
pub type ThreadNotFound<'a> =
    &'a (dyn Fn(String, String) -> BoxFuture<'a, OrchestratorMcpFailure> + Send + Sync);

/// `ThreadMetadataMcpUpdateInput`. The title belongs to `rename` only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadMetadataMcpUpdateInput {
    pub thread_id: Option<String>,
    pub action: ThreadMetadataMcpAction,
    pub client_request_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThreadMetadataMcpAction {
    Rename { title: String },
    RegenerateTitle,
}

impl ThreadMetadataMcpAction {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Rename { .. } => "rename",
            Self::RegenerateTitle => "regenerate_title",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadMetadataMcpUpdateResult {
    pub thread_id: Value,
    pub action: &'static str,
    pub command_id: String,
    pub sequence: i64,
    pub title: Value,
    pub title_regeneration: Value,
    pub linked_pull_request: Value,
    pub updated_at: Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThreadMetadataMcpError {
    Failure(OrchestratorMcpFailure),
    /// `dispatch` died, which `mapError` lets through.
    Defect,
}

impl From<OrchestratorMcpFailure> for ThreadMetadataMcpError {
    fn from(failure: OrchestratorMcpFailure) -> Self {
        Self::Failure(failure)
    }
}

fn failure(code: &'static str, message: impl Into<String>) -> OrchestratorMcpFailure {
    OrchestratorMcpFailure {
        code,
        message: message.into(),
    }
}

/// JavaScript's `encodeURIComponent`.
pub(crate) fn encode_uri_component(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

fn command_id(
    scope: &McpInvocationScope,
    thread_id: &str,
    action: &str,
    request_key: &str,
) -> String {
    [
        "command",
        "mcp",
        &encode_uri_component(&scope.request_namespace),
        "thread-update",
        &encode_uri_component(thread_id),
        &encode_uri_component(action),
        &encode_uri_component(request_key),
    ]
    .join(":")
}

fn metadata_command(command_id: &str, thread_id: &str, action: &ThreadMetadataMcpAction) -> Value {
    let mut command = json!({
        "type": "thread.metadata.update",
        "commandId": command_id,
        "threadId": thread_id,
    });
    match action {
        ThreadMetadataMcpAction::Rename { title } => command["title"] = json!(title),
        ThreadMetadataMcpAction::RegenerateTitle => command["regenerateTitle"] = json!(true),
    }
    command
}

/// `thread` is a shell or an app thread, both as the store encodes them.
fn result_from_thread(
    action: &ThreadMetadataMcpAction,
    command_id: String,
    sequence: i64,
    thread: &Value,
) -> ThreadMetadataMcpUpdateResult {
    let regeneration = &thread["titleRegeneration"];
    ThreadMetadataMcpUpdateResult {
        thread_id: thread["id"].clone(),
        action: action.as_str(),
        command_id,
        sequence,
        title: thread["title"].clone(),
        title_regeneration: if regeneration.is_null() {
            Value::Null
        } else {
            json!({
                "requestId": regeneration["requestId"],
                "startedAt": regeneration["startedAt"],
            })
        },
        linked_pull_request: thread["linkedPullRequest"].clone(),
        updated_at: thread["updatedAt"].clone(),
    }
}

/// `ThreadMetadataMcpService.update`.
pub async fn update(
    threads: Arc<dyn ThreadMetadataThreads>,
    scope: &McpInvocationScope,
    input: ThreadMetadataMcpUpdateInput,
    thread_not_found: ThreadNotFound<'_>,
) -> Result<ThreadMetadataMcpUpdateResult, ThreadMetadataMcpError> {
    if !scope.capabilities.contains(&McpCapability::Orchestration) {
        return Err(failure(
            "capability_denied",
            "This MCP credential does not grant orchestration capabilities.",
        )
        .into());
    }

    let thread_id = input
        .thread_id
        .or_else(|| scope.thread.as_ref().map(|thread| thread.thread_id.clone()));
    let Some(thread_id) = thread_id else {
        return Err(failure(
            "target_required",
            "Pass threadId: this MCP client is not running inside an Ortres thread.",
        )
        .into());
    };
    let shell = threads
        .get_thread_shell(&thread_id)
        .await
        .map_err(|error| {
            failure(
                "orchestration_error",
                format!("Unable to locate thread {thread_id}: {error}"),
            )
        })?;
    if shell.is_none_or(|shell| !shell["deletedAt"].is_null()) {
        let message = format!("Thread {thread_id} was not found.");
        return Err(thread_not_found(thread_id, message).await.into());
    }
    let request_key = input.client_request_id.unwrap_or_else(random_uuid_v4);
    let action = input.action;
    let update_command_id = command_id(scope, &thread_id, action.as_str(), &request_key);
    let command = metadata_command(&update_command_id, &thread_id, &action);

    let writer = Arc::clone(&threads);
    // A caller who goes away does not cut the write short.
    let dispatched = ENDING.outlive(async move { writer.dispatch(&command).await });
    let dispatched = match dispatched.await {
        Ok(Ok(dispatched)) => dispatched,
        Ok(Err(ThreadManagementFailure::Defect(_))) | Err(_) => {
            return Err(ThreadMetadataMcpError::Defect);
        }
        Ok(Err(error)) => {
            return Err(failure(
                "orchestration_error",
                format!(
                    "Unable to {} for thread {thread_id}: {error}",
                    action.as_str()
                ),
            )
            .into());
        }
    };
    let metadata_event = dispatched
        .stored_events
        .iter()
        .find(|stored| stored["event"]["type"] == "thread.metadata-updated");
    // Retries may find stored events compacted away; answer from the projection.
    let thread = match metadata_event {
        Some(stored) => Some(stored["event"]["payload"].clone()),
        None => threads
            .get_thread_shell(&thread_id)
            .await
            .map_err(|error| failure("orchestration_error", error.to_string()))?,
    };
    let Some(thread) = thread else {
        return Err(failure(
            "orchestration_error",
            format!("Thread {thread_id} metadata update completed without a resultant state."),
        )
        .into());
    };
    Ok(result_from_thread(
        &action,
        update_command_id,
        dispatched.sequence,
        &thread,
    ))
}

#[cfg(test)]
#[path = "thread_metadata_mcp_service_tests.rs"]
mod tests;

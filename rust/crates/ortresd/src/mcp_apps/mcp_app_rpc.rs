#![allow(dead_code)]

//! `mcpApps.*` and `provider.mcpSignIn.*` of `apps/server/src/ws.ts`, over `McpAppRequests` and
//! `McpSignIn`. A callback address carries the sign-in code: never log a payload.
//!
//! A `read_*` function answers `None` for a payload Node refuses.

use crate::project::project_service::ProjectServiceError;
use ortres_orchestration::thread_management_service::ThreadManagementFailure;
use ortres_store::control_reads::{ControlReadError, ReadCause};
use std::error::Error;

use futures::future::{BoxFuture, FutureExt};
use ortres_orchestration::orchestrator::OrchestratorError;
use ortres_orchestration::provider_session_manager::ProviderSessionManagerV2Error;
use ortres_orchestration::run_execution_service::RunExecutionCause;
use ortres_protocol::Failure;
use ortres_protocol::message::error_defect;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_core::server_provider_adapter::ProviderMcpSignInError;
use ortres_shared::js_text::js_trim;
use serde::Serialize;
use serde_json::{Map, Value, json};

use super::mcp_app_model_context::McpAppModelContextError;
use super::mcp_app_requests::{
    McpAppCallToolInput, McpAppCallToolResult, McpAppReadResourceInput, McpAppReadResourceResult,
    McpAppRequestError, McpAppRequests, McpAppToolInfo, McpAppToolInfoInput,
    McpAppUpdateModelContextInput,
};
use super::mcp_sign_in::{
    McpSignIn, ProviderMcpSignInCompleteInput, ProviderMcpSignInCompleteResult,
    ProviderMcpSignInStartInput, ProviderMcpSignInStartResult,
};
use crate::nested_defect::{caused_by, defect, sql_defect};
use crate::settings_plain::utf16_len;

/// `McpServerName`.
const SERVER_NAME_MAX_LENGTH: usize = 256;
/// `ProviderMcpSignInCompleteInput.callbackUrl`.
const CALLBACK_URL_MAX_LENGTH: usize = 16_384;
/// `SignInUrl`.
const SIGN_IN_URL_MAX_LENGTH: usize = 16_384;

/// `McpAppRequests.callTool`, `toolInfo`, `readResource` and `updateModelContext`.
pub trait McpAppCalls: Send + Sync {
    fn call_tool<'a>(
        &'a self,
        input: McpAppCallToolInput,
    ) -> BoxFuture<'a, Result<McpAppCallToolResult, McpAppRequestError>>;

    fn tool_info<'a>(
        &'a self,
        input: McpAppToolInfoInput,
    ) -> BoxFuture<'a, Result<McpAppToolInfo, McpAppRequestError>>;

    fn read_resource<'a>(
        &'a self,
        input: McpAppReadResourceInput,
    ) -> BoxFuture<'a, Result<McpAppReadResourceResult, McpAppRequestError>>;

    fn update_model_context<'a>(
        &'a self,
        input: McpAppUpdateModelContextInput,
    ) -> BoxFuture<'a, Result<(), McpAppRequestError>>;
}

impl McpAppCalls for McpAppRequests {
    fn call_tool<'a>(
        &'a self,
        input: McpAppCallToolInput,
    ) -> BoxFuture<'a, Result<McpAppCallToolResult, McpAppRequestError>> {
        McpAppRequests::call_tool(self, input).boxed()
    }

    fn tool_info<'a>(
        &'a self,
        input: McpAppToolInfoInput,
    ) -> BoxFuture<'a, Result<McpAppToolInfo, McpAppRequestError>> {
        McpAppRequests::tool_info(self, input).boxed()
    }

    fn read_resource<'a>(
        &'a self,
        input: McpAppReadResourceInput,
    ) -> BoxFuture<'a, Result<McpAppReadResourceResult, McpAppRequestError>> {
        McpAppRequests::read_resource(self, input).boxed()
    }

    fn update_model_context<'a>(
        &'a self,
        input: McpAppUpdateModelContextInput,
    ) -> BoxFuture<'a, Result<(), McpAppRequestError>> {
        McpAppRequests::update_model_context(self, input).boxed()
    }
}

/// `McpSignIn.start` and `complete`.
pub trait McpSignIns: Send + Sync {
    fn start<'a>(
        &'a self,
        input: ProviderMcpSignInStartInput,
    ) -> BoxFuture<'a, Result<ProviderMcpSignInStartResult, ProviderMcpSignInError>>;

    fn complete<'a>(
        &'a self,
        input: ProviderMcpSignInCompleteInput,
    ) -> BoxFuture<'a, Result<ProviderMcpSignInCompleteResult, ProviderMcpSignInError>>;
}

impl McpSignIns for McpSignIn {
    fn start<'a>(
        &'a self,
        input: ProviderMcpSignInStartInput,
    ) -> BoxFuture<'a, Result<ProviderMcpSignInStartResult, ProviderMcpSignInError>> {
        McpSignIn::start(self, input).boxed()
    }

    fn complete<'a>(
        &'a self,
        input: ProviderMcpSignInCompleteInput,
    ) -> BoxFuture<'a, Result<ProviderMcpSignInCompleteResult, ProviderMcpSignInError>> {
        McpSignIn::complete(self, input).boxed()
    }
}

/// `TrimmedNonEmptyString`, the schema of every entity id.
fn trimmed(payload: &Value, key: &str) -> Option<String> {
    let text = js_trim(payload.get(key)?.as_str()?);
    (!text.is_empty()).then(|| text.to_owned())
}

fn trimmed_within(payload: &Value, key: &str, max: usize) -> Option<String> {
    trimmed(payload, key).filter(|text| utf16_len(text) <= max)
}

/// `McpAppCallToolInput`.
pub fn read_call_tool(payload: &Value) -> Option<McpAppCallToolInput> {
    Some(McpAppCallToolInput {
        thread_id: trimmed(payload, "threadId")?,
        item_id: trimmed(payload, "itemId")?,
        name: trimmed(payload, "name")?,
        arguments: payload.get("arguments")?.as_object()?.clone(),
    })
}

/// `McpAppToolInfoInput`.
pub fn read_tool_info(payload: &Value) -> Option<McpAppToolInfoInput> {
    Some(McpAppToolInfoInput {
        thread_id: trimmed(payload, "threadId")?,
        item_id: trimmed(payload, "itemId")?,
        name: trimmed(payload, "name")?,
    })
}

/// `McpAppReadResourceInput`.
pub fn read_read_resource(payload: &Value) -> Option<McpAppReadResourceInput> {
    Some(McpAppReadResourceInput {
        thread_id: trimmed(payload, "threadId")?,
        item_id: trimmed(payload, "itemId")?,
        uri: trimmed(payload, "uri")?,
    })
}

/// `McpAppUpdateModelContextInput`.
pub fn read_update_model_context(payload: &Value) -> Option<McpAppUpdateModelContextInput> {
    let content = match payload.get("content") {
        None => None,
        Some(value) => Some(value.as_array()?.clone()),
    };
    let structured_content = match payload.get("structuredContent") {
        None => None,
        Some(value) => Some(value.as_object()?.clone()),
    };
    Some(McpAppUpdateModelContextInput {
        thread_id: trimmed(payload, "threadId")?,
        item_id: trimmed(payload, "itemId")?,
        conversation_thread_id: trimmed(payload, "conversationThreadId")?,
        content,
        structured_content,
    })
}

/// `ProviderMcpSignInStartInput`.
pub fn read_sign_in_start(payload: &Value) -> Option<ProviderMcpSignInStartInput> {
    Some(ProviderMcpSignInStartInput {
        thread_id: trimmed(payload, "threadId")?,
        provider_thread_id: trimmed(payload, "providerThreadId")?,
        server: trimmed_within(payload, "server", SERVER_NAME_MAX_LENGTH)?,
    })
}

/// `ProviderMcpSignInCompleteInput`.
pub fn read_sign_in_complete(payload: &Value) -> Option<ProviderMcpSignInCompleteInput> {
    Some(ProviderMcpSignInCompleteInput {
        target: read_sign_in_start(payload)?,
        callback_url: trimmed_within(payload, "callbackUrl", CALLBACK_URL_MAX_LENGTH)?,
    })
}

/// `Schema.Defect` of a request's cause: names, messages and what caused them.
pub(crate) fn cause_defect(error: &(dyn Error + 'static)) -> Value {
    if let Some(error) = error.downcast_ref::<ProviderAdapterV2Error>() {
        let mut link =
            serde_json::to_value(error).unwrap_or_else(|_| json!({ "_tag": error.tag() }));
        link["message"] = json!(error.to_string());
        return defect(&link);
    }
    if let Some(error) = error.downcast_ref::<ProviderSessionManagerV2Error>() {
        return defect(&error.to_cause().0);
    }
    if let Some(error) = error.downcast_ref::<RunExecutionCause>() {
        return defect(&error.0);
    }
    if let Some(error) = error.downcast_ref::<rusqlite::Error>() {
        return sql_defect(error);
    }
    if let Some(error) = error.downcast_ref::<McpAppModelContextError>() {
        // The TypeScript error has no message of its own.
        return caused_by("McpAppModelContextError", "", sql_defect(&error.cause));
    }
    if let Some(error) = error.downcast_ref::<ControlReadError>() {
        return read_defect(error);
    }
    if let Some(refusal) = error.downcast_ref::<crate::node_dispatch::NodeRefusal>() {
        return (*refusal.defect).clone();
    }
    if let Some(error) = error.downcast_ref::<ProjectServiceError>() {
        return error.to_defect();
    }
    if let Some(error) = error.downcast_ref::<ThreadManagementFailure>() {
        return match error {
            ThreadManagementFailure::Orchestrator(error) => cause_defect(error),
            ThreadManagementFailure::Management(error) => named_defect(error.tag(), error),
            // Node names a defect `Error`.
            ThreadManagementFailure::Defect(error) => named_defect("Error", &**error),
        };
    }
    let name = error
        .downcast_ref::<OrchestratorError>()
        .map_or("Error", OrchestratorError::tag);
    named_defect(name, error)
}

fn named_defect(name: &str, error: &(dyn Error + 'static)) -> Value {
    let message = error.to_string();
    match error.source() {
        Some(cause) => caused_by(name, &message, cause_defect(cause)),
        None => error_defect(name, &message),
    }
}

fn read_defect(error: &ControlReadError) -> Value {
    let message = error.to_string();
    let ControlReadError::Read(read) = error else {
        return error_defect("ProjectionStoreThreadNotFoundError", &message);
    };
    let cause = match &read.cause {
        ReadCause::Sql(cause) => sql_defect(cause),
        refused => error_defect("SchemaError", &refused.to_string()),
    };
    caused_by("ProjectionStoreReadError", &message, cause)
}

/// `McpAppRequestError` as Node encodes it.
fn request_error(error: &McpAppRequestError) -> Failure {
    let mut encoded = Map::new();
    encoded.insert("_tag".to_owned(), json!("McpAppRequestError"));
    encoded.insert("threadId".to_owned(), json!(error.thread_id));
    encoded.insert("reason".to_owned(), json!(error.reason.as_str()));
    if let Some(cause) = error.source() {
        encoded.insert("cause".to_owned(), cause_defect(cause));
    }
    Failure::Fail(Value::Object(encoded))
}

fn encode<T: Serialize>(value: &T) -> Result<Value, Failure> {
    serde_json::to_value(value)
        .map_err(|error| Failure::Die(error_defect("Error", &error.to_string())))
}

fn sign_in_error(error: &ProviderMcpSignInError) -> Failure {
    match encode(error) {
        Ok(encoded) => Failure::Fail(encoded),
        Err(failure) => failure,
    }
}

/// `mcpApps.callTool`.
pub async fn call_tool(
    requests: &impl McpAppCalls,
    input: McpAppCallToolInput,
) -> Result<Value, Failure> {
    match requests.call_tool(input).await {
        Ok(result) => encode(&result),
        Err(error) => Err(request_error(&error)),
    }
}

/// `mcpApps.toolInfo`.
pub async fn tool_info(
    requests: &impl McpAppCalls,
    input: McpAppToolInfoInput,
) -> Result<Value, Failure> {
    match requests.tool_info(input).await {
        Ok(result) => encode(&result),
        Err(error) => Err(request_error(&error)),
    }
}

/// `mcpApps.readResource`.
pub async fn read_resource(
    requests: &impl McpAppCalls,
    input: McpAppReadResourceInput,
) -> Result<Value, Failure> {
    match requests.read_resource(input).await {
        Ok(result) => encode(&result),
        Err(error) => Err(request_error(&error)),
    }
}

/// `mcpApps.updateModelContext`.
pub async fn update_model_context(
    requests: &impl McpAppCalls,
    input: McpAppUpdateModelContextInput,
) -> Result<Value, Failure> {
    match requests.update_model_context(input).await {
        Ok(()) => Ok(Value::Null),
        Err(error) => Err(request_error(&error)),
    }
}

/// `provider.mcpSignIn.start`.
pub async fn sign_in_start(
    sign_in: &impl McpSignIns,
    input: ProviderMcpSignInStartInput,
) -> Result<Value, Failure> {
    let result = sign_in
        .start(input)
        .await
        .map_err(|error| sign_in_error(&error))?;
    // `SignInUrl` is checked when Node encodes the answer: the client opens this address.
    if let Some(url) = &result.authorization_url
        && !is_sign_in_url(url)
    {
        return Err(Failure::Die(error_defect(
            "SchemaError",
            "authorizationUrl is not a sign-in address.",
        )));
    }
    encode(&result)
}

pub(crate) fn is_sign_in_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    js_trim(url) == url
        && utf16_len(url) <= SIGN_IN_URL_MAX_LENGTH
        && (lower.starts_with("http://") || lower.starts_with("https://"))
}

/// `provider.mcpSignIn.complete`.
pub async fn sign_in_complete(
    sign_in: &impl McpSignIns,
    input: ProviderMcpSignInCompleteInput,
) -> Result<Value, Failure> {
    match sign_in.complete(input).await {
        Ok(result) => encode(&result),
        Err(error) => Err(sign_in_error(&error)),
    }
}

#[cfg(test)]
#[path = "mcp_app_rpc_tests.rs"]
mod tests;

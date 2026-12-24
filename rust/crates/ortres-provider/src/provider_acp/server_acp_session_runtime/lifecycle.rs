#![allow(dead_code)]
#![allow(clippy::result_large_err, clippy::type_complexity)]

//! The session and provider methods of `make` in
//! `packages/provider-acp/src/server/AcpSessionRuntime.ts`, after the start.

use serde_json::{Map, Value, json};

use super::state::AcpRuntimeState;
use crate::provider_acp::server_adapter::acp_runtime::AcpSessionActivationOptions;
use crate::provider_acp_registry::server_probe::acp_registry_probe_result::{
    AcpSessionRuntimeStartResult, SetProviderRequest,
};
use crate::server_acp_session_router::AcpError;

fn unsupported(feature: &str) -> AcpError {
    AcpError {
        code: -32601,
        ..AcpError::invalid_params(format!("ACP agent does not advertise {feature} support"))
    }
}

/// The payload the log gets: the headers hold API keys.
fn redacted_provider(provider: &SetProviderRequest) -> Value {
    let mut payload = json!(provider);
    if let Some(headers) = payload.get_mut("headers").and_then(Value::as_object_mut) {
        for value in headers.values_mut() {
            *value = json!("[redacted]");
        }
    }
    payload
}

impl AcpRuntimeState {
    /// The members that load, resume and fork requests share.
    fn activation_request(
        &self,
        session_id: &str,
        initialize_result: &Value,
        options: &AcpSessionActivationOptions,
    ) -> Map<String, Value> {
        let mut request = Map::new();
        request.insert("sessionId".to_owned(), json!(session_id));
        request.insert("cwd".to_owned(), json!(self.core.options.cwd));
        request.extend(self.session_setup_fields(initialize_result));
        let servers = self.session_mcp_servers(initialize_result, Some(options));
        request.insert("mcpServers".to_owned(), Value::Array(servers));
        request
    }

    /// `loadSession`.
    pub async fn load_session(
        &self,
        session_id: &str,
        options: &AcpSessionActivationOptions,
    ) -> Result<AcpSessionRuntimeStartResult, AcpError> {
        let initialize_result = self.start().await?.initialize_result;
        let request = self.activation_request(session_id, &initialize_result, options);
        let response = self
            .run_load_session_with_replay_idle(Value::Object(request), &initialize_result)
            .await?;
        let started = self.adopt_session(session_id, response)?;
        self.follow_late_session_load(&started, None);
        Ok(started)
    }

    /// `resumeSession`.
    pub async fn resume_session(
        &self,
        session_id: &str,
        options: &AcpSessionActivationOptions,
    ) -> Result<AcpSessionRuntimeStartResult, AcpError> {
        let started = self.start().await?;
        self.cancel_late_session_load().await;
        let request = self.activation_request(session_id, &started.initialize_result, options);
        let request = Value::Object(request);
        let call = self.connection.acp.agent().resume_session(request.clone());
        let response = self
            .run_logged_request("session/resume", &request, call)
            .await?;
        self.adopt_session(session_id, response)
    }

    /// `forkSession`. `meta` is the request's `_meta`; it replaces the one of `sessionMeta`.
    pub async fn fork_session(
        &self,
        session_id: &str,
        options: &AcpSessionActivationOptions,
        meta: Option<Value>,
    ) -> Result<AcpSessionRuntimeStartResult, AcpError> {
        let started = self.start().await?;
        self.cancel_late_session_load().await;
        let mut request = self.activation_request(session_id, &started.initialize_result, options);
        if let Some(meta) = meta {
            request.insert("_meta".to_owned(), meta);
        }
        let request = Value::Object(request);
        let call = self.connection.acp.agent().fork_session(request.clone());
        let response = self
            .run_logged_request("session/fork", &request, call)
            .await?;
        // The answer was decoded, so it names its session.
        let forked = response["sessionId"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        self.adopt_session(&forked, response)
    }

    /// `closeSession`; without an id, the current session.
    pub async fn close_session(&self, session_id: Option<&str>) -> Result<Value, AcpError> {
        let started = self.start().await?;
        let request = json!({ "sessionId": session_id.unwrap_or(&started.session_id) });
        let call = self.connection.acp.agent().close_session(request.clone());
        self.run_logged_request("session/close", &request, call)
            .await
    }

    /// The agent's capabilities, from `initialize`.
    async fn agent_capabilities(&self) -> Result<Value, AcpError> {
        Ok(self.initialize().await?["agentCapabilities"].take())
    }

    /// `listSessions`.
    pub async fn list_sessions(&self, cursor: Option<&str>) -> Result<Value, AcpError> {
        if self.agent_capabilities().await?["sessionCapabilities"]["list"].is_null() {
            return Err(unsupported("session/list"));
        }
        let mut request = json!({ "cwd": self.core.options.cwd });
        if let Some(cursor) = cursor {
            request["cursor"] = json!(cursor);
        }
        let call = self.connection.acp.agent().list_sessions(request.clone());
        self.run_logged_request("session/list", &request, call)
            .await
    }

    /// `deleteSession`.
    pub async fn delete_session(&self, session_id: &str) -> Result<Value, AcpError> {
        if self.agent_capabilities().await?["sessionCapabilities"]["delete"].is_null() {
            return Err(unsupported("session/delete"));
        }
        let request = json!({ "sessionId": session_id });
        let call = self.connection.acp.agent().delete_session(request.clone());
        self.run_logged_request("session/delete", &request, call)
            .await
    }

    async fn require_providers(&self) -> Result<(), AcpError> {
        if self.agent_capabilities().await?["providers"].is_null() {
            return Err(unsupported("provider configuration"));
        }
        Ok(())
    }

    /// `listProviders`.
    pub async fn list_providers(&self) -> Result<Value, AcpError> {
        self.require_providers().await?;
        let request = json!({});
        let call = self.connection.acp.agent().list_providers(request.clone());
        self.run_logged_request("providers/list", &request, call)
            .await
    }

    /// `setProvider`.
    pub async fn set_provider(&self, provider: SetProviderRequest) -> Result<Value, AcpError> {
        self.require_providers().await?;
        let call = self.connection.acp.agent().set_provider(json!(provider));
        self.run_logged_request("providers/set", &redacted_provider(&provider), call)
            .await
    }

    /// `disableProvider`.
    pub async fn disable_provider(&self, provider_id: &str) -> Result<Value, AcpError> {
        self.require_providers().await?;
        let request = json!({ "providerId": provider_id });
        let call = self
            .connection
            .acp
            .agent()
            .disable_provider(request.clone());
        self.run_logged_request("providers/disable", &request, call)
            .await
    }

    /// `logout`.
    pub async fn logout(&self) -> Result<Value, AcpError> {
        if self.agent_capabilities().await?["auth"]["logout"].is_null() {
            return Err(unsupported("logout"));
        }
        let request = json!({});
        let call = self.connection.acp.agent().logout(request.clone());
        self.run_logged_request("logout", &request, call).await
    }
}

#[cfg(test)]
#[path = "lifecycle_tests.rs"]
mod tests;

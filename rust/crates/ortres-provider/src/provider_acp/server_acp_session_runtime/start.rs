#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! Port of `initialize`, `sessionMcpServers`, `sessionSetupFields` and `start` in
//! `packages/provider-acp/src/server/AcpSessionRuntime.ts`.

use std::sync::Arc;

use serde_json::{Map, Value, json};

use super::config_options::session_config_options_from_setup;
use super::connection::{AcpInitializeState, AcpStartState};
use super::startup_auth::{
    is_acp_authentication_required, plan_authentication_after_required, with_authentication_timeout,
};
use super::state::{AcpRuntimeCore, AcpRuntimeState};
use crate::acp_session_config::{extract_model_config_id, parse_session_mode_state};
use crate::acp_session_update::AcpParsedSessionEvent;
use crate::provider_acp::server_adapter::acp_runtime::AcpSessionActivationOptions;
use crate::provider_acp::server_adapter::acp_session_runtime_options::AcpResumeMethod;
use crate::provider_acp::server_adapter::acp_session_scope::lock;
use crate::provider_acp::server_adapter::node_status::AcpDeferred;
use crate::provider_acp_registry::server_probe::acp_registry_probe_result::AcpSessionRuntimeStartResult;
use crate::server_acp_session_router::AcpError;

/// The app's own MCP server, which may use a richer transport than stdio.
const OWN_MCP_SERVER: &str = "t3-code";

/// What callers that wait for someone else's attempt see when that one is interrupted. They then
/// try it themselves.
fn interrupted() -> AcpError {
    AcpError::transport("The ACP session startup was interrupted.", "")
}

/// Whoever runs a step that is done once for many callers. Dropped before it has ended, it was
/// interrupted.
struct Attempt<T: Clone, Reset: Fn()> {
    ended: AcpDeferred<Result<T, AcpError>>,
    /// Lets the step run again.
    reset: Reset,
}

impl<T: Clone, Reset: Fn()> Attempt<T, Reset> {
    fn fail(&self, error: AcpError) {
        (self.reset)();
        self.ended.succeed(Err(error));
    }
}

impl<T: Clone, Reset: Fn()> Drop for Attempt<T, Reset> {
    fn drop(&mut self) {
        if !self.ended.is_done() {
            self.fail(interrupted());
        }
    }
}

impl AcpRuntimeCore {
    /// `initializeClientCapabilities`.
    fn initialize_client_capabilities(&self) -> Value {
        let given = self
            .options
            .client_capabilities
            .as_ref()
            .unwrap_or(&Value::Null);
        let mut fs = Map::new();
        fs.insert("readTextFile".to_owned(), json!(false));
        fs.insert("writeTextFile".to_owned(), json!(false));
        fs.extend(given["fs"].as_object().cloned().unwrap_or_default());
        // ACP v1 agents send session notices and compaction updates only to clients that advertise
        // them; v2 needs no capability.
        let mut session = given["session"].as_object().cloned().unwrap_or_default();
        session.insert("notices".to_owned(), json!({}));
        session.insert("compaction".to_owned(), json!({}));
        let mut capabilities = json!({
            "fs": fs,
            "terminal": given["terminal"].as_bool().unwrap_or(false),
            "session": session,
        });
        for key in ["auth", "elicitation", "_meta"] {
            if !given[key].is_null() {
                capabilities[key] = given[key].clone();
            }
        }
        capabilities
    }
}

impl AcpRuntimeState {
    async fn initialize_once(&self) -> Result<Value, AcpError> {
        let options = &self.core.options;
        let mut payload = json!({
            "protocolVersion": 2,
            "clientCapabilities": self.core.initialize_client_capabilities(),
            "clientInfo": options.client_info,
        });
        if let Some(meta) = &options.initialize_meta {
            payload["_meta"] = meta.clone();
        }
        let agent = self.connection.acp.agent();
        let request = self.with_startup_timeout("initialize", agent.initialize(payload.clone()));
        let initialize_result = self
            .run_logged_request("initialize", &payload, request)
            .await?;
        if let Some(on_initialized) = &options.on_initialized {
            on_initialized(initialize_result.clone()).await;
        }
        Ok(initialize_result)
    }

    /// Gives the `InitializeResponse`. Runs once for all callers, also those of other sessions on
    /// a shared process, and again after a failure.
    pub async fn initialize(&self) -> Result<Value, AcpError> {
        let reset = || *lock(&self.initialize_state) = AcpInitializeState::NotStarted;
        loop {
            self.core.ensure_connected()?;
            let running = {
                let mut state = lock(&self.initialize_state);
                match &*state {
                    AcpInitializeState::Started(result) => return Ok(result.clone()),
                    AcpInitializeState::Starting(ended) => Ok(ended.clone()),
                    AcpInitializeState::NotStarted => {
                        let ended = AcpDeferred::new();
                        *state = AcpInitializeState::Starting(ended.clone());
                        Err(Attempt { ended, reset })
                    }
                }
            };
            let attempt = match running {
                Ok(ended) => match ended.wait().await {
                    Err(error) if error == interrupted() => continue,
                    result => return result,
                },
                Err(attempt) => attempt,
            };
            let result = self.initialize_once().await;
            match &result {
                Ok(result) => {
                    *lock(&self.initialize_state) = AcpInitializeState::Started(result.clone());
                    attempt.ended.succeed(Ok(result.clone()));
                }
                Err(error) => attempt.fail(error.clone()),
            }
            return result;
        }
    }

    /// `sessionMcpServers`.
    pub fn session_mcp_servers(
        &self,
        initialize_result: &Value,
        activation_options: Option<&AcpSessionActivationOptions>,
    ) -> Vec<Value> {
        let options = &self.core.options;
        let transports = &initialize_result["agentCapabilities"]["mcpCapabilities"];
        let servers = activation_options
            .and_then(|activation| activation.mcp_servers.as_ref())
            .or(options.mcp_servers.as_ref());
        let acp_servers = activation_options
            .and_then(|activation| activation.acp_mcp_servers.as_ref())
            .or(options.acp_mcp_servers.as_ref());
        let http_servers = activation_options
            .and_then(|activation| activation.http_mcp_servers.as_ref())
            .or(options.http_mcp_servers.as_ref());
        for (transport, own_servers) in [("acp", acp_servers), ("http", http_servers)] {
            if transports[transport] == true
                && let Some(own_servers) = own_servers.filter(|servers| !servers.is_empty())
            {
                // Every other stdio server still travels in the standard list beside the app's.
                let others = servers
                    .into_iter()
                    .flatten()
                    .filter(|server| server["name"] != OWN_MCP_SERVER);
                return own_servers.iter().chain(others).cloned().collect();
            }
        }
        servers.cloned().unwrap_or_default()
    }

    /// `sessionSetupFields`.
    pub fn session_setup_fields(&self, initialize_result: &Value) -> Map<String, Value> {
        let options = &self.core.options;
        let capabilities = &initialize_result["agentCapabilities"]["sessionCapabilities"];
        let extra_roots = options
            .extra_roots
            .iter()
            .filter(|_| !capabilities["additionalDirectories"].is_null());
        let additional_directories: Vec<&String> = options
            .additional_directories
            .iter()
            .chain(extra_roots)
            .flatten()
            .collect();
        let mut fields = Map::new();
        if !additional_directories.is_empty() {
            fields.insert(
                "additionalDirectories".to_owned(),
                json!(additional_directories),
            );
        }
        let meta = options
            .session_meta
            .as_ref()
            .and_then(|session_meta| session_meta(initialize_result));
        if let Some(meta) = meta {
            fields.insert("_meta".to_owned(), Value::Object(meta));
        }
        fields
    }

    async fn authenticate_after_required(
        &self,
        initialize_result: &Value,
        auth_required_error: AcpError,
    ) -> Result<(), AcpError> {
        let attempt = plan_authentication_after_required(
            self.core.options.auth_method_id.as_deref(),
            initialize_result["authMethods"]
                .as_array()
                .map(Vec::as_slice),
            auth_required_error,
        )?;
        let payload = json!({ "methodId": attempt.method_id });
        let agent = self.connection.acp.agent();
        let request = with_authentication_timeout(
            &attempt,
            self.startup_timeout(),
            agent.authenticate(payload.clone()),
        );
        self.run_logged_request("authenticate", &payload, request)
            .await?;
        Ok(())
    }

    /// `setupSession`: gives the session id and the answer of the agent.
    async fn setup_session(&self, initialize_result: &Value) -> Result<(String, Value), AcpError> {
        let options = &self.core.options;
        let agent = self.connection.acp.agent();
        let fields = self.session_setup_fields(initialize_result);
        let mcp_servers = self.session_mcp_servers(initialize_result, None);
        let resumed = options.resume_session_id.as_ref();
        let Some(session_id) = resumed.filter(|id| !id.is_empty()) else {
            let mut payload = json!({ "cwd": options.cwd, "mcpServers": mcp_servers });
            for (key, value) in fields {
                payload[key] = value;
            }
            let request =
                self.with_startup_timeout("session/new", agent.create_session(payload.clone()));
            let created = self
                .run_logged_request("session/new", &payload, request)
                .await?;
            let Some(session_id) = created["sessionId"].as_str() else {
                return Err(AcpError::transport(
                    "The ACP agent answered session/new without a session id.",
                    "",
                ));
            };
            return Ok((session_id.to_owned(), created));
        };

        let mut payload = json!({ "sessionId": session_id, "cwd": options.cwd });
        for (key, value) in fields {
            payload[key] = value;
        }
        payload["mcpServers"] = Value::Array(mcp_servers);
        let capabilities = &initialize_result["agentCapabilities"];
        let answer = if capabilities["loadSession"] == true
            && !matches!(options.resume_method, Some(AcpResumeMethod::Resume))
        {
            self.run_load_session_with_replay_idle(payload, initialize_result)
                .await?
        } else if !capabilities["sessionCapabilities"]["resume"].is_null() {
            let request =
                self.with_startup_timeout("session/resume", agent.resume_session(payload.clone()));
            self.run_logged_request("session/resume", &payload, request)
                .await?
        } else {
            return Err(AcpError {
                code: -32601,
                ..AcpError::invalid_params(
                    "ACP agent does not advertise session/load or session/resume support",
                )
            });
        };
        Ok((session_id.clone(), answer))
    }

    async fn start_once(&self) -> Result<AcpSessionRuntimeStartResult, AcpError> {
        let core = &self.core;
        let options = &core.options;
        let initialize_result = self.initialize().await?;
        if options.authenticate_eagerly == Some(true) {
            // The configured method is authoritative here: Antigravity accepts methods (API key,
            // Vertex) it does not list in `initialize`. No time limit: a person may be signing in
            // in a browser.
            let method_id = options.auth_method_id.as_deref().unwrap_or_default();
            let payload = json!({ "methodId": method_id });
            let agent = self.connection.acp.agent();
            self.run_logged_request(
                "authenticate",
                &payload,
                agent.authenticate(payload.clone()),
            )
            .await?;
        }
        let (session_id, session_setup_result) = match self.setup_session(&initialize_result).await
        {
            Err(error)
                if is_acp_authentication_required(&error)
                    && options.authenticates_on_auth_required() =>
            {
                self.authenticate_after_required(&initialize_result, error)
                    .await?;
                self.setup_session(&initialize_result).await?
            }
            setup => setup?,
        };
        core.project(|updates| {
            updates.mode_state = parse_session_mode_state(&session_setup_result);
            let config_options = session_config_options_from_setup(&session_setup_result);
            updates.config_options = Arc::new(config_options);
            None::<AcpParsedSessionEvent>
        });
        Ok(AcpSessionRuntimeStartResult {
            session_id,
            initialize_result,
            session_setup_result,
        })
    }

    /// Makes the session usable and replays the updates that came during the start.
    async fn finish_start(&self, result: &AcpSessionRuntimeStartResult) -> Result<(), AcpError> {
        let core = &self.core;
        let _permit = core.take_notification_permit().await;
        if let Some(error) = core.termination_error() {
            return Err(error);
        }
        *lock(&core.model_config_id) = extract_model_config_id(&result.session_setup_result);
        *lock(&core.start_state) = AcpStartState::Started(result.clone());
        let change_count = core.session_change_count();
        for notification in core.take_startup_metadata() {
            if notification["sessionId"] == *result.session_id {
                core.process_session_update(&notification);
            }
        }
        self.follow_late_session_load(result, Some(change_count));
        Ok(())
    }

    /// Runs once for all callers, and again after a failure.
    pub async fn start(&self) -> Result<AcpSessionRuntimeStartResult, AcpError> {
        let core = &self.core;
        let reset = || {
            *lock(&core.start_state) = AcpStartState::NotStarted;
            drop(core.take_startup_metadata());
        };
        loop {
            core.ensure_connected()?;
            let running = {
                let mut state = lock(&core.start_state);
                match &*state {
                    AcpStartState::Started(result) => return Ok(result.clone()),
                    AcpStartState::Starting(ended) => Ok(ended.clone()),
                    AcpStartState::NotStarted => {
                        let ended = AcpDeferred::new();
                        *state = AcpStartState::Starting(ended.clone());
                        Err(Attempt { ended, reset })
                    }
                }
            };
            let attempt = match running {
                Ok(ended) => match ended.wait().await {
                    Err(error) if error == interrupted() => continue,
                    result => return result,
                },
                Err(attempt) => attempt,
            };
            let started = async {
                let result = self.start_once().await?;
                self.finish_start(&result).await?;
                Ok::<_, AcpError>(result)
            };
            let result = started.await;
            match &result {
                Ok(result) => {
                    attempt.ended.succeed(Ok(result.clone()));
                }
                Err(error) => attempt.fail(error.clone()),
            }
            return result;
        }
    }
}

#[cfg(test)]
#[path = "start_tests.rs"]
mod tests;

#![allow(dead_code)]
#![allow(clippy::result_large_err, clippy::type_complexity)]

//! The agent methods of `packages/effect-acp/src/client.ts` (`make`, member `agent`) and `callRpc`
//! of `_internal/shared.ts`. The caller always speaks the v1 names; a v2 agent gets its own.
//!
//! Effect drops members its request schemas do not know; here the payload goes out as given.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::{Map, Value, json};
use tokio::sync::oneshot;

use crate::acp_connection::{AcpConnection, AcpReply, lock};
use crate::acp_decode::{acp_decode_issue_summary, decode_agent_response};
use crate::acp_normalize::normalize_config_options;
use crate::acp_normalize_setup::{
    is_v2_initialize_response, normalize_initialize_response, normalize_v2_session_setup_response,
    to_negotiating_initialize_request, to_v2_fork_request, to_v2_mcp_server, to_v2_resume_request,
};
use crate::acp_normalize_update::{normalize_session_update, normalize_v1_session_update};
use crate::server_acp_session_router::AcpError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Generation {
    V1,
    V2,
}

struct PromptCompletion {
    call: u64,
    completed: oneshot::Sender<Value>,
}

#[derive(Default)]
struct Negotiated {
    generation: Option<Generation>,
    session_delete: bool,
    /// `None` until `initialize` is called.
    client_capabilities: Option<Value>,
    next_prompt_call: u64,
    prompts: HashMap<String, PromptCompletion>,
}

/// What the handshake agreed on and the v2 prompts that wait for their idle update. The callbacks
/// of the connection share it with [`AcpAgentMethods`].
#[derive(Clone, Default)]
pub struct AcpClientState(Arc<Mutex<Negotiated>>);

impl AcpClientState {
    fn is_v1(&self) -> bool {
        lock(&self.0).generation == Some(Generation::V1)
    }

    /// Before the handshake an update counts as v2, as in Node.
    pub fn normalize_update(&self, notification: &Value) -> Value {
        if self.is_v1() {
            normalize_v1_session_update(notification)
        } else {
            normalize_session_update(notification)
        }
    }

    /// Whether an elicitation in `mode` may reach the handler.
    pub fn allows_elicitation(&self, mode: &str) -> bool {
        let state = lock(&self.0);
        let Some(capabilities) = &state.client_capabilities else {
            return true;
        };
        !matches!(mode, "form" | "url") || !capabilities["elicitation"][mode].is_null()
    }

    /// Ends the v2 prompt of the session when the normalized `notification` reports it idle.
    pub fn complete_prompt(&self, notification: &Value) {
        let update = &notification["update"];
        if update["sessionUpdate"] != "state_update" || update["state"] != "idle" {
            return;
        }
        let Some(session_id) = notification["sessionId"].as_str() else {
            return;
        };
        let Some(prompt) = lock(&self.0).prompts.remove(session_id) else {
            return;
        };
        let mut response = Map::new();
        let stop_reason = match &update["stopReason"] {
            Value::Null => json!("end_turn"),
            reason => reason.clone(),
        };
        response.insert("stopReason".to_owned(), stop_reason);
        for key in ["usage", "error", "_meta"] {
            if let Some(value) = update.get(key) {
                response.insert(key.to_owned(), value.clone());
            }
        }
        let _ = prompt.completed.send(Value::Object(response));
    }
}

/// `AcpClient.agent`.
#[derive(Clone)]
pub struct AcpAgentMethods {
    connection: AcpConnection,
    state: AcpClientState,
}

/// Frees the session for its next prompt when this one ends or is dropped.
struct ActivePrompt {
    state: AcpClientState,
    session_id: String,
    call: u64,
    completed: oneshot::Receiver<Value>,
}

impl Drop for ActivePrompt {
    fn drop(&mut self) {
        let mut state = lock(&self.state.0);
        if state
            .prompts
            .get(&self.session_id)
            .is_some_and(|prompt| prompt.call == self.call)
        {
            state.prompts.remove(&self.session_id);
        }
    }
}

/// A prompt that is queued to the agent.
pub struct AcpPromptCall {
    connection: AcpConnection,
    reply: AcpReply,
    /// Only on v2, where the answer means no more than that the agent took the prompt.
    active: Option<ActivePrompt>,
}

impl AcpPromptCall {
    /// The `PromptResponse`, once the turn is over.
    pub async fn wait(self) -> Result<Value, AcpError> {
        let response = decoded("session/prompt", self.reply.wait().await?)?;
        let Some(mut active) = self.active else {
            return Ok(response);
        };
        tokio::select! {
            biased;
            Ok(response) = &mut active.completed => Ok(response),
            error = self.connection.closed_error() => Err(error),
        }
    }
}

fn decoded(method: &str, response: Value) -> Result<Value, AcpError> {
    decode_agent_response(method, &response).map_err(|error| {
        let summary = acp_decode_issue_summary(&format!("response:{method}"), &response);
        AcpError::transport_operation(
            Some("call-rpc"),
            Some(method),
            summary.as_deref(),
            None,
            error.to_string(),
        )
    })
}

fn with_member(payload: Value, key: &str, value: Value) -> Value {
    let mut payload = match payload {
        Value::Object(members) => members,
        _ => Map::new(),
    };
    payload.insert(key.to_owned(), value);
    Value::Object(payload)
}

impl AcpAgentMethods {
    pub fn new(connection: AcpConnection, state: AcpClientState) -> Self {
        Self { connection, state }
    }

    /// `callRpc`.
    async fn call(&self, method: &str, payload: Value) -> Result<Value, AcpError> {
        let response = self
            .connection
            .start_request(method, payload)
            .await?
            .wait()
            .await?;
        decoded(method, response)
    }

    async fn call_v2_setup(&self, method: &str, payload: Value) -> Result<Value, AcpError> {
        let response = self.call(method, payload).await?;
        Ok(normalize_v2_session_setup_response(&response))
    }

    /// The answer in the v1 shape.
    pub async fn initialize(&self, payload: Value) -> Result<Value, AcpError> {
        let capabilities = match &payload["clientCapabilities"] {
            Value::Null => json!({}),
            capabilities => capabilities.clone(),
        };
        lock(&self.state.0).client_capabilities = Some(capabilities);
        let request = to_negotiating_initialize_request(&payload);
        let response = self.call("initialize", request).await?;
        // `protocolVersion` does not tell: Antigravity reports version 2 with a v1 answer.
        let (generation, response) = if is_v2_initialize_response(&response) {
            (Generation::V2, normalize_initialize_response(&response))
        } else {
            (Generation::V1, response)
        };
        let mut state = lock(&self.state.0);
        state.generation = Some(generation);
        state.session_delete =
            !response["agentCapabilities"]["sessionCapabilities"]["delete"].is_null();
        Ok(response)
    }

    pub async fn authenticate(&self, payload: Value) -> Result<Value, AcpError> {
        let method = if self.state.is_v1() {
            "authenticate"
        } else {
            "auth/login"
        };
        self.call(method, payload).await
    }

    pub async fn logout(&self, payload: Value) -> Result<Value, AcpError> {
        let method = if self.state.is_v1() {
            "logout"
        } else {
            "auth/logout"
        };
        self.call(method, payload).await
    }

    pub async fn create_session(&self, payload: Value) -> Result<Value, AcpError> {
        if self.state.is_v1() {
            return self.call("session/new", payload).await;
        }
        let servers = payload["mcpServers"]
            .as_array()
            .map(|servers| servers.iter().map(to_v2_mcp_server).collect())
            .unwrap_or_default();
        let request = with_member(payload, "mcpServers", Value::Array(servers));
        self.call_v2_setup("session/new", request).await
    }

    /// v2 has no `session/load`; there it is a resume that replays from the start.
    pub async fn load_session(&self, payload: Value) -> Result<Value, AcpError> {
        if self.state.is_v1() {
            return self.call("session/load", payload).await;
        }
        let request = to_v2_resume_request(&payload, Some(&json!({ "type": "start" })));
        self.call_v2_setup("session/resume", request).await
    }

    pub async fn list_sessions(&self, payload: Value) -> Result<Value, AcpError> {
        self.call("session/list", payload).await
    }

    pub async fn fork_session(&self, payload: Value) -> Result<Value, AcpError> {
        if self.state.is_v1() {
            return self.call("session/fork", payload).await;
        }
        self.call_v2_setup("session/fork", to_v2_fork_request(&payload))
            .await
    }

    pub async fn resume_session(&self, payload: Value) -> Result<Value, AcpError> {
        if self.state.is_v1() {
            return self.call("session/resume", payload).await;
        }
        let replay_from = payload.get("replayFrom").filter(|from| !from.is_null());
        self.call_v2_setup(
            "session/resume",
            to_v2_resume_request(&payload, replay_from),
        )
        .await
    }

    pub async fn close_session(&self, payload: Value) -> Result<Value, AcpError> {
        self.call("session/close", payload).await
    }

    /// Fails with method-not-found unless the agent advertised it.
    pub async fn delete_session(&self, payload: Value) -> Result<Value, AcpError> {
        let supported = lock(&self.state.0).session_delete;
        self.call_supported(supported, "session/delete", payload)
            .await
    }

    /// Also sent to a v1 agent that advertises providers: Node builds this request, and the two
    /// below, before the handshake has settled the version.
    pub async fn list_providers(&self, payload: Value) -> Result<Value, AcpError> {
        self.call("providers/list", payload).await
    }

    pub async fn set_provider(&self, payload: Value) -> Result<Value, AcpError> {
        self.call("providers/set", payload).await
    }

    pub async fn disable_provider(&self, payload: Value) -> Result<Value, AcpError> {
        self.call("providers/disable", payload).await
    }

    /// Only on v1.
    pub async fn set_session_model(&self, payload: Value) -> Result<Value, AcpError> {
        self.call_supported(self.state.is_v1(), "session/set_model", payload)
            .await
    }

    /// Only on v1; v2 has mode config options, see `set_session_config_option`.
    pub async fn set_session_mode(&self, payload: Value) -> Result<Value, AcpError> {
        self.call_supported(self.state.is_v1(), "session/set_mode", payload)
            .await
    }

    async fn call_supported(
        &self,
        supported: bool,
        method: &str,
        payload: Value,
    ) -> Result<Value, AcpError> {
        if !supported {
            return Err(AcpError::method_not_found(method));
        }
        self.call(method, payload).await
    }

    pub async fn set_session_config_option(&self, payload: Value) -> Result<Value, AcpError> {
        const METHOD: &str = "session/set_config_option";
        if self.state.is_v1() {
            return self.call(METHOD, payload).await;
        }
        let kind = if payload["type"] == "boolean" {
            "boolean"
        } else {
            "id"
        };
        let response = self
            .call(METHOD, with_member(payload, "type", json!(kind)))
            .await?;
        let options = normalize_config_options(response.get("configOptions")).unwrap_or_default();
        Ok(json!({ "configOptions": options }))
    }

    pub async fn prompt(&self, payload: Value) -> Result<Value, AcpError> {
        self.start_prompt(payload).await?.wait().await
    }

    /// Returns once the prompt is queued: what is sent afterwards, such as a cancel, follows it.
    pub async fn start_prompt(&self, payload: Value) -> Result<AcpPromptCall, AcpError> {
        let active = if self.state.is_v1() {
            None
        } else {
            Some(self.activate_prompt(payload["sessionId"].as_str().unwrap_or_default())?)
        };
        let reply = self
            .connection
            .start_request("session/prompt", payload)
            .await?;
        Ok(AcpPromptCall {
            connection: self.connection.clone(),
            reply,
            active,
        })
    }

    fn activate_prompt(&self, session_id: &str) -> Result<ActivePrompt, AcpError> {
        let mut state = lock(&self.state.0);
        if state.prompts.contains_key(session_id) {
            let message = format!("ACP session '{session_id}' already has an active prompt.");
            return Err(AcpError::internal_error(Some(&message), None));
        }
        let (sender, completed) = oneshot::channel();
        let call = state.next_prompt_call;
        state.next_prompt_call += 1;
        state.prompts.insert(
            session_id.to_owned(),
            PromptCompletion {
                call,
                completed: sender,
            },
        );
        Ok(ActivePrompt {
            state: self.state.clone(),
            session_id: session_id.to_owned(),
            call,
            completed,
        })
    }

    pub async fn cancel(&self, payload: Value) -> Result<(), AcpError> {
        self.connection
            .send_notification("session/cancel", payload)
            .await
    }
}

#[cfg(test)]
#[path = "acp_client_tests.rs"]
pub(crate) mod tests;

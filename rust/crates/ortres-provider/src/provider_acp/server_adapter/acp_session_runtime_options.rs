#![allow(dead_code)]

//! `AcpSessionRuntimeOptions` of `packages/provider-acp/src/server/AcpSessionRuntime.ts`, reduced
//! to the members the ACP providers' drivers set, and the `AcpSessionRuntime.layer` they build
//! their runtime with. `server_acp_session_runtime::acp_session_runtime_layer` makes the layer.

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use serde_json::Value;

use super::acp_model_selection_error::AcpTask;
use super::acp_runtime::{AcpRuntimeRef, AcpSharedProcessPoolRef};
use super::{
    AcpAdapterV2RuntimeInput, AcpCallback, AcpClientInfo, AcpIncomingRequest, AcpMcpServer,
    AcpOutgoingResponseFailure, AcpProtocolLogging, AcpSessionMetaFn, AcpSessionRequestLogEvent,
};
use crate::provider_acp_registry::server_acp_registry_support::with_cline_thinking::AcpSpawnInput;
use crate::server_acp_session_router::AcpError;

/// `cancelBehavior`; leaving it out is `interrupt`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpCancelBehavior {
    Interrupt,
    WaitForPrompt,
}

/// `resumeMethod`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpResumeMethod {
    Load,
    Resume,
}

/// The agent's stdout.
pub type AcpStdout = BoxStream<'static, Result<Vec<u8>, AcpError>>;
/// `transformStdout`.
pub type AcpTransformStdoutFn = Arc<dyn Fn(AcpStdout) -> AcpStdout + Send + Sync>;
/// `transformSessionUpdate`; takes and returns a `SessionNotification`.
pub type AcpTransformSessionUpdateFn = Arc<dyn Fn(Value) -> Value + Send + Sync>;
/// `onStderr`.
pub type AcpStderrFn =
    Arc<dyn Fn(String) -> BoxFuture<'static, Result<(), AcpError>> + Send + Sync>;

#[derive(Clone)]
pub struct AcpSessionRuntimeOptions {
    pub spawn: AcpSpawnInput,
    pub cwd: String,
    pub client_info: AcpClientInfo,
    pub resume_session_id: Option<String>,
    pub resume_method: Option<AcpResumeMethod>,
    pub interrupt_prompt_on_cancel: Option<bool>,
    pub cancel_behavior: Option<AcpCancelBehavior>,
    /// `CancelNotification["_meta"]`.
    pub cancel_meta: Option<Value>,
    /// `InitializeRequest["_meta"]`.
    pub initialize_meta: Option<Value>,
    pub auth_method_id: Option<String>,
    /// Authenticate before opening: Antigravity selects its credential source from the method.
    pub authenticate_eagerly: Option<bool>,
    /// `false` only for non-interactive discovery that must surface auth-required immediately.
    pub authenticate_on_auth_required: Option<bool>,
    /// How long each startup request (initialize, authenticate, `session/new`…) may take.
    pub startup_timeout: Option<Duration>,
    pub session_load_timeout: Option<Duration>,
    pub session_load_replay_idle_gap: Option<Duration>,
    pub cancel_timeout: Option<Duration>,
    /// Treat replay going quiet as loaded, for agents whose `session/load` may never reply.
    pub session_load_replay_idle_readiness: Option<bool>,
    pub own_detached_process_group: Option<bool>,
    pub own_descendant_process_groups: Option<bool>,
    pub process_group_platform: Option<String>,
    pub process_group_termination_grace: Option<Duration>,
    /// Unadvertised model ids accepted by the config option; the agent validates them.
    pub custom_models: Option<Vec<String>>,
    /// `InitializeRequest["clientCapabilities"]`.
    pub client_capabilities: Option<Value>,
    pub mcp_servers: Option<Vec<AcpMcpServer>>,
    pub acp_mcp_servers: Option<Vec<AcpMcpServer>>,
    pub http_mcp_servers: Option<Vec<AcpMcpServer>>,
    /// Sent on every `session/new`, load, resume and fork; leaving them out clears an agent's
    /// stored roots.
    pub additional_directories: Option<Vec<String>>,
    /// The thread's other folders, sent the same way when the agent advertises the capability.
    pub extra_roots: Option<Vec<String>>,
    pub session_meta: Option<AcpSessionMetaFn>,
    pub transform_stdout: Option<AcpTransformStdoutFn>,
    pub transform_session_update: Option<AcpTransformSessionUpdateFn>,
    /// Redacts secrets before logging. A failure closes the runtime.
    pub on_stderr: Option<AcpStderrFn>,
    /// Receives the `InitializeResponse`.
    pub on_initialized: Option<AcpCallback<Value>>,
    pub request_logger: Option<AcpCallback<AcpSessionRequestLogEvent>>,
    pub protocol_logging: Option<AcpProtocolLogging>,
    pub on_termination: Option<AcpCallback<AcpError>>,
    pub on_outgoing_response_failure: Option<AcpCallback<AcpOutgoingResponseFailure>>,
    pub on_outgoing_response: Option<AcpCallback<String>>,
    pub on_incoming_request: Option<AcpCallback<AcpIncomingRequest>>,
    pub shared_processes: Option<AcpSharedProcessPoolRef>,
    /// The `AgentScopeThreadId` service the runtime is built with.
    pub agent_scope_thread_id: Option<String>,
}

impl AcpSessionRuntimeOptions {
    /// The required members, in the folder of `spawn`; every optional one starts absent.
    pub fn new(spawn: AcpSpawnInput, client_info: AcpClientInfo) -> Self {
        Self {
            cwd: spawn.cwd.clone(),
            spawn,
            client_info,
            resume_session_id: None,
            resume_method: None,
            interrupt_prompt_on_cancel: None,
            cancel_behavior: None,
            cancel_meta: None,
            initialize_meta: None,
            auth_method_id: None,
            authenticate_eagerly: None,
            authenticate_on_auth_required: None,
            startup_timeout: None,
            session_load_timeout: None,
            session_load_replay_idle_gap: None,
            cancel_timeout: None,
            session_load_replay_idle_readiness: None,
            own_detached_process_group: None,
            own_descendant_process_groups: None,
            process_group_platform: None,
            process_group_termination_grace: None,
            custom_models: None,
            client_capabilities: None,
            mcp_servers: None,
            acp_mcp_servers: None,
            http_mcp_servers: None,
            extra_roots: None,
            additional_directories: None,
            session_meta: None,
            transform_stdout: None,
            transform_session_update: None,
            on_stderr: None,
            on_initialized: None,
            request_logger: None,
            protocol_logging: None,
            on_termination: None,
            on_outgoing_response_failure: None,
            on_outgoing_response: None,
            on_incoming_request: None,
            shared_processes: None,
            agent_scope_thread_id: None,
        }
    }

    /// `{ ...input, spawn }`: the adapter's runtime input, launched with `spawn`.
    pub fn from_adapter_input(
        input: AcpAdapterV2RuntimeInput<AcpSharedProcessPoolRef>,
        spawn: AcpSpawnInput,
    ) -> Self {
        Self {
            cwd: input.cwd,
            resume_session_id: input.resume_session_id,
            interrupt_prompt_on_cancel: input.interrupt_prompt_on_cancel,
            client_capabilities: input.client_capabilities,
            mcp_servers: Some(input.mcp_servers),
            acp_mcp_servers: input.acp_mcp_servers,
            http_mcp_servers: input.http_mcp_servers,
            extra_roots: input.extra_roots,
            session_meta: input.session_meta,
            request_logger: input.request_logger,
            protocol_logging: Some(input.protocol_logging),
            on_termination: Some(input.on_termination),
            on_outgoing_response_failure: input.on_outgoing_response_failure,
            on_outgoing_response: input.on_outgoing_response,
            on_incoming_request: input.on_incoming_request,
            shared_processes: input.shared_processes,
            agent_scope_thread_id: input.agent_scope_thread_id,
            ..Self::new(spawn, input.client_info)
        }
    }

    pub fn authenticates_on_auth_required(&self) -> bool {
        self.authenticate_on_auth_required.unwrap_or(true)
    }
}

/// `AcpSessionRuntime.layer`, built: the runtime service of one agent process.
pub type AcpSessionRuntimeLayer =
    AcpTask<AcpSessionRuntimeOptions, Result<AcpRuntimeRef, AcpError>>;

#![allow(dead_code)]

//! `AcpSessionRuntimeOptions` of `packages/provider-acp/src/server/AcpSessionRuntime.ts`, reduced
//! to the members the ACP providers' drivers set, and the `AcpSessionRuntime.layer` they build
//! their runtime with. The runtime itself has no Rust port, so callers pass the layer in.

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
    pub cancel_meta: Option<serde_json::Value>,
    /// `InitializeRequest["_meta"]`.
    pub initialize_meta: Option<serde_json::Value>,
    pub auth_method_id: Option<String>,
    /// Treat replay going quiet as loaded, for agents whose `session/load` may never reply.
    pub session_load_replay_idle_readiness: Option<bool>,
    pub own_detached_process_group: Option<bool>,
    pub own_descendant_process_groups: Option<bool>,
    pub process_group_platform: Option<String>,
    /// Unadvertised model ids accepted by the config option; the agent validates them.
    pub custom_models: Option<Vec<String>>,
    /// `InitializeRequest["clientCapabilities"]`.
    pub client_capabilities: Option<serde_json::Value>,
    pub mcp_servers: Option<Vec<AcpMcpServer>>,
    pub acp_mcp_servers: Option<Vec<AcpMcpServer>>,
    pub http_mcp_servers: Option<Vec<AcpMcpServer>>,
    pub extra_roots: Option<Vec<String>>,
    pub session_meta: Option<AcpSessionMetaFn>,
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
            session_load_replay_idle_readiness: None,
            own_detached_process_group: None,
            own_descendant_process_groups: None,
            process_group_platform: None,
            custom_models: None,
            client_capabilities: None,
            mcp_servers: None,
            acp_mcp_servers: None,
            http_mcp_servers: None,
            extra_roots: None,
            session_meta: None,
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
            spawn,
            cwd: input.cwd,
            client_info: input.client_info,
            resume_session_id: input.resume_session_id,
            resume_method: None,
            interrupt_prompt_on_cancel: input.interrupt_prompt_on_cancel,
            cancel_behavior: None,
            cancel_meta: None,
            initialize_meta: None,
            auth_method_id: None,
            session_load_replay_idle_readiness: None,
            own_detached_process_group: None,
            own_descendant_process_groups: None,
            process_group_platform: None,
            custom_models: None,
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
        }
    }
}

/// `AcpSessionRuntime.layer`, built: the runtime service of one agent process.
pub type AcpSessionRuntimeLayer =
    AcpTask<AcpSessionRuntimeOptions, Result<AcpRuntimeRef, AcpError>>;

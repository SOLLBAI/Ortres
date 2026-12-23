#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! The functions of the `openSession` closure that another part of the closure calls, one trait
//! per issue. TypeScript reaches them through the closure (several through late-bound `let`s);
//! here they go through `AcpSession::parts`, which also gives the recursion a boxed future.
//!
//! No method has a default body: a type is [`AcpSessionParts`] only when every part is ported.

use std::collections::HashMap;
use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::Value;

use super::acp_completed_turn_should_terminalize_tool::{
    AcpCarryoverSubagents, AcpLoadingRole, AcpSubagentRef,
};
use super::acp_model_selection_error::AcpModelSelectionError;
use super::acp_negotiated_flag::AcpSubagentUpdateStatus;
use super::acp_runtime::AcpRuntimeRef;
use super::acp_session::{
    AcpCompactionMarker, AcpNativeChildRef, AcpSession, T3AcpInstructionState,
};
use super::acp_session_scope::AcpScope;
use super::node_status::{
    AcpBackgroundCommandStatus, AcpDeferred, AcpProjectedToolStatus, AcpTurnEndStatus, AcpTurnRef,
    PromptOutcomeCheck,
};
use super::{AcpAdapterV2UserInputRequest, AcpBackgroundTaskStatus, AcpUserInputResponse};
use crate::acp_session_update::AcpPlanUpdate;
use crate::acp_tool_call::AcpToolCallState;
use crate::adapter_event::{OrchestrationV2ProviderFailure, ThreadDisposition};
use crate::provider_acp_registry::server_probe::acp_registry_probe_result::AcpSessionRuntimeStartResult;
use crate::provider_adapter_error::ProviderAdapterV2Error;
use crate::provider_adapter_input::{
    ProviderAdapterV2RuntimePolicy, ProviderAdapterV2SteerInput, ProviderAdapterV2TurnInput,
    ProviderApprovalDecision,
};
use crate::provider_core::server_app_context::AppContextEntry;
use crate::provider_options::{ModelSelection, ProviderOptionSelection};
use crate::server_acp_session_router::AcpError;
use crate::server_mcp_over_acp_bridge::AcpMcpOverAcpBridge;

pub type AcpSessionRef = Arc<AcpSession>;

/// The error union `AcpError | AcpModelSelectionError` of the configuration functions.
#[derive(Debug, thiserror::Error)]
pub enum AcpSessionConfigureError {
    #[error(transparent)]
    Acp(#[from] AcpError),
    #[error(transparent)]
    ModelSelection(#[from] AcpModelSelectionError),
}

/// The error union of `activateSession`: `AcpError | ProviderAdapterProtocolError`.
#[derive(Debug, thiserror::Error)]
pub enum AcpActivateSessionError {
    #[error(transparent)]
    Acp(#[from] AcpError),
    #[error(transparent)]
    Protocol(ProviderAdapterV2Error),
}

/// `emitNotice`'s `notice`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpNotice {
    pub title: String,
    pub description: Option<String>,
}

/// `applyLateBackgroundMutation`'s `mutation`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpLateBackgroundMutation {
    pub task_id: String,
    pub status: AcpBackgroundTaskStatus,
}

/// `finishRegisteredBackgroundTool`'s `mutation`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpFinishedBackgroundTool {
    pub task_id: String,
    pub status: AcpBackgroundCommandStatus,
    pub output: Option<String>,
}

/// What `bufferPostSettleWake` returns.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AcpPostSettleWake {
    pub buffered: bool,
    pub offer_continuation: bool,
    pub stop_processing: bool,
}

/// What `beginApprovalRequest` returns.
#[derive(Clone)]
pub struct AcpBegunApproval {
    pub context: AcpTurnRef,
    pub decision: AcpDeferred<ProviderApprovalDecision>,
    pub native_response_acknowledgement: AcpDeferred<Result<(), AcpError>>,
    pub request_id: String,
    pub transport_request_id: String,
}

/// `wireAcpRuntimeHandlers`' `handlerOptions`; a TypeScript `undefined` is `true`.
#[derive(Clone)]
pub struct AcpHandlerOptions {
    pub session_updates: bool,
    pub terminals: bool,
    pub mcp: bool,
    pub scope: Option<AcpScope>,
}

impl Default for AcpHandlerOptions {
    fn default() -> Self {
        Self {
            session_updates: true,
            terminals: true,
            mcp: true,
            scope: None,
        }
    }
}

/// `startReplacementAcpRuntime`'s `commitSessionState`.
pub type AcpCommitSessionState =
    Box<dyn FnOnce(AcpSessionRuntimeStartResult) -> BoxFuture<'static, ()> + Send>;

/// `finalizeTurn`'s `options`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AcpFinalizeTurnOptions {
    pub child_turns_continue: bool,
    /// `None` is `"reusable"`.
    pub thread_disposition: Option<ThreadDisposition>,
}

/// What `resolvePromptParts` returns.
#[derive(Debug, Clone, PartialEq)]
pub struct AcpPromptParts {
    /// `ContentBlock` values.
    pub prompt: Vec<Value>,
    pub instruction_state: Option<T3AcpInstructionState>,
    pub runtime_instructions: Option<String>,
    pub app_context_entries: Vec<AppContextEntry>,
    pub compaction_marker: Option<AcpCompactionMarker>,
}

/// `commitAcpAppContext`'s `input`.
#[derive(Clone)]
pub struct AcpAppContextCommit {
    pub context: AcpTurnRef,
    pub entries: Vec<AppContextEntry>,
    pub compaction_marker: Option<AcpCompactionMarker>,
    pub sequence: u64,
}

/// `followPrompt`'s `settle.appContext`.
#[derive(Debug, Clone, PartialEq)]
pub struct AcpPromptAppContext {
    pub entries: Vec<AppContextEntry>,
    pub offered: Option<Arc<HashMap<String, String>>>,
    pub before: Option<Arc<HashMap<String, String>>>,
    pub compaction_marker: Option<AcpCompactionMarker>,
    pub sequence: u64,
}

/// `followPrompt`'s `settle`.
pub struct AcpPromptSettle {
    pub generation: u64,
    pub check_prompt_outcome: Option<PromptOutcomeCheck>,
    pub prompt_parts: Option<AcpPromptParts>,
    pub app_context: Option<AcpPromptAppContext>,
    /// `settle.compactSession !== undefined`: the prompt is the flavor's own compaction.
    pub compact_session: bool,
}

/// `followPrompt`'s `prompt`: gets `superseded`, resolves to the `PromptResponse`.
pub type AcpPromptEffect = Box<
    dyn FnOnce(Arc<dyn Fn() -> bool + Send + Sync>) -> BoxFuture<'static, Result<Value, AcpError>>
        + Send,
>;

/// #2405, `native_child.rs`.
pub trait AcpNativeChildPart: Send + Sync {
    fn has_working_descendant(&self, session: &AcpSessionRef, session_id: &str) -> bool;
    fn publish_native_child_status<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        child: &'a AcpNativeChildRef,
        status: AcpSubagentUpdateStatus,
    ) -> BoxFuture<'a, ()>;
    fn sync_native_children<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
    ) -> BoxFuture<'a, ()>;
    fn follow_native_child<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        notification: &'a Value,
        context: Option<&'a AcpTurnRef>,
    ) -> BoxFuture<'a, bool>;
    fn has_deferred_background_work(
        &self,
        session: &AcpSessionRef,
        context: &AcpTurnRef,
        ignore_tool: Option<&(dyn Fn(&AcpToolCallState) -> bool + Send + Sync)>,
    ) -> bool;
    fn idle_reported_subagents<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
    ) -> BoxFuture<'a, ()>;
    fn has_surviving_background_work(&self, session: &AcpSessionRef, context: &AcpTurnRef) -> bool;
    fn rearm_deferred_finalize<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
    ) -> BoxFuture<'a, ()>;
    fn mark_awaiting_background_hydration<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
        task_id: &'a str,
    ) -> BoxFuture<'a, ()>;
}

/// #2406, `mark_pending_injected_report.rs`.
pub trait AcpEmitToolPart: Send + Sync {
    fn mark_pending_injected_report<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
        task_id: &'a str,
    ) -> BoxFuture<'a, ()>;
    fn clear_mid_turn_unreported_task_ids(&self, session: &AcpSessionRef, task_ids: &[String]);
    fn emit_tool<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
        incoming: AcpToolCallState,
        projected_status: Option<AcpProjectedToolStatus>,
        raw_payload: Option<Value>,
    ) -> BoxFuture<'a, ()>;
}

/// #2407, `emit_notice.rs`.
pub trait AcpEmitNoticePart: Send + Sync {
    fn emit_notice<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
        notice: AcpNotice,
    ) -> BoxFuture<'a, ()>;
    fn emit_plan<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
        update: AcpPlanUpdate,
        session_scoped: bool,
    ) -> BoxFuture<'a, ()>;
    /// `replace` is `false` when TypeScript omits it.
    fn append_loaded_history<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        notification: &'a Value,
        role: AcpLoadingRole,
        text: &'a str,
        replace: bool,
    ) -> BoxFuture<'a, ()>;
    fn offer_continuation_run<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        session_id: &'a str,
    ) -> BoxFuture<'a, bool>;
    fn apply_late_background_mutation<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        session_id: &'a str,
        mutation: AcpLateBackgroundMutation,
    ) -> BoxFuture<'a, ()>;
    fn finish_registered_background_tool<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        mutation: AcpFinishedBackgroundTool,
    ) -> BoxFuture<'a, ()>;
    fn project_detached_background_command<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        notification: &'a Value,
        active: Option<&'a AcpTurnRef>,
    ) -> BoxFuture<'a, bool>;
    fn buffer_post_settle_wake<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        notification: &'a Value,
    ) -> BoxFuture<'a, AcpPostSettleWake>;
}

/// #2408, `apply_finalized_active_turn_subagent_terminal.rs`.
pub trait AcpSessionUpdatePart: Send + Sync {
    /// `error` is `PromptResponse["error"]`.
    fn stop_reason_failure(
        &self,
        session: &AcpSessionRef,
        stop_reason: Option<&str>,
        error: Option<&Value>,
    ) -> Option<OrchestrationV2ProviderFailure>;
    fn settle_idle_work<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
    ) -> BoxFuture<'a, ()>;
    fn await_request_turn<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        generation: u64,
    ) -> BoxFuture<'a, bool>;
    fn holding_agent_request<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        generation: u64,
        effect: BoxFuture<'a, Result<Value, AcpError>>,
    ) -> BoxFuture<'a, Result<Value, AcpError>>;
    fn record_loaded_history<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        notification: &'a Value,
        live: bool,
    ) -> BoxFuture<'a, ()>;
    fn handle_session_update<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        notification: &'a Value,
    ) -> BoxFuture<'a, ()>;
}

/// #2409, `active_context.rs`. A subagent `status` is an `OrchestrationV2Subagent["status"]`.
pub trait AcpRequestPart: Send + Sync {
    fn active_context(&self, session: &AcpSessionRef) -> Result<AcpTurnRef, AcpError>;
    /// `params` is a `RequestPermissionRequest`.
    fn begin_approval_request<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
        params: &'a Value,
        generation: u64,
        transport_request_id: &'a str,
    ) -> BoxFuture<'a, AcpBegunApproval>;
    fn request_user_input_with_admission<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        generation: u64,
        request: BoxFuture<'a, AcpAdapterV2UserInputRequest>,
        transport_request_id: &'a str,
    ) -> BoxFuture<'a, Result<AcpUserInputResponse, AcpError>>;
    /// `stop_mcp_calls` is `true` when TypeScript omits it.
    fn cancel_pending_runtime_requests<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        stop_mcp_calls: bool,
    ) -> BoxFuture<'a, ()>;
    /// `result_override`: `None` is `undefined`, `Some(None)` is `null`.
    fn mutate_carryover_subagent_status<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        subagent: &'a AcpSubagentRef,
        status: AcpSubagentUpdateStatus,
        result_override: Option<Option<String>>,
    ) -> BoxFuture<'a, ()>;
    /// `result_override` as above.
    fn project_carryover_subagent_status<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        subagent: &'a AcpSubagentRef,
        status: AcpSubagentUpdateStatus,
        result_override: Option<Option<String>>,
    ) -> BoxFuture<'a, ()>;
}

/// #2410, `update_carryover_subagent_status.rs`.
pub trait AcpProjectionPart: Send + Sync {
    /// `result` as in `mutate_carryover_subagent_status`; `project` is `true` when omitted.
    fn update_carryover_subagent_status<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        native_id_or_child_session_id: &'a str,
        status: AcpSubagentUpdateStatus,
        result: Option<Option<String>>,
        project: bool,
    ) -> BoxFuture<'a, bool>;
    fn apply_finalized_active_turn_subagent_terminal<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
        notification: &'a Value,
    ) -> BoxFuture<'a, bool>;
    fn project_deferred_carryover_terminals<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        subagents: Vec<AcpSubagentRef>,
    ) -> BoxFuture<'a, ()>;
    fn terminalize_carryover_subagents<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        carryover: Option<AcpCarryoverSubagents>,
    ) -> BoxFuture<'a, ()>;
    fn project_acp_runtime_session_update_effect<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        raw_notification: Value,
    ) -> BoxFuture<'a, Result<(), AcpError>>;
    fn project_acp_runtime_session_update<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        generation: u64,
        notification: Value,
    ) -> BoxFuture<'a, Result<(), AcpError>>;
    fn wire_acp_runtime_terminal_handlers<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        target_runtime: &'a AcpRuntimeRef,
    ) -> BoxFuture<'a, ()>;
    fn wire_acp_runtime_mcp_handlers<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        target_runtime: &'a AcpRuntimeRef,
        mcp_bridge: Option<AcpMcpOverAcpBridge>,
    ) -> BoxFuture<'a, ()>;
    fn wire_acp_runtime_handlers<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        target_runtime: &'a AcpRuntimeRef,
        handler_generation: u64,
        handler_options: AcpHandlerOptions,
    ) -> BoxFuture<'a, Result<(), AcpError>>;
}

/// #2411, `make_runtime_mcp_bridge.rs`.
pub trait AcpRuntimeStartPart: Send + Sync {
    fn restart_acp_runtime<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        thread_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), AcpError>>;
    fn start_replacement_acp_runtime<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        thread_id: Option<&'a str>,
        commit_session_state: AcpCommitSessionState,
    ) -> BoxFuture<'a, Result<AcpSessionRuntimeStartResult, AcpError>>;
    fn commit_replacement_session<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        thread_id: Option<&'a str>,
        candidate: AcpSessionRuntimeStartResult,
    ) -> BoxFuture<'a, ()>;
    fn activate_session<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        session_id: &'a str,
        thread_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<AcpSessionRuntimeStartResult, AcpActivateSessionError>>;
    fn validate_model_selection<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        model_selection: &'a ModelSelection,
    ) -> BoxFuture<'a, Result<(), AcpSessionConfigureError>>;
    /// `unset_option_defaults` is empty when TypeScript omits it.
    fn configure_session<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        start_result: &'a AcpSessionRuntimeStartResult,
        model_selection: &'a ModelSelection,
        runtime_policy: &'a ProviderAdapterV2RuntimePolicy,
        unset_option_defaults: Vec<ProviderOptionSelection>,
    ) -> BoxFuture<'a, Result<(), AcpSessionConfigureError>>;
}

/// #2412, `created_at.rs`.
pub trait AcpFinalizePart: Send + Sync {
    /// Does nothing until `provider_session` is set.
    fn refresh_model_switch_capability<'a>(
        &'a self,
        session: &'a AcpSessionRef,
    ) -> BoxFuture<'a, ()>;
    /// Does nothing until `provider_session` is set.
    fn report_startup_phase<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        phase: Option<&'a str>,
    ) -> BoxFuture<'a, ()>;
    /// `status` is an `OrchestrationV2ProviderTurn["status"]`; returns that provider turn.
    fn provider_turn_payload(
        &self,
        session: &AcpSessionRef,
        context: &AcpTurnRef,
        status: &str,
        completed_at: Option<&str>,
    ) -> Value;
    /// TypeScript's defaults are `Completed` and `unstarted_only: false`.
    fn terminalize_open_foreground_tools<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
        status: AcpBackgroundCommandStatus,
        unstarted_only: bool,
    ) -> BoxFuture<'a, ()>;
    fn prompt_still_runs_after_hold<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
    ) -> BoxFuture<'a, bool>;
    fn quarantine_stopped_run<'a>(&'a self, session: &'a AcpSessionRef) -> BoxFuture<'a, ()>;
    fn finalize_turn<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
        status: AcpTurnEndStatus,
        failure: Option<OrchestrationV2ProviderFailure>,
        options: AcpFinalizeTurnOptions,
    ) -> BoxFuture<'a, ()>;
    fn schedule_deferred_finalize<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
    ) -> BoxFuture<'a, ()>;
    fn schedule_post_settle_hold_expiry<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
    ) -> BoxFuture<'a, ()>;
}

/// #2413, `prompt_inactivity_paused.rs`. Attachments are `ChatAttachment` values, blocks
/// `ContentBlock` values.
pub trait AcpPromptPart: Send + Sync {
    fn watch_prompt_inactivity<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
        generation: u64,
        timeout_millis: i64,
        check_prompt_outcome: Option<PromptOutcomeCheck>,
    ) -> BoxFuture<'a, ()>;
    fn image_attachment_blocks<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        attachments: &'a [Value],
    ) -> BoxFuture<'a, Result<Vec<Value>, ProviderAdapterV2Error>>;
    fn prompt_attachment_blocks<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        message_text: &'a str,
        attachments: &'a [Value],
    ) -> BoxFuture<'a, Result<Vec<Value>, ProviderAdapterV2Error>>;
    fn resolve_prompt_parts<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        turn_input: &'a ProviderAdapterV2TurnInput,
        session_id: &'a str,
    ) -> BoxFuture<'a, Result<AcpPromptParts, ProviderAdapterV2Error>>;
    fn restart_runtime_after_teardown_if_required<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        thread_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<bool, AcpError>>;
    fn commit_acp_app_context<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        input: AcpAppContextCommit,
    ) -> BoxFuture<'a, ()>;
    /// `'static`: the callers fork it in `session_scope`.
    fn follow_prompt(
        &self,
        session: &AcpSessionRef,
        context: &AcpTurnRef,
        prompt: AcpPromptEffect,
        settle: AcpPromptSettle,
    ) -> BoxFuture<'static, ()>;
    /// Ported with #2414.
    fn steer_with_prompt<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        turn_input: ProviderAdapterV2SteerInput,
    ) -> BoxFuture<'a, Result<(), ProviderAdapterV2Error>>;
}

pub trait AcpSessionParts:
    AcpNativeChildPart
    + AcpEmitToolPart
    + AcpEmitNoticePart
    + AcpSessionUpdatePart
    + AcpRequestPart
    + AcpProjectionPart
    + AcpRuntimeStartPart
    + AcpFinalizePart
    + AcpPromptPart
{
}

impl<T> AcpSessionParts for T where
    T: AcpNativeChildPart
        + AcpEmitToolPart
        + AcpEmitNoticePart
        + AcpSessionUpdatePart
        + AcpRequestPart
        + AcpProjectionPart
        + AcpRuntimeStartPart
        + AcpFinalizePart
        + AcpPromptPart
{
}

/// The production value of `AcpSession::parts`. Each issue implements its trait for it in its own
/// file; with the last one it becomes an [`AcpSessionParts`].
pub struct AcpAdapterParts;

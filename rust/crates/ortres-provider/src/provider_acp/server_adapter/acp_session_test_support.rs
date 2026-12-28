#![cfg(test)]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! Test doubles for `AcpSession`: a host with a hand-driven clock, plain ids, and parts that
//! record which function was called.

use std::any::Any;
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::ready;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::acp_completed_turn_should_terminalize_tool::{
    AcpCarryoverSubagents, AcpLoadingRole, AcpSubagentRef, ActiveAcpSubagent,
};
use super::acp_mcp_call_launcher::AcpMcpContext;
use super::acp_negotiated_flag::AcpSubagentUpdateStatus;
use super::acp_runtime::*;
use super::acp_session::{
    AcpIdAllocator, AcpNativeChildRef, AcpSession, AcpSessionFlavor, AcpSessionHost,
    AcpSessionInput, AcpSessionOptions, T3AcpInstructionState,
};
use super::acp_session_parts::*;
use super::acp_session_scope::{AcpScope, lock};
use super::node_status::{
    AcpBackgroundCommandStatus, AcpDeferred, AcpOrderedMap, AcpPlans, AcpProjectedToolStatus,
    AcpToolState, AcpTurnEndStatus, AcpTurnRef, ActiveAcpTurn, ActiveTextStream,
    PromptOutcomeCheck,
};
use super::{
    AcpAdapterV2UserInputRequest, AcpBackgroundTaskStatus, AcpCallback, AcpUserInputResponse,
};
use crate::acp_session_config::AcpSessionModeState;
use crate::acp_session_update::AcpPlanUpdate;
use crate::acp_tool_call::AcpToolCallState;
use crate::adapter_event::OrchestrationV2ProviderFailure;
use crate::adapter_event::ProviderAdapterV2Event;
use crate::provider_acp::server_client_terminals::AcpClientTerminalsServices;
use crate::provider_acp_registry::server_probe::acp_registry_probe_result::AcpSessionRuntimeStartResult;
use crate::provider_adapter_error::ProviderAdapterV2Error;
use crate::provider_adapter_input::ProviderAdapterV2OpenSessionInput;
use crate::provider_adapter_input::ProviderAdapterV2SteerInput;
use crate::provider_adapter_input::{ProviderAdapterV2RuntimePolicy, ProviderAdapterV2TurnInput};
use crate::provider_options::OptionValue;
use crate::provider_options::{ModelSelection, ProviderOptionSelection};
use crate::server_acp_session_router::{AcpError, AcpRequestContext};
use crate::server_acp_session_runtime::AcpProcessGroupTerminationError;
use crate::server_mcp_over_acp_bridge::AcpMcpOverAcpBridge;
use crate::server_mcp_provider_sessions::make as make_mcp_sessions;
use ortres_shared::node_runtime::SelfInvocation;

/// Records calls by function name. A function that returns a value takes the next answer queued
/// for it and panics without one.
#[derive(Default)]
pub struct RecordingParts {
    calls: Mutex<Vec<&'static str>>,
    arguments: Mutex<Vec<(&'static str, Value)>>,
    answers: Mutex<HashMap<&'static str, VecDeque<Box<dyn Any + Send>>>>,
}

impl RecordingParts {
    pub fn calls(&self) -> Vec<&'static str> {
        lock(&self.calls).clone()
    }

    pub fn take_calls(&self) -> Vec<&'static str> {
        std::mem::take(&mut *lock(&self.calls))
    }

    /// The arguments of every call of `function`, in order. Only some functions keep them.
    pub fn arguments(&self, function: &str) -> Vec<Value> {
        lock(&self.arguments)
            .iter()
            .filter(|(name, _)| *name == function)
            .map(|(_, arguments)| arguments.clone())
            .collect()
    }

    /// `answer` must have the function's exact (awaited) return type.
    pub fn queue<T: Send + 'static>(&self, function: &'static str, answer: T) {
        lock(&self.answers)
            .entry(function)
            .or_default()
            .push_back(Box::new(answer));
    }

    fn record_with(&self, function: &'static str, arguments: Value) {
        self.record(function);
        lock(&self.arguments).push((function, arguments));
    }

    fn record(&self, function: &'static str) {
        lock(&self.calls).push(function);
    }

    fn answer<T: 'static>(&self, function: &'static str) -> T {
        self.record(function);
        self.take_answer(function)
    }

    fn take_answer<T: 'static>(&self, function: &'static str) -> T {
        let answer = lock(&self.answers)
            .get_mut(function)
            .and_then(VecDeque::pop_front)
            .unwrap_or_else(|| panic!("no answer queued for {function}"));
        *answer
            .downcast()
            .unwrap_or_else(|_| panic!("wrong answer type for {function}"))
    }
}

fn background_status(status: AcpBackgroundCommandStatus) -> &'static str {
    match status {
        AcpBackgroundCommandStatus::Completed => "completed",
        AcpBackgroundCommandStatus::Failed => "failed",
    }
}

impl AcpNativeChildPart for RecordingParts {
    fn has_working_descendant(&self, _session: &AcpSessionRef, _session_id: &str) -> bool {
        self.answer("has_working_descendant")
    }
    fn publish_native_child_status<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _child: &'a AcpNativeChildRef,
        _status: AcpSubagentUpdateStatus,
    ) -> BoxFuture<'a, ()> {
        self.record("publish_native_child_status");
        Box::pin(ready(()))
    }
    fn sync_native_children<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _context: &'a AcpTurnRef,
    ) -> BoxFuture<'a, ()> {
        self.record("sync_native_children");
        Box::pin(ready(()))
    }
    fn follow_native_child<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _notification: &'a Value,
        _context: Option<&'a AcpTurnRef>,
    ) -> BoxFuture<'a, bool> {
        let answer = self.answer("follow_native_child");
        Box::pin(ready(answer))
    }
    fn has_deferred_background_work(
        &self,
        _session: &AcpSessionRef,
        _context: &AcpTurnRef,
        _ignore_tool: Option<&(dyn Fn(&AcpToolCallState) -> bool + Send + Sync)>,
    ) -> bool {
        self.answer("has_deferred_background_work")
    }
    fn idle_reported_subagents<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _context: &'a AcpTurnRef,
    ) -> BoxFuture<'a, ()> {
        self.record("idle_reported_subagents");
        Box::pin(ready(()))
    }
    fn has_surviving_background_work(
        &self,
        _session: &AcpSessionRef,
        _context: &AcpTurnRef,
    ) -> bool {
        self.answer("has_surviving_background_work")
    }
    fn rearm_deferred_finalize<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _context: &'a AcpTurnRef,
    ) -> BoxFuture<'a, ()> {
        self.record("rearm_deferred_finalize");
        Box::pin(ready(()))
    }
    fn mark_awaiting_background_hydration<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _context: &'a AcpTurnRef,
        task_id: &'a str,
    ) -> BoxFuture<'a, ()> {
        self.record_with(
            "mark_awaiting_background_hydration",
            json!({"taskId": task_id}),
        );
        Box::pin(ready(()))
    }
}

impl AcpEmitToolPart for RecordingParts {
    fn mark_pending_injected_report<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _context: &'a AcpTurnRef,
        task_id: &'a str,
    ) -> BoxFuture<'a, ()> {
        self.record_with("mark_pending_injected_report", json!({"taskId": task_id}));
        Box::pin(ready(()))
    }
    fn clear_mid_turn_unreported_task_ids(&self, _session: &AcpSessionRef, task_ids: &[String]) {
        self.record_with(
            "clear_mid_turn_unreported_task_ids",
            json!({"taskIds": task_ids}),
        );
    }
    fn emit_tool<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _context: &'a AcpTurnRef,
        incoming: AcpToolCallState,
        projected_status: Option<AcpProjectedToolStatus>,
        raw_payload: Option<Value>,
    ) -> BoxFuture<'a, ()> {
        self.record_with("emit_tool", json!({"tool": incoming.to_json(), "projectedStatus": projected_status.map(AcpProjectedToolStatus::as_str), "rawPayload": raw_payload}));
        Box::pin(ready(()))
    }
}

impl AcpEmitNoticePart for RecordingParts {
    fn emit_notice<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _context: &'a AcpTurnRef,
        notice: AcpNotice,
    ) -> BoxFuture<'a, ()> {
        self.record_with(
            "emit_notice",
            json!({"title": notice.title, "description": notice.description}),
        );
        Box::pin(ready(()))
    }
    fn emit_plan<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _context: &'a AcpTurnRef,
        update: AcpPlanUpdate,
        session_scoped: bool,
    ) -> BoxFuture<'a, ()> {
        self.record_with(
            "emit_plan",
            json!({"update": update.to_json(), "sessionScoped": session_scoped}),
        );
        Box::pin(ready(()))
    }
    fn append_loaded_history<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _notification: &'a Value,
        role: AcpLoadingRole,
        text: &'a str,
        replace: bool,
    ) -> BoxFuture<'a, ()> {
        self.record_with("append_loaded_history", json!({"role": match role { AcpLoadingRole::User => "user", AcpLoadingRole::Assistant => "assistant", AcpLoadingRole::Thought => "thought" }, "text": text, "replace": replace}));
        Box::pin(ready(()))
    }
    fn offer_continuation_run<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _session_id: &'a str,
    ) -> BoxFuture<'a, bool> {
        let answer = self.answer("offer_continuation_run");
        Box::pin(ready(answer))
    }
    fn apply_late_background_mutation<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _session_id: &'a str,
        mutation: AcpLateBackgroundMutation,
    ) -> BoxFuture<'a, ()> {
        self.record_with("apply_late_background_mutation", json!({"taskId": mutation.task_id, "status": match mutation.status { AcpBackgroundTaskStatus::Running => "running", AcpBackgroundTaskStatus::Completed => "completed", AcpBackgroundTaskStatus::Failed => "failed" }}));
        Box::pin(ready(()))
    }
    fn finish_registered_background_tool<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        mutation: AcpFinishedBackgroundTool,
    ) -> BoxFuture<'a, ()> {
        self.record_with("finish_registered_background_tool", json!({"taskId": mutation.task_id, "status": background_status(mutation.status), "output": mutation.output}));
        Box::pin(ready(()))
    }
    fn project_detached_background_command<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _notification: &'a Value,
        _active: Option<&'a AcpTurnRef>,
    ) -> BoxFuture<'a, bool> {
        let answer = self.answer("project_detached_background_command");
        Box::pin(ready(answer))
    }
    fn buffer_post_settle_wake<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _notification: &'a Value,
    ) -> BoxFuture<'a, AcpPostSettleWake> {
        let answer = self.answer("buffer_post_settle_wake");
        Box::pin(ready(answer))
    }
}

impl AcpSessionUpdatePart for RecordingParts {
    fn stop_reason_failure(
        &self,
        _session: &AcpSessionRef,
        _stop_reason: Option<&str>,
        _error: Option<&Value>,
    ) -> Option<OrchestrationV2ProviderFailure> {
        self.answer("stop_reason_failure")
    }
    fn settle_idle_work<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _context: &'a AcpTurnRef,
    ) -> BoxFuture<'a, ()> {
        self.record("settle_idle_work");
        Box::pin(ready(()))
    }
    fn await_request_turn<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _generation: u64,
    ) -> BoxFuture<'a, bool> {
        let answer = self.answer("await_request_turn");
        Box::pin(ready(answer))
    }
    fn holding_agent_request<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _generation: u64,
        _effect: BoxFuture<'a, Result<Value, AcpError>>,
    ) -> BoxFuture<'a, Result<Value, AcpError>> {
        let answer = self.answer("holding_agent_request");
        Box::pin(ready(answer))
    }
    fn record_loaded_history<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _notification: &'a Value,
        _live: bool,
    ) -> BoxFuture<'a, ()> {
        self.record("record_loaded_history");
        Box::pin(ready(()))
    }
    fn handle_session_update<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _notification: &'a Value,
    ) -> BoxFuture<'a, ()> {
        self.record("handle_session_update");
        Box::pin(ready(()))
    }
}

impl AcpRequestPart for RecordingParts {
    fn active_context(&self, _session: &AcpSessionRef) -> Result<AcpTurnRef, AcpError> {
        self.answer("active_context")
    }
    fn begin_approval_request<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _context: &'a AcpTurnRef,
        _params: &'a Value,
        _generation: u64,
        _transport_request_id: &'a str,
    ) -> BoxFuture<'a, AcpBegunApproval> {
        let answer = self.answer("begin_approval_request");
        Box::pin(ready(answer))
    }
    fn request_user_input_with_admission<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _generation: u64,
        _request: BoxFuture<'a, AcpAdapterV2UserInputRequest>,
        _transport_request_id: &'a str,
    ) -> BoxFuture<'a, Result<AcpUserInputResponse, AcpError>> {
        let answer = self.answer("request_user_input_with_admission");
        Box::pin(ready(answer))
    }
    fn cancel_pending_runtime_requests<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _stop_mcp_calls: bool,
    ) -> BoxFuture<'a, ()> {
        self.record("cancel_pending_runtime_requests");
        Box::pin(ready(()))
    }
    fn mutate_carryover_subagent_status<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _subagent: &'a AcpSubagentRef,
        _status: AcpSubagentUpdateStatus,
        _result_override: Option<Option<String>>,
    ) -> BoxFuture<'a, ()> {
        self.record("mutate_carryover_subagent_status");
        Box::pin(ready(()))
    }
    fn project_carryover_subagent_status<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _subagent: &'a AcpSubagentRef,
        _status: AcpSubagentUpdateStatus,
        _result_override: Option<Option<String>>,
    ) -> BoxFuture<'a, ()> {
        self.record("project_carryover_subagent_status");
        Box::pin(ready(()))
    }
}

impl AcpProjectionPart for RecordingParts {
    fn update_carryover_subagent_status<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _native_id_or_child_session_id: &'a str,
        _status: AcpSubagentUpdateStatus,
        _result: Option<Option<String>>,
        _project: bool,
    ) -> BoxFuture<'a, bool> {
        let answer = self.answer("update_carryover_subagent_status");
        Box::pin(ready(answer))
    }
    fn apply_finalized_active_turn_subagent_terminal<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _context: &'a AcpTurnRef,
        _notification: &'a Value,
    ) -> BoxFuture<'a, bool> {
        let answer = self.answer("apply_finalized_active_turn_subagent_terminal");
        Box::pin(ready(answer))
    }
    fn project_deferred_carryover_terminals<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _subagents: Vec<AcpSubagentRef>,
    ) -> BoxFuture<'a, ()> {
        self.record("project_deferred_carryover_terminals");
        Box::pin(ready(()))
    }
    fn terminalize_carryover_subagents<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _carryover: Option<AcpCarryoverSubagents>,
    ) -> BoxFuture<'a, ()> {
        self.record("terminalize_carryover_subagents");
        Box::pin(ready(()))
    }
    fn project_acp_runtime_session_update_effect<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _raw_notification: Value,
    ) -> BoxFuture<'a, Result<(), AcpError>> {
        let answer = self.answer("project_acp_runtime_session_update_effect");
        Box::pin(ready(answer))
    }
    fn project_acp_runtime_session_update<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _generation: u64,
        _notification: Value,
    ) -> BoxFuture<'a, Result<(), AcpError>> {
        let answer = self.answer("project_acp_runtime_session_update");
        Box::pin(ready(answer))
    }
    fn wire_acp_runtime_terminal_handlers<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _target_runtime: &'a AcpRuntimeRef,
    ) -> BoxFuture<'a, ()> {
        self.record("wire_acp_runtime_terminal_handlers");
        Box::pin(ready(()))
    }
    fn wire_acp_runtime_mcp_handlers<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _target_runtime: &'a AcpRuntimeRef,
        _mcp_bridge: Option<AcpMcpOverAcpBridge>,
    ) -> BoxFuture<'a, ()> {
        self.record("wire_acp_runtime_mcp_handlers");
        Box::pin(ready(()))
    }
    fn wire_acp_runtime_handlers<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _target_runtime: &'a AcpRuntimeRef,
        _handler_generation: u64,
        _handler_options: AcpHandlerOptions,
    ) -> BoxFuture<'a, Result<(), AcpError>> {
        let answer = self.answer("wire_acp_runtime_handlers");
        Box::pin(ready(answer))
    }
}

impl AcpRuntimeStartPart for RecordingParts {
    fn restart_acp_runtime<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _thread_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), AcpError>> {
        let answer = self.answer("restart_acp_runtime");
        Box::pin(ready(answer))
    }
    fn start_replacement_acp_runtime<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _thread_id: Option<&'a str>,
        _commit_session_state: AcpCommitSessionState,
    ) -> BoxFuture<'a, Result<AcpSessionRuntimeStartResult, AcpError>> {
        let answer = self.answer("start_replacement_acp_runtime");
        Box::pin(ready(answer))
    }
    fn commit_replacement_session<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _thread_id: Option<&'a str>,
        _candidate: AcpSessionRuntimeStartResult,
    ) -> BoxFuture<'a, ()> {
        self.record("commit_replacement_session");
        Box::pin(ready(()))
    }
    fn activate_session<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _session_id: &'a str,
        _thread_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<AcpSessionRuntimeStartResult, AcpActivateSessionError>> {
        let answer = self.answer("activate_session");
        Box::pin(ready(answer))
    }
    fn validate_model_selection<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _model_selection: &'a ModelSelection,
    ) -> BoxFuture<'a, Result<(), AcpSessionConfigureError>> {
        let answer = self.answer("validate_model_selection");
        Box::pin(ready(answer))
    }
    fn configure_session<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _start_result: &'a AcpSessionRuntimeStartResult,
        _model_selection: &'a ModelSelection,
        _runtime_policy: &'a ProviderAdapterV2RuntimePolicy,
        _unset_option_defaults: Vec<ProviderOptionSelection>,
    ) -> BoxFuture<'a, Result<(), AcpSessionConfigureError>> {
        let answer = self.answer("configure_session");
        Box::pin(ready(answer))
    }
}

impl AcpFinalizePart for RecordingParts {
    fn refresh_model_switch_capability<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
    ) -> BoxFuture<'a, ()> {
        self.record("refresh_model_switch_capability");
        Box::pin(ready(()))
    }
    fn report_startup_phase<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _phase: Option<&'a str>,
    ) -> BoxFuture<'a, ()> {
        self.record("report_startup_phase");
        Box::pin(ready(()))
    }
    fn provider_turn_payload(
        &self,
        _session: &AcpSessionRef,
        _context: &AcpTurnRef,
        _status: &str,
        _completed_at: Option<&str>,
    ) -> Value {
        self.answer("provider_turn_payload")
    }
    fn terminalize_open_foreground_tools<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _context: &'a AcpTurnRef,
        status: AcpBackgroundCommandStatus,
        unstarted_only: bool,
    ) -> BoxFuture<'a, ()> {
        self.record_with(
            "terminalize_open_foreground_tools",
            json!({"status": background_status(status), "unstartedOnly": unstarted_only}),
        );
        Box::pin(ready(()))
    }
    fn prompt_still_runs_after_hold<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _context: &'a AcpTurnRef,
    ) -> BoxFuture<'a, bool> {
        let answer = self.answer("prompt_still_runs_after_hold");
        Box::pin(ready(answer))
    }
    fn quarantine_stopped_run<'a>(&'a self, _session: &'a AcpSessionRef) -> BoxFuture<'a, ()> {
        self.record("quarantine_stopped_run");
        Box::pin(ready(()))
    }
    fn finalize_turn<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _context: &'a AcpTurnRef,
        status: AcpTurnEndStatus,
        failure: Option<OrchestrationV2ProviderFailure>,
        options: AcpFinalizeTurnOptions,
    ) -> BoxFuture<'a, ()> {
        self.record_with("finalize_turn", json!({"status": status.as_str(), "failure": failure, "childTurnsContinue": options.child_turns_continue, "threadDisposition": options.thread_disposition}));
        Box::pin(ready(()))
    }
    fn schedule_deferred_finalize<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _context: &'a AcpTurnRef,
    ) -> BoxFuture<'a, ()> {
        self.record("schedule_deferred_finalize");
        Box::pin(ready(()))
    }
    fn schedule_post_settle_hold_expiry<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _context: &'a AcpTurnRef,
    ) -> BoxFuture<'a, ()> {
        self.record("schedule_post_settle_hold_expiry");
        Box::pin(ready(()))
    }
}

impl AcpPromptPart for RecordingParts {
    fn watch_prompt_inactivity<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _context: &'a AcpTurnRef,
        _generation: u64,
        _timeout_millis: i64,
        _check_prompt_outcome: Option<PromptOutcomeCheck>,
    ) -> BoxFuture<'a, ()> {
        self.record("watch_prompt_inactivity");
        Box::pin(ready(()))
    }
    fn image_attachment_blocks<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _attachments: &'a [Value],
    ) -> BoxFuture<'a, Result<Vec<Value>, ProviderAdapterV2Error>> {
        let answer = self.answer("image_attachment_blocks");
        Box::pin(ready(answer))
    }
    fn prompt_attachment_blocks<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _message_text: &'a str,
        _attachments: &'a [Value],
    ) -> BoxFuture<'a, Result<Vec<Value>, ProviderAdapterV2Error>> {
        let answer = self.answer("prompt_attachment_blocks");
        Box::pin(ready(answer))
    }
    fn resolve_prompt_parts<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _turn_input: &'a ProviderAdapterV2TurnInput,
        _session_id: &'a str,
    ) -> BoxFuture<'a, Result<AcpPromptParts, ProviderAdapterV2Error>> {
        let answer = self.answer("resolve_prompt_parts");
        Box::pin(ready(answer))
    }
    fn restart_runtime_after_teardown_if_required<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _thread_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<bool, AcpError>> {
        let answer = self.answer("restart_runtime_after_teardown_if_required");
        Box::pin(ready(answer))
    }
    fn commit_acp_app_context<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        _input: AcpAppContextCommit,
    ) -> BoxFuture<'a, ()> {
        self.record("commit_acp_app_context");
        Box::pin(ready(()))
    }
    fn follow_prompt(
        &self,
        _session: &AcpSessionRef,
        _context: &AcpTurnRef,
        prompt: AcpPromptEffect,
        settle: AcpPromptSettle,
    ) -> BoxFuture<'static, ()> {
        self.record_with(
            "follow_prompt",
            json!({
                "generation": settle.generation,
                "hasPromptParts": settle.prompt_parts.is_some(),
                "appContextSequence": settle.app_context.map(|sent| sent.sequence),
                "compactSession": settle.compact_session,
            }),
        );
        let prompt = prompt(Arc::new(|| false));
        Box::pin(async move {
            let _ = prompt.await;
        })
    }
    fn steer_with_prompt<'a>(
        &'a self,
        _session: &'a AcpSessionRef,
        turn_input: ProviderAdapterV2SteerInput,
    ) -> BoxFuture<'a, Result<(), ProviderAdapterV2Error>> {
        self.record_with("steer_with_prompt", json!(turn_input));
        let answer = self.take_answer("steer_with_prompt");
        Box::pin(ready(answer))
    }
}

/// Records like [`RecordingParts`] (through `calls`) and keeps the wired handlers.
/// One answer of the agent to `session/prompt`: it sends `updates`, asks for `permission`, waits
/// for `gate`, and then answers.
pub struct ScriptedPrompt {
    pub updates: Vec<Value>,
    pub permission: Option<Value>,
    pub gate: Option<AcpDeferred>,
    pub answer: Result<Value, AcpError>,
    /// The answer still arrives after the process is gone.
    pub outlives_exit: bool,
}

#[derive(Default)]
pub struct RecordingRuntime {
    /// `prompt` plays these first, then the answers queued for it.
    pub prompts: Mutex<VecDeque<ScriptedPrompt>>,
    /// Sent during `start`, as an agent replays a loaded session.
    pub replay: Mutex<Vec<Value>>,
    /// The process is gone: an open scripted prompt fails, as it does in `AcpSessionRuntime`.
    pub exited: AcpDeferred,
    /// When set, `terminate_process_group` waits for it.
    pub teardown_gate: Mutex<Option<AcpDeferred>>,
    /// When set, `cancel` waits for it, as it does for the open prompt with `wait-for-prompt`.
    pub cancel_gate: Mutex<Option<AcpDeferred>>,
    /// When set, `close_session` waits for it.
    pub close_gate: Mutex<Option<AcpDeferred>>,
    /// The `onOutgoingResponse` of the runtime's input.
    pub on_outgoing_response: Mutex<Option<AcpCallback<String>>>,
    pub calls: RecordingParts,
    /// The arguments of the setters and of `prompt`, `load_session` and `resume_session`, in order.
    pub sent: Mutex<Vec<(&'static str, Value)>>,
    pub events: Mutex<Vec<AcpSessionRuntimeEvent>>,
    pub request_handlers: Mutex<HashMap<&'static str, AcpRequestHandler>>,
    pub notification_handlers: Mutex<HashMap<&'static str, AcpNotificationHandler>>,
    pub ext_request_handlers: Mutex<HashMap<String, AcpRequestHandler>>,
    pub ext_notification_handlers: Mutex<HashMap<String, AcpNotificationHandler>>,
}

impl RecordingRuntime {
    pub fn update_handler(&self) -> Option<AcpNotificationHandler> {
        lock(&self.notification_handlers)
            .get("handle_session_update")
            .cloned()
    }
}

fn gated<T: Send + 'static>(gate: &Mutex<Option<AcpDeferred>>, answer: T) -> BoxFuture<'static, T> {
    let gate = lock(gate).clone();
    Box::pin(async move {
        if let Some(gate) = gate {
            gate.wait().await;
        }
        answer
    })
}

impl AcpRuntime for RecordingRuntime {
    fn handle_request_permission(&self, handler: AcpRequestHandler) -> BoxFuture<'static, ()> {
        lock(&self.request_handlers).insert("handle_request_permission", handler);
        Box::pin(ready(()))
    }
    fn handle_elicitation(&self, handler: AcpRequestHandler) -> BoxFuture<'static, ()> {
        lock(&self.request_handlers).insert("handle_elicitation", handler);
        Box::pin(ready(()))
    }
    fn handle_mcp_connect(&self, handler: AcpRequestHandler) -> BoxFuture<'static, ()> {
        lock(&self.request_handlers).insert("handle_mcp_connect", handler);
        Box::pin(ready(()))
    }
    fn handle_mcp_message(&self, handler: AcpRequestHandler) -> BoxFuture<'static, ()> {
        lock(&self.request_handlers).insert("handle_mcp_message", handler);
        Box::pin(ready(()))
    }
    fn handle_mcp_disconnect(&self, handler: AcpRequestHandler) -> BoxFuture<'static, ()> {
        lock(&self.request_handlers).insert("handle_mcp_disconnect", handler);
        Box::pin(ready(()))
    }
    fn handle_mcp_notification(&self, handler: AcpNotificationHandler) -> BoxFuture<'static, ()> {
        lock(&self.notification_handlers).insert("handle_mcp_notification", handler);
        Box::pin(ready(()))
    }
    fn handle_read_text_file(&self, handler: AcpRequestHandler) -> BoxFuture<'static, ()> {
        lock(&self.request_handlers).insert("handle_read_text_file", handler);
        Box::pin(ready(()))
    }
    fn handle_write_text_file(&self, handler: AcpRequestHandler) -> BoxFuture<'static, ()> {
        lock(&self.request_handlers).insert("handle_write_text_file", handler);
        Box::pin(ready(()))
    }
    fn handle_create_terminal(&self, handler: AcpRequestHandler) -> BoxFuture<'static, ()> {
        lock(&self.request_handlers).insert("handle_create_terminal", handler);
        Box::pin(ready(()))
    }
    fn handle_terminal_output(&self, handler: AcpRequestHandler) -> BoxFuture<'static, ()> {
        lock(&self.request_handlers).insert("handle_terminal_output", handler);
        Box::pin(ready(()))
    }
    fn handle_terminal_wait_for_exit(&self, handler: AcpRequestHandler) -> BoxFuture<'static, ()> {
        lock(&self.request_handlers).insert("handle_terminal_wait_for_exit", handler);
        Box::pin(ready(()))
    }
    fn handle_terminal_kill(&self, handler: AcpRequestHandler) -> BoxFuture<'static, ()> {
        lock(&self.request_handlers).insert("handle_terminal_kill", handler);
        Box::pin(ready(()))
    }
    fn handle_terminal_release(&self, handler: AcpRequestHandler) -> BoxFuture<'static, ()> {
        lock(&self.request_handlers).insert("handle_terminal_release", handler);
        Box::pin(ready(()))
    }
    fn handle_session_update(&self, handler: AcpNotificationHandler) -> BoxFuture<'static, ()> {
        lock(&self.notification_handlers).insert("handle_session_update", handler);
        Box::pin(ready(()))
    }
    fn handle_unknown_ext_request(&self, handler: AcpRequestHandler) -> BoxFuture<'static, ()> {
        lock(&self.request_handlers).insert("handle_unknown_ext_request", handler);
        Box::pin(ready(()))
    }
    fn handle_ext_request(
        &self,
        method: &str,
        handler: AcpRequestHandler,
    ) -> BoxFuture<'static, ()> {
        lock(&self.ext_request_handlers).insert(method.to_owned(), handler);
        Box::pin(ready(()))
    }
    fn handle_ext_notification(
        &self,
        method: &str,
        handler: AcpNotificationHandler,
    ) -> BoxFuture<'static, ()> {
        lock(&self.ext_notification_handlers).insert(method.to_owned(), handler);
        Box::pin(ready(()))
    }
    fn initialize(&self) -> BoxFuture<'static, Result<Value, AcpError>> {
        let answer = self.calls.answer("initialize");
        Box::pin(ready(answer))
    }
    fn start(&self) -> BoxFuture<'static, Result<AcpSessionRuntimeStartResult, AcpError>> {
        let answer = self.calls.answer("start");
        let handler = self.update_handler();
        let replay = std::mem::take(&mut *lock(&self.replay));
        Box::pin(async move {
            for update in replay {
                handler.clone().unwrap()(update).await.unwrap();
            }
            answer
        })
    }
    fn shared_process_key(&self) -> Option<String> {
        self.calls.answer("shared_process_key")
    }
    fn get_events(&self) -> BoxStream<'static, AcpSessionRuntimeEvent> {
        self.calls.record("get_events");
        Box::pin(futures::stream::iter(std::mem::take(&mut *lock(
            &self.events,
        ))))
    }
    fn drain_events(&self) -> BoxFuture<'static, ()> {
        self.calls.record("drain_events");
        Box::pin(ready(()))
    }
    fn get_mode_state(&self) -> BoxFuture<'static, Option<AcpSessionModeState>> {
        let answer = self.calls.answer("get_mode_state");
        Box::pin(ready(answer))
    }
    fn get_config_options(&self) -> BoxFuture<'static, Vec<Value>> {
        let answer = self.calls.answer("get_config_options");
        Box::pin(ready(answer))
    }
    /// The queued list of option lists, then nothing.
    fn config_option_changes(&self) -> BoxStream<'static, Vec<Value>> {
        let changes: Vec<Vec<Value>> = self.calls.answer("config_option_changes");
        Box::pin(futures::stream::iter(changes).chain(futures::stream::pending()))
    }
    fn request(&self, method: &str, params: Value) -> BoxFuture<'static, Result<Value, AcpError>> {
        lock(&self.sent).push(("request", json!({"method": method, "params": params})));
        let answer = self.calls.answer("request");
        Box::pin(ready(answer))
    }
    fn load_session(
        &self,
        session_id: &str,
        _options: AcpSessionActivationOptions,
    ) -> BoxFuture<'static, Result<AcpSessionRuntimeStartResult, AcpError>> {
        lock(&self.sent).push(("load_session", json!(session_id)));
        let answer = self.calls.answer("load_session");
        Box::pin(ready(answer))
    }
    fn resume_session(
        &self,
        session_id: &str,
        _options: AcpSessionActivationOptions,
    ) -> BoxFuture<'static, Result<AcpSessionRuntimeStartResult, AcpError>> {
        lock(&self.sent).push(("resume_session", json!(session_id)));
        let answer = self.calls.answer("resume_session");
        Box::pin(ready(answer))
    }
    fn fork_session(
        &self,
        session_id: &str,
        options: AcpSessionActivationOptions,
        _meta: Option<Value>,
    ) -> BoxFuture<'static, Result<AcpSessionRuntimeStartResult, AcpError>> {
        let fork = json!({"sessionId": session_id, "mcpServers": options.mcp_servers});
        lock(&self.sent).push(("fork_session", fork));
        let answer = self.calls.answer("fork_session");
        Box::pin(ready(answer))
    }
    fn close_session(&self) -> BoxFuture<'static, Result<Value, AcpError>> {
        let answer = self.calls.answer("close_session");
        gated(&self.close_gate, answer)
    }
    fn prompt(
        &self,
        payload: Value,
        options: AcpPromptOptions,
    ) -> BoxFuture<'static, Result<Value, AcpError>> {
        lock(&self.sent).push(("prompt", payload));
        if let Some(dispatched) = options.dispatched {
            dispatched.succeed(());
        }
        let script = lock(&self.prompts).pop_front();
        let Some(script) = script else {
            let answer = self.calls.answer("prompt");
            return Box::pin(ready(answer));
        };
        self.calls.record("prompt");
        let updates = self.update_handler();
        let requests = lock(&self.request_handlers)
            .get("handle_request_permission")
            .cloned();
        let responded = lock(&self.on_outgoing_response).clone();
        let exited = if script.outlives_exit {
            AcpDeferred::new()
        } else {
            self.exited.clone()
        };
        let play = async move {
            for update in script.updates {
                updates.clone().unwrap()(update).await.unwrap();
            }
            if let Some(permission) = script.permission {
                let context = AcpRequestContext {
                    request_id: "transport".to_owned(),
                    method: "session/request_permission".to_owned(),
                };
                let _ = requests.unwrap()(permission, context).await;
                if let Some(responded) = responded {
                    responded("transport".to_owned()).await;
                }
            }
            if let Some(gate) = script.gate {
                gate.wait().await;
            }
            script.answer
        };
        Box::pin(async move {
            tokio::select! {
                biased;
                answer = play => answer,
                () = exited.wait() => Err(AcpError::transport("The ACP process exited", "exit")),
            }
        })
    }
    fn cancel(&self) -> BoxFuture<'static, Result<(), AcpError>> {
        let answer = self.calls.answer("cancel");
        gated(&self.cancel_gate, answer)
    }
    fn terminate_process_group(
        &self,
    ) -> Option<BoxFuture<'static, Result<(), AcpProcessGroupTerminationError>>> {
        let answer: Option<Result<(), AcpProcessGroupTerminationError>> =
            self.calls.answer("terminate_process_group");
        let gate = lock(&self.teardown_gate).clone();
        let exited = self.exited.clone();
        answer.map(|answer| -> BoxFuture<'static, _> {
            Box::pin(async move {
                if let Some(gate) = gate {
                    gate.wait().await;
                }
                exited.succeed(());
                answer
            })
        })
    }
    fn set_mode(&self, mode_id: &str) -> BoxFuture<'static, Result<Value, AcpError>> {
        lock(&self.sent).push(("set_mode", json!(mode_id)));
        let answer = self.calls.answer("set_mode");
        Box::pin(ready(answer))
    }
    fn set_session_model(
        &self,
        model_id: &str,
        meta: Option<Value>,
    ) -> BoxFuture<'static, Result<Value, AcpError>> {
        let sent = match meta {
            None => json!(model_id),
            Some(meta) => json!({"modelId": model_id, "_meta": meta}),
        };
        lock(&self.sent).push(("set_session_model", sent));
        let answer = self.calls.answer("set_session_model");
        Box::pin(ready(answer))
    }
    fn set_model(&self, model: &str) -> BoxFuture<'static, Result<(), AcpError>> {
        lock(&self.sent).push(("set_model", json!(model)));
        let answer = self.calls.answer("set_model");
        Box::pin(ready(answer))
    }
    fn set_config_option(
        &self,
        config_id: &str,
        value: OptionValue,
        options: AcpSetConfigOptionOptions,
    ) -> BoxFuture<'static, Result<Value, AcpError>> {
        lock(&self.sent).push(("set_config_option", json!({"id": config_id, "value": value, "allowUnlistedValue": options.allow_unlisted_value, "resendCurrentValue": options.resend_current_value})));
        let answer = self.calls.answer("set_config_option");
        Box::pin(ready(answer))
    }
    fn dispose(&self) -> BoxFuture<'static, ()> {
        self.calls.record("dispose");
        self.exited.succeed(());
        Box::pin(ready(()))
    }
}

/// A clock moved by hand. `sleep` ends when `advance` reaches it.
#[derive(Default)]
pub struct TestHost {
    now: Mutex<i64>,
    sleepers: Mutex<Vec<(i64, Duration, AcpDeferred)>>,
    pub sleeps: Mutex<Vec<Duration>>,
    pub logs: Mutex<Vec<String>>,
    pub mcp_context: Mutex<AcpMcpContext>,
    uuids: Mutex<u64>,
}

impl TestHost {
    /// How long until the next sleeper wakes.
    pub fn next_wake(&self) -> Option<Duration> {
        let now = self.now_ms();
        let until = lock(&self.sleepers)
            .iter()
            .map(|(until, ..)| *until)
            .min()?;
        Some(Duration::from_millis(
            u64::try_from(until - now).unwrap_or(0),
        ))
    }

    /// The wall clock jumps while timers pause.
    pub fn jump_wall_clock(&self, duration: Duration) {
        let jump = i64::try_from(duration.as_millis()).unwrap();
        *lock(&self.now) += jump;
        for (until, ..) in lock(&self.sleepers).iter_mut() {
            *until += jump;
        }
    }

    pub fn advance(&self, duration: Duration) {
        let now = {
            let mut now = lock(&self.now);
            *now += i64::try_from(duration.as_millis()).unwrap();
            *now
        };
        lock(&self.sleepers).retain(|(until, _, done)| {
            if *until <= now {
                done.succeed(());
            }
            *until > now
        });
    }
}

impl AcpSessionHost for TestHost {
    fn now_ms(&self) -> i64 {
        *lock(&self.now)
    }
    fn sleep(&self, duration: Duration) -> BoxFuture<'static, ()> {
        let done = AcpDeferred::new();
        let until = self.now_ms() + i64::try_from(duration.as_millis()).unwrap();
        lock(&self.sleeps).push(duration);
        lock(&self.sleepers).push((until, duration, done.clone()));
        Box::pin(async move { done.wait().await })
    }
    fn random_uuid(&self) -> String {
        let mut uuids = lock(&self.uuids);
        *uuids += 1;
        format!("uuid-{uuids}")
    }
    fn cwd(&self) -> String {
        "/process".to_owned()
    }
    fn href(&self, url: &str) -> Option<String> {
        Some(url.to_owned())
    }
    fn log_info(&self, message: &str, _annotations: Value) {
        lock(&self.logs).push(message.to_owned());
    }
    fn log_warning(&self, message: &str, _annotations: Value) {
        lock(&self.logs).push(message.to_owned());
    }
    fn log_error(&self, message: &str, _annotations: Value) {
        lock(&self.logs).push(message.to_owned());
    }
    /// `[instructions]prompt` when the state is new, `prompt[instructions]` with the user first.
    fn t3_acp_prompt_with_instructions(
        &self,
        prompt: &str,
        state: T3AcpInstructionState,
        previous_state: Option<T3AcpInstructionState>,
        user_request_first: bool,
    ) -> String {
        if previous_state == Some(state) || prompt.trim_start().starts_with('/') {
            prompt.to_owned()
        } else if user_request_first {
            format!("{prompt}[instructions]")
        } else {
            format!("[instructions]{prompt}")
        }
    }
    fn resolve_attachment_path(&self, attachment: &Value) -> Option<String> {
        attachment["path"].as_str().map(str::to_owned)
    }
    fn resolve_extracted_text_path(&self, _path: &str) -> Option<String> {
        None
    }
    fn read_mcp_context(&self, _thread_id: Option<String>) -> BoxFuture<'static, AcpMcpContext> {
        let context = lock(&self.mcp_context).clone();
        Box::pin(ready(context))
    }
    fn read_capabilities(&self) -> BoxFuture<'static, Value> {
        Box::pin(ready(json!({})))
    }
}

/// Readable ids, `node:<native id>` and so on.
pub struct TestIds;

impl AcpIdAllocator for TestIds {
    fn node_from_provider_item(&self, _driver: &str, native_item_id: &str) -> String {
        format!("node:{native_item_id}")
    }
    fn message_from_provider_item(&self, _driver: &str, native_item_id: &str) -> String {
        format!("message:{native_item_id}")
    }
    fn turn_item_from_provider_item(&self, _driver: &str, native_item_id: &str) -> String {
        format!("item:{native_item_id}")
    }
    fn provider_turn(&self, _driver: &str, native_turn_id: &str) -> String {
        format!("turn:{native_turn_id}")
    }
    fn provider_thread(&self, _driver: &str, _instance: &str, native_thread_id: &str) -> String {
        format!("provider-thread:{native_thread_id}")
    }
    fn subagent_thread(&self, _driver: &str, _instance: &str, native_thread_id: &str) -> String {
        format!("child-thread:{native_thread_id}")
    }
    fn approval_node(&self, request_id: &str) -> String {
        format!("approval-node:{request_id}")
    }
    fn approval_turn_item(&self, request_id: &str) -> String {
        format!("approval-item:{request_id}")
    }
    fn allocate_plan(&self, _thread_id: &str, run_id: &str, _driver: &str) -> String {
        format!("plan:{run_id}")
    }
    fn allocate_runtime_request(
        &self,
        _driver: &str,
        _provider_turn_id: &str,
        native_request_id: &str,
    ) -> String {
        format!("request:{native_request_id}")
    }
}

/// A session with recording parts. `item_identity_version` is absent, so native ids stay plain.
pub struct TestSession {
    pub session: AcpSessionRef,
    pub parts: Arc<RecordingParts>,
    pub host: Arc<TestHost>,
    pub events: mpsc::UnboundedReceiver<ProviderAdapterV2Event>,
}

impl TestSession {
    pub async fn open(configure: impl FnOnce(&mut AcpSessionFlavor)) -> Self {
        Self::open_with(configure, |_| {}).await
    }

    pub async fn open_with(
        configure: impl FnOnce(&mut AcpSessionFlavor),
        adjust: impl FnOnce(&mut AcpSessionInput),
    ) -> Self {
        let mut flavor = AcpSessionFlavor::new(
            "test".to_owned(),
            json!({}),
            Arc::new(|_| Box::pin(ready(Err(AcpError::invalid_params("no runtime"))))),
        );
        configure(&mut flavor);
        let parts = Arc::new(RecordingParts::default());
        let host = Arc::new(TestHost::default());
        let mut input = AcpSessionInput {
            options: AcpSessionOptions {
                instance_id: "instance".to_owned(),
                flavor: Arc::new(flavor),
                self_invocation: SelfInvocation {
                    command: "t3".to_owned(),
                    entrypoint: None,
                },
                client_terminals: None,
                native_logging: None,
                continuation_requests: None,
                test_hooks: None,
            },
            input: open_session_input(),
            initial_process_environment: None,
            host: host.clone(),
            id_allocator: Arc::new(TestIds),
            mcp_sessions: make_mcp_sessions(),
            shared_processes: None,
            client_terminals_services: AcpClientTerminalsServices::live(),
            parts: parts.clone(),
            session_scope: AcpScope::make(),
        };
        adjust(&mut input);
        let session = AcpSession::open(input).await;
        let events = session.take_events().unwrap();
        Self {
            session,
            parts,
            host,
            events,
        }
    }

    /// The events so far, as JSON.
    pub fn drain(&mut self) -> Vec<Value> {
        std::iter::from_fn(|| self.events.try_recv().ok())
            .map(|event| serde_json::to_value(event).unwrap())
            .collect()
    }

    /// Lets forked fibers run until they wait.
    pub async fn settle(&self) {
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
    }
}

pub fn open_session_input() -> ProviderAdapterV2OpenSessionInput {
    serde_json::from_value(json!({
        "threadId": "thread",
        "providerSessionId": "provider-session",
        "modelSelection": { "instanceId": "instance", "model": "model" },
        "runtimePolicy": {
            "runtimeMode": "full-access",
            "interactionMode": "default",
            "cwd": "/work",
        },
        "initialNativeThreadId": "root",
    }))
    .unwrap()
}

pub fn turn_input() -> ProviderAdapterV2TurnInput {
    serde_json::from_value(json!({
        "appThread": { "id": "thread", "title": "Parent" },
        "threadId": "thread",
        "runId": "run",
        "runOrdinal": 1,
        "providerTurnOrdinal": 2,
        "attemptId": "attempt",
        "rootNodeId": "root-node",
        "providerThread": { "id": "provider-thread" },
        "message": {
            "messageId": "message",
            "text": "Go",
            "attachments": [],
            "createdBy": "user",
            "creationSource": "web",
        },
        "modelSelection": { "instanceId": "instance", "model": "model" },
        "runtimePolicy": {
            "runtimeMode": "full-access",
            "interactionMode": "default",
            "cwd": "/work",
        },
    }))
    .unwrap()
}

/// A running turn of the session `root`, native turn id `native-turn`.
pub fn turn() -> AcpTurnRef {
    Arc::new(Mutex::new(ActiveAcpTurn {
        input: turn_input(),
        provider_turn_id: "provider-turn".to_owned(),
        native_thread_id: "root".to_owned(),
        native_turn_id: "native-turn".to_owned(),
        started_at: "1970-01-01T00:00:00.000Z".to_owned(),
        completed: AcpDeferred::new(),
        item_ordinals: HashMap::new(),
        outgoing_prompt: None,
        app_context_offered: None,
        app_context_committed_sequence: HashMap::new(),
        app_context_sequence: 0,
        consumed_prompt_message_id: None,
        user: ActiveTextStream::default(),
        assistant: ActiveTextStream::default(),
        reasoning: ActiveTextStream::default(),
        provider_retry: None,
        context_usage: None,
        native_metadata: None,
        tool_state: AcpToolState::default(),
        claimed_tool_results: HashMap::new(),
        drained_tool_result_keys: HashSet::new(),
        blocked_input_recovery_keys: HashSet::new(),
        attempted_input_recovery_keys: HashSet::new(),
        stopped_tool_call_ids: HashSet::new(),
        subagents: AcpOrderedMap::default(),
        subagents_by_session_id: AcpOrderedMap::default(),
        pending_subagent_notifications: AcpOrderedMap::default(),
        tool_call_ids_by_background_task_id: HashMap::new(),
        background_commands: AcpOrderedMap::default(),
        persistent_background_task_ids: HashSet::new(),
        awaiting_background_hydration: HashSet::new(),
        pending_injected_report: HashSet::new(),
        early_injected_report_observed: false,
        plans: AcpPlans::default(),
        interrupted: false,
        finalized: false,
        finalized_status: None,
        prompt_settled: false,
        prompt_settled_status: None,
        work_accepted: false,
        prompt_wire_settled: AcpDeferred::new(),
        prompt_dispatched: AcpDeferred::new(),
        foreground_idle: AcpDeferred::new(),
        prompt_sequence: 0,
        outcome_resumed: false,
        prompt_sent_at: None,
        prompt_started: AcpDeferred::new(),
        prompt_usage: None,
        background_finalize_generation: 0,
        reply_open: false,
        native_prompt_id: None,
        last_progress_at: 0,
        last_agent_update_at: None,
        inactivity_watchdog: None,
    }))
}

/// A running subagent `task` whose child session is `child`.
pub fn subagent() -> AcpSubagentRef {
    Arc::new(Mutex::new(ActiveAcpSubagent {
        task: json!({
            "id": "node:task",
            "runId": "run",
            "parentNodeId": "root-node",
            "nativeTaskRef": { "driver": "test", "nativeId": "task", "strength": "strong" },
            "providerThreadId": "provider-thread:child",
            "prompt": "Look",
            "title": "Look",
            "model": null,
            "status": "running",
            "result": null,
            "startedAt": "1970-01-01T00:00:00.000Z",
        }),
        child_thread_id: "child-thread".to_owned(),
        child_root_node_id: "child-root".to_owned(),
        turn_item_id: "item:task".to_owned(),
        turn_item_ordinal: 201,
        provider_turn_id: "provider-turn".to_owned(),
        parent_provider_thread_id: "provider-thread".to_owned(),
        child_session_id: Some("child".to_owned()),
        assistant_text: String::new(),
        assistant_messages: AcpOrderedMap::default(),
        pending_assistant_messages: AcpOrderedMap::default(),
        child_item_ordinals: HashMap::new(),
        next_child_ordinal: 101,
        terminal_status_projected: false,
        tool_state: AcpToolState::default(),
        interrupted_tool_ids: HashSet::new(),
        tool_session_ids: HashMap::new(),
    }))
}

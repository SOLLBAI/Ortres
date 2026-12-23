#![cfg(test)]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! Session parts for the tests of `native_child.rs`, `mark_pending_injected_report.rs` and
//! `emit_notice.rs`: those three run for real, the others record as in `RecordingParts`.

use super::acp_completed_turn_should_terminalize_tool::{
    AcpCarryoverSubagents, AcpLoadingRole, AcpSubagentRef,
};
use super::acp_negotiated_flag::AcpSubagentUpdateStatus;
use super::acp_runtime::AcpRuntimeRef;
use super::acp_session::AcpNativeChildRef;
use super::acp_session::AcpSessionFlavor;
use super::acp_session_parts::*;
use super::acp_session_scope::lock;
use super::acp_session_test_support::{RecordingParts, TestSession, turn};
use super::node_status::{
    AcpBackgroundCommandStatus, AcpProjectedToolStatus, AcpTurnEndStatus, AcpTurnRef,
    PromptOutcomeCheck,
};
use super::{AcpAdapterV2UserInputRequest, AcpUserInputResponse};
use crate::acp_session_update::AcpPlanUpdate;
use crate::acp_session_update::{AcpParsedSessionEvent, parse_session_update_event};
use crate::acp_tool_call::AcpToolCallState;
use crate::adapter_event::OrchestrationV2ProviderFailure;
use crate::provider_acp_registry::server_probe::acp_registry_probe_result::AcpSessionRuntimeStartResult;
use crate::provider_adapter_error::ProviderAdapterV2Error;
use crate::provider_adapter_input::ProviderAdapterV2SteerInput;
use crate::provider_adapter_input::{ProviderAdapterV2RuntimePolicy, ProviderAdapterV2TurnInput};
use crate::provider_core::server_provider_continuation_requests::ProviderContinuationRequest;
use crate::provider_options::{ModelSelection, ProviderOptionSelection};
use crate::server_acp_session_router::AcpError;
use crate::server_mcp_over_acp_bridge::AcpMcpOverAcpBridge;
use futures::future::BoxFuture;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

#[derive(Default)]
pub struct EmitParts {
    pub recording: Arc<RecordingParts>,
}

impl AcpNativeChildPart for EmitParts {
    fn has_working_descendant(&self, session: &AcpSessionRef, session_id: &str) -> bool {
        AcpAdapterParts.has_working_descendant(session, session_id)
    }
    fn publish_native_child_status<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        child: &'a AcpNativeChildRef,
        status: AcpSubagentUpdateStatus,
    ) -> BoxFuture<'a, ()> {
        AcpAdapterParts.publish_native_child_status(session, child, status)
    }
    fn sync_native_children<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
    ) -> BoxFuture<'a, ()> {
        AcpAdapterParts.sync_native_children(session, context)
    }
    fn follow_native_child<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        notification: &'a Value,
        context: Option<&'a AcpTurnRef>,
    ) -> BoxFuture<'a, bool> {
        AcpAdapterParts.follow_native_child(session, notification, context)
    }
    fn has_deferred_background_work(
        &self,
        session: &AcpSessionRef,
        context: &AcpTurnRef,
        ignore_tool: Option<&(dyn Fn(&AcpToolCallState) -> bool + Send + Sync)>,
    ) -> bool {
        AcpAdapterParts.has_deferred_background_work(session, context, ignore_tool)
    }
    fn idle_reported_subagents<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
    ) -> BoxFuture<'a, ()> {
        AcpAdapterParts.idle_reported_subagents(session, context)
    }
    fn has_surviving_background_work(&self, session: &AcpSessionRef, context: &AcpTurnRef) -> bool {
        AcpAdapterParts.has_surviving_background_work(session, context)
    }
    fn rearm_deferred_finalize<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
    ) -> BoxFuture<'a, ()> {
        AcpAdapterParts.rearm_deferred_finalize(session, context)
    }
    fn mark_awaiting_background_hydration<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
        task_id: &'a str,
    ) -> BoxFuture<'a, ()> {
        AcpAdapterParts.mark_awaiting_background_hydration(session, context, task_id)
    }
}

impl AcpEmitToolPart for EmitParts {
    fn mark_pending_injected_report<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
        task_id: &'a str,
    ) -> BoxFuture<'a, ()> {
        AcpAdapterParts.mark_pending_injected_report(session, context, task_id)
    }
    fn clear_mid_turn_unreported_task_ids(&self, session: &AcpSessionRef, task_ids: &[String]) {
        AcpAdapterParts.clear_mid_turn_unreported_task_ids(session, task_ids)
    }
    fn emit_tool<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
        incoming: AcpToolCallState,
        projected_status: Option<AcpProjectedToolStatus>,
        raw_payload: Option<Value>,
    ) -> BoxFuture<'a, ()> {
        AcpAdapterParts.emit_tool(session, context, incoming, projected_status, raw_payload)
    }
}

impl AcpEmitNoticePart for EmitParts {
    fn emit_notice<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
        notice: AcpNotice,
    ) -> BoxFuture<'a, ()> {
        AcpAdapterParts.emit_notice(session, context, notice)
    }
    fn emit_plan<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
        update: AcpPlanUpdate,
        session_scoped: bool,
    ) -> BoxFuture<'a, ()> {
        AcpAdapterParts.emit_plan(session, context, update, session_scoped)
    }
    fn append_loaded_history<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        notification: &'a Value,
        role: AcpLoadingRole,
        text: &'a str,
        replace: bool,
    ) -> BoxFuture<'a, ()> {
        AcpAdapterParts.append_loaded_history(session, notification, role, text, replace)
    }
    fn offer_continuation_run<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        session_id: &'a str,
    ) -> BoxFuture<'a, bool> {
        AcpAdapterParts.offer_continuation_run(session, session_id)
    }
    fn apply_late_background_mutation<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        session_id: &'a str,
        mutation: AcpLateBackgroundMutation,
    ) -> BoxFuture<'a, ()> {
        AcpAdapterParts.apply_late_background_mutation(session, session_id, mutation)
    }
    fn finish_registered_background_tool<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        mutation: AcpFinishedBackgroundTool,
    ) -> BoxFuture<'a, ()> {
        AcpAdapterParts.finish_registered_background_tool(session, mutation)
    }
    fn project_detached_background_command<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        notification: &'a Value,
        active: Option<&'a AcpTurnRef>,
    ) -> BoxFuture<'a, bool> {
        AcpAdapterParts.project_detached_background_command(session, notification, active)
    }
    fn buffer_post_settle_wake<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        notification: &'a Value,
    ) -> BoxFuture<'a, AcpPostSettleWake> {
        AcpAdapterParts.buffer_post_settle_wake(session, notification)
    }
}

impl AcpSessionUpdatePart for EmitParts {
    fn stop_reason_failure(
        &self,
        session: &AcpSessionRef,
        stop_reason: Option<&str>,
        error: Option<&Value>,
    ) -> Option<OrchestrationV2ProviderFailure> {
        self.recording
            .stop_reason_failure(session, stop_reason, error)
    }
    fn settle_idle_work<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
    ) -> BoxFuture<'a, ()> {
        self.recording.settle_idle_work(session, context)
    }
    fn await_request_turn<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        generation: u64,
    ) -> BoxFuture<'a, bool> {
        self.recording.await_request_turn(session, generation)
    }
    fn holding_agent_request<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        generation: u64,
        effect: BoxFuture<'a, Result<Value, AcpError>>,
    ) -> BoxFuture<'a, Result<Value, AcpError>> {
        self.recording
            .holding_agent_request(session, generation, effect)
    }
    fn record_loaded_history<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        notification: &'a Value,
        live: bool,
    ) -> BoxFuture<'a, ()> {
        self.recording
            .record_loaded_history(session, notification, live)
    }
    fn handle_session_update<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        notification: &'a Value,
    ) -> BoxFuture<'a, ()> {
        self.recording.handle_session_update(session, notification)
    }
}

impl AcpRequestPart for EmitParts {
    fn active_context(&self, session: &AcpSessionRef) -> Result<AcpTurnRef, AcpError> {
        self.recording.active_context(session)
    }
    fn begin_approval_request<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
        params: &'a Value,
        generation: u64,
        transport_request_id: &'a str,
    ) -> BoxFuture<'a, AcpBegunApproval> {
        self.recording.begin_approval_request(
            session,
            context,
            params,
            generation,
            transport_request_id,
        )
    }
    fn request_user_input_with_admission<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        generation: u64,
        request: BoxFuture<'a, AcpAdapterV2UserInputRequest>,
        transport_request_id: &'a str,
    ) -> BoxFuture<'a, Result<AcpUserInputResponse, AcpError>> {
        self.recording.request_user_input_with_admission(
            session,
            generation,
            request,
            transport_request_id,
        )
    }
    fn cancel_pending_runtime_requests<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        stop_mcp_calls: bool,
    ) -> BoxFuture<'a, ()> {
        self.recording
            .cancel_pending_runtime_requests(session, stop_mcp_calls)
    }
    fn mutate_carryover_subagent_status<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        subagent: &'a AcpSubagentRef,
        status: AcpSubagentUpdateStatus,
        result_override: Option<Option<String>>,
    ) -> BoxFuture<'a, ()> {
        self.recording
            .mutate_carryover_subagent_status(session, subagent, status, result_override)
    }
    fn project_carryover_subagent_status<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        subagent: &'a AcpSubagentRef,
        status: AcpSubagentUpdateStatus,
        result_override: Option<Option<String>>,
    ) -> BoxFuture<'a, ()> {
        self.recording
            .project_carryover_subagent_status(session, subagent, status, result_override)
    }
}

impl AcpProjectionPart for EmitParts {
    fn update_carryover_subagent_status<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        native_id_or_child_session_id: &'a str,
        status: AcpSubagentUpdateStatus,
        result: Option<Option<String>>,
        project: bool,
    ) -> BoxFuture<'a, bool> {
        self.recording.update_carryover_subagent_status(
            session,
            native_id_or_child_session_id,
            status,
            result,
            project,
        )
    }
    fn apply_finalized_active_turn_subagent_terminal<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
        notification: &'a Value,
    ) -> BoxFuture<'a, bool> {
        self.recording
            .apply_finalized_active_turn_subagent_terminal(session, context, notification)
    }
    fn project_deferred_carryover_terminals<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        subagents: Vec<AcpSubagentRef>,
    ) -> BoxFuture<'a, ()> {
        self.recording
            .project_deferred_carryover_terminals(session, subagents)
    }
    fn terminalize_carryover_subagents<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        carryover: Option<AcpCarryoverSubagents>,
    ) -> BoxFuture<'a, ()> {
        self.recording
            .terminalize_carryover_subagents(session, carryover)
    }
    fn project_acp_runtime_session_update_effect<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        raw_notification: Value,
    ) -> BoxFuture<'a, Result<(), AcpError>> {
        self.recording
            .project_acp_runtime_session_update_effect(session, raw_notification)
    }
    fn project_acp_runtime_session_update<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        generation: u64,
        notification: Value,
    ) -> BoxFuture<'a, Result<(), AcpError>> {
        self.recording
            .project_acp_runtime_session_update(session, generation, notification)
    }
    fn wire_acp_runtime_terminal_handlers<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        target_runtime: &'a AcpRuntimeRef,
    ) -> BoxFuture<'a, ()> {
        self.recording
            .wire_acp_runtime_terminal_handlers(session, target_runtime)
    }
    fn wire_acp_runtime_mcp_handlers<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        target_runtime: &'a AcpRuntimeRef,
        mcp_bridge: Option<AcpMcpOverAcpBridge>,
    ) -> BoxFuture<'a, ()> {
        self.recording
            .wire_acp_runtime_mcp_handlers(session, target_runtime, mcp_bridge)
    }
    fn wire_acp_runtime_handlers<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        target_runtime: &'a AcpRuntimeRef,
        handler_generation: u64,
        handler_options: AcpHandlerOptions,
    ) -> BoxFuture<'a, Result<(), AcpError>> {
        self.recording.wire_acp_runtime_handlers(
            session,
            target_runtime,
            handler_generation,
            handler_options,
        )
    }
}

impl AcpRuntimeStartPart for EmitParts {
    fn restart_acp_runtime<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        thread_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), AcpError>> {
        self.recording.restart_acp_runtime(session, thread_id)
    }
    fn start_replacement_acp_runtime<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        thread_id: Option<&'a str>,
        commit_session_state: AcpCommitSessionState,
    ) -> BoxFuture<'a, Result<AcpSessionRuntimeStartResult, AcpError>> {
        self.recording
            .start_replacement_acp_runtime(session, thread_id, commit_session_state)
    }
    fn commit_replacement_session<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        thread_id: Option<&'a str>,
        candidate: AcpSessionRuntimeStartResult,
    ) -> BoxFuture<'a, ()> {
        self.recording
            .commit_replacement_session(session, thread_id, candidate)
    }
    fn activate_session<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        session_id: &'a str,
        thread_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<AcpSessionRuntimeStartResult, AcpActivateSessionError>> {
        self.recording
            .activate_session(session, session_id, thread_id)
    }
    fn validate_model_selection<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        model_selection: &'a ModelSelection,
    ) -> BoxFuture<'a, Result<(), AcpSessionConfigureError>> {
        self.recording
            .validate_model_selection(session, model_selection)
    }
    fn configure_session<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        start_result: &'a AcpSessionRuntimeStartResult,
        model_selection: &'a ModelSelection,
        runtime_policy: &'a ProviderAdapterV2RuntimePolicy,
        unset_option_defaults: Vec<ProviderOptionSelection>,
    ) -> BoxFuture<'a, Result<(), AcpSessionConfigureError>> {
        self.recording.configure_session(
            session,
            start_result,
            model_selection,
            runtime_policy,
            unset_option_defaults,
        )
    }
}

impl AcpFinalizePart for EmitParts {
    fn refresh_model_switch_capability<'a>(
        &'a self,
        session: &'a AcpSessionRef,
    ) -> BoxFuture<'a, ()> {
        self.recording.refresh_model_switch_capability(session)
    }
    fn report_startup_phase<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        phase: Option<&'a str>,
    ) -> BoxFuture<'a, ()> {
        self.recording.report_startup_phase(session, phase)
    }
    fn provider_turn_payload(
        &self,
        session: &AcpSessionRef,
        context: &AcpTurnRef,
        status: &str,
        completed_at: Option<&str>,
    ) -> Value {
        self.recording
            .provider_turn_payload(session, context, status, completed_at)
    }
    fn terminalize_open_foreground_tools<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
        status: AcpBackgroundCommandStatus,
        unstarted_only: bool,
    ) -> BoxFuture<'a, ()> {
        self.recording
            .terminalize_open_foreground_tools(session, context, status, unstarted_only)
    }
    fn prompt_still_runs_after_hold<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
    ) -> BoxFuture<'a, bool> {
        self.recording
            .prompt_still_runs_after_hold(session, context)
    }
    fn quarantine_stopped_run<'a>(&'a self, session: &'a AcpSessionRef) -> BoxFuture<'a, ()> {
        self.recording.quarantine_stopped_run(session)
    }
    fn finalize_turn<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
        status: AcpTurnEndStatus,
        failure: Option<OrchestrationV2ProviderFailure>,
        options: AcpFinalizeTurnOptions,
    ) -> BoxFuture<'a, ()> {
        self.recording
            .finalize_turn(session, context, status, failure, options)
    }
    fn schedule_deferred_finalize<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
    ) -> BoxFuture<'a, ()> {
        self.recording.schedule_deferred_finalize(session, context)
    }
    fn schedule_post_settle_hold_expiry<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
    ) -> BoxFuture<'a, ()> {
        self.recording
            .schedule_post_settle_hold_expiry(session, context)
    }
}

impl AcpPromptPart for EmitParts {
    fn watch_prompt_inactivity<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
        generation: u64,
        timeout_millis: i64,
        check_prompt_outcome: Option<PromptOutcomeCheck>,
    ) -> BoxFuture<'a, ()> {
        self.recording.watch_prompt_inactivity(
            session,
            context,
            generation,
            timeout_millis,
            check_prompt_outcome,
        )
    }
    fn image_attachment_blocks<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        attachments: &'a [Value],
    ) -> BoxFuture<'a, Result<Vec<Value>, ProviderAdapterV2Error>> {
        self.recording.image_attachment_blocks(session, attachments)
    }
    fn prompt_attachment_blocks<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        message_text: &'a str,
        attachments: &'a [Value],
    ) -> BoxFuture<'a, Result<Vec<Value>, ProviderAdapterV2Error>> {
        self.recording
            .prompt_attachment_blocks(session, message_text, attachments)
    }
    fn resolve_prompt_parts<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        turn_input: &'a ProviderAdapterV2TurnInput,
        session_id: &'a str,
    ) -> BoxFuture<'a, Result<AcpPromptParts, ProviderAdapterV2Error>> {
        self.recording
            .resolve_prompt_parts(session, turn_input, session_id)
    }
    fn restart_runtime_after_teardown_if_required<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        thread_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<bool, AcpError>> {
        self.recording
            .restart_runtime_after_teardown_if_required(session, thread_id)
    }
    fn commit_acp_app_context<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        input: AcpAppContextCommit,
    ) -> BoxFuture<'a, ()> {
        self.recording.commit_acp_app_context(session, input)
    }
    fn follow_prompt(
        &self,
        session: &AcpSessionRef,
        context: &AcpTurnRef,
        prompt: AcpPromptEffect,
        settle: AcpPromptSettle,
    ) -> BoxFuture<'static, ()> {
        self.recording
            .follow_prompt(session, context, prompt, settle)
    }
    fn steer_with_prompt<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        turn_input: ProviderAdapterV2SteerInput,
    ) -> BoxFuture<'a, Result<(), ProviderAdapterV2Error>> {
        self.recording.steer_with_prompt(session, turn_input)
    }
}

/// A session whose emitting parts run for real, with a running turn of its session `root`.
pub struct EmitHarness {
    pub test: TestSession,
    pub recording: Arc<RecordingParts>,
    pub offers: Arc<Mutex<Vec<ProviderContinuationRequest>>>,
    pub context: AcpTurnRef,
}

impl EmitHarness {
    pub async fn open(configure: impl FnOnce(&mut AcpSessionFlavor)) -> Self {
        let recording = Arc::new(RecordingParts::default());
        let offers = Arc::new(Mutex::new(Vec::new()));
        let (parts, offered) = (Arc::clone(&recording), Arc::clone(&offers));
        let test = TestSession::open_with(configure, |input| {
            input.parts = Arc::new(EmitParts { recording: parts });
            input.options.continuation_requests = Some(Arc::new(move |request| {
                lock(&offered).push(request);
                Box::pin(std::future::ready(()))
            }));
        })
        .await;
        let context = turn();
        test.session.with_state(|state| {
            state.active_session_id = Some("root".to_owned());
            state.active_turn = Some(Arc::clone(&context));
        });
        Self {
            test,
            recording,
            offers,
            context,
        }
    }

    /// Emits what a `session/update` of the root session says about tools and plans.
    pub async fn update(&self, update: Value) {
        self.update_on(&self.context, update).await;
    }

    pub async fn update_on(&self, context: &AcpTurnRef, update: Value) {
        let session = &self.test.session;
        let notification = json!({ "sessionId": "root", "update": update });
        for event in parse_session_update_event(&notification).events {
            match event {
                AcpParsedSessionEvent::ToolCallUpdated {
                    tool_call,
                    raw_payload,
                } => {
                    session
                        .emit_tool(context, tool_call, None, Some(&raw_payload))
                        .await;
                }
                AcpParsedSessionEvent::PlanUpdated { payload, .. } => {
                    session.emit_plan(context, &payload, true).await;
                }
                _ => {}
            }
        }
    }

    /// The turn items emitted since the last call.
    pub fn items(&mut self) -> Vec<Value> {
        self.payloads("turn_item.updated", "turnItem")
    }

    pub fn payloads(&mut self, event_type: &str, key: &str) -> Vec<Value> {
        self.test
            .drain()
            .into_iter()
            .filter(|event| event["type"] == event_type)
            .map(|mut event| event[key].take())
            .collect()
    }
}

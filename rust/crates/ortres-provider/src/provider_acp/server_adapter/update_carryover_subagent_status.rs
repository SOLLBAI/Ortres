#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! Port of `packages/provider-acp/src/server/adapter.ts` lines 7115–8085: terminals of subagents
//! that outlived their turn, the raw session update pipeline, the client policy checks, and the
//! handlers a runtime gets. A handler holds the session weakly, since the session owns the runtime.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Weak};

use futures::StreamExt;
use futures::future::BoxFuture;
use ortres_shared::js_text::js_trim;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::acp_completed_turn_should_terminalize_tool::{
    AcpCarryoverSubagents, AcpEmbeddedTerminals, AcpSubagentRef,
    acp_subagent_status_blocks_turn_settlement, acp_subagent_status_is_terminal,
};
use super::acp_model_selection_error::{AcpExtractedElicitationForm, AcpUrlElicitation};
use super::acp_negotiated_flag::{AcpAdapterV2SubagentUpdate, AcpSubagentUpdateStatus};
use super::acp_runtime::{
    AcpNotificationHandler, AcpRequestHandler, AcpRuntimeRef, AcpSessionRuntimeEvent,
};
use super::acp_session::AcpSession;
use super::acp_session_parts::{
    AcpAdapterParts, AcpBegunApproval, AcpFinalizeTurnOptions, AcpFinishedBackgroundTool,
    AcpHandlerOptions, AcpLateBackgroundMutation, AcpProjectionPart, AcpSessionRef,
};
use super::acp_session_scope::lock;
use super::active_context::ForgetRuntimeRequest;
use super::apply_finalized_active_turn_subagent_terminal::{
    acp_request_error, end_notice_update, native_task_ref_id, text_content,
};
use super::native_child::tool_output_text;
use super::node_status::{
    AcpBackgroundCommandResult, AcpBackgroundCommandStatus, AcpDeferred,
    AcpNativeBuildConfiguration, AcpTurnEndStatus, AcpTurnRef,
    select_auto_approved_permission_option, select_permission_option_id,
};
use super::publish_text_segment::subagent_native_task_id;
use super::{
    AcpAdapterV2ExtensionContext, AcpAdapterV2UserInputRequest, AcpBackgroundTaskMutation,
    AcpBackgroundTaskStatus, AcpCallback, AcpForegroundState, AcpForegroundWorkNotice,
    AcpSubagentNotice, AcpSubagentStatus,
};
use crate::acp_content::session_update_is_replay;
use crate::acp_session_update::AcpParsedSessionEvent;
use crate::acp_tool_call_emission::{
    embedded_terminal_ids_from_session_update, parse_permission_request,
    with_tracked_permission_tool_call,
};
use crate::provider_acp::server_client_terminals::{
    CreateTerminalRequest, TerminalRequest, resolve_embedded_terminal_content,
};
use crate::provider_acp_registry::server_probe::acp_registry_probe_result::AcpSessionRuntimeStartResult;
use crate::provider_adapter_input::{
    ProviderAdapterV2RuntimePolicy, ProviderApprovalDecision, RuntimeMode,
};
use crate::provider_fx::server_acp_support::AcpRequestError;
use crate::server_acp_session_router::{AcpError, AcpRequestContext};
use crate::server_client_policy::{
    AcpApprovalGrantInput, AcpPermissionDisposition, AcpRuntimePolicy,
    acp_client_execute_disposition, acp_mcp_tool_approval_elicitation_disposition,
    acp_permission_disposition,
};
use crate::server_elicitation_form::parse_elicitation_form;
use crate::server_mcp_over_acp_bridge::{AcpMcpOverAcpBridge, AcpMcpOverAcpError};
use crate::server_notification::{BackgroundWorkReport, NotificationOutcome};

/// Applies the schema's `required` list to a form mapped outside `parseElicitationForm`: a single
/// choice the schema leaves optional can be skipped, and one it requires must be answered.
fn with_optional_choices(
    mut form: AcpExtractedElicitationForm,
    requested_schema: Option<&Value>,
) -> AcpExtractedElicitationForm {
    let schema = requested_schema.and_then(Value::as_object);
    let properties = schema
        .and_then(|schema| schema.get("properties"))
        .and_then(Value::as_object);
    let required: HashSet<String> = schema
        .and_then(|schema| schema.get("required"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    if let Some(properties) = properties {
        for question in &mut form.questions {
            let Some(question) = question.as_object_mut() else {
                continue;
            };
            let id = question
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let is_optional_choice = question.get("required").is_none()
                && question.get("multiSelect").and_then(Value::as_bool) != Some(true)
                && question
                    .get("options")
                    .and_then(Value::as_array)
                    .is_some_and(|options| !options.is_empty())
                && id
                    .as_ref()
                    .is_some_and(|id| properties.contains_key(id) && !required.contains(id));
            if is_optional_choice {
                question.insert("required".to_owned(), Value::Bool(false));
            }
        }
    }
    let required_ids: Vec<String> = form
        .questions
        .iter()
        .filter_map(|question| question.get("id").and_then(Value::as_str))
        .filter(|id| required.contains(*id))
        .map(str::to_owned)
        .collect();
    let original = form.respond;
    form.respond = Box::new(move |answers: &serde_json::Map<String, Value>| {
        if required_ids.iter().any(|id| !answers.contains_key(id)) {
            return json!({ "action": "cancel" });
        }
        original(answers)
    });
    form
}

/// What `clientPolicyContext` reads.
#[derive(Debug, Clone, PartialEq)]
pub struct AcpClientPolicyContext {
    pub policy: ProviderAdapterV2RuntimePolicy,
    /// The provider turn id; `None` without an active turn.
    pub turn_key: Option<String>,
}

enum AdmittedPermission {
    Immediate(Value),
    Pending(AcpBegunApproval),
}

pub(crate) fn acp_runtime_policy(policy: &ProviderAdapterV2RuntimePolicy) -> AcpRuntimePolicy {
    AcpRuntimePolicy {
        runtime_mode: match policy.runtime_mode {
            RuntimeMode::ApprovalRequired => "approval-required",
            RuntimeMode::AutoAcceptEdits => "auto-accept-edits",
            RuntimeMode::Auto => "auto",
            RuntimeMode::FullAccess => "full-access",
        }
        .to_owned(),
        cwd: policy.cwd.clone(),
        approval_policy: policy.approval_policy.clone(),
        sandbox_policy: policy.sandbox_policy.clone(),
        // Without a workspace the policy only knows fewer writable roots.
        workspace: policy
            .workspace
            .as_ref()
            .and_then(|workspace| serde_json::to_value(workspace).ok()),
    }
}

fn subagent_update_status(status: &str) -> Option<AcpSubagentUpdateStatus> {
    [
        AcpSubagentUpdateStatus::Pending,
        AcpSubagentUpdateStatus::Running,
        AcpSubagentUpdateStatus::Idle,
        AcpSubagentUpdateStatus::Completed,
        AcpSubagentUpdateStatus::Failed,
        AcpSubagentUpdateStatus::Interrupted,
        AcpSubagentUpdateStatus::Cancelled,
    ]
    .into_iter()
    .find(|known| known.as_str() == status)
}

fn task_status(subagent: &AcpSubagentRef) -> String {
    lock(subagent).task["status"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

fn cancelled_permission() -> Value {
    json!({ "outcome": { "outcome": "cancelled" } })
}

/// A missing option cancels: it never becomes another choice.
fn permission_response(option_id: Option<String>) -> Value {
    match option_id {
        Some(option_id) => json!({ "outcome": { "outcome": "selected", "optionId": option_id } }),
        None => cancelled_permission(),
    }
}

fn terminal_error(error: AcpRequestError) -> AcpError {
    acp_request_error(error.code, &error.error_message, error.data)
}

fn bridge_error(error: AcpMcpOverAcpError) -> AcpError {
    AcpError {
        cause: Some(error.cause.unwrap_or_else(|| error.message.clone())),
        ..acp_request_error(-32603, &error.message, None)
    }
}

fn decode<T: DeserializeOwned>(request: Value) -> Result<T, AcpError> {
    serde_json::from_value(request).map_err(|error| AcpError::invalid_params(error.to_string()))
}

fn encode(response: impl Serialize) -> Result<Value, AcpError> {
    serde_json::to_value(response)
        .map_err(|error| acp_request_error(-32603, &error.to_string(), None))
}

/// `AcpSessionRuntimeEvent` as the flavor's `onSessionEvent` reads it.
fn event_json(event: &AcpSessionRuntimeEvent) -> Value {
    match event {
        AcpSessionRuntimeEvent::Parsed(event) => event.to_json(),
        AcpSessionRuntimeEvent::EventStreamBarrier { .. } => {
            json!({ "_tag": "EventStreamBarrier" })
        }
        AcpSessionRuntimeEvent::ConnectionTerminated { error } => json!({
            "_tag": "ConnectionTerminated",
            "error": { "_tag": error.tag(), "message": error.error_message },
        }),
        AcpSessionRuntimeEvent::SessionSetupAdopted { result } => json!({
            "_tag": "SessionSetupAdopted",
            "result": {
                "sessionId": result.session_id,
                "initializeResult": result.initialize_result,
                "sessionSetupResult": result.session_setup_result,
            },
        }),
    }
}

/// A request handler that never answers once the session is gone.
fn request_handler<F, Fut>(session: &AcpSessionRef, handle: F) -> AcpRequestHandler
where
    F: Fn(AcpSessionRef, Value, AcpRequestContext) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Value, AcpError>> + Send + 'static,
{
    let session = Arc::downgrade(session);
    Arc::new(move |request, context| match session.upgrade() {
        Some(session) => Box::pin(handle(session, request, context)),
        None => Box::pin(std::future::pending()),
    })
}

/// An extension callback that does nothing once the session is gone.
fn extension_callback<T, F, Fut>(session: &AcpSessionRef, handle: F) -> AcpCallback<T>
where
    T: Send + 'static,
    F: Fn(AcpSessionRef, T) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let session = Arc::downgrade(session);
    Arc::new(move |input| match session.upgrade() {
        Some(session) => Box::pin(handle(session, input)),
        None => Box::pin(std::future::ready(())),
    })
}

impl AcpSession {
    /// `updateCarryoverSubagentStatus`. `result` as in `mutate_carryover_subagent_status`.
    pub async fn update_carryover_subagent_status(
        &self,
        native_id_or_child_session_id: &str,
        status: AcpSubagentUpdateStatus,
        result: Option<Option<String>>,
        project: bool,
    ) -> bool {
        let Some(carryover) = self.with_state(|state| state.carryover_subagents.clone()) else {
            return false;
        };
        let Some(subagent) = carryover.subagents.iter().find(|subagent| {
            let subagent = lock(subagent);
            subagent_native_task_id(&subagent) == native_id_or_child_session_id
                || subagent.child_session_id.as_deref() == Some(native_id_or_child_session_id)
        }) else {
            return false;
        };
        let current = task_status(subagent);
        if current == status.as_str() {
            if project && !lock(subagent).terminal_status_projected {
                self.project_carryover_subagent_status(subagent, status, result)
                    .await;
            }
            return true;
        }
        if !acp_subagent_status_blocks_turn_settlement(&current) {
            return false;
        }
        if project {
            self.project_carryover_subagent_status(subagent, status, result)
                .await;
        } else {
            self.mutate_carryover_subagent_status(subagent, status, result);
        }
        true
    }

    /// Whether the carryover belongs to the active session and its root still takes terminals.
    pub(super) fn carryover_projects_late_terminals(&self) -> bool {
        self.with_state(|state| {
            state.carryover_subagents.as_ref().is_some_and(|carryover| {
                state.active_session_id.as_deref() == Some(carryover.session_id.as_str())
                    && carryover.projects_late_terminals
            })
        })
    }

    /// `finishSubagentFromNotice`.
    pub async fn finish_subagent_from_notice(
        self: &Arc<Self>,
        child_session_id: &str,
        status: AcpSubagentStatus,
        result: Option<String>,
    ) {
        let context = self.active_turn();
        let subagent = context.as_ref().and_then(|context| {
            lock(context)
                .subagents_by_session_id
                .get(child_session_id)
                .cloned()
        });
        let known = subagent.clone().or_else(|| {
            let carryover = self.with_state(|state| state.carryover_subagents.clone())?;
            carryover.subagents.into_iter().find(|candidate| {
                let candidate = lock(candidate);
                candidate.child_session_id.as_deref() == Some(child_session_id)
                    || native_task_ref_id(&candidate) == Some(child_session_id)
            })
        });
        let report = known.and_then(|known| {
            let known = lock(&known);
            let text = |key: &str| known.task[key].as_str().map(str::to_owned);
            acp_subagent_status_blocks_turn_settlement(
                known.task["status"].as_str().unwrap_or_default(),
            )
            .then(|| BackgroundWorkReport {
                kind: "subagent".to_owned(),
                label: text("title").or_else(|| text("prompt")),
                child_thread_id: Some(known.child_thread_id.clone()),
                exit_code: None,
                outcome: match status {
                    AcpSubagentStatus::Completed => NotificationOutcome::Completed,
                    AcpSubagentStatus::Failed => NotificationOutcome::Failed,
                    AcpSubagentStatus::Cancelled => NotificationOutcome::Cancelled,
                },
            })
        });
        if let Some(report) = report {
            self.record_wake_report(child_session_id, report);
        }
        if let (Some(context), Some(subagent)) = (context, subagent)
            && !lock(&context).finalized
        {
            let update = {
                let subagent = lock(&subagent);
                if !acp_subagent_status_blocks_turn_settlement(
                    subagent.task["status"].as_str().unwrap_or_default(),
                ) {
                    return;
                }
                end_notice_update(
                    &subagent,
                    native_task_ref_id(&subagent)
                        .unwrap_or(child_session_id)
                        .to_owned(),
                    child_session_id,
                    status,
                    result,
                )
            };
            self.emit_subagent(&context, &update).await;
            self.parts.rearm_deferred_finalize(self, &context).await;
            return;
        }
        let project = self.carryover_projects_late_terminals();
        self.update_carryover_subagent_status(
            child_session_id,
            status.into(),
            Some(result),
            project,
        )
        .await;
    }

    /// `applyTerminal` of `applyFinalizedActiveTurnSubagentTerminal`.
    async fn apply_finalized_terminal(
        self: &Arc<Self>,
        context: &AcpTurnRef,
        subagent: &AcpSubagentRef,
        update: &AcpAdapterV2SubagentUpdate,
    ) -> bool {
        if !acp_subagent_status_is_terminal(update.status.as_str()) {
            return false;
        }
        let completed = lock(context).finalized_status == Some(AcpTurnEndStatus::Completed);
        if acp_subagent_status_is_terminal(&task_status(subagent))
            && (lock(subagent).terminal_status_projected || !completed)
        {
            return true;
        }
        if completed {
            self.emit_subagent(context, update).await;
        } else {
            self.mutate_carryover_subagent_status(
                subagent,
                update.status,
                Some(update.result.clone()),
            );
        }
        true
    }

    /// `applyFinalizedActiveTurnSubagentTerminal`.
    pub async fn apply_finalized_active_turn_subagent_terminal(
        self: &Arc<Self>,
        context: &AcpTurnRef,
        notification: &Value,
    ) -> bool {
        if self.flavor().extract_subagent_update.is_none() {
            return false;
        }
        let update = &notification["update"];
        let session_id = notification["sessionId"].as_str().unwrap_or_default();
        let kind = update["sessionUpdate"].as_str().unwrap_or_default();
        if matches!(kind, "tool_call" | "tool_call_update") {
            for tool_call in self.normalized_tool_calls(notification) {
                let Some(reported) = self
                    .extract_subagent_update(&tool_call)
                    .filter(|update| acp_subagent_status_is_terminal(update.status.as_str()))
                else {
                    continue;
                };
                let child_session_id = reported.child_session_id.as_deref();
                let subagent = {
                    let turn = lock(context);
                    turn.subagents
                        .get(&reported.native_task_id)
                        .or_else(|| turn.subagents_by_session_id.get(child_session_id?))
                        .or_else(|| turn.subagents_by_session_id.get(session_id))
                        .cloned()
                };
                let Some(subagent) = subagent else {
                    continue;
                };
                let matches = {
                    let subagent = lock(&subagent);
                    reported.native_task_id == subagent_native_task_id(&subagent)
                        || child_session_id.is_some_and(|child| {
                            subagent.child_session_id.as_deref() == Some(child)
                                || child == session_id
                        })
                };
                if matches
                    && self
                        .apply_finalized_terminal(context, &subagent, &reported)
                        .await
                {
                    return true;
                }
            }
        }
        if kind == "user_message_chunk"
            && let Some(text) = text_content(update)
            && let Some(extract) = &self.flavor().extract_subagent_end_notice
            && let Some(notice) = extract(text)
        {
            let subagent = lock(context)
                .subagents_by_session_id
                .get(&notice.child_session_id)
                .cloned();
            if let Some(subagent) = subagent {
                let reported = {
                    let subagent = lock(&subagent);
                    end_notice_update(
                        &subagent,
                        subagent_native_task_id(&subagent),
                        &notice.child_session_id,
                        notice.status,
                        None,
                    )
                };
                return self
                    .apply_finalized_terminal(context, &subagent, &reported)
                    .await;
            }
        }
        false
    }

    /// Projects the terminal status a subagent already has.
    async fn project_present_status(&self, subagent: &AcpSubagentRef) {
        let (status, result) = {
            let subagent = lock(subagent);
            (
                subagent.task["status"]
                    .as_str()
                    .and_then(subagent_update_status),
                subagent.task["result"].as_str().map(str::to_owned),
            )
        };
        if let Some(status) = status {
            self.project_carryover_subagent_status(subagent, status, Some(result))
                .await;
        }
    }

    /// `projectDeferredCarryoverTerminals`.
    pub async fn project_deferred_carryover_terminals(&self, subagents: Vec<AcpSubagentRef>) {
        for subagent in subagents {
            if !acp_subagent_status_blocks_turn_settlement(&task_status(&subagent))
                && !lock(&subagent).terminal_status_projected
            {
                self.project_present_status(&subagent).await;
            }
        }
    }

    /// `terminalizeCarryoverSubagents`.
    pub async fn terminalize_carryover_subagents(&self, carryover: Option<AcpCarryoverSubagents>) {
        for subagent in carryover
            .into_iter()
            .flat_map(|carryover| carryover.subagents)
        {
            self.terminalize_subagent_tools(&subagent);
            if !acp_subagent_status_is_terminal(&task_status(&subagent)) {
                self.project_carryover_subagent_status(
                    &subagent,
                    AcpSubagentUpdateStatus::Interrupted,
                    None,
                )
                .await;
            } else if !lock(&subagent).terminal_status_projected {
                self.project_present_status(&subagent).await;
            }
        }
    }

    /// `markPromptStarted`. Only the flavor's own start marker counts: agents also send late
    /// updates for the previous prompt (Kiro's context usage) and echoes that arrive before they
    /// would honor a cancel.
    fn mark_prompt_started(&self, notification: &Value) {
        let Some(starts) = &self.flavor().cancel_after_prompt_starts else {
            return;
        };
        let Some(context) = self.active_turn() else {
            return;
        };
        let started = {
            let turn = lock(&context);
            if notification["sessionId"].as_str() != Some(turn.native_thread_id.as_str())
                || !turn.prompt_dispatched.is_done()
            {
                return;
            }
            turn.prompt_started.clone()
        };
        if (starts.is_start)(&notification["update"]) {
            started.succeed(());
        }
    }

    fn normalize_session_updates(&self, notification: Value) -> Vec<Value> {
        match &self.flavor().normalize_session_update {
            Some(normalize) => normalize(notification),
            None => vec![notification],
        }
    }

    /// `projectAcpRuntimeSessionUpdateEffect`; `raw_notification` is a `SessionNotification`.
    pub async fn project_acp_runtime_session_update_effect(
        self: &Arc<Self>,
        raw_notification: Value,
    ) -> Result<(), AcpError> {
        let flavor = self.flavor();
        if flavor
            .ignore_session_update
            .as_ref()
            .is_some_and(|ignore| ignore(&raw_notification))
        {
            return Ok(());
        }
        // Replayed history feeds snapshots only; it must not drive live turn or wake state.
        if session_update_is_replay(&raw_notification) {
            for replayed in self.normalize_session_updates(raw_notification) {
                self.record_loaded_history(&replayed, false).await;
            }
            return Ok(());
        }
        let session_id = raw_notification["sessionId"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        self.note_prompt_progress(Some(&raw_notification));
        self.note_agent_update(&raw_notification);
        if let Some(fork) = &flavor.fork_from_turn
            && let Some(native_prompt_id) = (fork.native_turn_id)(&raw_notification)
            && let Some(context) = self.active_turn()
        {
            let mut turn = lock(&context);
            if turn.native_thread_id == session_id {
                turn.native_prompt_id.get_or_insert(native_prompt_id);
            }
        }
        if let Some(injected) = flavor
            .steering
            .as_ref()
            .and_then(|steering| steering.injected_steer_id.as_ref())
            && let Some(steer_id) = injected(&raw_notification)
        {
            self.steer_injection(&steer_id).succeed(());
        }
        self.mark_prompt_started(&raw_notification);
        if let Some(embedded) = embedded_terminal_ids_from_session_update(&raw_notification) {
            self.with_state(|state| {
                state.embedded_terminals.remember(AcpEmbeddedTerminals {
                    session_id: session_id.clone(),
                    terminal_ids: embedded.terminal_ids,
                    tool_call_id: embedded.tool_call_id,
                });
            });
        }
        let notification = match &self.client_terminals {
            None => raw_notification,
            Some(terminals) => {
                resolve_embedded_terminal_content(raw_notification, |session_id, terminal_id| {
                    terminals.read_output_snapshot(session_id, terminal_id)
                })
            }
        };
        let kind = notification["update"]["sessionUpdate"]
            .as_str()
            .unwrap_or_default();
        if kind == "available_commands_update" {
            let commands = notification["update"]["availableCommands"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            let names: HashSet<String> = commands
                .iter()
                .filter_map(|command| command["name"].as_str())
                .map(|name| js_trim(name).to_lowercase())
                .collect();
            self.advertised_command_names
                .send_modify(|current: &mut HashMap<_, _>| {
                    current.insert(session_id, names);
                });
            if let Some(on_update) = &flavor.on_available_commands_update {
                on_update(commands).await;
            }
        }
        if matches!(kind, "config_option_update" | "current_mode_update")
            && let Some(on_update) = &flavor.on_session_configuration_update
            && let Some(runtime) = self.runtime()
        {
            let config_options = runtime.get_config_options().await;
            let mode_state = runtime.get_mode_state().await;
            let models = self.with_state(|state| {
                state
                    .active_session_setup
                    .as_ref()?
                    .session_setup_result
                    .get("models")
                    .cloned()
            });
            on_update(config_options, mode_state, models).await;
        }
        for normalized in self.normalize_session_updates(notification) {
            let update = &normalized["update"];
            // Turn projection misses compactions that finish while idle or after settlement.
            if update["sessionUpdate"] == "compaction_update" && update["status"] == "completed" {
                self.mark_session_compacted(
                    normalized["sessionId"].as_str().unwrap_or_default(),
                    update["compactionId"].as_str(),
                );
            }
            self.handle_session_update(&normalized).await;
        }
        Ok(())
    }

    /// `projectAcpRuntimeSessionUpdate`.
    pub async fn project_acp_runtime_session_update(
        self: &Arc<Self>,
        generation: u64,
        notification: Value,
    ) -> Result<(), AcpError> {
        self.run_runtime_callback_at_generation(
            generation,
            self.project_acp_runtime_session_update_effect(notification),
        )
        .await
        .unwrap_or(Ok(()))
    }

    /// `clientPolicyContext`: post-settle background work retains the latest turn policy.
    pub fn client_policy_context(&self) -> AcpClientPolicyContext {
        self.with_state(|state| match &state.active_turn {
            Some(context) => {
                let turn = lock(context);
                AcpClientPolicyContext {
                    policy: turn.input.runtime_policy.clone(),
                    turn_key: Some(turn.provider_turn_id.clone()),
                }
            }
            None => AcpClientPolicyContext {
                policy: state.latest_runtime_policy.clone(),
                turn_key: None,
            },
        })
    }

    /// `denyClientRequest`: logs the refusal and answers its error.
    pub fn deny_client_request(
        &self,
        operation: &str,
        disposition: AcpPermissionDisposition,
    ) -> AcpError {
        let asks = disposition == AcpPermissionDisposition::Ask;
        self.host.log_warning(
            "ACP client policy denied a client-mediated operation",
            json!({
                "operation": operation,
                "disposition": if asks { "ask" } else { "deny" },
            }),
        );
        let message = if asks {
            format!(
                "The active T3 runtime policy requires approval for {operation}. Request permission with session/request_permission before retrying."
            )
        } else {
            format!("The active T3 runtime policy does not allow {operation}.")
        };
        acp_request_error(-32603, &message, None)
    }

    /// `guardClientTerminalCreate`.
    pub fn guard_client_terminal_create(&self) -> Result<(), AcpError> {
        let AcpClientPolicyContext { policy, turn_key } = self.client_policy_context();
        let disposition = acp_client_execute_disposition(&acp_runtime_policy(&policy));
        let allowed = match disposition {
            AcpPermissionDisposition::Allow => true,
            AcpPermissionDisposition::Ask => self.with_state(|state| {
                state
                    .client_policy_grants
                    .allows_execute(turn_key.as_deref())
            }),
            AcpPermissionDisposition::Deny => false,
        };
        if allowed {
            Ok(())
        } else {
            Err(self.deny_client_request("terminal/create", disposition))
        }
    }

    /// `wireAcpRuntimeTerminalHandlers`.
    pub async fn wire_acp_runtime_terminal_handlers(
        self: &Arc<Self>,
        target_runtime: &AcpRuntimeRef,
    ) {
        let Some(terminals) = self.client_terminals.clone() else {
            return;
        };
        let clients = terminals.clone();
        target_runtime
            .handle_create_terminal(request_handler(self, move |session, request, _| {
                let terminals = clients.clone();
                async move {
                    session.guard_client_terminal_create()?;
                    let request: CreateTerminalRequest = decode(request)?;
                    encode(terminals.create(&request).await.map_err(terminal_error)?)
                }
            }))
            .await;
        let clients = terminals.clone();
        target_runtime
            .handle_terminal_output(Arc::new(move |request, _| {
                let terminals = clients.clone();
                Box::pin(async move {
                    let request: TerminalRequest = decode(request)?;
                    encode(terminals.output(&request).map_err(terminal_error)?)
                })
            }))
            .await;
        let clients = terminals.clone();
        target_runtime
            .handle_terminal_wait_for_exit(Arc::new(move |request, _| {
                let terminals = clients.clone();
                Box::pin(async move {
                    let request: TerminalRequest = decode(request)?;
                    encode(
                        terminals
                            .wait_for_exit(&request)
                            .await
                            .map_err(terminal_error)?,
                    )
                })
            }))
            .await;
        let clients = terminals.clone();
        target_runtime
            .handle_terminal_kill(Arc::new(move |request, _| {
                let terminals = clients.clone();
                Box::pin(async move {
                    let request: TerminalRequest = decode(request)?;
                    terminals.kill(&request).await.map_err(terminal_error)?;
                    Ok(json!({}))
                })
            }))
            .await;
        target_runtime
            .handle_terminal_release(Arc::new(move |request, _| {
                let terminals = terminals.clone();
                Box::pin(async move {
                    let request: TerminalRequest = decode(request)?;
                    terminals.release(&request).await.map_err(terminal_error)?;
                    Ok(json!({}))
                })
            }))
            .await;
    }

    /// `wireAcpRuntimeMcpHandlers`.
    pub async fn wire_acp_runtime_mcp_handlers(
        &self,
        target_runtime: &AcpRuntimeRef,
        mcp_bridge: Option<AcpMcpOverAcpBridge>,
    ) {
        let Some(bridge) = mcp_bridge else {
            return;
        };
        let connect = bridge.clone();
        target_runtime
            .handle_mcp_connect(Arc::new(move |request, _| {
                let response = connect.connect(&request).map_err(bridge_error);
                Box::pin(std::future::ready(response))
            }))
            .await;
        let message = bridge.clone();
        target_runtime
            .handle_mcp_message(Arc::new(move |request, _| {
                let bridge = message.clone();
                Box::pin(async move { bridge.message(&request).await.map_err(bridge_error) })
            }))
            .await;
        let notification = bridge.clone();
        target_runtime
            .handle_mcp_notification(Arc::new(move |request| {
                let bridge = notification.clone();
                Box::pin(async move { bridge.notification(&request).await.map_err(bridge_error) })
            }))
            .await;
        target_runtime
            .handle_mcp_disconnect(Arc::new(move |request, _| {
                let bridge = bridge.clone();
                Box::pin(async move { bridge.disconnect(&request).await.map_err(bridge_error) })
            }))
            .await;
    }

    /// `adoptLateSessionSetup`. The adopted response never passes through the raw session-update
    /// handler, so this is its one catalog publication.
    pub async fn adopt_late_session_setup(
        self: &Arc<Self>,
        target_runtime: &AcpRuntimeRef,
        result: AcpSessionRuntimeStartResult,
        provisional_build_snapshot: Option<Arc<AcpNativeBuildConfiguration>>,
    ) {
        let models = result.session_setup_result.get("models").cloned();
        let adopted = self.with_state(|state| {
            let Some(current) = &mut state.active_session_setup else {
                return false;
            };
            if current.session_id != result.session_id {
                return false;
            }
            // A build snapshot saved before the adoption was seen holds the provisional state; one
            // saved by a deferred openSession configuration already read the adopted options and
            // stays.
            let snapshots = &mut state.native_build_configuration_by_session_id;
            if let Some(provisional) = &provisional_build_snapshot
                && snapshots
                    .get(&result.session_id)
                    .is_some_and(|saved| Arc::ptr_eq(saved, provisional))
            {
                snapshots.remove(&result.session_id);
            }
            *current = result;
            // The selection was configured against the provisional setup's options, so the next
            // turn re-applies it against the real ones.
            state.active_selection = None;
            state.active_interaction_mode = None;
            true
        });
        if !adopted {
            return;
        }
        self.parts.refresh_model_switch_capability(self).await;
        if let Some(on_update) = &self.flavor().on_session_configuration_update {
            let config_options = target_runtime.get_config_options().await;
            let mode_state = target_runtime.get_mode_state().await;
            on_update(config_options, mode_state, models).await;
        }
    }

    async fn handle_runtime_event(
        self: &Arc<Self>,
        target_runtime: &AcpRuntimeRef,
        event: AcpSessionRuntimeEvent,
    ) {
        let flavor_event = self
            .flavor()
            .on_session_event
            .as_ref()
            .map(|on_event| (on_event, event_json(&event)));
        match event {
            AcpSessionRuntimeEvent::Parsed(AcpParsedSessionEvent::ConfigOptionsUpdated {
                ..
            }) => {
                self.parts.refresh_model_switch_capability(self).await;
            }
            AcpSessionRuntimeEvent::SessionSetupAdopted { result } => {
                let (snapshot, configured) = self.with_state(|state| {
                    (
                        state
                            .native_build_configuration_by_session_id
                            .get(&result.session_id)
                            .cloned(),
                        state.late_session_setup.open_session_configured,
                    )
                });
                if configured {
                    self.adopt_late_session_setup(target_runtime, result, snapshot)
                        .await;
                } else {
                    let session = Arc::downgrade(self);
                    let runtime = Arc::clone(target_runtime);
                    let adopt: BoxFuture<'static, ()> = Box::pin(async move {
                        if let Some(session) = session.upgrade() {
                            session
                                .adopt_late_session_setup(&runtime, result, snapshot)
                                .await;
                        }
                    });
                    self.with_state(|state| state.late_session_setup.pending = Some(adopt));
                }
            }
            _ => {}
        }
        if let Some((on_event, event)) = flavor_event {
            let cwd = self
                .input
                .runtime_policy
                .cwd
                .clone()
                .unwrap_or_else(|| self.host.cwd());
            on_event(event, cwd).await;
        }
    }

    fn fork_runtime_events(
        self: &Arc<Self>,
        target_runtime: &AcpRuntimeRef,
        generation: u64,
        handler_options: &AcpHandlerOptions,
    ) {
        let mut events = target_runtime.get_events();
        let scope = handler_options
            .scope
            .clone()
            .or_else(|| self.with_state(|state| state.runtime_scope.clone()))
            .unwrap_or_else(|| self.session_scope.clone());
        let session: Weak<Self> = Arc::downgrade(self);
        let runtime = Arc::downgrade(target_runtime);
        scope.fork_in(async move {
            while let Some(event) = events.next().await {
                if let AcpSessionRuntimeEvent::EventStreamBarrier { acknowledge } = &event {
                    acknowledge.succeed(());
                    continue;
                }
                let (Some(session), Some(runtime)) = (session.upgrade(), runtime.upgrade()) else {
                    return;
                };
                session
                    .run_runtime_callback_at_generation(
                        generation,
                        session.handle_runtime_event(&runtime, event),
                    )
                    .await;
            }
        });
    }

    async fn register_answered_request(&self, generation: u64, transport_request_id: &str) {
        self.register_native_response_acknowledgement(
            generation,
            transport_request_id,
            AcpDeferred::new(),
        )
        .await;
    }

    fn permission_disposition(
        &self,
        policy: &ProviderAdapterV2RuntimePolicy,
        request: &Value,
    ) -> AcpPermissionDisposition {
        match &self.flavor().permission_disposition {
            Some(disposition) => disposition(policy, request),
            None => acp_permission_disposition(&acp_runtime_policy(policy), request),
        }
    }

    /// The callback that admits a permission request: an answer by policy, or a request to the
    /// user.
    async fn admit_permission(
        &self,
        generation: u64,
        params: &Value,
        answerable_params: &Value,
        transport_request_id: &str,
    ) -> Result<AdmittedPermission, AcpError> {
        let follows = self.with_state(|state| state.follows_agent_work_state);
        let context = if follows {
            self.active_turn()
        } else {
            Some(self.active_context()?)
        };
        let tool_call = &params["toolCall"];
        let (policy, known_kind) = match &context {
            Some(context) => {
                let turn = lock(context);
                let known_kind = tool_call["toolCallId"]
                    .as_str()
                    .and_then(|id| turn.tool_state.tools.get(id))
                    .and_then(|tool| tool.call.kind.clone());
                (turn.input.runtime_policy.clone(), known_kind)
            }
            None => (
                self.with_state(|state| state.latest_runtime_policy.clone()),
                None,
            ),
        };
        // Kiro sends the tool's kind on its `tool_call` and leaves it off the permission request
        // for that call; take it from the tool already seen under the same id so policy can tell a
        // read from a write.
        let disposition = match known_kind {
            Some(kind) if tool_call["kind"].is_null() && tool_call.is_object() => {
                let mut request = params.clone();
                request["toolCall"]["kind"] = Value::String(kind);
                self.permission_disposition(&policy, &request)
            }
            _ => self.permission_disposition(&policy, params),
        };
        Ok(match disposition {
            AcpPermissionDisposition::Allow => AdmittedPermission::Immediate(permission_response(
                select_auto_approved_permission_option(answerable_params),
            )),
            AcpPermissionDisposition::Deny => AdmittedPermission::Immediate(permission_response(
                select_permission_option_id(answerable_params, ProviderApprovalDecision::Decline),
            )),
            AcpPermissionDisposition::Ask => {
                let context = self.active_context()?;
                AdmittedPermission::Pending(
                    self.begin_approval_request(&context, params, generation, transport_request_id)
                        .await,
                )
            }
        })
    }

    async fn answer_permission_request(
        self: &Arc<Self>,
        generation: u64,
        native_params: Value,
        transport_request_id: &str,
    ) -> Result<Value, AcpError> {
        let flavor = self.flavor();
        let (post_settle, active_session_id, tracked_turn) = self.with_state(|state| {
            (
                state.post_settle_continuation_enabled,
                state.active_session_id.clone(),
                state.active_turn.clone(),
            )
        });
        let is_active_session = active_session_id.is_some()
            && native_params["sessionId"].as_str() == active_session_id.as_deref();
        let wakes_detached = post_settle && flavor.wake_on_detached_request;
        if wakes_detached && !is_active_session {
            return Ok(cancelled_permission());
        }
        let tool_call_id = native_params["toolCall"]["toolCallId"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let params = match tracked_turn.filter(|_| is_active_session) {
            Some(turn) => with_tracked_permission_tool_call(
                &native_params,
                lock(&turn)
                    .tool_state
                    .tools
                    .get(&tool_call_id)
                    .map(|tool| &tool.call),
            ),
            None => native_params,
        };
        let question = flavor
            .extract_permission_question
            .as_ref()
            .and_then(|extract| extract(&params));
        if let Some(question) = question {
            let session_id = params["sessionId"].as_str().unwrap_or_default();
            let request = AcpAdapterV2UserInputRequest {
                native_item_id: format!("{session_id}:question:{tool_call_id}"),
                native_request_id: tool_call_id,
                questions: vec![question.question],
            };
            let user_input = self
                .request_user_input_with_admission(
                    generation,
                    Box::pin(std::future::ready(request)),
                    transport_request_id,
                )
                .await?;
            let response = user_input
                .answers
                .as_ref()
                .and_then(|answers| (question.respond)(answers));
            user_input.acknowledge_native_response.await?;
            return Ok(response.unwrap_or_else(cancelled_permission));
        }
        let mut answerable_params = params.clone();
        if let Some(options) = &flavor.answerable_permission_options {
            answerable_params["options"] = Value::Array(options(&params));
        }
        let (follows, latest_policy) = self.with_state(|state| {
            (
                state.follows_agent_work_state,
                state.latest_runtime_policy.clone(),
            )
        });
        let waits = wakes_detached
            || (follows
                && self.permission_disposition(&latest_policy, &params)
                    == AcpPermissionDisposition::Ask);
        if waits && !self.await_request_turn(generation).await {
            return Ok(cancelled_permission());
        }
        let admitted = self
            .run_runtime_callback_at_generation(
                generation,
                self.admit_permission(
                    generation,
                    &params,
                    &answerable_params,
                    transport_request_id,
                ),
            )
            .await;
        let Some(admitted) = admitted else {
            return std::future::pending().await;
        };
        let approval = match admitted? {
            AdmittedPermission::Pending(approval) => approval,
            AdmittedPermission::Immediate(response) => {
                let checked = self
                    .run_runtime_callback_at_generation(
                        generation,
                        self.register_answered_request(generation, transport_request_id),
                    )
                    .await;
                return match checked {
                    Some(()) => Ok(response),
                    None => std::future::pending().await,
                };
            }
        };
        let forget = ForgetRuntimeRequest::new(self, generation, &approval.request_id);
        let answered = approval.decision.wait().await;
        forget.run().await;
        // A card that never offered "this session" (Kiro's, whose allow_always saves a workspace
        // rule) cannot be answered with it by a stale client or a hand-made respond call.
        let withheld = answered == ProviderApprovalDecision::AcceptForSession
            && flavor.approval_options.as_ref().is_some_and(|options| {
                !options(&params)
                    .iter()
                    .any(|option| option["decision"] == "acceptForSession")
            });
        let decision = if withheld {
            ProviderApprovalDecision::Accept
        } else {
            answered
        };
        let scope = match decision {
            ProviderApprovalDecision::Accept => Some("turn"),
            ProviderApprovalDecision::AcceptForSession => Some("session"),
            _ => None,
        };
        if let Some(scope) = scope {
            let grant = AcpApprovalGrantInput {
                tool_kind: parse_permission_request(&params).kind,
                scope: scope.to_owned(),
                turn_key: lock(&approval.context).provider_turn_id.clone(),
            };
            self.with_state(|state| state.client_policy_grants.record_approval(&grant));
        }
        let response = if decision == ProviderApprovalDecision::Cancel {
            cancelled_permission()
        } else {
            permission_response(select_permission_option_id(&answerable_params, decision))
        };
        let checked = self
            .run_runtime_callback_at_generation(generation, std::future::ready(response))
            .await;
        let Some(response) = checked else {
            return std::future::pending().await;
        };
        self.acknowledge_native_response(generation, &approval.transport_request_id)
            .await?;
        Ok(response)
    }

    async fn answer_elicitation(
        self: &Arc<Self>,
        generation: u64,
        params: Value,
        transport_request_id: &str,
    ) -> Result<Value, AcpError> {
        let flavor = self.flavor();
        let mode = params["mode"].as_str();
        let approves_mcp_call = params["_meta"]["codex_approval_kind"] == "mcp_tool_call"
            || transport_request_id.starts_with("mcp_tool_call_approval_");
        if mode == Some("form") && approves_mcp_call {
            let disposition = self
                .run_runtime_callback_at_generation(generation, async {
                    let context = self.active_context()?;
                    let policy = acp_runtime_policy(&lock(&context).input.runtime_policy);
                    let disposition = acp_mcp_tool_approval_elicitation_disposition(
                        &policy,
                        &params,
                        Some(transport_request_id),
                    );
                    if !matches!(disposition, None | Some(AcpPermissionDisposition::Ask)) {
                        self.register_answered_request(generation, transport_request_id)
                            .await;
                    }
                    Ok::<_, AcpError>(disposition)
                })
                .await;
            let Some(disposition) = disposition else {
                return std::future::pending().await;
            };
            if disposition? == Some(AcpPermissionDisposition::Allow) {
                return Ok(json!({ "action": "accept", "content": {} }));
            }
        }
        let message = params["message"].as_str().unwrap_or_default();
        if mode == Some("url")
            && let (Some(url), Some(elicitation_id)) =
                (params["url"].as_str(), params["elicitationId"].as_str())
        {
            let accepted = self
                .run_runtime_callback_at_generation(generation, async {
                    self.register_answered_request(generation, transport_request_id)
                        .await;
                    match &flavor.on_url_elicitation {
                        Some(on_url) => {
                            on_url(AcpUrlElicitation {
                                elicitation_id: elicitation_id.to_owned(),
                                url: url.to_owned(),
                                message: message.to_owned(),
                            })
                            .await
                        }
                        None => false,
                    }
                })
                .await;
            return match accepted {
                None => std::future::pending().await,
                Some(true) => Ok(json!({ "action": "accept" })),
                Some(false) => Ok(json!({ "action": "decline" })),
            };
        }
        let Some(schema) = params
            .get("requestedSchema")
            .filter(|_| mode == Some("form"))
        else {
            return Ok(json!({ "action": "decline" }));
        };
        let native_form = flavor
            .extract_elicitation_form
            .as_ref()
            .and_then(|extract| extract(&params))
            .map(|form| with_optional_choices(form, Some(schema)));
        let form = match native_form {
            Some(form) => form,
            None => {
                let allow_other = params["_meta"]["cognition.ai/allowOther"] == true;
                let Some(form) = parse_elicitation_form(schema, message, allow_other) else {
                    return Ok(json!({ "action": "decline" }));
                };
                let questions = form
                    .questions
                    .iter()
                    .map(encode)
                    .collect::<Result<Vec<_>, _>>()?;
                AcpExtractedElicitationForm {
                    questions,
                    respond: Box::new(move |answers| match form.content(answers) {
                        Some(content) => json!({ "action": "accept", "content": content }),
                        None => json!({ "action": "cancel" }),
                    }),
                }
            }
        };
        let scope_id = match (params.get("sessionId"), &params["requestId"]) {
            (Some(session_id), _) => session_id.as_str().unwrap_or_default().to_owned(),
            (None, Value::String(request_id)) => format!("request:{request_id}"),
            (None, request_id) => format!("request:{request_id}"),
        };
        let questions = form.questions;
        let request = async {
            let turn_id = self
                .active_turn()
                .map(|turn| lock(&turn).native_turn_id.clone());
            let native_request_id = self.with_state(|state| {
                let ordinal = state.next_elicitation_ordinal;
                state.next_elicitation_ordinal += 1;
                let prefix = turn_id
                    .unwrap_or_else(|| format!("{scope_id}:s{}", state.elicitation_session_nonce));
                format!("{prefix}:elicitation:{ordinal}")
            });
            AcpAdapterV2UserInputRequest {
                native_item_id: native_request_id.clone(),
                native_request_id,
                questions,
            }
        };
        let user_input = self
            .request_user_input_with_admission(generation, Box::pin(request), transport_request_id)
            .await?;
        let response = match &user_input.answers {
            None => json!({ "action": "cancel" }),
            Some(answers) => (form.respond)(answers),
        };
        user_input.acknowledge_native_response.await?;
        Ok(response)
    }

    /// `wireAcpRuntimeHandlers`.
    pub async fn wire_acp_runtime_handlers(
        self: &Arc<Self>,
        target_runtime: &AcpRuntimeRef,
        handler_generation: u64,
        handler_options: AcpHandlerOptions,
    ) -> Result<(), AcpError> {
        self.fork_runtime_events(target_runtime, handler_generation, &handler_options);
        if let Some(file_system) = &self.flavor().client_file_system {
            let read_text_file = Arc::clone(&file_system.read_text_file);
            target_runtime
                .handle_read_text_file(request_handler(self, move |session, request, _| {
                    let policy = session.client_policy_context().policy;
                    let extra_roots =
                        policy
                            .workspace
                            .as_ref()
                            .map_or_else(Vec::new, |workspace| {
                                workspace
                                    .extra_roots
                                    .iter()
                                    .cloned()
                                    .chain(
                                        workspace.folders.iter().map(|folder| folder.path.clone()),
                                    )
                                    .collect()
                            });
                    read_text_file(request, policy.cwd, extra_roots)
                }))
                .await;
            if let Some(write_text_file) = file_system.write_text_file.clone() {
                target_runtime
                    .handle_write_text_file(request_handler(self, move |session, request, _| {
                        write_text_file(request, session.client_policy_context().policy.cwd)
                    }))
                    .await;
            }
        }
        if handler_options.mcp {
            let bridge = self.with_state(|state| state.runtime_mcp_bridge.clone());
            self.wire_acp_runtime_mcp_handlers(target_runtime, bridge)
                .await;
        }
        if handler_options.terminals {
            self.wire_acp_runtime_terminal_handlers(target_runtime)
                .await;
        }
        if handler_options.session_updates {
            let session = Arc::downgrade(self);
            let handler: AcpNotificationHandler = Arc::new(move |notification| {
                let session = session.upgrade();
                Box::pin(async move {
                    match session {
                        Some(session) => {
                            session
                                .project_acp_runtime_session_update(
                                    handler_generation,
                                    notification,
                                )
                                .await
                        }
                        None => Ok(()),
                    }
                })
            });
            target_runtime.handle_session_update(handler).await;
        }
        target_runtime
            .handle_request_permission(request_handler(
                self,
                move |session, params, context| async move {
                    let answer = Box::pin(async {
                        session
                            .answer_permission_request(
                                handler_generation,
                                params,
                                &context.request_id,
                            )
                            .await
                            .map_err(|cause| {
                                AcpError::transport(
                                    "Failed to handle an ACP permission request",
                                    cause.to_string(),
                                )
                            })
                    });
                    session
                        .holding_agent_request(handler_generation, answer)
                        .await
                },
            ))
            .await;
        target_runtime
            .handle_elicitation(request_handler(
                self,
                move |session, params, context| async move {
                    let answer = Box::pin(session.answer_elicitation(
                        handler_generation,
                        params,
                        &context.request_id,
                    ));
                    session
                        .holding_agent_request(handler_generation, answer)
                        .await
                },
            ))
            .await;
        if let Some(register_extensions) = &self.flavor().register_extensions {
            register_extensions(self.extension_context(target_runtime, handler_generation)).await?;
        }
        Ok(())
    }

    fn extension_context(
        self: &Arc<Self>,
        target_runtime: &AcpRuntimeRef,
        generation: u64,
    ) -> AcpAdapterV2ExtensionContext<AcpRuntimeRef> {
        let asking = Arc::downgrade(self);
        let planning = Arc::downgrade(self);
        AcpAdapterV2ExtensionContext {
            runtime: Arc::clone(target_runtime),
            report_provider_retry: extension_callback(
                self,
                move |session, report: super::AcpProviderRetryReport| async move {
                    session
                        .run_runtime_callback_at_generation(generation, async {
                            match serde_json::from_value(report.failure) {
                                Ok(failure) => {
                                    session.report_provider_retry(&report.session_id, failure);
                                }
                                Err(error) => session.host.log_warning(
                                    "ACP provider retry report has no valid failure",
                                    json!({ "error": error.to_string() }),
                                ),
                            }
                        })
                        .await;
                },
            ),
            request_user_input: Arc::new(move |request, context| {
                let session = asking.upgrade();
                Box::pin(async move {
                    let Some(session) = session else {
                        return std::future::pending().await;
                    };
                    session
                        .request_user_input_with_admission(
                            generation,
                            Box::pin(std::future::ready(request)),
                            &context.request_id,
                        )
                        .await
                })
            }),
            capture_proposed_plan: extension_callback(
                self,
                |session, markdown: String| async move { session.capture_proposed_plan(&markdown) },
            ),
            last_proposed_plan_markdown: Arc::new(move || {
                let markdown = planning
                    .upgrade()
                    .and_then(|session| session.last_proposed_plan_markdown());
                Box::pin(std::future::ready(markdown))
            }),
            finish_subagent: extension_callback(
                self,
                move |session, notice: AcpSubagentNotice| async move {
                    session
                        .run_runtime_callback_at_generation(generation, async {
                            if session.takes_reports_of(&notice.session_id) {
                                session
                                    .finish_subagent_from_notice(
                                        &notice.child_session_id,
                                        notice.status,
                                        notice.result,
                                    )
                                    .await;
                            }
                        })
                        .await;
                },
            ),
            mark_session_compacted: extension_callback(
                self,
                move |session, session_id: String| async move {
                    session
                        .run_runtime_callback_at_generation(generation, async {
                            session.mark_session_compacted(&session_id, None);
                        })
                        .await;
                },
            ),
            report_foreground_work: extension_callback(
                self,
                move |session, notice: AcpForegroundWorkNotice| async move {
                    session
                        .run_runtime_callback_at_generation(
                            generation,
                            session.report_foreground_work(notice),
                        )
                        .await;
                },
            ),
            apply_background_task_mutation: extension_callback(
                self,
                move |session, mutation: AcpBackgroundTaskMutation| async move {
                    session
                        .run_runtime_callback_at_generation(
                            generation,
                            session.apply_background_task_mutation(mutation),
                        )
                        .await;
                },
            ),
        }
    }

    /// Extension reports count for the active session, unless its run was stopped.
    fn takes_reports_of(&self, session_id: &str) -> bool {
        self.with_state(|state| {
            !state.stopped_run_quarantine && state.active_session_id.as_deref() == Some(session_id)
        })
    }

    /// `reportForegroundWork`.
    async fn report_foreground_work(self: &Arc<Self>, notice: AcpForegroundWorkNotice) {
        let context = self.with_state(|state| {
            if state.stopped_run_quarantine {
                return None;
            }
            if state.active_session_id.as_deref() == Some(notice.session_id.as_str()) {
                state.root_foreground_work = Some(notice.state);
            }
            state.active_turn.clone()
        });
        let Some(context) = context else {
            return;
        };
        let foreground_idle = {
            let mut turn = lock(&context);
            if turn.finalized || turn.interrupted || turn.native_thread_id != notice.session_id {
                return;
            }
            if notice.state == AcpForegroundState::Running {
                turn.work_accepted = true;
                return;
            }
            if !turn.work_accepted {
                return;
            }
            turn.foreground_idle.clone()
        };
        foreground_idle.succeed(());
        self.parts
            .finalize_turn(
                self,
                &context,
                AcpTurnEndStatus::Completed,
                None,
                AcpFinalizeTurnOptions::default(),
            )
            .await;
    }

    /// `applyBackgroundTaskMutation`.
    async fn apply_background_task_mutation(
        self: &Arc<Self>,
        mut mutation: AcpBackgroundTaskMutation,
    ) {
        if !self.takes_reports_of(&mutation.session_id) {
            return;
        }
        let task_id = mutation.task_id.clone();
        let context = self.background_command_turn(&task_id);
        if mutation.status != AcpBackgroundTaskStatus::Running
            && let Some(context) = context
        {
            let mut turn = lock(&context);
            let is_command = mutation
                .report
                .as_ref()
                .is_some_and(|report| report.kind == "command");
            if is_command || turn.background_commands.contains_key(&task_id) {
                let previous = turn.background_commands.get(&task_id).cloned().flatten();
                let output = mutation
                    .output
                    .take()
                    .or_else(|| {
                        previous
                            .as_ref()
                            .and_then(|previous| previous.output.clone())
                    })
                    .or_else(|| {
                        let tool_call_id =
                            turn.tool_call_ids_by_background_task_id.get(&task_id)?;
                        let tool = turn.tool_state.tools.get(tool_call_id)?;
                        Some(tool_output_text(&tool.call))
                    });
                // Missing exit codes decode as success; they cannot undo a known failure.
                let failed_before = previous
                    .is_some_and(|previous| previous.status == AcpBackgroundCommandStatus::Failed);
                if failed_before {
                    mutation.status = AcpBackgroundTaskStatus::Failed;
                }
                mutation.output.clone_from(&output);
                turn.background_commands.insert(
                    task_id.clone(),
                    Some(AcpBackgroundCommandResult {
                        status: if mutation.status == AcpBackgroundTaskStatus::Failed {
                            AcpBackgroundCommandStatus::Failed
                        } else {
                            AcpBackgroundCommandStatus::Completed
                        },
                        output,
                    }),
                );
            }
        }
        let ended = match mutation.status {
            AcpBackgroundTaskStatus::Running => None,
            AcpBackgroundTaskStatus::Completed => Some((
                AcpBackgroundCommandStatus::Completed,
                NotificationOutcome::Completed,
            )),
            AcpBackgroundTaskStatus::Failed => Some((
                AcpBackgroundCommandStatus::Failed,
                NotificationOutcome::Failed,
            )),
        };
        if let Some((_, outcome)) = ended
            && let Some(report) = mutation.report
            && !self.with_state(|state| {
                state
                    .handled_background_task_ids_in_active_turn
                    .contains(&task_id)
            })
        {
            self.record_wake_report(
                &task_id,
                BackgroundWorkReport {
                    kind: report.kind,
                    label: report.label,
                    child_thread_id: report.child_thread_id,
                    exit_code: report.exit_code,
                    outcome,
                },
            );
        }
        self.parts
            .apply_late_background_mutation(
                self,
                &mutation.session_id,
                AcpLateBackgroundMutation {
                    task_id: task_id.clone(),
                    status: mutation.status,
                },
            )
            .await;
        if let Some((status, _)) = ended {
            self.parts
                .finish_registered_background_tool(
                    self,
                    AcpFinishedBackgroundTool {
                        task_id,
                        status,
                        output: mutation.output,
                    },
                )
                .await;
        }
    }
}

impl AcpProjectionPart for AcpAdapterParts {
    fn update_carryover_subagent_status<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        native_id_or_child_session_id: &'a str,
        status: AcpSubagentUpdateStatus,
        result: Option<Option<String>>,
        project: bool,
    ) -> BoxFuture<'a, bool> {
        Box::pin(session.update_carryover_subagent_status(
            native_id_or_child_session_id,
            status,
            result,
            project,
        ))
    }
    fn apply_finalized_active_turn_subagent_terminal<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        context: &'a AcpTurnRef,
        notification: &'a Value,
    ) -> BoxFuture<'a, bool> {
        Box::pin(session.apply_finalized_active_turn_subagent_terminal(context, notification))
    }
    fn project_deferred_carryover_terminals<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        subagents: Vec<AcpSubagentRef>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(session.project_deferred_carryover_terminals(subagents))
    }
    fn terminalize_carryover_subagents<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        carryover: Option<AcpCarryoverSubagents>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(session.terminalize_carryover_subagents(carryover))
    }
    fn project_acp_runtime_session_update_effect<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        raw_notification: Value,
    ) -> BoxFuture<'a, Result<(), AcpError>> {
        Box::pin(session.project_acp_runtime_session_update_effect(raw_notification))
    }
    fn project_acp_runtime_session_update<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        generation: u64,
        notification: Value,
    ) -> BoxFuture<'a, Result<(), AcpError>> {
        Box::pin(session.project_acp_runtime_session_update(generation, notification))
    }
    fn wire_acp_runtime_terminal_handlers<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        target_runtime: &'a AcpRuntimeRef,
    ) -> BoxFuture<'a, ()> {
        Box::pin(session.wire_acp_runtime_terminal_handlers(target_runtime))
    }
    fn wire_acp_runtime_mcp_handlers<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        target_runtime: &'a AcpRuntimeRef,
        mcp_bridge: Option<AcpMcpOverAcpBridge>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(session.wire_acp_runtime_mcp_handlers(target_runtime, mcp_bridge))
    }
    fn wire_acp_runtime_handlers<'a>(
        &'a self,
        session: &'a AcpSessionRef,
        target_runtime: &'a AcpRuntimeRef,
        handler_generation: u64,
        handler_options: AcpHandlerOptions,
    ) -> BoxFuture<'a, Result<(), AcpError>> {
        Box::pin(session.wire_acp_runtime_handlers(
            target_runtime,
            handler_generation,
            handler_options,
        ))
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::Mutex;

    use pretty_assertions::assert_eq;
    use tokio::task::JoinHandle;

    use super::super::acp_completed_turn_should_terminalize_tool::PendingRuntimeRequestKind;
    use super::super::acp_model_selection_error::AcpExtractedPermissionQuestion;
    use super::super::acp_negotiated_flag::AcpAdapterV2ClientTerminals;
    use super::super::acp_session::AcpSessionFlavor;
    use super::super::acp_session_test_support::{RecordingRuntime, TestSession, subagent, turn};
    use super::*;
    use crate::provider_acp::server_client_terminals::AcpTerminalChild;

    type Answer = JoinHandle<Result<Value, AcpError>>;

    struct Wired {
        test: TestSession,
        runtime: Arc<RecordingRuntime>,
        spawned: Arc<Mutex<Vec<String>>>,
    }

    fn policy(mode: &str) -> Value {
        json!({ "runtimeMode": mode, "interactionMode": "default", "cwd": "/work" })
    }

    fn read_only() -> Value {
        json!({
            "runtimeMode": "full-access",
            "interactionMode": "default",
            "cwd": "/work",
            "approvalPolicy": "never",
            "sandboxPolicy": { "type": "readOnly" },
        })
    }

    /// A wired session with client terminals, whose turn runs under `policy`.
    async fn wired_with(policy: Value, configure: impl FnOnce(&mut AcpSessionFlavor)) -> Wired {
        let policy: ProviderAdapterV2RuntimePolicy = serde_json::from_value(policy).unwrap();
        let spawned = Arc::new(Mutex::new(Vec::new()));
        let test = TestSession::open_with(configure, |input| {
            input.input.runtime_policy = policy.clone();
            input.options.client_terminals = Some(AcpAdapterV2ClientTerminals::default());
            let spawned = Arc::clone(&spawned);
            input.client_terminals_services.spawner = Arc::new(move |command| {
                lock(&spawned).push(command.command);
                Box::pin(std::future::ready(Ok(AcpTerminalChild {
                    stdout: Box::pin(futures::stream::empty()),
                    stderr: Box::pin(futures::stream::empty()),
                    exit_code: Box::pin(std::future::ready(Ok(0))),
                    kill: Arc::new(|_| Box::pin(std::future::ready(()))),
                    dispose: Arc::new(|| Box::pin(std::future::ready(()))),
                })))
            });
        })
        .await;
        let context = turn();
        lock(&context).input.runtime_policy = policy;
        test.session.with_state(|state| {
            state.active_turn = Some(context);
            state.active_session_id = Some("root".to_owned());
        });
        let runtime = Arc::new(RecordingRuntime::default());
        let target: AcpRuntimeRef = runtime.clone();
        test.session
            .wire_acp_runtime_handlers(&target, 0, AcpHandlerOptions::default())
            .await
            .unwrap();
        Wired {
            test,
            runtime,
            spawned,
        }
    }

    async fn wired(policy: Value) -> Wired {
        wired_with(policy, |_| {}).await
    }

    impl Wired {
        /// Sends a request and lets it run until it waits.
        async fn send(&self, handler: &'static str, params: Value, id: &str) -> Answer {
            let handler = Arc::clone(lock(&self.runtime.request_handlers).get(handler).unwrap());
            let answer = tokio::spawn(handler(
                params,
                AcpRequestContext {
                    request_id: id.to_owned(),
                    method: "test".to_owned(),
                },
            ));
            self.test.settle().await;
            answer
        }

        async fn permission(&self, params: Value) -> Answer {
            self.send("handle_request_permission", params, "transport")
                .await
        }

        fn pending(&self) -> Option<PendingRuntimeRequestKind> {
            self.test.session.with_state(|state| {
                state
                    .pending_runtime_requests
                    .values()
                    .next()
                    .map(|request| request.kind.clone())
            })
        }

        fn decide(&self, decision: ProviderApprovalDecision) {
            match self.pending() {
                Some(PendingRuntimeRequestKind::Approval { decision: pending }) => {
                    assert!(pending.succeed(decision));
                }
                _ => panic!("expected a pending approval"),
            }
        }

        fn answer(&self, answers: Option<Value>) {
            match self.pending() {
                Some(PendingRuntimeRequestKind::UserInput { answers: pending }) => {
                    assert!(
                        pending.succeed(
                            answers.map(|answers| { answers.as_object().cloned().unwrap() })
                        )
                    );
                }
                _ => panic!("expected a pending question"),
            }
        }

        async fn create_terminal(&self) -> Result<Value, AcpError> {
            self.send(
                "handle_create_terminal",
                json!({ "sessionId": "root", "command": "ls" }),
                "terminal",
            )
            .await
            .await
            .unwrap()
        }

        fn spawns(&self) -> usize {
            lock(&self.spawned).len()
        }
    }

    fn options(kinds: &[&str]) -> Value {
        kinds
            .iter()
            .map(|kind| json!({ "optionId": kind, "name": kind, "kind": kind }))
            .collect()
    }

    const ALL: [&str; 3] = ["allow_once", "allow_always", "reject_once"];

    fn request(kind: Option<&str>, kinds: &[&str]) -> Value {
        let mut tool_call = json!({ "toolCallId": "tool", "title": "Run tests" });
        if let Some(kind) = kind {
            tool_call["kind"] = json!(kind);
        }
        json!({ "sessionId": "root", "toolCall": tool_call, "options": options(kinds) })
    }

    fn selected(option_id: &str) -> Value {
        json!({ "outcome": { "outcome": "selected", "optionId": option_id } })
    }

    #[tokio::test]
    async fn an_allowed_request_is_answered_without_asking() {
        let mut wired = wired(policy("full-access")).await;
        let answer = wired.permission(request(Some("execute"), &ALL)).await;
        assert_eq!(answer.await.unwrap().unwrap(), selected("allow_once"));
        let answer = wired
            .permission(request(Some("execute"), &["reject_once"]))
            .await;
        assert_eq!(answer.await.unwrap().unwrap(), cancelled_permission());
        assert_eq!(wired.test.drain(), Vec::<Value>::new());
    }

    #[tokio::test]
    async fn a_denied_request_never_gets_an_allow_option() {
        let mut wired = wired(read_only()).await;
        let answer = wired.permission(request(Some("execute"), &ALL)).await;
        assert_eq!(answer.await.unwrap().unwrap(), selected("reject_once"));
        let answer = wired
            .permission(request(Some("execute"), &["allow_once", "allow_always"]))
            .await;
        assert_eq!(answer.await.unwrap().unwrap(), cancelled_permission());
        assert_eq!(wired.test.drain(), Vec::<Value>::new());
        assert!(wired.create_terminal().await.is_err());
        assert_eq!(wired.spawns(), 0);
    }

    #[tokio::test]
    async fn the_users_decision_picks_the_option_and_the_grant() {
        for (decision, expected, granted) in [
            (
                ProviderApprovalDecision::Accept,
                selected("allow_once"),
                true,
            ),
            (
                ProviderApprovalDecision::AcceptForSession,
                selected("allow_always"),
                true,
            ),
            (
                ProviderApprovalDecision::AcceptAlways,
                selected("reject_once"),
                false,
            ),
            (
                ProviderApprovalDecision::Decline,
                selected("reject_once"),
                false,
            ),
            (
                ProviderApprovalDecision::Cancel,
                cancelled_permission(),
                false,
            ),
        ] {
            let wired = wired(policy("approval-required")).await;
            let answer = wired.permission(request(Some("execute"), &ALL)).await;
            assert!(!answer.is_finished());
            wired.decide(decision);
            assert_eq!(answer.await.unwrap().unwrap(), expected);
            assert!(wired.pending().is_none());
            assert_eq!(wired.create_terminal().await.is_ok(), granted);
            assert_eq!(wired.spawns(), usize::from(granted));
        }
    }

    #[tokio::test]
    async fn a_decision_without_a_matching_option_cancels() {
        let wired = wired(policy("approval-required")).await;
        let answer = wired
            .permission(request(Some("execute"), &["allow_once"]))
            .await;
        wired.decide(ProviderApprovalDecision::Decline);
        assert_eq!(answer.await.unwrap().unwrap(), cancelled_permission());
    }

    /// The four "answers Always allow with …" cases.
    #[tokio::test]
    async fn always_allow_answers_with_the_agents_own_option() {
        let option = |id: &str, kind: &str| json!({ "optionId": id, "name": id, "kind": kind });
        let reject = option("reject-once", "reject_once");
        for (first, expected) in [
            (
                vec![
                    option("allow-once", "allow_once"),
                    option("allow-always", "allow_always"),
                ],
                "allow-always",
            ),
            (vec![option("allow-once", "allow_once")], "allow-once"),
            (
                vec![option(" opaque-choice ", "allow_once")],
                " opaque-choice ",
            ),
            (vec![option(" ", "allow_once")], " "),
        ] {
            let wired = wired(policy("approval-required")).await;
            let mut params = request(Some("execute"), &[]);
            params["options"] = first.into_iter().chain([reject.clone()]).collect();
            let answer = wired.permission(params).await;
            wired.decide(ProviderApprovalDecision::AcceptForSession);
            assert_eq!(answer.await.unwrap().unwrap(), selected(expected));
        }
    }

    /// "does not turn an unknown permission approval into an execute grant" and the five
    /// "$label" cases on ID-only and explicit approvals.
    #[tokio::test]
    async fn only_an_execute_approval_grants_execution() {
        for (tracked, requested, granted) in [
            (None, None, false),
            (Some("execute"), None, true),
            (Some("other"), None, false),
            (Some("execute"), Some("execute"), true),
            (Some("execute"), Some("switch_mode"), false),
            (Some("other"), Some("other"), false),
        ] {
            let mut wired = wired(policy("approval-required")).await;
            if let Some(kind) = tracked {
                let context = wired.test.session.active_turn().unwrap();
                track_tool(&context, kind);
            }
            let mut params = request(requested, &["allow_once"]);
            params["toolCall"].as_object_mut().unwrap().remove("title");
            let answer = wired.permission(params).await;
            if tracked.is_some() {
                let events = wired.test.drain();
                let item = events
                    .iter()
                    .find(|event| event["turnItem"]["type"] == "approval_request")
                    .unwrap();
                assert_eq!(item["turnItem"]["prompt"], "git status");
                assert_eq!(item["turnItem"]["requestKind"], "command");
            }
            wired.decide(ProviderApprovalDecision::Accept);
            assert_eq!(answer.await.unwrap().unwrap(), selected("allow_once"));
            let created = wired.create_terminal().await;
            assert_eq!(created.is_ok(), granted, "{tracked:?} {requested:?}");
            assert_eq!(wired.spawns(), usize::from(granted));
        }
    }

    /// Tracks the tool of the mock agent's update.
    fn track_tool(context: &AcpTurnRef, kind: &str) {
        use super::super::node_status::AcpTurnTool;
        use crate::acp_session_update::parse_session_update_event;

        let update = json!({
            "sessionId": "root",
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "tool",
                "title": "git status",
                "kind": kind,
                "status": "pending",
                "rawInput": { "command": "git status" },
            },
        });
        for event in parse_session_update_event(&update).events {
            if let AcpParsedSessionEvent::ToolCallUpdated { tool_call, .. } = event {
                lock(context).tool_state.tools.insert(
                    "tool".to_owned(),
                    AcpTurnTool {
                        call: tool_call,
                        background_command_task_id: None,
                    },
                );
            }
        }
        assert!(lock(context).tool_state.tools.contains_key("tool"));
    }

    #[tokio::test]
    async fn a_missing_kind_comes_from_the_tool_already_seen() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        let wired = wired_with(policy("approval-required"), move |flavor| {
            flavor.permission_disposition = Some(Arc::new(move |_, request| {
                lock(&log).push(request["toolCall"]["kind"].clone());
                AcpPermissionDisposition::Deny
            }));
        })
        .await;
        track_tool(&wired.test.session.active_turn().unwrap(), "read");
        for kind in [None, Some("edit")] {
            let answer = wired.permission(request(kind, &ALL)).await;
            assert_eq!(answer.await.unwrap().unwrap(), selected("reject_once"));
        }
        assert_eq!(*lock(&seen), [json!("read"), json!("edit")]);
    }

    #[tokio::test]
    async fn a_session_answer_that_was_not_offered_counts_for_the_turn() {
        let wired = wired_with(policy("approval-required"), |flavor| {
            flavor.approval_options = Some(Arc::new(|_| vec![json!({ "decision": "accept" })]));
        })
        .await;
        let answer = wired.permission(request(Some("execute"), &ALL)).await;
        wired.decide(ProviderApprovalDecision::AcceptForSession);
        assert_eq!(answer.await.unwrap().unwrap(), selected("allow_once"));
        assert!(wired.create_terminal().await.is_ok());
        lock(&wired.test.session.active_turn().unwrap()).provider_turn_id = "next".to_owned();
        assert!(wired.create_terminal().await.is_err());
    }

    #[tokio::test]
    async fn only_answerable_options_are_answered() {
        let wired = wired_with(policy("full-access"), |flavor| {
            flavor.answerable_permission_options = Some(Arc::new(|_| Vec::new()));
        })
        .await;
        let answer = wired.permission(request(Some("execute"), &ALL)).await;
        assert_eq!(answer.await.unwrap().unwrap(), cancelled_permission());
    }

    #[tokio::test]
    async fn a_replaced_runtime_gets_no_permission_answer() {
        let wired = wired(policy("approval-required")).await;
        let answer = wired.permission(request(Some("execute"), &ALL)).await;
        let pending = wired.pending();
        wired
            .test
            .session
            .with_state(|state| state.runtime_callback_generation = 9);
        let Some(PendingRuntimeRequestKind::Approval { decision }) = pending else {
            panic!("expected a pending approval");
        };
        decision.succeed(ProviderApprovalDecision::Accept);
        wired.test.settle().await;
        assert!(!answer.is_finished());
        answer.abort();
        let late = wired.permission(request(Some("execute"), &ALL)).await;
        assert!(!late.is_finished());
        late.abort();
    }

    #[tokio::test]
    async fn a_request_without_a_turn_fails_as_a_transport_error() {
        let wired = wired(policy("full-access")).await;
        wired
            .test
            .session
            .with_state(|state| state.active_turn = None);
        let answer = wired.permission(request(Some("execute"), &ALL)).await;
        let error = answer.await.unwrap().unwrap_err();
        assert_eq!(
            error.error_message,
            "ACP transport operation failed: Failed to handle an ACP permission request."
        );
    }

    #[tokio::test]
    async fn a_detached_request_of_another_session_is_cancelled() {
        let wired = wired_with(policy("full-access"), |flavor| {
            flavor.wake_on_detached_request = true;
        })
        .await;
        wired.test.session.with_state(|state| {
            state.post_settle_continuation_enabled = true;
        });
        let mut params = request(Some("execute"), &ALL);
        params["sessionId"] = json!("other");
        let answer = wired.permission(params).await;
        assert_eq!(answer.await.unwrap().unwrap(), cancelled_permission());
    }

    #[tokio::test]
    async fn a_stopped_run_cancels_its_waiting_requests() {
        let wired = wired(policy("approval-required")).await;
        wired.test.session.with_state(|state| {
            state.follows_agent_work_state = true;
            state.stopped_run_quarantine = true;
        });
        let answer = wired.permission(request(Some("execute"), &ALL)).await;
        assert_eq!(answer.await.unwrap().unwrap(), cancelled_permission());
        assert!(wired.create_terminal().await.is_err());
    }

    #[tokio::test]
    async fn a_permission_question_cancels_without_an_answer() {
        for (answers, expected) in [
            (None, cancelled_permission()),
            (Some(json!({ "other": "x" })), cancelled_permission()),
            (Some(json!({ "q": "allow_once" })), selected("allow_once")),
        ] {
            let wired = wired_with(policy("full-access"), |flavor| {
                flavor.extract_permission_question = Some(Arc::new(|_| {
                    Some(AcpExtractedPermissionQuestion {
                        question: json!({ "id": "q" }),
                        respond: Box::new(|answers| Some(selected(answers.get("q")?.as_str()?))),
                    })
                }));
            })
            .await;
            let answer = wired.permission(request(Some("execute"), &ALL)).await;
            assert!(!answer.is_finished());
            wired.answer(answers);
            assert_eq!(answer.await.unwrap().unwrap(), expected);
        }
    }

    #[tokio::test]
    async fn terminal_create_follows_the_policy() {
        let allowed = wired(policy("full-access")).await;
        assert!(allowed.create_terminal().await.unwrap()["terminalId"].is_string());
        assert_eq!(allowed.spawns(), 1);

        const ASK: &str = "The active T3 runtime policy requires approval for terminal/create. Request permission with session/request_permission before retrying.";
        let mut null_policy = policy("full-access");
        null_policy["approvalPolicy"] = Value::Null;
        for (policy, message) in [
            (policy("approval-required"), ASK),
            (policy("auto-accept-edits"), ASK),
            (null_policy, ASK),
            (
                read_only(),
                "The active T3 runtime policy does not allow terminal/create.",
            ),
        ] {
            let refused = wired(policy).await;
            let error = refused.create_terminal().await.unwrap_err();
            assert_eq!(
                (error.code, error.error_message.as_str()),
                (-32603, message)
            );
            assert_eq!(refused.spawns(), 0);
            assert_eq!(
                *lock(&refused.test.host.logs),
                ["ACP client policy denied a client-mediated operation"]
            );
        }
    }

    #[tokio::test]
    async fn grants_open_terminals_only_where_the_policy_asks() {
        let grant = |scope: &str, turn_key: &str| AcpApprovalGrantInput {
            tool_kind: "execute".to_owned(),
            scope: scope.to_owned(),
            turn_key: turn_key.to_owned(),
        };
        for (policy, grant, allowed) in [
            (
                policy("approval-required"),
                grant("turn", "provider-turn"),
                true,
            ),
            (policy("approval-required"), grant("turn", "other"), false),
            (policy("approval-required"), grant("session", "other"), true),
            (read_only(), grant("session", "provider-turn"), false),
        ] {
            let wired = wired(policy).await;
            wired
                .test
                .session
                .with_state(|state| state.client_policy_grants.record_approval(&grant));
            assert_eq!(wired.create_terminal().await.is_ok(), allowed);
            assert_eq!(wired.spawns(), usize::from(allowed));
        }
    }

    #[tokio::test]
    async fn without_a_turn_the_latest_policy_decides() {
        let wired = wired(policy("approval-required")).await;
        wired.test.session.with_state(|state| {
            state.active_turn = None;
            state
                .client_policy_grants
                .record_approval(&AcpApprovalGrantInput {
                    tool_kind: "execute".to_owned(),
                    scope: "turn".to_owned(),
                    turn_key: "provider-turn".to_owned(),
                });
        });
        assert_eq!(wired.test.session.client_policy_context().turn_key, None);
        assert!(wired.create_terminal().await.is_err());
        assert_eq!(wired.spawns(), 0);
    }

    async fn elicit(wired: &Wired, params: Value) -> Answer {
        wired.send("handle_elicitation", params, "transport").await
    }

    fn form(schema: Value) -> Value {
        json!({
            "sessionId": "root",
            "message": "Approve this request?",
            "mode": "form",
            "requestedSchema": schema,
        })
    }

    /// Asks the form; `answers: None` dismisses it. Without a question, no ids come back.
    async fn run_form(schema: Value, answers: Option<Value>) -> (Option<Vec<Value>>, Value) {
        let mut wired = wired(policy("full-access")).await;
        let answer = elicit(&wired, form(schema)).await;
        let questions = wired
            .test
            .drain()
            .iter()
            .find_map(|event| event["turnItem"]["questions"].as_array().cloned());
        if questions.is_some() {
            wired.answer(answers);
        }
        (questions, answer.await.unwrap().unwrap())
    }

    /// "auto-approves tagged MCP elicitations under full-access policy".
    #[tokio::test]
    async fn tagged_mcp_approvals_follow_the_policy() {
        let mut params = form(json!({
            "type": "object",
            "properties": { "approved": { "type": "boolean", "title": "Approved" } },
        }));
        params["_meta"] = json!({ "codex_approval_kind": "mcp_tool_call" });
        let mut allowed = wired(policy("full-access")).await;
        let answer = elicit(&allowed, params.clone()).await;
        assert_eq!(
            answer.await.unwrap().unwrap(),
            json!({ "action": "accept", "content": {} })
        );
        assert_eq!(allowed.test.drain(), Vec::<Value>::new());

        let asked = wired(policy("approval-required")).await;
        let answer = elicit(&asked, params).await;
        assert!(!answer.is_finished());
        asked.answer(None);
        assert_eq!(
            answer.await.unwrap().unwrap(),
            json!({ "action": "cancel" })
        );
    }

    #[tokio::test]
    async fn untagged_forms_are_asked_even_with_full_access() {
        let (questions, response) = run_form(
            json!({ "type": "object", "properties": { "ok": { "type": "boolean" } } }),
            None,
        )
        .await;
        assert_eq!(questions.unwrap().len(), 1);
        assert_eq!(response, json!({ "action": "cancel" }));
    }

    #[tokio::test]
    async fn urls_and_unknown_modes_are_declined_unless_the_flavor_accepts() {
        let url = json!({
            "sessionId": "root",
            "mode": "url",
            "message": "Sign in",
            "url": "https://example.com",
            "elicitationId": "e",
        });
        let declined = json!({ "action": "decline" });
        let plain = wired(policy("full-access")).await;
        for params in [
            url.clone(),
            json!({ "sessionId": "root", "mode": "other", "message": "" }),
            json!({ "sessionId": "root", "mode": "form", "message": "" }),
        ] {
            assert_eq!(
                elicit(&plain, params).await.await.unwrap().unwrap(),
                declined
            );
        }
        for (accepts, expected) in [(true, json!({ "action": "accept" })), (false, declined)] {
            let wired = wired_with(policy("full-access"), move |flavor| {
                flavor.on_url_elicitation = Some(Arc::new(move |input| {
                    assert_eq!(input.url, "https://example.com");
                    Box::pin(std::future::ready(accepts))
                }));
            })
            .await;
            let answer = elicit(&wired, url.clone()).await;
            assert_eq!(answer.await.unwrap().unwrap(), expected);
        }
    }

    /// "asks form fields with their fixed choices and answers in the declared types".
    #[tokio::test]
    async fn forms_ask_fixed_choices_and_answer_in_the_declared_types() {
        let (questions, response) = run_form(
            json!({
                "type": "object",
                "properties": {
                    "color": { "type": "string", "title": "Color", "enum": ["red", "green"] },
                    "size": { "type": "string", "oneOf": [
                        { "const": "m", "title": "Medium" },
                        { "const": "l", "title": "Large" },
                    ] },
                    "tags": { "type": "array", "items": { "type": "string", "enum": ["a", "b", "c"] } },
                    "areas": { "type": "array", "items": { "anyOf": [
                        { "const": "api", "title": "API", "description": "Server routes" },
                        { "const": "ui", "title": "Interface" },
                    ] } },
                    "confirm": { "type": "boolean" },
                    "count": { "type": "integer" },
                    "ratio": { "type": "number" },
                    "limit": { "type": "integer" },
                    "note": { "type": "string", "enum": null },
                },
                "required": ["color", "tags", "confirm", "count"],
            }),
            Some(json!({
                "color": "green",
                "size": "l",
                "tags": ["c", "a", "unknown", "a"],
                "areas": ["ui", "api"],
                "confirm": "false",
                "count": "3",
                "ratio": " 0.5 ",
                "limit": "3.7",
                "note": "hi",
                "extra": "not in the form",
            })),
        )
        .await;
        let asked: Vec<Value> = questions
            .unwrap()
            .iter()
            .map(|question| {
                let labels: Vec<_> = question["options"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|option| option["label"].clone())
                    .collect();
                json!([
                    question["id"],
                    labels,
                    question["multiSelect"],
                    question["allowCustomAnswer"],
                ])
            })
            .collect();
        assert_eq!(
            asked,
            [
                json!(["color", ["red", "green"], null, false]),
                json!(["size", ["Medium", "Large"], null, false]),
                json!(["tags", ["a", "b", "c"], true, false]),
                json!(["areas", ["API", "Interface"], true, false]),
                json!(["confirm", ["true", "false"], null, false]),
                json!(["count", [], null, null]),
                json!(["ratio", [], null, null]),
                json!(["limit", [], null, null]),
                json!(["note", [], null, null]),
            ]
        );
        assert_eq!(
            response,
            json!({ "action": "accept", "content": {
                "color": "green",
                "size": "l",
                "tags": ["c", "a"],
                "areas": ["ui", "api"],
                "confirm": false,
                "count": 3,
                "ratio": 0.5,
                "note": "hi",
            } })
        );
    }

    /// "keeps explicit empty selections and checks selection counts".
    #[tokio::test]
    async fn forms_keep_empty_selections_and_check_counts() {
        let field = |extra: Value| {
            let mut field =
                json!({ "type": "array", "items": { "type": "string", "enum": ["a", "b", "c"] } });
            for (key, value) in extra.as_object().unwrap() {
                field[key] = value.clone();
            }
            field
        };
        let schema = json!({
            "type": "object",
            "properties": {
                "none": field(json!({ "default": [] })),
                "all": field(json!({ "maxItems": 3 })),
                "optionalNone": field(json!({})),
                "some": field(json!({ "minItems": 1 })),
                "tooMany": field(json!({ "maxItems": 1 })),
                "single": field(json!({})),
                "unknownOnly": field(json!({})),
                "omitted": field(json!({})),
            },
            "required": ["none", "all", "some"],
        });
        for (answers, expected) in [
            (
                json!({
                    "none": [], "all": ["a", "b", "c"], "optionalNone": [], "some": ["b"],
                    "tooMany": ["a", "b"], "single": "a", "unknownOnly": ["z"],
                }),
                json!({ "action": "accept", "content": {
                    "none": [], "all": ["a", "b", "c"], "optionalNone": [], "some": ["b"],
                } }),
            ),
            (
                json!({ "none": [], "all": ["a"], "some": [] }),
                json!({ "action": "cancel" }),
            ),
            (
                json!({ "all": ["a"], "some": ["a"] }),
                json!({ "action": "cancel" }),
            ),
        ] {
            assert_eq!(run_form(schema.clone(), Some(answers)).await.1, expected);
        }
    }

    /// "answers a field named __proto__ like any other field".
    #[tokio::test]
    async fn forms_treat_proto_as_a_plain_field() {
        let (questions, response) = run_form(
            json!({
                "type": "object",
                "properties": {
                    "__proto__": { "type": "string", "enum": ["a", "b"] },
                    "name": { "type": "string" },
                },
                "required": ["__proto__", "name"],
            }),
            Some(json!({ "__proto__": "b", "name": "hi" })),
        )
        .await;
        let ids: Vec<_> = questions.unwrap().iter().map(|q| q["id"].clone()).collect();
        assert_eq!(ids, ["__proto__", "name"]);
        assert_eq!(
            response,
            json!({ "action": "accept", "content": { "__proto__": "b", "name": "hi" } })
        );
    }

    /// "declines a form whose selection counts the client cannot answer, without asking" and
    /// "declines a form with a field it cannot ask for, without asking".
    #[tokio::test]
    async fn forms_that_cannot_be_answered_are_declined_without_asking() {
        let tags = |bounds: Value| {
            let mut field =
                json!({ "type": "array", "items": { "type": "string", "enum": ["a", "b"] } });
            for (key, value) in bounds.as_object().unwrap() {
                field[key] = value.clone();
            }
            json!({ "tags": field })
        };
        for properties in [
            tags(json!({ "minItems": 2, "maxItems": 1 })),
            tags(json!({ "minItems": 3 })),
            tags(json!({ "maxItems": 0 })),
            json!({
                "color": { "type": "string", "enum": ["red"] },
                "files": { "type": "array", "items": { "type": "_upload" } },
            }),
        ] {
            let (questions, response) =
                run_form(json!({ "type": "object", "properties": properties }), None).await;
            assert_eq!(questions, None);
            assert_eq!(response, json!({ "action": "decline" }));
        }
    }

    /// "cancels a form whose required answer does not fit, or that is dismissed".
    #[tokio::test]
    async fn forms_cancel_on_a_bad_required_answer_or_a_dismissal() {
        let schema = json!({
            "type": "object",
            "properties": { "count": { "type": "integer" }, "note": { "type": "string" } },
            "required": ["count"],
        });
        for answers in [Some(json!({ "count": "two", "note": "hi" })), None] {
            let (questions, response) = run_form(schema.clone(), answers).await;
            assert!(questions.is_some());
            assert_eq!(response, json!({ "action": "cancel" }));
        }
    }

    #[tokio::test]
    async fn elicitation_ids_count_up_per_scope() {
        let mut wired = wired(policy("full-access")).await;
        let schema = json!({ "type": "object", "properties": { "ok": { "type": "boolean" } } });
        let first = elicit(&wired, form(schema.clone())).await;
        wired.answer(None);
        first.await.unwrap().unwrap();
        for (id, _) in [(json!(7), ()), (json!("x"), ())] {
            let mut params = form(schema.clone());
            params.as_object_mut().unwrap().remove("sessionId");
            params["requestId"] = id;
            let next = elicit(&wired, params).await;
            wired.answer(None);
            next.await.unwrap().unwrap();
        }
        let ids: Vec<_> = wired
            .test
            .drain()
            .iter()
            .filter(|event| event["runtimeRequest"]["status"] == "pending")
            .map(|event| event["runtimeRequest"]["id"].clone())
            .collect();
        assert_eq!(ids.len(), 3);
        let nonce = wired
            .test
            .session
            .with_state(|state| state.elicitation_session_nonce);
        let first = ids[0].as_str().unwrap();
        let base: u64 = first.rsplit(':').next().unwrap().parse().unwrap();
        assert_eq!(first, format!("request:root:s{nonce}:elicitation:{base}"));
        assert_eq!(
            ids[1],
            format!("request:request:7:s{nonce}:elicitation:{}", base + 1)
        );
        assert_eq!(
            ids[2],
            format!("request:request:x:s{nonce}:elicitation:{}", base + 2)
        );
    }

    #[tokio::test]
    async fn a_reloaded_session_gets_new_elicitation_ids_and_answers_its_own_question() {
        let schema = json!({ "type": "object", "properties": { "ok": { "type": "boolean" } } });
        let mut first = wired(policy("full-access")).await;
        let mut second = wired(policy("full-access")).await;
        let old = elicit(&first, form(schema.clone())).await;
        let old_id = first
            .test
            .drain()
            .iter()
            .find_map(|event| event["runtimeRequest"]["id"].as_str().map(str::to_owned))
            .unwrap();
        let new = elicit(&second, form(schema.clone())).await;
        let new_id = second
            .test
            .drain()
            .iter()
            .find_map(|event| event["runtimeRequest"]["id"].as_str().map(str::to_owned))
            .unwrap();
        assert_ne!(old_id, new_id);
        second.answer(Some(json!({ "ok": true })));
        assert_eq!(
            new.await.unwrap().unwrap(),
            json!({ "action": "accept", "content": { "ok": true } })
        );
        assert!(!old.is_finished());
        first.answer(None);
        assert_eq!(old.await.unwrap().unwrap(), json!({ "action": "cancel" }));
    }

    fn carry(test: &TestSession, projects: bool) -> AcpSubagentRef {
        let carried = subagent();
        test.session.with_state(|state| {
            state.active_session_id = Some("root".to_owned());
            state.carryover_subagents = Some(AcpCarryoverSubagents {
                session_id: "root".to_owned(),
                projects_late_terminals: projects,
                subagents: vec![Arc::clone(&carried)],
            });
        });
        carried
    }

    #[tokio::test]
    async fn a_carryover_terminal_is_projected_once() {
        let mut test = TestSession::open(|_| {}).await;
        let failed = AcpSubagentUpdateStatus::Failed;
        let done = AcpSubagentUpdateStatus::Completed;
        assert!(
            !test
                .session
                .update_carryover_subagent_status("child", done, None, true)
                .await
        );
        let carried = carry(&test, true);
        assert!(
            !test
                .session
                .update_carryover_subagent_status("unknown", done, None, true)
                .await
        );
        assert!(
            test.session
                .update_carryover_subagent_status("child", done, None, false)
                .await
        );
        assert_eq!(test.drain(), Vec::<Value>::new());
        assert_eq!(lock(&carried).task["status"], "completed");
        // The late projection of a status that was only stored.
        for expected in [4, 0] {
            assert!(
                test.session
                    .update_carryover_subagent_status("task", done, None, true)
                    .await
            );
            assert_eq!(test.drain().len(), expected);
        }
        // A finished subagent keeps its status.
        assert!(
            !test
                .session
                .update_carryover_subagent_status("task", failed, None, true)
                .await
        );
        assert_eq!(lock(&carried).task["status"], "completed");
    }

    #[tokio::test]
    async fn leftover_subagents_end_interrupted() {
        let mut test = TestSession::open(|_| {}).await;
        let running = carry(&test, true);
        let finished = subagent();
        lock(&finished).task["status"] = json!("completed");
        lock(&finished).task["result"] = json!("done");
        test.session
            .project_deferred_carryover_terminals(vec![Arc::clone(&running)])
            .await;
        assert_eq!(test.drain(), Vec::<Value>::new());
        test.session
            .terminalize_carryover_subagents(Some(AcpCarryoverSubagents {
                session_id: "root".to_owned(),
                projects_late_terminals: true,
                subagents: vec![Arc::clone(&running), Arc::clone(&finished)],
            }))
            .await;
        assert_eq!(lock(&running).task["status"], "interrupted");
        let results: Vec<_> = test
            .drain()
            .iter()
            .filter(|event| event["type"] == "subagent.updated")
            .map(|event| json!([event["subagent"]["status"], event["subagent"]["result"]]))
            .collect();
        assert_eq!(
            results,
            [json!(["interrupted", null]), json!(["completed", "done"])]
        );
        test.session
            .project_deferred_carryover_terminals(vec![finished])
            .await;
        assert_eq!(test.drain(), Vec::<Value>::new());
    }

    #[tokio::test]
    async fn a_notice_finishes_a_carryover_subagent_and_leaves_a_report() {
        let mut test = TestSession::open(|_| {}).await;
        let carried = carry(&test, true);
        test.session
            .finish_subagent_from_notice(
                "child",
                AcpSubagentStatus::Failed,
                Some("broken".to_owned()),
            )
            .await;
        assert_eq!(lock(&carried).task["status"], "failed");
        assert_eq!(lock(&carried).task["result"], "broken");
        assert_eq!(test.drain().len(), 4);
    }

    fn setup(session_id: &str) -> AcpSessionRuntimeStartResult {
        AcpSessionRuntimeStartResult {
            session_id: session_id.to_owned(),
            initialize_result: json!({}),
            session_setup_result: json!({ "models": ["late"] }),
        }
    }

    #[tokio::test]
    async fn a_late_setup_is_adopted_only_for_its_session() {
        let models = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&models);
        let test = TestSession::open(move |flavor| {
            flavor.on_session_configuration_update = Some(Arc::new(move |_, _, models| {
                lock(&log).push(models);
                Box::pin(std::future::ready(()))
            }));
        })
        .await;
        let runtime = Arc::new(RecordingRuntime::default());
        let target: AcpRuntimeRef = runtime.clone();
        test.session
            .adopt_late_session_setup(&target, setup("root"), None)
            .await;
        test.session
            .with_state(|state| state.active_session_setup = Some(setup("root")));
        test.session
            .adopt_late_session_setup(&target, setup("other"), None)
            .await;
        assert_eq!(test.parts.calls(), Vec::<&str>::new());
        runtime
            .calls
            .queue("get_config_options", Vec::<Value>::new());
        runtime.calls.queue(
            "get_mode_state",
            None::<crate::acp_session_config::AcpSessionModeState>,
        );
        test.session
            .adopt_late_session_setup(&target, setup("root"), None)
            .await;
        assert_eq!(test.parts.calls(), ["refresh_model_switch_capability"]);
        assert_eq!(*lock(&models), [Some(json!(["late"]))]);
        test.session.with_state(|state| {
            assert!(state.active_selection.is_none());
            assert!(state.active_interaction_mode.is_none());
        });
    }

    /// "direct Stop quarantine drops late background task mutations from the stopped run", the
    /// mutation's part.
    #[tokio::test]
    async fn a_stopped_run_drops_late_background_mutations() {
        let captured = Arc::new(Mutex::new(None));
        let slot = Arc::clone(&captured);
        let wired = wired_with(policy("full-access"), move |flavor| {
            flavor.register_extensions = Some(Arc::new(move |context| {
                *lock(&slot) = Some(context.apply_background_task_mutation);
                Box::pin(std::future::ready(Ok(())))
            }));
        })
        .await;
        let apply = lock(&captured).clone().unwrap();
        let mutation = |session_id: &str, status| AcpBackgroundTaskMutation {
            session_id: session_id.to_owned(),
            task_id: "task".to_owned(),
            status,
            output: None,
            report: None,
        };
        apply(mutation("root", AcpBackgroundTaskStatus::Running)).await;
        apply(mutation("root", AcpBackgroundTaskStatus::Completed)).await;
        assert_eq!(
            wired.test.parts.take_calls(),
            [
                "apply_late_background_mutation",
                "apply_late_background_mutation",
                "finish_registered_background_tool",
            ]
        );
        apply(mutation("other", AcpBackgroundTaskStatus::Running)).await;
        wired
            .test
            .session
            .with_state(|state| state.stopped_run_quarantine = true);
        apply(mutation("root", AcpBackgroundTaskStatus::Running)).await;
        assert_eq!(wired.test.parts.take_calls(), Vec::<&str>::new());
    }

    #[tokio::test]
    async fn a_known_command_failure_outlives_a_later_success() {
        let test = TestSession::open(|_| {}).await;
        let context = turn();
        lock(&context).background_commands.insert(
            "task".to_owned(),
            Some(AcpBackgroundCommandResult {
                status: AcpBackgroundCommandStatus::Failed,
                output: Some("boom".to_owned()),
            }),
        );
        test.session.with_state(|state| {
            state.active_turn = Some(context);
            state.active_session_id = Some("root".to_owned());
        });
        test.session
            .apply_background_task_mutation(AcpBackgroundTaskMutation {
                session_id: "root".to_owned(),
                task_id: "task".to_owned(),
                status: AcpBackgroundTaskStatus::Completed,
                output: None,
                report: None,
            })
            .await;
        assert_eq!(
            test.parts.arguments("finish_registered_background_tool"),
            [json!({ "taskId": "task", "status": "failed", "output": "boom" })]
        );
    }

    #[tokio::test]
    async fn foreground_idle_finalizes_accepted_work() {
        let test = TestSession::open(|_| {}).await;
        let context = turn();
        test.session.with_state(|state| {
            state.active_turn = Some(Arc::clone(&context));
            state.active_session_id = Some("root".to_owned());
        });
        let notice = |state| AcpForegroundWorkNotice {
            session_id: "root".to_owned(),
            state,
        };
        test.session
            .report_foreground_work(notice(AcpForegroundState::Idle))
            .await;
        assert_eq!(test.parts.calls(), Vec::<&str>::new());
        test.session
            .report_foreground_work(notice(AcpForegroundState::Running))
            .await;
        assert!(lock(&context).work_accepted);
        test.session
            .report_foreground_work(notice(AcpForegroundState::Idle))
            .await;
        assert_eq!(test.parts.calls(), ["finalize_turn"]);
        assert!(lock(&context).foreground_idle.is_done());
    }

    #[tokio::test]
    async fn the_raw_pipeline_filters_replays_and_names_commands() {
        let test = TestSession::open(|flavor| {
            flavor.ignore_session_update = Some(Arc::new(|update| {
                update["update"]["sessionUpdate"] == "noise"
            }));
        })
        .await;
        test.session
            .project_acp_runtime_session_update_effect(
                json!({ "sessionId": "root", "update": { "sessionUpdate": "noise" } }),
            )
            .await
            .unwrap();
        assert_eq!(test.parts.calls(), Vec::<&str>::new());
        for name in ["project_detached_background_command", "follow_native_child"] {
            test.parts.queue(name, false);
        }
        test.parts.queue(
            "buffer_post_settle_wake",
            super::super::acp_session_parts::AcpPostSettleWake {
                buffered: false,
                offer_continuation: false,
                stop_processing: true,
            },
        );
        test.session
            .project_acp_runtime_session_update_effect(json!({
                "sessionId": "root",
                "update": {
                    "sessionUpdate": "available_commands_update",
                    "availableCommands": [{ "name": " Compact ", "description": "" }],
                },
            }))
            .await
            .unwrap();
        assert_eq!(
            test.session.advertised_command_names.borrow()["root"],
            HashSet::from(["compact".to_owned()])
        );
    }
}

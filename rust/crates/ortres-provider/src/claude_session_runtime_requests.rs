//! `canUseTool` approvals and `AskUserQuestion` inside the session (`canUseToolEffect`,
//! `buildApprovalRequestArtifacts`, `cancelWithdrawnRequest` and `respondToRuntimeRequest` in
//! `ClaudeAdapterV2.ts`).
//!
//! The decision itself is P58's [`plan_can_use_tool`]; this module runs the steps it names
//! against the active turn: it starts the tool call, emits the request's node, runtime request
//! and turn item, keeps the request pending until orchestration answers it, and hands the
//! permission result back for the caller to write to the CLI
//! (`ClaudeControlChannel::permission_response`).

use serde_json::{Map, Value, json};

use super::callbacks::resume_dialog_result;
use super::{
    CLAUDE_PROVIDER, ClaudeSessionHost, ClaudeSessionRuntime, ClaudeSessionRuntimeError,
    TurnContext, derive_id, iso, native_ref, protocol,
};
use crate::adapter_event::{ProviderAdapterV2Event, RuntimeRequestUpdated};
use crate::claude_can_use_tool::{
    CanUseToolContext, CanUseToolDecision, ask_user_question_result, no_active_turn_deny,
    plan_can_use_tool,
};
use crate::claude_requests::{
    PermissionResultInput, ProviderApprovalDecision, permission_result_from_decision,
};
use crate::claude_session::ClaudeToolPermissionRequest;
use crate::claude_tool_input::ClaudeNativeToolInput;
use crate::server_elicitation_form::ElicitationForm;

/// What the session answers a `can_use_tool` request with.
#[derive(Debug, Clone, PartialEq)]
pub enum ClaudeToolPermissionOutcome {
    /// Write this permission result back to the CLI now.
    Answer(Value),
    /// A runtime request was emitted; [`ClaudeSessionRuntime::respond_to_runtime_request`]
    /// answers it.
    Pending { runtime_request_id: String },
    /// The thread's mode needs a decision and no turn is open: a continuation turn was requested
    /// and the request shows its card once that turn opens. Nothing is written back yet.
    AwaitingTurn,
}

/// A permission request held until a turn opens for it.
#[derive(Debug, Clone)]
pub(super) struct HeldPermissionRequest {
    pub(super) native_thread_id: String,
    request: Box<ClaudeToolPermissionRequest>,
    dialog_question: Option<String>,
}

/// An MCP elicitation held until a turn opens for its card.
#[derive(Debug, Clone)]
pub(super) struct HeldElicitation {
    pub(super) native_thread_id: String,
    pub(super) cli_request_id: String,
    pub(super) request: Value,
    pub(super) acceptance: Option<Value>,
}

/// What an answered card writes back to the CLI.
#[derive(Debug, Clone, PartialEq)]
pub enum ClaudeRequestAnswer {
    /// `ClaudeControlChannel::permission_response(&request, result)`.
    ToolPermission {
        request: Box<ClaudeToolPermissionRequest>,
        result: Value,
    },
    /// What the callback of this control request returns.
    Callback { request_id: String, result: Value },
}

#[derive(Debug, Clone)]
pub(super) enum PendingKind {
    Approval {
        request: Box<ClaudeToolPermissionRequest>,
        request_kind: &'static str,
        suggestions: Option<Vec<Value>>,
        managed_ceiling: bool,
    },
    UserInput {
        request: Box<ClaudeToolPermissionRequest>,
    },
    ResumeDialog {
        request: Box<ClaudeToolPermissionRequest>,
        question: String,
    },
    Elicitation {
        acceptance: Value,
        /// Remembered by "Always allow this session".
        grant_key: String,
    },
    ElicitationForm {
        form: ElicitationForm,
    },
}

/// One entry of `pendingRuntimeRequests`, with the artifacts `cancelWithdrawnRequest` closes.
#[derive(Debug, Clone)]
pub(super) struct PendingRuntimeRequest {
    runtime_request_id: String,
    /// The control request's `request_id`.
    cli_request_id: String,
    kind: PendingKind,
    node: Value,
    runtime_request: Value,
    turn_item: Value,
}

/// What `buildApprovalRequestArtifacts` needs beyond the turn.
pub(super) struct RequestArtifactsInput<'a> {
    pub native_item_id: &'a str,
    pub native_request_id: &'a str,
    pub parent_node_id: Option<String>,
    pub request_kind: &'a str,
    pub prompt: Option<Value>,
    pub presentation: Option<Map<String, Value>>,
    pub questions: Option<Vec<Value>>,
}

fn parse_decision(decision: &str) -> Option<ProviderApprovalDecision> {
    Some(match decision {
        "accept" => ProviderApprovalDecision::Accept,
        "acceptForSession" => ProviderApprovalDecision::AcceptForSession,
        "acceptAlways" => ProviderApprovalDecision::AcceptAlways,
        "decline" => ProviderApprovalDecision::Decline,
        "cancel" => ProviderApprovalDecision::Cancel,
        _ => return None,
    })
}

fn required_decision(
    input: &Value,
    request_kind: &str,
) -> Result<ProviderApprovalDecision, ClaudeSessionRuntimeError> {
    input
        .get("decision")
        .and_then(Value::as_str)
        .and_then(parse_decision)
        .ok_or_else(|| {
            let request_id = input["requestId"].as_str().unwrap_or_default();
            protocol(format!(
                "Claude {request_kind} request {request_id} requires an approval decision."
            ))
        })
}

fn with_status(value: &Value, fields: &[(&str, Value)]) -> Value {
    let mut out = value.clone();
    if let Some(object) = out.as_object_mut() {
        for (key, field) in fields {
            object.insert((*key).to_owned(), field.clone());
        }
    }
    out
}

/// `canUseTool` without a thread mode to apply: P58's no-active-turn deny.
fn no_turn_answer(
    request: &ClaudeToolPermissionRequest,
) -> Result<ClaudeToolPermissionOutcome, ClaudeSessionRuntimeError> {
    Ok(ClaudeToolPermissionOutcome::Answer(no_active_turn_deny(
        request.tool_use_id.as_deref(),
    )))
}

impl<H: ClaudeSessionHost> ClaudeSessionRuntime<H> {
    /// `canUseTool` for one `can_use_tool` request from the CLI.
    ///
    /// An [`ClaudeToolPermissionOutcome::Answer`] is written back at once; a
    /// [`ClaudeToolPermissionOutcome::Pending`] request waits for
    /// [`Self::respond_to_runtime_request`] (or [`Self::withdraw_request`]); an
    /// [`ClaudeToolPermissionOutcome::AwaitingTurn`] request waits for the continuation turn it
    /// requested.
    pub fn handle_tool_permission(
        &mut self,
        request: &ClaudeToolPermissionRequest,
    ) -> Result<ClaudeToolPermissionOutcome, ClaudeSessionRuntimeError> {
        self.ask_permission(request, None)
    }

    /// `canUseToolEffect`. With a `dialog_question` the question is the resume dialog's: a control
    /// request, not a tool call, so no `tool_result` would ever settle a tool row started for it.
    pub(super) fn ask_permission(
        &mut self,
        request: &ClaudeToolPermissionRequest,
        dialog_question: Option<&str>,
    ) -> Result<ClaudeToolPermissionOutcome, ClaudeSessionRuntimeError> {
        if self.active.is_none() {
            return self.ask_permission_without_turn(request, dialog_question);
        }
        let Some(context) = self.active.as_ref() else {
            return no_turn_answer(request);
        };
        let runtime_policy = context
            .input_runtime_policy
            .as_ref()
            .cloned()
            .unwrap_or(Value::Null);
        let interaction_mode = runtime_policy
            .get("interactionMode")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let approval_policy = runtime_policy
            .get("approvalPolicy")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let query_permission_mode = self
            .query
            .as_ref()
            .and_then(|query| query.permission_mode.clone());
        let plan = plan_can_use_tool(
            &CanUseToolContext {
                active_turn: true,
                install_permission_callback: context.query_policy.install_permission_callback,
                query_policy_permission_mode: &context.query_policy.permission_mode,
                query_context_permission_mode: query_permission_mode.as_deref(),
                interaction_mode: &interaction_mode,
                approval_policy: &approval_policy,
                held_for_echo: !context.echo.held_root_frames.is_empty(),
                start_tool_call_option: dialog_question.map(|_| false),
            },
            request,
        );
        let native_request_id = request.tool_use_id.clone().unwrap_or_default();
        let tool_input = ClaudeNativeToolInput::from_value(&request.input);
        if plan.remember_subagent_launch {
            self.with_active_turn(|runtime, context| {
                runtime.remember_subagent_launch(context, &native_request_id, &tool_input, None);
            });
        }
        if plan.start_tool_call_first {
            self.with_active_turn(|runtime, context| {
                runtime.ensure_tool_call_started(
                    context,
                    &native_request_id,
                    &request.tool_name,
                    tool_input.clone(),
                    None,
                    None,
                );
            });
        }
        if plan.release_held_frames {
            // The CLI waits on this answer and echoes no prompt meanwhile: show the held output.
            self.release_held_root_frames();
        }
        if plan.start_tool_call_after_release {
            self.with_active_turn(|runtime, context| {
                runtime.ensure_tool_call_started(
                    context,
                    &native_request_id,
                    &request.tool_name,
                    tool_input,
                    None,
                    None,
                );
            });
        }
        // Held frames are never results, so releasing them cannot end the turn.
        let Some(mut context) = self.active.take() else {
            return no_turn_answer(request);
        };
        let result = self.run_tool_permission_decision(
            &mut context,
            request,
            plan.decision,
            &runtime_policy,
            dialog_question,
        );
        self.active = Some(context);
        result
    }

    /// `canUseTool` with no active turn: apply the thread's query policy. A request the mode
    /// already allows is answered at once; one that needs a decision waits for the continuation
    /// turn it opens here.
    fn ask_permission_without_turn(
        &mut self,
        request: &ClaudeToolPermissionRequest,
        dialog_question: Option<&str>,
    ) -> Result<ClaudeToolPermissionOutcome, ClaudeSessionRuntimeError> {
        let Some((native_thread_id, plan)) = self.idle_permission_plan(request, dialog_question)
        else {
            return no_turn_answer(request);
        };
        match plan.decision {
            CanUseToolDecision::Answer(answer) => Ok(ClaudeToolPermissionOutcome::Answer(answer)),
            CanUseToolDecision::UserInput { .. }
            | CanUseToolDecision::ProposedPlan { .. }
            | CanUseToolDecision::Approval { .. } => {
                if !self.offer_wake_continuation(&native_thread_id) {
                    return no_turn_answer(request);
                }
                self.held_permissions.push(HeldPermissionRequest {
                    native_thread_id,
                    request: Box::new(request.clone()),
                    dialog_question: dialog_question.map(str::to_owned),
                });
                Ok(ClaudeToolPermissionOutcome::AwaitingTurn)
            }
        }
    }

    /// The thread's permission mode applied to a request with no active turn.
    fn idle_permission_plan(
        &self,
        request: &ClaudeToolPermissionRequest,
        dialog_question: Option<&str>,
    ) -> Option<(String, crate::claude_can_use_tool::CanUseToolPlan)> {
        let query = self.query.as_ref()?;
        let query_policy = query.query_policy.as_ref()?;
        let runtime_policy = query.input_runtime_policy.as_ref();
        let field = |key: &str| {
            runtime_policy
                .and_then(|policy| policy.get(key))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let interaction_mode = field("interactionMode");
        let approval_policy = field("approvalPolicy");
        let query_permission_mode = query.permission_mode.clone();
        let plan = plan_can_use_tool(
            &CanUseToolContext {
                active_turn: false,
                install_permission_callback: query_policy.install_permission_callback,
                query_policy_permission_mode: &query_policy.permission_mode,
                query_context_permission_mode: query_permission_mode.as_deref(),
                interaction_mode: &interaction_mode,
                approval_policy: &approval_policy,
                held_for_echo: false,
                start_tool_call_option: dialog_question.map(|_| false),
            },
            request,
        );
        Some((query.native_thread_id.clone(), plan))
    }

    /// Whether a held permission or elicitation request waits for a turn on this native thread.
    pub(super) fn has_held_requests(&self, native_thread_id: &str) -> bool {
        self.held_permissions
            .iter()
            .any(|held| held.native_thread_id == native_thread_id)
            || self
                .held_elicitations
                .iter()
                .any(|held| held.native_thread_id == native_thread_id)
    }

    /// Shows the cards of held permission requests in the turn that just opened, or answers them
    /// at once when the turn's mode allows them.
    pub(super) fn process_held_permissions(&mut self, native_thread_id: &str) {
        let mut held = Vec::new();
        let mut kept = Vec::new();
        for entry in self.held_permissions.drain(..) {
            if entry.native_thread_id == native_thread_id {
                held.push(entry);
            } else {
                kept.push(entry);
            }
        }
        self.held_permissions = kept;
        for entry in held {
            match self.ask_permission(&entry.request, entry.dialog_question.as_deref()) {
                Ok(ClaudeToolPermissionOutcome::Answer(answer)) => {
                    let answer = match &entry.dialog_question {
                        Some(question) => ClaudeRequestAnswer::Callback {
                            request_id: entry.request.request_id.clone(),
                            result: resume_dialog_result(&answer, question),
                        },
                        None => ClaudeRequestAnswer::ToolPermission {
                            request: entry.request,
                            result: answer,
                        },
                    };
                    self.deferred_answers.push(answer);
                }
                Ok(
                    ClaudeToolPermissionOutcome::Pending { .. }
                    | ClaudeToolPermissionOutcome::AwaitingTurn,
                ) => {}
                Err(error) => {
                    self.deferred_answers
                        .push(ClaudeRequestAnswer::ToolPermission {
                            request: entry.request,
                            result: json!({ "behavior": "deny", "message": error.to_string() }),
                        });
                }
            }
        }
    }

    /// Answers the runtime resolved for held requests when their turn opened, for the caller to
    /// write to the CLI.
    pub fn take_request_answers(&mut self) -> Vec<ClaudeRequestAnswer> {
        std::mem::take(&mut self.deferred_answers)
    }

    /// Runs `f` against the active turn, taken out of `self.active` while it runs.
    fn with_active_turn(&mut self, f: impl FnOnce(&mut Self, &mut TurnContext)) {
        if let Some(mut context) = self.active.take() {
            f(self, &mut context);
            self.active = Some(context);
        }
    }

    fn run_tool_permission_decision(
        &mut self,
        context: &mut TurnContext,
        request: &ClaudeToolPermissionRequest,
        decision: CanUseToolDecision,
        runtime_policy: &Value,
        dialog_question: Option<&str>,
    ) -> Result<ClaudeToolPermissionOutcome, ClaudeSessionRuntimeError> {
        let native_request_id = request.tool_use_id.clone().unwrap_or_default();
        match decision {
            CanUseToolDecision::Answer(answer) => Ok(ClaudeToolPermissionOutcome::Answer(answer)),
            CanUseToolDecision::ProposedPlan { markdown, answer } => {
                self.project_proposed_plan(context, &native_request_id, markdown);
                Ok(ClaudeToolPermissionOutcome::Answer(answer))
            }
            CanUseToolDecision::UserInput {
                questions,
                parent_is_root,
            } => {
                let parent_node_id = parent_is_root.then(|| context.root_node_id.clone());
                let request = Box::new(request.clone());
                self.open_runtime_request(
                    context,
                    &request.request_id.clone(),
                    RequestArtifactsInput {
                        native_item_id: &native_request_id,
                        native_request_id: &native_request_id,
                        parent_node_id,
                        request_kind: "user_input",
                        prompt: None,
                        presentation: None,
                        questions: Some(questions),
                    },
                    match dialog_question {
                        None => PendingKind::UserInput { request },
                        Some(question) => PendingKind::ResumeDialog {
                            request,
                            question: question.to_owned(),
                        },
                    },
                )
            }
            CanUseToolDecision::Approval {
                request_kind,
                prompt,
                presentation,
                suggestions,
            } => {
                let managed_ceiling = runtime_policy
                    .get("maxRuntimeMode")
                    .is_some_and(|mode| !mode.is_null());
                self.open_runtime_request(
                    context,
                    &request.request_id,
                    RequestArtifactsInput {
                        native_item_id: &native_request_id,
                        native_request_id: &native_request_id,
                        parent_node_id: None,
                        request_kind: request_kind.as_str(),
                        prompt: Some(prompt),
                        presentation: Some(presentation),
                        questions: None,
                    },
                    PendingKind::Approval {
                        request: Box::new(request.clone()),
                        request_kind: request_kind.as_str(),
                        suggestions,
                        managed_ceiling,
                    },
                )
            }
        }
    }

    pub(super) fn open_runtime_request(
        &mut self,
        context: &mut TurnContext,
        cli_request_id: &str,
        input: RequestArtifactsInput<'_>,
        kind: PendingKind,
    ) -> Result<ClaudeToolPermissionOutcome, ClaudeSessionRuntimeError> {
        let (node, runtime_request, turn_item) = self.build_request_artifacts(context, input)?;
        let runtime_request_id = runtime_request
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        self.pending_requests.push(PendingRuntimeRequest {
            runtime_request_id: runtime_request_id.clone(),
            cli_request_id: cli_request_id.to_owned(),
            kind,
            node: node.clone(),
            runtime_request: runtime_request.clone(),
            turn_item: turn_item.clone(),
        });
        self.emit_node(node);
        self.emit_turn_item(turn_item);
        // A response can commit as soon as the actionable request is published.
        self.emit_runtime_request(runtime_request);
        Ok(ClaudeToolPermissionOutcome::Pending { runtime_request_id })
    }

    /// `buildApprovalRequestArtifacts`.
    fn build_request_artifacts(
        &mut self,
        context: &mut TurnContext,
        input: RequestArtifactsInput<'_>,
    ) -> Result<(Value, Value, Value), ClaudeSessionRuntimeError> {
        let created_at = iso(self.now());
        let uuid = self.host.random_uuid();
        let request_id = derive_id(&[
            "runtime-request",
            "provider",
            CLAUDE_PROVIDER,
            "provider-turn",
            &context.provider_turn_id,
            "native-request",
            input.native_request_id,
            &uuid,
        ]);
        let node_id = derive_id(&["node", "runtime-request", &request_id]);
        let Some(provider_session_id) = context
            .provider_thread
            .get("providerSessionId")
            .and_then(Value::as_str)
            .map(str::to_owned)
        else {
            return Err(protocol(format!(
                "Provider thread {} is missing a provider session id.",
                context.provider_thread_id
            )));
        };
        let ordinal = context.resolve_item_ordinal(&format!(
            "{}:approval:{}",
            input.native_item_id, input.native_request_id
        ));
        let native_item_ref = native_ref(input.native_request_id, "strong");
        let parent_node_id = input.parent_node_id.unwrap_or_else(|| {
            derive_id(&[
                "node",
                "provider",
                CLAUDE_PROVIDER,
                "native-item",
                input.native_item_id,
            ])
        });
        let is_user_input = input.questions.is_some();
        let node = json!({
            "id": node_id,
            "threadId": context.thread_id,
            "runId": context.run_id,
            "parentNodeId": parent_node_id,
            "rootNodeId": context.root_node_id,
            "kind": if is_user_input { "user_input_request" } else { "approval_request" },
            "status": "waiting",
            "countsForRun": false,
            "providerThreadId": context.provider_thread_id,
            "providerTurnId": context.provider_turn_id,
            "nativeItemRef": native_item_ref,
            "runtimeRequestId": request_id,
            "checkpointScopeId": null,
            "startedAt": created_at,
            "completedAt": null,
        });
        let mut capability = Map::new();
        capability.insert("type".to_owned(), json!("live"));
        capability.insert("providerSessionId".to_owned(), json!(provider_session_id));
        if !is_user_input && input.request_kind != "mcp-elicitation" {
            capability.insert("supportsFeedback".to_owned(), json!(true));
        }
        let runtime_request = json!({
            "id": request_id,
            "nodeId": node_id,
            "providerTurnId": context.provider_turn_id,
            "nativeRequestRef": native_ref(input.native_request_id, "strong"),
            "kind": input.request_kind,
            "status": "pending",
            "responseCapability": capability,
            "createdAt": created_at,
            "resolvedAt": null,
        });
        let mut turn_item = Map::new();
        for (key, value) in [
            (
                "id",
                json!(derive_id(&["turn-item", "runtime-request", &request_id])),
            ),
            ("threadId", json!(context.thread_id)),
            ("runId", json!(context.run_id)),
            ("nodeId", json!(node_id)),
            ("providerThreadId", json!(context.provider_thread_id)),
            ("providerTurnId", json!(context.provider_turn_id)),
            ("nativeItemRef", native_item_ref),
            ("parentItemId", Value::Null),
            ("ordinal", json!(ordinal)),
            ("status", json!("waiting")),
            ("title", Value::Null),
            ("startedAt", json!(created_at)),
            ("completedAt", Value::Null),
            ("updatedAt", json!(created_at)),
        ] {
            turn_item.insert(key.to_owned(), value);
        }
        match input.questions {
            Some(questions) => {
                turn_item.insert("type".to_owned(), json!("user_input_request"));
                turn_item.insert("requestId".to_owned(), json!(request_id));
                turn_item.insert("questions".to_owned(), Value::Array(questions));
            }
            None => {
                turn_item.insert("type".to_owned(), json!("approval_request"));
                turn_item.insert("requestId".to_owned(), json!(request_id));
                turn_item.insert("requestKind".to_owned(), json!(input.request_kind));
                if let Some(prompt) = input.prompt {
                    turn_item.insert("prompt".to_owned(), prompt);
                }
                for (key, value) in input.presentation.unwrap_or_default() {
                    turn_item.insert(key, value);
                }
            }
        }
        Ok((node, runtime_request, Value::Object(turn_item)))
    }

    fn emit_runtime_request(&mut self, runtime_request: Value) {
        self.events
            .push(ProviderAdapterV2Event::RuntimeRequestUpdated(
                RuntimeRequestUpdated {
                    driver: CLAUDE_PROVIDER.to_owned(),
                    thread_id: None,
                    runtime_request,
                },
            ));
    }

    /// The ids of the runtime requests still waiting for an answer, oldest first.
    pub fn pending_runtime_request_ids(&self) -> Vec<String> {
        self.pending_requests
            .iter()
            .map(|pending| pending.runtime_request_id.clone())
            .collect()
    }

    /// `respondToRuntimeRequest`: `input` is `{ requestId, decision?, feedback?, answers? }`.
    /// Returns what to write back to the CLI.
    pub fn respond_to_runtime_request(
        &mut self,
        input: &Value,
    ) -> Result<ClaudeRequestAnswer, ClaudeSessionRuntimeError> {
        let request_id = input
            .get("requestId")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let Some(index) = self
            .pending_requests
            .iter()
            .position(|pending| pending.runtime_request_id == request_id)
        else {
            return Err(protocol(format!(
                "No pending Claude runtime request {request_id}."
            )));
        };
        let answer = match &self.pending_requests[index].kind {
            PendingKind::UserInput { .. } | PendingKind::ResumeDialog { .. } => {
                RequestAnswer::Answers(
                    input
                        .get("answers")
                        .and_then(Value::as_object)
                        .cloned()
                        .unwrap_or_default(),
                )
            }
            PendingKind::Approval { request_kind, .. } => {
                RequestAnswer::Decision(required_decision(input, request_kind)?)
            }
            PendingKind::Elicitation { .. } => {
                RequestAnswer::Decision(required_decision(input, "mcp-elicitation")?)
            }
            PendingKind::ElicitationForm { .. } => {
                match input.get("answers").and_then(Value::as_object) {
                    Some(answers) => RequestAnswer::Answers(answers.clone()),
                    None => RequestAnswer::Decision(ProviderApprovalDecision::Cancel),
                }
            }
        };
        let feedback = input.get("feedback").and_then(Value::as_str);
        let pending = self.pending_requests.remove(index);
        if let PendingKind::Elicitation { grant_key, .. } = &pending.kind
            && matches!(
                answer,
                RequestAnswer::Decision(ProviderApprovalDecision::AcceptForSession)
            )
        {
            self.elicitation_grants.insert(grant_key.clone());
        }
        Ok(answer_pending(
            pending.cli_request_id,
            pending.kind,
            answer,
            feedback,
        ))
    }

    /// The request's `signal` aborted: the CLI withdrew it with `control_cancel_request`. The
    /// request is answered as cancelled and its card is closed (`cancelWithdrawnRequest`).
    /// `cli_request_id` is the control request's `request_id`. Returns the cancelled answer,
    /// which the CLI no longer reads.
    pub fn withdraw_request(&mut self, cli_request_id: &str) -> Option<ClaudeRequestAnswer> {
        if let Some(index) = self
            .held_elicitations
            .iter()
            .position(|held| held.cli_request_id == cli_request_id)
        {
            self.held_elicitations.remove(index);
            return None;
        }
        if let Some(index) = self
            .held_permissions
            .iter()
            .position(|held| held.request.request_id == cli_request_id)
        {
            self.held_permissions.remove(index);
            return None;
        }
        let index = self
            .pending_requests
            .iter()
            .position(|pending| pending.cli_request_id == cli_request_id)?;
        let pending = self.pending_requests.remove(index);
        Some(self.withdraw(pending))
    }

    /// Closing the query aborts every request it still waits on, so no card stays open for a
    /// process that is gone.
    pub fn withdraw_requests(&mut self) {
        self.held_permissions.clear();
        self.held_elicitations.clear();
        self.deferred_answers.clear();
        for pending in std::mem::take(&mut self.pending_requests) {
            let _ = self.withdraw(pending);
        }
    }

    fn withdraw(&mut self, pending: PendingRuntimeRequest) -> ClaudeRequestAnswer {
        let now = json!(iso(self.now()));
        let runtime_request = with_status(
            &pending.runtime_request,
            &[("status", json!("cancelled")), ("resolvedAt", now.clone())],
        );
        let node = with_status(
            &pending.node,
            &[("status", json!("cancelled")), ("completedAt", now.clone())],
        );
        let turn_item = with_status(
            &pending.turn_item,
            &[
                ("status", json!("cancelled")),
                ("completedAt", now.clone()),
                ("updatedAt", now),
            ],
        );
        if matches!(pending.kind, PendingKind::Elicitation { .. }) {
            self.emit_node(node);
            self.emit_turn_item(turn_item);
            self.emit_runtime_request(runtime_request);
        } else {
            self.emit_runtime_request(runtime_request);
            self.emit_node(node);
            self.emit_turn_item(turn_item);
        }
        answer_pending(
            pending.cli_request_id,
            pending.kind,
            RequestAnswer::Withdrawn,
            None,
        )
    }
}

enum RequestAnswer {
    Decision(ProviderApprovalDecision),
    Answers(Map<String, Value>),
    Withdrawn,
}

/// What the CLI reads for the answer.
fn answer_pending(
    request_id: String,
    kind: PendingKind,
    answer: RequestAnswer,
    feedback: Option<&str>,
) -> ClaudeRequestAnswer {
    let form_result = match (&answer, &kind) {
        (RequestAnswer::Answers(answers), PendingKind::ElicitationForm { form }) => {
            Some(match form.content(answers) {
                Some(content) => json!({ "action": "accept", "content": content }),
                None => json!({ "action": "cancel" }),
            })
        }
        _ => None,
    };
    let withdrawn = matches!(answer, RequestAnswer::Withdrawn);
    let (decision, answers) = match answer {
        RequestAnswer::Decision(decision) => (decision, Map::new()),
        RequestAnswer::Answers(answers) => (ProviderApprovalDecision::Cancel, answers),
        RequestAnswer::Withdrawn => (ProviderApprovalDecision::Cancel, Map::new()),
    };
    let ask_result = |request: &ClaudeToolPermissionRequest| {
        ask_user_question_result(
            &request.input,
            &answers,
            withdrawn,
            request.tool_use_id.as_deref(),
        )
    };
    match kind {
        PendingKind::UserInput { request } => ClaudeRequestAnswer::ToolPermission {
            result: ask_result(&request),
            request,
        },
        PendingKind::ResumeDialog { request, question } => ClaudeRequestAnswer::Callback {
            request_id,
            result: resume_dialog_result(&ask_result(&request), &question),
        },
        PendingKind::Approval {
            request,
            suggestions,
            managed_ceiling,
            ..
        } => {
            let result = permission_result_from_decision(&PermissionResultInput {
                tool_name: &request.tool_name,
                decision,
                tool_input: &request.input.as_object().cloned().unwrap_or_default(),
                tool_use_id: request.tool_use_id.as_deref().unwrap_or_default(),
                suggestions: suggestions.as_deref(),
                feedback,
                managed_ceiling: Some(managed_ceiling),
            });
            ClaudeRequestAnswer::ToolPermission { request, result }
        }
        PendingKind::Elicitation { acceptance, .. } => ClaudeRequestAnswer::Callback {
            request_id,
            // Never null: the SDK reads null as answered out of band and leaves the server
            // waiting.
            result: match decision {
                ProviderApprovalDecision::Accept | ProviderApprovalDecision::AcceptForSession => {
                    acceptance
                }
                ProviderApprovalDecision::Cancel => json!({ "action": "cancel" }),
                ProviderApprovalDecision::Decline | ProviderApprovalDecision::AcceptAlways => {
                    json!({ "action": "decline" })
                }
            },
        },
        PendingKind::ElicitationForm { .. } => ClaudeRequestAnswer::Callback {
            request_id,
            result: form_result.unwrap_or_else(|| json!({ "action": "cancel" })),
        },
    }
}

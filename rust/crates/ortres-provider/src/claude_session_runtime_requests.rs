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

use super::{
    CLAUDE_PROVIDER, ClaudeSessionHost, ClaudeSessionRuntime, ClaudeSessionRuntimeError,
    TurnContext, derive_id, iso, native_ref, protocol,
};
use crate::adapter_event::{ProviderAdapterV2Event, RuntimeRequestUpdated};
use crate::claude_can_use_tool::{
    CanUseToolContext, CanUseToolDecision, ask_user_question_result, plan_can_use_tool,
};
use crate::claude_requests::{
    PermissionResultInput, ProviderApprovalDecision, permission_result_from_decision,
};
use crate::claude_session::ClaudeToolPermissionRequest;
use crate::claude_tool_input::ClaudeNativeToolInput;

/// What the session answers a `can_use_tool` request with.
#[derive(Debug, Clone, PartialEq)]
pub enum ClaudeToolPermissionOutcome {
    /// Write this permission result back to the CLI now.
    Answer(Value),
    /// A runtime request was emitted; [`ClaudeSessionRuntime::respond_to_runtime_request`]
    /// answers it.
    Pending { runtime_request_id: String },
}

/// A permission result to write back to the CLI for `request`
/// (`ClaudeControlChannel::permission_response(&request, result)`).
#[derive(Debug, Clone, PartialEq)]
pub struct ClaudePermissionAnswer {
    pub request: ClaudeToolPermissionRequest,
    pub result: Value,
}

#[derive(Debug, Clone)]
enum PendingKind {
    Approval {
        request_kind: &'static str,
        suggestions: Option<Vec<Value>>,
        managed_ceiling: bool,
    },
    UserInput,
}

/// One entry of `pendingRuntimeRequests`, with the artifacts `cancelWithdrawnRequest` closes.
#[derive(Debug, Clone)]
pub(super) struct PendingRuntimeRequest {
    runtime_request_id: String,
    request: ClaudeToolPermissionRequest,
    kind: PendingKind,
    node: Value,
    runtime_request: Value,
    turn_item: Value,
}

/// What `buildApprovalRequestArtifacts` needs beyond the turn.
struct RequestArtifactsInput<'a> {
    native_item_id: &'a str,
    native_request_id: &'a str,
    parent_node_id: Option<String>,
    request_kind: &'a str,
    prompt: Option<Value>,
    presentation: Option<Map<String, Value>>,
    questions: Option<Vec<Value>>,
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

fn with_status(value: &Value, fields: &[(&str, Value)]) -> Value {
    let mut out = value.clone();
    if let Some(object) = out.as_object_mut() {
        for (key, field) in fields {
            object.insert((*key).to_owned(), field.clone());
        }
    }
    out
}

/// `canUseTool` without an active turn: P58's no-active-turn deny.
fn no_turn_answer(
    request: &ClaudeToolPermissionRequest,
) -> Result<ClaudeToolPermissionOutcome, ClaudeSessionRuntimeError> {
    let plan = plan_can_use_tool(
        &CanUseToolContext {
            active_turn: false,
            install_permission_callback: false,
            query_policy_permission_mode: "",
            query_context_permission_mode: None,
            interaction_mode: "",
            approval_policy: "",
            held_for_echo: false,
            start_tool_call_option: None,
        },
        request,
    );
    // Without a turn the plan is always the no-active-turn deny.
    let CanUseToolDecision::Answer(answer) = plan.decision else {
        return Err(ClaudeSessionRuntimeError::Unsupported(
            "a tool request without an active turn",
        ));
    };
    Ok(ClaudeToolPermissionOutcome::Answer(answer))
}

impl<H: ClaudeSessionHost> ClaudeSessionRuntime<H> {
    /// `canUseTool` for one `can_use_tool` request from the CLI.
    ///
    /// An [`ClaudeToolPermissionOutcome::Answer`] is written back at once; a
    /// [`ClaudeToolPermissionOutcome::Pending`] request waits for
    /// [`Self::respond_to_runtime_request`] (or [`Self::withdraw_tool_permission`]).
    pub fn handle_tool_permission(
        &mut self,
        request: &ClaudeToolPermissionRequest,
    ) -> Result<ClaudeToolPermissionOutcome, ClaudeSessionRuntimeError> {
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
                start_tool_call_option: None,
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
            &native_request_id,
        );
        self.active = Some(context);
        result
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
        native_request_id: &str,
    ) -> Result<ClaudeToolPermissionOutcome, ClaudeSessionRuntimeError> {
        let native_request_id = native_request_id.to_owned();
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
                self.open_runtime_request(
                    context,
                    request,
                    RequestArtifactsInput {
                        native_item_id: &native_request_id,
                        native_request_id: &native_request_id,
                        parent_node_id,
                        request_kind: "user_input",
                        prompt: None,
                        presentation: None,
                        questions: Some(questions),
                    },
                    PendingKind::UserInput,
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
                    request,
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
                        request_kind: request_kind.as_str(),
                        suggestions,
                        managed_ceiling,
                    },
                )
            }
        }
    }

    fn open_runtime_request(
        &mut self,
        context: &mut TurnContext,
        request: &ClaudeToolPermissionRequest,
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
            request: request.clone(),
            kind,
            node: node.clone(),
            runtime_request: runtime_request.clone(),
            turn_item: turn_item.clone(),
        });
        self.emit_node(node);
        self.emit_runtime_request(runtime_request);
        self.emit_turn_item(turn_item);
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
    /// Returns the permission result to write back to the CLI.
    pub fn respond_to_runtime_request(
        &mut self,
        input: &Value,
    ) -> Result<ClaudePermissionAnswer, ClaudeSessionRuntimeError> {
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
        let pending = &self.pending_requests[index];
        let tool_use_id = pending.request.tool_use_id.clone();
        let result = match &pending.kind {
            PendingKind::UserInput => {
                let answers = input
                    .get("answers")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                ask_user_question_result(
                    &pending.request.input,
                    &answers,
                    false,
                    tool_use_id.as_deref(),
                )
            }
            PendingKind::Approval {
                request_kind,
                suggestions,
                managed_ceiling,
            } => {
                let decision = input
                    .get("decision")
                    .and_then(Value::as_str)
                    .and_then(parse_decision)
                    .ok_or_else(|| {
                        protocol(format!(
                            "Claude {request_kind} request {request_id} requires an approval decision."
                        ))
                    })?;
                let tool_input = pending
                    .request
                    .input
                    .as_object()
                    .cloned()
                    .unwrap_or_default();
                permission_result_from_decision(&PermissionResultInput {
                    tool_name: &pending.request.tool_name,
                    decision,
                    tool_input: &tool_input,
                    tool_use_id: tool_use_id.as_deref().unwrap_or_default(),
                    suggestions: suggestions.as_deref(),
                    feedback: input.get("feedback").and_then(Value::as_str),
                    managed_ceiling: Some(*managed_ceiling),
                })
            }
        };
        let pending = self.pending_requests.remove(index);
        Ok(ClaudePermissionAnswer {
            request: pending.request,
            result,
        })
    }

    /// The request's `signal` aborted (the CLI withdrew it with `control_cancel_request`, or the
    /// query closed): the request is answered as cancelled and its card is closed
    /// (`cancelWithdrawnRequest`). `cli_request_id` is the control request's `request_id`.
    /// Returns the cancelled answer, which the CLI no longer reads.
    pub fn withdraw_tool_permission(&mut self, cli_request_id: &str) -> Option<Value> {
        let index = self
            .pending_requests
            .iter()
            .position(|pending| pending.request.request_id == cli_request_id)?;
        let pending = self.pending_requests.remove(index);
        let tool_use_id = pending.request.tool_use_id.as_deref();
        let answer = match &pending.kind {
            PendingKind::UserInput => {
                ask_user_question_result(&pending.request.input, &Map::new(), true, tool_use_id)
            }
            PendingKind::Approval {
                suggestions,
                managed_ceiling,
                ..
            } => {
                let tool_input = pending
                    .request
                    .input
                    .as_object()
                    .cloned()
                    .unwrap_or_default();
                permission_result_from_decision(&PermissionResultInput {
                    tool_name: &pending.request.tool_name,
                    decision: ProviderApprovalDecision::Cancel,
                    tool_input: &tool_input,
                    tool_use_id: tool_use_id.unwrap_or_default(),
                    suggestions: suggestions.as_deref(),
                    feedback: None,
                    managed_ceiling: Some(*managed_ceiling),
                })
            }
        };
        let now = json!(iso(self.now()));
        self.emit_runtime_request(with_status(
            &pending.runtime_request,
            &[("status", json!("cancelled")), ("resolvedAt", now.clone())],
        ));
        self.emit_node(with_status(
            &pending.node,
            &[("status", json!("cancelled")), ("completedAt", now.clone())],
        ));
        self.emit_turn_item(with_status(
            &pending.turn_item,
            &[
                ("status", json!("cancelled")),
                ("completedAt", now.clone()),
                ("updatedAt", now),
            ],
        ));
        Some(answer)
    }
}

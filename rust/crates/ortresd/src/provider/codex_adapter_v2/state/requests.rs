//! What Codex asks the user: approvals and questions.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use ortres_provider::adapter_event::{ProviderAdapterV2Event, RuntimeRequestUpdated};
use ortres_provider::codex_items::{non_empty_text, trim_text};
use ortres_provider::provider_adapter_input::{
    ProviderAdapterV2RuntimeRequestResponseInput, ProviderApprovalDecision, RuntimeMode,
};
use ortres_provider::provider_core::server_id_allocator::{allocate, derive};
use serde_json::{Map, Value, json};
use tokio::sync::{oneshot, watch};

use super::super::{CODEX_PROVIDER, now_iso};
use super::turns::{ItemFrame, TurnContext};
use super::{State, text_of};

/// The request kinds the user allowed for the session.
pub type Allowance = Arc<Mutex<HashSet<&'static str>>>;

/// An entry of `sessionApprovals`.
pub(super) struct SessionApprovals {
    runtime_mode: RuntimeMode,
    kinds: Allowance,
}

/// `PendingRuntimeRequest`. Dropping it ends the wait of the handler that asked.
pub(super) enum PendingRequest {
    Approval {
        kind: &'static str,
        decision: oneshot::Sender<ProviderApprovalDecision>,
    },
    UserInput(oneshot::Sender<Map<String, Value>>),
    /// An MCP elicitation form; `None` when the card was dismissed.
    Form(oneshot::Sender<Option<Map<String, Value>>>),
}

/// The input of `buildApprovalRequestArtifacts`.
#[derive(Clone, Copy)]
pub struct Approval<'a> {
    pub native_turn_id: &'a str,
    pub native_item_id: &'a str,
    pub native_request_id: &'a str,
    pub kind: &'static str,
    pub prompt: Option<&'a str>,
    pub reason: Option<&'a str>,
    /// `appName` and `options`, for an MCP elicitation.
    pub described: Option<&'a Value>,
}

/// An entry of `mcpSignIns`.
pub struct McpSignIn {
    pub redirect_uri: String,
    pub state: String,
    /// Whether the sign-in succeeded, once Codex has said so.
    pub succeeded: watch::Sender<Option<bool>>,
}

/// A question's Ortres id and its Codex id, for each question.
pub type NativeQuestionIds = Vec<(String, String)>;

impl TurnContext {
    fn provider_session_id(&self) -> Result<&str, String> {
        text_of(&self.input.provider_thread, "providerSessionId").ok_or_else(|| {
            format!(
                "Provider thread {} is missing a provider session id.",
                self.provider_thread_id()
            )
        })
    }

    fn runtime_request(
        &self,
        request_id: &str,
        node_id: &Value,
        native_request_id: &str,
        kind: &str,
        capability: Value,
        created_at: &str,
    ) -> ProviderAdapterV2Event {
        ProviderAdapterV2Event::RuntimeRequestUpdated(RuntimeRequestUpdated {
            driver: CODEX_PROVIDER.to_owned(),
            thread_id: Some(self.thread_id.clone()),
            runtime_request: json!({
                "id": request_id,
                "nodeId": node_id,
                "providerTurnId": self.provider_turn_id,
                "nativeRequestRef": {
                    "driver": CODEX_PROVIDER,
                    "nativeId": native_request_id,
                    "strength": "strong",
                },
                "kind": kind,
                "status": "pending",
                "responseCapability": capability,
                "createdAt": created_at,
                "resolvedAt": null,
            }),
        })
    }
}

impl State {
    /// `endSessionApprovalsOnModeChange`.
    pub(super) fn end_session_approvals_on_mode_change(
        &mut self,
        native_thread_id: &str,
        runtime_mode: RuntimeMode,
    ) {
        if self
            .session_approvals
            .get(native_thread_id)
            .is_some_and(|approvals| approvals.runtime_mode != runtime_mode)
        {
            self.session_approvals.remove(native_thread_id);
        }
    }

    pub fn forget_session_approvals(&mut self, native_thread_id: &str) {
        self.session_approvals.remove(native_thread_id);
    }

    /// `sessionAllowance`. An answer goes to the set its request was made with, so a mode change
    /// makes late answers count for nothing.
    pub fn session_allowance(&mut self, native_thread_id: &str, native_turn_id: &str) -> Allowance {
        let Some(runtime_mode) = self
            .runtime_policy(native_turn_id)
            .map(|policy| policy.runtime_mode)
        else {
            return Allowance::default();
        };
        let approvals = self
            .session_approvals
            .entry(native_thread_id.to_owned())
            .or_insert_with(|| SessionApprovals {
                runtime_mode,
                kinds: Allowance::default(),
            });
        if approvals.runtime_mode == runtime_mode {
            Arc::clone(&approvals.kinds)
        } else {
            Allowance::default()
        }
    }

    /// Asks the user to approve something; answers the request's id and where the decision comes.
    pub fn request_approval(
        &mut self,
        approval: &Approval<'_>,
    ) -> Result<(String, oneshot::Receiver<ProviderApprovalDecision>), String> {
        let asking = self
            .turns
            .active
            .get(approval.native_turn_id)
            .ok_or_else(|| format!("Codex turn {} has ended.", approval.native_turn_id))?;
        // A child's approval shows on the root turn the user looks at.
        let (turn, child_node_id) = self.approval_owner(&asking.context);
        let created_at = now_iso();
        let native_item_id = approval.native_item_id;
        let position_key = format!("{native_item_id}:approval:{}", approval.native_request_id);
        let (ordinal, _) = turn.position(&position_key, None);
        let capability = json!({
            "type": "live",
            "providerSessionId": turn.provider_session_id()?,
        });
        let request_id = allocate::runtime_request(
            CODEX_PROVIDER,
            Some(&turn.provider_turn_id),
            Some(approval.native_request_id),
        );
        let (mut node, mut turn_item) = turn.frame(&ItemFrame {
            native_item_id,
            node_id: &derive::approval_node(&request_id),
            turn_item_id: &derive::approval_turn_item(&request_id),
            ordinal,
            kind: "approval_request",
            node_status: "waiting",
            status: "waiting",
            started_at: &created_at,
            completed_at: None,
            updated_at: &created_at,
        });
        node["parentNodeId"] = json!(child_node_id.unwrap_or_else(|| {
            derive::node_from_provider_item(CODEX_PROVIDER, native_item_id)
        }));
        node["runtimeRequestId"] = json!(request_id);
        turn_item["type"] = json!("approval_request");
        turn_item["requestId"] = json!(request_id);
        turn_item["requestKind"] = json!(approval.kind);
        if let Some(prompt) = approval.prompt {
            turn_item["prompt"] = json!(prompt);
        }
        if let Some(reason) = trim_text(approval.reason) {
            turn_item["reason"] = json!(reason);
        }
        for field in ["appName", "options"] {
            if let Some(value) = approval
                .described
                .and_then(|described| described.get(field))
                .filter(|value| !value.is_null())
            {
                turn_item[field] = value.clone();
            }
        }
        let request = turn.runtime_request(
            &request_id,
            &node["id"],
            approval.native_request_id,
            approval.kind,
            capability,
            &created_at,
        );
        let (decision, answer) = oneshot::channel();
        self.pending_requests.insert(
            request_id.clone(),
            PendingRequest::Approval {
                kind: approval.kind,
                decision,
            },
        );
        self.events.emit_item((node, turn_item));
        self.events.emit(request);
        Ok((request_id, answer))
    }

    /// `buildUserInputRequestArtifacts` and its events. With `by_message` nobody waits: the user's
    /// next message is the answer.
    pub(super) fn emit_user_input_request(
        &mut self,
        native_turn_id: &str,
        native_item_id: &str,
        native_request_id: &str,
        questions: &[Value],
        by_message: bool,
    ) -> Result<(String, NativeQuestionIds), String> {
        let turn = self
            .turns
            .get_mut(native_turn_id)
            .map(|turn| Arc::clone(&turn.context))
            .ok_or_else(|| format!("Codex turn {native_turn_id} has ended."))?;
        let created_at = now_iso();
        let provider_session_id = turn.provider_session_id()?;
        let capability = if by_message {
            json!({ "type": "message" })
        } else {
            json!({ "type": "live", "providerSessionId": provider_session_id })
        };
        let request_id = allocate::runtime_request(
            CODEX_PROVIDER,
            Some(&turn.provider_turn_id),
            Some(native_request_id),
        );
        let mut native_ids = NativeQuestionIds::new();
        let mut shown = Vec::new();
        for (index, question) in questions.iter().enumerate() {
            let native_id = text_of(question, "id").unwrap_or_default();
            let id = non_empty_text(Some(native_id), &format!("question-{}", index + 1));
            let options = question["options"].as_array().into_iter().flatten();
            let options: Vec<Value> = options
                .enumerate()
                .map(|(index, option)| {
                    let label = text_of(option, "label").unwrap_or_default();
                    let mut out = Map::new();
                    out.insert(
                        "label".to_owned(),
                        json!(non_empty_text(
                            Some(label),
                            &format!("Option {}", index + 1)
                        )),
                    );
                    out.insert(
                        "description".to_owned(),
                        json!(non_empty_text(text_of(option, "description"), label)),
                    );
                    for field in ["value", "preview"] {
                        if let Some(value) = text_of(option, field) {
                            out.insert(field.to_owned(), json!(value));
                        }
                    }
                    Value::Object(out)
                })
                .collect();
            let mut out = Map::new();
            out.insert("id".to_owned(), Value::String(id.clone()));
            out.insert(
                "header".to_owned(),
                json!(non_empty_text(text_of(question, "header"), "Question")),
            );
            out.insert(
                "question".to_owned(),
                json!(non_empty_text(
                    text_of(question, "question"),
                    "Choose an answer."
                )),
            );
            out.insert("options".to_owned(), Value::Array(options));
            for field in [
                "multiSelect",
                "allowCustomAnswer",
                "required",
                "minSelections",
                "maxSelections",
            ] {
                if let Some(value) = question.get(field).filter(|value| !value.is_null()) {
                    out.insert(field.to_owned(), value.clone());
                }
            }
            if let Some(initial) = text_of(question, "initialAnswer") {
                out.insert("initialAnswer".to_owned(), json!(initial));
            }
            shown.push(Value::Object(out));
            native_ids.push((id, native_id.to_owned()));
        }
        let (ordinal, _) = turn.position(native_item_id, None);
        let (mut node, mut turn_item) = turn.frame(&ItemFrame {
            native_item_id,
            node_id: &derive::node_from_provider_item(CODEX_PROVIDER, native_item_id),
            turn_item_id: &derive::turn_item_from_provider_item(CODEX_PROVIDER, native_item_id),
            ordinal,
            kind: "user_input_request",
            node_status: "waiting",
            status: "waiting",
            started_at: &created_at,
            completed_at: None,
            updated_at: &created_at,
        });
        node["runtimeRequestId"] = json!(request_id);
        turn_item["type"] = json!("user_input_request");
        turn_item["requestId"] = json!(request_id);
        turn_item["questions"] = json!(shown);
        if by_message {
            turn_item["responseMode"] = json!("message");
        }
        let request = turn.runtime_request(
            &request_id,
            &node["id"],
            native_request_id,
            "user_input",
            capability,
            &created_at,
        );
        self.events.emit_item((node, turn_item));
        self.events.emit(request);
        Ok((request_id, native_ids))
    }

    /// Asks the user questions that Codex waits for.
    pub fn request_user_input(
        &mut self,
        native_turn_id: &str,
        native_item_id: &str,
        questions: &[Value],
    ) -> Result<
        (
            String,
            NativeQuestionIds,
            oneshot::Receiver<Map<String, Value>>,
        ),
        String,
    > {
        let (request_id, native_ids) = self.emit_user_input_request(
            native_turn_id,
            native_item_id,
            native_item_id,
            questions,
            false,
        )?;
        let (answers, answer) = oneshot::channel();
        self.pending_requests
            .insert(request_id.clone(), PendingRequest::UserInput(answers));
        Ok((request_id, native_ids, answer))
    }

    /// Asks the questions of an MCP elicitation form; a dismissed card answers `None`.
    pub fn request_form(
        &mut self,
        native_turn_id: &str,
        native_item_id: &str,
        native_request_id: &str,
        questions: &[Value],
    ) -> Result<(String, oneshot::Receiver<Option<Map<String, Value>>>), String> {
        let (request_id, _) = self.emit_user_input_request(
            native_turn_id,
            native_item_id,
            native_request_id,
            questions,
            false,
        )?;
        let (answers, answer) = oneshot::channel();
        self.pending_requests
            .insert(request_id.clone(), PendingRequest::Form(answers));
        Ok((request_id, answer))
    }

    pub fn forget_request(&mut self, request_id: &str) {
        self.pending_requests.remove(request_id);
    }

    /// `respondToRuntimeRequest`: hands the user's answer to the handler that waits for it. A
    /// response that does not fit leaves the request open.
    pub fn respond(
        &mut self,
        input: ProviderAdapterV2RuntimeRequestResponseInput,
    ) -> Result<(), String> {
        let id = &input.request_id;
        let misfit = match self.pending_requests.get(id) {
            None => Some(format!("No pending Codex runtime request {id}.")),
            Some(PendingRequest::UserInput(_)) => input
                .answers
                .is_none()
                .then(|| format!("Codex user input request {id} requires answers.")),
            Some(PendingRequest::Form(_)) => None,
            Some(PendingRequest::Approval { kind, .. }) => input
                .decision
                .is_none()
                .then(|| format!("Codex {kind} request {id} requires an approval decision.")),
        };
        if let Some(misfit) = misfit {
            return Err(misfit);
        }
        // A handler that stopped waiting at this moment has no use for the answer.
        match (self.pending_requests.remove(id), input.decision) {
            (Some(PendingRequest::UserInput(answers)), _) => {
                let given = match input.answers {
                    Some(Value::Object(given)) => given,
                    _ => Map::new(),
                };
                let _ = answers.send(given);
            }
            (Some(PendingRequest::Form(answers)), _) => {
                let given = match input.answers {
                    Some(Value::Object(given)) => Some(given),
                    _ => None,
                };
                let _ = answers.send(given);
            }
            (Some(PendingRequest::Approval { decision, .. }), Some(given)) => {
                let _ = decision.send(given);
            }
            _ => {}
        }
        Ok(())
    }

    // Signing in to MCP servers.

    pub fn set_mcp_sign_in(&mut self, server: &str, sign_in: McpSignIn) {
        self.mcp_sign_ins
            .insert(server.to_owned(), Arc::new(sign_in));
    }

    pub fn mcp_sign_in(&self, server: &str) -> Option<Arc<McpSignIn>> {
        self.mcp_sign_ins.get(server).cloned()
    }

    /// Forgets `finished`, unless a newer start has replaced it.
    pub fn forget_mcp_sign_in(&mut self, server: &str, finished: &Arc<McpSignIn>) {
        if self
            .mcp_sign_ins
            .get(server)
            .is_some_and(|current| Arc::ptr_eq(current, finished))
        {
            self.mcp_sign_ins.remove(server);
        }
    }

    /// `mcpServer/oauthLogin/completed`.
    pub fn mcp_sign_in_completed(&mut self, payload: &Value) {
        let sign_in = text_of(payload, "name").and_then(|name| self.mcp_sign_ins.get(name));
        if let (Some(sign_in), Some(success)) = (sign_in, payload["success"].as_bool()) {
            sign_in.succeeded.send_if_modified(|succeeded| {
                let first = succeeded.is_none();
                if first {
                    *succeeded = Some(success);
                }
                first
            });
        }
    }
}

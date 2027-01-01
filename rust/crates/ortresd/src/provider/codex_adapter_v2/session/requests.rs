//! The requests Codex makes of its client, which wait for the user.

use std::future::Future;
use std::sync::{Arc, Weak};

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_provider::codex_app_server::client::CodexAppServerClient;
use ortres_provider::codex_app_server::protocol::CodexHandlerFailure;
use ortres_provider::codex_approvals::{
    self, approval_decision_to_legacy_review_decision, codex_command_approval_prompt,
    codex_file_change_approval_prompt, codex_permissions_approval_prompt,
    permissions_response_from_decision, provider_request_kind_from_permissions,
    to_codex_user_input_answers,
};
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::{
    ProviderAdapterV2RuntimeRequestResponseInput, ProviderApprovalDecision, RuntimeMode,
};
use serde_json::{Value, json};

use super::super::CODEX_PROVIDER;
use super::super::state::{Allowance, Approval, patch_change_kind};
use super::{CodexSession, lock, protocol_error};
use crate::codex_mcp_elicitation::{
    describe_mcp_elicitation, mcp_elicitation_form, to_mcp_elicitation_response,
};

/// What a request is answered with.
enum Reply {
    Now(Value),
    /// The user decides. This must not hold the session, which may close first.
    Later(BoxFuture<'static, Result<Value, String>>),
}

/// Forgets a request whose handler ends: it was answered, or Codex withdrew the question.
struct PendingGuard {
    session: Weak<CodexSession>,
    request_id: String,
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        if let Some(session) = self.session.upgrade() {
            session.state().forget_request(&self.request_id);
        }
    }
}

fn text<'a>(payload: &'a Value, field: &str) -> Option<&'a str> {
    payload[field].as_str()
}

/// The decision as Codex's approval helpers name it.
fn codex_decision(decision: ProviderApprovalDecision) -> codex_approvals::ProviderApprovalDecision {
    use codex_approvals::ProviderApprovalDecision as Codex;
    match decision {
        ProviderApprovalDecision::Accept => Codex::Accept,
        ProviderApprovalDecision::AcceptForSession => Codex::AcceptForSession,
        ProviderApprovalDecision::AcceptAlways => Codex::AcceptAlways,
        ProviderApprovalDecision::Decline => Codex::Decline,
        ProviderApprovalDecision::Cancel => Codex::Cancel,
    }
}

/// Codex keeps no approval beyond the session.
fn item_response(decision: ProviderApprovalDecision) -> Value {
    json!({ "decision": match decision {
        ProviderApprovalDecision::AcceptAlways => ProviderApprovalDecision::AcceptForSession,
        decision => decision,
    } })
}

fn legacy_response(decision: ProviderApprovalDecision) -> Value {
    json!({ "decision": approval_decision_to_legacy_review_decision(codex_decision(decision)) })
}

fn allows(allowance: &Allowance, kind: &str) -> bool {
    lock(allowance).contains(kind)
}

impl CodexSession {
    /// Waits for the turn `payload` names.
    async fn turn_to_ask(&self, payload: &Value, purpose: &str) -> Result<String, String> {
        let turn_id = text(payload, "turnId").unwrap_or_default();
        if self.await_active_turn(turn_id).await {
            Ok(turn_id.to_owned())
        } else {
            Err(format!(
                "No active Codex turn context for {purpose} turn {turn_id}."
            ))
        }
    }

    /// Asks for an approval; an approval for the session is remembered in `allowance`.
    fn ask(
        self: &Arc<Self>,
        approval: &Approval<'_>,
        allowance: Option<Allowance>,
        respond: impl FnOnce(ProviderApprovalDecision) -> Value + Send + 'static,
    ) -> Result<Reply, String> {
        let (request_id, decision) = self.state().request_approval(approval)?;
        let guard = PendingGuard {
            session: Arc::downgrade(self),
            request_id,
        };
        let kind = approval.kind;
        Ok(Reply::Later(
            async move {
                let _guard = guard;
                let decision = decision
                    .await
                    .map_err(|_| "The Codex session closed.".to_owned())?;
                if let Some(allowance) = allowance
                    && matches!(
                        decision,
                        ProviderApprovalDecision::AcceptForSession
                            | ProviderApprovalDecision::AcceptAlways
                    )
                {
                    lock(&allowance).insert(kind);
                }
                Ok(respond(decision))
            }
            .boxed(),
        ))
    }

    /// `item/commandExecution/requestApproval`.
    async fn approve_command(self: Arc<Self>, payload: Value) -> Result<Reply, String> {
        let turn_id = self.turn_to_ask(&payload, "approval").await?;
        let network = &payload["networkApprovalContext"];
        let amends_network = payload["proposedNetworkPolicyAmendments"]
            .as_array()
            .is_some_and(|amendments| !amendments.is_empty());
        let allowance = {
            let mut state = self.state();
            // Ortres's full access policy is granular, under which Codex still asks before commands
            // it deems dangerous. Managed-network asks enforce the user's allowlist, so they still
            // ask.
            let unrestricted = state.runtime_policy(&turn_id).is_some_and(|policy| {
                policy.runtime_mode == RuntimeMode::FullAccess
                    && policy.approval_policy.is_none()
                    && policy.sandbox_policy.is_none()
            });
            if unrestricted && network.is_null() && !amends_network {
                return Ok(Reply::Now(json!({ "decision": "accept" })));
            }
            state.session_allowance(text(&payload, "threadId").unwrap_or_default(), &turn_id)
        };
        if allows(&allowance, "command") {
            return Ok(Reply::Now(json!({ "decision": "acceptForSession" })));
        }
        let native_item_id = text(&payload, "itemId").unwrap_or_default();
        let prompt = codex_command_approval_prompt(
            text(&payload, "command"),
            text(&payload, "cwd"),
            text(network, "protocol").zip(text(network, "host")),
        );
        self.ask(
            &Approval {
                native_turn_id: &turn_id,
                native_item_id,
                native_request_id: text(&payload, "approvalId").unwrap_or(native_item_id),
                kind: "command",
                prompt: prompt.as_deref(),
                reason: text(&payload, "reason"),
                described: None,
            },
            Some(allowance),
            item_response,
        )
    }

    /// `item/fileChange/requestApproval`.
    async fn approve_file_change(self: Arc<Self>, payload: Value) -> Result<Reply, String> {
        let turn_id = self.turn_to_ask(&payload, "file change approval").await?;
        let native_item_id = text(&payload, "itemId").unwrap_or_default();
        let (allowance, changes) = {
            let mut state = self.state();
            let native_thread_id = text(&payload, "threadId").unwrap_or_default();
            (
                state.session_allowance(native_thread_id, &turn_id),
                state.file_change_kinds(&turn_id, native_item_id),
            )
        };
        if allows(&allowance, "file-change") {
            return Ok(Reply::Now(json!({ "decision": "acceptForSession" })));
        }
        let prompt = codex_file_change_approval_prompt(text(&payload, "grantRoot"), &changes);
        self.ask(
            &Approval {
                native_turn_id: &turn_id,
                native_item_id,
                native_request_id: native_item_id,
                kind: "file-change",
                prompt: prompt.as_deref(),
                reason: text(&payload, "reason"),
                described: None,
            },
            Some(allowance),
            item_response,
        )
    }

    /// `item/permissions/requestApproval`.
    async fn approve_permissions(self: Arc<Self>, payload: Value) -> Result<Reply, String> {
        let turn_id = self.turn_to_ask(&payload, "permissions approval").await?;
        let native_item_id = text(&payload, "itemId").unwrap_or_default();
        let permissions = payload["permissions"].clone();
        let prompt = codex_permissions_approval_prompt(&permissions);
        self.ask(
            &Approval {
                native_turn_id: &turn_id,
                native_item_id,
                native_request_id: native_item_id,
                kind: provider_request_kind_from_permissions(&permissions),
                prompt: prompt.as_deref(),
                reason: text(&payload, "reason"),
                described: None,
            },
            None,
            move |decision| {
                permissions_response_from_decision(codex_decision(decision), &permissions)
            },
        )
    }

    /// `mcpServer/elicitation/request`.
    async fn answer_elicitation(self: Arc<Self>, payload: Value) -> Result<Reply, String> {
        let server = text(&payload, "serverName").unwrap_or_default();
        let cancelled = || Ok(Reply::Now(json!({ "action": "cancel" })));
        let acceptance = to_mcp_elicitation_response(&payload, "accept");
        let form = if acceptance["action"] == "accept" {
            None
        } else {
            mcp_elicitation_form(&payload)
        };
        if acceptance["action"] != "accept" && form.is_none() {
            tracing::warn!(server, "Cancelled an unsupported MCP elicitation.");
            return cancelled();
        }
        let turn_id = match text(&payload, "turnId") {
            Some(turn_id) => self
                .await_active_turn(turn_id)
                .await
                .then(|| turn_id.to_owned()),
            None => {
                let native_thread_id = text(&payload, "threadId").unwrap_or_default();
                self.await_registered(|state| state.active_turn_of(native_thread_id))
                    .await
            }
        };
        let Some(turn_id) = turn_id else {
            tracing::warn!(
                server,
                "Cancelled an MCP elicitation without an active turn."
            );
            return cancelled();
        };
        let Some(form) = form else {
            let full_access = self
                .state()
                .runtime_policy(&turn_id)
                .is_some_and(|policy| policy.runtime_mode == RuntimeMode::FullAccess);
            if full_access {
                return Ok(Reply::Now(acceptance));
            }
            let native_id = match text(&payload, "elicitationId") {
                Some(elicitation_id) if payload["mode"] == "url" => elicitation_id.to_owned(),
                _ => format!("mcp-elicitation:{server}"),
            };
            let described = describe_mcp_elicitation(&payload);
            let message = text(&payload, "message").map(str::to_owned);
            return self.ask(
                &Approval {
                    native_turn_id: &turn_id,
                    native_item_id: &native_id,
                    native_request_id: &native_id,
                    kind: "mcp-elicitation",
                    prompt: message.as_deref(),
                    reason: None,
                    described: Some(&described),
                },
                None,
                move |decision| {
                    let decision = json!(decision);
                    to_mcp_elicitation_response(&payload, decision.as_str().unwrap_or("cancel"))
                },
            );
        };
        let native_id = format!("mcp-elicitation:{server}");
        let questions = form
            .questions
            .iter()
            .map(|question| serde_json::to_value(question))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| error.to_string())?;
        let (request_id, answers) = self
            .state()
            .request_form(&turn_id, &native_id, &native_id, &questions)?;
        let guard = PendingGuard {
            session: Arc::downgrade(&self),
            request_id,
        };
        Ok(Reply::Later(
            async move {
                let _guard = guard;
                let answers = answers
                    .await
                    .map_err(|_| "The Codex session closed.".to_owned())?;
                Ok(match answers.and_then(|answers| form.content(&answers)) {
                    Some(content) => json!({ "action": "accept", "content": content }),
                    None => json!({ "action": "cancel" }),
                })
            }
            .boxed(),
        ))
    }

    /// The turn that a legacy request, which names only the conversation, is about.
    fn turn_of_conversation(&self, payload: &Value, purpose: &str) -> Result<String, String> {
        let native_thread_id = text(payload, "conversationId").unwrap_or_default();
        self.state()
            .active_turn_of(native_thread_id)
            .ok_or_else(|| {
                format!("No active Codex turn context for {purpose} thread {native_thread_id}.")
            })
    }

    /// `execCommandApproval`.
    async fn approve_legacy_command(self: Arc<Self>, payload: Value) -> Result<Reply, String> {
        let turn_id = self.turn_of_conversation(&payload, "exec approval")?;
        let native_thread_id = text(&payload, "conversationId").unwrap_or_default();
        let allowance = self.state().session_allowance(native_thread_id, &turn_id);
        if allows(&allowance, "command") {
            return Ok(Reply::Now(json!({ "decision": "approved_for_session" })));
        }
        let words: Vec<&str> = payload["command"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let prompt =
            codex_command_approval_prompt(Some(&words.join(" ")), text(&payload, "cwd"), None);
        let call_id = text(&payload, "callId").unwrap_or_default();
        self.ask(
            &Approval {
                native_turn_id: &turn_id,
                native_item_id: call_id,
                native_request_id: text(&payload, "approvalId").unwrap_or(call_id),
                kind: "command",
                prompt: prompt.as_deref(),
                reason: text(&payload, "reason"),
                described: None,
            },
            Some(allowance),
            legacy_response,
        )
    }

    /// `applyPatchApproval`.
    async fn approve_legacy_patch(self: Arc<Self>, payload: Value) -> Result<Reply, String> {
        let turn_id = self.turn_of_conversation(&payload, "apply patch approval")?;
        let native_thread_id = text(&payload, "conversationId").unwrap_or_default();
        let allowance = self.state().session_allowance(native_thread_id, &turn_id);
        if allows(&allowance, "file-change") {
            return Ok(Reply::Now(json!({ "decision": "approved_for_session" })));
        }
        let changes: Vec<_> = payload["fileChanges"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(path, change)| Some((path.clone(), patch_change_kind(change)?)))
            .collect();
        let prompt = codex_file_change_approval_prompt(text(&payload, "grantRoot"), &changes);
        let call_id = text(&payload, "callId").unwrap_or_default();
        self.ask(
            &Approval {
                native_turn_id: &turn_id,
                native_item_id: call_id,
                native_request_id: call_id,
                kind: "file-change",
                prompt: prompt.as_deref(),
                reason: text(&payload, "reason"),
                described: None,
            },
            Some(allowance),
            legacy_response,
        )
    }

    /// `item/tool/requestUserInput`.
    async fn ask_user(self: Arc<Self>, payload: Value) -> Result<Reply, String> {
        let turn_id = self.turn_to_ask(&payload, "user input request").await?;
        let questions = payload["questions"]
            .as_array()
            .map_or(&[][..], Vec::as_slice);
        let (request_id, native_question_ids, answers) = self.state().request_user_input(
            &turn_id,
            text(&payload, "itemId").unwrap_or_default(),
            questions,
        )?;
        let guard = PendingGuard {
            session: Arc::downgrade(&self),
            request_id,
        };
        Ok(Reply::Later(
            async move {
                let _guard = guard;
                let answers = answers
                    .await
                    .map_err(|_| "The Codex session closed.".to_owned())?;
                Ok(json!({ "answers": to_codex_user_input_answers(&answers, &native_question_ids) }))
            }
            .boxed(),
        ))
    }

    /// `respondToRuntimeRequest`.
    pub async fn respond_to_runtime_request(
        &self,
        input: ProviderAdapterV2RuntimeRequestResponseInput,
    ) -> Result<(), ProviderAdapterV2Error> {
        let request_id = input.request_id.clone();
        self.state().respond(input).map_err(|detail| {
            ProviderAdapterV2Error::RuntimeRequestResponse {
                driver: CODEX_PROVIDER.to_owned(),
                request_id,
                cause: Some(Box::new(protocol_error(detail).to_cause())),
            }
        })
    }
}

/// Answers every `method` request with what `answer` says. The handler waits without the session.
fn on_request<F, Work>(
    client: &CodexAppServerClient,
    session: &Weak<CodexSession>,
    method: &str,
    answer: F,
) where
    F: Fn(Arc<CodexSession>, Value) -> Work + Send + Sync + 'static,
    Work: Future<Output = Result<Reply, String>> + Send + 'static,
{
    let session = Weak::clone(session);
    client.handle_server_request(
        method,
        Arc::new(move |payload| {
            let work = session
                .upgrade()
                .map(|session| answer(session, payload.unwrap_or_default()));
            async move {
                let Some(work) = work else {
                    return Err(CodexHandlerFailure::Die(
                        "The Codex session closed.".to_owned(),
                    ));
                };
                let answered = match work.await {
                    Ok(Reply::Now(answer)) => Ok(answer),
                    Ok(Reply::Later(answer)) => answer.await,
                    Err(detail) => Err(detail),
                };
                answered.map(Some).map_err(CodexHandlerFailure::Die)
            }
            .boxed()
        }),
    );
}

pub(super) fn handle_requests(client: &CodexAppServerClient, session: &Weak<CodexSession>) {
    on_request(
        client,
        session,
        "item/commandExecution/requestApproval",
        CodexSession::approve_command,
    );
    on_request(
        client,
        session,
        "item/fileChange/requestApproval",
        CodexSession::approve_file_change,
    );
    on_request(
        client,
        session,
        "item/permissions/requestApproval",
        CodexSession::approve_permissions,
    );
    on_request(
        client,
        session,
        "mcpServer/elicitation/request",
        CodexSession::answer_elicitation,
    );
    on_request(
        client,
        session,
        "execCommandApproval",
        CodexSession::approve_legacy_command,
    );
    on_request(
        client,
        session,
        "applyPatchApproval",
        CodexSession::approve_legacy_patch,
    );
    on_request(
        client,
        session,
        "item/tool/requestUserInput",
        CodexSession::ask_user,
    );
}

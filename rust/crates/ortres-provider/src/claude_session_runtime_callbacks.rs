//! MCP elicitations and the resume dialog inside the session (`onElicitationEffect` and
//! `onUserDialog` in `ClaudeAdapterV2.ts`): both wait on a card like a tool approval does.

use ortres_shared::claude_compaction::{
    CLAUDE_RESUME_COMPACTION_COMPACT_ANSWER, CLAUDE_RESUME_COMPACTION_NEVER_ANSWER,
    format_claude_resume_compaction_question,
};
use serde_json::{Map, Value, json};

use super::requests::{ClaudeRequestAnswer, HeldElicitation, PendingKind, RequestArtifactsInput};
use super::{
    ClaudeSessionHost, ClaudeSessionRuntime, ClaudeSessionRuntimeError,
    ClaudeToolPermissionOutcome, protocol,
};
use crate::claude_session::ClaudeToolPermissionRequest;
use crate::server_elicitation_form::parse_elicitation_form;

/// `payload[name]` as a whole number; anything that is not one counts as zero.
fn whole(payload: &Value, name: &str) -> u64 {
    // The cast floors and saturates, so a negative number is zero.
    payload
        .get(name)
        .and_then(Value::as_f64)
        .map_or(0, |number| number as u64)
}

pub(super) fn cancelled_dialog() -> Value {
    json!({ "behavior": "cancelled" })
}

/// What the dialog returns for the answered `AskUserQuestion`.
pub(super) fn resume_dialog_result(permission: &Value, question: &str) -> Value {
    if permission["behavior"] != "allow" {
        return cancelled_dialog();
    }
    let selection = permission["updatedInput"]["answers"]
        .get(question)
        .and_then(Value::as_str);
    let result = match selection {
        Some(CLAUDE_RESUME_COMPACTION_COMPACT_ANSWER) => "compact",
        Some(CLAUDE_RESUME_COMPACTION_NEVER_ANSWER) => "never",
        _ => "continue",
    };
    json!({ "behavior": "completed", "result": result })
}

/// The first of these fields that holds a string.
fn first_text<'a>(request: &'a Value, names: &[&str]) -> Option<&'a str> {
    names
        .iter()
        .find_map(|name| request.get(*name).and_then(Value::as_str))
}

fn options() -> Value {
    json!([
        { "decision": "cancel", "label": "Cancel" },
        { "decision": "decline", "label": "Decline" },
        { "decision": "acceptForSession", "label": "Always allow this session" },
        { "decision": "accept", "label": "Approve" },
    ])
}

impl<H: ClaudeSessionHost> ClaudeSessionRuntime<H> {
    /// `onElicitation`. `acceptance` is what approving the form answers, or `None` when the card
    /// cannot answer it (`claudeMcpElicitationAcceptance`).
    pub fn handle_elicitation(
        &mut self,
        cli_request_id: &str,
        request: &Value,
        acceptance: Option<Value>,
    ) -> Result<ClaudeToolPermissionOutcome, ClaudeSessionRuntimeError> {
        let server_name = first_text(request, &["mcp_server_name"]).unwrap_or_default();
        let message = first_text(request, &["message"]).unwrap_or_default();
        let cancelled = || ClaudeToolPermissionOutcome::Answer(json!({ "action": "cancel" }));
        let grant_key = format!("{server_name}\0{message}");
        if let Some(acceptance) = acceptance.as_ref()
            && self.elicitation_grants.contains(&grant_key)
        {
            return Ok(ClaudeToolPermissionOutcome::Answer(acceptance.clone()));
        }
        if self.active.is_none() {
            let form = (request["mode"] == "form")
                .then(|| {
                    request
                        .get("requested_schema")
                        .filter(|schema| !schema.is_null())
                })
                .flatten()
                .and_then(|schema| parse_elicitation_form(schema, message, false))
                .filter(|form| !form.questions.is_empty());
            if acceptance.is_none() && form.is_none() {
                return Ok(cancelled());
            }
            let Some(native_thread_id) = self
                .query
                .as_ref()
                .map(|query| query.native_thread_id.clone())
            else {
                return Ok(cancelled());
            };
            if !self.offer_wake_continuation(&native_thread_id) {
                return Ok(cancelled());
            }
            self.held_elicitations.push(HeldElicitation {
                native_thread_id,
                cli_request_id: cli_request_id.to_owned(),
                request: request.clone(),
                acceptance,
            });
            return Ok(ClaudeToolPermissionOutcome::AwaitingTurn);
        }
        if acceptance.is_none() {
            let form = (request["mode"] == "form")
                .then(|| {
                    request
                        .get("requested_schema")
                        .filter(|schema| !schema.is_null())
                })
                .flatten()
                .and_then(|schema| parse_elicitation_form(schema, message, false))
                .filter(|form| !form.questions.is_empty());
            let Some(form) = form else {
                return Ok(cancelled());
            };
            let native_request_id = format!("mcp-elicitation:{cli_request_id}");
            let questions = form
                .questions
                .iter()
                .map(serde_json::to_value)
                .collect::<Result<Vec<_>, _>>()
                .map_err(|error| protocol(error.to_string()))?;
            if self.holds_frames_for_echo() {
                self.release_held_root_frames();
            }
            let Some(mut context) = self.active.take() else {
                return Ok(cancelled());
            };
            let opened = self.open_runtime_request(
                &mut context,
                cli_request_id,
                RequestArtifactsInput {
                    native_item_id: &native_request_id,
                    native_request_id: &native_request_id,
                    parent_node_id: None,
                    request_kind: "user_input",
                    prompt: None,
                    presentation: None,
                    questions: Some(questions),
                },
                PendingKind::ElicitationForm { form },
            );
            self.active = Some(context);
            return opened;
        }
        let Some(acceptance) = acceptance else {
            return Ok(cancelled());
        };
        if self.holds_frames_for_echo() {
            // The CLI waits on this answer and echoes no prompt meanwhile.
            self.release_held_root_frames();
        }
        let Some(mut context) = self.active.take() else {
            return Ok(cancelled());
        };
        let native_request_id = format!("mcp-elicitation:{cli_request_id}");
        let app_name =
            first_text(request, &["display_name", "title", "mcp_server_name"]).unwrap_or_default();
        let mut presentation = Map::new();
        presentation.insert("appName".to_owned(), json!(app_name));
        presentation.insert("options".to_owned(), options());
        let opened = self.open_runtime_request(
            &mut context,
            cli_request_id,
            RequestArtifactsInput {
                native_item_id: &native_request_id,
                native_request_id: &native_request_id,
                parent_node_id: None,
                request_kind: "mcp-elicitation",
                prompt: Some(json!(message)),
                presentation: Some(presentation),
                questions: None,
            },
            PendingKind::Elicitation {
                acceptance,
                grant_key,
            },
        );
        self.active = Some(context);
        opened
    }

    /// Shows the cards of elicitations that arrived while no turn was open in the turn that just
    /// opened, or answers them at once when their grant already allows them.
    pub(super) fn process_held_elicitations(&mut self, native_thread_id: &str) {
        let mut held = Vec::new();
        let mut kept = Vec::new();
        for entry in self.held_elicitations.drain(..) {
            if entry.native_thread_id == native_thread_id {
                held.push(entry);
            } else {
                kept.push(entry);
            }
        }
        self.held_elicitations = kept;
        for entry in held {
            match self.handle_elicitation(
                &entry.cli_request_id,
                &entry.request,
                entry.acceptance.clone(),
            ) {
                Ok(ClaudeToolPermissionOutcome::Answer(result)) => {
                    self.deferred_answers.push(ClaudeRequestAnswer::Callback {
                        request_id: entry.cli_request_id,
                        result,
                    });
                }
                Ok(
                    ClaudeToolPermissionOutcome::Pending { .. }
                    | ClaudeToolPermissionOutcome::AwaitingTurn,
                ) => {}
                Err(_) => {
                    self.deferred_answers.push(ClaudeRequestAnswer::Callback {
                        request_id: entry.cli_request_id,
                        result: json!({ "action": "cancel" }),
                    });
                }
            }
        }
    }

    /// `onUserDialog` for a `resume_return` dialog that idle compaction does not answer.
    pub fn handle_resume_dialog(
        &mut self,
        cli_request_id: &str,
        request: &Value,
    ) -> Result<ClaudeToolPermissionOutcome, ClaudeSessionRuntimeError> {
        let payload = &request["payload"];
        let question = format_claude_resume_compaction_question(
            whole(payload, "sessionAgeMinutes"),
            whole(payload, "estimatedTokens"),
        );
        let input = json!({
            "questions": [{
                "header": "Resume session",
                "question": question,
                "options": [
                    {
                        "label": CLAUDE_RESUME_COMPACTION_COMPACT_ANSWER,
                        "description": "Resume with a summary and use fewer tokens.",
                    },
                    {
                        "label": "Keep full history",
                        "description": "Resume without changing the conversation.",
                    },
                    {
                        "label": CLAUDE_RESUME_COMPACTION_NEVER_ANSWER,
                        "description": "Keep full history and skip future resume prompts.",
                    },
                ],
                "multiSelect": false,
            }],
        });
        let tool_use_id = first_text(request, &["tool_use_id"]).unwrap_or(cli_request_id);
        let asked = ClaudeToolPermissionRequest {
            request_id: cli_request_id.to_owned(),
            tool_name: "AskUserQuestion".to_owned(),
            input,
            tool_use_id: Some(tool_use_id.to_owned()),
            suggestions: None,
            blocked_path: None,
            decision_reason: None,
            title: None,
            display_name: None,
            description: None,
            matched_ask_rule: None,
            suppress_always_allow_rule: None,
            agent_id: None,
            request: Value::Null,
        };
        Ok(match self.ask_permission(&asked, Some(&question))? {
            ClaudeToolPermissionOutcome::Answer(answer) => {
                ClaudeToolPermissionOutcome::Answer(resume_dialog_result(&answer, &question))
            }
            pending @ (ClaudeToolPermissionOutcome::Pending { .. }
            | ClaudeToolPermissionOutcome::AwaitingTurn) => pending,
        })
    }

    /// Whether Claude still works on a `/goal` of the native session.
    pub fn has_active_goal(&self, native_thread_id: &str) -> bool {
        self.goals
            .get(native_thread_id)
            .and_then(Option::as_ref)
            .is_some_and(|goal| goal.status == "active")
    }
}

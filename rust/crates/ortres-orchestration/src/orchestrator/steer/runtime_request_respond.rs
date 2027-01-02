use ortres_shared::js_text::js_trim;
use ortres_shared::server_settings::resolve_project_provider_instance_enabled;
use ortres_store::control_reads::contexts::RuntimeResponseContext;

use crate::orchestrator::mode_limit::{dispatch_mode_limit, turn_started_modes};
use crate::orchestrator::prelude::*;

const ANSWER_EACH_QUESTION: &str = "Answer each question before sending.";

/// What the `SchemaError` of `decodeUserInputAnswers` says about the first unusable answer.
fn unusable_answer(answers: &Value) -> String {
    let element = |values: &[Value], path: String| {
        let index = values.iter().position(|value| !value.is_string())?;
        Some(format!("Expected string\n  at {path}[{index}]"))
    };
    let mut entries = object_entries(Some(answers)).into_iter();
    let issue = entries.find_map(|(question_id, answer)| {
        let path = format!("[{}]", json!(question_id));
        match answer {
            Value::String(_) => None,
            Value::Array(values) => element(values, path),
            Value::Object(answer) => match answer.get("answers") {
                None => Some(format!("Missing key\n  at {path}[\"answers\"]")),
                Some(Value::Array(values)) => element(values, format!("{path}[\"answers\"]")),
                Some(_) => Some(format!("Expected array\n  at {path}[\"answers\"]")),
            },
            _ => Some(format!("Expected string | array | object\n  at {path}")),
        }
    });
    issue.unwrap_or_else(|| "Expected object".to_owned())
}

/// The answers to store and deliver: those to a question are checked, and `{ answers }` becomes its
/// list.
fn answers_of(command: &Value, runtime_request: &Value) -> Dispatched<Option<Value>> {
    let Some(answers) = command.get("answers") else {
        return Ok(None);
    };
    if text(runtime_request, "kind") != Some("user_input") {
        return Ok(Some(answers.clone()));
    }
    let Some(Value::Object(mut decoded)) = decode_user_input_answers(answers) else {
        return Err(dispatch_error(command, unusable_answer(answers)));
    };
    for answer in decoded.values_mut() {
        if let Some(answers) = answer.get_mut("answers") {
            *answer = answers.take();
        }
    }
    Ok(Some(Value::Object(decoded)))
}

/// The text that answers `questions` in a message, one part for each question.
fn replies_to(
    command: &Value,
    questions: &[Value],
    answers: Option<&Value>,
) -> Dispatched<Vec<String>> {
    let is_question = |id: &str| questions.iter().any(|row| text(row, "id") == Some(id));
    let mut given = answers.and_then(Value::as_object).into_iter().flatten();
    let answers_all =
        given.all(|(id, answer)| is_question(id) || is_message_question_answer(answer));
    if !answers_all {
        return Err(dispatch_error(command, ANSWER_EACH_QUESTION));
    }
    let mut replies = Vec::new();
    for question in questions {
        let id = required(question, "id");
        let asked = required(question, "question");
        let answer = answers.map_or(&Value::Null, |answers| &answers[id]);
        if question["multiSelect"] == true
            && question["required"] != true
            && answer.as_array().is_some_and(Vec::is_empty)
        {
            replies.push(format!("{asked}\nNone selected"));
            continue;
        }
        if is_message_question_answer(answer) {
            let text = match answer {
                Value::Array(answers) => {
                    let answers: Vec<&str> = answers.iter().filter_map(Value::as_str).collect();
                    answers.join(", ")
                }
                answer => answer.as_str().unwrap_or_default().to_owned(),
            };
            replies.push(format!("{asked}\n{}", js_trim(&text)));
            continue;
        }
        // Clients send "" for a skipped optional question or an attachment-only answer.
        if !list(&command["attachmentsByQuestionId"], id).is_empty() {
            replies.push(asked.to_owned());
        } else if question["required"] != false {
            return Err(dispatch_error(command, ANSWER_EACH_QUESTION));
        }
    }
    if replies.is_empty() {
        return Err(dispatch_error(command, "Enter an answer before sending."));
    }
    Ok(replies)
}

impl Orchestrator {
    /// `dispatchRuntimeRequestRespond`.
    pub(crate) fn dispatch_runtime_request_respond<'a>(
        &'a self,
        command: &'a Value,
        events: &'a mut Events,
        effects: &'a mut Effects,
    ) -> BoxFuture<'a, Dispatched> {
        Box::pin(async move {
            let thread_id = required(command, "threadId");
            let request_id = required(command, "requestId");
            let context = self
                .projection_store
                .get_runtime_response_context(thread_id, request_id)
                .await
                .map_err(projection_error(thread_id))?;
            let Some(runtime_request) = &context.request else {
                return Err(dispatch_error(
                    command,
                    format!("Runtime request {request_id} was not found."),
                ));
            };
            let provider_session_id = self
                .answered_session(command, runtime_request, &context)
                .await?;
            let answers = answers_of(command, runtime_request)?;
            let cancelled = matches!(text(command, "decision"), Some("decline" | "cancel"));
            let capability = &runtime_request["responseCapability"];
            let answers_with_message = text(capability, "type") == Some("message");
            // Adapters forward answer keys verbatim, so a key that names no question is lost silently.
            if text(capability, "type") == Some("live")
                && let Some(item) = context.item.as_ref()
                && text(item, "type") == Some("user_input_request")
                && answers.is_some()
            {
                let questions = list(item, "questions");
                let unknown = object_entries(answers.as_ref())
                    .into_iter()
                    .find(|(key, _)| {
                        !questions
                            .iter()
                            .any(|question| text(question, "id") == Some(key.as_str()))
                    })
                    .map(|(key, _)| key);
                if let Some(unknown) = unknown {
                    return Err(dispatch_error(
                        command,
                        format!(
                            "No question has the id \"{unknown}\". Key each answer by a question id."
                        ),
                    ));
                }
            }
            let replies = if answers_with_message && !cancelled {
                self.message_replies(command, context.item.as_ref(), answers.as_ref())
                    .await?
            } else {
                Vec::new()
            };

            let now = self.now();
            if let Some(feedback) = text(command, "feedback") {
                self.emit_feedback(command, runtime_request, &context, feedback, &now, events)
                    .await?;
            }
            self.emit_resolved(
                command,
                runtime_request,
                &context,
                answers.as_ref(),
                if cancelled { "cancelled" } else { "completed" },
                &now,
                events,
            );
            if answers_with_message {
                if cancelled {
                    return Ok(());
                }
                return self
                    .send_answer(command, &replies.join("\n\n"), events, effects)
                    .await;
            }
            let Some(provider_session_id) = provider_session_id else {
                return Ok(());
            };
            if text(runtime_request, "kind") == Some("user_input") && !cancelled {
                let thread = self
                    .projection_store
                    .get_thread(thread_id)
                    .await
                    .map_err(map_dispatch_error(command))?;
                if is_snoozed(&thread) {
                    let awake = woke_snooze(
                        &thread,
                        json!({"snoozedUntil": null, "snoozedAt": null, "updatedAt": now}),
                    );
                    self.emit(
                        events,
                        command,
                        json!({
                            "type": "thread.unsnoozed",
                            "threadId": thread_id,
                            "providerInstanceId": thread["providerInstanceId"],
                            "occurredAt": now,
                            "payload": spread(&thread, awake),
                        }),
                    );
                }
            }
            effects.push(PendingOrchestrationEffectV2 {
                id: format!(
                    "effect:{}:runtime-request.respond:{request_id}",
                    command_id(command)
                ),
                command_id: command_id(command).to_owned(),
                thread_id: thread_id.to_owned(),
                request: OrchestrationEffectRequestV2::RuntimeRequestRespond {
                    provider_session_id: provider_session_id.to_owned(),
                    request_id: request_id.to_owned(),
                    decision: command.get("decision").cloned(),
                    feedback: text(command, "feedback").map(str::to_owned),
                    answers,
                },
                available_at: None,
            });
            Ok(())
        })
    }

    /// The provider session that waits for this answer, `None` for a question that a message
    /// answers. Refuses an answer that the request cannot take.
    async fn answered_session<'a>(
        &self,
        command: &Value,
        runtime_request: &'a Value,
        context: &RuntimeResponseContext,
    ) -> Dispatched<Option<&'a str>> {
        let thread_id = required(command, "threadId");
        let status = required(runtime_request, "status");
        if status != "pending" {
            let request_id = required(command, "requestId");
            return Err(dispatch_error(
                command,
                format!("Runtime request {request_id} is {status}."),
            ));
        }
        let capability = &runtime_request["responseCapability"];
        let is_live = text(capability, "type") == Some("live");
        if text(capability, "type") == Some("not_resumable") {
            return Err(dispatch_error(command, required(capability, "reason")));
        }
        if let Some(feedback) = text(command, "feedback")
            && (!is_live
                || capability["supportsFeedback"] != true
                || text(runtime_request, "kind") == Some("user_input")
                || text(command, "decision") != Some("decline")
                || js_trim(feedback).is_empty())
        {
            return Err(dispatch_error(
                command,
                "Feedback requires a live approval that supports it and a decline decision.",
            ));
        }
        if !is_live {
            return Ok(None);
        }
        if dispatch_mode_limit().is_some() {
            // The answer goes into the turn that asked, which keeps the modes it started with.
            let live = self
                .projection_store
                .get_thread_records(
                    thread_id,
                    &[ProjectionRecordField::Runs, ProjectionRecordField::Attempts],
                    ProjectionRecordFilter::default(),
                )
                .await
                .map_err(projection_error(thread_id))?;
            let run_id = context.node.as_ref().and_then(|node| text(node, "runId"));
            let modes = turn_started_modes(&live.attempts, find(&live.runs, run_id));
            self.refuse_above_dispatch_mode_limit(command, thread_id, &modes)?;
        }
        let provider_session_id = required(capability, "providerSessionId");
        if context.session.is_none() {
            return Err(dispatch_error(
                command,
                format!("Provider session {provider_session_id} was not found."),
            ));
        }
        Ok(Some(provider_session_id))
    }

    /// The replies to the question `item`, whose provider must take a message.
    async fn message_replies(
        &self,
        command: &Value,
        item: Option<&Value>,
        answers: Option<&Value>,
    ) -> Dispatched<Vec<String>> {
        let question = item.filter(|item| text(item, "type") == Some("user_input_request"));
        let Some(question) = question else {
            return Err(dispatch_error(
                command,
                "The question for this request was not found.",
            ));
        };
        let thread = self
            .projection_store
            .get_thread(required(command, "threadId"))
            .await
            .map_err(map_dispatch_error(command))?;
        let settings = self
            .services
            .server_settings
            .get_settings()
            .await
            .map_err(or_die(command))?;
        if !resolve_project_provider_instance_enabled(
            &settings,
            text(&thread, "projectId"),
            required(&thread, "providerInstanceId"),
        ) {
            return Err(dispatch_error(
                command,
                "The provider for this project is disabled.",
            ));
        }
        replies_to(command, list(question, "questions"), answers)
    }

    /// Records the feedback on a declined approval for every client, without dispatching a prompt
    /// to the parent agent.
    async fn emit_feedback(
        &self,
        command: &Value,
        runtime_request: &Value,
        context: &RuntimeResponseContext,
        feedback: &str,
        now: &str,
        events: &mut Events,
    ) -> Dispatched {
        let thread_id = required(command, "threadId");
        let message_id = format!("approval-feedback:{}", required(command, "requestId"));
        let node = context.node.as_ref().unwrap_or(&Value::Null);
        let run_id = text(node, "runId");
        let node_id = &runtime_request["nodeId"];
        let provider_thread_id = context.item.iter().chain([node]);
        let provider_thread_id = provider_thread_id
            .map(|record| text(record, "providerThreadId"))
            .find(Option::is_some)
            .flatten();
        let event = |event_type: &str, payload: Value| {
            let event = json!({
                "type": event_type,
                "threadId": thread_id,
                "nodeId": node_id,
                "occurredAt": now,
                "payload": payload,
            });
            spread(&event, optional("runId", run_id))
        };
        let message = event(
            "message.updated",
            json!({
                "id": message_id,
                "threadId": thread_id,
                "runId": run_id,
                "nodeId": node_id,
                "role": "user",
                "text": feedback,
                "attachments": [],
                "streaming": false,
                "createdBy": "user",
                "creationSource": "server",
                "createdAt": now,
                "updatedAt": now,
            }),
        );
        self.emit(events, command, message);
        let ordinal = self
            .projection_store
            .get_next_turn_item_ordinal(thread_id)
            .await
            .map_err(projection_error(thread_id))?;
        let item = event(
            "turn-item.updated",
            json!({
                "id": derive::user_turn_item(&message_id),
                "threadId": thread_id,
                "runId": run_id,
                "nodeId": node_id,
                "providerThreadId": provider_thread_id,
                "providerTurnId": runtime_request["providerTurnId"],
                "nativeItemRef": null,
                "parentItemId": null,
                "ordinal": ordinal,
                "status": "completed",
                "title": null,
                "startedAt": now,
                "completedAt": now,
                "updatedAt": now,
                "type": "user_message",
                "messageId": message_id,
                "inputIntent": "steer",
                "text": feedback,
                "attachments": [],
                "createdBy": "user",
                "creationSource": "server",
            }),
        );
        self.emit(events, command, item);
        Ok(())
    }

    /// Ends the request, its node and its item with the answer.
    #[allow(clippy::too_many_arguments)]
    fn emit_resolved(
        &self,
        command: &Value,
        runtime_request: &Value,
        context: &RuntimeResponseContext,
        answers: Option<&Value>,
        status: &str,
        now: &str,
        events: &mut Events,
    ) {
        let event = |event_type: &str, run_id: &Value, node_id: &Value, payload: Value| {
            let mut event = json!({
                "type": event_type,
                "threadId": required(command, "threadId"),
                "occurredAt": now,
                "payload": payload,
            });
            if !run_id.is_null() {
                event["runId"] = run_id.clone();
            }
            if !node_id.is_null() {
                event["nodeId"] = node_id.clone();
            }
            if let Some(session) = &context.session {
                event["driver"] = session["driver"].clone();
                event["providerInstanceId"] = session["providerInstanceId"].clone();
            }
            event
        };
        let node = context.node.as_ref();
        let node_run_id = node.map_or(&Value::Null, |node| &node["runId"]);
        let mut resolved = spread(
            runtime_request,
            json!({"status": "resolved", "resolvedAt": now}),
        );
        for (key, value) in [
            ("decision", command.get("decision")),
            ("feedback", command.get("feedback")),
            ("answers", answers),
        ] {
            resolved = spread(&resolved, optional(key, value.cloned()));
        }
        let request_event = event(
            "runtime-request.updated",
            node_run_id,
            &runtime_request["nodeId"],
            resolved,
        );
        self.emit(events, command, request_event);
        if let Some(node) = node {
            let ended = spread(node, json!({"status": status, "completedAt": now}));
            let node_event = event("node.updated", node_run_id, &node["id"], ended);
            self.emit(events, command, node_event);
        }
        if let Some(item) = &context.item {
            let mut ended = item.clone();
            if let Some(answers) = answers
                && text(item, "type") == Some("user_input_request")
            {
                let no_attachments = json!({});
                let question_text_by_id = list(item, "questions").iter().map(|question| {
                    let id = required(question, "id").to_owned();
                    (id, question["question"].clone())
                });
                ended["questionAnswer"] = json!({
                    "requestId": command["requestId"],
                    "answers": answers,
                    "attachmentsByQuestionId": command
                        .get("attachmentsByQuestionId")
                        .unwrap_or(&no_attachments),
                    "questionTextById": question_text_by_id.collect::<Value>(),
                });
            }
            let end = json!({"status": status, "completedAt": now, "updatedAt": now});
            let item_event = event(
                "turn-item.updated",
                &item["runId"],
                &item["nodeId"],
                spread(&ended, end),
            );
            self.emit(events, command, item_event);
        }
    }

    /// Sends the answer to a question as a message.
    async fn send_answer(
        &self,
        command: &Value,
        reply: &str,
        events: &mut Events,
        effects: &mut Effects,
    ) -> Dispatched {
        let attachments: Vec<Value> = object_entries(command.get("attachmentsByQuestionId"))
            .into_iter()
            .filter_map(|(_, attachments)| attachments.as_array())
            .flatten()
            .cloned()
            .collect();
        let answer = json!({
            "type": "message.dispatch",
            "commandId": command_id(command),
            "threadId": required(command, "threadId"),
            "messageId": format!("async-answer:{}", required(command, "requestId")),
            "text": reply,
            "attachments": attachments,
            "createdBy": "user",
            "creationSource": "server",
            "dispatchMode": self.answer_dispatch_mode(command).await?,
        });
        self.dispatch_message(&answer, events, effects).await?;
        self.record_subagent_followup(&answer, events)
            .await
            .map_err(map_dispatch_error(&answer))
    }

    /// The turn that asked may be long over: the answer goes into the running turn when its
    /// provider takes input, else behind it.
    async fn answer_dispatch_mode(&self, command: &Value) -> Dispatched<Value> {
        let active = self
            .projection_store
            .get_running_turn_context(required(command, "threadId"))
            .await
            .map_err(map_dispatch_error(command))?;
        let provider_thread = active.provider_thread.as_ref();
        let provider_session_id =
            provider_thread.and_then(|thread| text(thread, "providerSessionId"));
        if let (Some(run), Some(_), Some(provider_session_id)) =
            (&active.run, &active.provider_turn, provider_session_id)
        {
            let session = self
                .services
                .provider_sessions
                .get(provider_session_id)
                .await
                .map_err(map_dispatch_error(command))?;
            if session.is_some_and(|session| {
                session.provider_session()["capabilities"]["turns"]["supportsActiveSteering"]
                    == true
            }) {
                return Ok(json!({"type": "steer_active", "targetRunId": run["id"]}));
            }
        }
        Ok(json!({"type": "queue_after_active"}))
    }
}

#[cfg(test)]
pub(super) mod tests;

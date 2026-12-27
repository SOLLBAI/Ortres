#![allow(dead_code)]

//! Port of `packages/provider-muse/src/server/adapter.ts` lines 2299–2584 (part 6): reading a
//! thread snapshot and the session runtime the orchestrator drives.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::{Map, Value, json};

use super::muse_schema::{MUSE_SESSION_RESULT, MUSE_TURN_START_RESULT};
use super::provider_turn_id::array_field;
use super::sync_background::MuseTurnStatus;
use super::tools_with_native_rows::{
    MuseFailure, MuseSession, TurnKey, decode, id_allocator, id_of, now_iso, protocol_error,
    str_field, timeout_message,
};
use super::{
    MUSE_PROVIDER, MuseNativeRequest, MuseRequestResponse, PendingRequest, ResponseAnswer,
};
use crate::adapter_event::ThreadDisposition;
use crate::provider_adapter_error::ProviderAdapterV2Error;
use crate::provider_adapter_input::{
    ProviderAdapterV2EnsureThreadInput, ProviderAdapterV2InterruptInput,
    ProviderAdapterV2RuntimeRequestResponseInput, ProviderAdapterV2SteerInput,
    ProviderAdapterV2TurnInput, ProviderApprovalDecision,
};
use crate::provider_core::server_provider_adapter::{
    OrchestrationV2ProviderSession, OrchestrationV2ProviderThread, ProviderAdapterV2EventStream,
    ProviderAdapterV2ForkThreadInput, ProviderAdapterV2ReadThreadSnapshotInput,
    ProviderAdapterV2ResumeThreadInput, ProviderAdapterV2RollbackTarget,
    ProviderAdapterV2RollbackThreadInput, ProviderAdapterV2SessionRuntime,
    ProviderAdapterV2ThreadSnapshot,
};

/// JavaScript's `ProviderApprovalDecision` string.
fn decision_name(decision: ProviderApprovalDecision) -> &'static str {
    match decision {
        ProviderApprovalDecision::Accept => "accept",
        ProviderApprovalDecision::AcceptForSession => "acceptForSession",
        ProviderApprovalDecision::AcceptAlways => "acceptAlways",
        ProviderApprovalDecision::Decline => "decline",
        ProviderApprovalDecision::Cancel => "cancel",
    }
}

/// Muse's answer to one question, built from the user's.
fn question_answer(
    question: &Value,
    answers: Option<&Value>,
) -> Result<Value, ProviderAdapterV2Error> {
    let question_id = id_of(question);
    let raw = answers.and_then(|answers| answers.get(question_id));
    let decoded = raw.and_then(|raw| serde_json::from_value::<ResponseAnswer>(raw.clone()).ok());
    let values = match decoded {
        Some(ResponseAnswer::One(value)) => vec![value],
        Some(ResponseAnswer::Many(values)) => {
            let mut distinct: Vec<String> = Vec::new();
            for value in values {
                if !distinct.contains(&value) {
                    distinct.push(value);
                }
            }
            distinct
        }
        None => {
            return Err(protocol_error(
                "Invalid Muse protocol response",
                raw.cloned(),
            ));
        }
    };
    let options = array_field(question, "options");
    let (selected, custom): (Vec<String>, Vec<String>) = values.into_iter().partition(|value| {
        options
            .iter()
            .any(|option| str_field(option, "label") == Some(value.as_str()))
    });
    let free_text = custom.join("\n");
    if free_text.encode_utf16().count() > 500 || (free_text.is_empty() && selected.is_empty()) {
        return Err(protocol_error(
            "Muse needs a nonempty answer with at most 500 custom characters",
            None,
        ));
    }
    let selection = question.get("selection").unwrap_or(&Value::Null);
    let single = str_field(selection, "mode") == Some("single");
    let bound = |key: &str| selection.get(key).and_then(Value::as_i64);
    let count = selected.len() as i64;
    if (single && count > 1)
        || (count > 0
            && (count < bound("minSelections").unwrap_or(0)
                || bound("maxSelections").is_some_and(|most| count > most)))
    {
        return Err(protocol_error(
            "Muse question selection count is invalid",
            None,
        ));
    }
    let mut answer = Map::new();
    answer.insert("questionId".to_owned(), json!(question_id));
    let note = !selected.is_empty();
    if single && let Some(label) = selected.first() {
        answer.insert("selectedLabel".to_owned(), json!(label));
    } else if note {
        answer.insert("selectedLabels".to_owned(), json!(selected));
    }
    if !free_text.is_empty() {
        let key = if note { "note" } else { "freeText" };
        answer.insert(key.to_owned(), json!(free_text));
    }
    Ok(Value::Object(answer))
}

impl MuseSession {
    /// `snapshot`.
    async fn snapshot(
        self: &Arc<Self>,
        current: Value,
    ) -> Result<ProviderAdapterV2ThreadSnapshot, ProviderAdapterV2Error> {
        let result = self
            .request("session/read", json!({ "excludeItems": false }), None)
            .await?;
        let result = decode(&MUSE_SESSION_RESULT, &result)?;
        let state = self.state();
        if result.pointer("/session/sessionId").and_then(Value::as_str)
            != state.native_session_id.as_deref()
        {
            return Err(protocol_error(
                "Muse snapshot belongs to a different session",
                None,
            ));
        }
        let items = ["/history/items", "/history/snapshot/state/items"]
            .into_iter()
            .find_map(|path| result.pointer(path).and_then(Value::as_array))
            .cloned()
            .unwrap_or_default();
        let now = now_iso();
        let thread_id = str_field(&current, "appThreadId").unwrap_or(&self.input.thread_id);
        let messages = items
            .iter()
            .filter_map(|item| {
                let assistant = match str_field(item, "kind") {
                    Some("agentMessage") => true,
                    Some("userMessage") => false,
                    _ => return None,
                };
                Some(json!({
                    "id": id_allocator::message(&format!(
                        "{}:{}:{}:{}",
                        self.options.instance_id,
                        id_of(&current),
                        str_field(item, "turnId").unwrap_or("history"),
                        str_field(item, "itemId").unwrap_or_default(),
                    )),
                    "threadId": thread_id,
                    "runId": null,
                    "nodeId": null,
                    "role": if assistant { "assistant" } else { "user" },
                    "text": str_field(item, "text").unwrap_or_default(),
                    "attachments": [],
                    "streaming": str_field(item, "status") == Some("inProgress"),
                    "createdBy": if assistant { "agent" } else { "user" },
                    "creationSource": "provider",
                    "createdAt": now,
                    "updatedAt": now,
                }))
            })
            .collect();
        let runtime_requests = state
            .pending
            .iter()
            .filter(|entry| entry.shown)
            .map(|entry| entry.request.clone())
            .collect();
        Ok(ProviderAdapterV2ThreadSnapshot {
            provider_thread: current,
            messages,
            reasoning_message_ids: None,
            runtime_requests,
            provider_payload: Some(Value::Array(items)),
        })
    }

    async fn steer(
        self: &Arc<Self>,
        args: &ProviderAdapterV2SteerInput,
    ) -> Result<(), ProviderAdapterV2Error> {
        let attached = self.validate_thread(&args.provider_thread);
        let native_id = self
            .state()
            .active_turn()
            .filter(|turn| {
                attached && id_of(&turn.provider_turn) == args.provider_turn_id && !turn.compact
            })
            .map(|turn| turn.native_id.clone())
            .ok_or_else(|| protocol_error("This Muse turn cannot be steered", None))?;
        let parts = self.prompt(&args.message).await?;
        let result = self
            .command(
                "turn/steer",
                json!({ "expectedTurnId": native_id, "input": parts }),
                None,
            )
            .await?;
        let result = decode(&MUSE_TURN_START_RESULT, &result)?;
        if str_field(&result, "turnId") != Some(native_id.as_str()) {
            return Err(protocol_error(
                "Muse steering targeted a different turn",
                None,
            ));
        }
        Ok(())
    }

    async fn interrupt(
        self: &Arc<Self>,
        args: &ProviderAdapterV2InterruptInput,
    ) -> Result<(), ProviderAdapterV2Error> {
        let attached = self.validate_thread(&args.provider_thread);
        let (key, native_id, joined, compact, mut done) = {
            let mut state = self.state();
            // Recovering an ended turn is done unless Muse still runs work Stop cannot end.
            if state.active.is_none()
                && args.request_runtime_restart == Some(true)
                && state.observed_children.is_empty()
                && state.wake.is_none()
            {
                return Ok(());
            }
            let key = state.active;
            let turn = state
                .active_turn_mut()
                .filter(|turn| attached && id_of(&turn.provider_turn) == args.provider_turn_id);
            let (Some(key), Some(turn)) = (key, turn) else {
                return Err(protocol_error("This Muse turn is no longer active", None));
            };
            turn.interrupt_requested = true;
            (
                key,
                turn.native_id.clone(),
                turn.joined.clone(),
                turn.compact,
                turn.done.subscribe(),
            )
        };
        if compact {
            return self.stop_compaction(key).await;
        }
        // Muse runs a joined turn first, so Stop must end it too.
        for joined in joined {
            let _ = self
                .command("turn/interrupt", json!({ "turnId": joined }), None)
                .await;
        }
        self.command("turn/interrupt", json!({ "turnId": native_id }), None)
            .await?;
        let timeout_ms = self.request_timeout_ms();
        let confirmed = tokio::time::timeout(
            Duration::from_millis(timeout_ms),
            done.wait_for(|done| *done),
        )
        .await
        .is_ok();
        if confirmed {
            return Ok(());
        }
        let error = protocol_error(
            "Muse did not confirm interruption",
            Some(json!(timeout_message(timeout_ms))),
        );
        let _permit = self.event_permit.lock().await;
        self.fail_host(&mut self.state(), &MuseFailure::Adapter(error.clone()));
        Err(error)
    }

    /// Muse cannot interrupt a compaction, so stopping one ends its host.
    async fn stop_compaction(self: &Arc<Self>, key: TurnKey) -> Result<(), ProviderAdapterV2Error> {
        let _permit = self.event_permit.lock().await;
        let host = {
            let mut state = self.state();
            if state.active != Some(key) {
                return Ok(());
            }
            state.host_epoch += 1;
            state.host.clone()
        };
        if let Some(host) = host {
            let closed = tokio::spawn(async move { host.close().await })
                .await
                .unwrap_or_else(|error| Err(error.to_string()));
            if let Err(cause) = closed {
                let error = protocol_error("Cannot stop Muse compaction", Some(json!(cause)));
                self.fail_host(&mut self.state(), &MuseFailure::Adapter(error.clone()));
                return Err(error);
            }
        }
        let mut state = self.state();
        state.broken = true;
        state.wake = None;
        self.finish(
            &mut state,
            key,
            MuseTurnStatus::Interrupted,
            None,
            ThreadDisposition::Broken,
            None,
        );
        self.settle_observed_children(&mut state, MuseTurnStatus::Interrupted);
        self.update_session(&mut state, "stopped", None);
        self.events.end();
        Ok(())
    }

    async fn respond(
        self: &Arc<Self>,
        args: &ProviderAdapterV2RuntimeRequestResponseInput,
    ) -> Result<(), ProviderAdapterV2Error> {
        let entry: PendingRequest = self
            .state()
            .pending
            .iter()
            .find(|entry| id_of(&entry.request) == args.request_id)
            .cloned()
            .ok_or_else(|| protocol_error("This Muse request is no longer pending", None))?;
        let MuseNativeRequest::Question(request) = &entry.native else {
            return self
                .decide_approval(&entry, args.decision.map(decision_name))
                .await;
        };
        let answers = array_field(request, "questions")
            .iter()
            .map(|question| question_answer(question, args.answers.as_ref()))
            .collect::<Result<Vec<_>, _>>()?;
        if let Some(answers) = &args.answers {
            self.set_response(
                &args.request_id,
                entry.revision,
                Some(MuseRequestResponse {
                    decision: None,
                    answers: Some(answers.clone()),
                }),
            );
        }
        let answered = self
            .command(
                "userInput/answer",
                json!({ "userInputId": request.get("userInputId"), "answers": answers }),
                None,
            )
            .await;
        if answered.is_err() {
            self.set_response(&args.request_id, entry.revision, None);
        }
        answered.map(|_| ())
    }
}

/// `runtime`. Dropping it closes the session in the background; `close` also waits for that.
pub struct MuseSessionRuntime {
    session: Arc<MuseSession>,
    provider_session: Value,
}

impl MuseSessionRuntime {
    pub fn new(session: Arc<MuseSession>) -> Self {
        let provider_session = session.state().session.clone();
        Self {
            session,
            provider_session,
        }
    }

    /// The end of the scope `openSession` ran in.
    pub async fn close(&self) {
        self.session.close().await;
    }

    /// Runs a command in its own task: a caller that stops waiting must not leave a turn that
    /// started but never settles.
    fn command<T, F>(
        &self,
        run: impl FnOnce(Arc<MuseSession>) -> F,
        wrap: impl FnOnce(ProviderAdapterV2Error) -> ProviderAdapterV2Error + Send + 'static,
    ) -> BoxFuture<'static, Result<T, ProviderAdapterV2Error>>
    where
        T: Send + 'static,
        F: Future<Output = Result<T, ProviderAdapterV2Error>> + Send + 'static,
    {
        let command = run(Arc::clone(&self.session));
        Box::pin(async move {
            tokio::spawn(command)
                .await
                .unwrap_or_else(|error| Err(protocol_error(error.to_string(), None)))
                .map_err(wrap)
        })
    }
}

impl Drop for MuseSessionRuntime {
    fn drop(&mut self) {
        let session = Arc::clone(&self.session);
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move { session.close().await });
        }
    }
}

impl ProviderAdapterV2SessionRuntime for MuseSessionRuntime {
    fn instance_id(&self) -> &str {
        &self.session.options.instance_id
    }

    fn driver(&self) -> &str {
        MUSE_PROVIDER
    }

    fn provider_session_id(&self) -> &str {
        &self.session.input.provider_session_id
    }

    fn provider_session(&self) -> OrchestrationV2ProviderSession {
        self.provider_session.clone()
    }

    fn events(&self) -> ProviderAdapterV2EventStream {
        self.session.events.stream()
    }

    fn background_tasks_end_with_process(&self) -> Option<bool> {
        Some(true)
    }

    /// A running workflow or a held Muse turn keeps the host: idle release must wait.
    fn has_pending_background_work(&self) -> Option<BoxFuture<'static, bool>> {
        let session = Arc::clone(&self.session);
        Some(Box::pin(async move {
            let state = session.state();
            !state.observed_children.is_empty() || state.wake.is_some()
        }))
    }

    fn ensure_thread(
        &self,
        input: ProviderAdapterV2EnsureThreadInput,
    ) -> BoxFuture<'static, Result<OrchestrationV2ProviderThread, ProviderAdapterV2Error>> {
        let thread_id = input.thread_id.clone();
        self.command(
            |session| async move {
                let _command = session.commands.lock().await;
                session.register(input).await
            },
            |error| ProviderAdapterV2Error::EnsureThread {
                driver: MUSE_PROVIDER.to_owned(),
                thread_id,
                cause: Some(Box::new(error.to_cause())),
            },
        )
    }

    fn resume_thread(
        &self,
        input: ProviderAdapterV2ResumeThreadInput,
    ) -> BoxFuture<'static, Result<OrchestrationV2ProviderThread, ProviderAdapterV2Error>> {
        let opened = &self.session.input;
        let provider_session_id = opened.provider_session_id.clone();
        let provider_thread_id = id_of(&input.provider_thread).to_owned();
        let args = ProviderAdapterV2EnsureThreadInput {
            thread_id: input
                .thread_id
                .or_else(|| str_field(&input.provider_thread, "appThreadId").map(str::to_owned))
                .unwrap_or_else(|| opened.thread_id.clone()),
            title: None,
            model_selection: input
                .model_selection
                .unwrap_or_else(|| opened.model_selection.clone()),
            runtime_policy: input
                .runtime_policy
                .unwrap_or_else(|| opened.runtime_policy.clone()),
            provider_session_id: None,
            existing_provider_thread: Some(input.provider_thread),
            force_new_native_thread: None,
        };
        self.command(
            |session| async move {
                let _command = session.commands.lock().await;
                session.register(args).await
            },
            |error| ProviderAdapterV2Error::ResumeThread {
                driver: MUSE_PROVIDER.to_owned(),
                provider_session_id,
                provider_thread_id,
                cause: Some(Box::new(error.to_cause())),
            },
        )
    }

    fn start_turn(
        &self,
        input: ProviderAdapterV2TurnInput,
    ) -> BoxFuture<'static, Result<(), ProviderAdapterV2Error>> {
        let thread_id = input.thread_id.clone();
        let provider_thread_id = id_of(&input.provider_thread).to_owned();
        let run_id = input.run_id.clone();
        self.command(
            |session| async move {
                let _command = session.commands.lock().await;
                session.start(input, false).await
            },
            |error| ProviderAdapterV2Error::TurnStart {
                driver: MUSE_PROVIDER.to_owned(),
                thread_id,
                provider_thread_id,
                run_id,
                cause: Some(Box::new(error.to_cause())),
                refused_before_prompt: None,
            },
        )
    }

    fn compact_thread(
        &self,
        input: ProviderAdapterV2TurnInput,
    ) -> Option<BoxFuture<'static, Result<(), ProviderAdapterV2Error>>> {
        Some(self.command(
            |session| async move {
                let _command = session.commands.lock().await;
                session.start(input, true).await
            },
            |error| error,
        ))
    }

    fn steer_turn(
        &self,
        input: ProviderAdapterV2SteerInput,
    ) -> BoxFuture<'static, Result<(), ProviderAdapterV2Error>> {
        let provider_thread_id = id_of(&input.provider_thread).to_owned();
        let provider_turn_id = input.provider_turn_id.clone();
        self.command(
            |session| async move {
                let _command = session.commands.lock().await;
                session.steer(&input).await
            },
            |error| ProviderAdapterV2Error::SteerRun {
                driver: MUSE_PROVIDER.to_owned(),
                provider_thread_id,
                provider_turn_id,
                cause: Some(Box::new(error.to_cause())),
            },
        )
    }

    fn interrupt_turn(
        &self,
        input: ProviderAdapterV2InterruptInput,
    ) -> BoxFuture<'static, Result<(), ProviderAdapterV2Error>> {
        let provider_thread_id = id_of(&input.provider_thread).to_owned();
        let provider_turn_id = input.provider_turn_id.clone();
        self.command(
            |session| async move {
                let _command = session.commands.lock().await;
                session.interrupt(&input).await
            },
            |error| ProviderAdapterV2Error::Interrupt {
                driver: MUSE_PROVIDER.to_owned(),
                provider_thread_id,
                provider_turn_id,
                cause: Some(Box::new(error.to_cause())),
            },
        )
    }

    fn respond_to_runtime_request(
        &self,
        input: ProviderAdapterV2RuntimeRequestResponseInput,
    ) -> BoxFuture<'static, Result<(), ProviderAdapterV2Error>> {
        let request_id = input.request_id.clone();
        self.command(
            |session| async move { session.respond(&input).await },
            |error| ProviderAdapterV2Error::RuntimeRequestResponse {
                driver: MUSE_PROVIDER.to_owned(),
                request_id,
                cause: Some(Box::new(error.to_cause())),
            },
        )
    }

    fn read_thread_snapshot(
        &self,
        input: ProviderAdapterV2ReadThreadSnapshotInput,
    ) -> BoxFuture<'static, Result<ProviderAdapterV2ThreadSnapshot, ProviderAdapterV2Error>> {
        let provider_thread_id = id_of(&input.provider_thread).to_owned();
        self.command(
            |session| async move {
                let _command = session.commands.lock().await;
                if !session.validate_thread(&input.provider_thread) {
                    return Err(protocol_error(
                        "Snapshot requested for a different Muse thread",
                        None,
                    ));
                }
                session.snapshot(input.provider_thread).await
            },
            |error| ProviderAdapterV2Error::ReadThreadSnapshot {
                driver: MUSE_PROVIDER.to_owned(),
                provider_thread_id,
                cause: Some(Box::new(error.to_cause())),
            },
        )
    }

    /// Muse rejects completed-turn forks with InvalidCut; use portable handoff without rewinding.
    fn rollback_thread(
        &self,
        input: ProviderAdapterV2RollbackThreadInput,
    ) -> BoxFuture<'static, Result<ProviderAdapterV2ThreadSnapshot, ProviderAdapterV2Error>> {
        let checkpoint_id = match input.target {
            ProviderAdapterV2RollbackTarget::ThreadStart { checkpoint_id, .. }
            | ProviderAdapterV2RollbackTarget::ProviderTurn { checkpoint_id, .. } => checkpoint_id,
        };
        let error = ProviderAdapterV2Error::RollbackThread {
            driver: MUSE_PROVIDER.to_owned(),
            provider_thread_id: id_of(&input.provider_thread).to_owned(),
            checkpoint_id: Some(checkpoint_id),
            cause: Some(Box::new(json!(
                "Muse Code does not support conversation rollback in Ortres."
            ))),
        };
        Box::pin(async move { Err(error) })
    }

    fn fork_thread(
        &self,
        input: ProviderAdapterV2ForkThreadInput,
    ) -> BoxFuture<'static, Result<OrchestrationV2ProviderThread, ProviderAdapterV2Error>> {
        let error = ProviderAdapterV2Error::ForkThread {
            driver: MUSE_PROVIDER.to_owned(),
            provider_thread_id: id_of(&input.source_provider_thread).to_owned(),
            cause: Some(Box::new(json!(
                "Muse Code does not support native forks in Ortres."
            ))),
        };
        Box::pin(async move { Err(error) })
    }
}

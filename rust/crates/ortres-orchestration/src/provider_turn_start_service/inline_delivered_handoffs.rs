//! The running transition, and the start of the provider turn with the context it carries.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};

use futures::future::BoxFuture;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::{
    ProviderAdapterV2ResumeTurnInput, ProviderAdapterV2TurnInput, ProviderAdapterV2TurnMessage,
};
use ortres_provider::provider_core::server_id_allocator::allocate;
use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2InjectHistoryInput, ProviderAdapterV2SessionRuntime,
};
use ortres_store::payload_scalars::format_iso_millis;
use serde_json::{Value, json};

use super::delivery_session::DeliverySession;
use super::has_pending_work::delivery_cause;
use super::legacy_input_run_ids::{HandoffContext, Loading, RetryHandoff};
use super::run_controls::RunControls;
use super::select_inherited_background_items::{Opened, Prompt, decode};
use super::{RESUME_PROMPT, Stop, native_id, refused_before_prompt};
use crate::context_handoff_delivery::{
    ContextHandoffBudget, DeliverContextHandoffsInput, InjectHistory, PersistContextHandoff,
    deliver_context_handoffs, with_inline_context,
};
use crate::event_sink::write_effect::WriteWithEffectsInput;
use crate::orchestrator::closure::required;
use crate::orchestrator::helpers::{list, number, spread, text};
use crate::provider_turn_start_service::deliver::StartFailure;
use crate::run_execution_service::{
    Load, RunDomainEvent, RunExecutionCause, RunExecutionEventSink,
    RunExecutionServiceV2StartRootRunInput, allocate_event_id, can_route_related_subagent,
};
use crate::sql_client::Clock;

/// The records of the run as it runs.
struct Running {
    provider_thread: Value,
    run: Value,
    attempt: Value,
    root_node: Value,
}

/// Why the context of a turn did not go out.
enum DeliveryFailure {
    Adapter(ProviderAdapterV2Error),
    Cause(RunExecutionCause),
}

/// The handoffs that this turn's prompt carries, which a prompt the provider dropped gives back.
#[derive(Default)]
struct InlineDelivery {
    handoffs: Mutex<Vec<Value>>,
    /// `promptDroppedOnTerminal`. Its lock keeps the records of an accepted prompt and the
    /// restoration of a dropped one from overwriting each other.
    prompt_dropped_on_terminal: tokio::sync::Mutex<bool>,
}

impl InlineDelivery {
    fn load_dropped_inline_handoffs(self: &Arc<Self>) -> Load<Vec<Value>> {
        let delivery = Arc::clone(self);
        Arc::new(move || {
            let delivery = Arc::clone(&delivery);
            Box::pin(async move {
                *delivery.prompt_dropped_on_terminal.lock().await = true;
                let handoffs = delivery.handoffs.lock();
                handoffs.unwrap_or_else(PoisonError::into_inner).clone()
            })
        })
    }
}

/// What the first turn of a run delivers with its prompt.
struct Delivery {
    event_sink: Arc<dyn RunExecutionEventSink>,
    now: Clock,
    controls: Arc<RunControls>,
    session: Arc<dyn ProviderAdapterV2SessionRuntime>,
    context: Arc<HandoffContext>,
    /// The run's own thread, id and instance, for its events.
    run: Value,
    provider_thread_id: String,
    running_provider_thread: Value,
    effective_handoffs: Vec<Value>,
    retry_handoff: RetryHandoff,
    side_chat_handoff: Option<Value>,
    prompt: Prompt,
    inline: Arc<InlineDelivery>,
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

impl Delivery {
    /// `persistHandoff`
    fn persist_handoff(
        self: &Arc<Self>,
        handoff: Value,
    ) -> BoxFuture<'static, Result<(), RunExecutionCause>> {
        let delivery = Arc::clone(self);
        Box::pin(async move {
            let run = &delivery.run;
            let updated_at = format_iso_millis((delivery.now)());
            let event = RunDomainEvent {
                event_type: "context-handoff.updated",
                thread_id: required(run, "threadId"),
                run_id: text(run, "id"),
                node_id: None,
                driver: None,
                provider_instance_id: &run["providerInstanceId"],
                occurred_at: &updated_at,
                payload: spread(&handoff, json!({ "updatedAt": updated_at })),
            };
            let write = delivery
                .event_sink
                .write_with_effects(WriteWithEffectsInput {
                    events: vec![event.with_id(allocate_event_id(run))],
                    ..WriteWithEffectsInput::default()
                });
            write.await?;
            Ok(())
        })
    }

    fn inject(self: &Arc<Self>) -> Option<InjectHistory<'static, DeliveryFailure>> {
        let input = |messages, context| ProviderAdapterV2InjectHistoryInput {
            provider_thread: self.running_provider_thread.clone(),
            messages,
            context,
        };
        // Only asks whether the adapter has the call: its future does nothing before it is polled.
        (self.session)
            .inject_history(input(Vec::new(), String::new()))
            .map(drop)?;
        let session = Arc::clone(&self.session);
        let provider_thread = self.running_provider_thread.clone();
        Some(Box::new(move |history| {
            Box::pin(async move {
                let injected = session.inject_history(ProviderAdapterV2InjectHistoryInput {
                    provider_thread,
                    messages: history.messages,
                    context: history.context,
                });
                match injected {
                    Some(injected) => injected.await.map_err(DeliveryFailure::Adapter),
                    None => Ok(false),
                }
            })
        }))
    }

    /// `startWithHandoffs`
    async fn start_with_handoffs(
        self: Arc<Self>,
        input: ProviderAdapterV2TurnInput,
        compact: bool,
    ) -> Result<(), ProviderAdapterV2Error> {
        let run_id = input.run_id.clone();
        let thread_id = self.controls.thread_id.clone();
        let started = Arc::clone(&self).start_turn(input, compact).await;
        started.map_err(|failure| {
            let cause = match failure {
                DeliveryFailure::Adapter(
                    error @ (ProviderAdapterV2Error::TurnStart { .. }
                    | ProviderAdapterV2Error::Interrupted),
                ) => return error,
                DeliveryFailure::Adapter(error) => error.to_cause(),
                DeliveryFailure::Cause(RunExecutionCause(cause)) => cause,
            };
            ProviderAdapterV2Error::TurnStart {
                driver: self.session.driver().to_owned(),
                thread_id,
                provider_thread_id: self.provider_thread_id.clone(),
                run_id,
                cause: Some(Box::new(cause)),
                refused_before_prompt: None,
            }
        })
    }

    async fn start_turn(
        self: Arc<Self>,
        input: ProviderAdapterV2TurnInput,
        compact: bool,
    ) -> Result<(), DeliveryFailure> {
        let run_id = &self.controls.run_id;
        let no_prompt = compact || self.prompt.slash_command;
        let mut handoffs = self.effective_handoffs.clone();
        handoffs.extend(self.retry_handoff.handoffs.iter().cloned());
        let budget = self.context.budget();
        let persist: PersistContextHandoff<'static, DeliveryFailure> = {
            let delivery = Arc::clone(&self);
            Arc::new(move |handoff| {
                let persisted = delivery.persist_handoff(handoff);
                Box::pin(async move { persisted.await.map_err(DeliveryFailure::Cause) })
            })
        };
        let delivery = deliver_context_handoffs(DeliverContextHandoffsInput {
            handoffs: &handoffs,
            provider_thread: &self.running_provider_thread,
            budget: ContextHandoffBudget::Effect(Box::pin(async move {
                budget.await.map_err(DeliveryFailure::Cause)
            })),
            defer_inline: no_prompt,
            already_delivered_item_ids: &self.context.delivered_item_ids,
            inject: self.inject(),
            persist,
        });
        let delivery = delivery.await.map_err(|error| {
            delivery_cause(error).map_or_else(|failure| failure, DeliveryFailure::Cause)
        })?;
        let is_running = self.controls.is_current_attempt_in_status("running").await;
        if !is_running.map_err(|error| DeliveryFailure::Cause(error.into()))? {
            return Ok(());
        }
        // Like history, the side chat context waits for a turn that sends a prompt.
        let side_chat = (self.side_chat_handoff.as_ref())
            .filter(|_| !no_prompt)
            .filter(|handoff| !required(handoff, "summaryText").is_empty());
        let side_chat_context = side_chat.map_or("", |handoff| required(handoff, "summaryText"));
        self.record_inline_handoffs(&delivery.inline_handoffs, side_chat);
        let parts = [
            &*delivery.context,
            side_chat_context,
            &*self.prompt.restart_note,
        ];
        let context: Vec<&str> = parts.into_iter().filter(|part| !part.is_empty()).collect();
        let operation = self.prompt_provider(input, compact, &context.join("\n\n"));
        if let Err(error) = operation.await {
            // Clears pending handoff markers for refused prompts so the next turn retains the
            // native session.
            if refused_before_prompt(&error.to_cause()) && delivery.unsent.await.is_err() {
                tracing::warn!(run_id, "Failed to restore unsent context handoffs");
            }
            return Err(DeliveryFailure::Adapter(error));
        }
        let prompt_dropped = self.inline.prompt_dropped_on_terminal.lock().await;
        if *prompt_dropped {
            return Ok(());
        }
        // After provider acceptance, failed delivery bookkeeping must not stop live ingestion.
        let mut records = vec![delivery.delivered];
        if let (Some(handoff), Some(native_thread_id)) =
            (side_chat, native_id(&self.running_provider_thread))
        {
            let delivered = self.persist_handoff(spread(
                handoff,
                json!({
                    "toProviderThreadId": self.running_provider_thread["id"],
                    "delivery": {
                        "nativeThreadId": native_thread_id, "status": "inline", "itemIds": [],
                    },
                }),
            ));
            records.push(Box::pin(async move {
                delivered.await.map_err(DeliveryFailure::Cause)
            }));
        }
        for record in records {
            if record.await.is_err() {
                tracing::warn!(
                    run_id,
                    delivery_status = "pending",
                    "Failed to record accepted context handoff delivery"
                );
            }
        }
        Ok(())
    }

    /// Records inline handoffs before the turn starts, so an immediate dropped terminal can restore
    /// them.
    fn record_inline_handoffs(&self, delivered: &[Value], side_chat: Option<&Value>) {
        let retry_ids: HashSet<&str> = (self.retry_handoff.handoffs.iter())
            .filter_map(|handoff| text(handoff, "id"))
            .collect();
        let recorded = (delivered.iter())
            .map(|handoff| {
                if text(handoff, "id").is_some_and(|id| retry_ids.contains(id)) {
                    spread(handoff, json!({ "status": "superseded" }))
                } else {
                    handoff.clone()
                }
            })
            .chain(side_chat.cloned())
            .collect();
        let mut handoffs = (self.inline.handoffs.lock()).unwrap_or_else(PoisonError::into_inner);
        *handoffs = recorded;
    }

    /// Starts, compacts or resumes the native turn, with `context` ahead of the user's text.
    fn prompt_provider(
        &self,
        mut input: ProviderAdapterV2TurnInput,
        compact: bool,
        context: &str,
    ) -> BoxFuture<'static, Result<(), ProviderAdapterV2Error>> {
        let Prompt {
            user_text,
            slash_command,
            note_continuation,
            ..
        } = &self.prompt;
        let missed_attachments: Vec<Value> = if compact || *slash_command {
            Vec::new()
        } else {
            let current = &input.message.attachments;
            let is_missed =
                |missed: &&Value| !current.iter().any(|current| current["id"] == missed["id"]);
            (self.retry_handoff.attachments.iter())
                .filter(is_missed)
                .cloned()
                .collect()
        };
        // Like pending history, pending images need a prompt; native resume carries none.
        let prompted = !context.is_empty() || !missed_attachments.is_empty();
        let resumes = input.resume == Some(true);
        if *note_continuation {
            input.restart_continuation_of_run_id = None;
        }
        if resumes && !prompted {
            let resumed = self.session.resume_turn(resume_input(input));
            return resumed.unwrap_or_else(|| {
                let error = ProviderAdapterV2Error::ResumeUnsupported {
                    driver: self.session.driver().to_owned(),
                    provider_thread_id: self.provider_thread_id.clone(),
                };
                Box::pin(async move { Err(error) })
            });
        }
        if prompted {
            input.resume = None;
        }
        // A resume that must be prompted still needs a request, or the agent has nothing to do.
        let request_text = if resumes && user_text.is_empty() {
            RESUME_PROMPT
        } else {
            user_text
        };
        let text = if *slash_command {
            user_text.clone()
        } else {
            with_inline_context(context, request_text)
        };
        if text != *user_text {
            input.inline_context_length = Some(utf16_len(&text) - utf16_len(user_text));
        }
        input.message.text = text;
        input.message.attachments.splice(0..0, missed_attachments);
        if compact && let Some(compacted) = self.session.compact_thread(input.clone()) {
            return compacted;
        }
        self.session.start_turn(input)
    }
}

fn resume_input(input: ProviderAdapterV2TurnInput) -> ProviderAdapterV2ResumeTurnInput {
    ProviderAdapterV2ResumeTurnInput {
        app_thread: input.app_thread,
        thread_id: input.thread_id,
        run_id: input.run_id,
        run_ordinal: input.run_ordinal,
        native_thread_has_turns: input.native_thread_has_turns,
        provider_turn_ordinal: input.provider_turn_ordinal,
        restart_continuation_of_run_id: input.restart_continuation_of_run_id,
        attempt_id: input.attempt_id,
        root_node_id: input.root_node_id,
        provider_thread: input.provider_thread,
        message_id: input.message.message_id,
        inline_context_length: input.inline_context_length,
        model_selection: input.model_selection,
        runtime_policy: input.runtime_policy,
        app_context: input.app_context,
    }
}

impl Loading {
    /// Moves the run to `running` and answers the provider turn to run. `None` when the run was
    /// settled, or is no longer this start's.
    pub(super) async fn begin(
        mut self,
        loaded_provider_thread: Value,
    ) -> Result<Option<RunExecutionServiceV2StartRootRunInput>, Stop> {
        if !self.is_still_starting().await? {
            return Ok(None);
        }
        let now = self.starting.now();
        let (context, retry_handoff) = match self.resumed.take() {
            Some(resumed) => resumed,
            None => {
                let context = self.handoff_context_for_thread(&loaded_provider_thread)?;
                let retry_handoff = self.prepare_retry_handoff(&context).await?;
                (context, retry_handoff)
            }
        };
        let carries_pending_context = !self.effective_handoffs.is_empty()
            || !retry_handoff.handoffs.is_empty()
            || !retry_handoff.attachments.is_empty()
            || self.starting.side_chat_handoff.is_some()
            || !self.prompt.restart_note.is_empty()
            || self.prompt.note_continuation;
        // Pending context turns the resume into a prompted turn, which needs no native resume.
        if self.starting.manual_resume
            && self.starting.unsent_resume_message.is_none()
            && !carries_pending_context
            && !self.has_native_resume()?
        {
            let error = ProviderAdapterV2Error::ResumeUnsupported {
                driver: self.opened.session.driver().to_owned(),
                provider_thread_id: self.starting.provider_thread_id().to_owned(),
            };
            let failed = StartFailure {
                signal: "resume-unsupported",
                title: "Native resume is unavailable",
            };
            self.starting
                .settle_start_failure(failed, &error.into(), None)
                .await?;
            return Ok(None);
        }
        // Read before the write: a run that is already running has nothing left to settle it.
        let message = self.turn_message()?;
        let running = self.running_records(&loaded_provider_thread, &context, &now);
        let events = self.running_events(&running, &now);
        if !self.starting.write_if_starting(events).await? {
            return Ok(None);
        }
        let deliver = carries_pending_context.then_some(retry_handoff);
        Ok(Some(
            self.root_run_input(running, message, context, deliver),
        ))
    }

    fn turn_message(&self) -> Result<ProviderAdapterV2TurnMessage, Stop> {
        let message = &self.starting.message;
        let owned = |key: &str| text(message, key).map(str::to_owned);
        Ok(ProviderAdapterV2TurnMessage {
            message_id: required(message, "id").to_owned(),
            text: self.prompt.user_text.clone(),
            attachments: list(self.starting.provider_message(), "attachments").to_vec(),
            created_by: decode(&message["createdBy"])?,
            creation_source: decode(&message["creationSource"])?,
            scheduled_task_id: owned("scheduledTaskId"),
            sender_thread_id: owned("senderThreadId"),
        })
    }

    /// `session.resumeTurn !== undefined`
    fn has_native_resume(&self) -> Result<bool, Stop> {
        let starting = &self.starting;
        // Only asks whether the adapter has the call: its future does nothing before it is polled.
        let resumed = self
            .opened
            .session
            .resume_turn(ProviderAdapterV2ResumeTurnInput {
                app_thread: starting.records().thread.clone(),
                thread_id: starting.thread_id().to_owned(),
                run_id: starting.run_id().to_owned(),
                run_ordinal: starting.run_ordinal().unsigned_abs(),
                native_thread_has_turns: None,
                provider_turn_ordinal: self.provider_turn_ordinal(),
                restart_continuation_of_run_id: None,
                attempt_id: starting.attempt_id().to_owned(),
                root_node_id: required(&starting.root_node, "id").to_owned(),
                provider_thread: starting.provider_thread.clone(),
                message_id: required(&starting.message, "id").to_owned(),
                inline_context_length: None,
                model_selection: self.opened.run_model_selection.clone(),
                runtime_policy: self.opened.runtime_policy.clone(),
                app_context: None,
            });
        Ok(resumed.is_some())
    }

    fn provider_turn_ordinal(&self) -> u64 {
        let provider_thread_id = Some(self.starting.provider_thread_id());
        let ordinals = (self.starting.records().provider_turns.iter())
            .filter(|turn| text(turn, "providerThreadId") == provider_thread_id)
            .map(|turn| number(turn, "ordinal"));
        ordinals.max().unwrap_or(0).max(0).unsigned_abs() + 1
    }

    fn running_records(
        &self,
        loaded_provider_thread: &Value,
        context: &HandoffContext,
        now: &str,
    ) -> Running {
        let starting = &self.starting;
        let (run, stored) = (&starting.run, &starting.provider_thread);
        let mut handoff_ids = list(stored, "handoffIds").to_vec();
        let mut forked_from = &stored["forkedFrom"];
        if let Some(fallback) = &self.portable_fork_fallback {
            handoff_ids.push(fallback["id"].clone());
            forked_from = &Value::Null;
        }
        let first_run_ordinal = if stored["firstRunOrdinal"].is_null() {
            &run["ordinal"]
        } else {
            &stored["firstRunOrdinal"]
        };
        let provider_thread = spread(
            loaded_provider_thread,
            json!({
                "contextUsage": context.handoff_usage,
                "id": stored["id"],
                "driver": self.opened.session.driver(),
                "providerInstanceId": run["providerInstanceId"],
                "providerSessionId": starting.provider_session_id,
                "appThreadId": starting.thread_id(),
                "ownerNodeId": stored["ownerNodeId"],
                "firstRunOrdinal": first_run_ordinal,
                "lastRunOrdinal": run["ordinal"],
                "handoffIds": handoff_ids,
                "forkedFrom": forked_from,
                "status": "active",
                "createdAt": stored["createdAt"],
                "updatedAt": now,
            }),
        );
        let run_started_at = text(run, "startedAt").unwrap_or(now);
        let thread = &starting.records().thread;
        let mut attempt = json!({});
        if let Some(native_thread_id) = native_id(&provider_thread) {
            attempt["nativeThreadId"] = json!(native_thread_id);
        }
        let attempt = spread(
            &attempt,
            json!({
                "status": "running",
                "startedAt": now,
                "startedModes": {
                    "runtimeMode": thread["runtimeMode"],
                    "interactionMode": thread["interactionMode"],
                },
            }),
        );
        Running {
            provider_thread,
            run: spread(
                run,
                json!({ "status": "running", "startedAt": run_started_at }),
            ),
            attempt: spread(&starting.attempt, attempt),
            root_node: spread(
                &starting.root_node,
                json!({ "status": "running", "startedAt": now }),
            ),
        }
    }

    fn running_events(&self, running: &Running, now: &str) -> Vec<Value> {
        let starting = &self.starting;
        let driver = json!(self.opened.session.driver());
        let thread_id = starting.thread_id();
        let provider_instance_id = &starting.run["providerInstanceId"];
        let provider_event = |event_type, id, payload: &Value| {
            let event = RunDomainEvent {
                event_type,
                thread_id,
                run_id: None,
                node_id: None,
                driver: Some(&driver),
                provider_instance_id,
                occurred_at: now,
                payload: payload.clone(),
            };
            event.with_id(id)
        };
        let session_event_id = allocate::event(allocate::EventInput {
            thread_id: Some(thread_id),
            provider_session_id: Some(&starting.provider_session_id),
            ..allocate::EventInput::default()
        });
        let mut events = vec![
            provider_event(
                "provider-session.updated",
                session_event_id,
                &self.opened.session.provider_session(),
            ),
            provider_event(
                "provider-thread.updated",
                allocate_event_id(&starting.run),
                &running.provider_thread,
            ),
        ];
        let native_ref = &running.provider_thread["nativeThreadRef"];
        if let Some(transfer) = &starting.native_fork_transfer
            && self.portable_fork_fallback.is_none()
            && !native_ref.is_null()
        {
            let consumed = json!({
                "targetProviderInstanceId": provider_instance_id,
                "targetRunId": starting.run_id(),
                "status": "consumed",
                "resolution": { "strategy": "native_fork", "providerThreadRef": native_ref },
                "error": null,
                "updatedAt": now,
                "consumedAt": now,
            });
            let event = starting.event("context-transfer.updated", now, spread(transfer, consumed));
            events.push(spread(&event, json!({ "driver": driver })));
        }
        // Shown only once the replacement session commits with the running transition.
        if let Some(item) = &self.recovery_turn_item {
            events.push(starting.event("turn-item.updated", now, item.clone()));
        }
        events.extend([
            starting.node_event("run.updated", now, running.run.clone()),
            starting.node_event("run-attempt.updated", now, running.attempt.clone()),
            starting.node_event("node.updated", now, running.root_node.clone()),
        ]);
        events
    }

    /// The input of `startRootRun`. `deliver` is what a run with pending context sends again.
    fn root_run_input(
        self,
        running: Running,
        message: ProviderAdapterV2TurnMessage,
        context: Arc<HandoffContext>,
        deliver: Option<RetryHandoff>,
    ) -> RunExecutionServiceV2StartRootRunInput {
        let provider_turn_ordinal = self.provider_turn_ordinal();
        let native_thread_has_turns = context.native_thread_has_turns();
        let Self {
            starting,
            opened,
            prompt,
            effective_handoffs,
            ..
        } = self;
        let Opened {
            controls,
            runtime_policy,
            run_model_selection,
            baseline,
            session,
            ..
        } = opened;
        // Delegated (app_owned) children run their own runs; routing them here ingests their items
        // twice.
        let routable_ids = |key: &str| -> Vec<String> {
            (starting.records().subagents.iter())
                .filter(|subagent| {
                    text(subagent, "origin") == Some("provider_native")
                        && can_route_related_subagent(required(subagent, "status"))
                })
                .filter_map(|subagent| text(subagent, key).map(str::to_owned))
                .collect()
        };
        let inline = Arc::new(InlineDelivery::default());
        let delivery_session: Arc<dyn ProviderAdapterV2SessionRuntime> = match deliver {
            None => session,
            Some(retry_handoff) => {
                let run = &starting.run;
                let delivery = Arc::new(Delivery {
                    event_sink: Arc::clone(&starting.services.event_sink),
                    now: Arc::clone(&starting.services.now),
                    controls: Arc::clone(&controls),
                    session: Arc::clone(&session),
                    context,
                    run: json!({
                        "id": run["id"],
                        "threadId": run["threadId"],
                        "providerInstanceId": run["providerInstanceId"],
                    }),
                    provider_thread_id: starting.provider_thread_id().to_owned(),
                    running_provider_thread: running.provider_thread.clone(),
                    effective_handoffs,
                    retry_handoff,
                    side_chat_handoff: starting.side_chat_handoff.clone(),
                    prompt,
                    inline: Arc::clone(&inline),
                });
                let start_with_handoffs = move |input, compact| -> BoxFuture<'static, _> {
                    Box::pin(delivery.start_with_handoffs(input, compact))
                };
                Arc::new(DeliverySession::new(session, Box::new(start_with_handoffs)))
            }
        };
        RunExecutionServiceV2StartRootRunInput {
            command_id: format!("command:effect:provider-turn.start:{}", starting.run_id()),
            app_thread: starting.records().thread.clone(),
            provider_session_id: starting.provider_session_id.clone(),
            session: delivery_session,
            run: running.run,
            root_node: running.root_node,
            checkpoint_scope: starting.checkpoint_scope.clone(),
            provider_thread: running.provider_thread,
            attempt: running.attempt,
            attempt_id: starting.attempt_id().to_owned(),
            baseline: Some(baseline),
            provider_turn_ordinal,
            native_thread_has_turns: Some(native_thread_has_turns),
            resume: Some(starting.manual_resume && starting.unsent_resume_message.is_none()),
            load_inherited_background_turn_items: Some(
                controls.load_inherited_background_turn_items(),
            ),
            related_thread_ids: routable_ids("childThreadId"),
            related_provider_thread_ids: routable_ids("providerThreadId"),
            should_start_provider_turn: Some(controls.should_start_provider_turn()),
            should_finalize_run: Some(controls.should_finalize_run()),
            has_unpaired_run_interrupt_request: Some(controls.has_unpaired_run_interrupt_request()),
            load_run_interrupt_reason: Some(controls.load_run_interrupt_reason()),
            has_workspace_moved: Some(controls.has_workspace_moved()),
            load_dropped_inline_handoffs: Some(inline.load_dropped_inline_handoffs()),
            load_unsettled_work: Some(controls.load_unsettled_work()),
            message,
            model_selection: run_model_selection,
            runtime_policy,
        }
    }
}

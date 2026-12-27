//! The state of one start, and its steps up to the workspace: which records belong to the run,
//! commands that need no provider turn, and a worktree that has to be restored first.

use std::collections::{HashMap, HashSet};

use ortres_provider::adapter_event::OrchestrationV2ProviderFailureClass;
use ortres_provider::provider_core::server_id_allocator::derive;
use ortres_provider::provider_failure_text::{ProviderFailureInput, make_provider_failure};
use ortres_shared::assistant_citations::expand_assistant_citations_for_provider;
use ortres_shared::js_text::{en_us_integer, js_trim, js_trim_start};
use ortres_shared::orchestration_v2_manual_continuation::{
    OrchestrationV2ProviderTurn, OrchestrationV2Run, OrchestrationV2RunAttempt,
    OrchestrationV2ThreadProjection, unsent_manual_continuation_source,
};
use ortres_store::payload_scalars::format_iso_millis;
use ortres_store::thread_records::records::ThreadRecords;
use serde_json::{Value, json};

use super::inputs::{
    ProviderTurnStartServices, RecreatedWorktree, SetupScriptInput, TryHandlePromptCommandInput,
    TurnStartContext,
};
use super::{
    ProviderTurnStartError, ProviderTurnStartInput, Stop, WorktreeSetupScriptFailedError, by_id,
    settled, start_failure_message,
};
use crate::context_boundary::is_scheduled_fresh_run;
use crate::context_handoff_delivery::is_slash_command_message;
use crate::context_handoff_service::is_side_chat_context_handoff;
use crate::event_sink::write_effect::WriteIfRunCurrentInput;
use crate::orchestrator::closure::required;
use crate::orchestrator::helpers::{find, is_delivered_provider_turn, list, number, spread, text};
use crate::orchestrator::steer::ensure_steering_message::PROVIDER_SEND_TURN_MAX_INPUT_CHARS;
use crate::run_execution_service::{RunDomainEvent, RunExecutionCause, allocate_event_id};

pub(super) fn is_slash_command(message: &Value) -> bool {
    is_slash_command_message(required(message, "role"), required(message, "text"))
}

pub(super) fn provider_failure(input: &ProviderFailureInput<'_>) -> Value {
    serde_json::to_value(make_provider_failure(input)).unwrap_or_default()
}

fn validation_failure(message: &str) -> Value {
    provider_failure(&ProviderFailureInput {
        class: Some(OrchestrationV2ProviderFailureClass::ValidationError),
        message: Some(message),
        ..ProviderFailureInput::default()
    })
}

pub(super) fn error_item(title: &str, failure: Value) -> Value {
    json!({ "type": "error", "title": title, "failure": failure })
}

/// The position after every item the run has.
pub(super) fn next_ordinal_of_run(turn_items: &[Value], run_id: &str) -> i64 {
    let ordinals = (turn_items.iter())
        .filter(|item| text(item, "runId") == Some(run_id))
        .map(|item| number(item, "ordinal"));
    ordinals.max().unwrap_or(0).max(0) + 1
}

/// The input of `settleRunBeforeStart`.
pub(super) struct SettleRunBeforeStart<'a> {
    pub(super) run: &'a Value,
    pub(super) root_node: &'a Value,
    pub(super) attempt: &'a Value,
    pub(super) turn_items: &'a [Value],
    pub(super) signal: &'a str,
    /// `completed` or `failed`.
    pub(super) status: &'a str,
    pub(super) now: &'a str,
    /// Whether the run did its work, so it also gets a `startedAt`.
    pub(super) started: bool,
    pub(super) provider_instance_id: &'a Value,
    pub(super) item_provider_thread_id: &'a Value,
    pub(super) item: Value,
    pub(super) provider_thread_update: Option<Value>,
}

/// Ends a run that never reached `running`. Nothing is written once something else took it over.
pub(super) async fn settle_run_before_start(
    services: &ProviderTurnStartServices,
    input: SettleRunBeforeStart<'_>,
) -> Result<(), Stop> {
    let SettleRunBeforeStart {
        run,
        root_node,
        attempt,
        status,
        now,
        ..
    } = input;
    let (run_id, node_id) = (required(run, "id"), required(root_node, "id"));
    let item = json!({
        "id": derive::run_signal_turn_item(run_id, input.signal),
        "threadId": run["threadId"],
        "runId": run_id,
        "nodeId": node_id,
        "providerThreadId": input.item_provider_thread_id,
        "providerTurnId": null,
        "nativeItemRef": null,
        "parentItemId": null,
        "ordinal": next_ordinal_of_run(input.turn_items, run_id),
        "status": status,
        "startedAt": now,
        "completedAt": now,
        "updatedAt": now,
    });
    let settled = |row: &Value| {
        let mut changes = json!({ "status": status });
        if input.started {
            changes["startedAt"] = json!(now);
        }
        changes["completedAt"] = json!(now);
        spread(row, changes)
    };
    let payloads = [
        ("turn-item.updated", Some(spread(&item, input.item))),
        ("run.updated", Some(settled(run))),
        ("run-attempt.updated", Some(settled(attempt))),
        ("node.updated", Some(settled(root_node))),
        ("provider-thread.updated", input.provider_thread_update),
    ];
    let events = (payloads.into_iter())
        .filter_map(|(event_type, payload)| {
            let event = RunDomainEvent {
                event_type,
                thread_id: required(run, "threadId"),
                run_id: Some(run_id),
                node_id: Some(node_id),
                driver: None,
                provider_instance_id: input.provider_instance_id,
                occurred_at: now,
                payload: payload?,
            };
            Some(event.with_id(allocate_event_id(run)))
        })
        .collect();
    let write = services.event_sink.write_if_run_current(write_if_starting(
        run,
        required(attempt, "id"),
        events,
    ));
    write.await?;
    Ok(())
}

/// A write that only lands while the run is still `starting` with this attempt.
pub(super) fn write_if_starting(
    run: &Value,
    attempt_id: &str,
    events: Vec<Value>,
) -> WriteIfRunCurrentInput {
    WriteIfRunCurrentInput {
        thread_id: required(run, "threadId").to_owned(),
        run_id: required(run, "id").to_owned(),
        active_attempt_id: attempt_id.to_owned(),
        expected_status: "starting".to_owned(),
        events,
        ..WriteIfRunCurrentInput::default()
    }
}

/// How a failed start shows on the thread.
pub(super) struct StartFailure<'a> {
    pub(super) signal: &'a str,
    pub(super) title: &'a str,
}

/// The attempt a start was for, which `failStartingRun` may settle.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct StartingRun {
    pub(super) attempt_id: Option<String>,
    pub(super) root_node_id: Option<String>,
}

/// One start of a run: its records as they were when the start began.
pub(super) struct Starting {
    pub(super) services: ProviderTurnStartServices,
    pub(super) input: ProviderTurnStartInput,
    pub(super) projection: TurnStartContext,
    pub(super) run: Value,
    pub(super) root_node: Value,
    pub(super) attempt: Value,
    pub(super) provider_thread: Value,
    pub(super) provider_session_id: String,
    pub(super) message: Value,
    pub(super) checkpoint_scope: Value,
    /// History other turns left for this one, without a side chat's.
    pub(super) handoffs: Vec<Value>,
    carried_side_chat_handoffs: Vec<Value>,
    pub(super) side_chat_handoff: Option<Value>,
    pub(super) native_fork_transfer: Option<Value>,
    pub(super) manual_resume: bool,
    /// The message of the run this one continues, when it never reached the provider.
    pub(super) unsent_resume_message: Option<Value>,
}

/// `isPendingForRun`: whether the run still has to deliver the handoff.
fn is_pending_for_run(
    projection: &ThreadRecords,
    run: &Value,
    handoff: &Value,
    any_provider_thread: bool,
) -> bool {
    if text(handoff, "status") != Some("ready") {
        return false;
    }
    let target_run_id = text(handoff, "targetRunId");
    if target_run_id == text(run, "id") {
        return true;
    }
    if !any_provider_thread && text(handoff, "toProviderThreadId") != text(run, "providerThreadId")
    {
        return false;
    }
    let Some(source) = find(&projection.runs, target_run_id) else {
        return false;
    };
    match text(source, "status") {
        // A settled delivery retires history of this thread: the session that took it holds it,
        // and a fresh session starts from a full summary of the thread. That summary lacks another
        // thread's history (a fork source, a merge-back).
        Some("failed" | "interrupted" | "cancelled") => {
            let from = list(handoff, "fromProviderThreadIds");
            let of_this_thread = || {
                !from.is_empty()
                    && (from.iter())
                        .all(|id| find(&projection.provider_threads, id.as_str()).is_some())
            };
            let delivery = text(&handoff["delivery"], "status");
            !(matches!(delivery, Some("injected" | "inline")) && of_this_thread())
        }
        // Slash command turns defer history to the next turn.
        Some("completed") => {
            handoff.get("delivery").is_none()
                && find(&projection.messages, text(source, "userMessageId"))
                    .is_some_and(is_slash_command)
        }
        _ => false,
    }
}

fn unsent_resume_message(projection: &ThreadRecords, run: &Value) -> Option<Value> {
    let owned = |row: &Value, key: &str| text(row, key).map(str::to_owned);
    let continuation = |run: &Value| OrchestrationV2Run {
        id: required(run, "id").to_owned(),
        manual_continuation_of_run_id: owned(run, "manualContinuationOfRunId"),
    };
    let records = OrchestrationV2ThreadProjection {
        runs: projection.runs.iter().map(continuation).collect(),
        attempts: (projection.attempts.iter())
            .map(|attempt| OrchestrationV2RunAttempt {
                id: required(attempt, "id").to_owned(),
                run_id: required(attempt, "runId").to_owned(),
                attempt_ordinal: number(attempt, "attemptOrdinal"),
                reason: required(attempt, "reason").to_owned(),
            })
            .collect(),
        provider_turns: (projection.provider_turns.iter())
            .map(|turn| OrchestrationV2ProviderTurn {
                run_attempt_id: owned(turn, "runAttemptId"),
                prompt_dropped: (!is_delivered_provider_turn(turn)).then_some(true),
            })
            .collect(),
    };
    let source = unsent_manual_continuation_source(Some(&continuation(run)), &records)?;
    let source = find(&projection.runs, Some(&source.id))?;
    find(&projection.messages, text(source, "userMessageId")).cloned()
}

impl Starting {
    /// Reads the run and its records. `None` when the run no longer waits to start. `starting` is
    /// set as soon as the run is known to be `starting`, so a later failure can still settle it.
    pub(super) async fn load(
        services: &ProviderTurnStartServices,
        input: &ProviderTurnStartInput,
        starting: &mut Option<StartingRun>,
    ) -> Result<Option<Self>, Stop> {
        let run_id = &input.run_id;
        let context = (services.projections).get_turn_start_context(&input.thread_id, run_id);
        let projection = context.await?;
        let records = &projection.records;
        let Some(run) = find(&records.runs, Some(run_id)).cloned() else {
            let cause = format!("Run {run_id} was not found.");
            return Err(ProviderTurnStartError::refused(run_id, cause).into());
        };
        if text(&run, "status") != Some("starting") {
            return Ok(None);
        }
        let owned = |key: &str| text(&run, key).map(str::to_owned);
        *starting = Some(StartingRun {
            attempt_id: owned("activeAttemptId"),
            root_node_id: owned("rootNodeId"),
        });
        // Older versions also stored subagent replies as history handoffs. Their queued completion
        // messages carry the results without a history budget.
        let subagent_result_transfers: HashSet<&str> = (records.context_transfers.iter())
            .filter(|transfer| text(transfer, "type") == Some("subagent_result"))
            .filter_map(|transfer| text(transfer, "id"))
            .collect();
        let is_side_chat = records.thread["lineage"]["sideChat"] == true;
        let is_side_chat_handoff =
            |handoff: &Value| is_side_chat && is_side_chat_context_handoff(handoff);
        let handoffs = (records.context_handoffs.iter())
            .filter(|handoff| {
                !is_side_chat_handoff(handoff)
                    && text(handoff, "transferId")
                        .is_none_or(|id| !subagent_result_transfers.contains(id))
                    && is_pending_for_run(records, &run, handoff, false)
            })
            .cloned()
            .collect();
        // Carried forward until a provider turn accepts them, also after a provider switch. A
        // fresh session starts without them, and an unscheduled fresh run retires them. A
        // schedule's fresh run is a side conversation, so the thread's next turn still gets them.
        let carried_side_chat_handoffs: Vec<Value> = (records.context_handoffs.iter())
            .filter(|handoff| {
                is_side_chat_handoff(handoff)
                    && handoff.get("delivery").is_none()
                    && is_pending_for_run(records, &run, handoff, true)
            })
            .cloned()
            .collect();
        let side_chat_handoff = (carried_side_chat_handoffs.first())
            .filter(|_| run["freshContext"] != true)
            .cloned();
        let native_fork_transfer = (records.context_transfers.iter())
            .find(|transfer| {
                text(transfer, "type") == Some("fork")
                    && text(transfer, "targetThreadId") == Some(&input.thread_id)
                    && text(transfer, "targetRunId") == Some(run_id)
                    && text(transfer, "status") == Some("pending")
                    && transfer["resolution"].is_null()
            })
            .cloned();
        let row = |rows: &[Value], key: &str| find(rows, text(&run, key)).cloned();
        let root_node = row(&records.nodes, "rootNodeId");
        let checkpoint_scope = root_node.as_ref().and_then(|node| {
            find(&records.checkpoint_scopes, text(node, "checkpointScopeId")).cloned()
        });
        let provider_thread = row(&records.provider_threads, "providerThreadId");
        let provider_session_id = (provider_thread.as_ref())
            .and_then(|thread| text(thread, "providerSessionId"))
            .map(str::to_owned);
        let (
            Some(root_node),
            Some(attempt),
            Some(provider_thread),
            Some(provider_session_id),
            Some(message),
            Some(checkpoint_scope),
        ) = (
            root_node,
            row(&records.attempts, "activeAttemptId"),
            provider_thread,
            provider_session_id,
            row(&records.messages, "userMessageId"),
            checkpoint_scope,
        )
        else {
            let cause = format!("Run {run_id} is missing its execution projection state.");
            return Err(ProviderTurnStartError::refused(run_id, cause).into());
        };
        let manual_resume = run.get("manualContinuationOfRunId").is_some()
            && text(&attempt, "reason") != Some("steering_restart");
        let unsent_resume_message =
            (manual_resume.then(|| unsent_resume_message(records, &run))).flatten();
        Ok(Some(Self {
            services: services.clone(),
            input: input.clone(),
            run,
            root_node,
            attempt,
            provider_thread,
            provider_session_id,
            message,
            checkpoint_scope,
            handoffs,
            carried_side_chat_handoffs,
            side_chat_handoff,
            native_fork_transfer,
            manual_resume,
            unsent_resume_message,
            projection,
        }))
    }

    pub(super) fn now(&self) -> String {
        format_iso_millis((self.services.now)())
    }

    pub(super) fn records(&self) -> &ThreadRecords {
        &self.projection.records
    }

    pub(super) fn thread_id(&self) -> &str {
        required(&self.projection.records.thread, "id")
    }

    pub(super) fn run_id(&self) -> &str {
        &self.input.run_id
    }

    pub(super) fn run_ordinal(&self) -> i64 {
        number(&self.run, "ordinal")
    }

    pub(super) fn attempt_id(&self) -> &str {
        required(&self.attempt, "id")
    }

    pub(super) fn provider_thread_id(&self) -> &str {
        required(&self.provider_thread, "id")
    }

    /// `providerMessage`: the message this turn sends.
    pub(super) fn provider_message(&self) -> &Value {
        self.unsent_resume_message.as_ref().unwrap_or(&self.message)
    }

    /// The message's text with the composer context it refers to.
    pub(super) fn provider_message_text(&self) -> String {
        let message = self.provider_message();
        (self.services.project_composer_context_for_provider)(
            required(message, "text"),
            list(&message["context"], "records"),
        )
    }

    /// An event of the run, without its node.
    pub(super) fn event(&self, event_type: &str, occurred_at: &str, payload: Value) -> Value {
        let event = RunDomainEvent {
            event_type,
            thread_id: self.thread_id(),
            run_id: Some(self.run_id()),
            node_id: None,
            driver: None,
            provider_instance_id: &self.run["providerInstanceId"],
            occurred_at,
            payload,
        };
        event.with_id(allocate_event_id(&self.run))
    }

    /// An event of the run's root node.
    pub(super) fn node_event(&self, event_type: &str, occurred_at: &str, payload: Value) -> Value {
        let event = self.event(event_type, occurred_at, payload);
        spread(&event, json!({ "nodeId": self.root_node["id"] }))
    }

    /// Whether the events were written: not once the run left `starting` or got another attempt.
    pub(super) async fn write_if_starting(&self, events: Vec<Value>) -> Result<bool, Stop> {
        let input = write_if_starting(&self.run, self.attempt_id(), events);
        let written = self.services.event_sink.write_if_run_current(input).await?;
        Ok(written.committed)
    }

    pub(super) async fn settle(&self, signal: &str, item: Value) -> Result<(), Stop> {
        let settle = SettleRunBeforeStart {
            run: &self.run,
            root_node: &self.root_node,
            attempt: &self.attempt,
            turn_items: &self.records().turn_items,
            signal,
            status: "failed",
            now: &self.now(),
            started: false,
            provider_instance_id: &self.run["providerInstanceId"],
            item_provider_thread_id: &self.provider_thread["id"],
            item,
            provider_thread_update: None,
        };
        settle_run_before_start(&self.services, settle).await
    }

    /// Fails the run with a message for the person who sent it.
    pub(super) async fn settle_refused(
        &self,
        signal: &str,
        title: &str,
        message: &str,
    ) -> Result<(), Stop> {
        let item = error_item(title, validation_failure(message));
        self.settle(signal, item).await
    }

    /// `settleStartFailure`. Without `message`, the failure's own texts tell what went wrong.
    pub(super) async fn settle_start_failure(
        &self,
        failed: StartFailure<'_>,
        error: &RunExecutionCause,
        message: Option<&str>,
    ) -> Result<(), Stop> {
        let RunExecutionCause(cause) = error;
        let shown = message.map_or_else(|| start_failure_message(cause), str::to_owned);
        let failure = provider_failure(&ProviderFailureInput {
            cause: Some(cause),
            message: Some(&shown),
            class: Some(OrchestrationV2ProviderFailureClass::ProviderError),
            ..ProviderFailureInput::default()
        });
        self.settle(failed.signal, error_item(failed.title, failure))
            .await
    }

    /// Fails this attempt when the effect worker calls again, or else the run.
    pub(super) async fn retry_or_settle(
        &self,
        failed: StartFailure<'_>,
        error: RunExecutionCause,
    ) -> Result<(), Stop> {
        if self.input.will_retry {
            return Err(Stop::Failed(error));
        }
        self.settle_start_failure(failed, &error, None).await
    }

    /// An unscheduled fresh run starts without the side chat's notes, for good. `false` when the
    /// run is no longer this start's.
    pub(super) async fn retire_side_chat_handoffs(&self) -> Result<bool, Stop> {
        if self.carried_side_chat_handoffs.is_empty()
            || self.run["freshContext"] != true
            || is_scheduled_fresh_run(&self.run, &self.records().turn_items)
        {
            return Ok(true);
        }
        let now = self.now();
        let retired = (self.carried_side_chat_handoffs.iter())
            .map(|handoff| {
                let superseded = json!({ "status": "superseded", "updatedAt": now });
                self.event("context-handoff.updated", &now, spread(handoff, superseded))
            })
            .collect();
        self.write_if_starting(retired).await
    }

    /// Ends a run whose message needs no provider turn: one that is too long, a compaction of an
    /// empty thread, or an account command.
    pub(super) async fn settle_without_turn(&self) -> Result<bool, Stop> {
        let message = self.provider_message();
        let sent = required(message, "text");
        let expanded = expand_assistant_citations_for_provider(sent);
        let limit = PROVIDER_SEND_TURN_MAX_INPUT_CHARS;
        if expanded.encode_utf16().count() as u64 > limit {
            let limit = en_us_integer(limit);
            let shown = format!(
                "Message exceeds {limit} characters after expanding quotes. Shorten it and try again."
            );
            (self.settle_refused("expanded-input-too-long", "Message is too long", &shown)).await?;
            return Ok(true);
        }
        if !list(message, "attachments").is_empty() || !js_trim_start(sent).starts_with('/') {
            return Ok(false);
        }
        let native_thread = self.last_native_thread();
        let instance_id = (native_thread.unwrap_or(&self.run)).get("providerInstanceId");
        let instance_id = instance_id.unwrap_or(&Value::Null);
        let is_empty_compaction =
            js_trim(sent).to_lowercase() == "/compact" && !self.projection.has_conversation;
        let (signal, status, item) = if is_empty_compaction {
            let shown = "Start a conversation before compacting this thread.";
            let item = error_item("Cannot compact an empty thread", validation_failure(shown));
            ("empty-compaction", "failed", item)
        } else {
            let command = TryHandlePromptCommandInput {
                instance_id: instance_id.as_str().unwrap_or_default().to_owned(),
                text: self.provider_message_text(),
                has_attachments: false,
                // A scheduled delivery keeps its task author's createdBy.
                sent_by_person: text(message, "createdBy") == Some("user")
                    && message.get("scheduledTaskId").is_none(),
            };
            let handled = self
                .services
                .provider_auth
                .try_handle_prompt_command(command);
            match handled.await {
                Ok(false) => return Ok(false),
                Ok(true) => {
                    let item = json!({
                        "type": "command_execution",
                        "title": "Provider signed out",
                        "input": js_trim(sent),
                        "output": "Provider signed out",
                        "exitCode": 0,
                    });
                    ("provider-sign-out", "completed", item)
                }
                Err(detail) => {
                    let failure = provider_failure(&ProviderFailureInput {
                        class: Some(OrchestrationV2ProviderFailureClass::PermissionError),
                        message: Some(&detail),
                        ..ProviderFailureInput::default()
                    });
                    let item = error_item("Provider sign-out failed", failure);
                    ("provider-sign-out", "failed", item)
                }
            }
        };
        let now = self.now();
        let thread = &self.provider_thread;
        let thread_status = if text(thread, "status") == Some("error") {
            "error"
        } else if thread["nativeThreadRef"].is_null() {
            "not_loaded"
        } else {
            "idle"
        };
        let settle = SettleRunBeforeStart {
            run: &self.run,
            root_node: &self.root_node,
            attempt: &self.attempt,
            turn_items: &self.records().turn_items,
            signal,
            status,
            now: &now,
            started: true,
            provider_instance_id: instance_id,
            item_provider_thread_id: &native_thread.unwrap_or(thread)["id"],
            item,
            provider_thread_update: Some(spread(
                thread,
                json!({ "status": thread_status, "updatedAt": now }),
            )),
        };
        settle_run_before_start(&self.services, settle).await?;
        Ok(true)
    }

    /// The thread's last native conversation. Preparation may select a new provider; account
    /// commands still target the last native session.
    fn last_native_thread(&self) -> Option<&Value> {
        let records = self.records();
        let native_threads: HashMap<&str, &Value> = by_id(&records.provider_threads)
            .into_iter()
            .filter(|(_, thread)| {
                thread["ownerNodeId"].is_null() && !thread["nativeThreadRef"].is_null()
            })
            .collect();
        let previous_native_run = (records.runs.iter())
            .filter(|run| {
                number(run, "ordinal") < self.run_ordinal()
                    && text(run, "providerThreadId")
                        .is_some_and(|id| native_threads.contains_key(id))
            })
            .max_by_key(|run| number(run, "ordinal"));
        let thread_id = previous_native_run
            .and_then(|run| text(run, "providerThreadId"))
            .or_else(|| text(&records.thread, "activeProviderThreadId"))
            .unwrap_or_else(|| self.provider_thread_id());
        native_threads.get(thread_id).copied()
    }

    /// Puts a missing worktree back, for a caller that holds the workspace lease.
    pub(super) async fn restore_workspace(&self) -> Result<Workspace, Stop> {
        let thread = &self.records().thread;
        let worktrees = &self.services.worktrees;
        let recreated = settled(worktrees.restore_missing_worktree(thread).await)?;
        let recreated = match recreated {
            Ok(recreated) => recreated,
            Err(error) if self.input.will_retry => return Err(Stop::Failed(error)),
            Err(error) => {
                let failed = StartFailure {
                    signal: "worktree-recreate-failure",
                    title: "Couldn't recreate thread workspace",
                };
                (self.settle_start_failure(failed, &error, text(&error.0, "message"))).await?;
                return Ok(Workspace::Settled);
            }
        };
        let recreated_before_dispatch = worktrees
            .take_recreated(self.thread_id())
            .filter(|earlier| Some(&*earlier.worktree_path) == text(thread, "worktreePath"));
        Ok(match recreated.or(recreated_before_dispatch) {
            Some(recreated) => Workspace::NeedsSetup(recreated),
            None => Workspace::Ready,
        })
    }

    /// Runs the project's setup script in a recreated worktree. Opening the setup terminal takes
    /// its own workspace lease, so this must not run under one. `false` when the run was settled.
    pub(super) async fn set_up_worktree(&self, recreated: RecreatedWorktree) -> Result<bool, Stop> {
        let Err(error) = settled(self.run_setup_script(recreated).await)? else {
            return Ok(true);
        };
        let failed = StartFailure {
            signal: "worktree-setup-failure",
            title: "Couldn't set up restored workspace",
        };
        (self.settle_start_failure(failed, &error, text(&error.0, "message"))).await?;
        Ok(false)
    }

    async fn run_setup_script(&self, recreated: RecreatedWorktree) -> Result<(), Stop> {
        let RecreatedWorktree {
            project,
            worktree_path,
        } = recreated;
        let setup = self
            .services
            .setup_scripts
            .run_for_thread(SetupScriptInput {
                thread_id: self.thread_id().to_owned(),
                project_id: required(&project, "id").to_owned(),
                project_cwd: required(&project, "workspaceRoot").to_owned(),
                worktree_path: worktree_path.clone(),
                project,
            });
        let Some(setup) = setup.await? else {
            return Ok(());
        };
        if setup.r#async {
            tokio::spawn(setup.completion);
            return Ok(());
        }
        match setup.completion.await.exit_code {
            Some(0) => Ok(()),
            exit_code => Err(WorktreeSetupScriptFailedError {
                worktree_path,
                exit_code,
            }
            .into()),
        }
    }
}

/// What a start finds in the thread's folder.
pub(super) enum Workspace {
    Ready,
    /// The worktree was missing. Its setup script runs first, then the start begins anew.
    NeedsSetup(RecreatedWorktree),
    /// It could not be put back, and the run failed.
    Settled,
}

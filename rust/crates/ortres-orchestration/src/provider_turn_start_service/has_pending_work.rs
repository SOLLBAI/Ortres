//! Loads the native thread a turn runs on: it resumes the one the conversation had, or moves the
//! conversation to a fresh one with a summary when that one cannot go on.

use std::collections::HashSet;
use std::sync::Arc;

use ortres_provider::codex_failure::classify_codex_managed_error;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_core::server_id_allocator::derive;
use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2HasPendingBackgroundWorkForThreadOptions, ProviderAdapterV2ResumeThreadInput,
};
use ortres_provider::provider_failure::{
    CONTEXT_HANDOFF_BACKGROUND_WORK_MESSAGE, CONTEXT_HANDOFF_BUDGET_MESSAGE,
};
use serde_json::{Value, json};

use super::deliver::StartFailure;
use super::legacy_input_run_ids::{HandoffContext, Loading, RecoveryHandoff};
use super::{Stop, native_session_misses_kept_turns, outcome_unknown, settled};
use crate::context_handoff_delivery::{
    ContextHandoffBudget, DeliverContextHandoffsError, DeliverContextHandoffsInput,
    deliver_context_handoffs,
};
use crate::orchestrator::closure::required;
use crate::orchestrator::helpers::{find, is_delivered_provider_turn, number, spread, text};
use crate::provider_session_manager::ForgetLoadedProviderThreadInput;
use crate::run_execution_service::RunExecutionCause;

const INVALID_ENCRYPTED_CONTENT: &str = "invalid_encrypted_content";

/// Whether `failure` comes back on every turn that sends this history again.
fn rejects_history(driver: &str, failure: &Value) -> bool {
    // A tool's output can leave a NUL in the history, which model APIs refuse.
    if text(failure, "message").is_some_and(|message| message.contains("U+0000")) {
        return true;
    }
    driver == "codex"
        && (text(failure, "code") == Some(INVALID_ENCRYPTED_CONTENT)
            || classify_codex_managed_error(&failure["message"])
                .is_some_and(|error| error.code == INVALID_ENCRYPTED_CONTENT))
}

/// The delivery's own failure as a cause. The error is what one of its callbacks failed with.
pub(super) fn delivery_cause<E>(
    error: DeliverContextHandoffsError<E>,
) -> Result<RunExecutionCause, E> {
    let (tag, message) = match error {
        DeliverContextHandoffsError::Callback(error) => return Err(error),
        DeliverContextHandoffsError::Budget => (
            "ContextHandoffBudgetError",
            CONTEXT_HANDOFF_BUDGET_MESSAGE.to_owned(),
        ),
        DeliverContextHandoffsError::Uncertain(error) => {
            ("ContextHandoffDeliveryUncertainError", error.to_string())
        }
    };
    Ok(RunExecutionCause(
        json!({ "_tag": tag, "message": message }),
    ))
}

/// Whether the budget of `context` holds these handoffs.
async fn fits(
    context: &Arc<HandoffContext>,
    handoffs: &[Value],
    provider_thread: &Value,
    defer_inline: bool,
) -> Result<bool, Stop> {
    let delivery = deliver_context_handoffs(DeliverContextHandoffsInput {
        handoffs,
        provider_thread,
        budget: ContextHandoffBudget::Effect(context.budget()),
        defer_inline,
        already_delivered_item_ids: &context.delivered_item_ids,
        inject: None,
        persist: Arc::new(|_| Box::pin(async { Ok(()) })),
    });
    match delivery.await {
        Ok(_) => Ok(true),
        Err(DeliverContextHandoffsError::Budget) => Ok(false),
        Err(error) => Err(delivery_cause(error).unwrap_or_else(|cause| cause).into()),
    }
}

impl Loading {
    /// The provider thread this turn runs on. `None` when the run was settled, or is no longer
    /// this start's.
    pub(super) async fn load_provider_thread(&mut self) -> Result<Option<Value>, Stop> {
        if let Some(transfer) = self.starting.native_fork_transfer.clone() {
            return self.load_native_fork(&transfer).await;
        }
        let provider_thread = self.starting.provider_thread.clone();
        if provider_thread["nativeThreadRef"].is_null() {
            // Pass the stored provider row for adoption; adapter-minted duplicates make
            // activeProviderThreadId flap.
            let input = self.ensure_thread_input(provider_thread, false);
            let ensured = self.opened.session.ensure_thread(input).await;
            return self.load_from_provider(settled(ensured)?).await;
        }
        self.resume_or_recover(&provider_thread).await
    }

    fn turn_start_error(&self, cause: Value) -> RunExecutionCause {
        ProviderAdapterV2Error::TurnStart {
            driver: self.opened.session.driver().to_owned(),
            thread_id: self.starting.thread_id().to_owned(),
            provider_thread_id: self.starting.provider_thread_id().to_owned(),
            run_id: self.starting.run_id().to_owned(),
            cause: Some(Box::new(cause)),
            refused_before_prompt: None,
        }
        .into()
    }

    /// Whether the provider rejected the history of the last turn on this native thread. The
    /// native resume RPC can succeed while persisted input still rejects every turn.
    async fn rejected_history(&self) -> Result<bool, Stop> {
        let starting = &self.starting;
        let records = starting.records();
        let provider_thread_id = starting.provider_thread_id();
        let native_id = starting.provider_thread["nativeThreadRef"].get("nativeId");
        let accepted_attempt_ids: HashSet<&str> = (records.provider_turns.iter())
            .filter(|turn| is_delivered_provider_turn(turn))
            .filter_map(|turn| text(turn, "runAttemptId"))
            .collect();
        let previous = records.runs.iter().rfind(|source| {
            text(source, "providerThreadId") == Some(provider_thread_id)
                && number(source, "ordinal") < starting.run_ordinal()
                && text(source, "activeAttemptId")
                    .is_some_and(|id| accepted_attempt_ids.contains(id))
        });
        let Some(previous) = previous.filter(|previous| {
            matches!(
                text(previous, "status"),
                Some("failed" | "interrupted" | "cancelled")
            )
        }) else {
            return Ok(false);
        };
        let Some(attempt) = find(&records.attempts, text(previous, "activeAttemptId")) else {
            return Ok(false);
        };
        let ran_elsewhere = match attempt.get("nativeThreadId") {
            Some(id) => Some(id) != native_id,
            None => records.context_handoffs.iter().any(|handoff| {
                text(handoff, "toProviderThreadId") == Some(provider_thread_id)
                    && text(handoff, "strategy") == Some("full_thread_summary")
                    && handoff["delivery"].get("nativeThreadId") == native_id
                    && number(&handoff["coveredRunOrdinals"], "to") >= number(previous, "ordinal")
            }),
        };
        if ran_elsewhere {
            return Ok(false);
        }
        let previous_id = vec![required(previous, "id").to_owned()];
        let history = (starting.services.projections)
            .get_turn_start_history(&starting.input.thread_id, Some(previous_id))
            .await?;
        Ok(history.iter().any(|item| {
            text(item, "type") == Some("error")
                && item["nodeId"] == previous["rootNodeId"]
                && rejects_history(self.opened.session.driver(), &item["failure"])
        }))
    }

    /// A fresh session would orphan background work still running on the native thread.
    async fn has_pending_work(&self, provider_thread: &Value) -> bool {
        let session = &self.opened.session;
        let options = ProviderAdapterV2HasPendingBackgroundWorkForThreadOptions {
            include_subagents: Some(true),
        };
        let pending = session
            .has_pending_background_work_for_thread(provider_thread.clone(), Some(options))
            .or_else(|| session.has_pending_background_work());
        match pending {
            Some(pending) => pending.await,
            None => false,
        }
    }

    async fn fail_for_pending_work(&self) -> Result<Option<Value>, Stop> {
        let error = self.turn_start_error(json!({
            "_tag": "ContextHandoffBackgroundWorkError",
            "message": CONTEXT_HANDOFF_BACKGROUND_WORK_MESSAGE,
        }));
        self.load_from_provider(Err(error)).await
    }

    /// Dispatch prepares no import handoff for a session import: its history is in the native
    /// session.
    fn imported_native_session(&self) -> bool {
        let records = self.starting.records();
        let provider_thread_id = Some(self.starting.provider_thread_id());
        text(&records.thread, "historyOrigin") == Some("v1_import")
            && !records.provider_turns.iter().any(|turn| {
                text(turn, "providerThreadId") == provider_thread_id
                    && is_delivered_provider_turn(turn)
            })
            && !records.context_handoffs.iter().any(|handoff| {
                text(handoff, "toProviderThreadId") == provider_thread_id
                    && text(handoff, "strategy") == Some("manual_context")
            })
    }

    /// Whether the resumed thread has room for what it still has to be told. Without room there, it
    /// stays the one to run on when a fresh one would have none either.
    async fn can_run_on(&mut self, resumed: &Value) -> Result<bool, Stop> {
        let context = self.handoff_context_for_thread(resumed)?;
        let retry_handoff = self.prepare_retry_handoff(&context).await?;
        let mut handoffs = self.starting.handoffs.clone();
        handoffs.extend(retry_handoff.handoffs.iter().cloned());
        let resumed_row = spread(resumed, json!({ "id": self.starting.provider_thread_id() }));
        let slash_command = self.prompt.slash_command;
        if !fits(&context, &handoffs, &resumed_row, slash_command).await? {
            let fresh_thread = spread(resumed, json!({ "nativeThreadRef": null }));
            let fresh_context = self.handoff_context_for_thread(&fresh_thread)?;
            let RecoveryHandoff { handoff, .. } = self.recovery_handoff().await?;
            let handoffs = self.with_recovery_handoff(&handoff);
            if fits(&fresh_context, &handoffs, &fresh_thread, false).await? {
                return Ok(false);
            }
        }
        self.resumed = Some((context, retry_handoff));
        Ok(true)
    }

    async fn resume_or_recover(&mut self, provider_thread: &Value) -> Result<Option<Value>, Stop> {
        let starting = &self.starting;
        let records = starting.records();
        let session = Arc::clone(&self.opened.session);
        let native_id = provider_thread["nativeThreadRef"].get("nativeId");
        let uncertain_delivery = records.context_handoffs.iter().any(|handoff| {
            let delivery = &handoff["delivery"];
            text(handoff, "toProviderThreadId") == Some(starting.provider_thread_id())
                && delivery.get("nativeThreadId") == native_id
                && text(delivery, "status") == Some("pending")
        });
        let rejected_history = self.rejected_history().await?;
        if rejected_history && self.has_pending_work(provider_thread).await {
            return self.fail_for_pending_work().await;
        }
        // A provider that cannot truncate rolls back into a fresh native session holding none of
        // the kept turns.
        let checkpointing = &session.provider_session()["capabilities"]["checkpointing"];
        let native_session_lacks_kept_turns = checkpointing["providerCanRollbackConversation"]
            != true
            && native_session_misses_kept_turns(
                &starting.projection,
                provider_thread,
                &starting.run,
            );
        let unusable = if uncertain_delivery {
            Some((
                "uncertain_history_delivery",
                "Uncertain native history injection",
            ))
        } else if native_session_lacks_kept_turns {
            Some((
                "native_session_lacks_kept_turns",
                "Native session holds none of the kept conversation",
            ))
        } else if rejected_history {
            Some(("rejected_native_history", "Rejected native history"))
        } else {
            None
        };
        let resumed = match unusable {
            Some((_, cause)) => Err(self.turn_start_error(json!(cause))),
            None => {
                let resume = session.resume_thread(ProviderAdapterV2ResumeThreadInput {
                    provider_thread: provider_thread.clone(),
                    thread_id: Some(starting.thread_id().to_owned()),
                    model_selection: Some(self.opened.model_selection.clone()),
                    runtime_policy: Some(self.opened.runtime_policy.clone()),
                    imported_native_session: Some(self.imported_native_session()),
                });
                settled(resume.await)?
            }
        };
        if let Ok(resumed) = &resumed {
            if self.can_run_on(resumed).await? {
                return Ok(Some(resumed.clone()));
            }
            if self.has_pending_work(resumed).await {
                return self.fail_for_pending_work().await;
            }
        }
        if !self.is_still_starting().await? {
            return Ok(None);
        }
        let failure = resumed.err();
        let error_tag = match &failure {
            Some(RunExecutionCause(failure)) => text(failure, "_tag"),
            None => Some("ContextHandoffBudgetError"),
        };
        // Another client is still writing to the native thread, or the provider may have resumed
        // it without answering. A fresh session would split the conversation.
        if let Some(failure) = &failure
            && (error_tag == Some("ProviderAdapterThreadInUseError") || outcome_unknown(&failure.0))
        {
            return self.load_from_provider(Err(failure.clone())).await;
        }
        tracing::warn!(
            driver = session.driver(),
            provider_thread_id = self.starting.provider_thread_id(),
            run_id = self.starting.run_id(),
            reason = match unusable {
                Some((reason, _)) => reason,
                None if failure.is_some() => "resume_failed",
                None => "handoff_budget_exhausted",
            },
            error_tag,
            "Recovering provider context in a fresh native session"
        );
        // A fresh session that never loaded the broken history needs no replacement.
        let force_new = !(self.opened.opens_fresh_session && failure.is_some());
        self.recover_in_fresh_session(provider_thread, force_new)
            .await
    }

    async fn recover_in_fresh_session(
        &mut self,
        provider_thread: &Value,
        force_new_native_thread: bool,
    ) -> Result<Option<Value>, Stop> {
        // Clear the native ref to force a fresh session while preserving row identity.
        let cleared = spread(provider_thread, json!({ "nativeThreadRef": null }));
        let input = self.ensure_thread_input(cleared, force_new_native_thread);
        let ensured = self.opened.session.ensure_thread(input).await;
        let Some(replacement) = self.load_from_provider(settled(ensured)?).await? else {
            return Ok(None);
        };
        let (native, replaced) = (
            &replacement["nativeThreadRef"],
            &provider_thread["nativeThreadRef"],
        );
        if text(native, "nativeId").is_some()
            && native["nativeId"] == replaced["nativeId"]
            && native["driver"] == replaced["driver"]
        {
            self.settle_reused_session(replacement).await?;
            return Ok(None);
        }
        let recovery = self.recovery_handoff().await?;
        let recovery_turn_item = self.recovery_turn_item(&recovery).await?;
        let RecoveryHandoff {
            handoff,
            transfer_id,
            created_at,
        } = recovery;
        let starting = &self.starting;
        let thread_id = starting.thread_id();
        let transfer = json!({
            "id": transfer_id,
            "type": "provider_handoff",
            "sourceThreadId": thread_id,
            "targetThreadId": thread_id,
            "sourcePoint": { "threadId": thread_id },
            "basePoint": null,
            "sourceProviderInstanceId": provider_thread["providerInstanceId"],
            "targetProviderInstanceId": starting.run["providerInstanceId"],
            "targetRunId": starting.run_id(),
            "status": "resolved_portable",
            "resolution": { "strategy": "portable_context", "contextHandoffId": handoff["id"] },
            "createdBy": "system",
            "error": null,
            "createdAt": created_at,
            "updatedAt": created_at,
            "consumedAt": null,
        });
        let events = vec![
            starting.event("context-handoff.updated", &created_at, handoff.clone()),
            starting.event("context-transfer.updated", &created_at, transfer),
        ];
        if !starting.write_if_starting(events).await? {
            return Ok(None);
        }
        self.effective_handoffs = self.with_recovery_handoff(&handoff);
        self.fell_back(recovery_turn_item);
        Ok(Some(replacement))
    }

    /// Never retried. Forgets the load first, or the next turn would skip resume and start on the
    /// reused session without this error or the recovery handoff.
    async fn settle_reused_session(&self, replacement: Value) -> Result<(), Stop> {
        let session = &self.opened.session;
        let forget = ForgetLoadedProviderThreadInput {
            provider_session_id: session.provider_session_id().to_owned(),
            thread_id: self.starting.thread_id().to_owned(),
            provider_thread: replacement,
            model_selection: self.opened.model_selection.clone(),
            runtime_policy: self.opened.runtime_policy.clone(),
        };
        (self.starting.services.provider_sessions).forget_loaded_provider_thread(forget);
        let error = ProviderAdapterV2Error::Protocol {
            driver: session.driver().to_owned(),
            detail: "the provider returned its existing session when asked for a fresh one, so the conversation context could not be moved to a new session".to_owned(),
            reason: None,
            payload: None,
            cause: None,
        };
        let failed = StartFailure {
            signal: "provider-thread-load-failure",
            title: "Provider turn failed to start",
        };
        self.starting
            .settle_start_failure(failed, &error.into(), None)
            .await
    }

    async fn recovery_turn_item(&self, recovery: &RecoveryHandoff) -> Result<Value, Stop> {
        let starting = &self.starting;
        let RecoveryHandoff {
            handoff,
            created_at,
            ..
        } = recovery;
        let (thread_id, run_id) = (starting.thread_id(), starting.run_id());
        let previous_run = starting.records().runs.iter().rfind(|candidate| {
            text(candidate, "providerThreadId") == Some(starting.provider_thread_id())
                && number(candidate, "ordinal") < starting.run_ordinal()
                && !candidate["startedAt"].is_null()
        });
        let from_model_selections: Vec<&Value> = previous_run
            .map(|run| &run["modelSelection"])
            .into_iter()
            .collect();
        // Stable per run so a retried start reuses the reserved run-start position.
        let id = derive::run_signal_turn_item(run_id, "resume-fallback-handoff");
        // The summary is delivered ahead of this run's own handoffs and message.
        let ordinal = (starting.services.turn_item_positions)
            .allocate_at_run_start(thread_id, &id, run_id, starting.run_ordinal())
            .await?;
        Ok(json!({
            "id": id,
            "threadId": thread_id,
            "runId": run_id,
            "nodeId": starting.root_node["id"],
            "providerThreadId": starting.provider_thread_id(),
            "providerTurnId": null,
            "nativeItemRef": null,
            "parentItemId": null,
            "ordinal": ordinal,
            "status": "completed",
            "title": "Recovered context",
            "startedAt": created_at,
            "completedAt": created_at,
            "updatedAt": created_at,
            "type": "handoff",
            "contextHandoffId": handoff["id"],
            "fromProviderThreadIds": handoff["fromProviderThreadIds"],
            "toProviderThreadId": handoff["toProviderThreadId"],
            "fromProviderInstanceIds": [starting.provider_thread["providerInstanceId"]],
            "toProviderInstanceId": starting.run["providerInstanceId"],
            "fromModelSelections": from_model_selections,
            "toModel": starting.run["modelSelection"]["model"],
            "strategy": handoff["strategy"],
            "summary": handoff["summaryText"],
        }))
    }
}

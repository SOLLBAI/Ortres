//! What a native thread already holds, what fits beside it, and the handoffs that move history it
//! lacks into it.

use std::collections::HashSet;
use std::sync::Arc;

use futures::future::BoxFuture;
use ortres_provider::adapter_event::OrchestrationV2ProviderFailureClass;
use ortres_provider::provider_adapter_input::ProviderAdapterV2EnsureThreadInput;
use ortres_provider::provider_core::server_id_allocator::{allocate, derive};
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2ForkThreadInput;
use ortres_provider::provider_failure_text::{ProviderFailureInput, make_provider_failure};
use ortres_provider::server_handoff_budget::{
    attachment_token_allowance, context_usage_for_handoff, estimate_text_tokens, handoff_budget,
    historical_message, latest_native_context_usage,
};
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::{Value, json};
use tokio::sync::OnceCell;

use super::deliver::{StartFailure, Starting, is_slash_command, next_ordinal_of_run};
use super::inputs::{HandoffRecords, ProviderTurnStartProjections};
use super::select_inherited_background_items::{Opened, Prompt, decode};
use super::{ProviderTurnStartError, Stop, by_id, outcome_unknown, settled, start_failure_message};
use crate::command_policy::can_fork_busy_source_natively;
use crate::context_boundary::context_boundary_ordinal;
use crate::context_handoff_service::{
    CoveredRunOrdinals, ForkHistorySource, PrepareProviderHandoffInput, ProviderHandoffStrategy,
    read_fork_history_items, read_inherited_handoff_items, visible_delta_run_ordinals,
};
use crate::event_sink::write_effect::WriteWithEffectsInput;
use crate::orchestrator::closure::required;
use crate::orchestrator::helpers::{
    find, is_delivered_provider_turn, latest_provider_turn_for_attempt, list, number, spread, text,
};
use crate::orchestrator::policy_views::{
    is_active_run, model_selections_equal, policy_capabilities,
};
use crate::run_execution_service::RunExecutionCause;

/// What a native thread holds of the conversation, and the room a turn on it has for more. Kept
/// until the turn's prompt is out, so it holds ids and no history.
pub(super) struct HandoffContext {
    pub(super) same_native_thread: bool,
    pub(super) handoff_usage: Option<Value>,
    pub(super) delivered_item_ids: HashSet<String>,
    covered_item_ids: HashSet<String>,
    /// The run ids of attempts the provider accepted, and whether the attempt names its thread.
    accepted_attempts: Vec<(String, bool)>,
    native_input_run_ids: HashSet<String>,
    legacy_input_run_ids: HashSet<String>,
    legacy_recovered_run_ids: HashSet<String>,
    /// Earlier runs whose message the provider never got: their ids and ordinals.
    missed_runs: Vec<(String, i64)>,
    projections: Arc<dyn ProviderTurnStartProjections>,
    thread_id: String,
    run_id: String,
    provider_thread_id: String,
    /// The input of `handoffBudget`, without `nativeContextEstimate`.
    budget_input: Value,
    budget: OnceCell<i64>,
}

impl HandoffContext {
    /// `nativeThreadHasTurns`
    pub(super) fn native_thread_has_turns(&self) -> bool {
        !self.native_input_run_ids.is_empty()
            || (!self.legacy_input_run_ids.is_empty()
                && self.same_native_thread
                && !self.accepted_attempts.iter().any(|(_, is_named)| *is_named))
    }

    /// The tokens that history may take, worked out once.
    pub(super) fn budget(self: &Arc<Self>) -> BoxFuture<'static, Result<i64, RunExecutionCause>> {
        let context = Arc::clone(self);
        Box::pin(async move {
            let budget = context.budget.get_or_try_init(|| async {
                let used_tokens =
                    &context.budget_input["providerThread"]["contextUsage"]["usedTokens"];
                let estimate = if used_tokens.is_null() {
                    context.native_context_estimate().await?
                } else {
                    0
                };
                let mut input = context.budget_input.clone();
                input["nativeContextEstimate"] = json!(estimate);
                Ok(handoff_budget(&input))
            });
            budget.await.copied()
        })
    }

    /// Row identity survives recovery; only accepted native input and delivered history occupy the
    /// new session.
    async fn native_context_estimate(&self) -> Result<i64, RunExecutionCause> {
        if !self.same_native_thread {
            return Ok(0);
        }
        let history = self
            .projections
            .get_turn_start_history(&self.thread_id, None)
            .await?;
        let mut tokens = 0;
        for item in &history {
            let (id, run_id) = (required(item, "id"), text(item, "runId"));
            let accepted_natively = text(item, "providerThreadId")
                == Some(&self.provider_thread_id)
                && run_id.is_some_and(|run_id| {
                    self.native_input_run_ids.contains(run_id)
                        || (self.legacy_input_run_ids.contains(run_id)
                            && !self.covered_item_ids.contains(id)
                            && !self.legacy_recovered_run_ids.contains(run_id))
                });
            if run_id == Some(&self.run_id)
                || (!accepted_natively && !self.delivered_item_ids.contains(id))
            {
                continue;
            }
            if let Some(historical) = historical_message(item) {
                let text_tokens = estimate_text_tokens(required(&historical, "text"));
                tokens += i64::try_from(text_tokens).unwrap_or(i64::MAX);
            }
            if text(item, "type") == Some("user_message") && accepted_natively {
                tokens += attachment_token_allowance(list(item, "attachments"));
            }
        }
        Ok(tokens)
    }
}

/// `prepareRetryHandoff`: what earlier runs wanted to send and never did.
pub(super) struct RetryHandoff {
    pub(super) handoffs: Vec<Value>,
    pub(super) attachments: Vec<Value>,
}

/// A summary of the whole thread, for a session that holds none of it.
#[derive(Clone)]
pub(super) struct RecoveryHandoff {
    pub(super) handoff: Value,
    pub(super) transfer_id: String,
    pub(super) created_at: String,
}

/// A start with its session open: it looks for the native thread to run on, and collects what that
/// thread still has to be told.
pub(super) struct Loading {
    pub(super) starting: Starting,
    pub(super) opened: Opened,
    pub(super) prompt: Prompt,
    served_model_window: Option<u64>,
    pub(super) effective_handoffs: Vec<Value>,
    resume_fell_back: bool,
    recovery_handoff: Option<RecoveryHandoff>,
    /// Set when the resumed native thread is the one to run on.
    pub(super) resumed: Option<(Arc<HandoffContext>, RetryHandoff)>,
    pub(super) portable_fork_fallback: Option<Value>,
    pub(super) recovery_turn_item: Option<Value>,
}

/// `value?.nativeId`: absent and `null` are different ids.
fn same_native_id(left: &Value, right: &Value) -> bool {
    left["nativeThreadRef"].get("nativeId") == right["nativeThreadRef"].get("nativeId")
}

impl Loading {
    pub(super) async fn new(starting: Starting, opened: Opened) -> Result<Self, Stop> {
        let prompt = starting.make_prompt(&*opened.session).await?;
        let served_model_window =
            (starting.linked_server_model_window(&opened.run_model_selection)).await;
        Ok(Self {
            effective_handoffs: starting.handoffs.clone(),
            starting,
            opened,
            prompt,
            served_model_window,
            resume_fell_back: false,
            recovery_handoff: None,
            resumed: None,
            portable_fork_fallback: None,
            recovery_turn_item: None,
        })
    }

    pub(super) fn fell_back(&mut self, recovery_turn_item: Value) {
        self.resume_fell_back = true;
        self.recovery_turn_item = Some(recovery_turn_item);
    }

    /// `loadFromProvider`: the loaded provider thread, or `None` when the run was settled. A
    /// request the provider may have acted on is not sent again.
    pub(super) async fn load_from_provider(
        &self,
        loaded: Result<Value, RunExecutionCause>,
    ) -> Result<Option<Value>, Stop> {
        let error = match loaded {
            Ok(loaded) => return Ok(Some(loaded)),
            Err(error) => error,
        };
        if self.starting.input.will_retry && !outcome_unknown(&error.0) {
            return Err(Stop::Failed(error));
        }
        let failed = StartFailure {
            signal: "provider-thread-load-failure",
            title: "Provider turn failed to start",
        };
        self.starting
            .settle_start_failure(failed, &error, None)
            .await?;
        Ok(None)
    }

    pub(super) async fn is_still_starting(&self) -> Result<bool, Stop> {
        Ok(self
            .opened
            .controls
            .is_current_attempt_in_status("starting")
            .await?)
    }

    pub(super) fn ensure_thread_input(
        &self,
        existing_provider_thread: Value,
        force_new_native_thread: bool,
    ) -> ProviderAdapterV2EnsureThreadInput {
        let starting = &self.starting;
        ProviderAdapterV2EnsureThreadInput {
            thread_id: starting.thread_id().to_owned(),
            title: text(&starting.records().thread, "title").map(str::to_owned),
            model_selection: self.opened.model_selection.clone(),
            runtime_policy: self.opened.runtime_policy.clone(),
            provider_session_id: Some(starting.provider_session_id.clone()),
            existing_provider_thread: Some(existing_provider_thread),
            force_new_native_thread: force_new_native_thread.then_some(true),
        }
    }

    /// `handoffContextForThread`
    pub(super) fn handoff_context_for_thread(
        &self,
        loaded_provider_thread: &Value,
    ) -> Result<Arc<HandoffContext>, Stop> {
        let starting = &self.starting;
        let records = starting.records();
        let provider_thread = &starting.provider_thread;
        let provider_thread_id = starting.provider_thread_id();
        let is_on_thread = |row: &Value, key: &str| text(row, key) == Some(provider_thread_id);
        let is_earlier = |run: &Value| number(run, "ordinal") < starting.run_ordinal();
        let measured_context = latest_native_context_usage(
            &json!({
                "attempts": records.attempts,
                "runs": records.runs,
                "providerTurns": records.provider_turns,
            }),
            provider_thread,
        );
        let previous_selection = (measured_context.as_ref())
            .and_then(|measured| measured.get("modelSelection"))
            .filter(|selection| !selection.is_null())
            .or_else(|| {
                let previous = records.runs.iter().rfind(|source| {
                    is_earlier(source)
                        && !source["startedAt"].is_null()
                        && is_on_thread(source, "providerThreadId")
                });
                previous?.get("modelSelection")
            });
        let same_selection = previous_selection.is_none_or(|previous| {
            model_selections_equal(previous, &starting.run["modelSelection"])
        });
        let same_native_thread = same_native_id(loaded_provider_thread, provider_thread);
        let thread_usage = [loaded_provider_thread, provider_thread]
            .into_iter()
            .map(|thread| &thread["contextUsage"])
            .find(|usage| !usage.is_null());
        let previous_usage = match &measured_context {
            Some(measured) => {
                let usage = thread_usage.cloned().unwrap_or_else(|| json!({}));
                Some(spread(&usage, measured["usage"].clone()))
            }
            None => thread_usage.cloned(),
        };
        let session = &self.opened.session;
        let run_selection = &self.opened.run_model_selection;
        let reuse_reported_window = same_selection
            || match previous_selection {
                Some(previous) => {
                    let previous = decode(previous)?;
                    session.can_reuse_context_usage(&previous, run_selection) == Some(true)
                }
                None => false,
            };
        let cwd = self.opened.runtime_policy.cwd.as_deref();
        let harness_model_window = session.get_model_context_window(run_selection, cwd);
        // The server enforces its served window, so a harness that claims more cannot raise it.
        let known_model_window = match self.served_model_window {
            None => harness_model_window,
            Some(served) => Some(served.min(harness_model_window.unwrap_or(served))),
        };
        let handoff_usage = context_usage_for_handoff(&json!({
            "sameNativeThread": same_native_thread,
            "sameSelection": same_selection,
            "reuseReportedWindow": reuse_reported_window,
            "previousUsage": previous_usage,
            "knownModelWindow": known_model_window,
        }));
        let settled_handoffs: Vec<&Value> = (records.context_handoffs.iter())
            .filter(|handoff| {
                let delivery = &handoff["delivery"];
                is_on_thread(handoff, "toProviderThreadId")
                    && delivery.get("nativeThreadId")
                        == loaded_provider_thread["nativeThreadRef"].get("nativeId")
                    && text(delivery, "status") != Some("pending")
            })
            .collect();
        let delivery_ids = |key: &str| {
            let ids = (settled_handoffs.iter()).flat_map(|handoff| list(&handoff["delivery"], key));
            ids.filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<HashSet<String>>()
        };
        let delivered_item_ids = delivery_ids("itemIds");
        let mut covered_item_ids = delivery_ids("omittedItemIds");
        covered_item_ids.extend(delivered_item_ids.iter().cloned());
        // A turn without an attempt counts for runs without one: `null === null`.
        let attempt_ids = |delivered: bool| {
            (records.provider_turns.iter())
                .filter(|turn| is_delivered_provider_turn(turn) == delivered)
                .map(|turn| text(turn, "runAttemptId"))
                .collect::<HashSet<Option<&str>>>()
        };
        let delivered_attempt_ids = attempt_ids(true);
        let dropped_attempt_ids = attempt_ids(false);
        let accepted_attempts: Vec<&Value> = (records.attempts.iter())
            .filter(|source| {
                is_on_thread(source, "providerThreadId")
                    && delivered_attempt_ids.contains(&text(source, "id"))
            })
            .collect();
        let run_ids_of_accepted = |is_input: &dyn Fn(Option<&Value>) -> bool| {
            (accepted_attempts.iter())
                .filter(|source| is_input(source.get("nativeThreadId")))
                .map(|source| required(source, "runId").to_owned())
                .collect::<HashSet<String>>()
        };
        let loaded_native_id = loaded_provider_thread["nativeThreadRef"].get("nativeId");
        let is_recovered = |source: &Value| {
            settled_handoffs.iter().any(|handoff| {
                let covered = &handoff["coveredRunOrdinals"];
                text(handoff, "strategy") == Some("full_thread_summary")
                    && (list(handoff, "fromProviderThreadIds").iter())
                        .any(|id| id.as_str() == Some(provider_thread_id))
                    && (number(covered, "from")..=number(covered, "to"))
                        .contains(&number(source, "ordinal"))
            })
        };
        let legacy_recovered_run_ids = (records.runs.iter())
            .filter(|source| is_on_thread(source, "providerThreadId") && is_recovered(source))
            .map(|source| required(source, "id").to_owned())
            .collect();
        let missed_runs = (records.runs.iter())
            .filter(|source| {
                let attempt_id = text(source, "activeAttemptId");
                is_earlier(source)
                    && is_on_thread(source, "providerThreadId")
                    && match text(source, "status") {
                        Some("failed" | "interrupted") => true,
                        Some("cancelled") => dropped_attempt_ids.contains(&attempt_id),
                        _ => false,
                    }
                    && !delivered_attempt_ids.contains(&attempt_id)
            })
            .map(|source| (required(source, "id").to_owned(), number(source, "ordinal")))
            .collect();
        let model_context_window = known_model_window.map(|window| json!(window)).or_else(|| {
            let reported = previous_usage.as_ref()?.get("maxTokens")?;
            (handoff_usage.is_some() || reuse_reported_window).then(|| reported.clone())
        });
        let Prompt {
            user_text,
            restart_note,
            ..
        } = &self.prompt;
        let user_text = if restart_note.is_empty() {
            user_text.clone()
        } else {
            format!("{restart_note}\n\n{user_text}")
        };
        let budget_input = json!({
            "tokenCap": starting.services.handoff_token_cap,
            "modelContextWindow": model_context_window,
            "userText": user_text,
            "attachments": starting.provider_message()["attachments"],
            "providerThread": { "contextUsage": handoff_usage },
        });
        Ok(Arc::new(HandoffContext {
            same_native_thread,
            handoff_usage,
            delivered_item_ids,
            covered_item_ids,
            native_input_run_ids: run_ids_of_accepted(&|id| id.is_some() && id == loaded_native_id),
            legacy_input_run_ids: run_ids_of_accepted(&|id| id.is_none()),
            accepted_attempts: (accepted_attempts.iter())
                .map(|source| {
                    let is_named = source.get("nativeThreadId").is_some();
                    (required(source, "runId").to_owned(), is_named)
                })
                .collect(),
            legacy_recovered_run_ids,
            missed_runs,
            projections: Arc::clone(&starting.services.projections),
            thread_id: starting.input.thread_id.clone(),
            run_id: starting.run_id().to_owned(),
            provider_thread_id: provider_thread_id.to_owned(),
            budget_input,
            budget: OnceCell::new(),
        }))
    }

    pub(super) async fn prepare_retry_handoff(
        &self,
        context: &HandoffContext,
    ) -> Result<RetryHandoff, Stop> {
        let starting = &self.starting;
        let records = starting.records();
        let missed_runs = &context.missed_runs;
        let missed_run_ids: HashSet<&str> = missed_runs.iter().map(|(id, _)| &**id).collect();
        let is_missed =
            |row: &Value| text(row, "runId").is_some_and(|id| missed_run_ids.contains(id));
        let missed_history: Vec<Value> = if missed_runs.is_empty() {
            Vec::new()
        } else {
            let run_ids = missed_runs.iter().map(|(id, _)| id.clone()).collect();
            let history = (starting.services.projections)
                .get_turn_start_history(&starting.input.thread_id, Some(run_ids))
                .await?;
            history.into_iter().filter(is_missed).collect()
        };
        let missed_items: Vec<Value> = (missed_history.iter())
            .filter(|item| {
                !context.covered_item_ids.contains(required(item, "id"))
                    && historical_message(item).is_some()
            })
            .cloned()
            .collect();
        // The resume fallback summary already covers every earlier run in order. A retry copy
        // after it would rank older missed requests as the newest history.
        let handoffs = match (missed_runs.first(), missed_runs.last()) {
            (Some((_, from)), Some((_, to)))
                if !missed_items.is_empty() && !self.resume_fell_back =>
            {
                let provider_thread_id = starting.provider_thread_id().to_owned();
                let provider_instance_id = required(&starting.run, "providerInstanceId").to_owned();
                let handoff = (starting.services.context_handoff_service).prepare_provider_handoff(
                    PrepareProviderHandoffInput {
                        thread_id: starting.thread_id().to_owned(),
                        source_thread_id: None,
                        target_run_id: starting.run_id().to_owned(),
                        transfer_id: None,
                        from_provider_thread_ids: vec![provider_thread_id.clone()],
                        to_provider_thread_id: provider_thread_id,
                        from_provider_instance_id: provider_instance_id.clone(),
                        to_provider_instance_id: provider_instance_id,
                        covered_run_ordinals: CoveredRunOrdinals {
                            from: *from,
                            to: *to,
                        },
                        runs: Some(records.runs.clone()),
                        strategy: ProviderHandoffStrategy::DeltaSinceTargetLastSeen,
                        items: missed_items,
                        created_at: starting.now(),
                    },
                );
                vec![handoff.await?]
            }
            _ => Vec::new(),
        };
        // History delivery (inline or injected) is text only, so missed images ride on prompts
        // until a later run's is accepted. Slash command starts carry none. A missed run's own
        // accepted attempt predates its unsent steering input, so it does not count.
        let runs_by_id = by_id(&records.runs);
        let messages_by_id = by_id(&records.messages);
        let ordinal_of = |run_id: &str| runs_by_id.get(run_id).map(|run| number(run, "ordinal"));
        let last_prompt_ordinal = (context.accepted_attempts.iter())
            .filter(|(run_id, _)| !missed_run_ids.contains(&**run_id))
            .filter(|(run_id, _)| {
                let message = (runs_by_id.get(&**run_id))
                    .and_then(|run| messages_by_id.get(text(run, "userMessageId")?));
                !message.is_some_and(|message| is_slash_command(message))
            })
            .filter_map(|(run_id, _)| ordinal_of(run_id))
            .fold(0, i64::max);
        let attachments = (missed_history.iter())
            .filter(|item| {
                let ordinal = text(item, "runId").and_then(ordinal_of).unwrap_or(0);
                text(item, "type") == Some("user_message") && ordinal > last_prompt_ordinal
            })
            .flat_map(|item| list(item, "attachments"))
            .cloned()
            .collect();
        Ok(RetryHandoff {
            handoffs,
            attachments,
        })
    }

    /// `recoveryHandoff`, prepared once.
    pub(super) async fn recovery_handoff(&mut self) -> Result<RecoveryHandoff, Stop> {
        if let Some(prepared) = &self.recovery_handoff {
            return Ok(prepared.clone());
        }
        let prepared = self.prepare_recovery_handoff().await?;
        self.recovery_handoff = Some(prepared.clone());
        Ok(prepared)
    }

    async fn prepare_recovery_handoff(&self) -> Result<RecoveryHandoff, Stop> {
        let starting = &self.starting;
        let records = starting.records();
        let thread_id = starting.thread_id();
        let transfer_id =
            allocate::context_transfer(thread_id, thread_id, "provider_resume_fallback");
        let created_at = starting.now();
        let history = (starting.services.projections)
            .get_turn_start_history(&starting.input.thread_id, None)
            .await?;
        let boundary = context_boundary_ordinal(&records.runs, &history);
        let from = boundary.max(1);
        let mut items = if boundary == 0 {
            let store = HandoffRecords(&*starting.services.records);
            read_inherited_handoff_items(&store, &records.thread).await?
        } else {
            Vec::new()
        };
        let kept_run_ids: HashSet<&str> = (records.runs.iter())
            .filter(|source| {
                (boundary..starting.run_ordinal()).contains(&number(source, "ordinal"))
                    && text(source, "status") != Some("rolled_back")
            })
            .filter_map(|source| text(source, "id"))
            .collect();
        items.extend(
            history
                .into_iter()
                .filter(|item| match text(item, "runId") {
                    None => boundary == 0,
                    Some(run_id) => kept_run_ids.contains(run_id),
                }),
        );
        let provider_thread_id = starting.provider_thread_id().to_owned();
        let handoff = (starting.services.context_handoff_service).prepare_provider_handoff(
            PrepareProviderHandoffInput {
                thread_id: thread_id.to_owned(),
                source_thread_id: None,
                target_run_id: starting.run_id().to_owned(),
                transfer_id: Some(transfer_id.clone()),
                from_provider_thread_ids: vec![provider_thread_id.clone()],
                to_provider_thread_id: provider_thread_id,
                from_provider_instance_id: required(
                    &starting.provider_thread,
                    "providerInstanceId",
                )
                .to_owned(),
                to_provider_instance_id: required(&starting.run, "providerInstanceId").to_owned(),
                covered_run_ordinals: CoveredRunOrdinals {
                    from,
                    to: from.max(starting.run_ordinal() - 1),
                },
                runs: Some(records.runs.clone()),
                strategy: ProviderHandoffStrategy::FullThreadSummary,
                items,
                created_at: created_at.clone(),
            },
        );
        Ok(RecoveryHandoff {
            handoff: handoff.await?,
            transfer_id,
            created_at,
        })
    }

    /// Delivery ranks later handoffs as newer history. Pending handoffs from earlier runs predate
    /// this summary; handoffs for this run (provider-switch delta, merge-back) are newer and must
    /// stay last.
    pub(super) fn with_recovery_handoff(&self, handoff: &Value) -> Vec<Value> {
        let (newer, mut handoffs): (Vec<Value>, Vec<Value>) = (self.effective_handoffs.iter())
            .cloned()
            .partition(|candidate| text(candidate, "targetRunId") == Some(self.starting.run_id()));
        handoffs.push(handoff.clone());
        handoffs.extend(newer);
        handoffs
    }

    /// Forks the source's native conversation, or starts a fresh one with its history. `None` when
    /// the start ends here.
    pub(super) async fn load_native_fork(
        &mut self,
        transfer: &Value,
    ) -> Result<Option<Value>, Stop> {
        let starting = &self.starting;
        let run_id = starting.run_id();
        let source_thread_id = required(transfer, "sourceThreadId");
        let fields = [
            ProjectionRecordField::Runs,
            ProjectionRecordField::ProviderThreads,
            ProjectionRecordField::Attempts,
            ProjectionRecordField::ProviderTurns,
        ];
        let filter = ProjectionRecordFilter::default();
        let source = (starting.services.records)
            .get_thread_records(source_thread_id, &fields, filter)
            .await?;
        let source_run = find(&source.runs, text(&transfer["sourcePoint"], "runId"));
        let source_provider_thread = source_run
            .and_then(|run| find(&source.provider_threads, text(run, "providerThreadId")));
        let (Some(source_run), Some(source_provider_thread)) = (source_run, source_provider_thread)
        else {
            let id = required(transfer, "id");
            let cause = format!("Native fork transfer {id} has no source provider execution.");
            return Err(ProviderTurnStartError::refused(run_id, cause).into());
        };
        let source_attempt = find(&source.attempts, text(source_run, "activeAttemptId"));
        let source_provider_turn = source_attempt.and_then(|attempt| {
            latest_provider_turn_for_attempt(&source.provider_turns, text(attempt, "id"))
                .or_else(|| find(&source.provider_turns, text(attempt, "providerTurnId")))
        });
        // The source may have started a turn after dispatch planned this fork.
        let source_busy = source.runs.iter().any(|candidate| {
            number(candidate, "ordinal") > number(source_run, "ordinal") && is_active_run(candidate)
        });
        let can_fork = matches!(text(source_run, "status"), Some("completed" | "waiting"))
            && (!source_busy
                || can_fork_busy_source_natively(
                    &policy_capabilities(&self.opened.session.provider_session()["capabilities"]),
                    source_provider_turn.is_some_and(|turn| !turn["nativeTurnRef"].is_null()),
                ));
        let mut current_source = None;
        let mut native_fork_failure = None;
        if can_fork {
            // Rolled-back turns are no longer in the source conversation, so they cannot bound a
            // fork.
            let runs_by_id = by_id(&source.runs);
            let is_rolled_back = |attempt: &&Value| {
                let run = text(attempt, "runId").and_then(|id| runs_by_id.get(id));
                run.is_some_and(|run| text(run, "status") == Some("rolled_back"))
            };
            let rolled_back_attempt_ids: HashSet<&str> = (source.attempts.iter())
                .filter(is_rolled_back)
                .filter_map(|attempt| text(attempt, "id"))
                .collect();
            let source_provider_turns = (source.provider_turns.iter())
                .filter(|turn| {
                    text(turn, "runAttemptId")
                        .is_none_or(|id| !rolled_back_attempt_ids.contains(id))
                })
                .cloned()
                .collect();
            let forked = self
                .opened
                .session
                .fork_thread(ProviderAdapterV2ForkThreadInput {
                    source_provider_thread: source_provider_thread.clone(),
                    source_provider_turns: Some(source_provider_turns),
                    provider_turn_id: source_provider_turn
                        .map(|turn| required(turn, "id").to_owned()),
                    target_thread_id: starting.thread_id().to_owned(),
                    owner_node_id: None,
                    model_selection: Some(self.opened.model_selection.clone()),
                    runtime_policy: Some(self.opened.runtime_policy.clone()),
                });
            let error = match settled(forked.await)? {
                Ok(forked) => return Ok(Some(forked)),
                Err(error) if starting.input.will_retry => return Err(Stop::Failed(error)),
                Err(error) => error,
            };
            if !self.is_still_starting().await? {
                return Ok(None);
            }
            // Retries are spent (e.g. the source's native session is gone): start fresh with
            // portable history.
            tracing::warn!(
                driver = self.opened.session.driver(),
                provider_thread_id = starting.provider_thread_id(),
                source_provider_thread_id = required(source_provider_thread, "id"),
                run_id,
                error_tag = text(&error.0, "_tag"),
                "Starting a native fork in a fresh native session"
            );
            let failure = make_provider_failure(&ProviderFailureInput {
                cause: Some(&error.0),
                message: Some(&start_failure_message(&error.0)),
                class: Some(OrchestrationV2ProviderFailureClass::ProviderError),
                ..ProviderFailureInput::default()
            });
            native_fork_failure = Some(failure.message);
            let fields = [ProjectionRecordField::Runs, ProjectionRecordField::Attempts];
            let filter = ProjectionRecordFilter::default();
            let current = (starting.services.records)
                .get_thread_records(source_thread_id, &fields, filter)
                .await?;
            current_source = Some(current);
        }
        let current_source = current_source.as_ref().unwrap_or(&source);
        let source_items = read_fork_history_items(
            &HandoffRecords(&*starting.services.records),
            ForkHistorySource {
                thread: &current_source.thread,
                runs: &current_source.runs,
                attempts: &current_source.attempts,
            },
            number(source_run, "ordinal"),
        )
        .await?;
        let created_at = starting.now();
        let provider_instance_id = required(&starting.run, "providerInstanceId").to_owned();
        let handoff = (starting.services.context_handoff_service).prepare_provider_handoff(
            PrepareProviderHandoffInput {
                thread_id: starting.thread_id().to_owned(),
                source_thread_id: None,
                target_run_id: run_id.to_owned(),
                transfer_id: Some(required(transfer, "id").to_owned()),
                from_provider_thread_ids: vec![required(source_provider_thread, "id").to_owned()],
                to_provider_thread_id: starting.provider_thread_id().to_owned(),
                from_provider_instance_id: required(source_run, "providerInstanceId").to_owned(),
                to_provider_instance_id: provider_instance_id.clone(),
                covered_run_ordinals: visible_delta_run_ordinals(
                    &current_source.runs,
                    &source_items,
                ),
                runs: Some(current_source.runs.clone()),
                strategy: ProviderHandoffStrategy::FullThreadSummary,
                items: source_items,
                created_at: created_at.clone(),
            },
        );
        let handoff = handoff.await?;
        let mut unforked = json!({ "forkedFrom": null });
        if native_fork_failure.is_some() {
            unforked["nativeThreadRef"] = Value::Null;
        }
        // The failed fork may have left the adapter's session half-switched.
        let ensured = self.opened.session.ensure_thread(self.ensure_thread_input(
            spread(&starting.provider_thread, unforked),
            native_fork_failure.is_some(),
        ));
        let Some(loaded) = self.load_from_provider(settled(ensured.await)?).await? else {
            return Ok(None);
        };
        let resolved = json!({
            "targetProviderInstanceId": provider_instance_id,
            "status": "resolved_portable",
            "resolution": { "strategy": "portable_context", "contextHandoffId": handoff["id"] },
            "error": null,
            "updatedAt": created_at,
        });
        let mut events = vec![
            starting.event("context-handoff.updated", &created_at, handoff.clone()),
            starting.event(
                "context-transfer.updated",
                &created_at,
                spread(transfer, resolved),
            ),
        ];
        if let Some(failure) = native_fork_failure {
            let notice = json!({
                "id": derive::run_signal_turn_item(run_id, "native-fork-fallback"),
                "threadId": starting.thread_id(),
                "runId": run_id,
                "nodeId": starting.root_node["id"],
                "providerThreadId": starting.provider_thread_id(),
                "providerTurnId": null,
                "nativeItemRef": null,
                "parentItemId": null,
                "ordinal": next_ordinal_of_run(&starting.records().turn_items, run_id),
                "status": "completed",
                "title": "Native fork failed",
                "startedAt": created_at,
                "completedAt": created_at,
                "updatedAt": created_at,
                "type": "system_notice",
                "message": format!("Could not fork the source conversation natively ({failure}). Started a fresh session with its history."),
            });
            events.push(starting.event("turn-item.updated", &created_at, notice));
        }
        let write = (starting.services.event_sink).write_with_effects(WriteWithEffectsInput {
            events,
            ..WriteWithEffectsInput::default()
        });
        write.await?;
        self.effective_handoffs.insert(0, handoff.clone());
        self.portable_fork_fallback = Some(handoff);
        Ok(Some(loaded))
    }
}

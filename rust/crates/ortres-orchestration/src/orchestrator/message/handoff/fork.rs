use super::HandoffTarget;
use crate::command_policy::ForkExecutionPolicyV2;
use crate::command_policy::ensure_queued_messages::{decide_fork_execution, ensure_native_fork};
use crate::context_handoff_service::{
    ForkHistorySource, PrepareProviderHandoffInput, PrepareSideChatContextInput,
    ProjectionStoreError, ProviderHandoffStrategy, read_fork_history_items,
    visible_conversation_items, visible_delta_run_ordinals,
};
use crate::orchestrator::message::MessageStart;
use crate::orchestrator::prelude::*;
use ortres_store::control_reads::ControlReadError;

/// What a transfer reads of the thread it takes context from.
pub(super) const SOURCE_RECORDS: [ProjectionRecordField; 4] = [
    ProjectionRecordField::Runs,
    ProjectionRecordField::Attempts,
    ProjectionRecordField::ProviderThreads,
    ProjectionRecordField::ProviderTurns,
];

/// Where a pending fork transfer takes its context from.
pub(super) struct ForkSource<'a> {
    pub transfer: &'a Value,
    /// `sourceProjection`.
    pub projection: ThreadRecords,
    /// `sourceRun`. Only a side chat goes without one.
    pub run: Option<Value>,
    /// `sourceProviderThread`.
    pub provider_thread: Option<Value>,
    pub provider_turn_id: Option<String>,
    /// `sideChatFork`.
    pub is_side_chat: bool,
}

/// `portableForkHandoff` and `sideChatContextHandoff`.
#[derive(Default)]
pub(super) struct ForkHandoffs {
    pub portable: Option<Value>,
    pub side_chat: Option<Value>,
}

impl ForkSource<'_> {
    /// `sideChatWithoutSource`: opened during the parent's first turn, so the digest is the whole
    /// context.
    pub(super) fn is_side_chat_without_source(&self) -> bool {
        self.is_side_chat && text(&self.transfer["sourcePoint"], "runId").is_none()
    }

    /// `sourceRunsAfterFork`.
    fn runs_after_fork(&self) -> impl Iterator<Item = &Value> {
        let forked_at = self.run.as_ref().map(|run| number(run, "ordinal"));
        self.projection
            .runs
            .iter()
            .filter(move |run| forked_at.is_none_or(|ordinal| number(run, "ordinal") > ordinal))
    }

    /// `sideChatParentRunIds`, where `None` stands for the items without a run.
    fn side_chat_parent_run_ids(&self) -> Vec<Option<String>> {
        // Queued messages have not reached the main thread yet.
        let mut run_ids: Vec<_> = self
            .runs_after_fork()
            .filter(|run| text(run, "status") != Some("queued"))
            .map(|run| Some(required(run, "id").to_owned()))
            .collect();
        if self.run.is_none() && text(&self.projection.thread, "historyOrigin") == Some("v1_import")
        {
            run_ids.push(None);
        }
        run_ids
    }
}

fn source_provider_turn_id(source: &ThreadRecords, run: &Value) -> Option<String> {
    let attempt_id = text(run, "activeAttemptId")?;
    latest_provider_turn_for_attempt(&source.provider_turns, Some(attempt_id))
        .and_then(|turn| text(turn, "id"))
        .or_else(|| text(find(&source.attempts, Some(attempt_id))?, "providerTurnId"))
        .map(str::to_owned)
}

impl Orchestrator {
    /// O:9041–9113: the thread that a pending fork transfer copies.
    pub(super) async fn read_fork_source<'a>(
        &self,
        command: &Value,
        thread: &Value,
        start: &'a MessageStart,
    ) -> Dispatched<Option<ForkSource<'a>>> {
        let Some(transfer) = &start.pending_fork_transfer else {
            return Ok(None);
        };
        let source_thread_id = required(transfer, "sourceThreadId");
        let projection = self
            .projection_store
            .get_thread_records(
                source_thread_id,
                &SOURCE_RECORDS,
                ProjectionRecordFilter::default(),
            )
            .await
            .map_err(projection_error(source_thread_id))?;
        let run = find(&projection.runs, text(&transfer["sourcePoint"], "runId")).cloned();
        let provider_thread = run
            .as_ref()
            .and_then(|run| provider_thread_for_run(&projection.provider_threads, run))
            .cloned();
        let provider_turn_id = run
            .as_ref()
            .and_then(|run| source_provider_turn_id(&projection, run));
        let source = ForkSource {
            transfer,
            projection,
            run,
            provider_thread,
            provider_turn_id,
            is_side_chat: thread["lineage"]["sideChat"] == true,
        };
        let transfer_id = required(transfer, "id");
        // Without a run there is no provider thread either.
        if !source.is_side_chat_without_source() && source.provider_thread.is_none() {
            return Err(dispatch_error(
                command,
                format!(
                    "Pending fork transfer {transfer_id} has no resolvable source provider thread."
                ),
            ));
        }
        if transfer["sourceProviderInstanceId"].is_null() {
            return Err(dispatch_error(
                command,
                format!("Pending fork transfer {transfer_id} has no source provider."),
            ));
        }
        Ok(Some(source))
    }

    /// `forkExecution`: whether the provider forks its own thread, or is handed the history.
    pub(super) fn fork_execution(
        &self,
        command: &Value,
        instance_id: &str,
        capabilities: &Value,
        source: &ForkSource<'_>,
    ) -> Dispatched<Option<ForkExecutionPolicyV2>> {
        let Some(run) = &source.run else {
            return Ok(None);
        };
        let thread_id = required(command, "threadId");
        let policy = policy_capabilities(capabilities);
        let context = &capabilities["context"];
        let native_ref = source
            .provider_thread
            .as_ref()
            .map_or(&Value::Null, |thread| &thread["nativeThreadRef"]);
        let source_turn = find(
            &source.projection.provider_turns,
            source.provider_turn_id.as_deref(),
        );
        let execution = decide_fork_execution(
            command_id(command),
            thread_id,
            instance_id,
            &policy,
            context["canConsumeHandoffSummaries"] == true,
            context["acceptsSyntheticUserContext"] == true,
            context["supportsFullThreadHandoff"] == true,
            text(source.transfer, "sourceProviderInstanceId") == Some(instance_id),
            text(native_ref, "strength") == Some("strong"),
            source_turn.is_some_and(|turn| !turn["nativeTurnRef"].is_null()),
            &command_policy_run(run)?.status,
            true,
            source.runs_after_fork().any(is_active_run),
        )
        .map_err(map_dispatch_error(command))?;
        if execution == ForkExecutionPolicyV2::NativeFork {
            ensure_native_fork(command_id(command), thread_id, instance_id, &policy, true)
                .map_err(map_dispatch_error(command))?;
        }
        Ok(Some(execution))
    }

    /// `portableForkHandoff` and `sideChatContextHandoff`.
    pub(super) async fn fork_handoffs(
        &self,
        target: &HandoffTarget<'_>,
        source: &ForkSource<'_>,
        execution: Option<&ForkExecutionPolicyV2>,
    ) -> Dispatched<ForkHandoffs> {
        let portable = match &source.run {
            Some(run) if execution == Some(&ForkExecutionPolicyV2::PortableContext) => {
                Some(self.portable_fork_handoff(target, source, run).await?)
            }
            _ => None,
        };
        let side_chat = if source.is_side_chat {
            Some(self.side_chat_context_handoff(target, source).await?)
        } else {
            None
        };
        Ok(ForkHandoffs {
            portable,
            side_chat,
        })
    }

    async fn portable_fork_handoff(
        &self,
        target: &HandoffTarget<'_>,
        source: &ForkSource<'_>,
        run: &Value,
    ) -> Dispatched<Value> {
        let ForkSource { projection, .. } = source;
        let source_thread_id = required(&projection.thread, "id");
        let history = ForkHistorySource {
            thread: &projection.thread,
            runs: &projection.runs,
            attempts: &projection.attempts,
        };
        let items =
            read_fork_history_items(&self.projection_store, history, number(run, "ordinal"))
                .await
                .map_err(|cause| match cause {
                    ProjectionStoreError::ThreadNotFound { thread_id } => {
                        projection_error(source_thread_id)(ControlReadError::thread_not_found(
                            &thread_id,
                        ))
                    }
                    ProjectionStoreError::Other { cause } => {
                        projection_error(source_thread_id)(cause)
                    }
                })?;
        let from_provider_threads = source.provider_thread.iter();
        self.services
            .context_handoff_service
            .prepare_provider_handoff(PrepareProviderHandoffInput {
                thread_id: target.thread_id().to_owned(),
                source_thread_id: Some(source_thread_id.to_owned()),
                target_run_id: target.start.run_id.clone(),
                transfer_id: text(source.transfer, "id").map(str::to_owned),
                from_provider_thread_ids: from_provider_threads
                    .map(|thread| required(thread, "id").to_owned())
                    .collect(),
                to_provider_thread_id: target.provider_thread_id.to_owned(),
                from_provider_instance_id: required(run, "providerInstanceId").to_owned(),
                to_provider_instance_id: target.instance_id().to_owned(),
                covered_run_ordinals: visible_delta_run_ordinals(&projection.runs, &items),
                runs: Some(projection.runs.clone()),
                strategy: ProviderHandoffStrategy::FullThreadSummary,
                items,
                created_at: target.start.now.clone(),
            })
            .await
            .map_err(map_dispatch_error(target.command))
    }

    /// The framing note goes in even when the parent has no activity after the fork point.
    async fn side_chat_context_handoff(
        &self,
        target: &HandoffTarget<'_>,
        source: &ForkSource<'_>,
    ) -> Dispatched<Value> {
        let ForkSource { projection, .. } = source;
        let parent_thread_id = required(&projection.thread, "id");
        // Without a source run the digest covers the parent's whole history: inherited fork rows
        // first, so the cap truncates them first, then imported and run items.
        let mut parent_items = if source.is_side_chat_without_source() {
            self.read_inherited_items(&projection.thread).await?
        } else {
            Vec::new()
        };
        let parent_run_ids = source.side_chat_parent_run_ids();
        if !parent_run_ids.is_empty() {
            let items = self
                .read_handoff_items(parent_thread_id, Some(parent_run_ids))
                .await?;
            let visible =
                visible_conversation_items(&projection.runs, &projection.attempts, &items);
            parent_items.extend(visible.into_iter().cloned());
        }
        self.services
            .context_handoff_service
            .prepare_side_chat_context(PrepareSideChatContextInput {
                thread_id: target.thread_id().to_owned(),
                parent_thread_id: parent_thread_id.to_owned(),
                target_run_id: target.start.run_id.clone(),
                transfer_id: required(source.transfer, "id").to_owned(),
                to_provider_thread_id: target.provider_thread_id.to_owned(),
                from_provider_instance_id: required(source.transfer, "sourceProviderInstanceId")
                    .to_owned(),
                to_provider_instance_id: target.instance_id().to_owned(),
                covered_run_ordinals: visible_delta_run_ordinals(&projection.runs, &parent_items),
                parent_items,
                created_at: target.start.now.clone(),
            })
            .await
            .map_err(map_dispatch_error(target.command))
    }
}

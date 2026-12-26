use super::HandoffTarget;
use super::fork::SOURCE_RECORDS;
use crate::context_boundary::turn_items_since_context_boundary;
use crate::context_handoff_service::{
    PrepareForkDeltaInput, visible_conversation_items, visible_delta_run_ordinals,
};
use crate::orchestrator::prelude::*;

/// What a fork did, for the thread that takes it in.
pub(super) struct MergeBack {
    /// `mergeBackSourceRun`.
    pub source_run: Value,
    pub handoff: Value,
}

impl Orchestrator {
    /// `mergeBackHandoff` of the pending merge-back transfer.
    pub(super) async fn merge_back(
        &self,
        target: &HandoffTarget<'_>,
    ) -> Dispatched<Option<MergeBack>> {
        let HandoffTarget { command, start, .. } = *target;
        let Some(transfer) = &start.pending_merge_back_transfer else {
            return Ok(None);
        };
        let transfer_id = required(transfer, "id");
        let source_thread_id = required(transfer, "sourceThreadId");
        let source = self
            .projection_store
            .get_thread_records(
                source_thread_id,
                &SOURCE_RECORDS,
                ProjectionRecordFilter::default(),
            )
            .await
            .map_err(projection_error(source_thread_id))?;
        let source_run = find(&source.runs, text(&transfer["sourcePoint"], "runId"));
        let Some(source_run) = source_run else {
            return Err(dispatch_error(
                command,
                format!("Pending merge-back transfer {transfer_id} has no resolvable source run."),
            ));
        };
        let source_provider_thread = provider_thread_for_run(&source.provider_threads, source_run);
        let Some(source_provider_thread) = source_provider_thread else {
            return Err(dispatch_error(
                command,
                format!(
                    "Pending merge-back transfer {transfer_id} has no resolvable source provider thread."
                ),
            ));
        };
        target.ensure_context_handoff("fork_delta_context")?;
        let source_runs: Vec<Value> = source
            .runs
            .iter()
            .filter(|run| number(run, "ordinal") <= number(source_run, "ordinal"))
            .cloned()
            .collect();
        let source_run_ids = source_runs
            .iter()
            .map(|run| text(run, "id").map(str::to_owned))
            .collect();
        let raw_items = self
            .read_handoff_items(source_thread_id, Some(source_run_ids))
            .await?;
        let since_boundary = turn_items_since_context_boundary(&source_runs, &raw_items);
        let delta_items: Vec<Value> =
            visible_conversation_items(&source.runs, &source.attempts, since_boundary.turn_items)
                .into_iter()
                .cloned()
                .collect();
        let handoff = self
            .services
            .context_handoff_service
            .prepare_fork_delta(PrepareForkDeltaInput {
                source_thread_id: source_thread_id.to_owned(),
                target_thread_id: target.thread_id().to_owned(),
                target_run_id: start.run_id.clone(),
                transfer_id: Some(transfer_id.to_owned()),
                from_provider_thread_ids: vec![required(source_provider_thread, "id").to_owned()],
                to_provider_thread_id: target.provider_thread_id.to_owned(),
                from_provider_instance_id: required(source_run, "providerInstanceId").to_owned(),
                to_provider_instance_id: target.instance_id().to_owned(),
                covered_run_ordinals: visible_delta_run_ordinals(&source.runs, &delta_items),
                delta_items,
                created_at: start.now.clone(),
            })
            .await
            .map_err(map_dispatch_error(command))?;
        Ok(Some(MergeBack {
            source_run: source_run.clone(),
            handoff,
        }))
    }
}

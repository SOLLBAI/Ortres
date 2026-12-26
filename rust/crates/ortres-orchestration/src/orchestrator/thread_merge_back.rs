use ortres_store::payload_scalars::iso_time;

use super::mode_limit::modes;
use super::prelude::*;

/// The pending merges into `target_thread_id`.
fn pending_merge_backs<'a>(
    target: &'a ThreadRecords,
    target_thread_id: &'a str,
) -> impl Iterator<Item = &'a Value> {
    target.context_transfers.iter().filter(move |transfer| {
        text(transfer, "type") == Some("merge_back")
            && text(transfer, "status") == Some("pending")
            && text(transfer, "targetThreadId") == Some(target_thread_id)
    })
}

impl Orchestrator {
    /// `dispatchThreadMergeBack`.
    pub(crate) async fn dispatch_thread_merge_back(
        &self,
        command: &Value,
        events: &mut Events,
    ) -> Dispatched {
        use ProjectionRecordField as Field;
        let source_thread_id = required(command, "sourceThreadId");
        let target_thread_id = required(command, "targetThreadId");
        let source_point = &command["sourcePoint"];
        let refuse = |cause: String| Err(dispatch_error(command, cause));
        let source = self
            .projection_store
            .get_thread_records(
                source_thread_id,
                &[
                    Field::Runs,
                    Field::Checkpoints,
                    Field::ProviderThreads,
                    Field::ProviderTurns,
                    Field::Attempts,
                    Field::ContextTransfers,
                ],
                ProjectionRecordFilter::default(),
            )
            .await
            .map_err(projection_error(source_thread_id))?;
        // The source is unlocked; validate the modes copied here, not an earlier read.
        self.refuse_above_dispatch_mode_limit(command, source_thread_id, &modes(&source.thread))?;
        let target = self
            .projection_store
            .get_thread_records(
                target_thread_id,
                &[Field::Runs, Field::ContextTransfers],
                ProjectionRecordFilter::default(),
            )
            .await
            .map_err(projection_error(target_thread_id))?;

        let lineage = &source.thread["lineage"];
        if text(lineage, "relationshipToParent") != Some("fork")
            || text(lineage, "parentThreadId") != Some(target_thread_id)
        {
            return refuse(format!(
                "Thread {source_thread_id} is not a fork of {target_thread_id}."
            ));
        }
        if !source.thread["deletedAt"].is_null() {
            return refuse(format!("Thread {source_thread_id} was deleted."));
        }
        if !target.thread["deletedAt"].is_null() || !target.thread["archivedAt"].is_null() {
            return refuse(format!("Thread {target_thread_id} is archived or deleted."));
        }
        // Queued runs cannot consume merge-back context. Refuse under the target's command lock
        // before a pending transfer can block its ordinary messages.
        if target
            .runs
            .iter()
            .any(|run| is_active_run(run) || text(run, "status") == Some("queued"))
        {
            return refuse(
                "Finish or stop the target thread's active work and clear its queue before merging back."
                    .to_owned(),
            );
        }
        let from_source =
            |transfer: &&Value| text(transfer, "sourceThreadId") == Some(source_thread_id);
        if !pending_merge_backs(&target, target_thread_id).all(|transfer| from_source(&transfer)) {
            return refuse(format!(
                "Thread {target_thread_id} already has pending context from another side chat or fork. Send a message there first."
            ));
        }

        let Some(source_run) = run_for_source_point(&source, source_point) else {
            return refuse(format!(
                "No stable source run was found for merge-back source {}.",
                required(source_point, "type")
            ));
        };
        let source_status = required(source_run, "status");
        if !matches!(source_status, "completed" | "waiting") {
            return refuse(format!(
                "Merge-back source run {} is {source_status}; only provider-finished runs are supported.",
                required(source_run, "id")
            ));
        }
        let fork_transfer = source.context_transfers.iter().rfind(|transfer| {
            text(transfer, "type") == Some("fork")
                && text(transfer, "sourceThreadId") == Some(target_thread_id)
                && text(transfer, "targetThreadId") == Some(source_thread_id)
        });
        let Some(fork_transfer) = fork_transfer else {
            return refuse(format!(
                "No fork transfer exists between {target_thread_id} and {source_thread_id}."
            ));
        };

        let error = provider_thread_for_run(&source.provider_threads, source_run)
            .is_none()
            .then_some("Source merge-back run has no provider thread.");
        let now = iso_time(&command["createdAt"]).unwrap_or_else(|| self.now());
        let transfer_id = self.services.id_allocator.context_transfer(
            source_thread_id,
            target_thread_id,
            "merge_back",
        );
        let source_instance_id = &source_run["providerInstanceId"];
        let transfer = json!({
            "id": transfer_id,
            "type": "merge_back",
            "sourceThreadId": source_thread_id,
            "targetThreadId": target_thread_id,
            "sourcePoint": context_source_point_for_run(&source, source_run),
            "basePoint": fork_transfer["sourcePoint"],
            "sourceProviderInstanceId": source_instance_id,
            "targetProviderInstanceId": target.thread["modelSelection"]["instanceId"],
            "targetRunId": null,
            "status": "pending",
            "resolution": null,
            "createdBy": command["createdBy"],
            "error": error,
            "createdAt": now,
            "updatedAt": now,
            "consumedAt": null,
        });

        let mut emit = |event_type: &str, payload: Value| {
            self.emit(
                events,
                command,
                json!({
                    "type": event_type,
                    "threadId": target_thread_id,
                    "providerInstanceId": source_instance_id,
                    "occurredAt": now,
                    "payload": payload,
                }),
            );
        };
        for pending_transfer in
            pending_merge_backs(&target, target_thread_id).filter(|transfer| from_source(transfer))
        {
            let superseded = json!({
                "status": "superseded",
                "error": format!("Superseded by merge-back transfer {transfer_id}."),
                "updatedAt": now,
            });
            emit(
                "context-transfer.updated",
                spread(pending_transfer, superseded),
            );
        }
        emit("context-transfer.created", transfer);
        Ok(())
    }
}

#[cfg(test)]
pub(super) mod tests;

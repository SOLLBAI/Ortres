use super::HandoffTarget;
use crate::context_handoff_service::{
    CoveredRunOrdinals, PrepareLegacyImportInput, PrepareProviderHandoffInput,
    ProviderHandoffStrategy,
};
use crate::orchestrator::prelude::*;

/// What a provider that takes the thread over did not see.
pub(super) struct ProviderSwitch {
    /// `providerSwitchCoveredRuns`.
    pub covered_runs: Vec<Value>,
    pub transfer: Value,
    pub handoff: Value,
}

impl Orchestrator {
    /// `providerSwitchHandoff` and its transfer, or `None` when the provider missed nothing.
    pub(super) async fn provider_switch(
        &self,
        target: &HandoffTarget<'_>,
        target_provider_thread: Option<&Value>,
    ) -> Dispatched<Option<ProviderSwitch>> {
        let HandoffTarget {
            command,
            chosen,
            start,
            ..
        } = *target;
        let projection = &chosen.projection;
        let Some(latest_handoff_run) = &start.latest_handoff_run else {
            return Ok(None);
        };
        if !start.is_provider_switch || start.can_resume_across_instances {
            return Ok(None);
        }
        let requires_full_context = start.pending_merge_back_transfer.is_some();
        let target_last_completed_run = target_provider_thread.and_then(|thread| {
            last_delivered_run_for_provider_thread(projection, required(thread, "id"))
        });
        let seen_through = target_last_completed_run
            .filter(|_| !requires_full_context)
            .map_or(0, |run| number(run, "ordinal"));
        let latest_ordinal = number(latest_handoff_run, "ordinal");
        let covered_runs: Vec<Value> = projection
            .runs
            .iter()
            .filter(|run| {
                let ordinal = number(run, "ordinal");
                is_handoff_source_run(run)
                    && ordinal >= start.context_boundary
                    && ordinal > seen_through
                    && ordinal <= latest_ordinal
            })
            .cloned()
            .collect();
        let (Some(first), Some(last)) = (covered_runs.first(), covered_runs.last()) else {
            return Ok(None);
        };
        let covered_run_ordinals = CoveredRunOrdinals {
            from: number(first, "ordinal"),
            to: number(last, "ordinal"),
        };
        let needs_full_context = requires_full_context
            || target_provider_thread.is_none_or(|thread| thread["nativeThreadRef"].is_null());
        let mut items = if needs_full_context && start.context_boundary == 0 {
            self.read_inherited_items(&projection.thread).await?
        } else {
            Vec::new()
        };
        if needs_full_context && start.latest_completed_run.is_some() {
            items.extend(start.legacy_import_items.iter().cloned());
        }
        let covered_run_ids = covered_runs
            .iter()
            .map(|run| text(run, "id").map(str::to_owned))
            .collect();
        items.extend(
            self.read_handoff_items(target.thread_id(), Some(covered_run_ids))
                .await?,
        );
        let transfer_id = self.services.id_allocator.context_transfer(
            target.thread_id(),
            target.thread_id(),
            "provider_handoff",
        );
        target.ensure_context_handoff(if needs_full_context {
            "full_thread_summary"
        } else {
            "delta_context"
        })?;
        let mut from_provider_thread_ids: Vec<String> = Vec::new();
        for provider_thread_id in covered_runs
            .iter()
            .filter_map(|run| text(run, "providerThreadId"))
        {
            if !from_provider_thread_ids
                .iter()
                .any(|id| id == provider_thread_id)
            {
                from_provider_thread_ids.push(provider_thread_id.to_owned());
            }
        }
        let from_provider_instance_id = required(latest_handoff_run, "providerInstanceId");
        let handoff = self
            .services
            .context_handoff_service
            .prepare_provider_handoff(PrepareProviderHandoffInput {
                thread_id: target.thread_id().to_owned(),
                source_thread_id: None,
                target_run_id: start.run_id.clone(),
                transfer_id: Some(transfer_id.clone()),
                from_provider_thread_ids,
                to_provider_thread_id: target.provider_thread_id.to_owned(),
                from_provider_instance_id: from_provider_instance_id.to_owned(),
                to_provider_instance_id: target.instance_id().to_owned(),
                covered_run_ordinals,
                strategy: if needs_full_context {
                    ProviderHandoffStrategy::FullThreadSummary
                } else {
                    ProviderHandoffStrategy::DeltaSinceTargetLastSeen
                },
                items,
                runs: Some(projection.runs.clone()),
                created_at: start.now.clone(),
            })
            .await
            .map_err(map_dispatch_error(command))?;
        let base_point = target_last_completed_run
            .filter(|_| !requires_full_context)
            .map(|run| context_source_point_for_run(projection, run));
        let transfer = json!({
            "id": transfer_id,
            "type": "provider_handoff",
            "sourceThreadId": target.thread_id(),
            "targetThreadId": target.thread_id(),
            "sourcePoint": context_source_point_for_run(projection, latest_handoff_run),
            "basePoint": base_point,
            "sourceProviderInstanceId": from_provider_instance_id,
            "targetProviderInstanceId": target.instance_id(),
            "targetRunId": start.run_id,
            "status": "consumed",
            "resolution": {
                "strategy": if needs_full_context { "portable_context" } else { "delta_context" },
                "contextHandoffId": handoff["id"],
            },
            "createdBy": command["createdBy"],
            "error": null,
            "createdAt": start.now,
            "updatedAt": start.now,
            "consumedAt": start.now,
        });
        Ok(Some(ProviderSwitch {
            covered_runs,
            transfer,
            handoff,
        }))
    }

    /// `legacyImportRecoveryHandoff`: a new provider reads the imported history when no run of the
    /// thread completed to carry it.
    pub(super) async fn legacy_import_recovery_handoff(
        &self,
        target: &HandoffTarget<'_>,
        target_provider_thread: Option<&Value>,
    ) -> Dispatched<Option<Value>> {
        let start = target.start;
        if !start.is_provider_switch
            || start.can_resume_across_instances
            || target_provider_thread.is_some_and(|thread| !thread["nativeThreadRef"].is_null())
            || start.latest_completed_run.is_some()
            || start.legacy_import_items.is_empty()
        {
            return Ok(None);
        }
        self.services
            .context_handoff_service
            .prepare_legacy_import(PrepareLegacyImportInput {
                thread_id: target.thread_id().to_owned(),
                target_run_id: start.run_id.clone(),
                to_provider_thread_id: target.provider_thread_id.to_owned(),
                to_provider_instance_id: target.instance_id().to_owned(),
                items: start.legacy_import_items.clone(),
                created_at: start.now.clone(),
            })
            .await
            .map(Some)
            .map_err(map_dispatch_error(target.command))
    }
}

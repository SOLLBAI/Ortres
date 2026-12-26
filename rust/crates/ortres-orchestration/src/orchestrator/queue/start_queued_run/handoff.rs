use super::QueuedStart;
use super::conversation::QueuedConversation;
use crate::command_policy::ensure_queued_messages::ensure_context_handoff;
use crate::context_handoff_service::{
    CoveredRunOrdinals, PrepareLegacyImportInput, PrepareProviderHandoffInput,
    ProviderHandoffStrategy,
};
use crate::orchestrator::prelude::*;
use crate::orchestrator::queue::QueuedRunStartError;

/// The runs that another provider executed, as the new one is told about them.
pub(super) struct ProviderHandoff<'a> {
    pub transfer_id: String,
    pub record: Value,
    /// `latestHandoffRun`.
    pub latest_run: &'a Value,
}

/// What a queued run hands to its provider before the prompt.
pub(super) struct QueuedHandoff<'a> {
    pub provider: Option<ProviderHandoff<'a>>,
    /// `legacyImportRecoveryHandoff`.
    pub legacy_import: Option<Value>,
    pub covered_runs: Vec<&'a Value>,
    /// `targetLastCompletedRun`: the last run this conversation knows about.
    pub target_last_run: Option<&'a Value>,
    pub needs_full_context: bool,
}

impl QueuedHandoff<'_> {
    /// `activeHandoff`.
    pub(super) fn active(&self) -> Option<&Value> {
        let provider = self.provider.as_ref().map(|handoff| &handoff.record);
        provider.or(self.legacy_import.as_ref())
    }

    /// The `context-transfer.created` payload of `handoff`.
    pub(super) fn transfer(&self, start: &QueuedStart<'_>, handoff: &ProviderHandoff<'_>) -> Value {
        let (projection, now) = (start.projection, start.now);
        let base_point = self
            .target_last_run
            .filter(|_| !self.needs_full_context)
            .map(|run| context_source_point_for_run(projection, run));
        json!({
            "id": handoff.transfer_id,
            "type": "provider_handoff",
            "sourceThreadId": start.thread_id(),
            "targetThreadId": start.thread_id(),
            "sourcePoint": context_source_point_for_run(projection, handoff.latest_run),
            "basePoint": base_point,
            "sourceProviderInstanceId": handoff.latest_run["providerInstanceId"],
            "targetProviderInstanceId": start.instance_id(),
            "targetRunId": start.run_id(),
            "status": "consumed",
            "resolution": {
                "strategy": if self.needs_full_context {
                    "portable_context"
                } else {
                    "delta_context"
                },
                "contextHandoffId": handoff.record["id"],
            },
            "createdBy": start.message["createdBy"],
            "error": null,
            "createdAt": now,
            "updatedAt": now,
            "consumedAt": now,
        })
    }

    /// `handoffTurnItem`: the row that shows the handoff above the prompt.
    pub(super) fn turn_item(&self, start: &QueuedStart<'_>) -> Option<Value> {
        let handoff = self.active()?;
        let mut from_instance_ids: Vec<&Value> = Vec::new();
        let mut from_selections: Vec<&Value> = Vec::new();
        for run in &self.covered_runs {
            let instance_id = &run["providerInstanceId"];
            if !from_instance_ids.contains(&instance_id) {
                from_instance_ids.push(instance_id);
            }
            let selection = &run["modelSelection"];
            match from_selections.iter_mut().find(|known| {
                known["instanceId"] == selection["instanceId"]
                    && known["model"] == selection["model"]
            }) {
                Some(known) => *known = selection,
                None => from_selections.push(selection),
            }
        }
        let signal = format!("context-handoff:{}", required(handoff, "id"));
        Some(json!({
            "id": derive::run_signal_turn_item(start.run_id(), &signal),
            "threadId": start.thread_id(),
            "runId": start.run_id(),
            "nodeId": start.root_node["id"],
            "providerThreadId": handoff["toProviderThreadId"],
            "providerTurnId": null,
            "nativeItemRef": null,
            "parentItemId": null,
            "ordinal": start.ordinal * 100 - 1,
            "status": "completed",
            "title": if self.provider.is_some() {
                "Provider handoff"
            } else {
                "Imported context"
            },
            "startedAt": start.now,
            "completedAt": start.now,
            "updatedAt": start.now,
            "type": "handoff",
            "contextHandoffId": handoff["id"],
            "fromProviderThreadIds": handoff["fromProviderThreadIds"],
            "toProviderThreadId": handoff["toProviderThreadId"],
            "fromProviderInstanceIds": from_instance_ids,
            "toProviderInstanceId": start.instance_id(),
            "fromModelSelections": from_selections,
            "toModel": start.run["modelSelection"]["model"],
            "strategy": handoff["strategy"],
            "summary": handoff["summaryText"],
        }))
    }
}

impl Orchestrator {
    pub(super) async fn queued_handoff<'a>(
        &self,
        start: &QueuedStart<'a>,
        conversation: &QueuedConversation<'a>,
        capabilities: &Value,
    ) -> Result<QueuedHandoff<'a>, QueuedRunStartError> {
        let projection = start.projection;
        let boundary = start.context_boundary;
        let to_provider_thread_id = required(&conversation.provider_thread, "id");
        let target_last_run =
            last_delivered_run_for_provider_thread(projection, to_provider_thread_id);
        let latest_run = projection
            .runs
            .iter()
            .rfind(|run| is_handoff_source_run(run))
            .filter(|latest| {
                !start.fresh_context
                    && conversation.resumed_from.is_none()
                    && text(latest, "providerInstanceId") != Some(start.instance_id())
            });
        let covered_runs: Vec<&Value> = latest_run.map_or_else(Vec::new, |latest| {
            let known = target_last_run.map_or(0, |run| number(run, "ordinal"));
            projection
                .runs
                .iter()
                .filter(|run| {
                    let ordinal = number(run, "ordinal");
                    is_handoff_source_run(run)
                        && ordinal >= boundary
                        && ordinal > known
                        && ordinal <= number(latest, "ordinal")
                })
                .collect()
        });
        let needs_full_context =
            conversation.delivery_provider_thread()["nativeThreadRef"].is_null();
        let legacy_import_items =
            if text(&projection.thread, "historyOrigin") == Some("v1_import") && boundary == 0 {
                self.read_handoff_items(start.thread_id(), Some(vec![None]))
                    .await?
            } else {
                Vec::new()
            };
        let has_completed_run = projection
            .runs
            .iter()
            .any(|run| text(run, "status") == Some("completed"));
        let mut handoff = QueuedHandoff {
            provider: None,
            legacy_import: None,
            covered_runs,
            target_last_run,
            needs_full_context,
        };
        if let Some(latest_run) = latest_run {
            let imported = if has_completed_run {
                legacy_import_items.as_slice()
            } else {
                &[]
            };
            handoff.provider = self
                .queued_provider_handoff(
                    start,
                    &handoff,
                    latest_run,
                    to_provider_thread_id,
                    capabilities,
                    imported,
                )
                .await?;
        }
        if !has_completed_run && needs_full_context && !legacy_import_items.is_empty() {
            let record = self
                .services
                .context_handoff_service
                .prepare_legacy_import(PrepareLegacyImportInput {
                    thread_id: start.thread_id().to_owned(),
                    target_run_id: start.run_id().to_owned(),
                    to_provider_thread_id: to_provider_thread_id.to_owned(),
                    to_provider_instance_id: start.instance_id().to_owned(),
                    items: legacy_import_items,
                    created_at: start.now.to_owned(),
                })
                .await
                .map_err(map_dispatch_error(start.command))?;
            handoff.legacy_import = Some(record);
        }
        Ok(handoff)
    }

    /// `prepareProviderHandoff` for the covered runs. `imported` are the items of the thread from
    /// before Ortres kept runs.
    async fn queued_provider_handoff<'a>(
        &self,
        start: &QueuedStart<'a>,
        handoff: &QueuedHandoff<'a>,
        latest_run: &'a Value,
        to_provider_thread_id: &str,
        capabilities: &Value,
        imported: &[Value],
    ) -> Result<Option<ProviderHandoff<'a>>, QueuedRunStartError> {
        let covered_runs = &handoff.covered_runs;
        let (Some(first), Some(last)) = (covered_runs.first(), covered_runs.last()) else {
            return Ok(None);
        };
        let (thread_id, instance_id) = (start.thread_id(), start.instance_id());
        let transfer_id =
            self.services
                .id_allocator
                .context_transfer(thread_id, thread_id, "provider_handoff");
        let context = &capabilities["context"];
        let supports = |capability: &str| context[capability] == true;
        ensure_context_handoff(
            command_id(start.command),
            thread_id,
            instance_id,
            supports("canConsumeHandoffSummaries"),
            supports("acceptsSyntheticUserContext"),
            supports("supportsDeltaHandoff"),
            supports("supportsFullThreadHandoff"),
            if handoff.needs_full_context {
                "full_thread_summary"
            } else {
                "delta_context"
            },
        )?;
        let mut items = Vec::new();
        if handoff.needs_full_context {
            if start.context_boundary == 0 {
                items = self.read_inherited_items(&start.projection.thread).await?;
            }
            items.extend_from_slice(imported);
        }
        let covered_run_ids = covered_runs
            .iter()
            .map(|run| text(run, "id").map(str::to_owned))
            .collect();
        items.extend(
            self.read_handoff_items(thread_id, Some(covered_run_ids))
                .await?,
        );
        let mut from_provider_thread_ids: Vec<String> = Vec::new();
        for id in covered_runs
            .iter()
            .filter_map(|run| text(run, "providerThreadId"))
        {
            if !from_provider_thread_ids.iter().any(|known| known == id) {
                from_provider_thread_ids.push(id.to_owned());
            }
        }
        let record = self
            .services
            .context_handoff_service
            .prepare_provider_handoff(PrepareProviderHandoffInput {
                thread_id: thread_id.to_owned(),
                source_thread_id: None,
                target_run_id: start.run_id().to_owned(),
                transfer_id: Some(transfer_id.clone()),
                from_provider_thread_ids,
                to_provider_thread_id: to_provider_thread_id.to_owned(),
                from_provider_instance_id: required(latest_run, "providerInstanceId").to_owned(),
                to_provider_instance_id: instance_id.to_owned(),
                covered_run_ordinals: CoveredRunOrdinals {
                    from: number(first, "ordinal"),
                    to: number(last, "ordinal"),
                },
                runs: Some(start.projection.runs.clone()),
                strategy: if handoff.needs_full_context {
                    ProviderHandoffStrategy::FullThreadSummary
                } else {
                    ProviderHandoffStrategy::DeltaSinceTargetLastSeen
                },
                items,
                created_at: start.now.to_owned(),
            })
            .await
            .map_err(map_dispatch_error(start.command))?;
        Ok(Some(ProviderHandoff {
            transfer_id,
            record,
            latest_run,
        }))
    }
}

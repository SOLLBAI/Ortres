//! What a command reads before it decides.

use super::prelude::*;
use crate::context_handoff_service::{
    self, ProjectionStoreError, ThreadRecordField, ThreadRecordStore, read_inherited_handoff_items,
};
use crate::effect_outbox::{EffectOutboxV2Shape, OrchestrationEffectStatusV2};
use crate::orchestrator::projection_in_memory::{apply_to_projection, empty_projection};
use crate::orchestrator::projection_store::{ProjectionStore, Read};
use ortres_store::control_reads::ControlReadError;

fn is_unsettled(status: &OrchestrationEffectStatusV2) -> bool {
    matches!(
        status,
        OrchestrationEffectStatusV2::Pending | OrchestrationEffectStatusV2::Running
    )
}

impl Orchestrator {
    /// `readCommandProjection`: undelivered and active work, without settled tasks and leaf nodes.
    pub(crate) async fn read_command_projection(
        &self,
        thread_id: &str,
        recent: Option<SinceLastCompaction>,
    ) -> Dispatched<ThreadRecords> {
        use ProjectionRecordField as Field;
        let records = self
            .projection_store
            .get_thread_records(
                thread_id,
                &[
                    Field::Runs,
                    Field::Attempts,
                    Field::Nodes,
                    Field::Subagents,
                    Field::ProviderSessions,
                    Field::ProviderThreads,
                    Field::ProviderTurns,
                    Field::RuntimeRequests,
                    Field::Messages,
                    Field::TurnItems,
                    Field::CheckpointScopes,
                    Field::ContextTransfers,
                ],
                ProjectionRecordFilter {
                    turn_item_types: strings(&["user_message", "error"]),
                    message_roles: strings(&["user"]),
                    omit_settled_leaf_nodes: true,
                    omit_settled_subagents: Some(OmitSettledSubagents::All),
                    omit_settled_subagent_records: true,
                    context_transfer_statuses: strings(&["pending"]),
                    since_last_compaction: recent,
                    ..ProjectionRecordFilter::default()
                },
            )
            .await
            .map_err(projection_error(thread_id))?;
        Ok(self.hold_run_awaiting_capture(records).await)
    }

    /// `holdRunAwaitingCapture`: commands decide as if the latest run were still `waiting` until
    /// its turn-end capture commits, since the capture keeps the thread's effect lane.
    async fn hold_run_awaiting_capture(&self, mut projection: ThreadRecords) -> ThreadRecords {
        let Some(latest) = latest_started_run(&projection.runs) else {
            return projection;
        };
        if !self.awaits_checkpoint_capture(latest).await {
            return projection;
        }
        let latest = required(latest, "id").to_owned();
        for run in &mut projection.runs {
            if text(run, "id") == Some(latest.as_str()) {
                *run = spread(run, json!({"status": "waiting", "completedAt": null}));
            }
        }
        projection
    }

    /// `awaitsCheckpointCapture`: a run completes before its turn-end checkpoint capture. Steers
    /// and queued turns advance when the capture commits and repeats the update.
    pub(crate) async fn awaits_checkpoint_capture(&self, run: &Value) -> bool {
        if text(run, "status") != Some("completed") || !run["checkpointId"].is_null() {
            return false;
        }
        let effect_id = format!("effect:checkpoint.capture:{}", required(run, "id"));
        matches!(
            self.services.event_sink.effect_outbox.get(effect_id).await,
            Ok(Some(effect)) if is_unsettled(&effect.status)
        )
    }

    /// `awaitLatestRunCapture`. Call it outside every lock: the capture commits under them.
    pub(super) async fn await_latest_run_capture(&self, thread_id: &str) {
        let records = self
            .projection_store
            .get_thread_records(
                thread_id,
                &[ProjectionRecordField::Runs],
                ProjectionRecordFilter::default(),
            )
            .await;
        let Ok(records) = records else { return };
        let Some(latest) = latest_started_run(&records.runs) else {
            return;
        };
        if self.awaits_checkpoint_capture(latest).await {
            let effect_id = format!("effect:checkpoint.capture:{}", required(latest, "id"));
            let _ = self
                .services
                .event_sink
                .effect_outbox
                .await_settled(effect_id)
                .await;
        }
    }

    /// `awaitsRestartContinuation`.
    pub(crate) async fn awaits_restart_continuation(
        &self,
        run_id: &str,
    ) -> Result<bool, WriteCause> {
        let effect = self
            .services
            .event_sink
            .effect_outbox
            .get(format!("effect:restart-continuation:{run_id}"))
            .await?;
        Ok(effect.is_some_and(|effect| is_unsettled(&effect.status)))
    }

    /// `childAwaitsRestartContinuation`.
    pub(crate) async fn child_awaits_restart_continuation(
        &self,
        runs: &[Value],
        result_run: &Value,
        settled_continuation_of: Option<&str>,
    ) -> Result<bool, WriteCause> {
        let mut pending = false;
        for run in runs {
            let id = required(run, "id");
            if Some(id) != settled_continuation_of
                && (id == required(result_run, "id")
                    || ortres_store::thread_records::run_ran_after(run, result_run))
            {
                pending |= self.awaits_restart_continuation(id).await?;
            }
        }
        Ok(pending)
    }

    /// `notificationTasks`: command reads omit settled tasks, but a completion notice counts its
    /// whole cohort.
    pub(crate) async fn notification_tasks(
        &self,
        thread_id: &str,
        message: &Value,
        loaded: &[Value],
    ) -> Dispatched<Vec<Value>> {
        let Some(delivery) = message.get("delegatedCompletion") else {
            return Ok(loaded.to_vec());
        };
        let records = self
            .projection_store
            .get_thread_records(
                thread_id,
                &[ProjectionRecordField::Subagents],
                ProjectionRecordFilter {
                    subagent_run_ids: strings(&[required(delivery, "parentRunId")]),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await
            .map_err(projection_error(thread_id))?;
        Ok(records.subagents)
    }

    /// `readHandoffItems`: every turn item, or those of `run_ids`, `None` in it standing for the
    /// items without a run.
    pub(crate) async fn read_handoff_items(
        &self,
        thread_id: &str,
        run_ids: Option<Vec<Option<String>>>,
    ) -> Dispatched<Vec<Value>> {
        let records = self
            .projection_store
            .get_thread_records(
                thread_id,
                &[ProjectionRecordField::TurnItems],
                ProjectionRecordFilter {
                    turn_item_run_ids: run_ids,
                    ..ProjectionRecordFilter::default()
                },
            )
            .await
            .map_err(projection_error(thread_id))?;
        Ok(records.turn_items)
    }

    /// `readInheritedItems`.
    pub(crate) async fn read_inherited_items(&self, thread: &Value) -> Dispatched<Vec<Value>> {
        let thread_id = required(thread, "id");
        read_inherited_handoff_items(&self.projection_store, thread)
            .await
            .map_err(|cause| match cause {
                ProjectionStoreError::ThreadNotFound { thread_id: source } => {
                    projection_error(thread_id)(ControlReadError::thread_not_found(&source))
                }
                ProjectionStoreError::Other { cause } => projection_error(thread_id)(cause),
            })
    }

    /// `findThread`. Includes tombstones, which still reserve their id.
    pub(crate) async fn find_thread(&self, thread_id: &str) -> Dispatched<Option<Value>> {
        self.projection_store
            .find_thread(thread_id)
            .await
            .map_err(projection_error(thread_id))
    }

    /// `liveSideChatIds`: side chats live inside their parent, so deleting or archiving the parent
    /// takes them too.
    pub(super) async fn live_side_chat_ids(&self, thread_id: &str) -> Dispatched<Vec<String>> {
        let records = self
            .projection_store
            .get_thread_records(
                thread_id,
                &[ProjectionRecordField::ContextTransfers],
                ProjectionRecordFilter::default(),
            )
            .await;
        let transfers = match records {
            Ok(records) => records.context_transfers,
            Err(ControlReadError::ThreadNotFound(_)) => Vec::new(),
            Err(cause) => return Err(projection_error(thread_id)(cause)),
        };
        let mut side_chat_ids = Vec::new();
        for transfer in transfers {
            if text(&transfer, "type") != Some("fork")
                || text(&transfer, "sourceThreadId") != Some(thread_id)
            {
                continue;
            }
            let child = self
                .projection_store
                .find_thread(required(&transfer, "targetThreadId"))
                .await
                .map_err(projection_error(thread_id))?;
            if let Some(child) = child
                && child["lineage"]["sideChat"] == true
                && child["deletedAt"].is_null()
            {
                side_chat_ids.push(required(&child, "id").to_owned());
            }
        }
        Ok(side_chat_ids)
    }

    /// `getProjectionWithPendingEvents`: the stored thread with this command's own events applied.
    pub(crate) async fn get_projection_with_pending_events(
        &self,
        thread_id: &str,
        events: &Events,
        recent: Option<SinceLastCompaction>,
    ) -> Dispatched<ThreadRecords> {
        let pending: Vec<&Value> = events
            .iter()
            .filter(|event| text(event, "threadId") == Some(thread_id))
            .collect();
        let created = pending
            .iter()
            .find(|event| text(event, "type") == Some("thread.created"));
        let mut projection = match created {
            None => self.read_command_projection(thread_id, recent).await?,
            Some(created) => empty_projection(created),
        };
        for event in pending {
            if text(event, "type") == Some("thread.created")
                && projection.thread["id"] == event["payload"]["id"]
            {
                projection.thread = event["payload"].clone();
                continue;
            }
            projection = apply_to_projection(
                projection,
                event,
                self.services.change_request_hosts.as_ref(),
            );
        }
        Ok(projection)
    }

    /// `nextTurnItemOrdinal`: after the stored items and those of `projection`.
    pub(crate) async fn next_turn_item_ordinal(
        &self,
        projection: &ThreadRecords,
    ) -> Dispatched<i64> {
        let thread_id = required(&projection.thread, "id");
        let next = self
            .projection_store
            .get_next_turn_item_ordinal(thread_id)
            .await
            .map_err(projection_error(thread_id))?;
        Ok(projection.turn_items.iter().fold(next, |ordinal, item| {
            ordinal.max(number(item, "ordinal") + 1)
        }))
    }

    /// `subagentCount`.
    pub(crate) async fn subagent_count(&self, thread_id: &str) -> Dispatched<i64> {
        self.projection_store
            .get_subagent_count(thread_id)
            .await
            .map_err(projection_error(thread_id))
    }

    /// `appOwnedSubagentParentThreadId`. Lineage and fork origin never change, so this needs no
    /// lock.
    pub(crate) async fn app_owned_subagent_parent_thread_id(
        &self,
        child_thread_id: &str,
    ) -> Read<Option<String>> {
        let child = self.projection_store.get_thread(child_thread_id).await?;
        let lineage = &child["lineage"];
        Ok(
            if text(lineage, "relationshipToParent") == Some("subagent")
                && text(&child["forkedFrom"], "type") == Some("node")
            {
                text(lineage, "parentThreadId").map(str::to_owned)
            } else {
                None
            },
        )
    }

    /// `stopReachedRun`: late tool calls and restart continuations must not outlive Stop.
    pub(crate) async fn stop_reached_run(
        &self,
        command: &Value,
        thread_id: &str,
        run_id: &str,
    ) -> Dispatched<bool> {
        self.projection_store
            .has_run_interrupt_request(thread_id, run_id)
            .await
            .map_err(map_dispatch_error(command))
    }
}

impl ThreadRecordStore for ProjectionStore {
    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [ThreadRecordField],
        turn_item_run_ids: Option<Vec<Option<String>>>,
    ) -> BoxFuture<'a, Result<context_handoff_service::ThreadRecords, ProjectionStoreError>> {
        Box::pin(async move {
            let fields: Vec<ProjectionRecordField> = fields
                .iter()
                .map(|field| match field {
                    ThreadRecordField::Runs => ProjectionRecordField::Runs,
                    ThreadRecordField::Attempts => ProjectionRecordField::Attempts,
                    ThreadRecordField::TurnItems => ProjectionRecordField::TurnItems,
                })
                .collect();
            let filter = ProjectionRecordFilter {
                turn_item_run_ids,
                ..ProjectionRecordFilter::default()
            };
            let records = ProjectionStore::get_thread_records(self, thread_id, &fields, filter)
                .await
                .map_err(|cause| match cause {
                    ControlReadError::ThreadNotFound(missing) => {
                        ProjectionStoreError::ThreadNotFound {
                            thread_id: missing.thread_id,
                        }
                    }
                    cause @ ControlReadError::Read(_) => ProjectionStoreError::Other {
                        cause: cause.to_string(),
                    },
                })?;
            Ok(context_handoff_service::ThreadRecords {
                thread: records.thread,
                runs: records.runs,
                attempts: records.attempts,
                turn_items: records.turn_items,
            })
        })
    }
}

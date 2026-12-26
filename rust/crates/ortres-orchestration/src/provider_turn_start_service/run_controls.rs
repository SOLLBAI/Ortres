//! `makeRunControls`: what the run asks about itself while its provider turn is live.

use std::sync::Arc;

use futures::future::BoxFuture;
use ortres_provider::provider_core::server_id_allocator::derive;
use ortres_store::control_reads::ProjectionStoreV2Error;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};

use super::inputs::{ProviderTurnStartProjections, ProviderTurnStartRecords};
use crate::orchestrator::helpers::text;
use crate::run_execution_service::interrupt_lost_tool_calls::LoadUnsettledWork;
use crate::run_execution_service::{
    InheritedBackgroundTurnItemRoute, Load, SelectInheritedBackgroundTurnItemsInput, UnsettledWork,
    select_inherited_background_turn_items,
};

/// Holds ids only: the run keeps it until its background work drains, so records in here would
/// keep the thread's whole history in memory.
pub(super) struct RunControls {
    pub(super) projections: Arc<dyn ProviderTurnStartProjections>,
    pub(super) records: Arc<dyn ProviderTurnStartRecords>,
    pub(super) thread_id: String,
    pub(super) run_id: String,
    pub(super) attempt_id: String,
    pub(super) provider_thread_id: String,
    pub(super) run_ordinal: i64,
    pub(super) worktree_path: Option<String>,
    pub(super) inherited_background_turn_items: Vec<InheritedBackgroundTurnItemRoute>,
}

impl RunControls {
    async fn is_current_attempt_in(
        &self,
        statuses: &[&str],
    ) -> Result<bool, ProjectionStoreV2Error> {
        let run = self.records.get_run(&self.thread_id, &self.run_id).await?;
        Ok(run.is_some_and(|run| {
            text(&run, "activeAttemptId") == Some(self.attempt_id.as_str())
                && text(&run, "status").is_some_and(|status| statuses.contains(&status))
        }))
    }

    pub(super) async fn is_current_attempt_in_status(
        &self,
        expected_status: &str,
    ) -> Result<bool, ProjectionStoreV2Error> {
        self.is_current_attempt_in(&[expected_status]).await
    }

    fn load<T, F>(self: &Arc<Self>, read: fn(Arc<Self>) -> F) -> Load<T>
    where
        F: Future<Output = T> + Send + 'static,
        T: 'static,
    {
        let controls = Arc::clone(self);
        Arc::new(move || Box::pin(read(Arc::clone(&controls))) as BoxFuture<'static, T>)
    }

    pub(super) fn load_inherited_background_turn_items<E: 'static>(
        self: &Arc<Self>,
    ) -> Load<Result<Vec<InheritedBackgroundTurnItemRoute>, E>> {
        self.load(|controls| async move {
            let thread_id = &controls.thread_id;
            let current = (controls.projections)
                .get_runtime_recovery_projection(thread_id)
                .await;
            Ok(match current {
                Ok(current) => select_inherited_background_turn_items(
                    SelectInheritedBackgroundTurnItemsInput {
                        thread_id,
                        current_provider_thread_id: &controls.provider_thread_id,
                        current_run_ordinal: controls.run_ordinal,
                        runs: &current.runs,
                        turn_items: &current.turn_items,
                    },
                ),
                Err(_) => controls.inherited_background_turn_items.clone(),
            })
        })
    }

    pub(super) fn should_start_provider_turn(
        self: &Arc<Self>,
    ) -> Load<Result<bool, ProjectionStoreV2Error>> {
        self.load(|controls| async move { controls.is_current_attempt_in_status("running").await })
    }

    pub(super) fn should_finalize_run(
        self: &Arc<Self>,
    ) -> Load<Result<bool, ProjectionStoreV2Error>> {
        self.load(|controls| async move {
            controls
                .is_current_attempt_in(&["starting", "running"])
                .await
        })
    }

    pub(super) fn has_unpaired_run_interrupt_request(self: &Arc<Self>) -> Load<bool> {
        self.load(|controls| async move {
            let signal = |signal| derive::run_signal_turn_item(&controls.run_id, signal);
            let (request, result) = (signal("interrupt-request"), signal("interrupt-result"));
            let unpaired = (controls.records).has_unpaired_run_interrupt_request(
                &controls.thread_id,
                &request,
                &result,
            );
            unpaired.await.unwrap_or(false)
        })
    }

    pub(super) fn has_workspace_moved(self: &Arc<Self>) -> Load<bool> {
        self.load(|controls| async move {
            let current = (controls.projections)
                .get_runtime_recovery_projection(&controls.thread_id)
                .await;
            current.is_ok_and(|current| {
                text(&current.thread, "worktreePath") != controls.worktree_path.as_deref()
            })
        })
    }

    pub(super) fn load_unsettled_work(self: &Arc<Self>) -> LoadUnsettledWork {
        let controls = Arc::clone(self);
        Arc::new(move |thread_id, node_ids| {
            let records = Arc::clone(&controls.records);
            Box::pin(async move {
                let filter = ProjectionRecordFilter {
                    node_ids: Some(node_ids.clone()),
                    subagent_ids: Some(node_ids),
                    turn_item_statuses: Some(
                        ["pending", "running", "waiting"].map(str::to_owned).into(),
                    ),
                    ..ProjectionRecordFilter::default()
                };
                let fields = [
                    ProjectionRecordField::Subagents,
                    ProjectionRecordField::Nodes,
                    ProjectionRecordField::TurnItems,
                ];
                let unsettled = records.get_thread_records(&thread_id, &fields, filter);
                match unsettled.await {
                    Ok(records) => Ok(UnsettledWork {
                        subagents: records.subagents,
                        nodes: records.nodes,
                        turn_items: records.turn_items,
                    }),
                    Err(ProjectionStoreV2Error::ThreadNotFound(_)) => Ok(UnsettledWork::default()),
                    Err(error) => Err(error),
                }
            })
        })
    }

    pub(super) fn load_run_interrupt_reason(self: &Arc<Self>) -> Load<Option<String>> {
        self.load(|controls| async move {
            let filter = ProjectionRecordFilter {
                turn_item_types: Some(vec!["run_interrupt_request".to_owned()]),
                turn_item_run_ids: Some(vec![Some(controls.run_id.clone())]),
                ..ProjectionRecordFilter::default()
            };
            let fields = [ProjectionRecordField::TurnItems];
            let read = (controls.records).get_thread_records(&controls.thread_id, &fields, filter);
            let records = read.await.ok()?;
            let request = (records.turn_items.iter())
                .find(|item| text(item, "type") == Some("run_interrupt_request"))?;
            text(request, "message").map(str::to_owned)
        })
    }
}

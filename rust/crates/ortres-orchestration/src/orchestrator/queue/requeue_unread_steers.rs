use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `requeueUnreadSteers`: a steer still pending after its run ended was never read, so it runs
    /// next. `run_ids` limits it to the steers of these runs.
    pub(crate) async fn requeue_unread_steers(
        &self,
        thread_id: &str,
        run_ids: Option<Vec<String>>,
    ) -> Dispatched {
        let records = self
            .projection_store
            .get_thread_records(
                thread_id,
                &[ProjectionRecordField::TurnItems],
                ProjectionRecordFilter {
                    turn_item_types: strings(&["user_message"]),
                    turn_item_statuses: strings(&["pending"]),
                    turn_item_run_ids: run_ids.map(|ids| ids.into_iter().map(Some).collect()),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await
            .map_err(projection_error(thread_id))?;
        let unread: Vec<Value> = records
            .turn_items
            .into_iter()
            .filter(|item| {
                matches!(
                    text(item, "inputIntent"),
                    Some("steer" | "promoted_queued_to_steer")
                )
            })
            .collect();
        if unread.is_empty() {
            return Ok(());
        }
        self.requeue_steers(thread_id, unread).await
    }

    /// The rest of `requeueUnreadSteers`, from `unread` on.
    async fn requeue_steers(&self, thread_id: &str, unread: Vec<Value>) -> Dispatched {
        let _ = (thread_id, unread);
        Err(unported_system("requeueUnreadSteers"))
    }
}

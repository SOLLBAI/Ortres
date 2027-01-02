use ortres_provider::provider_core::server_provider_continuation_requests::{
    ContinuationDelivery, DelegatedCompletion, ProviderContinuationRequest,
};

use crate::notification_mailbox::is_undelivered_mailbox_steer;
use crate::orchestrator::message::delegated_completion::mailbox_of;
use crate::orchestrator::prelude::*;

impl Orchestrator {
    /// `offerDelegatedCompletionDeliveries`.
    pub(crate) async fn offer_delegated_completion_deliveries(
        &self,
        thread_id: &str,
    ) -> Dispatched {
        let projection = self
            .projection_store
            .get_thread_records(
                thread_id,
                &[ProjectionRecordField::Runs],
                ProjectionRecordFilter::default(),
            )
            .await
            .map_err(projection_error(thread_id))?;
        self.offer_deliveries_of(thread_id, &projection.runs).await
    }

    /// Offers the wakes that `runs`, all runs of the thread, hold.
    pub(crate) async fn offer_deliveries_of(&self, thread_id: &str, runs: &[Value]) -> Dispatched {
        for run in runs {
            if !run["delegatedCompletion"]["delivery"].is_null() {
                self.offer_delegated_completion_delivery(thread_id, required(run, "id"), None)
                    .await?;
            }
        }
        Ok(())
    }

    /// `offerDelegatedCompletionDelivery`: asks the worker of the parent's provider to send the
    /// wake that `parent_run_id` holds, unless its message was already received.
    pub(crate) async fn offer_delegated_completion_delivery(
        &self,
        thread_id: &str,
        parent_run_id: &str,
        delay_ms: Option<u64>,
    ) -> Dispatched {
        use ProjectionRecordField as Field;
        let read = |field: Field, filter| async move {
            self.projection_store
                .get_thread_records(thread_id, &[field], filter)
                .await
                .map_err(projection_error(thread_id))
        };
        let controls = read(
            Field::Runs,
            ProjectionRecordFilter {
                run_ids: strings(&[parent_run_id]),
                ..ProjectionRecordFilter::default()
            },
        )
        .await?;
        let Some(parent_run) = controls.runs.first() else {
            return Ok(());
        };
        let cohort = &parent_run["delegatedCompletion"];
        let delivery = &cohort["delivery"];
        if text(cohort, "disposition") != Some("open")
            || list(delivery, "taskIds").is_empty()
            || !controls.thread["archivedAt"].is_null()
            || !controls.thread["deletedAt"].is_null()
        {
            return Ok(());
        }
        let message_id = required(delivery, "messageId");
        let mut sent = read(
            Field::Messages,
            ProjectionRecordFilter {
                message_ids: strings(&[message_id]),
                ..ProjectionRecordFilter::default()
            },
        )
        .await?;
        if let Some(message) = sent.messages.first().cloned() {
            let Some(run_id) =
                text(&message, "runId").filter(|_| message.get("delegatedCompletion").is_some())
            else {
                return Ok(());
            };
            sent.runs = read(
                Field::Runs,
                ProjectionRecordFilter {
                    run_ids: strings(&[run_id]),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await?
            .runs;
            let attempt_id = sent
                .runs
                .first()
                .and_then(|run| text(run, "activeAttemptId"));
            sent.provider_turns = read(
                Field::ProviderTurns,
                ProjectionRecordFilter {
                    provider_turn_attempt_ids: Some(
                        attempt_id.map(str::to_owned).into_iter().collect(),
                    ),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await?
            .provider_turns;
            if !is_undelivered_mailbox_steer(&mailbox_of(&sent, &message)?, message_id) {
                return Ok(());
            }
        }
        let provider_thread_id = text(parent_run, "providerThreadId");
        let provider_threads = read(
            Field::ProviderThreads,
            ProjectionRecordFilter {
                provider_thread_ids: Some(
                    provider_thread_id.map(str::to_owned).into_iter().collect(),
                ),
                ..ProjectionRecordFilter::default()
            },
        )
        .await?
        .provider_threads;
        let Some(provider_thread) = find(&provider_threads, provider_thread_id) else {
            return Ok(());
        };
        self.services
            .continuation_requests
            .offer(ProviderContinuationRequest {
                delivery: Some(ContinuationDelivery::MessageText),
                delegated_completion: Some(DelegatedCompletion {
                    parent_run_id: parent_run_id.to_owned(),
                    generation: number(delivery, "generation"),
                    message_id: message_id.to_owned(),
                }),
                delay_ms,
                ..ProviderContinuationRequest::new(
                    thread_id,
                    required(provider_thread, "id"),
                    required(provider_thread, "driver"),
                    None,
                )
            });
        Ok(())
    }
}

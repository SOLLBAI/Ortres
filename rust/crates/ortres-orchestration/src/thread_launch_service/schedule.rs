//! Runs a preparation in the background, and ends its run when the preparation fails.

use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use ortres_provider::adapter_event::OrchestrationV2ProviderFailureClass;
use ortres_provider::provider_failure_text::{ProviderFailureInput, make_provider_failure};
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::json;

use super::errors::{ThreadLaunchFailure, failure_detail};
use super::prepare::caught;
use super::{PreparationInput, Reservation, ThreadLaunch, ThreadLaunchWorkspaceStrategy};
use crate::event_sink::stream::StreamInput;
use crate::orchestrator::OrchestratorError;
use crate::orchestrator::prelude::{find, text};
use crate::provider_session_manager::fibers::{Interrupt, Stopped};

type Prepared = Result<(), Stopped<ThreadLaunchFailure>>;

/// How long a failure that could not be stored first waits to be stored again.
const FIRST_RETRY_DELAY: Duration = Duration::from_secs(1);
const LONGEST_RETRY_DELAY: Duration = Duration::from_secs(30);

/// `Cause.squash` of why a run gets no workspace, as its failure and the log tell it.
fn cause_detail(stopped: &Stopped<ThreadLaunchFailure>) -> String {
    match stopped {
        Stopped::Interrupted => {
            "Workspace preparation failed: Worktree setup cancelled.".to_owned()
        }
        Stopped::Failed(error) => failure_detail(error),
    }
}

impl ThreadLaunch {
    async fn run_is_preparing(
        &self,
        thread_id: &str,
        run_id: &str,
    ) -> Result<bool, OrchestratorError> {
        let filter = ProjectionRecordFilter {
            run_ids: Some(vec![run_id.to_owned()]),
            ..ProjectionRecordFilter::default()
        };
        let threads = &self.services.threads;
        let current = threads.get_thread_records(thread_id, &[ProjectionRecordField::Runs], filter);
        let runs = current.await?.runs;
        let run = find(&runs, Some(run_id));
        Ok(run.is_some_and(|run| text(run, "status") == Some("preparing")))
    }

    /// `failPreparedRun`. `retry` stops the retries of a failure that could not be stored; without
    /// it there are none.
    pub(super) async fn fail_prepared_run(
        &self,
        command_id: &str,
        thread_id: &str,
        run_id: Option<&str>,
        detail: &str,
        retry: Option<&Interrupt>,
    ) {
        let Some(run_id) = run_id else {
            tracing::warn!(
                command_id,
                thread_id,
                cause = detail,
                "Thread workspace preparation failed"
            );
            return;
        };
        let failure = make_provider_failure(&ProviderFailureInput {
            message: Some(detail),
            class: Some(OrchestrationV2ProviderFailureClass::ValidationError),
            retryable: Some(false),
            ..ProviderFailureInput::default()
        });
        let command = json!({
            "type": "prepared-run.fail",
            "commandId": format!("{command_id}:fail"),
            "threadId": thread_id,
            "runId": run_id,
            "failure": failure,
        });
        let Err(persist_cause) = self.services.threads.dispatch(&command).await else {
            return;
        };
        tracing::warn!(
            command_id,
            thread_id,
            cause = detail,
            %persist_cause,
            "Failed to persist thread workspace preparation failure"
        );
        let Some(interrupt) = retry else {
            return;
        };
        // A full disk rejects this write as well, and nothing else moves the run out of
        // "preparing", so it would hold the thread's queue until a restart. Retry until storage
        // recovers or the run settles another way.
        let persisted = async {
            let mut delay = FIRST_RETRY_DELAY;
            if !self.may_be_preparing(thread_id, run_id).await {
                return;
            }
            while self.services.threads.dispatch(&command).await.is_err()
                && self.may_be_preparing(thread_id, run_id).await
            {
                self.services.clock.sleep(delay).await;
                delay = (delay * 2).min(LONGEST_RETRY_DELAY);
            }
        };
        // This is part of a clean-up; shutdown must still be able to stop it.
        let _: Result<(), Stopped<ThreadLaunchFailure>> = interrupt.run(persisted).await;
    }

    /// The read can fail in the outage that a failure waits out, which says nothing about the run.
    async fn may_be_preparing(&self, thread_id: &str, run_id: &str) -> bool {
        let preparing = self.run_is_preparing(thread_id, run_id).await;
        preparing.unwrap_or(true)
    }

    /// Ends once the run is interrupted or cancelled, or with the error of the events.
    async fn run_interrupted(
        &self,
        thread_id: &str,
        run_id: &str,
        after_sequence: f64,
    ) -> Stopped<ThreadLaunchFailure> {
        let mut updates = self
            .services
            .threads
            .stream_stored_events_from(StreamInput {
                thread_id: Some(thread_id.to_owned()),
                after_sequence: Some(after_sequence),
                event_type: Some("run.updated".to_owned()),
                bounded: false,
            });
        while let Some(stored) = updates.next().await {
            let stored = match stored {
                Ok(stored) => stored,
                Err(error) => return Stopped::Failed(error.into()),
            };
            let event = &stored["event"];
            let run = &event["payload"];
            if text(event, "type") == Some("run.updated")
                && text(run, "id") == Some(run_id)
                && matches!(text(run, "status"), Some("interrupted" | "cancelled"))
            {
                return Stopped::Interrupted;
            }
        }
        futures::future::pending().await
    }

    async fn prepare(
        self: &Arc<Self>,
        input: PreparationInput,
        thread_id: &str,
        run_id: Option<&str>,
        interrupt: &Interrupt,
    ) -> Prepared {
        let has_setup_card = matches!(
            input.workspace_strategy,
            ThreadLaunchWorkspaceStrategy::Worktree { .. }
        ) || input.reused_worktree_base.is_some();
        let fiber = interrupt.fiber();
        let Some(run_id) = run_id.filter(|_| has_setup_card) else {
            return self
                .prepare_in_background(input, thread_id, run_id, fiber)
                .await;
        };
        let threads = &self.services.threads;
        let after_sequence = threads.get_thread_event_sequence(thread_id);
        let read = async {
            let after_sequence = after_sequence.await?;
            let preparing = self.run_is_preparing(thread_id, run_id).await?;
            Ok::<_, OrchestratorError>((after_sequence, preparing))
        };
        let read = interrupt.run::<_, ThreadLaunchFailure>(read).await?;
        let (after_sequence, preparing) = read.map_err(ThreadLaunchFailure::from)?;
        if !preparing {
            return Ok(());
        }
        let prepare_fiber = fiber.0.clone();
        let prepare = self.prepare_in_background(input, thread_id, Some(run_id), fiber);
        let mut prepare = pin!(prepare);
        // `Effect.raceFirst`, whose loser is interrupted and cleans up before it returns.
        tokio::select! {
            biased;
            prepared = &mut prepare => prepared,
            stopped = self.run_interrupted(thread_id, run_id, after_sequence) => {
                prepare_fiber.request_interrupt();
                let _ = prepare.await;
                Err(stopped)
            }
        }
    }

    /// `schedulePreparation`. The reservation is given back once the preparation has ended.
    pub(super) fn schedule_preparation(
        self: &Arc<Self>,
        input: PreparationInput,
        thread_id: String,
        run_id: Option<String>,
        reservation: Reservation,
    ) {
        let launch = Arc::clone(self);
        self.fork(|interrupt| async move {
            let _reservation = reservation;
            let command_id = input.command_id.clone();
            let run_id = run_id.as_deref();
            let prepared = launch.prepare(input, &thread_id, run_id, &interrupt);
            let prepared = caught(prepared).await;
            if let Err(stopped) = prepared {
                let detail = cause_detail(&stopped);
                launch
                    .fail_prepared_run(&command_id, &thread_id, run_id, &detail, Some(&interrupt))
                    .await;
            }
        });
    }
}

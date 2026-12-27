//! `waitForThread`.

use std::time::Duration;

use futures::future;
use futures::stream::{self, BoxStream, StreamExt};
use ortres_provider::provider_core::server_subagent_projection::result_of_run::delegated_task_progress;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::{Value, json};

use super::errors::ThreadManagementError;
use super::reads::ProjectThread;
use super::runs::{is_terminal, latest_restart_continuation, latest_run};
use super::{ThreadManagement, ThreadManagementOrchestrator};
use crate::event_sink::stream::StreamInput;
use crate::orchestrator::OrchestratorError;
use crate::orchestrator::prelude::{find, required, strings, text};

/// `ThreadManagementWaitInput`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ThreadManagementWaitInput {
    pub project_id: String,
    pub thread_id: String,
    pub run_id: Option<String>,
    pub timeout_ms: u64,
    /// Also wait until the thread's own delegated work settles: an ended run still owes the
    /// thread's answer while a child, a background task or a completion delivery will wake it
    /// again, as a delegated task's result does.
    pub until_delegated_work_settled: bool,
    /// Also wait until the run has the result it was asked for. A turn may end without one while
    /// its agent waits to be woken, and submit it from a later turn.
    pub until_output: bool,
    /// End the wait as soon as the thread has a pending question a live answer must unblock.
    pub until_input: bool,
}

/// `ThreadManagementWaitResult`.
#[derive(Debug, Clone, PartialEq)]
pub struct ThreadManagementWaitResult {
    pub thread_id: String,
    pub run: Option<Value>,
    pub timed_out: bool,
    /// Set with `until_input`, when the wait ended on pending live questions (`needsInput`): the
    /// ones to answer before waiting again.
    pub pending_request_ids: Option<Vec<String>>,
    /// With `until_delegated_work_settled`, once settled: the run with the thread's final answer.
    pub result_run: Option<Value>,
}

/// What `evaluate` answers.
struct Evaluated {
    run: Value,
    /// The run was cut, and a restart may still continue it.
    pending: bool,
    settled: bool,
    result_run: Option<Value>,
}

/// One wait, once it is known for which run.
struct Waiting<'a, O> {
    management: &'a ThreadManagement<O>,
    input: &'a ThreadManagementWaitInput,
    selected_run_id: String,
}

impl<O: ThreadManagementOrchestrator> Waiting<'_, O> {
    fn thread(&self) -> ProjectThread<'_> {
        self.input.thread()
    }

    async fn runs(&self) -> Result<Vec<Value>, ThreadManagementError> {
        self.management.runs_of(self.thread()).await
    }

    /// `outcome` and `evaluate`. A restart cuts a run and continues it as a new run. Follow that
    /// chain, so a cut run is not the answer while its continuation is pending.
    async fn evaluate(&self, runs: &[Value]) -> Result<Evaluated, ThreadManagementError> {
        let Some(current) = find(runs, Some(&self.selected_run_id)) else {
            return Err(run_not_found(self.input, &self.selected_run_id));
        };
        let orchestrator = &self.management.services.orchestrator;
        let run = latest_restart_continuation(runs, current);
        let ended = is_terminal(run);
        let pending = ended
            && orchestrator
                .restart_continuation_pending(required(run, "id"))
                .await;
        let owes_output = self.input.until_output
            && text(run, "status") == Some("completed")
            && run.get("outputSchema").is_some()
            && run.get("output").is_none();
        let settled = ended && !pending && !owes_output;
        let result_run = if settled && self.input.until_delegated_work_settled {
            self.delegated_work_result().await?
        } else {
            None
        };
        Ok(Evaluated {
            run: run.clone(),
            pending,
            settled: settled && (!self.input.until_delegated_work_settled || result_run.is_some()),
            result_run,
        })
    }

    async fn delegated_work_result(&self) -> Result<Option<Value>, ThreadManagementError> {
        let records = self
            .management
            .get_project_thread_records(
                self.thread(),
                &[
                    ProjectionRecordField::Runs,
                    ProjectionRecordField::Messages,
                    ProjectionRecordField::Subagents,
                    ProjectionRecordField::ProviderThreads,
                ],
                ProjectionRecordFilter {
                    message_roles: strings(&["user"]),
                    monitor_notifications_only: true,
                    ..ProjectionRecordFilter::default()
                },
            )
            .await?;
        let mut progress = delegated_task_progress(&json!({
            "runs": records.runs,
            "messages": records.messages,
            "subagents": records.subagents,
            "providerThreads": records.provider_threads,
        }));
        let result_run = Some(progress["resultRun"].take()).filter(|run| !run.is_null());
        // A thread rolled back past all its work, with nothing left running, has no answer to wait
        // for.
        if result_run.is_none() && records.runs.iter().all(is_terminal) {
            return Ok(latest_run(&records.runs).cloned());
        }
        if text(&progress, "state") != Some("result_available") {
            return Ok(None);
        }
        let pending = self
            .management
            .services
            .orchestrator
            .delegated_task_result_pending(&self.input.thread_id)
            .await
            .map_err(|cause| self.thread().load_error(cause))?;
        Ok(result_run.filter(|_| !pending))
    }

    /// The questions that end the wait: with `until_input`, those that a live answer must unblock.
    async fn pending_input(
        &self,
        run: &Value,
    ) -> Result<Option<ThreadManagementWaitResult>, ThreadManagementError> {
        if !self.input.until_input {
            return Ok(None);
        }
        let records = self
            .management
            .get_project_thread_records(
                self.thread(),
                &[ProjectionRecordField::RuntimeRequests],
                ProjectionRecordFilter::default(),
            )
            .await?;
        let pending_request_ids: Vec<String> = records
            .runtime_requests
            .iter()
            .filter(|request| {
                text(request, "kind") == Some("user_input")
                    && text(request, "status") == Some("pending")
                    && text(&request["responseCapability"], "type") == Some("live")
            })
            .map(|request| required(request, "id").to_owned())
            .collect();
        Ok(
            (!pending_request_ids.is_empty()).then(|| ThreadManagementWaitResult {
                thread_id: self.input.thread_id.clone(),
                run: Some(run.clone()),
                timed_out: true,
                pending_request_ids: Some(pending_request_ids),
                result_run: None,
            }),
        )
    }

    fn result(&self, current: Evaluated) -> ThreadManagementWaitResult {
        ThreadManagementWaitResult {
            thread_id: self.input.thread_id.clone(),
            run: Some(current.run),
            timed_out: !current.settled,
            pending_request_ids: None,
            result_run: current.result_run,
        }
    }

    /// The answer the thread has now, if it has one.
    async fn answer(&self) -> Result<Option<ThreadManagementWaitResult>, ThreadManagementError> {
        let current = self.evaluate(&self.runs().await?).await?;
        if current.settled {
            return Ok(Some(self.result(current)));
        }
        self.pending_input(&current.run).await
    }

    /// The stored events after which the thread may have an answer.
    fn wakes(&self, after_sequence: f64) -> BoxStream<'static, Result<(), OrchestratorError>> {
        let mut event_types = vec!["run.updated", "thread.deleted"];
        if self.input.until_output {
            event_types.push("run.output-submitted");
        }
        // What delegated work reads besides runs: tasks and their deliveries, and a provider
        // thread's background tasks.
        if self.input.until_delegated_work_settled {
            event_types.extend(["subagent.updated", "provider-thread.updated"]);
        }
        if self.input.until_input {
            event_types.push("runtime-request.updated");
        }
        let events = stream::select_all(event_types.into_iter().map(|event_type| {
            let orchestrator = &self.management.services.orchestrator;
            orchestrator.stream_stored_events_from(StreamInput {
                thread_id: Some(self.input.thread_id.clone()),
                after_sequence: Some(after_sequence),
                event_type: Some(event_type.to_owned()),
                bounded: true,
            })
        }));
        let every_run = self.input.until_delegated_work_settled;
        let selected_run_id = self.selected_run_id.clone();
        events
            .filter_map(move |stored| {
                let wakes = stored.as_ref().map_or(true, |stored| {
                    let (event, run) = (&stored["event"], &stored["event"]["payload"]);
                    every_run
                        || text(event, "type") != Some("run.updated")
                        || text(run, "id") == Some(selected_run_id.as_str())
                        || run.get("restartContinuationOfRunId").is_some()
                });
                future::ready(wakes.then(|| stored.map(|_| ())))
            })
            .boxed()
    }
}

impl ThreadManagementWaitInput {
    fn thread(&self) -> ProjectThread<'_> {
        ProjectThread {
            project_id: &self.project_id,
            thread_id: &self.thread_id,
        }
    }
}

fn run_not_found(input: &ThreadManagementWaitInput, run_id: &str) -> ThreadManagementError {
    ThreadManagementError::RunNotFound {
        thread_id: input.thread_id.clone(),
        run_id: run_id.to_owned(),
    }
}

impl<O: ThreadManagementOrchestrator> ThreadManagement<O> {
    /// The runs of a thread, through `getProjectThreadRecords`.
    pub(super) async fn runs_of(
        &self,
        thread: ProjectThread<'_>,
    ) -> Result<Vec<Value>, ThreadManagementError> {
        let fields = [ProjectionRecordField::Runs];
        let records =
            self.get_project_thread_records(thread, &fields, ProjectionRecordFilter::default());
        Ok(records.await?.runs)
    }

    /// `waitForThread`.
    pub async fn wait_for_thread(
        &self,
        input: &ThreadManagementWaitInput,
    ) -> Result<ThreadManagementWaitResult, ThreadManagementError> {
        let load_error = |cause| input.thread().load_error(cause);
        let orchestrator = &self.services.orchestrator;
        // Taken before the first read, so a run update between that read and the subscription below
        // still replays.
        let after_sequence = orchestrator
            .get_thread_event_sequence(&input.thread_id)
            .await
            .map_err(load_error)?;
        let runs = self.runs_of(input.thread()).await?;
        let selected = match &input.run_id {
            None => latest_run(&runs),
            Some(run_id) => {
                Some(find(&runs, Some(run_id)).ok_or_else(|| run_not_found(input, run_id))?)
            }
        };
        let Some(selected) = selected else {
            return Ok(ThreadManagementWaitResult {
                thread_id: input.thread_id.clone(),
                run: None,
                timed_out: false,
                pending_request_ids: None,
                result_run: None,
            });
        };
        let waiting = Waiting {
            management: self,
            input,
            selected_run_id: required(selected, "id").to_owned(),
        };
        let initial = waiting.evaluate(&runs).await?;
        if initial.settled {
            return Ok(waiting.result(initial));
        }
        if let Some(asked) = waiting.pending_input(&initial.run).await? {
            return Ok(asked);
        }

        // A declined continuation records no event, so its effect settling wakes the wait too.
        let declined = if initial.pending {
            let run_id = required(&initial.run, "id").to_owned();
            stream::once(async move {
                orchestrator.await_restart_continuation(&run_id).await;
                Ok(())
            })
            .boxed()
        } else {
            stream::empty().boxed()
        };
        let mut wakes = stream::select(waiting.wakes(after_sequence), declined);
        let waited = async {
            while let Some(wake) = wakes.next().await {
                wake.map_err(load_error)?;
                if let Some(answer) = waiting.answer().await? {
                    return Ok(Some(answer));
                }
            }
            Ok(None)
        };
        let limit = Duration::from_millis(input.timeout_ms.max(1));
        if let Some(answer) = self.within(limit, waited).await.transpose()?.flatten() {
            return Ok(answer);
        }
        // The run may have reached a terminal status while the timeout was winning the race; the
        // final projection read decides what actually happened, so only a still-active run counts
        // as timed out.
        let last = waiting.evaluate(&waiting.runs().await?).await?;
        if !last.settled
            && let Some(asked) = waiting.pending_input(&last.run).await?
        {
            return Ok(asked);
        }
        Ok(waiting.result(last))
    }
}

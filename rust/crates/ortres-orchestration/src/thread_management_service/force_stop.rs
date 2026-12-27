//! `forceStopThread`.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::errors::ForceStopThreadError;
use super::runs::{is_active_run, latest_active_run, newest};
use super::{
    ThreadManagement, ThreadManagementOrchestrator, ThreadManagementService, ThreadRecords,
};
use crate::orchestrator::OrchestratorError;
use crate::orchestrator::prelude::{number, required, text};
use crate::provider_session_manager::{
    DetachProviderSessionInput, KeepIf, ProviderSessionReleaseReason, ReleaseUnlessBusyInput,
};

const FORCE_STOP_REASON: &str = "Force stopped by user";
const FORCE_STOP_RELEASE_WAIT: Duration = Duration::from_secs(10);

/// The `outcome` of `OrchestrationV2ForceStopThreadResult`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForceStopOutcome {
    /// Its own agent processes were killed.
    Killed,
    /// Its provider session was torn down (killing the agent's process group) or handed to its
    /// newer run.
    Released,
    /// Teardown continues on the server.
    Releasing,
    /// The agent process also works for `shared_with_thread_ids`, so only this thread's turn was
    /// ended.
    Shared,
}

impl ForceStopOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Killed => "killed",
            Self::Released => "released",
            Self::Releasing => "releasing",
            Self::Shared => "shared",
        }
    }
}

/// `OrchestrationV2ForceStopThreadResult`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForceStopThreadResult {
    pub outcome: ForceStopOutcome,
    pub shared_with_thread_ids: Vec<String>,
}

impl ForceStopThreadResult {
    /// As the contract encodes it.
    pub fn to_value(&self) -> Value {
        json!({
            "outcome": self.outcome.as_str(),
            "sharedWithThreadIds": self.shared_with_thread_ids,
        })
    }
}

/// What the kill was decided on.
struct Killed {
    records: ThreadRecords,
    /// The run Force stop acts on.
    target: Option<Value>,
    killed: bool,
}

/// `values` without repeats, in order of first appearance.
fn unique(values: impl Iterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    values.filter(|value| seen.insert(value.clone())).collect()
}

/// The provider threads that belong to the thread itself.
fn own_provider_threads<'a>(
    records: &'a ThreadRecords,
    thread_id: &'a str,
) -> impl Iterator<Item = &'a Value> {
    let threads = records.provider_threads.iter();
    threads.filter(move |thread| text(thread, "appThreadId") == Some(thread_id))
}

/// `laterRunActive`. Settling the target can promote a queued follow-up onto the same session; that
/// run is not Force stop's to end. Only a newer run bound to a provider thread on this session
/// counts. An unreadable thread counts as one, so its sessions are kept.
async fn later_run_active<O: ThreadManagementOrchestrator>(
    orchestrator: &O,
    thread_id: &str,
    provider_session_id: &str,
    through_run_ordinal: i64,
) -> bool {
    let fields = [
        ProjectionRecordField::Runs,
        ProjectionRecordField::ProviderThreads,
    ];
    let records =
        orchestrator.get_thread_records(thread_id, &fields, ProjectionRecordFilter::default());
    let Ok(records) = records.await else {
        return true;
    };
    let on_session: HashSet<&str> = records
        .provider_threads
        .iter()
        .filter(|thread| text(thread, "providerSessionId") == Some(provider_session_id))
        .map(|thread| required(thread, "id"))
        .collect();
    records.runs.iter().any(|run| {
        number(run, "ordinal") > through_run_ordinal
            && is_active_run(run)
            && text(run, "providerThreadId").is_some_and(|id| on_session.contains(id))
    })
}

impl<O: ThreadManagementOrchestrator> ThreadManagement<O> {
    /// Under the thread lock no new run can be created between the check and the kill. The
    /// settlement dispatches, which takes that lock itself, so it runs after release.
    async fn kill_agent(
        &self,
        thread_id: &str,
        run_id: Option<&str>,
    ) -> Result<Killed, ForceStopThreadError> {
        let records = self
            .services
            .orchestrator
            .get_thread_records(
                thread_id,
                &[
                    ProjectionRecordField::Runs,
                    ProjectionRecordField::ProviderThreads,
                    ProjectionRecordField::ProviderTurns,
                ],
                ProjectionRecordFilter::default(),
            )
            .await
            .map_err(|cause| ForceStopThreadError::failed(thread_id, cause))?;
        // The active run, else the latest that started. Queued follow-ups never ran, so they
        // neither count as targets nor supersede the request.
        let target = latest_active_run(&records.runs)
            .or_else(|| {
                let runs = records.runs.iter();
                newest(runs.filter(|run| text(run, "status") != Some("queued")))
            })
            .cloned();
        if run_id.is_some() && run_id != target.as_ref().and_then(|run| text(run, "id")) {
            return Err(ForceStopThreadError {
                thread_id: thread_id.to_owned(),
                superseded: true,
                cause: None,
            });
        }
        // Shared scopes are never tracked per thread, so this only kills the thread's own agent.
        let killed = self.services.agent_scope.kill(thread_id.to_owned()).await;
        Ok(Killed {
            records,
            target,
            killed,
        })
    }

    /// Ends the run as interrupted. A run that already ended may still hold background work;
    /// settling it is a no-op otherwise.
    async fn settle_stopped_run(
        &self,
        thread_id: &str,
        records: &ThreadRecords,
        run: &Value,
    ) -> Result<(), OrchestratorError> {
        let active = is_active_run(run);
        let provider_turn = records.provider_turns.iter().rfind(|turn| {
            turn.get("runAttemptId") == run.get("activeAttemptId")
                && (!active || text(turn, "status") == Some("running"))
        });
        let now = self.services.clock.now();
        let command_id = format!("server:force-stop:{}:{now}", required(run, "id"));
        let command = match provider_turn {
            None if !active => return Ok(()),
            None => json!({
                "type": "run.interrupt",
                "commandId": command_id,
                "threadId": thread_id,
                "runId": run["id"],
                "reason": FORCE_STOP_REASON,
            }),
            Some(turn) => json!({
                "type": "thread.background-work.settle",
                "commandId": command_id,
                "threadId": thread_id,
                "providerThreadId": turn["providerThreadId"],
                "providerTurnId": turn["id"],
                "reason": FORCE_STOP_REASON,
            }),
        };
        self.services.orchestrator.dispatch(&command).await?;
        Ok(())
    }
}

impl<O: ThreadManagementOrchestrator> ThreadManagementService<O> {
    /// `forceStopThread`. Kills the thread's agent for a provider that no longer responds, then
    /// ends its turn as interrupted. Never kills a process other working threads share.
    pub async fn force_stop_thread(
        &self,
        thread_id: &str,
        run_id: Option<&str>,
    ) -> Result<ForceStopThreadResult, ForceStopThreadError> {
        let services = &self.services;
        let Killed {
            records,
            target,
            killed,
        } = services
            .thread_dispatch
            .with_lock(thread_id.to_owned(), self.kill_agent(thread_id, run_id))
            .await?;
        let session_ids = unique(
            own_provider_threads(&records, thread_id)
                .filter_map(|thread| text(thread, "providerSessionId"))
                .map(str::to_owned),
        );
        if let Some(run) = &target {
            self.settle_stopped_run(thread_id, &records, run)
                .await
                .map_err(|cause| ForceStopThreadError::failed(thread_id, cause))?;
        }
        let own_provider_thread_ids: Vec<String> = own_provider_threads(&records, thread_id)
            .map(|thread| required(thread, "id").to_owned())
            .collect();
        let through_run_ordinal = target.as_ref().map_or(0, |run| number(run, "ordinal"));

        let mut shared = false;
        let mut shared_with = Vec::new();
        let mut releases = Vec::new();
        for provider_session_id in session_ids {
            if !services.sessions.is_live(&provider_session_id) {
                continue;
            }
            // Decided just before teardown, so the reply matches what happens to the process.
            let others = services
                .sessions
                .other_working_threads(&provider_session_id, thread_id)
                .await;
            if !others.is_empty() {
                shared_with.extend(others);
                shared = true;
                self.detach(thread_id, provider_session_id);
                continue;
            }
            let keep_if: KeepIf = {
                let orchestrator = Arc::clone(&services.orchestrator);
                let ids = Arc::new((thread_id.to_owned(), provider_session_id.clone()));
                Arc::new(move || {
                    let (orchestrator, ids) = (Arc::clone(&orchestrator), Arc::clone(&ids));
                    Box::pin(async move {
                        let (thread_id, session_id) = ids.as_ref();
                        later_run_active(
                            orchestrator.as_ref(),
                            thread_id,
                            session_id,
                            through_run_ordinal,
                        )
                        .await
                    })
                })
            };
            // The session manager re-checks atomically with turn starts and keeps a session a
            // sibling began using in the meantime.
            let release = services
                .sessions
                .release_unless_busy(ReleaseUnlessBusyInput {
                    provider_session_id: provider_session_id.clone(),
                    own_provider_thread_ids: own_provider_thread_ids.clone(),
                    through_run_ordinal: u64::try_from(through_run_ordinal).unwrap_or(0),
                    // A promoted follow-up may not have marked its turn busy yet.
                    keep_if: Some(keep_if),
                    reason: ProviderSessionReleaseReason::ManualShutdown,
                    detail: Some(FORCE_STOP_REASON.to_owned()),
                });
            let (ended, joined) = oneshot::channel();
            self.layer_scope.fork(async move {
                let _ = ended.send(release.await);
            });
            releases.push((provider_session_id, joined));
        }
        // Teardown waits on the provider's own exit paths; past this bound it keeps going on its
        // own.
        let mut releasing = false;
        for (provider_session_id, joined) in releases {
            let Some(joined) = self.within(FORCE_STOP_RELEASE_WAIT, joined).await else {
                releasing = true;
                continue;
            };
            let released = joined
                .map_err(|cause| ForceStopThreadError::failed(thread_id, cause))?
                .map_err(|cause| ForceStopThreadError::failed(thread_id, cause))?;
            let orchestrator = services.orchestrator.as_ref();
            if !released
                && !later_run_active(
                    orchestrator,
                    thread_id,
                    &provider_session_id,
                    through_run_ordinal,
                )
                .await
            {
                shared = true;
                self.detach(thread_id, provider_session_id);
            }
        }
        Ok(ForceStopThreadResult {
            outcome: if killed {
                ForceStopOutcome::Killed
            } else if shared {
                ForceStopOutcome::Shared
            } else if releasing {
                ForceStopOutcome::Releasing
            } else {
                ForceStopOutcome::Released
            },
            shared_with_thread_ids: unique(shared_with.into_iter()),
        })
    }

    fn detach(&self, thread_id: &str, provider_session_id: String) {
        let thread_id = thread_id.to_owned();
        let detached = self.services.sessions.detach(DetachProviderSessionInput {
            provider_session_id,
            thread_id: thread_id.clone(),
            detail: Some(FORCE_STOP_REASON.to_owned()),
            revoke_mcp_credential: None,
        });
        self.layer_scope.fork(async move {
            if let Err(cause) = detached.await {
                tracing::warn!(thread_id, %cause, "orchestration-v2.force-stop-detach-failed");
            }
        });
    }
}

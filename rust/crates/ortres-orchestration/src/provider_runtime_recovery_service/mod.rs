#![allow(dead_code)]

//! Port of `apps/server/src/orchestration-v2/ProviderRuntimeRecoveryService.ts`: what a server does
//! with the work it lost, when it starts and when it shuts down.
//!
//! Records are encoded contract JSON. Two things differ from Node. A thread that cannot be
//! reconciled is skipped and named in the summary, where Node ends the whole pass. And a pass over
//! several threads stops their provider sessions last: threads share a session, and one that a
//! crash cuts off half way must find the session of the remaining threads as it was.
//!
//! A skipped thread goes on with its turn once a later pass reads it, with two limits. When the
//! server crashed, so that nothing was prepared, and the pass that skipped the thread stopped its
//! session for the other threads on it, the later pass only cancels the run: the store then looks
//! as if the session had stopped before the crash. And a row whose JSON is nested deeper than the
//! 128 levels that serde_json reads, which Node takes, makes every pass skip its thread.

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod branch_tests;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod continuation_tests;
pub mod inputs;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod interruption_tests;
mod reconcile_projection;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod recovery_tests;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(crate) mod test_support;

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use futures::StreamExt;
use futures::future::BoxFuture;
use ortres_shared::server_settings::ServerSettings;
use ortres_store::payload_scalars::format_iso_millis;
use ortres_store::recovery_thread_ids::RecoveryKind;
use ortres_store::thread_projection_wire::TEAM_SESSION_THREAD_TAG;
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::{Value, json};

use self::inputs::{RecoveryEvents, RecoveryOutbox, RecoveryProjections};
use self::reconcile_projection::Reconciled;
use crate::effect_outbox::{
    EffectOutboxError, OrchestrationEffectRequestV2, PendingOrchestrationEffectV2,
};
use crate::effect_worker::error_cause;
use crate::event_sink::write_effect::{WriteCause, WriteWithEffectsInput};
use crate::orchestrator::closure::required;
use crate::orchestrator::helpers::{list, spread, text};
use crate::restart_continuation::{continues_after_restart, restart_continuation_run};
use crate::run_execution_service::{RunExecutionCause, RunExecutionServerSettings};
use crate::sql_client::Clock;

const SHUTDOWN_GROUP_SIZE: usize = 32;
/// Leaves room in the four-reader pool for other shutdown reads.
const PREPARE_CONCURRENCY: usize = 2;

/// `ProviderRuntimeRecoveryError["operation"]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryOperation {
    ReadProjections,
    Reconcile,
    DrainOutbox,
}

impl RecoveryOperation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadProjections => "read-projections",
            Self::Reconcile => "reconcile",
            Self::DrainOutbox => "drain-outbox",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProviderRuntimeRecoveryError {
    pub operation: RecoveryOperation,
    pub thread_id: Option<String>,
    pub cause: RunExecutionCause,
}

impl fmt::Display for ProviderRuntimeRecoveryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let operation = self.operation.as_str();
        write!(
            formatter,
            "Provider runtime recovery failed during {operation}."
        )
    }
}

impl std::error::Error for ProviderRuntimeRecoveryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.cause)
    }
}

/// `new ProviderRuntimeRecoveryError({ operation, threadId, cause })`.
fn failed<Cause: Into<RunExecutionCause>>(
    operation: RecoveryOperation,
    thread_id: Option<&str>,
) -> impl Fn(Cause) -> ProviderRuntimeRecoveryError {
    move |cause| ProviderRuntimeRecoveryError {
        operation,
        thread_id: thread_id.map(str::to_owned),
        cause: cause.into(),
    }
}

fn outbox_cause(error: EffectOutboxError) -> RunExecutionCause {
    let message = json!({ "message": error.to_string() });
    let fields = serde_json::to_value(&error).unwrap_or_default();
    RunExecutionCause(if fields.is_object() {
        spread(&fields, message)
    } else {
        message
    })
}

/// What starts a pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryTrigger {
    Startup,
    Shutdown,
}

impl RecoveryTrigger {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Startup => "startup",
            Self::Shutdown => "shutdown",
        }
    }
}

/// `ProviderRuntimeReconciliationSummary`, and `ProviderRuntimeRecoverySummary` with the same
/// fields.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProviderRuntimeReconciliationSummary {
    pub terminalized_runs: usize,
    pub stopped_sessions: usize,
    pub closed_requests: usize,
    pub retired_effects: u64,
    pub requeued_effects: u64,
    /// The threads that failed twice. Until the next pass takes them again, their lost runs still
    /// say that they run. Node fails recovery instead, before `prepareTrial` in
    /// `serverRuntimeStartup.ts`, so an updated server that cannot read a thread goes back to the
    /// version before. When this is not empty, the caller must therefore fail an update trial.
    /// `runtime_layer/skipped_threads.rs` tells the user.
    pub skipped_threads: Vec<String>,
}

/// What the layer is built from.
pub struct ProviderRuntimeRecoveryServices {
    pub settings: Arc<dyn RunExecutionServerSettings>,
    pub projections: Arc<dyn RecoveryProjections>,
    pub event_sink: Arc<dyn RecoveryEvents>,
    pub outbox: Arc<dyn RecoveryOutbox>,
    pub now: Clock,
}

pub struct ProviderRuntimeRecoveryService {
    services: ProviderRuntimeRecoveryServices,
}

/// `layer`.
pub fn layer(services: ProviderRuntimeRecoveryServices) -> ProviderRuntimeRecoveryService {
    ProviderRuntimeRecoveryService { services }
}

/// What every thread of a pass is reconciled with.
#[derive(Clone, Copy)]
struct Pass<'a> {
    trigger: RecoveryTrigger,
    /// `None` when they cannot be read, which continues nothing.
    settings: Option<&'a ServerSettings>,
    /// Whether the pass stops the provider sessions after its threads.
    sessions_last: bool,
}

/// What the threads of a pass add up to.
#[derive(Default)]
struct Totals {
    summary: ProviderRuntimeReconciliationSummary,
    session_stops: Vec<Value>,
    resends: Vec<PendingOrchestrationEffectV2>,
    cancelled_effect_ids: Vec<String>,
}

impl Totals {
    fn add(&mut self, thread: Reconciled) {
        self.summary.terminalized_runs += thread.terminalized_runs;
        self.summary.closed_requests += thread.closed_requests;
        self.summary.retired_effects += thread.retired_effects;
        self.cancelled_effect_ids
            .extend(thread.cancelled_effect_ids);
        self.resends.extend(thread.resends);
        for stop in thread.session_stops {
            let known =
                |other: &Value| text(&other["payload"], "id") == text(&stop["payload"], "id");
            if !self.session_stops.iter().any(known) {
                self.session_stops.push(stop);
            }
        }
    }
}

/// A team member's run belongs to its team, which resumes it with Continue.
fn is_team_session(thread: &Value) -> bool {
    list(thread, "tags")
        .iter()
        .any(|tag| tag.as_str() == Some(TEAM_SESSION_THREAD_TAG))
}

/// The projects whose own settings say `enabled`.
fn projects_with(settings: &ServerSettings, enabled: bool) -> Vec<String> {
    settings
        .get("projectSettingsOverrides")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter(|(_, overrides)| {
            overrides.get("continueThreadsAfterServerUpdate") == Some(&Value::Bool(enabled))
        })
        .map(|(id, _)| id.clone())
        .collect()
}

impl ProviderRuntimeRecoveryService {
    fn now(&self) -> String {
        format_iso_millis((self.services.now)())
    }

    /// `recover`.
    pub async fn recover(
        &self,
    ) -> Result<ProviderRuntimeReconciliationSummary, ProviderRuntimeRecoveryError> {
        self.reconcile(RecoveryTrigger::Startup).await
    }

    /// `reconcile`. Each thread commits what it changed together with what must follow, so a pass
    /// that is cut off leaves the remaining threads to the next one.
    pub async fn reconcile(
        &self,
        trigger: RecoveryTrigger,
    ) -> Result<ProviderRuntimeReconciliationSummary, ProviderRuntimeRecoveryError> {
        let settings = self.services.settings.get_settings().await.ok();
        let thread_ids = self
            .services
            .projections
            .get_recovery_thread_ids(RecoveryKind::Runtime, None, None)
            .await
            .map_err(failed(RecoveryOperation::ReadProjections, None))?;
        let pass = Pass {
            trigger,
            settings: settings.as_ref(),
            sessions_last: thread_ids.len() > 1,
        };
        let grouped = trigger == RecoveryTrigger::Shutdown && thread_ids.len() > 1;
        let mut totals = Totals::default();
        for group in thread_ids.chunks(if grouped { SHUTDOWN_GROUP_SIZE } else { 1 }) {
            let together = if grouped {
                self.reconcile_group(group, pass).await?
            } else {
                None
            };
            match together {
                Some(threads) => threads.into_iter().for_each(|thread| totals.add(thread)),
                None => self.reconcile_one_by_one(group, pass, &mut totals).await,
            }
            // Eventless outbox cancellations also wait for the group's durable commit.
            self.signal_cancellations(&mut totals).await;
        }
        // Once more, for a fault that has passed. The sessions and the outbox still are as these
        // threads left them.
        let skipped = std::mem::take(&mut totals.summary.skipped_threads);
        if !skipped.is_empty() {
            self.reconcile_one_by_one(&skipped, pass, &mut totals).await;
            self.signal_cancellations(&mut totals).await;
        }
        let Totals {
            mut summary,
            session_stops,
            resends,
            ..
        } = totals;
        summary.stopped_sessions = session_stops
            .iter()
            .filter(|stop| text(&stop["payload"], "status") == Some("stopped"))
            .count();
        if pass.sessions_last && !session_stops.is_empty() {
            let command_id = format!(
                "command:runtime-reconcile:{}:sessions:{}",
                trigger.as_str(),
                self.now()
            );
            self.write(Some(command_id), session_stops, Vec::new())
                .await?;
        }
        let (requeued, cancelled) = self
            .services
            .outbox
            .reconcile_after_process_loss()
            .await
            .map_err(|error| failed(RecoveryOperation::DrainOutbox, None)(outbox_cause(error)))?;
        // After the drain, which cancels every unsettled provider start. A crash before this write
        // leaves the run unstarted, so the next recovery sends it again.
        if !resends.is_empty() {
            self.write(None, Vec::new(), resends).await?;
        }
        summary.retired_effects += cancelled;
        summary.requeued_effects = requeued;
        Ok(summary)
    }

    async fn signal_cancellations(&self, totals: &mut Totals) {
        let cancelled = std::mem::take(&mut totals.cancelled_effect_ids);
        if !cancelled.is_empty() {
            self.services.outbox.signal_cancellations(cancelled).await;
        }
    }

    async fn write(
        &self,
        command_id: Option<String>,
        events: Vec<Value>,
        effects: Vec<PendingOrchestrationEffectV2>,
    ) -> Result<(), ProviderRuntimeRecoveryError> {
        self.services
            .event_sink
            .write_with_effects(WriteWithEffectsInput {
                command_id,
                events,
                effects,
                ..WriteWithEffectsInput::default()
            })
            .await
            .map_err(failed(RecoveryOperation::Reconcile, None))
    }

    /// The threads of a shutdown group in one transaction. `None` when one of them failed: that
    /// undid the others too, so they go one by one.
    async fn reconcile_group(
        &self,
        thread_ids: &[String],
        pass: Pass<'_>,
    ) -> Result<Option<Vec<Reconciled>>, ProviderRuntimeRecoveryError> {
        let mut reconciled = Vec::new();
        let mut thread_failed = false;
        let work: BoxFuture<'_, Result<(), WriteCause>> = Box::pin(async {
            for thread_id in thread_ids {
                match self.reconcile_thread(thread_id, pass).await {
                    Ok(thread) => reconciled.push(thread),
                    Err(error) => {
                        thread_failed = true;
                        return Err(error.into());
                    }
                }
            }
            Ok(())
        });
        let written = self.services.event_sink.with_provider_batch(work).await;
        match written {
            Ok(()) => Ok(Some(reconciled)),
            Err(_) if thread_failed => Ok(None),
            Err(cause) => Err(failed(RecoveryOperation::Reconcile, None)(error_cause(
                cause.as_ref(),
            ))),
        }
    }

    /// One thread that cannot be read or written must not keep the others from recovering.
    async fn reconcile_one_by_one(
        &self,
        thread_ids: &[String],
        pass: Pass<'_>,
        totals: &mut Totals,
    ) {
        for thread_id in thread_ids {
            match self.reconcile_thread(thread_id, pass).await {
                Ok(thread) => totals.add(thread),
                Err(error) => {
                    tracing::error!(
                        thread_id,
                        trigger = pass.trigger.as_str(),
                        operation = error.operation.as_str(),
                        cause = %error.cause,
                        "Skipping a thread that runtime recovery could not reconcile"
                    );
                    totals.summary.skipped_threads.push(thread_id.clone());
                }
            }
        }
    }

    async fn reconcile_thread(
        &self,
        thread_id: &str,
        pass: Pass<'_>,
    ) -> Result<Reconciled, ProviderRuntimeRecoveryError> {
        let projection = self
            .services
            .projections
            .get_runtime_recovery_projection(thread_id)
            .await
            .map_err(failed(RecoveryOperation::ReadProjections, Some(thread_id)))?;
        let thread = &projection.thread;
        let continue_after_restart = !is_team_session(thread)
            && pass.settings.is_some_and(|settings| {
                continues_after_restart(settings, text(thread, "projectId"))
            });
        self.reconcile_projection(projection, pass, continue_after_restart)
            .await
    }

    /// `rewindUnacceptedRuns`. A run is marked running before its provider accepts the prompt, so
    /// only a provider turn of one of its attempts proves the prompt arrived. Recovery treats the
    /// others as never started.
    async fn rewind_unaccepted_runs(
        &self,
        mut projection: ThreadRecords,
    ) -> Result<ThreadRecords, ProviderRuntimeRecoveryError> {
        let mut unaccepted: HashMap<String, Vec<String>> = projection
            .runs
            .iter()
            .filter(|run| match text(run, "status") {
                Some("running") => true,
                Some("starting") => !run["startedAt"].is_null(),
                _ => false,
            })
            .filter_map(|run| {
                let attempt_id = text(run, "activeAttemptId")?;
                Some((required(run, "id").to_owned(), vec![attempt_id.to_owned()]))
            })
            .collect();
        let accept = |unaccepted: &mut HashMap<String, Vec<String>>, turns: &[Value]| {
            unaccepted.retain(|_, attempt_ids| {
                !turns.iter().any(|turn| {
                    text(turn, "runAttemptId")
                        .is_some_and(|id| attempt_ids.iter().any(|attempt_id| attempt_id == id))
                })
            });
        };
        accept(&mut unaccepted, &projection.provider_turns);
        if unaccepted.is_empty() {
            return Ok(projection);
        }
        for attempt in &projection.attempts {
            if let Some(attempt_ids) = unaccepted.get_mut(required(attempt, "runId")) {
                attempt_ids.push(required(attempt, "id").to_owned());
            }
        }
        // The recovery projection omits ended provider turns, such as one a steer replaced.
        let thread_id = required(&projection.thread, "id");
        let ended = self
            .services
            .projections
            .get_thread_records(
                thread_id,
                &[ProjectionRecordField::ProviderTurns],
                ProjectionRecordFilter {
                    provider_turn_attempt_ids: Some(
                        unaccepted.values().flatten().cloned().collect(),
                    ),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await
            .map_err(failed(RecoveryOperation::ReadProjections, Some(thread_id)))?;
        accept(&mut unaccepted, &ended.provider_turns);
        for run in &mut projection.runs {
            if unaccepted.contains_key(required(run, "id")) {
                *run = spread(run, json!({ "status": "starting", "startedAt": null }));
            }
        }
        Ok(projection)
    }

    /// `prepareForShutdown`: leaves each live run its continuation before the providers stop. One
    /// thread that fails keeps only its own.
    pub async fn prepare_for_shutdown(&self) -> Result<(), ProviderRuntimeRecoveryError> {
        let Ok(settings) = self.services.settings.get_settings().await else {
            return Ok(());
        };
        let enabled = settings.get("continueThreadsAfterServerUpdate") == Some(&Value::Bool(true));
        let enabled_projects = projects_with(&settings, true);
        if !enabled && enabled_projects.is_empty() {
            return Ok(());
        }
        let (include, exclude) = if enabled {
            (None, Some(projects_with(&settings, false)))
        } else {
            (Some(enabled_projects), None)
        };
        let thread_ids = self
            .services
            .projections
            .get_recovery_thread_ids(RecoveryKind::RestartContinuations, include, exclude)
            .await
            .map_err(failed(RecoveryOperation::Reconcile, None))?;
        let settings = &settings;
        futures::stream::iter(thread_ids)
            .for_each_concurrent(PREPARE_CONCURRENCY, |thread_id| async move {
                if let Err(error) = self.prepare_continuation(&thread_id, settings).await {
                    tracing::warn!(
                        thread_id,
                        operation = error.operation.as_str(),
                        cause = %error.cause,
                        "Failed to prepare a restart continuation"
                    );
                }
            })
            .await;
        Ok(())
    }

    async fn prepare_continuation(
        &self,
        thread_id: &str,
        settings: &ServerSettings,
    ) -> Result<(), ProviderRuntimeRecoveryError> {
        let projection = self
            .services
            .projections
            .get_runtime_recovery_projection(thread_id)
            .await
            .map_err(failed(RecoveryOperation::ReadProjections, Some(thread_id)))?;
        let thread = &projection.thread;
        if is_team_session(thread) || !continues_after_restart(settings, text(thread, "projectId"))
        {
            return Ok(());
        }
        let projection = self.rewind_unaccepted_runs(projection).await?;
        let Some(run) = restart_continuation_run(&projection, (self.services.now)()) else {
            return Ok(());
        };
        let run_id = required(run, "id");
        let command_id = format!("command:restart-prepare:{run_id}");
        let effect = PendingOrchestrationEffectV2 {
            id: format!("effect:restart-continuation:{run_id}"),
            command_id: command_id.clone(),
            thread_id: thread_id.to_owned(),
            request: OrchestrationEffectRequestV2::ProviderRuntimeContinue {
                source_run_id: run_id.to_owned(),
                process_loss_count: Some(0),
                cause: None,
            },
            available_at: None,
        };
        self.write(Some(command_id), Vec::new(), vec![effect]).await
    }
}

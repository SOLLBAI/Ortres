//! Ports `orchestration-v2/IdleCompactionService.ts` and `IdleCompaction.ts`.

#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::StreamExt;
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2SessionRuntime;
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::{Value, json};

use crate::background_projections::BackgroundProjections;
use crate::orchestrator::helpers::{find, text};
use crate::orchestrator::scope::{self, Scope, ScopeRef};
use crate::provider_session_manager::fibers::{Fiber, FiberScope};
use crate::provider_session_manager::{ProviderSessionClock, ProviderSessionManagerV2Shape};
use crate::pull_request_sync_reactor::support::{Failure, fork_parked, log_skipped};
use crate::pull_request_sync_reactor::{BackgroundOrchestrator, ServerActivation};
use crate::run_execution_service::RunExecutionServerSettings;

mod settings;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
mod window;

use settings::compacts_before_cache_expires;
use window::{idle_compaction_window, latest_run};

/// `IDLE_COMPACTION_TEXT`.
const IDLE_COMPACTION_TEXT: &str = "/compact";

/// What `IdleCompactionService.make` takes from its context.
#[derive(Clone)]
pub struct IdleCompactionServices {
    pub orchestrator: Arc<dyn BackgroundOrchestrator>,
    pub projections: Arc<dyn BackgroundProjections>,
    pub settings: Arc<dyn RunExecutionServerSettings>,
    pub clock: Arc<dyn ProviderSessionClock>,
    pub provider_sessions: Option<Arc<dyn ProviderSessionManagerV2Shape>>,
    pub activation: ServerActivation,
}

/// Beta: when a run completes on a Claude instance set to compact before the cache expires, waits
/// until shortly before its prompt cache expires and sends `/compact` as a visible Ortres turn.
/// Timers live in memory, so a server restart skips compactions that were still waiting. Dropping
/// the service ends them.
pub struct IdleCompactionService {
    services: IdleCompactionServices,
    fibers: ScopeRef,
    _scope: Scope,
}

impl IdleCompactionService {
    pub fn new(services: IdleCompactionServices) -> Self {
        let (scope, fibers) = scope::make();
        Self {
            services,
            fibers,
            _scope: scope,
        }
    }

    pub fn start(&self) {
        let services = self.services.clone();
        fork_parked(&self.fibers, &self.services.activation, async move {
            let mut events = services.orchestrator.stream_domain_events();
            let timers = Timers::new(services);
            let handled = async {
                while let Some(event) = events.next().await {
                    let event = event?;
                    if event["type"] == "run.updated" && event["payload"]["status"] == "completed" {
                        timers.run(&event);
                    }
                }
                Ok(())
            };
            log_skipped("idle compaction event stream failed", None, handled).await;
            // `timers` lives as long as the service, even when the stream ends.
            std::future::pending::<()>().await;
        });
    }
}

/// `FiberMap<ThreadId>`: a newer completed run replaces the waiting timer of its thread.
struct Timers {
    services: IdleCompactionServices,
    scope: FiberScope,
    fibers: Mutex<HashMap<String, Fiber>>,
}

impl Timers {
    fn new(services: IdleCompactionServices) -> Self {
        Self {
            services,
            scope: FiberScope::new(),
            fibers: Mutex::default(),
        }
    }

    fn run(&self, event: &Value) {
        let (Some(thread_id), Some(run_id)) =
            (text(event, "threadId"), text(&event["payload"], "id"))
        else {
            return;
        };
        let mut fibers = self.fibers.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(replaced) = fibers.remove(thread_id) {
            replaced.abort();
        }
        fibers.retain(|_, fiber| !fiber.has_ended());
        let services = self.services.clone();
        let (thread, run_id) = (thread_id.to_owned(), run_id.to_owned());
        let timer = self.scope.fork(async move {
            let compacted = services.compact_when_due(&thread, run_id);
            log_skipped("idle compaction skipped", Some(&thread), compacted).await;
        });
        fibers.insert(thread_id.to_owned(), timer);
    }
}

impl IdleCompactionServices {
    async fn compact_when_due(&self, thread_id: &str, mut run_id: String) -> Result<(), Failure> {
        // Loops after the wait or a retarget: the thread may have moved on.
        loop {
            let settings = self.settings.get_settings().await?;
            let thread = self.projections.get_thread(thread_id).await?;
            if !compacts_before_cache_expires(&settings, &thread) {
                return Ok(());
            }
            let active = text(&thread, "activeProviderThreadId").map(str::to_owned);
            let records = self
                .projections
                .get_thread_records(thread_id, &RECORDS, record_filter(&run_id, active))
                .await?;
            if !compacts_before_cache_expires(&settings, &records.thread) {
                return Ok(());
            }
            // A late update for an earlier run replaced the latest run's timer, so take it over.
            if let Some(latest) = latest_run(&records.runs)
                && latest["status"] == "completed"
                && let Some(latest_id) = text(latest, "id")
                && latest_id != run_id
            {
                run_id = latest_id.to_owned();
                continue;
            }
            let now_ms = self.clock.now();
            let window = idle_compaction_window(&records, now_ms);
            let Some(window) = window.filter(|window| window.run_id == run_id) else {
                return Ok(());
            };
            if let Ok(wait_ms @ 1..) = u64::try_from(window.start_ms - now_ms) {
                self.clock.sleep(Duration::from_millis(wait_ms)).await;
                continue;
            }
            if window.has_native_background_work && self.background_wake_owed(&records).await {
                return Ok(());
            }
            let command = json!({
                "type": "message.dispatch",
                // One compaction per completed run, even across duplicate events.
                "commandId": format!("server:idle-compact:{thread_id}:{run_id}"),
                "messageId": format!("idle-compact:{thread_id}:{run_id}"),
                "threadId": thread_id,
                "text": IDLE_COMPACTION_TEXT,
                "attachments": [],
                "createdBy": "agent",
                "creationSource": "server",
                "idleCompaction": "beforeCacheExpires",
                "dispatchMode": { "type": "start_immediately" },
            });
            self.orchestrator.dispatch(command).await?;
            return Ok(());
        }
    }

    /// An owed wake is about to start its own run; a `/compact` now would get ahead of it.
    async fn background_wake_owed(&self, records: &ThreadRecords) -> bool {
        let Some(sessions) = &self.provider_sessions else {
            return false;
        };
        let Some(provider_thread) = find(
            &records.provider_threads,
            text(&records.thread, "activeProviderThreadId"),
        ) else {
            return false;
        };
        let Some(session_id) = text(provider_thread, "providerSessionId") else {
            return false;
        };
        let Ok(Some(session)) = sessions.get(session_id).await else {
            return false;
        };
        let Some(owed) = session.owes_background_wake(provider_thread.clone()) else {
            return false;
        };
        owed.await
    }
}

const RECORDS: [ProjectionRecordField; 7] = [
    ProjectionRecordField::Runs,
    ProjectionRecordField::Messages,
    ProjectionRecordField::ProviderThreads,
    ProjectionRecordField::ProviderTurns,
    ProjectionRecordField::RuntimeRequests,
    ProjectionRecordField::TurnItems,
    ProjectionRecordField::ContextTransfers,
];

fn record_filter(run_id: &str, active_provider_thread: Option<String>) -> ProjectionRecordFilter {
    let some = |values: &[&str]| Some(values.iter().map(|&value| value.to_owned()).collect());
    // Without an active provider thread there is no session to compact.
    let provider_threads: Vec<String> = active_provider_thread.into_iter().collect();
    ProjectionRecordFilter {
        message_run_ids: some(&[run_id]),
        turn_item_statuses: some(&["pending", "running", "waiting"]),
        // The latest run, active runs that hold background work, and rolled-back runs whose items
        // it ignores.
        run_statuses: some(&["preparing", "starting", "running", "rolled_back"]),
        include_latest_run: true,
        provider_thread_ids: Some(provider_threads.clone()),
        provider_turn_thread_ids: Some(provider_threads),
        latest_provider_turn_usage_only: true,
        runtime_request_statuses: some(&["pending"]),
        context_transfer_statuses: some(&["pending"]),
        ..ProjectionRecordFilter::default()
    }
}

//! When settlement sweeps, and what follows a settled thread.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use futures::StreamExt;
use futures::future::BoxFuture;
use ortres_shared::agent_awareness::background_work_holds_completion;
use ortres_shared::drainable_worker::{DrainableWorker, make_drainable_worker};
use ortres_shared::orchestration_timing::is_orchestration_v2_work_active;
use ortres_shared::project_scripts::{resolve_project_scripts, settle_project_script};
use ortres_store::shell_thread_rows::ShellRowOptions;
use serde_json::Value;
use tokio::sync::{Semaphore, watch};

use super::inputs::{SettleScriptInput, ThreadSettlementServices};
use super::{auto_settlement_settings_key, to_millis};
use crate::no_pull_request_rechecks::{NoPullRequestRechecks, make_no_pull_request_rechecks};
use crate::orchestrator::helpers::{list, text};
use crate::orchestrator::scope::{self, Scope, ScopeRef};
use crate::provider_commit_batch::BoxError;
use crate::pull_request_sync_reactor::QUIET_SYNC_INTERVAL_MS;
use crate::pull_request_sync_reactor::support::{Failure, caught, fork_parked};
use crate::thread_management_service::is_terminal_run_status;

const SWEEP_INTERVAL: Duration = Duration::from_secs(60);
const THREAD_SWEEP_SLOTS: usize = 8;

/// `threadSweepStates`: one sweep per thread at a time; events during a running sweep coalesce into
/// one more pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ThreadSweepState {
    Queued,
    Running,
    Rerun,
}

#[derive(Default)]
pub(super) struct SettlementState {
    /// A shell merge or close sends no event, and the branch lookup caches an open pull request for
    /// a minute, so these threads' next lookup reads the host fresh.
    pub(super) shell_closed_threads: HashSet<String>,
    /// Each summary read can be a host CLI process (one `az` per read on Azure DevOps), so a quiet
    /// open pull request is read on the sync reactor's quiet cadence rather than every sweep.
    pub(super) quiet_open_read_at: HashMap<String, i64>,
    quiet_paused_at_ms: Option<i64>,
    /// Repeated thread.settled retains settledAt; run the action only once per settlement.
    settle_action_run_at: HashMap<String, i64>,
    /// Settled threads whose settle script waits for the last open thread in their worktree.
    held_settle_scripts: HashMap<String, HeldSettleScript>,
    pub(super) no_pull_request_rechecks: NoPullRequestRechecks,
    full_sweep_pending: bool,
    thread_sweep_states: HashMap<String, ThreadSweepState>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct HeldSettleScript {
    worktree_path: String,
    settled_at_ms: i64,
}

/// Another open thread in the worktree may still need what a settle script tears down, so only the
/// last one to leave runs it. Children that leave cleanup to a parent there, archived or not, don't
/// hold it back.
pub(super) fn worktree_used_by_other_thread(thread_id: &str, snapshot: &Value) -> bool {
    let threads = snapshot["threads"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let archived_threads = snapshot["archivedThreads"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let ids: HashSet<&str> = threads
        .iter()
        .chain(archived_threads)
        .filter_map(|thread| text(thread, "id"))
        .collect();
    threads.iter().any(|other| {
        let Some(other_id) = text(other, "id") else {
            return false;
        };
        if other_id == thread_id || other["settledOverride"] == "settled" {
            return false;
        }
        match text(&other["lineage"], "parentThreadId") {
            Some(parent) => !ids.contains(parent),
            None => true,
        }
    })
}

pub(super) struct Settlement {
    pub(super) services: ThreadSettlementServices,
    fibers: ScopeRef,
    /// Never held across an `await`.
    state: Mutex<SettlementState>,
    /// A thread that just stopped must not wait behind a full sweep or another thread's host reads:
    /// clients hold it in Working only briefly, so a late settle makes it appear and then vanish.
    full_sweeps: DrainableWorker<()>,
    thread_sweeps: watch::Sender<usize>,
    thread_sweep_slots: Semaphore,
}

/// `ThreadSettlementServiceV2`. Dropping it ends its sweeps and its timer.
pub struct ThreadSettlementServiceV2 {
    settlement: Arc<Settlement>,
    _fibers: Scope,
}

impl ThreadSettlementServiceV2 {
    /// `make`. Call it on a Tokio runtime.
    pub fn new(services: ThreadSettlementServices) -> Self {
        let (scope, fibers) = scope::make();
        let settlement = Arc::new_cyclic(|settlement: &Weak<Settlement>| Settlement {
            full_sweeps: make_drainable_worker({
                let (settlement, fibers) = (Weak::clone(settlement), fibers.clone());
                move |()| {
                    let (settlement, fibers) = (settlement.upgrade(), fibers.clone());
                    async move {
                        // The worker outlives the scope until its last sweep lets go of the
                        // service.
                        let sweep = async move {
                            if let Some(settlement) = settlement {
                                // Cleared at the start so events during this sweep can request one
                                // follow-up.
                                settlement.state().full_sweep_pending = false;
                                settlement.run_sweep(None, None).await;
                            }
                        };
                        fibers.enclose(sweep).await;
                        Ok(())
                    }
                }
            }),
            services,
            fibers,
            state: Mutex::new(SettlementState {
                no_pull_request_rechecks: make_no_pull_request_rechecks(),
                ..SettlementState::default()
            }),
            thread_sweeps: watch::Sender::new(0),
            thread_sweep_slots: Semaphore::new(THREAD_SWEEP_SLOTS),
        });
        Self {
            settlement,
            _fibers: scope,
        }
    }

    /// `start`. Fails when the settings cannot be read.
    pub async fn start(&self) -> Result<(), BoxError> {
        let services = &self.settlement.services;
        let mut settings_changes = services.settings.subscribe_changes();
        let mut merged_pull_requests = services.pull_requests.subscribe_merges();
        let initial_settings = services.settings.get_settings().await?;
        let mut last_settlement_settings = auto_settlement_settings_key(&initial_settings);
        let fork = |work: BoxFuture<'static, ()>| {
            fork_parked(&self.settlement.fibers, &services.activation, work);
        };

        let settlement = Arc::clone(&self.settlement);
        fork(Box::pin(async move {
            loop {
                settlement.enqueue_full_sweep();
                settlement.full_sweeps.drain().await;
                settlement.services.clock.sleep(SWEEP_INTERVAL).await;
            }
        }));
        let settlement = Arc::clone(&self.settlement);
        fork(Box::pin(async move {
            while let Some(settings) = settings_changes.next().await {
                let key = auto_settlement_settings_key(&settings);
                if key != last_settlement_settings {
                    last_settlement_settings = key;
                    settlement.enqueue_full_sweep();
                }
            }
        }));
        let settlement = Arc::clone(&self.settlement);
        fork(Box::pin(async move {
            while let Some(event) = merged_pull_requests.next().await {
                settlement.run_sweep(Some(&event), None).await;
            }
        }));
        let settlement = Arc::clone(&self.settlement);
        fork(Box::pin(async move {
            let mut refreshes = settlement.services.pull_requests.subscribe_refreshes();
            while refreshes.next().await.is_some() {
                settlement.pause_quiet_reads();
            }
        }));
        let settlement = Arc::clone(&self.settlement);
        fork(Box::pin(async move {
            let mut events = settlement.services.orchestrator.stream_domain_events();
            let handled = async {
                while let Some(event) = events.next().await {
                    settlement.process_event(&event?).await;
                }
                Ok(())
            };
            if let Err(cause) = caught(handled).await {
                tracing::warn!(%cause, "Thread settlement event stream failed");
            }
        }));
        Ok(())
    }

    /// Resolves once no sweep is queued or running.
    pub async fn drain(&self) {
        self.settlement.full_sweeps.drain().await;
        let mut thread_sweeps = self.settlement.thread_sweeps.subscribe();
        let _ = thread_sweeps.wait_for(|running| *running == 0).await;
    }
}

/// `turnItemUpdateCanEndBackgroundWork`.
pub fn turn_item_update_can_end_background_work(item: &Value) -> bool {
    let is_background_type = matches!(
        text(item, "type"),
        Some("command_execution" | "dynamic_tool" | "subagent")
    );
    is_background_type && !is_active(item)
}

fn is_active(row: &Value) -> bool {
    text(row, "status").is_some_and(is_orchestration_v2_work_active)
}

impl Settlement {
    pub(super) fn state(&self) -> MutexGuard<'_, SettlementState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `pauseQuietReads`. A host can finish a merge minutes after the app's merge action and its
    /// refresh, and Azure's updatedAt never moves while open, so pull requests stay on the fast
    /// cadence for a while after. Sweeps that started before the pause fail the same check, so
    /// their reads record nothing.
    pub(super) fn pause_quiet_reads(&self) {
        let now_ms = self.services.clock.now();
        let mut state = self.state();
        state.quiet_paused_at_ms = Some(now_ms);
        state.quiet_open_read_at.clear();
    }

    /// Notes a read, in a sweep that began at `now_ms`, of an open pull request that is quiet.
    pub(super) fn record_quiet_read(&self, read_key: String, now_ms: i64) {
        let mut state = self.state();
        let is_paused = state
            .quiet_paused_at_ms
            .is_some_and(|paused_at_ms| now_ms - paused_at_ms < QUIET_SYNC_INTERVAL_MS);
        if !is_paused {
            state.quiet_open_read_at.insert(read_key, now_ms);
        }
    }

    fn enqueue_full_sweep(&self) {
        if !std::mem::replace(&mut self.state().full_sweep_pending, true) {
            self.full_sweeps.enqueue(());
        }
    }

    fn enqueue_thread(self: &Arc<Self>, thread_id: &str) {
        {
            let mut state = self.state();
            if let Some(sweep) = state.thread_sweep_states.get_mut(thread_id) {
                if *sweep == ThreadSweepState::Running {
                    *sweep = ThreadSweepState::Rerun;
                }
                return;
            }
            let queued = ThreadSweepState::Queued;
            state
                .thread_sweep_states
                .insert(thread_id.to_owned(), queued);
        }
        self.thread_sweeps.send_modify(|running| *running += 1);
        let sweep = ThreadSweep {
            settlement: Arc::clone(self),
            thread_id: thread_id.to_owned(),
            is_open: true,
        };
        self.fibers.fork(sweep.run());
    }

    async fn clean_up_settled_thread(&self, thread_id: &str) {
        if let Err(cause) = caught(self.try_clean_up_settled_thread(thread_id, true)).await {
            tracing::warn!(thread_id, %cause, "cleaning up a settled thread failed");
        }
    }

    /// The thread, while it is live and settled.
    async fn settled_thread(&self, thread_id: &str) -> Result<Option<Value>, Failure> {
        let thread = self.services.projections.get_thread(thread_id).await?;
        let thread =
            thread.ok_or_else(|| Failure::Defect("the thread does not exist".to_owned()))?;
        let is_settled = thread["deletedAt"].is_null() && thread["settledOverride"] == "settled";
        Ok(is_settled.then_some(thread))
    }

    /// Skips settle scripts in shared checkouts where other threads may still work.
    async fn try_clean_up_settled_thread(
        &self,
        thread_id: &str,
        close_terminals: bool,
    ) -> Result<(), Failure> {
        let services = &self.services;
        let held = self.state().held_settle_scripts.remove(thread_id);
        let Some(settled) = self.settled_thread(thread_id).await? else {
            return Ok(());
        };
        if close_terminals {
            services.terminals.close_on_settle(thread_id).await;
        }
        let Some(worktree_path) = text(&settled, "worktreePath") else {
            return Ok(());
        };
        let exists = services.files.exists(PathBuf::from(worktree_path)).await;
        if !exists.map_err(|error| Arc::new(error) as BoxError)? {
            return self.report_skipped_script(&settled, worktree_path).await;
        }
        // Recheck after closing and worktree I/O; only live, settled threads may run scripts.
        let Some(thread) = self.settled_thread(thread_id).await? else {
            return Ok(());
        };
        let Some(settled_at_ms) = to_millis(&thread, "settledAt") else {
            return Ok(());
        };
        if self.state().settle_action_run_at.get(thread_id) == Some(&settled_at_ms) {
            return Ok(());
        }
        // The parent's worktree belongs to the parent; shared-worktree children
        // skip duplicate cleanup there.
        let lineage = &thread["lineage"];
        if lineage["relationshipToParent"] == "subagent"
            && let Some(parent_thread_id) = text(lineage, "parentThreadId")
        {
            let parent = services.projections.get_thread(parent_thread_id).await?;
            if parent.is_some_and(|parent| parent["worktreePath"] == worktree_path) {
                return Ok(());
            }
        }
        // A held script tears down the worktree that held it, never the one its thread moved to.
        let held_in = held
            .filter(|held| held.settled_at_ms == settled_at_ms)
            .map(|held| held.worktree_path);
        if held_in
            .as_deref()
            .is_some_and(|held_in| held_in != worktree_path)
        {
            return Ok(());
        }
        let snapshot = services
            .projections
            .get_shell_snapshot(&ShellRowOptions {
                worktree_path: Some(worktree_path.to_owned()),
                ..ShellRowOptions::default()
            })
            .await?;
        // Stays held: the last thread to leave the worktree retries it.
        if worktree_used_by_other_thread(thread_id, &snapshot) {
            self.state().held_settle_scripts.insert(
                thread_id.to_owned(),
                HeldSettleScript {
                    worktree_path: worktree_path.to_owned(),
                    settled_at_ms,
                },
            );
            return Ok(());
        }
        let input = SettleScriptInput {
            thread_id: thread_id.to_owned(),
            project_id: text(&thread, "projectId").unwrap_or_default().to_owned(),
            worktree_path: worktree_path.to_owned(),
        };
        let completion = services.scripts.run_for_thread(input).await?;
        self.state()
            .settle_action_run_at
            .insert(thread_id.to_owned(), settled_at_ms);
        self.cover_settled_worktree_scripts(thread_id, &snapshot);
        if let Some(completion) = completion {
            tokio::spawn(completion);
        }
        Ok(())
    }

    /// The script that ran covers the queued scripts of the other threads settled in its worktree.
    fn cover_settled_worktree_scripts(&self, thread_id: &str, snapshot: &Value) {
        let mut state = self.state();
        for other in ["threads", "archivedThreads"]
            .into_iter()
            .filter_map(|key| snapshot[key].as_array())
            .flatten()
        {
            let Some(other_id) = text(other, "id") else {
                continue;
            };
            if other_id == thread_id || other["settledOverride"] != "settled" {
                continue;
            }
            let Some(other_settled_at_ms) = to_millis(other, "settledAt") else {
                continue;
            };
            state
                .settle_action_run_at
                .insert(other_id.to_owned(), other_settled_at_ms);
            state.held_settle_scripts.remove(other_id);
        }
    }

    /// A thread that settles, archives, is deleted or moves may be the last one a held script waited
    /// for. The event names only that thread's new state, so every held script re-checks its worktree.
    async fn retry_held_settle_scripts(&self, skip_thread_id: Option<&str>) {
        let held: Vec<String> = self
            .state()
            .held_settle_scripts
            .keys()
            .filter(|thread_id| skip_thread_id != Some(thread_id.as_str()))
            .cloned()
            .collect();
        for thread_id in held {
            if let Err(cause) = caught(self.try_clean_up_settled_thread(&thread_id, false)).await {
                tracing::warn!(thread_id, %cause, "cleaning up a settled thread failed");
            }
        }
    }

    /// A settle script that tears something down would otherwise be skipped with no trace.
    async fn report_skipped_script(
        &self,
        thread: &Value,
        worktree_path: &str,
    ) -> Result<(), Failure> {
        let services = &self.services;
        let project_id = text(thread, "projectId").unwrap_or_default();
        let Some(project) = services.projects.get_shell(project_id).await? else {
            return Ok(());
        };
        let settings = Value::Object(services.settings.get_settings().await?);
        let scripts = resolve_project_scripts(&settings, project_id, list(&project, "scripts"));
        if settle_project_script(&scripts).is_some() {
            let thread_id = text(thread, "id").unwrap_or_default();
            tracing::warn!(
                thread_id,
                worktree_path,
                "settle script skipped: the thread's worktree no longer exists"
            );
        }
        Ok(())
    }

    async fn process_event(self: &Arc<Self>, event: &Value) {
        let Some(thread_id) = text(event, "threadId") else {
            return;
        };
        let payload = &event["payload"];
        let status = text(payload, "status").unwrap_or_default();
        let can_settle = match text(event, "type").unwrap_or_default() {
            "thread.settled" => {
                self.clean_up_settled_thread(thread_id).await;
                self.retry_held_settle_scripts(Some(thread_id)).await;
                return self.enqueue_full_sweep();
            }
            "thread.archived" | "thread.deleted" => {
                self.retry_held_settle_scripts(None).await;
                return self.enqueue_full_sweep();
            }
            "thread.metadata-updated" => {
                self.retry_held_settle_scripts(None).await;
                return;
            }
            "thread.pull-request-link-updated"
            | "thread.pull-request-synced"
            | "thread.issue-synced"
            | "provider-session.detached"
            | "run.background-work-cancelled" => true,
            // Sweep only when the work can have ended: progress updates cannot settle anything.
            "subagent.updated" => !is_active(payload),
            "provider-thread.updated" => {
                !background_work_holds_completion(list(payload, "pendingBackgroundTasks"))
            }
            "turn-item.updated" => {
                if payload["type"] == "command_execution"
                    && !is_active(payload)
                    && self
                        .services
                        .source_control
                        .is_change_request_close_command(text(payload, "input").unwrap_or_default())
                {
                    self.state()
                        .shell_closed_threads
                        .insert(thread_id.to_owned());
                }
                turn_item_update_can_end_background_work(payload)
            }
            "provider-session.updated" => !matches!(status, "starting" | "running"),
            "run.updated" => is_terminal_run_status(status),
            _ => false,
        };
        if can_settle {
            self.enqueue_thread(thread_id);
        }
    }
}

/// `sweepThread`: the fiber that sweeps one thread until no event asks for another pass.
struct ThreadSweep {
    settlement: Arc<Settlement>,
    thread_id: String,
    /// Whether the thread's state is this sweep's.
    is_open: bool,
}

impl ThreadSweep {
    async fn run(mut self) {
        while self.is_open {
            // The slots are never closed.
            let slot = self.settlement.thread_sweep_slots.acquire().await;
            self.set_state(ThreadSweepState::Running);
            self.settlement.run_sweep(None, Some(&self.thread_id)).await;
            drop(slot);
            self.close_unless_rerun();
        }
    }

    fn set_state(&self, sweep: ThreadSweepState) {
        let mut state = self.settlement.state();
        state
            .thread_sweep_states
            .insert(self.thread_id.clone(), sweep);
    }

    fn close_unless_rerun(&mut self) {
        let mut state = self.settlement.state();
        let sweep = state.thread_sweep_states.get(&self.thread_id);
        if sweep != Some(&ThreadSweepState::Rerun) {
            state.thread_sweep_states.remove(&self.thread_id);
            drop(state);
            self.is_open = false;
        }
    }
}

impl Drop for ThreadSweep {
    fn drop(&mut self) {
        if self.is_open {
            let mut state = self.settlement.state();
            state.thread_sweep_states.remove(&self.thread_id);
        }
        self.settlement
            .thread_sweeps
            .send_modify(|running| *running = running.saturating_sub(1));
    }
}

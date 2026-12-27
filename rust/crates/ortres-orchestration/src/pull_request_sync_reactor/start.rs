//! When the reactor sweeps, and what it does at once after an agent's command.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use futures::future::BoxFuture;
use futures::{StreamExt, stream};
use ortres_shared::drainable_worker::{DrainableWorker, make_drainable_worker};
use ortres_shared::orchestration_timing::is_orchestration_v2_work_active;
use ortres_store::thread_pull_requests::visible_thread_pull_requests;
use serde_json::{Value, json};

use super::inputs::PullRequestSyncServices;
use super::native_stack_key_of::SweepScope;
use super::shell_commands::ShellCommands;
use super::support::{Failure, caught, fork_parked, link_key_of};
use crate::orchestrator::helpers::{list, spread, text};
use crate::orchestrator::reactions::thread_reactions::ThreadReactions;
use crate::orchestrator::scope::{self, Scope, ScopeRef};
use crate::thread_management_service::is_terminal_run_status;

const SWEEP_INTERVAL: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FailedRead {
    pub(super) retry_at_ms: i64,
    pub(super) backoff_ms: i64,
}

/// The keys of all but `pending_requests` and `paused_until` are those of a sweep's groups.
#[derive(Default)]
pub(super) struct ReactorState {
    pub(super) last_synced_at: HashMap<String, i64>,
    pub(super) requested: HashSet<String>,
    /// Requests arriving during a host read wait for the next sweep.
    pub(super) pending_requests: HashSet<String>,
    /// PR keys wait in `pending_requests` for one queued sweep, so a burst of links (an agent
    /// linking dozens of pull requests) is read together and shares the summary batches.
    requested_sweep_queued: bool,
    pub(super) retry_stacks: HashSet<String>,
    pub(super) failed_reads: HashMap<String, FailedRead>,
    /// Pull requests the host answered not-found for, or this server cannot read (no CLI, signed
    /// out, unsupported host); they are read on the slow cadence until a read succeeds.
    pub(super) missing: HashSet<String>,
    /// Pause per project and host because credentials are project-specific; leave paused PRs due
    /// until reset.
    pub(super) paused_until: HashMap<String, i64>,
    /// Threads that ran a close command this run, with the commands already read for.
    close_commands: HashMap<String, HashSet<String>>,
}

pub(super) struct Reactor {
    pub(super) services: PullRequestSyncServices,
    shell_commands: ShellCommands,
    fibers: ScopeRef,
    /// Linking and reopening dispatch under the thread's lock, so a busy thread delays only its own
    /// reactions. Refreshes queue with them, so each thread's reactions keep event order.
    thread_reactions: ThreadReactions,
    /// Never held across an `await`.
    state: Mutex<ReactorState>,
    worker: DrainableWorker<SweepScope>,
}

/// `PullRequestSyncReactor`. Dropping it ends its sweeps, its timer and its reactions.
pub struct PullRequestSyncReactor {
    reactor: Arc<Reactor>,
    _fibers: Scope,
}

impl PullRequestSyncReactor {
    /// `make`. Call it on a Tokio runtime. Fails when a host's command pattern is no pattern.
    pub fn new(services: PullRequestSyncServices) -> Result<Self, regex::Error> {
        let shell_commands = ShellCommands::new(Arc::clone(&services.source_control))?;
        let (scope, fibers) = scope::make();
        let reactor = Arc::new_cyclic(|reactor: &Weak<Reactor>| Reactor {
            worker: make_drainable_worker({
                let (reactor, fibers) = (Weak::clone(reactor), fibers.clone());
                move |scope| {
                    let (reactor, fibers) = (reactor.upgrade(), fibers.clone());
                    async move {
                        // The worker outlives the scope until its last sweep lets go of the reactor.
                        let sweep = async move {
                            if let Some(reactor) = reactor {
                                reactor.run_sweep(scope).await;
                            }
                        };
                        fibers.enclose(sweep).await;
                        Ok(())
                    }
                }
            }),
            services,
            shell_commands,
            thread_reactions: ThreadReactions::new(fibers.clone()),
            fibers,
            state: Mutex::default(),
        });
        Ok(Self {
            reactor,
            _fibers: scope,
        })
    }

    /// `start`.
    pub fn start(&self) {
        let services = &self.reactor.services;
        let mut state_changes = stream::select(
            services.pull_requests.subscribe_state_changes(),
            services.git.subscribe_pull_request_state_changes(),
        );
        let fork = |work: BoxFuture<'static, ()>| {
            fork_parked(&self.reactor.fibers, &services.activation, work);
        };
        let reactor = Arc::clone(&self.reactor);
        fork(Box::pin(async move {
            let handled = async {
                while let Some(key) = state_changes.next().await {
                    reactor.request_sync(&key);
                }
                Ok(())
            };
            log_skipped("pull request state change stream failed", None, handled).await;
        }));
        let reactor = Arc::clone(&self.reactor);
        fork(Box::pin(async move {
            let mut events = reactor.services.orchestrator.stream_domain_events();
            let handled = async {
                while let Some(event) = events.next().await {
                    reactor.process_event(&event?).await;
                }
                Ok(())
            };
            log_skipped("pull request sync event stream failed", None, handled).await;
        }));
        let reactor = Arc::clone(&self.reactor);
        fork(Box::pin(async move {
            loop {
                reactor.worker.enqueue(SweepScope::All);
                reactor.worker.drain().await;
                reactor.services.clock.sleep(SWEEP_INTERVAL).await;
            }
        }));
    }

    /// Resolves once no sweep is queued or running.
    pub async fn drain(&self) {
        self.reactor.worker.drain().await;
    }

    /// `requestSync`: forces a reread of `key`, a `ThreadPullRequestKey`, on the next sweep,
    /// including terminal snapshots; rate-limited hosts wait until the pause ends.
    pub fn request_sync(&self, key: &Value) {
        self.reactor.request_sync(key);
    }
}

fn is_active(item: &Value) -> bool {
    text(item, "status").is_some_and(is_orchestration_v2_work_active)
}

impl Reactor {
    pub(super) fn state(&self) -> MutexGuard<'_, ReactorState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn run_sweep(&self, scope: SweepScope) {
        if scope == SweepScope::Requested {
            self.state().requested_sweep_queued = false;
        }
        let sweep: BoxFuture<'_, ()> = Box::pin(async move {
            log_skipped("pull request sync sweep failed", None, self.sweep(scope)).await;
        });
        let shared = async {
            let pull_requests = &self.services.pull_requests;
            pull_requests.with_shared_project_reads(sweep).await;
            Ok(())
        };
        log_skipped("pull request sync sweep failed", None, shared).await;
    }

    fn request_sync(&self, key: &Value) {
        let key = link_key_of(&*self.services.source_control, key);
        let is_queued = {
            let mut state = self.state();
            state.pending_requests.insert(key);
            std::mem::replace(&mut state.requested_sweep_queued, true)
        };
        if !is_queued {
            self.worker.enqueue(SweepScope::Requested);
        }
    }

    async fn process_event(self: &Arc<Self>, event: &Value) {
        let Some(thread_id) = text(event, "threadId") else {
            return;
        };
        let payload = &event["payload"];
        match text(event, "type").unwrap_or_default() {
            "thread.pull-request-link-updated" => {
                let links = std::slice::from_ref(payload);
                self.request_unsynced_links(thread_id, links).await;
            }
            "thread.pull-request-synced" => {
                let links = visible_thread_pull_requests(list(payload, "pullRequests"));
                self.request_unsynced_links(thread_id, &links).await;
            }
            // An agent can merge or close its pull request from a shell with its host's CLI, which
            // sends no merge notification. Read the thread's unmerged links fresh once that command
            // ends, while the agent usually still replies, so settlement can land before the run
            // ends. Read again when the run ends, since `merge --auto` returns before it merges.
            "turn-item.updated" if payload["type"] == "command_execution" => {
                let input = text(payload, "input").unwrap_or_default();
                let has_ended = !is_active(payload);
                let source_control = &self.services.source_control;
                let mut is_new_close = false;
                if source_control.is_change_request_close_command(input) {
                    let mut state = self.state();
                    let ended = state
                        .close_commands
                        .entry(thread_id.to_owned())
                        .or_default();
                    let item_id = text(payload, "id").unwrap_or_default();
                    is_new_close = ended.insert(item_id.to_owned()) || has_ended;
                }
                // Every reaction skips a running command, so only an ended one forks.
                if has_ended {
                    let (reactor, item) = (Arc::clone(self), payload.clone());
                    let owner = thread_id.to_owned();
                    self.thread_reactions.run(thread_id, async move {
                        reactor.link_created_change_requests(&owner, &item).await;
                        reactor.reopen_watched_checks(&owner, &item).await;
                        if is_new_close {
                            reactor.refresh_unmerged_links(&owner).await;
                        }
                    });
                }
            }
            // Settled threads are not swept, so read their links once to settle with fresh status.
            "thread.settled" => self.refresh_in_thread_order(thread_id),
            "run.updated" => {
                let has_ended = text(payload, "status").is_some_and(is_terminal_run_status);
                if has_ended && self.state().close_commands.remove(thread_id).is_some() {
                    self.refresh_in_thread_order(thread_id);
                }
            }
            _ => {}
        }
    }

    fn refresh_in_thread_order(self: &Arc<Self>, thread_id: &str) {
        let (reactor, owner) = (Arc::clone(self), thread_id.to_owned());
        self.thread_reactions.run(thread_id, async move {
            reactor.refresh_unmerged_links(&owner).await;
        });
    }

    async fn refresh_unmerged_links(&self, thread_id: &str) {
        let refreshed = async {
            let projections = &self.services.projections;
            let threads = projections
                .get_threads_with_pull_requests(Some(thread_id), false)
                .await?;
            for thread in &threads {
                for link in visible_thread_pull_requests(list(thread, "pullRequests")) {
                    if matches!(text(&link["snapshot"], "state"), Some("open" | "closed")) {
                        self.request_sync(&link);
                    }
                }
            }
            Ok(())
        };
        let message = "pull request refresh after run skipped";
        log_skipped(message, Some(thread_id), refreshed).await;
    }

    /// A thread's sibling syncs and relinks must not re-read a pull request its project's host
    /// could not find; the slow cadence and explicit refreshes still do.
    async fn request_unsynced_links(&self, thread_id: &str, links: &[Value]) {
        let requested = async {
            let mut unsynced: Vec<&Value> = links.iter().collect();
            unsynced.retain(|link| link["snapshot"].is_null());
            if unsynced.is_empty() {
                return Ok(());
            }
            let has_missing = !self.state().missing.is_empty();
            let threads = if has_missing {
                let projections = &self.services.projections;
                projections
                    .get_threads_with_pull_requests(Some(thread_id), false)
                    .await?
            } else {
                Vec::new()
            };
            let project_id = threads.first().and_then(|thread| text(thread, "projectId"));
            for link in unsynced {
                let is_missing = project_id.is_some_and(|project_id| {
                    let key = link_key_of(&*self.services.source_control, link);
                    self.state()
                        .missing
                        .contains(&format!("{project_id}\0{key}"))
                });
                if !is_missing {
                    self.request_sync(link);
                }
            }
            Ok(())
        };
        let message = "pull request refresh after link update skipped";
        log_skipped(message, None, requested).await;
    }

    /// An agent that opens a pull request from a shell gets it linked as link_pull_request would.
    async fn link_created_change_requests(&self, thread_id: &str, item: &Value) {
        let created = self.shell_commands.change_requests_created_by(
            text(item, "input").unwrap_or_default(),
            text(item, "output").unwrap_or_default(),
        );
        for created in created {
            let key = link_key_of(&*self.services.source_control, &created);
            let item_id = text(item, "id").unwrap_or_default();
            let command = json!({
                "type": "thread.pull-request.link",
                // Stable per command, so a repeated settlement cannot relink one the user unlinked.
                "commandId": format!("server:pr-created-link:{thread_id}:{item_id}:{key}"),
                "threadId": thread_id,
            });
            let command = spread(&spread(&command, created), json!({ "source": "created" }));
            let linked = async { Ok(self.services.orchestrator.dispatch(command).await?) };
            let message = "linking a pull request a command created failed";
            log_skipped(message, Some(thread_id), linked).await;
        }
    }

    /// A push can start new checks, so the thread's watches forget whether checks were running and
    /// hold the thread until they read the pull request again. The run is still going, so the
    /// thread never shows as done in between.
    async fn reopen_watched_checks(&self, thread_id: &str, item: &Value) {
        let input = text(item, "input").unwrap_or_default();
        if !self.shell_commands.is_push_command(input) {
            return;
        }
        let reopened = async {
            let projections = &self.services.projections;
            let threads = projections
                .get_threads_with_pull_requests(Some(thread_id), false)
                .await?;
            let is_answered = threads.iter().any(|thread| {
                let mut links = list(thread, "pullRequests").iter();
                links.any(|link| link["watch"].get("checksPending").is_some())
            });
            if is_answered {
                let item_id = text(item, "id").unwrap_or_default();
                let command = json!({
                    "type": "thread.pull-request-watch.checks-reopen",
                    // Stable per command, so a repeated settlement clears an answer read since only
                    // once.
                    "commandId": format!("server:pr-push-checks:{thread_id}:{item_id}"),
                    "threadId": thread_id,
                });
                self.services.orchestrator.dispatch(command).await?;
            }
            Ok(())
        };
        let message = "reopening a watch's checks after a push failed";
        log_skipped(message, Some(thread_id), reopened).await;
    }
}

/// `Effect.catchCause(logSkipped(message, { threadId }))`.
async fn log_skipped(
    message: &'static str,
    thread_id: Option<&str>,
    work: impl Future<Output = Result<(), Failure>> + Send,
) {
    if let Err(cause) = caught(work).await {
        tracing::warn!(thread_id, %cause, "{message}");
    }
}

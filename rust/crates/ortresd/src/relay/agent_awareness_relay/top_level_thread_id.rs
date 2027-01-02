//! `AgentAwarenessRelay.ts` lines 764–1008: the subagent helpers, retries, the catch-up loop and
//! `start`.

use std::sync::{Arc, Mutex, OnceLock};

use futures::StreamExt;
use serde_json::Value;
use tokio::sync::Notify;
use tokio::task::AbortHandle;

use ortres_shared::agent_awareness::SubagentRequestAwareness;
use ortres_shared::date_time::date_time_make;

use crate::cloud::config::RELAY_URL_SECRET;
use crate::cloud::environment_keys::EnvironmentSigningKey;
use crate::server_activation::{ServerActivation, fork_parked_fiber};

use super::subagent_request::{
    CONFIRM_DELAY_MS, PublishRetry, Relay, SubagentRequest, waiting_approval_id,
};
use super::{
    AgentAwarenessPublishWorker, AgentAwarenessRelayProjects, AgentAwarenessRelaySecrets,
    AgentAwarenessRelayThreads, RELAY_AGENT_ACTIVITY_HEARTBEAT_INTERVAL_MS,
    RELAY_AGENT_ACTIVITY_RETRY_DELAYS_MS, RELAY_AGENT_ACTIVITY_STEADY_RETRY_DELAY_MS, RelayClock,
    RelayFetch, lock, make_agent_awareness_publish_worker,
    resolve_agent_awareness_relay_active_thread_ids, should_publish_agent_awareness_event, text,
};

const STARTUP_DELAY_MS: u64 = 1_000;
const UNLINKED_RETRY_DELAY_MS: u64 = 5_000;
const UNLINKED_RETRY_MAX_DELAY_MS: u64 = 60_000;
const LINKED_RETRY_DELAY_MS: u64 = 5_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SnapshotResult {
    Published,
    Unlinked,
    Disabled,
    Failed,
}

fn is_subagent_or_side_chat(thread: &Value) -> bool {
    text(&thread["lineage"], "relationshipToParent") == Some("subagent")
        || thread["lineage"]["sideChat"] == true
}

impl Relay {
    fn enqueue(&self, thread_id: &str) {
        if let Some(worker) = self.worker.get().and_then(|worker| worker.upgrade()) {
            worker.enqueue(thread_id);
        }
    }

    /// `enqueueThreadPublish`.
    fn enqueue_thread_publish(&self, thread_id: &str) {
        self.cancel_publish_retry(thread_id);
        self.enqueue(thread_id);
    }

    fn cancel_publish_retry(&self, thread_id: &str) {
        let retry = lock(&self.state).publish_retries.remove(thread_id);
        drop(retry);
    }

    pub(super) fn cancel_publish_retries(&self) {
        let retries = std::mem::take(&mut lock(&self.state).publish_retries);
        drop(retries);
    }

    fn forget_subagent_request(&self, child_thread_id: &str) {
        lock(&self.state)
            .subagent_requests
            .retain(|request| request.child_thread_id != child_thread_id);
    }

    async fn find_top_level_thread_id(&self, child: &Value) -> Result<Option<String>, String> {
        let Some(id) = text(child, "id") else {
            return Ok(None);
        };
        let mut seen = std::collections::HashSet::from([id.to_owned()]);
        let mut current = Some(child.clone());
        while let Some(thread) = current
            .as_ref()
            .filter(|thread| is_subagent_or_side_chat(thread))
        {
            let Some(parent_id) = text(&thread["lineage"], "parentThreadId") else {
                return Ok(None);
            };
            if !seen.insert(parent_id.to_owned()) {
                return Ok(None);
            }
            let parent_id = parent_id.to_owned();
            current = self.read_awareness_thread(&parent_id).await?;
        }
        Ok(current.and_then(|thread| text(&thread, "id").map(str::to_owned)))
    }

    pub(super) async fn track_subagent_request(
        &self,
        thread_id: &str,
        thread_shell: Option<&Value>,
    ) -> Result<(), String> {
        let request_id = waiting_approval_id(thread_shell);
        let previous = lock(&self.state)
            .subagent_requests
            .iter()
            .find(|request| request.child_thread_id == thread_id)
            .map(|request| request.top_level_thread_id.clone());
        // An unchanged wait still republishes its parent: a relink catch-up reaches it only here.
        let (Some(thread_shell), Some(request_id)) = (thread_shell, request_id) else {
            if let Some(top_level_thread_id) = previous {
                self.forget_subagent_request(thread_id);
                self.enqueue_thread_publish(&top_level_thread_id);
            }
            return Ok(());
        };
        let top_level_thread_id = match previous {
            Some(id) => Some(id),
            None => self.find_top_level_thread_id(thread_shell).await?,
        };
        let Some(top_level_thread_id) = top_level_thread_id else {
            return Ok(());
        };
        {
            let mut state = lock(&self.state);
            let tracked = (state.subagent_requests.iter_mut())
                .find(|request| request.child_thread_id == thread_id);
            let request = SubagentRequest {
                child_thread_id: thread_id.to_owned(),
                top_level_thread_id: top_level_thread_id.clone(),
                request_id: request_id.to_owned(),
            };
            match tracked {
                Some(tracked) => *tracked = request,
                None => state.subagent_requests.push(request),
            }
        }
        self.enqueue_thread_publish(&top_level_thread_id);
        Ok(())
    }

    /// The map can miss a child's update while publishing is off or the relay is unlinked, so each
    /// waiting child is re-read before its parent is published.
    pub(super) async fn current_subagent_request_for(
        &self,
        top_level_thread_id: &str,
    ) -> Result<Option<SubagentRequestAwareness>, String> {
        let mut pending: Option<SubagentRequestAwareness> = None;
        let children: Vec<String> = lock(&self.state)
            .subagent_requests
            .iter()
            .filter(|entry| entry.top_level_thread_id == top_level_thread_id)
            .map(|entry| entry.child_thread_id.clone())
            .collect();
        for child_id in children {
            let child = self.read_awareness_thread(&child_id).await?;
            let request_id = waiting_approval_id(child.as_ref());
            let (Some(child), Some(request_id)) = (child.as_ref(), request_id) else {
                self.forget_subagent_request(&child_id);
                continue;
            };
            if let Some(entry) = (lock(&self.state).subagent_requests.iter_mut())
                .find(|entry| entry.child_thread_id == child_id)
            {
                request_id.clone_into(&mut entry.request_id);
            }
            let updated_at = text(child, "updatedAt").unwrap_or_default();
            // The newest wait is the one to announce.
            if pending.as_ref().is_none_or(|pending| {
                date_time_make(updated_at) > date_time_make(&pending.updated_at)
            }) {
                pending = Some(SubagentRequestAwareness {
                    request_id: request_id.to_owned(),
                    updated_at: updated_at.to_owned(),
                    waits_for_input: Some(child["pendingRuntimeRequest"]["kind"] == "user_input"),
                });
            }
        }
        Ok(pending)
    }

    /// `processThreadPublish`.
    async fn process_thread_publish(self: Arc<Self>, thread_id: String) {
        let timer = lock(&self.state)
            .publish_retries
            .get_mut(&thread_id)
            .and_then(|retry| retry.timer.take());
        drop(timer);
        match self.publish_thread_unsafe(&thread_id).await {
            Ok(()) => self.cancel_publish_retry(&thread_id),
            Err(cause) => {
                tracing::warn!(thread_id, cause, "agent activity publish failed");
                self.schedule_publish_retry(&thread_id);
            }
        }
    }

    fn schedule_publish_retry(self: &Arc<Self>, thread_id: &str) {
        let mut state = lock(&self.state);
        let attempts = (state.publish_retries.get(thread_id)).map_or(0, |retry| retry.attempts);
        let delay_ms = RELAY_AGENT_ACTIVITY_RETRY_DELAYS_MS
            .get(attempts)
            .copied()
            .unwrap_or(RELAY_AGENT_ACTIVITY_STEADY_RETRY_DELAY_MS);
        if attempts == RELAY_AGENT_ACTIVITY_RETRY_DELAYS_MS.len() {
            tracing::warn!(
                thread_id,
                "agent activity publish retry budget exhausted; retrying every minute"
            );
        }
        state.next_timer += 1;
        let generation = state.next_timer;
        let relay = Arc::downgrade(self);
        let id = thread_id.to_owned();
        let timer = self.clock.set_timeout(
            delay_ms,
            Box::new(move || {
                let Some(relay) = relay.upgrade() else {
                    return;
                };
                {
                    let mut state = lock(&relay.state);
                    let Some(retry) = (state.publish_retries.get_mut(&id))
                        .filter(|retry| retry.generation == generation)
                    else {
                        return;
                    };
                    retry.timer = None;
                }
                relay.enqueue(&id);
            }),
        );
        state.publish_retries.insert(
            thread_id.to_owned(),
            PublishRetry {
                attempts: attempts + 1,
                generation,
                timer: Some(timer),
            },
        );
    }

    pub(super) fn schedule_publish_confirm(self: &Arc<Self>, thread_id: &str) {
        let mut state = lock(&self.state);
        state.next_timer += 1;
        let key = state.next_timer;
        let relay = Arc::downgrade(self);
        let id = thread_id.to_owned();
        let timer = self.clock.set_timeout(
            CONFIRM_DELAY_MS,
            Box::new(move || {
                let Some(relay) = relay.upgrade() else {
                    return;
                };
                let timer = lock(&relay.state).confirm_timers.remove(&key);
                relay.enqueue(&id);
                drop(timer);
            }),
        );
        state.confirm_timers.insert(key, timer);
    }

    async fn publish_active_threads_unsafe(
        &self,
        worker: &AgentAwarenessPublishWorker,
    ) -> Result<SnapshotResult, String> {
        let relay_url = self.read_secret_string(RELAY_URL_SECRET).unwrap_or(None);
        if relay_url.is_none_or(|url| url.is_empty()) {
            tracing::debug!("agent activity snapshot skipped; relay link credentials unavailable");
            return Ok(SnapshotResult::Unlinked);
        }
        if !self.read_publish_agent_activity_enabled().unwrap_or(false) {
            tracing::debug!("agent activity snapshot skipped; publication disabled");
            return Ok(SnapshotResult::Disabled);
        }
        if self.read_relay_config().unwrap_or(None).is_none() {
            tracing::debug!("agent activity snapshot skipped; relay link credentials unavailable");
            return Ok(SnapshotResult::Unlinked);
        }
        let projects = self.projects.snapshot().await?;
        let mut snapshot = self.threads.get_agent_awareness_snapshot(None).await?;
        let mut threads = match snapshot.get_mut("threads").map(Value::take) {
            Some(Value::Array(threads)) => threads,
            _ => Vec::new(),
        };
        // Live children aren't listed, but a waiting one makes its top-level thread wait.
        for entry in self.threads.list_active_shell_index().await? {
            if entry.lineage.relationship_to_parent.as_deref() == Some("subagent")
                && entry.may_be_live
                && let Some(child) = self.read_awareness_thread(&entry.id).await?
            {
                threads.push(child);
            }
        }
        let active_thread_ids = resolve_agent_awareness_relay_active_thread_ids(
            &self.environment_id,
            self.started_at,
            &projects,
            &threads,
        );
        if active_thread_ids.is_empty() {
            tracing::debug!("agent activity snapshot has no publishable threads");
            return Ok(SnapshotResult::Published);
        }
        tracing::info!(
            count = active_thread_ids.len(),
            "publishing active agent activity snapshot"
        );
        for thread_id in &active_thread_ids {
            self.enqueue_thread_publish(thread_id);
        }
        worker.drain().await;
        Ok(SnapshotResult::Published)
    }

    async fn sleep(&self, delay_ms: u64) {
        let (woken, wake) = tokio::sync::oneshot::channel();
        let _timer = self.clock.set_timeout(
            delay_ms,
            Box::new(move || {
                let _ = woken.send(());
            }),
        );
        let _ = wake.await;
    }
}

impl Relay {
    /// Re-publishes working threads before the relay's stale window ends, until they stop working.
    fn schedule_heartbeat(self: &Arc<Self>) {
        let mut state = lock(&self.state);
        let relay = Arc::downgrade(self);
        let timer = self.clock.set_timeout(
            RELAY_AGENT_ACTIVITY_HEARTBEAT_INTERVAL_MS,
            Box::new(move || {
                let Some(relay) = relay.upgrade() else {
                    return;
                };
                // Marked before any enqueue yields, so a thread that finishes meanwhile stays gone.
                let thread_ids = {
                    let mut state = lock(&relay.state);
                    let thread_ids: Vec<String> = state
                        .heartbeat_due_by_working_thread
                        .keys()
                        .cloned()
                        .collect();
                    for thread_id in &thread_ids {
                        state
                            .heartbeat_due_by_working_thread
                            .insert(thread_id.clone(), true);
                    }
                    thread_ids
                };
                for thread_id in thread_ids {
                    relay.enqueue_thread_publish(&thread_id);
                }
                relay.schedule_heartbeat();
            }),
        );
        state.heartbeat_timer = Some(timer);
    }
}

/// The delayed first publish and `publishActiveThreadsWhenConfigured`: many environments never
/// link, so while unlinked the retry backs off from 5 s to 60 s. A linked environment keeps the 5 s
/// retry, because `t3 connect publish` can turn publishing on from another process.
async fn publish_active_threads_when_configured(
    relay: Arc<Relay>,
    worker: Arc<AgentAwarenessPublishWorker>,
    catch_up_requests: Arc<Notify>,
    mut log_enabled_when_ready: bool,
    #[cfg(test)] waits: Arc<tokio::sync::watch::Sender<usize>>,
) -> Result<(), ()> {
    relay.sleep(STARTUP_DELAY_MS).await;
    let mut unlinked_retry_delay_ms = UNLINKED_RETRY_DELAY_MS;
    loop {
        let result = relay
            .publish_active_threads_unsafe(&worker)
            .await
            .unwrap_or(SnapshotResult::Failed);
        if result == SnapshotResult::Published {
            if log_enabled_when_ready {
                let relay_config = relay.read_relay_config().unwrap_or(None);
                tracing::info!(
                    relay_url = relay_config.map(|config| config.url),
                    "agent activity publishing enabled after link reconciliation"
                );
            }
            log_enabled_when_ready = false;
            unlinked_retry_delay_ms = UNLINKED_RETRY_DELAY_MS;
            #[cfg(test)]
            waits.send_modify(|waits| *waits += 1);
            catch_up_requests.notified().await;
            continue;
        }
        let retry_delay_ms = if result == SnapshotResult::Unlinked {
            unlinked_retry_delay_ms
        } else {
            LINKED_RETRY_DELAY_MS
        };
        let sleep = relay.sleep(retry_delay_ms);
        #[cfg(test)]
        waits.send_modify(|waits| *waits += 1);
        tokio::select! {
            () = sleep => {}
            () = catch_up_requests.notified() => {}
        }
        if result == SnapshotResult::Unlinked {
            unlinked_retry_delay_ms =
                (unlinked_retry_delay_ms * 2).min(UNLINKED_RETRY_MAX_DELAY_MS);
        }
    }
}

pub struct AgentAwarenessRelayOptions {
    pub secrets: Arc<dyn AgentAwarenessRelaySecrets>,
    /// `serverEnvironment.getEnvironmentId`.
    pub environment_id: String,
    pub threads: Arc<dyn AgentAwarenessRelayThreads>,
    pub projects: Arc<dyn AgentAwarenessRelayProjects>,
    /// `random.uuidV4`.
    pub random_uuid_v4: Box<dyn Fn() -> String + Send + Sync>,
    pub signing_key: Arc<EnvironmentSigningKey>,
    pub fetch: Arc<dyn RelayFetch>,
    pub clock: Arc<dyn RelayClock>,
    /// Work that ended before it is not published. Take it before the threads recover.
    pub started_at: i64,
}

/// `AgentAwarenessRelay`. Dropping it closes its scope: the loops, the timers and a publish in
/// flight stop, and nothing more is sent.
pub struct AgentAwarenessRelay {
    relay: Arc<Relay>,
    worker: Arc<AgentAwarenessPublishWorker>,
    catch_up_requests: Arc<Notify>,
    tasks: Mutex<Vec<AbortHandle>>,
    /// How many times the catch-up loop has begun to wait.
    #[cfg(test)]
    pub(super) catch_up_waits: Arc<tokio::sync::watch::Sender<usize>>,
}

impl AgentAwarenessRelay {
    /// `make`.
    pub fn new(options: AgentAwarenessRelayOptions) -> Self {
        let relay = Arc::new(Relay {
            secrets: options.secrets,
            environment_id: options.environment_id,
            threads: options.threads,
            projects: options.projects,
            random_uuid_v4: options.random_uuid_v4,
            signing_key: options.signing_key,
            fetch: options.fetch,
            clock: options.clock,
            started_at: options.started_at,
            state: Mutex::default(),
            worker: OnceLock::new(),
        });
        let publisher = Arc::clone(&relay);
        let worker = Arc::new(make_agent_awareness_publish_worker(move |thread_id| {
            Arc::clone(&publisher).process_thread_publish(thread_id)
        }));
        let _ = relay.worker.set(Arc::downgrade(&worker));
        Self {
            relay,
            worker,
            catch_up_requests: Arc::new(Notify::new()),
            tasks: Mutex::default(),
            #[cfg(test)]
            catch_up_waits: Arc::new(tokio::sync::watch::Sender::new(0)),
        }
    }

    /// `publishThread`.
    pub async fn publish_thread(&self, thread_id: &str) {
        self.relay.enqueue_thread_publish(thread_id);
        self.worker.drain().await;
    }

    pub async fn drain(&self) {
        self.worker.drain().await;
    }

    #[cfg(test)]
    pub(super) fn relay_enqueue(&self, thread_id: &str) {
        self.relay.enqueue_thread_publish(thread_id);
    }

    /// `requestCatchUp`.
    pub fn request_catch_up(&self) {
        // `notify_one` keeps one permit, as the `Queue.dropping(1)` does.
        self.catch_up_requests.notify_one();
    }

    pub async fn start(&self, activation: ServerActivation) {
        let relay = &self.relay;
        let relay_config = relay.read_relay_config().unwrap_or(None);
        let publish_enabled = relay.read_publish_agent_activity_enabled().unwrap_or(false);
        // `resolveAgentActivityPublishingStartupState`.
        let enabled = match &relay_config {
            None => {
                tracing::info!(
                    "agent activity publishing standby; waiting for Ortres Connect link reconciliation"
                );
                false
            }
            Some(_) if !publish_enabled => {
                tracing::info!(
                    "agent activity publishing disabled by Ortres Connect configuration"
                );
                false
            }
            Some(config) => {
                tracing::info!(relay_url = config.url, "agent activity publishing enabled");
                true
            }
        };
        let catch_up = fork_parked_fiber(activation.clone(), {
            let relay = Arc::clone(relay);
            let worker = Arc::clone(&self.worker);
            let catch_up_requests = Arc::clone(&self.catch_up_requests);
            #[cfg(test)]
            let waits = Arc::clone(&self.catch_up_waits);
            publish_active_threads_when_configured(
                relay,
                worker,
                catch_up_requests,
                !enabled,
                #[cfg(test)]
                waits,
            )
        })
        .await;
        lock(&self.tasks).push(catch_up.abort_handle());
        relay.schedule_heartbeat();
        let events = fork_parked_fiber(activation, {
            let relay = Arc::clone(relay);
            async move {
                let mut events = relay.threads.stream_domain_events();
                while let Some(event) = events.next().await {
                    let event = match event {
                        Ok(event) => event,
                        Err(cause) => {
                            tracing::warn!(cause, "agent activity event stream failed");
                            break;
                        }
                    };
                    if !should_publish_agent_awareness_event(&event) {
                        continue;
                    }
                    let thread_id = text(&event, "threadId").unwrap_or_default();
                    tracing::debug!(
                        event_type = text(&event, "type"),
                        thread_id,
                        "agent activity publishing queued thread publish"
                    );
                    relay.enqueue_thread_publish(thread_id);
                }
                Ok::<(), ()>(())
            }
        })
        .await;
        lock(&self.tasks).push(events.abort_handle());
    }
}

impl Drop for AgentAwarenessRelay {
    fn drop(&mut self) {
        for task in lock(&self.tasks).drain(..) {
            task.abort();
        }
    }
}

//! `AgentAwarenessRelay.ts` lines 310–763: the publish snapshot and `publishThreadUnsafe`.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, Weak};

use serde_json::{Value, json};

use ortres_orchestration::thread_settlement_service::is_snoozed;
use ortres_shared::agent_awareness::{
    AgentAwarenessState, SubagentRequestAwareness, encode_uri_component, is_listed_thread_lineage,
    project_thread_awareness_v2, subagent_awaits_user,
};
use ortres_shared::date_time::date_time_make;
use ortres_store::payload_scalars::format_iso_millis;

use crate::cloud::config::{
    PUBLISH_AGENT_ACTIVITY_SECRET, RELAY_ENVIRONMENT_CREDENTIAL_SECRET, RELAY_ISSUER_SECRET,
    RELAY_URL_SECRET, is_agent_activity_publishing_enabled_value,
};
use crate::cloud::environment_keys::{EnvironmentSigningKey, bytes_to_string};

use super::{
    AgentAwarenessPublishWorker, AgentAwarenessRelayProjects, AgentAwarenessRelaySecrets,
    AgentAwarenessRelayThreads, CLEARED_PUBLISH_IDENTITY, PublishProofInput, RelayClock,
    RelayFetch, RelayProject, RelayRequest, agent_awareness_publish_identity, delivery_stats,
    encode_relay_agent_activity_state, is_heartbeat_phase, is_relay_delivery_result, lock,
    make_publish_proof, sanitize_relay_agent_activity_state, text,
};

pub(super) const CONFIRM_DELAY_MS: u64 = 5_000;
const PUBLISH_TIMEOUT_MS: u64 = 10_000;

pub(super) struct SubagentRequest {
    pub(super) child_thread_id: String,
    pub(super) top_level_thread_id: String,
    pub(super) request_id: String,
}

struct SubagentAlert {
    request_id: String,
    updated_at: String,
}

pub(super) fn waiting_approval_id(thread: Option<&Value>) -> Option<&str> {
    let thread = thread?;
    if !thread["archivedAt"].is_null() || !subagent_awaits_user(thread) {
        return None;
    }
    text(&thread["pendingRuntimeRequest"], "id")
}

struct PublishSnapshot {
    project_id: Option<String>,
    state: Option<AgentAwarenessState>,
    /// The child request behind the state's wait, when the parent isn't waiting itself.
    subagent_wait: Option<SubagentRequestAwareness>,
    reason: &'static str,
}

/// `resolveAgentAwarenessRelayPublishSnapshot`.
fn resolve_agent_awareness_relay_publish_snapshot(
    environment_id: &str,
    thread: Option<&Value>,
    project: Option<&RelayProject>,
    pending_subagent_request: Option<&SubagentRequestAwareness>,
) -> PublishSnapshot {
    let empty = |project_id, reason| PublishSnapshot {
        project_id,
        state: None,
        subagent_wait: None,
        reason,
    };
    let Some(thread) = thread else {
        return empty(None, "thread-not-found");
    };
    let project_id = text(thread, "projectId").map(str::to_owned);
    let Some(project) = project else {
        return empty(project_id, "project-not-found");
    };
    let mut input = json!({
        "environmentId": environment_id,
        "project": { "id": project.id, "title": project.title },
        "thread": thread,
    });
    let own = project_thread_awareness_v2(&input);
    if let Some(request) = pending_subagent_request {
        input["pendingSubagentRequest"] = json!({
            "requestId": request.request_id,
            "updatedAt": request.updated_at,
            "waitsForInput": request.waits_for_input,
        });
    }
    let state = project_thread_awareness_v2(&input);
    let child_drives_wait = pending_subagent_request.is_some()
        && state.as_ref().map(|state| state.phase) != own.map(|state| state.phase);
    let snoozed = snoozed_completion(thread, state.as_ref());
    PublishSnapshot {
        project_id,
        state: state
            .filter(|_| !snoozed)
            .map(sanitize_relay_agent_activity_state),
        subagent_wait: pending_subagent_request
            .filter(|_| child_drives_wait)
            .cloned(),
        reason: "snapshot",
    }
}

fn millis(thread: &Value, key: &str) -> Option<i64> {
    text(thread, key).and_then(date_time_make)
}

/// Checked at completion time, so a completion processed after the wake stays silent too.
fn snoozed_completion(thread: &Value, state: Option<&AgentAwarenessState>) -> bool {
    if state.is_none_or(|state| state.phase.as_str() != "completed") {
        return false;
    }
    let Some(completed_at) = millis(thread, "latestRunCompletedAt") else {
        return false;
    };
    if millis(thread, "snoozedAt").is_some_and(|snoozed_at| completed_at < snoozed_at) {
        return false;
    }
    is_snoozed(thread, completed_at)
}

fn terminal_work_since_start(thread: &Value, started_at: i64) -> bool {
    millis(thread, "latestRunCompletedAt").is_some_and(|completed_at| completed_at > started_at)
}

pub fn resolve_agent_awareness_relay_active_thread_ids(
    environment_id: &str,
    started_at: i64,
    projects: &[RelayProject],
    threads: &[Value],
) -> Vec<String> {
    let project_by_id: HashMap<&str, &RelayProject> = projects
        .iter()
        .map(|project| (project.id.as_str(), project))
        .collect();
    threads
        .iter()
        .filter(|thread| {
            // Publishing a waiting subagent republishes its top-level thread.
            if subagent_awaits_user(thread) {
                return true;
            }
            let Some(project) =
                text(thread, "projectId").and_then(|project_id| project_by_id.get(project_id))
            else {
                return false;
            };
            let state = project_thread_awareness_v2(&json!({
                "environmentId": environment_id,
                "project": { "id": project.id, "title": project.title },
                "thread": thread,
            }));
            state.is_some_and(|state| {
                !matches!(state.phase.as_str(), "completed" | "failed")
                    || terminal_work_since_start(thread, started_at)
            })
        })
        .filter_map(|thread| text(thread, "id").map(str::to_owned))
        .collect()
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct RelayConfig {
    pub(super) url: String,
    issuer: String,
    environment_credential: String,
}

pub(super) struct PublishRetry {
    pub(super) attempts: usize,
    pub(super) generation: u64,
    pub(super) timer: Option<Box<dyn Send>>,
}

/// The maps and sets of `make`. The lock is never held across an await.
#[derive(Default)]
pub(super) struct RelayState {
    published_state_by_thread: HashMap<String, String>,
    /// Threads last published as starting or running, the only ones the heartbeat renews. True
    /// once the sweep owes one a re-publish, and until that publish succeeds, so a failed one is
    /// retried.
    pub(super) heartbeat_due_by_working_thread: HashMap<String, bool>,
    /// Android keys alerts by phase and time, so a child's unchanged request keeps its first alert
    /// time through parent renames, relinks and the parent's own requests.
    child_alert_by_thread: HashMap<String, SubagentAlert>,
    /// By child, in the order the children began to wait: the first of two equally new waits wins.
    pub(super) subagent_requests: Vec<SubagentRequest>,
    published_relay_config: Option<RelayConfig>,
    // Confirm through the same worker so tombstones cannot race live updates; recovery clears the
    // deadline.
    publish_confirm_deadlines: HashMap<String, i64>,
    /// Threads whose confirmation holds a completion, so a thread that settles during the hold
    /// still alerts.
    held_completions: HashSet<String>,
    pub(super) publish_retries: HashMap<String, PublishRetry>,
    pub(super) heartbeat_timer: Option<Box<dyn Send>>,
    pub(super) confirm_timers: HashMap<u64, Box<dyn Send>>,
    pub(super) next_timer: u64,
}

impl RelayState {
    fn reset_published_connection(&mut self) {
        self.published_relay_config = None;
        self.publish_confirm_deadlines.clear();
        self.held_completions.clear();
        self.heartbeat_due_by_working_thread.clear();
        self.published_state_by_thread.clear();
    }

    /// A published tombstone stays recorded so repeats are skipped, but it is not live state.
    fn has_live_published_state(&self, thread_id: &str) -> bool {
        self.published_state_by_thread
            .get(thread_id)
            .is_some_and(|identity| identity != CLEARED_PUBLISH_IDENTITY)
    }
}

/// What `make` closes over. It does not own the worker, so that dropping the relay stops it.
pub(super) struct Relay {
    pub(super) secrets: Arc<dyn AgentAwarenessRelaySecrets>,
    pub(super) environment_id: String,
    pub(super) threads: Arc<dyn AgentAwarenessRelayThreads>,
    pub(super) projects: Arc<dyn AgentAwarenessRelayProjects>,
    pub(super) random_uuid_v4: Box<dyn Fn() -> String + Send + Sync>,
    pub(super) signing_key: Arc<EnvironmentSigningKey>,
    pub(super) fetch: Arc<dyn RelayFetch>,
    pub(super) clock: Arc<dyn RelayClock>,
    pub(super) started_at: i64,
    pub(super) state: Mutex<RelayState>,
    pub(super) worker: std::sync::OnceLock<Weak<AgentAwarenessPublishWorker>>,
}

impl Relay {
    pub(super) fn read_secret_string(&self, name: &str) -> Result<Option<String>, String> {
        Ok(self.secrets.get(name)?.map(|bytes| bytes_to_string(&bytes)))
    }

    pub(super) fn read_relay_config(&self) -> Result<Option<RelayConfig>, String> {
        let url = self.read_secret_string(RELAY_URL_SECRET)?;
        let issuer = self.read_secret_string(RELAY_ISSUER_SECRET)?;
        let environment_credential =
            self.read_secret_string(RELAY_ENVIRONMENT_CREDENTIAL_SECRET)?;
        let filled = |value: Option<String>| value.filter(|value| !value.is_empty());
        Ok(match (filled(url), filled(environment_credential)) {
            (Some(url), Some(environment_credential)) => Some(RelayConfig {
                issuer: issuer.unwrap_or_else(|| url.clone()),
                url,
                environment_credential,
            }),
            _ => None,
        })
    }

    pub(super) fn read_publish_agent_activity_enabled(&self) -> Result<bool, String> {
        let value = self.read_secret_string(PUBLISH_AGENT_ACTIVITY_SECRET)?;
        Ok(is_agent_activity_publishing_enabled_value(value.as_deref()))
    }

    pub(super) async fn read_awareness_thread(
        &self,
        thread_id: &str,
    ) -> Result<Option<Value>, String> {
        let mut snapshot = self
            .threads
            .get_agent_awareness_snapshot(Some(thread_id))
            .await?;
        Ok(snapshot
            .get_mut("threads")
            .and_then(Value::as_array_mut)
            .and_then(|threads| threads.first_mut())
            .map(Value::take))
    }

    /// The `relayClient.server.publishAgentActivity` call, with its ten second limit.
    async fn post_agent_activity(&self, request: RelayRequest) -> Result<Vec<Value>, String> {
        let (expired, expiry) = tokio::sync::oneshot::channel();
        let _timer = self.clock.set_timeout(
            PUBLISH_TIMEOUT_MS,
            Box::new(move || {
                let _ = expired.send(());
            }),
        );
        let response = tokio::select! {
            response = self.fetch.post(request) => response?,
            _ = expiry => return Err("The relay did not answer within 10 seconds".to_owned()),
        };
        if response.status != 200 {
            return Err(format!(
                "The relay answered with status {}",
                response.status
            ));
        }
        let undecodable = || "The relay's answer could not be decoded".to_owned();
        let mut body: Value = serde_json::from_slice(&response.body).map_err(|_| undecodable())?;
        if !body["ok"].is_boolean() {
            return Err(undecodable());
        }
        match body.get_mut("deliveries").map(Value::take) {
            Some(Value::Array(deliveries)) if deliveries.iter().all(is_relay_delivery_result) => {
                Ok(deliveries)
            }
            _ => Err(undecodable()),
        }
    }

    /// `publishState` (`relay.agent_activity.publish`).
    async fn publish_state(
        &self,
        relay_config: &RelayConfig,
        thread_id: &str,
        project_id: Option<&str>,
        state: Option<&AgentAwarenessState>,
        reason: &str,
    ) -> Result<(), String> {
        let environment_id = self.environment_id.as_str();
        let proof = make_publish_proof(
            &self.signing_key,
            PublishProofInput {
                relay_issuer: &relay_config.issuer,
                environment_id,
                thread_id,
                state,
                jti: (self.random_uuid_v4)(),
                now_ms: self.clock.now_ms(),
            },
        )?;
        let state_phase = state.map(|state| state.phase.as_str());
        tracing::info!(
            environment_id,
            thread_id,
            project_id,
            state_phase,
            has_state = state.is_some(),
            reason,
            "publishing agent activity for thread"
        );
        let body = json!({
            "state": state.map(encode_relay_agent_activity_state).transpose()?,
            "proof": proof,
        });
        let base = &relay_config.url;
        let deliveries = self
            .post_agent_activity(RelayRequest {
                url: format!(
                    "{}/v1/environments/{}/threads/{}/agent-activity",
                    base.strip_suffix('/').unwrap_or(base),
                    encode_uri_component(environment_id),
                    encode_uri_component(thread_id),
                ),
                authorization: format!("Bearer {}", relay_config.environment_credential),
                body: ortres_shared::js_json::stringify(&body)
                    .map_err(|error| error.to_string())?,
            })
            .await?;
        tracing::info!(
            environment_id,
            thread_id,
            deliveries = ?delivery_stats(&deliveries),
            "agent activity publish completed"
        );
        Ok(())
    }

    fn record_published(&self, thread_id: &str, identity: String) {
        lock(&self.state)
            .published_state_by_thread
            .insert(thread_id.to_owned(), identity);
    }

    pub(super) async fn publish_thread_unsafe(
        self: &Arc<Self>,
        thread_id: &str,
    ) -> Result<(), String> {
        if !self.read_publish_agent_activity_enabled()? {
            self.cancel_publish_retries();
            lock(&self.state).reset_published_connection();
            tracing::debug!(
                thread_id,
                "agent activity publish skipped; publication disabled"
            );
            return Ok(());
        }
        let Some(relay_config) = self.read_relay_config()? else {
            self.cancel_publish_retries();
            lock(&self.state).reset_published_connection();
            tracing::debug!(
                thread_id,
                "agent activity publish skipped; relay link credentials unavailable"
            );
            return Ok(());
        };
        {
            let mut state = lock(&self.state);
            if state.published_relay_config.as_ref() != Some(&relay_config) {
                state.reset_published_connection();
                state.published_relay_config = Some(relay_config.clone());
            }
        }
        let environment_id = self.environment_id.as_str();

        // Read only this thread; full shell reads would make each activity event scale with all
        // threads.
        let thread_shell = self.read_awareness_thread(thread_id).await?;
        self.track_subagent_request(thread_id, thread_shell.as_ref())
            .await?;
        if let Some(shell) = &thread_shell
            && !is_listed_thread_lineage(shell.get("lineage"))
            && !lock(&self.state).has_live_published_state(thread_id)
        {
            // Subagents and side chats have no relay rows to clear; per-event tombstones would
            // needlessly redeliver user aggregates.
            return Ok(());
        }
        let thread = thread_shell.filter(|thread| thread["archivedAt"].is_null());
        let project = match &thread {
            Some(thread) => {
                self.projects
                    .get_by_id(text(thread, "projectId").unwrap_or_default())
                    .await?
            }
            None => None,
        };
        let pending = self.current_subagent_request_for(thread_id).await?;
        let snapshot = resolve_agent_awareness_relay_publish_snapshot(
            environment_id,
            thread.as_ref(),
            project.as_ref(),
            pending.as_ref(),
        );
        let publish_identity = agent_awareness_publish_identity(
            snapshot.state.as_ref(),
            (snapshot.subagent_wait.as_ref()).map(|request| request.request_id.as_str()),
        );
        let phase = snapshot.state.as_ref().map(|state| state.phase.as_str());
        let heartbeat_due = {
            let state = lock(&self.state);
            state.heartbeat_due_by_working_thread.get(thread_id) == Some(&true)
                && is_heartbeat_phase(phase)
                && state.published_state_by_thread.get(thread_id) == Some(&publish_identity)
        };
        {
            let mut state = lock(&self.state);
            if matches!(phase, Some("completed" | "failed"))
                && !state.has_live_published_state(thread_id)
                && !thread
                    .as_ref()
                    .is_some_and(|thread| terminal_work_since_start(thread, self.started_at))
            {
                return Ok(());
            }
            if state.published_state_by_thread.get(thread_id) == Some(&publish_identity)
                && !heartbeat_due
                // A held completion settled after an earlier clear still has to alert.
                && !(snapshot.state.is_none() && state.held_completions.contains(thread_id))
            {
                // Clear moot deadlines so later transient nulls cannot skip their deferral window.
                state.publish_confirm_deadlines.remove(thread_id);
                state.held_completions.remove(thread_id);
                tracing::debug!(
                    environment_id,
                    thread_id,
                    reason = snapshot.reason,
                    "agent activity publish skipped; projected state unchanged"
                );
                return Ok(());
            }
        }

        // Confirm tombstones over live state to avoid removing active cards.
        // Confirm completion: a run can end moments before its continuation starts, and the relay
        // alerts on every move into completed.
        if snapshot.state.is_none() || phase == Some("completed") {
            let now_ms = self.clock.now_ms();
            let shell = describe_thread_shell_for_awareness(thread.as_ref());
            let deadline = {
                let mut state = lock(&self.state);
                if phase == Some("completed") {
                    state.held_completions.insert(thread_id.to_owned());
                }
                state.publish_confirm_deadlines.get(thread_id).copied()
            };
            let Some(deadline) = deadline else {
                lock(&self.state)
                    .publish_confirm_deadlines
                    .insert(thread_id.to_owned(), now_ms + CONFIRM_DELAY_MS as i64);
                tracing::info!(
                    environment_id,
                    thread_id,
                    reason = snapshot.reason,
                    state_phase = phase,
                    %shell,
                    "agent activity publish deferred pending confirmation"
                );
                self.schedule_publish_confirm(thread_id);
                return Ok(());
            };
            if now_ms < deadline {
                return Ok(());
            }
            tracing::info!(
                environment_id,
                thread_id,
                reason = snapshot.reason,
                state_phase = phase,
                %shell,
                "agent activity deferred publish confirmed"
            );
            // Settled during the hold, not resumed: alert the current completion, then clear the
            // card on a new window. Only settlement may hide it; queued or silent runs also project
            // to null.
            let unsettled = match &thread {
                Some(thread)
                    if snapshot.state.is_none()
                        && lock(&self.state).held_completions.contains(thread_id)
                        && thread["settledOverride"] == "settled" =>
                {
                    let mut thread = thread.clone();
                    thread["settledOverride"] = Value::Null;
                    Some(resolve_agent_awareness_relay_publish_snapshot(
                        environment_id,
                        Some(&thread),
                        project.as_ref(),
                        None,
                    ))
                }
                _ => None,
            };
            if let Some(unsettled) = unsettled
                && let Some(completion) = &unsettled.state
                && completion.phase.as_str() == "completed"
            {
                self.publish_state(
                    &relay_config,
                    thread_id,
                    unsettled.project_id.as_deref(),
                    Some(completion),
                    unsettled.reason,
                )
                .await?;
                {
                    let mut state = lock(&self.state);
                    state.held_completions.remove(thread_id);
                    state
                        .publish_confirm_deadlines
                        .insert(thread_id.to_owned(), now_ms + CONFIRM_DELAY_MS as i64);
                }
                self.record_published(
                    thread_id,
                    agent_awareness_publish_identity(Some(completion), None),
                );
                self.schedule_publish_confirm(thread_id);
                return Ok(());
            }
        } else {
            let mut state = lock(&self.state);
            state.publish_confirm_deadlines.remove(thread_id);
            state.held_completions.remove(thread_id);
        }

        if snapshot.reason == "thread-not-found" {
            tracing::debug!(
                environment_id,
                thread_id,
                "publishing agent activity tombstone; thread not found"
            );
        } else if snapshot.reason == "project-not-found" {
            tracing::debug!(
                environment_id,
                thread_id,
                project_id = snapshot.project_id.as_deref(),
                "publishing agent activity tombstone; project not found"
            );
        }

        let child_request_id = snapshot.subagent_wait.map(|request| request.request_id);
        let mut published = snapshot.state;
        if let Some(published) = &mut published
            && let Some(alert) = lock(&self.state).child_alert_by_thread.get(thread_id)
            && child_request_id.as_ref() == Some(&alert.request_id)
        {
            published.updated_at.clone_from(&alert.updated_at);
        }
        // A fresh time makes the relay push again, which renews the activity's stale date.
        if heartbeat_due && let Some(published) = &mut published {
            published.updated_at = format_iso_millis(self.clock.now_ms());
        }
        self.publish_state(
            &relay_config,
            thread_id,
            snapshot.project_id.as_deref(),
            published.as_ref(),
            snapshot.reason,
        )
        .await?;
        {
            let mut state = lock(&self.state);
            if let (Some(published), Some(request_id)) = (published, child_request_id) {
                state.child_alert_by_thread.insert(
                    thread_id.to_owned(),
                    SubagentAlert {
                        request_id,
                        updated_at: published.updated_at,
                    },
                );
            }
            if is_heartbeat_phase(phase) {
                state
                    .heartbeat_due_by_working_thread
                    .insert(thread_id.to_owned(), false);
            } else {
                state.heartbeat_due_by_working_thread.remove(thread_id);
            }
            state.publish_confirm_deadlines.remove(thread_id);
            state.held_completions.remove(thread_id);
        }
        self.record_published(thread_id, publish_identity);
        Ok(())
    }
}

fn describe_thread_shell_for_awareness(thread: Option<&Value>) -> Value {
    let Some(thread) = thread else {
        return json!({ "found": false });
    };
    json!({
        "found": true,
        "status": thread["status"],
        "activityRunStatus": thread["activityRunStatus"],
        "activeRunId": thread["activeRunId"],
        "latestRunId": thread["latestRunId"],
        "pendingRuntimeRequestKind": thread["pendingRuntimeRequest"]["kind"],
        "hasActionableProposedPlan": thread["hasActionableProposedPlan"],
    })
}

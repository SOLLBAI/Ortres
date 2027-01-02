#![allow(dead_code)]

//! Port of `apps/server/src/relay/AgentAwarenessRelay.ts`.

mod subagent_request;
mod top_level_thread_id;

#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use reqwest::Method;
use serde_json::{Map, Value, json};

use ortres_orchestration::thread_management_service::{ThreadManagement, ThreadManagementService};
use ortres_orchestration::thread_settlement_service::turn_item_update_can_end_background_work;
use ortres_shared::agent_awareness::{AgentAwarenessState, turn_item_can_change_user_wait};
use ortres_shared::drainable_worker::{DrainableWorker, make_drainable_worker};
use ortres_shared::js_text::js_trim;
use ortres_shared::relay_jwt::{RELAY_ACTIVITY_PUBLISH_TYP, normalize_relay_issuer};
use ortres_store::active_shell_index::ShellIndexEntry;

use crate::auth_server_secret_store::ServerSecretStore;
use crate::cloud::environment_keys::EnvironmentSigningKey;
use crate::cloud::relay_response::read_body;
use crate::forge::source_control_github::server_git_hub_rest::{HttpClient, HttpRequest};
use crate::project::project_service::ProjectService;

pub use subagent_request::resolve_agent_awareness_relay_active_thread_ids;
#[allow(unused_imports)]
pub use top_level_thread_id::{AgentAwarenessRelay, AgentAwarenessRelayOptions};

const RELAY_AGENT_ACTIVITY_DETAIL_MAX_LENGTH: usize = 160;
const REDACTED_RELAY_AGENT_FAILURE_DETAIL: &str = "The agent run failed.";
const RELAY_AGENT_ACTIVITY_RETRY_DELAYS_MS: [u64; 5] = [1_000, 2_000, 4_000, 8_000, 16_000];
/// Nothing else re-queues a thread when the network returns, so a lost terminal state is retried
/// until it lands.
const RELAY_AGENT_ACTIVITY_STEADY_RETRY_DELAY_MS: u64 = 60_000;
/// The relay marks a Live Activity stale 10 minutes after each push, so a long run with no phase
/// change must be re-published sooner or iOS shows "Out of date".
pub(super) const RELAY_AGENT_ACTIVITY_HEARTBEAT_INTERVAL_MS: u64 = 4 * 60 * 1_000;

/// Waiting phases are left out: Android keys alerts by phase and time, so a fresh time would
/// re-alert.
pub(super) fn is_heartbeat_phase(phase: Option<&str>) -> bool {
    matches!(phase, Some("starting" | "running"))
}

/// The `TestClock` and `DateTime.now` of the relay.
pub trait RelayClock: Send + Sync {
    fn now_ms(&self) -> i64;
    /// Calls `callback` once after `delay_ms`, never from inside this call. Dropping the returned
    /// timer cancels it.
    fn set_timeout(&self, delay_ms: u64, callback: Box<dyn FnOnce() + Send>) -> Box<dyn Send>;
}

/// `ServerSecretStore.get`.
pub trait AgentAwarenessRelaySecrets: Send + Sync {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, String>;
}

impl AgentAwarenessRelaySecrets for ServerSecretStore {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, String> {
        ServerSecretStore::get(self, name).map_err(|error| error.to_string())
    }
}

/// The part of `ThreadManagementService` the relay calls.
pub trait AgentAwarenessRelayThreads: Send + Sync {
    /// `getAgentAwarenessSnapshot`.
    fn get_agent_awareness_snapshot<'a>(
        &'a self,
        thread_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Value, String>>;
    /// `listActiveShellIndex`.
    fn list_active_shell_index(&self) -> BoxFuture<'_, Result<Vec<ShellIndexEntry>, String>>;
    /// `streamDomainEvents`.
    fn stream_domain_events(&self) -> BoxStream<'static, Result<Value, String>>;
}

/// The methods are those of [`ThreadManagement`], which the service derefs to: naming them through
/// the service would call this trait again.
impl AgentAwarenessRelayThreads for ThreadManagementService {
    fn get_agent_awareness_snapshot<'a>(
        &'a self,
        thread_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Value, String>> {
        let management: &ThreadManagement = self;
        Box::pin(async move {
            management
                .get_agent_awareness_snapshot(thread_id)
                .await
                .map_err(|error| error.to_string())
        })
    }

    fn list_active_shell_index(&self) -> BoxFuture<'_, Result<Vec<ShellIndexEntry>, String>> {
        let management: &ThreadManagement = self;
        Box::pin(async move {
            management
                .list_active_shell_index()
                .await
                .map_err(|error| error.to_string())
        })
    }

    fn stream_domain_events(&self) -> BoxStream<'static, Result<Value, String>> {
        use futures::StreamExt;
        let management: &ThreadManagement = self;
        management
            .stream_domain_events()
            .map(|event| event.map_err(|error| error.to_string()))
            .boxed()
    }
}

/// The part of a `Project` the relay reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayProject {
    pub id: String,
    pub title: String,
}

/// The part of `ProjectService` the relay calls.
pub trait AgentAwarenessRelayProjects: Send + Sync {
    /// `getById`.
    fn get_by_id<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<RelayProject>, String>>;
    /// `snapshot`.
    fn snapshot(&self) -> BoxFuture<'_, Result<Vec<RelayProject>, String>>;
}

impl AgentAwarenessRelayProjects for ProjectService {
    fn get_by_id<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<RelayProject>, String>> {
        Box::pin(async move {
            let project = ProjectService::get_by_id(self, project_id, false)
                .await
                .map_err(|error| error.to_string())?;
            Ok(project.map(|project| RelayProject {
                id: project.id,
                title: project.title,
            }))
        })
    }

    fn snapshot(&self) -> BoxFuture<'_, Result<Vec<RelayProject>, String>> {
        Box::pin(async move {
            let snapshot = ProjectService::snapshot(self)
                .await
                .map_err(|error| error.to_string())?;
            Ok((snapshot.projects.into_iter())
                .map(|project| RelayProject {
                    id: project.id,
                    title: project.title,
                })
                .collect())
        })
    }
}

/// One `publishAgentActivity` request. It has no `Debug`: it carries the environment credential.
pub struct RelayRequest {
    pub url: String,
    pub authorization: String,
    pub body: String,
}

pub struct RelayResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

/// `FetchHttpClient.Fetch`.
pub trait RelayFetch: Send + Sync {
    fn post(&self, request: RelayRequest) -> BoxFuture<'static, Result<RelayResponse, String>>;
}

impl RelayFetch for HttpClient {
    fn post(&self, request: RelayRequest) -> BoxFuture<'static, Result<RelayResponse, String>> {
        let pending = self(HttpRequest {
            method: Method::POST,
            url: request.url,
            headers: vec![
                ("authorization".to_owned(), request.authorization),
                ("content-type".to_owned(), "application/json".to_owned()),
            ],
            body: Some(request.body.into_bytes()),
        });
        Box::pin(async move {
            let response = pending.await?;
            let status = response.status;
            let body = read_body(response).await;
            let body = body.ok_or_else(|| "The relay's answer broke off".to_owned())?;
            Ok(RelayResponse { status, body })
        })
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn should_publish_agent_awareness_event(event: &Value) -> bool {
    let payload = event.get("payload").unwrap_or(&Value::Null);
    let event_type = text(event, "type").unwrap_or_default();
    if event_type == "thread.created" && text(payload, "historyOrigin") == Some("v1_import") {
        return false;
    }
    match event_type {
        "thread.created"
        | "thread.archived"
        | "thread.unarchived"
        | "thread.deleted"
        | "thread.metadata-updated"
        | "thread.pull-request-link-updated"
        | "thread.pull-request-synced"
        | "thread.issue-synced"
        | "thread.settled"
        | "thread.model-selection-updated"
        | "thread.provider-switched"
        | "run.created"
        | "run.updated"
        | "runtime-request.updated"
        | "subagent.updated"
        | "provider-thread.updated" => true,
        // Unsettling must not re-alert a dismissed result.
        "thread.unsettled"
        | "thread.guest-share-updated"
        | "thread.snoozed"
        | "thread.unsnoozed"
        | "thread.auto-settle-set"
        | "thread.pinned"
        | "thread.unpinned"
        | "thread.pin-reordered"
        | "thread.active-reordered"
        | "thread.tags-updated"
        | "thread.visited"
        | "thread.visit-recorded"
        | "thread.marked-unread"
        | "thread.runtime-mode-updated"
        | "thread.interaction-mode-updated"
        | "run.background-work-cancelled"
        | "run.output-submitted"
        | "run-attempt.created"
        | "run-attempt.updated"
        | "node.updated"
        | "provider-session.attached"
        | "provider-session.updated"
        | "provider-session.detached"
        | "provider-turn.updated"
        | "turn-item.updated" => {
            // `isTurnItemPayload`.
            payload.get("type").is_some()
                && payload.get("status").is_some()
                && (turn_item_update_can_end_background_work(payload)
                    || turn_item_can_change_user_wait(text(payload, "type").unwrap_or_default()))
        }
        _ => false,
    }
}

/// `makeAgentAwarenessPublishWorker`.
pub struct AgentAwarenessPublishWorker {
    queued: Arc<Mutex<HashSet<String>>>,
    worker: DrainableWorker<String>,
}

impl AgentAwarenessPublishWorker {
    pub fn enqueue(&self, thread_id: &str) {
        // The lock spans the send, so two callers cannot both queue the thread.
        let mut queued = lock(&self.queued);
        if queued.insert(thread_id.to_owned()) {
            self.worker.enqueue(thread_id.to_owned());
        }
    }

    pub async fn drain(&self) {
        self.worker.drain().await;
    }
}

pub fn make_agent_awareness_publish_worker<F, Fut>(publish: F) -> AgentAwarenessPublishWorker
where
    F: Fn(String) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let queued = Arc::new(Mutex::new(HashSet::new()));
    let taken = Arc::clone(&queued);
    let publish = Arc::new(publish);
    let worker = make_drainable_worker(move |thread_id: String| {
        // Remove queued IDs when processing starts so publication can queue one later update.
        lock(&taken).remove(&thread_id);
        let publish = Arc::clone(&publish);
        async move {
            publish(thread_id).await;
            Ok(())
        }
    });
    AgentAwarenessPublishWorker { queued, worker }
}

/// The state as the proof signs it: the keys of `projectThreadAwarenessV2`, with `detail` moved to
/// the end by `sanitizeRelayAgentActivityState`.
fn relay_state_value(state: &AgentAwarenessState) -> Value {
    let mut value = json!({
        "environmentId": state.environment_id,
        "threadId": state.thread_id,
        "projectTitle": state.project_title,
        "threadTitle": state.thread_title,
        "phase": state.phase.as_str(),
        "headline": state.headline,
        "modelTitle": state.model_title,
        "updatedAt": state.updated_at,
        "deepLink": state.deep_link,
    });
    if let (Some(detail), Some(object)) = (&state.detail, value.as_object_mut()) {
        object.insert("detail".to_owned(), Value::String(detail.clone()));
    }
    value
}

/// `TrimmedNonEmptyString` encoded.
fn trimmed_non_empty(key: &str, value: &str) -> Result<Value, String> {
    let trimmed = js_trim(value);
    if trimmed.is_empty() {
        return Err(format!("Expected a non-blank string at {key}"));
    }
    Ok(Value::String(trimmed.to_owned()))
}

/// The state as the request body carries it: `RelayAgentActivityState` encoded, in the order of the
/// schema's fields and with its strings trimmed.
fn encode_relay_agent_activity_state(state: &AgentAwarenessState) -> Result<Value, String> {
    let fields = [
        ("environmentId", Some(state.environment_id.as_str())),
        ("threadId", Some(state.thread_id.as_str())),
        ("projectTitle", Some(state.project_title.as_str())),
        ("threadTitle", Some(state.thread_title.as_str())),
        ("phase", Some(state.phase.as_str())),
        ("headline", Some(state.headline.as_str())),
        ("detail", state.detail.as_deref()),
        ("modelTitle", Some(state.model_title.as_str())),
        ("updatedAt", Some(state.updated_at.as_str())),
        ("deepLink", Some(state.deep_link.as_str())),
    ];
    let mut object = Map::new();
    for (key, value) in fields {
        if let Some(value) = value {
            object.insert(key.to_owned(), trimmed_non_empty(key, value)?);
        }
    }
    Ok(Value::Object(object))
}

/// `agentAwarenessPublishIdentity`.
fn agent_awareness_publish_identity(
    state: Option<&AgentAwarenessState>,
    subagent_request_id: Option<&str>,
) -> String {
    let Some(state) = state else {
        return CLEARED_PUBLISH_IDENTITY.to_owned();
    };
    let mut meaningful = relay_state_value(state);
    if let Some(object) = meaningful.as_object_mut() {
        object.shift_remove("updatedAt");
    }
    // A child's next request reads the same as its last one, but it is a new wait and must reach
    // the phone.
    match subagent_request_id {
        None => meaningful.to_string(),
        Some(request_id) => json!([meaningful, request_id]).to_string(),
    }
}

/// `agentAwarenessPublishIdentity(null)`.
const CLEARED_PUBLISH_IDENTITY: &str = "null";

/// `sanitizeRelayAgentActivityState`.
fn sanitize_relay_agent_activity_state(mut state: AgentAwarenessState) -> AgentAwarenessState {
    let detail = if state.phase.as_str() == "failed" {
        Some(REDACTED_RELAY_AGENT_FAILURE_DETAIL.to_owned())
    } else {
        state.detail.take()
    };
    state.detail = detail.and_then(|detail| {
        let units: Vec<u16> = js_trim(&detail)
            .encode_utf16()
            .take(RELAY_AGENT_ACTIVITY_DETAIL_MAX_LENGTH)
            .collect();
        let sliced = String::from_utf16_lossy(&units);
        Some(js_trim(&sliced).to_owned()).filter(|detail| !detail.is_empty())
    });
    state
}

#[derive(Debug, Default, PartialEq, Eq)]
struct DeliveryStats {
    total: usize,
    queued: usize,
    successful: usize,
    failed: usize,
    kinds: Vec<String>,
    failed_reasons: Vec<String>,
}

/// `deliveryStats`.
fn delivery_stats(deliveries: &[Value]) -> DeliveryStats {
    let mut stats = DeliveryStats {
        total: deliveries.len(),
        ..DeliveryStats::default()
    };
    for delivery in deliveries {
        let kind = text(delivery, "kind").unwrap_or_default();
        if !stats.kinds.iter().any(|seen| seen == kind) {
            stats.kinds.push(kind.to_owned());
        }
        if delivery["queued"] == true {
            stats.queued += 1;
            continue;
        }
        if delivery["ok"] == true {
            stats.successful += 1;
            continue;
        }
        stats.failed += 1;
        let status = match &delivery["apnsStatus"] {
            Value::Null => "transport".to_owned(),
            status => status.to_string(),
        };
        stats.failed_reasons.push(format!(
            "{status}:{}",
            text(delivery, "apnsReason").unwrap_or("unknown")
        ));
    }
    stats
}

/// `RelayDeliveryResult` as `RelayPublishResponse` decodes it.
fn is_relay_delivery_result(delivery: &Value) -> bool {
    let nullable_string =
        |key: &str| matches!(delivery.get(key), Some(Value::Null | Value::String(_)));
    text(delivery, "deviceId").is_some_and(|id| !js_trim(id).is_empty())
        && matches!(
            text(delivery, "kind"),
            Some(
                "live_activity_start"
                    | "live_activity_update"
                    | "live_activity_end"
                    | "push_notification"
            )
        )
        && delivery.get("ok").is_some_and(Value::is_boolean)
        && delivery.get("queued").is_none_or(Value::is_boolean)
        && matches!(
            delivery.get("apnsStatus"),
            Some(Value::Null | Value::Number(_))
        )
        && nullable_string("apnsReason")
        && nullable_string("apnsId")
}

struct PublishProofInput<'a> {
    relay_issuer: &'a str,
    environment_id: &'a str,
    thread_id: &'a str,
    state: Option<&'a AgentAwarenessState>,
    jti: String,
    now_ms: i64,
}

/// `makePublishProof`.
fn make_publish_proof(
    signing_key: &EnvironmentSigningKey,
    input: PublishProofInput<'_>,
) -> Result<String, String> {
    let payload = json!({
        "iss": format!("t3-env:{}", input.environment_id),
        "aud": normalize_relay_issuer(input.relay_issuer),
        "sub": input.environment_id,
        "jti": input.jti,
        "iat": input.now_ms.div_euclid(1_000),
        "exp": (input.now_ms + 5 * 60_000).div_euclid(1_000),
        "environmentId": input.environment_id,
        "threadId": input.thread_id,
        "state": input.state.map(relay_state_value),
    });
    let Value::Object(payload) = payload else {
        return Err("The publish proof payload is not an object".to_owned());
    };
    signing_key
        .sign(RELAY_ACTIVITY_PUBLISH_TYP, &payload)
        .map_err(|error| error.to_string())
}

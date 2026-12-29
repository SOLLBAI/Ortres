//! What Node answers about the agents of the ACP Registry, from the catalog and the instances here
//! (OrtresdAcpRegistry.ts, OrtresdAcpManagement.ts and OrtresdThreadAgents.ts).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use futures::{FutureExt as _, StreamExt as _};
use ortres_orchestration::provider_session_manager::ProviderSessionManagerV2Shape as _;
use ortres_protocol::CauseReason;
use ortres_provider::provider_acp_registry::server_acp_registry_runtime_coordinator::AcpRegistryRuntimeCoordinator;
use ortres_provider::provider_acp_registry::server_acp_registry_support::{
    AcpRegistryError, is_bounded_agent_id,
};
use ortres_provider::provider_acp_registry::server_driver::{
    AcpRegistrySessionManagementService, is_acp_registry_check_running,
};
use ortres_provider::settings::AcpRegistrySettings;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{OwnedSemaphorePermit, oneshot, watch};
use tokio::task::AbortHandle;

use super::acp_registry_catalog::{Catalog, TempFolder};
use super::leases::Leases;
use super::native_events;
use super::provider_answers::{Providers, Registered, registered};
use super::settings::SettingsService;
use crate::acp_registry_catalog::prepare::{
    PREPARE_LEASE, PREPARE_LEASE_RELEASE, PREPARE_LEASE_RENEW,
};
use crate::acp_registry_catalog::{
    AGENT_IN_USE, REFERENCES_UNREAD, SEARCH_HOST, UNINSTALL_LEASE, UNINSTALL_LEASE_RELEASE,
    UNINSTALL_LEASE_RENEW,
};
use crate::node_calls::AnswerHere;
use crate::orchestrator_runtime::run;
use crate::provider::built_in_drivers::BuiltInDriverMembers;
use crate::provider::provider_instance_registry::ProviderInstance;

type Answer = Result<Value, Vec<CauseReason>>;

/// `ACQUIRE_TIMEOUT` of OrtresdWriteLeases.ts.
const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(30);
/// Past the 60 s that an agent gets, for an operation whose close never came.
const OPERATION_TTL: Duration = Duration::from_secs(90);
/// Below the 10 s that the callers of `acpManagementInstance` wait.
const CHECK_WAIT: Duration = Duration::from_secs(8);

/// Has the sign-in pages that the providers of this server wait with.
static COORDINATOR: OnceLock<AcpRegistryRuntimeCoordinator> = OnceLock::new();

/// Whether a page of this server's providers waited for it. `None` where Node has the providers.
pub async fn accept_url_authentication(input: &Value) -> Option<bool> {
    let coordinator = COORDINATOR.get()?;
    Some(coordinator.accept_url_authentication(input).await)
}

/// From now on [`accept_url_authentication`] asks `coordinator`.
pub fn own_sign_in_pages(coordinator: &AcpRegistryRuntimeCoordinator) {
    let _ = COORDINATOR.set(coordinator.clone());
}

/// Has the instances of this server.
static PROVIDERS: OnceLock<Registered> = OnceLock::new();

/// From now on [`status_once_checked`] reads `providers`.
pub fn own_statuses(providers: &Registered) {
    let _ = PROVIDERS.set(providers.clone());
}

/// The status of an ACP instance, or why it is not known. `None` for any other instance, and
/// where Node has the providers.
pub async fn status_once_checked(instance_id: &str) -> Option<Result<Value, Value>> {
    let providers = registered(PROVIDERS.get()?.clone()).await?;
    let (instance, manager) = session_manager(&providers, instance_id).ok()?;
    Some(checked_status(&instance, &manager).await)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn defect(message: &str) -> Vec<CauseReason> {
    vec![CauseReason::Die(json!(message))]
}

/// Without the payload: it can hold the settings and secrets of a provider.
fn read<'de, Request: Deserialize<'de>>(payload: &'de Value) -> Result<Request, Vec<CauseReason>> {
    Request::deserialize(payload).map_err(|_| defect("Invalid request about an ACP agent"))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LeaseRequest {
    lease_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentLeaseRequest {
    lease_id: String,
    agent_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PreparedRequest {
    lease_id: String,
    #[serde(default)]
    prepared_agent_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchRequest {
    reload_index: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InstanceRequest {
    instance_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenRequest {
    operation_id: String,
    instance_id: String,
    cwd: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OperationRequest {
    operation_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UrlAuthRequest {
    operation_id: String,
    instance_id: String,
    action: UrlAuthAction,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UrlAuthAction {
    elicitation_id: String,
    url: String,
    message: String,
}

impl UrlAuthAction {
    /// The coordinator adds when it was asked and until when it counts.
    fn wire(&self) -> Value {
        json!({
            "elicitationId": self.elicitation_id,
            "url": self.url,
            "message": self.message,
        })
    }
}

#[derive(Deserialize)]
struct ResolveRequest {
    settings: AcpRegistrySettings,
    cwd: String,
    environment: HashMap<String, String>,
}

#[derive(Deserialize)]
struct EventsRequest {
    events: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(tag = "_tag", rename_all_fields = "camelCase")]
enum AgentEvent {
    NativeEvent {
        event: Value,
        thread_id: Option<String>,
    },
    AvailableCommands {
        instance_id: String,
        commands: Value,
    },
    LiveConfiguration {
        instance_id: String,
        configuration: Value,
    },
    UrlAuthAction {
        instance_id: String,
        action: Option<UrlAuthAction>,
    },
}

/// `AcpRegistryOperationError` as it goes over the wire.
fn refusal(reason: &str, message: &str) -> Value {
    json!({ "_tag": "AcpRegistryOperationError", "reason": reason, "message": message })
}

/// `toAcpRegistryOperationError`.
fn refusal_of(error: &AcpRegistryError) -> Value {
    let mut refused = refusal(&error.reason, &error.detail);
    refused["cause"] = json!({ "name": "AcpRegistryError", "message": error.detail });
    refused
}

/// `makeSessionManager` of AcpRegistrySessions.ts.
fn session_manager(
    providers: &Providers,
    instance_id: &str,
) -> Result<(ProviderInstance, AcpRegistrySessionManagementService), Value> {
    let instance = providers.instances.get_instance(instance_id);
    let instance = instance.ok_or_else(|| {
        let message = format!("Provider instance {instance_id} was not found.");
        refusal("instance_not_found", &message)
    })?;
    let members = instance
        .driver_members
        .downcast_ref::<BuiltInDriverMembers>();
    let manager = members.and_then(|members| members.acp_session_management.clone());
    let manager = manager.ok_or_else(|| {
        let message =
            format!("Provider instance {instance_id} does not expose ACP session management.");
        refusal("session_list_unsupported", &message)
    })?;
    Ok((instance, manager))
}

/// The status of an instance once its agent was asked what it can do. `None` when that takes too
/// long. `changes` are followed since before `now`, and `probes` counts the probes that run.
async fn checked(
    changes: BoxStream<'static, Value>,
    now: BoxFuture<'static, Value>,
    mut probes: watch::Receiver<usize>,
) -> Option<Value> {
    let mut changes = changes.fuse();
    let ended = async {
        let mut snapshot = now.await;
        loop {
            // Read before the changes: a probe publishes before it ends.
            let is_probing = *probes.borrow_and_update() > 0;
            while let Some(Some(next)) = changes.next().now_or_never() {
                snapshot = next;
            }
            if !is_acp_registry_check_running(&snapshot, is_probing) {
                return snapshot;
            }
            tokio::select! {
                next = changes.next() => match next {
                    Some(next) => snapshot = next,
                    None => return snapshot,
                },
                Ok(()) = probes.changed() => {}
            }
        }
    };
    tokio::time::timeout(CHECK_WAIT, ended).await.ok()
}

async fn checked_status(
    instance: &ProviderInstance,
    manager: &AcpRegistrySessionManagementService,
) -> Result<Value, Value> {
    let changes = (instance.snapshot.stream_changes)();
    let now = (instance.snapshot.get_snapshot)();
    let status = checked(changes, now, manager.probes()).await;
    let message = "The ACP agent was not ready in time. Try again.";
    status.ok_or_else(|| refusal("probe_failed", message))
}

/// The install permit of an agent that a client prepares.
struct Preparing {
    agents: Arc<Agents>,
    agent_id: String,
    _permit: Option<OwnedSemaphorePermit>,
}

impl Drop for Preparing {
    /// Before the permit goes back, so that nothing removes the binary in between.
    fn drop(&mut self) {
        if lock(&self.agents.prepared).remove(&self.agent_id) {
            self.agents.catalog.reserve_prepared_binary(&self.agent_id);
        }
    }
}

struct Agents {
    catalog: Arc<Catalog>,
    coordinator: AcpRegistryRuntimeCoordinator,
    providers: Registered,
    settings: SettingsService,
    uninstalls: Arc<Leases>,
    prepares: Arc<Leases>,
    deletes: Arc<Leases>,
    /// The agents whose binary the prepare that gives its lease back installed.
    prepared: Mutex<HashSet<String>>,
    /// Closes each operation that is open.
    operations: Mutex<HashMap<String, watch::Sender<bool>>>,
    /// The pages of the agents of threads that wait for the user, by instance.
    sign_ins: Mutex<HashMap<String, AbortHandle>>,
}

/// Closes an operation whose caller went away before it was open.
struct Opening {
    agents: Arc<Agents>,
    operation_id: Option<String>,
}

impl Drop for Opening {
    fn drop(&mut self) {
        if let Some(operation_id) = &self.operation_id {
            self.agents.close(operation_id);
        }
    }
}

/// For [`crate::node_calls::NodeCalls::answer_here`].
pub fn answer_here(
    catalog: Arc<Catalog>,
    coordinator: AcpRegistryRuntimeCoordinator,
    providers: Registered,
    settings: SettingsService,
) -> AnswerHere {
    let agents = Arc::new(Agents {
        catalog,
        coordinator,
        providers,
        settings,
        uninstalls: Arc::default(),
        prepares: Arc::default(),
        deletes: Arc::default(),
        prepared: Mutex::default(),
        operations: Mutex::default(),
        sign_ins: Mutex::default(),
    });
    Box::new(move |tag, payload| {
        type Answering = fn(Arc<Agents>, Value) -> BoxFuture<'static, Answer>;
        let answering: Answering = match tag {
            SEARCH_HOST => {
                |agents, payload| async move { agents.search_host(&payload).await }.boxed()
            }
            UNINSTALL_LEASE => {
                |agents, payload| async move { agents.lease_uninstall(&payload).await }.boxed()
            }
            UNINSTALL_LEASE_RENEW => {
                |agents, payload| async move { renew(&agents.uninstalls, &payload) }.boxed()
            }
            UNINSTALL_LEASE_RELEASE => {
                |agents, payload| async move { release(&agents.uninstalls, &payload).await }.boxed()
            }
            PREPARE_LEASE => {
                |agents, payload| async move { agents.lease_prepare(&payload).await }.boxed()
            }
            PREPARE_LEASE_RENEW => {
                |agents, payload| async move { renew(&agents.prepares, &payload) }.boxed()
            }
            PREPARE_LEASE_RELEASE => {
                |agents, payload| async move { agents.release_prepare(&payload).await }.boxed()
            }
            "acpManagementDeleteLease" => {
                |agents, payload| async move { agents.lease_delete(&payload).await }.boxed()
            }
            "acpManagementDeleteLeaseRenew" => {
                |agents, payload| async move { renew(&agents.deletes, &payload) }.boxed()
            }
            "acpManagementDeleteLeaseRelease" => {
                |agents, payload| async move { release(&agents.deletes, &payload).await }.boxed()
            }
            "acpManagementInstance" => {
                |agents, payload| async move { agents.instance(&payload).await }.boxed()
            }
            "acpManagementOpen" => {
                |agents, payload| async move { agents.open(&payload).await }.boxed()
            }
            "acpManagementClose" => |agents, payload| {
                let request = read::<OperationRequest>(&payload);
                let closed = request.map(|request| {
                    agents.close(&request.operation_id);
                    Value::Null
                });
                std::future::ready(closed).boxed()
            },
            "acpManagementUrlAuth" => {
                |agents, payload| async move { agents.url_auth(&payload).await }.boxed()
            }
            "acpManagementCloseSessions" => {
                |_, payload| async move { close_sessions(&payload).await }.boxed()
            }
            "acpManagementConfigured" => {
                |agents, payload| async move { agents.configured(&payload).await }.boxed()
            }
            "acpManagementRefresh" => {
                |agents, payload| async move { agents.refresh(&payload).await }.boxed()
            }
            "orchestrationAgentResolve" => {
                |agents, payload| async move { agents.resolve(&payload).await }.boxed()
            }
            "orchestrationAgentEvents" => {
                |agents, payload| async move { agents.take_events(&payload).await }.boxed()
            }
            _ => return None,
        };
        Some(answering(Arc::clone(&agents), payload.clone()))
    })
}

fn renew(leases: &Leases, payload: &Value) -> Answer {
    let LeaseRequest { lease_id } = read(payload)?;
    Ok(json!(leases.renew(&lease_id)))
}

async fn release(leases: &Leases, payload: &Value) -> Answer {
    let LeaseRequest { lease_id } = read(payload)?;
    leases.release(&lease_id).await;
    Ok(Value::Null)
}

/// Null once `take` holds something, and a defect with the reason when it does not.
async fn acquire<Kept: Send + 'static>(
    leases: &Arc<Leases>,
    lease_id: &str,
    take: impl Future<Output = Result<Kept, &'static str>> + Send + 'static,
) -> Answer {
    let take = async move {
        match take.await {
            Ok(kept) => (Ok(()), Some(kept)),
            Err(reason) => (Err(reason), None),
        }
    };
    match leases.acquire(lease_id, ACQUIRE_TIMEOUT, take).await {
        Ok(Ok(())) => Ok(Value::Null),
        Ok(Err(reason)) => Err(defect(reason)),
        Err(message) => Err(defect(&message)),
    }
}

/// Before the threads run there is no session to close.
async fn close_sessions(payload: &Value) -> Answer {
    let InstanceRequest { instance_id } = read(payload)?;
    let Ok(threads) = run::running() else {
        return Ok(Value::Null);
    };
    let sessions = &threads.runtime.provider_sessions;
    let closed = sessions.close_instance(&instance_id).await;
    closed
        .map(|()| Value::Null)
        .map_err(|_| defect("The sessions of the agent did not close"))
}

impl Agents {
    async fn providers(&self) -> Result<Arc<Providers>, Vec<CauseReason>> {
        let providers = registered(self.providers.clone()).await;
        providers.ok_or_else(|| defect("The server stops"))
    }

    async fn search_host(&self, payload: &Value) -> Answer {
        let SearchRequest { reload_index } = read(payload)?;
        Ok(self.catalog.search_host(reload_index).await)
    }

    /// `whileUninstallable`: until the lease ends no instance is added that would use the binary.
    async fn lease_uninstall(&self, payload: &Value) -> Answer {
        let AgentLeaseRequest { lease_id, agent_id } = read(payload)?;
        let (catalog, settings) = (Arc::clone(&self.catalog), self.settings.clone());
        let take = async move {
            // The id becomes a path.
            if !is_bounded_agent_id(&agent_id) {
                return Err("The agent has an invalid id");
            }
            let held = settings.hold().await;
            let (settings, unchanged) = held.map_err(|_| REFERENCES_UNREAD)?;
            let permit = catalog.install_permit(&agent_id).await;
            let permit = permit.ok_or("The server stops")?;
            catalog
                .may_uninstall(&agent_id, &settings)
                .then_some((permit, unchanged))
                .ok_or(AGENT_IN_USE)
        };
        acquire(&self.uninstalls, &lease_id, take).await
    }

    async fn lease_prepare(self: &Arc<Self>, payload: &Value) -> Answer {
        let AgentLeaseRequest { lease_id, agent_id } = read(payload)?;
        let agents = Arc::clone(self);
        let take = async move {
            let permit = agents.catalog.install_permit(&agent_id).await;
            lock(&agents.prepared).remove(&agent_id);
            Ok(Preparing {
                agents,
                agent_id,
                _permit: permit,
            })
        };
        acquire(&self.prepares, &lease_id, take).await
    }

    async fn release_prepare(&self, payload: &Value) -> Answer {
        let request: PreparedRequest = read(payload)?;
        // Once a lease lapsed, somebody may have removed the binary.
        if let Some(agent_id) = request.prepared_agent_id
            && self.prepares.renew(&request.lease_id)
        {
            lock(&self.prepared).insert(agent_id);
        }
        self.prepares.release(&request.lease_id).await;
        Ok(Value::Null)
    }

    /// Keeps an import and a delete of a session of an agent apart.
    async fn lease_delete(&self, payload: &Value) -> Answer {
        let LeaseRequest { lease_id } = read(payload)?;
        let coordinator = self.coordinator.clone();
        let take = async move {
            let (holding, held) = oneshot::channel();
            let (kept, given_back) = oneshot::channel::<()>();
            tokio::spawn(async move {
                let hold = move || async move {
                    let _ = holding.send(());
                    // Ends when `kept` is dropped.
                    let _ = given_back.await;
                    Ok::<(), ()>(())
                };
                let _ = coordinator.with_session_mutation(hold).await;
            });
            held.await
                .map(|()| kept)
                .map_err(|_| "The sessions of the agent could not be held")
        };
        acquire(&self.deletes, &lease_id, take).await
    }

    async fn instance(&self, payload: &Value) -> Answer {
        let InstanceRequest { instance_id } = read(payload)?;
        let providers = self.providers().await?;
        let (instance, manager) = match session_manager(&providers, &instance_id) {
            Ok(found) => found,
            Err(refused) => return Ok(json!({ "refused": refused })),
        };
        let snapshot = match checked_status(&instance, &manager).await {
            Ok(snapshot) => snapshot,
            Err(refused) => return Ok(json!({ "refused": refused })),
        };
        let is = |pointer: &str| snapshot.pointer(pointer) == Some(&Value::Bool(true));
        Ok(json!({
            "driver": instance.driver_kind,
            "canList": is("/nativeSessions/canList"),
            "canDelete": is("/nativeSessions/canDelete"),
            "configurableProviders": is("/configurableProviders"),
            "canLogout": is("/auth/canLogout"),
        }))
    }

    /// How to start the agent of an instance, with the folder it needs while it runs.
    async fn launch(
        &self,
        providers: &Providers,
        instance_id: &str,
        cwd: &str,
    ) -> Result<(Value, Option<TempFolder>), Value> {
        let (_, manager) = session_manager(providers, instance_id)?;
        let (settings, environment) = manager.launch();
        let resolved = self.catalog.resolve_with_folder(settings, cwd, environment);
        let (agent, folder) = resolved.await.map_err(|error| refusal_of(&error))?;
        let mut opened = json!({ "spawn": agent.spawn });
        if !settings.auth_method_id.is_empty() {
            opened["authMethodId"] = json!(settings.auth_method_id);
        }
        Ok((opened, folder))
    }

    /// Keeps what was made for the agent until the close.
    async fn open(self: &Arc<Self>, payload: &Value) -> Answer {
        let OpenRequest {
            operation_id,
            instance_id,
            cwd,
        } = read(payload)?;
        let providers = self.providers().await?;
        let mut closed = {
            let mut operations = lock(&self.operations);
            if operations.contains_key(&operation_id) {
                let message = format!("ACP operation {operation_id} is already open");
                return Err(defect(&message));
            }
            let (closing, closed) = watch::channel(false);
            operations.insert(operation_id.clone(), closing);
            closed
        };
        let mut opening = Opening {
            agents: Arc::clone(self),
            operation_id: Some(operation_id.clone()),
        };
        let (opened, answer) = oneshot::channel();
        let (agents, id) = (Arc::clone(self), operation_id.clone());
        tokio::spawn(async move {
            let keep = async {
                let launched = agents.launch(&providers, &instance_id, &cwd).await;
                let (answer, folder) =
                    launched.unwrap_or_else(|refused| (json!({ "refused": refused }), None));
                let _ = opened.send(answer);
                tokio::time::sleep(OPERATION_TTL).await;
                drop(folder);
            };
            tokio::select! {
                biased;
                _ = closed.wait_for(|closed| *closed) => {}
                () = keep => {}
            }
            lock(&agents.operations).remove(&id);
        });
        let answer = answer.await;
        opening.operation_id = None;
        answer.map_err(|_| defect(&format!("ACP operation {operation_id} was closed")))
    }

    fn close(&self, operation_id: &str) {
        if let Some(closing) = lock(&self.operations).get(operation_id) {
            closing.send_replace(true);
        }
    }

    /// Whether the user agreed to open the sign-in page that the agent asks for.
    async fn url_auth(&self, payload: &Value) -> Answer {
        let UrlAuthRequest {
            operation_id,
            instance_id,
            action,
        } = read(payload)?;
        let closed = lock(&self.operations)
            .get(&operation_id)
            .map(watch::Sender::subscribe);
        let Some(mut closed) = closed else {
            return Ok(json!(false));
        };
        let asked = self
            .coordinator
            .request_url_authentication(&instance_id, action.wire());
        Ok(json!(tokio::select! {
            biased;
            _ = closed.wait_for(|closed| *closed) => false,
            accepted = asked => accepted,
        }))
    }

    /// After a client changed a model provider of the agent: what the last probe found is stale.
    async fn configured(&self, payload: &Value) -> Answer {
        let InstanceRequest { instance_id } = read(payload)?;
        let providers = self.providers().await?;
        let (_, manager) = session_manager(&providers, &instance_id)
            .map_err(|refused| defect(refused["message"].as_str().unwrap_or_default()))?;
        manager.providers_changed().await;
        providers.registry.refresh_instance(&instance_id).await;
        Ok(Value::Null)
    }

    async fn refresh(&self, payload: &Value) -> Answer {
        let InstanceRequest { instance_id } = read(payload)?;
        let providers = self.providers().await?;
        providers.registry.refresh_instance(&instance_id).await;
        Ok(Value::Null)
    }

    async fn resolve(&self, payload: &Value) -> Answer {
        let ResolveRequest {
            settings,
            cwd,
            environment,
        } = read(payload)?;
        let resolved = self.catalog.resolve_to_start(&settings, &cwd, &environment);
        Ok(match resolved.await {
            Ok(agent) => json!({ "agent": agent }),
            Err(error) => {
                json!({ "error": { "reason": error.reason, "detail": error.detail } })
            }
        })
    }

    async fn take_events(self: &Arc<Self>, payload: &Value) -> Answer {
        let EventsRequest { events } = read(payload)?;
        for event in events {
            // One that cannot be read must not hide those after it.
            match AgentEvent::deserialize(event) {
                Ok(event) => self.take_event(event).await,
                Err(_) => tracing::warn!("Could not take what an agent of a thread told"),
            }
        }
        Ok(Value::Null)
    }

    async fn take_event(self: &Arc<Self>, event: AgentEvent) {
        match event {
            AgentEvent::NativeEvent { event, thread_id } => {
                native_events::write(event, thread_id).await;
            }
            AgentEvent::AvailableCommands {
                instance_id,
                commands,
            } => {
                let coordinator = &self.coordinator;
                coordinator
                    .publish_available_commands(&instance_id, commands)
                    .await;
            }
            AgentEvent::LiveConfiguration {
                instance_id,
                configuration,
            } => {
                let coordinator = &self.coordinator;
                coordinator
                    .publish_live_configuration(&instance_id, configuration)
                    .await;
            }
            AgentEvent::UrlAuthAction {
                instance_id,
                action,
            } => {
                let signing_in = action.map(|action| {
                    let (coordinator, id) = (self.coordinator.clone(), instance_id.clone());
                    tokio::spawn(sign_in(coordinator, id, action)).abort_handle()
                });
                let mut sign_ins = lock(&self.sign_ins);
                let previous = match signing_in {
                    Some(signing_in) => sign_ins.insert(instance_id, signing_in),
                    None => sign_ins.remove(&instance_id),
                };
                if let Some(previous) = previous {
                    previous.abort();
                }
            }
        }
    }
}

/// Shows the page where the provider is, and tells the thread's agent when the user opened it.
async fn sign_in(
    coordinator: AcpRegistryRuntimeCoordinator,
    instance_id: String,
    action: UrlAuthAction,
) {
    let asked = coordinator.request_url_authentication(&instance_id, action.wire());
    if !asked.await {
        return;
    }
    let Ok(threads) = run::running() else {
        return;
    };
    let accepted = json!({ "instanceId": instance_id, "elicitationId": action.elicitation_id });
    threads.agents.accept_url_authentication(&accepted).await;
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "acp_registry_answers_tests.rs"]
mod tests;

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "acp_registry_agent_tests.rs"]
pub(crate) mod agent_tests;

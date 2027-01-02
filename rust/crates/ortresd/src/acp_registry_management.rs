//! `server.listAcpRegistryProviders`, `server.setAcpRegistryProvider`,
//! `server.disableAcpRegistryProvider`, `server.listAcpRegistrySessions` and
//! `server.deleteAcpRegistrySession`, as ws.ts answers them in Node.
//!
//! Each of them talks to an agent process of its own, which runs here. Node keeps what its
//! provider instances share (apps/server/src/ortresd/OrtresdAcpManagement.ts): the instances with
//! their settings and secrets, what the last probe found, the sign-in pages waiting for the user,
//! the live sessions, and the permit that keeps an import and a delete of a session apart.
//!
//! Until an agent is asked to change something, a failure hands the request back. After that the
//! answer is given here, because Node would ask the agent a second time.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::{BoxFuture, ready};
use ortres_protocol::{Failure, Router};
use ortres_provider::provider_acp_registry::server_acp_registry_runtime_coordinator::{
    AcpRegistryRuntimeCoordinator, make as make_coordinator,
};
use ortres_provider::provider_acp_registry::server_acp_registry_support::AcpRegistryError;
use ortres_provider::provider_acp_registry::server_acp_registry_support::with_cline_thinking::{
    AcpSpawnInput, ResolvedAcpRegistryAgent,
};
use ortres_provider::provider_acp_registry::server_probe::acp_registry_probe_result::{
    AcpRegistryCatalog, AcpRegistryManagementInput, AcpRegistryOperationError,
    AcpRegistryProbeServices, SetProviderRequest,
};
use ortres_provider::provider_acp_registry::server_probe::management_timeout::ACP_REGISTRY_SESSION_CURSOR_MAX_LENGTH;
use ortres_provider::provider_acp_registry::server_probe::management_timeout::{
    AcpRegistryListSessionsResult, delete_acp_registry_session, disable_acp_registry_provider,
    list_acp_registry_providers, list_acp_registry_sessions, set_acp_registry_provider,
};
use ortres_provider::provider_acp_registry::server_probe::session_pages::AcpRegistrySessionPages;
use ortres_provider::provider_acp_registry::server_runtime_factories::AcpRegistryRuntimes;
use ortres_provider::server_acp_session_runtime::spawn::AcpProcessHost;
use ortres_provider::settings::AcpRegistrySettings;
use ortres_shared::js_text::js_trim;
use rusqlite::{Connection, OptionalExtension as _};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::acp_registry_catalog::{LeaseTags, NodeLease};
use crate::acp_registry_host::agent_process_host;
use crate::db::Store;
use crate::methods::{Deferred, hand_back_because, require_scope};
use crate::node_calls::NodeCalls;
use crate::project::agent_session_importer::native_history::is_native_history_pending;
use crate::provider::acp_registry_sessions::imported_thread_id;
use crate::provider::provider_auth_rpc::read_instance;
use crate::settings_plain::utf16_len;

const LIST_PROVIDERS: &str = "server.listAcpRegistryProviders";
const SET_PROVIDER: &str = "server.setAcpRegistryProvider";
const DISABLE_PROVIDER: &str = "server.disableAcpRegistryProvider";
const LIST_SESSIONS: &str = "server.listAcpRegistrySessions";
const DELETE_SESSION: &str = "server.deleteAcpRegistrySession";

/// The methods here, with the scope of each.
const METHODS: [(&str, &str); 5] = [
    (LIST_PROVIDERS, "orchestration:read"),
    (SET_PROVIDER, "providers:manage"),
    (DISABLE_PROVIDER, "providers:manage"),
    (LIST_SESSIONS, "orchestration:read"),
    (DELETE_SESSION, "orchestration:operate"),
];

const INSTANCE: &str = "acpManagementInstance";
const OPEN: &str = "acpManagementOpen";
const CLOSE: &str = "acpManagementClose";
const URL_AUTH: &str = "acpManagementUrlAuth";
const CLOSE_SESSIONS: &str = "acpManagementCloseSessions";
const CONFIGURED: &str = "acpManagementConfigured";
/// Holds Node's session mutation permit, for a deletion here or an import.
pub(crate) const DELETE_TAGS: LeaseTags = LeaseTags {
    acquire: "acpManagementDeleteLease",
    renew: "acpManagementDeleteLeaseRenew",
    release: "acpManagementDeleteLeaseRelease",
};

const CALL_TIMEOUT: Duration = Duration::from_secs(10);
/// Node may first install the agent, and has 40 s for it.
const OPEN_TIMEOUT: Duration = Duration::from_secs(35);
/// Past `MANAGEMENT_TIMEOUT`, which ends the operation the user is asked for.
const URL_AUTH_TIMEOUT: Duration = Duration::from_secs(65);
/// A probe may first install the agent.
const CONFIGURED_TIMEOUT: Duration = Duration::from_secs(150);
const MAX_HEADERS: usize = 32;

pub fn handles(tag: &str) -> bool {
    METHODS.iter().any(|(method, _)| *method == tag)
}

/// A trimmed, non-empty string of at most `max` UTF-16 code units, which Node decodes to itself.
pub(crate) fn trimmed(value: Option<&Value>, max: usize) -> Option<String> {
    let text = value?.as_str()?;
    (!text.is_empty() && js_trim(text) == text && utf16_len(text) <= max).then(|| text.to_owned())
}

fn is_text(value: &Value, max: usize) -> bool {
    value.as_str().is_some_and(|text| utf16_len(text) <= max)
}

#[derive(Clone)]
struct Target {
    instance_id: String,
    project_id: String,
}

fn read_target(payload: &Value) -> Option<Target> {
    let instance_id = read_instance(payload)?;
    (payload["instanceId"] == instance_id).then_some(())?;
    Some(Target {
        instance_id,
        project_id: trimmed(payload.get("projectId"), usize::MAX)?,
    })
}

/// `cursor`; the outer `None` is an input Node refuses.
fn read_cursor(payload: &Value) -> Option<Option<String>> {
    match payload.get("cursor") {
        None => Some(None),
        Some(cursor) if is_text(cursor, ACP_REGISTRY_SESSION_CURSOR_MAX_LENGTH) => {
            Some(cursor.as_str().map(str::to_owned))
        }
        Some(_) => None,
    }
}

fn read_provider_id(payload: &Value) -> Option<String> {
    trimmed(payload.get("providerId"), 256)
}

fn read_provider(payload: &Value) -> Option<SetProviderRequest> {
    let headers = payload.get("headers");
    if let Some(headers) = headers {
        let valid = headers.as_object()?.iter().all(|(name, value)| {
            !name.is_empty()
                && js_trim(name) == name
                && utf16_len(name) <= 128
                && is_text(value, 8_192)
        });
        valid.then_some(())?;
    }
    let base_url = payload.get("baseUrl").filter(|url| is_text(url, 2_048))?;
    Some(SetProviderRequest {
        provider_id: read_provider_id(payload)?,
        api_type: trimmed(payload.get("apiType"), 64)?,
        base_url: base_url.as_str()?.to_owned(),
        headers: headers.cloned(),
    })
}

pub(crate) fn read_session_id(payload: &Value) -> Option<String> {
    trimmed(payload.get("sessionId"), 1_024)
}

pub fn is_valid_input(tag: &str, payload: &Value) -> bool {
    read_target(payload).is_some()
        && match tag {
            LIST_PROVIDERS => true,
            SET_PROVIDER => read_provider(payload).is_some(),
            DISABLE_PROVIDER => read_provider_id(payload).is_some(),
            LIST_SESSIONS => read_cursor(payload).is_some(),
            DELETE_SESSION => read_session_id(payload).is_some(),
            _ => false,
        }
}

pub fn routes(
    router: Router,
    scopes: &Arc<Vec<String>>,
    db: &Arc<Store>,
    node: &Arc<NodeCalls>,
) -> Router {
    routes_with(router, scopes, db, node, agent_process_host)
}

pub(crate) fn routes_with(
    mut router: Router,
    scopes: &Arc<Vec<String>>,
    db: &Arc<Store>,
    node: &Arc<NodeCalls>,
    process_host: fn() -> AcpProcessHost,
) -> Router {
    let management = AcpManagement {
        db: db.clone(),
        node: node.clone(),
        process_host,
        session_pages: Arc::new(AcpRegistrySessionPages::new()),
    };
    for (tag, scope) in METHODS {
        let (scopes, management) = (scopes.clone(), management.clone());
        router = router.unary(tag, move |payload, _| {
            let (scopes, management) = (scopes.clone(), management.clone());
            async move {
                require_scope(&scopes, scope)?;
                management.answer(tag, payload).await
            }
            .boxed()
        });
    }
    router
}

fn refusal(reason: &str, message: impl Into<String>) -> Failure {
    Failure::Fail(json!({
        "_tag": "AcpRegistryOperationError",
        "reason": reason,
        "message": message.into(),
    }))
}

fn configuration_refusal(message: impl Into<String>) -> Failure {
    refusal("provider_configuration_failed", message)
}

pub(crate) fn failure(error: &AcpRegistryOperationError) -> Failure {
    serde_json::to_value(error).map_or_else(|_| hand_back_because(Deferred::Other), Failure::Fail)
}

/// For a change of a session that did not get its turn.
pub(crate) fn no_turn(reason: &str) -> Failure {
    let message = "Another change of an agent's sessions is still running. Try again later.";
    refusal(reason, message)
}

/// `acpManagementInstance`: the driver, and what the last probe found the agent can do.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Instance {
    driver: String,
    can_list: bool,
    can_delete: bool,
    configurable_providers: bool,
}

/// `acpManagementOpen`. No `Debug`: the environment holds secrets.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Opened {
    spawn: AcpSpawnInput,
    auth_method_id: Option<String>,
}

/// The agent Node resolved.
struct ResolvedAgent(AcpSpawnInput);

impl AcpRegistryCatalog for ResolvedAgent {
    fn resolve<'a>(
        &'a self,
        _: &'a AcpRegistrySettings,
        _: &'a str,
        _: &'a HashMap<String, String>,
    ) -> BoxFuture<'a, Result<ResolvedAcpRegistryAgent, AcpRegistryError>> {
        ready(Ok(ResolvedAcpRegistryAgent {
            agent: None,
            distribution: "local".to_owned(),
            spawn: self.0.clone(),
        }))
        .boxed()
    }
}

/// An operation open in Node, which keeps the files the agent needs until it is closed.
struct Operation {
    node: Arc<NodeCalls>,
    id: String,
}

impl Drop for Operation {
    fn drop(&mut self) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let (node, id) = (self.node.clone(), std::mem::take(&mut self.id));
        runtime.spawn(async move {
            // One Node did not hear about ends there on its own.
            let _ = node
                .call(CLOSE, json!({ "operationId": id }), CALL_TIMEOUT)
                .await;
        });
    }
}

/// What one operation runs its agent with.
struct Agent {
    services: AcpRegistryProbeServices,
    input: AcpRegistryManagementInput,
    sign_ins: tokio::task::JoinHandle<()>,
    _operation: Operation,
}

impl Drop for Agent {
    fn drop(&mut self) {
        self.sign_ins.abort();
    }
}

/// Has Node ask the user about each sign-in page the agent wants opened.
fn relay_sign_ins(
    coordinator: AcpRegistryRuntimeCoordinator,
    node: Arc<NodeCalls>,
    operation_id: String,
    instance_id: String,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let answers = coordinator.clone();
        let instance = instance_id.clone();
        let relay = move |action: Option<Value>| {
            let Some(action) = action else {
                return ready(());
            };
            let (coordinator, node) = (answers.clone(), node.clone());
            let consent = json!({
                "instanceId": instance,
                "elicitationId": action["elicitationId"],
            });
            let asked = json!({
                "operationId": operation_id,
                "instanceId": instance,
                "action": action,
            });
            // A later page replaces an open one, so it must not wait for its answer.
            tokio::spawn(async move {
                let accepted = node.call(URL_AUTH, asked, URL_AUTH_TIMEOUT).await;
                if accepted == Ok(Value::Bool(true)) {
                    coordinator.accept_url_authentication(&consent).await;
                } else {
                    coordinator.decline_url_authentication(&consent);
                }
            });
            ready(())
        };
        coordinator.watch_url_auth_action(&instance_id, relay).await;
    })
}

#[derive(Clone)]
struct AcpManagement {
    db: Arc<Store>,
    node: Arc<NodeCalls>,
    process_host: fn() -> AcpProcessHost,
    session_pages: Arc<AcpRegistrySessionPages>,
}

impl AcpManagement {
    async fn answer(self, tag: &'static str, payload: Value) -> Result<Value, Failure> {
        let gate = || hand_back_because(Deferred::Gate);
        let target = read_target(&payload).ok_or_else(gate)?;
        match tag {
            LIST_PROVIDERS => self.list_providers(&target).await,
            LIST_SESSIONS => {
                let cursor = read_cursor(&payload).ok_or_else(gate)?;
                self.list_sessions(&target, cursor.as_deref()).await
            }
            SET_PROVIDER => {
                let provider = read_provider(&payload).ok_or_else(gate)?;
                to_its_end(async move { self.set_provider(&target, provider).await }).await
            }
            DISABLE_PROVIDER => {
                let provider_id = read_provider_id(&payload).ok_or_else(gate)?;
                to_its_end(async move { self.disable_provider(&target, &provider_id).await }).await
            }
            DELETE_SESSION => {
                let session_id = read_session_id(&payload).ok_or_else(gate)?;
                to_its_end(async move { self.delete_session(&target, session_id).await }).await
            }
            _ => Err(gate()),
        }
    }

    async fn read<T: Send + 'static>(
        &self,
        read: impl FnOnce(&Connection) -> Option<T> + Send + 'static,
    ) -> Result<T, Failure> {
        let db = self.db.clone();
        tokio::task::spawn_blocking(move || db.read(read))
            .await
            .ok()
            .flatten()
            .ok_or_else(|| hand_back_because(Deferred::Db))
    }

    /// `acpRegistrySessions.project`: its folder.
    async fn project_root(&self, project_id: &str) -> Result<String, Failure> {
        let id = project_id.to_owned();
        let project = self
            .read(move |connection| {
                ortres_store::project_store::get_project_shell(connection, &id).ok()
            })
            .await?;
        let Some(project) = project else {
            return Err(refusal(
                "project_not_found",
                format!("Project {project_id} was not found."),
            ));
        };
        project["workspaceRoot"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| hand_back_because(Deferred::Db))
    }

    /// Asks Node, and passes its refusal on.
    async fn ask<T: serde::de::DeserializeOwned>(
        &self,
        tag: &str,
        payload: Value,
        timeout: Duration,
    ) -> Result<T, Failure> {
        let answer = self.node.call(tag, payload, timeout).await;
        let mut answer = answer.map_err(|_| {
            refusal(
                "probe_failed",
                "The ACP agent was not ready in time. Try again.",
            )
        })?;
        if let Some(refused) = answer.get_mut("refused") {
            return Err(Failure::Fail(refused.take()));
        }
        serde_json::from_value(answer).map_err(|_| hand_back_because(Deferred::NodeCall))
    }

    /// `acpRegistrySessions.sessionManager`.
    async fn instance(&self, target: &Target) -> Result<Instance, Failure> {
        let payload = json!({ "instanceId": target.instance_id });
        self.ask(INSTANCE, payload, CALL_TIMEOUT).await
    }

    async fn open(&self, target: &Target, cwd: &str) -> Result<Agent, Failure> {
        let id = uuid::Uuid::new_v4().to_string();
        let operation = Operation {
            node: self.node.clone(),
            id: id.clone(),
        };
        let payload = json!({
            "operationId": id,
            "instanceId": target.instance_id,
            "cwd": cwd,
        });
        let opened: Opened = self.ask(OPEN, payload, OPEN_TIMEOUT).await?;
        let coordinator = make_coordinator();
        Ok(Agent {
            services: AcpRegistryProbeServices {
                catalog: Arc::new(ResolvedAgent(opened.spawn)),
                runtimes: Arc::new(AcpRegistryRuntimes::new((self.process_host)())),
                runtime_coordinator: Some(coordinator.clone()),
                has_pty: false,
            },
            input: AcpRegistryManagementInput {
                instance_id: target.instance_id.clone(),
                settings: AcpRegistrySettings {
                    auth_method_id: opened.auth_method_id.unwrap_or_default(),
                    ..AcpRegistrySettings::default()
                },
                cwd: cwd.to_owned(),
                environment: HashMap::new(),
                model_discovery: None,
            },
            sign_ins: relay_sign_ins(
                coordinator,
                self.node.clone(),
                id,
                target.instance_id.clone(),
            ),
            _operation: operation,
        })
    }

    async fn list_providers(&self, target: &Target) -> Result<Value, Failure> {
        let root = self.project_root(&target.project_id).await?;
        if !self.instance(target).await?.configurable_providers {
            return Err(refusal(
                "providers_unsupported",
                "The ACP agent does not advertise provider configuration.",
            ));
        }
        self.listed_providers(target, &root).await
    }

    async fn listed_providers(&self, target: &Target, root: &str) -> Result<Value, Failure> {
        let agent = self.open(target, root).await?;
        let listed = list_acp_registry_providers(&agent.services, &agent.input).await;
        serde_json::to_value(listed.map_err(|error| failure(&error))?)
            .map_err(|_| hand_back_because(Deferred::Other))
    }

    /// The listed provider, as `providers/list` names it.
    async fn listed_provider(
        &self,
        target: &Target,
        root: &str,
        provider_id: &str,
    ) -> Result<Option<Value>, Failure> {
        let listed = self.listed_providers(target, root).await?;
        let mut providers = listed["providers"].as_array().into_iter().flatten();
        Ok(providers
            .find(|provider| provider["providerId"] == provider_id)
            .cloned())
    }

    async fn set_provider(
        &self,
        target: &Target,
        provider: SetProviderRequest,
    ) -> Result<Value, Failure> {
        let root = self.project_root(&target.project_id).await?;
        self.instance(target).await?;
        let headers = provider.headers.as_ref().and_then(Value::as_object);
        if headers.is_some_and(|headers| headers.len() > MAX_HEADERS) {
            return Err(configuration_refusal(
                "ACP provider configuration accepts at most 32 headers.",
            ));
        }
        let listed = self
            .listed_provider(target, &root, &provider.provider_id)
            .await?;
        let supported = listed.is_some_and(|listed| {
            let mut supported = listed["supported"].as_array().into_iter().flatten();
            supported.any(|api_type| *api_type == provider.api_type)
        });
        if !supported {
            return Err(configuration_refusal(format!(
                "Provider {} does not support {}.",
                provider.provider_id, provider.api_type
            )));
        }
        let agent = self.open_to_change(target, &root).await?;
        set_acp_registry_provider(&agent.services, &agent.input, provider)
            .await
            .map_err(|error| failure(&error))?;
        drop(agent);
        self.configured(target).await;
        Ok(json!({ "configured": true }))
    }

    async fn disable_provider(&self, target: &Target, provider_id: &str) -> Result<Value, Failure> {
        let root = self.project_root(&target.project_id).await?;
        self.instance(target).await?;
        let Some(listed) = self.listed_provider(target, &root, provider_id).await? else {
            return Err(configuration_refusal(format!(
                "Provider {provider_id} was not advertised by the ACP agent."
            )));
        };
        if listed["required"] == true {
            return Err(configuration_refusal(format!(
                "Provider {provider_id} is required and cannot be disabled."
            )));
        }
        let agent = self.open_to_change(target, &root).await?;
        disable_acp_registry_provider(&agent.services, &agent.input, provider_id)
            .await
            .map_err(|error| failure(&error))?;
        drop(agent);
        self.configured(target).await;
        Ok(json!({ "disabled": true }))
    }

    /// `providerSessionManager.closeInstance`, then the agent of the change.
    async fn open_to_change(&self, target: &Target, root: &str) -> Result<Agent, Failure> {
        let payload = json!({ "instanceId": target.instance_id });
        self.ask::<Value>(CLOSE_SESSIONS, payload, OPEN_TIMEOUT)
            .await?;
        self.open(target, root).await
    }

    /// Node drops what it knew of the providers and probes the agent again. The change is made, so
    /// a failure here is not the caller's.
    async fn configured(&self, target: &Target) {
        let payload = json!({ "instanceId": target.instance_id });
        let refreshed = self
            .node
            .call(CONFIGURED, payload, CONFIGURED_TIMEOUT)
            .await;
        if refreshed.is_err() {
            eprintln!("ortresd: Node did not refresh an ACP agent after its provider changed");
        }
    }

    async fn list_sessions(&self, target: &Target, cursor: Option<&str>) -> Result<Value, Failure> {
        let root = self.project_root(&target.project_id).await?;
        let instance = self.instance(target).await?;
        if !instance.can_list {
            return Err(refusal(
                "session_list_unsupported",
                "The ACP agent does not advertise session listing.",
            ));
        }
        let management = self.clone();
        let fetch_target = target.clone();
        let fetch_root = root.clone();
        let listed = self
            .session_pages
            .list(&root, cursor, move |cursor| async move {
                let agent =
                    management
                        .open(&fetch_target, &fetch_root)
                        .await
                        .map_err(|failure| {
                            let message = match failure {
                                Failure::Fail(value) | Failure::Die(value) => value
                                    .get("message")
                                    .and_then(Value::as_str)
                                    .unwrap_or("The ACP agent could not list its sessions.")
                                    .to_owned(),
                            };
                            AcpRegistryOperationError {
                                reason: "probe_failed".to_owned(),
                                message,
                                auth_methods: None,
                                auth_action: None,
                                cause: None,
                            }
                        })?;
                let listed =
                    list_acp_registry_sessions(&agent.services, &agent.input, cursor.as_deref())
                        .await?;
                drop(agent);
                Ok(listed)
            })
            .await
            .map_err(|error| failure(&error))?;
        let instance_id = target.instance_id.clone();
        self.read(move |connection| {
            with_imported_threads(connection, &instance.driver, &instance_id, listed)
        })
        .await
    }

    async fn delete_session(&self, target: &Target, session_id: String) -> Result<Value, Failure> {
        let lease = NodeLease::acquire(&self.node, &DELETE_TAGS, json!({}))
            .await
            .ok_or_else(|| no_turn("session_delete_failed"))?;
        let deleted = self.delete_while_held(target, session_id, &lease).await;
        lease.release().await;
        deleted
    }

    async fn delete_while_held(
        &self,
        target: &Target,
        session_id: String,
        lease: &NodeLease,
    ) -> Result<Value, Failure> {
        let root = self.project_root(&target.project_id).await?;
        let instance = self.instance(target).await?;
        if !instance.can_delete {
            return Err(refusal(
                "session_delete_unsupported",
                "The ACP agent does not advertise session deletion.",
            ));
        }
        let (instance_id, native_id) = (target.instance_id.clone(), session_id.clone());
        let imported = self
            .read(move |connection| {
                imported_thread(connection, &instance.driver, &instance_id, &native_id)
            })
            .await?;
        if imported.is_some() {
            return Err(refusal(
                "session_delete_failed",
                "Delete the imported Ortres thread before deleting its native ACP session.",
            ));
        }
        let agent = self.open(target, &root).await?;
        // Without it, an import could have made a thread of the session meanwhile.
        if !lease.held.is_held() {
            return Err(no_turn("session_delete_failed"));
        }
        delete_acp_registry_session(&agent.services, &agent.input, &session_id)
            .await
            .map_err(|error| failure(&error))?;
        self.session_pages.forget_session(&session_id);
        Ok(json!({ "deleted": true }))
    }
}

/// Runs a change to its end, also when its caller leaves.
pub(crate) async fn to_its_end(
    change: impl Future<Output = Result<Value, Failure>> + Send + 'static,
) -> Result<Value, Failure> {
    // A panic may have come after the change, so it is not handed back.
    tokio::spawn(change)
        .await
        .unwrap_or_else(|_| Err(Failure::Die(json!("The ACP agent's change did not finish"))))
}

/// `findOwner`; the outer `None` is a read that failed.
fn find_owner(
    connection: &Connection,
    driver: &str,
    instance_id: &str,
    session_id: &str,
) -> Option<Option<String>> {
    connection
        .prepare_cached(
            "SELECT provider.thread_id
             FROM orchestration_v2_projection_provider_threads AS provider
             JOIN orchestration_v2_projection_threads AS thread
               ON thread.thread_id = provider.thread_id
             WHERE provider.driver = ?
               AND provider.provider_instance_id = ?
               AND (CASE WHEN json_valid(provider.payload_json)
                 THEN json_extract(provider.payload_json, '$.nativeThreadRef.nativeId') END) = ?
               AND thread.deleted_at IS NULL
             ORDER BY thread.updated_at DESC
             LIMIT 1",
        )
        .and_then(|mut statement| {
            statement
                .query_row([driver, instance_id, session_id], |row| row.get(0))
                .optional()
        })
        .ok()
}

/// `findOwners`; the outer `None` is a read that failed.
fn find_owners(
    connection: &Connection,
    driver: &str,
    instance_id: &str,
    session_ids: &[String],
) -> Option<HashMap<String, String>> {
    if session_ids.is_empty() {
        return Some(HashMap::new());
    }
    #[cfg(test)]
    OWNERSHIP_QUERIES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let wanted = serde_json::to_string(session_ids).ok()?;
    let mut statement = connection
        .prepare_cached(
            "SELECT wanted.value, provider.thread_id
             FROM json_each(?3) AS wanted
             JOIN orchestration_v2_projection_provider_threads AS provider
               ON provider.driver = ?1
              AND provider.provider_instance_id = ?2
              AND (CASE WHEN json_valid(provider.payload_json)
                THEN json_extract(provider.payload_json, '$.nativeThreadRef.nativeId') END) = wanted.value
             JOIN orchestration_v2_projection_threads AS thread
               ON thread.thread_id = provider.thread_id
             WHERE thread.deleted_at IS NULL
             ORDER BY wanted.value, thread.updated_at DESC",
        )
        .ok()?;
    let rows = statement
        .query_map([driver, instance_id, wanted.as_str()], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .ok()?;
    let mut owners = HashMap::new();
    for row in rows {
        let (session_id, thread_id) = row.ok()?;
        owners.entry(session_id).or_insert(thread_id);
    }
    Some(owners)
}

#[cfg(test)]
pub(crate) static OWNERSHIP_QUERIES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// The thread a native session was imported to, with its shell.
fn imported_thread(
    connection: &Connection,
    driver: &str,
    instance_id: &str,
    session_id: &str,
) -> Option<Option<(String, Value)>> {
    let thread_id = find_owner(connection, driver, instance_id, session_id)?
        .unwrap_or_else(|| imported_thread_id(driver, instance_id, session_id));
    let shell = ortres_store::shell_snapshot::get_thread_shell_by_value(connection, &thread_id)?;
    Some(shell.map(|shell| (thread_id, shell)))
}

fn with_imported_threads(
    connection: &Connection,
    driver: &str,
    instance_id: &str,
    listed: AcpRegistryListSessionsResult,
) -> Option<Value> {
    let session_ids: Vec<String> = listed
        .sessions
        .iter()
        .map(|session| session.session_id.clone())
        .collect();
    let owners = find_owners(connection, driver, instance_id, &session_ids)?;
    let mut answer = serde_json::to_value(&listed).ok()?;
    for (session, encoded) in listed
        .sessions
        .iter()
        .zip(answer["sessions"].as_array_mut()?)
    {
        let thread_id = owners
            .get(&session.session_id)
            .cloned()
            .unwrap_or_else(|| imported_thread_id(driver, instance_id, &session.session_id));
        let Some(shell) =
            ortres_store::shell_snapshot::get_thread_shell_by_value(connection, &thread_id)?
        else {
            continue;
        };
        encoded["importedThreadId"] = json!(thread_id);
        let has_run = !shell["latestRunId"].is_null();
        if is_native_history_pending(shell["historyOrigin"].as_str(), has_run) {
            encoded["nativeHistoryPending"] = json!(true);
        }
    }
    Some(answer)
}

#[cfg(test)]
#[path = "acp_registry_management_tests.rs"]
pub(crate) mod tests;

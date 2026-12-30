#![allow(dead_code)]

//! The provider instances of the threads ortresd runs. Node keeps them, probes them and signs
//! them in (apps/server/src/ortresd/OrtresdProviderInstances.ts), and sends them here after each
//! change; ortresd only runs their sessions. So one process starts an agent to look at it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::future::{BoxFuture, FutureExt as _, ready};
use ortres_orchestration::provider_adapter_registry::{
    ProviderAdapterAuth, ProviderAdapterInstances, RegisteredProviderInstance, SessionOpenRefusal,
    SessionStart, SnapshotEffect,
};
use ortres_orchestration::provider_event_ingestor::normalize::{
    GetInstance, ProviderInstanceSnapshot,
};
use ortres_orchestration::provider_turn_start_service::{
    ProviderTurnStartAuth, ProviderTurnStartProviders, TryHandlePromptCommandInput,
};
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::{ProviderAdapterV2OpenSessionInput, RuntimeMode};
use ortres_provider::provider_core::server_driver::ProviderDriverCreateInput;
use ortres_provider::provider_core::server_provider_adapter::{
    OrchestrationV2ProviderCapabilities, ProviderAdapterV2, ProviderAdapterV2SessionRuntime,
    ProviderSelectionTransitionInput, ProviderSelectionTransitionPlan,
};
use ortres_provider::provider_core::server_provider_auth_flow::{
    CredentialBinding, ProviderSetupError,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::node_calls::NodeCalls;

const SIGN_IN_CHANGING: &str = "orchestrationSignInChanging";
const PROMPT_COMMAND: &str = "orchestrationPromptCommand";
pub(crate) const REFRESH: &str = "orchestrationProviderRefresh";
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(10);
/// A sign-out stops the sessions first, and an agent gets 30 seconds to end.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(120);
/// A probe starts the agent.
pub(crate) const REFRESH_TIMEOUT: Duration = Duration::from_secs(120);

/// Makes the adapter of an instance: the same one for the same input, since each lookup calls it.
/// Its error reaches the user, so it must hold nothing of the config or the environment.
pub type MakeAdapter = Arc<
    dyn Fn(
            ProviderDriverCreateInput<Value>,
        ) -> BoxFuture<'static, Result<Arc<dyn ProviderAdapterV2>, String>>
        + Send
        + Sync,
>;

#[derive(Clone, Deserialize)]
struct Binding {
    owner: String,
    key: String,
}

/// An instance as Node sends it. No `Debug`: `config` and `environment` can hold secrets.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    instance_id: String,
    driver: String,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    accent_color: Option<String>,
    #[serde(default)]
    environment: Vec<Value>,
    enabled: bool,
    #[serde(default)]
    config: Value,
    #[serde(default)]
    inference_server_id: Option<String>,
    continuation_key: String,
    #[serde(default)]
    credential_binding: Option<Binding>,
    /// Cursor's models, for Ortres and as its SDK has them.
    #[serde(default)]
    cursor_catalog: Value,
    /// The encoded `ServerProvider`.
    snapshot: Value,
}

impl Entry {
    /// What the adapter is made from.
    fn driver_input(&self) -> ProviderDriverCreateInput<Value> {
        ProviderDriverCreateInput {
            instance_id: self.instance_id.clone(),
            display_name: self.display_name.clone(),
            accent_color: self.accent_color.clone(),
            environment: self.environment.clone(),
            enabled: self.enabled,
            config: self.config.clone(),
            inference_server_id: self.inference_server_id.clone(),
        }
    }
}

#[derive(Deserialize)]
struct Sent {
    /// Counts up: one send can overtake another on its way.
    revision: u64,
    instances: Vec<Entry>,
    /// Every `ServerProvider` as Node shows it. An instance's own snapshot has no models until its
    /// first check, where these keep the ones of the last start.
    providers: Vec<Value>,
}

#[derive(Default)]
struct Known {
    revision: Option<u64>,
    instances: Vec<Entry>,
    providers: Vec<Value>,
}

/// What Node sent last. Node sends it before the threads run here, so it outlives no adapter.
#[derive(Clone, Default)]
pub struct KnownInstances {
    known: Arc<Mutex<Known>>,
    changes: watch::Sender<()>,
}

impl KnownInstances {
    fn lock(&self) -> MutexGuard<'_, Known> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `internal.orchestration.instances`. `None` for a payload that is not one.
    pub fn receive(&self, payload: Value) -> Option<()> {
        let sent: Sent = serde_json::from_value(payload).ok()?;
        let mut known = self.lock();
        if known.revision.is_none_or(|known| known < sent.revision) {
            *known = Known {
                revision: Some(sent.revision),
                instances: sent.instances,
                providers: sent.providers,
            };
            drop(known);
            self.changes.send_replace(());
        }
        Some(())
    }

    /// Resolves once Node has made the instance anew from something else than `input`, or removed
    /// it.
    pub fn replaced(
        &self,
        input: ProviderDriverCreateInput<Value>,
    ) -> impl Future<Output = ()> + Send + use<> {
        let (instances, mut changes) = (self.clone(), self.changes.subscribe());
        async move {
            loop {
                let entry = instances.entry(&input.instance_id);
                if entry.is_none_or(|entry| entry.driver_input() != input) {
                    return;
                }
                if changes.changed().await.is_err() {
                    return;
                }
            }
        }
    }

    fn entry(&self, instance_id: &str) -> Option<Entry> {
        let known = self.lock();
        let mut entries = known.instances.iter();
        entries
            .find(|entry| entry.instance_id == instance_id)
            .cloned()
    }

    pub fn driver(&self, instance_id: &str) -> Option<String> {
        self.entry(instance_id).map(|entry| entry.driver)
    }

    /// Every `ServerProvider`, encoded.
    pub fn providers(&self) -> Vec<Value> {
        self.lock().providers.clone()
    }

    /// The last status of an instance, as an encoded `ServerProvider`.
    pub fn status(&self, instance_id: &str) -> Option<Value> {
        self.entry(instance_id).map(|entry| entry.snapshot)
    }

    /// `{ models, sdkModels }`; `null` for an instance of another driver.
    pub fn cursor_catalog(&self, instance_id: &str) -> Value {
        let entry = self.entry(instance_id);
        entry.map_or(Value::Null, |entry| entry.cursor_catalog)
    }
}

#[derive(Clone)]
pub struct NodeInstances {
    node: Arc<NodeCalls>,
    /// By driver kind. An instance of any other driver refuses its sessions.
    make_adapters: Arc<HashMap<String, MakeAdapter>>,
    known: KnownInstances,
}

impl NodeInstances {
    pub fn new(
        node: Arc<NodeCalls>,
        known: KnownInstances,
        make_adapters: HashMap<String, MakeAdapter>,
    ) -> Self {
        Self {
            node,
            make_adapters: Arc::new(make_adapters),
            known,
        }
    }

    fn entry(&self, instance_id: &str) -> Option<Entry> {
        self.known.entry(instance_id)
    }

    /// The access levels the instance's agent has. `None` when its status does not say.
    pub fn supported_runtime_modes(&self, instance_id: &str) -> Option<Vec<RuntimeMode>> {
        let snapshot = self.entry(instance_id)?.snapshot;
        serde_json::from_value(snapshot.get("supportedRuntimeModes")?.clone()).ok()
    }

    pub fn get_instance_snapshot(&self) -> GetInstance {
        let instances = self.clone();
        Arc::new(move |instance_id| {
            let found = instances.entry(&instance_id);
            let snapshot = found.map(|_| ProviderInstanceSnapshot {
                get_snapshot: instances.snapshot(&instance_id),
                refresh_usage: None,
            });
            ready(snapshot).boxed()
        })
    }

    /// The status Node sent last. `null` once the instance is gone.
    fn snapshot(&self, instance_id: &str) -> SnapshotEffect {
        let (instances, id) = (self.clone(), instance_id.to_owned());
        Arc::new(move || {
            let entry = instances.entry(&id);
            ready(entry.map_or(Value::Null, |entry| entry.snapshot)).boxed()
        })
    }

    /// Has Node look at the agent again. Without an answer the last status stands.
    fn refreshed(&self, instance_id: &str) -> SnapshotEffect {
        let (instances, id) = (self.clone(), instance_id.to_owned());
        Arc::new(move || {
            let (instances, id) = (instances.clone(), id.clone());
            async move {
                let request = json!({ "instanceId": id });
                match instances.node.call(REFRESH, request, REFRESH_TIMEOUT).await {
                    Ok(snapshot) if snapshot.is_object() => snapshot,
                    _ => (instances.snapshot(&id))().await,
                }
            }
            .boxed()
        })
    }

    async fn registered(&self, entry: Entry) -> RegisteredProviderInstance {
        let adapter = match self.make_adapters.get(&entry.driver) {
            Some(make) => make(entry.driver_input()).await,
            // Node takes the threads back at the next start, because this provider is on.
            None => Err(format!(
                "{} was turned on while Ortres was running. Restart Ortres to use it.",
                entry.display_name.as_ref().unwrap_or(&entry.instance_id)
            )),
        };
        let orchestration_adapter = adapter.unwrap_or_else(|detail| {
            Arc::new(NotHere {
                instance_id: entry.instance_id.clone(),
                driver: entry.driver.clone(),
                detail,
            })
        });
        let binding = entry.credential_binding.map(|binding| CredentialBinding {
            owner: binding.owner,
            key: binding.key,
        });
        RegisteredProviderInstance {
            get_snapshot: self.snapshot(&entry.instance_id),
            refresh_snapshot: self.refreshed(&entry.instance_id),
            orchestration_adapter,
            auth: Some(Arc::new(NodeSignIn {
                node: Arc::clone(&self.node),
                instance_id: entry.instance_id.clone(),
                binding,
            })),
            instance_id: entry.instance_id,
            driver_kind: entry.driver,
            display_name: entry.display_name,
            enabled: entry.enabled,
            continuation_key: entry.continuation_key,
        }
    }
}

impl ProviderAdapterInstances for NodeInstances {
    fn get_instance(
        &self,
        instance_id: &str,
    ) -> BoxFuture<'static, Option<RegisteredProviderInstance>> {
        let (instances, entry) = (self.clone(), self.entry(instance_id));
        async move { Some(instances.registered(entry?).await) }.boxed()
    }

    fn list_instances(&self) -> BoxFuture<'static, Vec<RegisteredProviderInstance>> {
        let (instances, entries) = (self.clone(), self.known.lock().instances.clone());
        async move {
            let mut all = Vec::new();
            for entry in entries {
                all.push(instances.registered(entry).await);
            }
            all
        }
        .boxed()
    }
}

impl ProviderTurnStartProviders for NodeInstances {
    fn get_providers(&self) -> BoxFuture<'_, Vec<Value>> {
        ready(self.known.providers()).boxed()
    }
}

/// `/logout` and the like are Node's, which owns every sign-in.
impl ProviderTurnStartAuth for NodeInstances {
    fn try_handle_prompt_command(
        &self,
        input: TryHandlePromptCommandInput,
    ) -> BoxFuture<'_, Result<bool, String>> {
        let request = json!({
            "instanceId": input.instance_id,
            "text": input.text,
            "hasAttachments": input.has_attachments,
            "sentByPerson": input.sent_by_person,
        });
        async move {
            let answer = self.node.call(PROMPT_COMMAND, request, COMMAND_TIMEOUT);
            let answer = answer.await.map_err(|_| {
                "The server did not say whether this is an account command. Try again.".to_owned()
            })?;
            match (answer["handled"].as_bool(), answer["error"].as_str()) {
                (_, Some(detail)) => Err(detail.to_owned()),
                (Some(handled), None) => Ok(handled),
                (None, None) => Err("The server's answer cannot be read.".to_owned()),
            }
        }
        .boxed()
    }
}

/// The sign-in of an instance, which Node changes. A session starts only while Node says that
/// nothing changes. It is closed again if a change began before it was open, even one that also
/// ended: Node may have stopped the running sessions before this one was among them.
struct NodeSignIn {
    node: Arc<NodeCalls>,
    instance_id: String,
    binding: Option<CredentialBinding>,
}

const CHANGING: &str = "This provider's sign-in is changing. Try again after it finishes.";

impl NodeSignIn {
    fn refused(&self, detail: &str) -> SessionOpenRefusal {
        SessionOpenRefusal::Setup(ProviderSetupError {
            instance_id: self.instance_id.clone(),
            operation: "session".to_owned(),
            detail: detail.to_owned(),
            cause: None,
        })
    }

    /// How often Node stopped the sessions for a change so far, or why none may start.
    async fn settled(&self, started: bool) -> Result<u64, SessionOpenRefusal> {
        let request = json!({ "instanceId": self.instance_id });
        let answer = self.node.call(SIGN_IN_CHANGING, request, SIGN_IN_TIMEOUT);
        let answer = answer.await.unwrap_or_default();
        if let Some(detail) = answer["refused"].as_str() {
            return Err(self.refused(detail));
        }
        // Before the start the adapter says it itself, as Antigravity's does.
        let refuses = started && answer["refusesProcesses"] == true;
        match (answer["changing"].as_bool(), answer["stops"].as_u64()) {
            (Some(false), Some(_)) if refuses => Err(self.refused(CHANGING)),
            (Some(false), Some(stops)) => Ok(stops),
            (Some(true), _) => Err(self.refused(CHANGING)),
            _ => Err(self.refused(
                "The server did not say whether this provider's sign-in is changing. Try again.",
            )),
        }
    }
}

impl ProviderAdapterAuth for NodeSignIn {
    fn credential_binding(&self) -> Option<CredentialBinding> {
        self.binding.clone()
    }

    /// Only Node knows, and [`Self::with_access`] asks it.
    fn is_changing_credentials(&self) -> Option<bool> {
        None
    }

    fn with_access(self: Arc<Self>, start: SessionStart) -> SessionStart {
        Box::new(move |scope| {
            async move {
                let before = self.settled(false).await?;
                let session = start(scope).await?;
                let after = self.settled(true).await.and_then(|after| {
                    let unchanged = (after == before).then_some(());
                    unchanged.ok_or_else(|| self.refused(CHANGING))
                });
                if let Err(refused) = after {
                    if let Some(closed) = session.close() {
                        closed.await;
                    }
                    return Err(refused);
                }
                Ok(session)
            }
            .boxed()
        })
    }
}

/// An instance whose agent this process cannot run, and says so.
pub struct NotHere {
    pub instance_id: String,
    pub driver: String,
    pub detail: String,
}

impl NotHere {
    fn refusal(&self) -> ProviderAdapterV2Error {
        ProviderAdapterV2Error::Protocol {
            driver: self.driver.clone(),
            detail: self.detail.clone(),
            reason: None,
            payload: None,
            cause: None,
        }
    }
}

impl ProviderAdapterV2 for NotHere {
    fn instance_id(&self) -> &str {
        &self.instance_id
    }

    fn driver(&self) -> &str {
        &self.driver
    }

    fn get_capabilities(
        &self,
    ) -> BoxFuture<'static, Result<OrchestrationV2ProviderCapabilities, ProviderAdapterV2Error>>
    {
        ready(Err(self.refusal())).boxed()
    }

    fn plan_selection_transition(
        &self,
        _input: ProviderSelectionTransitionInput,
    ) -> BoxFuture<'static, Result<ProviderSelectionTransitionPlan, ProviderAdapterV2Error>> {
        ready(Err(self.refusal())).boxed()
    }

    fn open_session(
        &self,
        _input: ProviderAdapterV2OpenSessionInput,
    ) -> BoxFuture<'static, Result<Arc<dyn ProviderAdapterV2SessionRuntime>, ProviderAdapterV2Error>>
    {
        ready(Err(self.refusal())).boxed()
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "node_instances_tests.rs"]
mod tests;

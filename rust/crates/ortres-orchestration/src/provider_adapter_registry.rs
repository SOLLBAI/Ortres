#![allow(dead_code)]
//! Port of `apps/server/src/orchestration-v2/ProviderAdapterRegistry.ts`.
//!
//! The instance registry and the model manifest live in `ortresd`, which this crate cannot use:
//! both are inputs here.
#![allow(clippy::result_large_err)]

use std::sync::Arc;

use futures::future::{BoxFuture, FutureExt};
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::ProviderAdapterV2OpenSessionInput;
use ortres_provider::provider_core::server_adapter_driver::ProviderAdapterDriverCreateError;
use ortres_provider::provider_core::server_compatibility::{
    BrokenVersionDetailInput, CompatibilityAdvisory, broken_version_detail,
};
use ortres_provider::provider_core::server_provider_adapter::{
    OrchestrationV2ProviderCapabilities, ProviderAdapterV2, ProviderAdapterV2SessionRuntime,
    ProviderSelectionTransitionInput, ProviderSelectionTransitionPlan,
};
use ortres_provider::provider_core::server_provider_auth_flow::{
    Controller, CredentialBinding, ProviderAuthScope, ProviderSetupError,
};
use ortres_provider::provider_cursor::server_auth::ProviderAuthController as CursorController;
use serde_json::{Value, json};

#[derive(Debug, Clone, PartialEq)]
pub enum ProviderAdapterRegistryV2Error {
    Lookup {
        instance_id: String,
    },
    Metadata {
        instance_id: String,
        cause: ProviderAdapterV2Error,
    },
    DriverCreate(ProviderAdapterDriverCreateError),
}

impl ProviderAdapterRegistryV2Error {
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Lookup { .. } => "ProviderAdapterRegistryLookupError",
            Self::Metadata { .. } => "ProviderAdapterRegistryMetadataError",
            Self::DriverCreate(_) => "ProviderAdapterDriverCreateError",
        }
    }
}

impl std::fmt::Display for ProviderAdapterRegistryV2Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Lookup { instance_id } => write!(
                f,
                "No orchestration provider adapter is registered for {instance_id}."
            ),
            // The TypeScript error declares no message.
            Self::Metadata { .. } => Ok(()),
            Self::DriverCreate(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for ProviderAdapterRegistryV2Error {}

/// The return value of `getMetadata`.
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderAdapterMetadata {
    pub driver: String,
    pub continuation_key: String,
    pub enabled: bool,
    pub capabilities: OrchestrationV2ProviderCapabilities,
}

type AdapterResult = Result<Arc<dyn ProviderAdapterV2>, ProviderAdapterRegistryV2Error>;
type MetadataResult = Result<ProviderAdapterMetadata, ProviderAdapterRegistryV2Error>;

/// `ProviderAdapterRegistryV2Shape`.
pub trait ProviderAdapterRegistryV2: Send + Sync {
    fn get(&self, instance_id: &str) -> BoxFuture<'static, AdapterResult>;

    fn list(&self) -> BoxFuture<'static, Vec<String>>;

    fn get_metadata(&self, _instance_id: &str) -> Option<BoxFuture<'static, MetadataResult>> {
        None
    }
}

/// What stops an admitted session start.
#[derive(Debug, Clone, PartialEq)]
pub enum SessionOpenRefusal {
    Setup(ProviderSetupError),
    Adapter(ProviderAdapterV2Error),
}

impl From<ProviderSetupError> for SessionOpenRefusal {
    fn from(error: ProviderSetupError) -> Self {
        Self::Setup(error)
    }
}

pub type OpenedSession = Result<Arc<dyn ProviderAdapterV2SessionRuntime>, SessionOpenRefusal>;

/// A session start that runs in the scope it is given.
pub type SessionStart =
    Box<dyn FnOnce(ProviderAuthScope) -> BoxFuture<'static, OpenedSession> + Send>;

/// The members of an instance's auth controller the registry uses.
pub trait ProviderAdapterAuth: Send + Sync {
    fn credential_binding(&self) -> Option<CredentialBinding>;

    /// `None` when the controller does not tell.
    fn is_changing_credentials(&self) -> Option<bool>;

    /// `withAccess`; returns `start` unchanged when the controller has none.
    fn with_access(self: Arc<Self>, start: SessionStart) -> SessionStart;
}

impl ProviderAdapterAuth for Controller {
    fn credential_binding(&self) -> Option<CredentialBinding> {
        Some(Controller::credential_binding(self).clone())
    }

    fn is_changing_credentials(&self) -> Option<bool> {
        Some(Controller::is_changing_credentials(self))
    }

    fn with_access(self: Arc<Self>, start: SessionStart) -> SessionStart {
        Box::new(move |scope| {
            async move { Controller::with_access(&self, &scope, start).await }.boxed()
        })
    }
}

impl ProviderAdapterAuth for CursorController {
    fn credential_binding(&self) -> Option<CredentialBinding> {
        Some(CursorController::credential_binding(self))
    }

    fn is_changing_credentials(&self) -> Option<bool> {
        Some(CursorController::is_changing_credentials(self))
    }

    fn with_access(self: Arc<Self>, start: SessionStart) -> SessionStart {
        start
    }
}

/// `ServerProvider` as JSON.
pub type SnapshotEffect = Arc<dyn Fn() -> BoxFuture<'static, Value> + Send + Sync>;

/// The members of `ProviderInstance` the registry reads.
#[derive(Clone)]
pub struct RegisteredProviderInstance {
    pub instance_id: String,
    pub driver_kind: String,
    pub display_name: Option<String>,
    pub enabled: bool,
    pub continuation_key: String,
    pub get_snapshot: SnapshotEffect,
    pub refresh_snapshot: SnapshotEffect,
    pub orchestration_adapter: Arc<dyn ProviderAdapterV2>,
    pub auth: Option<Arc<dyn ProviderAdapterAuth>>,
}

/// The members of `ProviderInstanceRegistry` the registry reads.
pub trait ProviderAdapterInstances: Send + Sync {
    fn get_instance(
        &self,
        instance_id: &str,
    ) -> BoxFuture<'static, Option<RegisteredProviderInstance>>;

    fn list_instances(&self) -> BoxFuture<'static, Vec<RegisteredProviderInstance>>;
}

/// `ModelManifest.providerCompatibility` over the current manifest, by driver and version.
pub type CompatibilityOf = Arc<dyn Fn(&str, &str) -> Option<CompatibilityAdvisory> + Send + Sync>;

#[derive(Clone)]
struct InstanceAdapterRegistry {
    instances: Arc<dyn ProviderAdapterInstances>,
    compatibility: CompatibilityOf,
}

/// `layerFromProviderInstanceRegistry`.
pub fn from_provider_instance_registry(
    instances: Arc<dyn ProviderAdapterInstances>,
    compatibility: CompatibilityOf,
) -> Arc<dyn ProviderAdapterRegistryV2> {
    Arc::new(InstanceAdapterRegistry {
        instances,
        compatibility,
    })
}

impl ProviderAdapterRegistryV2 for InstanceAdapterRegistry {
    fn get(&self, instance_id: &str) -> BoxFuture<'static, AdapterResult> {
        let this = self.clone();
        let instance_id = instance_id.to_owned();
        async move {
            let Some(instance) = this.instances.get_instance(&instance_id).await else {
                return Err(ProviderAdapterRegistryV2Error::Lookup { instance_id });
            };
            Ok(Arc::new(GuardedAdapter {
                registry: this,
                instance_id,
                instance,
            }) as Arc<dyn ProviderAdapterV2>)
        }
        .boxed()
    }

    fn list(&self) -> BoxFuture<'static, Vec<String>> {
        let available = self.instances.list_instances();
        async move {
            available
                .await
                .into_iter()
                .map(|instance| instance.instance_id)
                .collect()
        }
        .boxed()
    }

    fn get_metadata(&self, instance_id: &str) -> Option<BoxFuture<'static, MetadataResult>> {
        let instances = Arc::clone(&self.instances);
        let instance_id = instance_id.to_owned();
        Some(
            async move {
                let Some(instance) = instances.get_instance(&instance_id).await else {
                    return Err(ProviderAdapterRegistryV2Error::Lookup { instance_id });
                };
                let capabilities = instance
                    .orchestration_adapter
                    .get_capabilities()
                    .await
                    .map_err(|cause| ProviderAdapterRegistryV2Error::Metadata {
                        instance_id,
                        cause,
                    })?;
                Ok(ProviderAdapterMetadata {
                    driver: instance.driver_kind,
                    continuation_key: instance.continuation_key,
                    enabled: instance.enabled,
                    capabilities,
                })
            }
            .boxed(),
        )
    }
}

/// An instance's adapter with its session start gated.
struct GuardedAdapter {
    registry: InstanceAdapterRegistry,
    instance_id: String,
    instance: RegisteredProviderInstance,
}

fn non_empty(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.is_empty())
}

impl ProviderAdapterV2 for GuardedAdapter {
    fn instance_id(&self) -> &str {
        self.instance.orchestration_adapter.instance_id()
    }

    fn driver(&self) -> &str {
        self.instance.orchestration_adapter.driver()
    }

    fn supports_shared_processes(&self) -> Option<bool> {
        self.instance
            .orchestration_adapter
            .supports_shared_processes()
    }

    fn checks_version_at_handshake(&self) -> Option<bool> {
        self.instance
            .orchestration_adapter
            .checks_version_at_handshake()
    }

    fn get_capabilities(
        &self,
    ) -> BoxFuture<'static, Result<OrchestrationV2ProviderCapabilities, ProviderAdapterV2Error>>
    {
        self.instance.orchestration_adapter.get_capabilities()
    }

    fn plan_selection_transition(
        &self,
        input: ProviderSelectionTransitionInput,
    ) -> BoxFuture<'static, Result<ProviderSelectionTransitionPlan, ProviderAdapterV2Error>> {
        self.instance
            .orchestration_adapter
            .plan_selection_transition(input)
    }

    fn delete_native_thread(
        &self,
        native_thread_id: String,
    ) -> Option<BoxFuture<'static, Result<(), ProviderAdapterV2Error>>> {
        self.instance
            .orchestration_adapter
            .delete_native_thread(native_thread_id)
    }

    fn open_session(
        &self,
        input: ProviderAdapterV2OpenSessionInput,
    ) -> BoxFuture<'static, Result<Arc<dyn ProviderAdapterV2SessionRuntime>, ProviderAdapterV2Error>>
    {
        let start = SessionGate {
            instances: Arc::clone(&self.registry.instances),
            compatibility: Arc::clone(&self.registry.compatibility),
            instance_id: self.instance_id.clone(),
            instance: self.instance.clone(),
        };
        let driver = self.driver().to_owned();
        let provider_session_id = input.provider_session_id.clone();
        async move {
            start.open(input).await.map_err(|refusal| match refusal {
                SessionOpenRefusal::Adapter(error) => error,
                SessionOpenRefusal::Setup(cause) => ProviderAdapterV2Error::OpenSession {
                    driver,
                    provider_session_id,
                    requires_sign_in: None,
                    cause: Some(Box::new(setup_cause(&cause))),
                },
            })
        }
        .boxed()
    }
}

fn setup_cause(error: &ProviderSetupError) -> Value {
    let mut cause = json!({
        "_tag": "ProviderSetupError",
        "instanceId": error.instance_id,
        "operation": error.operation,
        "detail": error.detail,
        "message": error.to_string(),
    });
    if let Some(inner) = &error.cause {
        cause["cause"] = (**inner).clone();
    }
    cause
}

struct SessionGate {
    instances: Arc<dyn ProviderAdapterInstances>,
    compatibility: CompatibilityOf,
    instance_id: String,
    instance: RegisteredProviderInstance,
}

impl SessionGate {
    /// `refuseBroken`, with `brokenRuntimeError`.
    fn refuse_broken(&self, snapshot: &Value) -> Option<ProviderSetupError> {
        let version = non_empty(&snapshot["version"])?;
        let driver = self.instance.orchestration_adapter.driver();
        let name = snapshot["displayName"]
            .as_str()
            .or(self.instance.display_name.as_deref())
            .unwrap_or(driver);
        let detail = broken_version_detail(BrokenVersionDetailInput {
            name: name.to_owned(),
            version: version.to_owned(),
            advisory: (self.compatibility)(driver, version),
            action: None,
        })?;
        Some(ProviderSetupError {
            instance_id: self.instance_id.clone(),
            operation: "runtime".to_owned(),
            detail,
            cause: None,
        })
    }

    async fn open(self, input: ProviderAdapterV2OpenSessionInput) -> OpenedSession {
        let adapter = Arc::clone(&self.instance.orchestration_adapter);
        if adapter.checks_version_at_handshake() != Some(true)
            && self
                .refuse_broken(&(self.instance.get_snapshot)().await)
                .is_some()
        {
            // The last probe may predate an update, so look again before refusing.
            if let Some(refused) = self.refuse_broken(&(self.instance.refresh_snapshot)().await) {
                return Err(refused.into());
            }
        }
        let Some(auth) = self.instance.auth.clone() else {
            return adapter
                .open_session(input)
                .await
                .map_err(SessionOpenRefusal::Adapter);
        };
        let related: Vec<RegisteredProviderInstance> = match auth.credential_binding() {
            Some(binding) => self
                .instances
                .list_instances()
                .await
                .into_iter()
                .filter(|peer| {
                    peer.auth
                        .as_ref()
                        .and_then(|peer| peer.credential_binding())
                        .is_some_and(|peer| peer.key == binding.key && peer.owner == binding.owner)
                })
                .collect(),
            None => vec![self.instance.clone()],
        };
        let related: Vec<Arc<dyn ProviderAdapterAuth>> =
            related.into_iter().filter_map(|peer| peer.auth).collect();
        let changing = || {
            let changing = |auth: &Arc<dyn ProviderAdapterAuth>| auth.is_changing_credentials();
            related.iter().any(|auth| changing(auth) == Some(true))
        };
        let refused = || ProviderSetupError {
            instance_id: self.instance_id.clone(),
            operation: "session".to_owned(),
            detail: "This provider's sign-in is changing. Try again after it finishes.".to_owned(),
            cause: None,
        };
        if changing() {
            return Err(refused().into());
        }
        let mut admitted: SessionStart = Box::new(move |_scope| {
            async move {
                adapter
                    .open_session(input)
                    .await
                    .map_err(SessionOpenRefusal::Adapter)
            }
            .boxed()
        });
        // Shared credential changes must interrupt a peer's startup too.
        for auth in &related {
            admitted = Arc::clone(auth).with_access(admitted);
        }
        // The adapter holds nothing in the admission scope once the session is open, and running
        // sessions are stopped by the credential change itself, so the admission ends here.
        let scope = ProviderAuthScope::make();
        let opened = admitted(scope.clone()).await;
        scope.close().await;
        let session = opened?;
        // A change that began meanwhile may have stopped the running sessions before this one was
        // among them.
        if changing() {
            if let Some(closed) = session.close() {
                closed.await;
            }
            return Err(refused().into());
        }
        Ok(session)
    }
}

struct FixedAdapterRegistry {
    adapters: Vec<Arc<dyn ProviderAdapterV2>>,
}

impl ProviderAdapterRegistryV2 for FixedAdapterRegistry {
    fn get(&self, instance_id: &str) -> BoxFuture<'static, AdapterResult> {
        let found = self
            .adapters
            .iter()
            .find(|candidate| candidate.instance_id() == instance_id)
            .cloned()
            .ok_or_else(|| ProviderAdapterRegistryV2Error::Lookup {
                instance_id: instance_id.to_owned(),
            });
        std::future::ready(found).boxed()
    }

    fn list(&self) -> BoxFuture<'static, Vec<String>> {
        let ids = self
            .adapters
            .iter()
            .map(|adapter| adapter.instance_id().to_owned())
            .collect();
        std::future::ready(ids).boxed()
    }
}

/// `layerFromAdapters`.
pub fn from_adapters(
    adapters: Vec<Arc<dyn ProviderAdapterV2>>,
) -> Arc<dyn ProviderAdapterRegistryV2> {
    Arc::new(FixedAdapterRegistry { adapters })
}

/// `layerFromAdaptersEffect`.
pub async fn from_adapters_effect<E>(
    adapters: impl std::future::Future<Output = Result<Vec<Arc<dyn ProviderAdapterV2>>, E>>,
) -> Result<Arc<dyn ProviderAdapterRegistryV2>, E> {
    Ok(from_adapters(adapters.await?))
}

/// `layerSingle`.
pub fn single(adapter: Arc<dyn ProviderAdapterV2>) -> Arc<dyn ProviderAdapterRegistryV2> {
    from_adapters(vec![adapter])
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::Mutex;

    use ortres_provider::provider_core::server_provider_auth_flow::{
        ProviderAuthFlowOptions, make,
    };
    use tokio::sync::oneshot;

    use super::*;
    use crate::runtime_request_service::tests::FakeRuntime;

    const PERSONAL: &str = "codex_personal";
    const WORK: &str = "codex_work";

    type Open = Arc<dyn Fn() -> BoxFuture<'static, OpenResult> + Send + Sync>;
    type OpenResult = Result<Arc<dyn ProviderAdapterV2SessionRuntime>, ProviderAdapterV2Error>;

    struct FakeAdapter {
        instance_id: &'static str,
        handshake: bool,
        /// Whether the provider can delete a thread of its own history.
        deletes: bool,
        open: Open,
    }

    impl ProviderAdapterV2 for FakeAdapter {
        fn instance_id(&self) -> &str {
            self.instance_id
        }

        fn driver(&self) -> &str {
            "codex"
        }

        fn checks_version_at_handshake(&self) -> Option<bool> {
            self.handshake.then_some(true)
        }

        fn get_capabilities(
            &self,
        ) -> BoxFuture<'static, Result<OrchestrationV2ProviderCapabilities, ProviderAdapterV2Error>>
        {
            std::future::ready(Ok(json!({ "turns": {} }))).boxed()
        }

        fn plan_selection_transition(
            &self,
            _input: ProviderSelectionTransitionInput,
        ) -> BoxFuture<'static, Result<ProviderSelectionTransitionPlan, ProviderAdapterV2Error>>
        {
            panic!("this registry test plans no transition")
        }

        fn delete_native_thread(
            &self,
            _native_thread_id: String,
        ) -> Option<BoxFuture<'static, Result<(), ProviderAdapterV2Error>>> {
            self.deletes
                .then(|| std::future::ready(Err(admitted())).boxed())
        }

        fn open_session(
            &self,
            _input: ProviderAdapterV2OpenSessionInput,
        ) -> BoxFuture<'static, OpenResult> {
            (self.open)()
        }
    }

    /// The test adapters' sessions are never used, so an admitted start ends in this error.
    fn admitted() -> ProviderAdapterV2Error {
        ProviderAdapterV2Error::SessionStopped {
            driver: "admitted".to_owned(),
        }
    }

    fn opens() -> Open {
        Arc::new(|| std::future::ready(Err(admitted())).boxed())
    }

    fn adapter(
        instance_id: &'static str,
        handshake: bool,
        open: Open,
    ) -> Arc<dyn ProviderAdapterV2> {
        Arc::new(FakeAdapter {
            instance_id,
            handshake,
            deletes: false,
            open,
        })
    }

    fn instance(
        instance_id: &'static str,
        adapter: Arc<dyn ProviderAdapterV2>,
        version: Option<&'static str>,
        refreshed: Option<&'static str>,
        auth: Option<Arc<dyn ProviderAdapterAuth>>,
    ) -> RegisteredProviderInstance {
        let probe = |version: Option<&'static str>| -> SnapshotEffect {
            Arc::new(move || std::future::ready(json!({ "version": version })).boxed())
        };
        RegisteredProviderInstance {
            instance_id: instance_id.to_owned(),
            driver_kind: "codex".to_owned(),
            display_name: Some(instance_id.to_owned()),
            enabled: true,
            continuation_key: format!("codex:test:{instance_id}"),
            get_snapshot: probe(version),
            refresh_snapshot: probe(refreshed),
            orchestration_adapter: adapter,
            auth,
        }
    }

    struct Instances(Vec<RegisteredProviderInstance>);

    impl ProviderAdapterInstances for Instances {
        fn get_instance(
            &self,
            instance_id: &str,
        ) -> BoxFuture<'static, Option<RegisteredProviderInstance>> {
            let found = self
                .0
                .iter()
                .find(|instance| instance.instance_id == instance_id)
                .cloned();
            std::future::ready(found).boxed()
        }

        fn list_instances(&self) -> BoxFuture<'static, Vec<RegisteredProviderInstance>> {
            std::future::ready(self.0.clone()).boxed()
        }
    }

    fn registry(instances: Vec<RegisteredProviderInstance>) -> Arc<dyn ProviderAdapterRegistryV2> {
        from_provider_instance_registry(
            Arc::new(Instances(instances)),
            Arc::new(|_, version| {
                (version == "0.100.0").then(|| CompatibilityAdvisory {
                    status: "broken".to_owned(),
                    recommended_version: Some("0.200.0".to_owned()),
                    recommended_range: None,
                })
            }),
        )
    }

    fn session_input(instance_id: &str) -> ProviderAdapterV2OpenSessionInput {
        serde_json::from_value(json!({
            "threadId": "gated-thread",
            "providerSessionId": "gated-session",
            "modelSelection": { "instanceId": instance_id, "model": "test-model" },
            "runtimePolicy": {
                "runtimeMode": "full-access",
                "interactionMode": "default",
                "cwd": "/workspace",
            },
        }))
        .expect("session input")
    }

    async fn open_on(
        registry: &Arc<dyn ProviderAdapterRegistryV2>,
        instance_id: &str,
    ) -> ProviderAdapterV2Error {
        let adapter = registry.get(instance_id).await.expect("adapter");
        match adapter.open_session(session_input(instance_id)).await {
            Ok(_) => panic!("no test adapter opens a session"),
            Err(error) => error,
        }
    }

    fn cause_of(error: &ProviderAdapterV2Error) -> Value {
        match error {
            ProviderAdapterV2Error::OpenSession {
                cause: Some(cause), ..
            } => (**cause).clone(),
            other => panic!("not a refused open: {other:?}"),
        }
    }

    // ProviderAdapterRegistry.test.ts:79
    #[tokio::test]
    async fn a_guarded_adapter_deletes_native_threads_only_when_its_provider_can() {
        for deletes in [true, false] {
            let inner = Arc::new(FakeAdapter {
                instance_id: PERSONAL,
                handshake: false,
                deletes,
                open: opens(),
            });
            let registry = registry(vec![instance(PERSONAL, inner, None, None, None)]);
            let adapter = registry.get(PERSONAL).await.expect("adapter");
            let delete = adapter.delete_native_thread("native".to_owned());
            assert_eq!(delete.is_some(), deletes);
            if let Some(delete) = delete {
                assert_eq!(delete.await, Err(admitted()));
            }
        }
    }

    #[tokio::test]
    async fn routes_two_configured_instances_of_the_same_driver_independently() {
        let registry = registry(vec![
            instance(
                PERSONAL,
                adapter(PERSONAL, false, opens()),
                None,
                None,
                None,
            ),
            instance(WORK, adapter(WORK, false, opens()), None, None, None),
        ]);
        for id in [PERSONAL, WORK] {
            assert_eq!(registry.get(id).await.expect("adapter").instance_id(), id);
        }
        assert_eq!(registry.list().await, [PERSONAL, WORK]);
    }

    // ProviderAdapterRegistry.test.ts:112
    #[tokio::test]
    async fn refuses_a_session_only_when_a_fresh_probe_still_rates_the_version_broken() {
        let gated = |handshake, refreshed| {
            registry(vec![instance(
                PERSONAL,
                adapter(PERSONAL, handshake, opens()),
                Some("0.100.0"),
                Some(refreshed),
                None,
            )])
        };
        let refused = open_on(&gated(false, "0.100.0"), PERSONAL).await;
        assert_eq!(
            cause_of(&refused)["detail"],
            "codex_personal 0.100.0 does not work with this Ortres release. Update \
             codex_personal to 0.200.0, then retry."
        );
        // Updated since the last probe.
        assert_eq!(
            open_on(&gated(false, "0.200.0"), PERSONAL).await,
            admitted()
        );
        // An adapter that rates the handshake version is not judged on the probe.
        assert_eq!(open_on(&gated(true, "0.100.0"), PERSONAL).await, admitted());
    }

    struct FakeAuth {
        changing: bool,
    }

    impl ProviderAdapterAuth for FakeAuth {
        fn credential_binding(&self) -> Option<CredentialBinding> {
            Some(shared_binding())
        }

        fn is_changing_credentials(&self) -> Option<bool> {
            Some(self.changing)
        }

        fn with_access(self: Arc<Self>, start: SessionStart) -> SessionStart {
            start
        }
    }

    fn shared_binding() -> CredentialBinding {
        CredentialBinding {
            owner: "provider".to_owned(),
            key: "shared-cli".to_owned(),
        }
    }

    // ProviderAdapterRegistry.test.ts:129
    #[tokio::test]
    async fn blocks_a_new_session_while_another_instance_changes_their_shared_credentials() {
        let registry = registry(vec![
            instance(
                PERSONAL,
                adapter(PERSONAL, false, opens()),
                None,
                None,
                Some(Arc::new(FakeAuth { changing: false })),
            ),
            instance(
                WORK,
                adapter(WORK, false, opens()),
                None,
                None,
                Some(Arc::new(FakeAuth { changing: true })),
            ),
        ]);
        let error = open_on(&registry, PERSONAL).await;
        assert_eq!(error.tag(), "ProviderAdapterOpenSessionError");
        assert_eq!(cause_of(&error)["_tag"], "ProviderSetupError");
        assert_eq!(cause_of(&error)["operation"], "session");
    }

    fn controller(instance_id: &str, scope: &ProviderAuthScope) -> Arc<Controller> {
        Arc::new(make(
            ProviderAuthFlowOptions {
                instance_id: instance_id.to_owned(),
                credential_binding: shared_binding(),
                methods: Arc::new(|| std::future::ready(Ok(Vec::new())).boxed()),
                default_method_id: None,
                refresh_methods_after_auth: false,
                authenticate: Arc::new(|_, _| std::future::ready(Ok(())).boxed()),
                logout: Arc::new(|| std::future::ready(Ok(None)).boxed()),
                remove_method: None,
                timeout_ms: None,
            },
            scope,
        ))
    }

    struct SignalOnDrop(Option<oneshot::Sender<()>>);

    impl Drop for SignalOnDrop {
        fn drop(&mut self) {
            if let Some(stopped) = self.0.take() {
                let _ = stopped.send(());
            }
        }
    }

    // ProviderAdapterRegistry.test.ts:183
    #[tokio::test]
    async fn interrupts_admitted_session_startup_when_a_shared_peer_signs_out() {
        let scope = ProviderAuthScope::make();
        let auth = controller(PERSONAL, &scope);
        let peer_auth = controller(WORK, &scope);
        let (entered, on_entered) = oneshot::channel();
        let (stopped, on_stopped) = oneshot::channel();
        let signals = Mutex::new(Some((entered, stopped)));
        let pending: Open = Arc::new(move || {
            let (entered, stopped) = signals
                .lock()
                .expect("signals")
                .take()
                .expect("one session start");
            async move {
                let _stopped = SignalOnDrop(Some(stopped));
                let _ = entered.send(());
                std::future::pending::<OpenResult>().await
            }
            .boxed()
        });
        let registry = registry(vec![
            instance(
                PERSONAL,
                adapter(PERSONAL, false, opens()),
                None,
                None,
                Some(auth.clone()),
            ),
            instance(
                WORK,
                adapter(WORK, false, pending),
                None,
                None,
                Some(peer_auth),
            ),
        ]);
        let startup = tokio::spawn(async move { open_on(&registry, WORK).await });
        on_entered.await.expect("startup entered");
        auth.logout(std::future::ready(Ok(())).boxed())
            .await
            .expect("logout");
        on_stopped.await.expect("startup stopped");
        let error = startup.await.expect("startup task");
        assert_eq!(cause_of(&error)["_tag"], "ProviderSetupError");
    }

    #[tokio::test]
    async fn ends_a_session_that_opened_while_the_sign_out_was_stopping_sessions() {
        let scope = ProviderAuthScope::make();
        let auth = controller(PERSONAL, &scope);
        let session = Arc::new(FakeRuntime::default());
        let left = Arc::downgrade(&session);
        let (entered, on_entered) = oneshot::channel();
        let (proceed, on_proceed) = oneshot::channel::<()>();
        let start = Mutex::new(Some((session, entered, on_proceed)));
        let opening: Open = Arc::new(move || {
            let (session, entered, on_proceed) = start
                .lock()
                .expect("start")
                .take()
                .expect("one session start");
            async move {
                let _ = entered.send(());
                on_proceed.await.expect("the test lets the start go on");
                Ok(session as Arc<dyn ProviderAdapterV2SessionRuntime>)
            }
            .boxed()
        });
        let registry = registry(vec![instance(
            PERSONAL,
            adapter(PERSONAL, false, opening),
            None,
            None,
            Some(auth.clone()),
        )]);
        let startup = tokio::spawn(async move { open_on(&registry, PERSONAL).await });
        on_entered.await.expect("startup entered");
        let (refused, on_refused) = oneshot::channel();
        let stop_sessions = async move {
            let _ = proceed.send(());
            let _ = refused.send(startup.await.expect("startup task"));
            Ok(())
        };
        auth.logout(stop_sessions.boxed()).await.expect("logout");
        let error = on_refused.await.expect("the start ended first");
        assert_eq!(cause_of(&error)["operation"], "session");
        assert!(left.upgrade().is_none());
    }

    #[tokio::test]
    async fn metadata_and_fixed_adapter_registries_report_unknown_instances() {
        let from_instances = registry(vec![instance(
            PERSONAL,
            adapter(PERSONAL, false, opens()),
            None,
            None,
            None,
        )]);
        let metadata = from_instances
            .get_metadata(PERSONAL)
            .expect("instance registries have metadata")
            .await
            .expect("metadata");
        assert_eq!(metadata.continuation_key, "codex:test:codex_personal");
        assert!(metadata.enabled);
        let unknown = ProviderAdapterRegistryV2Error::Lookup {
            instance_id: WORK.to_owned(),
        };
        assert_eq!(from_instances.get(WORK).await.err(), Some(unknown.clone()));
        assert_eq!(
            unknown.to_string(),
            "No orchestration provider adapter is registered for codex_work."
        );
        let fixed = single(adapter(PERSONAL, false, opens()));
        assert!(fixed.get_metadata(PERSONAL).is_none());
        assert_eq!(fixed.list().await, [PERSONAL]);
        assert_eq!(fixed.get(WORK).await.err(), Some(unknown));
    }
}

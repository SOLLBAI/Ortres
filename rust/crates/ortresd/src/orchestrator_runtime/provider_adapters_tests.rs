use std::any::Any;
use std::sync::Mutex;

use futures::stream::{self, StreamExt};
use ortres_orchestration::provider_adapter_registry::ProviderAdapterRegistryV2Error;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::ProviderAdapterV2OpenSessionInput;
use ortres_provider::provider_core::server_driver::{
    ProviderContinuationIdentity, default_provider_continuation_identity,
};
use ortres_provider::provider_core::server_provider_adapter::{
    OrchestrationV2ProviderCapabilities, ProviderAdapterV2, ProviderAdapterV2SessionRuntime,
    ProviderSelectionTransitionInput, ProviderSelectionTransitionPlan,
};
use ortres_provider::provider_core::server_provider_auth_flow::{
    Controller, CredentialBinding, ProviderAuthFlowOptions, ProviderAuthScope, make,
};
use ortres_provider::provider_core::server_text_generation_operations::{
    GitBranchNames, from_runner,
};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tokio::sync::broadcast;

use super::*;
use crate::provider::built_in_drivers::tests::{antigravity, registry as built_in_registry};
use crate::provider::drivers::antigravity_driver::driver_tests::{Fixture, soon};
use crate::provider::model_manifest::BUNDLED_MODEL_MANIFEST;
use crate::provider::provider_instance_registry::ManagedServerProvider;

type Boxed = Box<dyn Any + Send + Sync>;

struct NamedAdapter(&'static str);

impl ProviderAdapterV2 for NamedAdapter {
    fn instance_id(&self) -> &str {
        self.0
    }

    fn driver(&self) -> &str {
        "fake"
    }

    fn get_capabilities(
        &self,
    ) -> BoxFuture<'static, Result<OrchestrationV2ProviderCapabilities, ProviderAdapterV2Error>>
    {
        std::future::ready(Ok(json!({ "of": self.0 }))).boxed()
    }

    fn plan_selection_transition(
        &self,
        _input: ProviderSelectionTransitionInput,
    ) -> BoxFuture<'static, Result<ProviderSelectionTransitionPlan, ProviderAdapterV2Error>> {
        panic!("nothing plans here")
    }

    fn open_session(
        &self,
        _input: ProviderAdapterV2OpenSessionInput,
    ) -> BoxFuture<'static, Result<Arc<dyn ProviderAdapterV2SessionRuntime>, ProviderAdapterV2Error>>
    {
        panic!("nothing opens here")
    }
}

fn instance(
    id: &str,
    driver: &str,
    orchestration_adapter: impl ProviderAdapterV2 + 'static,
    auth: Option<Boxed>,
) -> ProviderInstance {
    let continuation_identity: ProviderContinuationIdentity =
        default_provider_continuation_identity(driver, id);
    ProviderInstance {
        instance_id: id.to_owned(),
        driver_kind: driver.to_owned(),
        enabled: true,
        display_name: Arc::new(|| Some("Lab".to_owned())),
        accent_color: Arc::new(|| None),
        snapshot: ManagedServerProvider {
            get_snapshot: Arc::new(|| std::future::ready(json!({})).boxed()),
            refresh: Arc::new(|| std::future::ready(json!({})).boxed()),
            stream_changes: Arc::new(|| stream::empty::<Value>().boxed()),
            is_awaiting_first_check: None,
            resolve_maintenance: Arc::new(|_| std::future::pending().boxed()),
        },
        snapshot_for_cwd: None,
        workspace_rescans: None,
        refresh_models: None,
        invalidate_caches: None,
        after_update: None,
        driver_members: Arc::new(BuiltInDriverMembers {
            continuation_identity,
            orchestration_adapter: Arc::new(orchestration_adapter),
            text_generation: Arc::new(from_runner(
                Arc::new(|_| panic!("nothing writes text here")),
                Arc::new(GitBranchNames),
            )),
            auth,
            acp_session_management: None,
            consume_reset_credit: None,
            refresh_usage: Arc::new(|| std::future::ready(None).boxed()),
            sessions: crate::provider::session_members::SessionMembers::default(),
        }),
    }
}

struct Instances(Mutex<Vec<ProviderInstance>>);

impl ProviderInstanceRegistry for Instances {
    fn get_instance(&self, instance_id: &str) -> Option<ProviderInstance> {
        self.list_instances()
            .into_iter()
            .find(|instance| instance.instance_id == instance_id)
    }

    fn list_instances(&self) -> Vec<ProviderInstance> {
        self.0.lock().unwrap().clone()
    }

    fn list_unavailable(&self) -> Vec<Value> {
        Vec::new()
    }

    fn stream_changes(&self) -> futures::stream::BoxStream<'static, ()> {
        stream::pending().boxed()
    }

    fn subscribe_changes(&self) -> broadcast::Receiver<()> {
        broadcast::channel(1).1
    }
}

fn registry(instances: Vec<ProviderInstance>) -> Arc<dyn ProviderAdapterRegistryV2> {
    let manifest = Arc::new(BUNDLED_MODEL_MANIFEST.as_ref().unwrap().clone());
    provider_adapter_registry(
        Arc::new(Instances(Mutex::new(instances))),
        Arc::new(move || Arc::clone(&manifest)),
    )
}

#[tokio::test]
async fn finds_the_adapter_a_driver_put_in() {
    let registry = registry(vec![instance("lab", "fake", NamedAdapter("lab"), None)]);
    assert_eq!(registry.list().await, ["lab"]);
    let adapter = registry.get("lab").await.ok().unwrap();
    assert_eq!((adapter.instance_id(), adapter.driver()), ("lab", "fake"));
    let metadata = registry.get_metadata("lab").unwrap().await.unwrap();
    assert_eq!(metadata.continuation_key, "fake:instance:lab");
    assert_eq!(metadata.capabilities, json!({ "of": "lab" }));
}

#[tokio::test]
async fn leaves_out_an_instance_it_cannot_start_sessions_of() {
    let registry = registry(vec![instance(
        "unknown-sign-in",
        "fake",
        NamedAdapter("unknown-sign-in"),
        Some(Box::new("a sign-in of another type")),
    )]);
    assert_eq!(registry.list().await, Vec::<String>::new());
    let error = registry.get("unknown-sign-in").await.err().unwrap();
    assert!(matches!(
        error,
        ProviderAdapterRegistryV2Error::Lookup { .. }
    ));
}

fn flow(instance_id: &str, scope: &ProviderAuthScope) -> Controller {
    let options = ProviderAuthFlowOptions {
        instance_id: instance_id.to_owned(),
        credential_binding: CredentialBinding {
            owner: "t3".to_owned(),
            key: "shared-account".to_owned(),
        },
        methods: Arc::new(|| std::future::ready(Ok(Vec::new())).boxed()),
        default_method_id: None,
        refresh_methods_after_auth: false,
        authenticate: Arc::new(|_, _| panic!("nobody signs in here")),
        logout: Arc::new(|| std::future::ready(Ok(None)).boxed()),
        remove_method: None,
        timeout_ms: None,
    };
    make(options, scope)
}

#[tokio::test]
async fn starts_no_session_while_a_peer_signs_out_of_the_same_account() {
    let scope = ProviderAuthScope::make();
    let peer = flow("peer", &scope);
    let registry = registry(vec![
        instance(
            "lab",
            "fake",
            NamedAdapter("lab"),
            Some(Box::new(flow("lab", &scope))),
        ),
        instance(
            "peer",
            "fake",
            NamedAdapter("peer"),
            Some(Box::new(peer.clone())),
        ),
    ]);
    let (stopping, is_stopping) = tokio::sync::oneshot::channel();
    let signing_out = tokio::spawn(async move {
        let stop_sessions = async move {
            let _ = stopping.send(());
            std::future::pending().await
        };
        peer.logout(stop_sessions.boxed()).await
    });
    soon(is_stopping).await.unwrap();

    let input = serde_json::from_value(json!({
        "threadId": "thread",
        "providerSessionId": "session",
        "modelSelection": { "instanceId": "lab", "model": "test-model" },
        "runtimePolicy": {
            "runtimeMode": "full-access",
            "interactionMode": "default",
            "cwd": "/workspace",
        },
    }))
    .unwrap();
    let adapter = registry.get("lab").await.ok().unwrap();
    // The adapter panics when it is asked to open one.
    let refusal = soon(adapter.open_session(input)).await.err().unwrap();
    let ProviderAdapterV2Error::OpenSession {
        cause: Some(cause), ..
    } = &refusal
    else {
        panic!("not a refused start: {refusal:?}");
    };
    assert_eq!(
        cause["detail"],
        "This provider's sign-in is changing. Try again after it finishes."
    );
    signing_out.abort();
}

#[tokio::test]
async fn knows_the_sign_in_of_antigravity_by_its_type() {
    let fixture = Fixture::new();
    let entry = json!({ "driver": "antigravity", "enabled": false });
    let (services, _scope) = built_in_registry(antigravity(&fixture), entry).await;
    let manifest = Arc::new(BUNDLED_MODEL_MANIFEST.as_ref().unwrap().clone());
    let registry =
        provider_adapter_registry(services.registry, Arc::new(move || Arc::clone(&manifest)));
    assert_eq!(registry.list().await, ["lab"]);
}

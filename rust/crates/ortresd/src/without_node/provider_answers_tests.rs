//! The answers and feeds of `rust-provider-answers-golden.ts`, whose providers are made up.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use futures::future::ready;
use ortres_provider::provider_core::server_maintenance::ProviderMaintenanceCapabilities;
use pretty_assertions::assert_eq;
use tokio::sync::{broadcast, mpsc};

use super::*;
use crate::node_calls::NodeCalls;
use crate::provider::built_in_auth::BuiltInAuthInstances;
use crate::provider::errors::ProviderDriverError;
use crate::provider::provider_auth_service::make_auth_service_before_sessions;
use crate::provider::provider_instance_registry::{
    DriverEffect, ManagedServerProvider, ProviderInstance, ServerProvider as Snapshot,
    SnapshotForCwd,
};
use crate::provider::provider_registry::{
    SetMaintenanceActionStateInput, make_manual_provider_maintenance_capabilities,
};
use crate::settings_secret_value::SecretReference;
use crate::without_node::js_helper;
use crate::without_node::upkeep_answers::tests::idle_upkeep;

const GOLDEN: &str = include_str!("../../../../fixtures/golden/provider_answers/node.json");

type Calls = Arc<Mutex<Vec<Value>>>;

fn record(calls: &Calls, call: Value) {
    let mut calls = calls.lock().unwrap_or_else(PoisonError::into_inner);
    calls.push(call);
}

fn read(providers: &Value) -> Vec<ServerProvider> {
    serde_json::from_value(providers.clone()).unwrap()
}

fn unbounded<T: Send + 'static>() -> (mpsc::UnboundedSender<T>, BoxStream<'static, T>) {
    let (sender, receiver) = mpsc::unbounded_channel();
    let events = stream::unfold(receiver, |mut receiver| async {
        Some((receiver.recv().await?, receiver))
    });
    (sender, events.boxed())
}

/// Writes down what it is asked and always has the same providers.
struct Registry {
    providers: Vec<ServerProvider>,
    calls: Calls,
    changes: Mutex<Option<BoxStream<'static, Vec<ServerProvider>>>>,
}

impl Registry {
    fn told(&self, call: Value) -> BoxFuture<'_, Vec<ServerProvider>> {
        record(&self.calls, call);
        self.get_providers()
    }
}

impl ProviderRegistry for Registry {
    fn get_providers(&self) -> BoxFuture<'_, Vec<ServerProvider>> {
        ready(self.providers.clone()).boxed()
    }

    fn refresh<'a>(&'a self, provider: Option<&'a str>) -> BoxFuture<'a, Vec<ServerProvider>> {
        assert_eq!(provider, None);
        self.told(json!(["refresh"]))
    }

    fn refresh_instance<'a>(&'a self, instance_id: &'a str) -> BoxFuture<'a, Vec<ServerProvider>> {
        self.told(json!(["refreshInstance", instance_id]))
    }

    fn reload_secrets_and_refresh<'a>(
        &'a self,
        instance_id: Option<&'a str>,
    ) -> BoxFuture<'a, Vec<ServerProvider>> {
        self.told(json!(["reloadSecretsAndRefresh", instance_id]))
    }

    fn rebuild_missing_and_refresh(&self) -> BoxFuture<'_, Vec<ServerProvider>> {
        panic!("not asked for")
    }

    fn apply_secret_and_refresh<'a>(
        &'a self,
        reference: &'a SecretReference,
        value: &'a str,
    ) -> BoxFuture<'a, Vec<ServerProvider>> {
        let reference = [&reference.provider, &reference.reference];
        self.told(json!(["applySecretAndRefresh", reference, value]))
    }

    fn refresh_after_update<'a>(
        &'a self,
        _provider: &'a str,
        _selected_instance_id: &'a str,
    ) -> BoxFuture<'a, Vec<ServerProvider>> {
        panic!("not asked for")
    }

    fn refresh_workspace_snapshot(
        &self,
        input: RefreshWorkspaceSnapshotInput,
    ) -> BoxFuture<'_, Vec<ServerProvider>> {
        self.told(json!(["refreshWorkspaceSnapshot", {
            "instanceId": input.instance_id,
            "cwd": input.cwd,
            "scanCwd": input.scan_cwd,
            "fresh": input.fresh,
        }]))
    }

    fn invalidate_model_caches(&self, input: InvalidateModelCachesInput) -> BoxFuture<'_, ()> {
        let input = json!({
            "instanceId": input.instance_id,
            "cwd": input.cwd,
            "fresh": input.fresh,
        });
        record(&self.calls, json!(["invalidateModelCaches", input]));
        ready(()).boxed()
    }

    fn refresh_model_catalog(&self) -> BoxFuture<'_, ()> {
        record(&self.calls, json!(["refreshModelCatalog"]));
        ready(()).boxed()
    }

    fn get_provider_maintenance_capabilities_for_instance<'a>(
        &'a self,
        _instance_id: &'a str,
        _provider: &'a str,
        _fresh: Option<bool>,
    ) -> BoxFuture<'a, ProviderMaintenanceCapabilities> {
        ready(make_manual_provider_maintenance_capabilities("made-up")).boxed()
    }

    fn set_provider_maintenance_action_state(
        &self,
        _input: SetMaintenanceActionStateInput,
    ) -> BoxFuture<'_, Vec<ServerProvider>> {
        panic!("not asked for")
    }

    fn stream_changes(&self) -> BoxStream<'static, Vec<ServerProvider>> {
        let changes = self.changes.lock().unwrap().take();
        changes.unwrap_or_else(|| stream::pending().boxed())
    }
}

/// Of nobody, for a test that asks it nothing.
pub(crate) fn idle_registry() -> Arc<dyn ProviderRegistry> {
    told_registry().0
}

/// Of nobody, with what it is asked.
pub(crate) fn told_registry() -> (Arc<dyn ProviderRegistry>, Arc<Mutex<Vec<Value>>>) {
    let calls = Calls::default();
    let registry = Registry {
        providers: Vec::new(),
        calls: Arc::clone(&calls),
        changes: Mutex::default(),
    };
    (Arc::new(registry), calls)
}

struct Instances(Vec<ProviderInstance>);

impl ProviderInstanceRegistry for Instances {
    fn get_instance(&self, _instance_id: &str) -> Option<ProviderInstance> {
        panic!("not asked for")
    }

    fn list_instances(&self) -> Vec<ProviderInstance> {
        self.0.clone()
    }

    fn list_unavailable(&self) -> Vec<Snapshot> {
        panic!("not asked for")
    }

    fn stream_changes(&self) -> BoxStream<'static, ()> {
        panic!("not asked for")
    }

    fn subscribe_changes(&self) -> broadcast::Receiver<()> {
        panic!("not asked for")
    }
}

/// `scans` is whether it can scan a folder and read its models again.
fn instance(id: &str, scans: bool, signed_out: bool, calls: &Calls) -> ProviderInstance {
    let (name, calls) = (id.to_owned(), Arc::clone(calls));
    let scan: SnapshotForCwd = Arc::new(|_| panic!("not asked for"));
    let refresh_models: DriverEffect = Arc::new(move || {
        if signed_out {
            let error = ProviderDriverError {
                driver: name.clone(),
                instance_id: name.clone(),
                detail: format!("{name} is signed out."),
                cause: None,
            };
            return ready(Err(error)).boxed();
        }
        record(&calls, json!(["models", name]));
        ready(Ok(())).boxed()
    });
    ProviderInstance {
        instance_id: id.to_owned(),
        driver_kind: id.to_owned(),
        enabled: true,
        display_name: Arc::new(|| None),
        accent_color: Arc::new(|| None),
        snapshot: ManagedServerProvider {
            get_snapshot: Arc::new(|| panic!("not asked for")),
            refresh: Arc::new(|| panic!("not asked for")),
            stream_changes: Arc::new(|| stream::empty().boxed()),
            is_awaiting_first_check: None,
            resolve_maintenance: Arc::new(|_| {
                ready(make_manual_provider_maintenance_capabilities("made-up")).boxed()
            }),
        },
        snapshot_for_cwd: scans.then_some(scan),
        workspace_rescans: None,
        refresh_models: scans.then_some(refresh_models),
        invalidate_caches: None,
        after_update: None,
        driver_members: Arc::new(()),
    }
}

struct Made {
    providers: Registered,
    calls: Calls,
    changes: mpsc::UnboundedSender<Vec<ServerProvider>>,
    sources: mpsc::UnboundedSender<Vec<Value>>,
    _registration: watch::Sender<Option<Arc<Providers>>>,
}

fn made(golden: &Value, signed_out: bool) -> Made {
    let calls = Calls::default();
    let (changes, changed) = unbounded();
    let (sources, sources_changed) = unbounded();
    let sources_changed = Mutex::new(Some(sources_changed));
    let scanning = golden["scanning"].as_array().unwrap();
    let instances = golden["providers"].as_array().unwrap().iter().map(|entry| {
        let id = &entry["instanceId"];
        let scans = scanning.contains(id);
        instance(id.as_str().unwrap(), scans, signed_out, &calls)
    });
    let forgetting = Arc::clone(&calls);
    let instances: Arc<dyn ProviderInstanceRegistry> = Arc::new(Instances(instances.collect()));
    let sign_ins = BuiltInAuthInstances::new(Arc::clone(&instances));
    let providers = Providers {
        upkeep: idle_upkeep(&instances),
        js_helper: js_helper::tests::without_node(),
        instances,
        auth: make_auth_service_before_sessions(Arc::new(sign_ins)),
        registry: Arc::new(Registry {
            providers: read(&golden["providers"]),
            calls: Arc::clone(&calls),
            changes: Mutex::new(Some(changed)),
        }),
        forget_secrets: Arc::new(move || {
            record(&forgetting, json!(["forgetSecrets"]));
            ready(()).boxed()
        }),
        workspace_scan_directory: Arc::new(|cwd| ready(format!("{cwd}/main")).boxed()),
        usage_limit_sources: Arc::new(move || sources_changed.lock().unwrap().take().unwrap()),
    };
    let (registration, providers) = watch::channel(Some(Arc::new(providers)));
    Made {
        providers,
        calls,
        changes,
        sources,
        _registration: registration,
    }
}

async fn ask(providers: Registered, tag: &str, payload: Value) -> Value {
    let node = NodeCalls::default();
    node.answer_here(answer_here(providers));
    let answered = node.call(tag, payload, Duration::from_secs(30)).await;
    answered.unwrap()
}

#[tokio::test]
async fn refreshes_as_node_does() {
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    for case in golden["refreshes"].as_array().unwrap() {
        let made = made(&golden, case["signedOut"] == true);
        let tag = case["tag"].as_str().unwrap();
        let answer = ask(made.providers.clone(), tag, case["input"].clone()).await;
        let asked = format!("{tag} {}", case["input"]);
        assert_eq!(answer, case["answer"], "{asked}");
        assert_eq!(json!(*made.calls.lock().unwrap()), case["calls"], "{asked}");
    }
}

#[tokio::test]
async fn follows_the_providers_as_node_does() {
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    for case in golden["feeds"].as_array().unwrap() {
        let Made {
            providers,
            changes,
            sources,
            _registration,
            ..
        } = made(&golden, false);
        sources.send(Vec::new()).unwrap();
        let mut events = feed(providers, case["options"].clone());

        let mut first = events.next().await.unwrap();
        let interfaces = first.as_object_mut().unwrap().remove("networkInterfaces");
        assert!(interfaces.unwrap().is_object());
        assert_eq!(json!([first]), case["first"], "{}", case["options"]);

        let steps = golden["steps"].as_array().unwrap();
        for (step, told) in steps.iter().zip(case["later"].as_array().unwrap()) {
            if step["providers"].is_array() {
                changes.send(read(&step["providers"])).unwrap();
            } else {
                let step = step["sources"].as_array().unwrap().clone();
                sources.send(step).unwrap();
            }
            for expected in told.as_array().unwrap() {
                let event = events.next().await.unwrap();
                assert_eq!(event, *expected, "{} after {step}", case["options"]);
            }
        }
        drop((changes, sources));
        assert_eq!(events.next().await, None, "{}", case["options"]);
    }
}

#[tokio::test]
async fn waits_for_the_registry_and_applies_a_secret_to_it() {
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    let made = made(&golden, false);
    let (registration, providers) = watch::channel(None);
    let node = NodeCalls::default();
    node.answer_here(answer_here(providers));
    let wait = Duration::from_secs(30);

    let mut facts = std::pin::pin!(node.call("serverConfigFacts", json!({}), wait));
    assert_eq!(facts.as_mut().now_or_never(), None);
    registration.send_replace(made.providers.borrow().clone());
    let facts = facts.await.unwrap();
    assert_eq!(facts["providers"], golden["providers"]);
    assert!(facts["networkInterfaces"].is_object());

    let applied = json!({
        "reference": { "provider": "vault", "reference": "a/b" },
        "value": "made-up",
    });
    let invalid = json!({ "reference": "vault", "value": "made-up" });
    let answered = node.call("applySecret", applied, wait).await;
    assert_eq!(answered, Ok(Value::Null));
    assert!(node.call("applySecret", invalid, wait).await.is_err());
    assert_eq!(
        *made.calls.lock().unwrap(),
        [json!([
            "applySecretAndRefresh",
            ["vault", "a/b"],
            "made-up"
        ])]
    );
}

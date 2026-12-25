//! The cases of `apps/server/src/provider/ProviderInstanceRegistry.test.ts` that need no real Codex
//! or Claude driver. Where TypeScript wraps `CodexDriver`, a [`Driver`] stands in for it.

use std::sync::atomic::{AtomicUsize, Ordering};

use pretty_assertions::assert_eq;
use serde_json::json;
use tokio::sync::{Notify, watch};

use super::super::super::errors::ProviderDriverError;
use super::super::{ManagedServerProvider, ProviderDriverCreateInput, SnapshotEffect};
use super::*;
use crate::provider::provider_registry::make_manual_provider_maintenance_capabilities;
use crate::settings_secret_value::SecretReferenceField;

const SECRET: &str = "op://Private/OpenAI/credential";

type Hook =
    Arc<dyn Fn(ProviderDriverCreateInput) -> BoxFuture<'static, Result<(), String>> + Send + Sync>;

#[derive(Default)]
struct Driver {
    kind: &'static str,
    fields: Vec<SecretReferenceField>,
    disabled_by_default: bool,
    /// Runs before an instance is created, which its error prevents.
    hook: Option<Hook>,
    created: Mutex<Vec<ProviderDriverCreateInput>>,
    closed: Arc<AtomicUsize>,
}

impl AnyProviderDriver for Driver {
    fn driver_kind(&self) -> &str {
        self.kind
    }

    fn secret_reference_fields(&self) -> &[SecretReferenceField] {
        &self.fields
    }

    fn decode_config(&self, config: &Value) -> Result<Value, String> {
        let mut config = config.clone();
        if self.disabled_by_default {
            let fields = config.as_object_mut().ok_or("Expected object")?;
            fields.entry("enabled").or_insert(Value::Bool(false));
        }
        Ok(config)
    }

    fn default_config(&self) -> Value {
        json!({})
    }

    fn create(
        &self,
        input: ProviderDriverCreateInput,
        scope: Scope,
    ) -> BoxFuture<'_, Result<ProviderInstance, ProviderDriverError>> {
        async move {
            lock(&self.created).push(input.clone());
            let closed = self.closed.clone();
            scope
                .add_finalizer(move || async move {
                    closed.fetch_add(1, Ordering::SeqCst);
                })
                .await;
            if let Some(hook) = &self.hook
                && let Err(detail) = hook(input.clone()).await
            {
                return Err(ProviderDriverError {
                    driver: self.kind.to_owned(),
                    instance_id: input.instance_id,
                    detail,
                    cause: None,
                });
            }
            Ok(instance(self.kind, input))
        }
        .boxed()
    }
}

fn instance(kind: &str, input: ProviderDriverCreateInput) -> ProviderInstance {
    let mut snapshot = json!({
        "instanceId": input.instance_id,
        "driver": kind,
        "enabled": input.enabled,
    });
    if let Some(display_name) = input.display_name {
        snapshot["displayName"] = json!(display_name);
    }
    let effect: SnapshotEffect = {
        let snapshot = snapshot.clone();
        Arc::new(move || futures::future::ready(snapshot.clone()).boxed())
    };
    ProviderInstance {
        instance_id: input.instance_id,
        driver_kind: kind.to_owned(),
        enabled: input.enabled,
        display_name: Arc::new(|| None),
        accent_color: Arc::new(|| None),
        snapshot: ManagedServerProvider {
            get_snapshot: effect.clone(),
            refresh: effect,
            stream_changes: Arc::new(move || stream::iter([snapshot.clone()]).boxed()),
            is_awaiting_first_check: None,
            resolve_maintenance: Arc::new(|_| {
                futures::future::ready(make_manual_provider_maintenance_capabilities("fake"))
                    .boxed()
            }),
        },
        snapshot_for_cwd: None,
        workspace_rescans: None,
        refresh_models: None,
        invalidate_caches: None,
        after_update: None,
        driver_members: Arc::new(()),
    }
}

/// `SecretResolver`, whose reads wait until `gate` opens.
struct Vault {
    values: Mutex<HashMap<String, String>>,
    reads: Mutex<Vec<Vec<String>>>,
    invalidated: Mutex<Vec<Vec<String>>>,
    gate: watch::Sender<bool>,
}

fn names(references: &[SecretReference]) -> Vec<String> {
    references
        .iter()
        .map(|reference| reference.reference.clone())
        .collect()
}

impl SecretReader for Vault {
    fn read(&self, references: Vec<SecretReference>) -> BoxFuture<'_, Vec<Option<String>>> {
        async move {
            let mut gate = self.gate.subscribe();
            gate.wait_for(|open| *open).await.unwrap();
            lock(&self.reads).push(names(&references));
            let values = lock(&self.values);
            references
                .iter()
                .map(|reference| values.get(&reference.reference).cloned())
                .collect()
        }
        .boxed()
    }

    fn invalidate(&self, references: Vec<SecretReference>) -> BoxFuture<'_, ()> {
        lock(&self.invalidated).push(names(&references));
        futures::future::ready(()).boxed()
    }
}

impl Vault {
    fn new(values: &[(&str, &str)]) -> Arc<Self> {
        let values = values
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()));
        Arc::new(Self {
            values: Mutex::new(values.collect()),
            reads: Mutex::default(),
            invalidated: Mutex::default(),
            gate: watch::Sender::new(false),
        })
    }

    fn set(&self, name: &str, value: &str) {
        lock(&self.values).insert(name.to_owned(), value.to_owned());
    }
}

fn config_map(entries: &[(&str, &Value)]) -> ProviderInstanceConfigMap {
    entries
        .iter()
        .map(|(id, entry)| ((*id).to_owned(), (*entry).clone()))
        .collect()
}

struct Built {
    registry: Arc<dyn ProviderInstanceRegistry>,
    mutator: Arc<dyn ProviderInstanceRegistryMutator>,
    scope: Scope,
}

async fn build_with(
    driver: &Arc<Driver>,
    config_map: ProviderInstanceConfigMap,
    blocked_reason: Option<BlockedReason>,
    vault: Arc<Vault>,
) -> Built {
    let scope = Scope::default();
    let input = ProviderInstanceRegistryInput {
        drivers: vec![driver.clone()],
        config_map,
        blocked_reason,
    };
    let ProviderInstanceRegistryServices { registry, mutator } =
        make_provider_instance_registry(input, vault, scope.clone()).await;
    Built {
        registry,
        mutator,
        scope,
    }
}

async fn build(driver: &Arc<Driver>, entries: &[(&str, &Value)]) -> Built {
    build_with(driver, config_map(entries), None, Vault::new(&[])).await
}

fn codex(hook: Option<Hook>) -> Arc<Driver> {
    Arc::new(Driver {
        kind: "codex",
        hook,
        ..Driver::default()
    })
}

fn codex_entry(config: Value) -> Value {
    json!({ "driver": "codex", "enabled": false, "config": config })
}

/// Whether both handles are of the same live instance.
fn is_same(a: &ProviderInstance, b: &ProviderInstance) -> bool {
    Arc::ptr_eq(&a.snapshot.get_snapshot, &b.snapshot.get_snapshot)
}

impl Built {
    fn instance(&self, instance_id: &str) -> Option<ProviderInstance> {
        self.registry.get_instance(instance_id)
    }

    async fn snapshot(&self, instance_id: &str) -> Value {
        let instance = self.instance(instance_id).unwrap();
        (instance.snapshot.get_snapshot)().await
    }
}

#[tokio::test]
async fn detaches_retired_provider_scopes() {
    for scenario in ["replacement", "removal", "creation failure"] {
        let driver = codex(Some(Arc::new(|input| {
            let fails = input.config["binaryPath"] == "creation-failure";
            let result = if fails {
                Err("fixture creation failed".to_owned())
            } else {
                Ok(())
            };
            futures::future::ready(result).boxed()
        })));
        let entry = codex_entry(json!({}));
        let built = build(&driver, &[("sibling", &entry)]).await;
        let sibling = built.instance("sibling").unwrap();
        let finalizer_count = || lock(&built.scope.0).finalizers.len();
        let baseline = finalizer_count();
        for index in 0..20 {
            let binary_path = if scenario == "creation failure" {
                "creation-failure"
            } else {
                "unused-codex"
            };
            let retired = codex_entry(json!({
                "binaryPath": binary_path,
                "customModels": [format!("revision-{index}")],
            }));
            let both = config_map(&[("sibling", &entry), ("retired", &retired)]);
            built.mutator.reconcile(both).await;
            if scenario == "removal" {
                let only = config_map(&[("sibling", &entry)]);
                built.mutator.reconcile(only).await;
            }
        }
        let only = config_map(&[("sibling", &entry)]);
        built.mutator.reconcile(only).await;
        assert!(is_same(&built.instance("sibling").unwrap(), &sibling));
        let creates = lock(&driver.created).len();
        assert_eq!(creates, 21);
        assert_eq!(driver.closed.load(Ordering::SeqCst), creates - 1);
        assert_eq!(finalizer_count(), baseline, "{scenario}");
        built.scope.close().await;
        assert_eq!(driver.closed.load(Ordering::SeqCst), creates);
    }
}

#[tokio::test]
async fn hides_retired_instances_during_reconcile() {
    for next_id in ["retired", "new"] {
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let driver = codex(Some({
            let (started, release) = (started.clone(), release.clone());
            Arc::new(move |input| {
                let (started, release) = (started.clone(), release.clone());
                async move {
                    if input.display_name.as_deref() == Some("Second") {
                        started.notify_one();
                        release.notified().await;
                    }
                    Ok(())
                }
                .boxed()
            })
        }));
        let entry = codex_entry(json!({}));
        let built = build(&driver, &[("retired", &entry), ("sibling", &entry)]).await;
        let sibling = built.instance("sibling").unwrap();
        let mut second = codex_entry(json!({ "customModels": ["replacement-model"] }));
        second["displayName"] = json!("Second");
        let next = config_map(&[("sibling", &entry), (next_id, &second)]);
        let mutator = built.mutator.clone();
        let reconcile = tokio::spawn(async move { mutator.reconcile(next).await });
        started.notified().await;
        assert_eq!(driver.closed.load(Ordering::SeqCst), 1);
        assert!(built.instance("retired").is_none());
        let listed = built.registry.list_instances();
        assert_eq!(listed.len(), 1);
        assert!(is_same(&listed[0], &sibling));
        release.notify_one();
        reconcile.await.unwrap();
        let replacement = built.instance(next_id).unwrap();
        assert_eq!((replacement.display_name)().as_deref(), Some("Second"));
        assert!(is_same(&built.instance("sibling").unwrap(), &sibling));
        assert_eq!(driver.closed.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn keeps_the_live_instance_when_only_its_presentation_changes() {
    for (key, value) in [("displayName", "Renamed"), ("accentColor", "#ff0000")] {
        let driver = codex(None);
        let mut entry = codex_entry(json!({}));
        entry["displayName"] = json!("Account A");
        let built = build(&driver, &[("account-a", &entry)]).await;
        let instance = built.instance("account-a").unwrap();
        let mut changes = built.registry.subscribe_changes();
        entry[key] = json!(value);
        let next = config_map(&[("account-a", &entry)]);
        built.mutator.reconcile(next).await;
        assert_eq!(driver.closed.load(Ordering::SeqCst), 0);
        assert!(is_same(&built.instance("account-a").unwrap(), &instance));
        changes.try_recv().unwrap();
        assert_eq!((instance.snapshot.get_snapshot)().await[key], value);
    }
}

#[tokio::test]
async fn treats_an_explicit_in_config_disable_as_disabling_despite_the_envelope() {
    let entry = json!({ "driver": "codex", "enabled": true, "config": { "enabled": false } });
    let built = build(&codex(None), &[("codex_stale", &entry)]).await;
    assert!(!built.instance("codex_stale").unwrap().enabled);
    assert_eq!(built.snapshot("codex_stale").await["enabled"], false);
}

#[tokio::test]
async fn lists_a_blocked_drivers_instances_as_unavailable_without_running_them() {
    let reason = "Example Corp's policy does not allow the Codex provider.";
    let driver = codex(None);
    let built = build_with(
        &driver,
        config_map(&[("codex", &json!({ "driver": "codex" }))]),
        Some(Arc::new(move |driver| {
            (driver == "codex").then(|| reason.to_owned())
        })),
        Vault::new(&[]),
    )
    .await;
    assert!(built.instance("codex").is_none());
    assert!(lock(&driver.created).is_empty());
    let unavailable = built.registry.list_unavailable();
    assert_eq!(unavailable[0]["instanceId"], "codex");
    assert_eq!(unavailable[0]["availability"], "unavailable");
    assert_eq!(unavailable[0]["unavailableReason"], reason);
}

#[tokio::test]
async fn shadows_instances_whose_driver_is_not_registered_without_failing_boot() {
    let ghost = json!({
        "driver": "ghostDriver",
        "displayName": "A fork-only driver we don't ship",
        "enabled": false,
        "config": { "arbitrary": "payload", "preserved": true },
    });
    let entries = [
        ("codex_main", &codex_entry(json!({}))),
        ("ghost_main", &ghost),
    ];
    let built = build(&codex(None), &entries).await;
    let instances = built.registry.list_instances();
    assert_eq!(instances.len(), 1);
    assert_eq!(instances[0].instance_id, "codex_main");
    let unavailable = built.registry.list_unavailable();
    assert_eq!(unavailable.len(), 1);
    assert_eq!(unavailable[0]["instanceId"], "ghost_main");
    assert_eq!(unavailable[0]["driver"], "ghostDriver");
    assert_eq!(unavailable[0]["availability"], "unavailable");
    let reason = unavailable[0]["unavailableReason"].as_str().unwrap();
    assert!(reason.contains("ghostDriver"), "{reason}");
}

/// `setup` of the secret environment cases.
struct Fixture {
    driver: Arc<Driver>,
    vault: Arc<Vault>,
    config_map: ProviderInstanceConfigMap,
}

const INSTANCE_ID: &str = "fake_main";

fn fixture(values: &[(&str, &str)], secret_field: Option<&str>, config: Value) -> Fixture {
    let entry = json!({
        "driver": "fake",
        "config": config,
        "environment": [
            { "name": "OPENAI_API_KEY", "value": reference(SECRET), "sensitive": true },
            { "name": "BASE_URL", "value": "https://example.test", "sensitive": false },
        ],
    });
    let field = |field: &str| SecretReferenceField {
        field: field.to_owned(),
        keyed: false,
    };
    Fixture {
        driver: Arc::new(Driver {
            kind: "fake",
            fields: secret_field.map(field).into_iter().collect(),
            ..Driver::default()
        }),
        vault: Vault::new(values),
        config_map: config_map(&[(INSTANCE_ID, &entry)]),
    }
}

fn reference(reference: &str) -> Value {
    json!({ "provider": "personal", "reference": reference })
}

impl Fixture {
    async fn make_gated(&self) -> Built {
        let vault = self.vault.clone();
        build_with(&self.driver, self.config_map.clone(), None, vault).await
    }

    /// Secrets are read after startup, so waits for the change that applies them.
    async fn make(&self) -> Built {
        let built = self.make_gated().await;
        let mut changes = built.registry.subscribe_changes();
        self.vault.gate.send_replace(true);
        changes.recv().await.unwrap();
        built
    }

    fn environments(&self) -> Vec<Value> {
        lock(&self.driver.created)
            .iter()
            .map(|input| json!(input.environment))
            .collect()
    }

    fn configs(&self) -> Vec<Value> {
        lock(&self.driver.created)
            .iter()
            .map(|input| input.config.clone())
            .collect()
    }

    fn api_keys(&self) -> Vec<Value> {
        self.environments()
            .into_iter()
            .map(|environment| environment[0]["value"].clone())
            .collect()
    }
}

#[tokio::test]
async fn starts_an_instance_with_the_secret_its_environment_points_at() {
    let fixture = fixture(&[(SECRET, "sk-live")], None, json!({}));
    let built = fixture.make().await;
    assert!(built.instance(INSTANCE_ID).is_some());
    assert_eq!(
        fixture.environments(),
        [json!([
            { "name": "OPENAI_API_KEY", "value": "sk-live", "sensitive": true },
            { "name": "BASE_URL", "value": "https://example.test", "sensitive": false },
        ])]
    );
}

#[tokio::test]
async fn marks_an_instance_unavailable_when_its_secret_is_missing_or_empty() {
    for values in [&[][..], &[(SECRET, " ")][..]] {
        let fixture = fixture(values, None, json!({}));
        let built = fixture.make().await;
        let reads_at_startup = lock(&fixture.vault.reads).len();
        assert!(built.instance(INSTANCE_ID).is_none());
        assert_eq!(fixture.environments(), Vec::<Value>::new());
        let unavailable = built.registry.list_unavailable();
        assert_eq!(unavailable[0]["instanceId"], INSTANCE_ID);
        let reason = unavailable[0]["unavailableReason"].as_str().unwrap();
        assert!(reason.contains("OPENAI_API_KEY"), "{reason}");

        // A settings save that leaves it alone does not read the vault again.
        built.mutator.reconcile(fixture.config_map.clone()).await;
        assert_eq!(lock(&fixture.vault.reads).len(), reads_at_startup);
        assert_eq!(built.registry.list_unavailable(), unavailable);
    }
}

#[tokio::test]
async fn does_not_read_the_secrets_of_an_instance_its_config_decodes_as_disabled() {
    let mut fixture = fixture(&[(SECRET, "sk-live")], None, json!({}));
    fixture.driver = Arc::new(Driver {
        kind: "fake",
        disabled_by_default: true,
        ..Driver::default()
    });
    let built = fixture.make_gated().await;
    built.mutator.reload_secrets(None).await;
    assert!(lock(&fixture.vault.reads).is_empty());
    assert!(lock(&fixture.vault.invalidated).is_empty());
    assert_eq!(fixture.configs().len(), 1);
}

#[tokio::test]
async fn re_reads_secrets_on_reload_and_rebuilds_only_when_they_changed() {
    let fixture = fixture(&[], None, json!({}));
    let built = fixture.make().await;
    fixture.vault.set(SECRET, "sk-live");
    built.mutator.reload_secrets(None).await;
    assert_eq!(*lock(&fixture.vault.invalidated), [[SECRET]]);
    assert!(built.instance(INSTANCE_ID).is_some());
    assert_eq!(built.registry.list_unavailable(), Vec::<Value>::new());

    let only = || Some(INSTANCE_ID.to_owned());
    built.mutator.reload_secrets(only()).await;
    assert_eq!(fixture.api_keys(), ["sk-live"]);
    fixture.vault.set(SECRET, "sk-rotated");
    built.mutator.reload_secrets(Some("other".to_owned())).await;
    assert_eq!(fixture.api_keys(), ["sk-live"]);
    built.mutator.reload_secrets(only()).await;
    assert_eq!(fixture.api_keys(), ["sk-live", "sk-rotated"]);
}

#[tokio::test]
async fn reads_a_secret_config_field_and_rebuilds_when_it_rotates() {
    let api_key = "op://Private/Gateway/key";
    let fixture = fixture(
        &[(SECRET, "sk-live"), (api_key, "gw-live")],
        Some("apiKey"),
        json!({ "apiKey": reference(api_key), "model": "m" }),
    );
    let built = fixture.make().await;
    let last_read = lock(&fixture.vault.reads).last().cloned();
    assert_eq!(last_read.unwrap(), [SECRET, api_key]);
    fixture.vault.set(api_key, "gw-rotated");
    built.mutator.reload_secrets(None).await;
    assert_eq!(
        fixture.configs(),
        [
            json!({ "apiKey": "gw-live", "model": "m" }),
            json!({ "apiKey": "gw-rotated", "model": "m" }),
        ]
    );
}

#[tokio::test]
async fn hands_the_driver_the_secret_its_setting_names() {
    for field in ["apiKey", "serverPassword"] {
        let name = "op://Private/Provider/key";
        let fixture = fixture(
            &[(SECRET, "sk-live"), (name, "provider-live")],
            Some(field),
            json!({ "enabled": true, field: reference(name) }),
        );
        fixture.make().await;
        let configs = fixture.configs();
        assert_eq!(configs.len(), 1);
        assert_eq!(configs[0][field], "provider-live");
    }
}

#[tokio::test]
async fn keeps_a_working_instance_live_when_a_reload_cannot_read_its_secret() {
    let fixture = fixture(&[(SECRET, "sk-live")], None, json!({}));
    let built = fixture.make().await;
    lock(&fixture.vault.values).clear();
    built.mutator.reload_secrets(None).await;
    assert!(built.instance(INSTANCE_ID).is_some());
    assert_eq!(built.registry.list_unavailable(), Vec::<Value>::new());
    assert_eq!(fixture.configs().len(), 1);
}

#[tokio::test]
async fn starts_without_waiting_for_secrets_to_be_read() {
    let fixture = fixture(&[(SECRET, "sk-live")], None, json!({}));
    let built = fixture.make_gated().await;
    let mut changes = built.registry.subscribe_changes();
    assert!(built.instance(INSTANCE_ID).is_none());
    let pending = built.registry.list_unavailable();
    assert_eq!(pending[0]["unavailableReason"], "Reading secrets…");
    fixture.vault.gate.send_replace(true);
    changes.recv().await.unwrap();
    assert!(built.instance(INSTANCE_ID).is_some());
    assert_eq!(built.registry.list_unavailable(), Vec::<Value>::new());
}

/// Not in TypeScript's file: a checked secret reaches live and parked instances without a read of
/// its own, and `rebuild` recreates a live one.
#[tokio::test]
async fn applies_a_checked_secret_and_rebuilds_on_request() {
    let fixture = fixture(&[], None, json!({}));
    let built = fixture.make().await;
    assert!(built.instance(INSTANCE_ID).is_none());
    let apply = |name: &str, value: &str| {
        let reference = SecretReference {
            provider: "personal".to_owned(),
            reference: name.to_owned(),
        };
        built.mutator.apply_secret(reference, value.to_owned())
    };
    let reads = lock(&fixture.vault.reads).len();
    assert_eq!(apply(SECRET, "sk-parked").await, [INSTANCE_ID]);
    assert_eq!(apply(SECRET, "sk-live").await, [INSTANCE_ID]);
    // The same value rebuilds nothing, and an unused reference selects nothing.
    assert_eq!(apply(SECRET, "sk-live").await, [INSTANCE_ID]);
    assert_eq!(apply("op://other", "x").await, Vec::<String>::new());
    assert_eq!(fixture.api_keys(), ["sk-parked", "sk-live"]);
    assert_eq!(lock(&fixture.vault.reads).len(), reads);

    fixture.vault.set(SECRET, "sk-live");
    let live = built.instance(INSTANCE_ID).unwrap();
    built.mutator.rebuild(vec![INSTANCE_ID.to_owned()]).await;
    assert!(!is_same(&built.instance(INSTANCE_ID).unwrap(), &live));
}

/// Not in TypeScript's file: subscriptions end with the registry's scope.
#[tokio::test]
async fn ends_its_change_streams_when_its_scope_closes() {
    let entry = codex_entry(json!({}));
    let built = build(&codex(None), &[("a", &entry)]).await;
    let mut stream = built.registry.stream_changes();
    assert!(futures::poll!(stream.next()).is_pending());
    built.mutator.reconcile(config_map(&[])).await;
    assert_eq!(stream.next().await, Some(()));
    built.scope.close().await;
    assert_eq!(stream.next().await, None);
    assert_eq!(built.registry.stream_changes().next().await, None);
}

#[tokio::test]
async fn stamps_the_instances_declared_inference_onto_every_snapshot_it_emits() {
    let driver = Arc::new(Driver {
        kind: "fake",
        ..Driver::default()
    });
    let local = json!({ "driver": "fake", "inference": "local" });
    let built = build(&driver, &[("fake_local", &local)]).await;
    let instance = built.instance("fake_local").unwrap();
    assert_eq!(built.snapshot("fake_local").await["inference"], "local");
    assert_eq!((instance.snapshot.refresh)().await["inference"], "local");
    let streamed: Vec<Value> = (instance.snapshot.stream_changes)().collect().await;
    assert_eq!(streamed.len(), 1);
    assert_eq!(streamed[0]["inference"], "local");

    let linked = json!({ "driver": "fake", "inferenceServerId": "rtx" });
    let next = config_map(&[("fake_local", &linked)]);
    built.mutator.reconcile(next).await;
    let snapshot = built.snapshot("fake_local").await;
    assert_eq!(snapshot["inferenceServerId"], "rtx");
    assert!(snapshot.get("inference").is_none());

    let unmarked = json!({ "driver": "fake" });
    let next = config_map(&[("fake_local", &unmarked)]);
    built.mutator.reconcile(next).await;
    assert!(
        built
            .snapshot("fake_local")
            .await
            .get("inference")
            .is_none()
    );
}

#[tokio::test]
async fn tells_the_driver_its_inference_server_only_while_hydration_marks_the_link_local() {
    let driver = Arc::new(Driver {
        kind: "fake",
        ..Driver::default()
    });
    let linked = json!({ "driver": "fake", "inferenceServerId": "rtx" });
    let built = build(&driver, &[("fake_local", &linked)]).await;
    let mut local = linked.clone();
    local["inference"] = json!("local");
    let next = config_map(&[("fake_local", &local)]);
    built.mutator.reconcile(next).await;
    let created: Vec<Option<String>> = lock(&driver.created)
        .iter()
        .map(|input| input.inference_server_id.clone())
        .collect();
    assert_eq!(created, [None, Some("rtx".to_owned())]);
}

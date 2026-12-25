//! `apps/server/src/secrets/SecretCheck.test.ts`: every case, through the real resolver, instance
//! registry and provider registry.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::{HashMap, VecDeque};
use std::pin::Pin;
use std::sync::{Mutex, MutexGuard, PoisonError};

use futures::future::{BoxFuture, FutureExt as _, ready};
use futures::stream::{self, StreamExt as _};
use ortres_provider::provider_core::server_provider_latest_versions::ProviderLatestVersions;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::{Notify, watch};

use super::*;
use crate::provider::errors::ProviderDriverError;
use crate::provider::model_manifest;
use crate::provider::provider_instance_registry::make_reconcile::{
    ProviderInstanceRegistryInput, make_provider_instance_registry,
};
use crate::provider::provider_instance_registry::{
    AnyProviderDriver, ManagedServerProvider, ProviderDriverCreateInput, ProviderInstance,
    ProviderInstanceRegistry, Scope, SnapshotEffect,
};
use crate::provider::provider_instance_registry_mutator::ProviderInstanceRegistryMutator;
use crate::provider::provider_registry::carry_saved_antigravity_account::{
    HostEnvironment, LiveProviderStatusCacheFiles, ProviderRegistryServices, model_manifest_service,
};
use crate::provider::provider_registry::{
    make_manual_provider_maintenance_capabilities, recover_refresh_failure,
};
use crate::server_secret_resolver::{SecretProviderDriver, SecretProviderSettings};
use crate::settings_secret_value::SecretReferenceField;

const WANTED: &str = "fake://wanted";
const OTHER: &str = "fake://other";
const LOCKED: &str = "fake://locked";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn reference(reference: &str) -> SecretReference {
    SecretReference {
        provider: "personal".to_owned(),
        reference: reference.to_owned(),
    }
}

/// Holds the next read until it is released.
#[derive(Default)]
struct Gate {
    read_started: Notify,
    release: Notify,
}

/// Answers each read of a reference with the next queued value, repeating the last one.
struct Vault {
    answers: Mutex<HashMap<String, VecDeque<Option<String>>>>,
    reads: Mutex<Vec<String>>,
    /// Closed until the test listens to the registry.
    open: watch::Sender<bool>,
    gate: Mutex<Option<Arc<Gate>>>,
}

impl Vault {
    fn new(answers: &[(&str, &[Option<&str>])]) -> Arc<Self> {
        let vault = Self {
            answers: Mutex::default(),
            reads: Mutex::default(),
            open: watch::Sender::new(false),
            gate: Mutex::default(),
        };
        for (reference, values) in answers {
            vault.set(reference, values);
        }
        Arc::new(vault)
    }

    fn set(&self, reference: &str, values: &[Option<&str>]) {
        let values = values.iter().map(|value| value.map(str::to_owned));
        lock(&self.answers).insert(reference.to_owned(), values.collect());
    }

    fn reads(&self) -> Vec<String> {
        lock(&self.reads).clone()
    }
}

impl SecretProviderDriver for Vault {
    fn kind(&self) -> &str {
        "fake"
    }

    fn decode_config(&self, config: &Value) -> Option<Value> {
        config.is_object().then(|| json!({}))
    }

    fn is_reference(&self, reference: &str) -> bool {
        reference.starts_with("fake://")
    }

    fn read<'a>(
        &'a self,
        _: &'a Value,
        references: &'a [String],
    ) -> Pin<Box<dyn Future<Output = Vec<Option<String>>> + Send + 'a>> {
        Box::pin(async move {
            let mut open = self.open.subscribe();
            open.wait_for(|open| *open).await.unwrap();
            let mut values = Vec::new();
            for reference in references {
                let gate = lock(&self.gate).take();
                if let Some(gate) = gate {
                    gate.read_started.notify_one();
                    gate.release.notified().await;
                }
                lock(&self.reads).push(reference.clone());
                let mut answers = lock(&self.answers);
                values.push(answers.get_mut(reference).and_then(|answers| {
                    if answers.len() > 1 {
                        answers.pop_front().flatten()
                    } else {
                        answers.front().cloned().flatten()
                    }
                }));
            }
            values
        })
    }
}

#[derive(Default)]
struct Log {
    created: Mutex<Vec<(String, Vec<Value>)>>,
    created_configs: Mutex<Vec<Value>>,
    refreshed: Mutex<Vec<String>>,
}

struct Driver {
    fields: Vec<SecretReferenceField>,
    log: Arc<Log>,
}

impl AnyProviderDriver for Driver {
    fn driver_kind(&self) -> &str {
        "fake-provider"
    }

    fn secret_reference_fields(&self) -> &[SecretReferenceField] {
        &self.fields
    }

    fn decode_config(&self, config: &Value) -> Result<Value, String> {
        let mut config = config.clone();
        let fields = config.as_object_mut().ok_or("Expected object")?;
        fields.entry("keys").or_insert(json!({}));
        Ok(config)
    }

    fn default_config(&self) -> Value {
        json!({})
    }

    fn create(
        &self,
        input: ProviderDriverCreateInput,
        _: Scope,
    ) -> BoxFuture<'_, Result<ProviderInstance, ProviderDriverError>> {
        let secrets = input.environment.iter();
        let secrets = secrets.map(|variable| variable["value"].clone()).collect();
        lock(&self.log.created).push((input.instance_id.clone(), secrets));
        lock(&self.log.created_configs).push(input.config);
        let snapshot = json!({
            "instanceId": input.instance_id,
            "driver": "fake-provider",
            "status": "ready",
            "enabled": true,
            "installed": true,
            "auth": { "status": "authenticated" },
            "checkedAt": "2026-10-03T00:00:00.000Z",
            "version": "1.0.0",
            "models": [],
            "slashCommands": [],
            "skills": [],
        });
        let get_snapshot: SnapshotEffect = {
            let snapshot = snapshot.clone();
            Arc::new(move || ready(snapshot.clone()).boxed())
        };
        let (log, instance_id) = (self.log.clone(), input.instance_id.clone());
        let refresh: SnapshotEffect = Arc::new(move || {
            lock(&log.refreshed).push(instance_id.clone());
            ready(snapshot.clone()).boxed()
        });
        ready(Ok(ProviderInstance {
            instance_id: input.instance_id,
            driver_kind: "fake-provider".to_owned(),
            enabled: input.enabled,
            display_name: Arc::new(|| None),
            accent_color: Arc::new(|| None),
            snapshot: ManagedServerProvider {
                get_snapshot,
                refresh,
                stream_changes: Arc::new(|| stream::empty().boxed()),
                is_awaiting_first_check: None,
                resolve_maintenance: Arc::new(|_| {
                    let capabilities =
                        make_manual_provider_maintenance_capabilities("fake-provider");
                    ready(capabilities).boxed()
                }),
            },
            snapshot_for_cwd: None,
            workspace_rescans: None,
            refresh_models: None,
            invalidate_caches: None,
            after_update: None,
            driver_members: Arc::new(()),
        }))
        .boxed()
    }
}

/// A host whose PATH never changes.
struct FixedHost;

impl HostEnvironment for FixedHost {
    fn path(&self) -> Option<String> {
        None
    }

    fn refresh_path(&self) -> BoxFuture<'_, ()> {
        ready(()).boxed()
    }
}

struct Server {
    secret_check: Arc<SecretCheck>,
    registry: Arc<dyn ProviderInstanceRegistry>,
    mutator: Arc<dyn ProviderInstanceRegistryMutator>,
    resolver: SecretResolver,
    log: Arc<Log>,
    _scope: Scope,
    _directory: TempDir,
}

/// A server whose `dependent` instance reads `dependent_reads` and `unrelated` reads [`OTHER`].
async fn setup(vault: &Arc<Vault>, dependent_reads: &[&str], dependent_config: Value) -> Server {
    let log = Arc::new(Log::default());
    let driver = Driver {
        fields: vec![SecretReferenceField {
            field: "keys".to_owned(),
            keyed: true,
        }],
        log: log.clone(),
    };
    let instance_config = |secrets: &[&str], config: Value| {
        let environment: Vec<Value> = secrets
            .iter()
            .enumerate()
            .map(|(index, secret)| {
                json!({
                    "name": format!("API_KEY_{index}"),
                    "value": { "provider": "personal", "reference": secret },
                    "sensitive": true,
                })
            })
            .collect();
        json!({ "driver": "fake-provider", "config": config, "environment": environment })
    };
    let config_map = json!({
        "dependent": instance_config(dependent_reads, dependent_config),
        "unrelated": instance_config(&[OTHER], json!({})),
    });
    let personal = SecretProviderSettings {
        kind: "fake".to_owned(),
        label: "Personal".to_owned(),
        config: json!({}),
    };
    let resolver = server_secret_resolver::layer(vec![vault.clone()], move || {
        HashMap::from([("personal".to_owned(), personal.clone())])
    });
    let scope = Scope::default();
    let input = ProviderInstanceRegistryInput {
        drivers: vec![Arc::new(driver)],
        config_map: config_map.as_object().unwrap().clone(),
        blocked_reason: None,
    };
    let built =
        make_provider_instance_registry(input, Arc::new(resolver.clone()), scope.clone()).await;
    // Secrets are read after startup, so wait for the change that applies them.
    let mut changes = built.registry.subscribe_changes();
    vault.open.send_replace(true);
    changes.recv().await.unwrap();

    let directory = tempfile::tempdir().unwrap();
    let services = ProviderRegistryServices {
        instance_registry: built.registry.clone(),
        instance_registry_mutator: built.mutator.clone(),
        model_manifest: model_manifest_service(&model_manifest::make().unwrap()),
        latest_versions: Arc::new(ProviderLatestVersions::new()),
        host_environment: Arc::new(FixedHost),
        provider_status_cache_dir: directory.path().to_str().unwrap().to_owned(),
        status_cache_files: Arc::new(LiveProviderStatusCacheFiles),
        now_millis: Arc::new(|| 0),
    };
    let provider_registry = recover_refresh_failure::layer(services, &scope)
        .await
        .unwrap();
    Server {
        secret_check: Arc::new(layer(resolver.clone(), provider_registry)),
        registry: built.registry,
        mutator: built.mutator,
        resolver,
        log,
        _scope: scope,
        _directory: directory,
    }
}

impl Server {
    fn unavailable(&self) -> Vec<Value> {
        let unavailable = self.registry.list_unavailable();
        unavailable
            .iter()
            .map(|entry| entry["instanceId"].clone())
            .collect()
    }

    fn created(&self) -> Vec<(String, Vec<Value>)> {
        lock(&self.log.created).clone()
    }

    fn refreshed(&self) -> Vec<String> {
        lock(&self.log.refreshed).clone()
    }

    async fn check(&self, wanted: &str) -> SecretSourceCheckResult {
        self.secret_check.check(&reference(wanted)).await
    }
}

fn created(instance_id: &str, secrets: &[&str]) -> (String, Vec<Value>) {
    let secrets = secrets.iter().map(|secret| json!(secret)).collect();
    (instance_id.to_owned(), secrets)
}

// SecretCheck.test.ts:203
#[tokio::test]
async fn a_readable_secret_rebuilds_only_the_instances_that_read_it_from_that_one_read() {
    let vault = Vault::new(&[(WANTED, &[None]), (OTHER, &[Some("other-key")])]);
    let server = setup(&vault, &[WANTED], json!({})).await;
    assert_eq!(server.unavailable(), ["dependent"]);
    let created_before = server.created().len();
    let reads_before = vault.reads().len();

    // Unlocked for the check's own read only: any second read would fail again.
    vault.set(WANTED, &[Some("wanted-key"), None]);
    let result = server.check(WANTED).await;

    assert_eq!(
        serde_json::to_value(result).unwrap(),
        json!({ "_tag": "Resolved" })
    );
    assert_eq!(vault.reads()[reads_before..], [WANTED]);
    assert_eq!(
        server.created()[created_before..],
        [created("dependent", &["wanted-key"])]
    );
    assert_eq!(server.refreshed(), ["dependent"]);
    assert!(server.unavailable().is_empty());
}

// SecretCheck.test.ts:234
#[tokio::test]
async fn an_unreadable_secret_fails_naming_its_provider_and_leaves_instances_alone() {
    let vault = Vault::new(&[(WANTED, &[None]), (OTHER, &[Some("other-key")])]);
    let server = setup(&vault, &[WANTED], json!({})).await;
    let created_before = server.created().len();

    let result = server.check(WANTED).await;

    assert_eq!(
        serde_json::to_value(result).unwrap(),
        json!({
            "_tag": "Failed",
            "detail": "Could not read this secret from \"Personal\". Check the provider's settings and that its store is unlocked.",
        })
    );
    assert_eq!(server.created().len(), created_before);
    assert!(server.refreshed().is_empty());
    assert_eq!(server.unavailable(), ["dependent"]);
}

// SecretCheck.test.ts:256
#[tokio::test]
async fn a_failed_check_keeps_the_value_the_server_already_holds() {
    let vault = Vault::new(&[
        (WANTED, &[Some("wanted-key")]),
        (LOCKED, &[Some("locked-key"), None]),
        (OTHER, &[Some("other-key")]),
    ]);
    let server = setup(&vault, &[WANTED, LOCKED], json!({})).await;
    let reads_before = vault.reads().len();

    let result = server.check(LOCKED).await;
    assert!(matches!(result, SecretSourceCheckResult::Failed { .. }));

    let locked = server_secret_resolver::SecretReference {
        provider: "personal".to_owned(),
        reference: LOCKED.to_owned(),
    };
    let held = server.resolver.read(&[locked], false).await;
    assert_eq!(held, [Some("locked-key".to_owned())]);
    assert_eq!(vault.reads()[reads_before..], [LOCKED]);
}

// SecretCheck.test.ts:273
#[tokio::test]
async fn a_check_applies_to_an_instance_whose_other_secret_failed_a_later_refresh() {
    let vault = Vault::new(&[
        (WANTED, &[Some("wanted-old")]),
        (LOCKED, &[Some("locked-key"), None]),
        (OTHER, &[Some("other-key")]),
    ]);
    let server = setup(&vault, &[WANTED, LOCKED], json!({})).await;
    // A Settings refresh while the vault is locked keeps the live instance and caches the failure.
    let dependent = Some("dependent".to_owned());
    server.mutator.reload_secrets(dependent).await;
    vault.set(WANTED, &[Some("wanted-new")]);

    assert_eq!(
        server.check(WANTED).await,
        SecretSourceCheckResult::Resolved
    );

    assert_eq!(
        server.created().last(),
        Some(&created("dependent", &["wanted-new", "locked-key"]))
    );
    assert!(server.unavailable().is_empty());
}

// SecretCheck.test.ts:295
#[tokio::test]
async fn a_check_applies_the_value_it_read_when_a_refresh_re_reads_that_secret_first() {
    // A live instance holding the old value, and one parked on a locked vault.
    for initial in [Some("wanted-old"), None] {
        let vault = Vault::new(&[(WANTED, &[initial]), (OTHER, &[Some("other-key")])]);
        let server = setup(&vault, &[WANTED], json!({})).await;
        // The check reads the rotated value; the refresh's read after it finds the vault locked.
        vault.set(WANTED, &[Some("wanted-new"), None]);
        let gate = Arc::new(Gate::default());
        *lock(&vault.gate) = Some(gate.clone());

        let secret_check = server.secret_check.clone();
        let check = tokio::spawn(async move { secret_check.check(&reference(WANTED)).await });
        gate.read_started.notified().await;
        // The refresh takes the registry lock, then waits on the resolver for the check's read.
        let mutator = server.mutator.clone();
        let refresh = tokio::spawn(async move {
            mutator.reload_secrets(Some("dependent".to_owned())).await;
        });
        for _ in 0..100 {
            tokio::task::yield_now().await;
        }
        gate.release.notify_one();

        assert_eq!(check.await.unwrap(), SecretSourceCheckResult::Resolved);
        refresh.await.unwrap();
        assert_eq!(
            server.created().last(),
            Some(&created("dependent", &["wanted-new"]))
        );
        assert!(server.unavailable().is_empty());
    }
}

// SecretCheck.test.ts:343
#[tokio::test]
async fn a_check_replaces_only_its_own_key_of_a_record_valued_config_secret() {
    let vault = Vault::new(&[
        (WANTED, &[Some("wanted-old")]),
        (LOCKED, &[Some("locked-key")]),
        (OTHER, &[Some("other-key")]),
    ]);
    let secret = |reference: &str| json!({ "provider": "personal", "reference": reference });
    let config = json!({ "keys": { "a": secret(WANTED), "b": secret(LOCKED) } });
    let server = setup(&vault, &[], config).await;
    vault.set(WANTED, &[Some("wanted-new")]);

    assert_eq!(
        server.check(WANTED).await,
        SecretSourceCheckResult::Resolved
    );

    assert_eq!(server.created().last(), Some(&created("dependent", &[])));
    assert_eq!(
        lock(&server.log.created_configs).last(),
        Some(&json!({ "keys": { "a": "wanted-new", "b": "locked-key" } }))
    );
}

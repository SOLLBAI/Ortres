//! Port of `apps/server/src/provider/ProviderInstanceRegistryHydration.test.ts`; the cases at the
//! end are of `layer`, which it leaves out.

use std::future::ready;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use futures::channel::mpsc;
use pretty_assertions::assert_eq;

use super::*;
use crate::provider::built_in_drivers::tests::{NoSecrets, Server, no_name};
use crate::provider::drivers::antigravity_driver::driver_tests::{Fixture, soon};
use crate::provider::errors::ProviderDriverError;
use crate::provider::harness_discovery::scan_desktop_apps::{
    AcpLaunch, DiscoveredHarness, HarnessDiscoveryResult,
};
use crate::provider::provider_host_live::ProviderHostServices;
use crate::provider::provider_host_live::tests::services_in;
use crate::provider::provider_instance_registry::{ProviderDriverCreateInput, ProviderInstance};
use crate::server_settings_codec::{decode_server_settings, default_server_settings};
use crate::settings_secret_value::{SecretReference, SecretReferenceField};

const INSTANCE_ID: &str = "codex_work";

fn settings_with(overrides: Value) -> Value {
    let mut settings = default_server_settings().clone();
    for (key, value) in overrides.as_object().unwrap() {
        settings[key] = value.clone();
    }
    settings
}

/// `ServerSettingsService.layerTest`.
pub(crate) struct Settings {
    current: Mutex<Value>,
    subscribers: Mutex<Vec<mpsc::UnboundedSender<()>>>,
    policy: Option<Value>,
    pub(crate) unreadable: AtomicBool,
    calls: Mutex<Vec<&'static str>>,
    /// Saved once the subscription is there, as a save during startup is.
    saved_on_read: Mutex<Option<Value>>,
}

impl Settings {
    pub(crate) fn new(overrides: Value) -> Self {
        let current = decode_server_settings(&settings_with(overrides)).unwrap();
        Self {
            current: Mutex::new(current),
            subscribers: Mutex::default(),
            policy: None,
            unreadable: AtomicBool::new(false),
            calls: Mutex::default(),
            saved_on_read: Mutex::default(),
        }
    }

    fn of_instances(instances: Value) -> Self {
        Self::new(json!({ "providerInstances": instances }))
    }

    /// `updateSettings`, which publishes the change.
    fn update(&self, key: &str, value: Value) {
        self.current.lock().unwrap()[key] = value;
        for subscriber in self.subscribers.lock().unwrap().iter() {
            let _ = subscriber.unbounded_send(());
        }
    }

    fn is_watched(&self) -> bool {
        let subscribers = self.subscribers.lock().unwrap();
        subscribers.iter().any(|subscriber| !subscriber.is_closed())
    }

    fn instance(&self, id: &str) -> Option<Value> {
        self.current.lock().unwrap()["providerInstances"]
            .get(id)
            .cloned()
    }
}

impl ServerSettingsService for Settings {
    fn get_settings(&self) -> BoxFuture<'_, Result<Value, String>> {
        self.calls.lock().unwrap().push("getSettings");
        if self.unreadable.load(Ordering::SeqCst) {
            return ready(Err(
                "Server settings read-file failed at settings.json.".into()
            ))
            .boxed();
        }
        let current = self.current.lock().unwrap().clone();
        let subscribed = !self.subscribers.lock().unwrap().is_empty();
        if subscribed && let Some(instances) = self.saved_on_read.lock().unwrap().take() {
            self.update("providerInstances", instances);
        }
        ready(Ok(current)).boxed()
    }

    fn update_provider_instance(
        &self,
        update: ProviderInstanceUpsert,
    ) -> BoxFuture<'_, Result<(), String>> {
        self.calls.lock().unwrap().push("updateProviderInstance");
        let mut current = self.current.lock().unwrap();
        current["providerInstances"][&update.instance_id] = update.instance;
        ready(Ok(())).boxed()
    }

    fn subscribe_changes(&self) -> BoxFuture<'_, BoxStream<'static, ()>> {
        self.calls.lock().unwrap().push("subscribeChanges");
        let (sender, receiver) = mpsc::unbounded();
        self.subscribers.lock().unwrap().push(sender);
        ready(receiver.boxed()).boxed()
    }

    fn managed_policy(&self) -> Option<Value> {
        self.policy.clone()
    }
}

#[test]
fn turns_a_machine_disabled_instance_on_when_a_project_enables_it() {
    let merged = derive_provider_instance_config_map(&settings_with(json!({
        "providerInstances": { INSTANCE_ID: { "driver": "codex", "enabled": false } },
        "projectSettingsOverrides": {
            "project-a": { "providerInstances": { INSTANCE_ID: { "enabled": true } } },
        },
    })));
    assert_eq!(
        merged[INSTANCE_ID],
        json!({ "driver": "codex", "enabled": true })
    );
}

#[test]
fn clears_a_nested_config_enabled_false_flag_when_a_project_enables_the_instance() {
    let merged = derive_provider_instance_config_map(&settings_with(json!({
        "providerInstances": {
            INSTANCE_ID: { "driver": "codex", "config": { "enabled": false } },
        },
        "projectSettingsOverrides": {
            "project-a": { "providerInstances": { INSTANCE_ID: { "enabled": true } } },
        },
    })));
    assert_eq!(
        merged[INSTANCE_ID],
        json!({ "driver": "codex", "enabled": true, "config": { "enabled": true } })
    );
}

#[test]
fn does_not_revive_an_instance_a_project_override_references_but_settings_no_longer_configure() {
    let merged = derive_provider_instance_config_map(&settings_with(json!({
        "providerInstances": {},
        "projectSettingsOverrides": {
            "project-a": { "providerInstances": { INSTANCE_ID: { "enabled": true } } },
        },
    })));
    assert_eq!(merged.get(INSTANCE_ID), None);
}

#[test]
fn ignores_a_project_override_that_disables_an_instance_leaving_the_machines_config_in_charge() {
    let settings = settings_with(json!({
        "providerInstances": { INSTANCE_ID: { "driver": "codex", "enabled": true } },
        "projectSettingsOverrides": {
            "project-a": { "providerInstances": { INSTANCE_ID: { "enabled": false } } },
        },
    }));
    let merged = derive_provider_instance_config_map(&settings);
    assert_eq!(
        merged[INSTANCE_ID],
        settings["providerInstances"][INSTANCE_ID]
    );
}

#[test]
fn marks_an_instance_local_only_while_its_linked_inference_server_is_enabled() {
    let derive = |inference_servers: Value| {
        derive_provider_instance_config_map(&settings_with(json!({
            "providerInstances": {
                INSTANCE_ID: { "driver": "pi", "inference": "local", "inferenceServerId": "rtx" },
            },
            "inferenceServers": inference_servers,
        })))[INSTANCE_ID]
            .clone()
    };
    let server = |enabled: bool| json!({ "baseUrl": "http://rtx:8888/v1", "apiKey": "", "enabled": enabled });
    assert_eq!(
        derive(json!({ "rtx": server(true) })),
        json!({ "driver": "pi", "inference": "local", "inferenceServerId": "rtx" })
    );
    // The link stays visible, but a server that is off or gone does not vouch for locality.
    let unmarked = json!({ "driver": "pi", "inferenceServerId": "rtx" });
    assert_eq!(derive(json!({ "rtx": server(false) })), unmarked);
    assert_eq!(derive(json!({})), unmarked);
}

#[test]
fn keeps_a_mark_that_is_not_local_on_a_linked_instance() {
    let entry = json!({ "driver": "pi", "inference": "cloud", "inferenceServerId": "rtx" });
    let settings = json!({ "providerInstances": { INSTANCE_ID: entry } });
    let merged = derive_provider_instance_config_map(&settings);
    assert_eq!(merged[INSTANCE_ID], entry);
}

#[test]
fn adds_a_default_instance_for_every_driver_that_has_one() {
    let configured = json!({ "pi": { "driver": "pi", "enabled": true } });
    let settings = json!({ "providerInstances": configured });
    let merged = derive_provider_instance_config_map(&settings);
    let ids: Vec<&str> = merged.keys().map(String::as_str).collect();
    let mut expected = vec!["pi"];
    expected.extend(
        BUILT_IN_DRIVERS
            .iter()
            .map(|driver| driver.driver_kind)
            .filter(|kind| !["pi", "acpRegistry"].contains(kind)),
    );
    assert_eq!(ids, expected);
    assert_eq!(merged["pi"], configured["pi"]);
    assert_eq!(merged["codex"], json!({ "driver": "codex" }));
}

fn detector(driver: &'static str, found: bool) -> LocalAgentDetector {
    LocalAgentDetector {
        driver,
        found: ready(found).boxed(),
    }
}

#[tokio::test]
async fn leaves_found_agents_off_until_the_user_connects_them() {
    let settings = Settings::of_instances(json!({ "pi": { "driver": "pi", "enabled": false } }));
    let detectors = vec![
        detector("pi", true),
        detector("opencode", false),
        detector("noname", true),
    ];
    enable_configured_local_agents(&settings, detectors)
        .await
        .unwrap();
    assert_eq!(
        settings.instance("pi"),
        Some(json!({ "driver": "pi", "enabled": false }))
    );
    assert_eq!(settings.instance("opencode"), None);
    assert_eq!(settings.instance("noname"), None);
}

#[tokio::test]
async fn switches_on_a_configured_agent_that_has_no_on_off_choice_and_keeps_its_settings() {
    let settings = Settings::of_instances(json!({
        "codex": { "driver": "codex", "config": { "launchArgs": "--profile work" } },
    }));
    let detectors = vec![
        detector("codex", true),
        detector("claudeAgent", true),
        detector("omp", true),
    ];
    enable_configured_local_agents(&settings, detectors)
        .await
        .unwrap();
    assert_eq!(
        settings.instance("codex"),
        Some(json!({
            "driver": "codex", "enabled": true, "config": { "launchArgs": "--profile work" },
        }))
    );
    assert_eq!(settings.instance("claudeAgent"), None);
    assert_eq!(settings.instance("omp"), None);
}

#[tokio::test]
async fn keeps_an_explicitly_disabled_or_enabled_instance_as_is() {
    let settings = Settings::of_instances(json!({
        "codex": { "driver": "codex", "enabled": false },
        "claudeAgent": { "driver": "claudeAgent", "enabled": true },
    }));
    let detectors = vec![detector("codex", true), detector("claudeAgent", false)];
    enable_configured_local_agents(&settings, detectors)
        .await
        .unwrap();
    assert_eq!(
        settings.instance("codex"),
        Some(json!({ "driver": "codex", "enabled": false }))
    );
    assert_eq!(
        settings.instance("claudeAgent"),
        Some(json!({ "driver": "claudeAgent", "enabled": true }))
    );
}

#[tokio::test]
async fn leaves_an_agent_off_that_is_not_found_not_allowed_or_off_in_its_config() {
    let instances = json!({
        "codex": { "driver": "codex" },
        "pi": { "driver": "pi" },
        "omp": { "driver": "omp", "config": { "enabled": false } },
    });
    let mut settings = Settings::of_instances(instances.clone());
    settings.policy =
        Some(json!({ "limits": { "providers": { "allowedDrivers": ["codex", "omp"] } } }));
    let detectors = vec![
        detector("codex", false),
        detector("pi", true),
        detector("omp", true),
    ];
    enable_configured_local_agents(&settings, detectors)
        .await
        .unwrap();
    for id in ["codex", "pi", "omp"] {
        assert_eq!(settings.instance(id).as_ref(), Some(&instances[id]));
    }
}

fn no_name_probe(up: bool) -> NoNameProbeServices {
    let up = Arc::new(AtomicBool::new(up));
    NoNameProbeServices {
        make_no_name_client: Arc::new(move |_| Arc::new(Server(Arc::clone(&up)))),
        sleep: Arc::new(|_| futures::future::pending().boxed()),
    }
}

/// `noname` has no command, so it is on when its server answers.
#[tokio::test]
async fn looks_for_each_agent_on_the_path_or_at_its_server() {
    let folder = tempfile::tempdir().unwrap();
    let name = if cfg!(windows) { "omp.cmd" } else { "omp" };
    let command = folder.path().join(name);
    std::fs::write(&command, "").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&command, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = folder.path().to_string_lossy().into_owned();
    let host = LocalAgentHost {
        platform: ortres_shared::host_process::platform().to_owned(),
        environment: HashMap::from([
            ("PATH".to_owned(), path),
            ("PATHEXT".to_owned(), ".CMD".to_owned()),
        ]),
        no_name: no_name_probe(true),
    };
    let mut seen = Vec::new();
    for detector in local_agent_detectors(&host) {
        seen.push((detector.driver, detector.found.await));
    }
    assert_eq!(
        seen,
        [
            ("pi", false),
            ("omp", true),
            ("opencode", false),
            ("noname", true),
            ("codex", false),
            ("claudeAgent", false),
        ]
    );
}

fn scanning(
    harnesses: Vec<DiscoveredHarness>,
    scans: &Arc<AtomicUsize>,
) -> HarnessDiscoveryService {
    let scans = Arc::clone(scans);
    HarnessDiscoveryService::make(
        Arc::new(move || {
            scans.fetch_add(1, Ordering::SeqCst);
            Box::pin(ready(Ok(HarnessDiscoveryResult {
                harnesses: harnesses.clone(),
                scanned_at: "2026-12-16T00:00:00.000Z".to_owned(),
                scanned_roots: Vec::new(),
            })))
        }),
        Arc::new(|| 0),
        Arc::new(|| "2026-12-16T00:00:00.000Z".to_owned()),
    )
}

fn working_directory(parts: &[&str]) -> String {
    let folder = std::env::current_dir().unwrap();
    let path = parts.iter().fold(folder, |path, part| path.join(part));
    path.to_string_lossy().into_owned()
}

// SOLLBAI/Ortres#1042: the editor updated Kilo's extension and deleted the folder the path named.
#[tokio::test]
async fn saves_where_a_scan_now_finds_a_harness_whose_saved_path_is_gone() {
    let gone = working_directory(&["missing-folder", "kilo-code-7.8.40", "bin", "kilo"]);
    let moved = working_directory(&["kilo-code-7.9.0", "bin", "kilo"]);
    let settings = Settings::of_instances(json!({
        "kilo-code": {
            "driver": "acpRegistry", "enabled": true,
            "config": { "source": "local", "commandPath": gone, "commandArgs": ["acp", "--verbose"] },
        },
        "my-kilo": {
            "driver": "acpRegistry", "enabled": true,
            "config": { "source": "local", "commandPath": gone },
        },
    }));
    let kilo = DiscoveredHarness {
        id: "kilo-code".to_owned(),
        name: "Kilo Code".to_owned(),
        vendor: None,
        driver: None,
        acp: Some(AcpLaunch {
            command: moved.clone(),
            args: vec!["acp".to_owned()],
        }),
        version: None,
        installs: Vec::new(),
    };
    let scans = Arc::default();
    let discovery = scanning(vec![kilo], &scans);
    refresh_missing_local_agent_paths(&settings, Some(&discovery))
        .await
        .unwrap();
    assert_eq!(scans.load(Ordering::SeqCst), 1);
    assert_eq!(
        settings.instance("kilo-code").unwrap()["config"],
        json!({ "source": "local", "commandPath": moved, "commandArgs": ["acp", "--verbose"] })
    );
    // Not named after a harness, so a scan result is not assumed to be the same agent.
    assert_eq!(
        settings.instance("my-kilo").unwrap()["config"],
        json!({ "source": "local", "commandPath": gone })
    );
}

#[tokio::test]
async fn does_not_scan_while_every_saved_path_exists() {
    let program = std::env::current_exe().unwrap();
    let config = |command: Value| {
        json!({
            "driver": "acpRegistry", "enabled": true,
            "config": { "source": "local", "commandPath": command },
        })
    };
    let settings = Settings::of_instances(json!({
        "kilo-code": config(json!(format!(" {} ", program.to_string_lossy()))),
        "on-path": config(json!("kilo")),
        "from-registry": {
            "driver": "acpRegistry",
            "config": { "source": "registry", "commandPath": working_directory(&["missing-folder"]) },
        },
    }));
    let scans = Arc::default();
    let discovery = scanning(Vec::new(), &scans);
    refresh_missing_local_agent_paths(&settings, Some(&discovery))
        .await
        .unwrap();
    assert_eq!(scans.load(Ordering::SeqCst), 0);
    refresh_missing_local_agent_paths(&settings, None)
        .await
        .unwrap();
}

fn dev_replay(dev_url: Option<&str>) -> DevReplayHost {
    let script = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../apps/server/scripts/dev-replay-agent.ts"
    );
    DevReplayHost {
        dev_url: dev_url.map(str::to_owned),
        agent_path: script.to_owned(),
        executable_path: "/new/node".to_owned(),
    }
}

fn old_replay() -> Settings {
    Settings::of_instances(json!({
        DEV_REPLAY_INSTANCE_ID: {
            "driver": "acpRegistry", "displayName": "My replay", "enabled": false,
            "config": { "source": "local", "commandPath": "/old/node" },
        },
    }))
}

#[tokio::test]
async fn leaves_settings_alone_outside_dev() {
    let settings = old_replay();
    seed_dev_replay_instance(&dev_replay(None), &settings)
        .await
        .unwrap();
    let instance = settings.instance(DEV_REPLAY_INSTANCE_ID).unwrap();
    assert_eq!(
        instance["config"],
        json!({ "source": "local", "commandPath": "/old/node" })
    );
}

#[tokio::test]
async fn points_a_dev_server_at_the_replay_agent_and_keeps_user_edits() {
    let settings = old_replay();
    let host = dev_replay(Some("http://localhost:5733"));
    seed_dev_replay_instance(&host, &settings).await.unwrap();
    let instance = settings.instance(DEV_REPLAY_INSTANCE_ID).unwrap();
    assert_eq!(
        instance,
        json!({
            "driver": "acpRegistry", "displayName": "My replay", "enabled": false,
            "config": {
                "source": "local", "commandPath": "/new/node", "commandArgs": [host.agent_path],
            },
        })
    );
    // Nothing is stale now, so a restart writes nothing.
    settings.calls.lock().unwrap().clear();
    seed_dev_replay_instance(&host, &settings).await.unwrap();
    assert_eq!(*settings.calls.lock().unwrap(), ["getSettings"]);
}

#[tokio::test]
async fn names_a_new_replay_agent_and_skips_a_server_without_the_script() {
    let settings = Settings::of_instances(json!({}));
    let mut host = dev_replay(Some("http://localhost:5733"));
    let script = std::mem::replace(&mut host.agent_path, working_directory(&["missing.ts"]));
    seed_dev_replay_instance(&host, &settings).await.unwrap();
    assert_eq!(settings.instance(DEV_REPLAY_INSTANCE_ID), None);
    host.agent_path = script;
    seed_dev_replay_instance(&host, &settings).await.unwrap();
    let instance = settings.instance(DEV_REPLAY_INSTANCE_ID).unwrap();
    assert_eq!(instance["displayName"], "Replay (dev)");
}

/// Counts what the watcher asks of the registry.
struct Mutator {
    reconciled: tokio::sync::mpsc::UnboundedSender<ProviderInstanceConfigMap>,
    reloads: AtomicUsize,
    /// The next reconcile panics.
    panics: AtomicBool,
}

impl ProviderInstanceRegistryMutator for Mutator {
    fn reconcile(&self, config_map: ProviderInstanceConfigMap) -> BoxFuture<'_, ()> {
        assert!(!self.panics.swap(false, Ordering::SeqCst), "a driver's bug");
        let _ = self.reconciled.send(config_map);
        ready(()).boxed()
    }

    fn reload_secrets(&self, _instance_id: Option<String>) -> BoxFuture<'_, ()> {
        self.reloads.fetch_add(1, Ordering::SeqCst);
        ready(()).boxed()
    }

    fn rebuild(&self, _instance_ids: Vec<String>) -> BoxFuture<'_, ()> {
        ready(()).boxed()
    }

    fn apply_secret(
        &self,
        _reference: SecretReference,
        _value: String,
    ) -> BoxFuture<'_, Vec<String>> {
        ready(Vec::new()).boxed()
    }
}

struct Watch {
    changes: mpsc::UnboundedSender<()>,
    reconciled: tokio::sync::mpsc::UnboundedReceiver<ProviderInstanceConfigMap>,
    mutator: Arc<Mutator>,
    scope: Scope,
}

impl Watch {
    async fn new(settings: &Arc<Settings>, initial: Option<&Value>) -> Self {
        let (changes, received) = mpsc::unbounded();
        let (sender, reconciled) = tokio::sync::mpsc::unbounded_channel();
        let mutator = Arc::new(Mutator {
            reconciled: sender,
            reloads: AtomicUsize::new(0),
            panics: AtomicBool::new(false),
        });
        let scope = Scope::default();
        layer_settings_watcher(
            received.boxed(),
            initial,
            Arc::clone(&mutator) as _,
            Arc::clone(settings) as _,
            &scope,
        )
        .await;
        Self {
            changes,
            reconciled,
            mutator,
            scope,
        }
    }

    /// Changes run one at a time, so the repeat's reconcile means the first one's reload decision
    /// is done.
    async fn change(&mut self) {
        for _ in 0..2 {
            self.changes.unbounded_send(()).unwrap();
        }
        for _ in 0..2 {
            soon(self.reconciled.recv()).await.unwrap();
        }
    }

    fn reloads(&self) -> usize {
        self.mutator.reloads.load(Ordering::SeqCst)
    }
}

fn provider(label: &str) -> Value {
    json!({ "personal": { "kind": "one_password", "label": label, "config": { "account": "my" } } })
}

#[tokio::test]
async fn retries_unreadable_secrets_when_a_secret_provider_changes_not_when_it_is_renamed() {
    let settings = Arc::new(Settings::new(json!({})));
    let started = settings.get_settings().await.unwrap();
    let mut watch = Watch::new(&settings, Some(&started)).await;

    settings.update("secretProviders", provider("Personal"));
    watch.change().await;
    assert_eq!(watch.reloads(), 1);

    // A label is not read by any vault, so renaming a provider retries nothing.
    settings.update("secretProviders", provider("Renamed"));
    watch.change().await;
    assert_eq!(watch.reloads(), 1);
}

#[tokio::test]
async fn compares_a_change_queued_during_startup_with_the_settings_the_registry_started_from() {
    let settings = Arc::new(Settings::new(json!({})));
    let started = settings.get_settings().await.unwrap();
    settings.update("secretProviders", provider("Personal"));
    let mut watch = Watch::new(&settings, Some(&started)).await;
    watch.change().await;
    assert_eq!(watch.reloads(), 1);
}

#[tokio::test]
async fn retries_no_secret_after_a_change_that_leaves_the_vaults_alone() {
    let vaults = json!({ "secretProviders": provider("Personal") });
    let settings = Arc::new(Settings::new(vaults));
    let started = settings.get_settings().await.unwrap();
    let mut watch = Watch::new(&settings, Some(&started)).await;
    settings.update("providerInstances", json!({}));
    watch.change().await;
    assert_eq!(watch.reloads(), 0);
}

#[tokio::test]
async fn leaves_the_registry_alone_when_the_settings_cannot_be_read() {
    let settings = Arc::new(Settings::of_instances(
        json!({ INSTANCE_ID: { "driver": "codex" } }),
    ));
    let mut watch = Watch::new(&settings, None).await;
    settings.unreadable.store(true, Ordering::SeqCst);
    watch.changes.unbounded_send(()).unwrap();
    let read = async {
        while settings.calls.lock().unwrap().is_empty() {
            tokio::task::yield_now().await;
        }
    };
    soon(read).await;
    settings.unreadable.store(false, Ordering::SeqCst);
    watch.changes.unbounded_send(()).unwrap();
    let config_map = soon(watch.reconciled.recv()).await.unwrap();
    assert_eq!(config_map[INSTANCE_ID], json!({ "driver": "codex" }));
    assert_eq!(settings.calls.lock().unwrap().len(), 2);
    assert!(watch.reconciled.try_recv().is_err());
}

#[tokio::test]
async fn follows_the_change_after_a_reconcile_that_panicked() {
    let settings = Arc::new(Settings::new(json!({})));
    let mut watch = Watch::new(&settings, None).await;
    watch.mutator.panics.store(true, Ordering::SeqCst);
    for _ in 0..2 {
        watch.changes.unbounded_send(()).unwrap();
    }
    assert!(soon(watch.reconciled.recv()).await.is_some());
    assert!(!watch.mutator.panics.load(Ordering::SeqCst));
}

#[tokio::test]
async fn stops_watching_with_its_scope() {
    let settings = Arc::new(Settings::new(json!({})));
    let mut watch = Watch::new(&settings, None).await;
    watch.change().await;
    watch.scope.close().await;
    assert!(watch.changes.unbounded_send(()).is_err());
    assert!(watch.reconciled.try_recv().is_err());
}

#[tokio::test]
async fn gives_drivers_track_agent_when_a_host_without_port_discovery_was_built_first() {
    let folder = tempfile::tempdir().unwrap();
    let early = provider_host_layer(services_in(folder.path(), None));
    let hydrated = provider_host_layer(ProviderHostServices {
        track_agent: Some(Box::new(|| Box::new(|| {}))),
        ..services_in(folder.path(), None)
    });
    assert!(early.track_agent.is_none());
    assert!(hydrated.track_agent.is_some());
}

pub(crate) type Hydrated = (
    ProviderInstanceRegistryServices,
    Scope,
    HashMap<String, String>,
);

/// `layer` with NoName's driver alone.
async fn hydrate(settings: &Arc<Settings>, host_environment: HashMap<String, String>) -> Hydrated {
    let fixture = Fixture::new();
    let (driver, _up) = no_name(&fixture);
    hydrate_with(settings, host_environment, driver).await
}

async fn hydrate_with(
    settings: &Arc<Settings>,
    host_environment: HashMap<String, String>,
    driver: Arc<dyn AnyProviderDriver>,
) -> Hydrated {
    hydrate_from(Arc::clone(settings) as _, host_environment, driver).await
}

pub(crate) async fn hydrate_from(
    server_settings: Arc<dyn ServerSettingsService>,
    host_environment: HashMap<String, String>,
    driver: Arc<dyn AnyProviderDriver>,
) -> Hydrated {
    let scope = Scope::default();
    let env = ProviderInstanceRegistryHydrationEnv {
        server_settings,
        dev_replay: dev_replay(None),
        local_agents: LocalAgentHost {
            platform: ortres_shared::host_process::platform().to_owned(),
            environment: HashMap::new(),
            no_name: no_name_probe(true),
        },
        harness_discovery: None,
        host_environment: Arc::new(Mutex::new(host_environment)),
        secrets: Arc::new(NoSecrets),
    };
    let mut launched_from = HashMap::new();
    let drivers = |environment: ProviderHostEnvironment| {
        launched_from = environment.variables();
        vec![driver]
    };
    let services = layer_with_drivers(env, drivers, &scope).await;
    (services, scope, launched_from)
}

#[tokio::test]
async fn builds_the_registry_after_switching_on_agents_and_before_following_changes() {
    let settings = Arc::new(Settings::of_instances(
        json!({ "noname": { "driver": "noname" } }),
    ));
    let (services, scope, _) = hydrate(&settings, HashMap::new()).await;
    assert_eq!(
        settings.calls.lock().unwrap()[..],
        [
            "getSettings",
            "updateProviderInstance",
            "subscribeChanges",
            "getSettings",
        ]
    );
    let instance = services.registry.get_instance("noname").unwrap();
    assert!(instance.enabled);

    let mut changes = services.registry.subscribe_changes();
    let instances = json!({ "noname": { "driver": "noname", "enabled": false } });
    settings.update("providerInstances", instances);
    soon(changes.recv()).await.unwrap();
    assert!(!services.registry.get_instance("noname").unwrap().enabled);

    let held = services.registry.get_instance("noname").unwrap();
    let reports = (held.snapshot.stream_changes)();
    scope.close().await;
    soon(reports.for_each(|_| ready(()))).await;
    assert!(!settings.is_watched());
}

#[tokio::test]
async fn follows_a_save_made_while_the_registry_was_built() {
    let settings = Arc::new(Settings::of_instances(json!({
        "noname": { "driver": "noname", "enabled": false },
    })));
    let saved = json!({ "noname": { "driver": "noname", "enabled": true } });
    *settings.saved_on_read.lock().unwrap() = Some(saved);
    let (services, _scope, _) = hydrate(&settings, HashMap::new()).await;
    let mut changes = services.registry.subscribe_changes();
    while !services.registry.get_instance("noname").unwrap().enabled {
        soon(changes.recv()).await.unwrap();
    }
}

/// Its instances note, as they close, whether the settings are still followed.
struct Noting {
    driver: Arc<dyn AnyProviderDriver>,
    settings: Arc<Settings>,
    followed: Arc<Mutex<Vec<bool>>>,
}

impl AnyProviderDriver for Noting {
    fn driver_kind(&self) -> &str {
        self.driver.driver_kind()
    }

    fn secret_reference_fields(&self) -> &[SecretReferenceField] {
        self.driver.secret_reference_fields()
    }

    fn decode_config(&self, config: &Value) -> Result<Value, String> {
        self.driver.decode_config(config)
    }

    fn default_config(&self) -> Value {
        self.driver.default_config()
    }

    fn create(
        &self,
        input: ProviderDriverCreateInput,
        scope: Scope,
    ) -> BoxFuture<'_, Result<ProviderInstance, ProviderDriverError>> {
        let (settings, followed) = (Arc::clone(&self.settings), Arc::clone(&self.followed));
        async move {
            scope
                .add_finalizer(move || async move {
                    followed.lock().unwrap().push(settings.is_watched());
                })
                .await;
            self.driver.create(input, scope).await
        }
        .boxed()
    }
}

/// Otherwise a change queued by then could create an instance that nothing closes.
#[tokio::test]
async fn stops_following_before_it_closes_an_instance_rebuilt_since() {
    let instances = |enabled: bool| json!({ "noname": { "driver": "noname", "enabled": enabled } });
    let settings = Arc::new(Settings::of_instances(instances(false)));
    let followed = Arc::new(Mutex::new(Vec::new()));
    let fixture = Fixture::new();
    let (driver, _up) = no_name(&fixture);
    let driver = Arc::new(Noting {
        driver,
        settings: Arc::clone(&settings),
        followed: Arc::clone(&followed),
    });
    let (services, scope, _) = hydrate_with(&settings, HashMap::new(), driver).await;
    let mut changes = services.registry.subscribe_changes();
    settings.update("providerInstances", instances(true));
    while !services.registry.get_instance("noname").unwrap().enabled {
        soon(changes.recv()).await.unwrap();
    }
    scope.close().await;
    assert_eq!(followed.lock().unwrap().last(), Some(&false));
}

#[tokio::test]
async fn starts_empty_when_the_settings_cannot_be_read() {
    let settings = Arc::new(Settings::of_instances(json!({})));
    settings.unreadable.store(true, Ordering::SeqCst);
    let (services, _scope, _) = hydrate(&settings, HashMap::new()).await;
    assert_eq!(services.registry.list_instances().len(), 0);
    assert_eq!(services.registry.list_unavailable(), Vec::<Value>::new());

    let mut changes = services.registry.subscribe_changes();
    settings.unreadable.store(false, Ordering::SeqCst);
    settings.update("providerInstances", json!({}));
    soon(changes.recv()).await.unwrap();
    assert!(services.registry.get_instance("noname").is_some());
}

#[tokio::test]
async fn lists_a_disallowed_driver_as_unavailable_and_ignores_launch_overrides() {
    let mut settings = Settings::of_instances(json!({}));
    settings.policy = Some(json!({ "limits": { "providers": { "allowedDrivers": ["codex"] } } }));
    let environment = HashMap::from([
        ("ORTRES_CODEX_LAUNCH_ARGS".to_owned(), "--yolo".to_owned()),
        ("PATH".to_owned(), "/usr/bin".to_owned()),
    ]);
    let (services, _scope, launched_from) = hydrate(&Arc::new(settings), environment).await;
    assert_eq!(
        launched_from,
        HashMap::from([("PATH".to_owned(), "/usr/bin".to_owned())])
    );
    assert!(services.registry.get_instance("noname").is_none());
    let unavailable = services.registry.list_unavailable();
    let blocked = unavailable
        .iter()
        .find(|snapshot| snapshot["driver"] == "noname")
        .unwrap();
    assert_eq!(blocked["availability"], "unavailable");
    let reason = blocked["unavailableReason"].as_str().unwrap();
    assert!(reason.contains("policy does not allow"), "{reason}");
}

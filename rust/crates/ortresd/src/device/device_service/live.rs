//! The one device service of this server. Its sessions cost money and its leases hold devices, so
//! Node runs none beside it: Node's `DeviceService` passes every call here
//! (`apps/server/src/ortresd/OrtresdDevices.ts`) and keeps the settings and the secret providers.
//!
//! It starts with the settings Node sends first (`internal.devices.settings`) and ends with this
//! process. What a lost process left running is in the ledgers under the state directory, which the
//! next one's hosts read back.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use futures::future::{BoxFuture, FutureExt as _, ready};
use futures::stream::{BoxStream, StreamExt as _};
use ortres_shared::host_process;
use ortres_shared::node_runtime::HostProcess;
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, watch};

use super::closing::DeviceServiceWithHosts;
use super::make::{DeviceServiceServices, LiveDeviceService, make};
use super::ready::locked;
use super::{BoxError, DeviceError, GetSettings, UpdateSettings, text};
use crate::device::device_host::DeviceHost;
use crate::device::local_device_host::scope::{
    self, LocalDeviceHostOptions, SystemClock, release_agent_device_session, wait_for_http_ready,
};
use crate::device_eas_account::fetch;
use crate::device_simlock_identity::gateway_http;
use crate::device_test_host::DeviceTestHost;
use crate::node_calls::{NodeCallError, NodeCalls};
use crate::process::node_child_process_spawner::NodeChildProcessSpawner;
use crate::process_runner;
use crate::server_ownership::{
    AcquireServerOwnershipError, HeldOwnershipLock, hold_server_ownership_lock,
};
use crate::server_secret_resolver::{
    self, SecretProviderDriver, SecretProviderSettings, SecretResolver,
};

/// Node's requests (`apps/server/src/ortresd/OrtresdDevices.ts`).
pub const UPDATE_SETTINGS: &str = "deviceSettingsUpdate";
pub const READ_SECRETS: &str = "deviceSecrets";
/// Under the 40 seconds Node gives a handler.
const NODE_TIMEOUT: Duration = Duration::from_secs(35);
/// How often a request that did not reach Node is sent again.
const RESEND: Duration = Duration::from_millis(250);
/// How long a call waits for the settings that start the service.
const START_WAIT: Duration = Duration::from_secs(30);

const NOT_STARTED: &str = "Device support has not started. Try again.";
const STOPPED: &str = "Device support has stopped";
/// As a Node without ortresd says it.
const STILL_ENDING: &str = "Another Ortres server is still ending its devices. Try again shortly.";

pub static DEVICES: OnceLock<Arc<Devices>> = OnceLock::new();

/// What Node says of itself, which this process cannot know.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeProcess {
    /// `ServerConfig.baseDir`.
    pub base_dir: String,
    /// `HostProcess.ExecutablePath`: Node, or a program that runs as Node.
    pub executable_path: String,
    /// `HostProcess.IsExecutable`.
    pub is_executable: bool,
    /// This executable, where it runs the agent-device launchers in place of Node.
    pub own_launcher: Option<String>,
}

/// What the service is made with.
pub struct Start {
    pub node: NodeProcess,
    pub get_settings: GetSettings,
    pub update_settings: UpdateSettings,
    pub settings_changes: BoxStream<'static, Value>,
    pub secrets: Arc<SecretResolver>,
}

/// A started service and the host of this machine, which the service does not end.
pub struct Started {
    pub live: LiveDeviceService,
    pub local_host: DeviceHost,
}

impl Started {
    async fn close(&self) {
        self.live.close().await;
        (self.local_host.stop)().await;
    }
}

pub type StartService =
    Arc<dyn Fn(Start) -> BoxFuture<'static, Result<Started, BoxError>> + Send + Sync>;

#[derive(Clone, Default)]
enum Stage {
    #[default]
    Waiting,
    /// Why. The next use tries again, and so does Node.
    Failed(String),
    Started(Arc<Started>),
    Closed,
}

/// The device settings as Node last sent them.
#[derive(Default)]
struct Settings {
    revision: Option<u64>,
    value: Value,
    changes: Option<mpsc::UnboundedSender<Value>>,
}

impl Settings {
    /// Takes `answer`, `{ revision, settings }`, unless a later one is here already: Node's
    /// answers and its notices of changes can overtake each other.
    fn take(&mut self, answer: &Value) -> Option<()> {
        let revision = answer.get("revision")?.as_u64()?;
        let settings = answer.get("settings").filter(|value| value.is_object())?;
        if self.revision.is_some_and(|latest| latest >= revision) {
            return Some(());
        }
        self.revision = Some(revision);
        self.value = settings.clone();
        if let Some(changes) = &self.changes {
            // Nobody listens once the service has closed.
            let _ = changes.send(settings.clone());
        }
        Some(())
    }
}

pub struct Devices {
    node: Arc<NodeCalls>,
    state_dir: PathBuf,
    start: StartService,
    /// What Node sent last of itself and its environment.
    launch: Mutex<Option<(NodeProcess, Map<String, Value>)>>,
    settings: Arc<Mutex<Settings>>,
    /// Held while the service starts and while it closes.
    changing: tokio::sync::Mutex<()>,
    stage: watch::Sender<Stage>,
    closing: watch::Sender<bool>,
    /// From before the service starts until its sessions have ended.
    owned: Mutex<Option<HeldOwnershipLock>>,
}

fn settings_error(message: &str) -> Value {
    json!({ "name": "ServerSettingsError", "message": message })
}

fn process_of(payload: &Value) -> Option<NodeProcess> {
    let process = payload.get("process")?;
    Some(NodeProcess {
        base_dir: text(payload, "baseDir")?.to_owned(),
        executable_path: text(process, "executablePath")?.to_owned(),
        is_executable: process.get("isExecutable")?.as_bool()?,
        own_launcher: text(process, "ownLauncher").map(str::to_owned),
    })
}

impl Devices {
    pub fn new(node: Arc<NodeCalls>, state_dir: PathBuf, start: StartService) -> Self {
        Self {
            node,
            state_dir,
            start,
            launch: Mutex::default(),
            settings: Arc::default(),
            changing: tokio::sync::Mutex::default(),
            stage: watch::Sender::default(),
            closing: watch::Sender::new(false),
            owned: Mutex::default(),
        }
    }

    /// The service over this machine and its network.
    pub fn production(node: Arc<NodeCalls>, state_dir: PathBuf, home: String) -> Self {
        let hosts_dir = state_dir.clone();
        let start: StartService = Arc::new(move |start| {
            let (state_dir, home) = (hosts_dir.clone(), home.clone());
            async move {
                let services = production_services(start, state_dir, home);
                let local_host = services.local_host.clone();
                let live = make(services).await?;
                Ok(Started { live, local_host })
            }
            .boxed()
        });
        Self::new(node, state_dir, start)
    }

    /// `internal.devices.settings`: the settings now and Node's environment, sent once Node is up
    /// and after each change. The first starts the service, and fails as starting it does.
    pub async fn receive_settings(self: &Arc<Self>, payload: &Value) -> Result<(), String> {
        let invalid = || "Invalid device settings".to_owned();
        let process = process_of(payload).ok_or_else(invalid)?;
        let environment = payload.get("environment").and_then(Value::as_object);
        let environment = environment.ok_or_else(invalid)?.clone();
        locked(&self.settings).take(payload).ok_or_else(invalid)?;
        *locked(&self.launch) = Some((process, environment));
        self.start().await
    }

    /// Starts the service unless it runs, in a task of its own: hosts read back paid sessions while
    /// they start, and the request that asked can end before they have.
    async fn start(self: &Arc<Self>) -> Result<(), String> {
        let devices = Arc::clone(self);
        let starting = tokio::spawn(async move {
            let _changing = devices.changing.lock().await;
            match &*devices.stage.borrow() {
                Stage::Waiting | Stage::Failed(_) => {}
                Stage::Started(_) => return Ok(()),
                Stage::Closed => return Err(STOPPED.to_owned()),
            }
            let started = devices.launch().await;
            let (stage, result) = match started {
                Ok(started) => (Stage::Started(Arc::new(started)), Ok(())),
                Err(reason) => {
                    tracing::warn!(reason, "device support did not start");
                    (Stage::Failed(reason.clone()), Err(reason))
                }
            };
            devices.stage.send_replace(stage);
            result
        });
        starting.await.map_err(|error| error.to_string())?
    }

    async fn launch(&self) -> Result<Started, String> {
        let launch = locked(&self.launch).clone();
        let (node, environment) = launch.ok_or_else(|| NOT_STARTED.to_owned())?;
        let owned = own_devices(&self.state_dir).await?;
        // Without it the service can miss the Node, npm and SDKs that Node found.
        host_process::repaired_environment().replace(environment.into_iter().filter_map(
            |(name, value)| {
                let value = value.as_str()?.to_owned();
                Some((name, value))
            },
        ));
        let (changes, changed) = mpsc::unbounded_channel();
        locked(&self.settings).changes = Some(changes);
        let changed = futures::stream::unfold(changed, |mut changed| async move {
            Some((changed.recv().await?, changed))
        });
        let started = (self.start)(Start {
            node,
            get_settings: self.get_settings(),
            update_settings: self.update_settings(),
            settings_changes: changed.boxed(),
            secrets: Arc::new(self.secrets()),
        });
        let started = started.await.map_err(|error| error.to_string())?;
        *locked(&self.owned) = Some(owned);
        Ok(started)
    }

    fn get_settings(&self) -> GetSettings {
        let settings = Arc::clone(&self.settings);
        Arc::new(move || ready(Ok(locked(&settings).value.clone())).boxed())
    }

    fn update_settings(&self) -> UpdateSettings {
        let (node, settings) = (Arc::clone(&self.node), Arc::clone(&self.settings));
        let closing = self.closing.subscribe();
        Arc::new(move |patch| {
            let closing = closing.clone();
            let (node, settings) = (Arc::clone(&node), Arc::clone(&settings));
            async move {
                let answer = ask(&node, closing, UPDATE_SETTINGS, patch).await;
                let answer =
                    answer.map_err(|_| settings_error("The server did not save the settings."))?;
                let taken = locked(&settings).take(&answer);
                taken.ok_or_else(|| settings_error("The saved settings could not be read."))
            }
            .boxed()
        })
    }

    fn secrets(&self) -> SecretResolver {
        let settings = Arc::clone(&self.settings);
        node_secrets(
            Arc::clone(&self.node),
            self.closing.subscribe(),
            move || locked(&settings).value["secretProviders"].clone(),
        )
    }

    /// The service, once it has started.
    pub fn current(&self) -> Option<DeviceServiceWithHosts> {
        match &*self.stage.borrow() {
            Stage::Started(started) => Some(started.live.service().clone()),
            Stage::Waiting | Stage::Failed(_) | Stage::Closed => None,
        }
    }

    /// The service. Waits a while for the settings that start it, and tries again when its last
    /// start failed.
    pub async fn started(self: &Arc<Self>) -> Result<DeviceServiceWithHosts, DeviceError> {
        let mut stage = self.stage.subscribe();
        let decided = stage.wait_for(|stage| !matches!(stage, Stage::Waiting));
        if tokio::time::timeout(START_WAIT, decided).await.is_err() {
            tracing::warn!("device support has not started in time");
        }
        let has_failed = matches!(&*self.stage.borrow(), Stage::Failed(_));
        if has_failed {
            // `reason` says why it failed again.
            let _ = self.start().await;
        }
        self.current().ok_or_else(|| {
            let label = Some(scope::LOCAL_DEVICE_HOST_LABEL);
            let reason = self.reason();
            DeviceError::host_unavailable(scope::LOCAL_DEVICE_HOST_ID, label, &reason, None)
        })
    }

    /// The service, however long it takes to start. `None` once it has closed.
    pub async fn when_started(&self) -> Option<DeviceServiceWithHosts> {
        let mut stage = self.stage.subscribe();
        let decided = |stage: &Stage| matches!(stage, Stage::Started(_) | Stage::Closed);
        let _ = stage.wait_for(decided).await;
        self.current()
    }

    /// Why there is no service.
    pub fn reason(&self) -> String {
        match &*self.stage.borrow() {
            Stage::Failed(reason) => reason.clone(),
            Stage::Closed => STOPPED.to_owned(),
            Stage::Waiting | Stage::Started(_) => NOT_STARTED.to_owned(),
        }
    }

    pub fn is_enabled(&self) -> bool {
        locked(&self.settings).value["enableDeviceSupport"] == true
    }

    /// The `DeviceServiceState` while there is no service.
    pub fn unavailable_state(&self) -> Value {
        let is_enabled = self.is_enabled();
        let reason = self.reason();
        let settings = locked(&self.settings);
        let is_on = |setting: &str| settings.value[setting] == true;
        let mut state = json!({
            "supportsHostRetry": true,
            "supportsToolUpdate": true,
            "supportsToolInspection": true,
            "supportsEasHosts": true,
            "supportsSimlockHosts": true,
            "hosts": [{
                "id": scope::LOCAL_DEVICE_HOST_ID,
                "label": scope::LOCAL_DEVICE_HOST_LABEL,
                "kind": "local",
                "platforms": [],
                "hubInstalled": false,
                "agentDeviceInstalled": false,
            }],
            "hostStatus": "disabled",
            "hostStatuses": {},
            "devices": [],
            "sessions": [],
            "onboardingCompleted": is_on("deviceOnboardingCompleted"),
            "agentAccessEnabled": is_on("enableAgentDeviceAccess"),
            "hubBasePath": super::DEVICE_HUB_ROUTE_PREFIX,
            "revision": 0,
        });
        if is_enabled {
            let status = json!({ "status": "failed", "detail": reason });
            state["hostStatus"] = json!("failed");
            state["hostStatusDetail"] = json!(reason);
            state["hostStatuses"][scope::LOCAL_DEVICE_HOST_ID] = status;
        }
        state
    }

    /// Ends every session and lease of this service, which does not start again.
    pub async fn close(&self) {
        self.closing.send_replace(true);
        let _changing = self.changing.lock().await;
        if let Stage::Started(started) = self.stage.send_replace(Stage::Closed) {
            started.close().await;
        }
        locked(&self.owned).take();
    }
}

/// Takes the devices of `state_dir`, unless another process has them. Node's lock on that folder ends
/// with Node, while its ortresd can still be ending sessions and writing their ledgers; this one
/// lasts until they have ended. A Node without ortresd takes the same (`OrtresdDevices.layerHere`).
async fn own_devices(state_dir: &Path) -> Result<HeldOwnershipLock, String> {
    let path = state_dir.join("device").join("server-runtime.json");
    let held = tokio::task::spawn_blocking(move || hold_server_ownership_lock(&path));
    let held = held.await.map_err(|error| error.to_string())?;
    held.map_err(|error| match error {
        AcquireServerOwnershipError::AlreadyRunning(_) => STILL_ENDING.to_owned(),
        error => error.to_string(),
    })
}

/// Asks Node, which can start this service just before it subscribes to these requests. Both can be
/// asked twice. Gives up once `closing`: Node is gone by then, and what waits for a credential would
/// hold up the end of paid sessions, which their hosts stop with the one they have.
async fn ask(
    node: &NodeCalls,
    mut closing: watch::Receiver<bool>,
    tag: &str,
    payload: Value,
) -> Result<Value, NodeCallError> {
    let asking = async {
        loop {
            match node.call(tag, payload.clone(), NODE_TIMEOUT).await {
                Err(
                    NodeCallError::NotConnected | NodeCallError::Busy | NodeCallError::Disconnected,
                ) => tokio::time::sleep(RESEND).await,
                answer => return answer,
            }
        }
    };
    tokio::select! {
        biased;
        _ = closing.wait_for(|closing| *closing) => Err(NodeCallError::Disconnected),
        answer = tokio::time::timeout(NODE_TIMEOUT, asking) => {
            answer.unwrap_or(Err(NodeCallError::TimedOut))
        }
    }
}

/// Node's own resolver, whose cache only Node knows when to drop. `providers` are the
/// `secretProviders` of the settings, of which only the labels are read.
pub(crate) fn node_secrets(
    node: Arc<NodeCalls>,
    closing: watch::Receiver<bool>,
    providers: impl Fn() -> Value + Send + Sync + 'static,
) -> SecretResolver {
    let driver: Arc<dyn SecretProviderDriver> = Arc::new(NodeSecrets { node, closing });
    let reads = AtomicU64::new(0);
    server_secret_resolver::make(vec![driver], move || {
        // A provider that changes on every read is never answered from the cache here.
        let read = reads.fetch_add(1, Ordering::Relaxed);
        let providers = providers();
        let providers = providers.as_object().into_iter().flatten();
        let provider = |(id, provider): (&String, &Value)| {
            let provider = SecretProviderSettings {
                kind: NodeSecrets::KIND.to_owned(),
                label: text(provider, "label").unwrap_or_default().to_owned(),
                config: json!({ "provider": id, "read": read }),
            };
            (id.clone(), provider)
        };
        providers.map(provider).collect::<HashMap<_, _>>()
    })
}

/// Reads references through Node.
struct NodeSecrets {
    node: Arc<NodeCalls>,
    closing: watch::Receiver<bool>,
}

impl NodeSecrets {
    const KIND: &str = "node";
}

impl SecretProviderDriver for NodeSecrets {
    fn kind(&self) -> &str {
        Self::KIND
    }

    fn decode_config(&self, config: &Value) -> Option<Value> {
        Some(config.clone())
    }

    /// Node checks it.
    fn is_reference(&self, _reference: &str) -> bool {
        true
    }

    fn read<'a>(
        &'a self,
        config: &'a Value,
        references: &'a [String],
    ) -> BoxFuture<'a, Vec<Option<String>>> {
        let provider = &config["provider"];
        let wanted = references.iter();
        let wanted: Vec<Value> = wanted
            .map(|reference| json!({ "provider": provider, "reference": reference }))
            .collect();
        async move {
            let answer = ask(
                &self.node,
                self.closing.clone(),
                READ_SECRETS,
                json!(wanted),
            )
            .await;
            let values = answer.ok().and_then(|answer| match answer {
                Value::Array(values) if values.len() == references.len() => Some(values),
                _ => None,
            });
            let Some(values) = values else {
                return vec![None; references.len()];
            };
            let values = values.into_iter();
            values
                .map(|value| value.as_str().map(str::to_owned))
                .collect()
        }
        .boxed()
    }
}

fn environment() -> HashMap<String, String> {
    let variables = host_process::environment().into_iter();
    variables
        .filter_map(|(name, value)| Some((name, value?)))
        .collect()
}

fn production_services(start: Start, state_dir: PathBuf, home: String) -> DeviceServiceServices {
    let platform = host_process::platform();
    let spawner = Arc::new(NodeChildProcessSpawner::default());
    let runner = process_runner::make(spawner.clone(), platform, environment(), None);
    let runner = Arc::new(runner);
    let NodeProcess {
        base_dir,
        executable_path,
        is_executable,
        own_launcher,
    } = start.node;
    let http = gateway_http(fetch());
    let clock = Arc::new(SystemClock);
    let local_host = scope::make(LocalDeviceHostOptions {
        base_dir: base_dir.clone(),
        state_dir: state_dir.to_string_lossy().into_owned(),
        working_directory: host_process::working_directory(),
        platform: platform.to_owned(),
        user_id: host_process::user_id(),
        executable_path: executable_path.clone(),
        is_executable,
        is_without_node: own_launcher.is_some(),
        environment: Arc::new(environment),
        spawner,
        runner: Arc::clone(&runner),
        http: Arc::clone(&http),
        wait_for_http_ready: wait_for_http_ready(),
        release_agent_device_session: release_agent_device_session(),
        clock: clock.clone(),
    });
    DeviceServiceServices {
        local_host,
        base_dir,
        process: HostProcess {
            executable_path,
            is_executable,
            arguments: Vec::new(),
            platform: platform.to_owned(),
            environment: environment(),
        },
        own_launcher,
        home,
        runner,
        get_settings: start.get_settings,
        update_settings: start.update_settings,
        settings_changes: start.settings_changes,
        secrets: start.secrets,
        ssh: DeviceTestHost::new(&state_dir),
        state_dir,
        http,
        expo_http: fetch(),
        wait_for_http_ready: wait_for_http_ready(),
        release_agent_device_session: release_agent_device_session(),
        clock,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "live_tests.rs"]
pub(super) mod tests;

#![allow(dead_code)]

//! Port of `apps/server/src/inference/LocalEngineManager.ts`: local inference engines that outlive
//! a request, with their logs. The running engines live here in memory, so ortresd answers all
//! `localEngines.*` methods or none. Statuses, models and launch configurations are the JSON of
//! their contracts.

mod command;
mod control;
mod inspect;
mod left_behind;
pub mod rpc;
pub mod settings;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use futures::FutureExt;
use futures::future::{BoxFuture, Shared};
use ortres_provider::node_child_process::ChildScope;
use ortres_shared::keyed_lock::{self, KeyedLock};
use serde_json::{Map, Value, json};

use crate::local_engine_adapters::{LOCAL_ENGINE_ADAPTERS, LocalEngineAdapter};
use crate::resource_monitor::host_resources::{NodeOs, node_os};
use command::{HttpSend, RunCommand, extra_search_dirs, http_send, run_command_async};
use settings::{LocalEngineSettings, RegisteredServer};

const MAX_LOG_LINES: usize = 200;
const PROBE_TIMEOUT: Duration = Duration::from_millis(1200);
const CMD_TIMEOUT: Duration = Duration::from_millis(8_000);
const UPDATE_TIMEOUT: Duration = Duration::from_millis(180_000);
const MODEL_OP_TIMEOUT: Duration = Duration::from_millis(300_000);
/// Long enough for a server to bind, or to end on bad flags.
const START_GRACE: Duration = Duration::from_millis(600);
const STOP_GRACE: Duration = Duration::from_millis(3000);
const CONFIG_FILE_NAME: &str = "local-engines.json";
/// Only ortresd's: Node ends its engines before it goes.
const PROCESSES_FILE_NAME: &str = "local-engine-processes.json";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalEngineError {
    pub message: String,
    pub kind: &'static str,
}

impl LocalEngineError {
    fn new(adapter: &LocalEngineAdapter, message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind: adapter.kind,
        }
    }

    /// As the RPC encodes it.
    pub fn to_wire(&self) -> Value {
        json!({ "_tag": "LocalEngineError", "message": self.message, "kind": self.kind })
    }
}

pub struct LocalEngineManagerServices {
    pub state_dir: PathBuf,
    /// Node's `os.homedir()`.
    pub home_directory: String,
    pub settings: Arc<dyn LocalEngineSettings>,
}

/// The machine the engines run on.
struct Host {
    platform: &'static str,
    arch: &'static str,
    home: String,
    /// `extraSearchDirs`.
    extra_search_dirs: Vec<String>,
    /// `os.cpus()[0].model`, read once.
    cpu_model: OnceLock<Option<String>>,
    os: Arc<dyn NodeOs>,
}

/// What an engine process printed, and how it ended.
#[derive(Default)]
struct ProcessLog {
    lines: Vec<String>,
    last_error: Option<String>,
    exit_code: Option<i32>,
}

/// `ManagedProcess`.
struct ManagedProcess {
    scope: ChildScope,
    pid: u32,
    log: Arc<Mutex<ProcessLog>>,
    /// `child.killed`.
    killed: AtomicBool,
}

impl ManagedProcess {
    fn is_alive(&self) -> bool {
        !self.killed.load(Ordering::SeqCst) && locked(&self.log).exit_code.is_none()
    }

    /// SIGTERM, then SIGKILL after `STOP_GRACE`; returns once the engine ended.
    async fn stop(&self) {
        if self.scope.is_running() {
            self.killed.store(true, Ordering::SeqCst);
            self.scope.kill(Some(STOP_GRACE)).await;
        }
    }
}

type Work = BoxFuture<'static, Result<Value, LocalEngineError>>;
type SharedWork = Shared<Work>;

struct Ended(Arc<LocalEngineManager>, String);

impl Drop for Ended {
    fn drop(&mut self) {
        locked(&self.0.running).remove(&self.1);
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub struct LocalEngineManager {
    adapters: Vec<LocalEngineAdapter>,
    host: Host,
    config_path: PathBuf,
    settings: Arc<dyn LocalEngineSettings>,
    http: HttpSend,
    run_command: RunCommand,
    start_grace: Duration,
    managed: Mutex<HashMap<&'static str, Arc<ManagedProcess>>>,
    /// Held by a start, stop or restart, by engine. `close` does not wait for it.
    controls: KeyedLock<&'static str>,
    /// Changed and read only under the lock of `managed`.
    closed: AtomicBool,
    processes_path: PathBuf,
    /// The updates and model changes under way, by what they do.
    running: Mutex<HashMap<String, SharedWork>>,
    version_cache: Mutex<HashMap<String, Option<String>>>,
    saved_configs: Mutex<Map<String, Value>>,
}

/// This server's one manager. Every way out of `main` ends its engines.
pub static LOCAL_ENGINES: OnceLock<Arc<LocalEngineManager>> = OnceLock::new();

/// `layer`. Its finalizer is `close`.
pub fn layer(services: LocalEngineManagerServices) -> Arc<LocalEngineManager> {
    let host = Host {
        platform: ortres_shared::host_process::platform(),
        arch: ortres_shared::host_process::architecture(),
        extra_search_dirs: extra_search_dirs(&services.home_directory),
        home: services.home_directory,
        cpu_model: OnceLock::new(),
        os: node_os(),
    };
    Arc::new(LocalEngineManager::make(
        &services.state_dir,
        host,
        services.settings,
        http_send(),
        run_command_async(),
    ))
}

/// `loadSavedConfigsFromDisk`.
fn load_saved_configs_from_disk(config_path: &Path) -> Map<String, Value> {
    let configs = std::fs::read(config_path).ok();
    let configs = configs.map(|configs| String::from_utf8_lossy(&configs).into_owned());
    match configs.and_then(|configs| ortres_shared::js_json::parse(&configs)) {
        Some(Value::Object(configs)) => configs,
        _ => Map::new(),
    }
}

impl LocalEngineManager {
    fn make(
        state_dir: &Path,
        host: Host,
        settings: Arc<dyn LocalEngineSettings>,
        http: HttpSend,
        run_command: RunCommand,
    ) -> Self {
        let config_path = state_dir.join(CONFIG_FILE_NAME);
        let saved_configs = load_saved_configs_from_disk(&config_path);
        Self {
            adapters: LOCAL_ENGINE_ADAPTERS.clone(),
            host,
            config_path,
            settings,
            http,
            run_command,
            start_grace: START_GRACE,
            managed: Mutex::default(),
            controls: keyed_lock::make(),
            closed: AtomicBool::new(false),
            processes_path: state_dir.join(PROCESSES_FILE_NAME),
            running: Mutex::default(),
            version_cache: Mutex::default(),
            saved_configs: Mutex::new(saved_configs),
        }
    }

    /// The answer of `work`, or of the same work when it is still under way: a client whose
    /// connection dropped asks again.
    fn join(self: &Arc<Self>, key: String, work: Work) -> SharedWork {
        let mut running = locked(&self.running);
        if let Some(running) = running.get(&key) {
            return running.clone();
        }
        let ended = Ended(Arc::clone(self), key.clone());
        let work = async move {
            let _ended = ended;
            work.await
        };
        let work = work.boxed().shared();
        running.insert(key, work.clone());
        work
    }

    /// Ends the engines this server started, as the layer's finalizer does at shutdown, and
    /// refuses to start another.
    pub async fn close(&self) {
        let managed = {
            let mut managed = locked(&self.managed);
            self.closed.store(true, Ordering::SeqCst);
            std::mem::take(&mut *managed)
        };
        let stopped = managed.iter().map(|(kind, process)| async move {
            process.stop().await;
            left_behind::forget(&self.processes_path, kind, process.pid);
        });
        futures::future::join_all(stopped).await;
    }

    fn adapter(&self, kind: &str) -> &LocalEngineAdapter {
        (self.adapters.iter())
            .find(|adapter| adapter.kind == kind)
            .unwrap_or(&self.adapters[0])
    }

    /// Puts `launch_config` over what is saved for the engine and writes every configuration. A
    /// failed write keeps them in memory.
    fn save(&self, kind: &str, launch_config: &Map<String, Value>) {
        let mut configs = locked(&self.saved_configs);
        let mut merged = match configs.get(kind) {
            Some(Value::Object(saved)) => saved.clone(),
            _ => Map::new(),
        };
        merged.extend(launch_config.clone());
        configs.insert(kind.to_owned(), Value::Object(merged));
        let encoded = ortres_shared::js_json::stringify(&Value::Object(configs.clone()));
        let Ok(encoded) = encoded else { return };
        if let Some(directory) = self.config_path.parent() {
            let _ = std::fs::create_dir_all(directory);
        }
        let _ = std::fs::write(&self.config_path, encoded);
    }

    fn launch_config(&self, adapter: &LocalEngineAdapter) -> Value {
        let configs = locked(&self.saved_configs);
        match configs.get(adapter.kind) {
            None | Some(Value::Null) => json!({
                "port": adapter.default_port,
                "host": "127.0.0.1",
                "autoRegister": true,
            }),
            Some(config) => config.clone(),
        }
    }
}

/// The registered server at `base_url`.
fn server_at<'a>(servers: &'a [RegisteredServer], base_url: &str) -> Option<&'a RegisteredServer> {
    let normalized_base = base_url.trim_end_matches('/');
    (servers.iter()).find(|server| server.base_url.trim_end_matches('/') == normalized_base)
}

#[cfg(test)]
#[path = "manager_tests.rs"]
mod manager_tests;

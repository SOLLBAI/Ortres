#![cfg(test)]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! `driver.test.ts` helpers of the fx, Kiro and NoName drivers.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use futures::{FutureExt, StreamExt};
use ortres_shared::node_runtime::SelfInvocation;
use serde_json::json;

use super::server_driver::ProviderDriverCreateInput;
use super::server_driver_snapshot::DriverSnapshotServices;
use super::server_maintenance_resolver::is_win_get_claude_command_path::{
    BoxFuture as MaintenanceFuture, ProbeOutput, ResolverServices,
};
use super::server_maintenance_resolver::make_cached_provider_maintenance_resolution::RegistryClient;
use super::server_provider_latest_versions::ProviderLatestVersions;
use super::server_snapshot_probe::ProbeCommands;
use crate::provider_acp::server_adapter::acp_driver_services::AcpDriverServices;
use crate::provider_acp::server_adapter::acp_wire_test_support::WireServices;
use crate::server_status::{CommandResult, SpawnAndCollectFn};

pub const CHECKED_AT: &str = "2026-01-01T00:00:00.000Z";

/// One `spawnAndCollect` call.
#[derive(Debug, Clone, PartialEq)]
pub struct Launch {
    pub command: String,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    pub cwd: Option<String>,
}

pub type Launches = Arc<Mutex<Vec<Launch>>>;

pub fn recorded(launches: &Launches) -> Vec<Launch> {
    launches
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// Records each spawned command and answers it with `answer`'s stdout and exit code.
pub fn recording_spawner(
    answer: impl Fn(&Launch) -> (String, i64) + Send + Sync + 'static,
) -> (SpawnAndCollectFn, Launches) {
    let launches = Launches::default();
    let record = Arc::clone(&launches);
    let spawn: SpawnAndCollectFn = Arc::new(move |command, args, env, cwd| {
        let launch = Launch {
            command,
            args,
            env,
            cwd,
        };
        let (stdout, code) = answer(&launch);
        record
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(launch);
        Box::pin(std::future::ready(Ok(CommandResult {
            stdout,
            stderr: String::new(),
            code,
        })))
    });
    (spawn, launches)
}

struct NoRequests;

impl RegistryClient for NoRequests {
    fn get(
        &self,
        url: String,
        _accept: &'static str,
    ) -> MaintenanceFuture<Result<(u16, String), String>> {
        panic!("Unexpected HTTP request to {url}")
    }
}

/// A Linux machine on which no command is installed.
struct EmptyMachine;

impl ResolverServices for EmptyMachine {
    fn host_platform(&self) -> String {
        "linux".to_owned()
    }

    fn host_environment(&self) -> HashMap<String, String> {
        HashMap::new()
    }

    fn resolve_command_path(
        &self,
        _command: &str,
        _env: &HashMap<String, String>,
    ) -> Option<String> {
        None
    }

    fn exists(&self, _path: &str) -> bool {
        false
    }

    fn file_size(&self, _path: &str) -> Option<u64> {
        None
    }

    fn read_file_string(&self, _path: &str) -> Option<String> {
        None
    }

    fn real_path(&self, _path: &str) -> Option<String> {
        None
    }

    fn spawn(
        &self,
        command: &str,
        _args: &[String],
        _env: &HashMap<String, String>,
    ) -> MaintenanceFuture<Result<ProbeOutput, String>> {
        panic!("Unexpected maintenance command {command}")
    }
}

/// `TestProviderHost.layer({ runBackgroundWork: false })` with no HTTP.
pub fn snapshot_services(spawn_and_collect: SpawnAndCollectFn) -> DriverSnapshotServices {
    DriverSnapshotServices {
        get_settings: Arc::new(|| Ok(json!({}))),
        subscribe_settings: Arc::new(|| Ok(futures::stream::pending().boxed())),
        should_run_background_work: Arc::new(|_| false),
        await_server_ready: None,
        log_error: Arc::new(|error| panic!("{error}")),
        commands: ProbeCommands {
            spawn_and_collect,
            sleep: Arc::new(|_| std::future::pending().boxed()),
        },
        http_client: Arc::new(NoRequests),
        latest_versions: Arc::new(ProviderLatestVersions::new()),
        maintenance: Arc::new(EmptyMachine),
        kernel_release: "6.0.0".to_owned(),
        now_iso: Arc::new(|| CHECKED_AT.to_owned()),
    }
}

/// `HostProcess` with `home`, and no agent to launch.
pub fn acp_services(home: &str) -> AcpDriverServices {
    AcpDriverServices {
        adapter: WireServices::make().services,
        session_runtime: Arc::new(|_| panic!("no session is opened")),
        native_events: None,
        self_invocation: SelfInvocation {
            command: "t3".to_owned(),
            entrypoint: None,
        },
        host_environment: HashMap::from([("PATH".to_owned(), "/usr/bin".to_owned())]),
        home: home.to_owned(),
        platform: ortres_shared::host_process::platform().to_owned(),
    }
}

/// `path.join(home, ...parts)`.
pub fn joined(home: &str, parts: &[&str]) -> String {
    let joined = parts
        .iter()
        .fold(Path::new(home).to_path_buf(), |path, part| path.join(part));
    let joined = joined.to_string_lossy().into_owned();
    if cfg!(windows) {
        joined.replace('/', "\\")
    } else {
        joined
    }
}

pub fn create_input<Config>(
    instance_id: &str,
    config: Config,
) -> ProviderDriverCreateInput<Config> {
    ProviderDriverCreateInput {
        instance_id: instance_id.to_owned(),
        display_name: None,
        accent_color: None,
        environment: Vec::new(),
        enabled: true,
        config,
        inference_server_id: None,
    }
}

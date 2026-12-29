//! What the tunnel's runtime runs on in the server: real processes, the installed cloudflared, and
//! the log. `ManagedEndpointRuntime.ts` gets these from its layers.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use futures::future::{BoxFuture, FutureExt as _, Shared};
use futures::stream::{self, BoxStream, StreamExt as _};
use ortres_shared::relay_client::{
    AvailableRelayClient, InstallServices, RelayClient as Cloudflared, RelayClientEnvironment,
    RelayClientInstallError, RelayClientInstallErrorReason, RelayClientShape as _,
    RelayClientStatus,
};
use reqwest::Method;
use serde_json::Value;
use tokio::sync::watch;

use super::managed_endpoint_runtime::{
    ChildProcessHandle, ChildProcessSpawner, CloudManagedEndpointRuntime,
    CloudManagedEndpointRuntimeDependencies, ConnectorCommand, HttpGet, LogLevel, Logger,
    RelayClient, make,
};
use super::relay_client_rpc::{client, download, node_environment};
use super::relay_response::read_body;
use crate::auth_server_secret_store::ServerSecretStore;
use crate::forge::source_control_github::server_git_hub_rest::HttpRequest;
use crate::process::node_child_process_spawner::{NodeChildProcessSpawner, StdioOption};
use crate::process_runner;

/// How long cloudflared may take to end its connections before it is killed.
const FORCE_KILL_AFTER_MS: u64 = 5_000;

type Exit = Shared<BoxFuture<'static, Result<i32, String>>>;

/// A process that ends when its inner handle goes.
struct LiveChild {
    pid: u32,
    exit: Exit,
    inner: Mutex<Option<Arc<dyn process_runner::ChildProcessHandle>>>,
}

fn message_of(error: &Value) -> String {
    let message = error.get("message").and_then(Value::as_str);
    message.unwrap_or("The process failed").to_owned()
}

impl LiveChild {
    fn take(&self) -> Option<Arc<dyn process_runner::ChildProcessHandle>> {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner.take()
    }
}

impl ChildProcessHandle for LiveChild {
    fn pid(&self) -> u32 {
        self.pid
    }

    fn exit_code(&self) -> BoxFuture<'static, Result<i32, String>> {
        self.exit.clone().boxed()
    }

    fn is_running(&self) -> BoxFuture<'static, Result<bool, String>> {
        let is_running = self.exit.clone().now_or_never().is_none();
        std::future::ready(Ok(is_running)).boxed()
    }

    fn kill(&self) -> BoxFuture<'static, Result<(), String>> {
        drop(self.take());
        let exit = self.exit.clone();
        async move {
            // How it ended is of no interest: it did.
            let _ = exit.await;
            Ok(())
        }
        .boxed()
    }

    fn all(&self) -> BoxStream<'static, Result<Vec<u8>, String>> {
        let inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(child) = inner.as_ref() else {
            return stream::empty().boxed();
        };
        stream::select(child.stdout(), child.stderr())
            .map(|chunk| chunk.map_err(|error| message_of(&error)))
            .boxed()
    }
}

struct LiveSpawner(Arc<dyn process_runner::ChildProcessSpawner>);

impl ChildProcessSpawner for LiveSpawner {
    fn spawn(
        &self,
        command: ConnectorCommand,
    ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, String>> {
        let spawned = self.0.spawn(
            command.command,
            command.args,
            None,
            Some(command.env),
            false,
            command.shell,
            FORCE_KILL_AFTER_MS,
        );
        async move {
            let child = spawned.await.map_err(|error| message_of(&error))?;
            let pid = child.pid().ok_or("The process has no id")?;
            let exit = child.exit_code();
            let exit = async move { exit.await.map_err(|error| message_of(&error)) };
            let child = LiveChild {
                pid,
                exit: exit.boxed().shared(),
                inner: Mutex::new(Some(child)),
            };
            Ok(Arc::new(child) as Arc<dyn ChildProcessHandle>)
        }
        .boxed()
    }
}

struct LiveRelayClient(Cloudflared);

/// Read for each use, as Node repairs its `PATH` once more after the start. Without it only the
/// installed cloudflared is found.
fn environment() -> RelayClientEnvironment {
    node_environment().unwrap_or_default()
}

impl RelayClient for LiveRelayClient {
    fn resolve(&self) -> BoxFuture<'static, RelayClientStatus> {
        let client = self.0.clone();
        async move { client.resolve_in(&environment()).await }.boxed()
    }

    fn install(&self) -> BoxFuture<'static, Result<AvailableRelayClient, RelayClientInstallError>> {
        let client = self.0.clone();
        async move {
            let download = download().ok_or_else(|| RelayClientInstallError {
                reason: RelayClientInstallErrorReason::DownloadFailed,
                message: "Could not download cloudflared.".to_owned(),
                cause: None,
            })?;
            let services = InstallServices {
                download,
                process_is_alive: crate::server_runtime_state::is_process_alive,
            };
            client.install(&environment(), &services, &|_| {}).await
        }
        .boxed()
    }

    fn prune_managed_versions(&self) -> BoxFuture<'static, ()> {
        let client = self.0.clone();
        async move { client.prune_managed_versions().await }.boxed()
    }
}

fn logger() -> Logger {
    Arc::new(|level, message, attributes| {
        let attributes = attributes.map(Value::to_string).unwrap_or_default();
        match level {
            LogLevel::Debug => tracing::debug!(attributes, "{message}"),
            LogLevel::Info => tracing::info!(attributes, "{message}"),
            LogLevel::Warn => tracing::warn!(attributes, "{message}"),
        }
    })
}

/// The metrics server of cloudflared on this machine.
fn metrics() -> HttpGet {
    let http = crate::fetch_client::fetch_client();
    Arc::new(move |url| {
        let request = http(HttpRequest {
            method: Method::GET,
            url,
            headers: Vec::new(),
            body: None,
        });
        async move {
            let response = request.await?;
            let status = response.status;
            let body = read_body(response).await.ok_or("The body broke off")?;
            Ok((status, body))
        }
        .boxed()
    })
}

pub struct TunnelFolders {
    /// `ServerConfig.baseDir`, where cloudflared is installed.
    pub base_dir: PathBuf,
    pub state_dir: PathBuf,
    pub logs_dir: PathBuf,
}

/// The tunnel of a server that a policy lets use Connect. It ends every cloudflared that a crashed
/// server left before it can start one, so that never two run for a link. `None` when Node's
/// environment cannot be rebuilt here. Call it off the async threads.
pub fn open(
    folders: &TunnelFolders,
    secrets: Arc<ServerSecretStore>,
    shutdown_signal_received: watch::Receiver<bool>,
) -> Option<Arc<CloudManagedEndpointRuntime>> {
    let env = crate::usage_instances::node_environment()?;
    let relay_client = LiveRelayClient(client(&folders.base_dir));
    let text = |path: &Path| path.to_string_lossy().into_owned();
    let ledger = super::relay_client_ledger::layer(&text(&folders.state_dir));
    Some(make(CloudManagedEndpointRuntimeDependencies {
        spawner: Arc::new(LiveSpawner(Arc::new(NodeChildProcessSpawner {
            stdin: StdioOption::Ignore,
            stderr: StdioOption::Pipe,
        }))),
        relay_client: Arc::new(relay_client),
        relay_client_ledger: Arc::new(ledger),
        secrets,
        http_client: metrics(),
        connect_allowed: true,
        env: env.into_iter().collect(),
        logs_dir: text(&folders.logs_dir),
        logger: logger(),
        debug_logging: tracing::enabled!(tracing::Level::DEBUG),
        current_time_millis: Arc::new(|| jiff::Timestamp::now().as_millisecond()),
        shutdown_signal_received,
    }))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::collections::HashMap;

    use pretty_assertions::assert_eq;

    use super::*;

    async fn spawn(line: &str) -> Arc<dyn ChildProcessHandle> {
        let spawner = LiveSpawner(Arc::new(NodeChildProcessSpawner::default()));
        let env: HashMap<String, String> = std::env::vars().collect();
        let command = ConnectorCommand {
            command: line.to_owned(),
            args: Vec::new(),
            env,
            detached: false,
            shell: true,
            stderr: "pipe",
            stdout: "pipe",
        };
        spawner.spawn(command).await.unwrap()
    }

    #[tokio::test]
    async fn reads_both_streams_and_the_exit_code() {
        let child = spawn("echo out&& echo err 1>&2&& exit 3").await;
        let chunks: Vec<_> = child.all().collect().await;
        let bytes: Vec<u8> = chunks.into_iter().flat_map(Result::unwrap).collect();
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.contains("out") && text.contains("err"), "{text}");
        assert_eq!(child.exit_code().await, Ok(3));
        assert_eq!(child.is_running().await, Ok(false));
    }

    #[tokio::test]
    async fn a_killed_process_is_gone_when_the_call_returns() {
        let waits = if cfg!(windows) {
            "ping -n 60 127.0.0.1"
        } else {
            "sleep 60"
        };
        let child = spawn(waits).await;
        assert_eq!(child.is_running().await, Ok(true));
        child.kill().await.unwrap();
        assert_eq!(child.is_running().await, Ok(false));
        // A second one has nothing left to end.
        child.kill().await.unwrap();
    }
}

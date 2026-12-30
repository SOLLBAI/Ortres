//! [`ServerSelfUpdate`] over the channels only Node holds: the service launcher's IPC and the
//! desktop app's control descriptor (`apps/server/src/ortresd/OrtresdSelfUpdate.ts`).

use std::any::Any;
use std::sync::Arc;
use std::time::Duration;

use futures::future::{BoxFuture, FutureExt as _};
use futures::stream::StreamExt as _;
use ortres_protocol::message::error_defect;
use ortres_shared::cli_release::CLI_RELEASE_BASE_URL_ENV;
use ortres_shared::host_process;
use serde::Deserialize;
use serde_json::{Value, json};

use super::pinned_runtime::{
    PinnedRuntimeHttpClient, PinnedRuntimeHttpError, PinnedRuntimeHttpResponse, PinnedRuntimeRunner,
};
use super::self_update::{
    self, InstallHold, LauncherRefusal, SelfUpdateHost, ServerSelfUpdate, ServerSelfUpdateContext,
    UpdateLauncher,
};
use crate::desktop_update::desktop_app_update::{self, DesktopUpdateReceiver, DesktopUpdates};
use crate::fetch_client;
use crate::forge::source_control_core::server_discovery::is_vcs_process_spawn_error::HostServices;
use crate::managed_updates::ManagedPolicyDocument;
use crate::node_calls::{NodeCallError, NodeCalls};
use crate::orchestrator_host_ports::host_events;
use crate::process::node_child_process_spawner::NodeChildProcessSpawner;
use crate::process_runner::{self, ProcessRunInput};
use crate::provider::runtime_hold::{LeaseTags, NodeLease};
use crate::resource_monitor::desktop_host_channel::DesktopTrackSwitch;

const FACTS: &str = "selfUpdateFacts";
const REQUEST_LAUNCHER: &str = "selfUpdateRequestLauncher";
const DESKTOP_CONTROL: &str = "selfUpdateDesktopControl";
const INSTALL_HOLD: LeaseTags = LeaseTags {
    acquire: "selfUpdateInstallHold",
    renew: "selfUpdateInstallHoldRenew",
    release: "selfUpdateInstallHoldRelease",
};
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
/// Past the 30 s Node waits for the launcher, and for the lock of an install.
const LAUNCHER_TIMEOUT: Duration = Duration::from_secs(35);

/// What Node knows of its installation.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Facts {
    version: String,
    platform: String,
    arch: String,
    executable_path: String,
    mode: String,
    base_dir: String,
    db_path: String,
    desktop_host_control_fd: Option<i64>,
    /// `null` when no service launcher manages the server.
    launcher_protocol: Option<u32>,
    release_base_url: Option<String>,
    policy: Option<ManagedPolicyDocument>,
    /// Node does not say it.
    #[serde(default)]
    runs_without_node: bool,
}

/// Fails before anything of an update started.
pub async fn connect(node: &Arc<NodeCalls>) -> Result<Arc<ServerSelfUpdate>, NodeCallError> {
    let facts = node.call(FACTS, Value::Null, CALL_TIMEOUT).await?;
    let facts: Facts =
        serde_json::from_value(facts).map_err(|_| NodeCallError::Failed(Vec::new()))?;
    let services = HostServices::process();
    let mut environment = services.environment;
    match facts.release_base_url {
        Some(url) => environment.insert(CLI_RELEASE_BASE_URL_ENV.to_owned(), url),
        None => environment.remove(CLI_RELEASE_BASE_URL_ENV),
    };
    let desktop = NodeDesktop(Arc::clone(node));
    Ok(self_update::make(ServerSelfUpdateContext {
        desktop_app_update: desktop_app_update::make(
            &facts.mode,
            facts.desktop_host_control_fd,
            Arc::new(desktop),
        ),
        base_dir: facts.base_dir,
        db_path: facts.db_path,
        mode: facts.mode,
        policy: facts.policy,
        launcher: Box::new(NodeLauncher {
            node: Arc::clone(node),
            protocol: facts.launcher_protocol,
        }),
        install_hold: install_hold(Arc::clone(node)),
        runner: runner(),
        http_client: http_client(),
        host: SelfUpdateHost {
            platform: facts.platform,
            arch: facts.arch,
            executable_path: facts.executable_path,
            home_dir: host_process::home_directory(),
            environment,
            current_version: facts.version,
        },
        runs_without_node: facts.runs_without_node,
    }))
}

pub(crate) fn runner() -> PinnedRuntimeRunner {
    PinnedRuntimeRunner::new(|input| {
        let environment = HostServices::process().environment;
        let runner = process_runner::make(
            Arc::new(NodeChildProcessSpawner::default()),
            host_process::platform(),
            environment.clone(),
            None,
        );
        let input = ProcessRunInput {
            env: input.env.or(Some(environment)),
            ..input
        };
        async move { runner.run(input).await }.boxed()
    })
}

pub(crate) fn http_client() -> PinnedRuntimeHttpClient {
    PinnedRuntimeHttpClient::new(|url, range| {
        async move {
            let response = fetch_client::download(&url, range.as_deref())
                .await
                .map_err(|message| PinnedRuntimeHttpError::Transport { message })?;
            let headers = response
                .headers()
                .iter()
                .filter_map(|(name, value)| {
                    Some((name.to_string(), value.to_str().ok()?.to_owned()))
                })
                .collect();
            let status = response.status().as_u16();
            let chunks = response.bytes_stream().map(|chunk| {
                chunk.map(|chunk| chunk.to_vec()).map_err(|error| {
                    let message = error.without_url().to_string();
                    PinnedRuntimeHttpError::Decode { message }
                })
            });
            Ok(PinnedRuntimeHttpResponse::from_stream(
                status,
                headers,
                chunks.boxed(),
            ))
        }
        .boxed()
    })
}

fn install_hold(node: Arc<NodeCalls>) -> InstallHold {
    Arc::new(move || {
        let node = Arc::clone(&node);
        async move {
            let held = NodeLease::acquire(node, &INSTALL_HOLD, json!({}), LAUNCHER_TIMEOUT).await;
            if held.is_none() {
                // The prune spares every runtime younger than an hour, so an install goes on.
                tracing::warn!("Node did not hold its prune of old runtimes");
            }
            Box::new(held) as Box<dyn Any + Send>
        }
        .boxed()
    })
}

struct NodeLauncher {
    node: Arc<NodeCalls>,
    protocol: Option<u32>,
}

impl UpdateLauncher for NodeLauncher {
    fn protocol(&self) -> Option<u32> {
        self.protocol
    }

    fn request_update<'a>(
        &'a self,
        target_version: &'a str,
        db_path: &'a str,
    ) -> BoxFuture<'a, Result<String, LauncherRefusal>> {
        async move {
            let request = json!({ "targetVersion": target_version, "dbPath": db_path });
            let answer = self.node.call(REQUEST_LAUNCHER, request, LAUNCHER_TIMEOUT);
            let mut answer = answer.await.map_err(|error| {
                let message = match error {
                    NodeCallError::TimedOut => {
                        "The service launcher did not respond within 30 seconds."
                    }
                    _ => "The service launcher disconnected before acknowledging the request.",
                };
                LauncherRefusal {
                    reason: None,
                    cause: error_defect("ServiceLauncherClientError", message),
                }
            })?;
            match answer["updateId"].as_str() {
                Some(update_id) => Ok(update_id.to_owned()),
                None => Err(LauncherRefusal {
                    reason: answer["reason"].as_str().map(str::to_owned),
                    cause: answer["cause"].take(),
                }),
            }
        }
        .boxed()
    }
}

struct NodeDesktop(Arc<NodeCalls>);

fn unreachable() -> Value {
    error_defect("Error", "The server behind ortresd did not answer.")
}

impl NodeDesktop {
    fn control(&self, message: Value) -> BoxFuture<'_, Result<(), Value>> {
        async move {
            let answer = self.0.call(DESKTOP_CONTROL, message, CALL_TIMEOUT).await;
            match answer.map_err(|_| unreachable())?["cause"].take() {
                Value::Null => Ok(()),
                cause => Err(cause),
            }
        }
        .boxed()
    }
}

impl DesktopUpdateReceiver for NodeDesktop {
    /// The feed starts with the latest report or `null`, once Node has subscribed.
    fn desktop_updates(&self) -> BoxFuture<'_, Result<DesktopUpdates, Value>> {
        async move {
            let mut reports = host_events::follow(&self.0, json!({ "topic": "desktopUpdates" }));
            let latest = tokio::time::timeout(CALL_TIMEOUT, reports.next()).await;
            let latest = latest.ok().flatten().ok_or_else(unreachable)?;
            Ok(DesktopUpdates {
                latest: serde_json::from_value(latest).map_err(|_| unreachable())?,
                changes: reports
                    .filter_map(|report| std::future::ready(serde_json::from_value(report).ok()))
                    .boxed(),
            })
        }
        .boxed()
    }

    fn request_desktop_update<'a>(
        &'a self,
        request_id: &'a str,
        track_switch: Option<&'a DesktopTrackSwitch>,
    ) -> BoxFuture<'a, Result<(), Value>> {
        let mut message = json!({ "operation": "request", "requestId": request_id });
        if let Some(track_switch) = track_switch {
            message["trackSwitch"] = json!(track_switch);
        }
        self.control(message)
    }

    fn commit_desktop_update<'a>(
        &'a self,
        request_id: &'a str,
    ) -> BoxFuture<'a, Result<(), Value>> {
        self.control(json!({ "operation": "commit", "requestId": request_id }))
    }

    fn cancel_desktop_update<'a>(
        &'a self,
        request_id: &'a str,
    ) -> BoxFuture<'a, Result<(), Value>> {
        self.control(json!({ "operation": "cancel", "requestId": request_id }))
    }
}

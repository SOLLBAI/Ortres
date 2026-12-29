//! `server.getHostResources`, `server.getNpmRelease`, `server.discoverSourceControl` and the
//! three update methods.
//!
//! An update replaces the installed server and ends both processes. Node holds the service
//! launcher's channel and the desktop's control descriptor, so ortresd does the update over them
//! (`cloud/node_self_update.rs`). It hands one back only before anything of it started.

use std::collections::HashMap;
use std::future::ready;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::future::{BoxFuture, FutureExt as _};
use futures::stream::{self, StreamExt as _, TryStreamExt as _};
use ortres_protocol::{Failure, Router};
use ortres_shared::host_process::{self, repaired_environment};
use serde_json::{Value, json};
use tokio::sync::OnceCell;

use crate::cloud::node_self_update;
use crate::cloud::npm_release::{self, NpmRelease};
use crate::cloud::self_update::{self, ServerSelfUpdate, ServerSelfUpdateInput};
use crate::desktop_update::desktop_app_update::ServerSelfUpdateError;
use crate::forge::source_control_core::server_discovery::is_vcs_process_spawn_error::HostServices;
use crate::methods::{HandBack, hand_back, hand_back_because};
use crate::node_calls::{NodeCallError, NodeCalls};
use crate::resource_monitor::host_resources::{self, HostResources, HostResourcesInput};
use crate::resource_monitor::resource_monitor::methods::RequireScope;
use crate::source_control::source_control_discovery::{
    SourceControlDiscovery, SourceControlDiscoveryServices,
};
use crate::source_control::source_control_services::SourceControlServices;

const HOST_RESOURCES: &str = "server.getHostResources";
const NPM_RELEASE: &str = "server.getNpmRelease";
const DISCOVER_SOURCE_CONTROL: &str = "server.discoverSourceControl";
const UPDATE: &str = "server.updateServer";
const UPDATE_WITH_PROGRESS: &str = "server.updateServerWithProgress";
const COMMIT_DESKTOP_UPDATE: &str = "server.commitDesktopUpdate";
const UNARY: [&str; 5] = [
    HOST_RESOURCES,
    NPM_RELEASE,
    DISCOVER_SOURCE_CONTROL,
    UPDATE,
    COMMIT_DESKTOP_UPDATE,
];

const NO_SERVICE: &str = "Remote updates require the Ortres background service. Run `t3 service install` on the server machine.";

/// Past the 15 s Node gives the login shell.
const PATH_REFRESH_TIMEOUT: Duration = Duration::from_secs(35);
const RESCANNED_TIMEOUT: Duration = Duration::from_secs(10);

pub fn handles(tag: &str) -> bool {
    tag == UPDATE_WITH_PROGRESS || UNARY.contains(&tag)
}

/// `TrimmedNonEmptyString`, for the texts its decode keeps as they are.
fn is_trimmed_text(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|text| !text.is_empty() && ortres_shared::js_text::js_trim(text) == text)
}

/// Whether ortresd may answer this request: only an input Node's schema keeps as it is.
pub fn is_local(tag: &str, payload: &Value) -> bool {
    let Some(fields) = payload.as_object() else {
        return false;
    };
    let field = |name: &str, valid: fn(&Value) -> bool| fields.get(name).is_some_and(valid);
    match tag {
        HOST_RESOURCES | DISCOVER_SOURCE_CONTROL => fields.is_empty(),
        NPM_RELEASE => {
            fields.len() == 1
                && field("spec", |spec| {
                    spec.as_str().is_some_and(npm_release::is_valid_spec)
                })
        }
        UPDATE | UPDATE_WITH_PROGRESS => {
            field("targetVersion", is_trimmed_text)
                && fields.iter().all(|(name, value)| match name.as_str() {
                    "targetVersion" => true,
                    "channel" => matches!(value.as_str(), Some("latest" | "nightly")),
                    "targetDatabaseMigration" => value
                        .as_i64()
                        .is_some_and(|migration| migration.unsigned_abs() < 1 << 53),
                    "stageOnly" => value.is_boolean(),
                    _ => false,
                })
        }
        COMMIT_DESKTOP_UPDATE => fields.len() == 1 && field("requestId", is_trimmed_text),
        _ => false,
    }
}

fn scope(tag: &str) -> &'static str {
    // apps/server/src/auth/RpcAuthorization.ts
    match tag {
        UPDATE | UPDATE_WITH_PROGRESS | COMMIT_DESKTOP_UPDATE => "environment:maintain",
        _ => "orchestration:read",
    }
}

/// What the methods share between connections.
pub struct ServerMethods {
    host_resources: HostResources,
    npm_release: NpmRelease,
    discovery: Option<Discovery>,
    node: Arc<NodeCalls>,
    server_cwd: Option<String>,
    self_update: OnceCell<Arc<ServerSelfUpdate>>,
    /// Neither a service launcher nor a desktop app can update this server, and no policy says
    /// more about it.
    refuses_updates: bool,
}

struct Discovery {
    services: Arc<SourceControlServices>,
    discovery: SourceControlDiscovery,
}

pub struct ServerMethodsInput {
    pub node: Arc<NodeCalls>,
    /// `None` leaves discovery with Node.
    pub source_control: Option<Arc<SourceControlServices>>,
    /// The working directory Node's server runs in; discovery stays with Node unless it is
    /// ortresd's own. Without Node, the folder this server was started for.
    pub node_cwd: Option<String>,
    pub refuses_updates: bool,
}

/// Has Node read the login shell again and takes the `PATH` it found. Node repairs its own `PATH`
/// this way, so the two keep resolving the same tools.
fn refresh_path(node: Arc<NodeCalls>) -> BoxFuture<'static, Result<(), NodeCallError>> {
    async move {
        // Node reads a login shell on these alone.
        if !matches!(host_process::platform(), "darwin" | "linux") {
            return Ok(());
        }
        let answer = node
            .call(
                "sourceControlRefreshPath",
                Value::Null,
                PATH_REFRESH_TIMEOUT,
            )
            .await?;
        let variables: HashMap<String, String> =
            serde_json::from_value(answer).map_err(|_| NodeCallError::Failed(Vec::new()))?;
        repaired_environment().replace(variables);
        Ok(())
    }
    .boxed()
}

fn discovery(
    node: Arc<NodeCalls>,
    services: Arc<SourceControlServices>,
    cwd: String,
) -> SourceControlDiscovery {
    let (providers, told) = (Arc::clone(&services.providers), Arc::clone(&node));
    SourceControlDiscovery::new(SourceControlDiscoveryServices {
        cwd,
        process: Arc::clone(&services.host),
        host: Arc::new(HostServices::process),
        clock: Arc::new(Instant::now),
        refresh_path: Arc::new(move || refresh_path(Arc::clone(&node))),
        source_control_providers: Arc::new(move || {
            let (providers, node) = (Arc::clone(&providers), Arc::clone(&told));
            async move {
                let (items, changed) = providers.discover().await;
                if changed {
                    // Node keeps which forge claims a remote too, and only a rescan drops it.
                    let told = node.call("sourceControlRescanned", Value::Null, RESCANNED_TIMEOUT);
                    if told.await.is_err() {
                        tracing::warn!("Node was not told of the source control rescan");
                    }
                }
                items
            }
            .boxed()
        }),
    })
}

impl ServerMethods {
    pub fn new(input: ServerMethodsInput) -> Self {
        let own_cwd = host_process::working_directory();
        let ServerMethodsInput {
            node,
            source_control,
            node_cwd,
            refuses_updates,
        } = input;
        // Nobody else can discover without Node, whichever folder this process was started in.
        let discovery_cwd = match &node_cwd {
            Some(cwd) if *cwd == own_cwd || node.answers_here() => Some(cwd.clone()),
            _ => None,
        };
        Self {
            host_resources: host_resources::make(HostResourcesInput {
                platform: host_process::platform().to_owned(),
                os: host_resources::node_os(),
                read_file: host_resources::read_file(),
                vm_stat: host_resources::vm_stat(),
                clock: Arc::new(crate::device::local_device_host::scope::SystemClock),
            }),
            npm_release: npm_release::layer(ortres_provider::outbound_client::client()),
            discovery: source_control
                .zip(discovery_cwd)
                .map(|(services, cwd)| Discovery {
                    discovery: discovery(Arc::clone(&node), Arc::clone(&services), cwd),
                    services,
                }),
            server_cwd: node_cwd,
            self_update: OnceCell::new(),
            // Without Node the answer to `selfUpdateFacts` says it.
            refuses_updates: refuses_updates && !node.answers_here(),
            node,
        }
    }

    pub fn server_cwd(&self) -> Option<&str> {
        self.server_cwd.as_deref()
    }

    async fn discover(&self) -> Result<Value, Failure> {
        let discovery = self.discovery.as_ref().ok_or_else(hand_back)?;
        discovery
            .services
            .require_settings_for("server.discoverSourceControl", &Value::Null)?;
        let found = discovery
            .discovery
            .discover()
            .await
            .map_err(|_| hand_back_because(HandBack::NodeCall))?;
        wire(&found)
    }

    /// The one that does the updates, or why there is none: `refusal` where nothing can start,
    /// and otherwise a hand-back.
    async fn self_update(&self, refusal: &str) -> Result<Arc<ServerSelfUpdate>, Failure> {
        if self.refuses_updates {
            return Err(Failure::Fail(
                json!({ "_tag": "ServerSelfUpdateError", "reason": refusal }),
            ));
        }
        let connected = self
            .self_update
            .get_or_try_init(|| node_self_update::connect(&self.node));
        let connected = connected.await;
        connected
            .cloned()
            .map_err(|_| hand_back_because(HandBack::NodeCall))
    }

    /// The updater and the update asked of it.
    async fn update(
        &self,
        payload: Value,
    ) -> Result<(Arc<ServerSelfUpdate>, ServerSelfUpdateInput), Failure> {
        let input =
            serde_json::from_value(payload).map_err(|_| hand_back_because(HandBack::Gate))?;
        Ok((self.self_update(NO_SERVICE).await?, input))
    }

    #[cfg(test)]
    pub(crate) async fn ask_for_update(&self, payload: Value) -> Result<Value, Failure> {
        self.answer(UPDATE, payload).await
    }

    async fn answer(&self, tag: &str, payload: Value) -> Result<Value, Failure> {
        match tag {
            HOST_RESOURCES => wire(&self.host_resources.read().await),
            NPM_RELEASE => {
                let spec = payload["spec"]
                    .as_str()
                    .ok_or_else(|| hand_back_because(HandBack::Gate))?;
                match self.npm_release.get(spec).await {
                    Ok(release) => wire(&release),
                    Err(error) => Err(Failure::Fail(json!({
                        "_tag": "ServerNpmReleaseError",
                        "reason": error.reason,
                    }))),
                }
            }
            DISCOVER_SOURCE_CONTROL => self.discover().await,
            UPDATE => {
                let (self_update, input) = self.update(payload).await?;
                let updated = self_update.update(input, |_| ready(Ok(())), || ready(()));
                wire(&updated.await.map_err(failed)?)
            }
            COMMIT_DESKTOP_UPDATE => {
                let request_id = payload["requestId"]
                    .as_str()
                    .ok_or_else(|| hand_back_because(HandBack::Gate))?;
                let refusal = "This server cannot commit a desktop app update.";
                let self_update = self.self_update(refusal).await?;
                // An install that went well ends this process.
                match self_update
                    .commit_desktop_update(request_id, || ready(()))
                    .await
                {
                    Err(error) => Err(failed(error)),
                }
            }
            _ => Err(hand_back_because(HandBack::Gate)),
        }
    }
}

fn failed(error: ServerSelfUpdateError) -> Failure {
    Failure::Fail(error.wire())
}

fn wire(value: &impl serde::Serialize) -> Result<Value, Failure> {
    serde_json::to_value(value).map_err(|error| Failure::Die(json!(error.to_string())))
}

/// Adds the six methods.
pub fn routes(router: Router, require_scope: RequireScope, methods: &Arc<ServerMethods>) -> Router {
    let progress = {
        let (methods, require_scope) = (Arc::clone(methods), Arc::clone(&require_scope));
        move |payload: Value| {
            let (methods, require_scope) = (Arc::clone(&methods), Arc::clone(&require_scope));
            async move {
                require_scope(scope(UPDATE_WITH_PROGRESS))?;
                let (self_update, input) = methods.update(payload).await?;
                let events = self_update::update_progress_stream(self_update, input);
                Ok::<_, Failure>(events.map(|event| {
                    let event = event.map_err(failed)?;
                    Ok::<_, Failure>(vec![wire(&event)?])
                }))
            }
        }
    };
    let answer = {
        let methods = Arc::clone(methods);
        move |tag: &'static str, payload: Value| {
            let (methods, require_scope) = (Arc::clone(&methods), Arc::clone(&require_scope));
            async move {
                require_scope(scope(tag))?;
                methods.answer(tag, payload).await
            }
            .boxed()
        }
    };
    let router = UNARY.into_iter().fold(router, |router, tag| {
        let answer = answer.clone();
        router.unary(tag, move |payload, _| answer(tag, payload))
    });
    router.stream(UPDATE_WITH_PROGRESS, move |payload, _| {
        stream::once(progress(payload)).try_flatten().boxed()
    })
}

#[cfg(test)]
#[path = "server_methods_tests.rs"]
mod tests;

#![allow(dead_code)]

//! Ortres Connect of a server whose sign-in ortresd owns: the one place that opens the link's
//! writers, its tunnel and their tasks, answers `/api/connect/*`, and gives the tunnel back at the
//! end. `auth/owner.rs` opens it with sign-in, and never without it, as two owners would run two
//! tunnels.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use axum::http::Method;
use futures::FutureExt as _;
use futures::stream::{self, BoxStream, StreamExt as _};
use serde_json::{Map, Value, json};
use tokio::sync::{Notify, watch};
use tokio::task::AbortHandle;
use tokio::time::timeout;

use super::cli_credential::CliCredential;
use super::cloud_link::{CloudLink, CloudLinkDeps, LinkProofRequest, Preferences};
use super::connect_credentials::{ConnectCredentials, ConnectRefusal, ConnectSources};
use super::connect_reachability::{
    ConnectReachability, ReachabilityDeps, check_on_change, check_on_time, opens_tcp,
};
use super::link_state::{LinkState, RelayConfig};
use super::live_tunnel::{self, TunnelFolders};
use super::managed_endpoint_runtime::{CloudManagedEndpointRuntime, ConnectorFacts};
use super::public_config::PublicConfig;
use super::tunnel_startup::{ServerLink, StartedLink, recover_on_request, start, watch_origin};
use super::update_handoff::restarts_for_update;
use crate::auth_server_secret_store::ServerSecretStore;
use crate::fetch_client::{direct_client, fetch_client};
use crate::forge::tailscale::read_tailscale_status::read_tailscale_exit_node;
use crate::process::node_child_process_spawner::NodeChildProcessSpawner;

const RELEASE_TIMEOUT: Duration = Duration::from_secs(10);
const NOT_RELEASED: &str =
    "Failed to release the managed tunnel on shutdown; the next link reuses it";

/// A request of a signed-in client.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ConnectRequest {
    LinkProof,
    RelayConfig,
    LinkState,
    CheckReachability,
    Unlink,
    Preferences,
    LiveActivity,
}

impl ConnectRequest {
    /// Only the exact spelling of a route.
    pub fn of(method: &Method, path: &str) -> Option<Self> {
        if path == "/api/connect/link-state" {
            return (method == Method::GET || method == Method::HEAD).then_some(Self::LinkState);
        }
        if method != Method::POST {
            return None;
        }
        Some(match path {
            "/api/connect/link-proof" => Self::LinkProof,
            "/api/connect/relay-config" => Self::RelayConfig,
            "/api/connect/reachability" => Self::CheckReachability,
            "/api/connect/unlink" => Self::Unlink,
            "/api/connect/preferences" => Self::Preferences,
            "/api/connect/live-activity-preference" => Self::LiveActivity,
            _ => return None,
        })
    }

    /// The permission that the client needs.
    pub fn scope(self) -> &'static str {
        match self {
            Self::LinkProof | Self::RelayConfig => "relay:configure",
            Self::LinkState | Self::CheckReachability => "relay:read",
            Self::Unlink | Self::Preferences | Self::LiveActivity => "relay:write",
        }
    }

    /// Whether the client must send a payload.
    pub fn has_payload(self) -> bool {
        matches!(
            self,
            Self::LinkProof | Self::RelayConfig | Self::Preferences | Self::LiveActivity
        )
    }

    /// Whether the schema takes `payload`.
    pub fn is_readable(self, payload: &Map<String, Value>) -> bool {
        decode(self, payload).is_some()
    }

    /// Whether the reply, if it is no refusal, must stay in no cache.
    pub fn is_secret(self) -> bool {
        self == Self::LinkProof
    }
}

/// What a request asks for, once its payload is read.
enum Asked {
    LinkProof(LinkProofRequest),
    RelayConfig(RelayConfig),
    LinkState,
    CheckReachability,
    Unlink,
    Preferences(Preferences),
    LiveActivity(bool),
}

/// `None` for a payload that the schema refuses.
fn decode(request: ConnectRequest, payload: &Map<String, Value>) -> Option<Asked> {
    Some(match request {
        ConnectRequest::LinkProof => Asked::LinkProof(LinkProofRequest::decode(payload)?),
        ConnectRequest::RelayConfig => Asked::RelayConfig(RelayConfig::decode(payload)?),
        ConnectRequest::LinkState => Asked::LinkState,
        ConnectRequest::CheckReachability => Asked::CheckReachability,
        ConnectRequest::Unlink => Asked::Unlink,
        ConnectRequest::Preferences => Asked::Preferences(Preferences {
            publish_agent_activity: payload.get("publishAgentActivity")?.as_bool()?,
            hold_webhooks_while_offline: match payload.get("holdWebhooksWhileOffline") {
                None | Some(Value::Null) => None,
                Some(holds) => Some(holds.as_bool()?),
            },
        }),
        ConnectRequest::LiveActivity => {
            Asked::LiveActivity(payload.get("liveActivitiesEnabled")?.as_bool()?)
        }
    })
}

pub enum Refused {
    /// Status 400 with an empty body, as Effect refuses a payload.
    Undecodable,
    /// This server is going away.
    Stopping,
    Refusal(ConnectRefusal),
}

impl From<ConnectRefusal> for Refused {
    fn from(refusal: ConnectRefusal) -> Self {
        Self::Refusal(refusal)
    }
}

pub struct ConnectServer {
    pub folders: TunnelFolders,
    pub environment_id: String,
    pub sources: ConnectSources,
}

pub struct ConnectOwner {
    link: Arc<CloudLink>,
    runtime: Arc<CloudManagedEndpointRuntime>,
    reachability: Arc<ConnectReachability>,
    base_dir: PathBuf,
    can_link: bool,
    /// `http://host:port`, or `https` with mutual TLS, where cloudflared reaches this server.
    /// Empty until [`Self::start`].
    local_origin: Arc<OnceLock<String>>,
    catch_up: Arc<Notify>,
    stopping: watch::Sender<bool>,
    tasks: Mutex<Vec<AbortHandle>>,
    is_closed: tokio::sync::Mutex<bool>,
}

impl ConnectOwner {
    /// Ends what a crashed server left running, and starts nothing. `None` when the environment of
    /// Node cannot be rebuilt here. Call it off the async threads.
    pub fn open(
        credentials: &ConnectCredentials,
        secrets: &Arc<ServerSecretStore>,
        server: ConnectServer,
    ) -> Option<Arc<Self>> {
        let ConnectServer {
            folders,
            environment_id,
            sources,
        } = server;
        let config = PublicConfig::of_server();
        let (stopping, is_stopping) = watch::channel(false);
        let runtime = live_tunnel::open(&folders, Arc::clone(secrets), is_stopping)?;
        let now = sources.now;
        let cli = CliCredential::new(
            Arc::clone(secrets),
            config.cli_oauth,
            fetch_client(),
            Arc::clone(&now),
        );
        let local_origin = Arc::<OnceLock<String>>::default();
        let own_origin = Arc::clone(&local_origin);
        let catch_up = Arc::<Notify>::default();
        let caught_up = Arc::clone(&catch_up);
        let link = CloudLink::new(CloudLinkDeps {
            state: LinkState::new(Arc::clone(secrets)),
            tunnel: Arc::new(Arc::clone(&runtime)),
            signing_key: credentials.signing_key(),
            environment_id,
            descriptor: sources.descriptor,
            http: fetch_client(),
            direct_http: direct_client(),
            relay_url: config.relay_url,
            cli: Arc::new(cli),
            own_origin: Arc::new(move || own_origin.get().cloned()),
            now: Arc::clone(&now),
            request_catch_up: Arc::new(move || caught_up.notify_one()),
        });
        let reachability = ConnectReachability::new(ReachabilityDeps {
            connector: Arc::new(Arc::clone(&runtime)),
            secrets: Arc::clone(secrets),
            http: fetch_client(),
            opens_tcp: opens_tcp(),
            read_exit_node: Arc::new(|| {
                async {
                    let spawner = Arc::new(NodeChildProcessSpawner::default());
                    let platform = ortres_shared::host_process::platform().to_string();
                    let exit_node = read_tailscale_exit_node(spawner, &platform).await;
                    exit_node.ok().flatten()
                }
                .boxed()
            }),
            now,
        });
        Some(Arc::new(Self {
            link,
            runtime,
            reachability,
            base_dir: folders.base_dir,
            can_link: config.is_complete,
            local_origin,
            catch_up,
            stopping,
            tasks: Mutex::default(),
            is_closed: tokio::sync::Mutex::default(),
        }))
    }

    /// Brings the stored link up. Node asks for it once its server is the active one and listens,
    /// as a standby must not take the tunnel. Asked again, it does nothing.
    pub fn start(&self, local_origin: String) {
        let mut tasks = self.tasks.lock().unwrap_or_else(PoisonError::into_inner);
        if self.is_stopping() || self.local_origin.set(local_origin.clone()).is_err() {
            return;
        }
        let link: Arc<dyn StartedLink> = Arc::new(ServerLink {
            link: Arc::clone(&self.link),
            local_origin: local_origin.clone(),
        });
        let checks = &self.reachability;
        let started = [
            tokio::spawn(recover_on_request(
                Arc::clone(&link),
                self.runtime.recovery_requests(),
            )),
            tokio::spawn(watch_origin(Arc::clone(&link), local_origin)),
            tokio::spawn(check_on_change(
                Arc::clone(checks),
                self.runtime.readiness_changed(),
            )),
            tokio::spawn(check_on_time(Arc::clone(checks))),
            tokio::spawn(start(link, self.can_link)),
        ];
        tasks.extend(started.iter().map(|task| task.abort_handle()));
    }

    /// `inspectConnector`.
    pub async fn inspect_connector(&self) -> Option<ConnectorFacts> {
        self.runtime.inspect_connector().await
    }

    /// `tunnelConnected`, for one listener at a time. What happened while nobody listened comes
    /// first, once.
    pub fn tunnel_connected(&self) -> BoxStream<'static, ()> {
        self.runtime.tunnel_connected()
    }

    /// When Node has to call `AgentAwarenessRelay.requestCatchUp`; as [`Self::tunnel_connected`].
    pub fn catch_ups(&self) -> BoxStream<'static, ()> {
        stream::unfold(Arc::clone(&self.catch_up), |catch_up| async move {
            catch_up.notified().await;
            Some(((), catch_up))
        })
        .boxed()
    }

    /// The public name of this server's tunnel while the link stands, where the owner can approve
    /// a client by signing in to Ortres Connect.
    pub async fn linked_hostname(&self) -> Option<String> {
        let state = self.link.link_state(None).await.ok()?;
        if state["linked"] != true || state["linkRevoked"] != false {
            return None;
        }
        state["tunnelHostname"].as_str().map(str::to_owned)
    }

    /// `may_link` is whether the client has both `relay:configure` and `relay:write`. The caller
    /// has checked [`ConnectRequest::scope`].
    pub async fn answer(
        &self,
        request: ConnectRequest,
        payload: &Map<String, Value>,
        may_link: bool,
    ) -> Result<Value, Refused> {
        if self.is_stopping() {
            return Err(Refused::Stopping);
        }
        let latest = || self.reachability.latest().map(|latest| json!(latest));
        let answer = match decode(request, payload).ok_or(Refused::Undecodable)? {
            Asked::LinkProof(proof) => self.link.link_proof(proof).await?,
            Asked::RelayConfig(config) => self.link.apply_relay_config(config).await?,
            Asked::LinkState => {
                let mut state = self.link.link_state(latest()).await?;
                // Linking also writes relay preferences, so configure alone cannot finish it.
                state["linkableHere"] = json!(may_link);
                state
            }
            Asked::CheckReachability => json!(self.reachability.check().await),
            Asked::Unlink => self.link.unlink().await?,
            Asked::Preferences(preferences) => {
                self.link.update_preferences(preferences, latest()).await?
            }
            Asked::LiveActivity(is_enabled) => self.link.update_live_activity(is_enabled).await?,
        };
        Ok(answer)
    }

    fn is_stopping(&self) -> bool {
        *self.stopping.borrow()
    }

    /// From now on a connector that ends is not started again, as Ctrl-C reaches it too, and no
    /// request is taken.
    pub fn begin_stop(&self) {
        self.stopping.send_replace(true);
    }

    /// Ends cloudflared, once. `gives_back` is whether the tunnel goes back to the relay, which
    /// only a server that Node stopped in order may do.
    pub async fn close(&self, gives_back: bool) {
        self.begin_stop();
        let mut is_closed = self.is_closed.lock().await;
        if *is_closed {
            return;
        }
        let tasks = {
            let mut tasks = self.tasks.lock().unwrap_or_else(PoisonError::into_inner);
            std::mem::take(&mut *tasks)
        };
        for task in tasks {
            task.abort();
        }
        if gives_back {
            self.give_back().await;
        }
        self.runtime.shutdown().await;
        *is_closed = true;
    }

    async fn give_back(&self) {
        let base_dir = self.base_dir.clone();
        let release = self
            .link
            .release_on_shutdown(move || restarts_for_update(&base_dir));
        match timeout(RELEASE_TIMEOUT, release).await {
            Ok(Ok(true)) => tracing::info!("Released the managed tunnel on shutdown"),
            Ok(Ok(false)) => {}
            Ok(Err(error)) => tracing::warn!(error = error.message(), "{NOT_RELEASED}"),
            Err(_) => tracing::warn!(error = "timeout", "{NOT_RELEASED}"),
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn knows_each_route_by_its_exact_spelling() {
        let post = |path: &str| ConnectRequest::of(&Method::POST, path);
        for (path, request, scope) in [
            ("link-proof", ConnectRequest::LinkProof, "relay:configure"),
            (
                "relay-config",
                ConnectRequest::RelayConfig,
                "relay:configure",
            ),
            (
                "reachability",
                ConnectRequest::CheckReachability,
                "relay:read",
            ),
            ("unlink", ConnectRequest::Unlink, "relay:write"),
            ("preferences", ConnectRequest::Preferences, "relay:write"),
            (
                "live-activity-preference",
                ConnectRequest::LiveActivity,
                "relay:write",
            ),
        ] {
            let path = format!("/api/connect/{path}");
            assert_eq!(post(&path), Some(request));
            assert_eq!(request.scope(), scope);
            assert_eq!(ConnectRequest::of(&Method::GET, &path), None);
            assert_eq!(post(&format!("{path}/")), None);
        }
        let state = "/api/connect/link-state";
        let found = ConnectRequest::of(&Method::GET, state);
        assert_eq!(found, Some(ConnectRequest::LinkState));
        assert_eq!(post(state), None);
    }

    #[test]
    fn refuses_a_payload_that_the_schema_refuses() {
        let is_read =
            |request, payload: Value| decode(request, payload.as_object().unwrap()).is_some();
        let preferences = ConnectRequest::Preferences;
        let publishes = json!({ "publishAgentActivity": true, "holdWebhooksWhileOffline": null });
        assert!(is_read(preferences, publishes));
        assert!(!is_read(preferences, json!({ "publishAgentActivity": 1 })));
        let holds = json!({ "publishAgentActivity": true, "holdWebhooksWhileOffline": "no" });
        assert!(!is_read(preferences, holds));
        let live = ConnectRequest::LiveActivity;
        assert!(is_read(live, json!({ "liveActivitiesEnabled": false })));
        assert!(!is_read(live, json!({})));
        assert!(!is_read(ConnectRequest::RelayConfig, json!({})));
        assert!(!is_read(ConnectRequest::LinkProof, json!({})));
        assert!(is_read(ConnectRequest::Unlink, json!({})));
    }
}

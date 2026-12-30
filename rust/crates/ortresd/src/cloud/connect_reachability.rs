//! `apps/server/src/cloud/ConnectReachability.ts`: whether other devices reach this environment
//! through its tunnel, what stands in the way, and a cloudflared that only believes to be connected
//! started again.

use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use futures::StreamExt as _;
use futures::future::{BoxFuture, FutureExt as _, join, join_all};
use futures::stream::BoxStream;
use regex::Regex;
use reqwest::{Method, Url};
use serde::Serialize;
use serde_json::Value;
use tokio::time::{sleep, timeout};

use super::config::CLOUD_ENDPOINT_RUNTIME_CONFIG;
use super::connect_credentials::Now;
use super::managed_endpoint_runtime::{CloudManagedEndpointRuntime, ConnectorFacts};
use super::relay_response::read_body;
use crate::auth_server_secret_store::ServerSecretStore;
use crate::forge::source_control_github::server_git_hub_rest::{
    HttpClient, HttpRequest, HttpResponse,
};
use crate::forge::tailscale::read_tailscale_status::TailscaleExitNode;

/// cloudflared finds these through `_v2-origintunneld._tcp.argotunnel.com`, and uses the port for
/// both QUIC and HTTP/2.
const TUNNEL_EDGE_HOSTS: [&str; 2] = ["region1.v2.argotunnel.com", "region2.v2.argotunnel.com"];
const TUNNEL_EDGE_PORT: u16 = 7844;
const EDGE_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const ENDPOINT_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const ERROR_BODY_READ_TIMEOUT: Duration = Duration::from_secs(2);
/// An address, so that the answer does not come from this machine's DNS.
const PUBLIC_DNS_OVER_HTTPS: &str = "https://1.1.1.1/dns-query";
const PUBLIC_DNS_TIMEOUT: Duration = Duration::from_secs(5);
const READINESS_CHANGE_DEBOUNCE: Duration = Duration::from_secs(3);
const RECHECK_INTERVAL: Duration = Duration::from_secs(5 * 60);
/// Cloudflare's 530 can be brief, and each restart that did not help doubles the wait.
const DEAD_CONNECTOR_RESTART_AFTER_MS: i64 = 2 * 60 * 1000;
const DEAD_CONNECTOR_RESTART_AFTER_MAX_MS: i64 = 60 * 60 * 1000;

static CLOUDFLARE_ERROR: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r#"(?i)error[_ ]code"?:\s*(\d{4})"#).ok());

/// `EnvironmentConnectReachability`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(
    tag = "status",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
pub enum Reachability {
    Reachable {
        checked_at: String,
        ready_connections: Option<i64>,
        protocol: Option<String>,
    },
    Unreachable {
        checked_at: String,
        cause: &'static str,
        reason: String,
        hint: Option<String>,
        fix: String,
    },
}

impl Reachability {
    fn cause(&self) -> Option<&'static str> {
        match self {
            Self::Reachable { .. } => None,
            Self::Unreachable { cause, .. } => Some(cause),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum EndpointProbe {
    Status {
        status: u16,
        cloudflare_error: Option<String>,
    },
    DnsFailed {
        /// Whether public DNS has the name. `None` when it could not be asked.
        exists_publicly: Option<bool>,
    },
    Timeout,
    NetworkError,
}

/// Everything one check learned. `None` means that the step did not run.
struct ReachabilityFacts {
    is_tunnel_configured: bool,
    connector: Option<ConnectorFacts>,
    endpoint: Option<EndpointProbe>,
    is_edge_reachable: Option<bool>,
    exit_node: Option<TailscaleExitNode>,
}

fn exit_node_hint(exit_node: Option<&TailscaleExitNode>) -> Option<String> {
    let name = exit_node?.name.as_deref().filter(|name| !name.is_empty());
    let name = name.map(|name| format!(" \"{name}\"")).unwrap_or_default();
    Some(format!(
        "Tailscale exit node{name} is on. Traffic to Cloudflare goes through it."
    ))
}

const CAUSES: [&str; 9] = [
    "not_linked",
    "connector_not_running",
    "connector_not_ready",
    "edge_unreachable",
    "no_connector",
    "origin_unreachable",
    "dns_failed",
    "timeout",
    "unexpected_response",
];

impl Reachability {
    /// What a server answered to `connect.checkReachability`.
    pub fn decode(answer: &Value) -> Option<Self> {
        let text = |name: &str| answer.get(name)?.as_str().map(str::to_owned);
        let or_null = |name: &str| match answer.get(name)? {
            Value::Null => Some(None),
            value => value.as_str().map(|value| Some(value.to_owned())),
        };
        let checked_at = text("checkedAt")?;
        match answer.get("status")?.as_str()? {
            "reachable" => Some(Self::Reachable {
                checked_at,
                ready_connections: match answer.get("readyConnections")? {
                    Value::Null => None,
                    count => Some(count.as_i64()?),
                },
                protocol: or_null("protocol")?,
            }),
            "unreachable" => {
                let cause = text("cause")?;
                Some(Self::Unreachable {
                    checked_at,
                    cause: CAUSES.into_iter().find(|known| *known == cause)?,
                    reason: text("reason")?,
                    hint: or_null("hint")?,
                    fix: text("fix")?,
                })
            }
            _ => None,
        }
    }
}

const RESTART: &str = "Restart Ortres. If it stays, run `t3 connect` again.";

/// Why, and what to do about it.
struct Failure {
    cause: &'static str,
    reason: String,
    fix: String,
    hint: Option<String>,
}

fn failure(cause: &'static str, reason: &str, fix: &str) -> Failure {
    Failure {
        cause,
        reason: reason.to_owned(),
        fix: fix.to_owned(),
        hint: None,
    }
}

/// `classifyReachability`.
fn classify(facts: &ReachabilityFacts, checked_at: String) -> Reachability {
    if let Some(connector) = facts
        .connector
        .as_ref()
        .filter(|_| facts.is_tunnel_configured)
        && let Some(EndpointProbe::Status { status: 200, .. }) = facts.endpoint
    {
        return Reachability::Reachable {
            checked_at,
            ready_connections: connector.ready_connections.map(|count| count as i64),
            protocol: connector.protocol.clone(),
        };
    }
    let failure = diagnose(facts);
    Reachability::Unreachable {
        checked_at,
        cause: failure.cause,
        reason: failure.reason,
        hint: failure.hint,
        fix: failure.fix,
    }
}

fn diagnose(facts: &ReachabilityFacts) -> Failure {
    if !facts.is_tunnel_configured {
        // A running server reads the link that `t3 connect` stores only when it starts.
        return failure(
            "not_linked",
            "The server has not set up an Ortres Connect tunnel.",
            "Run `t3 connect`, then restart Ortres so it applies the link.",
        );
    }
    let Some(connector) = &facts.connector else {
        return failure(
            "connector_not_running",
            "The tunnel client (cloudflared) is not running.",
            "Restart Ortres. If it stays down, check the server log for relay client errors.",
        );
    };
    let hint = || exit_node_hint(facts.exit_node.as_ref());
    let is_bad_gateway = matches!(
        facts.endpoint,
        Some(EndpointProbe::Status { status: 502, .. })
    );
    // The edge test is TCP only: it explains nothing where QUIC works or DNS already fails.
    let is_edge_to_blame = facts.is_edge_reachable == Some(false)
        && !is_bad_gateway
        && connector.ready_connections.is_none_or(|count| count <= 0.0)
        && !matches!(facts.endpoint, Some(EndpointProbe::DnsFailed { .. }));
    if is_edge_to_blame {
        let fix = if facts.exit_node.is_some() {
            format!(
                "tailscale set --exit-node=   (or allow outbound {TUNNEL_EDGE_PORT} on that network)"
            )
        } else {
            format!(
                "Allow outbound TCP and UDP port {TUNNEL_EDGE_PORT}, or turn off the VPN or firewall that blocks it."
            )
        };
        return Failure {
            cause: "edge_unreachable",
            reason: format!(
                "Cloudflare's tunnel port ({TUNNEL_EDGE_PORT}) times out from this machine."
            ),
            fix,
            hint: hint().or_else(|| Some("A VPN, proxy, or firewall may block it.".to_owned())),
        };
    }
    if is_bad_gateway {
        return failure(
            "origin_unreachable",
            "The tunnel is up, but it cannot reach the Ortres server on this machine.",
            "Restart Ortres so the tunnel uses the port the server listens on.",
        );
    }
    let endpoint = facts.endpoint.as_ref();
    let Some(endpoint) = endpoint.filter(|_| connector.ready_connections != Some(0.0)) else {
        return failure(
            "connector_not_ready",
            "cloudflared has not connected to Cloudflare yet.",
            "Wait a minute. If it stays, check the network and the server log.",
        );
    };
    match endpoint {
        EndpointProbe::Status {
            status,
            cloudflare_error,
        } => unexpected_status(*status, cloudflare_error.as_deref()),
        EndpointProbe::DnsFailed { exists_publicly } => match exists_publicly {
            // A lookup before the relay published the record leaves "not found" cached.
            Some(true) => Failure {
                hint: hint(),
                ..failure(
                    "dns_failed",
                    "The Ortres Connect address resolves in public DNS, but this network's DNS still has an old cached answer that it does not exist.",
                    "Wait. The cached answer usually clears within about 30 minutes.",
                )
            },
            Some(false) => failure(
                "dns_failed",
                "The Ortres Connect address is missing from public DNS. The relay did not publish it.",
                RESTART,
            ),
            None => Failure {
                hint: hint(),
                ..failure(
                    "dns_failed",
                    "The Ortres Connect address does not resolve from this machine.",
                    "Check the DNS settings on this machine or its VPN.",
                )
            },
        },
        EndpointProbe::Timeout | EndpointProbe::NetworkError => Failure {
            hint: hint(),
            ..failure(
                "timeout",
                "The Ortres Connect address did not answer from this machine.",
                "Check the network, VPN, or proxy on this machine.",
            )
        },
    }
}

/// Cloudflare answers 530 with its error 1033 when no cloudflared is connected. The other errors,
/// such as 1016 for a broken DNS record, stay after a restart of cloudflared.
fn unexpected_status(status: u16, cloudflare_error: Option<&str>) -> Failure {
    match (status, cloudflare_error) {
        (530, None | Some("1033")) => failure(
            "no_connector",
            "Cloudflare has no live connection from this machine for the tunnel.",
            RESTART,
        ),
        (530, Some("1016")) => failure(
            "dns_failed",
            "The Ortres Connect address no longer points to this machine's tunnel (Cloudflare error 1016). Ortres Connect may have removed this environment.",
            "Link this environment again. Turn Ortres Connect off and on in Settings > Sharing & access, or run `t3 connect link` and then restart Ortres.",
        ),
        _ => {
            let code = cloudflare_error
                .map(|code| format!(" (Cloudflare error {code})"))
                .unwrap_or_default();
            failure(
                "unexpected_response",
                &format!("The Ortres Connect address answered with HTTP {status}{code}."),
                RESTART,
            )
        }
    }
}

/// `connectReachabilityHelpUrl`.
fn help_url(cause: &str) -> String {
    let section = match cause {
        "edge_unreachable" => "port-7844-is-blocked-on-the-host",
        "origin_unreachable" | "unexpected_response" => {
            "the-tunnel-works-but-t3-code-does-not-answer"
        }
        "dns_failed" | "timeout" => "the-t3-connect-address-does-not-resolve-or-answer",
        "not_linked" => "sign-in-account-or-link-problems",
        _ => "the-hosts-tunnel-is-offline",
    };
    format!(
        "https://github.com/pingdotgg/t3code/blob/main/docs/user/t3-connect-troubleshooting.md#{section}"
    )
}

/// `formatReachabilityFailure` and `formatConnectReachable`: what the log says.
pub fn format_result(result: &Reachability) -> String {
    match result {
        Reachability::Reachable {
            ready_connections,
            protocol,
            ..
        } => {
            let mut parts = vec!["Tunnel connected".to_owned()];
            if let Some(count) = ready_connections {
                let plural = if *count == 1 { "" } else { "s" };
                parts.push(format!("{count} connection{plural}"));
            }
            if let Some(protocol) = protocol.as_ref().filter(|protocol| !protocol.is_empty()) {
                parts.push(protocol.to_uppercase());
            }
            parts.join(" · ")
        }
        Reachability::Unreachable {
            cause,
            reason,
            hint,
            fix,
            ..
        } => {
            let hint = hint.as_ref().map(|hint| format!("  {hint}\n"));
            format!(
                "✕ Ortres Connect is NOT reachable from other devices\n  {reason}\n{}  Fix: {fix}\n  More info: {}",
                hint.unwrap_or_default(),
                help_url(cause)
            )
        }
    }
}

/// The cloudflared that a check looks at.
pub trait WatchedConnector: Send + Sync + 'static {
    fn inspect(&self) -> BoxFuture<'static, Option<ConnectorFacts>>;
    /// Whether it was sent away, which it is only if `still_dead` holds when its turn comes.
    fn restart(&self, pid: u32, still_dead: BoxFuture<'static, bool>) -> BoxFuture<'static, bool>;
}

impl WatchedConnector for Arc<CloudManagedEndpointRuntime> {
    fn inspect(&self) -> BoxFuture<'static, Option<ConnectorFacts>> {
        let runtime = Arc::clone(self);
        async move { runtime.inspect_connector().await }.boxed()
    }

    fn restart(&self, pid: u32, still_dead: BoxFuture<'static, bool>) -> BoxFuture<'static, bool> {
        let runtime = Arc::clone(self);
        async move { runtime.restart_connector(pid, still_dead).await }.boxed()
    }
}

pub type OpensTcp = Arc<dyn Fn(&'static str, u16) -> BoxFuture<'static, bool> + Send + Sync>;
pub type ReadExitNode =
    Arc<dyn Fn() -> BoxFuture<'static, Option<TailscaleExitNode>> + Send + Sync>;

pub fn opens_tcp() -> OpensTcp {
    Arc::new(|host, port| {
        async move {
            let connecting = tokio::net::TcpStream::connect((host, port));
            matches!(timeout(EDGE_CONNECT_TIMEOUT, connecting).await, Ok(Ok(_)))
        }
        .boxed()
    })
}

pub struct ReachabilityDeps {
    pub connector: Arc<dyn WatchedConnector>,
    pub secrets: Arc<ServerSecretStore>,
    pub http: HttpClient,
    pub opens_tcp: OpensTcp,
    pub read_exit_node: ReadExitNode,
    pub now: Now,
}

/// Checks are ranked by their start: a slow old one replaces nothing newer.
#[derive(Default)]
struct Seen {
    started: u64,
    latest: Option<(u64, Reachability)>,
    /// Set by any healthy check, even one that a newer check overtook.
    last_healthy: u64,
}

#[derive(Clone, Copy)]
struct Streak {
    pid: u32,
    since: i64,
    order: u64,
}

#[derive(Clone, Copy)]
struct DeadConnector {
    streak: Option<Streak>,
    restart_after_ms: i64,
    restart_order: u64,
}

pub struct ConnectReachability {
    deps: ReachabilityDeps,
    seen: Mutex<Seen>,
    dead: tokio::sync::Mutex<DeadConnector>,
    /// For the check that confirms a dead connector later, and must not keep this alive.
    itself: Weak<Self>,
}

impl ConnectReachability {
    pub fn new(deps: ReachabilityDeps) -> Arc<Self> {
        Arc::new_cyclic(|itself| Self {
            deps,
            seen: Mutex::default(),
            dead: tokio::sync::Mutex::new(DeadConnector {
                streak: None,
                restart_after_ms: DEAD_CONNECTOR_RESTART_AFTER_MS,
                restart_order: 0,
            }),
            itself: Weak::clone(itself),
        })
    }

    fn seen(&self) -> MutexGuard<'_, Seen> {
        self.seen.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn latest(&self) -> Option<Reachability> {
        self.seen()
            .latest
            .as_ref()
            .map(|(_, result)| result.clone())
    }

    fn is_latest(&self, order: u64) -> bool {
        let seen = self.seen();
        seen.latest
            .as_ref()
            .is_none_or(|(latest, _)| *latest <= order)
    }

    fn get(&self, url: String, accept: &str) -> BoxFuture<'static, Result<HttpResponse, String>> {
        (self.deps.http)(HttpRequest {
            method: Method::GET,
            url,
            headers: vec![("accept".to_owned(), accept.to_owned())],
            body: None,
        })
    }

    /// Status 0 is NOERROR, where the name exists even without an address, and 3 is NXDOMAIN.
    async fn exists_in_public_dns(&self, hostname: &str) -> Option<bool> {
        let query = [("name", hostname), ("type", "A")];
        let url = Url::parse_with_params(PUBLIC_DNS_OVER_HTTPS, query).ok()?;
        let asked = async {
            let response = self.get(url.into(), "application/dns-json").await.ok()?;
            let body: Value = serde_json::from_slice(&read_body(response).await?).ok()?;
            body.get("Status")?.as_f64()
        };
        let status = timeout(PUBLIC_DNS_TIMEOUT, asked).await.ok()??;
        if status == 0.0 {
            Some(true)
        } else {
            (status == 3.0).then_some(false)
        }
    }

    async fn probe_endpoint(&self, hostname: &str) -> EndpointProbe {
        let url = format!("https://{hostname}/.well-known/t3/environment");
        let request = self.get(url, "application/json");
        let response = match timeout(ENDPOINT_REQUEST_TIMEOUT, request).await {
            Err(_) => return EndpointProbe::Timeout,
            Ok(Ok(response)) => response,
            Ok(Err(code)) if matches!(code.as_str(), "ENOTFOUND" | "EAI_NONAME" | "EBUSY") => {
                return EndpointProbe::DnsFailed {
                    exists_publicly: self.exists_in_public_dns(hostname).await,
                };
            }
            Ok(Err(code)) if code == "EAI_AGAIN" => {
                return EndpointProbe::DnsFailed {
                    exists_publicly: None,
                };
            }
            Ok(Err(_)) => return EndpointProbe::NetworkError,
        };
        let status = response.status;
        let mut cloudflare_error = None;
        if status == 530 {
            let body = timeout(ERROR_BODY_READ_TIMEOUT, read_body(response)).await;
            let body = body.ok().flatten().unwrap_or_default();
            let body = String::from_utf8_lossy(&body);
            let found = CLOUDFLARE_ERROR
                .as_ref()
                .and_then(|code| code.captures(&body));
            cloudflare_error = found.and_then(|code| Some(code.get(1)?.as_str().to_owned()));
        }
        EndpointProbe::Status {
            status,
            cloudflare_error,
        }
    }

    async fn gather_facts(&self) -> ReachabilityFacts {
        let secrets = Arc::clone(&self.deps.secrets);
        let stored =
            tokio::task::spawn_blocking(move || secrets.get(CLOUD_ENDPOINT_RUNTIME_CONFIG)).await;
        let is_tunnel_configured = matches!(stored, Ok(Ok(Some(_))));
        let connector = if is_tunnel_configured {
            self.deps.connector.inspect().await
        } else {
            None
        };
        let hostname = connector
            .as_ref()
            .filter(|connector| connector.ready_connections != Some(0.0))
            .and_then(|connector| connector.hostname.clone())
            .filter(|hostname| !hostname.is_empty());
        let endpoint = match hostname {
            Some(hostname) => Some(self.probe_endpoint(&hostname).await),
            None => None,
        };
        let is_healthy = matches!(endpoint, Some(EndpointProbe::Status { status: 200, .. }));
        let mut facts = ReachabilityFacts {
            is_tunnel_configured,
            connector,
            endpoint,
            is_edge_reachable: None,
            exit_node: None,
        };
        if facts.connector.is_some() && !is_healthy {
            let edges = TUNNEL_EDGE_HOSTS.map(|host| (self.deps.opens_tcp)(host, TUNNEL_EDGE_PORT));
            let (edges, exit_node) = join(join_all(edges), (self.deps.read_exit_node)()).await;
            facts.is_edge_reachable = Some(edges.contains(&true));
            facts.exit_node = exit_node;
        }
        facts
    }

    /// `restartDeadConnector`. How long until the streak that this check began must be confirmed.
    async fn restart_dead_connector(
        &self,
        connector: Option<&ConnectorFacts>,
        result: &Reachability,
        order: u64,
    ) -> Option<Duration> {
        let now = (self.deps.now)();
        let dead = connector.filter(|connector| {
            result.cause() == Some("no_connector")
                && connector.ready_connections.is_some_and(|count| count > 0.0)
        });
        let mut state = self.dead.lock().await;
        let healthy = self.seen().last_healthy;
        state.streak = state.streak.filter(|streak| streak.order > healthy);
        if state.restart_order <= healthy {
            state.restart_after_ms = DEAD_CONNECTOR_RESTART_AFTER_MS;
        }
        if !self.is_latest(order) {
            return None;
        }
        let Some(dead) = dead else {
            state.streak = None;
            return None;
        };
        let Some(streak) = state.streak.filter(|streak| streak.pid == dead.pid) else {
            state.streak = Some(Streak {
                pid: dead.pid,
                since: now,
                order,
            });
            return u64::try_from(state.restart_after_ms)
                .ok()
                .map(Duration::from_millis);
        };
        if now - streak.since < state.restart_after_ms {
            return None;
        }
        // Another check can end the streak while this waits for the connector's turn.
        let itself = Weak::clone(&self.itself);
        let still_dead = async move {
            itself.upgrade().is_some_and(|checks| {
                checks.is_latest(order) && checks.seen().last_healthy < streak.order
            })
        };
        if self
            .deps
            .connector
            .restart(dead.pid, still_dead.boxed())
            .await
        {
            *state = DeadConnector {
                streak: None,
                restart_after_ms: (state.restart_after_ms * 2)
                    .min(DEAD_CONNECTOR_RESTART_AFTER_MAX_MS),
                restart_order: order,
            };
        }
        None
    }

    /// Runs a check now.
    pub fn check(&self) -> BoxFuture<'_, Reachability> {
        self.run_check().boxed()
    }

    async fn run_check(&self) -> Reachability {
        let order = {
            let mut seen = self.seen();
            seen.started += 1;
            seen.started
        };
        let facts = self.gather_facts().await;
        let checked_at = crate::iso::format((self.deps.now)() as f64).unwrap_or_default();
        let result = classify(&facts, checked_at);
        let previous = {
            let mut seen = self.seen();
            if result.cause().is_none() {
                seen.last_healthy = seen.last_healthy.max(order);
            }
            if seen
                .latest
                .as_ref()
                .is_some_and(|(latest, _)| *latest > order)
            {
                return result;
            }
            seen.latest.replace((order, result.clone()))
        };
        let connector = facts.connector.as_ref();
        if let Some(after) = self.restart_dead_connector(connector, &result, order).await {
            tokio::spawn(confirm_later(Weak::clone(&self.itself), order, after));
        }
        let is_news = previous.is_none_or(|(_, last)| last.cause() != result.cause());
        if is_news {
            log_result(&result);
        }
        result
    }
}

/// Nothing else would look again before the next check of its own.
async fn confirm_later(checks: Weak<ConnectReachability>, order: u64, after: Duration) {
    sleep(after).await;
    let Some(checks) = checks.upgrade() else {
        return;
    };
    let streak = checks.dead.lock().await.streak;
    if streak.is_some_and(|streak| streak.order == order) {
        checks.check().await;
    }
}

fn log_result(result: &Reachability) {
    let text = format_result(result);
    match result.cause() {
        None => tracing::info!("Ortres Connect is reachable from other devices. {text}"),
        Some("not_linked") => {}
        // It is usually still starting.
        Some("connector_not_ready") => tracing::warn!("\n{text}"),
        Some(_) => tracing::error!("\n{text}"),
    }
}

/// Checks whenever the tunnel's readiness changes. Never ends while the runtime lives.
pub async fn check_on_change(
    checks: Arc<ConnectReachability>,
    mut changes: BoxStream<'static, ()>,
) {
    while changes.next().await.is_some() {
        // cloudflared registers several connections within seconds, which are one change.
        while let Ok(Some(())) = timeout(READINESS_CHANGE_DEBOUNCE, changes.next()).await {}
        checks.check().await;
    }
}

/// Finds what cloudflared does not see. Never ends.
pub async fn check_on_time(checks: Arc<ConnectReachability>) {
    loop {
        sleep(RECHECK_INTERVAL).await;
        checks.check().await;
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "connect_reachability_tests.rs"]
mod tests;

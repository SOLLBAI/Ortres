#![allow(dead_code)]

//! What `limits.clients` and `limits.connect` in the managed policy allow, and the one error every
//! refusal uses so each transport can show the administrator's organization. Ported from
//! `apps/server/src/policy/managedLimits.ts`.

use std::fmt;
use std::future::Future;
use std::sync::Arc;

use serde::Deserialize;
use serde_json::Value;

use crate::auth::environment_auth_policy::ServerAuthPolicy;
use crate::auth_utils::loopback_bind_address;
use crate::forge::tailscale::dialed_host_port::read_tailscale_serve_routes_to;
use crate::forge::tailscale::read_tailscale_status::{
    TailscaleServeRoute, disable_tailscale_serve, disable_tailscale_serve_tcp,
    read_tailscale_status, tailscale_serve_off_args,
};
use crate::forge::tailscale::tailscale::{TailscaleCommandError, TailscaleStderrDiagnostic};
use crate::process_runner::ChildProcessSpawner;

/// `ManagedPolicyClient` from `packages/contracts/src/managedPolicy.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ManagedPolicyClient {
    Desktop,
    LocalBrowser,
    Remote,
}

/// The `ManagedPolicyDocument` fields these helpers read.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ManagedPolicyDocument {
    pub organization: String,
    #[serde(default)]
    pub limits: Option<ManagedPolicyLimits>,
}

/// The `limits` fields these helpers read.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct ManagedPolicyLimits {
    #[serde(default)]
    pub clients: Option<Vec<ManagedPolicyClient>>,
    #[serde(default)]
    pub connect: Option<bool>,
}

/// `PolicyDocument`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PolicyDocument {
    pub document: Option<ManagedPolicyDocument>,
}

impl PolicyDocument {
    fn limits(&self) -> Option<&ManagedPolicyLimits> {
        self.document.as_ref()?.limits.as_ref()
    }
}

/// `ManagedPolicyRefusedError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedPolicyRefusedError {
    pub organization: String,
    /// What the policy does not allow, for example "Ortres Connect".
    pub action: String,
    /// What that means for this request, for example "so the server cannot listen on 0.0.0.0".
    pub detail: Option<String>,
}

impl fmt::Display for ManagedPolicyRefusedError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{}'s policy does not allow {}",
            self.organization, self.action
        )?;
        if let Some(detail) = &self.detail {
            write!(formatter, ", {detail}")?;
        }
        formatter.write_str(".")
    }
}

impl std::error::Error for ManagedPolicyRefusedError {}

/// `CLIENT_AUTH_POLICY`.
fn client_auth_policy(client: ManagedPolicyClient) -> ServerAuthPolicy {
    match client {
        ManagedPolicyClient::Desktop => ServerAuthPolicy::DesktopManagedLocal,
        ManagedPolicyClient::LocalBrowser => ServerAuthPolicy::LoopbackBrowser,
        ManagedPolicyClient::Remote => ServerAuthPolicy::RemoteReachable,
    }
}

/// `AUTH_POLICY_ACTION`.
fn auth_policy_action(auth_policy: ServerAuthPolicy) -> &'static str {
    match auth_policy {
        ServerAuthPolicy::DesktopManagedLocal => "the desktop app",
        ServerAuthPolicy::LoopbackBrowser => "browsers on this machine",
        ServerAuthPolicy::RemoteReachable => "remote clients",
        ServerAuthPolicy::UnsafeNoAuth => "running without authentication",
    }
}

/// `allowsAuthPolicy`: whether the server may run with `auth_policy`. Any policy file rules out
/// `unsafe-no-auth`.
pub fn allows_auth_policy(policy: &PolicyDocument, auth_policy: ServerAuthPolicy) -> bool {
    if policy.document.is_none() {
        return true;
    }
    if auth_policy == ServerAuthPolicy::UnsafeNoAuth {
        return false;
    }
    policy
        .limits()
        .and_then(|limits| limits.clients.as_ref())
        .is_none_or(|clients| {
            clients
                .iter()
                .any(|client| client_auth_policy(*client) == auth_policy)
        })
}

/// `allowsRemoteClients`: whether anything off this machine may pair, by LAN, Tailscale, or a
/// minted link.
pub fn allows_remote_clients(policy: &PolicyDocument) -> bool {
    allows_auth_policy(policy, ServerAuthPolicy::RemoteReachable)
}

/// `allowsConnect`: Ortres Connect is a way for remote clients in, so a policy without `remote`
/// turns it off too.
pub fn allows_connect(policy: &PolicyDocument) -> bool {
    policy.limits().and_then(|limits| limits.connect) != Some(false)
        && allows_remote_clients(policy)
}

fn refuse(
    policy: &PolicyDocument,
    action: &str,
    detail: Option<String>,
) -> ManagedPolicyRefusedError {
    ManagedPolicyRefusedError {
        organization: policy.document.as_ref().map_or_else(
            || "Your organization".to_string(),
            |document| document.organization.clone(),
        ),
        action: action.to_string(),
        detail,
    }
}

/// `refuseConnect`.
pub fn refuse_connect(policy: &PolicyDocument) -> ManagedPolicyRefusedError {
    refuse(policy, "Ortres Connect", None)
}

/// `isMissingCli`. A spawn fails with ENOTDIR when `PATH` ends in a file.
fn is_missing_cli(cause: &Value) -> bool {
    cause.pointer("/reason/_tag").and_then(Value::as_str) == Some("NotFound")
        || cause.get("code").and_then(Value::as_str) == Some("ENOTDIR")
}

/// `NOTHING_TO_CLOSE`: Tailscale answers that leave nothing forwarding here right now.
const NOTHING_TO_CLOSE: [TailscaleStderrDiagnostic; 2] = [
    TailscaleStderrDiagnostic::NotRunning,
    TailscaleStderrDiagnostic::NotLoggedIn,
];

/// The address the server is about to bind.
#[derive(Debug, Clone, Copy)]
pub struct ServeTarget<'a> {
    pub host: &'a str,
    pub port: u16,
}

async fn read_routes(
    policy: &PolicyDocument,
    spawner: &Arc<dyn ChildProcessSpawner>,
    platform: &str,
    target: ServeTarget<'_>,
) -> Result<Vec<TailscaleServeRoute>, ManagedPolicyRefusedError> {
    let error = match read_tailscale_serve_routes_to(
        Arc::clone(spawner),
        platform,
        target.host,
        u32::from(target.port),
    )
    .await
    {
        Ok(routes) => {
            return Ok(routes
                .into_iter()
                .map(|route| TailscaleServeRoute {
                    serve_port: route.serve_port,
                    mount: route.mount,
                    host: route.host,
                    ambiguous: route.ambiguous,
                    owner: route.owner,
                })
                .collect());
        }
        Err(error) => error,
    };
    let nothing_forwarded = match &error {
        // Only a CLI that is not there; one that will not run might still front a daemon.
        TailscaleCommandError::Spawn(error) => is_missing_cli(&error.cause),
        TailscaleCommandError::Exit(error) => error
            .stderr_diagnostic
            .is_some_and(|diagnostic| NOTHING_TO_CLOSE.contains(&diagnostic)),
        TailscaleCommandError::Output(_) | TailscaleCommandError::Timeout(_) => false,
    };
    if nothing_forwarded {
        return Ok(Vec::new());
    }
    // Tailscale errors carry only labelled diagnostics, never raw stderr, so they are safe to log.
    tracing::warn!(cause = ?error, "Tailscale Serve could not be checked");
    Err(refuse_remote_clients(
        policy,
        Some(
            if matches!(error, TailscaleCommandError::Timeout(_)) {
                // Seen on a Mac where Tailscale is installed but was never set up.
                "so the server does not start until Tailscale Serve can be checked, and Tailscale did not answer; open Tailscale and finish setting it up, or remove it"
            } else {
                "so the server does not start until Tailscale Serve can be checked"
            }
            .to_string(),
        ),
    ))
}

/// Whether a web route serves under a name this machine no longer has.
fn former_name(route: &TailscaleServeRoute, current_name: Option<&str>) -> bool {
    match (&route.owner, &route.host, current_name) {
        (None, Some(host), Some(current_name)) => host.to_lowercase() != current_name,
        _ => false,
    }
}

fn describe(route: &TailscaleServeRoute, current_name: Option<&str>) -> String {
    let mount = route
        .mount
        .as_ref()
        .map_or_else(String::new, |mount| format!(" at {mount}"));
    let place = format!("port {}{mount} here", route.serve_port);
    let Some(off) = tailscale_serve_off_args(route) else {
        return format!("{place}; stop the \"tailscale serve\" command that runs it");
    };
    let command = format!("\"tailscale {}\"", off.join(" "));
    if let Some(host) = &route.host {
        if former_name(route, current_name) {
            return format!(
                "{place} under {host}, a former name of this machine, which \"tailscale serve ... off\" cannot reach; run \"tailscale serve reset\" and set up your other routes again"
            );
        }
        // Without the current name, `off` might act on another name's route at this path.
        if current_name.is_none() && route.owner.is_none() {
            return format!(
                "{place} under {host}; if that is this machine's current name, turn it off with {command}"
            );
        }
    }
    match &route.ambiguous {
        Some(ambiguous) => format!(
            "{place}, and its target {ambiguous} might be another service on this port; check it, then turn it off with {command}"
        ),
        None => format!("{place}; turn it off with {command}"),
    }
}

/// `closeTailscaleServeTo`: turns off the Tailscale Serve routes that forward to the server at
/// `target`, such as one `t3 pair --tailscale` left from before the policy, and keeps every other
/// route. Runs before the server binds, and fails unless a fresh read shows no route here, since
/// `off` can exit 0 and leave it. Without the CLI, or with Tailscale down or logged out, nothing
/// forwards.
///
/// `can_listen_on_host` is `NetService.canListenOnHost`.
pub async fn close_tailscale_serve_to<CanListen, Listening>(
    policy: &PolicyDocument,
    target: ServeTarget<'_>,
    can_listen_on_host: CanListen,
    spawner: Arc<dyn ChildProcessSpawner>,
    platform: &str,
) -> Result<(), ManagedPolicyRefusedError>
where
    CanListen: FnOnce(u16, String) -> Listening,
    Listening: Future<Output = bool>,
{
    if allows_remote_clients(policy) {
        return Ok(());
    }
    // Another app holds the port, so its routes are not ours to remove. It could let go before the
    // bind, which would then take over those routes, so the server does not start.
    if !can_listen_on_host(target.port, target.host.to_string()).await {
        return Err(refuse_remote_clients(
            policy,
            Some(format!(
                "so the server does not start while it cannot bind {}:{}; if another app holds that port, the server would take over its Tailscale Serve routes",
                target.host, target.port
            )),
        ));
    }
    let found = read_routes(policy, &spawner, platform, target).await?;
    if found.is_empty() {
        return Ok(());
    }
    // `off` acts on the machine's current name, so a web route under a former name stays.
    let current_name = if found
        .iter()
        .any(|route| route.mount.is_some() && route.owner.is_none())
    {
        read_tailscale_status(Arc::clone(&spawner), platform)
            .await
            .ok()
            .and_then(|status| status.magic_dns_name)
            .map(|name| name.to_lowercase())
    } else {
        None
    };
    let current_name = current_name.as_deref();
    // A Service is shared across the tailnet, and a foreground route lives as long as its command.
    let removable = |route: &&TailscaleServeRoute| {
        route.owner.is_none()
            && route.ambiguous.is_none()
            && (route.mount.is_none()
                || (current_name.is_some() && !former_name(route, current_name)))
    };
    for route in found.iter().filter(removable) {
        let turned_off = match route.mount.as_deref() {
            None => {
                disable_tailscale_serve_tcp(Arc::clone(&spawner), platform, route.serve_port).await
            }
            Some(mount) => {
                disable_tailscale_serve(
                    Arc::clone(&spawner),
                    platform,
                    Some(route.serve_port),
                    Some(mount),
                )
                .await
            }
        };
        if let Err(cause) = turned_off {
            tracing::warn!(
                ?route,
                ?cause,
                "Tailscale Serve route could not be turned off"
            );
        }
    }
    let left = read_routes(policy, &spawner, platform, target).await?;
    if !left.is_empty() {
        let routes = left
            .iter()
            .map(|route| describe(route, current_name))
            .collect::<Vec<_>>()
            .join(", and ");
        return Err(refuse_remote_clients(
            policy,
            Some(format!(
                "so the server does not start while Tailscale Serve forwards {routes}"
            )),
        ));
    }
    tracing::info!(routes = ?found, "Turned off Tailscale Serve the managed policy does not allow");
    Ok(())
}

/// `refuseRemoteClients`.
pub fn refuse_remote_clients(
    policy: &PolicyDocument,
    detail: Option<String>,
) -> ManagedPolicyRefusedError {
    refuse(
        policy,
        auth_policy_action(ServerAuthPolicy::RemoteReachable),
        detail,
    )
}

/// What `check_server_reachability` checks.
#[derive(Debug, Clone, Copy)]
pub struct ServerReachability<'a> {
    pub auth_policy: ServerAuthPolicy,
    pub host: Option<&'a str>,
    pub tailscale_serve_enabled: bool,
    /// The background service chose `host` to reach private networks; the user did not.
    pub private_network_only: bool,
}

/// `checkServerReachability`: fails when the server would accept clients the policy leaves out;
/// otherwise returns the address to bind. Runs before the server binds, so a refused configuration
/// never listens, not even briefly. Without `remote` that address is the loopback literal the check
/// approved, never a name.
pub fn check_server_reachability(
    policy: &PolicyDocument,
    input: ServerReachability<'_>,
) -> Result<String, ManagedPolicyRefusedError> {
    let cannot_listen = || {
        refuse_remote_clients(
            policy,
            Some(if input.private_network_only {
                "so the background service cannot listen on private networks; set ORTRES_HOST=127.0.0.1 in its service.env".to_string()
            } else {
                let host = match input.host {
                    Some("") => "every interface",
                    Some(host) => host,
                    None => "this host",
                };
                format!("so the server cannot listen on {host}")
            }),
        )
    };
    if !allows_auth_policy(policy, input.auth_policy) {
        return Err(if input.auth_policy == ServerAuthPolicy::RemoteReachable {
            cannot_listen()
        } else {
            refuse(policy, auth_policy_action(input.auth_policy), None)
        });
    }
    if allows_remote_clients(policy) {
        return Ok(input.host.unwrap_or("127.0.0.1").to_string());
    }
    if input.tailscale_serve_enabled {
        return Err(refuse_remote_clients(
            policy,
            Some("so Tailscale Serve cannot be turned on".to_string()),
        ));
    }
    loopback_bind_address(input.host).ok_or_else(cannot_listen)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::collections::{BTreeMap, HashMap};
    use std::sync::Mutex;

    use futures::StreamExt;
    use futures::future::BoxFuture;
    use futures::stream::{self, BoxStream};
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;
    use crate::auth::environment_auth_policy::resolve_server_auth_policy;
    use crate::process_runner::ChildProcessHandle;

    fn policy(limits: Option<Value>) -> PolicyDocument {
        let mut document = json!({ "schemaVersion": 1, "organization": "Example Corp" });
        if let Some(limits) = limits {
            document["limits"] = limits;
        }
        PolicyDocument {
            document: Some(serde_json::from_value(document).unwrap()),
        }
    }

    fn desktop_and_local() -> PolicyDocument {
        policy(Some(json!({ "clients": ["desktop", "local-browser"] })))
    }

    fn check(
        policy: &PolicyDocument,
        auth_policy: ServerAuthPolicy,
        host: Option<&str>,
        tailscale_serve_enabled: bool,
    ) -> Result<String, String> {
        check_server_reachability(
            policy,
            ServerReachability {
                auth_policy,
                host,
                tailscale_serve_enabled,
                private_network_only: false,
            },
        )
        .map_err(|error| error.to_string())
    }

    #[track_caller]
    fn assert_includes(text: &str, part: &str) {
        assert!(text.contains(part), "{text:?} does not include {part:?}");
    }

    #[test]
    fn refuses_to_listen_on_a_non_loopback_host_when_remote_clients_are_not_allowed() {
        assert_eq!(
            check(
                &desktop_and_local(),
                ServerAuthPolicy::RemoteReachable,
                Some("0.0.0.0"),
                false
            ),
            Err("Example Corp's policy does not allow remote clients, so the server cannot listen on 0.0.0.0.".to_string())
        );
    }

    #[test]
    fn binds_only_the_loopback_address_it_approved_when_remote_clients_are_not_allowed() {
        let bind = |host: Option<&str>, policy: &PolicyDocument| {
            check(policy, resolve_server_auth_policy("web", host), host, false)
        };
        let desktop_and_local = desktop_and_local();
        // Node listens on every interface for an empty host, and a name resolves through DNS.
        for host in ["", "127.office.example", "127.0.0.1e0", "0.0.0.0"] {
            let error = bind(Some(host), &desktop_and_local).unwrap_err();
            assert_includes(&error, "does not allow remote clients");
        }
        for (host, address) in [
            (None, "127.0.0.1"),
            (Some("localhost"), "127.0.0.1"),
            (Some("127.0.0.2"), "127.0.0.2"),
            (Some("[::1]"), "::1"),
        ] {
            assert_eq!(bind(host, &desktop_and_local), Ok(address.to_string()));
        }
        let service = check_server_reachability(
            &desktop_and_local,
            ServerReachability {
                auth_policy: ServerAuthPolicy::RemoteReachable,
                host: Some("0.0.0.0"),
                tailscale_serve_enabled: false,
                private_network_only: true,
            },
        )
        .unwrap_err();
        assert_includes(
            &service.to_string(),
            "set ORTRES_HOST=127.0.0.1 in its service.env",
        );
        let unmanaged = PolicyDocument::default();
        assert_eq!(
            bind(Some("localhost"), &unmanaged),
            Ok("localhost".to_string())
        );
        assert_eq!(bind(None, &unmanaged), Ok("127.0.0.1".to_string()));
    }

    #[test]
    fn refuses_tailscale_serve_when_remote_clients_are_not_allowed() {
        let error = check(
            &desktop_and_local(),
            ServerAuthPolicy::LoopbackBrowser,
            None,
            true,
        )
        .unwrap_err();
        assert_includes(&error, "Tailscale Serve");
    }

    #[test]
    fn refuses_an_auth_policy_the_clients_list_leaves_out() {
        assert_eq!(
            check(
                &policy(Some(json!({ "clients": ["desktop"] }))),
                ServerAuthPolicy::LoopbackBrowser,
                None,
                false
            ),
            Err("Example Corp's policy does not allow browsers on this machine.".to_string())
        );
    }

    #[test]
    fn refuses_unsafe_no_auth_under_any_policy_file_even_one_without_limits() {
        let error = check(&policy(None), ServerAuthPolicy::UnsafeNoAuth, None, false).unwrap_err();
        assert_includes(&error, "without authentication");
        assert!(allows_auth_policy(
            &PolicyDocument::default(),
            ServerAuthPolicy::UnsafeNoAuth
        ));
    }

    #[test]
    fn allows_the_clients_the_policy_lists() {
        assert_eq!(
            check(
                &policy(Some(json!({ "clients": ["remote"] }))),
                ServerAuthPolicy::RemoteReachable,
                Some("0.0.0.0"),
                true
            ),
            Ok("0.0.0.0".to_string())
        );
    }

    #[test]
    fn tells_clients_connect_is_off_when_the_policy_leaves_out_remote_clients() {
        use crate::policy::managed_policy;

        let managed = managed_policy::from_document(
            "/test/policy.json",
            Some(json!({
                "schemaVersion": 1,
                "organization": "Example Corp",
                "limits": { "clients": ["desktop", "local-browser"] },
            })),
            "linux",
        )
        .unwrap();
        assert_eq!(
            managed.summary.unwrap()["limits"],
            json!({ "clients": ["desktop", "local-browser"], "connect": false })
        );
        assert!(allows_connect(&policy(Some(
            json!({ "clients": ["remote"] })
        ))));
        assert!(!allows_connect(&policy(Some(json!({ "connect": false })))));
        assert_eq!(
            refuse_connect(&desktop_and_local()).to_string(),
            "Example Corp's policy does not allow Ortres Connect."
        );
    }

    type Web = BTreeMap<String, BTreeMap<String, String>>;

    #[derive(Clone, Default)]
    struct Status {
        stdout: String,
        exit_code: i32,
        stderr: String,
    }

    #[derive(Clone)]
    struct Answers {
        /// Serve handlers by host:port, then mount, to proxy target.
        web: Web,
        /// TCP forwards by port.
        tcp: BTreeMap<String, String>,
        /// The name `off` acts on: the machine's current one.
        current_name: String,
        status: Option<Status>,
        off_exit_code: i32,
        /// `serve status` never answers, as on a Mac where Tailscale was never set up.
        status_hangs: bool,
        /// `off` exits as told but leaves the config alone.
        off_ignored: bool,
    }

    fn web(sites: &[(&str, &[(&str, &str)])]) -> Web {
        sites
            .iter()
            .map(|(host_port, handlers)| {
                let handlers = handlers
                    .iter()
                    .map(|(mount, proxy)| (mount.to_string(), proxy.to_string()))
                    .collect();
                (host_port.to_string(), handlers)
            })
            .collect()
    }

    impl Default for Answers {
        fn default() -> Self {
            Self {
                web: web(&[("box.tailnet.ts.net:443", &[("/", "http://127.0.0.1:3773")])]),
                tcp: BTreeMap::new(),
                current_name: "box.tailnet.ts.net".to_string(),
                status: None,
                off_exit_code: 0,
                status_hangs: false,
                off_ignored: false,
            }
        }
    }

    struct Handle {
        stdout: String,
        stderr: String,
        exit_code: Option<i32>,
    }

    fn text(value: &str) -> BoxStream<'static, Result<Vec<u8>, Value>> {
        stream::iter([Ok(value.as_bytes().to_vec())]).boxed()
    }

    impl ChildProcessHandle for Handle {
        fn stdout(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
            text(&self.stdout)
        }
        fn stderr(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
            text(&self.stderr)
        }
        fn write_stdin(&self, _input: Vec<u8>) -> BoxFuture<'static, Result<(), Value>> {
            Box::pin(async { Ok(()) })
        }
        fn exit_code(&self) -> BoxFuture<'static, Result<i32, Value>> {
            match self.exit_code {
                Some(exit_code) => Box::pin(async move { Ok(exit_code) }),
                None => Box::pin(std::future::pending()),
            }
        }
    }

    /// Acts as the real CLI: `serve status --json` prints the config; `serve --https=<port> off`
    /// drops every handler on that port of the current name unless `--set-path` names one
    /// (serve_v2.go removeWebServe), and `serve --tcp=<port> off` drops that port's forward.
    struct FakeTailscale {
        answers: Mutex<Answers>,
        off_calls: Mutex<Vec<Vec<String>>>,
    }

    impl FakeTailscale {
        fn answer(&self, args: &[String]) -> Handle {
            let mut answers = self.answers.lock().unwrap();
            // `tailscale status --json` names the machine; `tailscale serve status --json` routes.
            if args[0] == "status" {
                return Handle {
                    stdout: json!({ "Self": { "DNSName": format!("{}.", answers.current_name) } })
                        .to_string(),
                    stderr: String::new(),
                    exit_code: Some(0),
                };
            }
            if !args.iter().any(|arg| arg == "status") {
                self.off_calls.lock().unwrap().push(args.to_vec());
                let option = |prefix: &str| args.iter().find_map(|arg| arg.strip_prefix(prefix));
                if !answers.off_ignored {
                    if let Some(port) = option("--tcp=") {
                        answers.tcp.remove(port);
                    }
                    if let Some(port) = option("--https=") {
                        let site = format!("{}:{port}", answers.current_name);
                        if let Some(handlers) = answers.web.get_mut(&site) {
                            handlers.retain(|mount, _| {
                                option("--set-path=").is_some_and(|path| path != mount)
                            });
                        }
                    }
                }
                return Handle {
                    stdout: String::new(),
                    stderr: String::new(),
                    exit_code: Some(answers.off_exit_code),
                };
            }
            let status = answers.status.clone().unwrap_or_else(|| {
                let tcp: BTreeMap<_, _> = answers
                    .tcp
                    .iter()
                    .map(|(port, forward)| (port, json!({ "TCPForward": forward })))
                    .collect();
                let web: BTreeMap<_, _> = answers
                    .web
                    .iter()
                    .map(|(host_port, handlers)| {
                        let handlers: BTreeMap<_, _> = handlers
                            .iter()
                            .map(|(mount, proxy)| (mount, json!({ "Proxy": proxy })))
                            .collect();
                        (host_port, json!({ "Handlers": handlers }))
                    })
                    .collect();
                Status {
                    stdout: json!({ "TCP": tcp, "Web": web }).to_string(),
                    ..Status::default()
                }
            });
            Handle {
                stdout: status.stdout,
                stderr: status.stderr,
                exit_code: (!answers.status_hangs).then_some(status.exit_code),
            }
        }
    }

    impl ChildProcessSpawner for FakeTailscale {
        fn spawn(
            &self,
            _command: String,
            args: Vec<String>,
            _cwd: Option<String>,
            _env: Option<HashMap<String, String>>,
            _extend_env: bool,
            _shell: bool,
            _force_kill_after_ms: u64,
        ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, Value>> {
            let handle = self.answer(&args);
            Box::pin(async move { Ok(Arc::new(handle) as Arc<dyn ChildProcessHandle>) })
        }
    }

    struct SpawnFails(Value);

    impl ChildProcessSpawner for SpawnFails {
        fn spawn(
            &self,
            _command: String,
            _args: Vec<String>,
            _cwd: Option<String>,
            _env: Option<HashMap<String, String>>,
            _extend_env: bool,
            _shell: bool,
            _force_kill_after_ms: u64,
        ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, Value>> {
            let cause = self.0.clone();
            Box::pin(async move { Err(cause) })
        }
    }

    async fn close_with(
        spawner: Arc<dyn ChildProcessSpawner>,
        port_free: bool,
    ) -> Result<(), String> {
        close_tailscale_serve_to(
            &desktop_and_local(),
            ServeTarget {
                host: "127.0.0.1",
                port: 3773,
            },
            |_, _| async move { port_free },
            spawner,
            "linux",
        )
        .await
        .map_err(|error| error.to_string())
    }

    struct Closed {
        result: Result<(), String>,
        web: Web,
        tcp: BTreeMap<String, String>,
        off_calls: Vec<Vec<String>>,
    }

    async fn close_when(answers: Answers, port_free: bool) -> Closed {
        let tailscale = Arc::new(FakeTailscale {
            answers: Mutex::new(answers),
            off_calls: Mutex::new(Vec::new()),
        });
        let result = close_with(Arc::clone(&tailscale) as _, port_free).await;
        let answers = tailscale.answers.lock().unwrap().clone();
        let off_calls = tailscale.off_calls.lock().unwrap().clone();
        Closed {
            result,
            web: answers.web,
            tcp: answers.tcp,
            off_calls,
        }
    }

    async fn close(answers: Answers) -> Closed {
        close_when(answers, true).await
    }

    fn with_status(stdout: &str, exit_code: i32, stderr: &str) -> Answers {
        Answers {
            status: Some(Status {
                stdout: stdout.to_string(),
                exit_code,
                stderr: stderr.to_string(),
            }),
            ..Answers::default()
        }
    }

    const NO_CALLS: Vec<Vec<String>> = Vec::new();

    #[tokio::test]
    async fn turns_off_only_the_tailscale_serve_routes_that_forward_here_and_refuses_to_start_if_one_stays()
     {
        // A route that shares the port with this server's stays, as does one to another loopback
        // address on the same port; a TCP forward here goes too.
        for mount in ["/t3", "/"] {
            let closed = close(Answers {
                web: web(&[(
                    "box.tailnet.ts.net:443",
                    &[
                        (mount, "http://127.0.0.1:3773"),
                        ("/dashboard", "http://127.0.0.1:9000"),
                        ("/other", "http://127.0.0.2:3773"),
                    ],
                )]),
                tcp: BTreeMap::from([("7000".to_string(), "127.0.0.1:3773".to_string())]),
                ..Answers::default()
            })
            .await;
            assert_eq!(closed.result, Ok(()));
            assert_eq!(
                closed.web,
                web(&[(
                    "box.tailnet.ts.net:443",
                    &[
                        ("/dashboard", "http://127.0.0.1:9000"),
                        ("/other", "http://127.0.0.2:3773"),
                    ],
                )])
            );
            assert_eq!(closed.tcp, BTreeMap::new());
            let set_path = format!("--set-path={mount}");
            assert_eq!(
                closed.off_calls,
                [
                    vec!["serve", "--tcp=7000", "off"],
                    vec!["serve", "--https=443", &set_path, "off"],
                ]
            );
        }
        // `off` acts on the current name: a route under a former one is left, with how to clear it,
        // while one under the current name goes even if a former name has routes too.
        let former = close(Answers {
            web: web(&[
                ("old.tailnet.ts.net:443", &[("/", "http://127.0.0.1:3773")]),
                ("new.tailnet.ts.net:443", &[("/", "http://127.0.0.1:9000")]),
            ]),
            current_name: "new.tailnet.ts.net".to_string(),
            ..Answers::default()
        })
        .await;
        assert_eq!(former.off_calls, NO_CALLS);
        assert_eq!(
            former.web["new.tailnet.ts.net:443"]["/"],
            "http://127.0.0.1:9000"
        );
        assert_includes(
            &former.result.unwrap_err(),
            "under old.tailnet.ts.net, a former name of this machine, which \"tailscale serve ... off\" cannot reach; run \"tailscale serve reset\"",
        );
        let current = close(Answers {
            web: web(&[
                ("old.tailnet.ts.net:443", &[("/", "http://127.0.0.1:9000")]),
                ("new.tailnet.ts.net:443", &[("/", "http://127.0.0.1:3773")]),
            ]),
            current_name: "new.tailnet.ts.net".to_string(),
            ..Answers::default()
        })
        .await;
        assert_eq!(current.result, Ok(()));
        assert_eq!(
            current.web,
            web(&[
                ("old.tailnet.ts.net:443", &[("/", "http://127.0.0.1:9000")]),
                ("new.tailnet.ts.net:443", &[]),
            ])
        );
        // A `localhost` target might reach another service on the other loopback, so it stays.
        let localhost = close(Answers {
            web: web(&[("box.tailnet.ts.net:443", &[("/", "http://localhost:3773")])]),
            ..Answers::default()
        })
        .await;
        assert_eq!(localhost.off_calls, NO_CALLS);
        assert_includes(
            &localhost.result.unwrap_err(),
            "its target localhost might be another service",
        );
        // Only a fresh read confirms the route is gone, whatever `off` exits with.
        for off_exit_code in [0, 1] {
            let stuck = close(Answers {
                off_ignored: true,
                off_exit_code,
                ..Answers::default()
            })
            .await;
            assert_includes(
                &stuck.result.unwrap_err(),
                "Tailscale Serve forwards port 443 at / here; turn it off with \"tailscale serve --https=443 --set-path=/ off\"",
            );
        }
        // Routes the server must not remove itself: a Service's, and a foreground command's.
        let owners = json!({
            "Foreground": {
                "session1": {
                    "Web": { "box:443": { "Handlers": { "/": { "Proxy": "http://127.0.0.1:3773" } } } },
                },
            },
            "Services": {
                "svc:t3": {
                    "Web": { "t3:443": { "Handlers": { "/t3": { "Proxy": "http://127.0.0.1:3773" } } } },
                },
            },
        });
        let owned = close(with_status(&owners.to_string(), 0, "")).await;
        assert_eq!(owned.off_calls, NO_CALLS);
        let message = owned.result.unwrap_err();
        assert_includes(
            &message,
            "stop the \"tailscale serve\" command that runs it",
        );
        assert_includes(
            &message,
            "\"tailscale serve --service=svc:t3 --https=443 --set-path=/t3 off\"",
        );
        // An answer that cannot be read might hide a mapping, so the server does not start.
        let dial_failure = |reason: &str| {
            format!(
                "Failed to connect to local Tailscale daemon for /localapi/v0/serve-config; not running? Error: dial unix /var/run/tailscale/tailscaled.sock: connect: {reason}"
            )
        };
        for answers in [
            with_status("", 1, "something unexpected"),
            with_status("not json", 0, ""),
            with_status("", 1, "Access denied: serve config denied"),
            with_status("", 1, &dial_failure("permission denied")),
        ] {
            assert_includes(
                &close(answers).await.result.unwrap_err(),
                "does not start until Tailscale Serve can be checked",
            );
        }
        // Tailscale down, logged out, or not installed forwards nothing now.
        for stderr in [
            dial_failure("connection refused").as_str(),
            "NeedsLogin: not logged in",
            r#"Get "http://local-tailscaled.sock/localapi/v0/serve-config": open \\.\pipe\ProtectedPrefix\Administrators\Tailscale\tailscaled: The system cannot find the file specified."#,
        ] {
            assert_eq!(close(with_status("", 1, stderr)).await.result, Ok(()));
        }
        let platform_error = |tag: &str| {
            Arc::new(SpawnFails(json!({
                "_tag": "PlatformError",
                "reason": { "_tag": tag, "module": "ChildProcess", "method": "spawn" },
            })))
        };
        assert_eq!(close_with(platform_error("NotFound"), true).await, Ok(()));
        // Node throws this instead when PATH ends in a file.
        let not_a_directory = SpawnFails(json!({ "code": "ENOTDIR" }));
        assert_eq!(close_with(Arc::new(not_a_directory), true).await, Ok(()));
        // A CLI that is there but will not run might still front a daemon with a mapping.
        assert!(
            close_with(platform_error("PermissionDenied"), true)
                .await
                .is_err()
        );
        // Another app holds the port: its route is not ours, and it could let go before the bind.
        let held = close_when(Answers::default(), false).await;
        assert_eq!(held.off_calls, NO_CALLS);
        assert_includes(
            &held.result.unwrap_err(),
            "while it cannot bind 127.0.0.1:3773",
        );
    }

    // Part of the TS case above, on its own because it waits out the command timeout.
    #[tokio::test(start_paused = true)]
    async fn a_tailscale_that_never_answers_is_not_read_as_nothing_to_close() {
        let hung = close(Answers {
            status_hangs: true,
            ..Answers::default()
        })
        .await;
        assert_includes(&hung.result.unwrap_err(), "Tailscale did not answer");
    }
}

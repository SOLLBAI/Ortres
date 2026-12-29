//! Port of `apps/server/src/cli/pair.ts`: a pairing token for a server that runs, as a QR code.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ortres_shared::dev_home::resolve_worktree_t3_home;
use ortres_shared::host_classification::{
    format_host_for_url, is_shared_address_space_host, is_wildcard_host,
};
use ortres_shared::host_process;
use ortres_shared::js_text::js_trim;
use ortres_shared::qr_code::{QrCode, QrCodeEcc};
use ortres_shared::remote::{build_pairing_app_link, set_pairing_token_on_url};
use reqwest::Url;
use serde_json::Value;

use super::Failure;
use super::auth::scopes;
use super::home::{Home, Host, refuse_managed_policy};
use super::parse::Invocation;
use super::sign_in::{SignIn, millis};
use crate::auth::cli_channel::CliCall;
use crate::cli::invocation::host_shell_word;
use crate::direct_endpoints::{
    NetworkInterfacesMap, is_loopback_host, is_virtual_interface, is_windows_host_adapter_mac,
};
use crate::environment::server_environment::ORCHESTRATION_PROTOCOL_VERSION;
use crate::forge::tailscale::dialed_host_port::{
    ServeRootHolderKind, read_tailscale_serve_root_holder, read_tailscale_serve_root_holders,
};
use crate::forge::tailscale::read_tailscale_status::{
    EnsureServeError, build_tailscale_https_base_url, ensure_tailscale_serve, read_tailscale_status,
};
use crate::forge::tailscale::tailscale::{
    DEFAULT_TAILSCALE_SERVE_PORT, TailscaleCommandError, TailscaleStderrDiagnostic,
};
use crate::net::is_private_network_address;
use crate::process::node_child_process_spawner::NodeChildProcessSpawner;
use crate::process_runner::ChildProcessSpawner;
use crate::server_runtime_state::{
    PersistedServerRuntimeState, is_process_alive, read_persisted_server_runtime_state,
};
use crate::without_node::facts::network_interfaces;

const PROBE_TIMEOUT: Duration = Duration::from_millis(2_500);
/// Tailscale's first HTTPS request may take seconds to provision a certificate.
const TAILSCALE_PROBE_ATTEMPTS: usize = 5;
const TAILSCALE_PROBE_RETRY_DELAY: Duration = Duration::from_secs(1);
const QR_MARGIN: i32 = 2;

/// The part of `ExecutionEnvironmentDescriptor` that pairing reads.
#[derive(Debug)]
struct Descriptor {
    environment_id: String,
    label: String,
    server_version: String,
    protocol: i64,
}

impl Descriptor {
    fn read(value: &Value) -> Option<Self> {
        let text = |name: &str| {
            let text = js_trim(value.get(name)?.as_str()?);
            (!text.is_empty()).then(|| text.to_owned())
        };
        Some(Self {
            environment_id: text("environmentId")?,
            label: text("label")?,
            server_version: text("serverVersion")?,
            protocol: match value.get("orchestrationProtocolVersion") {
                Some(version) => version.as_i64()?,
                // From before there was a version.
                None => 1,
            },
        })
    }
}

enum Probe {
    Server(Descriptor),
    Unreachable,
    NotAServer,
}

async fn probe(http: &reqwest::Client, base_url: &str) -> Probe {
    let url = Url::parse(base_url).and_then(|url| url.join("/.well-known/t3/environment"));
    let Ok(url) = url else {
        return Probe::Unreachable;
    };
    let Ok(reply) = http.get(url).timeout(PROBE_TIMEOUT).send().await else {
        return Probe::Unreachable;
    };
    // A gateway's error can come from an old proxy route, which pairing may repair.
    if matches!(reply.status().as_u16(), 502..=504) {
        return Probe::Unreachable;
    }
    if !reply.status().is_success() {
        return Probe::NotAServer;
    }
    let body = reply.bytes().await.ok();
    let body = body.and_then(|body| serde_json::from_slice(&body).ok());
    match body.as_ref().and_then(Descriptor::read) {
        Some(descriptor) => Probe::Server(descriptor),
        None => Probe::NotAServer,
    }
}

pub async fn is_server(http: &reqwest::Client, base_url: &str) -> bool {
    matches!(probe(http, base_url).await, Probe::Server(_))
}

struct Target {
    home: Home,
    is_dev: bool,
    state: PersistedServerRuntimeState,
    descriptor: Descriptor,
}

/// In a linked worktree only its own `.t3` counts: a token of this checkout's version must not
/// migrate the database of the installed app.
async fn discover(
    http: &reqwest::Client,
    host: &Host,
    given: Option<&str>,
) -> Result<Target, Failure> {
    let worktree = if given.is_none() {
        resolve_worktree_t3_home(&host.working_directory)
    } else {
        None
    };
    let is_worktree = worktree.is_some();
    let base_dir = match worktree {
        Some(folder) => folder,
        None => Home::find(host, given)?.base_dir,
    };
    let mut checked: Vec<PathBuf> = Vec::new();
    for variant in ["userdata", "dev"] {
        let home = Home {
            state_dir: base_dir.join(variant),
            base_dir: base_dir.clone(),
        };
        let path = home.runtime_state();
        // Another server may have a dead one's port by now.
        let state =
            read_persisted_server_runtime_state(&path).filter(|state| is_process_alive(state.pid));
        checked.push(path);
        let Some(state) = state else {
            continue;
        };
        if let Probe::Server(descriptor) = probe(http, &state.origin).await {
            return Ok(Target {
                home,
                is_dev: variant == "dev",
                state,
                descriptor,
            });
        }
    }
    let args = given.map_or_else(Vec::new, |folder| vec!["--base-dir", folder]);
    Err(Failure::from(no_server(
        &checked,
        is_worktree,
        &host.command("serve", &args),
        &host.command("connect", &args),
    )))
}

fn no_server(checked: &[PathBuf], is_worktree: bool, serve: &str, connect: &str) -> String {
    let mut lines = vec!["No running Ortres server found.".to_owned()];
    let checked = checked.iter();
    lines.extend(checked.map(|path| format!("  checked {}", path.display())));
    if is_worktree {
        let hint = "In a linked worktree, pass --base-dir to pair with a server outside it.";
        lines.push(hint.to_owned());
    }
    lines.push(format!(
        "Start one with `{serve}`, or connect this machine with Ortres Connect: `{connect}`."
    ));
    lines.join("\n")
}

/// `resolveHeadlessConnectionHost`: the address that other devices reach this server at.
fn connection_host(
    host: Option<&str>,
    interfaces: &NetworkInterfacesMap,
    is_private_only: bool,
    platform: &str,
) -> String {
    let plain = |host: &str| {
        let inner = host
            .strip_prefix('[')
            .and_then(|host| host.strip_suffix(']'));
        inner.unwrap_or(host).to_owned()
    };
    let loopback = || match host.map(plain).as_deref() {
        Some("::") => "::1".to_owned(),
        _ => "127.0.0.1".to_owned(),
    };
    let Some(host) = host.filter(|host| !host.is_empty()) else {
        return loopback();
    };
    if !is_wildcard_host(Some(host)) {
        return plain(host);
    }
    let entries: Vec<_> = interfaces
        .iter()
        .filter(|(name, _)| !(is_private_only && is_virtual_interface(name, platform)))
        .flat_map(|(_, entries)| entries)
        .filter(|entry| !entry.internal)
        .collect();
    let reaches_devices = |address: &str, mac: &str| {
        let is_private = address.parse().is_ok_and(is_private_network_address);
        is_private && !(platform == "win32" && is_windows_host_adapter_mac(mac))
    };
    let ipv4: Vec<_> = entries
        .iter()
        .filter(|entry| entry.family == "IPv4")
        .filter(|entry| !is_private_only || reaches_devices(&entry.address, &entry.mac))
        .collect();
    // A tailnet address reaches fewer devices than the one of the local network.
    let nearest = ipv4
        .iter()
        .find(|entry| is_private_only && !is_shared_address_space_host(&entry.address));
    if let Some(entry) = nearest.or_else(|| ipv4.first()) {
        return entry.address.clone();
    }
    if is_private_only {
        return loopback();
    }
    let ipv6 = entries.iter().find(|entry| entry.family == "IPv6");
    ipv6.map_or_else(loopback, |entry| plain(&entry.address))
}

struct Tailscale {
    spawner: Arc<dyn ChildProcessSpawner>,
    http: reqwest::Client,
    serve_port: u16,
}

/// What Tailscale Serve proxies to: `None` for its host stands for this machine.
fn local_target(state: &PersistedServerRuntimeState) -> Result<(u16, Option<String>), Failure> {
    let not_valid = || Failure::from("The running server recorded no valid address.".to_owned());
    if let Some(dev_url) = &state.dev_url {
        let url = Url::parse(dev_url).map_err(|_| not_valid())?;
        if url.scheme() != "http" {
            return Err(Failure::from(format!(
                "Tailscale Serve can only proxy plain-HTTP local targets, and this dev server runs at {dev_url}. Pair without --tailscale instead."
            )));
        }
        let host = url.host_str().filter(|host| !is_loopback_host(Some(host)));
        return Ok((url.port().unwrap_or(80), host.map(str::to_owned)));
    }
    let port = u16::try_from(state.port).map_err(|_| not_valid())?;
    let host = state.host.as_deref();
    let host = host.filter(|host| !is_wildcard_host(Some(host)));
    Ok((port, host.map(format_host_for_url)))
}

impl Tailscale {
    fn occupied(&self) -> Failure {
        Failure::from(format!(
            "HTTPS port {} on the tailnet already serves something that is not an Ortres server. Pass --tailscale-serve-port to publish this one on another port.",
            self.serve_port
        ))
    }

    fn check_environment(&self, found: &Descriptor, target: &Target) -> Result<(), Failure> {
        if found.environment_id == target.descriptor.environment_id {
            return Ok(());
        }
        Err(Failure::from(format!(
            "Tailscale Serve on HTTPS port {} already fronts a different Ortres server. Pass --tailscale-serve-port to publish this one on another port.",
            self.serve_port
        )))
    }

    async fn holder(&self, host: &str, port: u16) -> Result<ServeRootHolderKind, Failure> {
        let holders = read_tailscale_serve_root_holders(
            Arc::clone(&self.spawner),
            host_process::platform(),
            self.serve_port,
            host,
            u32::from(port),
        );
        let holders = holders.await.map_err(|_| unavailable())?;
        let has_listener = |port: u32, host: &str| {
            let host = host.to_owned();
            async move {
                let Ok(port) = u16::try_from(port) else {
                    return false;
                };
                let net = ortres_shared::net::make();
                net.has_listener_on_host(port, &host).await
            }
        };
        Ok(read_tailscale_serve_root_holder(holders, has_listener).await)
    }

    fn serve_failed(&self, error: &EnsureServeError, host: Option<&str>) -> Failure {
        let diagnostic = match error {
            EnsureServeError::Command(TailscaleCommandError::Exit(exit)) => {
                exit.stderr_diagnostic.as_ref()
            }
            _ => None,
        };
        let serve_port = self.serve_port;
        Failure::from(match (diagnostic, host) {
            (Some(TailscaleStderrDiagnostic::UnsupportedTarget), Some(host)) => format!(
                "This Tailscale install can only proxy to localhost, and the server listens on {host}. Restart it with `--host 127.0.0.1` or `--host 0.0.0.0`, then run this command again."
            ),
            // Only on Linux has Tailscale an operator.
            (Some(TailscaleStderrDiagnostic::PermissionDenied), _) if cfg!(target_os = "linux") => {
                "Tailscale refused the Serve config because this user is not its operator. Run `sudo tailscale set --operator=$USER` once, then run this command again.".to_owned()
            }
            _ => format!(
                "tailscale serve failed for HTTPS port {serve_port}. Run `tailscale serve --https={serve_port} --bg <local-url>` by hand to see why."
            ),
        })
    }

    /// Publishes `target`, unless its route is there already, and gives its address and notes.
    async fn publish(&self, target: &Target) -> Result<(String, Vec<String>), Failure> {
        let platform = host_process::platform();
        let status = read_tailscale_status(Arc::clone(&self.spawner), platform).await;
        let status = status.map_err(|_| unavailable())?;
        let Some(name) = status.magic_dns_name else {
            return Err(Failure::from(
                "This machine has no MagicDNS name. Run `tailscale up` and enable MagicDNS."
                    .to_owned(),
            ));
        };
        if status.https_serve_enabled == Some(false) {
            return Err(Failure::from(
                "Tailscale Serve is not enabled on your tailnet. Enable HTTPS certificates at https://login.tailscale.com/admin/dns, then run this command again."
                    .to_owned(),
            ));
        }
        let base_url = build_tailscale_https_base_url(&name, Some(self.serve_port));
        match probe(&self.http, &base_url).await {
            Probe::NotAServer => return Err(self.occupied()),
            Probe::Server(found) => {
                self.check_environment(&found, target)?;
                // A dev backend answers there too, but `/pair` is at its web server.
                if target.state.dev_url.is_none() {
                    return Ok((base_url, Vec::new()));
                }
            }
            Probe::Unreachable => {}
        }

        let (port, host) = local_target(&target.state)?;
        // The probe also fails where this machine cannot reach its own name.
        let plain = host.as_deref().unwrap_or("127.0.0.1");
        let holder = self.holder(plain.trim_matches(['[', ']']), port).await?;
        if matches!(holder, ServeRootHolderKind::Other) {
            return Err(self.occupied());
        }
        ensure_tailscale_serve(
            Arc::clone(&self.spawner),
            platform,
            port,
            Some(self.serve_port),
            host.as_deref(),
        )
        .await
        .map_err(|error| self.serve_failed(&error, host.as_deref()))?;
        let mut notes = vec![format!(
            "Tailscale Serve now maps {base_url} to this server and persists across restarts. Remove it with `tailscale serve --https={} --set-path=/ off`.",
            self.serve_port
        )];
        for _ in 0..TAILSCALE_PROBE_ATTEMPTS {
            if let Probe::Server(found) = probe(&self.http, &base_url).await {
                self.check_environment(&found, target)?;
                return Ok((base_url, notes));
            }
            tokio::time::sleep(TAILSCALE_PROBE_RETRY_DELAY).await;
        }
        let waits = "The HTTPS endpoint has not answered yet. First use can take a moment while Tailscale provisions certificates.";
        notes.push(waits.to_owned());
        Ok((base_url, notes))
    }
}

fn unavailable() -> Failure {
    Failure::from(
        "Could not talk to Tailscale. Is tailscaled running? Try `tailscale status`.".to_owned(),
    )
}

/// Without Tailscale: the address of the server, and what to know about it.
fn direct(state: &PersistedServerRuntimeState, is_dev: bool) -> (String, Vec<&'static str>) {
    let is_private_only = state.private_network_only == Some(true);
    let base_url = state.dev_url.clone().unwrap_or_else(|| {
        let interfaces = if is_wildcard_host(state.host.as_deref()) {
            network_interfaces()
        } else {
            NetworkInterfacesMap::default()
        };
        let host = connection_host(
            state.host.as_deref(),
            &interfaces,
            is_private_only,
            host_process::platform(),
        );
        format!("http://{}:{}", format_host_for_url(&host), state.port)
    });
    let url = Url::parse(&base_url).ok();
    let mut notes = Vec::new();
    if is_loopback_host(url.as_ref().and_then(Url::host_str)) {
        notes.push("This URL is only reachable from this machine. To reach it from your other devices, run `t3 up`, or re-run with --tailscale.");
    } else if is_private_only {
        notes.push("This URL works only from this machine's local network. From elsewhere, re-run with --tailscale or use Ortres Connect.");
    }
    if is_dev && state.dev_url.is_none() {
        notes.push("This dev server did not record its web URL; restart it so pairing can go through the web origin.");
    }
    (base_url, notes)
}

/// `renderTerminalQrCode`.
fn qr_code(text: &str) -> Result<String, Failure> {
    let code = QrCode::encode_text(text, QrCodeEcc::Medium).map_err(|error| error.to_string())?;
    let rows = (-QR_MARGIN..code.size() + QR_MARGIN).step_by(2).map(|y| {
        let cells = (-QR_MARGIN..code.size() + QR_MARGIN).map(|x| {
            match (code.get_module(x, y), code.get_module(x, y + 1)) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                (false, false) => ' ',
            }
        });
        cells.collect::<String>()
    });
    Ok(rows.collect::<Vec<_>>().join("\n"))
}

/// What a printed token belongs to. No `Debug`, for the token.
struct Issued<'a> {
    label: &'a str,
    origin: &'a str,
    base_url: &'a str,
    token: &'a str,
    expires_at: &'a str,
}

/// `formatPairOutput`.
fn pairing_text(issued: &Issued<'_>, notes: &[String]) -> Result<String, Failure> {
    let mut url = Url::parse(issued.base_url).map_err(|error| error.to_string())?;
    url.set_path("/pair");
    let url = set_pairing_token_on_url(&url, issued.token).to_string();
    let mut lines = vec![
        format!("Pairing with {} ({}).", issued.label, issued.origin),
        String::new(),
        qr_code(&url)?,
        String::new(),
        format!("Pairing URL: {url}"),
        format!("App link: {}", build_pairing_app_link(&url)),
        format!("Token: {}", issued.token),
        format!("Expires: {}", issued.expires_at),
    ];
    for note in notes {
        lines.extend([String::new(), format!("Note: {note}")]);
    }
    lines.push(String::new());
    Ok(lines.join("\n"))
}

fn other_protocol(server: &Descriptor, base_dir: Option<&str>) -> Failure {
    let version = &server.server_version;
    let folder = base_dir.map_or_else(String::new, |folder| {
        let word = host_shell_word(host_process::platform(), folder);
        format!(" --base-dir {word}")
    });
    Failure::from(format!(
        "The running Ortres server ({version}) speaks orchestration protocol {}, but this CLI speaks protocol {ORCHESTRATION_PROTOCOL_VERSION}.\nPair with the matching CLI instead: `npx t3@{version} pair{folder}`.",
        server.protocol
    ))
}

pub async fn run(invocation: &Invocation, host: &Host) -> Result<(), Failure> {
    let given = invocation.flag("base-dir");
    let given = given.filter(|folder| !js_trim(folder).is_empty());
    let http = reqwest::Client::builder().no_proxy().build();
    let http = http.map_err(|error| error.to_string())?;
    let target = discover(&http, host, given).await?;
    let descriptor = &target.descriptor;
    // Each protocol has a database of its own, so this must not even open the other's.
    if descriptor.protocol != i64::from(ORCHESTRATION_PROTOCOL_VERSION) {
        return Err(other_protocol(descriptor, given));
    }
    refuse_managed_policy().await?;
    let (base_url, notes) = if invocation.is_on("tailscale") {
        let tailscale = Tailscale {
            spawner: Arc::new(NodeChildProcessSpawner::default()),
            http,
            serve_port: invocation
                .port("tailscale-serve-port")
                .unwrap_or(DEFAULT_TAILSCALE_SERVE_PORT),
        };
        tailscale.publish(&target).await?
    } else {
        let (base_url, notes) = direct(&target.state, target.is_dev);
        (base_url, notes.into_iter().map(str::to_owned).collect())
    };

    let port = u16::try_from(target.state.port).unwrap_or_default();
    let sign_in = SignIn::open(&target.home, port).await?;
    let label = invocation.flag("label").unwrap_or("t3 pair");
    let issued = sign_in
        .call(CliCall::CreatePairingLink {
            scopes: scopes(invocation),
            label: Some(label.to_owned()),
            ttl_ms: millis(invocation.duration("ttl")),
        })
        .await?;
    let text = |name: &str| issued[name].as_str().unwrap_or_default();
    let issued = Issued {
        label: &descriptor.label,
        origin: &target.state.origin,
        base_url: &base_url,
        token: text("credential"),
        expires_at: text("expiresAt"),
    };
    println!("{}", pairing_text(&issued, &notes)?);
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "pair_tests.rs"]
mod tests;

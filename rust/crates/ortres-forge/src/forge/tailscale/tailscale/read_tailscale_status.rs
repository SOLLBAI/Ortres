#![allow(dead_code, clippy::result_large_err)]

//! Port of `packages/tailscale/src/tailscale.ts` lines 307–607 (part 2 of 5).
//!
//! Declarations: `readTailscaleStatus`, `TailscaleExitNodeJson`,
//! `decodeTailscaleExitNodeJson`, `TailscaleExitNode`, `parseTailscaleExitNode`,
//! `peer`, `dnsLabel`, `hostName`, `readTailscaleExitNode`,
//! `TailscalePrefsJson`, `decodeTailscalePrefsJson`, `parseTailscaleSshEnabled`,
//! `readTailscaleSshEnabled`, `buildTailscaleHttpsBaseUrl`, `runTailscaleCommand`,
//! `TailscaleServeHttpsDisabledError`, `ensureTailscaleServe`,
//! `TailscaleServeRoute`. Depends on part 1 (`mod.rs`, #2143) for the shared
//! errors/status/spawner; the remaining declarations (lines 608–781) belong to
//! part 3. `reaches`/`expandProxy` are included as slice-local helpers.

use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::forge::tailscale::tailscale::{
    DEFAULT_TAILSCALE_SERVE_PORT, TAILSCALE_KILL_GRACE, TAILSCALE_SERVE_TIMEOUT,
    TailscaleCommandError, TailscaleCommandExitError, TailscaleCommandOutputError,
    TailscaleCommandSpawnError, TailscaleCommandTimeoutError, TailscaleStatus,
    parse_tailscale_status, read_tailscale_output, stderr_diagnostic_of,
    tailscale_command_for_platform,
};
use crate::process_runner::ChildProcessSpawner;

/// `readTailscaleStatus`.
pub async fn read_tailscale_status(
    spawner: Arc<dyn ChildProcessSpawner>,
    platform: &str,
) -> Result<TailscaleStatus, TailscaleCommandError> {
    let raw = read_tailscale_output(
        spawner,
        platform,
        crate::forge::tailscale::tailscale::TailscaleSubcommand::Status,
        &["status".to_string(), "--json".to_string()],
    )
    .await?;
    parse_tailscale_status(&raw).map_err(|error| {
        TailscaleCommandError::Output(Box::new(TailscaleCommandOutputError {
            tag: "TailscaleCommandOutputError",
            executable: tailscale_command_for_platform(platform).to_string(),
            subcommand: "status".to_string(),
            argument_count: 2,
            cause: serde_json::json!({ "message": error.message() }),
        }))
    })
}

/// `TailscaleExitNodeJson` (lines 311–323).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TailscaleExitNodeJson {
    #[serde(
        rename = "ExitNodeStatus",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub exit_node_status: Option<Option<ExitNodeStatusJson>>,
    #[serde(rename = "Peer", default, skip_serializing_if = "Option::is_none")]
    pub peer: Option<Option<std::collections::BTreeMap<String, PeerJson>>>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ExitNodeStatusJson {
    #[serde(rename = "Online", default, skip_serializing_if = "Option::is_none")]
    pub online: Option<Option<Value>>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PeerJson {
    #[serde(rename = "ExitNode", default, skip_serializing_if = "Option::is_none")]
    pub exit_node: Option<Option<Value>>,
    #[serde(rename = "HostName", default, skip_serializing_if = "Option::is_none")]
    pub host_name: Option<Option<Value>>,
    #[serde(rename = "DNSName", default, skip_serializing_if = "Option::is_none")]
    pub dns_name: Option<Option<Value>>,
}

/// `decodeTailscaleExitNodeJson`.
pub fn decode_tailscale_exit_node_json(json: &str) -> Result<TailscaleExitNodeJson, String> {
    serde_json::from_str(json).map_err(|e| e.to_string())
}

/// `TailscaleExitNode`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TailscaleExitNode {
    pub name: Option<String>,
    pub online: bool,
}

/**
 * `ExitNodeStatus` is present only while an exit node is in use, but it has no
 * name. The name comes from the peer marked `ExitNode: true`.
 */
pub fn parse_tailscale_exit_node(
    raw_status_json: &str,
) -> Result<Option<TailscaleExitNode>, String> {
    let parsed = decode_tailscale_exit_node_json(raw_status_json)?;
    let status = parsed.exit_node_status.flatten();
    let Some(status) = status else {
        return Ok(None);
    };
    let peers = parsed.peer.flatten();
    let peer = peers.as_ref().and_then(|peers| {
        peers
            .values()
            .find(|candidate| candidate.exit_node == Some(Some(Value::Bool(true))))
    });
    // The DNS label is the tailnet machine name; HostName is the OS name and ignores renames.
    let dns_label = match peer
        .and_then(|peer| peer.dns_name.as_ref())
        .and_then(|value| value.as_ref())
        .and_then(Value::as_str)
    {
        Some(text) => text.split('.').next().unwrap_or("").to_string(),
        None => String::new(),
    };
    let host_name = match peer
        .and_then(|peer| peer.host_name.as_ref())
        .and_then(|value| value.as_ref())
        .and_then(Value::as_str)
    {
        Some(text) => text.trim().to_string(),
        None => String::new(),
    };
    let name = if !dns_label.is_empty() {
        Some(dns_label)
    } else if !host_name.is_empty() {
        Some(host_name)
    } else {
        None
    };
    Ok(Some(TailscaleExitNode {
        name,
        online: status.online.flatten() == Some(Value::Bool(true)),
    }))
}

/// `readTailscaleExitNode`.
pub async fn read_tailscale_exit_node(
    spawner: Arc<dyn ChildProcessSpawner>,
    platform: &str,
) -> Result<Option<TailscaleExitNode>, TailscaleCommandError> {
    let raw = read_tailscale_output(
        spawner,
        platform,
        crate::forge::tailscale::tailscale::TailscaleSubcommand::Status,
        &["status".to_string(), "--json".to_string()],
    )
    .await?;
    parse_tailscale_exit_node(&raw).map_err(|message| {
        TailscaleCommandError::Output(Box::new(TailscaleCommandOutputError {
            tag: "TailscaleCommandOutputError",
            executable: tailscale_command_for_platform(platform).to_string(),
            subcommand: "status".to_string(),
            argument_count: 2,
            cause: serde_json::json!({ "message": message }),
        }))
    })
}

/// `TailscalePrefsJson` (lines 362–365).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TailscalePrefsJson {
    #[serde(rename = "RunSSH", default, skip_serializing_if = "Option::is_none")]
    pub run_ssh: Option<Option<Value>>,
    #[serde(
        rename = "WantRunning",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub want_running: Option<Option<Value>>,
}

/// `decodeTailscalePrefsJson`.
pub fn decode_tailscale_prefs_json(json: &str) -> Result<TailscalePrefsJson, String> {
    serde_json::from_str(json).map_err(|e| e.to_string())
}

/**
 * `tailscale status --json` does not report this for the local node. `tailscale
 * down` clears WantRunning but keeps RunSSH, so check both.
 */
pub fn parse_tailscale_ssh_enabled(raw_prefs_json: &str) -> Result<bool, String> {
    let prefs = decode_tailscale_prefs_json(raw_prefs_json)?;
    Ok(prefs.run_ssh.flatten() == Some(Value::Bool(true))
        && prefs.want_running.flatten() != Some(Value::Bool(false)))
}

/// `readTailscaleSshEnabled`.
pub async fn read_tailscale_ssh_enabled(
    spawner: Arc<dyn ChildProcessSpawner>,
    platform: &str,
) -> Result<bool, TailscaleCommandError> {
    let raw = read_tailscale_output(
        spawner,
        platform,
        crate::forge::tailscale::tailscale::TailscaleSubcommand::Debug,
        &["debug".to_string(), "prefs".to_string()],
    )
    .await?;
    parse_tailscale_ssh_enabled(&raw).map_err(|message| {
        TailscaleCommandError::Output(Box::new(TailscaleCommandOutputError {
            tag: "TailscaleCommandOutputError",
            executable: tailscale_command_for_platform(platform).to_string(),
            subcommand: "debug".to_string(),
            argument_count: 2,
            cause: serde_json::json!({ "message": message }),
        }))
    })
}

/// `buildTailscaleHttpsBaseUrl({ magicDnsName, servePort? })`.
pub fn build_tailscale_https_base_url(magic_dns_name: &str, serve_port: Option<u16>) -> String {
    let serve_port = serve_port.unwrap_or(DEFAULT_TAILSCALE_SERVE_PORT);
    if serve_port == DEFAULT_TAILSCALE_SERVE_PORT {
        format!("https://{magic_dns_name}/")
    } else {
        format!("https://{magic_dns_name}:{serve_port}/")
    }
}

/// `runTailscaleCommand`: drains stdout, collects stderr, checks exit code, with timeout.
pub async fn run_tailscale_command(
    spawner: Arc<dyn ChildProcessSpawner>,
    platform: &str,
    args: &[String],
    timeout_duration: Duration,
) -> Result<(), TailscaleCommandError> {
    let executable = tailscale_command_for_platform(platform).to_string();
    let argument_count = args.len();
    let context = || (executable.clone(), "serve".to_string(), argument_count);
    let run = async {
        let child = spawner
            .spawn(
                executable.clone(),
                args.to_vec(),
                None,
                None,
                false,
                false,
                TAILSCALE_KILL_GRACE.as_millis() as u64,
            )
            .await
            .map_err(|cause| {
                let (executable, subcommand, argument_count) = context();
                TailscaleCommandError::Spawn(Box::new(TailscaleCommandSpawnError {
                    tag: "TailscaleCommandSpawnError",
                    executable,
                    subcommand,
                    argument_count,
                    cause,
                }))
            })?;
        // An unread stdout pipe fills on a long success summary and blocks the child before it exits.
        let drain = async {
            let mut stream = child.stdout();
            while let Some(chunk) = stream.next().await {
                chunk?;
            }
            Ok::<(), Value>(())
        };
        let collect = async {
            let mut stream = child.stderr();
            let mut bytes = Vec::new();
            while let Some(chunk) = stream.next().await {
                bytes.extend_from_slice(&chunk?);
            }
            Ok::<String, Value>(String::from_utf8_lossy(&bytes).into_owned())
        };
        let ((), stderr, exit_code) =
            tokio::try_join!(drain, collect, async { child.exit_code().await }).map_err(
                |cause| {
                    let (executable, subcommand, argument_count) = context();
                    TailscaleCommandError::Output(Box::new(TailscaleCommandOutputError {
                        tag: "TailscaleCommandOutputError",
                        executable,
                        subcommand,
                        argument_count,
                        cause,
                    }))
                },
            )?;
        if exit_code != 0 {
            let (executable, subcommand, argument_count) = context();
            return Err(TailscaleCommandError::Exit(Box::new(
                TailscaleCommandExitError {
                    tag: "TailscaleCommandExitError",
                    executable,
                    subcommand,
                    argument_count,
                    exit_code,
                    stdout_length: None,
                    stderr_length: stderr.encode_utf16().count(),
                    stderr_diagnostic: stderr_diagnostic_of(&stderr),
                },
            )));
        }
        Ok(())
    };
    match tokio::time::timeout(timeout_duration, run).await {
        Ok(result) => result,
        Err(_) => {
            let (executable, subcommand, argument_count) = context();
            Err(TailscaleCommandTimeoutError {
                tag: "TailscaleCommandTimeoutError",
                executable,
                subcommand,
                argument_count,
                timeout_ms: timeout_duration.as_millis() as u64,
                cause: serde_json::json!({ "name": "TimeoutError" }),
            }
            .into())
        }
    }
}

/// `TailscaleServeHttpsDisabledError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TailscaleServeHttpsDisabledError;

impl TailscaleServeHttpsDisabledError {
    pub fn message(&self) -> &'static str {
        "Tailscale Serve needs HTTPS enabled on the tailnet. Enable HTTPS certificates at https://login.tailscale.com/admin/dns."
    }
}

impl std::fmt::Display for TailscaleServeHttpsDisabledError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for TailscaleServeHttpsDisabledError {}

/// `ensureTailscaleServe` error union.
#[derive(Debug, Clone, PartialEq)]
pub enum EnsureServeError {
    Command(TailscaleCommandError),
    HttpsDisabled(TailscaleServeHttpsDisabledError),
}

impl std::fmt::Display for EnsureServeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Command(error) => error.fmt(formatter),
            Self::HttpsDisabled(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for EnsureServeError {}

pub async fn ensure_tailscale_serve(
    spawner: Arc<dyn ChildProcessSpawner>,
    platform: &str,
    local_port: u16,
    serve_port: Option<u16>,
    local_host: Option<&str>,
) -> Result<(), EnsureServeError> {
    // Without the capability `tailscale serve` prints an enablement notice and exits 0, or blocks on
    // it, having configured nothing either way.
    let status = read_tailscale_status(Arc::clone(&spawner), platform)
        .await
        .ok();
    if let Some(status) = &status
        && status.https_serve_enabled == Some(false)
    {
        return Err(EnsureServeError::HttpsDisabled(
            TailscaleServeHttpsDisabledError,
        ));
    }
    let serve_port = serve_port.unwrap_or(DEFAULT_TAILSCALE_SERVE_PORT);
    let local_host = local_host.unwrap_or("127.0.0.1");
    let args = vec![
        "serve".to_string(),
        "--bg".to_string(),
        format!("--https={serve_port}"),
        format!("http://{local_host}:{local_port}"),
    ];
    run_tailscale_command(spawner, platform, &args, TAILSCALE_SERVE_TIMEOUT)
        .await
        .map_err(EnsureServeError::Command)
}

/// `TailscaleServeRoute` (lines 488–497).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TailscaleServeRoute {
    #[serde(rename = "servePort")]
    pub serve_port: u16,
    pub mount: Option<String>,
    /// The machine name a web route serves under.
    pub host: Option<String>,
    /// A target, such as a name, that may dial this server or another service on the same port.
    pub ambiguous: Option<String>,
    /// The Tailscale Service it belongs to, or `foreground` for a `tailscale serve` still running.
    pub owner: Option<String>,
}

/// The `tailscale` arguments that turn `route` off.
pub fn tailscale_serve_off_args(route: &TailscaleServeRoute) -> Option<Vec<String>> {
    if route.owner.as_deref() == Some("foreground") {
        return None;
    }
    let mut args = vec!["serve".to_string()];
    if let Some(owner) = &route.owner {
        args.push(format!("--service={owner}"));
    }
    match &route.mount {
        None => args.push(format!("--tcp={}", route.serve_port)),
        Some(mount) => {
            args.push(format!("--https={}", route.serve_port));
            args.push(format!("--set-path={mount}"));
        }
    }
    args.push("off".to_string());
    Some(args)
}

/// Removes the web handler at `mount` on `servePort`.
pub async fn disable_tailscale_serve(
    spawner: Arc<dyn ChildProcessSpawner>,
    platform: &str,
    serve_port: Option<u16>,
    mount: Option<&str>,
) -> Result<(), TailscaleCommandError> {
    let route = TailscaleServeRoute {
        serve_port: serve_port.unwrap_or(DEFAULT_TAILSCALE_SERVE_PORT),
        mount: Some(mount.unwrap_or("/").to_string()),
        host: None,
        ambiguous: None,
        owner: None,
    };
    let Some(args) = tailscale_serve_off_args(&route) else {
        return Ok(());
    };
    run_tailscale_command(spawner, platform, &args, TAILSCALE_SERVE_TIMEOUT).await
}

/// Removes a TCP forward on `servePort`.
pub async fn disable_tailscale_serve_tcp(
    spawner: Arc<dyn ChildProcessSpawner>,
    platform: &str,
    serve_port: u16,
) -> Result<(), TailscaleCommandError> {
    let route = TailscaleServeRoute {
        serve_port,
        mount: None,
        host: None,
        ambiguous: None,
        owner: None,
    };
    let Some(args) = tailscale_serve_off_args(&route) else {
        return Ok(());
    };
    run_tailscale_command(spawner, platform, &args, TAILSCALE_SERVE_TIMEOUT).await
}

/// `reaches` result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reachability {
    Exact,
    Either,
}

fn normalize_hostname(hostname: &str) -> String {
    // `normalizeHostname` from @ortres/shared/hostClassification (#1295).
    let lowered = hostname.to_lowercase();
    lowered.strip_suffix('.').unwrap_or(&lowered).to_string()
}

fn is_ipv4_literal(address: &str) -> bool {
    // Strict, as Go's ParseIP is; anything else, such as `127.1` or `box.1`, goes to the resolver.
    if address.contains(':') {
        return true;
    }
    let parts: Vec<&str> = address.split('.').collect();
    if parts.len() != 4 {
        return false;
    }
    parts.iter().all(|part| {
        !part.is_empty()
            && part.len() <= 3
            && part.chars().all(|c| c.is_ascii_digit())
            && part.parse::<u32>().is_ok_and(|value| value <= 255)
            && (part.len() == 1 || !part.starts_with('0'))
    })
}

/**
 * Whether a proxy to `hostname` dials `bindHost`. `0.0.0.0` reaches 127.0.0.1. `[::]` may reach
 * either loopback, since Go dials `::` and then 0.0.0.0 (golang/go#18806), and a name such as
 * `localhost` may resolve to whatever the server binds.
 */
pub fn reaches(hostname: &str, bind_host: &str) -> Option<Reachability> {
    let mut address = normalize_hostname(hostname);
    // Compare IPv6 by value: 0:0:0:0:0:ffff:7f00:1 is ::ffff:7f00:1.
    if address.contains(':')
        && let Some(normalized) = parse_url_hostname(&format!("http://[{address}]"))
    {
        address = normalize_hostname(&normalized);
    }
    // An IPv4-mapped address can be written as hex, such as ::ffff:7f00:1 for 127.0.0.1.
    if let Some(rest) = address.strip_prefix("::ffff:") {
        let parts: Vec<&str> = rest.split(':').collect();
        if parts.len() == 2
            && parts.iter().all(|part| {
                !part.is_empty() && part.len() <= 4 && part.chars().all(|c| c.is_ascii_hexdigit())
            })
        {
            let high = u32::from_str_radix(parts[0], 16).unwrap_or(0);
            let low = u32::from_str_radix(parts[1], 16).unwrap_or(0);
            address = format!("{}.{}", (high >> 8) & 0xff, high & 0xff)
                + &format!(".{}.{}", (low >> 8) & 0xff, low & 0xff);
        } else if !rest.contains(':') {
            address = rest.to_string();
        }
    }
    let literal = is_ipv4_literal(&address);
    if !literal {
        return Some(Reachability::Either);
    }
    if address == "::" {
        return if bind_host == "127.0.0.1" || bind_host == "::1" {
            Some(Reachability::Either)
        } else {
            None
        };
    }
    let effective = if address == "0.0.0.0" {
        "127.0.0.1"
    } else {
        &address
    };
    if effective == bind_host {
        Some(Reachability::Exact)
    } else {
        None
    }
}

fn parse_url_hostname(url: &str) -> Option<String> {
    let rest = url.strip_prefix("http://[")?;
    let end = rest.find(']')?;
    Some(rest[..end].to_string())
}

/// The URL Tailscale's proxy dials for a handler's `Proxy`, expanded as its `expandProxyArg` does.
pub fn expand_proxy(proxy: &str) -> String {
    if !proxy.is_empty() && proxy.chars().all(|c| c.is_ascii_digit()) {
        format!("http://127.0.0.1:{proxy}")
    } else if let Some(rest) = proxy.strip_prefix("https+insecure://") {
        format!("https://{rest}")
    } else if proxy.starts_with("http://")
        || proxy.starts_with("https://")
        || proxy.starts_with("unix:")
    {
        proxy.to_string()
    } else {
        format!("http://{proxy}")
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::forge::tailscale::tailscale::TAILSCALE_STATUS_TIMEOUT;

    // TS exit-node / prefs branches (part-2 slice)
    #[test]
    fn exit_node_name_prefers_dns_label_then_host_name() {
        let node = parse_tailscale_exit_node(
            r#"{"ExitNodeStatus":{"Online":true},"Peer":{"p1":{"ExitNode":true,"HostName":"OS Name","DNSName":"pixel.tail.ts.net."},"p2":{"ExitNode":false}}}"#,
        )
        .expect("parses")
        .expect("node");
        assert_eq!(node.name.as_deref(), Some("pixel"));
        assert!(node.online);

        let host_only = parse_tailscale_exit_node(
            r#"{"ExitNodeStatus":{"Online":false},"Peer":{"p1":{"ExitNode":true,"HostName":"  My Desktop  "}}}"#,
        )
        .expect("parses")
        .expect("node");
        assert_eq!(host_only.name.as_deref(), Some("My Desktop"));
        assert!(!host_only.online);

        assert_eq!(
            parse_tailscale_exit_node(r#"{"Peer":{}}"#).expect("parses"),
            None
        );
        assert!(parse_tailscale_exit_node("not json").is_err());
    }

    #[test]
    fn ssh_enabled_requires_run_ssh_and_not_stopped() {
        assert!(
            parse_tailscale_ssh_enabled(r#"{"RunSSH":true,"WantRunning":true}"#).expect("prefs")
        );
        assert!(parse_tailscale_ssh_enabled(r#"{"RunSSH":true}"#).expect("prefs"));
        assert!(
            !parse_tailscale_ssh_enabled(r#"{"RunSSH":true,"WantRunning":false}"#).expect("prefs")
        );
        assert!(
            !parse_tailscale_ssh_enabled(r#"{"RunSSH":false,"WantRunning":true}"#).expect("prefs")
        );
        assert!(parse_tailscale_ssh_enabled("oops").is_err());
    }

    #[test]
    fn https_base_url_includes_non_default_ports() {
        assert_eq!(
            build_tailscale_https_base_url("box.tail.ts.net", None),
            "https://box.tail.ts.net/"
        );
        assert_eq!(
            build_tailscale_https_base_url("box.tail.ts.net", Some(443)),
            "https://box.tail.ts.net/"
        );
        assert_eq!(
            build_tailscale_https_base_url("box.tail.ts.net", Some(8443)),
            "https://box.tail.ts.net:8443/"
        );
    }

    #[test]
    fn serve_off_args_follow_route_shape() {
        let web = TailscaleServeRoute {
            serve_port: 443,
            mount: Some("/".to_string()),
            host: None,
            ambiguous: None,
            owner: None,
        };
        assert_eq!(
            tailscale_serve_off_args(&web),
            Some(vec![
                "serve".to_string(),
                "--https=443".to_string(),
                "--set-path=/".to_string(),
                "off".to_string(),
            ])
        );
        let tcp = TailscaleServeRoute {
            serve_port: 8443,
            mount: None,
            host: None,
            ambiguous: None,
            owner: None,
        };
        assert_eq!(
            tailscale_serve_off_args(&tcp),
            Some(vec![
                "serve".to_string(),
                "--tcp=8443".to_string(),
                "off".to_string(),
            ])
        );
        let foreground = TailscaleServeRoute {
            owner: Some("foreground".to_string()),
            ..web.clone()
        };
        assert_eq!(tailscale_serve_off_args(&foreground), None);
        let serviced = TailscaleServeRoute {
            owner: Some("svc:web".to_string()),
            ..web.clone()
        };
        assert_eq!(
            tailscale_serve_off_args(&serviced),
            Some(vec![
                "serve".to_string(),
                "--service=svc:web".to_string(),
                "--https=443".to_string(),
                "--set-path=/".to_string(),
                "off".to_string(),
            ])
        );
    }

    #[test]
    fn reaches_matches_bind_hosts() {
        assert_eq!(reaches("127.0.0.1", "127.0.0.1"), Some(Reachability::Exact));
        assert_eq!(reaches("0.0.0.0", "127.0.0.1"), Some(Reachability::Exact));
        assert_eq!(
            reaches("::ffff:7f00:1", "127.0.0.1"),
            Some(Reachability::Exact)
        );
        assert_eq!(reaches("::", "::1"), Some(Reachability::Either));
        assert_eq!(reaches("::", "0.0.0.0"), None);
        assert_eq!(
            reaches("localhost", "127.0.0.1"),
            Some(Reachability::Either)
        );
        assert_eq!(reaches("box.1", "127.0.0.1"), Some(Reachability::Either));
        assert_eq!(reaches("10.0.0.1", "127.0.0.1"), None);
        assert_eq!(expand_proxy("3000"), "http://127.0.0.1:3000");
        assert_eq!(
            expand_proxy("https+insecure://box:8443"),
            "https://box:8443"
        );
        assert_eq!(expand_proxy("localhost:3000"), "http://localhost:3000");
        assert_eq!(expand_proxy("unix:/tmp/sock"), "unix:/tmp/sock");
    }

    #[test]
    fn https_disabled_error_message_matches_ts() {
        assert_eq!(
            TailscaleServeHttpsDisabledError.message(),
            "Tailscale Serve needs HTTPS enabled on the tailnet. Enable HTTPS certificates at https://login.tailscale.com/admin/dns."
        );
        assert_eq!(TAILSCALE_SERVE_TIMEOUT, Duration::from_secs(10));
        assert_eq!(TAILSCALE_KILL_GRACE, Duration::from_millis(500));
        assert_eq!(DEFAULT_TAILSCALE_SERVE_PORT, 443);
        assert_eq!(TAILSCALE_STATUS_TIMEOUT, Duration::from_millis(3_500));
    }
}

#![allow(dead_code)]

//! Port of `packages/tailscale/src/tailscale.ts` lines 608–781 (part 3 of 5).
//!
//! Declarations: `dialedHostPort`, `reachesTarget`, `parseTailscaleServeRoutesTo`,
//! `readTailscaleServeRoutesTo`, `TailscaleServeRootHolder`,
//! `parseTailscaleServeRootHolders`, `readTailscaleServeRootHolders`,
//! `readTailscaleServeRootHolder`, `probeTailscaleHttpsEndpoint`. Depends on
//! part 1 (`mod.rs`, #2143) for shared types, part 2's `reaches`/`expandProxy`/
//! `TailscaleServeRoute` (#2222, not on this base — carried locally below), the
//! `Net` port (#1947), and `HostProcess` (#1944).

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::forge::tailscale::tailscale::{
    TailscaleStatusParseError, TailscaleSubcommand, read_tailscale_output,
};
use crate::process_runner::ChildProcessSpawner;

/// `TailscaleServeRoute` (part 2, lines 488–497).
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

/// `dialedHostPort` result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DialedHostPort {
    pub host: String,
    pub port: String,
}

/// `dialedHostPort` (lines 608–613): Go-style authority parse, scheme-default ports.
pub fn dialed_host_port(url: &str) -> Option<DialedHostPort> {
    // /^(https?|tcp):\/\/(?:[^@/?#]*@)?(\[[^\]]*\]|[^/?#:]*)(?::(\d*))?/iu
    let (scheme, rest) = url.split_once("://")?;
    let scheme_lower = scheme.to_lowercase();
    if scheme_lower != "https" && scheme_lower != "http" && scheme_lower != "tcp" {
        return None;
    }
    let after_userinfo = match rest.rfind('@') {
        Some(at) if !rest[..at].contains(['/', '?', '#']) => &rest[at + 1..],
        _ => rest,
    };
    let (host, port_str) = if let Some(bracketed) = after_userinfo.strip_prefix('[') {
        let end = bracketed.find(']')?;
        let host = &after_userinfo[..end + 2];
        let remainder = &after_userinfo[end + 2..];
        let port = remainder.strip_prefix(':').unwrap_or("");
        (host.to_string(), port.to_string())
    } else {
        let host_end = after_userinfo
            .find(['/', '?', '#', ':'])
            .unwrap_or(after_userinfo.len());
        let host = after_userinfo[..host_end].to_string();
        let port = if after_userinfo[host_end..].starts_with(':') {
            let after_colon = &after_userinfo[host_end + 1..];
            let digits_end = after_colon
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(after_colon.len());
            after_colon[..digits_end].to_string()
        } else {
            String::new()
        };
        (host, port)
    };
    let port = if port_str.is_empty() {
        if scheme_lower == "https" {
            "443".to_string()
        } else {
            "80".to_string()
        }
    } else {
        port_str
    };
    Some(DialedHostPort { host, port })
}

/// `Reachability` (part 2, lines 569–592 helpers).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reachability {
    Exact,
    Either,
}

fn normalize_hostname(hostname: &str) -> String {
    let lowered = hostname.to_lowercase();
    lowered.strip_suffix('.').unwrap_or(&lowered).to_string()
}

fn is_ipv4_literal(address: &str) -> bool {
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

pub fn reaches(hostname: &str, bind_host: &str) -> Option<Reachability> {
    let mut address = normalize_hostname(hostname);
    if address.contains(':')
        && let Some(rest) = address.strip_prefix('[')
        && let Some(end) = rest.find(']')
    {
        address = normalize_hostname(&rest[..end]);
    }
    if let Some(rest) = address.strip_prefix("::ffff:") {
        let parts: Vec<&str> = rest.split(':').collect();
        if parts.len() == 2
            && parts.iter().all(|part| {
                !part.is_empty() && part.len() <= 4 && part.chars().all(|c| c.is_ascii_hexdigit())
            })
        {
            let high = u32::from_str_radix(parts[0], 16).unwrap_or(0);
            let low = u32::from_str_radix(parts[1], 16).unwrap_or(0);
            address = format!(
                "{}.{}.{}.{}",
                (high >> 8) & 0xff,
                high & 0xff,
                (low >> 8) & 0xff,
                low & 0xff
            );
        } else if !rest.contains(':') {
            address = rest.to_string();
        }
    }
    if !is_ipv4_literal(&address) {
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

/// `reachesTarget` (lines 615–621).
pub fn reaches_target(
    url: &str,
    target_host: &str,
    target_port: u32,
) -> Option<(Reachability, String)> {
    let dialed = dialed_host_port(url)?;
    // Go reads the port as a decimal number, so 03773 is 3773.
    let port: u32 = dialed.port.parse().ok()?;
    if port != target_port {
        return None;
    }
    let reach = reaches(&dialed.host, target_host)?;
    Some((reach, dialed.host.clone()))
}

/// `TailscaleServeConfigJson` (lines 538–552).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TailscaleServeConfigJson {
    #[serde(rename = "TCP", default, skip_serializing_if = "Option::is_none")]
    pub tcp: Option<Option<std::collections::BTreeMap<String, TcpHandlerJson>>>,
    #[serde(rename = "Web", default, skip_serializing_if = "Option::is_none")]
    pub web: Option<Option<std::collections::BTreeMap<String, WebSiteJson>>>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TcpHandlerJson {
    #[serde(
        rename = "TCPForward",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub tcp_forward: Option<Option<String>>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WebSiteJson {
    #[serde(rename = "Handlers", default, skip_serializing_if = "Option::is_none")]
    pub handlers: Option<Option<std::collections::BTreeMap<String, WebHandlerJson>>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebHandlerJson {
    #[serde(rename = "Proxy", default, skip_serializing_if = "Option::is_none")]
    pub proxy: Option<Option<String>>,
}

/// `TailscaleServeStatusJson` (lines 553–558).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TailscaleServeStatusJson {
    #[serde(flatten)]
    pub config: TailscaleServeConfigJson,
    #[serde(rename = "Services", default, skip_serializing_if = "Option::is_none")]
    pub services: Option<Option<std::collections::BTreeMap<String, TailscaleServeConfigJson>>>,
    #[serde(
        rename = "Foreground",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub foreground: Option<Option<std::collections::BTreeMap<String, TailscaleServeConfigJson>>>,
}

/// `decodeTailscaleServeStatusJson` (`NullOr(TailscaleServeStatusJson)`, lines 560–562).
pub fn decode_tailscale_serve_status_json(json: &str) -> Option<Option<TailscaleServeStatusJson>> {
    let value: Value = serde_json::from_str(json).ok()?;
    if value.is_null() {
        return Some(None);
    }
    serde_json::from_value(value).ok().map(Some)
}

/**
 * The Serve routes that forward to the server bound at `target`, or undefined when the status
 * cannot be read.
 */
pub fn parse_tailscale_serve_routes_to(
    raw_serve_status_json: &str,
    target_host: &str,
    target_port: u32,
) -> Option<Vec<TailscaleServeRoute>> {
    // `null` is a readable status with nothing served.
    let Some(status) = decode_tailscale_serve_status_json(raw_serve_status_json)? else {
        return Some(Vec::new());
    };
    let routes_in = |config: Option<&TailscaleServeConfigJson>,
                     owner: Option<&str>|
     -> Vec<TailscaleServeRoute> {
        let scope_owner = owner.map(str::to_string);
        let reached = |url: &str| -> Option<(Option<String>, Option<String>)> {
            let (reach, hostname) = reaches_target(url, target_host, target_port)?;
            if reach == Reachability::Either {
                Some((Some(hostname), None))
            } else {
                Some((None, None))
            }
        };
        let mut routes: Vec<TailscaleServeRoute> = Vec::new();
        if let Some(tcp_map) = config.and_then(|c| c.tcp.as_ref()).and_then(|t| t.as_ref()) {
            for (port, handler) in tcp_map {
                let Some(forward) = handler.tcp_forward.as_ref().into_iter().flatten().next()
                else {
                    continue;
                };
                if forward.starts_with("unix:") {
                    continue;
                }
                let Some((ambiguous, _)) = reached(&format!("tcp://{forward}")) else {
                    continue;
                };
                let Ok(serve_port) = port.parse::<u16>() else {
                    continue;
                };
                if port.parse::<f64>().is_ok_and(|n| n.fract() != 0.0) {
                    continue;
                }
                routes.push(TailscaleServeRoute {
                    serve_port,
                    mount: None,
                    host: None,
                    ambiguous,
                    owner: scope_owner.clone(),
                });
            }
        }
        if let Some(web_map) = config.and_then(|c| c.web.as_ref()).and_then(|w| w.as_ref()) {
            for (host_port, site) in web_map {
                let Some(separator) = host_port.rfind(':') else {
                    continue;
                };
                let Ok(serve_port) = host_port[separator + 1..].parse::<u16>() else {
                    continue;
                };
                if host_port[separator + 1..]
                    .parse::<f64>()
                    .is_ok_and(|n| n.fract() != 0.0)
                {
                    continue;
                }
                let host = host_port[..separator].to_string();
                let Some(handlers) = site.handlers.as_ref().and_then(|h| h.as_ref()) else {
                    continue;
                };
                for (mount, handler) in handlers {
                    let Some(proxy) = handler.proxy.as_ref().into_iter().flatten().next() else {
                        continue;
                    };
                    let expanded = expand_proxy(proxy.as_str());
                    let Some((ambiguous, _)) = reached(&expanded) else {
                        continue;
                    };
                    routes.push(TailscaleServeRoute {
                        serve_port,
                        mount: Some(mount.clone()),
                        host: Some(host.clone()),
                        ambiguous,
                        owner: scope_owner.clone(),
                    });
                }
            }
        }
        routes
    };
    let mut routes = routes_in(Some(&status.config), None);
    if let Some(services) = status.services.flatten() {
        for (name, service) in &services {
            routes.extend(routes_in(Some(service), Some(name)));
        }
    }
    if let Some(foreground) = status.foreground.flatten() {
        for session in foreground.values() {
            routes.extend(routes_in(Some(session), Some("foreground")));
        }
    }
    Some(routes)
}

/// The Serve routes that forward to the server bound at `target` on this machine.
pub async fn read_tailscale_serve_routes_to(
    spawner: Arc<dyn ChildProcessSpawner>,
    platform: &str,
    target_host: &str,
    target_port: u32,
) -> Result<Vec<TailscaleServeRoute>, crate::forge::tailscale::tailscale::TailscaleCommandError> {
    let raw = read_tailscale_output(
        spawner,
        platform,
        TailscaleSubcommand::Serve,
        &[
            "serve".to_string(),
            "status".to_string(),
            "--json".to_string(),
        ],
    )
    .await?;
    match parse_tailscale_serve_routes_to(&raw, target_host, target_port) {
        Some(routes) => Ok(routes),
        None => Err(
            crate::forge::tailscale::tailscale::TailscaleCommandError::Output(Box::new(
                crate::forge::tailscale::tailscale::TailscaleCommandOutputError {
                    tag: "TailscaleCommandOutputError",
                    executable: crate::forge::tailscale::tailscale::tailscale_command_for_platform(
                        platform,
                    )
                    .to_string(),
                    subcommand: "serve".to_string(),
                    argument_count: 3,
                    cause: serde_json::json!({ "message": "unreadable serve status" }),
                },
            )),
        ),
    }
}

/// `TailscaleServeRootHolder` (lines 690–692).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum TailscaleServeRootHolder {
    Ours {
        ours: bool,
    },
    Other {
        ours: bool,
        #[serde(rename = "loopback", default, skip_serializing_if = "Option::is_none")]
        loopback: Option<LoopbackTarget>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoopbackTarget {
    pub host: String,
    pub port: u32,
}

pub fn ours_holder() -> TailscaleServeRootHolder {
    TailscaleServeRootHolder::Ours { ours: true }
}

pub fn other_holder(loopback: Option<LoopbackTarget>) -> TailscaleServeRootHolder {
    TailscaleServeRootHolder::Other {
        ours: false,
        loopback,
    }
}

pub fn holder_ours(holder: &TailscaleServeRootHolder) -> bool {
    match holder {
        TailscaleServeRootHolder::Ours { ours } => *ours,
        TailscaleServeRootHolder::Other { ours, .. } => *ours,
    }
}

/**
 * What answers at the root of `servePort` outside any Tailscale Service, where
 * `ensureTailscaleServe` publishes, or undefined when the status cannot be read.
 */
pub fn parse_tailscale_serve_root_holders(
    raw_serve_status_json: &str,
    serve_port: u16,
    target_host: &str,
    target_port: u32,
) -> Option<Vec<TailscaleServeRootHolder>> {
    let status = decode_tailscale_serve_status_json(raw_serve_status_json)?;
    let config = status.as_ref();
    let mut holders: Vec<TailscaleServeRootHolder> = Vec::new();
    let tcp_forward = config
        .and_then(|c| c.config.tcp.as_ref())
        .and_then(|t| t.as_ref())
        .and_then(|tcp| tcp.get(&serve_port.to_string()))
        .and_then(|handler| handler.tcp_forward.as_ref())
        .and_then(|forward| forward.as_deref());
    if tcp_forward.is_some() {
        holders.push(other_holder(None));
    }
    if let Some(web_map) = config
        .and_then(|c| c.config.web.as_ref())
        .and_then(|w| w.as_ref())
    {
        for (host_port, site) in web_map {
            let Some(separator) = host_port.rfind(':') else {
                continue;
            };
            let Ok(port) = host_port[separator + 1..].parse::<u16>() else {
                continue;
            };
            if port != serve_port {
                continue;
            }
            let Some(handlers) = site.handlers.as_ref().and_then(|h| h.as_ref()) else {
                continue;
            };
            let Some(root) = handlers.get("/") else {
                continue;
            };
            let Some(proxy) = root.proxy.as_ref().into_iter().flatten().next() else {
                holders.push(other_holder(None));
                continue;
            };
            let url = expand_proxy(proxy.as_str());
            if reaches_target(&url, target_host, target_port).is_some() {
                holders.push(ours_holder());
                continue;
            }
            let holder = match dialed_host_port(&url) {
                Some(dialed) if is_local_loopback_host(&dialed.host) => {
                    other_holder(Some(LoopbackTarget {
                        host: normalize_hostname(&dialed.host),
                        port: dialed.port.parse().unwrap_or(0),
                    }))
                }
                _ => other_holder(None),
            };
            holders.push(holder);
        }
    }
    Some(holders)
}

fn is_local_loopback_host(host: &str) -> bool {
    // `isLocalLoopbackHost` from @ortres/shared/hostClassification (#1295).
    let lowered = host.to_lowercase();
    lowered == "localhost"
        || lowered == "127.0.0.1"
        || lowered == "::1"
        || lowered.ends_with(".localhost")
}

/// `readTailscaleServeRootHolders`.
pub async fn read_tailscale_serve_root_holders(
    spawner: Arc<dyn ChildProcessSpawner>,
    platform: &str,
    serve_port: u16,
    target_host: &str,
    target_port: u32,
) -> Result<Vec<TailscaleServeRootHolder>, TailscaleStatusParseError> {
    let raw = read_tailscale_output(
        spawner,
        platform,
        TailscaleSubcommand::Serve,
        &[
            "serve".to_string(),
            "status".to_string(),
            "--json".to_string(),
        ],
    )
    .await
    .map_err(|error| TailscaleStatusParseError {
        tag: "TailscaleStatusParseError",
        cause: serde_json::json!({ "message": error.to_string() }),
    })?;
    match parse_tailscale_serve_root_holders(&raw, serve_port, target_host, target_port) {
        Some(holders) => Ok(holders),
        None => Err(TailscaleStatusParseError {
            tag: "TailscaleStatusParseError",
            cause: serde_json::json!({ "message": "unreadable serve status" }),
        }),
    }
}

/// Who holds the root of `servePort`: nobody, ours, only dead loopback ports, or another live server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServeRootHolderKind {
    None,
    Ours,
    Dead,
    Other,
}

pub async fn read_tailscale_serve_root_holder<Fut>(
    holders: Vec<TailscaleServeRootHolder>,
    has_listener: impl Fn(u32, &str) -> Fut,
) -> ServeRootHolderKind
where
    Fut: std::future::Future<Output = bool>,
{
    if holders.is_empty() {
        return ServeRootHolderKind::None;
    }
    if holders.iter().any(holder_ours) {
        return ServeRootHolderKind::Ours;
    }
    let mut live = false;
    for holder in &holders {
        let is_live = match holder {
            TailscaleServeRootHolder::Ours { .. } => true,
            TailscaleServeRootHolder::Other { loopback, .. } => match loopback {
                None => true,
                Some(target) => has_listener(target.port, &target.host).await,
            },
        };
        if is_live {
            live = true;
            break;
        }
    }
    if live {
        ServeRootHolderKind::Other
    } else {
        ServeRootHolderKind::Dead
    }
}

/// `ExecutionEnvironmentDescriptor` (fields the probe reads).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionEnvironmentDescriptor {
    #[serde(rename = "environmentId")]
    pub environment_id: String,
}

/// `HttpClient.execute` equivalent for the probe.
pub type HttpProbeFn = Arc<
    dyn Fn(
            String,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<(u16, Vec<u8>), String>> + Send>,
        > + Send
        + Sync,
>;

/**
 * Another app or another Ortres server can hold the Serve port; only our own descriptor counts.
 * Any failure (transport, timeout, non-200, non-JSON) reads as false.
 */
pub async fn probe_tailscale_https_endpoint(
    http: &HttpProbeFn,
    base_url: &str,
    environment_id: &str,
    timeout: std::time::Duration,
) -> bool {
    let url = format!(
        "{}/.well-known/t3/environment",
        base_url.trim_end_matches('/')
    );
    let response = match tokio::time::timeout(timeout, http(url)).await {
        Ok(Ok(response)) => response,
        _ => return false,
    };
    if response.0 != 200 {
        return false;
    }
    let Ok(descriptor) = serde_json::from_slice::<ExecutionEnvironmentDescriptor>(&response.1)
    else {
        return false;
    };
    descriptor.environment_id == environment_id
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    // TS: "finds the Serve routes that forward to the bound address, and only those"
    #[test]
    fn finds_serve_routes_forwarding_to_the_bound_address() {
        let raw = r#"{"Web":{"box.tail.ts.net:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:5173"},"/api":{"Proxy":"3000"}}}},"TCP":{"8443":{"TCPForward":"127.0.0.1:5173"},"9999":{"TCPForward":"localhost:5173"}}}"#;
        let routes = parse_tailscale_serve_routes_to(raw, "127.0.0.1", 5173).expect("routes");
        assert_eq!(routes.len(), 3);
        assert!(
            routes
                .iter()
                .any(|r| r.mount.as_deref() == Some("/") && r.serve_port == 443)
        );
        // `/api` proxies to 127.0.0.1:3000, another port, so it is not a route to us.
        assert!(!routes.iter().any(|r| r.mount.as_deref() == Some("/api")));
        assert!(
            routes
                .iter()
                .any(|r| r.serve_port == 8443 && r.mount.is_none())
        );
        // Ambiguous dials (localhost) keep the hostname.
        assert!(routes.iter().any(|r| r.ambiguous.is_some()));

        let empty = parse_tailscale_serve_routes_to("null", "127.0.0.1", 5173);
        assert_eq!(empty, Some(Vec::new()));
        assert_eq!(
            parse_tailscale_serve_routes_to("oops", "127.0.0.1", 5173),
            None
        );
    }

    // TS: "finds what holds a Serve port's root"
    #[test]
    fn finds_what_holds_a_serve_port_root() {
        let raw = r#"{"Web":{"box.tail.ts.net:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:5173"}}}}}"#;
        let holders =
            parse_tailscale_serve_root_holders(raw, 443, "127.0.0.1", 5173).expect("holders");
        assert_eq!(holders.len(), 1);
        assert!(holder_ours(&holders[0]));

        let other = r#"{"Web":{"box.tail.ts.net:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:9999"}}}}}"#;
        let holders =
            parse_tailscale_serve_root_holders(other, 443, "127.0.0.1", 5173).expect("holders");
        assert_eq!(holders.len(), 1);
        assert!(!holder_ours(&holders[0]));
        if let TailscaleServeRootHolder::Other { loopback, .. } = &holders[0] {
            assert_eq!(loopback.as_ref().map(|l| l.port), Some(9999));
        } else {
            panic!("expected other holder");
        }

        let tcp = r#"{"TCP":{"443":{"TCPForward":"127.0.0.1:5173"}}}"#;
        let holders =
            parse_tailscale_serve_root_holders(tcp, 443, "127.0.0.1", 5173).expect("holders");
        assert_eq!(holders.len(), 1);
        assert!(!holder_ours(&holders[0]));

        assert_eq!(
            parse_tailscale_serve_root_holders("null", 443, "127.0.0.1", 5173),
            Some(Vec::new())
        );
        assert_eq!(
            parse_tailscale_serve_root_holders("oops", 443, "127.0.0.1", 5173),
            None
        );
    }

    #[test]
    fn dialed_host_port_parses_go_style_authorities() {
        assert_eq!(
            dialed_host_port("https://box.tail.ts.net/"),
            Some(DialedHostPort {
                host: "box.tail.ts.net".into(),
                port: "443".into()
            })
        );
        assert_eq!(
            dialed_host_port("http://user@box:03773/path"),
            Some(DialedHostPort {
                host: "box".into(),
                port: "03773".into()
            })
        );
        assert_eq!(dialed_host_port("ftp://box/"), None);
        assert_eq!(dialed_host_port("not a url"), None);
        // Go reads the port as a decimal number, so 03773 is 3773.
        assert_eq!(
            reaches_target("http://127.0.0.1:03773/", "127.0.0.1", 3773),
            Some((Reachability::Exact, "127.0.0.1".to_string()))
        );
        // A name may resolve to any address, so it reaches either way.
        assert_eq!(
            reaches_target("http://box:03773/", "127.0.0.1", 3773),
            Some((Reachability::Either, "box".to_string()))
        );
        assert_eq!(reaches_target("http://box/", "box", 3773), None);
    }

    #[tokio::test]
    async fn root_holder_kind_prefers_ours_then_live() {
        let none: Vec<TailscaleServeRootHolder> = Vec::new();
        assert_eq!(
            read_tailscale_serve_root_holder(none, |_, _| async { true }).await,
            ServeRootHolderKind::None
        );
        let ours = vec![ours_holder()];
        assert_eq!(
            read_tailscale_serve_root_holder(ours, |_, _| async { false }).await,
            ServeRootHolderKind::Ours
        );
        let dead = vec![other_holder(Some(LoopbackTarget {
            host: "127.0.0.1".into(),
            port: 9999,
        }))];
        assert_eq!(
            read_tailscale_serve_root_holder(dead.clone(), |_, _| async { false }).await,
            ServeRootHolderKind::Dead
        );
        assert_eq!(
            read_tailscale_serve_root_holder(dead, |_, _| async { true }).await,
            ServeRootHolderKind::Other
        );
        let opaque = vec![other_holder(None)];
        assert_eq!(
            read_tailscale_serve_root_holder(opaque, |_, _| async { false }).await,
            ServeRootHolderKind::Other
        );
    }

    #[tokio::test]
    async fn https_probe_requires_our_descriptor() {
        let http: HttpProbeFn = Arc::new(|url| {
            Box::pin(async move {
                assert!(url.ends_with("/.well-known/t3/environment"), "{url}");
                Ok((200, br#"{"environmentId":"env-1"}"#.to_vec()))
            })
        });
        assert!(
            probe_tailscale_https_endpoint(
                &http,
                "https://box/",
                "env-1",
                std::time::Duration::from_secs(1)
            )
            .await
        );
        assert!(
            !probe_tailscale_https_endpoint(
                &http,
                "https://box/",
                "env-2",
                std::time::Duration::from_secs(1)
            )
            .await
        );

        let failing: HttpProbeFn = Arc::new(|_| Box::pin(async { Err("down".into()) }));
        assert!(
            !probe_tailscale_https_endpoint(
                &failing,
                "https://box/",
                "env-1",
                std::time::Duration::from_secs(1)
            )
            .await
        );
    }
}

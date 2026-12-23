#![allow(dead_code)]

//! Where another machine can open this one over SSH, ported from
//! `apps/server/src/environment/RemoteOpenTargets.ts`.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use ortres_shared::host_process;
use ortres_shared::net::NetService;
use serde::{Deserialize, Serialize};

use crate::forge::tailscale::read_tailscale_status::{
    read_tailscale_ssh_enabled, read_tailscale_status,
};
use crate::process_runner::ChildProcessSpawner;
use crate::stale_while_revalidate::make_stale_while_revalidate;

const SSH_PORT: u16 = 22;
const TARGETS_CACHE_TTL: Duration = Duration::from_secs(60);

/// `RemoteOpenTargetKind` from `packages/contracts/src/editor.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RemoteOpenTargetKind {
    Tailscale,
    Mdns,
}

/// `RemoteOpenTarget` from `packages/contracts/src/editor.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteOpenTarget {
    pub kind: RemoteOpenTargetKind,
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
}

/// `NetService.hasListenerOnHost`.
pub type HasListenerOnHost = Arc<dyn Fn(u16, String) -> BoxFuture<'static, bool> + Send + Sync>;

/// The `HostProcess` references discovery reads.
#[derive(Debug, Clone)]
pub struct RemoteOpenHost {
    pub platform: String,
    pub hostname: String,
    pub username: Option<String>,
}

type Targets = Result<Vec<RemoteOpenTarget>, String>;

/// `RemoteOpenTargets`.
#[derive(Clone)]
pub struct RemoteOpenTargets {
    resolve: Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Targets> + Send>> + Send + Sync>,
}

impl RemoteOpenTargets {
    pub async fn resolve_targets(&self) -> Vec<RemoteOpenTarget> {
        // Discovery has no error of its own; only a panic in it lands here.
        (self.resolve)().await.unwrap_or_else(|error| {
            tracing::warn!(%error, "Remote open targets could not be discovered");
            Vec::new()
        })
    }
}

async fn discover_targets(
    spawner: Arc<dyn ChildProcessSpawner>,
    has_listener_on_host: HasListenerOnHost,
    host: RemoteOpenHost,
) -> Vec<RemoteOpenTarget> {
    // Check both loopback families: sshd can be bound IPv6-only.
    let ipv4 = has_listener_on_host(SSH_PORT, "127.0.0.1".to_string()).await;
    let ipv6 = has_listener_on_host(SSH_PORT, "::1".to_string()).await;

    let tailscale_status = read_tailscale_status(Arc::clone(&spawner), &host.platform)
        .await
        .ok();
    let (magic_dns_name, tailnet_ipv4_addresses) = match tailscale_status {
        Some(status) => (
            status
                .magic_dns_name
                .filter(|_| status.running != Some(false)),
            status.tailnet_ipv4_addresses,
        ),
        None => (None, Vec::new()),
    };
    let target = |kind: RemoteOpenTargetKind, name: String| RemoteOpenTarget {
        kind,
        host: name,
        username: host.username.clone(),
    };

    if !(ipv4 || ipv6) {
        // sshd may listen only on the tailnet address (ListenAddress), and Tailscale SSH
        // needs no local sshd; tailscaled alone does not prove an SSH route.
        let Some(magic_dns_name) = magic_dns_name else {
            return Vec::new();
        };
        let mut ssh_route = false;
        for address in tailnet_ipv4_addresses {
            ssh_route |= has_listener_on_host(SSH_PORT, address).await;
        }
        if !ssh_route {
            ssh_route = read_tailscale_ssh_enabled(spawner, &host.platform)
                .await
                .unwrap_or(false);
        }
        return if ssh_route {
            vec![target(RemoteOpenTargetKind::Tailscale, magic_dns_name)]
        } else {
            Vec::new()
        };
    }

    let mut targets = Vec::new();
    if let Some(magic_dns_name) = magic_dns_name {
        targets.push(target(RemoteOpenTargetKind::Tailscale, magic_dns_name));
    }
    // hostname() may be an FQDN; mDNS always uses <first-label>.local.
    let short_hostname =
        crate::auth_utils::js_trim(host.hostname.split('.').next().unwrap_or_default());
    if !short_hostname.is_empty() {
        targets.push(target(
            RemoteOpenTargetKind::Mdns,
            format!("{short_hostname}.local"),
        ));
    }
    targets
}

/// `make`.
pub fn make(
    spawner: Arc<dyn ChildProcessSpawner>,
    has_listener_on_host: HasListenerOnHost,
    host: RemoteOpenHost,
) -> RemoteOpenTargets {
    // Advertised on every client connect; probing sshd and tailscaled is slow
    // on a loaded host, so serve the last result while it refreshes.
    let resolve = make_stale_while_revalidate(
        move || {
            let discover = discover_targets(
                Arc::clone(&spawner),
                Arc::clone(&has_listener_on_host),
                host.clone(),
            );
            Box::pin(async move { Targets::Ok(discover.await) })
                as Pin<Box<dyn Future<Output = Targets> + Send>>
        },
        TARGETS_CACHE_TTL,
    );
    RemoteOpenTargets {
        resolve: Arc::new(resolve),
    }
}

/// `layer`: `make` over this machine's network and host facts.
pub fn layer(spawner: Arc<dyn ChildProcessSpawner>) -> RemoteOpenTargets {
    make(
        spawner,
        Arc::new(|port, host| {
            Box::pin(async move { NetService::new().has_listener_on_host(port, &host).await })
        }),
        RemoteOpenHost {
            platform: host_process::platform().to_string(),
            hostname: host_process::hostname(),
            username: host_process::username(),
        },
    )
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::collections::HashMap;

    use futures::StreamExt;
    use futures::stream::{self, BoxStream};
    use pretty_assertions::assert_eq;
    use serde_json::{Value, json};

    use super::*;
    use crate::process_runner::ChildProcessHandle;

    #[derive(Clone)]
    struct CommandResult {
        exit_code: i32,
        stdout: String,
    }

    impl ChildProcessHandle for CommandResult {
        fn stdout(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
            stream::iter([Ok(self.stdout.clone().into_bytes())]).boxed()
        }
        fn stderr(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
            stream::empty().boxed()
        }
        fn write_stdin(&self, _input: Vec<u8>) -> BoxFuture<'static, Result<(), Value>> {
            Box::pin(async { Ok(()) })
        }
        fn exit_code(&self) -> BoxFuture<'static, Result<i32, Value>> {
            let exit_code = self.exit_code;
            Box::pin(async move { Ok(exit_code) })
        }
    }

    #[derive(Clone)]
    struct Tailscale {
        status: CommandResult,
        prefs: CommandResult,
    }

    impl ChildProcessSpawner for Tailscale {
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
            let result = if args.first().is_some_and(|arg| arg == "debug") {
                self.prefs.clone()
            } else {
                self.status.clone()
            };
            Box::pin(async move { Ok(Arc::new(result) as Arc<dyn ChildProcessHandle>) })
        }
    }

    #[derive(Clone, Copy, Default)]
    struct Sshd {
        ipv4: bool,
        ipv6: bool,
        tailnet: bool,
    }

    async fn resolve_targets(
        sshd: Sshd,
        tailscale: Tailscale,
        username: Option<&str>,
    ) -> Vec<RemoteOpenTarget> {
        make(
            Arc::new(tailscale),
            Arc::new(move |_port, host| {
                let listening = match host.as_str() {
                    "127.0.0.1" => sshd.ipv4,
                    "::1" => sshd.ipv6,
                    "100.64.1.2" | "bb-1.tail1234.ts.net" => sshd.tailnet,
                    _ => false,
                };
                Box::pin(async move { listening })
            }),
            RemoteOpenHost {
                platform: "linux".to_string(),
                hostname: "bb-1".to_string(),
                username: username.map(str::to_string),
            },
        )
        .resolve_targets()
        .await
    }

    fn status_up() -> CommandResult {
        CommandResult {
            exit_code: 0,
            stdout: json!({
                "Self": { "DNSName": "bb-1.tail1234.ts.net.", "TailscaleIPs": ["100.64.1.2"] },
            })
            .to_string(),
        }
    }

    fn prefs_json(run_ssh: bool, want_running: bool) -> CommandResult {
        CommandResult {
            exit_code: 0,
            stdout: json!({
                "ControlURL": "https://controlplane.tailscale.com",
                "RunSSH": run_ssh,
                "WantRunning": want_running,
            })
            .to_string(),
        }
    }

    fn tailscale(run_ssh: bool, want_running: bool) -> Tailscale {
        Tailscale {
            status: status_up(),
            prefs: prefs_json(run_ssh, want_running),
        }
    }

    fn target(kind: RemoteOpenTargetKind, host: &str) -> RemoteOpenTarget {
        RemoteOpenTarget {
            kind,
            host: host.to_string(),
            username: Some("t3-user".to_string()),
        }
    }

    #[tokio::test]
    async fn advertises_nothing_when_no_sshd_accepts_and_tailscale_ssh_is_off() {
        let targets =
            resolve_targets(Sshd::default(), tailscale(false, true), Some("t3-user")).await;
        assert_eq!(targets, []);
    }

    #[tokio::test]
    async fn advertises_only_the_tailnet_name_when_tailscale_ssh_serves_without_sshd() {
        let targets =
            resolve_targets(Sshd::default(), tailscale(true, true), Some("t3-user")).await;
        assert_eq!(
            targets,
            [target(
                RemoteOpenTargetKind::Tailscale,
                "bb-1.tail1234.ts.net"
            )]
        );
        assert_eq!(
            serde_json::to_value(&targets).unwrap(),
            json!([{ "kind": "tailscale", "host": "bb-1.tail1234.ts.net", "username": "t3-user" }])
        );
    }

    #[tokio::test]
    async fn advertises_the_tailnet_name_when_sshd_listens_only_on_the_tailnet_address() {
        let sshd = Sshd {
            tailnet: true,
            ..Sshd::default()
        };
        let targets = resolve_targets(sshd, tailscale(false, true), Some("t3-user")).await;
        assert_eq!(
            targets,
            [target(
                RemoteOpenTargetKind::Tailscale,
                "bb-1.tail1234.ts.net"
            )]
        );
    }

    #[tokio::test]
    async fn ignores_a_stored_run_ssh_after_tailscale_down() {
        let targets = resolve_targets(Sshd::default(), tailscale(true, false), None).await;
        assert_eq!(targets, []);
    }

    #[tokio::test]
    async fn drops_the_tailnet_name_after_tailscale_down_while_sshd_listens() {
        let sshd = Sshd {
            ipv4: true,
            ..Sshd::default()
        };
        // After `tailscale down`, status still exits 0 and keeps Self from the last netmap.
        let stopped = Tailscale {
            status: CommandResult {
                exit_code: 0,
                stdout: json!({
                    "BackendState": "Stopped",
                    "Self": {
                        "DNSName": "bb-1.tail1234.ts.net.",
                        "TailscaleIPs": ["100.64.1.2"],
                        "Online": false,
                    },
                })
                .to_string(),
            },
            prefs: prefs_json(false, false),
        };
        let targets = resolve_targets(sshd, stopped, Some("t3-user")).await;
        assert_eq!(targets, [target(RemoteOpenTargetKind::Mdns, "bb-1.local")]);
    }

    #[tokio::test]
    async fn accepts_an_sshd_bound_to_ipv6_loopback_only() {
        let sshd = Sshd {
            ipv6: true,
            ..Sshd::default()
        };
        let down = CommandResult {
            exit_code: 1,
            stdout: String::new(),
        };
        let down = Tailscale {
            status: down.clone(),
            prefs: down,
        };
        let targets = resolve_targets(sshd, down, Some("t3-user")).await;
        assert_eq!(targets, [target(RemoteOpenTargetKind::Mdns, "bb-1.local")]);
    }
}

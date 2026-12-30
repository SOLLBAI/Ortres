//! Tailscale Serve of a server without Node, as `layerTailscaleServe` of apps/server/src/server.ts:
//! it takes the root route of its port unless another server or app holds it, and at the end turns
//! off only a route that is its own.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ortres_shared::host_classification::{format_host_for_url, is_wildcard_host};
use ortres_shared::host_process;

use crate::forge::tailscale::dialed_host_port::{
    ServeRootHolderKind, read_tailscale_serve_root_holder, read_tailscale_serve_root_holders,
    read_tailscale_serve_routes_to,
};
use crate::forge::tailscale::read_tailscale_status::{
    EnsureServeError, disable_tailscale_serve, ensure_tailscale_serve, read_tailscale_status,
};
use crate::forge::tailscale::tailscale::{TailscaleCommandError, TailscaleStderrDiagnostic};
use crate::process::node_child_process_spawner::NodeChildProcessSpawner;
use crate::process_runner::ChildProcessSpawner;

const REPAIR_INTERVAL: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Eq)]
struct Route {
    /// As a URL writes it.
    url_host: String,
    local_port: u16,
    serve_port: u16,
}

impl Route {
    fn local_host(&self) -> &str {
        self.url_host.trim_matches(['[', ']'])
    }
}

pub struct TailscaleServe {
    spawner: Arc<dyn ChildProcessSpawner>,
    /// What [`Self::stop`] has to look at.
    configured: Mutex<Option<Route>>,
}

impl TailscaleServe {
    pub fn new() -> Self {
        Self::with(Arc::new(NodeChildProcessSpawner::default()))
    }

    fn with(spawner: Arc<dyn ChildProcessSpawner>) -> Self {
        Self {
            spawner,
            configured: Mutex::new(None),
        }
    }

    fn set(&self, route: Option<Route>) {
        *self
            .configured
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = route;
    }

    fn configured(&self) -> Option<Route> {
        self.configured
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Never ends. Call it only once this server asks its clients to sign in.
    pub async fn keep(&self, host: Option<&str>, local_port: u16, serve_port: u16) {
        self.start(host, local_port, serve_port).await;
        loop {
            tokio::time::sleep(REPAIR_INTERVAL).await;
            self.repair().await;
        }
    }

    async fn start(&self, host: Option<&str>, local_port: u16, serve_port: u16) {
        let host = host.filter(|host| !host.is_empty() && !is_wildcard_host(Some(host)));
        let route = Route {
            url_host: format_host_for_url(host.unwrap_or("127.0.0.1")),
            local_port,
            serve_port,
        };
        // Before the first command, so that a stop in the middle of one still looks at the route.
        self.set(Some(route.clone()));
        match self.root_holder(&route).await {
            None => {
                eprintln!("Tailscale Serve left off; its current routes could not be read");
                return;
            }
            Some(ServeRootHolderKind::Other) => {
                eprintln!(
                    "Tailscale Serve left off; port {serve_port} already serves another server or app"
                );
                return;
            }
            Some(
                ServeRootHolderKind::None | ServeRootHolderKind::Ours | ServeRootHolderKind::Dead,
            ) => {}
        }
        match self.ensure(&route).await {
            Ok(()) => println!("Tailscale Serve configured on port {serve_port}."),
            Err(error) => {
                self.set(None);
                if unsupported_target(&error) {
                    eprintln!(
                        "Tailscale Serve left off; this Tailscale install can only proxy to \
                         localhost, not {}. Bind --host 127.0.0.1 or 0.0.0.0 instead",
                        route.url_host
                    );
                } else {
                    eprintln!("Failed to configure Tailscale Serve: {error}");
                }
            }
        }
    }

    /// Takes the route back from a port where nothing listens any more.
    async fn repair(&self) {
        let Some(route) = self.configured() else {
            return;
        };
        if self.root_holder(&route).await == Some(ServeRootHolderKind::Dead)
            && self.ensure(&route).await.is_ok()
        {
            println!("Tailscale Serve repaired on port {}.", route.serve_port);
        }
    }

    /// `None` when the routes cannot be read.
    async fn root_holder(&self, route: &Route) -> Option<ServeRootHolderKind> {
        let holders = read_tailscale_serve_root_holders(
            Arc::clone(&self.spawner),
            host_process::platform(),
            route.serve_port,
            route.local_host(),
            u32::from(route.local_port),
        );
        let holders = holders.await.ok()?;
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
        Some(read_tailscale_serve_root_holder(holders, has_listener).await)
    }

    async fn ensure(&self, route: &Route) -> Result<(), EnsureServeError> {
        ensure_tailscale_serve(
            Arc::clone(&self.spawner),
            host_process::platform(),
            route.local_port,
            Some(route.serve_port),
            Some(&route.url_host),
        )
        .await
    }

    /// Another service may hold the root route by now, or it may sit under a former name, where
    /// turning it off would act on the current one.
    async fn holds_our_route(&self, route: &Route) -> bool {
        let platform = host_process::platform();
        let (routes, status) = tokio::join!(
            read_tailscale_serve_routes_to(
                Arc::clone(&self.spawner),
                platform,
                route.local_host(),
                u32::from(route.local_port),
            ),
            read_tailscale_status(Arc::clone(&self.spawner), platform),
        );
        let (Ok(routes), Ok(status)) = (routes, status) else {
            return false;
        };
        let name = status.magic_dns_name.map(|name| name.to_lowercase());
        routes.iter().any(|found| {
            found.serve_port == route.serve_port
                && found.mount.as_deref() == Some("/")
                && found.owner.is_none()
                && found.ambiguous.is_none()
                && found.host.as_ref().map(|host| host.to_lowercase()) == name
        })
    }

    /// Call it once [`Self::keep`] was dropped.
    pub async fn stop(&self) {
        let Some(route) = self.configured() else {
            return;
        };
        self.set(None);
        if !self.holds_our_route(&route).await {
            println!("Tailscale Serve left on; its root route is not known to be ours.");
            return;
        }
        let disabled = disable_tailscale_serve(
            Arc::clone(&self.spawner),
            host_process::platform(),
            Some(route.serve_port),
            None,
        );
        match disabled.await {
            Ok(()) => println!("Tailscale Serve disabled on port {}.", route.serve_port),
            Err(error) => eprintln!("Failed to disable Tailscale Serve: {error}"),
        }
    }
}

fn unsupported_target(error: &EnsureServeError) -> bool {
    matches!(
        error,
        EnsureServeError::Command(TailscaleCommandError::Exit(exit))
            if exit.stderr_diagnostic == Some(TailscaleStderrDiagnostic::UnsupportedTarget)
    )
}

#[cfg(test)]
#[path = "tailscale_serve_tests.rs"]
mod tests;

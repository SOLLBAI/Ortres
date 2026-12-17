//! ortresd: the Rust front of the Ortres server. It owns the public port and
//! forwards to today's Node server (the sidecar), answering the RPC methods
//! already ported to Rust itself. See #967.
//!
//! Usage: ortresd [--node <exe>] [--node-entry <file>] [Node server args...]

mod active_threads;
mod agent_sessions;
mod checkpoint_authored_paths;
mod checkpoint_context;
mod checkpoint_diff;
mod db;
mod diff_contents;
mod file_search;
mod git;
mod git_command_error;
mod git_failure_detail;
mod git_failure_reason;
mod git_pull;
mod git_switch_ref;
mod git_worktree_add;
mod git_worktree_remove;
mod ignore_patterns;
mod inference;
mod internal;
mod iso;
mod keybinding_shortcut;
mod keybinding_when;
mod keybindings_config;
mod lenient_json;
mod linked_threads;
mod list_entries;
mod list_folders;
mod list_refs;
mod marketplace;
mod mcp_tools;
mod methods;
mod net;
mod node_calls;
mod older_settled;
mod peer_links;
mod pr_linked_threads;
mod project_shells;
mod proxy;
mod review_commits;
mod rpc_scopes;
mod settings_models;
mod settings_nested;
mod settings_plain;
mod sidecar;
mod socket;
mod task_detail;
mod task_folder;
mod team_workspace;
mod terminal_process;
mod terminal_sanitize;
mod terminal_wire;
mod thread_titles;
mod turn_item;
mod usage_pricing;
mod vcs_branch;
mod vcs_status;
mod webhook_deliveries;
mod workflow_run;
mod workspace;
mod worktree_thread_ids;

use anyhow::{Context, bail};
use axum::Router;
use axum::serve::Listener;
use proxy::AppState;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::net::{TcpListener, TcpStream};

struct Args {
    node: String,
    entry: String,
    rest: Vec<String>,
}

fn parse_args(mut args: impl Iterator<Item = String>) -> anyhow::Result<Args> {
    let mut parsed = Args {
        node: "node".into(),
        entry: "apps/server/src/bin.ts".into(),
        rest: Vec::new(),
    };
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--node" => parsed.node = args.next().context("--node needs a value")?,
            "--node-entry" => parsed.entry = args.next().context("--node-entry needs a value")?,
            _ => parsed.rest.push(arg),
        }
    }
    Ok(parsed)
}

fn main() -> anyhow::Result<()> {
    let args = parse_args(std::env::args().skip(1))?;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(8)
        .build()?
        .block_on(run(args))
}

async fn run(args: Args) -> anyhow::Result<()> {
    let internal_port = TcpListener::bind("127.0.0.1:0").await?.local_addr()?.port();
    let secret = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let ortresd_listener = TcpListener::bind("127.0.0.1:0").await?;
    let ortresd_url = internal::url(ortresd_listener.local_addr()?);
    // Node's broadcaster and the clients ortresd answers share one view of git.
    let vcs = Arc::new(vcs_branch::VcsState::default());
    let mut servers = tokio::task::JoinSet::new();
    servers.spawn(internal::serve(
        ortresd_listener,
        secret.clone(),
        vcs.clone(),
    ));
    let mut sidecar = sidecar::start(
        &args.node,
        &args.entry,
        &args.rest,
        internal_port,
        &secret,
        &ortresd_url,
    )
    .await?;
    let listen = sidecar.listen.clone();
    if listen.mtls {
        bail!("ortresd cannot serve local mTLS yet; run the Node server directly");
    }
    vcs.set_git(listen.git_command.clone());
    let english_collation =
        listen.collation_locale == "en" || listen.collation_locale.starts_with("en-");
    vcs.set_english_collation(english_collation);
    let state = Arc::new(AppState {
        upstream_port: internal_port,
        secret,
        http: reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()?,
        files: Arc::new(ortres_fs::metadata::MetadataHost {
            home: listen.home_dir.clone(),
            server: ortres_fs::metadata::ServerDirs {
                state_dir: listen.state_dir.clone().into(),
                secrets_dir: listen.secrets_dir.clone().into(),
                mtls_dir: listen.mtls_dir.clone().into(),
            },
        }),
        db: Arc::new(db::Store::new(
            listen.db_path.clone().into(),
            listen.migration_head,
        )),
        git: Arc::new(listen.git_command.clone()),
        english_collation,
        settings: Arc::new(agent_sessions::SettingsSource {
            path: std::path::Path::new(&listen.state_dir).join("settings.json"),
            managed_policy: listen.managed_policy,
        }),
        marketplace: Arc::new(listen.marketplace.clone()),
        search_indexes: Arc::default(),
        vcs,
    });
    let app = Router::new()
        .fallback(proxy::handle)
        .with_state(state)
        .into_make_service_with_connect_info::<proxy::Peer>();

    for listener in bind(listen.host.as_deref(), listen.port).await? {
        let listener = Filtered {
            inner: listener,
            private_only: listen.private_network_only,
        };
        servers.spawn(axum::serve(listener, app.clone()).into_future());
    }
    tokio::select! {
        status = sidecar.child.wait() => {
            let status: std::process::ExitStatus = status?;
            std::process::exit(status.code().unwrap_or(1));
        }
        Some(result) = servers.join_next() => {
            result??;
            bail!("a listener stopped");
        }
        _ = tokio::signal::ctrl_c() => {
            let _ = sidecar.child.kill().await;
        }
    }
    Ok(())
}

/// Node without a host listens on every interface, IPv4 and IPv6.
async fn bind(host: Option<&str>, port: u16) -> anyhow::Result<Vec<TcpListener>> {
    if let Some(host) = host {
        return Ok(vec![
            TcpListener::bind((host, port))
                .await
                .with_context(|| format!("could not listen on {host}:{port}"))?,
        ]);
    }
    let mut listeners = Vec::new();
    let mut last_error = None;
    // Where [::] is dual-stack, the IPv4 bind fails as taken, which is fine.
    for address in ["[::]", "0.0.0.0"] {
        match TcpListener::bind(format!("{address}:{port}")).await {
            Ok(listener) => listeners.push(listener),
            Err(error) => last_error = Some(error),
        }
    }
    if listeners.is_empty() {
        let error = last_error.map_or_else(|| "no address".to_string(), |e| e.to_string());
        bail!("could not listen on port {port}: {error}");
    }
    Ok(listeners)
}

/// Drops connections outside the private network when Node was started with `--lan`.
struct Filtered {
    inner: TcpListener,
    private_only: bool,
}

impl Listener for Filtered {
    type Io = TcpStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let (stream, peer) = Listener::accept(&mut self.inner).await;
            let allowed = !self.private_only
                || stream
                    .local_addr()
                    .is_ok_and(|local| net::accepts_private_network_connection(local, peer));
            if allowed {
                return (stream, peer);
            }
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.inner.local_addr()
    }
}

impl axum::extract::connect_info::Connected<axum::serve::IncomingStream<'_, Filtered>>
    for proxy::Peer
{
    fn connect_info(stream: axum::serve::IncomingStream<'_, Filtered>) -> Self {
        Self(*stream.remote_addr())
    }
}
mod active_shell_index;
mod checkpoint_turn_range;
mod keybindings_file;
mod terminal_sequence;

mod active_shell_index;
mod active_threads;
#[path = "project/agent_session_json.rs"]
mod agent_session_json;
mod agent_sessions;
#[path = "provider/antigravity_callback.rs"]
mod antigravity_callback;
#[path = "provider/antigravity_cli_release.rs"]
mod antigravity_cli_release;
#[path = "provider/acp/antigravity_profile_paths.rs"]
mod antigravity_profile_paths;
#[path = "provider/drivers/antigravity_skills/mod.rs"]
mod antigravity_skills;
mod assets;
#[path = "auth/desktop_bootstrap_token.rs"]
mod auth_desktop_bootstrap_token;
#[path = "auth/dpop.rs"]
mod auth_dpop;
#[path = "auth/policy.rs"]
mod auth_policy;
#[path = "auth/replay_markers.rs"]
mod auth_replay_markers;
#[path = "auth/session_tokens.rs"]
mod auth_session_tokens;
#[path = "auth/transport_security.rs"]
mod auth_transport_security;
#[path = "auth/utils.rs"]
mod auth_utils;
mod cloud {
    #[path = "config.rs"]
    pub mod config;
    #[path = "service_protocol.rs"]
    pub mod service_protocol;
    #[path = "service_selection_lock.rs"]
    pub mod service_selection_lock;
    #[path = "user_manager_oom.rs"]
    pub mod user_manager_oom;
}
mod checkpoint_authored_paths;
mod checkpoint_context;
mod checkpoint_diff;
mod checkpoint_turn_range;
mod claude_model_options;
#[path = "provider/codex_chat_gpt_models.rs"]
mod codex_chat_gpt_models;
#[path = "provider/codex_chat_gpt_session_lock.rs"]
mod codex_chat_gpt_session_lock;
#[path = "provider/codex_mcp_elicitation.rs"]
mod codex_mcp_elicitation;
mod codex_model_options;
mod compile_cache;
mod db;
mod desktop_update {
    #[path = "desktop_update_marker.rs"]
    pub mod desktop_update_marker;
}
mod device;
mod diff_contents;
mod file_search;
mod git;
mod git_branch_run;
mod git_command_error;
mod git_execute;
mod git_failure_detail;
mod git_failure_reason;
mod git_pull;
mod git_pull_run;
mod git_ref_run;
mod git_switch_ref;
mod git_switch_ref_run;
mod git_worktree_add;
mod git_worktree_remove;
mod git_worktree_run;
#[path = "guest/guest_view.rs"]
mod guest_view;
mod http_cors;
mod ignore_patterns;
mod image_mime;
mod inference;
#[path = "inference/inference_stops.rs"]
mod inference_stops;
mod internal;
mod iso;
mod keybinding_shortcut;
mod keybinding_when;
mod keybindings_config;
mod legacy_server_owner;
mod lenient_json;
mod linked_threads;
mod list_delta;
mod list_entries;
mod list_folders;
mod list_refs;
#[path = "inference/local_engine_adapters/mod.rs"]
mod local_engine_adapters;
#[path = "policy/managed_updates.rs"]
mod managed_updates;
mod marketplace;
mod mcp_apps {
    #[path = "mcp_app_snapshot.rs"]
    pub mod mcp_app_snapshot;
}
#[path = "mcp/toolkits/attachment/input.rs"]
mod mcp_attachment_input;
mod methods;
mod net;
mod no_copy_on_write;
mod node_calls;
mod older_settled;
#[path = "auth/payload_signer.rs"]
mod payload_signer;
#[path = "preview/pdf_document_navigation.rs"]
mod pdf_document_navigation;
mod peer_links;
mod pr_linked_threads;
#[path = "preview/preview_agent_activity.rs"]
mod preview_agent_activity;
mod project {
    #[path = "git_clone_progress.rs"]
    pub mod git_clone_progress;
}
mod project_shells;
mod preview {
    #[path = "session_control.rs"]
    pub mod session_control;
}
#[path = "provider/provider_installation_gate.rs"]
mod provider_installation_gate;
mod provider {
    mod acp {
        #[path = "antigravity_client_files.rs"]
        pub mod antigravity_client_files;
    }
    #[path = "codex_managed_token_protocol.rs"]
    pub mod codex_managed_token_protocol;
    pub mod drivers {
        pub mod claude_skill_dispatch;
    }
    #[path = "provider_workspace_id.rs"]
    pub mod provider_workspace_id;
    #[path = "unavailable_provider_snapshot.rs"]
    pub mod unavailable_provider_snapshot;
}
mod proxy;
mod pull_request {
    #[path = "pull_request_review_guide_normalize.rs"]
    pub mod pull_request_review_guide_normalize;
}
#[path = "pull_request/pull_request_viewed_files.rs"]
mod pull_request_viewed_files;
mod request_url;
#[path = "provider/reset_credit_coordinator.rs"]
mod reset_credit_coordinator;
#[path = "resource_monitor/resource_attribution.rs"]
mod resource_attribution;
mod resource_monitor {
    pub mod model;
}
mod review_commits;
mod rpc_initial_items;
mod rpc_log;
mod rpc_scopes;
mod scheduled_tasks;
mod scheduling {
    #[path = "due_hint.rs"]
    pub mod due_hint;
}
mod server_activation;
#[path = "forge/source_control_github/server_git_hub_pull_request_api/mod.rs"]
mod server_git_hub_pull_request_api;
mod server_lifecycle_events;
mod server_settings;
mod settings_models;
mod settings_nested;
mod settings_plain;
#[path = "secrets/settings_secret_value.rs"]
mod settings_secret_value;
mod shell_snapshot_rpcs;
mod sidecar;
mod socket;
mod speech {
    #[path = "platform.rs"]
    pub mod platform;
}
#[path = "environment/stale_while_revalidate.rs"]
mod stale_while_revalidate;
mod task_detail;
mod task_folder;
#[path = "tasks/task_rollup.rs"]
mod task_rollup;
mod team_workspace;
mod terminal_history;
mod terminal_process;
mod terminal_sanitize;
mod terminal_sequence;
mod thread_projection_rpcs;
mod thread_search_rpcs;
mod thread_titles;
mod turn_diff;
mod turn_diff_authored;
mod turn_diff_repositories;
mod turn_item;
mod usage_aggregator;
mod usage_antigravity;
mod usage_claude;
mod usage_codex;
mod usage_codex_history;
mod usage_codex_state;
mod usage_grok;
mod usage_instances;
mod usage_muse;
mod usage_opencode;
mod usage_pi;
mod usage_pricing;
mod usage_records;
mod usage_service;
mod usage_summary;
mod usage_transcript;
mod vcs_branch;
mod vcs_status;
mod vcs_write;
mod webhook_deliveries;
#[path = "scheduled_tasks/webhook_template.rs"]
mod webhook_template;
#[path = "process/windows_verbatim_spawn.rs"]
mod windows_verbatim_spawn;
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
    rpc_log::start(std::path::Path::new(&listen.state_dir));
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
mod keybindings_file;
mod milestones;

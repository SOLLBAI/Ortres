//! `ortresd --without-node`: an Ortres home and the web app with no Node server behind them (#1454).
//!
//! It listens on this machine unless told otherwise and refuses what it cannot apply, such as a
//! managed policy.

mod access_feed;
pub mod acp_registry_answers;
mod acp_registry_catalog;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod client_surface_tests;
mod cursor_login;
pub mod database_repair;
mod desktop;
pub(crate) mod facts;
pub mod feeds;
pub(crate) mod first_start;
mod identity_seed;
pub mod inference_access;
mod js_helper;
mod keybindings;
mod launcher_watch;
mod leases;
pub(crate) mod legacy_home;
mod linked_thread_changes;
mod native_events;
mod needed;
#[cfg(all(test, windows))]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod network_roots_tests;
pub(crate) mod new_database;
pub mod no_name_agent;
mod no_name_client;
mod node_scripts;
mod open_code_service;
pub(crate) mod options;
mod probe_commands;
mod provider_answers;
mod provider_services;
mod self_update_answers;
mod server_answers;
pub mod server_log;
mod session_instances;
pub(crate) mod settings;
mod shell_environment;
mod sign_in;
mod speech_engine;
mod startup_progress;
mod tailscale_serve;
mod thread_answers;
mod thread_credentials;
mod thread_dispatch;
mod thread_pull_requests;
mod thread_texts;
mod threads;
mod turn_answers;
mod update_commands;
mod upgrade;
mod upkeep_answers;
pub(crate) mod web_app;
mod work_agent_activity;
pub(crate) mod work_answers;
mod work_clones;
mod work_held_webhooks;
pub(crate) mod work_history_homes;
mod work_keep_awake;
mod work_start;
mod work_team;
mod work_welcome;
mod work_workflows;

use std::borrow::Cow;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use futures::stream;
use futures::{FutureExt as _, StreamExt as _};
use ortres_provider::provider_acp_registry::server_acp_registry_runtime_coordinator::{
    AcpRegistryRuntimeCoordinator, make as make_coordinator,
};
use ortres_provider::provider_core::server_provider_continuation_requests::{
    self, ProviderContinuationRequests,
};
use ortres_provider::provider_core::server_provider_host::ProviderHostPaths;
use ortres_provider::server_harness_memory_limit::harness_memory_limit_bytes;
use ortres_provider::server_mcp_provider_sessions::{self, McpProviderSessions};
use ortres_shared::host_process;
#[cfg(not(windows))]
use ortres_shared::managed_policy_file::run::RegistryKey;
use ortres_shared::managed_policy_file::run::{
    CommandOutput, ManagedPolicyFileError, PlatformPolicyDeps, decode_text,
};
use ortres_shared::shell::ResolvedSpawnCommand;
use ortres_shared::shell::resolve_command_path::{SpawnCommandOptions, resolve_spawn_command};
use ortres_store::database_storage::{BoxFuture, ServerRestart};
use ortres_store::migrations::LATEST_MIGRATION_ID;
use serde_json::{Value, json};
use tokio::sync::{Notify, oneshot, watch};

use self::acp_registry_catalog::{AgentRuntimes, Catalog};
use self::keybindings::Keybindings;
use self::launcher_watch::Launcher;
use self::options::{DEFAULT_PORT, Given, Options};
use self::provider_answers::{Providers, Registered};
use self::provider_services::DesktopShell;
use self::settings::SettingsService;
use self::shell_environment::ShellEnvironment;
use self::tailscale_serve::TailscaleServe;
use self::thread_credentials::ThreadCredentials;
use self::thread_texts::ThreadTexts;
use crate::acp_registry_host::{own_agent_environment, supervised};
use crate::auth::mtls_server::{MtlsServerOptionsInput, resolve_mtls_server_config};
use crate::auth_mtls_pki::ensure_local_mtls_pki::{EnsureLocalMtlsPkiHost, ensure_for_server};
use crate::auth_server_secret_store::{ServerSecretStore, chmod};
use crate::database_storage_host::{Activation, DATABASE_STORAGE};
use crate::device_test_host::DeviceTestHost;
use crate::listen::{Listen, TlsFiles};
use crate::marketplace::catalog::product_template_instructions::MARKETPLACE_CATALOG;
use crate::milestones::orchestration_milestones;
use crate::no_copy_on_write::mark_no_copy_on_write;
use crate::orchestrator_runtime::card_methods::sweep_secret_requests;
use crate::orchestrator_runtime::takeover_rpc::Alone;
use crate::owned_tables::OwnedTables;
use crate::policy::managed_policy::{self, ManagedPolicy};
use crate::process::node_child_process_spawner::NodeChildProcessSpawner;
use crate::provider::project_settings_override_sweep::start_sweep as sweep_project_overrides;
use crate::provider::provider_instance_registry::Scope;
use crate::resource_monitor::desktop_host_channel::record_desktop_host_sample_health::DesktopHostChannel;
use crate::resource_monitor::resource_monitor::bridge::{RESOURCES, own_binary, own_sampler};
use crate::resource_monitor::resource_monitor_binary::ResourceMonitorBinary;
use crate::server_ownership::{
    AcquireServerOwnershipError, OwnershipHostProcess, ServerOwnership, acquire_server_ownership,
    is_state_dir_owned,
};
use crate::server_settings_codec::patch::decode_server_patch;
use crate::server_update_settings::Update;
use crate::service_launcher::trial_server;
use crate::source_control::source_control_definitions::source_control_definitions;
use crate::speech::cloud_speech::{self, CloudSpeech};
use crate::subscribe_server_config::{KEYBINDINGS_CHANGES, SETTINGS_CHANGES};
use crate::terminal_without_node::{self, Devices};
use crate::texts_without_node::{self, GetWriter, Writer};
use crate::watch_directory_replacements::AbortOnDrop;
use crate::worktree_checkout_cache::WorktreeCheckoutCache;
use crate::{
    forge_without_node, git_without_node, process_runner, provider_sign_in, proxy, shutdown,
};

/// Has no effect. Installed shims, services and launch agents name it, always first.
pub const ARGUMENT: &str = "--without-node";
/// For the providers' programs to end.
const CLOSE_WAIT: Duration = Duration::from_secs(5);
/// Of what Windows leaves a server whose console was closed, for what stops after the threads, and
/// for what stops after the providers.
const AFTER_THREADS: Duration = Duration::from_millis(1250);
const AFTER_PROVIDERS: Duration = Duration::from_millis(750);

/// `argv` may start with [`ARGUMENT`]. Returns the exit code.
pub fn main(argv: Vec<String>) -> i32 {
    let launcher = Launcher::of_this_process();
    // Held until nothing of this server writes any more.
    let mut held = None;
    let named = usize::from(argv.first().is_some_and(|first| first == ARGUMENT));
    let given = Given::parse(argv.into_iter().skip(named), host_process::environment());
    let result = given.and_then(|given| {
        let runtime = crate::runtime()?;
        let serving = crate::close_agents_after(run(&given, launcher, &mut held));
        shutdown::run_to_end(runtime, serving, shutdown::RUNTIME_GRACE)
    });
    if let Err(error) = &result {
        tracing::error!(error = format!("{error:#}"), "The server stopped");
    }
    server_log::flush(Duration::from_secs(1));
    drop(held);
    exit_code(result)
}

fn exit_code(result: anyhow::Result<()>) -> i32 {
    let Err(error) = result else {
        return 0;
    };
    eprintln!("Error: {error:#}");
    error
        .downcast_ref::<AcquireServerOwnershipError>()
        .and_then(AcquireServerOwnershipError::exit_code)
        .unwrap_or(1)
}

async fn run(
    given: &Given,
    launcher: Launcher,
    held: &mut Option<ServerOwnership>,
) -> anyhow::Result<()> {
    let mut stop = shutdown::StopRequests::new()?;
    let agents = Scope::default();
    let tailscale = Arc::new(TailscaleServe::new());
    let restart = Arc::new(Notify::new());
    let ended = tokio::select! {
        ended = Box::pin(serve_home(given, launcher, held, &agents, &tailscale, &restart)) => ended,
        () = stop.next() => Ok(()),
        // Whatever started the server does so again once it is gone, or is gone itself.
        () = restart.notified() => Ok(()),
    };
    crate::auth::cli_channel::close();
    crate::auth::owner::begin_stop();
    crate::orchestrator_runtime::run::begin_stop();
    crate::plugins::begin_stop();
    let limit = shutdown::within(CLOSE_WAIT, AFTER_THREADS);
    let tailscale = tokio::spawn(tokio::time::timeout(limit, async move {
        tailscale.stop().await;
    }));
    if shutdown::is_closing() {
        // Their shells end with this process anyway, but their histories have to be written.
        tokio::spawn(crate::terminal_rpc::TERMINALS.stop_now());
    }
    // First, over providers that still answer. Its own task, as `close_agents_after` waits for it
    // where this does not.
    let threads = tokio::spawn(async {
        crate::workflows::host::WORKFLOWS.close().await;
        work_workflows::close().await;
        crate::orchestrator_runtime::run::stop().await;
    });
    let limit = shutdown::within(CLOSE_WAIT, AFTER_THREADS);
    if tokio::time::timeout(limit, threads).await.is_err() {
        tracing::warn!("the threads were still stopping when the providers closed");
    }
    let limit = shutdown::within(CLOSE_WAIT, AFTER_PROVIDERS);
    if tokio::time::timeout(limit, agents.close()).await.is_err() {
        tracing::warn!("the providers were still closing when ortresd stopped");
    }
    // Printing panics on a console that is gone.
    if matches!(tailscale.await, Ok(Err(_))) && !shutdown::is_closing() {
        eprintln!("Tailscale Serve did not answer in time; its route may still be on");
    }
    stop.exit_when_asked_again(async {
        crate::terminal_rpc::TERMINALS.stop_now().await;
        crate::plugins::stop_now().await;
        server_log::flush(Duration::from_millis(250));
    });
    // Giving the tunnel back asks the relay, which there is no time for; cloudflared ends later.
    if !shutdown::is_closing() {
        crate::auth::owner::stop_alone().await;
    }
    ended
}

/// Serves until a listener fails.
async fn serve_home(
    given: &Given,
    launcher: Launcher,
    held: &mut Option<ServerOwnership>,
    agents: &Scope,
    tailscale: &TailscaleServe,
    restart: &Arc<Notify>,
) -> anyhow::Result<()> {
    let options = options::read(given).await?;
    let _launcher = (options.is_of_desktop_app())
        .then(|| launcher_watch::stop_with(launcher, Arc::clone(restart)));
    let mut startup_progress = None;
    let listen = prepare_home(&options, held, &mut startup_progress).await?;
    server_log::start(Path::new(&listen.state_dir), options.log_level);
    // Before the providers, so that it closes after them.
    native_events::start(Path::new(&listen.state_dir), agents).await;
    ortres_fs::collation::sort_alone(&listen.collation_locale);
    let desktop = options.desktop_bootstrap.as_ref();
    if let Some(secret) = desktop.and_then(|desktop| desktop.readiness.as_ref()) {
        crate::http_without_node::prove_launch_with(secret.value().to_owned());
    }
    let mut prepared = crate::prepare().await?;
    let (registered, registration) = watch::channel(None);
    // One pair for the providers and for what answers about their agents.
    let agents_of_registry = (
        Arc::new(Catalog::new(&options.base_dir)?),
        make_coordinator(),
    );
    agents_of_registry.0.sweep_temp_folders().await;
    acp_registry_answers::own_sign_in_pages(&agents_of_registry.1);
    acp_registry_answers::own_statuses(&registration);
    let owned = own_settings(
        &options,
        &prepared,
        registration,
        agents_of_registry.clone(),
        restart,
    )
    .await?;
    let (settings, credentials, devices, (desktop, shell, _watches)) = owned;
    let resource_monitor = resource_monitor(&options);
    own_agent_environment(resource_monitor.resolve().ok());
    let monitor = RESOURCES.run_alone(own_sampler(resource_monitor), Arc::clone(&desktop) as _);
    let _monitor = (monitor.await)
        .map_err(|error| anyhow::anyhow!("the resource monitor did not start: {error:?}"))?;
    terminal_without_node::start_terminals(prepared.vcs.node(), &options.base_dir)
        .map_err(anyhow::Error::msg)?;
    crate::plugins::own(&options.base_dir).context("the plugins cannot be served")?;
    let address = serve(&listen, options.static_dir.clone(), &mut prepared).await?;
    let _pruning = self_update_answers::prune_on_start(&options);
    let update_outcome = trial_server::confirm(
        &options.base_dir.to_string_lossy(),
        &facts::app_version().unwrap_or_default(),
    )
    .await
    .context("the service launcher did not switch to this version")?;
    let _sweeping = sweep_project_overrides(&settings, &prepared.tables);
    credentials.open(Path::new(&listen.state_dir), address)?;
    if let Err(error) = desktop.announce_server_ready().await {
        tracing::warn!(cause = %error.message(), "the desktop app was not told that the server is ready");
    }
    let port = address.port();
    println!(
        "Serving the web app at {} without Node.",
        options.local_origin(port)
    );
    if let Some(parts) = crate::server_get_config::parts().await {
        parts.set_interfaces(tokio::task::spawn_blocking(facts::network_interfaces).await?);
    }
    work_start::start(&options, &prepared, &settings).await?;
    let caches = options.base_dir.join("caches");
    let mut servers = std::mem::take(&mut prepared.servers);
    // One pair for the providers and for the threads.
    let mcp_sessions = server_mcp_provider_sessions::make();
    let continuation_requests = server_provider_continuation_requests::layer();
    let catalog = Arc::clone(&agents_of_registry.0);
    let providers = async {
        let shared = (
            mcp_sessions.clone(),
            continuation_requests.clone(),
            Arc::clone(&credentials),
        );
        let started = start_providers(
            &options,
            &prepared,
            (settings.clone(), (shell, desktop.path_changes())),
            shared,
            agents_of_registry,
            port,
            agents,
        );
        let started = started.await.context("the providers did not start")?;
        registered.send_replace(Some(Arc::clone(&started)));
        let started_at = crate::owned_tables::now_millis();
        // Nothing is swept before the clients are told that the server is ready.
        let (activate, activated) = oneshot::channel::<()>();
        let activated = async {
            if activated.await.is_err() {
                std::future::pending::<()>().await;
            }
        };
        // Before anybody can sign in, and only where somebody can.
        let _following = if crate::auth::owner::opens_alone() {
            let home = threads::Home {
                base_dir: &options.base_dir,
                cwd: &options.cwd,
                migration_head: LATEST_MIGRATION_ID,
            };
            let alone = Alone {
                mcp_sessions,
                continuation_requests,
                auth: started.auth.clone(),
                session_runtimes: Arc::new(move |host| {
                    let catalog = Arc::clone(&catalog);
                    AgentRuntimes { catalog, host }.session_runtimes()
                }),
            };
            let linked = inference_access::start(&credentials, &prepared.tables, &started);
            let linked = linked
                .await
                .context("the inference gateway did not start")?;
            let running = threads::start(home, prepared.vcs.node(), &started, alone);
            let following = running.await.context("the threads did not start")?;
            sweep_secret_requests(Path::new(&listen.secrets_dir));
            let threads = crate::orchestrator_runtime::run::running();
            let threads = threads.map_err(anyhow::Error::msg)?;
            let telling_milestones = match prepared.tables.reader().await {
                Some(sql) => Some(orchestration_milestones::follow(&threads, sql)),
                None => {
                    tracing::warn!("orchestration milestone stream failed: no database");
                    None
                }
            };
            let looking = thread_pull_requests::follow(
                threads,
                Arc::clone(&prepared.vcs),
                prepared.background.should_run_opportunistic_work(),
            );
            // Workflow runs start threads, and nobody asks for one before the sign-in.
            let cleaning =
                work_start::start_over_threads(&options, &prepared, &settings, activated.boxed());
            let cleaning = cleaning.await?;
            maintain_database(&options, &prepared.tables, restart).await?;
            Some((linked, following, looking, telling_milestones, cleaning))
        } else {
            None
        };
        let signed_in = sign_in::start(&options, &listen, held.as_ref(), port).await?;
        drop(startup_progress);
        let pairing_link = match signed_in {
            sign_in::SignIn::Closed => {
                println!("Nobody can sign in here yet, so only the web page itself loads.");
                None
            }
            sign_in::SignIn::Open { pairing_link } => {
                if let Some(serve_port) = options.tailscale_serve_port {
                    let host = options.host.as_deref();
                    tailscale.keep(host, port, serve_port).await;
                }
                pairing_link
            }
        };
        let secrets_dir = Path::new(&listen.secrets_dir);
        let _waking = work_held_webhooks::start(secrets_dir).await?;
        let _publishing = work_agent_activity::start(secrets_dir, started_at).await?;
        let _after_the_start = crate::orchestrator_runtime::run::running()
            .ok()
            .map(|threads| {
                (
                    work_welcome::tell_of_older_threads(&threads, &prepared.lifecycle),
                    work_welcome::pull_projects(
                        settings.clone(),
                        Arc::clone(&prepared.tables),
                        Arc::clone(&prepared.vcs),
                    ),
                    work_keep_awake::start(&threads, &settings, &prepared.tables),
                )
            });
        work_welcome::tell(&options, &settings, &prepared.lifecycle, update_outcome).await?;
        // Nobody waits for it where no threads run.
        let _ = activate.send(());
        if let Some(link) = pairing_link.filter(|_| options.opens_browser) {
            work_welcome::open_browser(&link).await;
        }
        work_start::follow(settings.clone()).await;
        anyhow::Ok(())
    };
    let telling = settings::answers::tell_followers(settings.clone(), caches);
    tokio::select! {
        failed = Box::pin(providers) => failed?,
        () = telling => {}
        () = devices.follow(&options.base_dir, told(settings.changes())) => {}
        ended = servers.join_next() => {
            if let Some(ended) = ended {
                ended??;
            }
        }
    }
    bail!("a listener stopped")
}

/// As Node does with its own database once it runs the threads (DatabaseStorage.ts).
async fn maintain_database(
    options: &Options,
    tables: &OwnedTables,
    restart: &Arc<Notify>,
) -> anyhow::Result<()> {
    let base_dir = text(&options.base_dir)?;
    let restart: ServerRestart = options.starts_again().then(|| {
        let restart = Arc::clone(restart);
        Arc::new(move || {
            restart.notify_one();
            std::future::ready(()).boxed()
        }) as Arc<dyn Fn() -> BoxFuture<()> + Send + Sync>
    });
    let activation = Activation {
        base_dir: base_dir.to_owned(),
        db_path: text(&options.base_dir.join("userdata").join("statev2.sqlite"))?.to_owned(),
        compact_command: database_repair::command(
            host_process::platform(),
            &host_process::executable_path(),
            base_dir,
        ),
        restart,
    };
    let maintained = DATABASE_STORAGE.own(tables, activation).await;
    maintained.map_err(|failure| anyhow!("the database is not maintained: {failure:?}"))
}

type AgentsOfRegistry = (Arc<Catalog>, AcpRegistryRuntimeCoordinator);
/// What the providers share with the threads.
type SharedWithThreads = (
    McpProviderSessions,
    ProviderContinuationRequests,
    Arc<ThreadCredentials>,
);

fn resource_monitor(options: &Options) -> ResourceMonitorBinary {
    let given = options.desktop_bootstrap.as_ref();
    own_binary(given.and_then(|given| given.resource_monitor.as_deref()))
}

/// After [`crate::serve`], which makes the services that this takes from it.
async fn start_providers(
    options: &Options,
    prepared: &crate::Prepared,
    (settings, shell): (SettingsService, DesktopShell),
    (mcp_sessions, continuation_requests, credentials): SharedWithThreads,
    (acp_registry, acp_coordinator): AgentsOfRegistry,
    port: u16,
    agents: &Scope,
) -> anyhow::Result<Arc<Providers>> {
    let state_dir = options.base_dir.join("userdata");
    let secrets = crate::secrets::secret_host::SECRETS.get();
    let ports = crate::preview::port_scanner::rpc::PORT_DISCOVERY.get();
    let chat_gpt = provider_services::own_chat_gpt(&state_dir, &options.local_origin(port))?;
    provider_sign_in::settle_at_end(chat_gpt.clone());
    let supervisor = resource_monitor(options).resolve();
    let environment = provider_services::repaired().await?;
    let environment = supervised(environment, supervisor.as_deref().ok());
    if let Err(error) = &supervisor
        && harness_memory_limit_bytes(&environment) > 0
    {
        tracing::warn!(%error, "the memory limit of the agents cannot be kept");
    }
    let inputs = provider_services::Inputs {
        node: Arc::clone(prepared.vcs.node()),
        settings,
        secrets: secrets.context("no secrets")?.resolver(),
        credentials,
        ports: Arc::clone(ports.context("no port discovery")?),
        should_run_scope_work: prepared.background.should_run_scope_work(),
        mcp_sessions,
        continuation_requests,
        chat_gpt,
        acp_registry,
        acp_coordinator,
        paths: ProviderHostPaths {
            cwd: text(&options.cwd)?.to_owned(),
            base_dir: text(&options.base_dir)?.to_owned(),
            provider_status_cache_dir: text(&options.base_dir.join("caches"))?.to_owned(),
            attachments_dir: text(&state_dir.join("attachments"))?.to_owned(),
            state_dir: text(&state_dir)?.to_owned(),
        },
        environment,
        home: host_process::home_directory(),
        shell,
    };
    let started = provider_services::start(inputs, agents).await?;
    provider_sign_in::answer_alone(started.auth.clone());
    Ok(started)
}

/// That something is there to read now, then each change of it.
fn told<T: Clone + Send + Sync + 'static>(changes: watch::Receiver<T>) -> feeds::Events {
    let later = stream::unfold(changes, |mut changes| async move {
        changes.changed().await.ok()?;
        Some((Value::Null, changes))
    });
    stream::iter([Value::Null]).chain(later).boxed()
}

/// The encoded `ServerProvider`s.
fn snapshots_of(providers: Registered) -> crate::guest_share_service::GetProviders {
    Arc::new(move || {
        let providers = providers.clone();
        Box::pin(async move {
            let Some(providers) = provider_answers::registered(providers).await else {
                return Vec::new();
            };
            let snapshots = providers.registry.get_providers().await;
            snapshots.iter().map(|snapshot| json!(snapshot)).collect()
        })
    })
}

/// The models of the providers of this server, for its texts.
fn writer_of(providers: Registered, settings: git_without_node::ReadSettings) -> GetWriter {
    let texts = Arc::new(ThreadTexts::new(settings));
    Arc::new(move || {
        let (texts, providers) = (Arc::clone(&texts), providers.clone());
        Box::pin(async move {
            let providers = provider_answers::registered(providers).await?;
            let snapshots = providers.registry.get_providers().await;
            Some(Writer {
                texts: texts.generation(&providers).await.ok()?,
                providers: snapshots.iter().map(|snapshot| json!(snapshot)).collect(),
            })
        })
    })
}

/// Makes this process the owner of the settings, the keybindings and the providers, for every part
/// that asks Node about them.
async fn own_settings(
    options: &Options,
    prepared: &crate::Prepared,
    providers: Registered,
    (acp_registry, acp_coordinator): AgentsOfRegistry,
    restart: &Arc<Notify>,
) -> anyhow::Result<(
    SettingsService,
    Arc<ThreadCredentials>,
    Arc<Devices>,
    (Arc<DesktopHostChannel>, ShellEnvironment, [AbortOnDrop; 3]),
)> {
    let state_dir = options.base_dir.join("userdata");
    let settings = SettingsService::open_with_policy(
        &state_dir,
        state_dir.join("statev2.sqlite"),
        managed_policy::in_force().cloned(),
    )?;
    let keybindings = Keybindings::of(state_dir.join("keybindings.json"));
    let (watch, keybindings_watch) = (settings.start().await?, keybindings.start().await?);
    settings::clients::own(&settings);
    let policy = Arc::clone(&prepared.background);
    let shell = ShellEnvironment::default();
    let (desktop, following) = desktop::start(options, &settings, policy, &shell).await?;
    let watches = [watch, keybindings_watch, following];
    let told_updates = Arc::clone(&desktop);
    let about_settings = settings::answers::answer_here(settings.clone());
    let about_server = server_answers::answer_here(&state_dir, settings.clone())?;
    let about_updates = self_update_answers::answer_here(options, restart)?;
    let device_hosts = Arc::new(DeviceTestHost::new(&state_dir));
    let of_clients = settings::clients::answer_here(settings.clone(), device_hosts);
    let about_keybindings = keybindings.answer_here();
    let about_providers = provider_answers::answer_here(providers.clone());
    let about_turns = turn_answers::answer_here(providers.clone(), settings.clone());
    let about_upkeep = upkeep_answers::answer_here(providers.clone());
    let about_acp_agents = acp_registry_answers::answer_here(
        acp_registry,
        acp_coordinator,
        providers.clone(),
        settings.clone(),
    );
    let of_threads = providers.clone();
    let registered = providers.clone();
    let of_workflows = providers.clone();
    let of_speech = providers.clone();
    let of_guests = snapshots_of(providers.clone());
    let told_settings = settings.clone();
    let about_feeds = feeds::answer_here(Box::new(move |feed| match feed["topic"].as_str()? {
        "settings" => Some(settings::answers::changes(&told_settings)),
        SETTINGS_CHANGES => Some(told(told_settings.changes())),
        KEYBINDINGS_CHANGES => Some(told(keybindings.changes())),
        "serverConfig" => Some(provider_answers::feed(
            providers.clone(),
            feed["options"].clone(),
        )),
        "desktopUpdates" => Some(desktop::updates(&told_updates)),
        "authAccess" => access_feed::events(),
        _ => None,
    }));
    let followed = settings.clone();
    let read_settings: git_without_node::ReadSettings = Arc::new(move || {
        let settings = followed.clone();
        Box::pin(async move { settings.get().await.ok() })
    });
    let credentials = ThreadCredentials::new(
        Arc::clone(&read_settings),
        thread_credentials::serves_thread(Arc::clone(&prepared.tables)),
        inference_access::snapshots(),
    );
    let about_credentials = credentials.answer_here();
    let about_threads = thread_answers::answer_here(of_threads, Arc::clone(&read_settings));
    let updated = settings.clone();
    let update_settings: forge_without_node::UpdateSettings = Arc::new(move |patch| {
        let settings = updated.clone();
        Box::pin(async move {
            let patch = decode_server_patch(&patch).ok_or("The patch does not fit the settings")?;
            let update = Update {
                patch,
                instance_mutation: None,
            };
            // Not why: it can hold what the settings hold.
            let updated = settings.update(update).await;
            updated
                .map(drop)
                .map_err(|_| "The settings were not saved".to_owned())
        })
    });
    let about_forge = forge_without_node::answer_here(forge_without_node::Inputs {
        settings: Arc::clone(&read_settings),
        update_settings: Arc::clone(&update_settings),
    });
    let about_forge = about_forge.map_err(anyhow::Error::msg)?;
    let writer = writer_of(registered, Arc::clone(&read_settings));
    crate::http_without_node::voice::open(crate::http_without_node::voice::Voice {
        cloud: CloudSpeech::new(cloud_speech::Inputs {
            settings: Arc::clone(&read_settings),
            update_settings: Arc::clone(&update_settings),
            secrets: Arc::new(|| {
                let secrets = crate::secrets::secret_host::SECRETS.get()?;
                Some(secrets.resolver())
            }),
            http: crate::fetch_client::direct_client(),
        }),
        local: speech_engine::open(
            of_speech,
            &state_dir,
            Arc::clone(&read_settings),
            Arc::clone(&update_settings),
        ),
        settings: Arc::clone(&read_settings),
        writer: Arc::clone(&writer),
    });
    let devices = Devices::new(
        Arc::clone(&read_settings),
        update_settings,
        Arc::new(|references| {
            Box::pin(async move {
                match crate::secrets::secret_host::SECRETS.get() {
                    Some(secrets) => secrets.resolver().read(&references, false).await,
                    None => vec![None; references.len()],
                }
            })
        }),
    );
    let secrets_dir = state_dir.join("secrets");
    crate::http_without_node::guest::open(crate::http_without_node::guest::Sources {
        settings: Arc::clone(&read_settings),
        providers: of_guests,
        secrets: Arc::new(ServerSecretStore::open(&secrets_dir)?),
        attachments_dir: text(&state_dir.join("attachments"))?.to_owned(),
    });
    let about_work = work_answers::answer_here(work_answers::Inputs {
        tables: Arc::clone(&prepared.tables),
        secrets: Arc::new(ServerSecretStore::open(&secrets_dir)?),
        secrets_dir,
        http: crate::fetch_client::direct_client(),
        workflow_code: work_workflows::WorkflowCode::own(
            of_workflows,
            Arc::clone(prepared.vcs.node()),
        ),
    });
    let vcs = Arc::clone(&prepared.vcs);
    let about_texts = texts_without_node::answer_here(texts_without_node::Inputs {
        settings: Arc::clone(&read_settings),
        writer,
        threads: Arc::new(texts_without_node::StoredThreads(Arc::clone(
            &prepared.tables,
        ))),
        git: Arc::new(move || vcs.git()),
        definitions: Arc::new(source_control_definitions().map_err(anyhow::Error::msg)?),
        templates: texts_without_node::host_templates(Arc::new(git_without_node::made_hosts)),
        triage_host: texts_without_node::triage_host(
            &options.base_dir,
            facts::server_facts(options)["version"]
                .as_str()
                .unwrap_or_default(),
        ),
    });
    let about_terminals = terminal_without_node::answer_here(terminal_without_node::Inputs {
        settings: Arc::clone(&read_settings),
        devices: Arc::clone(&devices),
        state_dir,
    });
    let cache_dir = options.base_dir.join("caches/worktree-checkouts");
    let home = host_process::home_directory();
    if let Some(cache) = WorktreeCheckoutCache::new(cache_dir, home) {
        prepared.vcs.set_checkout_cache(Arc::clone(&cache));
        tokio::spawn(follow_checkout_setting(settings.clone(), cache));
    }
    let about_git = git_without_node::answer_here(git_without_node::Inputs {
        vcs: Arc::clone(&prepared.vcs),
        tables: Arc::clone(&prepared.tables),
        settings: read_settings,
        should_run_scope_work: prepared.background.should_run_scope_work(),
        hosts: Arc::new(git_without_node::made_hosts),
        base_dir: text(&options.base_dir)?.to_owned(),
        home: host_process::home_directory(),
    });
    prepared
        .vcs
        .node()
        .answer_here(Box::new(move |tag, payload| {
            about_settings(tag, payload)
                .or_else(|| of_clients(tag, payload))
                .or_else(|| about_keybindings(tag, payload))
                .or_else(|| about_providers(tag, payload))
                .or_else(|| about_turns(tag, payload))
                .or_else(|| about_upkeep(tag, payload))
                .or_else(|| about_feeds(tag, payload))
                .or_else(|| about_git(tag, payload))
                .or_else(|| about_forge(tag, payload))
                .or_else(|| about_terminals(tag, payload))
                .or_else(|| about_texts(tag, payload))
                .or_else(|| about_credentials(tag, payload))
                .or_else(|| about_work(tag, payload))
                .or_else(|| about_acp_agents(tag, payload))
                .or_else(|| about_threads(tag, payload))
                .or_else(|| about_server(tag, payload))
                .or_else(|| about_updates(tag, payload))
        }));
    Ok((settings, credentials, devices, (desktop, shell, watches)))
}

/// Turning fast checkout off deletes its cache right away, not at the next worktree.
async fn follow_checkout_setting(settings: SettingsService, cache: Arc<WorktreeCheckoutCache>) {
    let mut changes = settings.changes();
    let mut last = None;
    while changes.changed().await.is_ok() {
        let Ok(current) = settings.get().await else {
            continue;
        };
        let enabled = current["fastWorktreeCheckout"] == true;
        if last.replace(enabled) != Some(enabled) && !enabled {
            cache.clear();
        }
    }
}

/// Opens the public listener, with the web app behind the other routes. Returns its address.
async fn serve(
    listen: &Listen,
    static_dir: Option<PathBuf>,
    prepared: &mut crate::Prepared,
) -> anyhow::Result<SocketAddr> {
    let web = web_of(listen, static_dir)?;
    let addresses = crate::serve(listen, prepared, web).await?;
    crate::http_without_node::live::listens_on(&addresses);
    addresses.first().copied().context("no public listener")
}

fn web_of(listen: &Listen, static_dir: Option<PathBuf>) -> anyhow::Result<proxy::Web> {
    let hooks = Arc::new(work_start::webhook_route(Path::new(&listen.secrets_dir))?);
    Ok(proxy::Web {
        app: Arc::new(web_app::WebApp::open(static_dir)),
        hooks,
    })
}

/// A machine without a Git has the bare name, as with Node: each use fails, and the threads, the
/// sign-in and the rest go on. So does one whose Git needs a shell, which Node would keep.
fn git_command(git: ResolvedSpawnCommand) -> String {
    if git.shell {
        "git".to_owned()
    } else {
        git.command
    }
}

/// What Node does with its home before it listens. Nothing in it changes before `held` is set,
/// which keeps every other server out.
async fn prepare_home(
    options: &Options,
    held: &mut Option<ServerOwnership>,
    progress_out: &mut Option<startup_progress::StartupProgressReporter>,
) -> anyhow::Result<Listen> {
    // Node listens everywhere then and still calls itself reachable from this machine only.
    if options.host.as_deref() == Some("") {
        bail!("the host is empty; 0.0.0.0 stands for every interface");
    }
    let platform = host_process::platform();
    managed_policy::put_in_force(policy_to_serve(&policy_deps(), platform).await?);

    let base_dir = &options.base_dir;
    let state_dir = base_dir.join("userdata");
    *held = Some(own_home(&state_dir).await?);
    let first_start = first_start::copy_expected(&state_dir);
    let progress = startup_progress::StartupProgressReporter::start(&state_dir, first_start);
    let version = facts::app_version().unwrap_or_default();
    if let Some(copy) =
        first_start::copy_before_start(&state_dir, &version, crate::owned_tables::now_millis())?
    {
        println!("Copied the state of this home to {}", copy.display());
    }
    if first_start {
        progress.checking();
    }
    *progress_out = Some(progress);

    let database = state_dir.join("statev2.sqlite");
    std::fs::create_dir_all(&options.cwd)
        .with_context(|| format!("could not make the folder {}", options.cwd.display()))?;
    make_directories(base_dir, &state_dir, &database).await?;
    let secrets_dir = state_dir.join("secrets");
    let secrets = ServerSecretStore::open(&secrets_dir)?;
    identity_seed::ensure(&secrets)?;
    // Upload links are only signed with a key that is there.
    secrets.get_or_create_random("asset-access-signing-key", 32)?;
    // Before anything here opens the database, and before an upgrade of it, as with Node.
    database_repair::run_requested(&database).await;
    // Not on another thread: a stop request then waits until the file is there or is not. Being
    // killed is safe at any point.
    new_database::ensure(&database, &mut |line| println!("{line}"))?;

    // `checkServerReachability` without a policy.
    let host = options.host.as_deref().unwrap_or("127.0.0.1");
    let port = match options.port {
        Some(port) => port,
        None => {
            let net = ortres_shared::net::make();
            net.find_available_port(DEFAULT_PORT, Some(host)).await?
        }
    };
    let mtls_dir = state_dir.join("mtls");
    if let Some(files) = &options.mtls {
        ensure_certificates(files, host, text(&mtls_dir)?).await?;
    }
    let git = resolve_spawn_command("git", &[], &SpawnCommandOptions::default());
    let mut server_facts = facts::server_facts(options);
    server_facts["serverSelfUpdate"] = if options.is_supervised {
        json!("boot-service")
    } else {
        Value::Null
    };
    Ok(Listen {
        host: Some(host.to_owned()),
        port,
        private_network_only: options.private_network_only,
        mtls: options.mtls.is_some(),
        tls: options.mtls.clone(),
        home_dir: host_process::home_directory(),
        state_dir: text(&state_dir)?.to_owned(),
        secrets_dir: text(&secrets_dir)?.to_owned(),
        mtls_dir: text(&mtls_dir)?.to_owned(),
        db_path: text(&database)?.to_owned(),
        migration_head: LATEST_MIGRATION_ID,
        git_command: Some(git_command(git)),
        collation_locale: facts::collation_locale(),
        managed_policy: false,
        marketplace: crate::marketplace::Marketplace {
            library_dir: text(&base_dir.join("library"))?.to_owned(),
            catalog: Some(Cow::Borrowed(&MARKETPLACE_CATALOG)),
        },
        cwd: Some(text(&options.cwd)?.to_owned()),
        no_self_update: !options.is_supervised,
        server_facts: Some(server_facts),
    })
}

fn ownership_host() -> (OwnershipHostProcess, process_runner::ProcessRunner) {
    let platform = host_process::platform();
    let environment: HashMap<String, String> = host_process::environment()
        .into_iter()
        .filter_map(|(name, value)| value.map(|value| (name, value)))
        .collect();
    let runner = process_runner::make(
        Arc::new(NodeChildProcessSpawner::default()),
        platform,
        environment.clone(),
        None,
    );
    let host = OwnershipHostProcess {
        platform: platform.to_owned(),
        environment,
        user_id: host_process::user_id(),
        home_directory: host_process::home_directory(),
        launcher_connected: false,
    };
    (host, runner)
}

/// Keeps every other server out of this home while what it returns lives.
pub(crate) async fn own_home(
    state_dir: &Path,
) -> Result<ServerOwnership, AcquireServerOwnershipError> {
    let (host, runner) = ownership_host();
    let runtime_state = state_dir.join("server-runtime.json");
    acquire_server_ownership(&runtime_state, &host, &runner).await
}

/// Whether a server runs on this home.
pub(crate) async fn is_home_owned(state_dir: &Path) -> bool {
    let (host, runner) = ownership_host();
    is_state_dir_owned(&state_dir.join("server-runtime.json"), &host, &runner).await
}

/// `auth/mtls_server.rs` reads these certificates again for the listener, without the names of this
/// machine, so they have to be there by then.
async fn ensure_certificates(files: &TlsFiles, host: &str, mtls_dir: &str) -> anyhow::Result<()> {
    let input = MtlsServerOptionsInput {
        enabled: true,
        mtls_dir: mtls_dir.to_owned(),
        host: Some(host.to_owned()),
        cert_path: files.cert_path.clone(),
        key_path: files.key_path.clone(),
        ca_path: files.ca_path.clone(),
    };
    let ensure = ensure_for_server(EnsureLocalMtlsPkiHost::live());
    let resolved = resolve_mtls_server_config(&input, &ensure).await?;
    println!("Starting local TLS 1.3 mTLS server");
    println!("  caFingerprint256: {}", resolved.ca_fingerprint256);
    println!("  serverFingerprint256: {}", resolved.server_fingerprint256);
    println!("  managedPki: {}", resolved.is_managed_pki);
    Ok(())
}

fn text(path: &Path) -> anyhow::Result<&str> {
    path.to_str()
        .with_context(|| format!("{} is not valid text", path.display()))
}

async fn run_command(command: String, args: Vec<String>) -> Result<CommandOutput, String> {
    let output = tokio::process::Command::new(command)
        .args(args)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|error| error.to_string())?;
    Ok(CommandOutput {
        stdout: decode_text(&output.stdout),
        exit_code: output.status.code().map_or(-1, i64::from),
    })
}

pub(crate) fn policy_deps() -> PlatformPolicyDeps {
    PlatformPolicyDeps {
        spawn: Arc::new(|command, args| Box::pin(run_command(command, args))),
        #[cfg(windows)]
        read_machine_key: managed_policy::windows_registry::read_machine_key(),
        #[cfg(not(windows))]
        read_machine_key: Arc::new(|_| Box::pin(async { Ok(None::<RegistryKey>) })),
        file_exists: Arc::new(|path| std::fs::exists(path).map_err(|error| error.to_string())),
        read_file: Arc::new(|path| std::fs::read(path).map_err(|error| error.to_string())),
    }
}

/// The administrator's policy for this machine.
pub(crate) async fn installed_policy(
    platform: &str,
) -> Result<ManagedPolicy, ManagedPolicyFileError> {
    managed_policy::make(&policy_deps(), platform, "latest", |_| None).await
}

/// The policy to serve under. One that cannot be read, or that has a limit nothing here
/// enforces, keeps the server from starting.
async fn policy_to_serve(
    deps: &PlatformPolicyDeps,
    platform: &str,
) -> anyhow::Result<ManagedPolicy> {
    let policy = managed_policy::make(deps, platform, "latest", |_| None).await?;
    let unenforced = managed_policy::unenforced_limits(&policy);
    if !unenforced.is_empty() {
        bail!(
            "the managed policy in {} sets {}, which this version does not enforce",
            policy.path,
            unenforced.join(", ")
        );
    }
    Ok(policy)
}

/// The commands that write a home themselves do not follow a policy yet.
pub(crate) async fn refuse_managed_policy(platform: &str) -> anyhow::Result<()> {
    let policy = installed_policy(platform).await?;
    if policy.summary.is_some() {
        bail!(
            "a managed policy applies here ({}), which this command does not follow yet",
            policy.path
        );
    }
    Ok(())
}

/// `ensureServerDirectories` of config.ts.
pub(crate) async fn make_directories(
    base_dir: &Path,
    state_dir: &Path,
    database: &Path,
) -> anyhow::Result<()> {
    // Only files made after the mark get it.
    if !database.exists() {
        mark_no_copy_on_write(text(state_dir)?).await;
    }
    let logs = state_dir.join("logs");
    for folder in [
        logs.join("provider"),
        logs.join("terminals"),
        state_dir.join("attachments"),
        base_dir.join("worktrees"),
        base_dir.join("caches"),
    ] {
        std::fs::create_dir_all(&folder)
            .with_context(|| format!("could not make the folder {}", folder.display()))?;
    }
    if let Err(error) = chmod(state_dir, 0o700) {
        tracing::warn!(
            "could not keep {} to its owner: {error}",
            state_dir.display()
        );
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use tracing::level_filters::LevelFilter;

    use super::options::Mode;
    use super::*;
    use crate::node_calls::NodeCallError;

    pub(super) fn options(home: &Path, static_dir: Option<PathBuf>) -> Options {
        Options {
            mode: Mode::Web,
            base_dir: home.join("base"),
            cwd: home.join("work"),
            host: None,
            private_network_only: false,
            port: Some(0),
            static_dir,
            dev_server: None,
            mtls: None,
            tailscale_serve_port: None,
            bootstraps_project: false,
            opens_browser: false,
            is_headless: false,
            log_level: LevelFilter::WARN,
            is_supervised: false,
            desktop_bootstrap: None,
        }
    }

    #[tokio::test]
    async fn has_the_certificates_before_it_listens() {
        let home = tempfile::tempdir().unwrap();
        let mut options = options(home.path(), None);
        options.mtls = Some(TlsFiles::default());
        let mut held = None;
        let listen = prepare_home(&options, &mut held, &mut None).await.unwrap();
        assert!(listen.mtls);
        assert_eq!(listen.tls, Some(TlsFiles::default()));
        let certificate = Path::new(&listen.mtls_dir).join("server-cert.pem");
        let ensured = std::fs::read_to_string(certificate).unwrap();
        let served = crate::auth::mtls_server::for_listen(&listen).await;
        let served = served.unwrap().unwrap();
        assert!(served.is_managed_pki);
        assert_eq!(served.https_options.cert, ensured);
    }

    #[tokio::test]
    async fn refuses_a_part_of_the_certificates() {
        let home = tempfile::tempdir().unwrap();
        let mut options = options(home.path(), None);
        options.mtls = Some(TlsFiles {
            cert_path: Some("cert.pem".to_owned()),
            ..TlsFiles::default()
        });
        let refused = prepare_home(&options, &mut None, &mut None)
            .await
            .unwrap_err();
        assert!(refused.to_string().contains("--tls-key"), "{refused}");
    }

    #[tokio::test]
    async fn advertises_self_update_only_when_the_launcher_started_it() {
        for supervised in [false, true] {
            let home = tempfile::tempdir().unwrap();
            let mut options = options(home.path(), None);
            options.is_supervised = supervised;
            let mut held = None;
            let listen = prepare_home(&options, &mut held, &mut None).await.unwrap();
            assert_eq!(listen.no_self_update, !supervised);
            assert_eq!(
                listen.server_facts.as_ref().unwrap()["serverSelfUpdate"],
                if supervised {
                    json!("boot-service")
                } else {
                    Value::Null
                }
            );
            drop(held);
        }
    }

    #[tokio::test]
    async fn serves_the_web_app_of_an_empty_home() {
        let home = tempfile::tempdir().unwrap();
        let web = home.path().join("web");
        std::fs::create_dir(&web).unwrap();
        std::fs::write(web.join("index.html"), "the page").unwrap();
        let options = options(home.path(), Some(web));
        let mut held = None;
        let mut listen = prepare_home(&options, &mut held, &mut None).await.unwrap();
        let state_dir = options.base_dir.join("userdata");
        assert!(
            state_dir
                .join("secrets/e2ee-identity-seed-v1.bin")
                .is_file()
        );
        assert!(state_dir.join("statev2.sqlite").is_file());

        let second = prepare_home(&options, &mut None, &mut None)
            .await
            .unwrap_err();
        let second = second.downcast_ref::<AcquireServerOwnershipError>();
        assert!(matches!(
            second,
            Some(AcquireServerOwnershipError::AlreadyRunning(_))
        ));

        assert_eq!(listen.host.as_deref(), Some("127.0.0.1"));
        assert!(options.cwd.is_dir());

        assert_eq!(listen.server_facts.as_ref().unwrap()["mode"], "web");
        // The services of a git and the parts of the config stay with this process, which other
        // tests share.
        listen.git_command = None;
        listen.server_facts = None;
        let mut prepared = crate::prepare().await.unwrap();
        // Nothing registers providers, so that no program of this machine is started.
        let (_registered, registration) = watch::channel(None);
        let agents_of_registry = (
            Arc::new(Catalog::new(&options.base_dir).unwrap()),
            make_coordinator(),
        );
        let restart = Arc::default();
        let _settings = own_settings(
            &options,
            &prepared,
            registration,
            agents_of_registry,
            &restart,
        )
        .await
        .unwrap();
        let ask = |tag: &'static str| {
            let node = prepared.vcs.node().clone();
            async move { node.call(tag, json!({}), Duration::from_secs(30)).await }
        };
        assert_eq!(ask("peerLinksEnabled").await, Ok(json!(false)));
        assert!(options.base_dir.join("userdata/keybindings.json").is_file());
        assert_eq!(ask("anotherTag").await, Err(NodeCallError::NotConnected));
        let missing = needed::missing(prepared.vcs.node());
        assert_eq!(missing, Vec::<String>::new());
        let address = serve(&listen, options.static_dir.clone(), &mut prepared)
            .await
            .unwrap();
        let port = address.port();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let get = |path: &str| client.get(format!("http://127.0.0.1:{port}{path}")).send();
        let page = get("/threads/1").await.unwrap();
        assert_eq!(page.headers()["x-frame-options"], "DENY");
        assert_eq!(page.text().await.unwrap(), "the page");
        assert_eq!(get("/api/auth/session").await.unwrap().status(), 503);
    }

    #[test]
    fn has_a_git_command_without_a_git_too() {
        let git = |command: &str, shell: bool| {
            git_command(ResolvedSpawnCommand {
                command: command.to_owned(),
                args: Vec::new(),
                shell,
            })
        };
        assert_eq!(git("/usr/bin/git", false), "/usr/bin/git");
        assert_eq!(git("git", false), "git");
        assert_eq!(git("C:\\shims\\git.cmd", true), "git");
    }

    #[tokio::test]
    async fn starts_again_on_the_same_home() {
        let home = tempfile::tempdir().unwrap();
        let options = options(home.path(), None);
        let seed = options
            .base_dir
            .join("userdata/secrets/e2ee-identity-seed-v1.bin");
        let mut held = None;
        prepare_home(&options, &mut held, &mut None).await.unwrap();
        let first = std::fs::read(&seed).unwrap();
        drop(held.take());
        prepare_home(&options, &mut held, &mut None).await.unwrap();
        assert_eq!(std::fs::read(&seed).unwrap(), first);
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod managed_policy_tests {
    use ortres_shared::managed_policy_file::run::RegistryKey;
    use serde_json::{Value, json};

    use super::*;

    /// The real reader, given a temporary file in place of this machine's policy.
    fn installed(file: &Path) -> PlatformPolicyDeps {
        let (exists, read) = (file.to_owned(), file.to_owned());
        PlatformPolicyDeps {
            spawn: Arc::new(|_, _| Box::pin(async { Err("no commands".to_owned()) })),
            read_machine_key: Arc::new(|_| Box::pin(async { Ok(None::<RegistryKey>) })),
            file_exists: Arc::new(move |_| Ok(exists.exists())),
            read_file: Arc::new(move |_| std::fs::read(&read).map_err(|error| error.to_string())),
        }
    }

    async fn start_under(policy: &Value) -> anyhow::Result<ManagedPolicy> {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("policy.json");
        std::fs::write(&file, policy.to_string()).unwrap();
        policy_to_serve(&installed(&file), "linux").await
    }

    #[tokio::test]
    async fn serves_under_a_policy_it_enforces() {
        let policy = start_under(&json!({
            "schemaVersion": 1,
            "organization": "Example Corp",
            "settings": { "enableAgentBrowserAccess": { "value": false, "locked": true } },
            "limits": {
                "maxRuntimeMode": "auto",
                "worktreeLayoutCommands": false,
                "providers": { "allowedDrivers": ["codex"] },
                "webhookTasks": true,
            },
        }))
        .await
        .expect("a policy");
        assert_eq!(
            policy.summary.as_ref().unwrap()["organization"],
            "Example Corp"
        );
        assert_eq!(
            managed_policy::max_runtime_mode::<crate::managed_settings::RuntimeMode>(&policy),
            Some(crate::managed_settings::RuntimeMode::Auto)
        );
    }

    #[tokio::test]
    async fn does_not_start_with_a_limit_it_does_not_enforce() {
        let refused = start_under(&json!({
            "schemaVersion": 1,
            "organization": "Example Corp",
            "limits": { "connect": false, "clients": ["desktop"] },
        }))
        .await
        .expect_err("a refusal")
        .to_string();
        assert!(
            refused.contains("limits.connect") && refused.contains("limits.clients"),
            "{refused}"
        );
    }

    #[tokio::test]
    async fn does_not_start_with_a_policy_it_cannot_read() {
        let refused = start_under(&json!({ "organization": 1 }))
            .await
            .expect_err("a refusal");
        let path = ortres_shared::managed_policy_file::run::managed_policy_path("linux");
        assert!(refused.to_string().contains(&path), "{refused}");
    }
}

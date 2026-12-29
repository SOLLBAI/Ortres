//! `ortresd --without-node`: an Ortres home and the web app with no Node server behind them (#1454).
//!
//! Off unless asked for, and only a part of the server: nobody can sign in yet (#1137). It listens
//! on this machine unless told otherwise and refuses what it cannot apply, such as a managed policy
//! or local mTLS. What `proxy.rs` hands to Node goes to a listener of this process instead, so no
//! other program can take that port and read the secret in those requests.

mod access_feed;
pub mod acp_registry_answers;
mod acp_registry_catalog;
mod desktop;
mod facts;
pub mod feeds;
mod identity_seed;
mod inference_links;
mod keybindings;
mod leases;
mod needed;
mod new_database;
mod no_name_client;
mod open_code_service;
mod options;
mod probe_commands;
mod provider_answers;
mod provider_services;
mod server_answers;
mod session_instances;
mod settings;
mod sign_in;
mod thread_answers;
mod thread_credentials;
mod thread_dispatch;
mod thread_texts;
mod threads;
mod turn_answers;
mod upgrade;
mod upkeep_answers;
mod web_app;
mod work_answers;
mod work_clones;
mod work_start;
mod work_team;
mod work_workflows;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use axum::Router;
use axum::middleware::from_fn_with_state;
use futures::StreamExt as _;
use futures::stream;
use ortres_provider::provider_acp_registry::server_acp_registry_runtime_coordinator::{
    AcpRegistryRuntimeCoordinator, make as make_coordinator,
};
use ortres_provider::provider_core::server_provider_continuation_requests::{
    self, ProviderContinuationRequests,
};
use ortres_provider::provider_core::server_provider_host::ProviderHostPaths;
use ortres_provider::server_mcp_provider_sessions::{self, McpProviderSessions};
use ortres_shared::host_process;
#[cfg(not(windows))]
use ortres_shared::managed_policy_file::run::RegistryKey;
use ortres_shared::managed_policy_file::run::{CommandOutput, PlatformPolicyDeps, decode_text};
use ortres_shared::shell::ResolvedSpawnCommand;
use ortres_shared::shell::resolve_command_path::{SpawnCommandOptions, resolve_spawn_command};
use ortres_store::migrations::LATEST_MIGRATION_ID;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::watch;

use self::acp_registry_catalog::Catalog;
use self::keybindings::Keybindings;
use self::options::{DEFAULT_PORT, Given, Options};
use self::provider_answers::{Providers, Registered};
use self::settings::SettingsService;
use self::thread_credentials::ThreadCredentials;
use self::thread_texts::ThreadTexts;
use crate::auth_server_secret_store::{ServerSecretStore, chmod};
use crate::device_test_host::DeviceTestHost;
use crate::no_copy_on_write::mark_no_copy_on_write;
use crate::orchestrator_runtime::takeover_rpc::Alone;
use crate::policy::managed_policy;
use crate::process::node_child_process_spawner::NodeChildProcessSpawner;
use crate::provider::provider_instance_registry::Scope;
use crate::resource_monitor::desktop_host_channel::record_desktop_host_sample_health::DesktopHostChannel;
use crate::scheduled_tasks::webhook_route;
use crate::server_ownership::{
    AcquireServerOwnershipError, OwnershipHostProcess, ServerOwnership, acquire_server_ownership,
};
use crate::server_settings_codec::patch::decode_server_patch;
use crate::server_update_settings::Update;
use crate::sidecar::Listen;
use crate::source_control::source_control_definitions::source_control_definitions;
use crate::subscribe_server_config::{KEYBINDINGS_CHANGES, SETTINGS_CHANGES};
use crate::terminal_without_node::{self, Devices};
use crate::texts_without_node::{self, GetWriter, Writer};
use crate::watch_directory_replacements::AbortOnDrop;
use crate::{forge_without_node, git_without_node, process_runner, shutdown};

/// Has to come first, so that no command of Node's can carry it by chance.
pub const ARGUMENT: &str = "--without-node";
/// For the providers' programs to end.
const CLOSE_WAIT: Duration = Duration::from_secs(5);

/// `argv` starts with [`ARGUMENT`]. Returns the exit code.
pub fn main(argv: Vec<String>) -> i32 {
    // Held until nothing of this server writes any more.
    let mut held = None;
    let given = Given::parse(argv.into_iter().skip(1), host_process::environment());
    let result = given.and_then(|given| {
        let runtime = crate::runtime()?;
        let serving = crate::close_agents_after(run(&given, &mut held));
        shutdown::run_to_end(runtime, serving, shutdown::RUNTIME_GRACE)
    });
    drop(held);
    let Err(error) = result else {
        return 0;
    };
    eprintln!("Error: {error:#}");
    error
        .downcast_ref::<AcquireServerOwnershipError>()
        .and_then(AcquireServerOwnershipError::exit_code)
        .unwrap_or(1)
}

async fn run(given: &Given, held: &mut Option<ServerOwnership>) -> anyhow::Result<()> {
    let mut stop = shutdown::StopRequests::new()?;
    let agents = Scope::default();
    let ended = tokio::select! {
        ended = Box::pin(serve_home(given, held, &agents)) => ended,
        () = stop.next() => Ok(()),
    };
    crate::auth::cli_channel::close();
    crate::auth::owner::begin_stop();
    crate::orchestrator_runtime::run::begin_stop();
    // First, over providers that still answer. Its own task, as `close_agents_after` waits for it
    // where this does not.
    let threads = tokio::spawn(async {
        crate::workflows::host::WORKFLOWS.close().await;
        crate::orchestrator_runtime::run::stop().await;
    });
    if tokio::time::timeout(CLOSE_WAIT, threads).await.is_err() {
        tracing::warn!("the threads were still stopping when the providers closed");
    }
    if tokio::time::timeout(CLOSE_WAIT, agents.close())
        .await
        .is_err()
    {
        tracing::warn!("the providers were still closing when ortresd stopped");
    }
    stop.exit_when_asked_again(crate::terminal_rpc::TERMINALS.stop_now());
    crate::auth::owner::stop_alone().await;
    ended
}

/// Serves until a listener fails.
async fn serve_home(
    given: &Given,
    held: &mut Option<ServerOwnership>,
    agents: &Scope,
) -> anyhow::Result<()> {
    let options = options::read(given).await?;
    let listen = prepare_home(&options, held).await?;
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
    let owned = own_settings(
        &options,
        &prepared,
        registration,
        agents_of_registry.clone(),
    )
    .await?;
    let (settings, credentials, devices, (desktop, _watches)) = owned;
    terminal_without_node::start_terminals(prepared.vcs.node(), &options.base_dir)
        .map_err(anyhow::Error::msg)?;
    let address = serve(&listen, options.static_dir.clone(), &mut prepared).await?;
    credentials.open(Path::new(&listen.state_dir), address)?;
    if let Err(error) = desktop.announce_server_ready().await {
        tracing::warn!(cause = %error.message(), "the desktop app was not told that the server is ready");
    }
    let port = address.port();
    let origin = crate::net::resolve_local_origin(listen.host.as_deref(), port);
    println!("Serving the web app at {origin} without Node.");
    if let Some(parts) = crate::server_get_config::parts().await {
        parts.set_interfaces(tokio::task::spawn_blocking(facts::network_interfaces).await?);
    }
    work_start::start(&options, &prepared, &settings).await?;
    let caches = options.base_dir.join("caches");
    let mut servers = std::mem::take(&mut prepared.servers);
    // One pair for the providers and for the threads.
    let mcp_sessions = server_mcp_provider_sessions::make();
    let continuation_requests = server_provider_continuation_requests::layer();
    let providers = async {
        let shared = (mcp_sessions.clone(), continuation_requests.clone());
        let started = start_providers(
            &options,
            &prepared,
            settings.clone(),
            shared,
            agents_of_registry,
            agents,
        );
        let started = started.await.context("the providers did not start")?;
        registered.send_replace(Some(Arc::clone(&started)));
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
            };
            let running = threads::start(home, prepared.vcs.node(), &started, alone);
            Some(running.await.context("the threads did not start")?)
        } else {
            None
        };
        if !sign_in::start(&options, &listen, held.as_ref(), port).await? {
            println!("Nobody can sign in here yet, so only the web page itself loads.");
        }
        std::future::pending::<anyhow::Result<()>>().await
    };
    let telling = settings::answers::tell_followers(settings.clone(), caches);
    tokio::select! {
        failed = Box::pin(providers) => failed?,
        () = telling => {}
        () = work_start::follow(settings.clone()) => {}
        () = devices.follow(&options.base_dir, told(settings.changes())) => {}
        ended = servers.join_next() => {
            if let Some(ended) = ended {
                ended??;
            }
        }
    }
    bail!("a listener stopped")
}

type AgentsOfRegistry = (Arc<Catalog>, AcpRegistryRuntimeCoordinator);

/// After [`crate::serve`], which makes the services that this takes from it.
async fn start_providers(
    options: &Options,
    prepared: &crate::Prepared,
    settings: SettingsService,
    (mcp_sessions, continuation_requests): (McpProviderSessions, ProviderContinuationRequests),
    (acp_registry, acp_coordinator): AgentsOfRegistry,
    agents: &Scope,
) -> anyhow::Result<Arc<Providers>> {
    let state_dir = options.base_dir.join("userdata");
    let secrets = crate::secrets::secret_host::SECRETS.get();
    let ports = crate::preview::port_scanner::rpc::PORT_DISCOVERY.get();
    let inputs = provider_services::Inputs {
        node: Arc::clone(prepared.vcs.node()),
        settings,
        secrets: secrets.context("no secrets")?.resolver(),
        ports: Arc::clone(ports.context("no port discovery")?),
        should_run_scope_work: prepared.background.should_run_scope_work(),
        mcp_sessions,
        continuation_requests,
        acp_registry,
        acp_coordinator,
        paths: ProviderHostPaths {
            cwd: text(&options.cwd)?.to_owned(),
            base_dir: text(&options.base_dir)?.to_owned(),
            provider_status_cache_dir: text(&options.base_dir.join("caches"))?.to_owned(),
            attachments_dir: text(&state_dir.join("attachments"))?.to_owned(),
            state_dir: text(&state_dir)?.to_owned(),
        },
        environment: provider_services::repaired().await?,
        home: host_process::home_directory(),
    };
    provider_services::start(inputs, agents).await
}

/// That something is there to read now, then each change of it.
fn told<T: Clone + Send + Sync + 'static>(changes: watch::Receiver<T>) -> feeds::Events {
    let later = stream::unfold(changes, |mut changes| async move {
        changes.changed().await.ok()?;
        Some((Value::Null, changes))
    });
    stream::iter([Value::Null]).chain(later).boxed()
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
) -> anyhow::Result<(
    SettingsService,
    Arc<ThreadCredentials>,
    Arc<Devices>,
    (Arc<DesktopHostChannel>, [AbortOnDrop; 3]),
)> {
    let state_dir = options.base_dir.join("userdata");
    let settings = SettingsService::open(&state_dir, state_dir.join("statev2.sqlite"))?;
    let keybindings = Keybindings::of(state_dir.join("keybindings.json"));
    let (watch, keybindings_watch) = (settings.start().await?, keybindings.start().await?);
    let policy = Arc::clone(&prepared.background);
    let (desktop, following) = desktop::start(options, &settings, policy).await?;
    let watches = [watch, keybindings_watch, following];
    let told_updates = Arc::clone(&desktop);
    let about_settings = settings::answers::answer_here(settings.clone());
    let about_server = server_answers::answer_here(&state_dir, settings.clone())?;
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
    let about_work = work_answers::answer_here(work_answers::Inputs {
        tables: Arc::clone(&prepared.tables),
        secrets: Arc::new(ServerSecretStore::open(&secrets_dir)?),
        secrets_dir,
        http: crate::fetch_client::direct_client(),
    });
    let vcs = Arc::clone(&prepared.vcs);
    let about_texts = texts_without_node::answer_here(texts_without_node::Inputs {
        settings: Arc::clone(&read_settings),
        writer: writer_of(registered, Arc::clone(&read_settings)),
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
        }));
    Ok((settings, credentials, devices, (desktop, watches)))
}

/// Opens the public listener, with the web app where `proxy.rs` expects Node. Returns its address.
async fn serve(
    listen: &Listen,
    static_dir: Option<PathBuf>,
    prepared: &mut crate::Prepared,
) -> anyhow::Result<SocketAddr> {
    let in_nodes_place = TcpListener::bind("127.0.0.1:0").await?;
    prepared.internal_port = in_nodes_place.local_addr()?.port();
    prepared.socket = crate::socket::Behind::Nothing;
    let hooks = Arc::new(work_start::webhook_route(Path::new(&listen.secrets_dir))?);
    let app = Router::new()
        .fallback(web_app::answer)
        .with_state(Arc::new(web_app::WebApp::open(static_dir)))
        .layer(from_fn_with_state(hooks, webhook_route::layer));
    prepared
        .servers
        .spawn(axum::serve(in_nodes_place, app).into_future());
    let addresses = crate::serve(listen, prepared).await?;
    addresses.first().copied().context("no public listener")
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
) -> anyhow::Result<Listen> {
    // Node listens everywhere then and still calls itself reachable from this machine only.
    if options.host.as_deref() == Some("") {
        bail!("the host is empty; 0.0.0.0 stands for every interface");
    }
    let platform = host_process::platform();
    refuse_managed_policy(platform).await?;

    let base_dir = &options.base_dir;
    let state_dir = base_dir.join("userdata");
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
    let runtime_state = state_dir.join("server-runtime.json");
    *held = Some(acquire_server_ownership(&runtime_state, &host, &runner).await?);

    let database = state_dir.join("statev2.sqlite");
    std::fs::create_dir_all(&options.cwd)
        .with_context(|| format!("could not make the folder {}", options.cwd.display()))?;
    make_directories(base_dir, &state_dir, &database).await?;
    let secrets_dir = state_dir.join("secrets");
    let secrets = ServerSecretStore::open(&secrets_dir)?;
    identity_seed::ensure(&secrets)?;
    // Upload links are only signed with a key that is there.
    secrets.get_or_create_random("asset-access-signing-key", 32)?;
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
    let git = resolve_spawn_command("git", &[], &SpawnCommandOptions::default());
    // The same line Node sends, so that what is left out here reads as it does from an older Node.
    let listen = json!({
        "host": host,
        "port": port,
        "privateNetworkOnly": options.private_network_only,
        "mtls": false,
        "homeDir": host_process::home_directory(),
        "stateDir": text(&state_dir)?,
        "secretsDir": text(&secrets_dir)?,
        "mtlsDir": text(&state_dir.join("mtls"))?,
        "dbPath": text(&database)?,
        "migrationHead": LATEST_MIGRATION_ID,
        "gitCommand": git_command(git),
        "collationLocale": facts::collation_locale(),
        "managedPolicy": false,
        "marketplaceLibraryDir": text(&base_dir.join("library"))?,
        "marketplaceCatalog": null,
        "cwd": text(&options.cwd)?,
        "serverSelfUpdate": null,
        "serverFacts": facts::server_facts(options),
    });
    Listen::parse(&format!("ORTRES_SIDECAR_LISTEN {listen}"))
        .context("ortresd does not read its own listen line")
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

/// Node enforces a policy; what is served here would not follow one.
async fn refuse_managed_policy(platform: &str) -> anyhow::Result<()> {
    let deps = PlatformPolicyDeps {
        spawn: Arc::new(|command, args| Box::pin(run_command(command, args))),
        #[cfg(windows)]
        read_machine_key: managed_policy::windows_registry::read_machine_key(),
        #[cfg(not(windows))]
        read_machine_key: Arc::new(|_| Box::pin(async { Ok(None::<RegistryKey>) })),
        file_exists: Arc::new(|path| std::fs::exists(path).map_err(|error| error.to_string())),
        read_file: Arc::new(|path| std::fs::read(path).map_err(|error| error.to_string())),
    };
    let policy = managed_policy::make(&deps, platform, "latest", |_| None).await?;
    if policy.summary.is_some() {
        bail!(
            "a managed policy applies here ({}), which only the Node server enforces",
            policy.path
        );
    }
    Ok(())
}

/// `ensureServerDirectories` of config.ts.
async fn make_directories(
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

    use super::options::Mode;
    use super::*;
    use crate::node_calls::NodeCallError;

    fn options(home: &Path, static_dir: Option<PathBuf>) -> Options {
        Options {
            mode: Mode::Web,
            base_dir: home.join("base"),
            cwd: home.join("work"),
            host: None,
            private_network_only: false,
            port: Some(0),
            static_dir,
            desktop_bootstrap: None,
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
        let mut listen = prepare_home(&options, &mut held).await.unwrap();
        let state_dir = options.base_dir.join("userdata");
        assert!(
            state_dir
                .join("secrets/e2ee-identity-seed-v1.bin")
                .is_file()
        );
        assert!(state_dir.join("statev2.sqlite").is_file());

        let second = prepare_home(&options, &mut None).await.unwrap_err();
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
        let _settings = own_settings(&options, &prepared, registration, agents_of_registry)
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
        prepare_home(&options, &mut held).await.unwrap();
        let first = std::fs::read(&seed).unwrap();
        drop(held.take());
        prepare_home(&options, &mut held).await.unwrap();
        assert_eq!(std::fs::read(&seed).unwrap(), first);
    }
}

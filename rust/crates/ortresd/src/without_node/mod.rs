//! `ortresd --without-node`: an Ortres home and the web app with no Node server behind them (#1454).
//!
//! Off unless asked for, and only a part of the server: nobody can sign in yet (#1137). It listens
//! on this machine unless told otherwise and refuses what it cannot apply, such as a managed policy
//! or local mTLS. What `proxy.rs` hands to Node goes to a listener of this process instead, so no
//! other program can take that port and read the secret in those requests.

mod facts;
mod feeds;
mod identity_seed;
mod keybindings;
mod new_database;
mod options;
mod probe_commands;
mod provider_answers;
mod provider_services;
mod settings;
mod sign_in;
mod upgrade;
mod web_app;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use axum::Router;
use futures::StreamExt as _;
use futures::stream;
use ortres_provider::provider_core::server_provider_host::ProviderHostPaths;
use ortres_shared::host_process;
#[cfg(not(windows))]
use ortres_shared::managed_policy_file::run::RegistryKey;
use ortres_shared::managed_policy_file::run::{CommandOutput, PlatformPolicyDeps, decode_text};
use ortres_shared::shell::resolve_command_path::{SpawnCommandOptions, resolve_spawn_command};
use ortres_store::migrations::LATEST_MIGRATION_ID;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::watch;

use self::keybindings::Keybindings;
use self::options::{DEFAULT_PORT, Given, Options};
use self::provider_answers::{Providers, Registered};
use self::settings::SettingsService;
use crate::auth_server_secret_store::{ServerSecretStore, chmod};
use crate::no_copy_on_write::mark_no_copy_on_write;
use crate::policy::managed_policy;
use crate::process::node_child_process_spawner::NodeChildProcessSpawner;
use crate::provider::provider_instance_registry::Scope;
use crate::server_ownership::{
    AcquireServerOwnershipError, OwnershipHostProcess, ServerOwnership, acquire_server_ownership,
};
use crate::sidecar::Listen;
use crate::subscribe_server_config::{KEYBINDINGS_CHANGES, SETTINGS_CHANGES};
use crate::watch_directory_replacements::AbortOnDrop;
use crate::{git_without_node, process_runner, shutdown};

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
    let mut prepared = crate::prepare().await?;
    let (registered, registration) = watch::channel(None);
    let (settings, _watches) = own_settings(&options, &prepared, registration).await?;
    let port = serve(&listen, options.static_dir.clone(), &mut prepared).await?;
    let origin = crate::net::resolve_local_origin(listen.host.as_deref(), port);
    println!("Serving the web app at {origin} without Node.");
    if let Some(parts) = crate::server_get_config::parts().await {
        parts.set_interfaces(tokio::task::spawn_blocking(facts::network_interfaces).await?);
    }
    if !sign_in::start(&options, &listen, held.as_ref(), port).await? {
        println!("Nobody can sign in here yet, so only the web page itself loads.");
    }
    let caches = options.base_dir.join("caches");
    let mut servers = std::mem::take(&mut prepared.servers);
    let providers = async {
        registered.send_replace(Some(
            start_providers(&options, &prepared, settings.clone(), agents).await?,
        ));
        std::future::pending::<anyhow::Result<()>>().await
    };
    let telling = settings::answers::tell_followers(settings.clone(), caches);
    tokio::select! {
        failed = Box::pin(providers) => failed.context("the providers did not start")?,
        () = telling => {}
        ended = servers.join_next() => {
            if let Some(ended) = ended {
                ended??;
            }
        }
    }
    bail!("a listener stopped")
}

/// After [`crate::serve`], which makes the services that this takes from it.
async fn start_providers(
    options: &Options,
    prepared: &crate::Prepared,
    settings: SettingsService,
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

/// Makes this process the owner of the settings, the keybindings and the providers, for every part
/// that asks Node about them.
async fn own_settings(
    options: &Options,
    prepared: &crate::Prepared,
    providers: Registered,
) -> anyhow::Result<(SettingsService, [AbortOnDrop; 2])> {
    let state_dir = options.base_dir.join("userdata");
    let settings = SettingsService::open(&state_dir, state_dir.join("statev2.sqlite"))?;
    let keybindings = Keybindings::of(state_dir.join("keybindings.json"));
    let watches = [settings.start().await?, keybindings.start().await?];
    let about_settings = settings::answers::answer_here(settings.clone());
    let of_clients = settings::clients::answer_here(settings.clone());
    let about_keybindings = keybindings.answer_here();
    let about_providers = provider_answers::answer_here(providers.clone());
    let told_settings = settings.clone();
    let about_feeds = feeds::answer_here(Box::new(move |feed| match feed["topic"].as_str()? {
        "settings" => Some(settings::answers::changes(&told_settings)),
        SETTINGS_CHANGES => Some(told(told_settings.changes())),
        KEYBINDINGS_CHANGES => Some(told(keybindings.changes())),
        "serverConfig" => Some(provider_answers::feed(
            providers.clone(),
            feed["options"].clone(),
        )),
        _ => None,
    }));
    let followed = settings.clone();
    let about_git = git_without_node::answer_here(git_without_node::Inputs {
        vcs: Arc::clone(&prepared.vcs),
        tables: Arc::clone(&prepared.tables),
        settings: Arc::new(move || {
            let settings = followed.clone();
            Box::pin(async move { settings.get().await.ok() })
        }),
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
                .or_else(|| about_feeds(tag, payload))
                .or_else(|| about_git(tag, payload))
        }));
    Ok((settings, watches))
}

/// Opens the public listener, with the web app where `proxy.rs` expects Node. Returns its port.
async fn serve(
    listen: &Listen,
    static_dir: Option<PathBuf>,
    prepared: &mut crate::Prepared,
) -> anyhow::Result<u16> {
    let in_nodes_place = TcpListener::bind("127.0.0.1:0").await?;
    prepared.internal_port = in_nodes_place.local_addr()?.port();
    prepared.socket = crate::socket::Behind::Nothing;
    let app = Router::new()
        .fallback(web_app::answer)
        .with_state(Arc::new(web_app::WebApp::open(static_dir)));
    prepared
        .servers
        .spawn(axum::serve(in_nodes_place, app).into_future());
    let addresses = crate::serve(listen, prepared).await?;
    Ok(addresses.first().context("no public listener")?.port())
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
        "gitCommand": (!git.shell).then_some(git.command),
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
        let _settings = own_settings(&options, &prepared, registration)
            .await
            .unwrap();
        let ask = |tag: &'static str| {
            let node = prepared.vcs.node().clone();
            async move { node.call(tag, json!({}), Duration::from_secs(30)).await }
        };
        assert_eq!(ask("peerLinksEnabled").await, Ok(json!(false)));
        assert!(options.base_dir.join("userdata/keybindings.json").is_file());
        assert_eq!(ask("anotherTag").await, Err(NodeCallError::NotConnected));
        let port = serve(&listen, options.static_dir.clone(), &mut prepared)
            .await
            .unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let get = |path: &str| client.get(format!("http://127.0.0.1:{port}{path}")).send();
        let page = get("/threads/1").await.unwrap();
        assert_eq!(page.headers()["x-frame-options"], "DENY");
        assert_eq!(page.text().await.unwrap(), "the page");
        assert_eq!(get("/api/auth/session").await.unwrap().status(), 503);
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

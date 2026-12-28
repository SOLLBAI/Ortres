//! `apps/server/src/provider/Drivers/CodexDriver.test.ts` (`CD`); the line above a test is the
//! one of its TypeScript case. The updater cases run on a fake Linux machine, so they cover
//! every host.

use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, Ordering};

use ortres_provider::codex_launch_args::codex_app_server_args;
use ortres_provider::provider_core::server_maintenance::ProviderMaintenanceCapabilities;
use ortres_provider::provider_core::server_maintenance_resolver::is_win_get_claude_command_path::{
    ProbeOutput, ResolverServices,
};
use ortres_provider::provider_core::server_maintenance_resolver::make_cached_provider_maintenance_resolution::{
    VersionAdvisoryInput, create_provider_version_advisory, resolve_latest_provider_version,
};
use ortres_provider::provider_core::server_provider_latest_versions::ProviderLatestVersions;
use ortres_provider::provider_core::server_text_generation_operations::GitBranchNames;
use pretty_assertions::assert_eq;
use tokio::sync::mpsc;

use super::*;
use crate::process_runner::{ChildProcessHandle, ChildProcessSpawner};
use crate::provider::codex_provider::OpenCodexAppServer;
use crate::provider::codex_provider::tests::{
    Harness, answers, fake_app_servers, harness, initialize_result, output, settings,
};
use crate::provider::drivers::idle_adapter::IdleAdapter;
use crate::reset_credit_coordinator::layer_test;

/// A Linux machine with these files and symlinks. Only `npm` answers; `mise` fails to start, and
/// nothing else may run.
#[derive(Default)]
pub struct Machine {
    files: Vec<String>,
    links: HashMap<String, String>,
    spawned: Arc<Mutex<Vec<String>>>,
}

impl Machine {
    fn with_file(mut self, path: &str) -> Self {
        self.files.push(path.to_owned());
        self
    }

    fn with_link(mut self, path: &str, target: &str) -> Self {
        self.links.insert(path.to_owned(), target.to_owned());
        self
    }
}

impl ResolverServices for Machine {
    fn host_platform(&self) -> String {
        "linux".to_owned()
    }

    fn host_environment(&self) -> HashMap<String, String> {
        HashMap::from([("PATH".to_owned(), String::new())])
    }

    fn resolve_command_path(&self, command: &str, env: &HashMap<String, String>) -> Option<String> {
        if command.contains('/') {
            return self.exists(command).then(|| command.to_owned());
        }
        let path = env.get("PATH")?;
        path.split(':')
            .map(|directory| format!("{directory}/{command}"))
            .find(|candidate| self.exists(candidate))
    }

    fn exists(&self, path: &str) -> bool {
        self.links.contains_key(path) || self.files.iter().any(|file| file == path)
    }

    fn file_size(&self, path: &str) -> Option<u64> {
        self.read_file_string(path).map(|text| text.len() as u64)
    }

    fn read_file_string(&self, path: &str) -> Option<String> {
        self.exists(path).then(|| "#!/bin/sh\n".to_owned())
    }

    fn real_path(&self, path: &str) -> Option<String> {
        let target = self.links.get(path).cloned();
        target.or_else(|| Some(path.to_owned()))
    }

    fn spawn(
        &self,
        command: &str,
        args: &[String],
        _env: &HashMap<String, String>,
    ) -> BoxFuture<'static, Result<ProbeOutput, String>> {
        if command.ends_with("/mise") {
            let failed = "The fixture's mise does not start".to_owned();
            return std::future::ready(Err(failed)).boxed();
        }
        assert!(
            command == "npm" || command.ends_with("/npm"),
            "{command} must not run"
        );
        self.spawned.lock().unwrap().push(args.join(" "));
        let stdout = match args.first().map(String::as_str) {
            Some("view") => "\"0.164.0\"",
            Some("outdated") => r#"{"@openai/codex":{"latest":"0.153.4"}}"#,
            _ => "",
        };
        let answer = ProbeOutput {
            stdout: stdout.as_bytes().to_vec(),
            exit_code: 0,
        };
        std::future::ready(Ok(answer)).boxed()
    }
}

struct NoProcesses;

impl ChildProcessSpawner for NoProcesses {
    fn spawn(
        &self,
        command: String,
        _args: Vec<String>,
        _cwd: Option<String>,
        _env: Option<HashMap<String, String>>,
        _extend_env: bool,
        _shell: bool,
        _force_kill_after_ms: u64,
    ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, Value>> {
        panic!("{command} must not run")
    }
}

/// Answers only the native channel.
struct NativeChannel(&'static str);

impl RegistryClient for NativeChannel {
    fn get(
        &self,
        url: String,
        _accept: &'static str,
    ) -> BoxFuture<'static, Result<(u16, String), String>> {
        let answer = if url == CODEX_NATIVE_CHANNEL {
            (200, json!({ "tag_name": self.0, "assets": [] }).to_string())
        } else {
            (404, String::new())
        };
        std::future::ready(Ok(answer)).boxed()
    }
}

pub type Adapters = Arc<
    Mutex<
        Vec<(
            ProviderDriverCreateInput<CodexSettings>,
            CodexAdapterV2Options,
        )>,
    >,
>;

pub fn driver_env(codex: CodexProviderServices, machine: Machine) -> (CodexDriverEnv, Adapters) {
    let adapters = Adapters::default();
    let env = CodexDriverEnv {
        snapshot: DriverSnapshotServices {
            get_settings: Arc::new(|| Ok(json!({}))),
            subscribe_settings: Arc::new(|| Ok(futures::stream::pending().boxed())),
            should_run_background_work: Arc::new(|_| false),
            await_server_ready: None,
            log_error: Arc::new(|error| panic!("{error}")),
            commands: codex.commands.clone(),
            http_client: Arc::new(NativeChannel("rust-v0.163.0")),
            latest_versions: Arc::new(ProviderLatestVersions::new()),
            maintenance: Arc::new(machine),
            kernel_release: "6.0.0".to_owned(),
            now_iso: Arc::clone(&codex.now_iso),
        },
        codex,
        host_environment: HashMap::new(),
        platform: "linux".to_owned(),
        gateway: None,
        refresh_model_catalog: Arc::new(|| {}),
        current_model_catalog: Arc::new(|| None),
        reset_credits: Arc::new(layer_test()),
        compatibility: Arc::new(|_| None),
        text_generation: CliTextGenerationServices {
            spawner: Arc::new(NoProcesses),
            attachments_dir: String::new(),
            branch_names: Arc::new(GitBranchNames),
        },
        chat_gpt_models: Arc::new(|_, _| panic!("no ChatGPT catalog expected")),
        watch: Arc::new(|_| futures::stream::pending().boxed()),
        create_codex_adapter_v2: {
            let adapters = Arc::clone(&adapters);
            Arc::new(move |input, options| {
                adapters.lock().unwrap().push((input, options));
                let adapter: Arc<dyn ProviderAdapterV2> = Arc::new(IdleAdapter("codex"));
                std::future::ready(Ok(adapter)).boxed()
            })
        },
        make_codex_managed_runtime: Arc::new(|_| panic!("no managed runtime expected")),
    };
    (env, adapters)
}

pub fn no_app_server() -> OpenCodexAppServer {
    Arc::new(|_| Err(std::io::Error::other("The fixture has no Codex executable")))
}

fn idle_env(machine: Machine) -> (CodexDriverEnv, Adapters) {
    driver_env(harness(no_app_server(), output("", 1)).services, machine)
}

pub fn create_input(
    instance_id: &str,
    config: CodexSettings,
) -> ProviderDriverCreateInput<CodexSettings> {
    ProviderDriverCreateInput {
        instance_id: instance_id.to_owned(),
        display_name: Some("Codex test".to_owned()),
        accent_color: None,
        environment: Vec::new(),
        enabled: false,
        config,
        inference_server_id: None,
    }
}

fn temp_path(directory: &tempfile::TempDir, name: &str) -> String {
    directory.path().join(name).to_string_lossy().into_owned()
}

async fn maintenance_of(
    input: ProviderDriverCreateInput<CodexSettings>,
    machine: Machine,
) -> ProviderMaintenanceCapabilities {
    let (_, snapshot) = create_codex_provider_instance(input, idle_env(machine).0)
        .await
        .unwrap();
    snapshot.resolve_maintenance(false).await
}

fn at_home(binary_path: &str, home_path: &str) -> CodexSettings {
    CodexSettings {
        binary_path: binary_path.to_owned(),
        home_path: home_path.to_owned(),
        ..CodexSettings::default()
    }
}

fn codex_home(capabilities: &ProviderMaintenanceCapabilities) -> &str {
    let update = capabilities.update.as_ref().unwrap();
    &update.env.as_ref().unwrap()["CODEX_HOME"]
}

fn symlinks_supported(directory: &tempfile::TempDir) -> bool {
    #[cfg(windows)]
    return std::os::windows::fs::symlink_file("target", directory.path().join("probe")).is_ok();
    #[cfg(not(windows))]
    return directory.path().is_dir();
}

fn environment(name: &str, value: &str) -> Vec<Value> {
    vec![json!({ "name": name, "value": value, "sensitive": false })]
}

// CD:324
#[tokio::test]
async fn runs_the_standalone_updater_against_the_shared_home_not_the_shadow_home() {
    let directory = tempfile::tempdir().unwrap();
    if !symlinks_supported(&directory) {
        return;
    }
    let shared_home = temp_path(&directory, "codex-home");
    let binary_path = format!("{shared_home}/packages/standalone/bin/codex");
    let settings = CodexSettings {
        shadow_home_path: temp_path(&directory, "codex-shadow"),
        ..at_home(&binary_path, &shared_home)
    };
    let machine = Machine::default().with_file(&binary_path);
    let capabilities = maintenance_of(create_input("codex-shadow", settings), machine).await;
    let update = capabilities.update.as_ref().unwrap();
    assert_eq!(update.executable, binary_path);
    assert_eq!(update.args, ["update"]);
    assert_eq!(update.lock_key, "codex-native");
    assert_eq!(codex_home(&capabilities), shared_home);
}

// CD:366. The adapter's own launch belongs to `createCodexAdapterV2`; this is what the driver
// starts Codex with.
#[tokio::test]
async fn points_a_shadow_homes_bundled_marketplace_at_the_shadow_codex_home() {
    let directory = tempfile::tempdir().unwrap();
    if !symlinks_supported(&directory) {
        return;
    }
    let shadow_home = temp_path(&directory, "codex shadow");
    let settings = CodexSettings {
        enabled: true,
        shadow_home_path: shadow_home.clone(),
        launch_args: "-c model_auto_compact_token_limit=250000".to_owned(),
        ..at_home("codex", &temp_path(&directory, "codex home"))
    };
    let (open, servers) = fake_app_servers(answers(json!({
        "initialize": initialize_result(&shadow_home),
        "skills/list": { "data": [] },
    })));
    let (env, _) = driver_env(harness(open, output("", 1)).services, Machine::default());
    let input = ProviderDriverCreateInput {
        enabled: true,
        ..create_input("codex-shadow", settings)
    };
    let (instance, _) = create_codex_provider_instance(input, env).await.unwrap();
    instance.snapshot_for_cwd.as_ref().unwrap()("/repo")
        .await
        .unwrap();

    let servers = servers.lock().unwrap();
    let command = &servers[0].command;
    let codex_home = ("CODEX_HOME".to_owned(), shadow_home.clone());
    assert!(command.env.as_ref().unwrap().contains(&codex_home));
    let bundled_source = [".tmp", "bundled-marketplaces", "openai-bundled"]
        .iter()
        .fold(Path::new(&shadow_home).to_path_buf(), |path, part| {
            path.join(part)
        });
    let source = json!(bundled_source.to_string_lossy());
    let expected = [
        "app-server".to_owned(),
        "-c".to_owned(),
        "thread_unload_delay_secs=0".to_owned(),
        "-c".to_owned(),
        format!("marketplaces.openai-bundled.source={source}"),
        "-c".to_owned(),
        "model_auto_compact_token_limit=250000".to_owned(),
    ];
    let launch_args = codex_home_launch_args(
        &resolve_codex_home_layout(
            &CodexHomeSettings {
                home_path: temp_path(&directory, "codex home"),
                shadow_home_path: shadow_home,
            },
            "/home/me",
        ),
        "-c model_auto_compact_token_limit=250000",
    );
    assert_eq!(codex_app_server_args(Some(&launch_args)), expected);
    assert!(command.args.ends_with(&expected));
}

// CD:445
#[tokio::test]
async fn runs_the_standalone_updater_against_the_home_that_holds_a_shared_install() {
    // `İ` gets longer when lowercased, so the home must not be sliced from a lowercased copy.
    let install_home = "/t/codex-İnstall";
    let real_path = format!(
        "{install_home}/packages/standalone/releases/0.162.1-x86_64-unknown-linux-musl/bin/codex"
    );
    for account in ["codex-p", "codex-vm"] {
        let machine = Machine::default()
            .with_file(&real_path)
            .with_link("/t/bin/codex", &real_path);
        let settings = at_home("/t/bin/codex", &format!("/t/home-{account}"));
        let capabilities = maintenance_of(create_input(account, settings), machine).await;
        let update = capabilities.update.as_ref().unwrap();
        assert_eq!(update.command, "/t/bin/codex update");
        assert_eq!(update.args, ["update"]);
        assert_eq!(update.lock_key, "codex-native");
        assert_eq!(codex_home(&capabilities), install_home);
    }
}

// CD:504
#[tokio::test]
async fn derives_the_standalone_update_home_from_either_command_path() {
    for (binary_path, real_path, home) in [
        ("/t/codex", "/packages/standalone/bin/codex", "/"),
        (
            "/t/codex",
            "C:\\Packages\\Standalone\\bin\\codex.exe",
            "C:\\",
        ),
        // The standalone tree itself is a symlink, so only the resolved path names its home.
        (
            "/t/install/packages/standalone/bin/codex",
            "/disk/codex/releases/0.163.0/bin/codex",
            "/t/install",
        ),
    ] {
        let machine = Machine::default().with_link(binary_path, real_path);
        let input = create_input("codex-update-home", at_home(binary_path, "/t"));
        assert_eq!(codex_home(&maintenance_of(input, machine).await), home);
    }
}

fn resolved(mut capabilities: ProviderMaintenanceCapabilities) -> ResolvedMaintenance {
    ResolvedMaintenance {
        lookup_latest_version: capabilities.lookup_latest_version.take(),
        capabilities,
    }
}

// CD:549, regression #23937
#[tokio::test]
async fn does_not_advertise_npms_latest_codex_to_a_standalone_install() {
    let binary_path = "/t/codex-home/packages/standalone/current/bin/codex";
    let machine = Machine::default().with_file(binary_path);
    let input = create_input(
        "codex-standalone-latest",
        at_home(binary_path, "/t/codex-home"),
    );
    let capabilities = maintenance_of(input, machine).await;
    assert_eq!(
        capabilities.update.as_ref().unwrap().lock_key,
        "codex-native"
    );

    let capabilities = resolved(capabilities);
    let client: Arc<dyn RegistryClient> = Arc::new(NativeChannel("rust-v0.163.0"));
    let latest_version =
        resolve_latest_provider_version(&ProviderLatestVersions::new(), &client, &capabilities)
            .await;
    assert_eq!(latest_version.as_deref(), Some("0.163.0"));
    let advisory = create_provider_version_advisory(VersionAdvisoryInput {
        driver: DRIVER_KIND,
        current_version: Some("0.163.0"),
        latest_version: latest_version.as_deref(),
        checked_at: None,
        maintenance_capabilities: Some(&capabilities),
    });
    assert_ne!(json!(advisory)["status"], "behind_latest");
}

#[test]
fn reads_the_version_of_a_native_release_tag() {
    for (tag, version) in [
        ("rust-v0.163.0", Some("0.163.0")),
        ("rust-v0.163.0-alpha.1", None),
        ("rust-v0.163", None),
        ("rust-v0..1", None),
        ("v0.163.0", None),
    ] {
        assert_eq!(native_release_version(tag).as_deref(), version, "{tag}");
    }
}

// CD:629
#[tokio::test]
async fn uses_each_instances_environment_codex_home_for_continuation() {
    let directory = tempfile::tempdir().unwrap();
    for account in ["work", "personal", "work "] {
        // Windows drops the trailing space of a path that `std::path::absolute` resolves.
        if cfg!(windows) && account.ends_with(' ') {
            continue;
        }
        let codex_home = temp_path(&directory, account);
        let input = ProviderDriverCreateInput {
            environment: environment("CODEX_HOME", &codex_home),
            ..create_input("account", CodexSettings::default())
        };
        let (instance, _) = create_codex_provider_instance(input, idle_env(Machine::default()).0)
            .await
            .unwrap();
        assert_eq!(
            instance.continuation_identity.continuation_key,
            format!("codex:home:{codex_home}")
        );
        assert_eq!(
            instance.snapshot["continuation"]["groupKey"],
            format!("codex:home:{codex_home}")
        );
    }
}

// CD:648
#[tokio::test]
async fn shares_state_from_the_environment_codex_home_in_a_shadow_home() {
    let directory = tempfile::tempdir().unwrap();
    if !symlinks_supported(&directory) {
        return;
    }
    let codex_home = directory.path().join("custom-codex");
    let shadow_home = directory.path().join("shadow");
    std::fs::create_dir_all(&codex_home).unwrap();
    std::fs::write(codex_home.join("config.toml"), "model = \"custom\"\n").unwrap();
    let settings = CodexSettings {
        shadow_home_path: shadow_home.to_string_lossy().into_owned(),
        ..CodexSettings::default()
    };
    let input = ProviderDriverCreateInput {
        environment: environment("CODEX_HOME", &codex_home.to_string_lossy()),
        ..create_input("env-shadow", settings)
    };
    let (env, adapters) = idle_env(Machine::default());
    let (instance, _) = create_codex_provider_instance(input, env).await.unwrap();
    assert_eq!(
        instance.continuation_identity.continuation_key,
        format!("codex:home:{}", codex_home.display())
    );
    for entry in ["config.toml", "sessions"] {
        let link = std::fs::canonicalize(shadow_home.join(entry)).unwrap();
        assert_eq!(link, std::fs::canonicalize(codex_home.join(entry)).unwrap());
    }
    // The adapter gets the environment's home in place of the blank setting.
    let adapters = adapters.lock().unwrap();
    assert_eq!(adapters[0].0.config.home_path, codex_home.to_string_lossy());
    assert!(adapters[0].1.resolve_runtime.is_none());
}

#[tokio::test]
async fn reports_a_shadow_home_that_is_the_shared_home() {
    let directory = tempfile::tempdir().unwrap();
    let home = temp_path(&directory, "codex-home");
    let settings = CodexSettings {
        shadow_home_path: home.clone(),
        ..at_home("codex", &home)
    };
    let created = create_codex_provider_instance(
        create_input("conflict", settings),
        idle_env(Machine::default()).0,
    );
    let Err(error) = created.await else {
        panic!("the homes conflict");
    };
    assert_eq!(error.driver, "codex");
    assert_eq!(error.instance_id, "conflict");
    assert_eq!(Some(error.detail), error.cause);
}

// CD:684, 689, 694 and 699
#[tokio::test]
async fn follows_the_installer_of_a_global_npm_package() {
    for (name, install_path, npm_owned) in [
        (
            "leaves mise npm-backend installations manual-only",
            "/t/mise/installs/npm-openai-codex/0.110.0",
            false,
        ),
        (
            "leaves mise tool aliases backed by npm manual-only",
            "/t/mise/installs/codex/0.110.0",
            false,
        ),
        (
            "keeps npm updates for globals in a mise Node installation",
            "/t/mise/installs/node/24.0.0",
            true,
        ),
        (
            "keeps npm updates for ordinary global installations",
            "/t/npm-global",
            true,
        ),
    ] {
        let real_path = format!("{install_path}/lib/node_modules/@openai/codex/bin/codex.js");
        let machine = Machine::default()
            .with_file(&real_path)
            .with_link("/t/bin/codex", &real_path);
        let input = create_input("codex-installer", at_home("/t/bin/codex", "/t/codex-home"));
        let update = maintenance_of(input, machine).await.update;
        if !npm_owned {
            assert!(update.is_none(), "{name}");
            continue;
        }
        let update = update.unwrap();
        assert_eq!(update.executable, "npm", "{name}");
        assert_eq!(
            update.args,
            [
                "install",
                "-g",
                "--prefix",
                install_path,
                "--allow-scripts=@openai/codex",
                "@openai/codex@latest",
            ],
            "{name}"
        );
    }
}

// CD:763 to 799
#[tokio::test]
async fn does_not_mistake_homebrew_mise_for_codexs_installer() {
    for (name, data_root, command, version, node_first) in [
        ("conventional shim", "mise", "codex", "0.153.4", false),
        (
            "custom data directory",
            "custom-tool-data",
            "codex",
            "0.153.4",
            false,
        ),
        (
            "renamed configured command",
            "mise",
            "custom-codex",
            "0.153.4",
            false,
        ),
        ("outdated provider", "mise", "codex", "0.153.3", false),
        ("npm before shim", "mise", "codex", "0.153.4", true),
    ] {
        let mise = "/t/homebrew/Cellar/mise/2026.9.1/bin/mise";
        let npm_prefix = "/t/mise/installs/node/24.13.0";
        let entry = format!("{npm_prefix}/lib/node_modules/@openai/codex/bin/codex.js");
        let shim_directory = format!("/t/{data_root}/shims");
        let npm_bin = format!("{npm_prefix}/bin");
        let machine = Machine::default()
            .with_file("/t/homebrew/bin/brew")
            .with_file(mise)
            .with_file(&format!("{npm_bin}/npm"))
            .with_file(&entry)
            .with_link(&format!("{shim_directory}/{command}"), mise)
            .with_link(&format!("{npm_bin}/{command}"), &entry);
        let mut lookup = [shim_directory, npm_bin];
        if node_first {
            lookup.reverse();
        }
        let input = ProviderDriverCreateInput {
            environment: environment("PATH", &format!("{}:/t/homebrew/bin", lookup.join(":"))),
            ..create_input("codex-mise-shim", at_home(command, "/t/codex-home"))
        };
        let capabilities = resolved(maintenance_of(input, machine).await);
        let latest = ("@openai/codex".to_owned(), Some("0.153.4".to_owned()));
        let latest_versions = ProviderLatestVersions::with_seed([latest]);
        let client: Arc<dyn RegistryClient> = Arc::new(NativeChannel(""));
        let latest_version =
            resolve_latest_provider_version(&latest_versions, &client, &capabilities).await;
        assert_eq!(latest_version.as_deref(), Some("0.153.4"), "{name}");
        let advisory = json!(create_provider_version_advisory(VersionAdvisoryInput {
            driver: DRIVER_KIND,
            current_version: Some(version),
            latest_version: latest_version.as_deref(),
            checked_at: None,
            maintenance_capabilities: Some(&capabilities),
        }));
        let status = if version == "0.153.4" {
            "current"
        } else {
            "behind_latest"
        };
        assert_eq!(advisory["status"], status, "{name}");
        assert_eq!(advisory["currentVersion"], version, "{name}");
        assert_eq!(advisory["latestVersion"], "0.153.4", "{name}");
        assert_eq!(advisory["canUpdate"], node_first, "{name}");
        let update = capabilities.capabilities.update;
        if !node_first {
            assert!(update.is_none(), "{name}");
            continue;
        }
        let update = update.unwrap();
        assert_eq!(update.executable, "npm");
        for argument in ["--prefix", npm_prefix, "@openai/codex@latest"] {
            assert!(update.args.iter().any(|given| given == argument));
        }
    }
}

// CD:921
#[tokio::test]
async fn probes_again_when_auth_json_in_the_codex_home_changes() {
    let directory = tempfile::tempdir().unwrap();
    let codex_home = temp_path(&directory, "codex-home");
    let (probe, mut probes) = mpsc::unbounded_channel();
    let open: OpenCodexAppServer = Arc::new(move |_| {
        let _ = probe.send(());
        Err(std::io::Error::other("The fixture has no Codex executable"))
    });
    let Harness {
        services, clock, ..
    } = harness(open, output("", 1));
    let (mut env, _) = driver_env(services, Machine::default());
    let (home_events, events) = mpsc::unbounded_channel::<Result<String, notify::Error>>();
    let events = Mutex::new(Some(events));
    let (watched, mut watched_paths) = mpsc::unbounded_channel();
    env.watch = Arc::new(move |path| {
        let _ = watched.send(path);
        let events = events.lock().unwrap().take().unwrap();
        futures::stream::unfold(events, |mut events| async move {
            Some((events.recv().await?, events))
        })
        .boxed()
    });
    let input = ProviderDriverCreateInput {
        enabled: true,
        ..create_input("codex-auth-watch", at_home("codex", &codex_home))
    };
    let (instance, snapshot) = create_codex_provider_instance(input, env).await.unwrap();
    assert_eq!(watched_paths.recv().await.unwrap(), codex_home);
    probes.recv().await.unwrap();

    home_events.send(Ok("config.toml".to_owned())).unwrap();
    clock.adjust(AUTH_CHANGE_DEBOUNCE).await;
    assert!(probes.try_recv().is_err());

    home_events.send(Ok("auth.json".to_owned())).unwrap();
    clock.adjust(AUTH_CHANGE_DEBOUNCE).await;
    probes.recv().await.unwrap();

    // The watch ends with the instance, not with the snapshot.
    drop(instance);
    clock.adjust(Duration::ZERO).await;
    assert!(home_events.is_closed());
    drop(snapshot);
}

#[tokio::test]
async fn joins_a_burst_of_auth_changes_and_stops_at_a_missing_home() {
    let clock = harness(no_app_server(), output("", 1)).clock;
    let sleep: Sleep = {
        let clock = clock.clone();
        Arc::new(move |duration| clock.sleep(duration))
    };
    let refreshes = Arc::new(AtomicI64::new(0));
    let count = Arc::clone(&refreshes);
    let missing = notify::Error::path_not_found();
    let changes = [
        Ok("/home/me/.codex/auth.json".to_owned()),
        Ok("/home/me/.codex/auth.json".to_owned()),
    ];
    let refresh = move || {
        count.fetch_add(1, Ordering::SeqCst);
        std::future::ready(())
    };
    refresh_on_auth_change(
        futures::stream::iter(changes).boxed(),
        Arc::clone(&sleep),
        refresh.clone(),
    )
    .await;
    assert_eq!(refreshes.load(Ordering::SeqCst), 1);
    assert!(is_not_found(&missing));
    let failed = futures::stream::iter([Err(missing), Ok("auth.json".to_owned())]);
    refresh_on_auth_change(failed.boxed(), sleep, refresh).await;
    assert_eq!(refreshes.load(Ordering::SeqCst), 1);
}

fn enabled_app_server(outcome: &str) -> OpenCodexAppServer {
    fake_app_servers(answers(json!({
        "initialize": initialize_result("/codex-home"),
        "account/read": { "account": { "type": "apiKey" }, "requiresOpenaiAuth": true },
        "config/read": { "config": {} },
        "model/list": { "data": [] },
        "skills/list": { "data": [{ "cwd": "/repo", "skills": [
            { "name": "review", "path": "/repo/review", "enabled": true },
        ] }] },
        "account/rateLimitResetCredit/consume": { "outcome": outcome },
    })))
    .0
}

async fn enabled_instance(
    open: OpenCodexAppServer,
) -> (ProviderInstance, DriverSnapshot<CodexSettings>) {
    let mut services = harness(open, output("", 1)).services;
    let checks = Arc::new(AtomicI64::new(0));
    services.now_iso = Arc::new(move || {
        let second = checks.fetch_add(1, Ordering::SeqCst) % 60;
        format!("2026-01-01T00:00:{second:02}.000Z")
    });
    let (env, _) = driver_env(services, Machine::default());
    let input = ProviderDriverCreateInput {
        enabled: true,
        ..create_input("codex", settings(json!({ "homePath": "/codex-home" })))
    };
    create_codex_provider_instance(input, env).await.unwrap()
}

#[tokio::test]
async fn adds_the_skills_of_a_folder_to_the_machine_snapshot() {
    let (instance, _snapshot) = enabled_instance(enabled_app_server("reset")).await;
    let snapshot = instance.snapshot_for_cwd.as_ref().unwrap()("/repo")
        .await
        .unwrap();
    assert_eq!(snapshot["instanceId"], "codex");
    assert_eq!(snapshot["skills"][0]["name"], "review");

    let (instance, _snapshot) = enabled_instance(no_app_server()).await;
    let error = instance.snapshot_for_cwd.as_ref().unwrap()("/repo")
        .await
        .unwrap_err();
    assert_eq!(error.detail, "Failed to probe Codex skills for '/repo'");
}

#[tokio::test]
async fn keeps_the_machine_snapshot_for_every_folder_while_disabled() {
    let input = create_input("codex", CodexSettings::default());
    let (env, _) = idle_env(Machine::default());
    let (instance, _snapshot) = create_codex_provider_instance(input, env).await.unwrap();
    let snapshot = instance.snapshot_for_cwd.as_ref().unwrap()("/repo")
        .await
        .unwrap();
    assert_eq!(snapshot, instance.snapshot);
    assert_eq!(snapshot["status"], "disabled");
    assert_eq!(snapshot["displayName"], "Codex test");
}

#[tokio::test]
async fn redeems_a_reset_credit_and_refreshes_the_limits() {
    for outcome in ["reset", "nothingToReset", "noCredit", "alreadyRedeemed"] {
        let (instance, _snapshot) = enabled_instance(enabled_app_server(outcome)).await;
        let redeemed = instance.consume_reset_credit.as_ref().unwrap()(None).await;
        assert_eq!(redeemed.unwrap(), outcome);
    }
    for open in [enabled_app_server("other"), no_app_server()] {
        let (instance, _snapshot) = enabled_instance(open).await;
        let failed = instance.consume_reset_credit.as_ref().unwrap()(None).await;
        assert_eq!(
            failed.unwrap_err().detail,
            "Codex could not redeem the reset credit."
        );
    }
}

#[tokio::test]
async fn an_adapter_failure_fails_the_instance() {
    let (mut env, _) = idle_env(Machine::default());
    env.create_codex_adapter_v2 =
        Arc::new(|_, _| std::future::ready(Err("no adapter".to_owned())).boxed());
    let created = codex_driver(env);
    let input = create_input("codex", (created.default_config)());
    let Err(error) = (created.create)(input).await else {
        panic!("the adapter fails");
    };
    assert_eq!(error.detail, "Failed to build Codex orchestration adapter.");
    assert_eq!(error.cause.as_deref(), Some("no adapter"));
}

// apps/server/src/provider/ProviderInstanceRegistry.test.ts:430, its Codex half. The app-server
// is an in-process fake, so the case covers Windows too.
#[tokio::test]
async fn runs_the_codex_readiness_probe_from_a_configured_tilde_path() {
    let (open, servers) = fake_app_servers(answers(json!({
        "initialize": initialize_result("/codex-home"),
        "account/read": { "account": { "type": "apiKey" }, "requiresOpenaiAuth": true },
        "config/read": { "config": {} },
        "model/list": { "data": [] },
        "skills/list": { "data": [] },
    })));
    let codex = harness(open, output("", 1)).services;
    let home = codex.home.clone();
    let (env, _) = driver_env(codex, Machine::default());
    let input = ProviderDriverCreateInput {
        enabled: true,
        environment: environment("T3_CODEX_COLLAB_SCRIPT", "/fixtures/script.json"),
        ..create_input("codex_tilde", at_home("~/bin/codex", ""))
    };
    let (_instance, snapshot) = create_codex_provider_instance(input, env).await.unwrap();
    let checked = json!(snapshot.refresh().await);
    assert_eq!(checked["status"], "ready");
    assert_eq!(checked["installed"], true);
    assert_eq!(checked["version"], "0.167.0");

    let servers = servers.lock().unwrap();
    let command = &servers[0].command;
    assert_eq!(command.command, expand_home_path("~/bin/codex", &home));
    let script = (
        "T3_CODEX_COLLAB_SCRIPT".to_owned(),
        "/fixtures/script.json".to_owned(),
    );
    assert!(command.env.as_ref().unwrap().contains(&script));
}

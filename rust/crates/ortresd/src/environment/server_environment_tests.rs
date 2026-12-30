use std::sync::{Condvar, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use ortres_types::server::ServerGetConfigSuccessEnvironment;
use pretty_assertions::assert_eq;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use super::*;
use crate::cloud::config::{
    PUBLISH_AGENT_ACTIVITY_SECRET, RELAY_ENVIRONMENT_CREDENTIAL_SECRET, RELAY_URL_SECRET,
};
use crate::cloud::service_launcher_client::{
    SendFuture, ServiceLauncherProcess, ServiceLauncherProcessEvent, resolve_service_launcher_mode,
};
use crate::cloud::service_preflight::BUILD_MIGRATION_HEAD;
use crate::cloud::service_protocol::{SERVICE_LAUNCHER_CONTEXT_ENV, ServiceLauncherChildMessage};
use crate::process_runner::{self, ChildProcessHandle, ChildProcessSpawner};

/// A machine without the label and hardware commands.
struct NoPrograms;

impl ChildProcessSpawner for NoPrograms {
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
        Box::pin(async move { Err(json!({ "message": format!("{command}: not found") })) })
    }
}

struct Launcher {
    connected: bool,
}

impl ServiceLauncherProcess for Launcher {
    fn connected(&self) -> bool {
        self.connected
    }

    fn send(&self, _message: ServiceLauncherChildMessage) -> SendFuture {
        Box::pin(async { Ok(()) })
    }

    fn on(&self) -> UnboundedReceiver<ServiceLauncherProcessEvent> {
        unbounded_channel().1
    }
}

struct Server {
    base_dir: tempfile::TempDir,
    config: ServerEnvironmentConfig,
    host: ServerEnvironmentHost,
    launcher: Launcher,
    secrets: Arc<ServerSecretStore>,
}

impl Server {
    /// A web server on this machine, with nothing in its environment.
    fn new() -> Self {
        let base_dir = tempfile::tempdir().unwrap();
        let state_dir = base_dir.path().join("userdata");
        std::fs::create_dir_all(&state_dir).unwrap();
        let cwd = std::env::current_dir().unwrap().display().to_string();
        Self {
            config: ServerEnvironmentConfig {
                cwd: cwd.clone(),
                mode: "web".to_owned(),
                db_path: state_dir.join("statev2.sqlite").display().to_string(),
                desktop_app_update: false,
                desktop_host_control_fd: None,
                server_browser: true,
                speech_engine: true,
            },
            host: ServerEnvironmentHost {
                process: invocation::HostProcess {
                    environment: HashMap::new(),
                    platform: ortres_shared::host_process::platform().to_owned(),
                    executable_path: "node".to_owned(),
                    arguments: Vec::new(),
                    is_executable: false,
                    invoked_as: "node".to_owned(),
                    working_directory: cwd,
                    home_directory: base_dir.path().display().to_string(),
                    version: "1.1.0".to_owned(),
                },
                architecture: ortres_shared::host_process::architecture().to_owned(),
                linux_libc: "gnu".to_owned(),
                hostname: "test-host".to_owned(),
            },
            launcher: Launcher { connected: false },
            secrets: Arc::new(ServerSecretStore::open(state_dir.join("secrets")).unwrap()),
            base_dir,
        }
    }

    fn state_dir(&self) -> PathBuf {
        self.base_dir.path().join("userdata")
    }

    fn environment_id_path(&self) -> PathBuf {
        self.state_dir().join("environment-id")
    }

    async fn start(&self) -> ServerEnvironment {
        let identity = make_identity(&self.state_dir(), &self.environment_id_path()).unwrap();
        make(ServerEnvironmentServices {
            config: &self.config,
            host: &self.host,
            identity: &identity,
            secrets: Arc::clone(&self.secrets),
            launcher_managed: resolve_service_launcher_mode(
                &self.launcher,
                &self.host.process.environment,
                &self.host.process.version,
            )
            .unwrap(),
            process_runner: &process_runner::make(
                Arc::new(NoPrograms),
                &self.host.process.platform,
                HashMap::new(),
                None,
            ),
        })
        .await
    }

    async fn descriptor(&self) -> Value {
        self.start().await.get_descriptor()
    }

    async fn capabilities(&self) -> Value {
        self.descriptor().await["capabilities"].clone()
    }
}

#[cfg(unix)]
#[tokio::test]
async fn publishes_proven_install_ownership_only_for_manually_updated_servers() {
    let mut server = Server::new();
    let base_dir = server.base_dir.path().canonicalize().unwrap();
    let prefix = base_dir.join("node");
    let package = prefix.join("lib/node_modules/t3");
    let entry = package.join("dist/bin.mjs");
    std::fs::create_dir_all(package.join("dist")).unwrap();
    std::fs::create_dir_all(prefix.join("bin")).unwrap();
    std::fs::write(&entry, "").unwrap();
    std::fs::write(
        package.join("package.json"),
        r#"{"name":"t3","version":"0.0.45","bin":{"t3":"./dist/bin.mjs"}}"#,
    )
    .unwrap();
    std::os::unix::fs::symlink(&entry, prefix.join("bin/t3")).unwrap();
    server.host.process.arguments = vec!["node".to_owned(), entry.display().to_string()];

    for mode in ["web", "desktop"] {
        server.config.mode = mode.to_owned();
        let capabilities = server.capabilities().await;
        assert_eq!(
            capabilities.get("serverInstallation"),
            (mode == "web")
                .then(|| json!({ "kind": "npm-global", "prefix": prefix.display().to_string() }))
                .as_ref()
        );
        assert_eq!(
            capabilities.get("serverSelfUpdate"),
            (mode == "desktop")
                .then(|| json!("desktop-managed"))
                .as_ref()
        );
        for key in [
            "settledWorktreeCleanup",
            "storageCleanupRun",
            "projectWorktreeCleanup",
            "worktreesDirectory",
            "threadAutoSettlementScope",
        ] {
            assert_eq!(capabilities[key], true, "{key}");
        }
    }
}

#[tokio::test]
async fn advertises_desktop_app_updates_only_when_the_desktop_can_install_them() {
    for (desktop_app_update, control_fd, advertised) in [
        (false, Some(5), None),
        (true, Some(5), Some(json!(true))),
        // Not in the TypeScript test: the requests need the control fd.
        (true, None, None),
    ] {
        let mut server = Server::new();
        server.config.mode = "desktop".to_owned();
        server.config.desktop_app_update = desktop_app_update;
        server.config.desktop_host_control_fd = control_fd;
        let capabilities = server.capabilities().await;
        assert_eq!(capabilities["serverSelfUpdate"], "desktop-managed");
        for key in [
            "desktopAppUpdate",
            "desktopAppChannelSwitch",
            "serverSelfUpdateProgress",
        ] {
            assert_eq!(capabilities.get(key), advertised.as_ref(), "{key}");
        }
        assert_eq!(capabilities.get("serverUpdateStaging"), None);
    }
}

#[tokio::test]
async fn offers_browser_tabs_only_where_its_browser_can_run() {
    let mut server = Server::new();
    let offered = server.capabilities().await;
    assert_eq!(offered.get("serverBrowser"), Some(&json!(true)));
    server.config.server_browser = false;
    let withheld = server.capabilities().await;
    assert_eq!(withheld.get("serverBrowser"), None);
}

#[tokio::test]
async fn a_server_the_launcher_manages_updates_itself_through_it() {
    let mut server = Server::new();
    server.launcher.connected = true;
    server.host.process.environment.insert(
        SERVICE_LAUNCHER_CONTEXT_ENV.to_owned(),
        json!({ "protocol": 3, "childVersion": "1.1.0" }).to_string(),
    );
    let capabilities = server.capabilities().await;
    assert_eq!(capabilities["serverSelfUpdate"], "boot-service");
    assert_eq!(capabilities["serverSelfUpdateProgress"], true);
    assert_eq!(capabilities["serverUpdateStaging"], true);
    assert_eq!(capabilities.get("serverInstallation"), None);
}

#[tokio::test]
async fn names_the_environment_and_its_machine_from_the_overrides() {
    let mut server = Server::new();
    server.host.process.environment = HashMap::from([
        (
            "ORTRES_ENVIRONMENT_LABEL".to_owned(),
            " MacBook ".to_owned(),
        ),
        (
            "ORTRES_ENVIRONMENT_MACHINE_KIND".to_owned(),
            "laptop".to_owned(),
        ),
    ]);
    let descriptor = server.descriptor().await;
    assert_eq!(descriptor["label"], "MacBook");
    assert_eq!(descriptor["platform"]["machine"], "laptop");
}

#[tokio::test]
async fn advertises_voice_transcription_on_supported_platforms() {
    for (platform, architecture, libc, supported) in [
        ("darwin", "arm64", "gnu", true),
        ("linux", "x64", "gnu", true),
        ("linux", "x64", "musl", false),
        ("win32", "arm64", "gnu", false),
        ("linux", "arm", "gnu", false),
    ] {
        let mut server = Server::new();
        server.host.process.platform = platform.to_owned();
        server.host.architecture = architecture.to_owned();
        server.host.linux_libc = libc.to_owned();
        assert_eq!(
            server.capabilities().await["voiceTranscription"],
            supported,
            "{platform}-{architecture}-{libc}"
        );
        server.config.speech_engine = false;
        let without = server.capabilities().await;
        assert_eq!(without["voiceTranscription"], false);
        assert_eq!(without["cloudVoiceTranscription"], true);
    }
}

/// Opens once; every waiter then goes on.
#[derive(Default)]
struct Gate(Mutex<bool>, Condvar);

impl Gate {
    fn open(&self) {
        *self.0.lock().unwrap() = true;
        self.1.notify_all();
    }

    fn wait(&self) {
        let (_opened, timeout) = self
            .1
            .wait_timeout_while(self.0.lock().unwrap(), Duration::from_secs(30), |open| {
                !*open
            })
            .unwrap();
        assert!(!timeout.timed_out(), "the other initializer never got here");
    }
}

#[test]
fn concurrent_initializers_recover_an_environment_id_file() {
    for (name, content) in [
        ("missing", None),
        ("empty", Some("")),
        ("whitespace-only", Some(" \t\n")),
    ] {
        let base_dir = tempfile::tempdir().unwrap();
        let state_dir = base_dir.path();
        let environment_id_path = state_dir.join("environment-id");
        if let Some(content) = content {
            std::fs::write(&environment_id_path, content).unwrap();
        }
        let both_generated = Gate::default();
        let both_read_empty = Gate::default();
        let first_initialized = Gate::default();
        let remaining = Mutex::new(2);
        let empty_reads = Mutex::new(0);

        let read_file = |path: &Path| {
            let value = read_file_string(path)?;
            if *remaining.lock().unwrap() == 0 && js_trim(&value).is_empty() {
                let reads = {
                    let mut reads = empty_reads.lock().unwrap();
                    *reads += 1;
                    *reads
                };
                if reads == 2 {
                    both_read_empty.open();
                    first_initialized.wait();
                } else {
                    both_read_empty.wait();
                }
            }
            Ok(value)
        };
        let uuid = || {
            let id = uuid_v4()?;
            let left = {
                let mut remaining = remaining.lock().unwrap();
                *remaining -= 1;
                *remaining
            };
            if left == 0 {
                both_generated.open();
            }
            both_generated.wait();
            Ok(id)
        };
        let read_identity = || {
            let identity = make_identity_with(&IdentityServices {
                state_dir,
                environment_id_path: &environment_id_path,
                read_file_string: &read_file,
                uuid_v4: &uuid,
            })
            .unwrap();
            first_initialized.open();
            identity.get_environment_id().to_owned()
        };
        let (first, second) = std::thread::scope(|scope| {
            let first = scope.spawn(read_identity);
            let second = scope.spawn(read_identity);
            (first.join().unwrap(), second.join().unwrap())
        });
        assert_eq!(first, second, "{name}");
        let persisted = std::fs::read_to_string(&environment_id_path).unwrap();
        assert_eq!(persisted, format!("{first}\n"), "{name}");
        assert_eq!(
            *empty_reads.lock().unwrap(),
            if content.is_some() { 2 } else { 0 },
            "{name}"
        );
        let left: Vec<String> = std::fs::read_dir(state_dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|entry| entry.starts_with(".environment-id-"))
            .collect();
        assert_eq!(left, Vec::<String>::new(), "{name}");
    }
}

#[tokio::test]
async fn persists_the_environment_id_across_service_restarts() {
    let server = Server::new();
    let first = server.descriptor().await;
    let second = server.descriptor().await;
    assert_eq!(first["environmentId"], second["environmentId"]);
    assert_eq!(
        first["orchestrationProtocolVersion"],
        ORCHESTRATION_PROTOCOL_VERSION
    );
    let capabilities = &second["capabilities"];
    for key in [
        "repositoryIdentity",
        "connectionProbe",
        "attachmentUploads",
        "pullRequests",
        "requiredWorktreeBootstrap",
        "usagePriceOverrides",
        "threadActiveReorder",
        "threadTitleRegeneration",
        "threadPullRequests",
        "threadPullRequestLinking",
        "serverResolvedCommandContext",
        "projectProviderInstanceOverrides",
    ] {
        assert_eq!(capabilities[key], true, "{key}");
    }
    assert_eq!(
        capabilities["fileAttachments"],
        json!({ "maxUploadBytes": 50 * 1024 * 1024 })
    );
    assert_eq!(capabilities["agentActivityPublishing"], false);
}

#[tokio::test]
async fn reports_agent_activity_publishing_from_the_current_secret_state() {
    let server = Server::new();
    let environment = server.start().await;
    let publishing = || {
        environment.get_descriptor()["capabilities"]["agentActivityPublishing"]
            .as_bool()
            .unwrap()
    };
    let set = |name: &str, value: &str| server.secrets.set(name, value.as_bytes()).unwrap();
    assert!(!publishing());
    set(PUBLISH_AGENT_ACTIVITY_SECRET, "true");
    assert!(!publishing());
    set(RELAY_URL_SECRET, "");
    set(RELAY_ENVIRONMENT_CREDENTIAL_SECRET, "credential");
    assert!(!publishing());
    set(RELAY_URL_SECRET, "https://relay.example");
    assert!(publishing());
    set(PUBLISH_AGENT_ACTIVITY_SECRET, "false");
    assert!(!publishing());
}

/// The contract's own type keeps keys it does not know in `extra`.
#[tokio::test]
async fn the_descriptor_holds_only_keys_of_the_contract() {
    for platform in ["darwin", "linux", "win32"] {
        let mut server = Server::new();
        server.host.process.platform = platform.to_owned();
        let descriptor = server.descriptor().await;
        let decoded: ServerGetConfigSuccessEnvironment = serde_json::from_value(descriptor.clone())
            .unwrap_or_else(|error| panic!("{platform}: {error}"));
        assert!(decoded.extra.is_empty(), "{:?}", decoded.extra);
        assert!(
            decoded.capabilities.extra.is_empty(),
            "{:?}",
            decoded.capabilities.extra
        );
        let capabilities = &descriptor["capabilities"];
        assert_eq!(
            capabilities.get("fastWorktreeCheckout").is_some(),
            platform == "darwin"
        );
        assert_eq!(
            capabilities.get("localServerStop").is_some(),
            platform != "win32"
        );
        assert_eq!(descriptor["label"], "test-host");
        // A database not made yet is migrated to this build's head before anyone reads this.
        assert_eq!(descriptor["databaseMigration"], BUILD_MIGRATION_HEAD);

        std::fs::write(&server.config.db_path, "not a database").unwrap();
        let descriptor = server.descriptor().await;
        assert_eq!(descriptor.get("databaseMigration"), None);
    }
}

#[test]
fn an_id_that_cannot_be_kept_names_the_step_that_failed() {
    let base_dir = tempfile::tempdir().unwrap();
    let path = base_dir.path().join("environment-id");
    let shown = path.display().to_string();

    // A directory is there and cannot be read as a file.
    std::fs::create_dir(&path).unwrap();
    let error = make_identity(base_dir.path(), &path).unwrap_err();
    assert_eq!(
        error.to_string(),
        format!("Server environment ID read failed at '{shown}'.")
    );

    std::fs::remove_dir(&path).unwrap();
    let error = make_identity(&base_dir.path().join("missing"), &path).unwrap_err();
    assert_eq!(
        error.to_string(),
        format!("Server environment ID write failed at '{shown}'.")
    );

    let error = make_identity_with(&IdentityServices {
        state_dir: base_dir.path(),
        environment_id_path: &path,
        read_file_string: &|_| Ok(String::new()),
        uuid_v4: &uuid_v4,
    })
    .unwrap_err();
    assert_eq!(
        error.to_string(),
        format!(
            "Server environment ID file is missing or empty after initialization at '{shown}'."
        )
    );
}

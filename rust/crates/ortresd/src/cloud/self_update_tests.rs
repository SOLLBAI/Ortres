//! Port of `apps/server/src/cloud/selfUpdate.test.ts`.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::path::Path;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use futures::StreamExt;
use futures::stream;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::{Notify, watch};

use super::*;
use crate::cloud::pinned_runtime::PinnedRuntimeHttpResponse;
use crate::cloud::service_launcher_client::{
    self, HostProcess, RequestUpdateError, SendFuture, ServiceLauncherClient,
    ServiceLauncherProcess, ServiceLauncherProcessEvent,
};
use crate::cloud::service_protocol::{SERVICE_LAUNCHER_CONTEXT_ENV, ServiceLauncherChildMessage};
use crate::desktop_update::desktop_app_update::{self, DesktopUpdateReceiver, DesktopUpdates};
use crate::process_runner::{ProcessRunError, ProcessRunOutput as RunOutput};
use crate::resource_monitor::desktop_host_channel::record_desktop_host_sample_health::{
    DesktopRuntimeArch, DesktopUpdateRemoteOutcome, DesktopUpdateState, DesktopUpdateStatus,
    DesktopUpdateStatusReport,
};

const VERSION: &str = "1.0.0";
const ARCHIVE_BYTES: &[u8] = b"not really a tarball";

type Log = Arc<Mutex<Vec<String>>>;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn entries(log: &Log) -> Vec<String> {
    lock(log).clone()
}

/// The launcher on the other end of the IPC channel. It accepts an update at once unless held.
#[derive(Default)]
struct FakeLauncher {
    listeners: Mutex<Vec<UnboundedSender<ServiceLauncherProcessEvent>>>,
    held: bool,
    requested: Notify,
    order: Log,
}

impl FakeLauncher {
    fn accept(&self) {
        for listener in lock(&self.listeners).iter() {
            let _ = listener.send(ServiceLauncherProcessEvent::Message(
                json!({ "type": "update-accepted", "updateId": "launcher-id" }),
            ));
        }
    }
}

impl ServiceLauncherProcess for FakeLauncher {
    fn connected(&self) -> bool {
        true
    }

    fn send(&self, _message: ServiceLauncherChildMessage) -> SendFuture {
        self.requested.notify_one();
        lock(&self.order).push("accept".to_owned());
        if !self.held {
            self.accept();
        }
        Box::pin(async { Ok(()) })
    }

    fn on(&self) -> UnboundedReceiver<ServiceLauncherProcessEvent> {
        let (sender, receiver) = unbounded_channel();
        lock(&self.listeners).push(sender);
        receiver
    }
}

impl UpdateLauncher for ServiceLauncherClient {
    fn protocol(&self) -> Option<u32> {
        self.protocol.map(|protocol| protocol as u32)
    }

    fn request_update<'a>(
        &'a self,
        target_version: &'a str,
        db_path: &'a str,
    ) -> BoxFuture<'a, Result<String, LauncherRefusal>> {
        async move {
            let updated = ServiceLauncherClient::request_update(self, target_version, db_path);
            updated.await.map_err(|error| LauncherRefusal {
                reason: match &error {
                    RequestUpdateError::Rejected(rejected) => Some(rejected.reason.clone()),
                    RequestUpdateError::Client(_) => None,
                },
                cause: json!(error.to_string()),
            })
        }
        .boxed()
    }
}

/// A desktop app that answers every request with `ready` reports.
struct FakeDesktop {
    requested: watch::Sender<Option<String>>,
    ready: bool,
}

fn desktop_state(status: DesktopUpdateStatus) -> DesktopUpdateState {
    DesktopUpdateState {
        enabled: true,
        status,
        channel: DesktopUpdateChannel::Latest,
        current_version: "1.0.0".to_owned(),
        host_arch: DesktopRuntimeArch::Arm64,
        app_arch: DesktopRuntimeArch::Arm64,
        running_under_arm64_translation: false,
        available_version: None,
        downloaded_version: None,
        release_notes: Vec::new(),
        download_percent: None,
        checked_at: None,
        message: None,
        error_context: None,
        can_retry: false,
        omitted_release_count: 0.0,
        not_applied_version: None,
        channel_blocked_by_policy: None,
        track_mismatch: None,
    }
}

impl DesktopUpdateReceiver for FakeDesktop {
    fn desktop_updates(&self) -> BoxFuture<'_, Result<DesktopUpdates, Value>> {
        assert!(self.ready, "unexpected desktop app update run");
        let mut requested = self.requested.subscribe();
        let changes = stream::once(async move {
            let id = requested
                .wait_for(Option::is_some)
                .await
                .ok()
                .and_then(|id| id.clone());
            let report = |state, outcome| DesktopUpdateStatusReport {
                version: 1,
                request_id: id.clone(),
                prepared_request_id: None,
                outcome,
                reason: None,
                state,
            };
            let downloaded = DesktopUpdateState {
                downloaded_version: Some("1.2.0".to_owned()),
                ..desktop_state(DesktopUpdateStatus::Downloaded)
            };
            stream::iter([
                report(desktop_state(DesktopUpdateStatus::Downloading), None),
                report(downloaded, Some(DesktopUpdateRemoteOutcome::ReadyToInstall)),
            ])
        })
        .flatten()
        .boxed();
        let updates = DesktopUpdates {
            latest: None,
            changes,
        };
        async { Ok(updates) }.boxed()
    }

    fn request_desktop_update<'a>(
        &'a self,
        request_id: &'a str,
        _track_switch: Option<&'a DesktopTrackSwitch>,
    ) -> BoxFuture<'a, Result<(), Value>> {
        self.requested.send_replace(Some(request_id.to_owned()));
        async { Ok(()) }.boxed()
    }

    fn commit_desktop_update<'a>(
        &'a self,
        _request_id: &'a str,
    ) -> BoxFuture<'a, Result<(), Value>> {
        async { Ok(()) }.boxed()
    }

    fn cancel_desktop_update<'a>(
        &'a self,
        _request_id: &'a str,
    ) -> BoxFuture<'a, Result<(), Value>> {
        async { Ok(()) }.boxed()
    }
}

/// An asset that answers `status` once per request while `failing`.
#[derive(Clone)]
struct Failure {
    checksums: bool,
    status: u16,
    failing: Arc<AtomicBool>,
}

struct Options {
    mode: &'static str,
    launcher_protocol: u32,
    blocked: bool,
    preflight_duration: Option<Duration>,
    /// The archive is served once this turns `true`.
    release_download: Option<watch::Receiver<bool>>,
    failure: Option<Failure>,
    held_launcher: bool,
    desktop_available: bool,
    policy: Option<Value>,
    runs_without_node: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            mode: "web",
            launcher_protocol: 4,
            blocked: false,
            preflight_duration: None,
            release_download: None,
            failure: None,
            held_launcher: false,
            desktop_available: false,
            policy: None,
            runs_without_node: false,
        }
    }
}

struct Harness {
    service: Arc<ServerSelfUpdate>,
    order: Log,
    urls: Log,
    protocols: Log,
    preflight_started: Arc<Notify>,
    launcher: Arc<FakeLauncher>,
    base: tempfile::TempDir,
}

fn output(stdout: String, code: i32) -> RunOutput {
    RunOutput {
        stdout,
        stderr: String::new(),
        code: Some(code),
        timed_out: false,
        stdout_truncated: false,
        stderr_truncated: false,
        stdout_invalid_utf8: false,
        stderr_invalid_utf8: false,
    }
}

fn argument(args: &[String], name: &str) -> String {
    args.windows(2)
        .find(|pair| pair[0] == name)
        .map(|pair| pair[1].clone())
        .expect("argument")
}

fn http_client(
    urls: Log,
    order: Log,
    release_download: Option<watch::Receiver<bool>>,
    failure: Option<Failure>,
) -> PinnedRuntimeHttpClient {
    PinnedRuntimeHttpClient::new(move |url, _range| {
        lock(&urls).push(url.clone());
        let order = Arc::clone(&order);
        let (release_download, failure) = (release_download.clone(), failure.clone());
        async move {
            let response = |status, body: Vec<u8>| {
                Ok(PinnedRuntimeHttpResponse::from_bytes(
                    status,
                    HashMap::new(),
                    body,
                ))
            };
            let checksums = url.ends_with("/SHA256SUMS");
            if let Some(failure) = &failure
                && failure.failing.load(Ordering::SeqCst)
                && failure.checksums == checksums
            {
                return response(failure.status, b"private response body".to_vec());
            }
            if checksums {
                // A mirror publishes 1.1.0 and 1.2.0, but lists only 1.1.0's archive.
                let digest = hex::encode(Sha256::digest(ARCHIVE_BYTES));
                let body = format!("{digest}  t3-1.1.0-linux-x64.tar.gz\n");
                return response(200, body.into_bytes());
            }
            if let Some(mut gate) = release_download {
                let _ = gate.wait_for(|open| *open).await;
            }
            lock(&order).push("download".to_owned());
            response(200, ARCHIVE_BYTES.to_vec())
        }
        .boxed()
    })
}

fn harness(options: Options) -> Harness {
    let base = tempfile::tempdir().expect("temp");
    let base_dir = base.path().to_string_lossy().into_owned();
    let (order, urls, protocols) = (Log::default(), Log::default(), Log::default());
    let preflight_started = Arc::new(Notify::new());
    let runner = {
        let (order, protocols) = (Arc::clone(&order), Arc::clone(&protocols));
        let started = Arc::clone(&preflight_started);
        let (blocked, duration) = (options.blocked, options.preflight_duration);
        PinnedRuntimeRunner::new(move |input: ProcessRunInput| {
            let (order, protocols) = (Arc::clone(&order), Arc::clone(&protocols));
            let started = Arc::clone(&started);
            async move {
                // No user bus: the unit directory falls back to XDG_CONFIG_HOME or ~/.config.
                if input.command == "busctl" {
                    return Ok::<_, ProcessRunError>(output(String::new(), 1));
                }
                if input.command.contains("tar") && input.args.iter().any(|arg| arg == "-C") {
                    lock(&order).push("extract".to_owned());
                    let staging = argument(&input.args, "-C");
                    std::fs::write(Path::new(&staging).join("t3"), "#!/bin/sh\n")
                        .expect("extracted entry");
                    return Ok(output(String::new(), 0));
                }
                // As a release of Node does with this word.
                if input
                    .args
                    .first()
                    .is_some_and(|arg| arg == "--without-node")
                {
                    return Ok(output(String::new(), 1));
                }
                started.notify_one();
                if let Some(duration) = duration {
                    assert_eq!(input.timeout.as_deref(), Some("3 minutes"));
                    tokio::time::sleep(duration).await;
                }
                lock(&order).push("preflight".to_owned());
                // Like a release, report back the launcher protocol the server named.
                let named = argument(&input.args, "--launcher-protocol");
                lock(&protocols).push(named.clone());
                let result = if blocked {
                    json!({ "status": "blocked", "version": "1.1.0",
                        "reason": "local update required" })
                } else {
                    json!({ "status": "ready", "version": "1.1.0",
                        "launcherProtocol": named.parse::<u32>().expect("protocol") })
                };
                Ok(output(result.to_string(), 0))
            }
            .boxed()
        })
    };
    let launcher = Arc::new(FakeLauncher {
        held: options.held_launcher,
        order: Arc::clone(&order),
        ..FakeLauncher::default()
    });
    let context = json!({ "protocol": options.launcher_protocol, "childVersion": VERSION });
    let client = service_launcher_client::make(
        Arc::clone(&launcher) as Arc<dyn ServiceLauncherProcess>,
        HostProcess {
            environment: HashMap::from([(
                SERVICE_LAUNCHER_CONTEXT_ENV.to_owned(),
                context.to_string(),
            )]),
            // Elsewhere `request_update` needs no shell.
            platform: "darwin".to_owned(),
            working_directory: base_dir.clone(),
        },
        VERSION,
    )
    .expect("launcher client");
    let service = make(ServerSelfUpdateContext {
        base_dir: base_dir.clone(),
        db_path: base
            .path()
            .join("statev2.sqlite")
            .to_string_lossy()
            .into_owned(),
        mode: options.mode.to_owned(),
        desktop_app_update: desktop_app_update::make(
            options.mode,
            options.desktop_available.then_some(5),
            Arc::new(FakeDesktop {
                requested: watch::Sender::new(None),
                ready: options.desktop_available,
            }),
        ),
        policy: options
            .policy
            .map(|policy| serde_json::from_value(policy).expect("policy")),
        launcher: Box::new(client),
        install_hold: Arc::new(|| async { Box::new(()) as Box<dyn Any + Send> }.boxed()),
        runner,
        http_client: http_client(
            Arc::clone(&urls),
            Arc::clone(&order),
            options.release_download,
            options.failure,
        ),
        host: SelfUpdateHost {
            platform: "linux".to_owned(),
            arch: "x64".to_owned(),
            executable_path: "/usr/local/bin/node".to_owned(),
            home_dir: base_dir.clone(),
            environment: HashMap::from([(
                CLI_RELEASE_BASE_URL_ENV.to_owned(),
                "https://cdn.example/releases".to_owned(),
            )]),
            current_version: VERSION.to_owned(),
        },
        runs_without_node: options.runs_without_node,
    });
    Harness {
        service,
        order,
        urls,
        protocols,
        preflight_started,
        launcher,
        base,
    }
}

fn input(target_version: &str) -> ServerSelfUpdateInput {
    ServerSelfUpdateInput {
        target_version: target_version.to_owned(),
        ..ServerSelfUpdateInput::default()
    }
}

async fn update(
    service: &Arc<ServerSelfUpdate>,
    input: ServerSelfUpdateInput,
) -> Result<ServerSelfUpdateResult, ServerSelfUpdateError> {
    service
        .update(
            input,
            |_| std::future::ready(Ok(())),
            || std::future::ready(()),
        )
        .await
}

async fn refusal(service: &Arc<ServerSelfUpdate>, version: &str) -> String {
    update(service, input(version))
        .await
        .expect_err("refused")
        .reason
}

async fn update_id(service: &Arc<ServerSelfUpdate>, version: &str) -> Option<String> {
    update(service, input(version))
        .await
        .expect("updated")
        .update_id
}

fn launcher_id() -> Option<String> {
    Some("launcher-id".to_owned())
}

#[tokio::test]
async fn refuses_a_release_with_node_where_there_is_none() {
    let harness = harness(Options {
        runs_without_node: true,
        ..Options::default()
    });
    let refused = refusal(&harness.service, "1.1.0").await;
    assert!(refused.contains("t3@1.1.0 still needs Node"), "{refused}");
    assert!(!entries(&harness.order).contains(&"accept".to_owned()));
}

// "reports an HTTP $status downloading $asset and allows retry"
#[tokio::test(start_paused = true)]
async fn reports_an_http_status_downloading_an_asset_and_allows_retry() {
    for (checksums, asset, status) in [
        (true, "checksums", 504),
        (false, "archive", 503),
        (true, "checksums", 403),
    ] {
        let failure = Failure {
            checksums,
            status,
            failing: Arc::new(AtomicBool::new(true)),
        };
        let test = harness(Options {
            failure: Some(failure.clone()),
            ..Options::default()
        });
        assert_eq!(
            refusal(&test.service, "1.1.0").await,
            format!(
                "Could not prepare t3@1.1.0 while downloading the t3 release {asset} (HTTP {status} from cdn.example)."
            )
        );
        assert_eq!(entries(&test.order), Vec::<String>::new());
        let versions = test.base.path().join("runtime").join("versions");
        assert_eq!(std::fs::read_dir(versions).expect("versions").count(), 0);
        failure.failing.store(false, Ordering::SeqCst);
        // The archive is downloaded again after a checksum failure.
        lock(&test.order).clear();
        assert_eq!(update_id(&test.service, "1.1.0").await, launcher_id());
        let order: Vec<_> = entries(&test.order)
            .into_iter()
            .filter(|step| step != "download")
            .collect();
        assert_eq!(order, ["extract", "preflight", "accept"]);
    }
}

// "names its launcher's protocol to the staged preflight, not its own"
#[tokio::test]
async fn names_its_launchers_protocol_to_the_staged_preflight_not_its_own() {
    let test = harness(Options {
        launcher_protocol: 3,
        ..Options::default()
    });
    assert_eq!(update_id(&test.service, "1.1.0").await, launcher_id());
    assert_eq!(entries(&test.protocols), ["3"]);
    // That launcher holds no lock between its servers; SSH launches wait on this marker instead.
    let marker = test.base.path().join("runtime/desktop-update-in-progress");
    let marker: Value =
        serde_json::from_str(&std::fs::read_to_string(marker).expect("marker")).expect("json");
    let at = |key: &str| marker[key].as_f64().expect(key);
    assert_eq!(at("expiresAt") - at("startedAt"), 60_000.0);
}

// "rejects invalid versions and desktop-managed servers before staging"
#[tokio::test]
async fn rejects_invalid_versions_and_desktop_managed_servers_before_staging() {
    let web = harness(Options::default());
    assert_eq!(
        refusal(&web.service, "latest").await,
        "'latest' is not an exact t3 version."
    );
    let desktop = harness(Options {
        mode: "desktop",
        ..Options::default()
    });
    assert!(
        refusal(&desktop.service, "1.1.0")
            .await
            .contains("desktop app")
    );
    assert_eq!(entries(&web.order), Vec::<String>::new());
    assert_eq!(entries(&desktop.order), Vec::<String>::new());
}

// "refuses every update when the managed policy turns updates off"
#[tokio::test]
async fn refuses_every_update_when_the_managed_policy_turns_updates_off() {
    let policy = json!({ "schemaVersion": 1, "organization": "Example Corp",
        "limits": { "updates": { "mode": "off" } } });
    let service = harness(Options {
        policy: Some(policy.clone()),
        ..Options::default()
    });
    let desktop = harness(Options {
        mode: "desktop",
        policy: Some(policy),
        desktop_available: true,
        ..Options::default()
    });
    for test in [&service, &desktop] {
        assert_eq!(
            refusal(&test.service, "1.1.0").await,
            "Example Corp manages Ortres updates."
        );
        assert_eq!(entries(&test.order), Vec::<String>::new());
    }
}

// "lets a user start an update, but only to stable without nightly"
#[tokio::test]
async fn lets_a_user_start_an_update_but_only_to_stable_without_nightly() {
    let test = harness(Options {
        policy: Some(json!({ "schemaVersion": 1, "organization": "Example Corp",
            "limits": { "updates": { "mode": "auto", "allowNightly": false,
                "feedUrl": "https://updates.example.com/t3code/" } } })),
        ..Options::default()
    });
    assert_eq!(
        refusal(&test.service, "1.2.0-nightly.20261028.1").await,
        "Example Corp manages Ortres updates. Only stable releases can be installed."
    );
    assert_eq!(entries(&test.order), Vec::<String>::new());
    // The mirror lists only 1.1.0's archive.
    assert_eq!(
        refusal(&test.service, "1.2.0").await,
        "Example Corp's update mirror has no t3@1.2.0 for this machine."
    );
    assert_eq!(update_id(&test.service, "1.1.0").await, launcher_id());
    // The release comes from the policy's mirror, not GitHub.
    let urls = entries(&test.urls);
    assert!(!urls.is_empty());
    for url in urls {
        assert!(
            url.starts_with("https://updates.example.com/t3code/v1.1.0/")
                || url.starts_with("https://updates.example.com/t3code/v1.2.0/"),
            "{url}"
        );
    }
}

// "delegates desktop-managed updates to the desktop app when available"
#[tokio::test]
async fn delegates_desktop_managed_updates_to_the_desktop_app_when_available() {
    let test = harness(Options {
        mode: "desktop",
        desktop_available: true,
        ..Options::default()
    });
    let mut stages = Vec::new();
    let result = test
        .service
        .update(
            input("1.1.0"),
            |stage| {
                stages.push(stage);
                std::future::ready(Ok(()))
            },
            || std::future::ready(()),
        )
        .await
        .expect("updated");
    assert_eq!(result.target_version, "1.2.0");
    assert_eq!(result.method, "desktop-app");
    assert_eq!(
        stages,
        [
            ServerSelfUpdateProgressStage::Downloading,
            ServerSelfUpdateProgressStage::Installing
        ]
    );
    assert_eq!(entries(&test.order), Vec::<String>::new());
}

// "allows only one update at a time"
#[tokio::test]
async fn allows_only_one_update_at_a_time() {
    let test = harness(Options {
        held_launcher: true,
        ..Options::default()
    });
    let service = Arc::clone(&test.service);
    let first = tokio::spawn(async move { update_id(&service, "1.1.0").await });
    test.launcher.requested.notified().await;
    assert_eq!(
        refusal(&test.service, "1.1.1").await,
        "A server update is already in progress."
    );
    test.launcher.accept();
    assert_eq!(first.await.expect("first"), launcher_id());
}

// "stages the runtime without asking the launcher to restart"
#[tokio::test]
async fn stages_the_runtime_without_asking_the_launcher_to_restart() {
    let test = harness(Options::default());
    let staged = update(
        &test.service,
        ServerSelfUpdateInput {
            stage_only: Some(true),
            ..input("1.1.0")
        },
    )
    .await
    .expect("staged");
    assert_eq!(
        staged,
        ServerSelfUpdateResult {
            target_version: "1.1.0".to_owned(),
            method: "boot-service",
            update_id: None,
            desktop_update_token: None,
        }
    );
    assert_eq!(entries(&test.order), ["download", "extract", "preflight"]);
    assert_eq!(update_id(&test.service, "1.1.0").await, launcher_id());
    assert_eq!(
        entries(&test.order),
        ["download", "extract", "preflight", "preflight", "accept"]
    );
}

// "waits for a staged preflight that takes a minute on a loaded host"
#[tokio::test(start_paused = true)]
async fn waits_for_a_staged_preflight_that_takes_a_minute_on_a_loaded_host() {
    let test = harness(Options {
        preflight_duration: Some(Duration::from_secs(60)),
        ..Options::default()
    });
    let service = Arc::clone(&test.service);
    let update = tokio::spawn(async move { update_id(&service, "1.1.0").await });
    test.preflight_started.notified().await;
    assert_eq!(update.await.expect("launcher handoff"), launcher_id());
    assert_eq!(
        entries(&test.order),
        ["download", "extract", "preflight", "accept"]
    );
}

// "keeps preparing after the progress stream closes"
#[tokio::test]
async fn keeps_preparing_after_the_progress_stream_closes() {
    let (release, gate) = watch::channel(false);
    let test = harness(Options {
        release_download: Some(gate),
        held_launcher: true,
        ..Options::default()
    });
    let mut progress = Box::pin(update_progress_stream(
        Arc::clone(&test.service),
        input("1.1.0"),
    ));
    assert_eq!(
        progress.next().await,
        Some(Ok(ServerSelfUpdateProgressEvent::Progress {
            stage: ServerSelfUpdateProgressStage::Downloading
        }))
    );
    drop(progress);
    assert_eq!(
        refusal(&test.service, "1.2.0").await,
        "A server update is already in progress."
    );
    release.send_replace(true);
    test.launcher.requested.notified().await;
    assert_eq!(
        entries(&test.order),
        ["download", "extract", "preflight", "accept"]
    );
    test.launcher.accept();
    assert_eq!(
        refusal(&test.service, "1.1.0").await,
        "A server update is already in progress."
    );
}

const STALE: &str = "0.0.1";

#[derive(Default)]
struct Prune {
    own_runtime: bool,
    managed: bool,
    symlinked_home: bool,
    plist_starts: Option<&'static str>,
    plist_through_link: bool,
}

#[cfg(unix)]
fn symlink(from: &Path, to: &Path) {
    std::os::unix::fs::symlink(from, to).expect("symlink");
}

#[cfg(not(unix))]
fn symlink(_from: &Path, _to: &Path) {
    panic!("only the unix cases link directories");
}

/// The versions removed and the versions left.
async fn prune_on_start(input: Prune) -> (Vec<String>, Vec<String>) {
    let temp = tempfile::tempdir().expect("temp");
    let real_home = temp.path().join("home");
    let base_dir = if input.symlinked_home {
        temp.path().join("linked-home")
    } else {
        real_home.clone()
    };
    for version in [STALE, VERSION] {
        let directory = real_home.join("runtime").join("versions").join(version);
        std::fs::create_dir_all(&directory).expect("version");
        std::fs::write(directory.join("t3"), "").expect("entry");
        let sentinel = directory.join(".install-complete");
        std::fs::write(&sentinel, format!("{version}\n")).expect("sentinel");
        std::fs::File::options()
            .write(true)
            .open(&sentinel)
            .and_then(|file| file.set_modified(UNIX_EPOCH))
            .expect("old sentinel");
    }
    if input.symlinked_home {
        symlink(&real_home, &base_dir);
    }
    let versions = base_dir.join("runtime").join("versions");
    let user_home = temp.path().join("user");
    if let Some(starts) = input.plist_starts {
        let agents = user_home.join("Library").join("LaunchAgents");
        std::fs::create_dir_all(&agents).expect("agents");
        let program_home = if input.plist_through_link {
            let alias = temp.path().join("alias-home");
            symlink(&real_home, &alias);
            alias
        } else {
            base_dir.clone()
        };
        let program = program_home
            .join("runtime/versions")
            .join(starts)
            .join("t3");
        std::fs::write(
            agents.join("com.ortres.service.plist"),
            format!(
                "<plist><dict>\n<key>ProgramArguments</key>\n<array>\n<string>{}</string>\n<string>__service-launcher</string>\n</array>\n</dict></plist>\n",
                program.display()
            ),
        )
        .expect("plist");
    }
    // Like `process.execPath`, the running runtime is reported by its real path.
    let executable_path = if input.own_runtime {
        real_path(&versions.join(VERSION).join("t3").to_string_lossy())
            .await
            .expect("real path")
    } else {
        "/usr/local/bin/node".to_owned()
    };
    let host = SelfUpdateHost {
        platform: "darwin".to_owned(),
        arch: "arm64".to_owned(),
        executable_path,
        home_dir: user_home.to_string_lossy().into_owned(),
        environment: HashMap::new(),
        current_version: VERSION.to_owned(),
    };
    let other_processes = PinnedRuntimeRunner::new(|_| {
        async { Ok::<_, ProcessRunError>(output("p42\nftxt\nn/bin/sh\n".to_owned(), 0)) }.boxed()
    });
    let removed = prune_runtimes_on_start(
        &base_dir.to_string_lossy(),
        input.managed,
        &host,
        &other_processes,
    )
    .await;
    let mut remaining: Vec<_> = std::fs::read_dir(versions)
        .expect("versions")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    remaining.sort();
    (removed, remaining)
}

// "prunes for a server started from its home's pinned runtime"
#[tokio::test]
async fn prunes_for_a_server_started_from_its_homes_pinned_runtime() {
    let (removed, remaining) = prune_on_start(Prune {
        own_runtime: true,
        ..Prune::default()
    })
    .await;
    assert_eq!(removed, [STALE]);
    assert_eq!(remaining, [VERSION]);
}

// "recognizes its runtime through a symlinked T3 home"
#[cfg(unix)]
#[tokio::test]
async fn recognizes_its_runtime_through_a_symlinked_t3_home() {
    let (removed, _) = prune_on_start(Prune {
        own_runtime: true,
        symlinked_home: true,
        ..Prune::default()
    })
    .await;
    assert_eq!(removed, [STALE]);
}

// "prunes for a boot-service server wherever it runs from"
#[tokio::test]
async fn prunes_for_a_boot_service_server_wherever_it_runs_from() {
    let (removed, _) = prune_on_start(Prune {
        managed: true,
        ..Prune::default()
    })
    .await;
    assert_eq!(removed, [STALE]);
}

// "keeps the runtime a stopped service's launch agent starts$name"
#[cfg(unix)]
#[tokio::test]
async fn keeps_the_runtime_a_stopped_services_launch_agent_starts() {
    for through_link in [false, true] {
        let (removed, remaining) = prune_on_start(Prune {
            own_runtime: true,
            plist_starts: Some(STALE),
            plist_through_link: through_link,
            ..Prune::default()
        })
        .await;
        assert_eq!(removed, Vec::<String>::new(), "{through_link}");
        assert_eq!(remaining, [STALE, VERSION]);
    }
}

// "leaves runtimes alone for an unmanaged server started elsewhere"
#[tokio::test]
async fn leaves_runtimes_alone_for_an_unmanaged_server_started_elsewhere() {
    let (removed, remaining) = prune_on_start(Prune::default()).await;
    assert_eq!(removed, Vec::<String>::new());
    assert_eq!(remaining, [STALE, VERSION]);
}

// "a host crosses tracks only to a release that knows its whole database"
#[test]
fn a_host_crosses_tracks_only_to_a_release_that_knows_its_whole_database() {
    let cross = |server: &str, target: &str, migration, database| {
        track_switch_block_reason(server, target, migration, || database)
    };
    let nightly = "0.1.4-nightly.20261027.3796";
    let contains = |reason: Option<String>, text: &str| {
        assert!(
            reason
                .as_deref()
                .is_some_and(|reason| reason.contains(text)),
            "{reason:?}"
        );
    };

    assert_eq!(cross(nightly, "0.1.4", Some(72), Some(72)), None);
    // Another client moved this host to a newer Nightly after the switch was planned.
    contains(
        cross(nightly, "0.1.4", Some(72), Some(73)),
        "does not support yet",
    );
    contains(cross(nightly, "0.1.4", None, Some(72)), "Cannot confirm");
    // A Stable tag can carry a migration the latest Nightly lacks.
    contains(
        cross("0.1.4", nightly, Some(72), Some(73)),
        "does not support yet",
    );
    assert_eq!(cross("0.1.3", "0.1.4", None, Some(72)), None);
    // A database that exists but cannot be read proves nothing.
    contains(cross(nightly, "0.1.4", Some(72), None), "Cannot confirm");
}

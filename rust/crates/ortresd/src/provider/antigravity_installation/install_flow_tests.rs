#![allow(clippy::type_complexity)]

//! `apps/server/src/provider/AntigravityInstallation.test.ts`. As there, an executable is a text
//! file, and nothing is downloaded from Google.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#![allow(clippy::result_large_err)]

use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use futures::StreamExt as _;
use futures::stream;
use ortres_provider::server_acp_session_router::AcpError;
use pretty_assertions::{assert_eq, assert_ne};
use serde_json::json;
use sha2::{Digest as _, Sha512};

use super::cancel::make_antigravity_installation;
use super::*;
use crate::antigravity_auth_support::ANTIGRAVITY_AUTH_BROWSER_MARKER;
use crate::antigravity_auth_support::rule_copies_json::{BrowserPreflightResult, CollectedText};
use crate::process_runner::{ChildProcessHandle, ChildProcessSpawner};
use crate::provider::codex_installation::{HttpClientError, HttpClientResponse, lock};
use crate::provider::model_manifest::{BUNDLED_MODEL_MANIFEST, ModelManifestData};
use crate::provider::provider_compatibility::{ProviderCompatibilityPolicy, RangeEntry};

const SERVER_CONTENTS: &str = "antigravity runtime\n";
const PREVIOUS_VERSION: &str = "1.5.3";
const ASSET_VERSION: &str = "1.5.5";
const ASSET_URL: &str = "https://storage.googleapis.com/antigravity-test";
const HOST_PLATFORM: &str = if cfg!(windows) { "win32" } else { "linux" };
/// One regular member, `antigravity`, holding `SERVER_CONTENTS`.
const CLI_TARBALL: &str = "H4sIAAAAAAACE+3RMQ7CQAwEQNe8Ik8wgYj3XIFQCiiOCxK/56CJRA9CYqZZrxsXLpc2n2q5ze0en5LdYZpe2b1n5rhf5+d+m+MuY8j4guXaSu3n4z+V9f9DXXo5HzcBAAAAAAAAAADAz3sA56lbdQAoAAA=";

static COMPLETE_ARCHIVE: LazyLock<Vec<u8>> = LazyLock::new(|| archive_for(HOST_PLATFORM));

fn base64(text: &str) -> Vec<u8> {
    let url_safe = text.replace('+', "-").replace('/', "_");
    crate::auth_utils::base64_url_decode(&url_safe).unwrap()
}

fn archive_for(platform: &str) -> Vec<u8> {
    if platform == "win32" {
        SERVER_CONTENTS.into()
    } else {
        base64(CLI_TARBALL)
    }
}

fn executable_name(platform: &str) -> &'static str {
    if platform == "win32" {
        "agy.exe"
    } else {
        "antigravity"
    }
}

fn previous_release_id() -> String {
    "1".repeat(64)
}

fn release_asset(archive: &[u8], platform: &str) -> AntigravityCliReleaseAsset {
    AntigravityCliReleaseAsset {
        version: ASSET_VERSION.to_owned(),
        url: ASSET_URL.to_owned(),
        sha512: hex::encode(Sha512::digest(archive)),
        executable: json!({ "name": executable_name(platform) }),
        format: if platform == "win32" {
            "executable"
        } else {
            "tar.gz"
        }
        .to_owned(),
    }
}

fn write_executable(path: &Path, contents: &str) {
    std::fs::write(path, contents).unwrap();
    set_mode(path, 0o755);
}

/// `fs.chmod`; Windows has no modes.
fn set_mode(path: &Path, mode: u32) {
    chmod(path, mode).unwrap();
}

#[cfg(unix)]
fn mode_of(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// `process.getuid() === 0`, told from the owner of a file this process made.
#[cfg(unix)]
fn is_root(own_file: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    std::fs::metadata(own_file).unwrap().uid() == 0
}

fn write_release(
    managed_directory: &Path,
    release_id: &str,
    version: &str,
    name: &str,
    active: bool,
) {
    let directory = managed_directory.join("versions").join(release_id);
    std::fs::create_dir_all(&directory).unwrap();
    write_executable(&directory.join(name), SERVER_CONTENTS);
    let record = json!({
        "releaseId": release_id,
        "version": version,
        "executable": { "name": name, "bytes": SERVER_CONTENTS.len() },
    });
    std::fs::write(directory.join(RELEASE_RECORD), record.to_string()).unwrap();
    if active {
        let active = json!({ "releaseId": release_id }).to_string();
        std::fs::write(managed_directory.join("active.json"), active).unwrap();
    }
}

fn write_asset_release(managed_directory: &Path, asset: &AntigravityCliReleaseAsset) {
    let name = asset.executable["name"].as_str().unwrap();
    write_release(
        managed_directory,
        &asset.sha512[..64],
        &asset.version,
        name,
        false,
    );
}

/// `Deferred`.
#[derive(Clone, Default)]
struct Deferred(Arc<watch::Sender<bool>>);

impl Deferred {
    fn succeed(&self) {
        self.0.send_replace(true);
    }

    async fn wait(&self) {
        self.0.subscribe().wait_for(|done| *done).await.unwrap();
    }
}

struct SucceedOnDrop(Deferred);

impl Drop for SucceedOnDrop {
    fn drop(&mut self) {
        self.0.succeed();
    }
}

/// Holds a step up until it is released or interrupted.
#[derive(Clone, Default)]
struct Barrier {
    entered: Deferred,
    release: Deferred,
    left: Deferred,
}

impl Barrier {
    fn pass(&self) -> BoxFuture<'static, ()> {
        let barrier = self.clone();
        async move {
            let _left = SucceedOnDrop(barrier.left);
            barrier.entered.succeed();
            barrier.release.wait().await;
        }
        .boxed()
    }
}

type Hook<Input, Output> = Option<Arc<dyn Fn(Input) -> BoxFuture<'static, Output> + Send + Sync>>;

/// The file system of a test: a missing hook is the real one.
#[derive(Clone, Default)]
struct Files {
    on_exists: Option<Arc<dyn Fn(&Path) + Send + Sync>>,
    rename: Hook<(PathBuf, PathBuf), io::Result<()>>,
    before_write: Hook<PathBuf, io::Result<()>>,
    before_remove: Hook<PathBuf, io::Result<()>>,
}

impl InstallationFiles for Files {
    fn exists(&self, path: &Path) -> io::Result<bool> {
        if let Some(on_exists) = &self.on_exists {
            on_exists(path);
        }
        path.try_exists()
    }

    fn rename(&self, from: PathBuf, to: PathBuf) -> BoxFuture<'static, io::Result<()>> {
        match &self.rename {
            Some(rename) => rename((from, to)),
            None => real_rename(&from, &to),
        }
    }

    fn before_write<'a>(&'a self, path: &'a Path) -> BoxFuture<'a, io::Result<()>> {
        match &self.before_write {
            Some(hook) => hook(path.to_owned()),
            None => std::future::ready(Ok(())).boxed(),
        }
    }

    fn before_remove(&self, directory: PathBuf) -> BoxFuture<'static, io::Result<()>> {
        match &self.before_remove {
            Some(hook) => hook(directory),
            None => std::future::ready(Ok(())).boxed(),
        }
    }
}

fn real_rename(from: &Path, to: &Path) -> BoxFuture<'static, io::Result<()>> {
    std::future::ready(std::fs::rename(from, to)).boxed()
}

fn fails(kind: ErrorKind, detail: &'static str) -> BoxFuture<'static, io::Result<()>> {
    std::future::ready(Err(io::Error::new(kind, detail))).boxed()
}

fn no_space() -> BoxFuture<'static, io::Result<()>> {
    fails(ErrorKind::StorageFull, "ENOSPC: no space left on device")
}

fn is_in_versions(path: &Path) -> bool {
    path.parent().unwrap().ends_with("versions")
}

struct Exited(std::process::Output);

impl ChildProcessHandle for Exited {
    fn stdout(&self) -> stream::BoxStream<'static, Result<Vec<u8>, Value>> {
        stream::iter([Ok(self.0.stdout.clone())]).boxed()
    }

    fn stderr(&self) -> stream::BoxStream<'static, Result<Vec<u8>, Value>> {
        stream::iter([Ok(self.0.stderr.clone())]).boxed()
    }

    fn write_stdin(&self, _: Vec<u8>) -> BoxFuture<'static, Result<(), Value>> {
        std::future::ready(Ok(())).boxed()
    }

    fn exit_code(&self) -> BoxFuture<'static, Result<i32, Value>> {
        std::future::ready(Ok(self.0.status.code().unwrap())).boxed()
    }
}

/// Runs `tar`, the only program an installation starts through its spawner.
struct Tar;

impl ChildProcessSpawner for Tar {
    fn spawn(
        &self,
        command: String,
        args: Vec<String>,
        _: Option<String>,
        _: Option<HashMap<String, String>>,
        _: bool,
        _: bool,
        _: u64,
    ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, Value>> {
        assert_eq!(command, "tar");
        let output = std::process::Command::new(command)
            .args(args)
            .output()
            .unwrap();
        let child: Arc<dyn ChildProcessHandle> = Arc::new(Exited(output));
        std::future::ready(Ok(child)).boxed()
    }
}

type Body =
    Arc<dyn Fn() -> stream::BoxStream<'static, Result<Vec<u8>, HttpClientError>> + Send + Sync>;
type Validate = Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;

/// `HarnessOptions`.
#[derive(Clone, Default)]
struct Input {
    base_dir: Option<PathBuf>,
    asset: Option<Option<AntigravityCliReleaseAsset>>,
    archive: Option<Vec<u8>>,
    body: Option<Body>,
    platform: Option<&'static str>,
    arch: Option<&'static str>,
    path: Option<PathBuf>,
    previous: bool,
    files: Files,
    validate: Option<Validate>,
    /// Leaves `validate` out, and starts its runtime with this.
    default_validation: Option<AcpSessionRuntimeLayer>,
    validation_timeout: Option<Duration>,
    connect_timeout: bool,
    withdrawn: Arc<AtomicBool>,
    native: bool,
    native_version: Option<&'static str>,
    native_manifest: Option<fn(Value) -> Value>,
    before_manifest: Option<Barrier>,
    update_checks_enabled: Option<bool>,
    is_executable: bool,
    own_browser_helper: bool,
    free_bytes: Option<u64>,
}

/// A native release for Windows, which a test on every host can install.
fn native_windows(archive: &str) -> Input {
    Input {
        native: true,
        platform: Some("win32"),
        archive: Some(archive.into()),
        ..Input::default()
    }
}

struct Harness {
    installation: Arc<AntigravityInstallation>,
    base_dir: PathBuf,
    requests: Arc<Mutex<Vec<String>>>,
    validations: Arc<Mutex<Vec<(AntigravityExecutable, String)>>>,
    _temp: Option<tempfile::TempDir>,
}

impl Drop for Harness {
    /// A locked release would outlive the temporary folder it is in.
    fn drop(&mut self) {
        self.installation
            .unlock_directory_tree(&self.installation.managed_directory);
    }
}

fn manifest_when_withdrawn() -> ModelManifestData {
    let mut manifest = BUNDLED_MODEL_MANIFEST.as_ref().unwrap().clone();
    manifest.compatibility = Some(vec![ProviderCompatibilityPolicy {
        driver: "antigravity".to_owned(),
        t3_code_range: ">=0.0.42".to_owned(),
        version_pattern: None,
        recommended_range: None,
        recommended_version: None,
        ranges: vec![RangeEntry {
            range: ">=1.5.7".to_owned(),
            status: "broken".to_owned(),
        }],
    }]);
    manifest
}

fn native_manifest(input: &Input, platform: &str, archive: &[u8]) -> Vec<u8> {
    let version = input.native_version.unwrap_or("1.5.7");
    let (folder, file) = if platform == "win32" {
        ("windows-x64", "cli_windows_x64.exe")
    } else {
        ("linux-x64", "cli_linux_x64.tar.gz")
    };
    let manifest = json!({
        "version": version,
        "url": format!("https://storage.googleapis.com/antigravity-public/antigravity-cli/{version}-123/{folder}/{file}"),
        "sha512": hex::encode(Sha512::digest(archive)),
    });
    let change = input.native_manifest.unwrap_or(|manifest| manifest);
    change(manifest).to_string().into_bytes()
}

async fn respond(
    input: Input,
    platform: &'static str,
    archive: Vec<u8>,
    url: String,
) -> Result<HttpClientResponse, HttpClientError> {
    let respond_with = |body| Ok(HttpClientResponse { status: 200, body });
    if url.contains("/manifests/") {
        if let Some(barrier) = &input.before_manifest {
            barrier.pass().await;
        }
        let manifest = native_manifest(&input, platform, &archive);
        return respond_with(stream::iter([Ok(manifest)]).boxed());
    }
    if input.connect_timeout {
        return Err(HttpClientError::Transport(
            "Connect Timeout Error (attempted address: dl.google.com:443)".to_owned(),
        ));
    }
    respond_with(match &input.body {
        Some(body) => body(),
        None => {
            let chunks: Vec<_> = archive.chunks(31).map(|chunk| Ok(chunk.to_vec())).collect();
            stream::iter(chunks).boxed()
        }
    })
}

fn passing_preflight() -> RunBrowserPreflightFn {
    Arc::new(|command| {
        let url = command.args.last().unwrap();
        let printed = format!("{ANTIGRAVITY_AUTH_BROWSER_MARKER}\"{url}\"\n");
        let result = BrowserPreflightResult {
            stderr: CollectedText {
                bytes: printed.into_bytes(),
                truncated: false,
            },
            ..BrowserPreflightResult::default()
        };
        std::future::ready(Ok(result)).boxed()
    })
}

fn refused_runtime() -> AcpSessionRuntimeLayer {
    Arc::new(|_| panic!("no runtime is started"))
}

/// `makeHarness`.
async fn harness(input: Input) -> Harness {
    let temp = input
        .base_dir
        .is_none()
        .then(|| tempfile::tempdir().unwrap());
    let base_dir = match (&input.base_dir, &temp) {
        (Some(base_dir), _) => base_dir.clone(),
        (None, Some(temp)) => temp.path().to_owned(),
        (None, None) => unreachable!(),
    };
    let platform = input.platform.unwrap_or(HOST_PLATFORM);
    let arch = input.arch.unwrap_or("x64");
    let archive = input
        .archive
        .clone()
        .unwrap_or_else(|| COMPLETE_ARCHIVE.clone());
    let asset = input
        .asset
        .clone()
        .unwrap_or_else(|| Some(release_asset(&archive, platform)));
    if input.previous {
        let managed_directory = base_dir
            .join("tools/antigravity-acp")
            .join(format!("{platform}-{arch}"));
        write_release(
            &managed_directory,
            &previous_release_id(),
            PREVIOUS_VERSION,
            executable_name(platform),
            true,
        );
    }
    let requests = Arc::new(Mutex::new(Vec::new()));
    let validations = Arc::new(Mutex::new(Vec::new()));
    let path = input.path.as_deref().unwrap_or(Path::new(""));
    let services = AntigravityInstallationServices {
        manifest_current: {
            let withdrawn = Arc::clone(&input.withdrawn);
            Arc::new(move || {
                Arc::new(if withdrawn.load(Ordering::SeqCst) {
                    manifest_when_withdrawn()
                } else {
                    BUNDLED_MODEL_MANIFEST.as_ref().unwrap().clone()
                })
            })
        },
        http: {
            let (input, requests) = (input.clone(), Arc::clone(&requests));
            Arc::new(move |url: String| {
                lock(&requests).push(url.clone());
                respond(input.clone(), platform, archive.clone(), url).boxed()
            })
        },
        spawner: Arc::new(Tar),
        platform: platform.to_owned(),
        arch: arch.to_owned(),
        environment: HashMap::from([("PATH".to_owned(), path.to_string_lossy().into_owned())]),
        now: Arc::new(|| 0),
    };
    let validate: ValidateAntigravity = {
        let (validate, validations) = (input.validate.clone(), Arc::clone(&validations));
        Arc::new(move |executable, version| {
            lock(&validations).push((executable, version));
            let checked = validate.as_ref().map(|validate| validate());
            async move {
                if let Some(checked) = checked {
                    checked.await;
                }
                Ok(())
            }
            .boxed()
        })
    };
    let free_bytes = input.free_bytes;
    let options = AntigravityInstallationOptions {
        hold: None,
        base_dir: base_dir.clone(),
        release_asset: (!input.native).then_some(asset),
        update_checks_enabled: input.update_checks_enabled.map(|enabled| {
            let enabled: UpdateChecksEnabled =
                Arc::new(move || std::future::ready(enabled).boxed());
            enabled
        }),
        validate: input.default_validation.is_none().then_some(validate),
        host: AntigravityInstallationHost {
            home_directory: base_dir.to_string_lossy().into_owned(),
            process: HostProcess {
                is_executable: input.is_executable,
                ..HostProcess::current()
            },
            own_browser_helper: input.own_browser_helper,
            files: Arc::new(input.files.clone()),
            free_bytes: Arc::new(move |_| std::future::ready(free_bytes).boxed()),
            session_runtime: input
                .default_validation
                .clone()
                .unwrap_or_else(refused_runtime),
            validation_agents: ValidationAgents::default(),
            run_browser_preflight: passing_preflight(),
            timeouts: InstallTimeouts {
                validation: input.validation_timeout.unwrap_or(VALIDATION_TIMEOUT),
                ..InstallTimeouts::default()
            },
            windows_handle_retry_delay: Duration::from_millis(1),
        },
    };
    Harness {
        installation: make_antigravity_installation(options, services).await,
        base_dir,
        requests,
        validations,
        _temp: temp,
    }
}

async fn within<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(60), future)
        .await
        .expect("the installation did not get there in time")
}

impl Harness {
    /// Another server on the same folder.
    async fn restarted(&self, input: Input) -> Self {
        harness(Input {
            base_dir: Some(self.base_dir.clone()),
            ..input
        })
        .await
    }

    fn state(&self) -> ProviderInstallState {
        self.installation.state()
    }

    async fn resolve(&self) -> Result<AntigravityExecutable, AntigravityInstallationError> {
        self.installation.resolve(None, None).await
    }

    async fn resolve_path(
        &self,
        path: &Path,
    ) -> Result<AntigravityExecutable, AntigravityInstallationError> {
        self.installation
            .resolve(Some(&path.to_string_lossy()), None)
            .await
    }

    /// `terminalState`.
    async fn terminal_state(&self) -> ProviderInstallState {
        let ended = self.installation.changes().filter(|state| {
            std::future::ready(matches!(
                state.phase,
                ProviderInstallPhase::Succeeded
                    | ProviderInstallPhase::Failed
                    | ProviderInstallPhase::Cancelled
            ))
        });
        within(Box::pin(ended).next()).await.unwrap()
    }

    /// `terminalState`, and then `stagingReleased`.
    async fn finished(&self) -> ProviderInstallState {
        let state = self.terminal_state().await;
        let running = lock(&self.installation.running).take();
        if let Some(running) = running {
            within(running.fiber).await.unwrap();
        }
        state
    }

    async fn install(&self) -> ProviderInstallState {
        self.installation.start().await.unwrap();
        self.finished().await
    }

    async fn installs(&self, version: &str) {
        let state = self.install().await;
        assert_eq!(state.phase, ProviderInstallPhase::Succeeded, "{state:?}");
        assert_eq!(state.installed_version.as_deref(), Some(version));
    }

    fn versions(&self) -> Vec<String> {
        names_in(&self.installation.versions_directory)
    }

    fn validated_versions(&self) -> Vec<String> {
        let validations = lock(&self.validations);
        validations
            .iter()
            .map(|(_, version)| version.clone())
            .collect()
    }

    /// `expectPreviousRelease`.
    async fn expect_previous_release(&self) {
        let resolved = self.resolve().await.unwrap();
        assert_eq!(resolved.version.as_deref(), Some(PREVIOUS_VERSION));
        let directory = self
            .installation
            .versions_directory
            .join(previous_release_id());
        assert_eq!(directory_of(&resolved), directory);
        assert_eq!(read(&resolved.executable_path), SERVER_CONTENTS);
        assert_eq!(
            self.state().installed_version.as_deref(),
            Some(PREVIOUS_VERSION)
        );
    }

    fn downloads(&self) -> usize {
        let requests = lock(&self.requests);
        let downloads = requests
            .iter()
            .filter(|url| url.contains("storage.googleapis.com"));
        downloads.count()
    }
}

fn names_in(directory: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn read(path: impl AsRef<Path>) -> String {
    std::fs::read_to_string(path).unwrap()
}

fn directory_of(executable: &AntigravityExecutable) -> PathBuf {
    PathBuf::from(executable.managed_version_directory.as_ref().unwrap())
}

fn failed_operation<T: std::fmt::Debug>(result: Result<T, AntigravityInstallationError>) -> String {
    result.unwrap_err().operation
}

// AntigravityInstallation.test.ts:267
#[tokio::test]
async fn replaces_a_managed_runtime_from_before_the_antigravity_cli() {
    let mut platforms = vec!["win32", HOST_PLATFORM];
    platforms.dedup();
    for platform in platforms {
        let native = || Input {
            native: true,
            archive: Some(archive_for(platform)),
            platform: Some(platform),
            ..Input::default()
        };
        let h = harness(native()).await;
        // A 1.4.x install recorded agy_acp_server with its localharness_external sibling.
        let legacy_id = "2".repeat(64);
        let legacy_directory = h.installation.versions_directory.join(&legacy_id);
        std::fs::create_dir_all(&legacy_directory).unwrap();
        write_executable(
            &legacy_directory.join("agy_acp_server.par"),
            SERVER_CONTENTS,
        );
        let record = json!({
            "releaseId": legacy_id,
            "version": "1.4.5",
            "executable": { "name": "agy_acp_server.par", "bytes": SERVER_CONTENTS.len() },
            "harness": { "name": "localharness_external", "bytes": 1 },
        });
        std::fs::write(legacy_directory.join(RELEASE_RECORD), record.to_string()).unwrap();
        std::fs::write(
            &h.installation.active_path,
            json!({ "releaseId": legacy_id }).to_string(),
        )
        .unwrap();
        let error = h.resolve().await.unwrap_err();
        assert_eq!(error.operation, "resolve");
        assert!(
            error
                .detail
                .contains("Antigravity 1.4.5 predates the Antigravity CLI"),
            "{error}"
        );
        h.installs("1.5.7").await;
        let resolved = h.resolve().await.unwrap();
        assert_eq!(resolved.source, AntigravitySource::Managed);
        assert_eq!(resolved.version.as_deref(), Some("1.5.7"));
        assert_eq!(lock(&h.validations).len(), 1);
        assert!(!legacy_directory.exists());
        assert_eq!(read(&resolved.executable_path), SERVER_CONTENTS);
        assert!(
            lock(&h.requests)
                .iter()
                .any(|url| url.contains("/manifests/"))
        );
        let restarted = h
            .restarted(Input {
                native_version: Some("1.5.6"),
                ..native()
            })
            .await;
        let started = restarted.installation.start().await.unwrap();
        assert_eq!(started.phase, ProviderInstallPhase::Verifying);
        assert_eq!(
            started.message.as_deref(),
            Some("Checking the installed runtime.")
        );
        let state = restarted.finished().await;
        assert_eq!(state.phase, ProviderInstallPhase::Succeeded);
        assert_eq!(state.installed_version.as_deref(), Some("1.5.7"));
        assert_eq!(restarted.downloads(), 0);
        assert_eq!(
            restarted.resolve().await.unwrap().executable_path,
            resolved.executable_path
        );
    }
}

// AntigravityInstallation.test.ts:339
#[cfg(unix)]
#[tokio::test]
async fn rejects_unsafe_native_tar_members_before_activation() {
    for archive in [
        "H4sIAAAAAAACE+3OMQqDQBAFUI/iCYxZJPdZMIRtFHQN5PYOKbW2EN5j4P9iYCZPtXyW/C3111ylD69h+Gc45rk/U4r1NnXdI2be6lrG90XPbWvNS5xvAAAAAAAAAAAA4D523kNDtgAoAAA=",
        "H4sIAAAAAAACE+3RMQ7CMBAEQNe8Ii8IBhzxHhcIpYDCcSLxewwNiJ4IiZlmb6+54vp+m691PJe8jPUWviI2x2F4ZvOZMe7Ta37sdzGlQ+hiWME81Vza+fCf3p7flbmVy2kTAAAAAAAAAAAA+Hl3jhn2/wAoAAA=",
        "H4sIAAAAAAACE+3TPQrCQBAG0K09RY4wRoPn2UJCClOsG8Hbu6YJ2CtI3mvmp5li+PJcp7Hkx1Sf6VuiuQzDWpvPGtGft/69P0Z/itRF+oHlXnNp59M+5e3/XVnacLseEnv8v/zLv/wDAAAAAAAAAPyZF/c+VksAKAAA",
    ] {
        let h = harness(Input {
            native: true,
            archive: Some(base64(archive)),
            previous: true,
            ..Input::default()
        })
        .await;
        assert_eq!(h.install().await.phase, ProviderInstallPhase::Failed);
        assert!(lock(&h.validations).is_empty());
        h.expect_previous_release().await;
    }
}

// AntigravityInstallation.test.ts:362
#[tokio::test]
async fn respects_background_update_checks_while_allowing_explicit_installation() {
    for enabled in [true, false] {
        let h = harness(Input {
            update_checks_enabled: Some(enabled),
            ..native_windows(SERVER_CONTENTS)
        })
        .await;
        h.installation.refresh_release(false).await;
        let version = h.state().version;
        assert_eq!(version.as_deref(), enabled.then_some("1.5.7"));
        assert_eq!(lock(&h.requests).len(), usize::from(enabled));
        // A second check within the hour asks nobody.
        h.installation.refresh_release(false).await;
        assert_eq!(lock(&h.requests).len(), usize::from(enabled));
        h.installs("1.5.7").await;
    }
}

// AntigravityInstallation.test.ts:389
#[tokio::test]
async fn keeps_withdrawn_native_releases_from_activating_or_launching() {
    let withdrawn = Arc::new(AtomicBool::new(false));
    let first = harness(Input {
        previous: true,
        withdrawn: Arc::clone(&withdrawn),
        validate: Some({
            let withdrawn = Arc::clone(&withdrawn);
            Arc::new(move || {
                withdrawn.store(true, Ordering::SeqCst);
                std::future::ready(()).boxed()
            })
        }),
        ..native_windows(SERVER_CONTENTS)
    })
    .await;
    assert_eq!(first.install().await.phase, ProviderInstallPhase::Failed);
    first.expect_previous_release().await;
    withdrawn.store(false, Ordering::SeqCst);
    let retry = first
        .restarted(Input {
            withdrawn: Arc::clone(&withdrawn),
            ..native_windows(SERVER_CONTENTS)
        })
        .await;
    retry.installs("1.5.7").await;
    withdrawn.store(true, Ordering::SeqCst);
    assert_eq!(failed_operation(retry.resolve().await), "resolve");
    assert_eq!(failed_operation(retry.installation.start().await), "start");
    let recovery = first
        .restarted(Input {
            native_version: Some("1.5.6"),
            withdrawn: Arc::clone(&withdrawn),
            ..native_windows("recovery runtime")
        })
        .await;
    recovery.installation.refresh_release(false).await;
    let state = recovery.state();
    assert_eq!(state.installed_version.as_deref(), Some("1.5.7"));
    assert_eq!(state.version.as_deref(), Some("1.5.6"));
    recovery.installs("1.5.6").await;
}

// AntigravityInstallation.test.ts:458
#[tokio::test]
async fn discovers_subsequent_native_releases_from_googles_cli_channel() {
    let first = harness(native_windows(SERVER_CONTENTS)).await;
    first.installs("1.5.7").await;
    let initial_path = first.resolve().await.unwrap().executable_path;
    let next_release = |archive| Input {
        native_version: Some("1.5.8"),
        ..native_windows(archive)
    };
    let next = first.restarted(next_release("next runtime")).await;
    next.installs("1.5.8").await;
    let next_path = next.resolve().await.unwrap().executable_path;
    assert_ne!(next_path, initial_path);
    let republished = first.restarted(next_release("republished runtime")).await;
    republished.installs("1.5.8").await;
    assert_ne!(
        republished.resolve().await.unwrap().executable_path,
        next_path
    );
    let offline = first
        .restarted(Input {
            native_manifest: Some(|_| json!({})),
            ..native_windows("unused")
        })
        .await;
    offline.installs("1.5.8").await;
    assert_eq!(offline.downloads(), 0);
}

// AntigravityInstallation.test.ts:508
#[tokio::test]
async fn rejects_an_unacceptable_native_release_and_preserves_the_previous_one() {
    let invalid_checksum: fn(Value) -> Value = |mut manifest| {
        manifest["sha512"] = "0".repeat(128).into();
        manifest
    };
    let foreign_download: fn(Value) -> Value = |mut manifest| {
        manifest["url"] = "https://example.com/agy.exe".into();
        manifest
    };
    for change in [invalid_checksum, foreign_download] {
        let h = harness(Input {
            native_manifest: Some(change),
            previous: true,
            ..native_windows(SERVER_CONTENTS)
        })
        .await;
        // Without an acceptable release, start re-verifies the installed one.
        if h.installation.start().await.is_ok() {
            h.finished().await;
        }
        assert!(!h.validated_versions().contains(&"1.5.7".to_owned()));
        assert!(
            !lock(&h.requests)
                .iter()
                .any(|url| url.starts_with("https://example.com"))
        );
        h.expect_previous_release().await;
    }
}

// AntigravityInstallation.test.ts:541
#[tokio::test]
async fn reports_missing_node_before_downloading_the_standalone_provider_runtime() {
    let h = harness(Input {
        is_executable: true,
        ..Input::default()
    })
    .await;
    let state = h.install().await;
    assert_eq!(state.phase, ProviderInstallPhase::Failed);
    assert!(state.message.unwrap().contains("Install Node.js"));
    assert!(lock(&h.requests).is_empty());
    assert!(lock(&h.validations).is_empty());
}

#[tokio::test]
async fn installs_without_any_node_when_this_executable_stands_in_for_the_browser() {
    let h = harness(Input {
        is_executable: true,
        own_browser_helper: true,
        ..Input::default()
    })
    .await;
    assert_eq!(h.install().await.phase, ProviderInstallPhase::Succeeded);
}

// AntigravityInstallation.test.ts:554
#[tokio::test]
async fn verifies_the_executable_before_activating_a_streamed_download() {
    let validation = Barrier::default();
    let h = harness(Input {
        previous: true,
        validate: Some({
            let validation = validation.clone();
            Arc::new(move || validation.pass())
        }),
        ..Input::default()
    })
    .await;
    let initial = h.installation.changes().next().await.unwrap();
    assert_eq!(initial.phase, ProviderInstallPhase::Idle);
    assert_eq!(initial.installed_version.as_deref(), Some(PREVIOUS_VERSION));
    let started = h.installation.start().await.unwrap();
    assert_eq!(started.phase, ProviderInstallPhase::Downloading);
    assert_eq!(started.downloaded_bytes, 0);
    within(validation.entered.wait()).await;
    h.expect_previous_release().await;
    let (executable, version) = lock(&h.validations)[0].clone();
    assert_eq!(version, ASSET_VERSION);
    assert_eq!(read(&executable.executable_path), SERVER_CONTENTS);

    validation.release.succeed();
    let state = h.finished().await;
    assert_eq!(state.phase, ProviderInstallPhase::Succeeded);
    assert_eq!(state.operation_id, started.operation_id);
    assert_eq!(state.installed_version.as_deref(), Some(ASSET_VERSION));
    let selected = h.resolve().await.unwrap();
    assert_eq!(selected.source, AntigravitySource::Managed);
    assert_eq!(selected.version.as_deref(), Some(ASSET_VERSION));
    assert_eq!(read(&selected.executable_path), SERVER_CONTENTS);
    let asset = release_asset(&COMPLETE_ARCHIVE, HOST_PLATFORM);
    assert_eq!(h.versions(), [&asset.sha512[..64]]);
    assert_eq!(*lock(&h.requests), [ASSET_URL]);
}

// AntigravityInstallation.test.ts:598
#[tokio::test]
async fn rejects_a_wrong_download_before_runtime_validation() {
    let asset = release_asset(&COMPLETE_ARCHIVE, HOST_PLATFORM);
    let mismatch = AntigravityCliReleaseAsset {
        sha512: "2".repeat(128),
        ..asset.clone()
    };
    let short = COMPLETE_ARCHIVE[..COMPLETE_ARCHIVE.len() - 1].to_vec();
    let oversized = [COMPLETE_ARCHIVE.as_slice(), b"extra"].concat();
    for (asset, archive) in [
        (mismatch, None),
        (asset.clone(), Some(short)),
        (asset, Some(oversized)),
    ] {
        let h = harness(Input {
            asset: Some(Some(asset)),
            archive,
            previous: true,
            ..Input::default()
        })
        .await;
        let state = h.install().await;
        assert_eq!(state.phase, ProviderInstallPhase::Failed);
        assert_eq!(
            state.message.as_deref(),
            Some(
                "The Antigravity download failed its size or checksum check. Nothing was installed."
            )
        );
        assert!(lock(&h.validations).is_empty());
        h.expect_previous_release().await;
        assert_eq!(h.versions(), [previous_release_id()]);
    }
}

// AntigravityInstallation.test.ts:628
#[tokio::test]
async fn names_the_connection_failure_instead_of_disk_space() {
    let h = harness(Input {
        connect_timeout: true,
        ..Input::default()
    })
    .await;
    let state = h.install().await;
    assert_eq!(state.phase, ProviderInstallPhase::Failed);
    assert_eq!(
        state.message.as_deref(),
        Some(
            "Could not download Antigravity from Google. Check the network connection and any proxy settings, then try again."
        )
    );
    assert!(lock(&h.validations).is_empty());
}

const PAGE_SIZE_ABORT: &str = "F1111 11:50:12.383176 page-size.cc:19] Check failed: sysconf(_SC_PAGE_SIZE) == kPageSize (16384 vs. 4096) Compile-time page size does not match runtime page size";

async fn expect_large_page_message(session_runtime: AcpSessionRuntimeLayer) {
    let h = harness(Input {
        arch: Some("arm64"),
        default_validation: Some(session_runtime),
        ..Input::default()
    })
    .await;
    let state = h.install().await;
    assert_eq!(state.phase, ProviderInstallPhase::Failed);
    assert_eq!(state.message.as_deref(), Some(LARGE_PAGE_KERNEL_MESSAGE));
}

// AntigravityInstallation.test.ts:643, with the abort as the runtime reports it.
#[tokio::test]
async fn explains_an_abort_on_a_16_kib_kernel() {
    let command = Arc::new(Mutex::new(None));
    let seen = Arc::clone(&command);
    expect_large_page_message(Arc::new(move |options| {
        *lock(&seen) = Some(options.spawn.command);
        let stderr = Some(PAGE_SIZE_ABORT.to_owned());
        std::future::ready(Err(AcpError::process_exited(
            None,
            Some("SIGABRT".to_owned()),
            None,
            stderr,
        )))
        .boxed()
    }))
    .await;
    let command = lock(&command).take().unwrap();
    assert!(command.ends_with(executable_name(HOST_PLATFORM)));
}

// AntigravityInstallation.test.ts:643
#[cfg(unix)]
#[tokio::test]
async fn explains_that_the_arm64_runtime_needs_4_kib_pages_when_its_process_aborts() {
    let layer = acp_session_runtime_layer(crate::acp_registry_host::agent_process_host());
    expect_large_page_message(Arc::new(move |mut options| {
        options.spawn.command = "/bin/sh".to_owned();
        options.spawn.args = vec![
            "-c".to_owned(),
            format!("echo '{PAGE_SIZE_ABORT}' >&2; kill -ABRT $$"),
        ];
        layer(options)
    }))
    .await;
}

// AntigravityInstallation.test.ts:676
#[tokio::test]
async fn reports_a_verification_timeout_without_changing_the_active_release() {
    for source in ["downloaded", "existing", "concurrent"] {
        let asset = release_asset(&COMPLETE_ARCHIVE, HOST_PLATFORM);
        let publish_first: Hook<(PathBuf, PathBuf), io::Result<()>> = {
            let asset = asset.clone();
            Some(Arc::new(move |(from, to): (PathBuf, PathBuf)| {
                if !is_in_versions(&to) {
                    return real_rename(&from, &to);
                }
                let managed_directory = to.parent().unwrap().parent().unwrap();
                write_asset_release(managed_directory, &asset);
                fails(ErrorKind::AlreadyExists, "EEXIST")
            }))
        };
        let verifications = AtomicUsize::new(0);
        let h = harness(Input {
            previous: true,
            asset: Some(Some(asset.clone())),
            files: Files {
                rename: publish_first.filter(|_| source == "concurrent"),
                ..Files::default()
            },
            validate: Some(Arc::new(move || {
                let earlier = verifications.fetch_add(1, Ordering::SeqCst);
                if source == "concurrent" && earlier == 0 {
                    std::future::ready(()).boxed()
                } else {
                    std::future::pending().boxed()
                }
            })),
            validation_timeout: Some(Duration::from_millis(50)),
            ..Input::default()
        })
        .await;
        if source == "existing" {
            write_asset_release(&h.installation.managed_directory, &asset);
        }
        let state = h.install().await;
        assert_eq!(state.phase, ProviderInstallPhase::Failed, "{source}");
        assert_eq!(
            state.message.as_deref(),
            Some(
                "Antigravity runtime verification timed out after 90 seconds. Check this environment's server logs for startup errors, then retry installation."
            ),
            "{source}"
        );
        h.expect_previous_release().await;
        let requests = usize::from(source != "existing");
        assert_eq!(lock(&h.requests).len(), requests, "{source}");
        let validations = if source == "concurrent" { 2 } else { 1 };
        assert_eq!(lock(&h.validations).len(), validations, "{source}");
    }
}

// AntigravityInstallation.test.ts:734
#[tokio::test]
async fn preserves_the_old_runtime_after_an_enospc_error() {
    let mut stages = vec!["download", "contents.tmp"];
    if cfg!(unix) {
        // Windows hosts copy the downloaded executable, so no extraction stream exists there.
        stages.push("runtime/antigravity");
    }
    for stage in stages {
        let h = harness(Input {
            previous: true,
            files: Files {
                before_write: Some(Arc::new(move |path: PathBuf| {
                    if path.ends_with(stage) {
                        no_space()
                    } else {
                        std::future::ready(Ok(())).boxed()
                    }
                })),
                ..Files::default()
            },
            ..Input::default()
        })
        .await;
        let state = h.install().await;
        assert_eq!(state.phase, ProviderInstallPhase::Failed, "{stage}");
        h.expect_previous_release().await;
        assert_eq!(h.versions(), [previous_release_id()], "{stage}");
        assert_eq!(
            names_in(&h.installation.managed_directory),
            ["active.json", "versions"],
            "{stage}"
        );
    }
}

// AntigravityInstallation.test.ts:779
#[tokio::test]
async fn cancels_a_phase_and_waits_for_open_resources_to_close() {
    let mut phases = vec![
        ProviderInstallPhase::Downloading,
        ProviderInstallPhase::Verifying,
    ];
    if cfg!(unix) {
        phases.push(ProviderInstallPhase::Extracting);
    }
    for phase in phases {
        let barrier = Barrier::default();
        let body: Body = {
            let barrier = barrier.clone();
            Arc::new(move || {
                let (start, end) = COMPLETE_ARCHIVE.split_at(15);
                let rest = barrier.pass().map(|()| Ok(end.to_vec()));
                stream::iter([Ok(start.to_vec())])
                    .chain(stream::once(rest))
                    .boxed()
            })
        };
        let validate: Validate = {
            let barrier = barrier.clone();
            Arc::new(move || barrier.pass())
        };
        let before_write: Hook<PathBuf, io::Result<()>> = {
            let barrier = barrier.clone();
            Some(Arc::new(move |path: PathBuf| {
                if path.ends_with("runtime/antigravity") {
                    barrier.pass().map(Ok).boxed()
                } else {
                    std::future::ready(Ok(())).boxed()
                }
            }))
        };
        let h = harness(Input {
            previous: true,
            body: (phase == ProviderInstallPhase::Downloading).then_some(body),
            validate: (phase == ProviderInstallPhase::Verifying).then_some(validate),
            files: Files {
                before_write: before_write.filter(|_| phase == ProviderInstallPhase::Extracting),
                ..Files::default()
            },
            ..Input::default()
        })
        .await;
        let started = h.installation.start().await.unwrap();
        within(barrier.entered.wait()).await;
        assert_eq!(h.state().phase, phase);
        let operation_id = started.operation_id.unwrap();
        let cancelled = within(h.installation.cancel(&operation_id)).await.unwrap();
        assert_eq!(cancelled.phase, ProviderInstallPhase::Cancelled);
        assert_eq!(
            cancelled.message.as_deref(),
            Some("Installation cancelled. The previous runtime is unchanged.")
        );
        // Nothing is left to wait for: `cancel` has let go of everything.
        assert!(*barrier.left.0.borrow());
        assert_eq!(h.versions(), [previous_release_id()], "{phase:?}");
        h.expect_previous_release().await;
        let validations = usize::from(phase == ProviderInstallPhase::Verifying);
        assert_eq!(lock(&h.validations).len(), validations);
    }
}

// AntigravityInstallation.test.ts:829
#[tokio::test]
async fn does_not_fail_an_install_when_old_pointer_cleanup_fails() {
    for restart in [false, true] {
        let cleanup = Barrier::default();
        let next_validation = Barrier::default();
        let is_first_pointer = AtomicBool::new(true);
        let validations = AtomicUsize::new(0);
        let h = harness(Input {
            previous: true,
            validate: Some({
                let next_validation = next_validation.clone();
                Arc::new(move || {
                    if validations.fetch_add(1, Ordering::SeqCst) == 1 {
                        next_validation.pass()
                    } else {
                        std::future::ready(()).boxed()
                    }
                })
            }),
            files: Files {
                before_remove: Some({
                    let cleanup = cleanup.clone();
                    Arc::new(move |directory: PathBuf| {
                        let name = directory.file_name().unwrap().to_string_lossy();
                        if !name.starts_with("active.json.")
                            || !is_first_pointer.swap(false, Ordering::SeqCst)
                        {
                            return std::future::ready(Ok(())).boxed();
                        }
                        let blocked = cleanup.pass();
                        async move {
                            blocked.await;
                            let detail = "EPERM: pointer temp directory is in use";
                            Err(io::Error::new(ErrorKind::PermissionDenied, detail))
                        }
                        .boxed()
                    })
                }),
                ..Files::default()
            },
            ..Input::default()
        })
        .await;
        let first = h.installation.start().await.unwrap();
        within(cleanup.entered.wait()).await;
        let expect_state = |operation_id: &Option<String>, phase| {
            let state = h.state();
            assert_eq!(&state.operation_id, operation_id);
            assert_eq!(state.phase, phase);
            assert_eq!(state.installed_version.as_deref(), Some(ASSET_VERSION));
        };
        expect_state(&first.operation_id, ProviderInstallPhase::Succeeded);
        let first_worker = lock(&h.installation.running).take().unwrap().fiber;
        let current = if restart {
            let next = h.installation.start().await.unwrap();
            within(next_validation.entered.wait()).await;
            next
        } else {
            first
        };

        cleanup.release.succeed();
        within(first_worker).await.unwrap();
        expect_state(
            &current.operation_id,
            if restart {
                ProviderInstallPhase::Verifying
            } else {
                ProviderInstallPhase::Succeeded
            },
        );
        let resolved = h.resolve().await.unwrap();
        assert_eq!(resolved.version.as_deref(), Some(ASSET_VERSION));

        next_validation.release.succeed();
        h.finished().await;
        expect_state(&current.operation_id, ProviderInstallPhase::Succeeded);
    }
}

// AntigravityInstallation.test.ts:916
#[tokio::test]
async fn shares_one_install_across_callers_and_outlives_the_caller() {
    let barrier = Barrier::default();
    let h = harness(Input {
        body: Some({
            let barrier = barrier.clone();
            Arc::new(move || {
                let archive = barrier.pass().map(|()| Ok(COMPLETE_ARCHIVE.clone()));
                stream::once(archive).boxed()
            })
        }),
        ..Input::default()
    })
    .await;
    let caller = Arc::clone(&h.installation);
    let started = tokio::spawn(async move { caller.start().await })
        .await
        .unwrap()
        .unwrap();
    within(barrier.entered.wait()).await;
    let (left, right) = tokio::join!(h.installation.start(), h.installation.start());
    assert_eq!(left.unwrap().operation_id, started.operation_id);
    assert_eq!(right.unwrap().operation_id, started.operation_id);
    let current = h.installation.changes().next().await.unwrap();
    assert_eq!(current.phase, ProviderInstallPhase::Downloading);
    assert_eq!(current.operation_id, started.operation_id);
    barrier.release.succeed();
    assert_eq!(h.finished().await.phase, ProviderInstallPhase::Succeeded);

    let next = h.installation.start().await.unwrap();
    assert_ne!(next.operation_id, started.operation_id);
    let old_operation = started.operation_id.unwrap();
    assert_eq!(
        failed_operation(h.installation.cancel(&old_operation).await),
        "cancel"
    );
    assert_eq!(h.finished().await.phase, ProviderInstallPhase::Succeeded);
    assert_eq!(lock(&h.requests).len(), 1);
}

#[cfg(unix)]
fn path_environment(directory: &Path) -> HashMap<String, String> {
    let path = directory.to_string_lossy().into_owned();
    HashMap::from([("PATH".to_owned(), path)])
}

// AntigravityInstallation.test.ts:961
#[cfg(unix)]
#[tokio::test]
async fn accepts_only_the_agy_cli_as_a_custom_or_path_executable() {
    use std::os::unix::fs::symlink;

    let temp = tempfile::tempdir().unwrap();
    let base_dir = std::fs::canonicalize(temp.path()).unwrap();
    let cli_directory = base_dir.join("cli\" ");
    std::fs::create_dir(&cli_directory).unwrap();
    let sibling_directory = base_dir.join("cli\"");
    std::fs::create_dir(&sibling_directory).unwrap();
    write_executable(&sibling_directory.join("agy"), "other cli");
    let cli = cli_directory.join("antigravity");
    let alias = cli_directory.join("agy");
    let other = cli_directory.join("custom-acp");
    write_executable(&cli, "cli");
    symlink(&cli, &alias).unwrap();
    write_executable(&other, "other");
    let h = harness(Input {
        base_dir: Some(base_dir.clone()),
        ..Input::default()
    })
    .await;

    let selected = h.resolve_path(&cli).await.unwrap();
    assert_eq!(Path::new(&selected.executable_path), cli);
    assert_eq!(selected.source, AntigravitySource::Override);
    assert_eq!(selected.version, None);
    let selected = h.resolve_path(&alias).await.unwrap();
    assert_eq!(Path::new(&selected.executable_path), alias);
    let environment = path_environment(&cli_directory);
    let selected = h
        .installation
        .resolve(Some("agy"), Some(&environment))
        .await;
    assert_eq!(Path::new(&selected.unwrap().executable_path), alias);
    let selected = h
        .installation
        .resolve(None, Some(&environment))
        .await
        .unwrap();
    assert_eq!(Path::new(&selected.executable_path), alias);
    assert_eq!(selected.source, AntigravitySource::Path);
    // An explicit binaryPath may point at a wrapper script; PATH lookup still wants agy.
    let selected = h.resolve_path(&other).await.unwrap();
    assert_eq!(Path::new(&selected.executable_path), other);
    assert_eq!(selected.source, AntigravitySource::Override);

    // Version-manager shims dispatch by their invoked name, so the shim path is what runs.
    let shims = base_dir.join("shims");
    let mise = base_dir.join("mise");
    std::fs::create_dir(&shims).unwrap();
    write_executable(&mise, "mise");
    symlink(&mise, shims.join("agy")).unwrap();
    let environment = path_environment(&shims);
    let selected = h
        .installation
        .resolve(Some("agy"), Some(&environment))
        .await;
    assert_eq!(
        Path::new(&selected.unwrap().executable_path),
        shims.join("agy")
    );

    let windows = h
        .restarted(Input {
            platform: Some("win32"),
            ..Input::default()
        })
        .await;
    for name in ["agy.EXE", "agy.cmd"] {
        let windows_directory = base_dir.join(format!("windows-{name}"));
        std::fs::create_dir(&windows_directory).unwrap();
        std::fs::write(windows_directory.join(name), "cli").unwrap();
        let quoted = format!("\"{}\"", windows_directory.display());
        let environment = HashMap::from([("PATH".to_owned(), quoted)]);
        let selected = windows
            .installation
            .resolve(Some("agy"), Some(&environment))
            .await
            .unwrap();
        let real = |path: &Path| {
            let path = std::fs::canonicalize(path).unwrap();
            path.to_string_lossy().to_lowercase()
        };
        assert_eq!(
            real(Path::new(&selected.executable_path)),
            real(&windows_directory.join(name))
        );
    }
}

// AntigravityInstallation.test.ts:1028
#[cfg(unix)]
#[tokio::test]
async fn honors_explicit_paths_and_reports_invalid_overrides_without_falling_back() {
    let temp = tempfile::tempdir().unwrap();
    let base_dir = std::fs::canonicalize(temp.path()).unwrap();
    let external_directory = base_dir.join("external");
    let external_executable = external_directory.join("agy");
    std::fs::create_dir(&external_directory).unwrap();
    write_executable(&external_executable, "external cli");
    let h = harness(Input {
        base_dir: Some(base_dir.clone()),
        path: Some(external_directory.clone()),
        previous: true,
        ..Input::default()
    })
    .await;
    h.expect_previous_release().await;
    let environment = path_environment(&external_directory);
    let selected = h
        .installation
        .resolve(None, Some(&environment))
        .await
        .unwrap();
    assert_eq!(selected.source, AntigravitySource::Managed);
    assert_eq!(selected.version.as_deref(), Some(PREVIOUS_VERSION));
    let external = |source| AntigravityExecutable {
        executable_path: external_executable.to_string_lossy().into_owned(),
        source,
        version: None,
        managed_version_directory: None,
    };
    let overridden = external(AntigravitySource::Override);
    let selected = h.resolve_path(&external_executable).await.unwrap();
    assert_eq!(selected, overridden);
    // The home directory of the harness is its base directory.
    for binary_path in ["agy", "~/external/agy"] {
        let selected = h.installation.resolve(Some(binary_path), None).await;
        assert_eq!(selected.unwrap(), overridden);
    }
    let missing = h.resolve_path(&base_dir.join("missing")).await;
    assert_eq!(failed_operation(missing), "resolve");
    h.expect_previous_release().await;
    h.installation.remove(&[]).await.unwrap();
    let on_path = external(AntigravitySource::Path);
    assert_eq!(h.resolve().await.unwrap(), on_path);
    let isolated = h.restarted(Input::default()).await;
    assert_eq!(failed_operation(isolated.resolve().await), "resolve");
    let isolated = &isolated.installation;
    let selected = isolated.resolve(None, Some(&environment)).await.unwrap();
    assert_eq!(selected, on_path);
    let selected = isolated.resolve(Some("agy"), Some(&environment)).await;
    assert_eq!(selected.unwrap(), overridden);
}

// AntigravityInstallation.test.ts:1089
#[tokio::test]
async fn keeps_leased_releases_available_while_new_sessions_resolve_the_new_release() {
    let manifest = Barrier::default();
    let h = harness(Input {
        previous: true,
        before_manifest: Some(manifest.clone()),
        ..native_windows(SERVER_CONTENTS)
    })
    .await;
    let old = h.installation.acquire(None, None).await.unwrap();
    let installation = Arc::clone(&h.installation);
    let starting = tokio::spawn(async move { installation.start().await });
    within(manifest.entered.wait()).await;
    let concurrent = h.installation.acquire(None, None).await.unwrap();
    assert_eq!(concurrent.executable, old.executable);
    manifest.release.succeed();
    starting.await.unwrap().unwrap();
    assert_eq!(h.finished().await.phase, ProviderInstallPhase::Succeeded);
    let current = h.resolve().await.unwrap();
    assert_eq!(current.version.as_deref(), Some("1.5.7"));
    assert_ne!(current.executable_path, old.executable.executable_path);
    assert_eq!(read(&old.executable.executable_path), SERVER_CONTENTS);
    assert_eq!(failed_operation(h.installation.remove(&[]).await), "remove");
    let old_directory = directory_of(&old.executable);
    drop((old, concurrent));
    let _restarted = h.restarted(native_windows(SERVER_CONTENTS)).await;
    assert!(!old_directory.exists());
    assert_eq!(read(&current.executable_path), SERVER_CONTENTS);
    h.installation.remove(&[]).await.unwrap();
    assert!(!h.installation.managed_directory.exists());
}

// AntigravityInstallation.test.ts:1126
#[tokio::test]
async fn removes_an_incomplete_active_release_before_reinstalling() {
    let h = harness(Input {
        previous: true,
        ..Input::default()
    })
    .await;
    let previous = h.resolve().await.unwrap();
    set_mode(&directory_of(&previous), 0o700);
    std::fs::remove_file(&previous.executable_path).unwrap();
    let external_directory = h.base_dir.join("external");
    std::fs::create_dir(&external_directory).unwrap();
    write_executable(&external_directory.join("agy"), "external cli");
    let restarted = h
        .restarted(Input {
            path: Some(external_directory),
            ..Input::default()
        })
        .await;
    let state = restarted.state();
    assert_eq!(state.phase, ProviderInstallPhase::Failed);
    assert_eq!(state.installed_version, None);
    assert!(state.can_remove);
    assert_eq!(failed_operation(restarted.resolve().await), "resolve");
    restarted.installation.remove(&[]).await.unwrap();
    let state = restarted.state();
    assert_eq!(state.phase, ProviderInstallPhase::Idle);
    assert!(!state.can_remove);
    assert!(!h.installation.managed_directory.exists());
    restarted.installs(ASSET_VERSION).await;
    assert!(restarted.state().can_remove);
    let selected = restarted.resolve().await.unwrap();
    assert_eq!(selected.source, AntigravitySource::Managed);
}

// AntigravityInstallation.test.ts:1167
#[tokio::test]
async fn blocks_removal_of_custom_managed_paths_and_leaves_external_files_intact() {
    let h = harness(Input {
        previous: true,
        ..Input::default()
    })
    .await;
    let managed = h.resolve().await.unwrap();
    let external_directory = h.base_dir.join("external");
    let profile_directory = h.base_dir.join("providers/antigravity/profile");
    std::fs::create_dir(&external_directory).unwrap();
    std::fs::create_dir_all(&profile_directory).unwrap();
    let external_executable = external_directory.join("agy");
    let profile_path = profile_directory.join("preferences.json");
    write_executable(&external_executable, "external cli");
    std::fs::write(&profile_path, "{}").unwrap();
    let protected = h.installation.remove(&[managed.executable_path]).await;
    assert_eq!(failed_operation(protected), "remove");
    h.expect_previous_release().await;
    let external = external_executable.to_string_lossy().into_owned();
    h.installation.remove(&[external]).await.unwrap();
    let state = h.state();
    assert_eq!(state.phase, ProviderInstallPhase::Idle);
    assert_eq!(state.operation_id, None);
    assert_eq!(state.installed_version, None);
    assert_eq!(read(&external_executable), "external cli");
    assert_eq!(read(&profile_path), "{}");
}

// AntigravityInstallation.test.ts:1198
#[tokio::test]
async fn reuses_an_immutable_windows_release_and_preserves_the_pointer_when_rename_is_denied() {
    let is_denied = Arc::new(AtomicBool::new(true));
    let rename_targets = Arc::new(Mutex::new(Vec::new()));
    let h = harness(Input {
        previous: true,
        platform: Some("win32"),
        archive: Some(SERVER_CONTENTS.into()),
        files: Files {
            rename: Some({
                let (is_denied, rename_targets) =
                    (Arc::clone(&is_denied), Arc::clone(&rename_targets));
                Arc::new(move |(from, to): (PathBuf, PathBuf)| {
                    lock(&rename_targets).push(to.clone());
                    if is_denied.load(Ordering::SeqCst) {
                        fails(ErrorKind::PermissionDenied, "EPERM: file is in use")
                    } else {
                        real_rename(&from, &to)
                    }
                })
            }),
            ..Files::default()
        },
        ..Input::default()
    })
    .await;
    let asset = release_asset(SERVER_CONTENTS.as_bytes(), "win32");
    write_asset_release(&h.installation.managed_directory, &asset);
    assert_eq!(h.install().await.phase, ProviderInstallPhase::Failed);
    h.expect_previous_release().await;
    let active_path = &h.installation.active_path;
    assert_eq!(*lock(&rename_targets), std::slice::from_ref(active_path));

    is_denied.store(false, Ordering::SeqCst);
    h.installs(ASSET_VERSION).await;
    let resolved = h.resolve().await.unwrap();
    assert_eq!(resolved.version.as_deref(), Some(ASSET_VERSION));
    assert!(lock(&h.requests).is_empty());
    assert_eq!(lock(&h.validations).len(), 2);
    assert_eq!(
        *lock(&rename_targets),
        [active_path.clone(), active_path.clone()]
    );
}

// AntigravityInstallation.test.ts:1249
#[tokio::test]
async fn publishes_a_windows_release_once_a_transient_eperm_clears() {
    let denials = Arc::new(AtomicUsize::new(0));
    let h = harness(Input {
        platform: Some("win32"),
        archive: Some(SERVER_CONTENTS.into()),
        files: Files {
            rename: Some({
                let denials = Arc::clone(&denials);
                Arc::new(move |(from, to): (PathBuf, PathBuf)| {
                    if !is_in_versions(&to) || denials.load(Ordering::SeqCst) == 3 {
                        return real_rename(&from, &to);
                    }
                    denials.fetch_add(1, Ordering::SeqCst);
                    let detail = "EPERM: operation not permitted, rename";
                    fails(ErrorKind::PermissionDenied, detail)
                })
            }),
            ..Files::default()
        },
        ..Input::default()
    })
    .await;
    h.installs(ASSET_VERSION).await;
    assert_eq!(denials.load(Ordering::SeqCst), 3);
    let resolved = h.resolve().await.unwrap();
    assert_eq!(resolved.version.as_deref(), Some(ASSET_VERSION));
}

// AntigravityInstallation.test.ts:1298
#[tokio::test]
async fn reports_unsupported_hosts_without_downloading_or_changing_state() {
    let h = harness(Input {
        asset: Some(None),
        platform: Some("darwin"),
        ..Input::default()
    })
    .await;
    assert_eq!(failed_operation(h.installation.start().await), "start");
    assert_eq!(failed_operation(h.resolve().await), "resolve");
    let state = h.state();
    assert_eq!(state.phase, ProviderInstallPhase::Idle);
    assert_eq!(state.operation_id, None);
    assert!(lock(&h.requests).is_empty());
}

fn native() -> Input {
    Input {
        native: true,
        ..Input::default()
    }
}

/// What the CLI's own updater or a broken disk does to an installed release.
fn overwrite_executable(installed: &AntigravityExecutable, contents: &str) {
    set_mode(&directory_of(installed), 0o700);
    let path = Path::new(&installed.executable_path);
    set_mode(path, 0o755);
    write_executable(path, contents);
}

// AntigravityInstallation.test.ts:1310
#[tokio::test]
async fn detects_on_disk_changes_and_recovers_on_reinstall_of_the_same_release() {
    let h = harness(native()).await;
    h.installs("1.5.7").await;
    let installed = h.resolve().await.unwrap();

    #[cfg(unix)]
    {
        let release_directory = directory_of(&installed);
        let executable_path = Path::new(&installed.executable_path);
        let record_path = release_directory.join(RELEASE_RECORD);
        let expect_locked = || {
            assert_eq!(mode_of(&release_directory), 0o500);
            assert_eq!(mode_of(executable_path), 0o555);
            assert_eq!(mode_of(&record_path), 0o400);
        };
        expect_locked();
        if !is_root(&h.base_dir) {
            let staging = release_directory.join("auto-update-staging");
            assert!(std::fs::create_dir(staging).is_err());
        }
        // Existing writable CLI releases are re-locked on startup.
        set_mode(&release_directory, 0o700);
        set_mode(executable_path, 0o755);
        set_mode(&record_path, 0o600);
        let relocked = h.restarted(native()).await;
        let state = relocked.state();
        assert_eq!(state.phase, ProviderInstallPhase::Idle);
        assert_eq!(state.installed_version.as_deref(), Some("1.5.7"));
        expect_locked();
    }

    overwrite_executable(&installed, &format!("{SERVER_CONTENTS}self-updated\n"));
    let error = h.resolve().await.unwrap_err();
    assert!(error.detail.contains("changed on disk"), "{error}");

    let restarted = h.restarted(native()).await;
    let state = restarted.state();
    assert_eq!(state.phase, ProviderInstallPhase::Failed);
    assert_eq!(state.installed_version, None);
    assert!(state.message.unwrap().contains("changed on disk"));

    // Reinstalling the same releaseId replaces the damaged directory cleanly.
    restarted.installs("1.5.7").await;
    let repaired = restarted.resolve().await.unwrap();
    assert_eq!(repaired.version.as_deref(), Some("1.5.7"));
    assert_eq!(read(&repaired.executable_path), SERVER_CONTENTS);
    #[cfg(unix)]
    {
        assert_eq!(mode_of(&directory_of(&repaired)), 0o500);
        assert_eq!(mode_of(Path::new(&repaired.executable_path)), 0o555);
    }

    // remove() unlocks and deletes read-only CLI releases cleanly.
    restarted.installation.remove(&[]).await.unwrap();
    assert!(!restarted.installation.managed_directory.exists());
}

async fn installed_and_damaged() -> (Harness, AntigravityExecutable, String) {
    let h = harness(native()).await;
    h.installs("1.5.7").await;
    let installed = h.resolve().await.unwrap();
    let damaged = format!("{SERVER_CONTENTS}damaged\n");
    overwrite_executable(&installed, &damaged);
    (h, installed, damaged)
}

// AntigravityInstallation.test.ts:1394, up to line 1470
#[tokio::test]
async fn restores_displaced_files_when_a_repair_fails() {
    let (h, installed, damaged) = installed_and_damaged().await;
    // Fail the publish rename (staged -> destination) after moving the damaged release aside.
    let renames_to_destination = AtomicUsize::new(0);
    let release_directory = directory_of(&installed);
    let failing_publish = Files {
        rename: Some(Arc::new(move |(from, to): (PathBuf, PathBuf)| {
            if to == release_directory && renames_to_destination.fetch_add(1, Ordering::SeqCst) == 0
            {
                fails(
                    ErrorKind::AlreadyExists,
                    "EEXIST: simulated publish failure",
                )
            } else {
                real_rename(&from, &to)
            }
        })),
        ..Files::default()
    };
    // If the pointer write fails after repair swapped files in, rollback restores the displaced
    // copy.
    let failing_pointer = Files {
        before_write: Some(Arc::new(|path: PathBuf| {
            if path.ends_with("contents.tmp") {
                no_space()
            } else {
                std::future::ready(Ok(())).boxed()
            }
        })),
        ..Files::default()
    };
    for (files, message) in [
        (
            failing_publish,
            "Could not replace the damaged Antigravity runtime. The previous files were restored. Try again.",
        ),
        (
            failing_pointer,
            "Could not activate the repaired Antigravity runtime. The previous files were restored. Try again.",
        ),
    ] {
        let failing = h.restarted(Input { files, ..native() }).await;
        let state = failing.install().await;
        assert_eq!(state.phase, ProviderInstallPhase::Failed);
        assert_eq!(state.message.as_deref(), Some(message));
        // The damaged directory was rolled back instead of being left missing.
        assert_eq!(read(&installed.executable_path), damaged);
    }
}

// AntigravityInstallation.test.ts:1394, lines 1472 to 1502
#[cfg(unix)]
#[tokio::test]
async fn rejects_a_linked_executable_and_repairs_an_unreadable_record() {
    let (h, installed, _) = installed_and_damaged().await;
    let executable_path = Path::new(&installed.executable_path);
    let outside_target = h.base_dir.join("outside-target");
    write_executable(&outside_target, SERVER_CONTENTS);
    std::fs::remove_file(executable_path).unwrap();
    std::os::unix::fs::symlink(&outside_target, executable_path).unwrap();
    let linked = h.restarted(native()).await;
    assert_eq!(linked.state().phase, ProviderInstallPhase::Failed);
    assert_eq!(failed_operation(linked.resolve().await), "resolve");
    assert_eq!(mode_of(&outside_target), 0o755);

    if is_root(&h.base_dir) {
        eprintln!("SKIPPED: root reads every record");
        return;
    }
    // An unreadable completion record is repairable on reinstall.
    std::fs::remove_file(executable_path).unwrap();
    write_executable(executable_path, SERVER_CONTENTS);
    set_mode(&directory_of(&installed).join(RELEASE_RECORD), 0o000);
    let unreadable = h.restarted(native()).await;
    assert_eq!(unreadable.state().phase, ProviderInstallPhase::Failed);
    unreadable.installs("1.5.7").await;
}

// AntigravityInstallation.test.ts:1394, lines 1504 to 1520
#[tokio::test]
async fn replaces_a_file_in_the_place_of_the_release_directory() {
    let (h, installed, _) = installed_and_damaged().await;
    let release_directory = directory_of(&installed);
    std::fs::remove_dir_all(&release_directory).unwrap();
    std::fs::write(&release_directory, "not a directory").unwrap();
    assert_eq!(failed_operation(h.resolve().await), "resolve");
    let repaired = h.restarted(native()).await;
    repaired.installs("1.5.7").await;
    assert_eq!(read(&installed.executable_path), SERVER_CONTENTS);
}

// AntigravityInstallation.test.ts:1394, lines 1522 to 1617
#[tokio::test]
async fn a_second_server_waits_for_a_repair_instead_of_missing_the_displaced_binary() {
    let (h, installed, _) = installed_and_damaged().await;
    let release_directory = directory_of(&installed);
    #[cfg(unix)]
    let external_link = {
        let link = h.base_dir.join("external-agy-link");
        std::os::unix::fs::symlink(&installed.executable_path, &link).unwrap();
        // Even when the release is broken, remove() expands `~` and blocks deletion of a protected
        // symlink. The home directory of the harness is its base directory.
        let protected = ["~/external-agy-link".to_owned()];
        assert_eq!(
            failed_operation(h.installation.remove(&protected).await),
            "remove"
        );
        link
    };
    let displaced = Barrier::default();
    let paused_repair = h
        .restarted(Input {
            files: Files {
                rename: Some({
                    let (displaced, release_directory) =
                        (displaced.clone(), release_directory.clone());
                    Arc::new(move |(from, to): (PathBuf, PathBuf)| {
                        let renamed = real_rename(&from, &to);
                        if from != release_directory || !to.ends_with("displaced") {
                            return renamed;
                        }
                        let paused = displaced.pass();
                        async move {
                            paused.await;
                            renamed.await
                        }
                        .boxed()
                    })
                }),
                ..Files::default()
            },
            ..native()
        })
        .await;
    let managed_directory = paused_repair.installation.managed_directory.clone();
    let resolves = Arc::new(watch::Sender::new(0));
    let second_server = h
        .restarted(Input {
            files: Files {
                on_exists: Some({
                    let (resolves, managed_directory) =
                        (Arc::clone(&resolves), managed_directory.clone());
                    Arc::new(move |path: &Path| {
                        if path == managed_directory {
                            resolves.send_modify(|resolves| *resolves += 1);
                        }
                    })
                }),
                ..Files::default()
            },
            ..native()
        })
        .await;
    paused_repair.installation.start().await.unwrap();
    within(displaced.entered.wait()).await;
    assert!(!release_directory.exists());
    resolves.send_replace(0);
    let expected = AntigravityExecutable {
        executable_path: installed.executable_path.clone(),
        source: AntigravitySource::Override,
        version: Some("1.5.7".to_owned()),
        managed_version_directory: installed.managed_version_directory.clone(),
    };
    let mut waiting = Vec::new();
    #[cfg(unix)]
    {
        let installation = Arc::clone(&second_server.installation);
        waiting.push(tokio::spawn(async move {
            let link = external_link.to_string_lossy().into_owned();
            installation.resolve(Some(&link), None).await
        }));
    }
    let installation = Arc::clone(&second_server.installation);
    let executable_path = installed.executable_path.clone();
    waiting.push(tokio::spawn(async move {
        let lease = installation.acquire(Some(&executable_path), None).await;
        lease.map(|lease| lease.executable.clone())
    }));
    let count = waiting.len();
    within(resolves.subscribe().wait_for(|resolves| *resolves >= count))
        .await
        .unwrap();
    let mut lock_folder = managed_directory.into_os_string();
    lock_folder.push(".lock");
    assert!(Path::new(&lock_folder).exists());
    assert!(!release_directory.exists());
    assert!(waiting.iter().all(|resolve| !resolve.is_finished()));
    displaced.release.succeed();
    let state = paused_repair.finished().await;
    assert_eq!(state.phase, ProviderInstallPhase::Succeeded);
    for resolve in waiting {
        assert_eq!(within(resolve).await.unwrap().unwrap(), expected);
    }
    assert_eq!(read(&installed.executable_path), SERVER_CONTENTS);
}

// AntigravityInstallation.test.ts:1394, from line 1619
#[cfg(unix)]
#[tokio::test]
async fn never_follows_a_linked_managed_folder() {
    use std::os::unix::fs::symlink;

    let h = harness(native()).await;
    h.installs("1.5.7").await;
    let release_directory = directory_of(&h.resolve().await.unwrap());
    let release_id = release_directory.file_name().unwrap().to_str().unwrap();
    let versions = &h.installation.versions_directory;
    let managed_directory = &h.installation.managed_directory;
    if is_root(&h.base_dir) {
        eprintln!("SKIPPED: root writes to every folder");
        return;
    }
    // A valid external CLI override resolves even when the managed directory's parent is
    // read-only.
    let external_cli = h.base_dir.join("agy");
    write_executable(&external_cli, "external cli");
    let managed_parent = managed_directory.parent().unwrap();
    set_mode(managed_parent, 0o500);
    let selected = h.resolve_path(&external_cli).await;
    set_mode(managed_parent, 0o700);
    let selected = selected.unwrap();
    assert_eq!(Path::new(&selected.executable_path), external_cli);
    assert_eq!(selected.source, AntigravitySource::Override);
    assert_eq!(selected.managed_version_directory, None);

    // A symlinked versions/ root is rejected on startup without chmodding outside targets, and a
    // dangling managed directory symlink can still be removed.
    let outside = h.base_dir.join("outside");
    let name = executable_name(HOST_PLATFORM);
    write_release(&outside, release_id, "1.5.7", name, false);
    let outside_versions = outside.join("versions");
    let outside_binary = outside_versions.join(release_id).join(name);
    set_mode(&release_directory, 0o700);
    std::fs::remove_dir_all(versions).unwrap();
    symlink(&outside_versions, versions).unwrap();

    let linked_root = h.restarted(native()).await;
    assert_eq!(linked_root.state().phase, ProviderInstallPhase::Failed);
    assert_eq!(mode_of(&outside_binary), 0o755);
    linked_root.installation.remove(&[]).await.unwrap();
    assert!(!managed_directory.exists());
    assert_eq!(read(&outside_binary), SERVER_CONTENTS);

    symlink(h.base_dir.join("nonexistent-target"), managed_directory).unwrap();
    let dangling = h.restarted(native()).await;
    assert!(dangling.state().can_remove);
    dangling.installation.remove(&[]).await.unwrap();
    assert!(!is_symlink(managed_directory));
}

#[tokio::test]
async fn asks_for_free_space_before_downloading() {
    let required = 1280 * 1024 * 1024;
    let h = harness(Input {
        free_bytes: Some(required - 1),
        previous: true,
        ..Input::default()
    })
    .await;
    let state = h.install().await;
    assert_eq!(state.phase, ProviderInstallPhase::Failed);
    assert_eq!(
        state.message.as_deref(),
        Some("Antigravity needs at least 1280 MiB of free space to install.")
    );
    assert!(lock(&h.requests).is_empty());
    h.expect_previous_release().await;
    let enough = h
        .restarted(Input {
            free_bytes: Some(required),
            ..Input::default()
        })
        .await;
    enough.installs(ASSET_VERSION).await;
}

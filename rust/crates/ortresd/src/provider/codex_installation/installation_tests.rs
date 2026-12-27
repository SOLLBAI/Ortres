//! `apps/server/src/provider/CodexInstallation.test.ts`, on this host's platform.
//!
//! The local Codex is a text file that [`Spawner`] interprets, so no test runs a real Codex. The
//! packages are packed and unpacked with the host's `tar`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use futures::future::{BoxFuture, FutureExt};
use futures::stream::{self, BoxStream, StreamExt};
use ortres_shared::cli_release::cli_archive_tar_command;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::Notify;

use super::super::super::model_manifest::{BUNDLED_MODEL_MANIFEST, ModelManifestData};
use super::super::super::provider_compatibility::{ProviderCompatibilityPolicy, RangeEntry};
use super::super::{
    CodexExecutable, CodexReleaseAsset, HttpClientError, HttpClientResponse, InstallTimeouts,
    ValidateCodex,
};
use super::*;
use crate::process_runner::{ChildProcessHandle, ChildProcessSpawner};

const PLATFORM: &str = if cfg!(windows) { "win32" } else { "darwin" };
const EXE: &str = if cfg!(windows) { ".exe" } else { "" };
const VERSION: &str = "0.156.1";
const UPSTREAM_VERSION: &str = "0.163.0";
const TARGET: &str = "aarch64-apple-darwin";
const PACKAGE_URL: &str = "https://github.com/openai/codex/releases/download/test/package.tar.gz";
const LATEST_URL: &str = "https://registry.npmjs.org/@openai/codex/latest";

static PINNED: LazyLock<Vec<u8>> = LazyLock::new(|| pack(VERSION));
static UPSTREAM: LazyLock<Vec<u8>> = LazyLock::new(|| pack(UPSTREAM_VERSION));

fn environment(path: &str) -> HashMap<String, String> {
    HashMap::from([
        ("PATH".to_owned(), path.to_owned()),
        ("SystemRoot".to_owned(), r"C:\Windows".to_owned()),
    ])
}

fn write_executable(file: &Path, content: &str) {
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, content).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

fn write_package(directory: &Path, version: &str, target: &str, exe: &str) {
    for (name, content) in [
        ("bin/codex", "codex"),
        ("bin/codex-code-mode-host", "host"),
        ("codex-path/rg", "rg"),
    ] {
        write_executable(&directory.join(format!("{name}{exe}")), content);
    }
    let manifest = json!({
        "layoutVersion": 1,
        "version": version,
        "target": target,
        "entrypoint": format!("bin/codex{exe}"),
    });
    std::fs::write(directory.join("codex-package.json"), manifest.to_string()).unwrap();
}

fn pack(version: &str) -> Vec<u8> {
    let temp = tempfile::tempdir().unwrap();
    let package = temp.path().join("package");
    write_package(&package, version, TARGET, EXE);
    let archive = temp.path().join("package.tar.gz");
    let status = std::process::Command::new(cli_archive_tar_command(PLATFORM, &environment("")))
        // macOS tar would add `._` entries.
        .env("COPYFILE_DISABLE", "1")
        .arg("-czf")
        .arg(&archive)
        .arg("-C")
        .arg(&package)
        .args(["bin", "codex-path", "codex-package.json"])
        .status()
        .unwrap();
    assert!(status.success());
    std::fs::read(archive).unwrap()
}

fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn asset() -> CodexReleaseAsset {
    CodexReleaseAsset {
        version: VERSION.to_owned(),
        target: TARGET.to_owned(),
        url: PACKAGE_URL.to_owned(),
        sha256: sha256(&PINNED),
        archive_bytes: Some(PINNED.len() as u64),
    }
}

struct Exited {
    stdout: Vec<u8>,
    exit_code: i32,
}

impl ChildProcessHandle for Exited {
    fn stdout(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
        stream::iter([Ok(self.stdout.clone())]).boxed()
    }

    fn stderr(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
        stream::empty().boxed()
    }

    fn write_stdin(&self, _: Vec<u8>) -> BoxFuture<'static, Result<(), Value>> {
        futures::future::ready(Ok(())).boxed()
    }

    fn exit_code(&self) -> BoxFuture<'static, Result<i32, Value>> {
        futures::future::ready(Ok(self.exit_code)).boxed()
    }
}

/// Runs `tar`, and interprets every other command as a [`script`].
struct Spawner;

impl ChildProcessSpawner for Spawner {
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
        let exited = if command == cli_archive_tar_command(PLATFORM, &environment("")) {
            let output = std::process::Command::new(command)
                .args(args)
                .output()
                .unwrap();
            Exited {
                stdout: output.stdout,
                exit_code: output.status.code().unwrap(),
            }
        } else {
            let (stdout, exit_code) = run_script(Path::new(&command), &args);
            Exited {
                stdout: stdout.into_bytes(),
                exit_code,
            }
        };
        let child: Arc<dyn ChildProcessHandle> = Arc::new(exited);
        futures::future::ready(Ok(child)).boxed()
    }
}

/// A fake Codex: `key=value` lines after its first line.
fn script(first_line: &str, fields: &[(&str, &str)]) -> String {
    let fields = fields.iter().map(|(key, value)| format!("{key}={value}\n"));
    format!("{first_line}\n{}", fields.collect::<String>())
}

fn run_script(command: &Path, args: &[String]) -> (String, i32) {
    let text = std::fs::read_to_string(command).unwrap();
    let field = |key: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
    };
    if field("invoked-as").is_some_and(|name| command.file_name().unwrap() != name) {
        return (String::new(), 1);
    }
    if let Some(payload) = field("exec") {
        return run_script(Path::new(payload), args);
    }
    if let Some(log) = field("log") {
        let previous = std::fs::read_to_string(log).unwrap_or_default();
        std::fs::write(log, format!("{previous}{}\n", args.join(" "))).unwrap();
    }
    match (args[0].as_str(), field("version")) {
        ("--version", Some(version)) => (format!("codex-cli {version}\n"), 0),
        ("app-server", _) if field("app-server-fails").is_none() => (String::new(), 0),
        _ => (String::new(), 1),
    }
}

type Body = Arc<dyn Fn() -> BoxStream<'static, Result<Vec<u8>, HttpClientError>> + Send + Sync>;
type Manifest = Arc<Mutex<Arc<ModelManifestData>>>;

#[derive(Default)]
struct Input {
    base_dir: Option<PathBuf>,
    release_asset: Option<Option<CodexReleaseAsset>>,
    validate: Option<ValidateCodex>,
    timeouts: InstallTimeouts,
    manifest: Option<Manifest>,
    body: Option<Body>,
    download_status: Option<u16>,
    /// Fields of the local Codex's script.
    local: Option<Vec<(&'static str, &'static str)>>,
    platform: Option<&'static str>,
    /// Serves OpenAI's newest release with this published checksum.
    upstream_checksum: Option<String>,
}

struct Harness {
    installation: Arc<CodexInstallation>,
    base_dir: PathBuf,
    local_binary_path: PathBuf,
    downloads: Arc<AtomicUsize>,
    _temp: tempfile::TempDir,
}

fn upstream_release_url() -> String {
    format!("https://github.com/openai/codex/releases/download/rust-v{UPSTREAM_VERSION}")
}

fn upstream_response(url: &str, checksum: &str) -> Option<Vec<u8>> {
    let release = upstream_release_url();
    if url == LATEST_URL {
        Some(json!({ "version": UPSTREAM_VERSION }).to_string().into())
    } else if url == format!("{release}/codex-package_SHA256SUMS") {
        let other = "0".repeat(64);
        let sums = format!(
            "{other}  codex-package-x86_64-apple-darwin.tar.gz\n{checksum}  codex-package-{TARGET}.tar.gz\n"
        );
        Some(sums.into_bytes())
    } else {
        (url == format!("{release}/codex-package-{TARGET}.tar.gz")).then(|| UPSTREAM.clone())
    }
}

/// Windows tells a launcher from a native binary by the file next to it.
fn write_launcher(file: &Path, content: &str) {
    write_executable(file, content);
    if cfg!(windows) {
        std::fs::write(file.with_extension("shim"), "path = codex").unwrap();
    }
}

fn shared_manifest() -> Manifest {
    let bundled = BUNDLED_MODEL_MANIFEST.as_ref().unwrap().clone();
    Arc::new(Mutex::new(Arc::new(bundled)))
}

fn set_ranges(manifest: &Manifest, ranges: &[(&str, &str)]) {
    let ranges = ranges.iter().map(|(range, status)| RangeEntry {
        range: (*range).to_owned(),
        status: (*status).to_owned(),
    });
    let mut next = (**lock(manifest)).clone();
    next.compatibility = Some(vec![ProviderCompatibilityPolicy {
        driver: "codex".to_owned(),
        t3_code_range: ">=0.0.42".to_owned(),
        version_pattern: None,
        recommended_range: None,
        recommended_version: None,
        ranges: ranges.collect(),
    }]);
    *lock(manifest) = Arc::new(next);
}

fn withdraw_upstream(manifest: &Manifest) {
    set_ranges(
        manifest,
        &[
            (">=0.160.0", "unsupported"),
            (">=0.156.0 <0.160.0", "supported"),
        ],
    );
}

async fn harness(input: Input) -> Harness {
    let temp = tempfile::tempdir().unwrap();
    let base_dir = input.base_dir.unwrap_or_else(|| temp.path().to_owned());
    let local_directory = base_dir.join("local");
    // Command lookup spells a Windows extension in capitals.
    let local_binary_path = local_directory.join(format!("codex{}", EXE.to_uppercase()));
    let path = match &input.local {
        // A restarted harness on the same base directory keeps the existing binary, and with it its
        // fingerprint.
        Some(fields) => {
            if !local_binary_path.exists() {
                let log = base_dir.join("local-probes.txt");
                let mut fields: Vec<(&str, &str)> = fields.clone();
                let log = log.to_string_lossy();
                fields.push(("log", &log));
                write_launcher(&local_binary_path, &script("#!/bin/sh", &fields));
            }
            local_directory.to_string_lossy().into_owned()
        }
        None => String::new(),
    };
    let downloads = Arc::new(AtomicUsize::new(0));
    let manifest = input.manifest.unwrap_or_else(shared_manifest);
    let services = CodexInstallationServices {
        manifest_current: Arc::new(move || lock(&manifest).clone()),
        http: {
            let downloads = downloads.clone();
            let (body, status) = (input.body, input.download_status.unwrap_or(200));
            let checksum = input.upstream_checksum;
            Arc::new(move |url| {
                downloads.fetch_add(1, Ordering::SeqCst);
                let served = checksum
                    .as_ref()
                    .and_then(|checksum| upstream_response(&url, checksum));
                let response = match (served, &body) {
                    (Some(served), _) => HttpClientResponse {
                        status: 200,
                        body: stream::iter([Ok(served)]).boxed(),
                    },
                    (None, Some(body)) => HttpClientResponse {
                        status,
                        body: body(),
                    },
                    (None, None) => HttpClientResponse {
                        status,
                        body: stream::iter([Ok(PINNED.clone())]).boxed(),
                    },
                };
                futures::future::ready(Ok(response)).boxed()
            })
        },
        spawner: Arc::new(Spawner),
        platform: input.platform.unwrap_or(PLATFORM).to_owned(),
        arch: "arm64".to_owned(),
        environment: environment(&path),
        now: Arc::new(|| {
            let now = std::time::SystemTime::now().duration_since(UNIX_EPOCH);
            i64::try_from(now.unwrap().as_millis()).unwrap()
        }),
    };
    let options = CodexInstallationOptions {
        base_dir: base_dir.clone(),
        hold: None,
        release_asset: Some(input.release_asset.unwrap_or_else(|| Some(asset()))),
        validate: Some(
            input
                .validate
                .unwrap_or_else(|| Arc::new(|_, _| futures::future::ready(Ok(())).boxed())),
        ),
        timeouts: input.timeouts,
    };
    Harness {
        installation: make_codex_installation(options, services).await,
        base_dir,
        local_binary_path,
        downloads,
        _temp: temp,
    }
}

async fn local_harness(version: &'static str) -> Harness {
    harness(Input {
        local: Some(vec![("version", version)]),
        ..Input::default()
    })
    .await
}

impl Harness {
    async fn terminal_state(&self) -> ProviderInstallState {
        self.installation
            .changes()
            .wait_for(|state| {
                matches!(
                    state.phase,
                    ProviderInstallPhase::Succeeded
                        | ProviderInstallPhase::Failed
                        | ProviderInstallPhase::Cancelled
                )
            })
            .await
            .unwrap()
            .clone()
    }

    async fn run(&self) -> ProviderInstallState {
        self.installation.start().await.unwrap();
        self.terminal_state().await
    }

    async fn succeed(&self) -> ProviderInstallState {
        let state = self.run().await;
        assert_eq!(state.phase, ProviderInstallPhase::Succeeded, "{state:?}");
        state
    }

    async fn resolve(&self) -> CodexExecutable {
        self.installation.resolve().await.unwrap()
    }

    fn downloads(&self) -> usize {
        self.downloads.load(Ordering::SeqCst)
    }

    fn probes(&self) -> Vec<String> {
        std::fs::read_to_string(self.base_dir.join("local-probes.txt"))
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn managed_entries(&self) -> Vec<String> {
        std::fs::read_dir(&self.installation.managed_directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect()
    }

    /// Turns the installed release into an older one.
    async fn age(&self, version: &str) {
        let executable = self.resolve().await;
        let old = self.installation.managed_directory.join(version);
        std::fs::rename(executable.managed_version_directory.unwrap(), &old).unwrap();
        for name in ["codex-package.json", ".install-complete.json"] {
            let file = old.join(name);
            let text = std::fs::read_to_string(&file).unwrap();
            std::fs::write(&file, text.replace(VERSION, version)).unwrap();
        }
        let pointer = json!({ "version": version }).to_string();
        std::fs::write(&self.installation.active_path, pointer).unwrap();
    }

    async fn restarted(&self) -> Harness {
        harness(Input {
            base_dir: Some(self.base_dir.clone()),
            ..Input::default()
        })
        .await
    }
}

fn source(state: &ProviderInstallState) -> Option<CodexSource> {
    state.source.flatten()
}

#[tokio::test]
async fn reuses_installed_codex_without_downloading_or_taking_ownership_of_it() {
    for version in ["0.156.0", "0.156.1", "0.156.2", "0.157.0"] {
        let h = local_harness(version).await;
        let local_path = h.local_binary_path.to_string_lossy().into_owned();
        let state = h.installation.start().await.unwrap();
        assert_eq!(source(&state), Some(CodexSource::Local));
        assert_eq!(state.phase, ProviderInstallPhase::Succeeded);
        assert_eq!(state.installed_version.as_deref(), Some(version));
        assert_eq!(state.executable_path, Some(Some(local_path.clone())));
        assert!(!state.can_remove);
        assert_eq!(
            h.resolve().await,
            CodexExecutable {
                executable_path: local_path,
                source: CodexSource::Local,
                version: version.to_owned(),
                managed_version_directory: None,
            }
        );
        drop(h.installation.acquire().await.unwrap());
        assert_eq!(h.downloads(), 0);
        assert!(!h.installation.managed_directory.exists());
        assert_eq!(h.probes(), ["--version", "app-server --help"]);
        h.installation.remove(&[]).await.unwrap();
        assert!(h.local_binary_path.exists());
        assert_eq!(source(&h.installation.state()), Some(CodexSource::Local));
    }
}

#[tokio::test]
async fn downloads_the_pinned_release_when_the_local_cli_is_unsupported_or_broken() {
    for local in [
        vec![("version", "0.128.9")],
        vec![("version", "0.145.0")],
        vec![("version", "0.155.1")],
        vec![("version", "0.155.9")],
        vec![("version", "0.156.1-alpha.1")],
        vec![("version", "unknown")],
        vec![("version", "0.156.1"), ("app-server-fails", "1")],
        // `--version` fails.
        vec![],
    ] {
        let h = harness(Input {
            local: Some(local),
            ..Input::default()
        })
        .await;
        assert_eq!(h.installation.state().installed_version, None);
        let installed = h.succeed().await;
        let executable = h.resolve().await;
        assert_eq!(executable.source, CodexSource::Managed);
        assert_eq!(
            installed.executable_path,
            Some(Some(executable.executable_path))
        );
        assert_eq!(h.downloads(), 1);
        assert!(h.local_binary_path.exists());
    }
}

#[tokio::test]
async fn re_probes_a_launched_codex_after_a_restart_only_when_its_payload_can_change() {
    for (layout, persists) in [
        ("npm bin symlink", true),
        ("npm shim", true),
        ("wrapper script", false),
    ] {
        // Creating a link needs a privilege on Windows, where npm installs a shim instead.
        if cfg!(windows) && layout == "npm bin symlink" {
            continue;
        }
        let temp = tempfile::tempdir().unwrap();
        let base_dir = temp.path();
        let local = base_dir.join("local");
        let package = if layout == "npm shim" {
            local.join("node_modules/@openai/codex")
        } else {
            base_dir.join("npm/lib/node_modules/@openai/codex")
        };
        let payload = if layout == "wrapper script" {
            base_dir.join("payload")
        } else {
            package.join("bin").join("codex.js")
        };
        let log = base_dir.join("local-probes.txt");
        let install = |version: &str| {
            if layout != "wrapper script" {
                std::fs::create_dir_all(&package).unwrap();
                let manifest = json!({ "name": "@openai/codex", "version": version });
                std::fs::write(package.join("package.json"), manifest.to_string()).unwrap();
            }
            let fields = [("log", &*log.to_string_lossy()), ("version", version)];
            write_executable(&payload, &script("#!/bin/sh", &fields));
        };
        install("0.156.1");
        std::fs::create_dir_all(&local).unwrap();
        let binary = local.join(format!("codex{EXE}"));
        if layout == "npm bin symlink" {
            #[cfg(unix)]
            std::os::unix::fs::symlink(&payload, &binary).unwrap();
        } else {
            let wrapper = script("#!/bin/sh", &[("exec", &payload.to_string_lossy())]);
            write_launcher(&binary, &wrapper);
        }
        let start = || {
            harness(Input {
                base_dir: Some(base_dir.to_owned()),
                local: Some(vec![("version", "0.156.1")]),
                ..Input::default()
            })
        };
        let first = start().await;
        assert_eq!(first.resolve().await.source, CodexSource::Local, "{layout}");
        let restarted = start().await;
        assert_eq!(restarted.resolve().await.source, CodexSource::Local);
        assert_eq!(
            first.probes().len(),
            if persists { 2 } else { 4 },
            "{layout}"
        );
        install("0.128.9");
        let upgraded = start().await;
        assert_eq!(
            upgraded.installation.state().installed_version,
            None,
            "{layout}"
        );
    }
}

#[tokio::test]
async fn rechecks_compatibility_after_the_local_executable_is_replaced() {
    let h = local_harness("0.156.1").await;
    assert_eq!(h.resolve().await.source, CodexSource::Local);
    std::fs::remove_file(&h.local_binary_path).unwrap();
    write_launcher(
        &h.local_binary_path,
        &script("#!/bin/sh", &[("version", "0.128.9")]),
    );
    h.succeed().await;
    assert_eq!(h.resolve().await.source, CodexSource::Managed);
    assert_eq!(h.downloads(), 1);
}

#[tokio::test]
async fn rechecks_a_cached_local_executable_when_the_shared_manifest_policy_changes() {
    let manifest = shared_manifest();
    let h = harness(Input {
        local: Some(vec![("version", "0.156.0")]),
        manifest: Some(manifest.clone()),
        ..Input::default()
    })
    .await;
    assert_eq!(h.resolve().await.source, CodexSource::Local);
    set_ranges(
        &manifest,
        &[(">=0.156.1", "supported"), ("<0.156.1", "broken")],
    );
    h.succeed().await;
    assert_eq!(h.resolve().await.source, CodexSource::Managed);
    assert_eq!(h.downloads(), 1);
    assert_eq!(h.probes(), ["--version", "app-server --help"]);
}

#[tokio::test]
async fn uses_bundled_codex_compatibility_when_the_remote_manifest_omits_its_policy() {
    let manifest = shared_manifest();
    let mut without_policy = (**lock(&manifest)).clone();
    without_policy.compatibility = Some(Vec::new());
    *lock(&manifest) = Arc::new(without_policy);
    let h = harness(Input {
        local: Some(vec![("version", "0.156.0")]),
        manifest: Some(manifest),
        ..Input::default()
    })
    .await;
    let state = h.installation.start().await.unwrap();
    assert_eq!(source(&state), Some(CodexSource::Local));
    assert_eq!(h.downloads(), 0);
}

/// Creating a link needs a privilege on Windows.
#[cfg(unix)]
#[tokio::test]
async fn preserves_the_invoked_name_of_launcher_symlinks() {
    for (first_line, name) in [
        ("#!/bin/sh", "volta-shim"),
        ("native", "volta-shim"),
        ("native", "mise"),
        ("native", "aqua-proxy"),
    ] {
        let h = local_harness("0.156.1").await;
        let launcher = h.base_dir.join(name);
        if first_line == "native" {
            let payload = h.base_dir.join("codex.js");
            std::fs::rename(&h.local_binary_path, &payload).unwrap();
            let fields = [
                ("invoked-as", "codex"),
                ("exec", &payload.to_string_lossy()),
            ];
            write_executable(&launcher, &script(first_line, &fields));
        } else {
            let fields = [("invoked-as", "codex"), ("version", "0.156.1")];
            write_executable(&launcher, &script(first_line, &fields));
            std::fs::remove_file(&h.local_binary_path).unwrap();
        }
        std::os::unix::fs::symlink(&launcher, &h.local_binary_path).unwrap();
        let state = h.installation.start().await.unwrap();
        assert_eq!(source(&state), Some(CodexSource::Local), "{name}");
        assert_eq!(state.phase, ProviderInstallPhase::Succeeded);
        assert_eq!(
            Path::new(&h.resolve().await.executable_path),
            h.local_binary_path
        );
        assert_eq!(h.downloads(), 0);
        assert!(!h.base_dir.join("caches/codex-local-probe.json").exists());
    }
}

#[tokio::test]
async fn installs_the_complete_verified_package_and_survives_a_restart() {
    let h = harness(Input::default()).await;
    h.succeed().await;
    let executable = h.resolve().await;
    let directory = h.base_dir.join("tools").join("codex").join(VERSION);
    assert_eq!(
        Path::new(&executable.executable_path),
        directory.join("bin").join(format!("codex{EXE}"))
    );
    let read = |name: &str| std::fs::read_to_string(directory.join(format!("{name}{EXE}")));
    assert_eq!(read("bin/codex-code-mode-host").unwrap(), "host");
    assert_eq!(read("codex-path/rg").unwrap(), "rg");
    let restarted = h.restarted().await;
    assert_eq!(restarted.resolve().await.version, VERSION);
}

#[tokio::test]
async fn requires_an_update_before_running_an_older_activated_managed_installation() {
    let first = harness(Input::default()).await;
    first.succeed().await;
    first.age("0.155.1").await;
    // The startup update runs on this same thread, so it cannot finish before this check.
    let restarted = first.restarted().await;
    let error = restarted.installation.resolve().await.unwrap_err();
    assert!(
        error.detail.contains("outside the supported range"),
        "{error}"
    );
    restarted.succeed().await;
    assert_eq!(restarted.resolve().await.version, VERSION);
    assert_eq!(restarted.downloads(), 1);
}

#[tokio::test]
async fn updates_an_older_supported_managed_installation_to_the_pinned_release_on_startup() {
    let first = harness(Input::default()).await;
    first.succeed().await;
    first.age("0.156.0").await;
    let restarted = first.restarted().await;
    assert!(restarted.installation.state().operation_id.is_some());
    let state = restarted.terminal_state().await;
    assert_eq!(state.phase, ProviderInstallPhase::Succeeded);
    assert_eq!(restarted.resolve().await.version, VERSION);
    assert_eq!(restarted.downloads(), 1);
}

#[tokio::test]
async fn rejects_corrupted_downloads_without_publishing_a_runtime() {
    let h = harness(Input {
        release_asset: Some(Some(CodexReleaseAsset {
            sha256: "0".repeat(64),
            ..asset()
        })),
        ..Input::default()
    })
    .await;
    let state = h.run().await;
    assert_eq!(state.phase, ProviderInstallPhase::Failed);
    assert!(state.message.unwrap().contains("SHA-256"));
    assert!(!h.installation.active_path.exists());
    assert!(!h.installation.managed_directory.join(VERSION).exists());
}

#[tokio::test]
async fn reports_a_download_failure_without_blaming_disk_access() {
    let interrupted: Body = Arc::new(|| {
        stream::iter([
            Ok(PINNED[..10].to_vec()),
            Err(HttpClientError::Transport("terminated".to_owned())),
        ])
        .boxed()
    });
    for (input, message) in [
        (
            Input {
                body: Some(interrupted),
                ..Input::default()
            },
            "The Codex download was interrupted. Check your internet connection, then retry installation.",
        ),
        (
            Input {
                download_status: Some(404),
                ..Input::default()
            },
            "The Codex download server returned HTTP 404. Try again later.",
        ),
    ] {
        let h = harness(input).await;
        let state = h.run().await;
        assert_eq!(state.phase, ProviderInstallPhase::Failed);
        assert_eq!(state.message.as_deref(), Some(message));
        assert_eq!(h.downloads(), 1);
        assert_eq!(h.managed_entries(), Vec::<String>::new());
    }
}

#[tokio::test]
async fn preserves_the_filesystem_failure_message_when_it_cannot_create_its_directory() {
    let temp = tempfile::tempdir().unwrap();
    let base_dir = temp.path().join("not-a-directory");
    std::fs::write(&base_dir, "existing file").unwrap();
    let h = harness(Input {
        base_dir: Some(base_dir.clone()),
        ..Input::default()
    })
    .await;
    let state = h.run().await;
    assert_eq!(state.phase, ProviderInstallPhase::Failed);
    assert_eq!(
        state.message.as_deref(),
        Some("Could not install Codex. Check disk space and directory access, then try again.")
    );
    assert_eq!(h.downloads(), 0);
    assert_eq!(std::fs::read_to_string(base_dir).unwrap(), "existing file");
}

#[tokio::test]
async fn reports_a_verification_timeout_and_preserves_the_managed_runtime() {
    for installed_version in ["0.156.0", VERSION] {
        let is_reverify = installed_version == VERSION;
        let temp = tempfile::tempdir().unwrap();
        let managed = temp.path().join("tools").join("codex");
        let target = "aarch64-pc-windows-msvc";
        let checksum = "a".repeat(64);
        for version in [installed_version, VERSION] {
            let directory = managed.join(version);
            write_package(&directory, version, target, ".exe");
            let record = json!({ "version": version, "target": target, "sha256": checksum });
            std::fs::write(directory.join(".install-complete.json"), record.to_string()).unwrap();
        }
        let pointer = json!({ "version": installed_version }).to_string();
        std::fs::write(managed.join("active.json"), &pointer).unwrap();
        let entered = Arc::new(Notify::new());
        let manifest = shared_manifest();
        set_ranges(&manifest, &[(">=0.156.0", "supported")]);
        let h = harness(Input {
            base_dir: Some(temp.path().to_owned()),
            platform: Some("win32"),
            manifest: Some(manifest),
            release_asset: Some((!is_reverify).then(|| CodexReleaseAsset {
                target: target.to_owned(),
                sha256: checksum,
                ..asset()
            })),
            validate: Some({
                let entered = entered.clone();
                Arc::new(move |_, _| {
                    entered.notify_one();
                    futures::future::pending().boxed()
                })
            }),
            timeouts: InstallTimeouts {
                validation: Duration::from_millis(20),
                ..InstallTimeouts::default()
            },
            ..Input::default()
        })
        .await;
        h.installation.start().await.unwrap();
        entered.notified().await;
        let state = h.terminal_state().await;
        assert_eq!(state.phase, ProviderInstallPhase::Failed);
        assert_eq!(state.installed_version.as_deref(), Some(installed_version));
        assert_eq!(
            state.message.as_deref(),
            Some(
                "Codex runtime verification timed out after 90 seconds. Check this environment's server logs for startup errors, then retry installation."
            )
        );
        assert_eq!(
            std::fs::read_to_string(managed.join("active.json")).unwrap(),
            pointer
        );
        assert_eq!(h.resolve().await.version, installed_version);
        assert_eq!(h.downloads(), 0);
    }
}

/// Sends `head`, then tells `stalled` and never ends.
fn stalling(head: Vec<u8>, stalled: Arc<Notify>) -> Body {
    Arc::new(move || {
        let stalled = stalled.clone();
        stream::iter([Ok(head.clone())])
            .chain(stream::once(async move {
                stalled.notify_one();
                futures::future::pending().await
            }))
            .boxed()
    })
}

#[tokio::test]
async fn reports_a_download_timeout_and_cleans_the_staging_directory() {
    let started = Arc::new(Notify::new());
    let h = harness(Input {
        body: Some(stalling(PINNED[..10].to_vec(), started.clone())),
        timeouts: InstallTimeouts {
            download: Duration::from_millis(20),
            ..InstallTimeouts::default()
        },
        ..Input::default()
    })
    .await;
    h.installation.start().await.unwrap();
    started.notified().await;
    let state = h.terminal_state().await;
    assert_eq!(state.phase, ProviderInstallPhase::Failed);
    assert_eq!(
        state.message.as_deref(),
        Some("The Codex download timed out. Retry installation.")
    );
    assert_eq!(h.downloads(), 1);
    assert_eq!(h.managed_entries(), Vec::<String>::new());
}

#[tokio::test]
async fn cancels_an_in_flight_download_and_cleans_the_staging_directory() {
    let downloading = Arc::new(Notify::new());
    let h = harness(Input {
        body: Some(stalling(Vec::new(), downloading.clone())),
        ..Input::default()
    })
    .await;
    let started = h.installation.start().await.unwrap();
    downloading.notified().await;
    let stale = h.installation.cancel("another operation").await;
    assert_eq!(stale.unwrap_err().operation, "cancel");
    let state = h
        .installation
        .cancel(&started.operation_id.unwrap())
        .await
        .unwrap();
    assert_eq!(state.phase, ProviderInstallPhase::Cancelled);
    assert_eq!(h.managed_entries(), Vec::<String>::new());
    assert!(!h.installation.active_path.exists());
    assert!(lock(&h.installation.running).is_none());
}

#[tokio::test]
async fn protects_active_process_leases_and_removes_the_runtime_after_release() {
    let h = harness(Input::default()).await;
    h.succeed().await;
    let lease = h.installation.acquire().await.unwrap();
    let error = h.installation.remove(&[]).await.unwrap_err();
    assert!(error.detail.contains("Stop Codex sessions"), "{error}");
    let binary = lease.executable.executable_path.clone();
    drop(lease);
    let error = h.installation.remove(&[binary]).await.unwrap_err();
    assert!(error.detail.contains("Clear that path"), "{error}");
    h.installation.remove(&[]).await.unwrap();
    assert!(!h.installation.managed_directory.exists());
    let state = h.installation.state();
    assert_eq!(state.installed_version, None);
    assert_eq!(state.executable_path, Some(None));
}

#[tokio::test]
async fn keeps_an_activated_runtime_when_a_later_update_fails_verification() {
    let first = harness(Input::default()).await;
    first.succeed().await;
    let update = harness(Input {
        base_dir: Some(first.base_dir.clone()),
        release_asset: Some(Some(CodexReleaseAsset {
            version: "0.156.2".to_owned(),
            sha256: "0".repeat(64),
            ..asset()
        })),
        ..Input::default()
    })
    .await;
    assert_eq!(
        update.installation.state().executable_path,
        Some(Some(first.resolve().await.executable_path))
    );
    assert_eq!(update.run().await.phase, ProviderInstallPhase::Failed);
    assert_eq!(update.resolve().await.version, VERSION);
}

async fn upstream_harness(manifest: &Manifest) -> Harness {
    harness(Input {
        upstream_checksum: Some(sha256(&UPSTREAM)),
        manifest: Some(manifest.clone()),
        ..Input::default()
    })
    .await
}

fn versions(state: &ProviderInstallState) -> (Option<&str>, Option<&str>) {
    (state.installed_version.as_deref(), state.version.as_deref())
}

#[tokio::test]
async fn updates_a_managed_install_to_openais_newest_release_and_never_downgrades_it() {
    let h = upstream_harness(&shared_manifest()).await;
    h.installation.check_for_update().await;
    // A fresh install still gets the pinned release.
    assert_eq!(h.installation.state().version.as_deref(), Some(VERSION));
    let state = h.succeed().await;
    assert_eq!(versions(&state), (Some(VERSION), Some(UPSTREAM_VERSION)));

    let session = h.installation.acquire().await.unwrap();
    let previous = session
        .executable
        .managed_version_directory
        .clone()
        .unwrap();
    let state = h.succeed().await;
    assert_eq!(
        versions(&state),
        (Some(UPSTREAM_VERSION), Some(UPSTREAM_VERSION))
    );
    assert_eq!(h.resolve().await.version, UPSTREAM_VERSION);
    // The running session keeps its release until the next start prunes it.
    assert!(Path::new(&previous).exists());
    drop(session);

    // Without upstream information the older pin is not offered as a reinstall.
    let restarted = h.restarted().await;
    assert!(!Path::new(&previous).exists());
    assert_eq!(
        versions(&restarted.installation.state()),
        (Some(UPSTREAM_VERSION), Some(UPSTREAM_VERSION))
    );
    let state = restarted.succeed().await;
    assert_eq!(state.installed_version.as_deref(), Some(UPSTREAM_VERSION));
    assert_eq!(restarted.downloads(), 0);
}

#[tokio::test]
async fn keeps_the_managed_install_when_an_update_fails_its_published_checksum() {
    let h = harness(Input {
        upstream_checksum: Some("f".repeat(64)),
        ..Input::default()
    })
    .await;
    h.succeed().await;
    h.installation.check_for_update().await;
    let state = h.run().await;
    assert_eq!(state.phase, ProviderInstallPhase::Failed);
    assert_eq!(state.installed_version.as_deref(), Some(VERSION));
    assert!(state.message.unwrap().contains("SHA-256"));
    assert_eq!(h.resolve().await.version, VERSION);
}

#[tokio::test]
async fn does_not_install_a_cached_update_the_manifest_has_since_withdrawn() {
    let manifest = shared_manifest();
    let h = upstream_harness(&manifest).await;
    h.succeed().await;
    h.installation.check_for_update().await;
    assert_eq!(
        h.installation.state().version.as_deref(),
        Some(UPSTREAM_VERSION)
    );
    withdraw_upstream(&manifest);
    let downloads = h.downloads();
    let state = h.succeed().await;
    assert_eq!(versions(&state), (Some(VERSION), Some(VERSION)));
    assert_eq!(h.downloads(), downloads);
    assert_eq!(h.resolve().await.version, VERSION);
}

#[tokio::test]
async fn returns_a_managed_install_the_manifest_withdraws_to_the_pinned_release() {
    let manifest = shared_manifest();
    let h = upstream_harness(&manifest).await;
    h.installation.check_for_update().await;
    h.succeed().await;
    let state = h.succeed().await;
    assert_eq!(state.installed_version.as_deref(), Some(UPSTREAM_VERSION));

    withdraw_upstream(&manifest);
    h.installation.check_for_update().await;
    assert_eq!(
        versions(&h.installation.state()),
        (Some(UPSTREAM_VERSION), Some(VERSION))
    );
    let state = h.succeed().await;
    assert_eq!(versions(&state), (Some(VERSION), Some(VERSION)));
    assert_eq!(h.resolve().await.version, VERSION);
}

#[tokio::test]
async fn rejects_withdrawal_during_validation() {
    for operation in ["update", "reinstall"] {
        let manifest = shared_manifest();
        let withdraw = Arc::new(Mutex::new(operation == "update"));
        let h = harness(Input {
            upstream_checksum: Some(sha256(&UPSTREAM)),
            manifest: Some(manifest.clone()),
            validate: Some({
                let withdraw = withdraw.clone();
                Arc::new(move |_, version| {
                    if *lock(&withdraw) && version == UPSTREAM_VERSION {
                        withdraw_upstream(&manifest);
                    }
                    futures::future::ready(Ok(())).boxed()
                })
            }),
            ..Input::default()
        })
        .await;
        h.succeed().await;
        h.installation.check_for_update().await;
        if operation == "reinstall" {
            h.succeed().await;
            *lock(&withdraw) = true;
        }
        assert_eq!(h.run().await.phase, ProviderInstallPhase::Failed);
        if operation == "update" {
            assert_eq!(h.resolve().await.version, VERSION);
        } else {
            assert_eq!(h.installation.state().version.as_deref(), Some(VERSION));
            assert!(h.installation.resolve().await.is_err());
        }
    }
}

/// Startup clears only staging directories no download can still be using.
#[tokio::test]
async fn removes_stale_staging_directories_on_startup() {
    let temp = tempfile::tempdir().unwrap();
    let managed = temp.path().join("tools").join("codex");
    for name in [".install-new", ".active-old", "keep"] {
        std::fs::create_dir_all(managed.join(name)).unwrap();
    }
    let options = CodexInstallationOptions {
        base_dir: temp.path().to_owned(),
        ..CodexInstallationOptions::default()
    };
    let h = harness(Input::default()).await;
    let services = |offset_ms: i64| {
        let now = h.installation.services.now.clone();
        CodexInstallationServices {
            now: Arc::new(move || now() + offset_ms),
            ..h.installation.services.clone()
        }
    };
    let current = make_codex_installation(options.clone(), services(0)).await;
    assert!(current.state().can_remove);
    assert!(managed.join(".install-new").exists());
    make_codex_installation(options, services(STAGING_STALE_AFTER_MS + 60_000)).await;
    assert!(!managed.join(".install-new").exists());
    assert!(!managed.join(".active-old").exists());
    assert!(managed.join("keep").exists());
}

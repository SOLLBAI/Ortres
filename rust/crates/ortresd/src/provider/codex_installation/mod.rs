#![allow(dead_code)]
//! Port of `apps/server/src/provider/CodexInstallation.ts` lines 1–458: the shared types, the
//! managed release records, the update check and leases. Resolving the local Codex, installing,
//! starting, cancelling and removing are parts 2 and 3.

pub mod fiber;
mod header;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use ortres_provider::outbound_client::trusting;
use ortres_shared::cli_release::parse_checksums;
use ortres_shared::shell::{
    CommandResolutionCache, SpawnExecutableResolution,
    resolve_command_path::{SpawnCommandHost, SpawnCommandOptions, resolve_spawn_command_on},
};
use regex::Regex;
use serde::de::{DeserializeOwned, Error as _};
use serde::{Deserialize, Deserializer, Serialize};
use tokio::sync::watch;

use super::managed_release::{VersionedRelease, select_managed_release};
use super::model_manifest::{ModelManifestData, provider_compatibility};
use super::provider_compatibility::CompatibilityAdvisory;
use super::runtime_hold::{HeldRuntime, RuntimeHold};
use crate::process_runner::ChildProcessSpawner;

pub(crate) const DRIVER: &str = "codex";
pub(crate) const STAGING_STALE_AFTER_MS: i64 = 24 * 60 * 60_000;
const UPDATE_CHECK_INTERVAL_MS: i64 = 60 * 60_000;
const UPDATE_CHECK_TIMEOUT: Duration = Duration::from_secs(20);
const UPSTREAM_LATEST_URL: &str = "https://registry.npmjs.org/@openai/codex/latest";
const UPSTREAM_RELEASES_URL: &str = "https://github.com/openai/codex/releases/download";
/// An upstream release has no recorded size; current packages are about 160 MB.
pub(crate) const UPSTREAM_MAX_ARCHIVE_BYTES: u64 = 1024 * 1024 * 1024;

/// The timeout `ChildProcess.make` gives a child to end before it is killed.
const FORCE_KILL_AFTER_MS: u64 = 1_000;

static VERSION_PATTERN: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^[0-9]+\.[0-9]+\.[0-9]+(?:-[a-zA-Z0-9.-]+)?$").ok());

/// `decodeVersion`.
pub(crate) fn decode_version(version: &str) -> anyhow::Result<String> {
    let valid = VERSION_PATTERN
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(version));
    anyhow::ensure!(valid, "expected a release version");
    Ok(version.to_owned())
}

/// `Version`.
fn version<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let version = String::deserialize(deserializer)?;
    decode_version(&version).map_err(D::Error::custom)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ActiveRelease {
    #[serde(deserialize_with = "version")]
    pub(crate) version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct InstalledRelease {
    #[serde(deserialize_with = "version")]
    pub(crate) version: String,
    pub(crate) target: String,
    pub(crate) sha256: String,
}

fn layout_version<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u8, D::Error> {
    match u8::deserialize(deserializer)? {
        1 => Ok(1),
        other => Err(D::Error::custom(format!("unknown layout version {other}"))),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PackageManifest {
    #[serde(deserialize_with = "layout_version")]
    pub(crate) layout_version: u8,
    #[serde(deserialize_with = "version")]
    pub(crate) version: String,
    pub(crate) target: String,
    pub(crate) entrypoint: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LocalProbe {
    pub(crate) executable_path: String,
    pub(crate) fingerprint: String,
    #[serde(deserialize_with = "version")]
    pub(crate) version: String,
}

pub(crate) fn decode_local_probe(text: &str) -> serde_json::Result<LocalProbe> {
    serde_json::from_str(text)
}

pub(crate) fn encode_local_probe(probe: &LocalProbe) -> serde_json::Result<String> {
    serde_json::to_string(probe)
}

/// `decodeNpmCodexPackage`: the version of npm's `@openai/codex` package, and of no other.
pub(crate) fn decode_npm_codex_package(text: &str) -> anyhow::Result<String> {
    #[derive(Deserialize)]
    struct NpmPackage {
        name: String,
        version: String,
    }
    let package: NpmPackage = serde_json::from_str(text)?;
    anyhow::ensure!(package.name == "@openai/codex", "expected @openai/codex");
    Ok(package.version)
}

/// `decodeNpmLatest`.
fn decode_npm_latest(body: &[u8]) -> serde_json::Result<String> {
    Ok(serde_json::from_slice::<ActiveRelease>(body)?.version)
}

pub(crate) fn encode_record(record: &InstalledRelease) -> serde_json::Result<String> {
    serde_json::to_string(record)
}

pub(crate) fn encode_active(active: &ActiveRelease) -> serde_json::Result<String> {
    serde_json::to_string(active)
}

/// `CodexReleaseAsset`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexReleaseAsset {
    pub version: String,
    pub target: String,
    pub url: String,
    pub sha256: String,
    /// `None` for an upstream release, whose package checksum is published without a size.
    pub archive_bytes: Option<u64>,
}

impl VersionedRelease for CodexReleaseAsset {
    fn version(&self) -> &str {
        &self.version
    }
}

struct PinnedRelease {
    platform: &'static str,
    arch: &'static str,
    version: &'static str,
    target: &'static str,
    url: &'static str,
    sha256: &'static str,
    archive_bytes: u64,
}

const RELEASES: [PinnedRelease; 6] = [
    PinnedRelease {
        platform: "darwin",
        arch: "arm64",
        version: "0.166.0",
        target: "aarch64-apple-darwin",
        url: "https://github.com/openai/codex/releases/download/rust-v0.166.0/codex-package-aarch64-apple-darwin.tar.gz",
        sha256: "55a440cb579f970abe7c79ab181e54b0ea4c419be99f333bbd868eebac9c21f0",
        archive_bytes: 165_951_869,
    },
    PinnedRelease {
        platform: "darwin",
        arch: "x64",
        version: "0.166.0",
        target: "x86_64-apple-darwin",
        url: "https://github.com/openai/codex/releases/download/rust-v0.166.0/codex-package-x86_64-apple-darwin.tar.gz",
        sha256: "1cb65690230be5982c654ba2655e3a3b594dce9c55b780e78bfdfeff829d7ad9",
        archive_bytes: 180_076_524,
    },
    PinnedRelease {
        platform: "linux",
        arch: "arm64",
        version: "0.166.0",
        target: "aarch64-unknown-linux-musl",
        url: "https://github.com/openai/codex/releases/download/rust-v0.166.0/codex-package-aarch64-unknown-linux-musl.tar.gz",
        sha256: "7821b77dda2e6283fb1f63f3165177a271da8833e857cf673c6ca1c9db3bfcc6",
        archive_bytes: 187_370_368,
    },
    PinnedRelease {
        platform: "linux",
        arch: "x64",
        version: "0.166.0",
        target: "x86_64-unknown-linux-musl",
        url: "https://github.com/openai/codex/releases/download/rust-v0.166.0/codex-package-x86_64-unknown-linux-musl.tar.gz",
        sha256: "1d44b28bc4ac9937d7d3532264baa68a507ce364956a0d4ebb856f331cdee254",
        archive_bytes: 199_694_962,
    },
    PinnedRelease {
        platform: "win32",
        arch: "arm64",
        version: "0.166.0",
        target: "aarch64-pc-windows-msvc",
        url: "https://github.com/openai/codex/releases/download/rust-v0.166.0/codex-package-aarch64-pc-windows-msvc.tar.gz",
        sha256: "9383152a72f97bb5dd148493c8214e4fed38d805aa2c3297cb3739f7f130becf",
        archive_bytes: 187_024_318,
    },
    PinnedRelease {
        platform: "win32",
        arch: "x64",
        version: "0.166.0",
        target: "x86_64-pc-windows-msvc",
        url: "https://github.com/openai/codex/releases/download/rust-v0.166.0/codex-package-x86_64-pc-windows-msvc.tar.gz",
        sha256: "d559bb88e74d471265857b93b7f19bc250dae527673b9191b33534478093f6bc",
        archive_bytes: 202_589_789,
    },
];

fn resolve_codex_release_asset(platform: &str, arch: &str) -> Option<CodexReleaseAsset> {
    RELEASES
        .iter()
        .find(|release| release.platform == platform && release.arch == arch)
        .map(|release| CodexReleaseAsset {
            version: release.version.to_owned(),
            target: release.target.to_owned(),
            url: release.url.to_owned(),
            sha256: release.sha256.to_owned(),
            archive_bytes: Some(release.archive_bytes),
        })
}

/// `CodexInstallationError`. Its message is the detail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexInstallationError {
    pub operation: String,
    pub detail: String,
    pub cause: Option<String>,
}

impl std::fmt::Display for CodexInstallationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.detail)
    }
}

impl std::error::Error for CodexInstallationError {}

pub(crate) fn installation_error(
    operation: &str,
    detail: impl Into<String>,
) -> CodexInstallationError {
    CodexInstallationError {
        operation: operation.to_owned(),
        detail: detail.into(),
        cause: None,
    }
}

/// `wrapFailure`, with `isInstallationError` as the downcast.
pub(crate) fn wrap_failure(
    operation: &'static str,
    detail: &'static str,
) -> impl Fn(anyhow::Error) -> CodexInstallationError {
    move |failure| {
        failure
            .downcast::<CodexInstallationError>()
            .unwrap_or_else(|cause| CodexInstallationError {
                cause: Some(format!("{cause:#}")),
                ..installation_error(operation, detail)
            })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CodexSource {
    Managed,
    Local,
}

/// `CodexExecutable`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexExecutable {
    pub executable_path: String,
    pub source: CodexSource,
    pub version: String,
    pub managed_version_directory: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderInstallPhase {
    Idle,
    Downloading,
    Extracting,
    Verifying,
    Succeeded,
    Failed,
    Cancelled,
}

/// `ProviderInstallState` from `packages/contracts/src/providerSetup.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderInstallState {
    pub driver: &'static str,
    pub operation_id: Option<String>,
    pub phase: ProviderInstallPhase,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub version: Option<String>,
    pub installed_version: Option<String>,
    /// Always written for Codex, `null` included; Antigravity's state never has it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub executable_path: Option<Option<String>>,
    /// Absent until an install is known, then the source, or null once it is removed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<Option<CodexSource>>,
    pub can_remove: bool,
    pub message: Option<String>,
}

pub(crate) fn is_running(state: &ProviderInstallState) -> bool {
    matches!(
        state.phase,
        ProviderInstallPhase::Downloading
            | ProviderInstallPhase::Extracting
            | ProviderInstallPhase::Verifying
    )
}

/// `HttpClientError`: `StatusCodeError`, or any other reason a request or its body failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpClientError {
    StatusCode(u16),
    Transport(String),
}

impl std::fmt::Display for HttpClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::StatusCode(status) => write!(f, "HTTP status {status}"),
            Self::Transport(detail) => f.write_str(detail),
        }
    }
}

impl std::error::Error for HttpClientError {}

pub struct HttpClientResponse {
    pub status: u16,
    pub body: BoxStream<'static, Result<Vec<u8>, HttpClientError>>,
}

impl HttpClientResponse {
    /// `filterStatusOk`.
    pub(crate) fn filter_status_ok(self) -> Result<Self, HttpClientError> {
        if (200..300).contains(&self.status) {
            Ok(self)
        } else {
            Err(HttpClientError::StatusCode(self.status))
        }
    }

    async fn bytes(mut self) -> Result<Vec<u8>, HttpClientError> {
        let mut bytes = Vec::new();
        while let Some(chunk) = self.body.next().await {
            bytes.extend(chunk?);
        }
        Ok(bytes)
    }
}

/// Executes a `GET` of a URL.
pub type HttpClient = Arc<
    dyn Fn(String) -> BoxFuture<'static, Result<HttpClientResponse, HttpClientError>> + Send + Sync,
>;

/// The server's `FetchHttpClient`: `fetch`'s redirect limit and idle timeouts, and no proxy.
/// Overall deadlines and size limits are applied by the callers of `HttpClient`.
pub fn fetch_http_client() -> Result<HttpClient, reqwest::Error> {
    let client = trusting(reqwest::Client::builder())
        .redirect(reqwest::redirect::Policy::limited(20))
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(300))
        .no_proxy()
        .build()?;
    Ok(Arc::new(move |url| {
        let request = client.get(url);
        Box::pin(async move {
            let transport = |error: reqwest::Error| HttpClientError::Transport(error.to_string());
            let response = request.send().await.map_err(transport)?;
            Ok(HttpClientResponse {
                status: response.status().as_u16(),
                body: response
                    .bytes_stream()
                    .map(move |chunk| chunk.map(|bytes| bytes.to_vec()).map_err(transport))
                    .boxed(),
            })
        })
    }))
}

pub type ValidateCodex = Arc<
    dyn Fn(CodexExecutable, String) -> BoxFuture<'static, Result<(), CodexInstallationError>>
        + Send
        + Sync,
>;

/// The services `makeCodexInstallation` takes from its context.
#[derive(Clone)]
pub struct CodexInstallationServices {
    /// `ModelManifest.current`.
    pub manifest_current: Arc<dyn Fn() -> Arc<ModelManifestData> + Send + Sync>,
    pub http: HttpClient,
    pub spawner: Arc<dyn ChildProcessSpawner>,
    /// `HostProcess.Platform`, `Architecture` and `Environment`.
    pub platform: String,
    pub arch: String,
    pub environment: HashMap<String, String>,
    /// `Clock.currentTimeMillis`.
    pub now: Arc<dyn Fn() -> i64 + Send + Sync>,
}

/// `releaseAsset`: the outer `None` picks this host's pinned release.
#[derive(Clone, Default)]
pub struct CodexInstallationOptions {
    pub base_dir: PathBuf,
    pub release_asset: Option<Option<CodexReleaseAsset>>,
    /// `None` only where no other process leases the runtime.
    pub hold: Option<RuntimeHold>,
    pub validate: Option<ValidateCodex>,
    pub timeouts: InstallTimeouts,
}

/// How long a download and the check of the downloaded runtime may take.
#[derive(Debug, Clone, Copy)]
pub struct InstallTimeouts {
    pub download: Duration,
    pub validation: Duration,
}

impl Default for InstallTimeouts {
    fn default() -> Self {
        Self {
            download: Duration::from_secs(45 * 60),
            validation: Duration::from_secs(90),
        }
    }
}

pub(crate) struct RunningInstall {
    pub(crate) operation_id: String,
    pub(crate) fiber: tokio::task::JoinHandle<()>,
}

#[derive(Default)]
pub(crate) struct UpstreamCheck {
    pub(crate) release: Option<CodexReleaseAsset>,
    pub(crate) checked_at: Option<i64>,
}

type Leases = Arc<Mutex<HashMap<String, usize>>>;

/// `CodexInstallation`: what the closures of `makeCodexInstallation` share.
pub struct CodexInstallation {
    pub managed_directory: PathBuf,
    pub(crate) services: CodexInstallationServices,
    pub(crate) validate: Option<ValidateCodex>,
    pub(crate) asset: Option<CodexReleaseAsset>,
    pub(crate) active_path: PathBuf,
    pub(crate) local_probe_path: PathBuf,
    pub(crate) executable_name: &'static str,
    pub(crate) gate: tokio::sync::Mutex<()>,
    update_check_gate: tokio::sync::Mutex<()>,
    pub(crate) leases: Leases,
    pub(crate) running: Mutex<Option<RunningInstall>>,
    pub(crate) upstream: Mutex<UpstreamCheck>,
    pub(crate) state: watch::Sender<ProviderInstallState>,
    command_cache: Mutex<CommandResolutionCache>,
    pub(crate) timeouts: InstallTimeouts,
    local_cache: Mutex<HashMap<String, header::LocalCacheEntry>>,
    hold: Option<RuntimeHold>,
}

/// Holds a Codex executable in use; dropping it releases the lease.
pub struct CodexLease {
    pub executable: CodexExecutable,
    leases: Leases,
}

impl Drop for CodexLease {
    fn drop(&mut self) {
        let key = lease_key(&self.executable);
        let mut leases = lock(&self.leases);
        let remaining = leases.get(key).copied().unwrap_or(1).saturating_sub(1);
        if remaining > 0 {
            leases.insert(key.to_owned(), remaining);
        } else {
            leases.remove(key);
        }
    }
}

fn lease_key(executable: &CodexExecutable) -> &str {
    executable
        .managed_version_directory
        .as_deref()
        .unwrap_or(&executable.executable_path)
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(unix)]
fn has_execute_bit(info: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    info.permissions().mode() & 0o111 != 0
}

/// Windows has no execute bits, and its platform never asks for them.
#[cfg(not(unix))]
fn has_execute_bit(_: &std::fs::Metadata) -> bool {
    true
}

fn is_non_empty_file(info: &std::fs::Metadata) -> bool {
    info.is_file() && info.len() > 0
}

/// `offer`: what `start` installs next. Clients compare `version` with `installedVersion` to offer
/// an update.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Offer {
    pub(crate) version: Option<String>,
    pub(crate) total_bytes: Option<u64>,
}

impl CodexInstallation {
    /// Builds the shared state of `makeCodexInstallation`. Its startup pass over the managed
    /// directory is part 3.
    pub(crate) fn new(
        options: CodexInstallationOptions,
        services: CodexInstallationServices,
    ) -> Self {
        let asset = options
            .release_asset
            .unwrap_or_else(|| resolve_codex_release_asset(&services.platform, &services.arch));
        let managed_directory = options.base_dir.join("tools").join("codex");
        let offered = asset.as_ref();
        let state = ProviderInstallState {
            driver: DRIVER,
            operation_id: None,
            phase: ProviderInstallPhase::Idle,
            downloaded_bytes: 0,
            total_bytes: offered.and_then(|release| release.archive_bytes),
            version: offered.map(|release| release.version.clone()),
            installed_version: None,
            executable_path: Some(None),
            source: None,
            can_remove: false,
            message: None,
        };
        Self {
            active_path: managed_directory.join("active.json"),
            local_probe_path: options
                .base_dir
                .join("caches")
                .join("codex-local-probe.json"),
            managed_directory,
            executable_name: if services.platform == "win32" {
                "codex.exe"
            } else {
                "codex"
            },
            validate: options.validate,
            hold: options.hold,
            services,
            asset,
            gate: tokio::sync::Mutex::new(()),
            update_check_gate: tokio::sync::Mutex::new(()),
            leases: Arc::default(),
            running: Mutex::new(None),
            upstream: Mutex::new(UpstreamCheck::default()),
            state: watch::Sender::new(state),
            command_cache: Mutex::new(CommandResolutionCache::new()),
            timeouts: options.timeouts,
            local_cache: Mutex::default(),
        }
    }

    /// `state`.
    pub fn state(&self) -> ProviderInstallState {
        self.state.borrow().clone()
    }

    /// Node's hold, taken before the gate, which Node takes too before it leases.
    pub(crate) async fn hold(&self) -> Option<HeldRuntime> {
        match &self.hold {
            Some(hold) => hold().await,
            None => Some(HeldRuntime::unshared()),
        }
    }

    /// `changes`: the current state, then each later one. A slow reader sees only the latest.
    pub fn changes(&self) -> watch::Receiver<ProviderInstallState> {
        let mut changes = self.state.subscribe();
        changes.mark_changed();
        changes
    }

    /// A local Codex is used as is, so only a managed install is ever updated.
    pub(crate) fn managed_version(current: &ProviderInstallState) -> Option<&str> {
        (current.source == Some(Some(CodexSource::Managed)))
            .then_some(current.installed_version.as_deref())
            .flatten()
    }

    pub(crate) fn offer(&self, installed_version: Option<&str>) -> Offer {
        let upstream = lock(&self.upstream);
        let release = select_managed_release(
            installed_version,
            self.asset.as_ref(),
            upstream.release.as_ref(),
        );
        Offer {
            version: release
                .map(|release| release.version.as_str())
                .or(installed_version)
                .map(str::to_owned),
            total_bytes: release.and_then(|release| release.archive_bytes),
        }
    }

    pub(crate) fn read_record<Record: DeserializeOwned>(
        &self,
        file: &Path,
    ) -> anyhow::Result<Record> {
        let info = std::fs::metadata(file)?;
        if !info.is_file() || info.len() > 8192 {
            return Err(installation_error(
                "resolve",
                "The managed Codex installation record is invalid. Reinstall Codex.",
            )
            .into());
        }
        Ok(serde_json::from_str(&std::fs::read_to_string(file)?)?)
    }

    fn executable_file_name(&self, name: &str) -> String {
        if self.services.platform == "win32" {
            format!("{name}.exe")
        } else {
            name.to_owned()
        }
    }

    fn can_execute(&self, info: &std::fs::Metadata) -> bool {
        is_non_empty_file(info) && (self.services.platform == "win32" || has_execute_bit(info))
    }

    #[allow(clippy::wrong_self_convention)] // `fromDirectory` in the TS.
    pub(crate) fn from_directory(
        &self,
        directory: &Path,
        version: &str,
        target: &str,
    ) -> anyhow::Result<CodexExecutable> {
        let manifest: PackageManifest = self.read_record(&directory.join("codex-package.json"))?;
        if manifest.version != version
            || manifest.target != target
            || manifest.entrypoint != format!("bin/{}", self.executable_name)
        {
            return Err(installation_error(
                "verify",
                "The downloaded Codex package does not match the expected release.",
            )
            .into());
        }
        let bin = directory.join("bin");
        for file in [
            bin.join(self.executable_name),
            bin.join(self.executable_file_name("codex-code-mode-host")),
            directory
                .join("codex-path")
                .join(self.executable_file_name("rg")),
        ] {
            if !self.can_execute(&std::fs::metadata(file)?) {
                return Err(installation_error(
                    "verify",
                    "The managed Codex package is incomplete. Reinstall Codex.",
                )
                .into());
            }
        }
        Ok(CodexExecutable {
            executable_path: bin
                .join(self.executable_name)
                .to_string_lossy()
                .into_owned(),
            source: CodexSource::Managed,
            version: version.to_owned(),
            managed_version_directory: Some(directory.to_string_lossy().into_owned()),
        })
    }

    pub(crate) fn completed_release(&self, version: &str) -> anyhow::Result<CodexExecutable> {
        let directory = self.managed_directory.join(decode_version(version)?);
        let record: InstalledRelease =
            self.read_record(&directory.join(".install-complete.json"))?;
        if record.version != version {
            return Err(installation_error(
                "resolve",
                "The managed Codex installation record has the wrong version.",
            )
            .into());
        }
        self.from_directory(&directory, version, &record.target)
    }

    pub fn compatibility(&self, version: &str) -> Option<CompatibilityAdvisory> {
        provider_compatibility(&(self.services.manifest_current)(), DRIVER, Some(version))
    }

    pub(crate) fn is_supported(&self, version: &str) -> bool {
        self.compatibility(version)
            .is_some_and(|advisory| advisory.status == "supported")
    }

    /// Forgets what the manifest withdrew after it was seen. Managed resolution refuses a withdrawn
    /// install, so the pin replaces it rather than a re-check.
    pub(crate) fn kept_install<'a>(&self, installed_version: Option<&'a str>) -> Option<&'a str> {
        let mut upstream = lock(&self.upstream);
        if upstream
            .release
            .as_ref()
            .is_some_and(|release| !self.is_supported(&release.version))
        {
            upstream.release = None;
        }
        drop(upstream);
        installed_version.filter(|version| self.is_supported(version))
    }

    async fn get(&self, url: String) -> anyhow::Result<Vec<u8>> {
        let response = (self.services.http)(url).await?.filter_status_ok()?;
        Ok(response.bytes().await?)
    }

    /// npm names the latest stable release; its GitHub release lists the package checksums, so an
    /// upstream update stays SHA-256 verified.
    async fn lookup_upstream(&self) -> anyhow::Result<Option<CodexReleaseAsset>> {
        let Some(asset) = &self.asset else {
            return Ok(None);
        };
        let version = decode_npm_latest(&self.get(UPSTREAM_LATEST_URL.to_owned()).await?)?;
        // Managed resolution refuses anything else, so offering it would break sessions.
        if !self.is_supported(&version) {
            return Ok(None);
        }
        let release_url = format!("{UPSTREAM_RELEASES_URL}/rust-v{version}");
        let checksums = self
            .get(format!("{release_url}/codex-package_SHA256SUMS"))
            .await?;
        let file_name = format!("codex-package-{}.tar.gz", asset.target);
        let sha256 = parse_checksums(&String::from_utf8_lossy(&checksums)).remove(&file_name);
        Ok(sha256.map(|sha256| CodexReleaseAsset {
            version,
            target: asset.target.clone(),
            url: format!("{release_url}/{file_name}"),
            sha256,
            archive_bytes: None,
        }))
    }

    /// Looks up OpenAI's newest Codex release, at most hourly, and offers it through
    /// `state.version` when it is newer than the managed install. A check already in flight covers
    /// concurrent subscribers, including when it fails.
    pub async fn check_for_update(&self) {
        let Ok(_permit) = self.update_check_gate.try_lock() else {
            return;
        };
        let now = (self.services.now)();
        let is_due = {
            let mut upstream = lock(&self.upstream);
            let is_due = upstream
                .checked_at
                .is_none_or(|checked_at| now - checked_at >= UPDATE_CHECK_INTERVAL_MS);
            // A failed lookup counts too, and keeps whatever release was offered before.
            if is_due {
                upstream.checked_at = Some(now);
            }
            is_due
        };
        if is_due
            && let Ok(Ok(found)) =
                tokio::time::timeout(UPDATE_CHECK_TIMEOUT, self.lookup_upstream()).await
        {
            lock(&self.upstream).release = found;
        }
        self.state.send_modify(|current| {
            // A running install already published the release it is installing.
            if is_running(current) {
                return;
            }
            let offered = self.offer(self.kept_install(Self::managed_version(current)));
            current.version = offered.version;
            current.total_bytes = offered.total_bytes;
        });
    }

    pub(crate) fn resolve_managed(&self) -> Result<CodexExecutable, CodexInstallationError> {
        let resolve = || {
            let active: ActiveRelease = self.read_record(&self.active_path)?;
            let executable = self.completed_release(&active.version)?;
            match self.compatibility(&executable.version) {
                Some(advisory) if advisory.status == "supported" => Ok(executable),
                advisory => Err(installation_error(
                    "resolve",
                    advisory
                        .and_then(|advisory| advisory.message)
                        .unwrap_or_else(|| {
                            "Update the managed Codex installation to continue.".to_owned()
                        }),
                )
                .into()),
            }
        };
        resolve().map_err(wrap_failure(
            "resolve",
            "Codex is not installed in Ortres. Install it to continue.",
        ))
    }

    /// `acquire`: resolves an executable with `resolve`, which is part 2, and holds it.
    pub(crate) async fn acquire_with<Resolving>(
        &self,
        resolve: impl FnOnce() -> Resolving,
    ) -> Result<CodexLease, CodexInstallationError>
    where
        Resolving: Future<Output = Result<CodexExecutable, CodexInstallationError>>,
    {
        let _permit = self.gate.lock().await;
        let executable = resolve().await?;
        *lock(&self.leases)
            .entry(lease_key(&executable).to_owned())
            .or_insert(0) += 1;
        Ok(CodexLease {
            executable,
            leases: self.leases.clone(),
        })
    }

    pub(crate) async fn run_command(
        &self,
        command: &str,
        args: &[String],
    ) -> anyhow::Result<String> {
        let resolved = resolve_spawn_command_on(
            &SpawnCommandHost::new(
                &self.services.platform,
                &self.services.environment,
                SpawnExecutableResolution::default_value(),
                &self.command_cache,
            ),
            command,
            args,
            &SpawnCommandOptions::default(),
        );
        let failed = |cause: serde_json::Value| anyhow::anyhow!("{cause}");
        let child = self
            .services
            .spawner
            .spawn(
                resolved.command,
                resolved.args,
                None,
                None,
                true,
                resolved.shell,
                FORCE_KILL_AFTER_MS,
            )
            .await
            .map_err(failed)?;
        let read_output = async {
            let mut stdout = child.stdout();
            let mut output = Vec::new();
            while let Some(chunk) = stdout.next().await {
                output.extend(chunk.map_err(failed)?);
            }
            Ok::<_, anyhow::Error>(output)
        };
        let drain_errors = async {
            let mut stderr = child.stderr();
            while let Some(chunk) = stderr.next().await {
                chunk.map_err(failed)?;
            }
            Ok::<_, anyhow::Error>(())
        };
        let exit = async { child.exit_code().await.map_err(failed) };
        let (output, (), exit_code) = tokio::try_join!(read_output, drain_errors, exit)?;
        if exit_code != 0 {
            return Err(installation_error(
                "verify",
                "Could not unpack or start the downloaded Codex package.",
            )
            .into());
        }
        Ok(String::from_utf8_lossy(&output).into_owned())
    }

    /// Native Codex needs its adjacent host; launchers resolve their own payloads.
    pub(crate) fn local_kind(&self, real_executable_path: &Path) -> Option<LocalKind> {
        let name = real_executable_path
            .file_name()?
            .to_string_lossy()
            .to_lowercase();
        let shim = name.strip_suffix(".exe").unwrap_or(&name);
        if ["volta-shim", "mise", "aqua-proxy"].contains(&shim) {
            return Some(LocalKind::Launcher);
        }
        if self.services.platform == "win32" {
            if !name.ends_with(".exe") {
                return Some(LocalKind::Launcher);
            }
            for extension in ["bunx", "shim"] {
                let marker = std::fs::metadata(real_executable_path.with_extension(extension));
                if marker.is_ok_and(|marker| is_non_empty_file(&marker)) {
                    return Some(LocalKind::Launcher);
                }
            }
        } else if starts_with_shebang(real_executable_path) {
            return Some(LocalKind::Launcher);
        }
        let host = real_executable_path
            .parent()?
            .join(self.executable_file_name("codex-code-mode-host"));
        self.can_execute(&std::fs::metadata(host).ok()?)
            .then_some(LocalKind::Native)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LocalKind {
    Launcher,
    Native,
}

fn starts_with_shebang(file: &Path) -> bool {
    use std::io::Read;
    let mut header = [0; 2];
    std::fs::File::open(file).is_ok_and(|mut file| file.read_exact(&mut header).is_ok())
        && header == *b"#!"
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::atomic::{AtomicI64, Ordering};

    use futures::FutureExt;
    use futures::stream;
    use pretty_assertions::assert_eq;
    use serde_json::{Value, json};

    use super::super::model_manifest::BUNDLED_MODEL_MANIFEST;
    use super::super::provider_compatibility::{ProviderCompatibilityPolicy, RangeEntry};
    use super::*;
    use crate::process_runner::ChildProcessHandle;

    const UPSTREAM_VERSION: &str = "0.163.0";
    const TARGET: &str = "aarch64-apple-darwin";

    fn asset() -> CodexReleaseAsset {
        CodexReleaseAsset {
            version: "0.156.1".to_owned(),
            target: TARGET.to_owned(),
            url: "https://github.com/openai/codex/releases/download/test/package.tar.gz".to_owned(),
            sha256: "a".repeat(64),
            archive_bytes: Some(352),
        }
    }

    struct FakeChild {
        stdout: String,
        exit_code: i32,
    }

    impl ChildProcessHandle for FakeChild {
        fn stdout(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
            stream::iter([Ok(self.stdout.clone().into_bytes())]).boxed()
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

    /// Prints its command line, and exits with 1 for `app-server`.
    struct FakeSpawner;

    impl ChildProcessSpawner for FakeSpawner {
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
            let child: Arc<dyn ChildProcessHandle> = Arc::new(FakeChild {
                stdout: format!("{command} {}", args.join(" ")),
                exit_code: i32::from(args.first().is_some_and(|arg| arg == "app-server")),
            });
            futures::future::ready(Ok(child)).boxed()
        }
    }

    type Requests = Arc<Mutex<Vec<String>>>;

    struct Harness {
        installation: CodexInstallation,
        requests: Requests,
        manifest: Arc<Mutex<Arc<ModelManifestData>>>,
        now: Arc<AtomicI64>,
        /// Whether npm and GitHub answer.
        online: Arc<Mutex<bool>>,
        _base_dir: tempfile::TempDir,
    }

    fn respond(url: &str) -> HttpClientResponse {
        let release = format!("{UPSTREAM_RELEASES_URL}/rust-v{UPSTREAM_VERSION}");
        let (status, body) = if url == UPSTREAM_LATEST_URL {
            (200, json!({ "version": UPSTREAM_VERSION }).to_string())
        } else if url == format!("{release}/codex-package_SHA256SUMS") {
            let (other, own) = ("0".repeat(64), "b".repeat(64));
            let sums = format!(
                "{other}  codex-package-x86_64-apple-darwin.tar.gz\n{own}  codex-package-{TARGET}.tar.gz\n"
            );
            (200, sums)
        } else {
            (404, String::new())
        };
        HttpClientResponse {
            status,
            body: stream::iter([Ok(body.into_bytes())]).boxed(),
        }
    }

    fn harness(platform: &str) -> Harness {
        let base_dir = tempfile::tempdir().unwrap();
        let requests = Requests::default();
        let bundled = BUNDLED_MODEL_MANIFEST.as_ref().unwrap().clone();
        let manifest = Arc::new(Mutex::new(Arc::new(bundled)));
        let now = Arc::new(AtomicI64::new(1_000));
        let online = Arc::new(Mutex::new(true));
        let services = CodexInstallationServices {
            manifest_current: {
                let manifest = manifest.clone();
                Arc::new(move || lock(&manifest).clone())
            },
            http: {
                let (requests, online) = (requests.clone(), online.clone());
                Arc::new(move |url| {
                    let response = if *lock(&online) {
                        Ok(respond(&url))
                    } else {
                        Err(HttpClientError::Transport("offline".to_owned()))
                    };
                    lock(&requests).push(url);
                    futures::future::ready(response).boxed()
                })
            },
            spawner: Arc::new(FakeSpawner),
            platform: platform.to_owned(),
            arch: "arm64".to_owned(),
            environment: HashMap::new(),
            now: {
                let now = now.clone();
                Arc::new(move || now.load(Ordering::SeqCst))
            },
        };
        let options = CodexInstallationOptions {
            hold: None,
            base_dir: base_dir.path().to_owned(),
            release_asset: Some(Some(asset())),
            validate: None,
            timeouts: InstallTimeouts::default(),
        };
        Harness {
            installation: CodexInstallation::new(options, services),
            requests,
            manifest,
            now,
            online,
            _base_dir: base_dir,
        }
    }

    impl Harness {
        fn withdraw_upstream(&self) {
            let range = |range: &str, status: &str| RangeEntry {
                range: range.to_owned(),
                status: status.to_owned(),
            };
            let mut manifest = (**lock(&self.manifest)).clone();
            manifest.compatibility = Some(vec![ProviderCompatibilityPolicy {
                driver: "codex".to_owned(),
                t3_code_range: ">=0.0.42".to_owned(),
                version_pattern: None,
                recommended_range: None,
                recommended_version: None,
                ranges: vec![
                    range(">=0.160.0", "unsupported"),
                    range(">=0.156.0 <0.160.0", "supported"),
                ],
            }]);
            *lock(&self.manifest) = Arc::new(manifest);
        }

        /// Writes a complete managed release and makes it the active one.
        fn activate(&self, version: &str) -> PathBuf {
            let directory = self.installation.managed_directory.join(version);
            let exe = if self.installation.services.platform == "win32" {
                ".exe"
            } else {
                ""
            };
            for name in ["bin/codex", "bin/codex-code-mode-host", "codex-path/rg"] {
                write_executable(
                    &directory.join(format!("{name}{exe}")),
                    "fixture executable",
                );
            }
            let manifest = json!({
                "layoutVersion": 1,
                "version": version,
                "target": TARGET,
                "entrypoint": format!("bin/codex{exe}"),
            });
            std::fs::write(directory.join("codex-package.json"), manifest.to_string()).unwrap();
            let record = InstalledRelease {
                version: version.to_owned(),
                target: TARGET.to_owned(),
                sha256: "a".repeat(64),
            };
            std::fs::write(
                directory.join(".install-complete.json"),
                encode_record(&record).unwrap(),
            )
            .unwrap();
            let active = ActiveRelease {
                version: version.to_owned(),
            };
            std::fs::write(
                &self.installation.active_path,
                encode_active(&active).unwrap(),
            )
            .unwrap();
            self.installation.state.send_modify(|state| {
                state.source = Some(Some(CodexSource::Managed));
                state.installed_version = Some(version.to_owned());
            });
            directory
        }

        fn request_count(&self) -> usize {
            lock(&self.requests).len()
        }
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

    #[test]
    fn pins_a_release_for_each_published_platform() {
        let windows = resolve_codex_release_asset("win32", "x64").unwrap();
        assert_eq!(windows.version, "0.166.0");
        assert_eq!(windows.target, "x86_64-pc-windows-msvc");
        assert_eq!(windows.archive_bytes, Some(202_589_789));
        for release in &RELEASES {
            assert_eq!(
                release.url,
                format!(
                    "{UPSTREAM_RELEASES_URL}/rust-v{}/codex-package-{}.tar.gz",
                    release.version, release.target
                )
            );
            assert_eq!(release.sha256.len(), 64);
        }
        assert_eq!(resolve_codex_release_asset("freebsd", "x64"), None);
    }

    #[test]
    fn starts_idle_offering_the_pinned_release() {
        let h = harness("darwin");
        assert_eq!(
            serde_json::to_value(h.installation.state()).unwrap(),
            json!({
                "driver": "codex",
                "operationId": null,
                "phase": "idle",
                "downloadedBytes": 0,
                "totalBytes": 352,
                "version": "0.156.1",
                "installedVersion": null,
                "executablePath": null,
                "canRemove": false,
                "message": null,
            })
        );
    }

    #[test]
    fn resolves_the_complete_active_release() {
        for (platform, name) in [("darwin", "codex"), ("win32", "codex.exe")] {
            let h = harness(platform);
            let directory = h.activate("0.156.1");
            let executable = h.installation.resolve_managed().unwrap();
            assert_eq!(executable.source, CodexSource::Managed);
            assert_eq!(executable.version, "0.156.1");
            assert_eq!(
                Path::new(&executable.executable_path),
                directory.join("bin").join(name)
            );
            assert_eq!(
                executable
                    .managed_version_directory
                    .as_deref()
                    .map(Path::new),
                Some(directory.as_path())
            );
        }
    }

    /// Part of "requires an update before running an older activated managed installation".
    #[test]
    fn refuses_an_active_release_outside_the_supported_range() {
        let h = harness("darwin");
        h.activate("0.155.1");
        let error = h.installation.resolve_managed().unwrap_err();
        assert_eq!(error.operation, "resolve");
        assert!(
            error.detail.contains("outside the supported range"),
            "{error}"
        );
    }

    #[test]
    fn refuses_missing_incomplete_or_mismatched_releases() {
        let h = harness("darwin");
        let missing = h.installation.resolve_managed().unwrap_err();
        assert_eq!(
            missing.detail,
            "Codex is not installed in Ortres. Install it to continue."
        );
        assert!(missing.cause.is_some());

        let directory = h.activate("0.156.1");
        let detail = || h.installation.resolve_managed().unwrap_err().detail;
        std::fs::write(directory.join("codex-path").join("rg"), "").unwrap();
        assert_eq!(
            detail(),
            "The managed Codex package is incomplete. Reinstall Codex."
        );

        let manifest = directory.join("codex-package.json");
        let text = std::fs::read_to_string(&manifest).unwrap();
        std::fs::write(&manifest, text.replace("0.156.1", "0.156.2")).unwrap();
        assert_eq!(
            detail(),
            "The downloaded Codex package does not match the expected release."
        );

        let record = directory.join(".install-complete.json");
        let text = std::fs::read_to_string(&record).unwrap();
        std::fs::write(&record, text.replace("0.156.1", "0.156.2")).unwrap();
        assert_eq!(
            detail(),
            "The managed Codex installation record has the wrong version."
        );

        std::fs::write(&h.installation.active_path, " ".repeat(8193)).unwrap();
        assert_eq!(
            detail(),
            "The managed Codex installation record is invalid. Reinstall Codex."
        );
        // A version that is a path never leaves the managed directory.
        std::fs::write(&h.installation.active_path, r#"{"version":"../0.156.1"}"#).unwrap();
        assert_eq!(detail(), missing.detail);
    }

    /// Part of "updates a managed install to OpenAI's newest release and never downgrades it".
    #[tokio::test]
    async fn offers_openais_newest_release_only_to_a_managed_install() {
        let h = harness("darwin");
        h.installation.check_for_update().await;
        // A fresh install still gets the pinned release.
        assert_eq!(h.installation.state().version.as_deref(), Some("0.156.1"));
        let upstream = lock(&h.installation.upstream).release.clone().unwrap();
        assert_eq!(
            upstream,
            CodexReleaseAsset {
                version: UPSTREAM_VERSION.to_owned(),
                target: TARGET.to_owned(),
                url: format!(
                    "{UPSTREAM_RELEASES_URL}/rust-v{UPSTREAM_VERSION}/codex-package-{TARGET}.tar.gz"
                ),
                sha256: "b".repeat(64),
                archive_bytes: None,
            }
        );

        h.activate("0.156.1");
        h.installation.check_for_update().await;
        let state = h.installation.state();
        assert_eq!(state.version.as_deref(), Some(UPSTREAM_VERSION));
        assert_eq!(state.total_bytes, None);

        // Without upstream information the older pin is not offered as a reinstall.
        lock(&h.installation.upstream).release = None;
        assert_eq!(
            h.installation
                .offer(Some(UPSTREAM_VERSION))
                .version
                .as_deref(),
            Some(UPSTREAM_VERSION)
        );
    }

    /// Part of "returns a managed install the manifest withdraws to the pinned release".
    #[tokio::test]
    async fn offers_the_pinned_release_once_the_manifest_withdraws_the_installed_one() {
        let h = harness("darwin");
        h.activate(UPSTREAM_VERSION);
        h.installation.check_for_update().await;
        h.withdraw_upstream();
        h.installation.check_for_update().await;
        let state = h.installation.state();
        assert_eq!(state.installed_version.as_deref(), Some(UPSTREAM_VERSION));
        assert_eq!(state.version.as_deref(), Some("0.156.1"));
        assert!(lock(&h.installation.upstream).release.is_none());
        assert!(h.installation.resolve_managed().is_err());
    }

    #[tokio::test]
    async fn looks_up_a_release_at_most_hourly_and_keeps_it_when_a_lookup_fails() {
        let h = harness("darwin");
        h.activate("0.156.1");
        h.installation.check_for_update().await;
        assert_eq!(h.request_count(), 2);
        h.now
            .fetch_add(UPDATE_CHECK_INTERVAL_MS - 1, Ordering::SeqCst);
        h.installation.check_for_update().await;
        assert_eq!(h.request_count(), 2);

        *lock(&h.online) = false;
        h.now.fetch_add(1, Ordering::SeqCst);
        h.installation.check_for_update().await;
        assert_eq!(h.request_count(), 3);
        assert_eq!(
            h.installation.state().version.as_deref(),
            Some(UPSTREAM_VERSION)
        );
        h.installation.check_for_update().await;
        assert_eq!(h.request_count(), 3);
    }

    #[tokio::test]
    async fn an_update_check_leaves_a_running_install_alone() {
        let h = harness("darwin");
        h.activate("0.156.1");
        h.installation
            .state
            .send_modify(|state| state.phase = ProviderInstallPhase::Verifying);
        h.installation.check_for_update().await;
        assert_eq!(h.installation.state().version.as_deref(), Some("0.156.1"));
    }

    /// Part of "protects active process leases and removes the runtime after release".
    #[tokio::test]
    async fn counts_leases_until_each_is_dropped() {
        let h = harness("darwin");
        let directory = h.activate("0.156.1").to_string_lossy().into_owned();
        let installation = &h.installation;
        let acquire = || installation.acquire_with(|| async { installation.resolve_managed() });
        let first = acquire().await.unwrap();
        let second = acquire().await.unwrap();
        assert_eq!(first.executable.version, "0.156.1");
        assert_eq!(lock(&installation.leases).get(&directory), Some(&2));
        drop(first);
        assert_eq!(lock(&installation.leases).get(&directory), Some(&1));
        drop(second);
        assert!(lock(&installation.leases).is_empty());

        std::fs::remove_file(&installation.active_path).unwrap();
        assert!(acquire().await.is_err());
        assert!(lock(&installation.leases).is_empty());
    }

    #[tokio::test]
    async fn runs_a_command_and_reports_a_non_zero_exit() {
        let h = harness("darwin");
        let run = |arg: &str| {
            let args = [arg.to_owned()];
            let installation = &h.installation;
            async move { installation.run_command("/opt/codex", &args).await }
        };
        assert_eq!(run("--version").await.unwrap(), "/opt/codex --version");
        let error = run("app-server").await.unwrap_err();
        assert_eq!(
            error.downcast::<CodexInstallationError>().unwrap(),
            installation_error(
                "verify",
                "Could not unpack or start the downloaded Codex package."
            )
        );
    }

    #[test]
    fn tells_a_native_codex_from_a_launcher() {
        let temp = tempfile::tempdir().unwrap();
        let file = |name: &str, content: &str| {
            let file = temp.path().join(name);
            write_executable(&file, content);
            file
        };
        let posix = harness("darwin").installation;
        assert_eq!(
            posix.local_kind(&file("volta-shim", "native")),
            Some(LocalKind::Launcher)
        );
        assert_eq!(
            posix.local_kind(&file("codex.js", "#!/bin/sh\n")),
            Some(LocalKind::Launcher)
        );
        let native = file("codex", "native");
        assert_eq!(posix.local_kind(&native), None);
        file("codex-code-mode-host", "host");
        assert_eq!(posix.local_kind(&native), Some(LocalKind::Native));

        let windows = harness("win32").installation;
        assert_eq!(
            windows.local_kind(&file("codex.cmd", "@echo off")),
            Some(LocalKind::Launcher)
        );
        assert_eq!(
            windows.local_kind(&file("Mise.EXE", "native")),
            Some(LocalKind::Launcher)
        );
        let native = file("codex.exe", "native");
        assert_eq!(windows.local_kind(&native), None);
        file("codex-code-mode-host.exe", "host");
        assert_eq!(windows.local_kind(&native), Some(LocalKind::Native));
        file("codex.shim", "path = codex");
        assert_eq!(windows.local_kind(&native), Some(LocalKind::Launcher));
    }

    #[test]
    fn decodes_only_valid_records() {
        for version in ["0.156.1", "0.156.1-alpha.1"] {
            assert_eq!(decode_version(version).unwrap(), version);
        }
        for version in [
            "",
            "0.156",
            "v0.156.1",
            "0.156.1/..",
            "0.156.1\n",
            "unknown",
        ] {
            assert!(decode_version(version).is_err(), "{version:?}");
        }
        let probe = LocalProbe {
            executable_path: "/bin/codex".to_owned(),
            fingerprint: "1:2".to_owned(),
            version: "0.156.1".to_owned(),
        };
        let text = encode_local_probe(&probe).unwrap();
        assert_eq!(
            text,
            r#"{"executablePath":"/bin/codex","fingerprint":"1:2","version":"0.156.1"}"#
        );
        assert_eq!(decode_local_probe(&text).unwrap(), probe);
        assert!(decode_local_probe(&text.replace("0.156.1", "latest")).is_err());
        let package = r#"{"name":"@openai/codex","version":"0.156.1","bin":{}}"#;
        assert_eq!(decode_npm_codex_package(package).unwrap(), "0.156.1");
        assert!(decode_npm_codex_package(&package.replace("@openai/", "")).is_err());
    }

    #[test]
    fn wraps_only_failures_that_are_not_installation_errors() {
        let wrap = wrap_failure("start", "Could not start the Codex installation.");
        let own = installation_error("verify", "Wrong version.");
        assert_eq!(wrap(own.clone().into()), own);
        let wrapped = wrap(anyhow::anyhow!("disk full"));
        assert_eq!(wrapped.operation, "start");
        assert_eq!(
            wrapped.to_string(),
            "Could not start the Codex installation."
        );
        assert_eq!(wrapped.cause.as_deref(), Some("disk full"));
    }

    /// Answers one request per response on 127.0.0.1, then stops listening.
    async fn local_server(responses: Vec<String>) -> String {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            for response in responses {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut buffer = [0; 1024];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    let read = socket.read(&mut buffer).await.unwrap();
                    assert_ne!(read, 0);
                    request.extend_from_slice(&buffer[..read]);
                }
                socket.write_all(response.as_bytes()).await.unwrap();
                socket.shutdown().await.unwrap();
            }
        });
        format!("http://{address}")
    }

    fn http_response(status: &str, headers: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    #[tokio::test]
    async fn fetch_http_client_follows_redirects_and_streams_the_body() {
        let origin = local_server(vec![
            http_response("302 Found", "Location: /archive\r\n", ""),
            http_response("200 OK", "", "archive bytes"),
        ])
        .await;

        let response = fetch_http_client().unwrap()(format!("{origin}/release"))
            .await
            .unwrap();

        assert_eq!(response.status, 200);
        assert_eq!(response.bytes().await.unwrap(), b"archive bytes");
    }

    #[tokio::test]
    async fn fetch_http_client_reports_statuses_and_transport_failures() {
        let http = fetch_http_client().unwrap();
        let origin = local_server(vec![http_response("404 Not Found", "", "")]).await;
        let missing = http(origin).await.unwrap();
        assert_eq!(
            missing.filter_status_ok().err(),
            Some(HttpClientError::StatusCode(404))
        );

        // The body ends before the announced length.
        let origin = local_server(vec![
            "HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\nabc".to_owned(),
        ])
        .await;
        let truncated = http(origin).await.unwrap();
        assert!(matches!(
            truncated.bytes().await,
            Err(HttpClientError::Transport(_))
        ));

        // The server has stopped listening.
        let origin = local_server(Vec::new()).await;
        tokio::task::yield_now().await;
        assert!(matches!(
            http(origin).await,
            Err(HttpClientError::Transport(_))
        ));
    }
}

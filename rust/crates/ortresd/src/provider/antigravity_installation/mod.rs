#![allow(dead_code)]

//! Port of `apps/server/src/provider/AntigravityInstallation.ts`. Lines 1–454 are here: the
//! shared types and the managed-directory helpers. `invalid_record` resolves and validates,
//! `existing` installs and `cancel` cancels, removes and starts the service up.

pub mod cancel;
mod cleanup;
mod existing;
pub mod free_space;
mod invalid_record;

use super::runtime_hold::{HeldRuntime, RuntimeHold};
use std::collections::HashMap;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use ortres_provider::provider_acp::server_adapter::acp_session_runtime_options::AcpSessionRuntimeLayer;
use ortres_provider::server_acp_session_runtime::acp_session_runtime_layer;
use ortres_shared::host_process;
use ortres_shared::node_runtime::HostProcess;
use serde::de::{DeserializeOwned, Error as _};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use tokio::sync::watch;

use self::cleanup::Cleanups;
pub use self::cleanup::ValidationAgents;
use self::free_space::FreeBytes;
use super::antigravity_auth::AntigravityAuthFailure;
use super::codex_installation::{
    CodexInstallationServices, InstallTimeouts, ProviderInstallPhase, ProviderInstallState,
};
use super::model_manifest::provider_compatibility;
use super::provider_compatibility::CompatibilityAdvisory;
use super::provider_maintenance_command_coordinator::lock_folder;
use crate::antigravity_auth_support::rule_copies_json::{
    AntigravityProfileServices, RunBrowserPreflightFn,
};
use crate::antigravity_cli_release::{AntigravityCliReleaseAsset, antigravity_cli_target};

const DRIVER: &str = "antigravity";
pub const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(45 * 60);
pub const VALIDATION_TIMEOUT: Duration = Duration::from_secs(90);
pub const MAX_DOWNLOAD_BYTES: u64 = 512 * 1024 * 1024;
pub const MAX_EXECUTABLE_BYTES: u64 = 512 * 1024 * 1024;
pub const UPDATE_CHECK_INTERVAL: Duration = Duration::from_millis(60 * 60 * 1000);
pub const FREE_SPACE_MARGIN: u64 = 256 * 1024 * 1024;
pub const RECORD_MAX_BYTES: u64 = 8 * 1024;
pub const RELEASE_RECORD: &str = ".install-complete.json";
pub const LARGE_PAGE_KERNEL_MESSAGE: &str = "Google's linux-arm64 Antigravity runtime needs a kernel with 4 KiB memory pages, and this kernel uses larger pages (as on Asahi Linux or Raspberry Pi 5). Use a remote environment or a custom Antigravity executable.";

const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;
const LOCK_STALE_MS: i64 = 30_000;
const LOCK_RETRIES: u32 = 60;
const LOCK_MIN_DELAY_MS: u64 = 25;
const LOCK_MAX_DELAY_MS: u64 = 150;
const WINDOWS_HANDLE_RETRIES: u32 = 40;
const WINDOWS_HANDLE_RETRY_DELAY: Duration = Duration::from_millis(250);

/// `/^[a-f0-9]{64}$/u`.
pub(crate) fn is_release_id(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'a'..=b'f' | b'0'..=b'9'))
}

/// `ReleaseId`: 64 lowercase hex digits.
fn release_id<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let value = String::deserialize(deserializer)?;
    if is_release_id(&value) {
        Ok(value)
    } else {
        Err(D::Error::custom("releaseId does not match ^[a-f0-9]{64}$"))
    }
}

/// `ActiveRelease`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveRelease {
    #[serde(deserialize_with = "release_id")]
    pub release_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledExecutable {
    pub name: String,
    /// 0 when the record holds a number that is no safe positive integer.
    #[serde(deserialize_with = "installed_bytes")]
    pub bytes: u64,
}

/// `Schema.Number`, of which `inspectRelease` accepts only safe positive integers.
fn installed_bytes<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    let bytes = f64::deserialize(deserializer)?;
    let is_size = bytes.fract() == 0.0 && (1.0..=MAX_SAFE_INTEGER as f64).contains(&bytes);
    Ok(if is_size { bytes as u64 } else { 0 })
}

/// `InstalledRelease`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledRelease {
    #[serde(deserialize_with = "release_id")]
    pub release_id: String,
    pub version: String,
    pub executable: InstalledExecutable,
}

pub fn encode_active_release(release: &ActiveRelease) -> serde_json::Result<String> {
    serde_json::to_string(release)
}

pub fn encode_installed_release(release: &InstalledRelease) -> serde_json::Result<String> {
    serde_json::to_string(release)
}

pub fn decode_installed_release(contents: &str) -> serde_json::Result<InstalledRelease> {
    serde_json::from_str(contents)
}

/// `AntigravityInstallationError`. Its message is the detail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AntigravityInstallationError {
    pub operation: String,
    pub detail: String,
    pub cause: Option<String>,
}

impl std::fmt::Display for AntigravityInstallationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.detail)
    }
}

impl std::error::Error for AntigravityInstallationError {}

/// `installationError`.
pub fn installation_error(
    operation: &str,
    detail: impl Into<String>,
    cause: Option<String>,
) -> AntigravityInstallationError {
    AntigravityInstallationError {
        operation: operation.to_owned(),
        detail: detail.into(),
        cause,
    }
}

/// `wrapFailure`, with `isInstallationError` as the downcast.
pub fn wrap_failure(
    operation: &'static str,
    detail: &'static str,
) -> impl Fn(anyhow::Error) -> AntigravityInstallationError {
    move |failure| {
        failure
            .downcast::<AntigravityInstallationError>()
            .unwrap_or_else(|cause| {
                installation_error(operation, detail, Some(format!("{cause:#}")))
            })
    }
}

/// `isAcpProcessExitedError`.
pub fn is_acp_process_exited_error(failure: &AntigravityAuthFailure) -> bool {
    matches!(failure, AntigravityAuthFailure::AcpProcessExited { .. })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AntigravitySource {
    Override,
    Managed,
    Path,
}

/// `AntigravityExecutable`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AntigravityExecutable {
    pub executable_path: String,
    pub source: AntigravitySource,
    pub version: Option<String>,
    pub managed_version_directory: Option<String>,
}

type Leases = Arc<Mutex<HashMap<String, usize>>>;

/// Holds an executable in use until it is dropped. Hold it until the spawned process has exited.
#[derive(Debug)]
pub struct AntigravityLease {
    pub executable: AntigravityExecutable,
    pub(crate) leases: Leases,
    pub(crate) key: String,
}

impl Drop for AntigravityLease {
    fn drop(&mut self) {
        let mut leases = super::codex_installation::lock(&self.leases);
        let remaining = leases
            .get(&self.key)
            .copied()
            .unwrap_or(1)
            .saturating_sub(1);
        if remaining > 0 {
            leases.insert(self.key.clone(), remaining);
        } else {
            leases.remove(&self.key);
        }
    }
}

/// `AntigravityInstallationService`.
pub trait AntigravityInstallationService: Send + Sync {
    fn managed_directory(&self) -> &Path;
    fn resolve<'a>(
        &'a self,
        binary_path: Option<&'a str>,
        environment: Option<&'a HashMap<String, String>>,
    ) -> BoxFuture<'a, Result<AntigravityExecutable, AntigravityInstallationError>>;
    fn acquire<'a>(
        &'a self,
        binary_path: Option<&'a str>,
        environment: Option<&'a HashMap<String, String>>,
    ) -> BoxFuture<'a, Result<AntigravityLease, AntigravityInstallationError>>;
    fn compatibility(&self, version: &str) -> Option<CompatibilityAdvisory>;
    fn start(&self) -> BoxFuture<'_, Result<ProviderInstallState, AntigravityInstallationError>>;
    fn cancel<'a>(
        &'a self,
        operation_id: &'a str,
    ) -> BoxFuture<'a, Result<ProviderInstallState, AntigravityInstallationError>>;
    fn state(&self) -> ProviderInstallState;
    fn changes(&self) -> BoxStream<'static, ProviderInstallState>;
    fn check_for_update(&self) -> BoxFuture<'_, ()>;
    fn remove<'a>(
        &'a self,
        protected_binary_paths: &'a [String],
    ) -> BoxFuture<'a, Result<(), AntigravityInstallationError>>;
}

/// `updateChecksEnabled`.
pub type UpdateChecksEnabled = Arc<dyn Fn() -> BoxFuture<'static, bool> + Send + Sync>;

/// `validate`: runs the executable and checks it reports `expected_version`. Dropping the future
/// ends its process.
pub type ValidateAntigravity = Arc<
    dyn Fn(
            AntigravityExecutable,
            String,
        ) -> BoxFuture<'static, Result<(), AntigravityInstallationError>>
        + Send
        + Sync,
>;

/// The steps of `FileSystem` that tests hold up or fail.
pub trait InstallationFiles: Send + Sync {
    fn exists(&self, path: &Path) -> io::Result<bool> {
        path.try_exists()
    }
    fn rename(&self, from: PathBuf, to: PathBuf) -> BoxFuture<'static, io::Result<()>> {
        std::future::ready(std::fs::rename(from, to)).boxed()
    }
    /// Runs before each chunk that is added to the new file at `path`.
    fn before_write<'a>(&'a self, _path: &'a Path) -> BoxFuture<'a, io::Result<()>> {
        std::future::ready(Ok(())).boxed()
    }
    /// Runs before a temporary directory is removed; an error leaves it behind.
    fn before_remove(&self, _directory: PathBuf) -> BoxFuture<'static, io::Result<()>> {
        std::future::ready(Ok(())).boxed()
    }
}

struct NodeFiles;

impl InstallationFiles for NodeFiles {}

/// What the installation takes from the computer besides [`AntigravityInstallationServices`].
#[derive(Clone)]
pub struct AntigravityInstallationHost {
    /// `HostProcess.HomeDirectory`.
    pub home_directory: String,
    /// The process Node is looked up from.
    pub process: HostProcess,
    /// `AntigravityProfileServices::own_browser_helper`; an install then needs no Node either.
    pub own_browser_helper: bool,
    pub files: Arc<dyn InstallationFiles>,
    pub free_bytes: FreeBytes,
    /// `AcpSessionRuntime.layer`, which the default `validate` starts the runtime with.
    pub session_runtime: AcpSessionRuntimeLayer,
    /// The agents that `session_runtime` started and that still run.
    pub validation_agents: ValidationAgents,
    /// How the default `validate` checks that a sign-in opens no browser.
    pub run_browser_preflight: RunBrowserPreflightFn,
    pub timeouts: InstallTimeouts,
    pub windows_handle_retry_delay: Duration,
}

impl Default for AntigravityInstallationHost {
    fn default() -> Self {
        let validation_agents = ValidationAgents::default();
        Self {
            home_directory: host_process::home_directory(),
            // `ortresd` is no Node, so Node comes from PATH, as it does for the packaged server.
            process: HostProcess {
                is_executable: true,
                ..HostProcess::current()
            },
            own_browser_helper: false,
            files: Arc::new(NodeFiles),
            free_bytes: free_space::free_bytes(),
            session_runtime: acp_session_runtime_layer(
                validation_agents.watched(crate::acp_registry_host::agent_process_host()),
            ),
            validation_agents,
            run_browser_preflight: AntigravityProfileServices::current().run_browser_preflight,
            timeouts: InstallTimeouts {
                download: DOWNLOAD_TIMEOUT,
                validation: VALIDATION_TIMEOUT,
            },
            windows_handle_retry_delay: WINDOWS_HANDLE_RETRY_DELAY,
        }
    }
}

/// `AntigravityInstallationOptions`. `release_asset`: the outer `None` reads Google's channel
/// for this host.
#[derive(Clone, Default)]
pub struct AntigravityInstallationOptions {
    pub base_dir: PathBuf,
    pub release_asset: Option<Option<AntigravityCliReleaseAsset>>,
    /// `None` only where no other process leases the runtime.
    pub hold: Option<RuntimeHold>,
    pub update_checks_enabled: Option<UpdateChecksEnabled>,
    pub validate: Option<ValidateAntigravity>,
    pub host: AntigravityInstallationHost,
}

/// The options `AntigravityInstallation.layer` builds: update checks follow the server
/// settings, and stay off when those cannot be read.
pub fn layer_options(
    base_dir: PathBuf,
    get_settings: Arc<dyn Fn() -> BoxFuture<'static, Result<Value, String>> + Send + Sync>,
) -> AntigravityInstallationOptions {
    AntigravityInstallationOptions {
        base_dir,
        update_checks_enabled: Some(Arc::new(move || {
            let settings = get_settings();
            Box::pin(async move {
                settings
                    .await
                    .ok()
                    .and_then(|value| value["enableProviderUpdateChecks"].as_bool())
                    .unwrap_or(false)
            })
        })),
        ..AntigravityInstallationOptions::default()
    }
}

/// The services `makeAntigravityInstallation` takes from its context, the same set Codex's does.
pub type AntigravityInstallationServices = CodexInstallationServices;

/// `isAntigravityCli`: `agy` or `antigravity`, with an optional Windows extension, whatever the
/// case.
pub fn is_antigravity_cli(candidates: &[&str]) -> bool {
    candidates.iter().any(|candidate| {
        let name = candidate
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let stem = [".exe", ".cmd", ".bat"]
            .iter()
            .find_map(|extension| name.strip_suffix(extension))
            .unwrap_or(&name);
        stem == "agy" || stem == "antigravity"
    })
}

#[cfg(test)]
use super::codex_installation::is_running;

/// What `inspectManagedFile` found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManagedFileState {
    Ok,
    Changed,
    Incomplete,
}

pub(crate) struct RunningInstall {
    pub(crate) operation_id: String,
    pub(crate) fiber: tokio::task::JoinHandle<()>,
    /// Notified to interrupt the installation.
    pub(crate) cancelled: Arc<tokio::sync::Notify>,
}

/// What the closures of `makeAntigravityInstallation` share.
pub struct AntigravityInstallation {
    pub managed_directory: PathBuf,
    pub(crate) services: AntigravityInstallationServices,
    pub(crate) options: AntigravityInstallationOptions,
    pub(crate) versions_directory: PathBuf,
    pub(crate) active_path: PathBuf,
    pub(crate) executable_name: &'static str,
    pub(crate) supported: bool,
    pub(crate) release_asset: Mutex<Option<AntigravityCliReleaseAsset>>,
    pub(crate) gate: tokio::sync::Mutex<()>,
    pub(crate) leases: Leases,
    pub(crate) running: Mutex<Option<RunningInstall>>,
    pub(crate) state: watch::Sender<ProviderInstallState>,
    /// When `refreshRelease` last asked Google, by the clock of the services.
    pub(crate) last_update_check: Mutex<Option<i64>>,
    pub(crate) cleanups: Arc<Cleanups>,
}

#[cfg(unix)]
fn mode_has_execute_bit(info: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    info.permissions().mode() & 0o111 != 0
}

/// Windows has no execute bits, and its platform never asks for them.
#[cfg(not(unix))]
fn mode_has_execute_bit(_: &std::fs::Metadata) -> bool {
    true
}

#[cfg(unix)]
fn chmod(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

/// Windows has no modes, and its platform returns before asking for one.
#[cfg(not(unix))]
fn chmod(_: &Path, _: u32) -> io::Result<()> {
    Ok(())
}

/// `fs.readLink(path)` succeeding.
fn is_symlink(path: &Path) -> bool {
    std::fs::read_link(path).is_ok()
}

fn is_inside_directory(target: &Path, root: &Path) -> bool {
    let (Ok(root), Ok(target)) = (std::fs::canonicalize(root), std::fs::canonicalize(target))
    else {
        return false;
    };
    target.starts_with(root)
}

/// The errors Windows gives while it still holds a fresh file open.
fn is_held_by_windows(error: &io::Error) -> bool {
    const SHARING_VIOLATION: i32 = 32;
    const LOCK_VIOLATION: i32 = 33;
    matches!(
        error.kind(),
        ErrorKind::PermissionDenied | ErrorKind::ResourceBusy | ErrorKind::DirectoryNotEmpty
    ) || matches!(
        error.raw_os_error(),
        Some(SHARING_VIOLATION | LOCK_VIOLATION)
    )
}

/// `fs.remove(path, { recursive: true, force: true })`; a link goes, its target stays.
fn remove_all(path: &Path) -> io::Result<()> {
    let removed = match std::fs::symlink_metadata(path) {
        Ok(info) if info.is_dir() => std::fs::remove_dir_all(path),
        // Windows removes a link to a directory as a directory.
        Ok(_) => std::fs::remove_file(path).or_else(|error| {
            if cfg!(windows) && is_symlink(path) {
                std::fs::remove_dir(path)
            } else {
                Err(error)
            }
        }),
        Err(error) => Err(error),
    };
    match removed {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        removed => removed,
    }
}

fn lock_delays() -> Vec<Duration> {
    (0..LOCK_RETRIES)
        .map(|attempt| {
            let delay = LOCK_MIN_DELAY_MS.saturating_mul(1 << attempt.min(8));
            Duration::from_millis(delay.min(LOCK_MAX_DELAY_MS))
        })
        .collect()
}

impl AntigravityInstallation {
    /// Builds the shared state of `makeAntigravityInstallation`.
    pub(crate) fn new(
        options: AntigravityInstallationOptions,
        services: AntigravityInstallationServices,
    ) -> Self {
        let release_asset = options.release_asset.clone().flatten();
        let supported = match &options.release_asset {
            None => antigravity_cli_target(&services.platform, &services.arch, false).is_some(),
            Some(asset) => asset.is_some(),
        };
        let managed_directory = options
            .base_dir
            .join("tools")
            .join("antigravity-acp")
            .join(format!("{}-{}", services.platform, services.arch));
        let state = ProviderInstallState {
            driver: DRIVER,
            operation_id: None,
            phase: ProviderInstallPhase::Idle,
            downloaded_bytes: 0,
            total_bytes: None,
            version: release_asset.as_ref().map(|asset| asset.version.clone()),
            installed_version: None,
            executable_path: None,
            source: None,
            can_remove: false,
            message: None,
        };
        Self {
            versions_directory: managed_directory.join("versions"),
            active_path: managed_directory.join("active.json"),
            executable_name: if services.platform == "win32" {
                "agy.exe"
            } else {
                "antigravity"
            },
            managed_directory,
            supported,
            release_asset: Mutex::new(release_asset),
            services,
            options,
            gate: tokio::sync::Mutex::new(()),
            leases: Arc::default(),
            running: Mutex::new(None),
            state: watch::Sender::new(state),
            last_update_check: Mutex::new(None),
            cleanups: Arc::default(),
        }
    }

    /// Node's hold. It is taken before the gate and the managed lock: Node's `acquire` takes its
    /// gate and then that lock, so the other order leaves each waiting for the other.
    pub(crate) async fn hold(&self) -> Option<HeldRuntime> {
        match &self.options.hold {
            Some(hold) => hold().await,
            None => Some(HeldRuntime::unshared()),
        }
    }

    fn windows(&self) -> bool {
        self.services.platform == "win32"
    }

    pub(crate) fn compatibility(&self, version: &str) -> Option<CompatibilityAdvisory> {
        provider_compatibility(&(self.services.manifest_current)(), DRIVER, Some(version))
    }

    pub(crate) fn is_withdrawn(&self, version: &str) -> bool {
        self.compatibility(version)
            .is_some_and(|advisory| matches!(advisory.status.as_str(), "broken" | "unsupported"))
    }

    pub(crate) fn ensure_eligible(
        &self,
        version: &str,
    ) -> Result<(), AntigravityInstallationError> {
        if self.is_withdrawn(version) {
            return Err(installation_error(
                "verify",
                "This Antigravity release was withdrawn. Check for updates and try again.",
                None,
            ));
        }
        Ok(())
    }

    pub(crate) fn read_record<A: DeserializeOwned>(&self, path: &Path) -> anyhow::Result<A> {
        let info = std::fs::metadata(path)?;
        if !info.is_file() || info.len() > RECORD_MAX_BYTES {
            return Err(installation_error(
                "resolve",
                "The managed runtime record is invalid. Reinstall Antigravity.",
                None,
            )
            .into());
        }
        Ok(serde_json::from_str(&std::fs::read_to_string(path)?)?)
    }

    pub(crate) fn executable_file(&self, path: &Path, bytes: Option<u64>) -> bool {
        std::fs::metadata(path).is_ok_and(|info| {
            info.is_file()
                && bytes.is_none_or(|bytes| info.len() == bytes)
                && (self.windows() || mode_has_execute_bit(&info))
        })
    }

    fn has_symlinked_managed_root(&self) -> bool {
        is_symlink(&self.managed_directory) || is_symlink(&self.versions_directory)
    }

    pub(crate) fn ensure_real_managed_root(
        &self,
        operation: &str,
    ) -> Result<(), AntigravityInstallationError> {
        if self.has_symlinked_managed_root() {
            return Err(installation_error(
                operation,
                "The managed Antigravity directory is a symbolic link. Remove it and reinstall.",
                None,
            ));
        }
        Ok(())
    }

    /// `isLockContentionError`.
    pub(crate) fn is_lock_contention_error(error: &AntigravityInstallationError) -> bool {
        error.cause.as_deref() == Some("ELOCKED")
    }

    /// `lockReleaseDirectory`: keeps the native CLI's auto-updater from staging and replacing
    /// the managed binary in place. Without `strict`, failures are ignored.
    pub(crate) fn lock_release_directory(
        &self,
        directory: &Path,
        executable_path: &Path,
        strict: bool,
    ) -> Result<(), AntigravityInstallationError> {
        if self.windows() {
            return Ok(());
        }
        let record_path = directory.join(RELEASE_RECORD);
        let apply = || {
            if self.has_symlinked_managed_root()
                || is_symlink(directory)
                || is_symlink(executable_path)
                || is_symlink(&record_path)
                || !is_inside_directory(directory, &self.versions_directory)
                || !is_inside_directory(executable_path, directory)
                || !is_inside_directory(&record_path, directory)
            {
                return Err(installation_error(
                    "activate",
                    "The managed Antigravity runtime contains an unexpected symbolic link. Reinstall it.",
                    None,
                ));
            }
            chmod(executable_path, 0o555)
                .and_then(|()| chmod(&record_path, 0o400))
                .and_then(|()| chmod(directory, 0o500))
                .map_err(|error| {
                    installation_error("activate", error.to_string(), Some(error.to_string()))
                })
        };
        let applied = apply();
        if strict { applied } else { Ok(()) }
    }

    pub(crate) fn unlock_directory_tree(&self, directory: &Path) {
        if self.windows()
            || self.has_symlinked_managed_root()
            || is_symlink(directory)
            || !is_inside_directory(directory, &self.managed_directory)
            || !directory.is_dir()
        {
            return;
        }
        // A folder that cannot be made writable fails the removal that follows.
        let _ = chmod(directory, 0o700);
        let Ok(entries) = std::fs::read_dir(directory) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !is_symlink(&path) && path.is_dir() {
                self.unlock_directory_tree(&path);
            }
        }
    }

    /// `retryWhileWindowsHoldsHandles`: Windows briefly keeps handles on fresh runtime files after
    /// taskkill or an antivirus scan, so it retries for up to 10 seconds there.
    pub(crate) async fn retry_while_windows_holds_handles<Attempt>(
        &self,
        mut attempt: impl FnMut() -> Attempt,
    ) -> io::Result<()>
    where
        Attempt: Future<Output = io::Result<()>>,
    {
        let mut retries = if self.windows() {
            WINDOWS_HANDLE_RETRIES
        } else {
            0
        };
        loop {
            match attempt().await {
                Err(error) if retries > 0 && is_held_by_windows(&error) => {
                    retries -= 1;
                    tokio::time::sleep(self.options.host.windows_handle_retry_delay).await;
                }
                result => return result,
            }
        }
    }

    /// `fs.rename` with `retryWhileWindowsHoldsHandles`.
    pub(crate) async fn rename_when_released(&self, from: &Path, to: &Path) -> io::Result<()> {
        let files = &self.options.host.files;
        self.retry_while_windows_holds_handles(|| files.rename(from.to_owned(), to.to_owned()))
            .await
    }

    /// `removeReleaseDirectory`.
    pub(crate) async fn remove_release_directory(&self, directory: &Path) -> io::Result<()> {
        self.unlock_directory_tree(directory);
        self.retry_while_windows_holds_handles(|| async {
            let path = directory.to_owned();
            tokio::task::spawn_blocking(move || remove_all(&path))
                .await
                .map_err(io::Error::other)?
        })
        .await
    }

    /// `withManagedLock`: serializes resolve, publish, activation, pruning and removal across
    /// server instances sharing the managed directory. The lock folder sits beside it, so
    /// `remove` can delete the directory.
    pub(crate) async fn with_managed_lock<T>(
        &self,
        operation: &str,
        effect: impl Future<Output = T>,
    ) -> Result<T, AntigravityInstallationError> {
        self.with_managed_lock_after(operation, &lock_delays(), effect)
            .await
    }

    async fn with_managed_lock_after<T>(
        &self,
        operation: &str,
        delays: &[Duration],
        effect: impl Future<Output = T>,
    ) -> Result<T, AntigravityInstallationError> {
        let mut folder = self.managed_directory.clone().into_os_string();
        folder.push(".lock");
        let _lock = lock_folder(Path::new(&folder), LOCK_STALE_MS, delays)
            .await
            .map_err(|error| {
                if error.held {
                    installation_error(
                        operation,
                        "Another Antigravity installation is already in progress. Try again.",
                        Some("ELOCKED".to_owned()),
                    )
                } else {
                    installation_error(
                        operation,
                        "Could not lock the managed Antigravity directory. Try again.",
                        Some(error.cause.to_string()),
                    )
                }
            })?;
        Ok(effect.await)
    }

    pub(crate) fn inspect_managed_file(
        &self,
        path: &Path,
        expected_bytes: u64,
    ) -> io::Result<ManagedFileState> {
        if is_symlink(path) {
            return Ok(ManagedFileState::Incomplete);
        }
        let info = match std::fs::metadata(path) {
            Ok(info) => info,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Ok(ManagedFileState::Incomplete);
            }
            Err(error) => return Err(error),
        };
        if !info.is_file() || (!self.windows() && !mode_has_execute_bit(&info)) {
            return Ok(ManagedFileState::Incomplete);
        }
        Ok(if info.len() == expected_bytes {
            ManagedFileState::Ok
        } else {
            ManagedFileState::Changed
        })
    }
}

#[cfg(test)]
mod installation_tests;

#[cfg(test)]
mod install_flow_tests;

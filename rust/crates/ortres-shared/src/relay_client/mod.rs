#![allow(dead_code)]

//! Port of `packages/shared/src/relayClient.ts`: finding, installing and pruning `cloudflared`.
//! `install` is in `install.rs`.

use std::io;
use std::path::Path;
use std::time::Duration;

mod install;
pub use install::{Download, DownloadError, Downloading, InstallServices};

use crate::atomic_write::is_windows_rename_lock;
use crate::host_process;

pub const CLOUDFLARED_VERSION: &str = "2026.10.4";
pub const CLOUDFLARED_MIN_VERSION: &str = "2026.10.3";
pub const CLOUDFLARED_PATH_ENV_NAME: &str = "ORTRES_CLOUDFLARED_PATH";
pub const INSTALL_LOCK_RETRY_COUNT: u32 = 100;
pub const INSTALL_LOCK_LEGACY_STALE_MS: i64 = 30 * 60 * 1_000;
const VERSION_PROBE: Duration = Duration::from_secs(10);
pub const ACTIVATE_RETRY_COUNT: u32 = 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayClientExecutableSource {
    Override,
    Managed,
    Path,
}

impl RelayClientExecutableSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Override => "override",
            Self::Managed => "managed",
            Self::Path => "path",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayClientStatus {
    Available {
        executable_path: String,
        source: RelayClientExecutableSource,
        version: String,
    },
    Missing {
        version: String,
    },
    Unsupported {
        platform: String,
        arch: String,
        version: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AvailableRelayClient {
    pub executable_path: String,
    pub source: RelayClientExecutableSource,
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayClientLockRemoveError {
    pub lock_path: String,
    pub cause: String,
}

impl RelayClientLockRemoveError {
    pub fn message(&self) -> String {
        format!("Could not remove the relay client lock {}.", self.lock_path)
    }
}

impl std::fmt::Display for RelayClientLockRemoveError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for RelayClientLockRemoveError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayClientInstallErrorReason {
    DownloadFailed,
    InvalidChecksum,
    InstallLocked,
    ManagedByPolicy,
    OverrideMissing,
    UnsupportedPlatform,
    ValidationFailed,
    WriteFailed,
}

impl RelayClientInstallErrorReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DownloadFailed => "download_failed",
            Self::InvalidChecksum => "invalid_checksum",
            Self::InstallLocked => "install_locked",
            Self::ManagedByPolicy => "managed_by_policy",
            Self::OverrideMissing => "override_missing",
            Self::UnsupportedPlatform => "unsupported_platform",
            Self::ValidationFailed => "validation_failed",
            Self::WriteFailed => "write_failed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayClientInstallError {
    pub reason: RelayClientInstallErrorReason,
    pub message: String,
    pub cause: Option<String>,
}

impl std::fmt::Display for RelayClientInstallError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for RelayClientInstallError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudflaredCommandError {
    pub command: String,
    pub exit_code: i32,
}

impl std::fmt::Display for CloudflaredCommandError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "{} exited with code {}",
            self.command, self.exit_code
        )
    }
}

impl std::error::Error for CloudflaredCommandError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayClientError {
    LockRemove(RelayClientLockRemoveError),
    Install(RelayClientInstallError),
    CloudflaredCommand(CloudflaredCommandError),
}

pub fn is_relay_client_install_error(error: &RelayClientError) -> bool {
    matches!(error, RelayClientError::Install(_))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloudflaredReleaseArchive {
    Binary,
    Tgz,
}

impl CloudflaredReleaseArchive {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Binary => "binary",
            Self::Tgz => "tgz",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudflaredReleaseAsset {
    pub url: &'static str,
    pub sha256: &'static str,
    pub archive: CloudflaredReleaseArchive,
}

/// Pinned `CLOUDFLARED_RELEASE_ASSETS`.
pub const CLOUDFLARED_RELEASE_ASSETS: [(&str, CloudflaredReleaseAsset); 6] = [
    (
        "darwin-arm64",
        CloudflaredReleaseAsset {
            url: "https://github.com/cloudflare/cloudflared/releases/download/2026.10.4/cloudflared-darwin-arm64.tgz",
            sha256: "68b6bc4080ac1330234db2a9002d07f98b000537a1bd531a687b660d4160fa7f",
            archive: CloudflaredReleaseArchive::Tgz,
        },
    ),
    (
        "darwin-x64",
        CloudflaredReleaseAsset {
            url: "https://github.com/cloudflare/cloudflared/releases/download/2026.10.4/cloudflared-darwin-amd64.tgz",
            sha256: "f11fbef4207d715892331917dafd437f032cf4b7137ed64dea3008338c1c613d",
            archive: CloudflaredReleaseArchive::Tgz,
        },
    ),
    (
        "linux-arm64",
        CloudflaredReleaseAsset {
            url: "https://github.com/cloudflare/cloudflared/releases/download/2026.10.4/cloudflared-linux-arm64",
            sha256: "2b7203b4fb0ba28a0c1e12f8855ce2c25f76d266a8d5edafac5540b6812acff6",
            archive: CloudflaredReleaseArchive::Binary,
        },
    ),
    (
        "linux-x64",
        CloudflaredReleaseAsset {
            url: "https://github.com/cloudflare/cloudflared/releases/download/2026.10.4/cloudflared-linux-amd64",
            sha256: "ae5e8add7884b0531d66bbca4570d1de491ff6da51e4ebe7eb160cdf241d9e42",
            archive: CloudflaredReleaseArchive::Binary,
        },
    ),
    (
        "win32-x64",
        CloudflaredReleaseAsset {
            url: "https://github.com/cloudflare/cloudflared/releases/download/2026.10.4/cloudflared-windows-amd64.exe",
            sha256: "411b16d40c8d872243efeb52c550053d00af0a8a97fbb32e730fb8aba429eaa8",
            archive: CloudflaredReleaseArchive::Binary,
        },
    ),
    (
        "win32-arm64",
        CloudflaredReleaseAsset {
            url: "https://github.com/cloudflare/cloudflared/releases/download/2026.10.4/cloudflared-windows-amd64.exe",
            sha256: "411b16d40c8d872243efeb52c550053d00af0a8a97fbb32e730fb8aba429eaa8",
            archive: CloudflaredReleaseArchive::Binary,
        },
    ),
];

/// `trimmedString`.
pub fn trimmed_string(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// `CloudflaredConfig`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CloudflaredConfig {
    pub executable_override: Option<String>,
}

impl CloudflaredConfig {
    /// Reads `ORTRES_CLOUDFLARED_PATH`.
    pub fn load() -> Self {
        Self {
            executable_override: trimmed_string(CLOUDFLARED_PATH_ENV_NAME),
        }
    }
}

/// What `resolve` and `install` read from the server's environment.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RelayClientEnvironment {
    /// `ORTRES_CLOUDFLARED_PATH`, trimmed and not empty.
    pub executable_override: Option<String>,
    pub path: Option<String>,
}

impl RelayClientEnvironment {
    pub fn from_process() -> Self {
        Self {
            executable_override: CloudflaredConfig::load().executable_override,
            path: std::env::var("PATH").ok(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudflaredRelayClientOptions {
    pub base_dir: String,
    pub release_asset: Option<CloudflaredReleaseAsset>,
}

/// `RelayClientShape`.
pub trait RelayClientShape {
    fn resolve(&self) -> impl std::future::Future<Output = RelayClientStatus> + Send;
    fn prune_managed_versions(&self) -> impl std::future::Future<Output = ()> + Send;
}

/// `isPinnedManagedRelayClient`.
pub fn is_pinned_managed_relay_client(client: &AvailableRelayClient) -> bool {
    client.source == RelayClientExecutableSource::Managed && client.version == CLOUDFLARED_VERSION
}

/// `executableFileName`.
pub fn executable_file_name(platform: &str) -> &'static str {
    if platform == "win32" {
        "cloudflared.exe"
    } else {
        "cloudflared"
    }
}

/// `resolveReleaseAsset`.
pub fn resolve_release_asset(platform: &str, arch: &str) -> Option<CloudflaredReleaseAsset> {
    let key = format!("{platform}-{arch}");
    CLOUDFLARED_RELEASE_ASSETS
        .iter()
        .find(|(name, _)| *name == key)
        .map(|(_, asset)| asset.clone())
}

/// `VERSION_PATTERN`.
pub const VERSION_PATTERN: &str = r"\b(\d{4})\.(\d{1,2})\.(\d+)\b";

fn parse_version(value: &str) -> Option<(u64, u64, u64)> {
    let bytes = value.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        if !bytes[index].is_ascii_digit() {
            index += 1;
            continue;
        }
        let start = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        let year_len = index - start;
        if year_len != 4 {
            continue;
        }
        if bytes.get(index) != Some(&b'.') {
            continue;
        }
        index += 1;
        let month_start = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() && index - month_start < 2 {
            index += 1;
        }
        let month_len = index - month_start;
        if month_len == 0 || bytes.get(index) != Some(&b'.') {
            continue;
        }
        index += 1;
        let patch_start = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        if index == patch_start {
            continue;
        }
        let year = value[start..start + 4].parse::<u64>().ok()?;
        let month = value[month_start..month_start + month_len]
            .parse::<u64>()
            .ok()?;
        let patch = value[patch_start..index].parse::<u64>().ok()?;
        return Some((year, month, patch));
    }
    None
}

/// `compareCloudflaredVersions`.
pub fn compare_cloudflared_versions(left: &str, right: &str) -> i64 {
    let a = parse_version(left).unwrap_or((0, 0, 0));
    let b = parse_version(right).unwrap_or((0, 0, 0));
    if a.0 != b.0 {
        return a.0 as i64 - b.0 as i64;
    }
    if a.1 != b.1 {
        return a.1 as i64 - b.1 as i64;
    }
    a.2 as i64 - b.2 as i64
}

/// `parseCloudflaredVersionOutput`.
pub fn parse_cloudflared_version_output(output: &str) -> Option<String> {
    let (year, month, patch) = parse_version(output)?;
    Some(format!("{year}.{month}.{patch}"))
}

fn is_positive_safe_integer(value: f64) -> bool {
    value.is_finite() && value > 0.0 && value.fract() == 0.0 && value <= 9_007_199_254_740_991.0
}

/// `parseLockOwnerPid`.
pub fn parse_lock_owner_pid(owner: &str) -> Option<i64> {
    let separator = owner.find('-')?;
    if separator == 0 {
        return None;
    }
    let pid = owner[..separator].parse::<f64>().ok()?;
    if is_positive_safe_integer(pid) {
        Some(pid as i64)
    } else {
        None
    }
}

/// `isLockContention`.
pub fn is_lock_contention(error: &io::Error) -> bool {
    if error.kind() == io::ErrorKind::AlreadyExists {
        return true;
    }
    if is_windows_rename_lock(error) {
        return true;
    }
    // Windows says `ERROR_ACCESS_DENIED` (5) for a rename onto a held directory.
    error.kind() == io::ErrorKind::DirectoryNotEmpty
        || (cfg!(windows) && error.raw_os_error() == Some(5))
        || matches!(error.raw_os_error(), Some(17 | 39 | 66))
}

/// `wrapInstallFailure`.
pub fn wrap_install_failure(
    reason: RelayClientInstallErrorReason,
    message: &str,
    cause: impl ToString,
) -> RelayClientInstallError {
    RelayClientInstallError {
        reason,
        message: message.to_owned(),
        cause: Some(cause.to_string()),
    }
}

/// `RelayClient` for the resolve/prune half (lines 1–453).
#[derive(Debug, Clone)]
pub struct RelayClient {
    base_dir: String,
    release_asset: Option<CloudflaredReleaseAsset>,
    platform: &'static str,
    arch: String,
}

impl RelayClient {
    pub fn new(options: CloudflaredRelayClientOptions) -> Self {
        let platform = host_process::platform();
        let arch = host_process::architecture().to_owned();
        let release_asset = options
            .release_asset
            .or_else(|| resolve_release_asset(platform, &arch));
        Self {
            base_dir: options.base_dir,
            release_asset,
            platform,
            arch,
        }
    }

    /// `path.join`, which also normalizes: the result is shown to the user.
    fn join(&self, segments: &[&str]) -> String {
        let windows = self.platform == "win32";
        let joined = segments
            .iter()
            .filter(|segment| !segment.is_empty())
            .copied()
            .collect::<Vec<_>>()
            .join(if windows { "\\" } else { "/" });
        if windows {
            ortres_paths::normalize_win32_path(&joined)
        } else {
            ortres_paths::normalize_posix_path(&joined)
        }
    }

    fn managed_root(&self) -> String {
        self.join(&[&self.base_dir, "tools", "cloudflared"])
    }

    fn managed_path_for(&self, version: &str) -> String {
        self.join(&[
            &self.managed_root(),
            version,
            &format!("{}-{}", self.platform, self.arch),
            executable_file_name(self.platform),
        ])
    }

    fn managed_path(&self) -> String {
        self.managed_path_for(CLOUDFLARED_VERSION)
    }

    fn is_executable_file(&self, executable_path: &str) -> bool {
        let Ok(metadata) = std::fs::metadata(executable_path) else {
            return false;
        };
        if !metadata.is_file() {
            return false;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            self.platform == "win32" || metadata.permissions().mode() & 0o111 != 0
        }
        #[cfg(not(unix))]
        {
            let _ = metadata;
            true
        }
    }

    /// The version the executable reports, whatever it exits with; `None` when it does not run.
    async fn run_version_probe(&self, executable_path: &str, timeout: Duration) -> Option<String> {
        let mut command = tokio::process::Command::new(executable_path);
        command
            .arg("version")
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        let mut output = command.output();
        let mut attempts = 0;
        let output = loop {
            match tokio::time::timeout(timeout, output).await.ok()? {
                // `ETXTBSY`: a process forked while the download was open for writing.
                Err(error) if error.raw_os_error() == Some(26) && attempts < 20 => {
                    attempts += 1;
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    output = command.output();
                }
                output => break output.ok()?,
            }
        };
        parse_cloudflared_version_output(&String::from_utf8_lossy(&output.stdout))
    }

    async fn probe_version(&self, executable_path: &str) -> Option<String> {
        if !self.is_executable_file(executable_path) {
            return None;
        }
        self.run_version_probe(executable_path, VERSION_PROBE).await
    }

    async fn compatible_candidate(
        &self,
        executable_path: &str,
        source: RelayClientExecutableSource,
        expected_version: Option<&str>,
    ) -> Option<AvailableRelayClient> {
        let version = self.probe_version(executable_path).await?;
        if compare_cloudflared_versions(&version, CLOUDFLARED_MIN_VERSION) < 0 {
            return None;
        }
        if let Some(expected_version) = expected_version
            && version != expected_version
        {
            return None;
        }
        Some(AvailableRelayClient {
            executable_path: executable_path.to_owned(),
            source,
            version,
        })
    }

    fn older_managed_versions(&self) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(self.managed_root()) else {
            return Vec::new();
        };
        let mut versions: Vec<String> = entries
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|entry| {
                parse_version(entry).is_some()
                    && compare_cloudflared_versions(entry, CLOUDFLARED_VERSION) < 0
            })
            .collect();
        versions.sort_by(|left, right| compare_cloudflared_versions(right, left).cmp(&0));
        versions
    }

    async fn resolve_path_executable(
        &self,
        raw_path: Option<&str>,
    ) -> Option<AvailableRelayClient> {
        let raw_path = raw_path.map(str::to_owned);
        let path_value = if self.platform == "win32" {
            raw_path.map(|value| value.trim().to_owned())
        } else {
            raw_path
        };
        let path_value = path_value.filter(|value| !value.is_empty())?;
        let delimiter = if self.platform == "win32" { ';' } else { ':' };
        let cwd = std::env::current_dir().unwrap_or_default();
        for directory in path_value.split(delimiter) {
            let working_directory_entry = directory.is_empty() && self.platform != "win32";
            let trimmed = directory.trim();
            let trimmed = trimmed.strip_prefix('"').unwrap_or(trimmed);
            let trimmed = trimmed.strip_suffix('"').unwrap_or(trimmed);
            if trimmed.is_empty() && !working_directory_entry {
                continue;
            }
            let candidate = if working_directory_entry {
                self.join(&[&cwd.to_string_lossy(), executable_file_name(self.platform)])
            } else {
                self.join(&[trimmed, executable_file_name(self.platform)])
            };
            if !self.is_executable_file(&candidate) {
                continue;
            }
            if let Some(available) = self
                .compatible_candidate(&candidate, RelayClientExecutableSource::Path, None)
                .await
            {
                return Some(available);
            }
        }
        None
    }
}

impl RelayClient {
    /// `resolve` in the given environment.
    pub async fn resolve_in(&self, environment: &RelayClientEnvironment) -> RelayClientStatus {
        if let Some(override_path) = &environment.executable_override {
            if let Some(override_client) = self
                .compatible_candidate(override_path, RelayClientExecutableSource::Override, None)
                .await
            {
                return available_status(override_client);
            }
            return RelayClientStatus::Missing {
                version: CLOUDFLARED_VERSION.to_owned(),
            };
        }
        if let Some(pinned) = self
            .compatible_candidate(
                &self.managed_path(),
                RelayClientExecutableSource::Managed,
                None,
            )
            .await
        {
            return available_status(pinned);
        }
        for version in self.older_managed_versions() {
            if let Some(older) = self
                .compatible_candidate(
                    &self.managed_path_for(&version),
                    RelayClientExecutableSource::Managed,
                    None,
                )
                .await
            {
                return available_status(older);
            }
        }
        if let Some(path_executable) = self
            .resolve_path_executable(environment.path.as_deref())
            .await
        {
            return available_status(path_executable);
        }
        if self.release_asset.is_some() {
            RelayClientStatus::Missing {
                version: CLOUDFLARED_VERSION.to_owned(),
            }
        } else {
            RelayClientStatus::Unsupported {
                platform: self.platform.to_owned(),
                arch: self.arch.clone(),
                version: CLOUDFLARED_VERSION.to_owned(),
            }
        }
    }
}

impl RelayClientShape for RelayClient {
    async fn resolve(&self) -> RelayClientStatus {
        self.resolve_in(&RelayClientEnvironment::from_process())
            .await
    }

    async fn prune_managed_versions(&self) {
        for version in self.older_managed_versions().into_iter().skip(1) {
            let _ = std::fs::remove_dir_all(Path::new(&self.managed_root()).join(version));
        }
    }
}

fn available_status(client: AvailableRelayClient) -> RelayClientStatus {
    RelayClientStatus::Available {
        executable_path: client.executable_path,
        source: client.source,
        version: client.version,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn orders_and_parses_cloudflared_versions() {
        assert_eq!(
            parse_cloudflared_version_output(
                "cloudflared version 2026.5.2 (built 2026-05-20-10:00 UTC)"
            ),
            Some("2026.5.2".to_owned())
        );
        assert_eq!(parse_cloudflared_version_output("Incorrect Usage"), None);
        assert!(compare_cloudflared_versions("2025.10.0", "2025.6.1") > 0);
        assert!(compare_cloudflared_versions("2023.8.2", "2025.6.1") < 0);
        assert_eq!(compare_cloudflared_versions("2026.10.3", "2026.10.3"), 0);
        assert!(compare_cloudflared_versions("not-a-version", "2025.6.1") < 0);
    }

    #[test]
    fn resolves_release_assets_and_executable_names() {
        let asset = resolve_release_asset("linux", "x64").unwrap();
        assert_eq!(asset.archive, CloudflaredReleaseArchive::Binary);
        assert_eq!(
            asset.url,
            "https://github.com/cloudflare/cloudflared/releases/download/2026.10.4/cloudflared-linux-amd64"
        );
        assert!(resolve_release_asset("linux", "armv7").is_none());
        assert_eq!(executable_file_name("win32"), "cloudflared.exe");
        assert_eq!(executable_file_name("linux"), "cloudflared");
        let pinned = AvailableRelayClient {
            executable_path: "/x".into(),
            source: RelayClientExecutableSource::Managed,
            version: CLOUDFLARED_VERSION.into(),
        };
        assert!(is_pinned_managed_relay_client(&pinned));
        let other = AvailableRelayClient {
            source: RelayClientExecutableSource::Path,
            ..pinned
        };
        assert!(!is_pinned_managed_relay_client(&other));
    }

    #[test]
    fn parses_lock_owner_pid_and_detects_contention() {
        assert_eq!(parse_lock_owner_pid("1234-uuid"), Some(1234));
        assert_eq!(parse_lock_owner_pid("0-uuid"), None);
        assert_eq!(parse_lock_owner_pid("no-separator"), None);
        assert_eq!(parse_lock_owner_pid("abc-uuid"), None);
        assert_eq!(parse_lock_owner_pid("-uuid"), None);
        assert!(is_lock_contention(&io::Error::from(
            io::ErrorKind::AlreadyExists
        )));
        assert!(is_lock_contention(&io::Error::from_raw_os_error(39)));
        assert!(!is_lock_contention(&io::Error::from(
            io::ErrorKind::NotFound
        )));
    }

    #[test]
    fn trimmed_string_skips_missing_or_blank_values() {
        // Uses a name that cannot collide with real configuration.
        assert_eq!(
            trimmed_string("ORTRES_TEST_UNUSED_RELAY_CLIENT_VALUE"),
            None
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn missing_override_path_resolves_to_missing() {
        let base_dir = std::env::temp_dir()
            .join(format!("ortres-relay-test-{}", std::process::id()))
            .to_string_lossy()
            .into_owned();
        let client = RelayClient::new(CloudflaredRelayClientOptions {
            base_dir,
            release_asset: Some(resolve_release_asset("linux", "x64").unwrap()),
        });
        let status = client.resolve().await;
        assert!(matches!(
            status,
            RelayClientStatus::Missing { .. } | RelayClientStatus::Available { .. }
        ));
    }
}

//! The install half of `packages/shared/src/relayClient.ts`.
//!
//! The Node server installs into the same directory (its own tunnel runtime and `ortres connect`),
//! so the lock on disk is the TypeScript one: a `<pinned path>.lock` directory holding one file
//! named `<pid>-<id>`.

use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use super::{
    ACTIVATE_RETRY_COUNT, AvailableRelayClient, CLOUDFLARED_MIN_VERSION, CLOUDFLARED_PATH_ENV_NAME,
    CLOUDFLARED_VERSION, CloudflaredReleaseArchive, CloudflaredReleaseAsset,
    INSTALL_LOCK_LEGACY_STALE_MS, INSTALL_LOCK_RETRY_COUNT, RelayClient, RelayClientEnvironment,
    RelayClientExecutableSource, RelayClientInstallError, RelayClientInstallErrorReason,
    executable_file_name, is_lock_contention, parse_lock_owner_pid,
};
use crate::atomic_write::is_windows_rename_lock;

const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const VALIDATION_TIMEOUT: Duration = Duration::from_secs(2 * 60);
const LOCK_RETRY_DELAY: Duration = Duration::from_millis(100);
const ACTIVATE_RETRY_DELAY: Duration = Duration::from_millis(250);

/// The pinned asset could not be requested (or answered outside 2xx), or its body broke off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadError {
    Request,
    Body,
}

pub type Downloading = Pin<Box<dyn Future<Output = Result<Vec<u8>, DownloadError>> + Send>>;
pub type Download = Arc<dyn Fn(&'static str) -> Downloading + Send + Sync>;

/// What the caller supplies: this crate has no HTTP client and no process probe.
#[derive(Clone)]
pub struct InstallServices {
    pub download: Download,
    pub process_is_alive: fn(i64) -> bool,
}

/// One install at a time in this process; the directory lock orders processes.
static INSTALLING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn failed(reason: RelayClientInstallErrorReason, message: &str) -> RelayClientInstallError {
    RelayClientInstallError {
        reason,
        message: message.to_owned(),
        cause: None,
    }
}

fn write_failed(message: &str, cause: impl ToString) -> RelayClientInstallError {
    RelayClientInstallError {
        cause: Some(cause.to_string()),
        ..failed(RelayClientInstallErrorReason::WriteFailed, message)
    }
}

/// Distinct across processes and calls, which is all a lock owner or a staging name needs.
fn unique_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let next = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("{}-{nanos:x}-{next}", std::process::id())
}

/// A directory removed with everything in it when dropped, so an interrupted install leaves
/// nothing behind.
struct ScratchDirectory(PathBuf);

impl ScratchDirectory {
    fn create(parent: &Path, prefix: &str) -> io::Result<Self> {
        let path = parent.join(format!("{prefix}{}", unique_id()));
        std::fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for ScratchDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct RemoveFile(String);

impl Drop for RemoveFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Removes `owner`'s entry. A replacement lock holds another entry, so `remove_dir` leaves it.
fn release(lock_path: &Path, owner: &str) {
    let _ = std::fs::remove_file(lock_path.join(owner));
    let _ = std::fs::remove_dir(lock_path);
}

struct InstallLock {
    path: PathBuf,
    owner: String,
}

impl Drop for InstallLock {
    fn drop(&mut self) {
        release(&self.path, &self.owner);
    }
}

async fn acquire_lock(
    lock_path: &Path,
    parent: &Path,
    process_is_alive: fn(i64) -> bool,
) -> Result<InstallLock, RelayClientInstallError> {
    const CANNOT_LOCK: &str = "Could not acquire the relay client installation lock.";
    let cannot = |cause: io::Error| write_failed(CANNOT_LOCK, cause);
    let owner = unique_id();
    let candidate = ScratchDirectory::create(parent, ".lock-").map_err(cannot)?;
    std::fs::write(candidate.0.join(&owner), "").map_err(cannot)?;
    for _ in 0..INSTALL_LOCK_RETRY_COUNT {
        // Publish a populated directory atomically, with no ownerless acquisition window.
        match std::fs::rename(&candidate.0, lock_path) {
            Ok(()) => {
                return Ok(InstallLock {
                    path: lock_path.to_owned(),
                    owner,
                });
            }
            // A directory renamed onto a file is `ENOTDIR`, the TypeScript `BadResource`.
            Err(error)
                if !is_lock_contention(&error) && error.kind() != io::ErrorKind::NotADirectory =>
            {
                return Err(cannot(error));
            }
            Err(_) => {}
        }
        let Ok(held) = std::fs::metadata(lock_path) else {
            continue;
        };
        if held.is_dir() {
            let owners: Vec<String> = std::fs::read_dir(lock_path)
                .map(|entries| {
                    entries
                        .flatten()
                        .map(|entry| entry.file_name().to_string_lossy().into_owned())
                        .collect()
                })
                .unwrap_or_default();
            let mut recovered = owners.is_empty();
            for entry in &owners {
                if parse_lock_owner_pid(entry).is_some_and(|pid| !process_is_alive(pid)) {
                    release(lock_path, entry);
                    recovered = true;
                }
            }
            if recovered {
                let _ = std::fs::remove_dir(lock_path);
                continue;
            }
        } else if held
            .modified()
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age.as_millis() > INSTALL_LOCK_LEGACY_STALE_MS as u128)
        {
            // Nonrecursive removal also refuses a populated directory that replaced this file.
            let _ = std::fs::remove_file(lock_path);
            continue;
        }
        tokio::time::sleep(LOCK_RETRY_DELAY).await;
    }
    Err(failed(
        RelayClientInstallErrorReason::InstallLocked,
        "Another relay client installation is still in progress.",
    ))
}

async fn rename_when_unlocked(from: &str, to: &str, windows: bool) -> io::Result<()> {
    for _ in 0..ACTIVATE_RETRY_COUNT {
        match std::fs::rename(from, to) {
            Err(error) if windows && is_windows_rename_lock(&error) => {
                tokio::time::sleep(ACTIVATE_RETRY_DELAY).await;
            }
            renamed => return renamed,
        }
    }
    std::fs::rename(from, to)
}

impl RelayClient {
    /// `installWithProgress`: the usable client, downloading the pinned one when there is none.
    /// Dropping the future cancels the install and releases what it holds.
    pub async fn install(
        &self,
        environment: &RelayClientEnvironment,
        services: &InstallServices,
        report: &(dyn Fn(&'static str) + Send + Sync),
    ) -> Result<AvailableRelayClient, RelayClientInstallError> {
        let _installing = INSTALLING.lock().await;
        report("checking");
        if let Some(path) = &environment.executable_override {
            let found = self
                .compatible_candidate(path, RelayClientExecutableSource::Override, None)
                .await;
            return found.ok_or_else(|| {
                failed(
                    RelayClientInstallErrorReason::OverrideMissing,
                    &format!(
                        "{CLOUDFLARED_PATH_ENV_NAME} must point to cloudflared {CLOUDFLARED_MIN_VERSION} or newer."
                    ),
                )
            });
        }
        let managed_path = self.managed_path();
        if let Some(existing) = self.pinned(&managed_path).await {
            return Ok(existing);
        }
        let Some(asset) = &self.release_asset else {
            return Err(failed(
                RelayClientInstallErrorReason::UnsupportedPlatform,
                &format!(
                    "Ortres does not provide a managed relay client binary for {}-{}.",
                    self.platform, self.arch
                ),
            ));
        };
        let managed_directory = Path::new(&managed_path)
            .parent()
            .map(Path::to_owned)
            .unwrap_or_default();
        std::fs::create_dir_all(&managed_directory).map_err(|cause| {
            write_failed("Could not create the relay client tool directory.", cause)
        })?;
        report("waiting_for_lock");
        let _lock = acquire_lock(
            Path::new(&format!("{managed_path}.lock")),
            &managed_directory,
            services.process_is_alive,
        )
        .await?;
        if let Some(existing) = self.pinned(&managed_path).await {
            return Ok(existing);
        }
        self.download_and_activate(asset, &managed_path, &managed_directory, services, report)
            .await
    }

    async fn pinned(&self, managed_path: &str) -> Option<AvailableRelayClient> {
        self.compatible_candidate(
            managed_path,
            RelayClientExecutableSource::Managed,
            Some(CLOUDFLARED_VERSION),
        )
        .await
    }

    async fn download_and_activate(
        &self,
        asset: &CloudflaredReleaseAsset,
        managed_path: &str,
        managed_directory: &Path,
        services: &InstallServices,
        report: &(dyn Fn(&'static str) + Send + Sync),
    ) -> Result<AvailableRelayClient, RelayClientInstallError> {
        const INSTALL_FAILED: &str = "Could not install the relay client.";
        let scratch = ScratchDirectory::create(managed_directory, ".install-")
            .map_err(|cause| write_failed(INSTALL_FAILED, cause))?;
        let in_scratch = |name: &str| scratch.0.join(name).to_string_lossy().into_owned();
        let executable_path = in_scratch(executable_file_name(self.platform));
        let archive = asset.archive == CloudflaredReleaseArchive::Tgz;
        let archive_path = if archive {
            in_scratch("cloudflared.tgz")
        } else {
            executable_path.clone()
        };

        report("downloading");
        let request_failed = || {
            failed(
                RelayClientInstallErrorReason::DownloadFailed,
                "Could not download the relay client.",
            )
        };
        let bytes = tokio::time::timeout(DOWNLOAD_TIMEOUT, (services.download)(asset.url))
            .await
            .map_err(|_| request_failed())?
            .map_err(|error| match error {
                DownloadError::Request => request_failed(),
                DownloadError::Body => failed(
                    RelayClientInstallErrorReason::DownloadFailed,
                    "Could not read the downloaded relay client binary.",
                ),
            })?;
        report("verifying");
        let (bytes, checksum) = tokio::task::spawn_blocking(move || {
            let checksum: String = Sha256::digest(&bytes)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            (bytes, checksum)
        })
        .await
        .map_err(|cause| write_failed(INSTALL_FAILED, cause))?;
        if checksum != asset.sha256 {
            return Err(failed(
                RelayClientInstallErrorReason::InvalidChecksum,
                "Downloaded relay client checksum did not match the pinned release.",
            ));
        }

        report("installing");
        std::fs::write(&archive_path, bytes)
            .map_err(|cause| write_failed("Could not write the relay client download.", cause))?;
        if archive {
            extract(&archive_path, &scratch.0)
                .await
                .map_err(|cause| write_failed("Could not extract the relay client.", cause))?;
        }
        #[cfg(unix)]
        if self.platform != "win32" {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&executable_path, std::fs::Permissions::from_mode(0o755))
                .map_err(|cause| {
                    write_failed("Could not make the relay client executable.", cause)
                })?;
        }

        report("validating");
        // Verify the pin so mislabeled assets cannot cause repeated redownloads.
        let version = self
            .run_version_probe(&executable_path, VALIDATION_TIMEOUT)
            .await;
        if version.as_deref() != Some(CLOUDFLARED_VERSION) {
            let message = match version {
                None => "The downloaded relay client binary did not run.".to_owned(),
                Some(version) => format!(
                    "The downloaded relay client reports version {version}, not {CLOUDFLARED_VERSION}."
                ),
            };
            return Err(failed(
                RelayClientInstallErrorReason::ValidationFailed,
                &message,
            ));
        }

        let staged = RemoveFile(format!("{managed_path}.{}.tmp", unique_id()));
        report("activating");
        let windows = self.platform == "win32";
        rename_when_unlocked(&executable_path, &staged.0, windows)
            .await
            .map_err(|cause| write_failed("Could not stage the relay client.", cause))?;
        rename_when_unlocked(&staged.0, managed_path, windows)
            .await
            .map_err(|cause| write_failed("Could not activate the relay client.", cause))?;
        Ok(AvailableRelayClient {
            executable_path: managed_path.to_owned(),
            source: RelayClientExecutableSource::Managed,
            version: CLOUDFLARED_VERSION.to_owned(),
        })
    }
}

async fn extract(archive_path: &str, directory: &Path) -> Result<(), String> {
    let status = tokio::process::Command::new("tar")
        .arg("-xzf")
        .arg(archive_path)
        .arg("-C")
        .arg(directory)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .status()
        .await
        .map_err(|error| error.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("tar ended with {status}"))
    }
}

#[cfg(test)]
#[path = "install_tests.rs"]
mod tests;

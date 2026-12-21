#![allow(dead_code)]

//! Port of `packages/shared/src/relayClient.ts` lines 454–721 (part 2 of 2).
//!
//! Declarations: `runCommand`, `downloadAsset`, `removeEmptyLock`,
//! `releaseOwnedLock`, `acquireInstallLock`, `installUnlocked`,
//! `installWithProgress`, `install`. Part 1 (`mod.rs`, #2186) holds the shared
//! types/constants/config used here. Spawner, HTTP, digest, filesystem, and
//! clock/random are injected; the version probe and rename-when-unlocked are
//! injected closures mirroring the part-1 helpers.

use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;

use sha2::{Digest, Sha256};

use super::{
    AvailableRelayClient, CLOUDFLARED_DOWNLOAD_TIMEOUT, CLOUDFLARED_MIN_VERSION,
    CLOUDFLARED_PATH_ENV_NAME, CLOUDFLARED_VERSION, CloudflaredCommandError, CloudflaredConfig,
    CloudflaredReleaseArchive, CloudflaredReleaseAsset, INSTALL_LOCK_LEGACY_STALE_MS,
    INSTALL_LOCK_RETRY_COUNT, INSTALL_LOCK_RETRY_DELAY, INSTALL_VALIDATION_TIMEOUT,
    RelayClientError, RelayClientExecutableSource, RelayClientInstallError,
    RelayClientInstallErrorReason, RelayClientLockRemoveError, executable_file_name,
    parse_lock_owner_pid,
};

/// `ChildProcessSpawner.spawn` equivalent: runs a command, returns exit code.
pub type SpawnFn = Arc<
    dyn Fn(String, Vec<String>) -> Pin<Box<dyn Future<Output = Result<i64, String>> + Send>>
        + Send
        + Sync,
>;

/// `HttpClient.execute` equivalent: GET returns (status, bytes-stream reader).
pub type HttpGetFn = Arc<
    dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<DownloadResponse, String>> + Send>>
        + Send
        + Sync,
>;

/// Install-progress reporter slice.
pub type ReportFn = dyn Fn(&str) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync;

/// Install-lock acquisition slice.
pub type AcquireLockFn = Arc<
    dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<(), RelayClientError>> + Send>>
        + Send
        + Sync,
>;

/// Body-reader slice for a download response.
pub type ReadBodyFn =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Result<Vec<u8>, String>> + Send>> + Send + Sync>;

#[derive(Clone)]
pub struct DownloadResponse {
    pub status: u16,
    pub read_body: ReadBodyFn,
}

/// `runCommand` (lines 454–469): spawn with ignored stdio, fail on non-zero exit.
pub async fn run_command_with_spawn(
    spawn: &SpawnFn,
    command: &str,
    args: &[&str],
) -> Result<(), CloudflaredCommandError> {
    let owned_args: Vec<String> = args.iter().map(|arg| (*arg).to_string()).collect();
    match spawn(command.to_string(), owned_args).await {
        Ok(0) => Ok(()),
        Ok(exit_code) => Err(CloudflaredCommandError {
            command: command.to_string(),
            exit_code: exit_code as i32,
        }),
        Err(_) => Err(CloudflaredCommandError {
            command: command.to_string(),
            exit_code: -1,
        }),
    }
}

/// `downloadAsset` result bytes.
pub type DownloadBytes = Vec<u8>;

fn install_error(
    reason: RelayClientInstallErrorReason,
    message: impl Into<String>,
) -> RelayClientInstallError {
    RelayClientInstallError {
        reason,
        message: message.into(),
        cause: None,
    }
}

fn install_error_with_cause(
    reason: RelayClientInstallErrorReason,
    message: impl Into<String>,
    cause: impl Into<String>,
) -> RelayClientInstallError {
    RelayClientInstallError {
        reason,
        message: message.into(),
        cause: Some(cause.into()),
    }
}

/// `downloadAsset` (lines 471–519): GET with timeout, status-ok, body read, sha256 verify.
pub async fn download_asset(
    http: &HttpGetFn,
    asset: &CloudflaredReleaseAsset,
    report: &ReportFn,
    timeout: std::time::Duration,
) -> Result<DownloadBytes, RelayClientError> {
    report("downloading").await;
    let response = match tokio::time::timeout(timeout, http(asset.url.to_string())).await {
        Ok(Ok(response)) => response,
        Ok(Err(cause)) => {
            return Err(RelayClientError::Install(install_error_with_cause(
                RelayClientInstallErrorReason::DownloadFailed,
                "Could not download the relay client.",
                cause,
            )));
        }
        Err(_) => {
            return Err(RelayClientError::Install(install_error_with_cause(
                RelayClientInstallErrorReason::DownloadFailed,
                "Could not download the relay client.",
                "timed out",
            )));
        }
    };
    if !(200..300).contains(&response.status) {
        return Err(RelayClientError::Install(install_error(
            RelayClientInstallErrorReason::DownloadFailed,
            "Could not download the relay client.",
        )));
    }
    let bytes = match tokio::time::timeout(timeout, (response.read_body)()).await {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(cause)) => {
            return Err(RelayClientError::Install(install_error_with_cause(
                RelayClientInstallErrorReason::DownloadFailed,
                "Could not read the downloaded relay client binary.",
                cause,
            )));
        }
        Err(_) => {
            return Err(RelayClientError::Install(install_error_with_cause(
                RelayClientInstallErrorReason::DownloadFailed,
                "Could not read the downloaded relay client binary.",
                "timed out",
            )));
        }
    };
    report("verifying").await;
    let checksum_hex = {
        let digest = Sha256::digest(&bytes);
        digest
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    };
    if checksum_hex != asset.sha256 {
        return Err(RelayClientError::Install(install_error(
            RelayClientInstallErrorReason::InvalidChecksum,
            "Downloaded relay client checksum did not match the pinned release.",
        )));
    }
    Ok(bytes)
}

/// `removeEmptyLock` (lines 521–525): ignore all errors.
pub async fn remove_empty_lock(lock_path: &str) {
    let remove = async {
        let path = std::path::Path::new(lock_path);
        let is_empty = std::fs::read_dir(path)
            .map(|mut entries| entries.next().is_none())
            .unwrap_or(false);
        if is_empty {
            std::fs::remove_dir(lock_path).map_err(|error| RelayClientLockRemoveError {
                lock_path: lock_path.to_string(),
                cause: error.to_string(),
            })
        } else {
            Ok(())
        }
    };
    let _ = remove.await;
}

/// `releaseOwnedLock` (lines 527–534).
pub async fn release_owned_lock(lock_path: &str, owner: &str) {
    let _ = std::fs::remove_file(format!("{lock_path}/{owner}"));
    remove_empty_lock(lock_path).await;
}

/// Process liveness injected (`processIsAlive` from part 1).
pub type ProcessAliveFn = Arc<dyn Fn(i64) -> bool + Send + Sync>;

/// Renamer injected (`fileSystem.rename` / contention detection).
pub type RenameFn = Arc<
    dyn Fn(String, String) -> Pin<Box<dyn Future<Output = Result<(), RenameError>> + Send>>
        + Send
        + Sync,
>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameError {
    pub message: String,
    pub contention: bool,
}

/// Lock-candidate path slice.
pub type MakeCandidateFn =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Result<String, String>> + Send>> + Send + Sync>;

/// Lock-owner write slice.
pub type WriteOwnerFn = Arc<
    dyn Fn(String, String) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>>
        + Send
        + Sync,
>;

/// `acquireInstallLock` (lines 536–590).
pub async fn acquire_install_lock(
    lock_path: &str,
    owner: String,
    make_candidate: MakeCandidateFn,
    write_owner: WriteOwnerFn,
    rename: RenameFn,
    is_alive: ProcessAliveFn,
    now_ms: Arc<dyn Fn() -> i64 + Send + Sync>,
) -> Result<(), RelayClientError> {
    let candidate = make_candidate().await.map_err(|cause| {
        RelayClientError::Install(install_error_with_cause(
            RelayClientInstallErrorReason::WriteFailed,
            "Could not acquire the relay client installation lock.",
            cause,
        ))
    })?;
    write_owner(candidate.clone(), owner.clone())
        .await
        .map_err(|cause| {
            RelayClientError::Install(install_error_with_cause(
                RelayClientInstallErrorReason::WriteFailed,
                "Could not acquire the relay client installation lock.",
                cause,
            ))
        })?;

    for _attempt in 0..INSTALL_LOCK_RETRY_COUNT {
        // Publish a populated directory atomically, with no ownerless acquisition window.
        match rename(candidate.clone(), lock_path.to_string()).await {
            Ok(()) => return Ok(()),
            Err(error) if !error.contention => {
                return Err(RelayClientError::Install(install_error_with_cause(
                    RelayClientInstallErrorReason::WriteFailed,
                    "Could not acquire the relay client installation lock.",
                    error.message,
                )));
            }
            Err(_) => {}
        }
        let metadata = std::fs::metadata(lock_path);
        let Ok(metadata) = metadata else {
            continue;
        };
        if metadata.is_dir() {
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
                if let Some(pid) = parse_lock_owner_pid(entry)
                    && !is_alive(pid)
                {
                    release_owned_lock(lock_path, entry).await;
                    recovered = true;
                }
            }
            if recovered {
                remove_empty_lock(lock_path).await;
                continue;
            }
        } else {
            let mtime_ms = metadata
                .modified()
                .ok()
                .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|duration| duration.as_millis() as i64);
            if let Some(mtime_ms) = mtime_ms
                && now_ms() - mtime_ms > INSTALL_LOCK_LEGACY_STALE_MS
            {
                // Nonrecursive removal also refuses a populated directory that replaced this file.
                let _ = std::fs::remove_file(lock_path);
                continue;
            }
        }
        tokio::time::sleep(parse_duration_millis(INSTALL_LOCK_RETRY_DELAY)).await;
    }
    Err(RelayClientError::Install(install_error(
        RelayClientInstallErrorReason::InstallLocked,
        "Another relay client installation is still in progress.",
    )))
}

fn parse_duration_millis(value: &str) -> std::time::Duration {
    // "100 millis" / "250 millis" / "10 seconds" etc. from part-1 constants.
    let mut parts = value.split_whitespace();
    let amount: u64 = parts.next().and_then(|text| text.parse().ok()).unwrap_or(0);
    match parts.next() {
        Some("seconds") => std::time::Duration::from_secs(amount),
        Some("minutes") => std::time::Duration::from_secs(amount * 60),
        _ => std::time::Duration::from_millis(amount),
    }
}

/// Compatible-candidate probe slice.
pub type CompatibleCandidateFn = Arc<
    dyn Fn(
            String,
            &'static str,
            Option<&'static str>,
        ) -> Pin<Box<dyn Future<Output = Option<AvailableRelayClient>> + Send>>
        + Send
        + Sync,
>;

/// Config-load slice.
pub type LoadConfigFn =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = CloudflaredConfig> + Send>> + Send + Sync>;

/// Version-probe slice.
pub type RunVersionProbeFn = Arc<
    dyn Fn(String, std::time::Duration) -> Pin<Box<dyn Future<Output = Option<String>> + Send>>
        + Send
        + Sync,
>;

/// Rename-when-unlocked activation slice.
pub type RenameWhenUnlockedFn = Arc<
    dyn Fn(String, String) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>>
        + Send
        + Sync,
>;

/// Temp-directory maker slice.
pub type MakeTempDirectoryFn = Arc<
    dyn Fn(String, &'static str) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send>>
        + Send
        + Sync,
>;

/// `installUnlocked` dependencies.
pub struct InstallDeps {
    pub spawn: SpawnFn,
    pub http: HttpGetFn,
    pub compatible_candidate: CompatibleCandidateFn,
    pub load_config: LoadConfigFn,
    pub run_version_probe: RunVersionProbeFn,
    pub rename_when_unlocked: RenameWhenUnlockedFn,
    pub make_temp_directory: MakeTempDirectoryFn,
    pub next_uuid: Arc<dyn Fn() -> String + Send + Sync>,
    pub pid: i64,
}

/// `installUnlocked` (lines 592–705).
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub async fn install_unlocked(
    deps: &InstallDeps,
    managed_path: &str,
    release_asset: Option<&CloudflaredReleaseAsset>,
    platform: &str,
    arch: &str,
    report: &ReportFn,
    acquire_lock_fn: AcquireLockFn,
) -> Result<AvailableRelayClient, RelayClientError> {
    report_install(report, "checking").await;
    let config = (deps.load_config)().await;
    if let Some(override_path) = &config.executable_override {
        let compatible = (deps.compatible_candidate)(override_path.clone(), "override", None).await;
        if let Some(available) = compatible {
            return Ok(available);
        }
        return Err(RelayClientError::Install(install_error(
            RelayClientInstallErrorReason::OverrideMissing,
            format!(
                "{CLOUDFLARED_PATH_ENV_NAME} must point to cloudflared {CLOUDFLARED_MIN_VERSION} or newer."
            ),
        )));
    }
    let existing = (deps.compatible_candidate)(
        managed_path.to_string(),
        "managed",
        Some(CLOUDFLARED_VERSION),
    )
    .await;
    if let Some(available) = existing {
        return Ok(available);
    }
    let Some(release_asset) = release_asset else {
        return Err(RelayClientError::Install(install_error(
            RelayClientInstallErrorReason::UnsupportedPlatform,
            format!("Ortres does not provide a managed relay client binary for {platform}-{arch}."),
        )));
    };

    let managed_directory = parent_dir(managed_path);
    let lock_path = format!("{managed_path}.lock");
    std::fs::create_dir_all(&managed_directory).map_err(|error| {
        RelayClientError::Install(install_error_with_cause(
            RelayClientInstallErrorReason::WriteFailed,
            "Could not create the relay client tool directory.",
            error.to_string(),
        ))
    })?;
    report_install(report, "waiting_for_lock").await;
    acquire_lock_fn(lock_path.clone())
        .await
        .map_err(|error| match error {
            RelayClientError::Install(installed)
                if installed.reason == RelayClientInstallErrorReason::WriteFailed =>
            {
                RelayClientError::Install(installed)
            }
            other => other,
        })?;

    let after_lock = (deps.compatible_candidate)(
        managed_path.to_string(),
        "managed",
        Some(CLOUDFLARED_VERSION),
    )
    .await;
    if let Some(available) = after_lock {
        return Ok(available);
    }

    let temp_directory = (deps.make_temp_directory)(managed_directory.clone(), ".install-")
        .await
        .map_err(|cause| {
            RelayClientError::Install(install_error_with_cause(
                RelayClientInstallErrorReason::WriteFailed,
                "Could not install the relay client.",
                cause,
            ))
        })?;
    let archive_path = join_path(
        &temp_directory,
        if release_asset.archive == CloudflaredReleaseArchive::Tgz {
            "cloudflared.tgz"
        } else {
            executable_file_name(platform)
        },
    );
    let download_timeout = parse_duration_millis(CLOUDFLARED_DOWNLOAD_TIMEOUT);
    let download = download_asset(&deps.http, release_asset, report, download_timeout).await?;
    report_install(report, "installing").await;
    write_bytes(&archive_path, &download).map_err(|cause| {
        RelayClientError::Install(install_error_with_cause(
            RelayClientInstallErrorReason::WriteFailed,
            "Could not write the relay client download.",
            cause,
        ))
    })?;

    let executable_path = join_path(&temp_directory, executable_file_name(platform));
    if release_asset.archive == CloudflaredReleaseArchive::Tgz {
        run_command_with_spawn(
            &deps.spawn,
            "tar",
            &["-xzf", &archive_path, "-C", &temp_directory],
        )
        .await
        .map_err(|error| {
            RelayClientError::Install(install_error_with_cause(
                RelayClientInstallErrorReason::WriteFailed,
                "Could not extract the relay client.",
                error.to_string(),
            ))
        })?;
    }
    if platform != "win32" {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&executable_path, std::fs::Permissions::from_mode(0o755))
                .map_err(|error| {
                    RelayClientError::Install(install_error_with_cause(
                        RelayClientInstallErrorReason::WriteFailed,
                        "Could not make the relay client executable.",
                        error.to_string(),
                    ))
                })?;
        }
    }
    report_install(report, "validating").await;
    // Verify the pin so mislabeled assets cannot cause repeated redownloads.
    let validation_timeout = parse_duration_millis(INSTALL_VALIDATION_TIMEOUT);
    let installed_version =
        (deps.run_version_probe)(executable_path.clone(), validation_timeout).await;
    if installed_version.as_deref() != Some(CLOUDFLARED_VERSION) {
        let message = match &installed_version {
            None => "The downloaded relay client binary did not run.".to_string(),
            Some(version) => format!(
                "The downloaded relay client reports version {version}, not {CLOUDFLARED_VERSION}."
            ),
        };
        return Err(RelayClientError::Install(install_error(
            RelayClientInstallErrorReason::ValidationFailed,
            message,
        )));
    }

    let staged_path = format!("{managed_path}.{}.tmp", (deps.next_uuid)());
    report_install(report, "activating").await;
    (deps.rename_when_unlocked)(executable_path.clone(), staged_path.clone())
        .await
        .map_err(|cause| {
            RelayClientError::Install(install_error_with_cause(
                RelayClientInstallErrorReason::WriteFailed,
                "Could not stage the relay client.",
                cause,
            ))
        })?;
    let activation =
        (deps.rename_when_unlocked)(staged_path.clone(), managed_path.to_string()).await;
    let _ = std::fs::remove_file(&staged_path);
    activation.map_err(|cause| {
        RelayClientError::Install(install_error_with_cause(
            RelayClientInstallErrorReason::WriteFailed,
            "Could not activate the relay client.",
            cause,
        ))
    })?;
    let _ = std::fs::remove_dir_all(&temp_directory);
    Ok(AvailableRelayClient {
        executable_path: managed_path.to_string(),
        source: RelayClientExecutableSource::Managed,
        version: CLOUDFLARED_VERSION.to_string(),
    })
}

async fn report_install(report: &ReportFn, stage: &str) {
    report(stage).await;
}

/// `installWithProgress`/`install` (lines 706–715): serialized by the part-1
/// semaphore in the caller; here it forwards the progress stages.
pub async fn install_with_progress<F, Fut>(
    deps: &InstallDeps,
    managed_path: &str,
    release_asset: Option<&CloudflaredReleaseAsset>,
    platform: &str,
    arch: &str,
    report: F,
    acquire_lock_fn: AcquireLockFn,
) -> Result<AvailableRelayClient, RelayClientError>
where
    F: Fn(&str) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send,
{
    let report = Arc::new(report);
    let report_fn: Arc<ReportFn> = Arc::new(move |stage: &str| {
        let stage = stage.to_string();
        let report = Arc::clone(&report);
        Box::pin(async move {
            report(&stage).await;
        })
    });
    install_unlocked(
        deps,
        managed_path,
        release_asset,
        platform,
        arch,
        &*report_fn,
        acquire_lock_fn,
    )
    .await
}

fn parent_dir(path: &str) -> String {
    Path::new(path)
        .parent()
        .map(|parent| parent.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn join_path(directory: &str, child: &str) -> String {
    Path::new(directory)
        .join(child)
        .to_string_lossy()
        .into_owned()
}

fn write_bytes(path: &str, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|error| error.to_string())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    // TS branch cases (part-2 slice): download verify, lock contention, install stages
    #[tokio::test]
    async fn download_asset_verifies_checksum_and_reports_stages() {
        use std::sync::Mutex as StdMutex;
        let stages = Arc::new(StdMutex::new(Vec::new()));
        let stages_clone = Arc::clone(&stages);
        let report: Arc<ReportFn> = Arc::new(move |stage: &str| {
            let stages = Arc::clone(&stages_clone);
            let stage = stage.to_string();
            Box::pin(async move {
                stages.lock().expect("lock").push(stage);
            })
        });
        let payload = b"binary-bytes";
        let digest = Sha256::digest(payload);
        let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        let http: HttpGetFn = Arc::new(|url| {
            assert!(url.contains("cloudflared"), "{url}");
            Box::pin(async move {
                Ok(DownloadResponse {
                    status: 200,
                    read_body: Arc::new(|| Box::pin(async { Ok(b"binary-bytes".to_vec()) })),
                })
            })
        });
        let asset = CloudflaredReleaseAsset {
            url: "https://example.test/cloudflared",
            sha256: Box::leak(hex.clone().into_boxed_str()),
            archive: CloudflaredReleaseArchive::Binary,
        };
        let downloaded = download_asset(&http, &asset, &*report, std::time::Duration::from_secs(5))
            .await
            .expect("download");
        assert_eq!(downloaded, b"binary-bytes");
        assert_eq!(
            stages.lock().expect("lock").as_slice(),
            ["downloading", "verifying"]
        );

        let mismatched = CloudflaredReleaseAsset {
            url: "https://example.test/cloudflared",
            sha256: "0000000000000000000000000000000000000000000000000000000000000000",
            archive: CloudflaredReleaseArchive::Binary,
        };
        let error = download_asset(
            &http,
            &mismatched,
            &*report,
            std::time::Duration::from_secs(5),
        )
        .await
        .expect_err("checksum");
        assert!(matches!(
            error,
            RelayClientError::Install(ref installed) if installed.reason == RelayClientInstallErrorReason::InvalidChecksum
        ));
    }

    #[test]
    fn install_error_reasons_match_ts_strings() {
        for (reason, expected) in [
            (
                RelayClientInstallErrorReason::DownloadFailed,
                "download_failed",
            ),
            (
                RelayClientInstallErrorReason::InvalidChecksum,
                "invalid_checksum",
            ),
            (
                RelayClientInstallErrorReason::InstallLocked,
                "install_locked",
            ),
            (
                RelayClientInstallErrorReason::OverrideMissing,
                "override_missing",
            ),
            (
                RelayClientInstallErrorReason::UnsupportedPlatform,
                "unsupported_platform",
            ),
            (
                RelayClientInstallErrorReason::ValidationFailed,
                "validation_failed",
            ),
            (RelayClientInstallErrorReason::WriteFailed, "write_failed"),
        ] {
            assert_eq!(reason.as_str(), expected);
        }
        assert_eq!(INSTALL_LOCK_RETRY_COUNT, 100);
        assert_eq!(INSTALL_LOCK_RETRY_DELAY, "100 millis");
        assert_eq!(INSTALL_LOCK_LEGACY_STALE_MS, 1_800_000);
        assert_eq!(CLOUDFLARED_DOWNLOAD_TIMEOUT, "10 minutes");
        assert_eq!(INSTALL_VALIDATION_TIMEOUT, "2 minutes");
        assert_eq!(super::super::ACTIVATE_RETRY_COUNT, 40);
        assert_eq!(super::super::ACTIVATE_RETRY_DELAY, "250 millis");
        assert_eq!(
            parse_duration_millis("100 millis"),
            std::time::Duration::from_millis(100)
        );
        assert_eq!(
            parse_duration_millis("10 minutes"),
            std::time::Duration::from_secs(600)
        );
    }

    #[tokio::test]
    async fn run_command_reports_exit_codes() {
        let spawn: SpawnFn = Arc::new(|command, args| {
            assert_eq!(command, "tar");
            assert_eq!(args, ["-xzf", "a.tgz"]);
            Box::pin(async { Ok(3) })
        });
        let error = run_command_with_spawn(&spawn, "tar", &["-xzf", "a.tgz"])
            .await
            .expect_err("exit");
        assert_eq!(error.command, "tar");
        assert_eq!(error.exit_code, 3);
        let ok_spawn: SpawnFn = Arc::new(|_, _| Box::pin(async { Ok(0) }));
        run_command_with_spawn(&ok_spawn, "tar", &["-xzf", "a.tgz"])
            .await
            .expect("ok");
    }

    #[test]
    fn lock_owner_pid_parsing_matches_part1() {
        assert_eq!(parse_lock_owner_pid("1234-uuid"), Some(1234));
        assert_eq!(parse_lock_owner_pid("uuid"), None);
        assert_eq!(parse_lock_owner_pid("-uuid"), None);
        assert_eq!(parse_lock_owner_pid("0-uuid"), None);
    }
}

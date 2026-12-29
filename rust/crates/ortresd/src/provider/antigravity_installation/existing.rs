#![allow(dead_code)]

//! Port of `apps/server/src/provider/AntigravityInstallation.ts` lines 918–1369: `install`,
//! which downloads, verifies, publishes and repairs a release, `refreshRelease` and `start`.

use super::super::runtime_hold::HeldRuntime;
use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt as _;
use ortres_shared::cli_release::cli_archive_tar_command;
use ortres_shared::js_text::js_trim;
use ortres_shared::node_runtime::{
    HostProcess, NodeRuntimeFeature, node_runtime_unavailable_message, resolve_node_executable,
};
use ortres_shared::semver::compare_semver_versions;
use serde_json::Value;
use sha2::{Digest as _, Sha512};
use tokio::sync::Notify;
use tokio::time::error::Elapsed;

use super::super::codex_installation::{HttpClientError, is_running, lock};
use super::cleanup::TempDirectory;
use super::invalid_record::InspectedRelease;
use super::{
    ActiveRelease, AntigravityExecutable, AntigravityInstallation, AntigravityInstallationError,
    AntigravitySource, DRIVER, FREE_SPACE_MARGIN, InstalledExecutable, InstalledRelease,
    MAX_DOWNLOAD_BYTES, MAX_EXECUTABLE_BYTES, ProviderInstallPhase, ProviderInstallState,
    RELEASE_RECORD, RunningInstall, UPDATE_CHECK_INTERVAL, chmod, encode_active_release,
    encode_installed_release, installation_error, is_symlink, wrap_failure,
};
use crate::antigravity_cli_release::{
    ANTIGRAVITY_CLI_MANIFEST_BASE, AntigravityCliReleaseAsset, antigravity_cli_target,
    parse_antigravity_cli_release,
};
use crate::process_runner::ChildProcessHandle;

const PROGRESS_INTERVAL_MS: i64 = 250;
const MANIFEST_TIMEOUT: Duration = Duration::from_secs(10);
const FORCE_KILL_AFTER_MS: u64 = 1_000;
const NOT_ACTIVATED: &str = "Could not activate Antigravity. The previous runtime is unchanged. Check for locked files and try again.";
const NOT_PUBLISHED: &str =
    "Could not publish the Antigravity runtime. The previous release is unchanged. Try again.";

/// Publishes how an installation ended and frees its place, also when its task is dropped.
struct InstallExit {
    installation: Arc<AntigravityInstallation>,
    operation_id: String,
    /// `None` while it runs, and when it was cancelled.
    ended: Option<Result<(), AntigravityInstallationError>>,
}

impl Drop for InstallExit {
    fn drop(&mut self) {
        let failure = match self.ended.take() {
            Some(Ok(())) => None,
            Some(Err(error)) => Some((ProviderInstallPhase::Failed, error.detail)),
            None if std::thread::panicking() => Some((
                ProviderInstallPhase::Failed,
                "Could not finish the Antigravity installation. Check disk space and directory access."
                    .to_owned(),
            )),
            None => Some((
                ProviderInstallPhase::Cancelled,
                "Installation cancelled. The previous runtime is unchanged.".to_owned(),
            )),
        };
        if let Some((phase, message)) = failure {
            self.installation.state.send_modify(|state| {
                if state.operation_id.as_ref() == Some(&self.operation_id)
                    && state.phase != ProviderInstallPhase::Succeeded
                {
                    state.phase = phase;
                    state.message = Some(message);
                }
            });
        }
        let ended = lock(&self.installation.running)
            .take_if(|running| running.operation_id == self.operation_id);
        drop(ended);
    }
}

/// Opens a file that must not exist yet.
fn create_new(path: &Path, mode: u32) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(mode);
    }
    #[cfg(not(unix))]
    let _ = mode;
    options.open(path)
}

/// `fs.writeFileString(path, contents, { flag: "wx", mode: 0o600 })`.
fn write_new(path: &Path, contents: &str) -> std::io::Result<()> {
    create_new(path, 0o600)?.write_all(contents.as_bytes())
}

/// Whether anything is at `path`, a link that leads nowhere included.
pub(super) fn is_present(path: &Path) -> std::io::Result<bool> {
    Ok(is_symlink(path) || path.try_exists()?)
}

fn not_held() -> AntigravityInstallationError {
    installation_error("activate", NOT_ACTIVATED, None)
}

fn executable_name(asset: &AntigravityCliReleaseAsset) -> &str {
    asset.executable["name"].as_str().unwrap_or_default()
}

/// Release IDs are 64 hex characters, so a release is named by its SHA-512's prefix.
fn release_id_of(asset: &AntigravityCliReleaseAsset) -> &str {
    asset.sha512.get(..64).unwrap_or(&asset.sha512)
}

fn process_failure(cause: Value) -> anyhow::Error {
    anyhow::anyhow!("{cause}")
}

async fn drain_errors(child: &dyn ChildProcessHandle) -> anyhow::Result<()> {
    let mut stderr = child.stderr();
    while let Some(chunk) = stderr.next().await {
        chunk.map_err(process_failure)?;
    }
    Ok(())
}

impl AntigravityInstallation {
    fn report(&self, phase: ProviderInstallPhase, message: &str) {
        self.state.send_modify(|state| {
            state.phase = phase;
            state.message = Some(message.to_owned());
        });
    }

    fn report_installed(&self, version: &str) {
        self.state.send_modify(|state| {
            state.phase = ProviderInstallPhase::Succeeded;
            state.installed_version = Some(version.to_owned());
            state.message = None;
        });
    }

    fn require_node(&self) -> Result<(), AntigravityInstallationError> {
        let process = HostProcess {
            platform: self.services.platform.clone(),
            ..self.options.host.process.clone()
        };
        let feature = NodeRuntimeFeature::Antigravity;
        resolve_node_executable(feature, Some(&self.services.environment), &process)
            .map(drop)
            .map_err(|cause| {
                installation_error(
                    "verify",
                    node_runtime_unavailable_message(feature),
                    Some(cause.to_string()),
                )
            })
    }

    /// `install`.
    async fn install(
        self: &Arc<Self>,
        asset: &AntigravityCliReleaseAsset,
    ) -> Result<(), AntigravityInstallationError> {
        self.install_release(asset).await.map_err(wrap_failure(
            "install",
            "Could not install Antigravity. Check free disk space and directory access, then try again.",
        ))
    }

    async fn install_release(
        self: &Arc<Self>,
        asset: &AntigravityCliReleaseAsset,
    ) -> anyhow::Result<()> {
        self.ensure_eligible(&asset.version)?;
        let release_id = release_id_of(asset);
        if !self.options.host.own_browser_helper {
            self.require_node()?;
        }
        self.ensure_real_managed_root("install")?;
        std::fs::create_dir_all(&self.versions_directory)?;
        self.ensure_real_managed_root("install")?;
        self.state.send_modify(|state| state.can_remove = true);
        let destination = self.versions_directory.join(release_id);

        if is_present(&destination)?
            && let InspectedRelease::Valid(existing) = self.inspect_release(release_id)?
        {
            if existing.version.as_ref() != Some(&asset.version) {
                return Err(installation_error(
                    "verify",
                    "The existing managed release has the wrong version. Remove it before reinstalling.",
                    None,
                )
                .into());
            }
            self.report(
                ProviderInstallPhase::Verifying,
                "Checking the installed runtime.",
            );
            self.validate_in_time(existing, &asset.version).await?;
            self.activate(asset, &destination).await?;
            return Ok(());
        }

        self.check_free_space().await?;
        let staging = TempDirectory::make(self, &self.versions_directory, ".install-")?;
        let archive_path = staging.path().join("download");
        let runtime = staging.path().join("runtime");
        std::fs::create_dir(&runtime)?;
        self.download(asset, &archive_path).await?;

        self.report(
            ProviderInstallPhase::Extracting,
            "Extracting the verified runtime.",
        );
        let executable_path = runtime.join(executable_name(asset));
        if asset.format == "executable" {
            let (from, to) = (archive_path.clone(), executable_path.clone());
            tokio::task::spawn_blocking(move || std::fs::copy(from, to)).await??;
        } else {
            self.extract(asset, &archive_path, &executable_path).await?;
        }
        std::fs::remove_file(&archive_path)?;
        if !self.windows() {
            chmod(&executable_path, 0o755)?;
        }
        self.report(
            ProviderInstallPhase::Verifying,
            "Checking the downloaded runtime.",
        );
        let downloaded = AntigravityExecutable {
            executable_path: executable_path.to_string_lossy().into_owned(),
            source: AntigravitySource::Managed,
            version: Some(asset.version.clone()),
            managed_version_directory: Some(runtime.to_string_lossy().into_owned()),
        };
        self.validate_in_time(downloaded, &asset.version).await?;
        let record_path = runtime.join(RELEASE_RECORD);
        let record = InstalledRelease {
            release_id: release_id.to_owned(),
            version: asset.version.clone(),
            executable: InstalledExecutable {
                name: executable_name(asset).to_owned(),
                bytes: std::fs::metadata(&executable_path)?.len(),
            },
        };
        write_new(&record_path, &encode_installed_release(&record)?)?;
        // Lock files read-only before publishing; the directory itself is locked after
        // cross-parent rename because macOS requires write permission on a moved directory to
        // update its `..` entry.
        if !self.windows() {
            chmod(&executable_path, 0o555)?;
            chmod(&record_path, 0o400)?;
        }
        let published = {
            let pointer = TempDirectory::make(self, &self.managed_directory, "active.json.")?;
            let held = self.hold().await.ok_or_else(not_held)?;
            // `cancel` takes the gate too, so it never interrupts a publish.
            let _permit = self.gate.lock().await;
            self.with_managed_lock(
                "activate",
                self.publish(asset, &destination, staging.path(), pointer.path(), &held),
            )
            .await?
            .map_err(wrap_failure("activate", NOT_PUBLISHED))?
        };
        if let Some(existing) = published {
            self.validate_in_time(existing, &asset.version).await?;
            self.activate(asset, &destination).await?;
        }
        Ok(())
    }

    /// A query that fails leaves the check out.
    async fn check_free_space(&self) -> Result<(), AntigravityInstallationError> {
        let available = (self.options.host.free_bytes)(self.versions_directory.clone()).await;
        let required = MAX_DOWNLOAD_BYTES + MAX_EXECUTABLE_BYTES + FREE_SPACE_MARGIN;
        if available.is_some_and(|available| available < required) {
            return Err(installation_error(
                "download",
                format!(
                    "Antigravity needs at least {} MiB of free space to install.",
                    required.div_ceil(1024 * 1024)
                ),
                None,
            ));
        }
        Ok(())
    }

    async fn download(
        &self,
        asset: &AntigravityCliReleaseAsset,
        archive_path: &Path,
    ) -> anyhow::Result<()> {
        let receive = async {
            let mut last_progress_at = (self.services.now)();
            let mut body = (self.services.http)(asset.url.clone())
                .await?
                .filter_status_ok()?
                .body;
            let mut file = create_new(archive_path, 0o600)?;
            let mut hash = Sha512::new();
            let mut downloaded_bytes = 0;
            while let Some(chunk) = body.next().await {
                let chunk = chunk?;
                downloaded_bytes += chunk.len() as u64;
                if downloaded_bytes > MAX_DOWNLOAD_BYTES {
                    return Err(installation_error(
                        "download",
                        "The Antigravity download exceeded its allowed size.",
                        None,
                    )
                    .into());
                }
                hash.update(&chunk);
                let now = (self.services.now)();
                if now - last_progress_at >= PROGRESS_INTERVAL_MS {
                    last_progress_at = now;
                    self.state
                        .send_modify(|state| state.downloaded_bytes = downloaded_bytes);
                }
                self.options.host.files.before_write(archive_path).await?;
                file.write_all(&chunk)?;
            }
            Ok::<_, anyhow::Error>(hex::encode(hash.finalize()))
        };
        let received = tokio::time::timeout(self.options.host.timeouts.download, receive)
            .await
            .unwrap_or_else(|elapsed| Err(elapsed.into()));
        let sha512 = received.map_err(|cause| {
            if cause.is::<HttpClientError>() || cause.is::<Elapsed>() {
                installation_error(
                    "download",
                    "Could not download Antigravity from Google. Check the network connection and any proxy settings, then try again.",
                    Some(cause.to_string()),
                )
                .into()
            } else {
                cause
            }
        })?;
        if sha512 != asset.sha512 {
            return Err(installation_error(
                "download",
                "The Antigravity download failed its size or checksum check. Nothing was installed.",
                None,
            )
            .into());
        }
        Ok(())
    }

    async fn spawn_tar(
        &self,
        tar: &str,
        args: &[&str],
    ) -> anyhow::Result<Arc<dyn ChildProcessHandle>> {
        let args = args.iter().map(|&arg| arg.to_owned()).collect();
        self.services
            .spawner
            .spawn(
                tar.to_owned(),
                args,
                None,
                None,
                true,
                false,
                FORCE_KILL_AFTER_MS,
            )
            .await
            .map_err(process_failure)
    }

    /// `spawner.string`: what tar prints, whatever its exit code.
    async fn tar_output(&self, tar: &str, args: &[&str]) -> anyhow::Result<String> {
        let child = self.spawn_tar(tar, args).await?;
        let read_output = async {
            let mut stdout = child.stdout();
            let mut output = Vec::new();
            while let Some(chunk) = stdout.next().await {
                output.extend(chunk.map_err(process_failure)?);
            }
            Ok::<_, anyhow::Error>(output)
        };
        let (output, ()) = tokio::try_join!(read_output, drain_errors(child.as_ref()))?;
        Ok(String::from_utf8_lossy(&output).into_owned())
    }

    async fn extract(
        &self,
        asset: &AntigravityCliReleaseAsset,
        archive_path: &Path,
        executable_path: &Path,
    ) -> anyhow::Result<()> {
        let tar = cli_archive_tar_command(&self.services.platform, &self.services.environment);
        let archive = archive_path.to_string_lossy().into_owned();
        let list = self.tar_output(&tar, &["-tzf", &archive]).await?;
        let types = self.tar_output(&tar, &["-tvzf", &archive]).await?;
        if js_trim(&list) != executable_name(asset)
            || js_trim(&types).contains('\n')
            || !types.starts_with('-')
        {
            return Err(installation_error(
                "extract",
                "The Antigravity archive must contain one regular executable.",
                None,
            )
            .into());
        }
        let child = self
            .spawn_tar(&tar, &["-xOzf", &archive, executable_name(asset)])
            .await?;
        let write_output = async {
            let mut file = create_new(executable_path, 0o700)?;
            let mut stdout = child.stdout();
            let mut extracted_bytes = 0;
            while let Some(chunk) = stdout.next().await {
                let chunk = chunk.map_err(process_failure)?;
                extracted_bytes += chunk.len() as u64;
                if extracted_bytes > MAX_EXECUTABLE_BYTES {
                    return Err(installation_error(
                        "extract",
                        "The Antigravity executable exceeded its size limit.",
                        None,
                    )
                    .into());
                }
                let files = &self.options.host.files;
                files.before_write(executable_path).await?;
                file.write_all(&chunk)?;
            }
            Ok::<_, anyhow::Error>(extracted_bytes)
        };
        let (extracted_bytes, ()) = tokio::try_join!(write_output, drain_errors(child.as_ref()))?;
        if child.exit_code().await.map_err(process_failure)? != 0 || extracted_bytes == 0 {
            return Err(installation_error(
                "extract",
                "Could not extract the Antigravity executable.",
                None,
            )
            .into());
        }
        Ok(())
    }

    /// `activate`.
    async fn activate(
        self: &Arc<Self>,
        asset: &AntigravityCliReleaseAsset,
        destination: &Path,
    ) -> Result<(), AntigravityInstallationError> {
        let activated = async {
            let pointer = TempDirectory::make(self, &self.managed_directory, "active.json.")?;
            let held = self.hold().await.ok_or_else(not_held)?;
            let _permit = self.gate.lock().await;
            self.with_managed_lock(
                "activate",
                self.write_and_activate(asset, destination, pointer.path(), &held),
            )
            .await?
        };
        activated
            .await
            .map_err(wrap_failure("activate", NOT_ACTIVATED))
    }

    /// `writeAndActivate`.
    async fn write_and_activate(
        &self,
        asset: &AntigravityCliReleaseAsset,
        destination: &Path,
        pointer_directory: &Path,
        held: &HeldRuntime,
    ) -> anyhow::Result<()> {
        self.ensure_real_managed_root("activate")?;
        self.ensure_eligible(&asset.version)?;
        let release_id = release_id_of(asset);
        let executable = match self.inspect_release(release_id)? {
            InspectedRelease::Valid(executable)
                if executable.version.as_ref() == Some(&asset.version) =>
            {
                executable
            }
            _ => return Err(installation_error("activate", NOT_ACTIVATED, None).into()),
        };
        self.lock_release_directory(destination, Path::new(&executable.executable_path), true)?;
        let pointer_path = pointer_directory.join("contents.tmp");
        let active = ActiveRelease {
            release_id: release_id.to_owned(),
        };
        let files = &self.options.host.files;
        files.before_write(&pointer_path).await?;
        write_new(&pointer_path, &encode_active_release(&active)?)?;
        if !held.is_held() {
            return Err(not_held().into());
        }
        files.rename(pointer_path, self.active_path.clone()).await?;
        if let Err(error) = self.prune_inactive_releases_body(held).await {
            tracing::debug!(%error, "Could not prune Antigravity releases");
        }
        self.report_installed(&asset.version);
        Ok(())
    }

    /// Moves the staged runtime to its release directory and activates it. Returns the release
    /// another server has published there meanwhile.
    async fn publish(
        &self,
        asset: &AntigravityCliReleaseAsset,
        destination: &Path,
        staging: &Path,
        pointer_directory: &Path,
        held: &HeldRuntime,
    ) -> anyhow::Result<Option<AntigravityExecutable>> {
        self.ensure_real_managed_root("activate")?;
        if !is_present(destination)? {
            let renamed = self
                .rename_when_released(&staging.join("runtime"), destination)
                .await;
            match renamed {
                Ok(()) => {
                    if let Err(error) = self
                        .write_and_activate(asset, destination, pointer_directory, held)
                        .await
                    {
                        if held.may_remove(destination)
                            && let Err(error) = self.remove_release_directory(destination).await
                        {
                            tracing::debug!(%error, "Could not remove an inactive Antigravity release");
                        }
                        return Err(error);
                    }
                    return Ok(None);
                }
                Err(error) => {
                    if !is_present(destination)? {
                        return Err(installation_error(
                            "activate",
                            NOT_PUBLISHED,
                            Some(error.to_string()),
                        )
                        .into());
                    }
                }
            }
        }
        if let InspectedRelease::Valid(executable) = self.inspect_release(release_id_of(asset))? {
            if executable.version.as_ref() != Some(&asset.version) {
                return Err(installation_error(
                    "activate",
                    "Another installation published a different Antigravity release.",
                    None,
                )
                .into());
            }
            return Ok(Some(executable));
        }
        // `acquire` cannot lease a broken release, but an already-running session may hold one.
        if lock(&self.leases).contains_key(destination.to_string_lossy().as_ref())
            || held.is_leased(destination)
        {
            return Err(installation_error(
                "activate",
                "Stop Antigravity sessions and sign-in flows before reinstalling its managed runtime.",
                None,
            )
            .into());
        }
        self.repair(asset, destination, staging, pointer_directory, held)
            .await?;
        Ok(None)
    }

    /// Replaces a damaged release. It moves aside into staging, so failure can restore it.
    async fn repair(
        &self,
        asset: &AntigravityCliReleaseAsset,
        destination: &Path,
        staging: &Path,
        pointer_directory: &Path,
        held: &HeldRuntime,
    ) -> Result<(), AntigravityInstallationError> {
        if !held.may_remove(destination) {
            return Err(not_held());
        }
        let displaced = staging.join("displaced");
        self.unlock_directory_tree(destination);
        self.rename_when_released(destination, &displaced)
            .await
            .map_err(|cause| {
                installation_error(
                    "activate",
                    "Could not replace the damaged Antigravity runtime. Check for open processes and try again.",
                    Some(cause.to_string()),
                )
            })?;
        if let Err(cause) = self
            .rename_when_released(&staging.join("runtime"), destination)
            .await
        {
            let restored = self.rename_when_released(&displaced, destination).await;
            return Err(installation_error(
                "activate",
                if restored.is_ok() {
                    "Could not replace the damaged Antigravity runtime. The previous files were restored. Try again."
                } else {
                    "Could not replace the damaged Antigravity runtime, and the damaged files could not be restored. Reinstall Antigravity."
                },
                Some(cause.to_string()),
            ));
        }
        if let Err(cause) = self
            .write_and_activate(asset, destination, pointer_directory, held)
            .await
        {
            let removed = if held.may_remove(destination) {
                self.remove_release_directory(destination).await
            } else {
                Err(std::io::Error::other("Node's install hold ended"))
            };
            let rolled_back = match removed {
                Ok(()) => self.rename_when_released(&displaced, destination).await,
                Err(error) => Err(error),
            };
            return Err(installation_error(
                "activate",
                if rolled_back.is_ok() {
                    "Could not activate the repaired Antigravity runtime. The previous files were restored. Try again."
                } else {
                    "Could not activate the repaired Antigravity runtime, and the damaged files could not be restored. Reinstall Antigravity."
                },
                Some(format!("{cause:#}")),
            ));
        }
        Ok(())
    }

    async fn latest_release(&self) -> Option<AntigravityCliReleaseAsset> {
        let (platform, arch) = (&self.services.platform, &self.services.arch);
        let musl = platform == "linux"
            && Path::new(if arch == "arm64" {
                "/lib/libc.musl-aarch64.so.1"
            } else {
                "/lib/libc.musl-x86_64.so.1"
            })
            .exists();
        let target = antigravity_cli_target(platform, arch, musl)?;
        let read = async {
            let url = format!("{ANTIGRAVITY_CLI_MANIFEST_BASE}/{target}.json");
            let response = (self.services.http)(url).await.ok()?;
            let mut body = response.filter_status_ok().ok()?.body;
            let mut bytes = Vec::new();
            while let Some(chunk) = body.next().await {
                bytes.extend(chunk.ok()?);
            }
            let manifest: Value = serde_json::from_slice(&bytes).ok()?;
            parse_antigravity_cli_release(&manifest, platform, arch, musl)
        };
        tokio::time::timeout(MANIFEST_TIMEOUT, read).await.ok()?
    }

    /// `refreshRelease`.
    pub(crate) async fn refresh_release(&self, explicit: bool) {
        if self.options.release_asset.is_some() || !self.supported {
            return;
        }
        if !explicit
            && let Some(enabled) = &self.options.update_checks_enabled
            && !enabled().await
        {
            return;
        }
        let now = (self.services.now)();
        {
            let mut last_update_check = lock(&self.last_update_check);
            let is_recent = last_update_check.is_some_and(|checked_at| {
                // A clock set back gives a negative time, which counts as recent.
                u128::try_from(now - checked_at).unwrap_or(0) < UPDATE_CHECK_INTERVAL.as_millis()
            });
            if !explicit && is_recent {
                return;
            }
            *last_update_check = Some(now);
        }
        let Some(latest) = self.latest_release().await else {
            return;
        };
        if self.is_withdrawn(&latest.version) {
            *lock(&self.release_asset) = None;
            return;
        }
        let version = latest.version.clone();
        *lock(&self.release_asset) = Some(latest);
        self.state.send_modify(|state| {
            if is_running(state) {
                return;
            }
            let kept = state.installed_version.clone().filter(|installed| {
                compare_semver_versions(installed, &version).is_gt()
                    && !self.is_withdrawn(installed)
            });
            state.version = Some(kept.unwrap_or(version));
            state.total_bytes = None;
        });
    }

    /// Checks an installed release again instead of replacing it with an older one.
    async fn reverify(
        self: &Arc<Self>,
        installed: AntigravityExecutable,
        version: &str,
    ) -> Result<(), AntigravityInstallationError> {
        self.validate_in_time(installed, version).await?;
        self.ensure_eligible(version)?;
        self.report_installed(version);
        Ok(())
    }

    /// `start`.
    pub async fn start(
        self: &Arc<Self>,
    ) -> Result<ProviderInstallState, AntigravityInstallationError> {
        let current = self.state();
        if is_running(&current) {
            return Ok(current);
        }
        self.refresh_release(true).await;
        let _permit = self.gate.lock().await;
        let current = self.state();
        if is_running(&current) {
            return Ok(current);
        }
        if !self.supported {
            return Err(installation_error(
                "start",
                format!(
                    "Google does not publish an Antigravity runtime for {}-{}. Use a supported remote environment or a custom executable.",
                    self.services.platform, self.services.arch
                ),
                None,
            ));
        }
        let offered = lock(&self.release_asset).clone();
        let asset = offered.filter(|asset| !self.is_withdrawn(&asset.version));
        let installed = self
            .resolve(None, None)
            .await
            .ok()
            .filter(|installed| installed.source == AntigravitySource::Managed);
        let reuse = installed.and_then(|installed| {
            let version = installed.version.clone()?;
            let is_newest = asset
                .as_ref()
                .is_none_or(|asset| compare_semver_versions(&version, &asset.version).is_gt());
            is_newest.then_some((installed, version))
        });
        let (phase, version, message) = match (&reuse, &asset) {
            (Some((_, version)), _) => (
                ProviderInstallPhase::Verifying,
                version,
                "Checking the installed runtime.",
            ),
            (None, Some(asset)) => (
                ProviderInstallPhase::Downloading,
                &asset.version,
                "Downloading Google's official Antigravity runtime.",
            ),
            (None, None) => {
                return Err(installation_error(
                    "start",
                    "Could not find a native Antigravity CLI release. Check the network connection and try again.",
                    None,
                ));
            }
        };
        let operation_id = uuid::Uuid::new_v4().to_string();
        let next = ProviderInstallState {
            driver: DRIVER,
            operation_id: Some(operation_id.clone()),
            phase,
            downloaded_bytes: 0,
            total_bytes: None,
            version: Some(version.clone()),
            installed_version: current.installed_version,
            executable_path: None,
            source: None,
            can_remove: current.can_remove,
            message: Some(message.to_owned()),
        };
        self.state.send_replace(next.clone());
        let mut exit = InstallExit {
            installation: Arc::clone(self),
            operation_id: operation_id.clone(),
            ended: None,
        };
        let installation = Arc::clone(self);
        let cancelled = Arc::new(Notify::new());
        let interrupted = Arc::clone(&cancelled);
        // Held while the task is stored, so an install that ends at once still clears it.
        let mut running = lock(&self.running);
        let fiber = tokio::spawn(async move {
            let work = async {
                match (reuse, asset) {
                    (Some((installed, version)), _) => {
                        installation.reverify(installed, &version).await
                    }
                    (None, Some(asset)) => installation.install(&asset).await,
                    (None, None) => Ok(()),
                }
            };
            let ended = tokio::select! {
                biased;
                ended = work => Some(ended),
                () = interrupted.notified() => None,
            };
            installation.cleanups.settled().await;
            exit.ended = ended;
            drop(exit);
        });
        *running = Some(RunningInstall {
            operation_id,
            fiber,
            cancelled,
        });
        drop(running);
        Ok(next)
    }
}

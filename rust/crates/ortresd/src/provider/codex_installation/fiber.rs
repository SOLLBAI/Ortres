#![allow(dead_code)]
//! Port of `apps/server/src/provider/CodexInstallation.ts` lines 913–1062, and `start` from line
//! 865: running, cancelling and removing an installation, and the startup pass of
//! `makeCodexInstallation`.

use std::path::Path;
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use ortres_shared::semver::compare_semver_versions;

use super::super::managed_release::select_managed_release;
use super::super::runtime_hold::HeldRuntime;
use super::header::{is_inside, real_path};
use super::{
    ActiveRelease, CodexInstallation, CodexInstallationError, CodexInstallationOptions,
    CodexInstallationServices, CodexSource, ProviderInstallPhase, ProviderInstallState,
    RunningInstall, STAGING_STALE_AFTER_MS, installation_error, is_running, lock, wrap_failure,
};

const NOT_REMOVED: &str =
    "Could not remove the managed Codex runtime. Check for open processes and try again.";

/// `makeCodexInstallation`, which `CodexInstallation.layer` provides.
pub async fn make_codex_installation(
    options: CodexInstallationOptions,
    services: CodexInstallationServices,
) -> Arc<CodexInstallation> {
    let installation = Arc::new(CodexInstallation::new(options, services));
    if let Err(error) = installation.adopt_existing().await {
        tracing::warn!(%error, "The managed Codex runtime is incomplete");
        installation.state.send_modify(|state| {
            state.phase = ProviderInstallPhase::Failed;
            state.message = Some(
                "The managed Codex runtime is incomplete. Remove it and reinstall.".to_owned(),
            );
        });
    }
    // A startup install prunes when it activates; pruning now could delete the release it is
    // verifying.
    if !is_running(&installation.state())
        && let Some(held) = installation.hold().await
    {
        installation.prune_inactive_releases(&held);
    }
    installation
}

/// Publishes how an installation ended, also when its task is aborted.
struct InstallExit {
    installation: Arc<CodexInstallation>,
    operation_id: String,
    result: Option<Result<(), CodexInstallationError>>,
}

impl InstallExit {
    fn finish(mut self, result: Result<(), CodexInstallationError>) {
        self.result = Some(result);
    }
}

impl Drop for InstallExit {
    fn drop(&mut self) {
        let failure = match self.result.take() {
            Some(Ok(())) => None,
            Some(Err(error)) => Some((ProviderInstallPhase::Failed, error.detail)),
            None if std::thread::panicking() => Some((
                ProviderInstallPhase::Failed,
                "Could not finish the Codex installation. Check disk space and directory access."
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

impl CodexInstallation {
    pub async fn start(self: &Arc<Self>) -> Result<ProviderInstallState, CodexInstallationError> {
        let _permit = self.gate.lock().await;
        let current = self.state();
        if is_running(&current) {
            return Ok(current);
        }
        if self.reuse_local().await {
            return Ok(self.state());
        }
        let installed_version = self
            .kept_install(Self::managed_version(&current))
            .map(str::to_owned);
        let release = select_managed_release(
            installed_version.as_deref(),
            self.asset.as_ref(),
            lock(&self.upstream).release.as_ref(),
        )
        .cloned();
        if release.is_none() && installed_version.is_none() {
            return Err(installation_error(
                "start",
                format!(
                    "OpenAI does not publish a Codex runtime for {}-{}. Use a supported remote environment or a custom executable.",
                    self.services.platform, self.services.arch
                ),
            ));
        }
        let operation_id = uuid::Uuid::new_v4().to_string();
        let offered = self.offer(installed_version.as_deref());
        let (phase, message) = if release.is_some() {
            (ProviderInstallPhase::Downloading, "Downloading Codex.")
        } else {
            (ProviderInstallPhase::Verifying, "Checking Codex.")
        };
        let next = ProviderInstallState {
            operation_id: Some(operation_id.clone()),
            phase,
            downloaded_bytes: 0,
            version: offered.version,
            total_bytes: offered.total_bytes,
            message: Some(message.to_owned()),
            ..current
        };
        self.state.send_replace(next.clone());
        let exit = InstallExit {
            installation: self.clone(),
            operation_id: operation_id.clone(),
            result: None,
        };
        let installation = self.clone();
        // Held while the task is stored, so an install that ends at once still clears it.
        let mut running = lock(&self.running);
        let fiber = tokio::spawn(async move {
            let result = match &release {
                Some(release) => installation.install(release).await,
                None => installation.reverify().await,
            };
            exit.finish(result);
        });
        *running = Some(RunningInstall {
            operation_id,
            fiber,
        });
        drop(running);
        Ok(next)
    }

    /// Stops the running installation and waits until it has cleaned up.
    async fn interrupt(&self) {
        let running = lock(&self.running).take();
        if let Some(running) = running {
            running.fiber.abort();
            // Its exit is published by `InstallExit`.
            let _ = running.fiber.await;
        }
    }

    pub async fn cancel(
        &self,
        operation_id: &str,
    ) -> Result<ProviderInstallState, CodexInstallationError> {
        let _permit = self.gate.lock().await;
        let current = self.state();
        if current.operation_id.as_deref() != Some(operation_id) {
            return Err(installation_error(
                "cancel",
                "This installation is no longer current. Refresh its status before cancelling.",
            ));
        }
        if is_running(&current) {
            self.interrupt().await;
        }
        Ok(self.state())
    }

    /// Closes the scope the installation runs in.
    pub async fn close(&self) {
        self.interrupt().await;
    }

    pub async fn remove(
        &self,
        protected_binary_paths: &[String],
    ) -> Result<(), CodexInstallationError> {
        // Node's hold comes before the gate, and ends before a local Codex is probed.
        let held = self
            .hold()
            .await
            .ok_or_else(|| installation_error("remove", NOT_REMOVED))?;
        let permit = self.gate.lock().await;
        self.remove_managed(protected_binary_paths, &held)
            .map_err(wrap_failure("remove", NOT_REMOVED))?;
        drop(held);
        self.reuse_local().await;
        drop(permit);
        Ok(())
    }

    fn remove_managed(
        &self,
        protected_binary_paths: &[String],
        held: &HeldRuntime,
    ) -> anyhow::Result<()> {
        if is_running(&self.state()) || !lock(&self.leases).is_empty() || held.has_leases() {
            return Err(installation_error(
                "remove",
                "Stop Codex sessions and sign-in flows before removing its managed runtime.",
            )
            .into());
        }
        if let Ok(managed) = real_path(&self.managed_directory) {
            for binary in protected_binary_paths {
                let binary = Path::new(binary);
                let candidate = match real_path(binary) {
                    Ok(resolved) => resolved,
                    Err(_) => std::path::absolute(binary)?,
                };
                if is_inside(&candidate, &managed) {
                    return Err(installation_error(
                        "remove",
                        "A provider instance uses a custom path inside managed Codex. Clear that path before removing it.",
                    )
                    .into());
                }
            }
        }
        anyhow::ensure!(held.is_held(), installation_error("remove", NOT_REMOVED));
        match std::fs::remove_dir_all(&self.managed_directory) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
        let offered = self.offer(None);
        self.state.send_modify(|state| {
            state.version = offered.version;
            state.total_bytes = offered.total_bytes;
            state.operation_id = None;
            state.phase = ProviderInstallPhase::Idle;
            state.downloaded_bytes = 0;
            state.installed_version = None;
            state.executable_path = Some(None);
            state.source = Some(None);
            state.can_remove = false;
            state.message = None;
        });
        Ok(())
    }

    /// Shared-home installs do not refresh parent mtimes; removes only staging directories far older
    /// than the 45-minute download cap. Says whether anything is left to remove.
    fn sweep_stale_staging(&self) -> std::io::Result<bool> {
        if !self.managed_directory.try_exists()? {
            return Ok(false);
        }
        let now = (self.services.now)();
        if let Ok(entries) = std::fs::read_dir(&self.managed_directory) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if !name.starts_with(".install-") && !name.starts_with(".active-") {
                    continue;
                }
                let target = self.managed_directory.join(&name);
                let Ok(info) = std::fs::metadata(&target) else {
                    continue;
                };
                let modified_at = info
                    .modified()
                    .ok()
                    .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
                    .and_then(|modified| i64::try_from(modified.as_millis()).ok())
                    .unwrap_or(now);
                if now - modified_at < STAGING_STALE_AFTER_MS {
                    continue;
                }
                if let Err(error) = std::fs::remove_dir_all(&target) {
                    tracing::debug!(%error, name, "Could not remove a stale Codex staging directory");
                }
            }
        }
        // Keep the empty root to avoid racing new staging directories; unreadable roots remain
        // removable.
        Ok(std::fs::read_dir(&self.managed_directory)
            .map_or(true, |mut remaining| remaining.next().is_some()))
    }

    async fn adopt_existing(self: &Arc<Self>) -> anyhow::Result<()> {
        let can_remove = self.sweep_stale_staging()?;
        self.state
            .send_modify(|state| state.can_remove = can_remove);
        if self.reuse_local().await || !self.active_path.try_exists()? {
            return Ok(());
        }
        let active: ActiveRelease = self.read_record(&self.active_path)?;
        let installed = self.completed_release(&active.version)?;
        let is_outdated = self.asset.as_ref().is_some_and(|asset| {
            compare_semver_versions(&installed.version, &asset.version).is_lt()
        });
        let offered = self.offer(self.kept_install(Some(&installed.version)));
        self.state.send_modify(|state| {
            state.version = offered.version;
            state.total_bytes = offered.total_bytes;
            state.installed_version = Some(installed.version);
            state.executable_path = Some(Some(installed.executable_path));
            state.source = Some(Some(CodexSource::Managed));
        });
        // A supported older runtime still resolves, so a raised pin needs its own update.
        if is_outdated && let Err(error) = self.start().await {
            tracing::warn!(%error, "Could not start the Codex update");
        }
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "installation_tests.rs"]
mod tests;

#![allow(dead_code)]

//! Port of `apps/server/src/provider/AntigravityInstallation.ts` lines 1370–1529: `cancel`,
//! `remove`, the startup pass of `makeAntigravityInstallation` and the service it returns.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::StreamExt as _;
use futures::future::BoxFuture;
use futures::stream::{self, BoxStream};
use ortres_paths::expand_home_path;
use ortres_shared::js_text::js_trim;
use tokio::sync::oneshot;

use super::super::codex_installation::{is_running, lock};
use super::super::provider_compatibility::CompatibilityAdvisory;
use super::super::runtime_hold::HeldRuntime;
use super::existing::is_present;
use super::invalid_record::real_path;
use super::{
    ActiveRelease, AntigravityExecutable, AntigravityInstallation, AntigravityInstallationError,
    AntigravityInstallationOptions, AntigravityInstallationService,
    AntigravityInstallationServices, AntigravityLease, ProviderInstallPhase, ProviderInstallState,
    installation_error, is_symlink, wrap_failure,
};
use crate::workspace_paths::path_resolve;

const NOT_REMOVED: &str =
    "Could not remove the managed Antigravity runtime. Check for open processes and try again.";

/// `makeAntigravityInstallation`.
pub async fn make_antigravity_installation(
    options: AntigravityInstallationOptions,
    services: AntigravityInstallationServices,
) -> Arc<AntigravityInstallation> {
    let installation = Arc::new(AntigravityInstallation::new(options, services));
    if let Err(cause) = installation.adopt_active_release().await {
        let detail = match cause.downcast_ref::<AntigravityInstallationError>() {
            Some(error) if AntigravityInstallation::is_lock_contention_error(error) => None,
            Some(error) => Some(error.detail.clone()),
            None => Some(
                "The managed Antigravity runtime is incomplete. Remove it and reinstall."
                    .to_owned(),
            ),
        };
        if let Some(detail) = detail {
            installation.state.send_modify(|state| {
                state.phase = ProviderInstallPhase::Failed;
                state.message = Some(detail);
            });
        }
    }
    installation.sweep_stale_staging().await;
    // A startup install prunes when it activates; pruning now could delete the release it is
    // verifying.
    if !is_running(&installation.state.borrow().clone()) {
        installation.prune_inactive_releases().await;
    }
    installation
}

impl AntigravityInstallation {
    /// `SubscriptionRef.get(state)`.
    pub fn state(&self) -> ProviderInstallState {
        self.state.borrow().clone()
    }

    /// `SubscriptionRef.changes(state)`: the current state, then every newer one.
    pub fn changes(&self) -> BoxStream<'static, ProviderInstallState> {
        let mut changes = self.state.subscribe();
        changes.mark_changed();
        stream::unfold(changes, |mut changes| async move {
            changes.changed().await.ok()?;
            let state = changes.borrow_and_update().clone();
            Some((state, changes))
        })
        .boxed()
    }

    async fn adopt_active_release(&self) -> anyhow::Result<()> {
        let can_remove = is_present(&self.managed_directory)?;
        self.state
            .send_modify(|state| state.can_remove = can_remove);
        if !self.active_path.try_exists()? {
            return Ok(());
        }
        let _permit = self.gate.lock().await;
        self.with_managed_lock("activate", async { self.adopt_locked() })
            .await?
    }

    fn adopt_locked(&self) -> anyhow::Result<()> {
        if !self.active_path.try_exists()? {
            let can_remove = is_present(&self.managed_directory)?;
            self.state
                .send_modify(|state| state.can_remove = can_remove);
            return Ok(());
        }
        self.ensure_real_managed_root("activate")?;
        let active: ActiveRelease = self.read_record(&self.active_path)?;
        let installed = self.completed_release(&active.release_id)?;
        if let Some(directory) = &installed.managed_version_directory {
            self.lock_release_directory(
                Path::new(directory),
                Path::new(&installed.executable_path),
                false,
            )?;
        }
        self.state
            .send_modify(|state| state.installed_version = installed.version);
        Ok(())
    }

    /// `cancel`. Returns when the installation has let go of everything it held.
    pub async fn cancel(
        &self,
        operation_id: &str,
    ) -> Result<ProviderInstallState, AntigravityInstallationError> {
        let _permit = self.gate.lock().await;
        let current = self.state();
        if current.operation_id.as_deref() != Some(operation_id) {
            return Err(installation_error(
                "cancel",
                "This installation is no longer current. Refresh its status before cancelling.",
                None,
            ));
        }
        if is_running(&current) {
            let running =
                lock(&self.running).take_if(|running| running.operation_id == operation_id);
            if let Some(running) = running {
                running.cancelled.notify_one();
                if let Err(error) = running.fiber.await {
                    tracing::warn!(%error, "The Antigravity installation did not end cleanly");
                }
            }
        }
        Ok(self.state())
    }

    /// `remove`. It runs to its end once it has begun, also when the caller goes away.
    pub async fn remove(
        self: &Arc<Self>,
        protected_binary_paths: &[String],
    ) -> Result<(), AntigravityInstallationError> {
        let installation = Arc::clone(self);
        let protected_binary_paths = protected_binary_paths.to_vec();
        let (reply, removed) = oneshot::channel();
        tokio::spawn(async move {
            let Some(held) = installation.hold().await else {
                let _ = reply.send(Err(installation_error("remove", NOT_REMOVED, None)));
                return;
            };
            let _permit = installation.gate.lock().await;
            if reply.is_closed() {
                return;
            }
            let result = installation
                .remove_managed(&protected_binary_paths, &held)
                .await
                .map_err(wrap_failure("remove", NOT_REMOVED));
            // A caller that went away needs no answer.
            let _ = reply.send(result);
        });
        removed
            .await
            .unwrap_or_else(|_| Err(installation_error("remove", NOT_REMOVED, None)))
    }

    async fn remove_managed(
        &self,
        protected_binary_paths: &[String],
        held: &HeldRuntime,
    ) -> anyhow::Result<()> {
        if is_running(&self.state()) || !lock(&self.leases).is_empty() || held.has_leases() {
            return Err(installation_error(
                "remove",
                "Stop Antigravity sessions and sign-in flows before removing its managed runtime.",
                None,
            )
            .into());
        }
        if is_present(&self.managed_directory)? {
            let removal = self.remove_unless_protected(protected_binary_paths, held);
            self.with_managed_lock("remove", removal).await??;
        }
        self.state.send_modify(|state| {
            state.operation_id = None;
            state.phase = ProviderInstallPhase::Idle;
            state.downloaded_bytes = 0;
            state.installed_version = None;
            state.can_remove = false;
            state.message = None;
        });
        Ok(())
    }

    async fn remove_unless_protected(
        &self,
        protected_binary_paths: &[String],
        held: &HeldRuntime,
    ) -> anyhow::Result<()> {
        if !is_symlink(&self.managed_directory)
            && let Ok(managed) = real_path(&self.managed_directory)
            && protected_binary_paths
                .iter()
                .any(|path| self.is_in_managed_runtime(path, &managed))
        {
            return Err(installation_error(
                "remove",
                "A provider instance has a custom path inside this managed runtime. Clear that path before removing it.",
                None,
            )
            .into());
        }
        if !held.is_held() {
            return Err(installation_error("remove", NOT_REMOVED, None).into());
        }
        // Never follows a link: a linked root goes, and what it leads to stays.
        self.remove_release_directory(&self.managed_directory)
            .await?;
        Ok(())
    }

    fn is_in_managed_runtime(&self, binary_path: &str, managed: &Path) -> bool {
        let binary_path = js_trim(binary_path);
        if binary_path.is_empty() {
            return false;
        }
        let selected = self.resolve_unlocked(Some(binary_path), None);
        if selected.is_ok_and(|selected| selected.managed_version_directory.is_some()) {
            return true;
        }
        let expanded = expand_home_path(binary_path, &self.options.host.home_directory);
        let candidate = real_path(Path::new(&expanded))
            .unwrap_or_else(|_| PathBuf::from(path_resolve(&[&expanded])));
        candidate != managed && candidate.starts_with(managed)
    }
}

/// `AntigravityInstallation.of({ … })`.
impl AntigravityInstallationService for Arc<AntigravityInstallation> {
    fn managed_directory(&self) -> &Path {
        &self.managed_directory
    }

    fn resolve<'a>(
        &'a self,
        binary_path: Option<&'a str>,
        environment: Option<&'a HashMap<String, String>>,
    ) -> BoxFuture<'a, Result<AntigravityExecutable, AntigravityInstallationError>> {
        Box::pin(AntigravityInstallation::resolve(
            self,
            binary_path,
            environment,
        ))
    }

    fn acquire<'a>(
        &'a self,
        binary_path: Option<&'a str>,
        environment: Option<&'a HashMap<String, String>>,
    ) -> BoxFuture<'a, Result<AntigravityLease, AntigravityInstallationError>> {
        Box::pin(AntigravityInstallation::acquire(
            self,
            binary_path,
            environment,
        ))
    }

    fn compatibility(&self, version: &str) -> Option<CompatibilityAdvisory> {
        AntigravityInstallation::compatibility(self, version)
    }

    fn start(&self) -> BoxFuture<'_, Result<ProviderInstallState, AntigravityInstallationError>> {
        Box::pin(AntigravityInstallation::start(self))
    }

    fn cancel<'a>(
        &'a self,
        operation_id: &'a str,
    ) -> BoxFuture<'a, Result<ProviderInstallState, AntigravityInstallationError>> {
        Box::pin(AntigravityInstallation::cancel(self, operation_id))
    }

    fn state(&self) -> ProviderInstallState {
        AntigravityInstallation::state(self)
    }

    fn changes(&self) -> BoxStream<'static, ProviderInstallState> {
        AntigravityInstallation::changes(self)
    }

    fn check_for_update(&self) -> BoxFuture<'_, ()> {
        Box::pin(self.refresh_release(false))
    }

    fn remove<'a>(
        &'a self,
        protected_binary_paths: &'a [String],
    ) -> BoxFuture<'a, Result<(), AntigravityInstallationError>> {
        Box::pin(AntigravityInstallation::remove(
            self,
            protected_binary_paths,
        ))
    }
}

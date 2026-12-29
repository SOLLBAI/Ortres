#![allow(dead_code)]

//! Port of `apps/server/src/provider/providerMaintenanceRunner.ts` lines 451–767:
//! `updateProvider`, `make` and `layer`.

use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use futures::future::BoxFuture;
use futures::{FutureExt as _, StreamExt as _};
use ortres_provider::provider_core::server_maintenance::ProviderMaintenanceCommandAction;
use ortres_provider::provider_core::server_maintenance_resolver::make_cached_provider_maintenance_resolution::{
    invalidate_latest_provider_version, resolve_latest_provider_version,
};
use ortres_provider::provider_core::server_maintenance_resolver::{
    make_targeted_provider_update_action, resolve_latest_provider_update_action,
};
use ortres_types::server::{
    ServerProvider, ServerProviderAuthStatus, ServerProviderStatus, ServerProviderUpdateState,
    ServerProviderUpdateStateStatus, ServerProviderVersionAdvisoryStatus,
};
use tokio::sync::oneshot;

use super::super::antigravity_installation::AntigravityInstallationService;
use super::super::codex_installation::{ProviderInstallPhase, is_running};
use super::super::model_manifest::provider_compatibility;
use super::super::provider_maintenance_command_coordinator::make_provider_maintenance_command_coordinator;
use super::super::provider_registry::{
    ProviderMaintenanceActionKind, SetMaintenanceActionStateInput,
};
use super::super::unavailable_provider_snapshot::now_iso;
use super::{
    OPENCODE_SERVER_RESTART_MESSAGE, ProviderMaintenanceCommandError, ProviderMaintenanceRunner,
    ProviderMaintenanceRunnerServices, ServerProviderUpdateError, ServerProviderUpdatedPayload,
    UpdateProviderTarget, VerifyPhase, command_output, describe_command, failure_message,
    is_outdated_provider, is_still_installed, make_update_state, needs_open_code_server_restart,
    resolved_maintenance, run_provider_maintenance_command_with_spawner,
};

use ServerProviderUpdateStateStatus::{Failed, Queued, Running, Succeeded, Unchanged};

const STOPPED: &str = "Update stopped before it finished.";

/// `layer`, which is `make` with the services of its context.
pub fn layer(services: ProviderMaintenanceRunnerServices) -> Arc<ProviderMaintenanceRunner> {
    Arc::new(ProviderMaintenanceRunner {
        services,
        command_coordinator: make_provider_maintenance_command_coordinator(|_: &str| {
            ServerProviderUpdateError {
                provider: "unknown".to_owned(),
                reason: "An update is already running for this provider.".to_owned(),
            }
        }),
    })
}

impl ProviderMaintenanceRunner {
    /// `updateProvider`. Dropping the future leaves the update running.
    pub async fn update_provider(
        self: &Arc<Self>,
        target: impl Into<UpdateProviderTarget>,
    ) -> Result<ServerProviderUpdatedPayload, ServerProviderUpdateError> {
        let UpdateProviderTarget {
            provider,
            instance_id,
            target_version,
        } = target.into();
        // `defaultInstanceIdForDriver`: the driver's own name.
        let instance_id = instance_id.unwrap_or_else(|| provider.clone());
        let registry = &self.services.provider_registry;
        if provider == "antigravity"
            && let Some(install) = &self.services.antigravity_installation
        {
            return self
                .update_antigravity(install.as_ref(), instance_id, target_version)
                .await;
        }
        let capabilities = registry
            .get_provider_maintenance_capabilities_for_instance(&instance_id, &provider, None)
            .await;
        let Some(update) = capabilities.update else {
            return Err(ServerProviderUpdateError {
                provider,
                reason: "This provider does not support one-click updates.".to_owned(),
            });
        };
        let run = Arc::new(ProviderUpdate {
            runner: Arc::clone(self),
            provider: provider.clone(),
            instance_id,
            target_version,
            update,
            started_at: Mutex::new(None),
            settled: AtomicBool::new(false),
        });

        // Installers cannot be safely killed mid-install, so the update outlives a disconnecting
        // caller; only the runner's scope ends it.
        let scope = self.services.scope.fork();
        let (stop, stopped) = oneshot::channel();
        let (ended, end) = oneshot::channel::<()>();
        let task = tokio::spawn({
            let scope = scope.clone();
            async move {
                let result = run.run(stopped).await;
                drop(ended);
                scope.close().await;
                result
            }
        });
        scope
            .add_finalizer(move || async move {
                let _ = stop.send(());
                let _ = end.await;
            })
            .await;
        match task.await {
            Ok(result) => result.map_err(|error| ServerProviderUpdateError {
                provider,
                reason: error.reason,
            }),
            Err(_) => Err(ServerProviderUpdateError {
                provider,
                reason: STOPPED.to_owned(),
            }),
        }
    }

    async fn update_antigravity(
        &self,
        install: &dyn AntigravityInstallationService,
        instance_id: String,
        target_version: Option<String>,
    ) -> Result<ServerProviderUpdatedPayload, ServerProviderUpdateError> {
        let registry = &self.services.provider_registry;
        let set_state = |state| {
            registry.set_provider_maintenance_action_state(SetMaintenanceActionStateInput {
                instance_id: instance_id.clone(),
                action: ProviderMaintenanceActionKind::Update,
                state: Some(state),
                target_version: target_version.clone(),
            })
        };
        let started_at = now_iso();
        set_state(make_update_state(
            Running,
            Some(started_at.clone()),
            None,
            "Updating Antigravity CLI runtime…",
            None,
        ))
        .await;
        let started = install
            .start()
            .await
            .map_err(|cause| ServerProviderUpdateError {
                provider: "antigravity".to_owned(),
                reason: cause.to_string(),
            })?;
        let settled_state = if is_running(&started) {
            let settled = install
                .changes()
                .filter(|next| std::future::ready(!is_running(next)));
            std::pin::pin!(settled).next().await
        } else {
            Some(started)
        };
        let final_state = settled_state.unwrap_or_else(|| install.state());
        let ok = matches!(
            final_state.phase,
            ProviderInstallPhase::Succeeded | ProviderInstallPhase::Idle
        );
        registry.refresh_instance(&instance_id).await;
        let message = final_state.message.unwrap_or_else(|| {
            if ok {
                format!(
                    "Antigravity CLI {} is up to date.",
                    final_state.installed_version.unwrap_or_default()
                )
            } else {
                "Antigravity CLI update failed.".to_owned()
            }
        });
        let providers = set_state(make_update_state(
            if ok { Succeeded } else { Failed },
            Some(started_at),
            Some(now_iso()),
            message,
            None,
        ))
        .await;
        Ok(ServerProviderUpdatedPayload { providers })
    }
}

/// One run of `updateProvider` past its checks.
struct ProviderUpdate {
    runner: Arc<ProviderMaintenanceRunner>,
    provider: String,
    instance_id: String,
    target_version: Option<String>,
    /// The command the advisory offered; its lock key names the installation.
    update: ProviderMaintenanceCommandAction,
    started_at: Mutex<Option<String>>,
    /// Set just before the final state is written.
    settled: AtomicBool,
}

impl ProviderUpdate {
    /// The update until it ends or the runner's scope closes.
    async fn run(
        self: Arc<Self>,
        stopped: oneshot::Receiver<()>,
    ) -> Result<ServerProviderUpdatedPayload, ServerProviderUpdateError> {
        let mut work = self.locked();
        tokio::select! {
            biased;
            Ok(()) = stopped => {}
            result = &mut work => return result,
        }
        // A finished state stays, even if shutdown lands while it is being written.
        if self.settled.load(Ordering::SeqCst) {
            return work.await;
        }
        drop(work);
        // Server shutdown interrupts the update; a "running" state would spin until restart.
        self.set_update_state(make_update_state(
            Failed,
            self.started_at(),
            Some(now_iso()),
            STOPPED,
            None,
        ))
        .await;
        Err(ServerProviderUpdateError {
            provider: self.provider.clone(),
            reason: STOPPED.to_owned(),
        })
    }

    fn locked(
        &self,
    ) -> BoxFuture<'_, Result<ServerProviderUpdatedPayload, ServerProviderUpdateError>> {
        let set_queued_state = async {
            self.set_update_state(make_update_state(
                Queued,
                None,
                None,
                "Waiting for another provider update to finish.",
                None,
            ))
            .await;
            Ok(())
        };
        let target_key = format!("instance:{}", self.instance_id);
        async move {
            self.runner
                .command_coordinator
                .with_command_lock(
                    &target_key,
                    &self.update.lock_key,
                    Some(set_queued_state.boxed()),
                    self.run_provider_update().map(Ok),
                )
                .await
        }
        .boxed()
    }

    fn started_at(&self) -> Option<String> {
        self.started_at
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    async fn set_update_state(&self, state: ServerProviderUpdateState) -> Vec<ServerProvider> {
        self.runner
            .services
            .provider_registry
            .set_provider_maintenance_action_state(SetMaintenanceActionStateInput {
                instance_id: self.instance_id.clone(),
                action: ProviderMaintenanceActionKind::Update,
                state: Some(state),
                target_version: self.target_version.clone(),
            })
            .await
    }

    async fn set_running_message(&self, message: impl Into<String>) {
        let state = make_update_state(Running, self.started_at(), None, message, None);
        self.set_update_state(state).await;
    }

    async fn finish(
        &self,
        status: ServerProviderUpdateStateStatus,
        finished_at: String,
        message: impl Into<String>,
        output: Option<String>,
    ) -> ServerProviderUpdatedPayload {
        self.settled.store(true, Ordering::SeqCst);
        let state = make_update_state(
            status,
            self.started_at(),
            Some(finished_at),
            message,
            output,
        );
        ServerProviderUpdatedPayload {
            providers: self.set_update_state(state).await,
        }
    }

    /// `runProviderUpdate`, with `recordFailedUpdate` for what fails or panics on the way.
    fn run_provider_update(&self) -> BoxFuture<'_, ServerProviderUpdatedPayload> {
        async move {
            let run = self.run_command_and_verify().boxed();
            let message = match AssertUnwindSafe(run).catch_unwind().await {
                Ok(Ok(updated)) => return updated,
                Ok(Err(failure)) => failure.message,
                Err(_) => "Update command failed.".to_owned(),
            };
            self.finish(Failed, now_iso(), message, None).await
        }
        .boxed()
    }

    async fn run_command_and_verify(
        &self,
    ) -> Result<ServerProviderUpdatedPayload, ProviderMaintenanceCommandError> {
        let services = &self.runner.services;
        let registry = &services.provider_registry;
        let (provider, instance_id) = (self.provider.as_str(), self.instance_id.as_str());
        let target_version = self.target_version.as_deref();
        *self
            .started_at
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(now_iso());
        self.set_running_message("Checking for the latest version")
            .await;

        // Recheck ownership after acquiring the cached lock in case the executable changed.
        let fresh = resolved_maintenance(
            registry
                .get_provider_maintenance_capabilities_for_instance(
                    instance_id,
                    provider,
                    Some(true),
                )
                .await,
        );
        let same_installation = fresh
            .capabilities
            .update
            .as_ref()
            .is_some_and(|fresh| fresh.lock_key == self.update.lock_key);
        if !same_installation {
            let message = "Provider installation changed. Refresh and try again.";
            return Ok(self.finish(Failed, now_iso(), message, None).await);
        }

        // Check compatibility against what an unpinned command would install now.
        let candidate_version = match target_version {
            Some(target_version) => Some(target_version.to_owned()),
            None => {
                invalidate_latest_provider_version(&services.latest_versions, &fresh).await;
                resolve_latest_provider_version(
                    &services.latest_versions,
                    &services.http_client,
                    &fresh,
                )
                .await
            }
        };
        let advisory =
            provider_compatibility(&services.manifest, provider, candidate_version.as_deref());
        let status = advisory.as_ref().map(|advisory| advisory.status.as_str());
        let basic = fresh.to_basic();
        let (command, rejected) = match target_version {
            Some(target_version) => {
                let recommended = advisory
                    .as_ref()
                    .and_then(|advisory| advisory.recommended_version.as_deref());
                (
                    make_targeted_provider_update_action(&basic, target_version),
                    recommended != Some(target_version) || status != Some("supported"),
                )
            }
            None => (
                resolve_latest_provider_update_action(&basic, candidate_version.as_deref()),
                matches!(status, Some("broken" | "unsupported")),
            ),
        };
        let Some(command) = command.filter(|_| !rejected) else {
            let message = if target_version.is_some() {
                "This version is no longer recommended or this installer cannot install a specific version. Refresh provider settings."
            } else {
                "The latest provider version is incompatible with this Ortres release. Review provider settings."
            };
            return Ok(self.finish(Failed, now_iso(), message, None).await);
        };

        if target_version.is_none() {
            let prior = registry
                .get_providers()
                .await
                .into_iter()
                .find(|candidate| candidate.instance_id == instance_id);
            let precheck = self
                .runner
                .verify_from_refresh(
                    registry.refresh_instance(instance_id),
                    provider,
                    &fresh,
                    instance_id,
                    VerifyPhase::PreUpdate,
                )
                .await;
            let verified = &precheck.verified_providers;
            let already_current = precheck.advisory_enriched
                && !verified.is_empty()
                && prior.is_some_and(|prior| {
                    verified
                        .iter()
                        .all(|verified| is_fresh_and_current(verified, &prior))
                });
            if already_current {
                let message = if needs_open_code_server_restart(verified) {
                    OPENCODE_SERVER_RESTART_MESSAGE
                } else {
                    "Already up to date."
                };
                return Ok(self.finish(Succeeded, now_iso(), message, None).await);
            }
        }

        let sharing_instances = self
            .runner
            .instances_sharing_installation(instance_id, provider, &self.update.lock_key)
            .await;
        let sharing_instances: Vec<&str> = sharing_instances.iter().map(String::as_str).collect();
        self.set_running_message("Waiting for running provider work to finish.")
            .await;
        let result = services
            .installation_gate
            .update(&sharing_instances, async {
                self.set_running_message(format!("Running {}", describe_command(&command)))
                    .await;
                let set_progress = self.progress_reporter();
                run_provider_maintenance_command_with_spawner(services, &command, &set_progress)
                    .await
            })
            .await?;
        let finished_at = now_iso();
        let output = command_output(&result);
        if result.exit_code != Some(0) {
            tracing::warn!(
                provider,
                command = describe_command(&command),
                exit_code = result.exit_code,
                output,
                "Provider update command failed"
            );
            let message = failure_message(&result);
            return Ok(self.finish(Failed, finished_at, message, output).await);
        }

        self.set_running_message("Verifying the installed version")
            .await;
        let verified = resolved_maintenance(
            registry
                .get_provider_maintenance_capabilities_for_instance(
                    instance_id,
                    provider,
                    Some(true),
                )
                .await,
        );
        invalidate_latest_provider_version(&services.latest_versions, &verified).await;
        let verified_providers = self
            .runner
            .verify_from_refresh(
                registry.refresh_after_update(provider, instance_id),
                provider,
                &verified,
                instance_id,
                VerifyPhase::PostUpdate,
            )
            .await
            .verified_providers;
        // Cursor about probes can fail transiently; missing versions alone do not imply failure.
        let could_not_verify = verified_providers.is_empty()
            || verified_providers
                .iter()
                .any(|verified| is_unverified(verified, target_version));
        let still_outdated =
            target_version.is_none() && verified_providers.iter().any(is_outdated_provider);
        let (status, message) = if could_not_verify {
            (
                Unchanged,
                "Update command completed, but Ortres could not verify the provider version.",
            )
        } else if still_outdated {
            (
                Unchanged,
                "Update command completed, but Ortres still detects an outdated provider version.",
            )
        } else if needs_open_code_server_restart(&verified_providers) {
            (Succeeded, OPENCODE_SERVER_RESTART_MESSAGE)
        } else {
            (Succeeded, "Provider updated.")
        };
        Ok(self.finish(status, finished_at, message, output).await)
    }

    /// `setRunningMessage` as the command's `onProgress`.
    fn progress_reporter(&self) -> impl Fn(String) -> BoxFuture<'static, ()> + Send + Sync + use<> {
        let registry = Arc::clone(&self.runner.services.provider_registry);
        let instance_id = self.instance_id.clone();
        let target_version = self.target_version.clone();
        let started_at = self.started_at();
        move |line| {
            let registry = Arc::clone(&registry);
            let input = SetMaintenanceActionStateInput {
                instance_id: instance_id.clone(),
                action: ProviderMaintenanceActionKind::Update,
                state: Some(make_update_state(
                    Running,
                    started_at.clone(),
                    None,
                    line,
                    None,
                )),
                target_version: target_version.clone(),
            };
            async move {
                registry.set_provider_maintenance_action_state(input).await;
            }
            .boxed()
        }
    }
}

/// Whether a refresh probed the provider again and found the latest version installed.
fn is_fresh_and_current(verified: &ServerProvider, prior: &ServerProvider) -> bool {
    verified.checked_at != prior.checked_at
        && verified.installed
        && !matches!(verified.status, ServerProviderStatus::Error)
        && verified.version_advisory.as_ref().is_some_and(|advisory| {
            matches!(
                advisory.status,
                ServerProviderVersionAdvisoryStatus::Current
            )
        })
}

/// Whether the refreshed provider does not show that the update worked.
fn is_unverified(verified: &ServerProvider, target_version: Option<&str>) -> bool {
    let installed_version = match &verified.installed_version {
        Some(installed_version) => installed_version.as_deref(),
        None => verified.version.as_deref(),
    };
    let installed_version =
        installed_version.map(|version| version.strip_prefix('v').unwrap_or(version));
    let has_version = verified
        .version
        .as_ref()
        .is_some_and(|version| !version.is_empty());
    !is_still_installed(verified)
        || (matches!(verified.status, ServerProviderStatus::Error)
            && (!matches!(
                verified.auth.status,
                ServerProviderAuthStatus::Unauthenticated
            ) || !has_version))
        || target_version.is_some_and(|target| installed_version != Some(target))
}

#![allow(dead_code)]
//! Port of `apps/server/src/provider/providerInstallation.ts`: routes the managed installs of
//! Codex and Antigravity to the installation behind a provider instance.

use std::collections::HashMap;
use std::future::ready;
use std::sync::{Arc, Mutex, PoisonError};

use futures::future::{BoxFuture, FutureExt as _};
use futures::stream::{self, BoxStream, StreamExt as _};
use ortres_provider::provider_acp::server_adapter::acp_driver_services::provider_instance_variables;
use ortres_provider::provider_core::server_adapter_driver::decode_config;
use ortres_provider::provider_core::server_instance_environment::merge_provider_instance_environment;
use ortres_provider::provider_core::server_provider_auth_flow::ProviderSetupError;
use ortres_shared::js_text::js_trim;
use ortres_shared::shell::resolve_command_path_on;
use serde_json::{Value, json};
use tokio::task::JoinSet;

use super::antigravity_installation::{
    AntigravityInstallationError, AntigravityInstallationService,
};
use super::built_in_drivers::decode_antigravity_settings;
use super::codex_installation::{
    CodexInstallation, CodexInstallationError, ProviderInstallPhase, ProviderInstallState,
};
use super::codex_provider::{CodexSettings, CodexSetupMode};
use super::provider_instance_registry::{ProviderInstanceRegistry, Scope};
use super::provider_instance_registry_hydration::{
    ServerSettingsService, derive_provider_instance_config_map,
};
use super::provider_instance_registry_mutator::ProviderInstanceConfigMap;
use super::provider_registry::ProviderRegistry;

const ANTIGRAVITY: &str = "antigravity";
const CODEX: &str = "codex";

/// `AntigravityInstallationError | CodexInstallationError`, without the cause: it is not for
/// clients.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallationError {
    pub operation: String,
    pub detail: String,
}

impl From<CodexInstallationError> for InstallationError {
    fn from(error: CodexInstallationError) -> Self {
        Self {
            operation: error.operation,
            detail: error.detail,
        }
    }
}

impl From<AntigravityInstallationError> for InstallationError {
    fn from(error: AntigravityInstallationError) -> Self {
        Self {
            operation: error.operation,
            detail: error.detail,
        }
    }
}

type Installed<'a, T> = BoxFuture<'a, Result<T, InstallationError>>;

/// What `AntigravityInstallation` and `CodexInstallation` share.
pub trait ManagedInstallation: Send + Sync {
    fn start(&self) -> Installed<'_, ProviderInstallState>;
    fn cancel<'a>(&'a self, operation_id: &'a str) -> Installed<'a, ProviderInstallState>;
    fn state(&self) -> ProviderInstallState;
    /// The current state, then every newer one.
    fn changes(&self) -> BoxStream<'static, ProviderInstallState>;
    fn check_for_update(&self) -> BoxFuture<'_, ()>;
    fn remove<'a>(&'a self, protected_binary_paths: &'a [String]) -> Installed<'a, ()>;
}

impl ManagedInstallation for Arc<CodexInstallation> {
    fn start(&self) -> Installed<'_, ProviderInstallState> {
        async move { Ok(CodexInstallation::start(self).await?) }.boxed()
    }

    fn cancel<'a>(&'a self, operation_id: &'a str) -> Installed<'a, ProviderInstallState> {
        async move { Ok(CodexInstallation::cancel(self, operation_id).await?) }.boxed()
    }

    fn state(&self) -> ProviderInstallState {
        CodexInstallation::state(self)
    }

    fn changes(&self) -> BoxStream<'static, ProviderInstallState> {
        let changes = CodexInstallation::changes(self);
        stream::unfold(changes, |mut changes| async move {
            changes.changed().await.ok()?;
            let state = changes.borrow_and_update().clone();
            Some((state, changes))
        })
        .boxed()
    }

    fn check_for_update(&self) -> BoxFuture<'_, ()> {
        CodexInstallation::check_for_update(self).boxed()
    }

    fn remove<'a>(&'a self, protected_binary_paths: &'a [String]) -> Installed<'a, ()> {
        async move { Ok(CodexInstallation::remove(self, protected_binary_paths).await?) }.boxed()
    }
}

impl ManagedInstallation for Arc<dyn AntigravityInstallationService> {
    fn start(&self) -> Installed<'_, ProviderInstallState> {
        async move { Ok((**self).start().await?) }.boxed()
    }

    fn cancel<'a>(&'a self, operation_id: &'a str) -> Installed<'a, ProviderInstallState> {
        async move { Ok((**self).cancel(operation_id).await?) }.boxed()
    }

    fn state(&self) -> ProviderInstallState {
        (**self).state()
    }

    fn changes(&self) -> BoxStream<'static, ProviderInstallState> {
        (**self).changes()
    }

    fn check_for_update(&self) -> BoxFuture<'_, ()> {
        (**self).check_for_update()
    }

    fn remove<'a>(&'a self, protected_binary_paths: &'a [String]) -> Installed<'a, ()> {
        async move { Ok((**self).remove(protected_binary_paths).await?) }.boxed()
    }
}

/// The services `makeProviderInstallation` takes from its context.
pub struct ProviderInstallationServices {
    pub antigravity_installation: Arc<dyn ManagedInstallation>,
    pub codex_installation: Arc<dyn ManagedInstallation>,
    pub instances: Arc<dyn ProviderInstanceRegistry>,
    pub providers: Arc<dyn ProviderRegistry>,
    pub settings: Arc<dyn ServerSettingsService>,
    /// `HostProcess.Environment`, `Platform` and the home folder.
    pub host_environment: Arc<Mutex<HashMap<String, String>>>,
    pub platform: String,
    pub home: String,
}

struct Managed {
    installation: Arc<dyn ManagedInstallation>,
    driver: &'static str,
}

/// What an install request is checked against, without the installations themselves.
#[derive(Clone)]
pub struct InstallationChecks {
    pub instances: Arc<dyn ProviderInstanceRegistry>,
    pub providers: Arc<dyn ProviderRegistry>,
    pub settings: Arc<dyn ServerSettingsService>,
    /// As in [`ProviderInstallationServices`].
    pub host_environment: Arc<Mutex<HashMap<String, String>>>,
    pub platform: String,
    pub home: String,
}

/// `ProviderInstallPlan`.
#[derive(Debug, PartialEq, Eq)]
pub struct ProviderInstallPlan {
    pub driver: &'static str,
    /// Executables a removal must not delete; only filled for `remove-install`.
    pub protected_paths: Vec<String>,
    pub update_checks: bool,
}

fn setup_error(instance_id: &str, operation: &str, detail: &str) -> ProviderSetupError {
    ProviderSetupError {
        instance_id: instance_id.to_owned(),
        operation: operation.to_owned(),
        detail: detail.to_owned(),
        cause: None,
    }
}

fn failure(instance_id: &str) -> impl Fn(InstallationError) -> ProviderSetupError {
    move |error| setup_error(instance_id, &error.operation, &error.detail)
}

fn config_of(entries: &ProviderInstanceConfigMap, instance_id: &str) -> Value {
    let config = entries
        .get(instance_id)
        .and_then(|entry| entry.get("config"));
    let config = config.filter(|config| !config.is_null());
    config.cloned().unwrap_or_else(|| json!({}))
}

fn lock<T>(value: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ProviderInstallationServices {
    fn checks(&self) -> InstallationChecks {
        InstallationChecks {
            instances: Arc::clone(&self.instances),
            providers: Arc::clone(&self.providers),
            settings: Arc::clone(&self.settings),
            host_environment: Arc::clone(&self.host_environment),
            platform: self.platform.clone(),
            home: self.home.clone(),
        }
    }

    async fn require_instance(
        &self,
        instance_id: &str,
        operation: &str,
        managed_only: bool,
    ) -> Result<Managed, ProviderSetupError> {
        let checks = self.checks();
        let driver = checks.require_driver(instance_id, operation, managed_only);
        let driver = driver.await?;
        let installation = if driver == CODEX {
            &self.codex_installation
        } else {
            &self.antigravity_installation
        };
        Ok(Managed {
            installation: Arc::clone(installation),
            driver,
        })
    }
}

impl InstallationChecks {
    async fn read_entries(
        &self,
        instance_id: &str,
        operation: &str,
    ) -> Result<ProviderInstanceConfigMap, ProviderSetupError> {
        let current = self.settings.get_settings().await.map_err(|_| {
            let detail = "Could not read provider installation settings.";
            setup_error(instance_id, operation, detail)
        })?;
        Ok(derive_provider_instance_config_map(&current))
    }

    /// The driver of an instance whose installation Ortres manages.
    async fn require_driver(
        &self,
        instance_id: &str,
        operation: &str,
        managed_only: bool,
    ) -> Result<&'static str, ProviderSetupError> {
        let refuse = |detail| Err(setup_error(instance_id, operation, detail));
        let instance = self.instances.get_instance(instance_id);
        let driver = match instance.map(|instance| instance.driver_kind).as_deref() {
            Some(CODEX) => CODEX,
            Some(ANTIGRAVITY) => ANTIGRAVITY,
            _ => {
                return refuse("Managed installation is not available for this provider instance.");
            }
        };
        let entries = self.read_entries(instance_id, operation).await?;
        let config = config_of(&entries, instance_id);
        let invalid = "The provider instance configuration is invalid.";
        let has_custom_executable = if driver == CODEX {
            let Ok(config) = decode_config::<CodexSettings>(&config) else {
                return refuse(invalid);
            };
            if config.setup_mode != Some(CodexSetupMode::Managed) {
                return refuse("Choose managed setup to install Codex in Ortres.");
            }
            !["", "codex"].contains(&&*config.binary_path)
        } else {
            let Ok(config) = decode_antigravity_settings(&config) else {
                return refuse(invalid);
            };
            !config.binary_path.is_empty()
        };
        if managed_only && has_custom_executable {
            return refuse(
                "This instance uses a custom executable. Clear its binary path to manage installation in Ortres.",
            );
        }
        Ok(driver)
    }

    /// `plan`.
    pub async fn plan(
        &self,
        instance_id: &str,
        operation: &str,
    ) -> Result<ProviderInstallPlan, ProviderSetupError> {
        let removes = operation == "remove-install";
        let managed_only = removes || operation == "install";
        let driver = self.require_driver(instance_id, operation, managed_only);
        let driver = driver.await?;
        let protected_paths = if removes {
            let entries = self.read_entries(instance_id, operation).await?;
            self.protected_paths(&entries)
        } else {
            Vec::new()
        };
        let settings = self.settings.get_settings().await;
        Ok(ProviderInstallPlan {
            driver,
            protected_paths,
            update_checks: settings.is_ok_and(|now| now["enableProviderUpdateChecks"] == true),
        })
    }

    /// `changed`: takes up a change of the managed runtime on disk.
    pub async fn changed(&self, driver: &str, installed: bool) -> Result<(), ProviderSetupError> {
        let first = self.refresh_driver_instances(driver).await;
        match first {
            Some(first) if installed && driver == ANTIGRAVITY => {
                self.check_managed_runtime_instances(&first).await
            }
            _ => Ok(()),
        }
    }

    /// Returns the first of them.
    async fn refresh_driver_instances(&self, driver: &str) -> Option<String> {
        let mut first = None;
        for instance in self.instances.list_instances() {
            if instance.driver_kind == driver {
                self.providers.refresh_instance(&instance.instance_id).await;
                first.get_or_insert(instance.instance_id);
            }
        }
        first
    }

    /// `checkManagedRuntimeInstances`.
    ///
    /// Every instance without a custom executable runs the one managed runtime, so an install
    /// replaces the runtime behind all of their model lists, not only the instance that asked.
    async fn check_managed_runtime_instances(
        &self,
        instance_id: &str,
    ) -> Result<(), ProviderSetupError> {
        let entries = self.read_entries(instance_id, "install").await?;
        for instance in self.instances.list_instances() {
            let Some(refresh_models) = &instance.refresh_models else {
                continue;
            };
            if instance.driver_kind != ANTIGRAVITY || !instance.enabled {
                continue;
            }
            let config = decode_antigravity_settings(&config_of(&entries, &instance.instance_id));
            if !config.is_ok_and(|config| config.binary_path.is_empty()) {
                continue;
            }
            if let Err(error) = refresh_models().await {
                tracing::info!(%error, "Models of a managed runtime could not be refreshed");
            }
            self.providers.refresh_instance(&instance.instance_id).await;
        }
        Ok(())
    }

    /// The executables that instances name, as written and as found on their own `PATH`.
    fn protected_paths(&self, entries: &ProviderInstanceConfigMap) -> Vec<String> {
        let host_environment = lock(&self.host_environment).clone();
        let mut protected = Vec::new();
        for entry in entries.values() {
            let binary_path = entry.pointer("/config/binaryPath").and_then(Value::as_str);
            let binary_path = js_trim(binary_path.unwrap_or_default());
            if binary_path.is_empty() {
                continue;
            }
            protected.push(binary_path.to_owned());
            let variables = entry.get("environment").and_then(Value::as_array);
            let environment = merge_provider_instance_environment(
                variables
                    .map(|variables| provider_instance_variables(variables))
                    .as_deref(),
                &host_environment,
                &self.home,
                &self.platform,
            );
            protected.extend(resolve_command_path_on(
                &self.platform,
                binary_path,
                &environment,
            ));
        }
        protected
    }
}

/// Waits for the end of `operation_id`, and tells whether it installed the runtime.
async fn succeeds(
    mut changes: BoxStream<'static, ProviderInstallState>,
    operation_id: &str,
) -> bool {
    while let Some(state) = changes.next().await {
        if state.operation_id.as_deref() != Some(operation_id) {
            return false;
        }
        match state.phase {
            ProviderInstallPhase::Succeeded => return true,
            ProviderInstallPhase::Failed | ProviderInstallPhase::Cancelled => return false,
            _ => {}
        }
    }
    false
}

/// `ProviderInstallation`.
pub struct ProviderInstallation {
    services: Arc<ProviderInstallationServices>,
    /// A start during a running install joins it, so one operation is checked once whichever
    /// instance asked.
    account_check_operation: Mutex<Option<String>>,
    /// The account checks that wait for an install; `None` once the service is closed.
    account_checks: Arc<Mutex<Option<JoinSet<()>>>>,
}

/// `layer`. The account checks end with `scope`.
pub async fn layer(services: ProviderInstallationServices, scope: &Scope) -> ProviderInstallation {
    let account_checks = Arc::new(Mutex::new(Some(JoinSet::new())));
    let closing = Arc::clone(&account_checks);
    scope
        .add_finalizer(move || async move {
            let checks = lock(&closing).take();
            if let Some(mut checks) = checks {
                checks.shutdown().await;
            }
        })
        .await;
    ProviderInstallation {
        services: Arc::new(services),
        account_check_operation: Mutex::default(),
        account_checks,
    }
}

impl ProviderInstallation {
    pub async fn start(
        &self,
        instance_id: &str,
    ) -> Result<ProviderInstallState, ProviderSetupError> {
        let managed = self
            .services
            .require_instance(instance_id, "install", true)
            .await?;
        let started = managed.installation.start().await;
        let started = started.map_err(failure(instance_id))?;
        if managed.driver == ANTIGRAVITY
            && let Some(operation_id) = &started.operation_id
        {
            self.check_accounts_after(operation_id, instance_id, &*managed.installation);
        }
        Ok(started)
    }

    /// Installation outlives the request and may finish while every client is disconnected.
    fn check_accounts_after(
        &self,
        operation_id: &str,
        instance_id: &str,
        installation: &dyn ManagedInstallation,
    ) {
        let previous = lock(&self.account_check_operation).replace(operation_id.to_owned());
        if previous.as_deref() == Some(operation_id) {
            return;
        }
        let changes = installation.changes();
        let services = Arc::clone(&self.services);
        let (operation_id, instance_id) = (operation_id.to_owned(), instance_id.to_owned());
        let checking = async move {
            if !succeeds(changes, &operation_id).await {
                return;
            }
            let checked = services.checks();
            let checked = checked.check_managed_runtime_instances(&instance_id);
            if let Err(error) = checked.await {
                tracing::info!(%error, "Accounts could not be checked after an installation");
            }
        };
        if let Some(checks) = lock(&self.account_checks).as_mut() {
            while checks.try_join_next().is_some() {}
            checks.spawn(checking);
        }
    }

    pub async fn cancel(
        &self,
        instance_id: &str,
        operation_id: &str,
    ) -> Result<ProviderInstallState, ProviderSetupError> {
        let managed = self
            .services
            .require_instance(instance_id, "cancel-install", false)
            .await?;
        let cancelled = managed.installation.cancel(operation_id).await;
        cancelled.map_err(failure(instance_id))
    }

    /// Watching an installation is when its owner can act on an update, so the lookup runs then,
    /// in the background, unless update checks are off.
    pub fn subscribe(
        &self,
        instance_id: &str,
    ) -> BoxStream<'static, Result<ProviderInstallState, ProviderSetupError>> {
        let services = Arc::clone(&self.services);
        let instance_id = instance_id.to_owned();
        let observing = async move {
            let managed = services.require_instance(&instance_id, "observe-install", false);
            let installation = match managed.await {
                Ok(managed) => managed.installation,
                Err(error) => return stream::once(ready(Err(error))).boxed(),
            };
            let settings = services.settings.get_settings().await;
            if settings.is_ok_and(|current| current["enableProviderUpdateChecks"] == true) {
                let installation = Arc::clone(&installation);
                tokio::spawn(async move { installation.check_for_update().await });
            }
            installation.changes().map(Ok).boxed()
        };
        observing.flatten_stream().boxed()
    }

    pub async fn remove(
        &self,
        instance_id: &str,
    ) -> Result<ProviderInstallState, ProviderSetupError> {
        let services = &self.services;
        let managed = services
            .require_instance(instance_id, "remove-install", true)
            .await?;
        let checks = services.checks();
        let entries = checks.read_entries(instance_id, "remove-install").await?;
        let protected_paths = checks.protected_paths(&entries);
        let removed = managed.installation.remove(&protected_paths).await;
        removed.map_err(failure(instance_id))?;
        checks.refresh_driver_instances(managed.driver).await;
        Ok(managed.installation.state())
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "provider_installation_tests.rs"]
mod tests;

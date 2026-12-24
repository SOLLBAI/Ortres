#![allow(dead_code)]

//! Port of `packages/provider-muse/src/server/status.ts`, with `discoverMuseModels` and
//! `resolveMuseStartupTimeoutMs` of `modelCatalog.ts`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Map, Value, json};

use super::server_adapter::{CreateMuseHostFn, MuseHost};
use super::server_maintenance::parse_muse_version;
use super::settings::MuseSettings;
use crate::muse::{muse_model_capabilities, muse_models_from_list};
use crate::provider_core::server_snapshot_probe::{
    BuildServerProviderInput, ProbeCommands, ProviderProbeResult, ServerProviderPresentation,
    build_server_provider, compact_slash_command, provider_models_from_settings, timeout_option,
};
use crate::server_sdk::MuseSdkHostOptions;
use crate::server_status::{
    is_command_missing_error, provider_probe_environment, resolve_provider_probe_timeout_ms,
};

/// `DEFAULT_TIMEOUT_MS`.
const DEFAULT_TIMEOUT_MS: u64 = 4_000;

/// `resolveMuseStartupTimeoutMs`.
pub fn resolve_muse_startup_timeout_ms(environment: &HashMap<String, String>) -> u64 {
    resolve_provider_probe_timeout_ms("muse", 8_000, environment)
}

/// What `checkMuseProviderStatus` reads from its services.
#[derive(Clone)]
pub struct MuseStatusServices {
    pub commands: ProbeCommands,
    pub create_host: CreateMuseHostFn,
}

/// Closes the host once, also when the discovery is dropped by its timeout.
struct ScopedHost(Mutex<Option<Arc<dyn MuseHost>>>);

impl ScopedHost {
    fn take(&self) -> Option<Arc<dyn MuseHost>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take()
    }

    async fn close(&self) {
        if let Some(host) = self.take() {
            let _ = tokio::spawn(host.close()).await;
        }
    }
}

impl Drop for ScopedHost {
    fn drop(&mut self) {
        if let Some(host) = self.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn(host.close());
        }
    }
}

/// `discoverMuseModels`; the error is the text of the failure.
pub async fn discover_muse_models(
    create_host: &CreateMuseHostFn,
    settings: &MuseSettings,
    environment: &HashMap<String, String>,
    cwd: Option<&str>,
) -> Result<Vec<Value>, String> {
    let options = MuseSdkHostOptions {
        binary_path: settings.binary_path.clone(),
        environment: Some(environment.clone()),
        cwd: cwd.map(str::to_owned),
        read_only: Some(true),
        startup_timeout_ms: Some(resolve_muse_startup_timeout_ms(environment)),
        ..MuseSdkHostOptions::default()
    };
    let host = create_host(options, Arc::new(|_| ()))
        .await
        .map_err(|error| error.to_string())?;
    let listing = host.request("model/list", json!({}));
    let scope = ScopedHost(Mutex::new(Some(host)));
    let listed = listing.await;
    scope.close().await;
    muse_models_from_list(&listed.map_err(|error| error.message)?)
        .map_err(|error| error.to_string())
}

/// `buildServerProvider` with `MUSE_PRESENTATION`.
fn snapshot(
    settings: &MuseSettings,
    checked_at: &str,
    models: Vec<Value>,
    installed: bool,
    version: Option<String>,
    status: &'static str,
    message: Option<&str>,
) -> Map<String, Value> {
    build_server_provider(BuildServerProviderInput {
        driver: None,
        presentation: ServerProviderPresentation {
            display_name: "Muse Code",
            show_interaction_mode_toggle: Some(false),
            reports_context_window: Some(true),
            // Muse has no accept-edits mode; map only :ask-me and :unrestricted.
            supported_runtime_modes: Some(vec!["approval-required", "full-access"]),
            ..ServerProviderPresentation::default()
        },
        enabled: settings.enabled,
        checked_at,
        models: provider_models_from_settings(
            models,
            &settings.custom_models,
            &muse_model_capabilities(None),
        ),
        slash_commands: if settings.enabled {
            vec![compact_slash_command()]
        } else {
            Vec::new()
        },
        probe: ProviderProbeResult {
            installed,
            version,
            status,
            auth: json!({ "status": "unknown" }),
            message: message.map(str::to_owned),
            usage_limits: None,
        },
    })
}

/// `makePendingMuseProvider`; `checked_at` is `DateTime.now`.
pub fn make_pending_muse_provider(settings: &MuseSettings, checked_at: &str) -> Map<String, Value> {
    let message = if settings.enabled {
        "Checking Muse Code CLI availability..."
    } else {
        "Muse Code is disabled in Ortres settings."
    };
    snapshot(
        settings,
        checked_at,
        Vec::new(),
        false,
        None,
        "warning",
        Some(message),
    )
}

/// `checkMuseProviderStatus`; `checked_at` is `DateTime.now`.
pub async fn check_muse_provider_status(
    services: &MuseStatusServices,
    settings: &MuseSettings,
    environment: &HashMap<String, String>,
    cwd: Option<&str>,
    checked_at: &str,
) -> Map<String, Value> {
    if !settings.enabled {
        return make_pending_muse_provider(settings, checked_at);
    }
    let environment = provider_probe_environment(environment);
    let failed = |installed: bool, version: Option<String>, message: &str| {
        snapshot(
            settings,
            checked_at,
            Vec::new(),
            installed,
            version,
            "error",
            Some(message),
        )
    };
    let version_result = services
        .commands
        .run(
            &settings.binary_path,
            &["--version"],
            &environment,
            cwd.filter(|cwd| !cwd.is_empty()),
            resolve_provider_probe_timeout_ms("muse", DEFAULT_TIMEOUT_MS, &environment),
        )
        .await;
    let output = match version_result {
        None => return failed(true, None, "Muse Code CLI version check timed out."),
        Some(Err(error)) if is_command_missing_error(&error) => {
            return failed(
                false,
                None,
                "Muse Code CLI (`muse`) was not found. Install Muse Code and run `muse login` on this Ortres server host.",
            );
        }
        Some(Err(_)) => {
            return failed(
                true,
                None,
                "Failed to execute Muse Code CLI. Check its binary path on this Ortres server host.",
            );
        }
        Some(Ok(output)) => output,
    };
    if output.code != 0 {
        // Muse runs with MUSE_NO_AUTO_UPDATE=1, so a launcher whose runtime was never fetched
        // (common after a mise upgrade) refuses to install it; a manual run completes setup.
        let message = if output.stderr.contains("installed binary is missing") {
            "Muse Code has not finished installing. Run `muse --version` on this Ortres server host, then refresh its status."
        } else {
            "Muse Code CLI is installed but failed to run."
        };
        return failed(true, None, message);
    }
    let version = parse_muse_version(&format!("{}\n{}", output.stdout, output.stderr));

    // Startup shares the override, so the catalog keeps its 4 seconds on top of it.
    let catalog = timeout_option(
        &services.commands.sleep,
        resolve_muse_startup_timeout_ms(&environment) + 4_000,
        discover_muse_models(&services.create_host, settings, &environment, cwd),
    )
    .await;
    let Some(Ok(models)) = catalog else {
        return failed(
            true,
            version,
            "Muse Code SDK could not read the model catalog. Check your Muse installation and run `muse login` on this Ortres server host.",
        );
    };
    // MSP has no auth signal and serves cached models while logged out; failures surface on first
    // turn.
    let (status, message) = if models.is_empty() {
        (
            "warning",
            Some(
                "Muse Code returned no models. Run `muse login` on this Ortres server host and refresh its status.",
            ),
        )
    } else {
        ("ready", None)
    };
    snapshot(settings, checked_at, models, true, version, status, message)
}

#[cfg(test)]
#[path = "status_tests.rs"]
mod status_tests;

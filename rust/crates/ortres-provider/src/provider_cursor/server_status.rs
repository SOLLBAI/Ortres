#![allow(dead_code, clippy::type_complexity)]

//! Port of `packages/provider-cursor/src/server/status.ts` without the model catalog, which is
//! in `cursor_models.rs`.

use std::collections::HashMap;
use std::sync::Arc;

use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value, json};

use super::settings::CursorSettings;
use crate::cursor_models::{
    CursorSdkModel, CursorSdkParameterChoice, CursorSdkParameterDefinition,
    CursorSdkParameterValue, CursorSdkVariant, build_cursor_discovered_models_from_sdk,
};
use crate::provider_core::server_snapshot_probe::{
    BuildServerProviderInput, ProviderProbeResult, ServerProviderPresentation, Sleep,
    build_server_provider, compact_slash_command, provider_models_from_settings, timeout_option,
};
use crate::server_cursor_sdk_catalog::{
    CatalogModel, CatalogUser, CursorSdkCatalogError, ReadCursorSdkCatalog,
};
use crate::server_status::resolve_provider_probe_timeout_ms;

const CURSOR_SDK_CATALOG_TIMEOUT_MS: u64 = 15_000;

/// What `checkCursorProviderStatus` reads from its services.
#[derive(Clone)]
pub struct CursorStatusServices {
    pub read_catalog: ReadCursorSdkCatalog,
    pub sleep: Sleep,
    /// `Effect.logWarning` with the failure's `cause`.
    pub log_warning: Arc<dyn Fn(&str, &str) + Send + Sync>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorAuthenticationType {
    ApiKey,
    Browser,
}

impl CursorAuthenticationType {
    fn as_str(self) -> &'static str {
        match self {
            Self::ApiKey => "api-key",
            Self::Browser => "browser",
        }
    }
}

/// `CURSOR_PRESENTATION`.
fn presentation() -> ServerProviderPresentation {
    ServerProviderPresentation {
        display_name: "Cursor",
        supports_conversation_rollback: Some(true),
        show_interaction_mode_toggle: Some(true),
        ..ServerProviderPresentation::default()
    }
}

/// `providerModelsFromSettings(…, EMPTY_CAPABILITIES)`.
fn models_from_settings(discovered: Vec<Value>, settings: &CursorSettings) -> Vec<Value> {
    provider_models_from_settings(
        discovered,
        &settings.custom_models,
        &json!({ "optionDescriptors": [] }),
    )
}

/// The snapshot of a probe that found no models.
fn fallback_snapshot(
    settings: &CursorSettings,
    checked_at: &str,
    slash_commands: Vec<Value>,
    installed: bool,
    status: &'static str,
    auth_status: &str,
    message: String,
) -> Map<String, Value> {
    build_server_provider(BuildServerProviderInput {
        driver: None,
        presentation: presentation(),
        enabled: settings.enabled,
        checked_at,
        models: models_from_settings(Vec::new(), settings),
        slash_commands,
        probe: ProviderProbeResult {
            installed,
            version: None,
            status,
            auth: json!({ "status": auth_status }),
            message: Some(message),
            usage_limits: None,
        },
    })
}

fn disabled_snapshot(settings: &CursorSettings, checked_at: &str) -> Map<String, Value> {
    fallback_snapshot(
        settings,
        checked_at,
        Vec::new(),
        false,
        "warning",
        "unknown",
        "Cursor is disabled in Ortres settings.".to_owned(),
    )
}

/// `buildInitialCursorProviderSnapshot`; `checked_at` is `DateTime.now`.
pub fn build_initial_cursor_provider_snapshot(
    settings: &CursorSettings,
    checked_at: &str,
) -> Map<String, Value> {
    if !settings.enabled {
        return disabled_snapshot(settings, checked_at);
    }
    fallback_snapshot(
        settings,
        checked_at,
        vec![compact_slash_command()],
        true,
        "warning",
        "unknown",
        "Checking Cursor SDK availability...".to_owned(),
    )
}

/// The `SDKModel`s of a catalog snapshot, as `cursor_models.rs` reads them.
pub fn cursor_sdk_models(models: &[CatalogModel]) -> Vec<CursorSdkModel> {
    models
        .iter()
        .map(|model| CursorSdkModel {
            id: model.id.clone(),
            display_name: model.display_name.clone(),
            aliases: model.aliases.clone(),
            parameters: model.parameters.as_ref().map(|parameters| {
                parameters
                    .iter()
                    .map(|parameter| CursorSdkParameterDefinition {
                        id: parameter.id.clone(),
                        display_name: parameter.display_name.clone(),
                        values: parameter
                            .values
                            .iter()
                            .map(|choice| CursorSdkParameterChoice {
                                value: choice.value.clone(),
                                display_name: choice.display_name.clone(),
                            })
                            .collect(),
                    })
                    .collect()
            }),
            variants: model.variants.as_ref().map(|variants| {
                variants
                    .iter()
                    .map(|variant| CursorSdkVariant {
                        params: variant
                            .params
                            .iter()
                            .map(|parameter| CursorSdkParameterValue {
                                id: parameter.id.clone(),
                                value: parameter.value.clone(),
                            })
                            .collect(),
                        is_default: variant.is_default,
                        is_max_mode: variant.is_max_mode,
                    })
                    .collect()
            }),
        })
        .collect()
}

/// `cursorSdkAuth`.
fn cursor_sdk_auth(user: Option<&CatalogUser>, kind: CursorAuthenticationType) -> Value {
    let api_key_name = user
        .map(|user| js_trim(&user.api_key_name))
        .filter(|name| !name.is_empty());
    let label = match (kind, api_key_name) {
        (CursorAuthenticationType::Browser, _) => "Cursor account".to_owned(),
        (CursorAuthenticationType::ApiKey, Some(name)) => format!("Cursor API key ({name})"),
        (CursorAuthenticationType::ApiKey, None) => "Cursor API key".to_owned(),
    };
    let mut auth = json!({ "status": "authenticated", "type": kind.as_str(), "label": label });
    let email = user
        .and_then(|user| user.user_email.as_deref())
        .map(js_trim)
        .filter(|email| !email.is_empty());
    if let Some(email) = email {
        auth["email"] = json!(email);
    }
    auth
}

/// `CursorProviderProbeResult`.
pub struct CursorProviderProbeResult {
    pub version: Option<String>,
    pub status: &'static str,
    pub auth: Value,
    pub message: Option<String>,
}

/// `joinProviderMessages`.
fn join_provider_messages(messages: [Option<&str>; 2]) -> Option<String> {
    let parts: Vec<&str> = messages
        .into_iter()
        .flatten()
        .map(js_trim)
        .filter(|message| !message.is_empty())
        .collect();
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// `buildCursorProviderSnapshot`.
pub fn build_cursor_provider_snapshot(
    checked_at: &str,
    settings: &CursorSettings,
    parsed: CursorProviderProbeResult,
    discovered_models: Vec<Value>,
    discovery_warning: Option<&str>,
) -> Map<String, Value> {
    build_server_provider(BuildServerProviderInput {
        driver: None,
        presentation: presentation(),
        enabled: settings.enabled,
        checked_at,
        models: models_from_settings(discovered_models, settings),
        slash_commands: vec![compact_slash_command()],
        probe: ProviderProbeResult {
            installed: true,
            status: if discovery_warning.is_some() && parsed.status == "ready" {
                "warning"
            } else {
                parsed.status
            },
            message: join_provider_messages([parsed.message.as_deref(), discovery_warning]),
            version: parsed.version,
            auth: parsed.auth,
            usage_limits: None,
        },
    })
}

fn catalog_failure_message(
    failure: &CursorSdkCatalogError,
    kind: CursorAuthenticationType,
) -> &'static str {
    let browser = kind == CursorAuthenticationType::Browser;
    if failure.authentication_failure {
        if browser {
            "Cursor sign-in expired or was rejected. Sign in again in provider settings."
        } else {
            "Cursor SDK authentication failed. Check CURSOR_API_KEY."
        }
    } else if failure.plan_required() {
        if browser {
            "Cursor needs a paid plan to run in Ortres. Upgrade this account or sign in with a different one."
        } else {
            "Cursor needs a paid plan to run in Ortres. Upgrade the account that owns CURSOR_API_KEY or use a key from a paid account."
        }
    } else {
        "Cursor SDK catalog request failed. Check server logs for details."
    }
}

/// `checkCursorProviderStatus`; `checked_at` is `DateTime.now`.
pub async fn check_cursor_provider_status(
    services: &CursorStatusServices,
    settings: &CursorSettings,
    environment: &HashMap<String, String>,
    authentication_type: CursorAuthenticationType,
    checked_at: &str,
) -> Map<String, Value> {
    if !settings.enabled {
        return disabled_snapshot(settings, checked_at);
    }
    let failed = |auth_status: &str, message: String| {
        fallback_snapshot(
            settings,
            checked_at,
            Vec::new(),
            true,
            "error",
            auth_status,
            message,
        )
    };
    let Some(api_key) = environment
        .get("CURSOR_API_KEY")
        .map(|key| js_trim(key))
        .filter(|key| !key.is_empty())
    else {
        return failed(
            "unauthenticated",
            "Sign in with Cursor or add CURSOR_API_KEY in provider settings.".to_owned(),
        );
    };

    let timeout_ms =
        resolve_provider_probe_timeout_ms("cursor", CURSOR_SDK_CATALOG_TIMEOUT_MS, environment);
    let read_catalog = || {
        timeout_option(
            &services.sleep,
            timeout_ms,
            (services.read_catalog)(api_key.to_owned()),
        )
    };
    // api.cursor.com latency is intermittent; one slow read should not flip the provider to error.
    let read = match read_catalog().await {
        Some(read) => Some(read),
        None => read_catalog().await,
    };
    let snapshot = match read {
        Some(Ok(snapshot)) => snapshot,
        Some(Err(failure)) => {
            (services.log_warning)("Cursor SDK catalog probe failed", &failure.cause);
            let auth_status = if failure.authentication_failure {
                "unauthenticated"
            } else {
                "unknown"
            };
            let message = catalog_failure_message(&failure, authentication_type);
            return failed(auth_status, message.to_owned());
        }
        None => {
            return failed(
                "unknown",
                format!("Cursor SDK catalog request timed out after {timeout_ms}ms."),
            );
        }
    };

    let discovered = build_cursor_discovered_models_from_sdk(&cursor_sdk_models(&snapshot.models));
    let discovery_warning = discovered
        .is_empty()
        .then_some("Cursor SDK model discovery returned no built-in models.");
    build_cursor_provider_snapshot(
        checked_at,
        settings,
        CursorProviderProbeResult {
            version: None,
            status: "ready",
            auth: cursor_sdk_auth(snapshot.user.as_ref(), authentication_type),
            message: None,
        },
        discovered,
        discovery_warning,
    )
}

#[cfg(test)]
#[path = "status_tests.rs"]
mod status_tests;

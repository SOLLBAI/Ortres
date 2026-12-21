#![allow(dead_code)]

//! Port of `packages/provider-fx/src/server/status.ts` (411 lines).
//!
//! Declarations: `fxPresentation`, `FX_MODEL_CAPABILITIES`, `FX_BUILT_IN_BACKENDS`,
//! `FxBackendProbe`, `fxModels`, `fxSubProviders`, `snapshot`,
//! `buildInitialFxProviderSnapshot`, `runFxCli`, `readFxCli`, `FxStatus`,
//! `decodeFxStatus`, `FxModels`, `decodeFxModels`, `FxProfileSettings`,
//! `decodeFxProfileSettings`, `VERSION_PROBE_TIMEOUT_MS`, `fxAuth`,
//! `fxStatusBackend`, `readFxConfiguredBackends`, `probeFxBackend`,
//! `checkFxProviderStatus`, `readFxDefaultChoice`. Depends on the `acpSupport`
//! (#2097), `shell` (#2120–#2191), `model`, and `snapshotProbe` ports. Effects
//! become futures over an injected spawner; the contracts snapshot types are
//! modelled locally with exact JSON field names.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::provider_fx::server_acp_support::{
    FX_DEFAULT_MODEL_SLUG, FX_DRIVER_KIND, FX_FULL_ACCESS_MODE_ID, FX_SUPPORTED_RUNTIME_MODES,
    FxModelChoice, fx_model_slug,
};

/// FxSettings fields this file reads.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FxSettings {
    pub binary_path: Option<String>,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_models: Option<Vec<CustomModel>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomModel {
    pub slug: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_provider: Option<String>,
}

/// `ServerProviderModel` fields this part returns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerProviderModel {
    pub slug: String,
    pub name: String,
    #[serde(
        rename = "subProvider",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub sub_provider: Option<String>,
    #[serde(rename = "isCustom")]
    pub is_custom: bool,
    #[serde(rename = "isDefault", default, skip_serializing_if = "Option::is_none")]
    pub is_default: Option<bool>,
    pub capabilities: ModelCapabilities,
}

/// `createModelCapabilities` output shape (`@ortres/shared/model`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelCapabilities {
    #[serde(
        rename = "optionDescriptors",
        default,
        skip_serializing_if = "Vec::is_empty"
    )]
    pub option_descriptors: Vec<Value>,
}

pub fn create_model_capabilities(option_descriptors: Vec<Value>) -> ModelCapabilities {
    ModelCapabilities { option_descriptors }
}

/// `ServerProviderSubProvider`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerProviderSubProvider {
    pub name: String,
    #[serde(
        rename = "unavailableReason",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub unavailable_reason: Option<String>,
}

/// `ServerProviderAuth`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerProviderAuth {
    pub status: String,
    pub label: Option<String>,
}

/// `ProviderProbeResult` (fields this part fills).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderProbeResult {
    pub installed: bool,
    pub version: Option<String>,
    pub status: String,
    pub auth: ServerProviderAuth,
    pub message: Option<String>,
}

/// `ServerProviderDraft` (fields this part fills).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerProviderDraft {
    pub driver: String,
    pub presentation: FxPresentation,
    pub enabled: bool,
    #[serde(rename = "checkedAt")]
    pub checked_at: String,
    pub models: Vec<ServerProviderModel>,
    pub installed: bool,
    pub version: Option<String>,
    pub status: String,
    pub auth: ServerProviderAuth,
    pub message: Option<String>,
    #[serde(
        rename = "subProviders",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub sub_providers: Option<Vec<ServerProviderSubProvider>>,
    #[serde(rename = "supportsTextGeneration")]
    pub supports_text_generation: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FxPresentation {
    #[serde(rename = "displayName")]
    pub display_name: String,
    #[serde(rename = "showInteractionModeToggle")]
    pub show_interaction_mode_toggle: bool,
    #[serde(rename = "supportedRuntimeModes")]
    pub supported_runtime_modes: Vec<String>,
}

pub fn fx_presentation(full_access: bool) -> FxPresentation {
    let mut modes: Vec<String> = FX_SUPPORTED_RUNTIME_MODES
        .iter()
        .map(|mode| (*mode).to_string())
        .collect();
    if full_access {
        modes.push("full-access".to_string());
    }
    FxPresentation {
        display_name: "fx".to_string(),
        show_interaction_mode_toggle: false,
        supported_runtime_modes: modes,
    }
}

/// `FX_EFFORT_OPTION_DESCRIPTOR` fields (`acpSupport`).
pub fn fx_effort_option_descriptor() -> Value {
    serde_json::to_value(&*crate::provider_fx::server_acp_support::FX_EFFORT_OPTION_DESCRIPTOR)
        .unwrap_or(Value::Null)
}

pub fn fx_model_capabilities() -> ModelCapabilities {
    create_model_capabilities(vec![fx_effort_option_descriptor()])
}

/// `FX_BUILT_IN_BACKENDS` (in the order fx's `provider` option lists them).
pub const FX_BUILT_IN_BACKENDS: [FxBuiltinBackend; 3] = [
    FxBuiltinBackend {
        id: "gateway",
        name: "Vercel AI Gateway",
        login: Some("fx login"),
    },
    FxBuiltinBackend {
        id: "codex",
        name: "Codex subscription",
        login: Some("fx login codex"),
    },
    FxBuiltinBackend {
        id: "grok",
        name: "Grok subscription",
        login: Some("fx login grok"),
    },
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FxBuiltinBackend {
    pub id: &'static str,
    pub name: &'static str,
    pub login: Option<&'static str>,
}

/// What `fx status` and `fx models` report for one backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FxBackendProbe {
    pub id: String,
    pub name: String,
    /// Undefined when its status could not be read.
    pub signed_in: Option<bool>,
    pub sign_in_hint: String,
    pub models: Option<Vec<String>>,
}

/**
 * "Default" runs what fx would start a new session on in the thread's
 * folder; the label shows the machine-wide choice. Other models carry their
 * backend in the slug, and only signed-in backends list any.
 */
pub fn fx_models(
    settings: &FxSettings,
    default_model: Option<&str>,
    backends: &[FxBackendProbe],
) -> Vec<ServerProviderModel> {
    let capabilities = fx_model_capabilities();
    let mut models: Vec<ServerProviderModel> = vec![ServerProviderModel {
        slug: FX_DEFAULT_MODEL_SLUG.to_string(),
        name: match default_model {
            None => "Default".to_string(),
            Some(model) => format!("Default ({model})"),
        },
        sub_provider: None,
        is_custom: false,
        is_default: Some(true),
        capabilities: capabilities.clone(),
    }];
    for backend in backends {
        if backend.signed_in == Some(false) {
            continue;
        }
        let Some(backend_models) = &backend.models else {
            continue;
        };
        let mut seen = std::collections::HashSet::new();
        for id in backend_models {
            if seen.insert(id.clone()) {
                models.push(ServerProviderModel {
                    slug: fx_model_slug(&backend.id, id),
                    name: id.clone(),
                    sub_provider: Some(backend.name.clone()),
                    is_custom: false,
                    is_default: None,
                    capabilities: capabilities.clone(),
                });
            }
        }
    }
    if let Some(custom) = &settings.custom_models {
        for model in custom {
            models.push(ServerProviderModel {
                slug: model.slug.clone(),
                name: model.name.clone(),
                sub_provider: model.sub_provider.clone(),
                is_custom: true,
                is_default: None,
                capabilities: capabilities.clone(),
            });
        }
    }
    models
}

pub fn fx_sub_providers(backends: &[FxBackendProbe]) -> Vec<ServerProviderSubProvider> {
    // A failed listing does not stop a backend's models from running; the server keeps its earlier ones.
    backends
        .iter()
        .map(|backend| ServerProviderSubProvider {
            name: backend.name.clone(),
            unavailable_reason: if backend.signed_in == Some(false) {
                Some(backend.sign_in_hint.clone())
            } else {
                None
            },
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
pub fn snapshot(
    settings: &FxSettings,
    checked_at: &str,
    probe: &ProviderProbeResult,
    default_model: Option<&str>,
    backends: &[FxBackendProbe],
    full_access: bool,
) -> ServerProviderDraft {
    ServerProviderDraft {
        driver: FX_DRIVER_KIND.to_string(),
        presentation: fx_presentation(full_access),
        enabled: settings.enabled,
        checked_at: checked_at.to_string(),
        models: fx_models(settings, default_model, backends),
        installed: probe.installed,
        version: probe.version.clone(),
        status: probe.status.clone(),
        auth: probe.auth.clone(),
        message: probe.message.clone(),
        sub_providers: if backends.is_empty() {
            None
        } else {
            Some(fx_sub_providers(backends))
        },
        // Every `fx acp` session is saved under `~/.fx` and ACP has no session
        // delete, so a throwaway text-generation session would stay on disk.
        supports_text_generation: false,
    }
}

pub fn build_initial_fx_provider_snapshot(
    settings: &FxSettings,
    checked_at: &str,
) -> ServerProviderDraft {
    snapshot(
        settings,
        checked_at,
        &ProviderProbeResult {
            installed: settings.enabled,
            version: None,
            status: "warning".to_string(),
            auth: ServerProviderAuth {
                status: "unknown".to_string(),
                label: None,
            },
            message: Some(if settings.enabled {
                "Checking fx CLI availability...".to_string()
            } else {
                "fx is disabled in Ortres settings.".to_string()
            }),
        },
        None,
        &[],
        false,
    )
}

/// Reads a file at the given path, or returns `None` when it is unavailable.
pub type FxFileReader = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// `ChildProcessSpawner.spawn` equivalent: returns stdout + exit code.
pub type SpawnFn = Arc<
    dyn Fn(
            String,
            Vec<String>,
            Option<String>,
        ) -> Pin<Box<dyn Future<Output = Result<SpawnOutput, SpawnError>> + Send>>
        + Send
        + Sync,
>;

#[derive(Debug, Clone, PartialEq)]
pub struct SpawnOutput {
    pub stdout: String,
    pub code: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnError {
    pub message: String,
    pub missing_command: bool,
}

impl SpawnError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            missing_command: false,
        }
    }
    pub fn command_missing() -> Self {
        Self {
            message: "ENOENT".to_string(),
            missing_command: true,
        }
    }
}

/// `runFxCli` (lines 152–168): resolves the spawn command, collects output.
pub async fn run_fx_cli(
    spawn: &SpawnFn,
    settings: &FxSettings,
    args: &[&str],
    environment: &HashMap<String, String>,
    cwd: Option<&str>,
) -> Result<SpawnOutput, SpawnError> {
    let command = settings.binary_path.as_deref().unwrap_or("fx");
    let (resolved_command, resolved_args) = resolve_spawn(command, args, environment);
    spawn(resolved_command, resolved_args, cwd.map(str::to_string)).await
}

fn resolve_spawn(
    command: &str,
    args: &[&str],
    _environment: &HashMap<String, String>,
) -> (String, Vec<String>) {
    // resolveSpawnCommand handles Windows `.cmd` shims; the injected spawner receives the base command.
    (
        command.to_string(),
        args.iter().map(|arg| (*arg).to_string()).collect(),
    )
}

/// `readFxCli` (lines 171–182): stdout of a successful run, or None; timeout via AUTH_TIMEOUT.
pub async fn read_fx_cli(
    spawn: &SpawnFn,
    settings: &FxSettings,
    args: &[&str],
    environment: &HashMap<String, String>,
    cwd: Option<&str>,
    timeout: std::time::Duration,
) -> Option<String> {
    match tokio::time::timeout(timeout, run_fx_cli(spawn, settings, args, environment, cwd)).await {
        Ok(Ok(output)) if output.code == 0 => Some(output.stdout),
        _ => None,
    }
}

/// `FxStatus` (lines 190–198).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FxStatus {
    pub auth: Option<String>,
    pub auth_help: Option<String>,
    pub model: Option<String>,
    pub model_source: Option<String>,
    pub modes: Option<Vec<FxMode>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FxMode {
    pub id: String,
}

/// `decodeFxStatus`.
pub fn decode_fx_status(json: &str) -> Option<FxStatus> {
    serde_json::from_str(json).ok()
}

/// `FxModels` (lines 200–201).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FxModels {
    pub ids: Vec<String>,
}

/// `decodeFxModels`.
pub fn decode_fx_models(json: &str) -> Option<FxModels> {
    serde_json::from_str(json).ok()
}

/// `FxProfileSettings` (lines 202–207).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct FxProfileSettings {
    pub providers: Option<std::collections::BTreeMap<String, Value>>,
}

/// `decodeFxProfileSettings`.
pub fn decode_fx_profile_settings(json: &str) -> Option<FxProfileSettings> {
    serde_json::from_str(json).ok()
}

pub const VERSION_PROBE_TIMEOUT_MS: u64 = 10_000;

/// `AUTH_PROBE_TIMEOUT_MS` from snapshotProbe (used by readFxCli).
pub const AUTH_PROBE_TIMEOUT_MS: u64 = 10_000;

pub fn non_empty_trimmed(value: Option<&str>) -> Option<String> {
    let value = value?.trim_matches(|c: char| {
        matches!(
            c,
            '\u{9}'..='\u{d}'
                | '\u{20}'
                | '\u{a0}'
                | '\u{1680}'
                | '\u{2000}'..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
        )
    });
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

pub fn fx_auth(auth: Option<&str>) -> ServerProviderAuth {
    let method = non_empty_trimmed(auth);
    match method {
        None => ServerProviderAuth {
            status: "unknown".to_string(),
            label: None,
        },
        Some(method) if method == "missing" => ServerProviderAuth {
            status: "unauthenticated".to_string(),
            label: None,
        },
        Some(method) => ServerProviderAuth {
            status: "authenticated".to_string(),
            label: Some(method),
        },
    }
}

pub fn fx_status_backend(model_source: Option<&str>) -> String {
    match non_empty_trimmed(model_source) {
        None => "gateway".to_string(),
        Some(source) => FX_BUILT_IN_BACKENDS
            .iter()
            .find(|backend| backend.name == source)
            .map(|backend| backend.id.to_string())
            .unwrap_or(source),
    }
}

/// Configured endpoints are the `providers` keys of fx's profile settings.
pub fn read_fx_configured_backends(
    environment: &HashMap<String, String>,
    read_file: &dyn Fn(&str) -> Option<String>,
) -> Vec<String> {
    // fx keeps its profile in `FX_HOME` when set, else `~/.fx`.
    let fx_home = environment
        .get("FX_HOME")
        .map(|value| value.trim().to_string());
    let home = environment
        .get("HOME")
        .map(|value| value.trim().to_string());
    let profile = match (fx_home, home) {
        (Some(value), _) if !value.is_empty() => Some(value),
        (_, Some(home)) if !home.is_empty() => Some(format!("{home}/.fx")),
        _ => None,
    };
    let Some(profile) = profile else {
        return Vec::new();
    };
    let settings_path = format!("{profile}/settings.json");
    let text = read_file(&settings_path).unwrap_or_default();
    let providers = decode_fx_profile_settings(&text)
        .and_then(|parsed| parsed.providers)
        .unwrap_or_default();
    // fx's own id rule; the built-in names are reserved.
    providers
        .keys()
        .filter(|id| {
            is_valid_fx_provider_id(id)
                && !FX_BUILT_IN_BACKENDS
                    .iter()
                    .any(|backend| backend.id.eq_ignore_ascii_case(id))
        })
        .cloned()
        .collect()
}

fn is_valid_fx_provider_id(id: &str) -> bool {
    // /^[A-Za-z][\w-]*$/
    let mut chars = id.chars();
    chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic())
        && chars.all(|character| {
            character.is_ascii_alphanumeric() || character == '_' || character == '-'
        })
        && !id.is_empty()
}

/// `probeFxBackend` (lines 253–280).
pub async fn probe_fx_backend(
    spawn: &SpawnFn,
    settings: &FxSettings,
    environment: &HashMap<String, String>,
    backend: &FxBackendProbeInput,
    timeout: std::time::Duration,
) -> FxBackendProbe {
    let mut env = environment.clone();
    env.insert("FX_PROVIDER".to_string(), backend.id.clone());
    env.insert("FX_MODEL".to_string(), FX_DEFAULT_MODEL_SLUG.to_string());
    let status_text =
        read_fx_cli(spawn, settings, &["status", "--json"], &env, None, timeout).await;
    let status = status_text.as_deref().and_then(decode_fx_status);
    let auth_status = fx_auth(status.as_ref().and_then(|status| status.auth.as_deref())).status;
    let signed_in = if auth_status == "unknown" {
        None
    } else {
        Some(auth_status == "authenticated")
    };
    let models = if signed_in == Some(false) {
        None
    } else {
        let models_text =
            read_fx_cli(spawn, settings, &["models", "--json"], &env, None, timeout).await;
        models_text
            .as_deref()
            .and_then(decode_fx_models)
            .map(|models| {
                models
                    .ids
                    .iter()
                    .filter_map(|id| non_empty_trimmed(Some(id)))
                    .collect()
            })
    };
    let sign_in_hint = match &backend.login {
        None => non_empty_trimmed(
            status
                .as_ref()
                .and_then(|status| status.auth_help.as_deref()),
        )
        .unwrap_or_else(|| "fx has no credential for this backend.".to_string()),
        Some(login) => format!("Signed out. Run `{login}` on this machine."),
    };
    FxBackendProbe {
        id: backend.id.clone(),
        name: backend.name.clone(),
        signed_in,
        sign_in_hint,
        models,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FxBackendProbeInput {
    pub id: String,
    pub name: String,
    pub login: Option<String>,
}

/// `checkFxProviderStatus` (lines 286–390).
#[allow(clippy::too_many_lines)]
pub async fn check_fx_provider_status(
    spawn: &SpawnFn,
    settings: &FxSettings,
    environment: &HashMap<String, String>,
    checked_at: &str,
    probe_environment: &HashMap<String, String>,
    read_file: FxFileReader,
) -> ServerProviderDraft {
    if !settings.enabled {
        return snapshot(
            settings,
            checked_at,
            &ProviderProbeResult {
                installed: false,
                version: None,
                status: "warning".to_string(),
                auth: ServerProviderAuth {
                    status: "unknown".to_string(),
                    label: None,
                },
                message: Some("fx is disabled in Ortres settings.".to_string()),
            },
            None,
            &[],
            false,
        );
    }

    let version_result = tokio::time::timeout(
        std::time::Duration::from_millis(VERSION_PROBE_TIMEOUT_MS),
        run_fx_cli(spawn, settings, &["--version"], probe_environment, None),
    )
    .await;
    let version_output = match version_result {
        Ok(Ok(output)) => output,
        Ok(Err(error)) => {
            let missing = error.missing_command;
            return snapshot(
                settings,
                checked_at,
                &ProviderProbeResult {
                    installed: !missing,
                    version: None,
                    status: "error".to_string(),
                    auth: ServerProviderAuth {
                        status: "unknown".to_string(),
                        label: None,
                    },
                    message: Some(if missing {
                        "fx is not installed or not on PATH.".to_string()
                    } else {
                        "Failed to run `fx --version`.".to_string()
                    }),
                },
                None,
                &[],
                false,
            );
        }
        Err(_) => {
            return snapshot(
                settings,
                checked_at,
                &ProviderProbeResult {
                    installed: true,
                    version: None,
                    status: "error".to_string(),
                    auth: ServerProviderAuth {
                        status: "unknown".to_string(),
                        label: None,
                    },
                    message: Some("Failed to run `fx --version`.".to_string()),
                },
                None,
                &[],
                false,
            );
        }
    };
    let version = parse_cli_version(&version_output.stdout);
    if version_output.code != 0 {
        return snapshot(
            settings,
            checked_at,
            &ProviderProbeResult {
                installed: true,
                version,
                status: "error".to_string(),
                auth: ServerProviderAuth {
                    status: "unknown".to_string(),
                    label: None,
                },
                message: Some("fx is installed but failed to run.".to_string()),
            },
            None,
            &[],
            false,
        );
    }

    let status_text = read_fx_cli(
        spawn,
        settings,
        &["status", "--json"],
        probe_environment,
        None,
        std::time::Duration::from_millis(AUTH_PROBE_TIMEOUT_MS),
    )
    .await;
    let status = status_text.as_deref().and_then(decode_fx_status);

    let mut backend_inputs: Vec<FxBackendProbeInput> = FX_BUILT_IN_BACKENDS
        .iter()
        .map(|backend| FxBackendProbeInput {
            id: backend.id.to_string(),
            name: backend.name.to_string(),
            login: backend.login.map(str::to_string),
        })
        .collect();
    for id in read_fx_configured_backends(environment, &*read_file) {
        backend_inputs.push(FxBackendProbeInput {
            name: id.clone(),
            id,
            login: None,
        });
    }
    let mut backends: Vec<FxBackendProbe> = Vec::new();
    for input in &backend_inputs {
        backends.push(
            probe_fx_backend(
                spawn,
                settings,
                probe_environment,
                input,
                std::time::Duration::from_millis(AUTH_PROBE_TIMEOUT_MS),
            )
            .await,
        );
    }

    let default_model =
        non_empty_trimmed(status.as_ref().and_then(|status| status.model.as_deref()));
    let default_backend_id = fx_status_backend(
        status
            .as_ref()
            .and_then(|status| status.model_source.as_deref()),
    );
    let default_backend = backends
        .iter()
        .find(|backend| backend.id == default_backend_id);
    // A ready snapshot replaces the model list, so every backend that may be signed in must have listed.
    let listed: Vec<&FxBackendProbe> = backends
        .iter()
        .filter(|backend| backend.signed_in != Some(false))
        .collect();
    let listing_failed = listed.is_empty() || listed.iter().any(|backend| backend.models.is_none());
    let signed_in_backend = backends
        .iter()
        .find(|backend| backend.signed_in == Some(true));
    let status_auth = fx_auth(status.as_ref().and_then(|status| status.auth.as_deref()));
    let auth = if status_auth.status != "authenticated"
        && let Some(signed_in) = signed_in_backend
    {
        ServerProviderAuth {
            status: "authenticated".to_string(),
            label: Some(signed_in.name.clone()),
        }
    } else {
        status_auth
    };
    let (probe_status, probe_message) = if auth.status == "unauthenticated" {
        ("error", Some("Run `fx login` to sign in.".to_string()))
    } else if auth.status == "unknown" {
        (
            "warning",
            Some("fx is installed but login state could not be determined.".to_string()),
        )
    } else if let Some(default_backend) = default_backend
        && default_backend.signed_in == Some(false)
    {
        (
            "warning",
            Some(format!(
                "fx's default backend, {}, is signed out. Pick a model on another backend or sign in.",
                default_backend.name
            )),
        )
    } else if listing_failed {
        (
            "warning",
            Some(
                "fx is installed but model listing failed. Model options may be incomplete."
                    .to_string(),
            ),
        )
    } else {
        ("ready", None)
    };
    let full_access = status
        .as_ref()
        .and_then(|status| status.modes.as_ref())
        .is_some_and(|modes| modes.iter().any(|mode| mode.id == FX_FULL_ACCESS_MODE_ID));
    snapshot(
        settings,
        checked_at,
        &ProviderProbeResult {
            installed: true,
            version,
            status: probe_status.to_string(),
            auth,
            message: probe_message,
        },
        default_model.as_deref(),
        &backends,
        full_access,
    )
}

/// `readFxDefaultChoice` (lines 396–411).
pub async fn read_fx_default_choice(
    spawn: &SpawnFn,
    settings: &FxSettings,
    environment: &HashMap<String, String>,
    cwd: &str,
) -> Option<FxModelChoice> {
    let status_text = read_fx_cli(
        spawn,
        settings,
        &["status", "--json"],
        environment,
        Some(cwd),
        std::time::Duration::from_millis(AUTH_PROBE_TIMEOUT_MS),
    )
    .await;
    let status = status_text.as_deref().and_then(decode_fx_status)?;
    let model = non_empty_trimmed(status.model.as_deref())?;
    Some(FxModelChoice {
        backend: Some(fx_status_backend(status.model_source.as_deref())),
        model,
    })
}

/// `parseCliVersionResult` equivalent for `--version` stdout.
pub fn parse_cli_version(stdout: &str) -> Option<String> {
    // snapshotProbe takes the first version-like token.
    for token in stdout.split_whitespace() {
        let cleaned = token.trim_matches(|c: char| !c.is_ascii_digit() && c != '.');
        let parts: Vec<&str> = cleaned.split('.').collect();
        if parts.len() == 3
            && parts
                .iter()
                .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
        {
            return Some(cleaned.to_string());
        }
    }
    None
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn settings(enabled: bool) -> FxSettings {
        FxSettings {
            binary_path: None,
            enabled,
            custom_models: None,
        }
    }

    fn probe(
        id: &str,
        name: &str,
        signed_in: Option<bool>,
        models: Option<Vec<&str>>,
    ) -> FxBackendProbe {
        FxBackendProbe {
            id: id.to_string(),
            name: name.to_string(),
            signed_in,
            sign_in_hint: "Signed out. Run `fx login` on this machine.".to_string(),
            models: models.map(|items| items.iter().map(|item| (*item).to_string()).collect()),
        }
    }

    // TS: snapshot branches (initial snapshot, presentation, sub-providers)
    #[test]
    fn initial_snapshot_and_presentation_follow_settings() {
        let enabled = build_initial_fx_provider_snapshot(&settings(true), "2026-01-01T00:00:00Z");
        assert_eq!(enabled.driver, "fx");
        assert_eq!(enabled.presentation.display_name, "fx");
        assert!(!enabled.presentation.show_interaction_mode_toggle);
        assert_eq!(
            enabled.presentation.supported_runtime_modes,
            ["approval-required", "auto"]
        );
        assert!(!enabled.supports_text_generation);
        assert_eq!(
            enabled.message.as_deref(),
            Some("Checking fx CLI availability...")
        );
        assert_eq!(enabled.models.len(), 1);
        assert_eq!(enabled.models[0].name, "Default");

        let disabled = build_initial_fx_provider_snapshot(&settings(false), "2026-01-01T00:00:00Z");
        assert_eq!(
            disabled.message.as_deref(),
            Some("fx is disabled in Ortres settings.")
        );
        assert!(!disabled.installed);

        let full = fx_presentation(true);
        assert_eq!(
            full.supported_runtime_modes,
            ["approval-required", "auto", "full-access"]
        );
    }

    #[test]
    fn fx_models_and_sub_providers_follow_sign_in_state() {
        let backends = vec![
            probe(
                "gateway",
                "Vercel AI Gateway",
                Some(true),
                Some(vec!["gpt-5", "gpt-5"]),
            ),
            probe("codex", "Codex subscription", Some(false), None),
            probe("grok", "Grok subscription", None, None),
        ];
        let models = fx_models(&settings(true), Some("gpt-5"), &backends);
        assert_eq!(models[0].name, "Default (gpt-5)");
        assert!(models.iter().any(|model| model.slug.contains("gpt-5")));
        assert!(
            !models
                .iter()
                .any(|model| model.sub_provider.as_deref() == Some("Codex subscription"))
        );
        let subs = fx_sub_providers(&backends);
        assert_eq!(subs.len(), 3);
        assert_eq!(
            subs[1].unavailable_reason.as_deref(),
            Some("Signed out. Run `fx login` on this machine.")
        );
        assert_eq!(subs[0].unavailable_reason, None);
    }

    // TS: auth / status-backend / schema decoders (pure branches)
    #[test]
    fn fx_auth_and_status_backend_mapping() {
        assert_eq!(fx_auth(None).status, "unknown");
        assert_eq!(fx_auth(Some("  ")).status, "unknown");
        assert_eq!(fx_auth(Some("missing")).status, "unauthenticated");
        let authenticated = fx_auth(Some(" oauth "));
        assert_eq!(authenticated.status, "authenticated");
        assert_eq!(authenticated.label.as_deref(), Some("oauth"));

        assert_eq!(fx_status_backend(None), "gateway");
        assert_eq!(fx_status_backend(Some("Codex subscription")), "codex");
        assert_eq!(fx_status_backend(Some("Vercel AI Gateway")), "gateway");
        assert_eq!(
            fx_status_backend(Some("custom-endpoint")),
            "custom-endpoint"
        );

        let status = decode_fx_status(
            r#"{"auth":"oauth","auth_help":"run fx login","model":"gpt-5","model_source":"Codex subscription","modes":[{"id":"full-access"}]}"#,
        )
        .expect("status");
        assert_eq!(status.model.as_deref(), Some("gpt-5"));
        assert_eq!(status.modes.expect("modes")[0].id, "full-access");
        assert_eq!(
            decode_fx_models(r#"{"ids":["a","b"]}"#)
                .expect("models")
                .ids,
            ["a", "b"]
        );
        assert!(decode_fx_models(r#"{"nope":[]}"#).is_none());
        let profile =
            decode_fx_profile_settings(r#"{"providers":{"custom":{}}}"#).expect("profile");
        assert!(profile.providers.expect("providers").contains_key("custom"));
        assert_eq!(VERSION_PROBE_TIMEOUT_MS, 10_000);
        assert_eq!(AUTH_PROBE_TIMEOUT_MS, 10_000);
    }

    #[test]
    fn configured_backends_filter_reserved_and_invalid_ids() {
        use std::collections::HashMap as Map;
        let env = Map::from([("FX_HOME".to_string(), "/fx-home".to_string())]);
        let backends = read_fx_configured_backends(&env, &|path| {
            assert_eq!(path, "/fx-home/settings.json");
            Some(
                r#"{"providers":{"gateway":{},"Codex":{},"custom-1":{},"1bad":{},"ok_id":{}}}"#
                    .to_string(),
            )
        });
        assert_eq!(backends, ["custom-1", "ok_id"]);

        let home_env = Map::from([("HOME".to_string(), "/home/u".to_string())]);
        let from_home = read_fx_configured_backends(&home_env, &|path| {
            assert_eq!(path, "/home/u/.fx/settings.json");
            Some(r#"{"providers":{"mine":{}}}"#.to_string())
        });
        assert_eq!(from_home, ["mine"]);
        assert!(read_fx_configured_backends(&Map::new(), &|_| None).is_empty());
    }

    #[tokio::test]
    async fn probe_backend_reads_status_and_models() {
        let spawn: SpawnFn = Arc::new(|_command, args, _cwd| {
            Box::pin(async move {
                if args == ["status", "--json"] {
                    Ok(SpawnOutput {
                        stdout: r#"{"auth":"oauth"}"#.to_string(),
                        code: 0,
                    })
                } else if args == ["models", "--json"] {
                    Ok(SpawnOutput {
                        stdout: r#"{"ids":["gpt-5",""]}"#.to_string(),
                        code: 0,
                    })
                } else {
                    Ok(SpawnOutput {
                        stdout: String::new(),
                        code: 1,
                    })
                }
            })
        });
        let env = HashMap::new();
        let probed = probe_fx_backend(
            &spawn,
            &settings(true),
            &env,
            &FxBackendProbeInput {
                id: "gateway".to_string(),
                name: "Vercel AI Gateway".to_string(),
                login: Some("fx login".to_string()),
            },
            std::time::Duration::from_secs(5),
        )
        .await;
        assert_eq!(probed.signed_in, Some(true));
        assert_eq!(probed.models, Some(vec!["gpt-5".to_string()]));
        assert_eq!(
            probed.sign_in_hint,
            "Signed out. Run `fx login` on this machine."
        );
    }

    #[tokio::test]
    async fn default_choice_reads_status_in_cwd() {
        let spawn: SpawnFn = Arc::new(|_command, args, cwd| {
            Box::pin(async move {
                assert_eq!(args, ["status", "--json"]);
                assert_eq!(cwd.as_deref(), Some("/ws"));
                Ok(SpawnOutput {
                    stdout: r#"{"model":"gpt-5","model_source":"Codex subscription"}"#.to_string(),
                    code: 0,
                })
            })
        });
        let choice = read_fx_default_choice(&spawn, &settings(true), &HashMap::new(), "/ws")
            .await
            .expect("choice");
        assert_eq!(choice.backend.as_deref(), Some("codex"));
        assert_eq!(choice.model, "gpt-5");
    }
}

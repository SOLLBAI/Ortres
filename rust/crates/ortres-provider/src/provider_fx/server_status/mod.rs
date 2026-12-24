#![allow(dead_code)]

//! Port of `packages/provider-fx/src/server/status.ts`.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value, json};

use super::server_acp_support::{
    FX_DEFAULT_MODEL_SLUG, FX_DRIVER_KIND, FX_EFFORT_OPTION_DESCRIPTOR, FX_FULL_ACCESS_MODE_ID,
    FX_SUPPORTED_RUNTIME_MODES, FxModelChoice, fx_model_slug,
};
use super::settings::FxSettings;
pub use crate::provider_core::server_snapshot_probe::AUTH_PROBE_TIMEOUT_MS;
use crate::provider_core::server_snapshot_probe::{
    BuildServerProviderInput, ProbeCommands, ProviderProbeResult, ServerProviderPresentation,
    build_server_provider, non_empty_trimmed, provider_models_from_settings,
};
use crate::server_status::{
    CommandResult, is_command_missing_error, parse_cli_version_result, provider_probe_environment,
    resolve_provider_probe_timeout_ms,
};

fn fx_presentation(full_access: bool) -> ServerProviderPresentation {
    let mut modes = FX_SUPPORTED_RUNTIME_MODES.to_vec();
    if full_access {
        modes.push("full-access");
    }
    ServerProviderPresentation {
        display_name: "fx",
        show_interaction_mode_toggle: Some(false),
        supported_runtime_modes: Some(modes),
        ..ServerProviderPresentation::default()
    }
}

/// `FX_MODEL_CAPABILITIES`.
fn fx_model_capabilities() -> Value {
    json!({ "optionDescriptors": [*FX_EFFORT_OPTION_DESCRIPTOR] })
}

struct FxBackend {
    id: String,
    name: String,
    login: Option<&'static str>,
}

/// fx's built-in backends, in the order its `provider` option lists them: id, name, login.
const FX_BUILT_IN_BACKENDS: [(&str, &str, &str); 3] = [
    ("gateway", "Vercel AI Gateway", "fx login"),
    ("codex", "Codex subscription", "fx login codex"),
    ("grok", "Grok subscription", "fx login grok"),
];

/// What `fx status` and `fx models` report for one backend.
struct FxBackendProbe {
    id: String,
    name: String,
    /// `None` when its status could not be read.
    signed_in: Option<bool>,
    sign_in_hint: String,
    models: Option<Vec<String>>,
}

/// "Default" runs what fx would start a new session on in the thread's folder; the label shows the
/// machine-wide choice. Other models carry their backend in the slug, and only signed-in backends
/// list any.
fn fx_models(
    settings: &FxSettings,
    default_model: Option<&str>,
    backends: &[FxBackendProbe],
) -> Vec<Value> {
    let capabilities = fx_model_capabilities();
    let mut models = vec![json!({
        "slug": FX_DEFAULT_MODEL_SLUG,
        "name": default_model
            .map_or_else(|| "Default".to_owned(), |model| format!("Default ({model})")),
        "isCustom": false,
        "isDefault": true,
        "capabilities": capabilities,
    })];
    for backend in backends
        .iter()
        .filter(|backend| backend.signed_in != Some(false))
    {
        let mut seen = HashSet::new();
        for id in backend
            .models
            .iter()
            .flatten()
            .filter(|id| seen.insert(*id))
        {
            models.push(json!({
                "slug": fx_model_slug(&backend.id, id),
                "name": id,
                "subProvider": backend.name,
                "isCustom": false,
                "capabilities": capabilities,
            }));
        }
    }
    provider_models_from_settings(models, &settings.custom_models, &capabilities)
}

/// A failed listing does not stop a backend's models from running; the server keeps its earlier
/// ones.
fn fx_sub_providers(backends: &[FxBackendProbe]) -> Vec<Value> {
    backends
        .iter()
        .map(|backend| {
            if backend.signed_in == Some(false) {
                json!({ "name": backend.name, "unavailableReason": backend.sign_in_hint })
            } else {
                json!({ "name": backend.name })
            }
        })
        .collect()
}

fn snapshot(
    settings: &FxSettings,
    checked_at: &str,
    probe: ProviderProbeResult,
    default_model: Option<&str>,
    backends: &[FxBackendProbe],
    full_access: bool,
) -> Map<String, Value> {
    let mut draft = build_server_provider(BuildServerProviderInput {
        driver: Some(FX_DRIVER_KIND),
        presentation: fx_presentation(full_access),
        enabled: settings.enabled,
        checked_at,
        models: fx_models(settings, default_model, backends),
        slash_commands: Vec::new(),
        probe,
    });
    if !backends.is_empty() {
        draft.insert(
            "subProviders".to_owned(),
            Value::from(fx_sub_providers(backends)),
        );
    }
    // Every `fx acp` session is saved under `~/.fx` and ACP has no session delete, so a throwaway
    // text-generation session would stay on disk.
    draft.insert("supportsTextGeneration".to_owned(), json!(false));
    draft
}

fn unknown_auth_probe(
    installed: bool,
    version: Option<String>,
    status: &'static str,
    message: &str,
) -> ProviderProbeResult {
    ProviderProbeResult {
        installed,
        version,
        status,
        auth: json!({ "status": "unknown" }),
        message: Some(message.to_owned()),
        usage_limits: None,
    }
}

/// `buildInitialFxProviderSnapshot`; `checked_at` is `DateTime.now`.
pub fn build_initial_fx_provider_snapshot(
    settings: &FxSettings,
    checked_at: &str,
) -> Map<String, Value> {
    let message = if settings.enabled {
        "Checking fx CLI availability..."
    } else {
        "fx is disabled in Ortres settings."
    };
    let probe = unknown_auth_probe(settings.enabled, None, "warning", message);
    snapshot(settings, checked_at, probe, None, &[], false)
}

/// `runFxCli` within `timeout_ms`; `None` when it does not answer in time.
async fn run_fx_cli(
    commands: &ProbeCommands,
    settings: &FxSettings,
    args: &[&str],
    environment: &HashMap<String, String>,
    cwd: Option<&str>,
    timeout_ms: u64,
) -> Option<Result<CommandResult, String>> {
    let command = if settings.binary_path.is_empty() {
        "fx"
    } else {
        &settings.binary_path
    };
    commands
        .run(command, args, environment, cwd, timeout_ms)
        .await
}

/// Stdout of a successful run, or none. Never opens an ACP session, which fx would save.
async fn read_fx_cli(
    commands: &ProbeCommands,
    settings: &FxSettings,
    args: &[&str],
    environment: &HashMap<String, String>,
    cwd: Option<&str>,
) -> Option<String> {
    let timeout_ms =
        resolve_provider_probe_timeout_ms(FX_DRIVER_KIND, AUTH_PROBE_TIMEOUT_MS, environment);
    let output = run_fx_cli(commands, settings, args, environment, cwd, timeout_ms)
        .await?
        .ok()?;
    (output.code == 0).then_some(output.stdout)
}

/// `fx status --json`: `auth` names the login method, `missing` when signed out. `model_source`
/// names a backend other than the gateway, by its label for a built-in one and its id for a
/// configured endpoint. fx 0.0.14+ also lists the ACP session `modes`; 0.0.13 omits them.
#[derive(Default)]
struct FxStatus {
    auth: Option<String>,
    auth_help: Option<String>,
    model: Option<String>,
    model_source: Option<String>,
    modes: Vec<String>,
}

fn decode_fx_status(text: &str) -> Option<FxStatus> {
    let parsed: Value = serde_json::from_str(text).ok()?;
    let fields = parsed.as_object()?;
    let read = |key: &str| match fields.get(key) {
        None => Some(None),
        Some(value) => value.as_str().map(|text| Some(text.to_owned())),
    };
    Some(FxStatus {
        auth: read("auth")?,
        auth_help: read("auth_help")?,
        model: read("model")?,
        model_source: read("model_source")?,
        modes: match fields.get("modes") {
            None => Vec::new(),
            Some(modes) => modes
                .as_array()?
                .iter()
                .map(|mode| mode.get("id")?.as_str().map(str::to_owned))
                .collect::<Option<_>>()?,
        },
    })
}

fn decode_fx_models(text: &str) -> Option<Vec<String>> {
    let parsed: Value = serde_json::from_str(text).ok()?;
    parsed
        .get("ids")?
        .as_array()?
        .iter()
        .map(|id| id.as_str().map(str::to_owned))
        .collect()
}

const VERSION_PROBE_TIMEOUT_MS: u64 = 10_000;

fn fx_auth(auth: Option<&str>) -> Value {
    match non_empty_trimmed(auth).as_deref() {
        None => json!({ "status": "unknown" }),
        Some("missing") => json!({ "status": "unauthenticated" }),
        Some(method) => json!({ "status": "authenticated", "label": method }),
    }
}

fn fx_status_backend(model_source: Option<&str>) -> String {
    let Some(source) = non_empty_trimmed(model_source) else {
        return "gateway".to_owned();
    };
    FX_BUILT_IN_BACKENDS
        .iter()
        .find(|(_, name, _)| *name == source)
        .map_or(source, |(id, _, _)| (*id).to_owned())
}

/// fx's own id rule, `/^[A-Za-z][\w-]*$/`; the built-in names are reserved.
fn is_configured_backend_id(id: &str) -> bool {
    id.starts_with(|char: char| char.is_ascii_alphabetic())
        && id
            .chars()
            .all(|char| char.is_ascii_alphanumeric() || char == '_' || char == '-')
        && !FX_BUILT_IN_BACKENDS
            .iter()
            .any(|(built_in, _, _)| built_in.eq_ignore_ascii_case(id))
}

/// Configured endpoints are the `providers` keys of fx's profile settings.
fn read_fx_configured_backends(environment: &HashMap<String, String>) -> Vec<String> {
    let folder = |name: &str| {
        environment
            .get(name)
            .map(|folder| js_trim(folder))
            .filter(|folder| !folder.is_empty())
    };
    // fx keeps its profile in `FX_HOME` when set, else `~/.fx`.
    let Some(profile) = folder("FX_HOME")
        .map(|home| Path::new(home).to_path_buf())
        .or_else(|| Some(Path::new(folder("HOME")?).join(".fx")))
    else {
        return Vec::new();
    };
    let settings: Option<Value> =
        std::fs::read(profile.join("settings.json"))
            .ok()
            .and_then(|bytes| {
                let text = String::from_utf8_lossy(&bytes);
                serde_json::from_str(text.strip_prefix('\u{feff}').unwrap_or(&text)).ok()
            });
    let Some(providers) = settings
        .as_ref()
        .and_then(|settings| settings.get("providers")?.as_object())
    else {
        return Vec::new();
    };
    providers
        .keys()
        .filter(|id| is_configured_backend_id(id))
        .cloned()
        .collect()
}

/// `FX_PROVIDER` points `fx status` and `fx models` at one backend. fx refuses a backend without a
/// saved model unless `FX_MODEL` names one; any value does, since neither command uses it.
async fn probe_fx_backend(
    commands: &ProbeCommands,
    settings: &FxSettings,
    environment: &HashMap<String, String>,
    backend: FxBackend,
) -> FxBackendProbe {
    let mut env = environment.clone();
    env.insert("FX_PROVIDER".to_owned(), backend.id.clone());
    env.insert("FX_MODEL".to_owned(), FX_DEFAULT_MODEL_SLUG.to_owned());
    let status = read_fx_cli(commands, settings, &["status", "--json"], &env, None)
        .await
        .and_then(|text| decode_fx_status(&text))
        .unwrap_or_default();
    let signed_in = match fx_auth(status.auth.as_deref())["status"].as_str() {
        Some("authenticated") => Some(true),
        Some("unauthenticated") => Some(false),
        _ => None,
    };
    let models = if signed_in == Some(false) {
        None
    } else {
        read_fx_cli(commands, settings, &["models", "--json"], &env, None)
            .await
            .and_then(|text| decode_fx_models(&text))
            .map(|ids| {
                ids.iter()
                    .filter_map(|id| non_empty_trimmed(Some(id)))
                    .collect()
            })
    };
    FxBackendProbe {
        sign_in_hint: match backend.login {
            None => non_empty_trimmed(status.auth_help.as_deref())
                .unwrap_or_else(|| "fx has no credential for this backend.".to_owned()),
            Some(login) => format!("Signed out. Run `{login}` on this machine."),
        },
        id: backend.id,
        name: backend.name,
        signed_in,
        models,
    }
}

/// `checkFxProviderStatus`: reads `fx --version`, `fx status --json` (the default backend and
/// model) and, for every backend, its sign-in and `fx models --json`.
pub async fn check_fx_provider_status(
    commands: &ProbeCommands,
    settings: &FxSettings,
    environment: &HashMap<String, String>,
    checked_at: &str,
) -> Map<String, Value> {
    let unavailable = |probe| snapshot(settings, checked_at, probe, None, &[], false);
    if !settings.enabled {
        return unavailable(unknown_auth_probe(
            false,
            None,
            "warning",
            "fx is disabled in Ortres settings.",
        ));
    }

    let probe_environment = provider_probe_environment(environment);
    let version_output = run_fx_cli(
        commands,
        settings,
        &["--version"],
        &probe_environment,
        None,
        resolve_provider_probe_timeout_ms(FX_DRIVER_KIND, VERSION_PROBE_TIMEOUT_MS, environment),
    )
    .await;
    let version_output = match version_output {
        Some(Ok(output)) => output,
        Some(Err(error)) if is_command_missing_error(&error) => {
            return unavailable(unknown_auth_probe(
                false,
                None,
                "error",
                "fx is not installed or not on PATH.",
            ));
        }
        _ => {
            return unavailable(unknown_auth_probe(
                true,
                None,
                "error",
                "Failed to run `fx --version`.",
            ));
        }
    };
    let version = parse_cli_version_result(&version_output);
    if version_output.code != 0 {
        return unavailable(unknown_auth_probe(
            true,
            version,
            "error",
            "fx is installed but failed to run.",
        ));
    }

    let status = read_fx_cli(
        commands,
        settings,
        &["status", "--json"],
        &probe_environment,
        None,
    )
    .await
    .and_then(|text| decode_fx_status(&text))
    .unwrap_or_default();
    let built_in = FX_BUILT_IN_BACKENDS
        .iter()
        .map(|(id, name, login)| FxBackend {
            id: (*id).to_owned(),
            name: (*name).to_owned(),
            login: Some(login),
        });
    let configured = read_fx_configured_backends(environment)
        .into_iter()
        .map(|id| FxBackend {
            name: id.clone(),
            id,
            login: None,
        });
    let backends = futures::future::join_all(
        built_in
            .chain(configured)
            .map(|backend| probe_fx_backend(commands, settings, &probe_environment, backend)),
    )
    .await;
    let default_model = non_empty_trimmed(status.model.as_deref());
    let default_backend_id = fx_status_backend(status.model_source.as_deref());
    let signed_out_default = backends
        .iter()
        .find(|backend| backend.id == default_backend_id)
        .filter(|backend| backend.signed_in == Some(false));
    // A ready snapshot replaces the model list, so every backend that may be signed in must have
    // listed.
    let listed: Vec<_> = backends
        .iter()
        .filter(|backend| backend.signed_in != Some(false))
        .collect();
    let listing_failed = listed.is_empty() || listed.iter().any(|backend| backend.models.is_none());
    let signed_in = backends
        .iter()
        .find(|backend| backend.signed_in == Some(true));
    let status_auth = fx_auth(status.auth.as_deref());
    let auth = match signed_in {
        Some(backend) if status_auth["status"] != "authenticated" => {
            json!({ "status": "authenticated", "label": backend.name })
        }
        _ => status_auth,
    };
    let (state, message) = if auth["status"] == "unauthenticated" {
        ("error", Some("Run `fx login` to sign in.".to_owned()))
    } else if auth["status"] == "unknown" {
        (
            "warning",
            Some("fx is installed but login state could not be determined.".to_owned()),
        )
    } else if let Some(backend) = signed_out_default {
        (
            "warning",
            Some(format!(
                "fx's default backend, {}, is signed out. Pick a model on another backend or sign in.",
                backend.name
            )),
        )
    } else if listing_failed {
        (
            "warning",
            Some(
                "fx is installed but model listing failed. Model options may be incomplete."
                    .to_owned(),
            ),
        )
    } else {
        ("ready", None)
    };
    snapshot(
        settings,
        checked_at,
        ProviderProbeResult {
            installed: true,
            version,
            status: state,
            auth,
            message,
            usage_limits: None,
        },
        default_model.as_deref(),
        &backends,
        status
            .modes
            .iter()
            .any(|mode| mode == FX_FULL_ACCESS_MODE_ID),
    )
}

/// `readFxDefaultChoice`: the backend and model fx starts a new session on in `cwd`, which can
/// come from fx's settings for that folder. `None` when `fx status` fails.
pub async fn read_fx_default_choice(
    commands: &ProbeCommands,
    settings: &FxSettings,
    environment: &HashMap<String, String>,
    cwd: &str,
) -> Option<FxModelChoice> {
    let text = read_fx_cli(
        commands,
        settings,
        &["status", "--json"],
        environment,
        Some(cwd),
    )
    .await?;
    let status = decode_fx_status(&text)?;
    Some(FxModelChoice {
        model: non_empty_trimmed(status.model.as_deref())?,
        backend: Some(fx_status_backend(status.model_source.as_deref())),
    })
}

#[cfg(test)]
#[path = "status_tests.rs"]
mod tests;

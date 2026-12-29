//! Port of `packages/provider-acp-registry/src/server/driver.ts` lines 351–671: the snapshot and
//! what a probe or a live session changes in it.

use std::collections::HashMap;

use serde_json::{Map, Value, json};

use super::{
    DRIVER_KIND, Discovery, Provider, SnapshotInspection, acp_registry_snapshot_readiness,
    models_from_discovery, models_of,
};
use crate::provider_acp_registry::server_acp_registry_support::paths::AcpRegistryInspection;
use crate::provider_acp_registry::server_acp_registry_support::with_cline_thinking::{
    ClineAgentInput, is_cline_acp_registry_agent,
};
use crate::provider_acp_registry::server_auth::AcpRegistryAuthCatalog;
use crate::provider_acp_registry::server_probe::AcpRegistryLiveConfiguration;
use crate::provider_acp_registry::server_probe::acp_registry_probe_result::{
    AcpRegistryConfigurationProbe, AcpRegistryConfigurationProbeInput,
    AcpRegistryConfigurationProbeResult, AcpRegistryModelDiscovery, AcpRegistryOperationError,
};
use crate::server_status::provider_probe_environment;
use crate::settings::{AcpRegistrySettings, is_local_acp_source};
use std::sync::Arc;

use futures::FutureExt;
use futures::future::BoxFuture;

#[derive(Debug, Clone)]
pub struct SnapshotIdentity {
    pub instance_id: String,
    pub display_name: Option<String>,
    pub accent_color: Option<String>,
    pub continuation_key: String,
}

pub(crate) fn non_empty(value: Option<&str>) -> Option<&str> {
    value.filter(|value| !value.is_empty())
}

/// `clineThinking`: the level to show on a Cline provider's models, `None` for other agents.
pub(crate) fn cline_thinking<'a>(
    settings: &'a AcpRegistrySettings,
    display_name: Option<&str>,
) -> Option<&'a str> {
    let agent_id = if is_local_acp_source(&settings.source) {
        ""
    } else {
        &settings.agent_id
    };
    is_cline_acp_registry_agent(&ClineAgentInput {
        agent_id,
        command: &settings.command_path,
        args: &settings.command_args,
        display_name: display_name.unwrap_or_default(),
    })
    .then_some(settings.thinking.as_str())
}

const ACP_REGISTRY_CDN_HOSTNAME: &str = "cdn.agentclientprotocol.com";

/// `officialAcpRegistryIconUrlForAgentId` of `packages/contracts/src/acpRegistry.ts`.
fn official_acp_registry_icon_url_for_agent_id(agent_id: &str) -> Option<String> {
    let plain = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    let mut bytes = agent_id.bytes();
    let matches =
        bytes.next().is_some_and(plain) && bytes.all(|byte| plain(byte) || b"._-".contains(&byte));
    matches
        .then(|| format!("https://{ACP_REGISTRY_CDN_HOSTNAME}/registry/v1/latest/{agent_id}.svg"))
}

/// `resolveOfficialAcpRegistryIconUrl` of `packages/contracts/src/acpRegistry.ts`.
fn resolve_official_acp_registry_icon_url(icon: &str) -> Option<String> {
    let url = reqwest::Url::parse(icon).ok()?;
    (url.scheme() == "https"
        && url.host_str() == Some(ACP_REGISTRY_CDN_HOSTNAME)
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none())
    .then(|| url.to_string())
}

pub(crate) struct BaseSnapshot<'a> {
    pub identity: &'a SnapshotIdentity,
    pub settings: &'a AcpRegistrySettings,
    pub checked_at: &'a str,
    pub installed: bool,
    pub version: Option<String>,
    pub status: &'a str,
    pub auth: Map<String, Value>,
    pub documentation_url: Option<&'a str>,
    pub message: Option<&'a str>,
    pub probe: Option<&'a AcpRegistryConfigurationProbeResult>,
    pub probe_error: Option<&'a AcpRegistryOperationError>,
}

pub(crate) fn base_snapshot(input: BaseSnapshot<'_>) -> Provider {
    let settings = input.settings;
    let local = is_local_acp_source(&settings.source);
    let probe = input.probe.map(|probe| &probe.probe);
    let icon_url = if local {
        None
    } else {
        probe
            .and_then(|probe| probe.icon.as_deref())
            .and_then(resolve_official_acp_registry_icon_url)
            .or_else(|| official_acp_registry_icon_url_for_agent_id(&settings.agent_id))
    };
    let thinking = cline_thinking(settings, input.identity.display_name.as_deref());
    let discovery = probe.map(|probe| Discovery {
        models: probe
            .models
            .iter()
            .map(|model| {
                (
                    model.id.clone(),
                    model.name.clone(),
                    model
                        .reasoning_effort
                        .as_ref()
                        .map(|effort| effort.as_ref().map(|effort| json!(effort))),
                )
            })
            .collect(),
        current_model_id: probe.current_model_id.as_deref(),
        config_options: &probe.config_options,
        model_option_ids: probe.model_option_ids.as_deref(),
    });
    let can_authenticate = input.installed
        && match probe {
            Some(probe) => !probe.auth_methods.is_empty(),
            None if local => input
                .probe_error
                .and_then(|error| error.auth_methods.as_ref())
                .is_some_and(|methods| !methods.is_empty()),
            None => !settings.agent_id.is_empty(),
        };

    let mut snapshot = Map::new();
    let mut set = |key: &str, value: Value| {
        snapshot.insert(key.to_owned(), value);
    };
    set("instanceId", json!(input.identity.instance_id));
    set("driver", json!(DRIVER_KIND));
    if let Some(name) = non_empty(input.identity.display_name.as_deref()) {
        set("displayName", json!(name));
    }
    if let Some(color) = non_empty(input.identity.accent_color.as_deref()) {
        set("accentColor", json!(color));
    }
    if let Some(icon_url) = icon_url {
        set("iconUrl", json!(icon_url));
    }
    set(
        "continuation",
        json!({ "groupKey": input.identity.continuation_key }),
    );
    set("enabled", json!(settings.enabled));
    set("installed", json!(input.installed));
    set("version", json!(input.version));
    set(
        "status",
        json!(if settings.enabled {
            input.status
        } else {
            "disabled"
        }),
    );
    let mut auth = input.auth;
    auth.entry("canLogout").or_insert(json!(false));
    set("auth", Value::Object(auth));
    set("checkedAt", json!(input.checked_at));
    let mut setup = Map::new();
    setup.insert("canInstall".to_owned(), json!(false));
    if let Some(url) = non_empty(input.documentation_url) {
        setup.insert("documentationUrl".to_owned(), json!(url));
    }
    setup.insert("canAuthenticate".to_owned(), json!(can_authenticate));
    set("setup", Value::Object(setup));
    if let Some(message) = non_empty(input.message) {
        set("message", json!(message));
    }
    set(
        "models",
        Value::Array(models_from_discovery(
            discovery.as_ref(),
            &settings.custom_models,
            &[],
            thinking,
        )),
    );
    if let Some(probe) = probe {
        let sessions = &probe.session_management;
        set(
            "nativeSessions",
            json!({
                "canList": sessions.can_list,
                "canLoad": sessions.can_load,
                "canResume": sessions.can_resume,
                "canDelete": sessions.can_delete,
            }),
        );
        set(
            "configurableProviders",
            json!(sessions.can_configure_providers),
        );
    }
    set(
        "slashCommands",
        input
            .probe
            .map_or_else(|| json!([]), |probe| json!(probe.slash_commands)),
    );
    set(
        "skills",
        input
            .probe
            .map_or_else(|| json!([]), |probe| json!(probe.skills)),
    );
    snapshot
}

/// The coordinator's `AcpRegistryAvailableCommands`: `slashCommands` and `skills`.
pub fn apply_acp_registry_available_commands(
    provider: &Provider,
    commands: Option<&Value>,
) -> Provider {
    let mut next = provider.clone();
    if let Some(commands) = commands {
        next.insert(
            "slashCommands".to_owned(),
            commands["slashCommands"].clone(),
        );
        next.insert("skills".to_owned(), commands["skills"].clone());
    }
    next
}

pub fn apply_acp_registry_live_configuration(
    provider: &Provider,
    configuration: &AcpRegistryLiveConfiguration,
    custom_models: &[Value],
    previous_models: &[Value],
    cline_thinking: Option<&str>,
) -> Provider {
    let mut snapshot = provider.clone();
    snapshot.shift_remove("message");
    // session/load may omit models (Kimi returns `{}`); keep the probed list and apply any live
    // option descriptors to it.
    let probed_models: Vec<&Value> = models_of(provider)
        .iter()
        .filter(|model| model["isCustom"] != true)
        .collect();
    // A cold-start session can report one placeholder model before its catalog settles, while
    // the probe may already have observed the full catalog. A single model enumerated by an
    // explicit select is not that fallback but the agent's deliberate statement.
    let live_catalog_is_provisional = configuration.models.len() == 1
        && configuration.models_from_model_select != Some(true)
        && probed_models.len() > 1;
    let use_live_catalog = !configuration.models.is_empty() && !live_catalog_is_provisional;
    let selected_probed_model_id = configuration
        .current_model_id
        .as_deref()
        .filter(|id| probed_models.iter().any(|model| model["slug"] == *id))
        .or_else(|| {
            probed_models
                .iter()
                .find(|model| model["isDefault"] == true)
                .and_then(|model| model["slug"].as_str())
        });
    let status = if provider.get("enabled") == Some(&Value::Bool(true)) {
        json!("ready")
    } else {
        provider.get("status").cloned().unwrap_or(Value::Null)
    };
    snapshot.insert("status".to_owned(), status);
    let models = if !use_live_catalog && configuration.config_options.is_empty() {
        with_acp_registry_default_model(models_of(provider), selected_probed_model_id)
    } else {
        let discovery = Discovery {
            models: if use_live_catalog {
                configuration
                    .models
                    .iter()
                    .map(|model| {
                        let effort = model
                            .reasoning_effort
                            .as_ref()
                            .map(|effort| effort.as_ref().map(|effort| json!(effort)));
                        (model.id.clone(), model.name.clone(), effort)
                    })
                    .collect()
            } else {
                let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
                probed_models
                    .iter()
                    .map(|model| (text(&model["slug"]), text(&model["name"]), None))
                    .collect()
            },
            current_model_id: if use_live_catalog {
                configuration.current_model_id.as_deref()
            } else {
                selected_probed_model_id
            },
            config_options: &configuration.config_options,
            model_option_ids: configuration.model_option_ids.as_deref(),
        };
        let previous: Vec<Value> = previous_models
            .iter()
            .filter(|model| model["isCustom"] != true)
            .cloned()
            .collect();
        models_from_discovery(Some(&discovery), custom_models, &previous, cline_thinking)
    };
    snapshot.insert("models".to_owned(), Value::Array(models));
    snapshot
}

fn with_acp_registry_default_model(models: &[Value], current_model_id: Option<&str>) -> Vec<Value> {
    let mut models = models.to_vec();
    let Some(current_model_id) = current_model_id else {
        return models;
    };
    for model in &mut models {
        let is_default = model["slug"] == current_model_id;
        if model["isCustom"] == true || (model["isDefault"] == true) == is_default {
            continue;
        }
        if let Some(model) = model.as_object_mut() {
            model.shift_remove("isDefault");
            if is_default {
                model.insert("isDefault".to_owned(), json!(true));
            }
        }
    }
    models
}

pub(crate) fn apply_acp_registry_url_auth_action(
    provider: &Provider,
    action: Option<Value>,
) -> Provider {
    let mut next = provider.clone();
    let mut auth = next
        .get("auth")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    auth.shift_remove("action");
    if let Some(action) = action.filter(|action| !action.is_null()) {
        auth.insert("action".to_owned(), action);
    }
    next.insert("auth".to_owned(), Value::Object(auth));
    next
}

fn unknown_auth() -> Map<String, Value> {
    Map::from_iter([("status".to_owned(), json!("unknown"))])
}

const CHECKING_READINESS: &str = "Checking ACP Registry agent readiness...";
pub(crate) const CHECKING_AGENT: &str =
    "Checking ACP authentication, models, and commands in the background...";

/// Whether the agent was not asked yet, so that what the snapshot leaves out says nothing. A live
/// session takes the message away while the probe goes on, hence `is_probing`.
pub fn is_acp_registry_check_running(snapshot: &Value, is_probing: bool) -> bool {
    let message = snapshot["message"].as_str();
    let is_announced = matches!(message, Some(CHECKING_READINESS | CHECKING_AGENT));
    snapshot["nativeSessions"].is_null() && (is_announced || is_probing)
}

pub(crate) fn build_initial_acp_registry_snapshot(
    identity: &SnapshotIdentity,
    settings: &AcpRegistrySettings,
    checked_at: &str,
) -> Provider {
    base_snapshot(BaseSnapshot {
        identity,
        settings,
        checked_at,
        installed: false,
        version: None,
        status: "warning",
        auth: unknown_auth(),
        documentation_url: None,
        message: Some(if settings.enabled {
            CHECKING_READINESS
        } else {
            "ACP Registry is disabled in Ortres settings."
        }),
        probe: None,
        probe_error: None,
    })
}

pub struct CheckedSnapshot<'a> {
    pub identity: &'a SnapshotIdentity,
    pub settings: &'a AcpRegistrySettings,
    pub checked_at: &'a str,
    pub inspection: &'a SnapshotInspection,
    pub probe: Option<&'a AcpRegistryConfigurationProbeResult>,
    pub probe_error: Option<&'a AcpRegistryOperationError>,
}

pub fn build_checked_acp_registry_snapshot(input: CheckedSnapshot<'_>) -> Provider {
    let readiness = acp_registry_snapshot_readiness(input.inspection);
    let authentication_error = input
        .probe_error
        .filter(|error| error.reason == "authentication_failed");
    let advertised = authentication_error
        .and_then(|error| error.auth_methods.as_ref())
        .and_then(|methods| {
            methods
                .iter()
                .find(|method| method.id == input.settings.auth_method_id)
                .or_else(|| methods.first())
        });
    let authentication_message = advertised.map(|method| {
        let terminal = method.method_type == "terminal"
            && non_empty(method.command.as_deref()).is_some();
        let env_var_names = method
            .env_var_names
            .as_ref()
            .filter(|names| method.method_type == "env_var" && !names.is_empty());
        if terminal {
            format!(
                "Sign in in provider settings using \"{}\". The login terminal runs on this environment.",
                method.name
            )
        } else if let Some(names) = env_var_names {
            format!(
                "Set {} under this instance's environment variables in provider settings. Ortres will detect it on the next provider refresh.",
                names.join(", ")
            )
        } else {
            format!("Sign in in provider settings using \"{}\".", method.name)
        }
    });
    let documentation_url = match input.inspection {
        SnapshotInspection::Inspected(AcpRegistryInspection::Ready {
            documentation_url, ..
        }) => documentation_url.as_deref(),
        _ => None,
    };
    let version = if is_local_acp_source(&input.settings.source) {
        input
            .probe
            .and_then(|probe| probe.probe.agent_version.clone())
            .or(readiness.version)
    } else {
        readiness.version
    };
    let mut auth = unknown_auth();
    if let Some(probe) = input.probe {
        // Discovery sessions and an empty auth-method list do not prove sign-in.
        auth.insert(
            "canLogout".to_owned(),
            json!(probe.probe.session_management.can_logout),
        );
    } else if let Some(error) = authentication_error {
        auth.insert("status".to_owned(), json!("unauthenticated"));
        if let Some(method) = advertised {
            auth.insert("type".to_owned(), json!(method.method_type));
            auth.insert("label".to_owned(), json!(method.name));
        }
        if let Some(action) = &error.auth_action {
            auth.insert("action".to_owned(), json!(action));
        }
    }
    let message = match input.probe_error {
        Some(error) => Some(authentication_message.unwrap_or_else(|| error.message.clone())),
        None => readiness.message,
    };
    base_snapshot(BaseSnapshot {
        identity: input.identity,
        settings: input.settings,
        checked_at: input.checked_at,
        installed: readiness.installed,
        version,
        // Failed discovery is a warning: an installed agent may still run real turns.
        status: if input.probe_error.is_some() {
            "warning"
        } else {
            readiness.status
        },
        auth,
        documentation_url,
        message: message.as_deref(),
        probe: input.probe,
        probe_error: input.probe_error,
    })
}

/// `AcpRegistryModelDiscovery`, whose `onProbed` is given the snapshot built from the probe.
pub trait ProviderModelDiscovery: Send + Sync {
    fn on_probed<'a>(&'a self, provider: &'a Provider) -> BoxFuture<'a, Vec<String>>;
    fn on_discovered(&self, configuration: AcpRegistryLiveConfiguration) -> BoxFuture<'_, ()>;
}

struct ProbedDiscovery {
    inner: Arc<dyn ProviderModelDiscovery>,
    identity: SnapshotIdentity,
    settings: AcpRegistrySettings,
    checked_at: String,
    inspection: AcpRegistryInspection,
}

impl AcpRegistryModelDiscovery for ProbedDiscovery {
    fn on_probed<'a>(
        &'a self,
        result: &'a AcpRegistryConfigurationProbeResult,
    ) -> BoxFuture<'a, Vec<String>> {
        async move {
            let provider = build_checked_acp_registry_snapshot(CheckedSnapshot {
                identity: &self.identity,
                settings: &self.settings,
                checked_at: &self.checked_at,
                inspection: &SnapshotInspection::Inspected(self.inspection.clone()),
                probe: Some(result),
                probe_error: None,
            });
            self.inner.on_probed(&provider).await
        }
        .boxed()
    }

    fn on_discovered(&self, configuration: AcpRegistryLiveConfiguration) -> BoxFuture<'_, ()> {
        self.inner.on_discovered(configuration)
    }
}

pub struct CheckProviderStatus<'a> {
    pub identity: &'a SnapshotIdentity,
    pub settings: &'a AcpRegistrySettings,
    pub cwd: &'a str,
    pub environment: &'a HashMap<String, String>,
    pub model_discovery: Option<Arc<dyn ProviderModelDiscovery>>,
    pub checked_at: &'a str,
}

pub(crate) fn inspection_failure(detail: &str) -> SnapshotInspection {
    SnapshotInspection::Failed {
        message: format!("Could not inspect ACP Registry agent: {detail}"),
    }
}

pub async fn check_acp_registry_provider_status(
    input: CheckProviderStatus<'_>,
    catalog: &dyn AcpRegistryAuthCatalog,
    probe_configuration: &AcpRegistryConfigurationProbe,
) -> Provider {
    let CheckProviderStatus {
        identity,
        settings,
        checked_at,
        ..
    } = input;
    if !settings.enabled {
        return build_initial_acp_registry_snapshot(identity, settings, checked_at);
    }
    let inspected = catalog.inspect(settings, input.environment).await;
    let checked = |inspection: &SnapshotInspection,
                   probe: Option<&AcpRegistryConfigurationProbeResult>,
                   probe_error: Option<&AcpRegistryOperationError>| {
        build_checked_acp_registry_snapshot(CheckedSnapshot {
            identity,
            settings,
            checked_at,
            inspection,
            probe,
            probe_error,
        })
    };
    let inspection = match inspected {
        Ok(inspection) => inspection,
        Err(failure) => return checked(&inspection_failure(failure.message()), None, None),
    };
    if !matches!(inspection, AcpRegistryInspection::Ready { .. }) {
        return checked(&SnapshotInspection::Inspected(inspection), None, None);
    }
    let model_discovery = input.model_discovery.map(|inner| {
        Arc::new(ProbedDiscovery {
            inner,
            identity: identity.clone(),
            settings: settings.clone(),
            checked_at: checked_at.to_owned(),
            inspection: inspection.clone(),
        }) as Arc<dyn AcpRegistryModelDiscovery>
    });
    let probed = probe_configuration(AcpRegistryConfigurationProbeInput {
        instance_id: identity.instance_id.clone(),
        settings: settings.clone(),
        cwd: input.cwd.to_owned(),
        environment: provider_probe_environment(input.environment),
        model_discovery,
    })
    .await;
    let inspection = SnapshotInspection::Inspected(inspection);
    match probed {
        Ok(probe) => checked(&inspection, Some(&probe), None),
        Err(error) => checked(&inspection, None, Some(&error)),
    }
}

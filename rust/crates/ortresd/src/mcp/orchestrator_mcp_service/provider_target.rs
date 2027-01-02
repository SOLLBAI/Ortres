//! Which provider, model and options a call that starts work runs on.

use ortres_provider::provider_acp_registry::server_driver::is_acp_registry_check_running;
use ortres_provider::provider_options::{
    OptionValue, ProviderOptionChoice, ProviderOptionDescriptor, ProviderOptionSelection,
    SelectProviderOptionDescriptor, with_legacy_ultracode_effort,
};
use ortres_shared::server_settings::is_provider_available;
use ortres_store::thread_records::records::ThreadRecords;
use serde_json::{Map, Value, json};

use super::{OrchestratorMcpError, OrchestratorMcpService, Result, failure, field, text_of, unset};
use crate::managed_settings::RuntimeMode;

/// `OrchestratorMcpTarget`. Resolving reads neither `environment_id` nor `project_id`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct McpTarget {
    pub provider_instance_id: Option<String>,
    pub driver_kind: Option<String>,
    pub model: Option<String>,
    pub options: Option<Vec<ProviderOptionSelection>>,
    pub environment_id: Option<String>,
    pub project_id: Option<String>,
}

/// The input of `resolveTarget`.
#[derive(Debug, Clone, Copy)]
pub struct ResolveTarget<'a> {
    pub parent_thread: &'a Value,
    pub project_id: Option<&'a str>,
    pub target: Option<&'a McpTarget>,
    pub providers: &'a [Value],
    /// Receipt replays start no work, so current settings do not count.
    pub skip_project_enablement_filter: bool,
    /// The model can leave the catalog after its command was accepted. Only for a retry that starts
    /// no run.
    pub skip_advertised_model_check: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedTarget {
    /// An encoded `ModelSelection`.
    pub model_selection: Value,
    pub supported_runtime_modes: Option<Vec<RuntimeMode>>,
}

pub(super) const LISTED_MODEL_LIMIT: usize = 8;

const SERVICE_TIER_OPTION: &str = "serviceTier";
const STANDARD_SERVICE_TIER: &str = "default";

fn option_speed(option: &ProviderOptionChoice) -> Option<&'static str> {
    if option.id == STANDARD_SERVICE_TIER {
        return None;
    }
    if option.id == "ultrafast" {
        return Some("ultrafast");
    }
    if option.id == "fast" || option.id == "priority" {
        return Some("fast");
    }
    match option.label.as_str() {
        "Fast" => Some("fast"),
        "Ultrafast" => Some("ultrafast"),
        _ => None,
    }
}

fn service_tier_select(
    descriptors: &[ProviderOptionDescriptor],
) -> Option<&SelectProviderOptionDescriptor> {
    descriptors.iter().find_map(|descriptor| match descriptor {
        ProviderOptionDescriptor::Select(select) if select.id == SERVICE_TIER_OPTION => {
            Some(select)
        }
        _ => None,
    })
}

fn service_tier_current(select: &SelectProviderOptionDescriptor) -> Option<&str> {
    select.current_value.as_deref().or_else(|| {
        select
            .options
            .iter()
            .find(|choice| choice.is_default == Some(true))
            .map(|choice| choice.id.as_str())
    })
}

pub(super) fn listed_service_tier(
    select: &SelectProviderOptionDescriptor,
    tier: Option<&str>,
) -> Option<String> {
    let tier = tier?;
    let listed = select
        .options
        .iter()
        .find(|choice| choice.id == tier)
        .or_else(|| {
            matches!(tier, "fast" | "priority")
                .then(|| {
                    select
                        .options
                        .iter()
                        .find(|choice| option_speed(choice) == Some("fast"))
                })
                .flatten()
        });
    listed.map(|choice| choice.id.clone())
}

pub(super) fn service_tier_default(
    descriptor: &ProviderOptionDescriptor,
    selected_tier: Option<&str>,
) -> Option<String> {
    let ProviderOptionDescriptor::Select(select) = descriptor else {
        return None;
    };
    if select.id != SERVICE_TIER_OPTION {
        return None;
    }
    let select_tier = match selected_tier {
        Some(tier) => listed_service_tier(select, Some(tier)),
        None => None,
    };
    select_tier.or_else(|| service_tier_current(select).map(str::to_owned))
}

pub(super) fn defaults_to_fast_tier(descriptors: &[ProviderOptionDescriptor]) -> bool {
    let Some(select) = service_tier_select(descriptors) else {
        return false;
    };
    let current = service_tier_current(select);
    select
        .options
        .iter()
        .any(|choice| Some(choice.id.as_str()) == current && option_speed(choice).is_some())
        && select
            .options
            .iter()
            .any(|choice| choice.id == STANDARD_SERVICE_TIER)
}

fn without_unrequested_fast_tier(
    options: Option<Vec<ProviderOptionSelection>>,
    descriptors: Option<&[ProviderOptionDescriptor]>,
) -> Option<Vec<ProviderOptionSelection>> {
    let Some(descriptors) = descriptors else {
        return options;
    };
    if options.as_deref().is_some_and(|options| {
        options
            .iter()
            .any(|option| option.id == SERVICE_TIER_OPTION)
    }) {
        return options;
    }
    if !defaults_to_fast_tier(descriptors) {
        return options;
    }
    let mut next = options.unwrap_or_default();
    next.push(ProviderOptionSelection {
        id: SERVICE_TIER_OPTION.to_owned(),
        value: OptionValue::String(STANDARD_SERVICE_TIER.to_owned()),
    });
    Some(next)
}

pub(super) fn models(provider: &Value) -> &[Value] {
    provider["models"]
        .as_array()
        .map_or(&[], |models| models.as_slice())
}

pub(super) fn advertised_model<'a>(provider: &'a Value, model: &str) -> Option<&'a Value> {
    let by_slug = models(provider)
        .iter()
        .find(|candidate| field(candidate, "slug") == Some(model));
    by_slug.or_else(|| {
        let wanted = model.to_lowercase();
        models(provider).iter().find(|candidate| {
            candidate["aliases"].as_array().is_some_and(|aliases| {
                aliases
                    .iter()
                    .filter_map(Value::as_str)
                    .any(|alias| alias.to_lowercase() == wanted)
            })
        })
    })
}

pub(super) fn option_descriptors(
    model: Option<&Value>,
) -> Result<Option<Vec<ProviderOptionDescriptor>>> {
    let Some(descriptors) = model
        .and_then(|model| model.get("capabilities"))
        .and_then(|capabilities| capabilities.get("optionDescriptors"))
        .filter(|descriptors| !descriptors.is_null())
    else {
        return Ok(None);
    };
    serde_json::from_value(descriptors.clone())
        .map(Some)
        .map_err(|error| OrchestratorMcpError::Defect(error.to_string()))
}

/// `antigravitySuffixedModel`: the model and its thinking level, for ids that end with the level.
fn antigravity_suffixed_model<'a>(
    provider: &Value,
    model: &'a str,
) -> Result<Option<(&'a str, ProviderOptionSelection)>> {
    if field(provider, "driver") != Some("antigravity")
        || advertised_model(provider, model).is_some()
    {
        return Ok(None);
    }
    let Some((family, value)) = model.rsplit_once('-') else {
        return Ok(None);
    };
    let found = models(provider)
        .iter()
        .find(|candidate| field(candidate, "slug") == Some(family));
    let descriptors = option_descriptors(found)?.unwrap_or_default();
    let thinking = descriptors.iter().find_map(|descriptor| match descriptor {
        ProviderOptionDescriptor::Select(select) if select.role.is_some() => Some(select),
        _ => None,
    });
    Ok(thinking
        .filter(|thinking| thinking.options.iter().any(|choice| choice.id == value))
        .map(|thinking| {
            let selection = ProviderOptionSelection {
                id: thinking.id.clone(),
                value: OptionValue::String(value.to_owned()),
            };
            (family, selection)
        }))
}

/// `advertisedModelsHint`.
fn advertised_models_hint(models: &[Value], requested: &str) -> String {
    let last_segment = |slug: &str| slug.rsplit('/').next().unwrap_or(slug).to_lowercase();
    let wanted = last_segment(requested);
    let joined = |slugs: Vec<&str>| slugs.join(", ");
    let close: Vec<&str> = models
        .iter()
        .map(|model| text_of(model, "slug"))
        .filter(|slug| last_segment(slug) == wanted)
        .collect();
    if !close.is_empty() {
        let close = close.into_iter().take(LISTED_MODEL_LIMIT).collect();
        return format!("Did you mean {}?", joined(close));
    }
    let mut listed: Vec<&Value> = models.iter().collect();
    listed.sort_by_key(|model| model["isLegacy"].as_bool().unwrap_or(false));
    listed.truncate(LISTED_MODEL_LIMIT);
    let omitted = models.len() - listed.len();
    let more = if omitted > 0 {
        format!(" and {omitted} more; orchestrator_capabilities with search finds them")
    } else {
        String::new()
    };
    let listed = listed.iter().map(|model| text_of(model, "slug")).collect();
    format!("Advertised models: {}{more}.", joined(listed))
}

fn with_v(version: &str) -> String {
    if version.starts_with('v') {
        version.to_owned()
    } else {
        format!("v{version}")
    }
}

/// `requireAdvertisedModel`: a provider that lists no models accepts any slug, as does an agent
/// that was not asked for its models yet.
pub fn require_advertised_model(provider: &Value, model: &str) -> Result<()> {
    if models(provider).is_empty()
        || advertised_model(provider, model).is_some()
        || is_acp_registry_check_running(provider, false)
    {
        return Ok(());
    }
    let instance = text_of(provider, "instanceId");
    let update_required = provider["updateRequiredModels"]
        .as_array()
        .and_then(|required| {
            required
                .iter()
                .find(|candidate| field(candidate, "slug") == Some(model))
        });
    let message = match update_required {
        None => format!(
            "Model {model} is not advertised by provider {instance}. {}",
            advertised_models_hint(models(provider), model)
        ),
        Some(required) => {
            let detected =
                field(provider, "installedVersion").or_else(|| field(provider, "version"));
            format!(
                "Model {model} needs provider {instance} at {} or newer, but the detected CLI is {}. Ask the user to update it or point the provider's binary path at a newer install.",
                with_v(text_of(required, "minVersion")),
                detected.map_or_else(|| "an unknown version".to_owned(), with_v),
            )
        }
    };
    Err(failure("model_unavailable", message))
}

/// `providerConstraints`.
pub(super) fn provider_constraints(
    provider: Option<&Value>,
    supports_orchestration_v2: bool,
) -> Vec<String> {
    let mut constraints = Vec::new();
    if !supports_orchestration_v2 {
        constraints.push("No V2 provider adapter is registered.".to_owned());
    }
    let Some(provider) = provider else {
        return constraints;
    };
    if !is_provider_available(provider) {
        constraints.push(
            field(provider, "unavailableReason")
                .unwrap_or("Provider driver is unavailable.")
                .to_owned(),
        );
    }
    if provider["enabled"] != true {
        constraints.push("Provider instance is disabled.".to_owned());
        // Disabled snapshots contain placeholders for installation, health, and auth.
        return constraints;
    }
    if provider["installed"] != true {
        constraints.push("Provider executable is not installed.".to_owned());
    }
    let status = text_of(provider, "status");
    if status == "error" || status == "disabled" {
        constraints.push(
            field(provider, "message")
                .map_or_else(|| format!("Provider status is {status}."), str::to_owned),
        );
    }
    if provider["auth"]["status"] == "unauthenticated" {
        constraints.push("Provider is not authenticated.".to_owned());
    }
    constraints
}

/// `knownOptions`.
pub(super) fn known_options(
    options: Option<Vec<ProviderOptionSelection>>,
    descriptors: Option<&[ProviderOptionDescriptor]>,
) -> Option<Vec<ProviderOptionSelection>> {
    let mut options = options?;
    if let Some(descriptors) = descriptors {
        options.retain(|option| {
            descriptors
                .iter()
                .any(|descriptor| descriptor.id() == option.id)
        });
    }
    Some(options)
}

/// `invalidOptionSelections`.
fn invalid_option_selections(
    selections: &[ProviderOptionSelection],
    descriptors: Option<&[ProviderOptionDescriptor]>,
) -> Vec<String> {
    let mut problems = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for selection in selections {
        let id = &selection.id;
        if !seen.insert(id.as_str()) {
            problems.push(format!("Option {id} was specified more than once."));
            continue;
        }
        let Some(descriptors) = descriptors else {
            continue;
        };
        match descriptors.iter().find(|candidate| candidate.id() == id) {
            None => {
                let known: Vec<&str> = descriptors
                    .iter()
                    .map(ProviderOptionDescriptor::id)
                    .collect();
                let known = known.join(", ");
                let known = if known.is_empty() { "none" } else { &known };
                problems.push(format!("Unknown option {id}; supported options: {known}."));
            }
            Some(ProviderOptionDescriptor::Boolean(_)) => {
                if !matches!(selection.value, OptionValue::Bool(_)) {
                    problems.push(format!("Option {id} expects a boolean value."));
                }
            }
            Some(ProviderOptionDescriptor::Select(select)) => {
                let chosen = match &selection.value {
                    OptionValue::String(value) => Some(value),
                    OptionValue::Bool(_) => None,
                };
                if !select
                    .options
                    .iter()
                    .any(|choice| Some(&choice.id) == chosen)
                {
                    let choices: Vec<&str> = select
                        .options
                        .iter()
                        .map(|choice| choice.id.as_str())
                        .collect();
                    problems.push(format!(
                        "Option {id} must be one of: {}.",
                        choices.join(", ")
                    ));
                }
            }
        }
    }
    problems
}

/// `validateModelOptions`.
pub fn validate_model_options(
    provider: &Value,
    model: &str,
    options: Option<&[ProviderOptionSelection]>,
) -> Result<Option<Vec<ProviderOptionSelection>>> {
    let descriptors = option_descriptors(advertised_model(provider, model))?;
    let Some(normalized) = with_legacy_ultracode_effort(descriptors.as_deref(), options) else {
        return Ok(None);
    };
    let invalid = invalid_option_selections(&normalized, descriptors.as_deref());
    if invalid.is_empty() {
        return Ok(Some(normalized));
    }
    Err(failure(
        "invalid_request",
        format!(
            "Model {model} on provider {} rejected options: {}",
            text_of(provider, "instanceId"),
            invalid.join(" ")
        ),
    ))
}

/// Sets a selection where its id already is, as a `Map` does.
fn set_selection(
    selections: &mut Vec<ProviderOptionSelection>,
    selection: ProviderOptionSelection,
) {
    match selections.iter_mut().find(|entry| entry.id == selection.id) {
        Some(entry) => *entry = selection,
        None => selections.push(selection),
    }
}

/// `withWorkspaceModels`: a folder's own provider config can add models.
pub fn with_workspace_models(providers: Vec<Value>, cwd: Option<&str>) -> Vec<Value> {
    let Some(cwd) = cwd else {
        return providers;
    };
    providers
        .into_iter()
        .map(|mut provider| {
            let models = provider["workspaceSnapshots"]
                .as_array()
                .and_then(|snapshots| {
                    snapshots
                        .iter()
                        .find(|snapshot| field(snapshot, "cwd") == Some(cwd))
                })
                .and_then(|snapshot| snapshot.get("models"))
                .cloned();
            if let Some(models) = models {
                provider["models"] = models;
            }
            provider
        })
        .collect()
}

impl OrchestratorMcpService {
    /// `loadOrchestrationCapableInstanceIds`.
    pub(super) async fn orchestration_capable_instances(&self) -> Vec<String> {
        self.adapters.list().await
    }

    /// `parentWorkspaceCwd`: the folder the composer's model picker scans for this thread.
    pub async fn parent_workspace_cwd(&self, parent: &ThreadRecords) -> Option<String> {
        if let Some(path) = field(&parent.thread, "worktreePath").filter(|path| !path.is_empty()) {
            return Some(path.to_owned());
        }
        let project = self
            .projects
            .get_by_id(text_of(&parent.thread, "projectId"))
            .await;
        project.ok().flatten().map(|project| project.workspace_root)
    }

    /// `scanWorkspace`. `None` when this server cannot scan.
    pub(super) async fn scan_workspace(&self, instance_id: &str, cwd: &str) -> Option<Vec<Value>> {
        let scan_cwd = self.projects.workspace_scan_directory(cwd).await;
        self.providers
            .refresh_workspace_snapshot(instance_id, cwd, &scan_cwd)
            .await
    }

    /// `resolveTargetRechecking`: looks at the instance once more before refusing. With
    /// `may_hand_to_node`, a refusal that only a workspace scan could overturn is `DeferredTool`.
    pub async fn resolve_target_rechecking(
        &self,
        input: ResolveTarget<'_>,
        cwd: Option<&str>,
        may_hand_to_node: bool,
    ) -> Result<ResolvedTarget> {
        let inherited = field(&input.parent_thread["modelSelection"], "instanceId");
        let instance_id = input
            .target
            .and_then(|target| target.provider_instance_id.as_deref())
            .or_else(|| {
                input
                    .target
                    .is_none_or(|target| target.driver_kind.is_none())
                    .then_some(inherited)
                    .flatten()
            });
        let providers = with_workspace_models(input.providers.to_vec(), cwd);
        let first = self
            .resolve_target(ResolveTarget {
                providers: &providers,
                ..input
            })
            .await;
        let (Some(instance_id), Err(OrchestratorMcpError::Failure(refused))) =
            (instance_id, &first)
        else {
            return first;
        };
        if refused.code != "provider_unavailable" && refused.code != "model_unavailable" {
            return first;
        }
        let mut providers = self.providers.refresh_instance(instance_id).await;
        if let Some(cwd) = cwd {
            match self.scan_workspace(instance_id, cwd).await {
                Some(scanned) => providers = scanned,
                None if may_hand_to_node => return Err(OrchestratorMcpError::DeferredTool),
                None => {}
            }
        }
        let providers = with_workspace_models(providers, cwd);
        self.resolve_target(ResolveTarget {
            providers: &providers,
            ..input
        })
        .await
    }

    /// `resolveTarget`.
    pub async fn resolve_target(&self, input: ResolveTarget<'_>) -> Result<ResolvedTarget> {
        let requested_instance = input
            .target
            .and_then(|target| target.provider_instance_id.as_deref());
        let requested_driver = input
            .target
            .and_then(|target| target.driver_kind.as_deref());
        let inherited = &input.parent_thread["modelSelection"];
        let inherited_instance = text_of(inherited, "instanceId");
        let capable = self.orchestration_capable_instances().await;
        let is_capable = |provider: &Value| {
            capable
                .iter()
                .any(|id| field(provider, "instanceId") == Some(id.as_str()))
        };
        let mut instance_id = requested_instance.map(str::to_owned);

        if instance_id.is_none()
            && let Some(driver) = requested_driver
        {
            let candidates: Vec<&Value> = input
                .providers
                .iter()
                .filter(|provider| {
                    field(provider, "driver") == Some(driver) && is_capable(provider)
                })
                .collect();
            if candidates.is_empty() {
                return Err(failure(
                    "provider_unavailable",
                    format!("No V2 provider adapter is registered for driver {driver}."),
                ));
            }
            let (mut ordered, rest): (Vec<&Value>, Vec<&Value>) = candidates
                .into_iter()
                .filter(|candidate| provider_constraints(Some(candidate), true).is_empty())
                .partition(|candidate| field(candidate, "instanceId") == Some(inherited_instance));
            ordered.extend(rest);
            for candidate in &ordered {
                let id = text_of(candidate, "instanceId");
                let enabled = input.skip_project_enablement_filter || {
                    let project_id = input
                        .project_id
                        .unwrap_or_else(|| text_of(input.parent_thread, "projectId"));
                    let enabled = self
                        .threads
                        .is_provider_instance_enabled_for_project(project_id, id);
                    enabled
                        .await
                        .map_err(|error| OrchestratorMcpError::Defect(error.to_string()))?
                };
                if enabled {
                    instance_id = Some(id.to_owned());
                    break;
                }
            }
            if instance_id.is_none() {
                let message = if ordered.is_empty() {
                    format!("No available V2 provider instance for driver {driver}.")
                } else {
                    format!("No instance of driver {driver} is enabled for this project.")
                };
                return Err(failure("provider_unavailable", message));
            }
        }
        let instance_id = instance_id.unwrap_or_else(|| inherited_instance.to_owned());

        let Some(provider) = input
            .providers
            .iter()
            .find(|candidate| field(candidate, "instanceId") == Some(&instance_id))
        else {
            return Err(failure(
                "provider_unavailable",
                format!("Provider instance {instance_id} is not registered."),
            ));
        };
        let driver = text_of(provider, "driver");
        if let Some(requested) = requested_driver
            && driver != requested
        {
            return Err(failure(
                "invalid_request",
                format!("Provider instance {instance_id} uses driver {driver}, not {requested}."),
            ));
        }
        let constraints = provider_constraints(Some(provider), is_capable(provider));
        if !constraints.is_empty() {
            return Err(failure(
                "provider_unavailable",
                format!(
                    "Provider {instance_id} cannot run a child task: {}",
                    constraints.join(" ")
                ),
            ));
        }

        let same_instance = instance_id == inherited_instance;
        let requested_model = input.target.and_then(|target| target.model.as_deref());
        let antigravity = match requested_model {
            Some(model) => antigravity_suffixed_model(provider, model)?,
            None => None,
        };
        let model = antigravity
            .as_ref()
            .map(|(family, _)| *family)
            .or(requested_model)
            .or_else(|| {
                if same_instance {
                    field(inherited, "model")
                } else {
                    models(provider)
                        .first()
                        .and_then(|model| field(model, "slug"))
                }
            });
        let Some(model) = model else {
            return Err(failure(
                "model_unavailable",
                format!("Provider {instance_id} has no model available for inheritance."),
            ));
        };
        if requested_model.is_some() && !input.skip_advertised_model_check {
            require_advertised_model(provider, model)?;
        }
        let advertised = advertised_model(provider, model);
        let descriptors = option_descriptors(advertised)?;
        let requested_options = validate_model_options(
            provider,
            model,
            input.target.and_then(|target| target.options.as_deref()),
        )?;

        let inherited_model = text_of(inherited, "model");
        let slug_of = |found: Option<&Value>, or: &str| {
            found
                .and_then(|model| field(model, "slug"))
                .unwrap_or(or)
                .to_owned()
        };
        let inherits = same_instance
            && slug_of(advertised, model)
                == slug_of(advertised_model(provider, inherited_model), inherited_model);
        let mut options = None;
        if inherits {
            let previous: Option<Vec<ProviderOptionSelection>> = match inherited.get("options") {
                Some(options) if !unset(inherited, "options") => {
                    serde_json::from_value(options.clone())
                        .map_err(|error| OrchestratorMcpError::Defect(error.to_string()))?
                }
                _ => None,
            };
            let normalized =
                with_legacy_ultracode_effort(descriptors.as_deref(), previous.as_deref());
            options = known_options(normalized, descriptors.as_deref());
        }
        if requested_options.is_some() || antigravity.is_some() {
            let clears = requested_options.as_ref().is_some_and(Vec::is_empty);
            let mut selections = Vec::new();
            if !clears {
                for selection in options.take().unwrap_or_default() {
                    set_selection(&mut selections, selection);
                }
                if let Some((_, thinking)) = antigravity {
                    set_selection(&mut selections, thinking);
                }
            }
            for selection in requested_options.unwrap_or_default() {
                set_selection(&mut selections, selection);
            }
            options = Some(selections);
        }

        let requested_options_empty = input
            .target
            .and_then(|target| target.options.as_deref())
            .is_some_and(|options| options.is_empty());
        if !inherits || requested_options_empty {
            options = without_unrequested_fast_tier(options, descriptors.as_deref());
        }

        let mut selection = Map::new();
        selection.insert("instanceId".to_owned(), json!(instance_id));
        selection.insert("model".to_owned(), json!(model));
        if let Some(options) = options {
            selection.insert("options".to_owned(), json!(options));
        }
        let supported_runtime_modes = provider["supportedRuntimeModes"].as_array().map(|modes| {
            modes
                .iter()
                .filter_map(|mode| super::runtime_mode_of(mode.as_str()?))
                .collect()
        });
        Ok(ResolvedTarget {
            model_selection: Value::Object(selection),
            supported_runtime_modes,
        })
    }
}

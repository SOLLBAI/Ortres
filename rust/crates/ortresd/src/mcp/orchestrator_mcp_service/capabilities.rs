//! `capabilities`.

use std::collections::{HashMap, HashSet};

use ortres_provider::provider_options::{
    ProviderOptionDescriptor, get_provider_option_current_value,
};
use ortres_shared::js_text::is_js_space;
use ortres_shared::server_settings::resolve_project_provider_instance_enabled;
use serde_json::{Map, Value, json};

use super::inputs::{Arguments, optional, trimmed_within};
use super::provider_target::{
    LISTED_MODEL_LIMIT, advertised_model, defaults_to_fast_tier, known_options, models,
    option_descriptors, provider_constraints, service_tier_default, with_workspace_models,
};
use super::views::{object, or_null};
use super::{LoadedCaller, OrchestratorMcpError, OrchestratorMcpService, Result, field, text_of};
use crate::mcp::mcp_invocation_context::McpInvocationScope;

const FULL_CATALOG_DRIVERS: [&str; 4] = ["codex", "claudeAgent", "muse", "grok"];

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CapabilitiesInput {
    pub search: Option<String>,
}

impl CapabilitiesInput {
    pub fn decode(arguments: &Arguments) -> Option<Self> {
        Some(Self {
            search: optional(arguments, "search", trimmed_within(200))?,
        })
    }
}

fn strings(value: &Value) -> impl Iterator<Item = &str> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

/// `listCapabilityModels`: the models to list, and how many were left out.
fn list_models<'a>(
    provider: &'a Value,
    preferences: &Value,
    is_pinned: impl Fn(&Value) -> bool,
    search_terms: &[String],
) -> (Vec<&'a Value>, usize) {
    let order: HashMap<&str, usize> = strings(&preferences["modelOrder"])
        .enumerate()
        .map(|(index, slug)| (slug, index))
        .collect();
    let hidden: HashSet<&str> = strings(&preferences["hiddenModels"]).collect();
    let mut visible: Vec<&Value> = models(provider)
        .iter()
        .filter(|model| model["isCustom"] == true || !hidden.contains(text_of(model, "slug")))
        .collect();
    visible.sort_by_key(|model| {
        order
            .get(text_of(model, "slug"))
            .copied()
            .unwrap_or(order.len())
    });
    let provider_text = format!(
        "{} {} {}",
        text_of(provider, "instanceId"),
        text_of(provider, "driver"),
        text_of(provider, "displayName")
    )
    .to_lowercase();
    // Whole ids like "codex-work" and their parts both name the provider.
    let provider_words: HashSet<&str> = provider_text
        .split(is_js_space)
        .chain(provider_text.split(|character: char| !character.is_alphanumeric()))
        .collect();
    let model_text = |model: &Value| {
        format!(
            "{} {} {}",
            text_of(model, "slug"),
            text_of(model, "name"),
            text_of(model, "subProvider")
        )
        .to_lowercase()
    };
    // Part of a provider word ("agent" in "claudeAgent") names the provider unless a model matches it.
    let model_terms: Vec<&str> = search_terms
        .iter()
        .map(String::as_str)
        .filter(|term| {
            !provider_words.contains(term)
                && (!provider_text.contains(term)
                    || visible.iter().any(|model| model_text(model).contains(term)))
        })
        .collect();
    if !model_terms.is_empty() {
        let mut matches: Vec<&Value> = visible
            .into_iter()
            .filter(|model| {
                let text = model_text(model);
                model_terms.iter().all(|term| text.contains(term))
            })
            .collect();
        let omitted = matches.len().saturating_sub(LISTED_MODEL_LIMIT);
        matches.truncate(LISTED_MODEL_LIMIT);
        return (matches, omitted);
    }
    let current = visible.iter().filter(|model| model["isLegacy"] != true);
    let limit = if FULL_CATALOG_DRIVERS.contains(&text_of(provider, "driver")) {
        usize::MAX
    } else {
        LISTED_MODEL_LIMIT
    };
    let shown: HashSet<*const Value> = current
        .take(limit)
        .map(|model| std::ptr::from_ref::<Value>(model))
        .collect();
    let total = visible.len();
    let listed: Vec<&Value> = visible
        .into_iter()
        .filter(|model| is_pinned(model) || shown.contains(&std::ptr::from_ref::<Value>(model)))
        .collect();
    let omitted = total - listed.len();
    (listed, omitted)
}

/// `capabilityModelOption`.
fn model_option(descriptor: &ProviderOptionDescriptor, service_tier: Option<&str>) -> Value {
    let values: Vec<Value> = match descriptor {
        ProviderOptionDescriptor::Boolean(_) => vec![json!(false), json!(true)],
        ProviderOptionDescriptor::Select(select) => select
            .options
            .iter()
            .map(|choice| json!(choice.id))
            .collect(),
    };
    let mut option = object([("id", json!(descriptor.id())), ("values", json!(values))]);
    if let Some(default) = service_tier_default(descriptor, service_tier)
        .map(|tier| json!(tier))
        .or_else(|| {
            get_provider_option_current_value(Some(descriptor), None, None)
                .map(|value| json!(value))
        })
    {
        option.insert("default".to_owned(), default);
    }
    Value::Object(option)
}

fn effective_service_tier(
    provider: &Value,
    model: &Value,
    inherited: Option<&Value>,
) -> Option<String> {
    let instance = text_of(provider, "instanceId");
    if let Some(inherited) = inherited
        && field(inherited, "instanceId") == Some(instance)
    {
        let inherited_model = field(inherited, "model");
        let inherited_slug = inherited_model
            .and_then(|model| advertised_model(provider, model))
            .and_then(|model| field(model, "slug"))
            .or(inherited_model);
        if inherited_slug == field(model, "slug") {
            return inherited["options"]
                .as_array()
                .and_then(|options| {
                    options
                        .iter()
                        .find(|option| field(option, "id") == Some("serviceTier"))
                })
                .and_then(|option| field(option, "value"))
                .map(str::to_owned);
        }
    }
    let descriptors = option_descriptors(Some(model)).ok().flatten()?;
    defaults_to_fast_tier(&descriptors).then(|| "default".to_owned())
}

fn model_capability(provider: &Value, model: &Value, inherited: Option<&Value>) -> Result<Value> {
    let slug = text_of(model, "slug");
    let mut shown = object([("id", json!(slug))]);
    let name = text_of(model, "name");
    if name.to_lowercase() != slug.to_lowercase() {
        shown.insert("label".to_owned(), json!(name));
    }
    let options = option_descriptors(Some(model))?.unwrap_or_default();
    if !options.is_empty() {
        let service_tier = effective_service_tier(provider, model, inherited);
        let options = options
            .iter()
            .map(|descriptor| model_option(descriptor, service_tier.as_deref()))
            .collect();
        shown.insert("options".to_owned(), Value::Array(options));
    }
    Ok(Value::Object(shown))
}

fn has_snapshot(provider: &Value, cwd: &str) -> bool {
    provider["workspaceSnapshots"]
        .as_array()
        .is_some_and(|snapshots| {
            snapshots
                .iter()
                .any(|snapshot| field(snapshot, "cwd") == Some(cwd))
        })
}

impl OrchestratorMcpService {
    pub async fn capabilities(
        &self,
        scope: &McpInvocationScope,
        input: CapabilitiesInput,
    ) -> Result<Value> {
        let LoadedCaller { parent, limits } = self.load_caller(scope, &[]).await?;
        let cwd = match &parent {
            Some(parent) => self.parent_workspace_cwd(parent).await,
            None => None,
        };
        let cwd = cwd.as_deref();
        let mut providers = self.providers.get_providers().await;
        if let Some(cwd) = cwd {
            let scans: Vec<String> = providers
                .iter()
                .filter(|provider| provider["enabled"] == true && !has_snapshot(provider, cwd))
                .map(|provider| text_of(provider, "instanceId").to_owned())
                .collect();
            if !scans.is_empty() {
                let scanned = futures::future::join_all(
                    scans
                        .iter()
                        .map(|instance| self.scan_workspace(instance, cwd)),
                )
                .await;
                // Only Node can list what an unscanned folder adds.
                let scanned: Option<Vec<Vec<Value>>> = scanned.into_iter().collect();
                let scanned = scanned.ok_or(OrchestratorMcpError::DeferredTool)?;
                providers = self.providers.get_providers().await;
                // What the threads know of the providers can still be from before the scan.
                for (instance, answer) in scans.iter().zip(scanned) {
                    let is_it = |provider: &&mut Value| text_of(provider, "instanceId") == instance;
                    let of_scan = answer
                        .into_iter()
                        .find(|provider| text_of(provider, "instanceId") == instance);
                    if let (Some(held), Some(of_scan)) = (providers.iter_mut().find(is_it), of_scan)
                    {
                        *held = of_scan;
                    }
                }
            }
        }
        let providers = with_workspace_models(providers, cwd);
        let capable = self.orchestration_capable_instances().await;
        let settings = self.server_settings().await?;
        let inherited = parent
            .as_ref()
            .map(|parent| &parent.thread["modelSelection"]);
        let inherited_field =
            |key: &str| inherited.map_or(Value::Null, |inherited| or_null(inherited, key));
        let search_terms: Vec<String> = input
            .search
            .map(|search| {
                search
                    .to_lowercase()
                    .split(is_js_space)
                    .filter(|term| !term.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();

        let inherited_options = match inherited {
            None => Vec::new(),
            Some(inherited) => {
                let model = providers
                    .iter()
                    .find(|provider| {
                        field(provider, "instanceId") == field(inherited, "instanceId")
                    })
                    .and_then(|provider| {
                        models(provider)
                            .iter()
                            .find(|model| field(model, "slug") == field(inherited, "model"))
                    });
                let descriptors = option_descriptors(model)?;
                let options = match inherited.get("options") {
                    Some(options) => serde_json::from_value(options.clone())
                        .map_err(|error| OrchestratorMcpError::Defect(error.to_string()))?,
                    None => None,
                };
                known_options(options, descriptors.as_deref()).unwrap_or_default()
            }
        };

        let project_id = parent
            .as_ref()
            .map(|parent| text_of(&parent.thread, "projectId"));
        let listed = providers
            .iter()
            .map(|provider| {
                let instance = text_of(provider, "instanceId");
                // Snapshots list instances any project enables; delegate_task checks the caller's.
                let enabled = project_id.is_none_or(|project_id| {
                    resolve_project_provider_instance_enabled(&settings, Some(project_id), instance)
                });
                let mut checked = provider.clone();
                if !enabled {
                    checked["enabled"] = json!(false);
                }
                let constraints =
                    provider_constraints(Some(&checked), capable.iter().any(|id| id == instance));
                let preferences = settings
                    .get("providerModelPreferences")
                    .map_or(&Value::Null, |preferences| &preferences[instance]);
                let is_pinned = |model: &Value| {
                    let slug = field(model, "slug");
                    model["isCustom"] == true
                        || inherited.is_some_and(|inherited| {
                            field(inherited, "instanceId") == Some(instance)
                                && field(inherited, "model") == slug
                        })
                        || settings
                            .get("favorites")
                            .and_then(Value::as_array)
                            .is_some_and(|favorites| {
                                favorites.iter().any(|favorite| {
                                    field(favorite, "provider") == Some(instance)
                                        && field(favorite, "model") == slug
                                })
                            })
                };
                let (models, omitted) =
                    list_models(provider, preferences, is_pinned, &search_terms);
                let models = models
                    .into_iter()
                    .map(|model| model_capability(provider, model, inherited))
                    .collect::<Result<Vec<Value>>>()?;
                let mut shown = object([
                    ("providerInstanceId", json!(instance)),
                    ("driverKind", or_null(provider, "driver")),
                    ("displayName", or_null(provider, "displayName")),
                    ("models", Value::Array(models)),
                ]);
                if omitted > 0 {
                    shown.insert("omittedModels".to_owned(), json!(omitted));
                }
                if let Some(modes) = provider["supportedRuntimeModes"]
                    .as_array()
                    .filter(|modes| !modes.is_empty())
                {
                    shown.insert("runtimeModes".to_owned(), json!(modes));
                }
                let can_run = constraints.is_empty();
                shown.insert("canRunChildTask".to_owned(), json!(can_run));
                shown.insert("canRunCrossProviderChildTask".to_owned(), json!(can_run));
                shown.insert("constraints".to_owned(), json!(constraints));
                Ok(Value::Object(shown))
            })
            .collect::<Result<Vec<Value>>>()?;

        let mut result = Map::new();
        let parent_id = parent
            .as_ref()
            .map_or(Value::Null, |parent| or_null(&parent.thread, "id"));
        result.insert("parentThreadId".to_owned(), parent_id);
        result.insert(
            "inheritedProviderInstanceId".to_owned(),
            inherited_field("instanceId"),
        );
        result.insert("inheritedModel".to_owned(), inherited_field("model"));
        result.insert("inheritedOptions".to_owned(), json!(inherited_options));
        result.insert(
            "runtimeMode".to_owned(),
            json!(limits.runtime_mode.as_str()),
        );
        result.insert(
            "interactionMode".to_owned(),
            json!(limits.interaction_mode.as_str()),
        );
        result.insert("providers".to_owned(), Value::Array(listed));
        result.insert(
            "hostLoad".to_owned(),
            crate::resource_monitor::host_load::capabilities_value(),
        );
        result.insert(
            "features".to_owned(),
            json!({
                "appOwnedSubagents": true,
                "asyncPolling": true,
                "cancellation": true,
                "batchThreadCreation": true,
                "threadManagement": true,
                "incrementalThreadRead": true,
                "scheduledTasks": true,
                "maxBatchThreads": 20,
            }),
        );
        Ok(Value::Object(result))
    }
}

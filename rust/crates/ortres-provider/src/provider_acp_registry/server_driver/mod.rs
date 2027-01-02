//! Port of `packages/provider-acp-registry/src/server/driver.ts` lines 1–350: the probe cache
//! rules and the models of a snapshot.
//!
//! A `ServerProvider` is its contract's JSON object here, as in the other drivers.

mod check_acp_registry_provider_readiness;
mod clear_live_state;
mod snapshot_identity;

use serde_json::{Map, Value, json};

pub use check_acp_registry_provider_readiness::*;
pub use clear_live_state::*;
pub use snapshot_identity::*;

use crate::provider_acp_registry::server_acp_registry_support::paths::AcpRegistryInspection;
use crate::provider_acp_registry::server_acp_registry_support::with_cline_thinking::CLINE_THINKING_LEVELS;
use crate::provider_acp_registry::server_adapter::acp_registry_adapter::CLINE_THINKING_OPTION_ID;
use crate::provider_acp_registry::server_probe::AcpRegistryLiveConfiguration;
use crate::provider_core::server_snapshot_probe::provider_models_from_settings;
use crate::provider_options::{
    OptionRole, ProviderOptionChoice, ProviderOptionDescriptor, SelectProviderOptionDescriptor,
    SelectType,
};

pub const DRIVER_KIND: &str = "acpRegistry";
pub const PROBE_SUCCESS_TTL_MS: u64 = 15 * 60 * 1_000;
pub const PROBE_PROVISIONAL_TTL_MS: u64 = 30 * 1_000;
/// A failed or signed-out probe is reused for this long instead of starting the agent again on
/// every health check; a manual refresh or settings change clears the cache and probes again.
pub const PROBE_FAILURE_TTL_MS: u64 = 5 * 60 * 1_000;

/// A `ServerProvider`.
pub type Provider = Map<String, Value>;

/// The `models` of a snapshot.
pub(crate) fn models_of(provider: &Provider) -> &[Value] {
    provider
        .get("models")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

pub(crate) fn option_descriptors_of(model: &Value) -> Vec<Value> {
    model["capabilities"]["optionDescriptors"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

/// `createModelCapabilities`.
pub(crate) fn capabilities_of(option_descriptors: Vec<Value>) -> Value {
    json!({ "optionDescriptors": option_descriptors })
}

fn acp_registry_probe_ttl_ms(provider: &Provider) -> u64 {
    let discovered = models_of(provider)
        .iter()
        .filter(|model| model["isCustom"] != true)
        .count();
    if discovered <= 1 {
        PROBE_PROVISIONAL_TTL_MS
    } else {
        PROBE_SUCCESS_TTL_MS
    }
}

/// An agent that keeps session/new in its own history and offers no session/delete must not be
/// probed again until its version changes; each probe would leave another empty session behind.
/// `None` never expires.
pub fn acp_registry_probe_expires_at(provider: &Provider, completed_at: u64) -> Option<u64> {
    let can_delete = provider
        .get("nativeSessions")
        .and_then(|sessions| sessions.get("canDelete"));
    (can_delete != Some(&Value::Bool(false)))
        .then(|| completed_at.saturating_add(acp_registry_probe_ttl_ms(provider)))
}

#[derive(Debug, Clone, PartialEq)]
pub struct AcpRegistryEnrichmentEntry {
    pub provider: Provider,
    /// `None` never expires.
    pub expires_at: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AcpRegistryEnrichmentCache {
    pub generation: u64,
    pub entry: Option<AcpRegistryEnrichmentEntry>,
}

pub fn is_acp_registry_cache_valid(
    entry: &AcpRegistryEnrichmentEntry,
    inspected_version: Option<&str>,
    local: bool,
    now: u64,
) -> bool {
    entry.expires_at.is_none_or(|expires_at| expires_at > now)
        && ((local && inspected_version.is_none())
            || entry.provider.get("version").and_then(Value::as_str) == inspected_version)
}

pub fn update_acp_registry_enrichment_cache(
    cache: AcpRegistryEnrichmentCache,
    configuration: &AcpRegistryLiveConfiguration,
    custom_models: &[Value],
    now: u64,
    cline_thinking: Option<&str>,
) -> AcpRegistryEnrichmentCache {
    let Some(entry) = &cache.entry else {
        // No probe has landed yet, but the live session published its configuration to the
        // snapshot. Advance the cache epoch so a probe that was still in flight cannot
        // overwrite that newer state when it lands.
        return AcpRegistryEnrichmentCache {
            generation: cache.generation + 1,
            entry: None,
        };
    };
    let provider = apply_acp_registry_live_configuration(
        &entry.provider,
        configuration,
        custom_models,
        models_of(&entry.provider),
        cline_thinking,
    );
    if provider == entry.provider {
        return cache;
    }
    // The live session advanced the provider past what an in-flight probe started from; bump
    // the epoch so the probe discards its stale result instead of overwriting this entry.
    AcpRegistryEnrichmentCache {
        generation: cache.generation + 1,
        entry: Some(AcpRegistryEnrichmentEntry {
            expires_at: Some(now.saturating_add(acp_registry_probe_ttl_ms(&provider))),
            provider,
        }),
    }
}

const CLINE_THINKING_CHOICES: [(&str, &str); 6] = [
    ("default", "Default"),
    ("none", "None"),
    ("low", "Low"),
    ("medium", "Medium"),
    ("high", "High"),
    ("xhigh", "Extra high"),
];

fn cline_thinking_descriptor(thinking: &str) -> Value {
    let level = thinking.trim().to_lowercase();
    let current_value = if CLINE_THINKING_LEVELS.contains(&level.as_str()) {
        level
    } else {
        "default".to_owned()
    };
    json!(ProviderOptionDescriptor::Select(
        SelectProviderOptionDescriptor {
            id: CLINE_THINKING_OPTION_ID.to_owned(),
            label: "Thinking effort".to_owned(),
            description: Some(
                "Sets Cline's --thinking launch argument; changing it restarts the session."
                    .to_owned(),
            ),
            kind: SelectType::Select,
            options: CLINE_THINKING_CHOICES
                .iter()
                .map(|(id, label)| ProviderOptionChoice {
                    id: (*id).to_owned(),
                    label: (*label).to_owned(),
                    description: None,
                    is_default: (*id == "default").then_some(true),
                })
                .collect(),
            current_value: Some(current_value),
            prompt_injected_values: None,
            role: Some(OptionRole::Reasoning),
        }
    ))
}

fn is_reasoning_select(descriptor: &Value) -> bool {
    descriptor["type"] == "select" && descriptor["role"] == "reasoning"
}

fn with_cline_thinking_option(mut descriptors: Vec<Value>, thinking: Option<&str>) -> Vec<Value> {
    let Some(thinking) = thinking else {
        return descriptors;
    };
    let present = descriptors.iter().any(|descriptor| {
        descriptor["id"] == CLINE_THINKING_OPTION_ID || is_reasoning_select(descriptor)
    });
    if !present {
        descriptors.push(cline_thinking_descriptor(thinking));
    }
    descriptors
}

/// Gives every model of a Cline provider the thinking option. Snapshots can carry models from an
/// older cache or another code path, so this runs on the final snapshot as well.
pub(crate) fn with_cline_thinking_on_models(
    mut provider: Provider,
    thinking: Option<&str>,
) -> Provider {
    if thinking.is_none() {
        return provider;
    }
    if let Some(models) = provider.get_mut("models").and_then(Value::as_array_mut) {
        for model in models {
            let current = option_descriptors_of(model);
            let length = current.len();
            let next = with_cline_thinking_option(current, thinking);
            if next.len() != length {
                model["capabilities"] = capabilities_of(next);
            }
        }
    }
    provider
}

/// The `models`, `currentModelId`, `configOptions` and `modelOptionIds` of a probe or session.
pub struct Discovery<'a> {
    pub models: Vec<(String, String, Option<Option<Value>>)>,
    pub current_model_id: Option<&'a str>,
    pub config_options: &'a [ProviderOptionDescriptor],
    pub model_option_ids: Option<&'a [String]>,
}

fn descriptor_id(descriptor: &Value) -> &str {
    descriptor["id"].as_str().unwrap_or_default()
}

pub(crate) fn models_from_discovery(
    discovery: Option<&Discovery<'_>>,
    custom_models: &[Value],
    previous_models: &[Value],
    cline_thinking: Option<&str>,
) -> Vec<Value> {
    let config_options: Vec<Value> = discovery
        .into_iter()
        .flat_map(|discovery| discovery.config_options)
        .map(|descriptor| json!(descriptor))
        .collect();
    let capabilities = capabilities_of(with_cline_thinking_option(
        config_options.clone(),
        cline_thinking,
    ));
    // Model-specific options describe only the session's current model; other models keep the
    // shared ones plus what an earlier session reported for them.
    let model_option_ids = discovery
        .and_then(|discovery| discovery.model_option_ids)
        .unwrap_or_default();
    let shared: Vec<Value> = config_options
        .into_iter()
        .filter(|descriptor| {
            !model_option_ids
                .iter()
                .any(|id| id == descriptor_id(descriptor))
        })
        .collect();
    let current_model_id = discovery.and_then(|discovery| discovery.current_model_id);
    let capabilities_for = |slug: &str, reasoning_effort: &Option<Option<Value>>| {
        if Some(slug) == current_model_id {
            return capabilities.clone();
        }
        // The levels a model advertises replace the ones an earlier session reported.
        let own = previous_models
            .iter()
            .find(|model| model["slug"] == slug)
            .map(option_descriptors_of)
            .unwrap_or_default()
            .into_iter()
            .filter(|descriptor| {
                !shared
                    .iter()
                    .any(|shared| descriptor_id(shared) == descriptor_id(descriptor))
                    && (reasoning_effort.is_none() || !is_reasoning_select(descriptor))
            });
        let mut descriptors = shared.clone();
        descriptors.extend(own);
        descriptors.extend(reasoning_effort.iter().flatten().cloned());
        capabilities_of(with_cline_thinking_option(descriptors, cline_thinking))
    };
    let discovered = discovery
        .map(|discovery| discovery.models.as_slice())
        .unwrap_or_default();
    let built_in_models = if discovered.is_empty() {
        vec![json!({
            "slug": "default",
            "name": "Default",
            "isCustom": false,
            "isDefault": true,
            "capabilities": capabilities,
        })]
    } else {
        discovered
            .iter()
            .map(|(id, name, reasoning_effort)| {
                let mut model = Map::new();
                model.insert("slug".to_owned(), json!(id));
                model.insert("name".to_owned(), json!(name));
                model.insert("isCustom".to_owned(), json!(false));
                if Some(id.as_str()) == current_model_id {
                    model.insert("isDefault".to_owned(), json!(true));
                }
                model.insert(
                    "capabilities".to_owned(),
                    capabilities_for(id, reasoning_effort),
                );
                Value::Object(model)
            })
            .collect()
    };
    provider_models_from_settings(built_in_models, custom_models, &capabilities)
}

/// What an inspection found, or why it could not look.
pub enum SnapshotInspection {
    Inspected(AcpRegistryInspection),
    Failed { message: String },
}

pub(crate) struct Readiness {
    pub installed: bool,
    pub version: Option<String>,
    pub status: &'static str,
    pub message: Option<String>,
}

pub(crate) fn acp_registry_snapshot_readiness(inspection: &SnapshotInspection) -> Readiness {
    let not_installed =
        |version: Option<String>, status: &'static str, message: String| Readiness {
            installed: false,
            version,
            status,
            message: Some(message),
        };
    let inspection = match inspection {
        SnapshotInspection::Failed { message } => {
            return not_installed(None, "error", message.clone());
        }
        SnapshotInspection::Inspected(inspection) => inspection,
    };
    match inspection {
        AcpRegistryInspection::Ready { version, .. } => Readiness {
            installed: true,
            version: version.clone(),
            status: "ready",
            message: None,
        },
        AcpRegistryInspection::Unconfigured => not_installed(
            None,
            "warning",
            "Select an ACP Registry agent or configure a local ACP executable before starting a thread."
                .to_owned(),
        ),
        AcpRegistryInspection::NotFound { agent_id } => not_installed(
            None,
            "error",
            format!("ACP Registry does not contain agent '{agent_id}'."),
        ),
        AcpRegistryInspection::Unsupported { agent_id, version } => not_installed(
            Some(version.clone()),
            "error",
            format!(
                "ACP Registry agent '{agent_id}' has no compatible distribution for this environment."
            ),
        ),
        AcpRegistryInspection::MissingRunner {
            version,
            distribution,
            runner,
            ..
        } => not_installed(
            version.as_ref().and_then(Value::as_str).map(str::to_owned),
            "error",
            if distribution == "local" {
                "Local ACP executable is not available on this environment's PATH.".to_owned()
            } else {
                format!(
                    "ACP executable '{}' is not available on this environment's PATH.",
                    runner.as_deref().unwrap_or_default()
                )
            },
        ),
        AcpRegistryInspection::Unprepared {
            agent_id, version, ..
        } => not_installed(
            Some(version.clone()),
            "warning",
            format!("ACP Registry agent '{agent_id}' has not been prepared on this environment."),
        ),
    }
}

#[cfg(test)]
mod driver_tests;

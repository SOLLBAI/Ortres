#![allow(dead_code)]
//! Port of `packages/provider-grok/src/server/status.ts` lines 1–311 (part 1).
//! ACP values (`ModelInfo`, `SessionModelState`) stay JSON; `checkedAt` is passed in.

pub mod probe_grok_models;

use std::collections::HashSet;

use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};

use crate::custom_models::read_custom_model_entries;
use crate::provider_core::server_model_catalog::ServerProviderModel;
pub use crate::provider_grok::server_acp_support::GROK_API_KEY_ENV;
use crate::provider_grok::server_acp_support::{
    GROK_DEFAULT_MODEL_SLUG, GROK_SUPPORTED_RUNTIME_MODES, is_valid_grok_reasoning_effort_token,
};
use crate::provider_options::{
    ModelCapabilities, ProviderOptionChoice, ProviderOptionDescriptor,
    SelectProviderOptionDescriptor, SelectType,
};
use crate::server_status::build_server_provider;

fn grok_presentation() -> Value {
    json!({
        "displayName": "Grok",
        "supportsConversationRollback": false,
        "showInteractionModeToggle": false,
        "supportedRuntimeModes": GROK_SUPPORTED_RUNTIME_MODES,
    })
}

fn empty_capabilities() -> ModelCapabilities {
    ModelCapabilities {
        option_descriptors: Some(Vec::new()),
    }
}

pub const VERSION_PROBE_TIMEOUT_MS: u64 = 10_000;
// Grok writes the initialize result only after startup work (settings,
// skill discovery, file watching). From a home directory that work measured
// 9-14s on CLI 1.0.52, so an 8s cap records a healthy CLI as a failed probe.
pub const GROK_ACP_INITIALIZE_TIMEOUT_MS: u64 = 20_000;

fn model(slug: &str, name: &str, capabilities: &ModelCapabilities) -> ServerProviderModel {
    ServerProviderModel {
        slug: slug.to_string(),
        name: name.to_string(),
        short_name: None,
        sub_provider: None,
        aliases: None,
        badge: None,
        is_custom: false,
        is_default: None,
        is_legacy: None,
        capabilities: serde_json::to_value(capabilities).ok(),
    }
}

pub fn grok_built_in_models() -> Vec<ServerProviderModel> {
    vec![model(
        GROK_DEFAULT_MODEL_SLUG,
        "Grok Build",
        &empty_capabilities(),
    )]
}

pub fn build_initial_grok_provider_snapshot(
    enabled: bool,
    custom_models: &Value,
    checked_at: &str,
) -> Value {
    let models: Vec<Value> = grok_models_from_settings(custom_models, grok_built_in_models())
        .iter()
        .filter_map(|model| serde_json::to_value(model).ok())
        .collect();
    let message = if enabled {
        "Checking Grok CLI availability..."
    } else {
        "Grok is disabled in Ortres settings."
    };
    let probe = json!({
        "installed": enabled,
        "version": null,
        "status": "warning",
        "auth": { "status": "unknown" },
        "message": message,
    });
    build_server_provider(
        &grok_presentation(),
        enabled,
        checked_at,
        &models,
        &[],
        &[],
        &probe,
    )
}

/// `providerModelsFromSettings` for Grok, whose models carry no aliases.
pub(crate) fn grok_models_from_settings(
    custom_models: &Value,
    built_in_models: Vec<ServerProviderModel>,
) -> Vec<ServerProviderModel> {
    let entries = read_custom_model_entries(custom_models);
    let mut models = built_in_models;
    for entry in entries {
        match models.iter_mut().find(|model| model.slug == entry.slug) {
            Some(existing) => {
                if !existing.is_custom && entry.name != entry.slug {
                    existing.name = entry.name;
                    existing.short_name = None;
                }
            }
            None => {
                let capabilities = entry.capabilities.unwrap_or_else(empty_capabilities);
                let mut custom = model(&entry.slug, &entry.name, &capabilities);
                custom.is_custom = true;
                models.push(custom);
            }
        }
    }
    models
}

fn non_empty_string(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .map(js_trim)
        .filter(|value| !value.is_empty())
}

const GROK_EFFORT_RANK: [&str; 7] = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrokReasoningOption {
    pub value: String,
    pub label: String,
    pub description: Option<String>,
    pub is_default: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GrokReasoningOptions {
    pub options: Vec<GrokReasoningOption>,
    pub current_value: Option<String>,
}

/// `model` is an ACP `ModelInfo`.
pub fn grok_reasoning_options_from_model(model: &Value) -> GrokReasoningOptions {
    let Some(meta) = model.get("_meta").and_then(Value::as_object) else {
        return GrokReasoningOptions::default();
    };
    if meta.get("supportsReasoningEffort") == Some(&Value::Bool(false)) {
        return GrokReasoningOptions::default();
    }

    let current_effort = non_empty_string(meta.get("reasoningEffort"));
    let advertised_options = meta
        .get("reasoningEfforts")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let mut seen = HashSet::new();
    // Each option with whether Grok advertised it as the default.
    let mut options: Vec<(GrokReasoningOption, bool)> = Vec::new();

    for entry in advertised_options {
        let Some(entry) = entry.as_object() else {
            continue;
        };
        let token = |key: &str| {
            non_empty_string(entry.get(key))
                .filter(|value| is_valid_grok_reasoning_effort_token(value))
        };
        let Some(value) = token("value").or_else(|| token("id")) else {
            continue;
        };
        if !seen.insert(value) {
            continue;
        }
        let is_true = |key: &str| entry.get(key) == Some(&Value::Bool(true));
        options.push((
            GrokReasoningOption {
                value: value.to_string(),
                label: non_empty_string(entry.get("label"))
                    .unwrap_or(value)
                    .to_string(),
                description: non_empty_string(entry.get("description")).map(str::to_string),
                is_default: None,
            },
            is_true("default") || is_true("isDefault"),
        ));
    }

    let current_value =
        current_effort.filter(|effort| options.iter().any(|(option, _)| option.value == *effort));
    let mut advertised_defaults = options.iter().filter(|(_, advertised)| *advertised);
    let selected_default = advertised_defaults
        .clone()
        .find(|(option, _)| Some(option.value.as_str()) == current_value)
        .or_else(|| advertised_defaults.next())
        .map(|(option, _)| option.value.clone());
    // Grok advertises its strongest level first; pickers and effort bars read lowest to highest.
    let rank = |option: &GrokReasoningOption| {
        GROK_EFFORT_RANK
            .iter()
            .position(|value| *value == option.value)
    };
    if options.iter().all(|(option, _)| rank(option).is_some()) {
        options.sort_by_key(|(option, _)| rank(option));
    }
    let current_value = current_value
        .map(str::to_string)
        .or_else(|| selected_default.clone());
    GrokReasoningOptions {
        options: options
            .into_iter()
            .map(|(mut option, _)| {
                option.is_default =
                    (Some(&option.value) == selected_default.as_ref()).then_some(true);
                option
            })
            .collect(),
        current_value,
    }
}

pub fn build_grok_model_capabilities(model: &Value) -> ModelCapabilities {
    let reasoning = grok_reasoning_options_from_model(model);
    if reasoning.options.is_empty() {
        return empty_capabilities();
    }
    ModelCapabilities {
        option_descriptors: Some(vec![ProviderOptionDescriptor::Select(
            SelectProviderOptionDescriptor {
                id: "reasoningEffort".to_string(),
                label: "Reasoning".to_string(),
                description: None,
                kind: SelectType::Select,
                options: reasoning
                    .options
                    .into_iter()
                    .map(|option| ProviderOptionChoice {
                        id: option.value,
                        label: option.label,
                        description: option.description,
                        is_default: option.is_default,
                    })
                    .collect(),
                current_value: reasoning.current_value,
                prompt_injected_values: None,
                role: None,
            },
        )]),
    }
}

/// `resolveGrokAcpBaseModelId` (`acpSupport`); Grok has no model slug aliases.
/// `resolveGrokAcpBaseModelId`.
pub(crate) fn resolve_grok_acp_base_model_id(model_id: &str) -> &str {
    let trimmed = js_trim(model_id);
    if trimmed.is_empty() {
        GROK_DEFAULT_MODEL_SLUG
    } else {
        trimmed
    }
}

fn trimmed_text(value: Option<&Value>) -> &str {
    js_trim(value.and_then(Value::as_str).unwrap_or_default())
}

/// `model_state` is an ACP `SessionModelState`.
pub(crate) fn build_grok_models_from_session_model_state(
    model_state: Option<&Value>,
) -> Vec<ServerProviderModel> {
    let Some(model_state) = model_state else {
        return Vec::new();
    };
    let current_model_id = trimmed_text(model_state.get("currentModelId"));
    let available_models = model_state
        .get("availableModels")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let mut seen = HashSet::new();
    available_models
        .iter()
        .filter_map(|info| {
            let model_id = trimmed_text(info.get("modelId"));
            let slug = resolve_grok_acp_base_model_id(model_id);
            if !seen.insert(slug) {
                return None;
            }
            let name = trimmed_text(info.get("name"));
            let mut built = model(
                slug,
                if name.is_empty() { slug } else { name },
                &build_grok_model_capabilities(info),
            );
            built.is_default = (model_id == current_model_id).then_some(true);
            Some(built)
        })
        .collect()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    const CHECKED_AT: &str = "2026-01-01T00:00:00.000Z";

    #[test]
    fn disabled_snapshot_says_grok_is_disabled() {
        let snapshot = build_initial_grok_provider_snapshot(false, &json!([]), CHECKED_AT);
        assert_eq!(
            snapshot,
            json!({
                "displayName": "Grok",
                "supportsConversationRollback": false,
                "showInteractionModeToggle": false,
                "supportedRuntimeModes": ["approval-required", "auto", "full-access"],
                "enabled": false,
                "installed": false,
                "version": null,
                "status": "disabled",
                "auth": { "status": "unknown" },
                "setup": { "canAuthenticate": false, "canInstall": false },
                "checkedAt": CHECKED_AT,
                "message": "Grok is disabled in Ortres settings.",
                "models": [{
                    "slug": "grok-build",
                    "name": "Grok Build",
                    "isCustom": false,
                    "capabilities": { "optionDescriptors": [] },
                }],
                "slashCommands": [],
                "skills": [],
            })
        );
    }

    #[test]
    fn enabled_snapshot_is_checking_and_lists_custom_models() {
        let snapshot = build_initial_grok_provider_snapshot(
            true,
            &json!([{ "slug": "grok-build", "name": "Mine" }, " grok-x "]),
            CHECKED_AT,
        );
        assert_eq!(snapshot["installed"], true);
        assert_eq!(snapshot["status"], "warning");
        assert_eq!(snapshot["message"], "Checking Grok CLI availability...");
        assert_eq!(snapshot["models"][0]["name"], "Mine");
        assert_eq!(snapshot["models"][1]["slug"], "grok-x");
        assert_eq!(snapshot["models"][1]["isCustom"], true);
    }

    #[test]
    fn no_reasoning_options_without_meta_or_support() {
        for model in [
            json!({ "modelId": "a" }),
            json!({ "_meta": { "supportsReasoningEffort": false, "reasoningEfforts": [{ "value": "low" }] } }),
        ] {
            assert_eq!(
                grok_reasoning_options_from_model(&model),
                GrokReasoningOptions::default()
            );
            assert_eq!(build_grok_model_capabilities(&model), empty_capabilities());
        }
    }

    #[test]
    fn sorts_known_efforts_and_marks_the_current_advertised_default() {
        let model = json!({ "_meta": {
            "reasoningEffort": "high",
            "reasoningEfforts": [
                { "value": "xhigh", "default": true },
                { "value": "high", "label": "High", "description": "d", "isDefault": true },
                { "value": "bad token", "id": "low" },
                { "value": "low" },
                "text",
                { "value": "" },
            ],
        } });
        assert_eq!(
            serde_json::to_value(build_grok_model_capabilities(&model)).unwrap(),
            json!({ "optionDescriptors": [{
                "id": "reasoningEffort",
                "label": "Reasoning",
                "type": "select",
                "options": [
                    { "id": "low", "label": "low" },
                    { "id": "high", "label": "High", "description": "d", "isDefault": true },
                    { "id": "xhigh", "label": "xhigh" },
                ],
                "currentValue": "high",
            }] })
        );
    }

    #[test]
    fn keeps_advertised_order_for_unknown_efforts() {
        let options = grok_reasoning_options_from_model(&json!({ "_meta": {
            "reasoningEffort": "missing",
            "reasoningEfforts": [{ "value": "turbo" }, { "value": "low", "default": true }],
        } }));
        let values: Vec<&str> = options
            .options
            .iter()
            .map(|option| option.value.as_str())
            .collect();
        assert_eq!(values, ["turbo", "low"]);
        assert_eq!(options.current_value.as_deref(), Some("low"));
    }

    #[test]
    fn session_models_are_deduplicated_and_the_current_one_is_default() {
        assert_eq!(build_grok_models_from_session_model_state(None), []);
        assert_eq!(
            build_grok_models_from_session_model_state(Some(
                &json!({ "currentModelId": "a", "availableModels": [] })
            )),
            []
        );
        let models = build_grok_models_from_session_model_state(Some(&json!({
            "currentModelId": " b ",
            "availableModels": [
                { "modelId": "a", "name": " " },
                { "modelId": "b", "name": "B" },
                { "modelId": " a ", "name": "again" },
            ],
        })));
        assert_eq!(models.len(), 2);
        assert_eq!((models[0].name.as_str(), models[0].is_default), ("a", None));
        assert_eq!(
            (models[1].name.as_str(), models[1].is_default),
            ("B", Some(true))
        );
    }
}

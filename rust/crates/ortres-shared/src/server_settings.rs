#![allow(dead_code)]
//! Port of `packages/shared/src/serverSettings.ts` lines 1–300, plus the settings lookups it
//! imports from `packages/contracts` (`settings.ts`, `server.ts`, `providerInstance.ts`, `model.ts`).
//!
//! Settings and provider snapshots stay JSON, as in part 2 (`server_settings_pick_override_keys`).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::js_text::js_trim;

pub type ServerSettings = Map<String, Value>;
/// A `ServerProvider` snapshot.
pub type ServerProvider = Value;

/// One entry of `ModelSelection.options`; `value` is a string or a boolean.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderOptionSelection {
    pub id: String,
    pub value: Value,
}

/// `ModelSelection`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelSelection {
    pub instance_id: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<ProviderOptionSelection>>,
}

pub const DEFAULT_MODEL: &str = "gpt-6-astra";
pub const DEFAULT_TEXT_GENERATION_MODEL: &str = "gpt-6-luna";
pub const DEFAULT_TEXT_GENERATION_REASONING_EFFORT: &str = "low";
pub const ANTIGRAVITY_DEFAULT_MODEL: &str = "antigravity-default";

/// `DEFAULT_MODEL_BY_PROVIDER`.
pub fn default_model_by_provider(driver: &str) -> Option<&'static str> {
    Some(match driver {
        "codex" => DEFAULT_MODEL,
        "claudeAgent" => "claude-opus-5-5",
        "cursor" => "auto",
        "grok" => "grok-build",
        "fx" | "kiro" | "muse" | "acpRegistry" | "pi" | "omp" => "default",
        "opencode" => "openai/gpt-5",
        "antigravity" => ANTIGRAVITY_DEFAULT_MODEL,
        _ => return None,
    })
}

/// `DEFAULT_TEXT_GENERATION_MODEL_BY_PROVIDER`.
pub fn default_text_generation_model_by_provider(driver: &str) -> Option<&'static str> {
    Some(match driver {
        "codex" => DEFAULT_TEXT_GENERATION_MODEL,
        "antigravity" => ANTIGRAVITY_DEFAULT_MODEL,
        "claudeAgent" => "claude-haiku-5-5",
        "cursor" => "composer-2",
        "opencode" => "opencode/big-pickle",
        _ => return None,
    })
}

/// `DEFAULT_SERVER_SETTINGS.textGenerationModelSelection`.
pub fn default_text_generation_model_selection() -> ModelSelection {
    ModelSelection {
        instance_id: "codex".to_owned(),
        model: DEFAULT_TEXT_GENERATION_MODEL.to_owned(),
        options: Some(vec![ProviderOptionSelection {
            id: "reasoningEffort".to_owned(),
            value: Value::from(DEFAULT_TEXT_GENERATION_REASONING_EFFORT),
        }]),
    }
}

/// Must match each driver's enabled decoding default.
const DEFAULT_DISABLED_PROVIDER_DRIVERS: [&str; 12] = [
    "cursor",
    "grok",
    "fx",
    "kiro",
    "muse",
    "pi",
    "omp",
    "opencode",
    "noname",
    "antigravity",
    "codex",
    "claudeAgent",
];

const DEFAULT_ENABLED_DEFAULT_INSTANCES: [&str; 0] = [];

/// `isUnconfiguredDefaultInstanceEnabled`.
pub fn is_unconfigured_default_instance_enabled(instance_id: &str) -> bool {
    DEFAULT_ENABLED_DEFAULT_INSTANCES.contains(&instance_id)
}

/// `resolveProviderInstanceEnabled`.
pub fn resolve_provider_instance_enabled(instance: &Value) -> bool {
    let enabled = instance.get("enabled").and_then(Value::as_bool);
    let config_enabled = instance
        .get("config")
        .and_then(|config| config.get("enabled"))
        .and_then(Value::as_bool);
    if enabled == Some(false) || config_enabled == Some(false) {
        return false;
    }
    enabled.or(config_enabled).unwrap_or_else(|| {
        let driver = instance.get("driver").and_then(Value::as_str);
        !driver.is_some_and(|driver| DEFAULT_DISABLED_PROVIDER_DRIVERS.contains(&driver))
    })
}

fn entry<'a>(settings: &'a ServerSettings, map: &str, id: &str) -> Option<&'a Value> {
    settings.get(map)?.get(id)
}

/// `resolveProjectProviderInstanceEnabled`.
pub fn resolve_project_provider_instance_enabled(
    settings: &ServerSettings,
    project_id: Option<&str>,
    instance_id: &str,
) -> bool {
    let project_override = project_id
        .and_then(|project_id| entry(settings, "projectSettingsOverrides", project_id))
        .and_then(|overrides| overrides.get("providerInstances")?.get(instance_id))
        .and_then(|instance| instance.get("enabled")?.as_bool());
    if let Some(enabled) = project_override {
        return enabled;
    }
    match entry(settings, "providerInstances", instance_id) {
        Some(instance) => resolve_provider_instance_enabled(instance),
        None => is_unconfigured_default_instance_enabled(instance_id),
    }
}

/// The text generator a selection names, if any; it takes precedence over a provider instance.
pub fn text_generator_for_selection<'a>(
    settings: &'a ServerSettings,
    instance_id: &str,
) -> Option<&'a Value> {
    entry(settings, "textGenerators", instance_id)
}

/// `TextGeneratorConfig.enabled`, whose decoding default is true.
fn text_generator_enabled(generator: &Value) -> bool {
    generator
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or(true)
}

/// Whether a text generation selection can run: an enabled text generator or provider instance.
pub fn resolve_text_generation_selection_enabled(
    settings: &ServerSettings,
    project_id: Option<&str>,
    instance_id: &str,
) -> bool {
    match text_generator_for_selection(settings, instance_id) {
        Some(generator) => text_generator_enabled(generator),
        None => resolve_project_provider_instance_enabled(settings, project_id, instance_id),
    }
}

/// A linked instance is local exactly while its registered server is enabled; an unlinked one
/// uses its manual mark.
pub fn is_local_provider_instance(
    instance: Option<&Value>,
    inference_servers: Option<&Map<String, Value>>,
) -> bool {
    let Some(instance) = instance else {
        return false;
    };
    if let Some(server_id) = instance.get("inferenceServerId") {
        return server_id
            .as_str()
            .and_then(|server_id| inference_servers?.get(server_id)?.get("enabled")?.as_bool())
            == Some(true);
    }
    instance.get("inference").and_then(Value::as_str) == Some("local")
}

/// `isProviderAvailable`.
pub fn is_provider_available(snapshot: &ServerProvider) -> bool {
    snapshot.get("availability").and_then(Value::as_str) != Some("unavailable")
}

/// Legacy producers omit this field and support text generation.
pub fn is_provider_text_generation_capable(snapshot: &ServerProvider) -> bool {
    snapshot
        .get("supportsTextGeneration")
        .and_then(Value::as_bool)
        != Some(false)
}

/// `isModelSelectionProviderEnabled`.
pub fn is_model_selection_provider_enabled(
    settings: &ServerSettings,
    selection: &ModelSelection,
) -> bool {
    resolve_text_generation_selection_enabled(settings, None, &selection.instance_id)
}

pub const TEXT_GENERATION_FALLBACK_DRIVERS: [&str; 8] = [
    "pi",
    "opencode",
    "codex",
    "claudeAgent",
    "cursor",
    "grok",
    "muse",
    "antigravity",
];

/// `TextGenerationFallback`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextGenerationFallback {
    #[default]
    Any,
    Local,
    None,
}

/// The options of `fallbackTextGenerationModelSelection`.
#[derive(Debug, Clone, Copy, Default)]
pub struct FallbackTextGenerationOptions<'a> {
    /// `None` includes them, as leaving the option out does.
    pub include_configured_instances: Option<bool>,
    pub default_model_selection: Option<&'a ModelSelection>,
    pub policy: TextGenerationFallback,
    pub inference_servers: Option<&'a Map<String, Value>>,
}

/// Whether `readCustomModelEntries(value)` has an entry with this slug. `model.ts` is ported in
/// `ortres-provider`, which depends on this crate.
pub(crate) fn has_custom_model(value: Option<&Value>, slug: &str) -> bool {
    value.and_then(Value::as_array).is_some_and(|entries| {
        entries.iter().any(|entry| {
            entry
                .as_str()
                .or_else(|| entry.get("slug").and_then(Value::as_str))
                .map(js_trim)
                .is_some_and(|entry| !entry.is_empty() && entry == slug)
        })
    })
}

/// Configured instances come after every default instance, so they only win when no default qualifies.
pub fn fallback_text_generation_model_selection(
    provider_instances: &Map<String, Value>,
    is_enabled: impl Fn(&str, &str, &str) -> bool,
    options: &FallbackTextGenerationOptions<'_>,
) -> Option<ModelSelection> {
    if options.policy == TextGenerationFallback::None {
        return None;
    }
    let mut all_candidates: Vec<(&str, &str)> = TEXT_GENERATION_FALLBACK_DRIVERS
        .iter()
        .map(|driver| (*driver, *driver))
        .collect();
    if options.include_configured_instances != Some(false) {
        all_candidates.extend(provider_instances.iter().filter_map(|(id, instance)| {
            let driver = instance.get("driver")?.as_str()?;
            TEXT_GENERATION_FALLBACK_DRIVERS
                .contains(&driver)
                .then_some((id.as_str(), driver))
        }));
    }
    let (mut candidates, others): (Vec<_>, Vec<_>) =
        all_candidates.into_iter().partition(|(id, _)| {
            is_local_provider_instance(provider_instances.get(*id), options.inference_servers)
        });
    if options.policy != TextGenerationFallback::Local {
        candidates.extend(others);
    }
    for (instance_id, driver) in candidates {
        // The thread default's custom model wins on its instance; the driver default still serves
        // when that model is unusable.
        let custom_models = provider_instances
            .get(instance_id)
            .and_then(|instance| instance.get("config")?.get("customModels"));
        let thread_default = options.default_model_selection.filter(|selection| {
            selection.instance_id == instance_id
                && has_custom_model(custom_models, &selection.model)
        });
        if let Some(selection) = thread_default
            && is_enabled(instance_id, driver, &selection.model)
        {
            return Some(selection.clone());
        }
        let model = default_text_generation_model(driver);
        if is_enabled(instance_id, driver, model) {
            return Some(ModelSelection {
                instance_id: instance_id.to_owned(),
                model: model.to_owned(),
                options: None,
            });
        }
    }
    None
}

fn models(provider: &ServerProvider) -> &[Value] {
    provider
        .get("models")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn slug(model: &Value) -> Option<&str> {
    model.get("slug").and_then(Value::as_str)
}

fn is_true(value: &Value, key: &str) -> bool {
    value.get(key).and_then(Value::as_bool) == Some(true)
}

/// "default" asks the harness for its own choice, which may not be the local model.
fn is_concrete_local_model(model: &Value) -> bool {
    !is_true(model, "isLegacy") && slug(model) != Some("default")
}

/// The first usable local-marked instance, with a model id the endpoint actually serves.
pub fn local_text_generation_model_selection(
    providers: &[ServerProvider],
    is_usable: impl Fn(&ServerProvider) -> bool,
) -> Option<ModelSelection> {
    providers.iter().find_map(|provider| {
        if provider.get("inference").and_then(Value::as_str) != Some("local")
            || !is_usable(provider)
        {
            return None;
        }
        let concrete = || {
            models(provider)
                .iter()
                .filter(|model| is_concrete_local_model(model))
        };
        let model = concrete()
            .find(|model| is_true(model, "isDefault"))
            .or_else(|| concrete().next())?;
        Some(ModelSelection {
            instance_id: provider.get("instanceId")?.as_str()?.to_owned(),
            model: slug(model)?.to_owned(),
            options: None,
        })
    })
}

/// Each driver names its reasoning control; ACP agents mark theirs with the reasoning role.
pub const REASONING_OPTION_IDS: [&str; 3] = ["thinking", "effort", "reasoningEffort"];

/// Background writing needs little reasoning: asks for "low" where the selected model offers it.
pub fn with_low_reasoning_option(
    selection: &ModelSelection,
    provider: Option<&ServerProvider>,
) -> ModelSelection {
    let text = |value: &Value, key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
    let descriptor_id = provider
        .and_then(|provider| {
            models(provider)
                .iter()
                .find(|model| slug(model) == Some(selection.model.as_str()))
        })
        .and_then(|model| {
            model
                .get("capabilities")?
                .get("optionDescriptors")?
                .as_array()
        })
        .and_then(|descriptors| {
            descriptors.iter().find_map(|descriptor| {
                let id = text(descriptor, "id")?;
                let is_reasoning = text(descriptor, "role").as_deref() == Some("reasoning")
                    || REASONING_OPTION_IDS.contains(&id.as_str());
                let offers_low = descriptor
                    .get("options")
                    .and_then(Value::as_array)
                    .is_some_and(|options| {
                        options
                            .iter()
                            .any(|option| text(option, "id").as_deref() == Some("low"))
                    });
                (text(descriptor, "type").as_deref() == Some("select")
                    && is_reasoning
                    && offers_low)
                    .then_some(id)
            })
        });
    let Some(id) = descriptor_id else {
        return selection.clone();
    };
    let mut options = selection.options.clone().unwrap_or_default();
    options.retain(|option| option.id != id);
    options.push(ProviderOptionSelection {
        id,
        value: Value::from("low"),
    });
    ModelSelection {
        options: Some(options),
        ..selection.clone()
    }
}

fn same_selection(left: Option<&Value>, right: &ModelSelection) -> bool {
    left.is_some_and(|left| {
        left.get("instanceId").and_then(Value::as_str) == Some(right.instance_id.as_str())
            && left.get("model").and_then(Value::as_str) == Some(right.model.as_str())
    })
}

/// True only for the shipped default that no setting, at machine or project scope, chose.
pub fn is_implicit_text_generation_selection(
    settings: &ServerSettings,
    selection: &ModelSelection,
) -> bool {
    if settings
        .get("textGenerationModelSelectionExplicit")
        .and_then(Value::as_bool)
        == Some(true)
    {
        return false;
    }
    let shipped = default_text_generation_model_selection();
    if selection.instance_id != shipped.instance_id || selection.model != shipped.model {
        return false;
    }
    let machine_choice = [
        "sourceControlWriterModelSelection",
        "reviewGuideModelSelection",
        "speechPostProcessingModelSelection",
    ]
    .iter()
    .any(|key| same_selection(settings.get(*key), selection));
    let project_choice = settings
        .get("projectSettingsOverrides")
        .and_then(Value::as_object)
        .is_some_and(|projects| {
            projects.values().any(|overrides| {
                [
                    "textGenerationModelSelection",
                    "sourceControlWriterModelSelection",
                    "reviewGuideModelSelection",
                ]
                .iter()
                .any(|key| same_selection(overrides.get(*key), selection))
            })
        });
    !machine_choice && !project_choice
}

/// `defaultTextGenerationModel`.
pub fn default_text_generation_model(driver: &str) -> &'static str {
    default_text_generation_model_by_provider(driver)
        .or_else(|| default_model_by_provider(driver))
        .unwrap_or(DEFAULT_TEXT_GENERATION_MODEL)
}

/// A text generator, or a provider whose snapshot can generate text; no snapshots trusts settings.
fn is_text_generation_target_usable(
    settings: &ServerSettings,
    providers: Option<&[ServerProvider]>,
    instance_id: &str,
) -> bool {
    let Some(providers) = providers else {
        return true;
    };
    text_generator_for_selection(settings, instance_id).is_some()
        || providers
            .iter()
            .find(|provider| {
                provider.get("instanceId").and_then(Value::as_str) == Some(instance_id)
            })
            .is_some_and(|provider| {
                is_true(provider, "enabled")
                    && is_provider_available(provider)
                    && is_provider_text_generation_capable(provider)
            })
}

fn selection_setting(settings: &ServerSettings, key: &str) -> Option<ModelSelection> {
    ModelSelection::deserialize(settings.get(key)?).ok()
}

/// `settings.textGenerationModelSelection`, or its decoding default.
fn text_generation_model_selection(settings: &ServerSettings) -> ModelSelection {
    selection_setting(settings, "textGenerationModelSelection")
        .unwrap_or_else(default_text_generation_model_selection)
}

/// `resolveSourceControlWriterModelSelection`.
pub fn resolve_source_control_writer_model_selection(
    settings: &ServerSettings,
    providers: Option<&[ServerProvider]>,
    project_id: Option<&str>,
) -> ModelSelection {
    selection_setting(settings, "sourceControlWriterModelSelection")
        .filter(|selection| {
            let id = &selection.instance_id;
            resolve_text_generation_selection_enabled(settings, project_id, id)
                && is_text_generation_target_usable(settings, providers, id)
        })
        .unwrap_or_else(|| text_generation_model_selection(settings))
}

/// Text generators cannot investigate a checkout, so they never write review guides.
pub fn resolve_review_guide_model_selection(
    settings: &ServerSettings,
    providers: Option<&[ServerProvider]>,
    project_id: Option<&str>,
) -> ModelSelection {
    selection_setting(settings, "reviewGuideModelSelection")
        .filter(|selection| {
            let id = &selection.instance_id;
            text_generator_for_selection(settings, id).is_none()
                && resolve_project_provider_instance_enabled(settings, project_id, id)
                && is_text_generation_target_usable(settings, providers, id)
        })
        .unwrap_or_else(|| {
            resolve_source_control_writer_model_selection(settings, providers, project_id)
        })
}

/// Transcript cleanup follows the text generation model unless its own usable model is set.
pub fn resolve_speech_post_processing_model_selection(
    settings: &ServerSettings,
    providers: Option<&[ServerProvider]>,
) -> ModelSelection {
    selection_setting(settings, "speechPostProcessingModelSelection")
        .filter(|selection| {
            is_model_selection_provider_enabled(settings, selection)
                && is_text_generation_target_usable(settings, providers, &selection.instance_id)
        })
        .unwrap_or_else(|| text_generation_model_selection(settings))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::server_settings_pick_override_keys::apply_server_settings_patch;
    use serde_json::json;

    fn map(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    fn selection(instance_id: &str, model: &str) -> ModelSelection {
        ModelSelection {
            instance_id: instance_id.to_owned(),
            model: model.to_owned(),
            options: None,
        }
    }

    /// The `DEFAULT_SERVER_SETTINGS` fields these functions read.
    fn settings(overrides: Value) -> ServerSettings {
        let mut settings = map(json!({
            "providerInstances": {},
            "textGenerators": {},
            "projectSettingsOverrides": {},
            "textGenerationModelSelection": default_text_generation_model_selection(),
            "textGenerationModelSelectionExplicit": false,
            "sourceControlWriterModelSelection": null,
            "reviewGuideModelSelection": null,
            "speechPostProcessingModelSelection": null,
        }));
        settings.extend(map(overrides));
        settings
    }

    #[test]
    fn uses_big_pickle_when_only_opencode_is_enabled() {
        let expected = Some(selection("opencode", "opencode/big-pickle"));
        assert_eq!(
            fallback_text_generation_model_selection(
                &Map::new(),
                |id, _, _| id == "opencode",
                &FallbackTextGenerationOptions::default()
            ),
            expected
        );
        let thread_default = selection("opencode", "opencode-go/glm-5.3");
        let instances = map(json!({
            "opencode": { "driver": "opencode", "config": { "customModels": ["opencode-go/glm-5.3"] } }
        }));
        let options = FallbackTextGenerationOptions {
            default_model_selection: Some(&thread_default),
            ..Default::default()
        };
        // An exhausted Go quota leaves the custom model unusable but Big Pickle still works.
        assert_eq!(
            fallback_text_generation_model_selection(
                &instances,
                |id, _, model| id == "opencode" && !model.starts_with("opencode-go/"),
                &options
            ),
            expected
        );
        assert_eq!(
            fallback_text_generation_model_selection(
                &instances,
                |id, _, _| id == "opencode",
                &options
            ),
            Some(thread_default.clone())
        );
    }

    #[test]
    fn falls_back_to_a_configured_non_default_instance() {
        let instances = map(json!({ "codex_work": { "driver": "codex", "config": {} } }));
        let fallback = fallback_text_generation_model_selection(
            &instances,
            |id, _, _| id == "codex_work",
            &FallbackTextGenerationOptions::default(),
        );
        assert_eq!(fallback.unwrap().instance_id, "codex_work");
    }

    #[test]
    fn falls_back_only_to_local_instances_unless_told_otherwise() {
        let instances = map(json!({
            "pi_local": { "driver": "pi", "inference": "local", "enabled": true },
            "claude_local": { "driver": "claudeAgent", "inference": "local", "enabled": true },
            "pi_cloud": { "driver": "pi", "enabled": true },
        }));
        let options = |policy| FallbackTextGenerationOptions {
            include_configured_instances: Some(true),
            policy,
            ..Default::default()
        };
        let local = options(TextGenerationFallback::Local);
        let id = |selection: Option<ModelSelection>| selection.map(|it| it.instance_id);
        assert_eq!(
            id(fallback_text_generation_model_selection(
                &instances,
                |_, _, _| true,
                &local
            ))
            .as_deref(),
            Some("pi_local")
        );
        assert_eq!(
            fallback_text_generation_model_selection(&instances, |id, _, _| id == "codex", &local),
            None
        );
        assert_eq!(
            fallback_text_generation_model_selection(
                &Map::new(),
                |id, _, _| id == "codex",
                &FallbackTextGenerationOptions {
                    policy: TextGenerationFallback::Local,
                    ..Default::default()
                }
            ),
            None
        );
        assert_eq!(
            fallback_text_generation_model_selection(
                &instances,
                |_, _, _| true,
                &options(TextGenerationFallback::None)
            ),
            None
        );
        assert_eq!(
            id(fallback_text_generation_model_selection(
                &Map::new(),
                |_, _, _| true,
                &FallbackTextGenerationOptions::default()
            ))
            .as_deref(),
            Some("pi")
        );
    }

    #[test]
    fn treats_an_instance_linked_to_an_enabled_inference_server_as_local() {
        let linked = map(json!({
            "pi_rtx": { "driver": "pi", "inferenceServerId": "rtx", "enabled": true },
            "pi_cloud": { "driver": "pi", "enabled": true },
        }));
        let pick = |enabled: bool| {
            let servers = map(json!({
                "rtx": { "baseUrl": "http://rtx:8888/v1", "apiKey": "", "enabled": enabled }
            }));
            fallback_text_generation_model_selection(
                &linked,
                |_, _, _| true,
                &FallbackTextGenerationOptions {
                    include_configured_instances: Some(true),
                    policy: TextGenerationFallback::Local,
                    inference_servers: Some(&servers),
                    ..Default::default()
                },
            )
            .map(|selection| selection.instance_id)
        };
        assert_eq!(pick(true).as_deref(), Some("pi_rtx"));
        assert_eq!(pick(false), None);
    }

    #[test]
    fn picks_a_ready_local_instances_concrete_default_model_never_an_alias() {
        let snapshot = |id: &str, driver: &str, models: Value| json!({ "instanceId": id, "driver": driver, "inference": "local", "enabled": true, "models": models });
        let providers = [
            json!({ "instanceId": "codex", "driver": "codex", "models": [{ "slug": "gpt-6-luna" }] }),
            snapshot(
                "pi_local",
                "pi",
                json!([
                    { "slug": "default" },
                    { "slug": "tensorfold/old", "isLegacy": true },
                    { "slug": "tensorfold/GLM-5.3-Flash", "isDefault": true },
                ]),
            ),
        ];
        assert_eq!(
            local_text_generation_model_selection(&providers, |_| true),
            Some(selection("pi_local", "tensorfold/GLM-5.3-Flash"))
        );
        assert_eq!(
            local_text_generation_model_selection(
                &[
                    snapshot("pi_local", "pi", json!([{ "slug": "default" }])),
                    snapshot("claude_local", "claudeAgent", json!([{ "slug": "glm" }])),
                ],
                |_| true
            ),
            Some(selection("claude_local", "glm"))
        );
        assert_eq!(
            local_text_generation_model_selection(&providers, |provider| provider["driver"]
                == "claudeAgent"),
            None
        );
    }

    #[test]
    fn treats_the_built_in_selection_as_implicit_until_a_client_picks_one() {
        let built_in = default_text_generation_model_selection();
        let defaults = settings(json!({}));
        assert!(is_implicit_text_generation_selection(&defaults, &built_in));
        assert!(!is_implicit_text_generation_selection(
            &defaults,
            &ModelSelection {
                model: "gpt-6-astra".to_owned(),
                ..built_in.clone()
            }
        ));
        let picked = apply_server_settings_patch(
            &defaults,
            &map(json!({ "textGenerationModelSelection": built_in })),
        );
        assert_eq!(picked["textGenerationModelSelectionExplicit"], true);
        assert!(!is_implicit_text_generation_selection(&picked, &built_in));
        let reset = apply_server_settings_patch(
            &picked,
            &map(json!({
                "textGenerationModelSelection": built_in,
                "textGenerationModelSelectionExplicit": false,
            })),
        );
        assert!(is_implicit_text_generation_selection(&reset, &built_in));
        for key in [
            "sourceControlWriterModelSelection",
            "speechPostProcessingModelSelection",
        ] {
            assert!(!is_implicit_text_generation_selection(
                &settings(json!({ key: built_in })),
                &built_in
            ));
        }
        assert!(!is_implicit_text_generation_selection(
            &settings(json!({
                "projectSettingsOverrides": { "p": { "reviewGuideModelSelection": built_in } }
            })),
            &built_in
        ));
    }

    #[test]
    fn asks_for_low_reasoning_where_the_model_offers_it() {
        let provider = json!({ "models": [{
            "slug": "m",
            "capabilities": { "optionDescriptors": [
                { "id": "fastMode", "type": "boolean" },
                { "id": "effort", "type": "select", "options": [{ "id": "low" }, { "id": "high" }] },
            ] },
        }] });
        let mut chosen = selection("codex", "m");
        chosen.options = Some(vec![ProviderOptionSelection {
            id: "effort".to_owned(),
            value: json!("high"),
        }]);
        assert_eq!(
            with_low_reasoning_option(&chosen, Some(&provider)).options,
            Some(vec![ProviderOptionSelection {
                id: "effort".to_owned(),
                value: json!("low"),
            }])
        );
        assert_eq!(with_low_reasoning_option(&chosen, None), chosen);
        let other = selection("codex", "other");
        assert_eq!(with_low_reasoning_option(&other, Some(&provider)), other);
    }

    #[test]
    fn falls_back_from_a_disabled_source_control_writer_provider() {
        let writer = selection("codex_writer", "gpt-5.4-mini");
        let settings = settings(json!({
            "providerInstances": { "codex_writer": { "driver": "codex", "enabled": false, "config": {} } },
            "sourceControlWriterModelSelection": writer,
        }));
        assert!(!is_model_selection_provider_enabled(&settings, &writer));
        assert_eq!(
            resolve_source_control_writer_model_selection(&settings, None, None),
            default_text_generation_model_selection()
        );
    }

    #[test]
    fn falls_back_from_a_removed_instance_whose_id_matches_an_inherited_object_key() {
        for id in ["constructor", "toString", "valueOf"] {
            let speech = selection(id, "gpt-5.4-mini");
            let settings = settings(json!({ "speechPostProcessingModelSelection": speech }));
            assert!(!is_model_selection_provider_enabled(&settings, &speech));
            assert_eq!(
                resolve_speech_post_processing_model_selection(&settings, None),
                default_text_generation_model_selection()
            );
        }
    }

    #[test]
    fn falls_back_from_a_writer_provider_that_cannot_generate_application_text() {
        let settings = settings(json!({
            "providerInstances": { "acp_writer": { "driver": "acpRegistry", "enabled": true, "config": {} } },
            "sourceControlWriterModelSelection": selection("acp_writer", "default"),
        }));
        let provider = json!({
            "instanceId": "acp_writer", "supportsTextGeneration": false, "enabled": true
        });
        assert_eq!(
            resolve_source_control_writer_model_selection(&settings, Some(&[provider]), None),
            default_text_generation_model_selection()
        );
    }

    #[test]
    fn routes_every_text_task_but_review_guides_to_a_text_generator_until_it_is_turned_off() {
        let chosen = selection("openrouter", "openai/gpt-5-mini");
        let with = |enabled: bool| {
            settings(json!({
                "textGenerators": { "openrouter": {
                    "kind": "openaiCompatible",
                    "baseUrl": "https://openrouter.ai/api/v1",
                    "apiKey": "",
                    "enabled": enabled,
                } },
                "sourceControlWriterModelSelection": chosen,
                "reviewGuideModelSelection": chosen,
                "speechPostProcessingModelSelection": chosen,
            }))
        };
        let shipped = default_text_generation_model_selection();
        // A text generator has no provider snapshot; an empty list must not read as unusable.
        let mut on = with(true);
        assert_eq!(
            resolve_source_control_writer_model_selection(&on, Some(&[]), None),
            chosen
        );
        assert_eq!(
            resolve_speech_post_processing_model_selection(&on, Some(&[])),
            chosen
        );
        assert_eq!(
            resolve_review_guide_model_selection(&on, Some(&[]), None),
            chosen
        );
        on.insert("sourceControlWriterModelSelection".to_owned(), Value::Null);
        assert_eq!(
            resolve_review_guide_model_selection(&on, Some(&[]), None),
            shipped
        );
        let off = with(false);
        assert_eq!(
            resolve_source_control_writer_model_selection(&off, Some(&[]), None),
            shipped
        );
        assert_eq!(
            resolve_speech_post_processing_model_selection(&off, Some(&[])),
            shipped
        );
    }

    // "falls back from a writer provider a project turned off" and "keeps a writer on an instance
    // the project turned on while the machine has it off".
    #[test]
    fn a_projects_own_provider_switch_decides_its_writer() {
        let writer = selection("codex_writer", "gpt-5.4-mini");
        let provider = [json!({
            "instanceId": "codex_writer", "enabled": true, "availability": "available"
        })];
        for project_enabled in [false, true] {
            let settings = settings(json!({
                "providerInstances": { "codex_writer": { "driver": "codex", "enabled": !project_enabled, "config": {} } },
                "projectSettingsOverrides": { "project-a": {
                    "providerInstances": { "codex_writer": { "enabled": project_enabled } }
                } },
                "sourceControlWriterModelSelection": writer,
            }));
            let resolve = |project: Option<&str>| {
                resolve_source_control_writer_model_selection(&settings, Some(&provider), project)
                    == writer
            };
            assert_eq!(resolve(Some("project-a")), project_enabled);
            assert_eq!(resolve(None), !project_enabled);
        }
    }

    #[test]
    fn speech_follows_the_text_generation_model_until_a_usable_cleanup_model_is_set() {
        let text_generation = selection("codex", "gpt-6-luna");
        let mut cleanup = selection("claudeAgent", "claude-haiku");
        cleanup.options = Some(vec![ProviderOptionSelection {
            id: "effort".to_owned(),
            value: json!("low"),
        }]);
        let base = settings(json!({
            "textGenerationModelSelection": text_generation,
            "providerInstances": { "claudeAgent": { "driver": "claudeAgent", "enabled": true } },
        }));
        assert_eq!(
            resolve_speech_post_processing_model_selection(&base, None),
            text_generation
        );
        let pinned = apply_server_settings_patch(
            &base,
            &map(json!({ "speechPostProcessingModelSelection": cleanup })),
        );
        assert_eq!(
            resolve_speech_post_processing_model_selection(&pinned, None),
            cleanup
        );
        let mut disabled = pinned.clone();
        disabled.insert(
            "providerInstances".to_owned(),
            json!({ "claudeAgent": { "driver": "claudeAgent", "enabled": false, "config": {} } }),
        );
        assert_eq!(
            resolve_speech_post_processing_model_selection(&disabled, None),
            text_generation
        );
        assert_eq!(
            resolve_speech_post_processing_model_selection(
                &pinned,
                Some(&[json!({
                    "instanceId": "claudeAgent",
                    "enabled": true,
                    "installed": true,
                    "supportsTextGeneration": false,
                })])
            ),
            text_generation
        );
    }
}

#![allow(dead_code)]

//! Port of `packages/provider-acp-registry/src/server/probe.ts` lines 1–326 (part 1): the bounds a
//! probe applies and how it normalizes what an agent advertises. ACP values are decoded JSON.

use std::collections::HashSet;
use std::time::Duration;

use ortres_shared::js_text::js_trim;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::acp_session_config::{AcpSessionModeState, find_model_config_option};
use crate::provider_failure::encode_uri_component;
use crate::provider_options::ProviderOptionDescriptor;
use crate::server_session_config::{acp_provider_option_descriptors, is_acp_thought_level_option};

pub const MAX_AUTH_METHODS: usize = 32;
/// Cline alone can advertise 300+ models; the old 256 cap dropped free models and the agent's
/// current model. This stays a bound, not a catalog policy.
pub const MAX_MODELS: usize = 512;
pub const MAX_ID_LENGTH: usize = 128;
pub const MAX_NAME_LENGTH: usize = 160;
pub const MAX_DESCRIPTION_LENGTH: usize = 1_024;
pub const MAX_COMMAND_LINE_LENGTH: usize = 2_048;
pub const PROBE_TIMEOUT_MS: u64 = 60_000;
pub const COMMAND_ADVERTISEMENT_GRACE: Duration = Duration::from_millis(500);
/// Agents that fetch their catalog after session setup (Qoder CLI, OpenCode) settle it in seconds,
/// not milliseconds; commands arrive much sooner.
pub const MODEL_ADVERTISEMENT_GRACE: Duration = Duration::from_secs(5);
pub const PROBE_SESSION_DELETE_TIMEOUT: Duration = Duration::from_secs(5);
pub const MODEL_DISCOVERY_BATCH_TIMEOUT: Duration = Duration::from_secs(30);
/// Large catalogs list well over a hundred models; batches let the picker fill in as they finish.
pub const MODEL_DISCOVERY_BATCH_SIZE: usize = 24;

/// `encodeJson`.
pub fn encode_json(value: &Value) -> String {
    value.to_string()
}

fn utf16_length(value: &str) -> usize {
    value.encode_utf16().count()
}

/// `boundedText`. A character the cut would split is dropped, since a `String` cannot hold half.
pub fn bounded_text(value: &str, maximum_length: usize) -> String {
    let mut length = 0;
    js_trim(value)
        .chars()
        .take_while(|character| {
            length += character.len_utf16();
            length <= maximum_length
        })
        .collect()
}

/// `boundedOpaqueValue`.
pub fn bounded_opaque_value(value: &str, maximum_length: usize) -> Option<&str> {
    (!value.is_empty() && value == js_trim(value) && utf16_length(value) <= maximum_length)
        .then_some(value)
}

fn non_empty(value: String) -> Option<String> {
    (!value.is_empty()).then_some(value)
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// `AcpRegistryProbeModel`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpRegistryProbeModel {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    /// The reasoning control the agent advertises for this model; `Some(None)` when it has none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<Option<ProviderOptionDescriptor>>,
}

/// `advertisedReasoningEffort`: the session's reasoning option with the levels a model advertises
/// in `_meta`, in the shape Grok uses. `Some(None)` when the model has none, `None` when it says
/// nothing.
fn advertised_reasoning_effort(
    option: Option<&Value>,
    meta: Option<&Value>,
) -> Option<Option<ProviderOptionDescriptor>> {
    let option = option.filter(|option| text(option, "type") == Some("select"))?;
    let meta = meta?;
    if meta.get("supportsReasoningEffort") == Some(&Value::Bool(false)) {
        return Some(None);
    }
    let levels: Vec<Value> = meta
        .get("reasoningEfforts")?
        .as_array()?
        .iter()
        .filter_map(|level| {
            let value = text(level, "value")?;
            Some(json!({ "value": value, "name": text(level, "label").unwrap_or(value) }))
        })
        .collect();
    let mut option: Map<String, Value> = option.as_object()?.clone();
    option.insert("options".to_owned(), Value::Array(levels));
    option.insert(
        "currentValue".to_owned(),
        json!(text(meta, "reasoningEffort").unwrap_or_default()),
    );
    let descriptors = acp_provider_option_descriptors(Some(&[Value::Object(option)]), None);
    Some(descriptors.into_iter().next())
}

/// `normalizeAcpRegistryWebUrl`.
pub fn normalize_acp_registry_web_url(value: &str) -> Option<String> {
    if utf16_length(value) > 2_048 {
        return None;
    }
    let url = reqwest::Url::parse(value).ok()?;
    matches!(url.scheme(), "https" | "http").then(|| url.to_string())
}

/// `normalizedModel`.
fn normalized_model(id: &str, candidate: &AcpRegistryProbeModel) -> AcpRegistryProbeModel {
    AcpRegistryProbeModel {
        id: id.to_owned(),
        name: non_empty(bounded_text(&candidate.name, MAX_NAME_LENGTH))
            .unwrap_or_else(|| id.to_owned()),
        description: candidate
            .description
            .as_deref()
            .and_then(|description| non_empty(bounded_text(description, MAX_DESCRIPTION_LENGTH))),
        reasoning_effort: None,
    }
}

/// `normalizeModels`.
fn normalize_models(
    candidates: &[AcpRegistryProbeModel],
    current_model_id: Option<&str>,
) -> Vec<AcpRegistryProbeModel> {
    let mut seen = HashSet::new();
    let mut models = Vec::new();
    for candidate in candidates {
        if models.len() == MAX_MODELS {
            break;
        }
        let Some(id) = bounded_opaque_value(&candidate.id, MAX_ID_LENGTH) else {
            continue;
        };
        if seen.insert(id) {
            models.push(normalized_model(id, candidate));
        }
    }
    // Keep the running model visible even when its advertised position exceeds the cap.
    if let Some(current_model_id) = current_model_id
        && models.len() == MAX_MODELS
        && !seen.contains(current_model_id)
        && let Some(current) = candidates
            .iter()
            .find(|candidate| candidate.id == current_model_id)
        && let Some(last) = models.last_mut()
    {
        *last = normalized_model(current_model_id, current);
    }
    models
}

/// `AcpRegistryAuthSpawnContext`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpRegistryAuthSpawnContext {
    pub command: String,
    pub args: Vec<String>,
}

/// `SHELL_SAFE_TOKEN`: `/^[A-Za-z0-9_@%+=:,./-]+$/u`.
fn is_shell_safe_token(token: &str) -> bool {
    !token.is_empty()
        && token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&byte))
}

/// `shellDisplayToken`.
fn shell_display_token(token: &str) -> String {
    if is_shell_safe_token(token) {
        token.to_owned()
    } else {
        format!("'{}'", token.replace('\'', r"'\''"))
    }
}

/// `terminalAuthCommand`.
fn terminal_auth_command(method: &Value, spawn: &AcpRegistryAuthSpawnContext) -> Option<String> {
    let environment = method
        .get("env")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .map(|(name, value)| {
            format!(
                "{name}={}",
                shell_display_token(value.as_str().unwrap_or_default())
            )
        });
    let method_args = method
        .get("args")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str);
    let command = std::iter::once(spawn.command.as_str())
        .chain(spawn.args.iter().map(String::as_str))
        .chain(method_args)
        .map(shell_display_token);
    let display_command = environment.chain(command).collect::<Vec<_>>().join(" ");
    (utf16_length(&display_command) <= MAX_COMMAND_LINE_LENGTH).then_some(display_command)
}

/// `AcpRegistryProbeAuthMethod`; `type` is `agent`, `env_var` or `terminal`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpRegistryProbeAuthMethod {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    #[serde(rename = "type")]
    pub method_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env_var_names: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
}

/// `normalizeAcpRegistryAuthMethods`.
pub fn normalize_acp_registry_auth_methods(
    methods: &[Value],
    spawn: Option<&AcpRegistryAuthSpawnContext>,
) -> Vec<AcpRegistryProbeAuthMethod> {
    methods
        .iter()
        .filter_map(|method| {
            let id = bounded_opaque_value(text(method, "id")?, MAX_ID_LENGTH)?;
            let method_type = text(method, "type").unwrap_or("agent");
            let is_env_var = method_type == "env_var";
            let env_var_names: Vec<String> = method
                .get("vars")
                .filter(|_| is_env_var)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|variable| bounded_opaque_value(text(variable, "name")?, MAX_ID_LENGTH))
                .take(16)
                .map(str::to_owned)
                .collect();
            Some(AcpRegistryProbeAuthMethod {
                id: id.to_owned(),
                name: non_empty(bounded_text(
                    text(method, "name").unwrap_or_default(),
                    MAX_NAME_LENGTH,
                ))
                .unwrap_or_else(|| id.to_owned()),
                description: text(method, "description").and_then(|description| {
                    non_empty(bounded_text(description, MAX_DESCRIPTION_LENGTH))
                }),
                method_type: method_type.to_owned(),
                command: spawn
                    .filter(|_| method_type == "terminal")
                    .and_then(|spawn| terminal_auth_command(method, spawn)),
                env_var_names: (!env_var_names.is_empty()).then_some(env_var_names),
                link: text(method, "link")
                    .filter(|link| is_env_var && !link.is_empty())
                    .and_then(normalize_acp_registry_web_url),
            })
        })
        .take(MAX_AUTH_METHODS)
        .collect()
}

/// `ServerProviderSlashCommand["input"]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AcpRegistrySlashCommandInput {
    pub hint: String,
}

/// The `ServerProviderSlashCommand` fields a probe sets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AcpRegistrySlashCommand {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<AcpRegistrySlashCommandInput>,
}

/// The `ServerProviderSkill` fields a probe sets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AcpRegistrySkill {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub path: String,
    pub scope: &'static str,
    pub enabled: bool,
}

/// `AcpRegistryAvailableCommands`; its default is `emptyAcpRegistryAvailableCommands()`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpRegistryAvailableCommands {
    pub slash_commands: Vec<AcpRegistrySlashCommand>,
    pub skills: Vec<AcpRegistrySkill>,
}

/// `AcpRegistryLiveConfiguration`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpRegistryLiveConfiguration {
    pub models: Vec<AcpRegistryProbeModel>,
    pub current_model_id: Option<String>,
    pub config_options: Vec<ProviderOptionDescriptor>,
    pub model_option_ids: Option<Vec<String>>,
    /// A single model from an explicit select is the agent's deliberate catalog (e.g. an
    /// entitlement change), not a cold-start placeholder.
    pub models_from_model_select: Option<bool>,
}

/// `flattenSelectChoices`, whose port in `server_session_config` is private.
fn flatten_select_choices(option: &Value) -> Vec<&Value> {
    option
        .get("options")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .flat_map(|choice| {
            if choice.get("value").is_none() {
                flatten_select_choices(choice)
            } else {
                vec![choice]
            }
        })
        .collect()
}

fn available_models(model_state: Option<&Value>) -> &[Value] {
    model_state
        .and_then(|state| state.get("availableModels"))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn model_candidate(model: &Value, id_key: &str) -> Option<AcpRegistryProbeModel> {
    Some(AcpRegistryProbeModel {
        id: text(model, id_key)?.to_owned(),
        name: text(model, "name")?.to_owned(),
        description: text(model, "description").map(str::to_owned),
        reasoning_effort: None,
    })
}

/// `normalizeAcpRegistryLiveConfiguration`. `config_options` is the array of
/// `SessionConfigOption`s and `model_state` the `SessionModelState`.
pub fn normalize_acp_registry_live_configuration(
    config_options: &Value,
    mode_state: Option<&AcpSessionModeState>,
    model_state: Option<&Value>,
) -> AcpRegistryLiveConfiguration {
    let model_option = find_model_config_option(Some(config_options));
    let options = config_options
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let (current_model_id, candidates): (_, Vec<_>) = match model_option {
        Some(option) => (
            text(option, "currentValue"),
            flatten_select_choices(option)
                .into_iter()
                .filter_map(|choice| model_candidate(choice, "value"))
                .collect(),
        ),
        None => (
            model_state.and_then(|state| text(state, "currentModelId")),
            available_models(model_state)
                .iter()
                .filter_map(|model| model_candidate(model, "modelId"))
                .collect(),
        ),
    };
    let current_model_id = current_model_id.and_then(|id| bounded_opaque_value(id, MAX_ID_LENGTH));
    let effort_option = options
        .iter()
        .find(|option| text(option, "category") == Some("thought_level"))
        .or_else(|| {
            options
                .iter()
                .find(|option| is_acp_thought_level_option(option))
        });
    let mut models = normalize_models(&candidates, current_model_id);
    for model in &mut models {
        let meta = available_models(model_state)
            .iter()
            .find(|info| text(info, "modelId") == Some(&model.id))
            .and_then(|info| info.get("_meta"))
            .filter(|meta| !meta.is_null());
        model.reasoning_effort = advertised_reasoning_effort(effort_option, meta);
    }
    let descriptors = acp_provider_option_descriptors(Some(options), mode_state);
    let model_option_ids: HashSet<&str> = options
        .iter()
        .filter(|option| {
            is_acp_thought_level_option(option) || text(option, "category") == Some("model_config")
        })
        .filter_map(|option| text(option, "id"))
        .collect();
    AcpRegistryLiveConfiguration {
        current_model_id: current_model_id
            .filter(|current| models.iter().any(|model| model.id == *current))
            .map(str::to_owned),
        models,
        model_option_ids: Some(
            descriptors
                .iter()
                .map(ProviderOptionDescriptor::id)
                .filter(|id| model_option_ids.contains(id))
                .map(str::to_owned)
                .collect(),
        ),
        config_options: descriptors,
        models_from_model_select: Some(model_option.is_some()),
    }
}

/// `acpRegistryAdvertisesModelCatalog`.
pub fn acp_registry_advertises_model_catalog(
    config_options: Option<&Value>,
    model_state: Option<&Value>,
) -> bool {
    find_model_config_option(config_options)
        .is_some_and(|option| flatten_select_choices(option).len() > 1)
        || available_models(model_state).len() > 1
}

/// `normalizeAcpRegistryCommands`.
pub fn normalize_acp_registry_commands(commands: &[Value]) -> AcpRegistryAvailableCommands {
    let mut seen = HashSet::new();
    let mut available = AcpRegistryAvailableCommands::default();
    for command in commands {
        let Some(name) =
            text(command, "name").and_then(|name| bounded_opaque_value(name, MAX_ID_LENGTH))
        else {
            continue;
        };
        if !seen.insert(name.to_lowercase()) {
            continue;
        }
        let bounded = |value: Option<&str>| {
            non_empty(bounded_text(
                value.unwrap_or_default(),
                MAX_DESCRIPTION_LENGTH,
            ))
        };
        let description = bounded(text(command, "description"));
        let Some(skill_name) = name.strip_prefix('$') else {
            let hint = bounded(command.get("input").and_then(|input| text(input, "hint")));
            available.slash_commands.push(AcpRegistrySlashCommand {
                name: name.to_owned(),
                description,
                input: hint.map(|hint| AcpRegistrySlashCommandInput { hint }),
            });
            continue;
        };
        if let Some(skill_name) = bounded_opaque_value(skill_name, MAX_ID_LENGTH) {
            available.skills.push(AcpRegistrySkill {
                name: skill_name.to_owned(),
                description,
                path: format!("acp://skill/{}", encode_uri_component(skill_name)),
                scope: "agent",
                enabled: true,
            });
        }
    }
    available
}

pub mod acp_registry_probe_result;
pub mod management_timeout;
pub mod session_pages;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn model_option(count: usize, current_value: &str) -> Value {
        let options: Vec<Value> = (0..count)
            .map(|index| json!({ "value": format!("model-{index}"), "name": format!("model-{index}") }))
            .collect();
        json!([{
            "id": "model",
            "name": "Model",
            "category": "model",
            "type": "select",
            "currentValue": current_value,
            "options": options,
        }])
    }

    #[test]
    fn keeps_a_catalog_larger_than_the_old_256_model_cap() {
        let options = model_option(300, "model-299");
        let result = normalize_acp_registry_live_configuration(&options, None, None);
        assert_eq!(result.models.len(), 300);
        assert!(result.models.iter().any(|model| model.id == "model-299"));
    }

    #[test]
    fn keeps_the_current_model_when_the_catalog_is_truncated_at_the_cap() {
        let options = model_option(600, "model-599");
        let result = normalize_acp_registry_live_configuration(&options, None, None);
        assert_eq!(result.models.len(), 512);
        assert_eq!(result.models.last().unwrap().id, "model-599");
        assert_eq!(result.current_model_id.as_deref(), Some("model-599"));
    }

    #[test]
    fn reads_each_models_reasoning_levels_from_its_meta() {
        let options = json!([{
            "id": "effort",
            "name": "Effort",
            "category": "thought_level",
            "type": "select",
            "currentValue": "low",
            "options": [{ "value": "low", "name": "Low" }],
        }]);
        let state = json!({
            "currentModelId": "a",
            "availableModels": [
                {
                    "modelId": "a",
                    "name": " ",
                    "_meta": {
                        "reasoningEfforts": [{ "value": "high", "label": "High" }, { "value": "max" }, 3],
                        "reasoningEffort": "max",
                    },
                },
                { "modelId": "b", "name": "B", "_meta": { "supportsReasoningEffort": false } },
                { "modelId": "c", "name": "C", "description": " " },
            ],
        });
        let result = normalize_acp_registry_live_configuration(&options, None, Some(&state));
        assert_eq!(result.models_from_model_select, Some(false));
        assert_eq!(result.model_option_ids, Some(vec!["effort".to_owned()]));
        let models = serde_json::to_value(&result.models).unwrap();
        assert_eq!(models[0]["name"], "a");
        assert_eq!(models[0]["reasoningEffort"]["currentValue"], "max");
        assert_eq!(models[0]["reasoningEffort"]["options"][0]["label"], "High");
        assert_eq!(models[0]["reasoningEffort"]["options"][1]["label"], "max");
        assert_eq!(
            models[1],
            json!({ "id": "b", "name": "B", "description": null, "reasoningEffort": null })
        );
        assert_eq!(
            models[2],
            json!({ "id": "c", "name": "C", "description": null })
        );
        assert!(acp_registry_advertises_model_catalog(None, Some(&state)));
        assert!(!acp_registry_advertises_model_catalog(Some(&options), None));
    }

    #[test]
    fn normalizes_auth_methods() {
        let spawn = AcpRegistryAuthSpawnContext {
            command: "/opt/my agent".to_owned(),
            args: vec!["--acp".to_owned()],
        };
        let methods = [
            json!({
                "id": "login",
                "name": "Login",
                "type": "terminal",
                "args": ["it's"],
                "env": { "MODE": "a b" },
            }),
            json!({
                "id": "key",
                "name": " ",
                "type": "env_var",
                "vars": [{ "name": "API_KEY" }, { "name": " bad" }],
                "link": "https://example.com",
            }),
            json!({ "id": " padded", "name": "Skipped" }),
            json!({ "id": "plain", "name": "Plain", "description": " text " }),
        ];
        let normalized = normalize_acp_registry_auth_methods(&methods, Some(&spawn));
        assert_eq!(
            serde_json::to_value(normalized).unwrap(),
            json!([
                {
                    "id": "login",
                    "name": "Login",
                    "description": null,
                    "type": "terminal",
                    "command": r"MODE='a b' '/opt/my agent' --acp 'it'\''s'",
                },
                {
                    "id": "key",
                    "name": "key",
                    "description": null,
                    "type": "env_var",
                    "envVarNames": ["API_KEY"],
                    "link": "https://example.com/",
                },
                { "id": "plain", "name": "Plain", "description": "text", "type": "agent" },
            ])
        );
        assert_eq!(normalize_acp_registry_web_url("ftp://example.com"), None);
        assert_eq!(normalize_acp_registry_web_url("not a url"), None);
    }

    #[test]
    fn splits_commands_from_skills() {
        let commands = [
            json!({ "name": "review", "description": "Review", "input": { "hint": "path" } }),
            json!({ "name": "REVIEW", "description": "Duplicate" }),
            json!({ "name": "$my skill", "description": "" }),
            json!({ "name": "$", "description": "No name" }),
        ];
        assert_eq!(
            serde_json::to_value(normalize_acp_registry_commands(&commands)).unwrap(),
            json!({
                "slashCommands": [
                    { "name": "review", "description": "Review", "input": { "hint": "path" } },
                ],
                "skills": [{
                    "name": "my skill",
                    "path": "acp://skill/my%20skill",
                    "scope": "agent",
                    "enabled": true,
                }],
            })
        );
    }

    #[test]
    fn bounds_text_in_utf16_units() {
        assert_eq!(bounded_text(" a\u{1f600}b ", 2), "a");
        assert_eq!(bounded_text(" a\u{1f600}b ", 3), "a\u{1f600}");
        assert_eq!(bounded_opaque_value("\u{1f600}", 1), None);
    }
}

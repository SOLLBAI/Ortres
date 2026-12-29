//! The settings as the server uses them, and as its clients see them.

use std::collections::HashMap;

use ortres_shared::server_settings::{
    FallbackTextGenerationOptions, ModelSelection, TextGenerationFallback,
    fallback_text_generation_model_selection, is_model_selection_provider_enabled,
    resolve_provider_instance_enabled,
};
use serde_json::{Map, Value, json};

use super::SettingsError;
use super::home::Home;
use crate::server_settings::{SECRET_REDACTED, SettingsClient};
use crate::settings_secret_value::is_secret_reference;
use crate::settings_secrets::{
    SecretValue, SettingsSecretKind, map_settings_secret_values, map_settings_secrets,
};

/// `materializeSettingsSecrets` and `toEffective`: with the secrets read from the store.
pub fn in_force(stored: &Value, home: &dyn Home) -> Result<Value, SettingsError> {
    let mut values: HashMap<String, String> = HashMap::new();
    let mut failed = None;
    map_settings_secrets(stored, |secret| {
        if secret.sensitive
            && secret.redacted
            && failed.is_none()
            && !values.contains_key(&secret.secret_name)
        {
            match home.get(&secret.secret_name) {
                Ok(value) => {
                    let value = value.unwrap_or_default();
                    let value = value.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&value);
                    let value = String::from_utf8_lossy(value).into_owned();
                    values.insert(secret.secret_name.clone(), value);
                }
                Err(error) => {
                    failed = Some(SettingsError {
                        operation: "read-secret",
                        provider_instance_id: secret.provider_instance_id.clone(),
                        environment_variable: secret.environment_variable.clone(),
                        cause: error.message(),
                    });
                }
            }
        }
        SecretValue {
            value: String::new(),
            redacted: false,
        }
    });
    if let Some(error) = failed {
        return Err(error);
    }
    Ok(with_text_generation(map_settings_secrets(
        stored,
        |secret| {
            let kept = secret.sensitive && secret.redacted;
            SecretValue {
                value: if kept {
                    values.get(&secret.secret_name).cloned().unwrap_or_default()
                } else {
                    secret.value.clone()
                },
                redacted: kept && secret.kind == SettingsSecretKind::Environment,
            }
        },
    )))
}

/// `resolveTextGenerationProvider`: with another selection while that of the settings is off.
pub fn with_text_generation(mut settings: Value) -> Value {
    if let Some(selection) = settings.as_object().and_then(text_generation_fallback)
        && let Ok(selection) = serde_json::to_value(selection)
    {
        settings["textGenerationModelSelection"] = selection;
    }
    settings
}

fn text_generation_fallback(settings: &Map<String, Value>) -> Option<ModelSelection> {
    let selection =
        |key: &str| serde_json::from_value::<ModelSelection>(settings.get(key)?.clone()).ok();
    let current = selection("textGenerationModelSelection")?;
    if is_model_selection_provider_enabled(settings, &current) {
        return None;
    }
    let instances = settings.get("providerInstances")?.as_object()?;
    let default = selection("defaultModelSelection");
    fallback_text_generation_model_selection(
        instances,
        |id, driver, _| match instances.get(id) {
            Some(instance) => resolve_provider_instance_enabled(instance),
            None => resolve_provider_instance_enabled(&json!({ "driver": driver, "config": {} })),
        },
        &FallbackTextGenerationOptions {
            include_configured_instances: None,
            default_model_selection: default.as_ref(),
            policy: match settings.get("textGenerationFallback")?.as_str()? {
                "none" => TextGenerationFallback::None,
                "local" => TextGenerationFallback::Local,
                _ => TextGenerationFallback::Any,
            },
            inference_servers: settings.get("inferenceServers").and_then(Value::as_object),
        },
    )
}

/// `redactServerSettingsForClient`.
pub fn for_client(settings: &Value, client: SettingsClient) -> Value {
    let mut shown = map_settings_secrets(settings, |secret| {
        if secret.sensitive {
            SecretValue {
                value: String::new(),
                redacted: secret.redacted || !secret.value.is_empty(),
            }
        } else {
            SecretValue {
                value: secret.value.clone(),
                redacted: false,
            }
        }
    });
    if !client.secret_references {
        shown = map_settings_secret_values(&shown, |value, _| {
            if is_secret_reference(value).is_some() {
                SECRET_REDACTED.into()
            } else {
                value.clone()
            }
        });
    }
    // The config of a newer kind may hold credentials nothing here recognizes.
    let providers = shown["secretProviders"].as_object_mut();
    for provider in providers.into_iter().flat_map(Map::values_mut) {
        if provider["kind"] != "one_password"
            && let Some(provider) = provider.as_object_mut()
        {
            provider.shift_remove("config");
        }
    }
    if !client.http_usage_limit_sources
        && let Some(sources) = shown["usageLimitSources"].as_object_mut()
    {
        sources.retain(|_, source| source["kind"] == "cliproxy");
    }
    shown
}

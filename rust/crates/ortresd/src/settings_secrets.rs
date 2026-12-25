#![allow(dead_code)]
//! `mapSettingsSecrets` of `apps/server/src/settingsSecrets.ts`, over decoded `ServerSettings`
//! (`crate::server_settings_codec`).

use serde_json::{Map, Value};

use crate::auth_utils::base64_url_encode;
use crate::server_settings::SECRET_REDACTED;
use crate::settings_secret_value::is_secret_reference;
use crate::source_control::source_control_host_secrets::{
    SourceControlHostSecretSlot, read_secret_field_values, source_control_host_secret_fields,
    source_control_host_secret_name, write_secret_field_values,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsSecretKind {
    Field,
    Environment,
}

/// `SettingsSecret`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsSecret {
    pub secret_name: String,
    pub kind: SettingsSecretKind,
    pub value: String,
    pub redacted: bool,
    pub sensitive: bool,
    pub provider_instance_id: Option<String>,
    pub environment_variable: Option<String>,
}

/// `SecretValue`: what a secret becomes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretValue {
    pub value: String,
    pub redacted: bool,
}

type Mapper<'a> = dyn FnMut(&SettingsSecret) -> SecretValue + 'a;

/// `providerSecretFields`: the settings each driver's schema marks with `secretSetting`.
fn provider_secret_fields(driver: &str) -> &'static [&'static str] {
    match driver {
        "antigravity" => &["apiKey"],
        "opencode" => &["serverPassword"],
        _ => &[],
    }
}

/// `-<server host>` of a slot that holds one value per server host.
fn host_suffix(server_host: Option<&str>) -> String {
    server_host.map_or_else(String::new, |host| format!("-{}", base64_url_encode(host)))
}

fn map_fields(
    fields: &Value,
    secret_fields: &[&str],
    name: &dyn Fn(&str, Option<&str>) -> String,
    map: &mut Mapper<'_>,
) -> Value {
    let Value::Object(fields) = fields else {
        return fields.clone();
    };
    let mut next = fields.clone();
    for field in secret_fields {
        let Some(value) = fields.get(*field) else {
            continue;
        };
        if is_secret_reference(value).is_some() {
            continue;
        }
        let values: Vec<(Option<String>, String)> = read_secret_field_values(value)
            .into_iter()
            .map(|(server_host, value)| {
                let result = map(&SettingsSecret {
                    secret_name: name(field, server_host.as_deref()),
                    kind: SettingsSecretKind::Field,
                    redacted: value == SECRET_REDACTED,
                    value,
                    sensitive: true,
                    provider_instance_id: None,
                    environment_variable: None,
                });
                let value = if result.redacted {
                    SECRET_REDACTED.to_string()
                } else {
                    result.value
                };
                (server_host, value)
            })
            .collect();
        next.insert(
            (*field).to_string(),
            write_secret_field_values(value, &values),
        );
    }
    Value::Object(next)
}

fn map_environment_variable(instance_id: &str, variable: &Value, map: &mut Mapper<'_>) -> Value {
    let Value::Object(fields) = variable else {
        return variable.clone();
    };
    let mut next = fields.clone();
    let redacted = next.shift_remove("valueRedacted") == Some(Value::Bool(true));
    let name = fields
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    // A secret reference is not itself secret; storage sees the value cleared.
    let literal = fields.get("value").and_then(Value::as_str);
    let result = map(&SettingsSecret {
        secret_name: format!(
            "provider-env-{}-{}",
            base64_url_encode(instance_id),
            base64_url_encode(name)
        ),
        kind: SettingsSecretKind::Environment,
        value: literal.unwrap_or_default().to_string(),
        redacted: literal.is_some() && redacted,
        sensitive: fields.get("sensitive") == Some(&Value::Bool(true)),
        provider_instance_id: Some(instance_id.to_string()),
        environment_variable: Some(name.to_string()),
    });
    if literal.is_some() {
        next.insert("value".to_string(), result.value.into());
        if result.redacted {
            next.insert("valueRedacted".to_string(), true.into());
        }
    }
    Value::Object(next)
}

fn map_provider_instance(instance_id: &str, instance: &Value, map: &mut Mapper<'_>) -> Value {
    let mut next = instance.clone();
    let driver = instance["driver"].as_str().unwrap_or_default();
    if instance["config"].is_object() {
        let name = |field: &str, server_host: Option<&str>| {
            format!(
                "provider-config-{}-{}-{}{}",
                base64_url_encode(instance_id),
                base64_url_encode(driver),
                base64_url_encode(field),
                host_suffix(server_host)
            )
        };
        next["config"] = map_fields(
            &instance["config"],
            provider_secret_fields(driver),
            &name,
            map,
        );
    }
    if let Some(environment) = instance["environment"].as_array() {
        next["environment"] = environment
            .iter()
            .map(|variable| map_environment_variable(instance_id, variable, map))
            .collect();
    }
    next
}

/// Maps each secret of `settings`, literal or redacted, in the order the TypeScript visits them.
/// Secret references stay as they are; an environment variable holding one is still visited, with
/// an empty value.
pub fn map_settings_secrets(
    settings: &Value,
    mut map: impl FnMut(&SettingsSecret) -> SecretValue,
) -> Value {
    if !settings.is_object() {
        return settings.clone();
    }
    let map: &mut Mapper<'_> = &mut map;
    let mut next = settings.clone();
    let entries = |key: &str| settings[key].as_object().cloned().unwrap_or_default();

    let instances: Map<String, Value> = entries("providerInstances")
        .iter()
        .map(|(id, instance)| (id.clone(), map_provider_instance(id, instance, map)))
        .collect();
    let source_control_hosts: Map<String, Value> = entries("sourceControlHosts")
        .iter()
        .map(|(kind, fields)| {
            let name = |field: &str, server_host: Option<&str>| {
                source_control_host_secret_name(&SourceControlHostSecretSlot {
                    kind: kind.clone(),
                    field: field.to_string(),
                    server_host: server_host.map(str::to_string),
                })
            };
            let secrets = source_control_host_secret_fields(kind).unwrap_or_default();
            (kind.clone(), map_fields(fields, secrets, &name, map))
        })
        .collect();
    next["providerInstances"] = instances.into();
    next["sourceControlHosts"] = source_control_hosts.into();

    for (key, secret, prefix) in [
        ("usageLimitSources", "managementKey", "usage-limit-source"),
        ("inferenceServers", "apiKey", "inference-server"),
        ("textGenerators", "apiKey", "text-generator"),
    ] {
        let mapped: Map<String, Value> = entries(key)
            .iter()
            .map(|(id, fields)| {
                let name = |field: &str, server_host: Option<&str>| {
                    let id = base64_url_encode(id);
                    if field == "managementKey" && server_host.is_none() {
                        return format!("{prefix}-{id}");
                    }
                    let field = base64_url_encode(field);
                    format!("{prefix}-{id}-{field}{}", host_suffix(server_host))
                };
                (id.clone(), map_fields(fields, &[secret], &name, map))
            })
            .collect();
        next[key] = mapped.into();
    }

    // Its own prefix: an Expo and a Simlock host may share an id.
    for (key, secret, prefix) in [
        ("easDeviceHosts", "accessToken", "device-host"),
        ("simlockDeviceHosts", "agentToken", "simlock-device-host"),
    ] {
        let hosts = settings[key].as_array().cloned().unwrap_or_default();
        next[key] = hosts
            .iter()
            .map(|host| {
                let id = base64_url_encode(host["id"].as_str().unwrap_or_default());
                let name = |field: &str, server_host: Option<&str>| {
                    let field = base64_url_encode(field);
                    format!("{prefix}-{id}-{field}{}", host_suffix(server_host))
                };
                map_fields(host, &[secret], &name, map)
            })
            .collect();
    }

    next["cloudSpeechCredentials"] = map_fields(
        &settings["cloudSpeechCredentials"],
        &["openai", "xai", "openrouter"],
        &|provider, _| format!("voice-cloud-{provider}"),
        map,
    );
    next
}

#[cfg(test)]
#[path = "settings_secrets_tests.rs"]
mod settings_secrets_tests;

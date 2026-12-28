#![allow(dead_code)]
//! `apps/server/src/settingsSecrets.ts`, over decoded `ServerSettings`
//! (`crate::server_settings_codec`).

use std::collections::{HashMap, HashSet};

use ortres_shared::js_text::js_trim;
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

/// What [`map_secret_field_groups`] does with each group of settings that holds secrets.
trait SecretFieldGroups {
    fn fields(
        &mut self,
        fields: &Value,
        secret_fields: &[&str],
        name: &dyn Fn(&str, Option<&str>) -> String,
    ) -> Value;

    fn environment_variable(&mut self, _instance_id: &str, variable: &Value) -> Value {
        variable.clone()
    }
}

struct LiteralSecrets<F>(F);

impl<F: FnMut(&SettingsSecret) -> SecretValue> SecretFieldGroups for LiteralSecrets<F> {
    fn fields(
        &mut self,
        fields: &Value,
        secret_fields: &[&str],
        name: &dyn Fn(&str, Option<&str>) -> String,
    ) -> Value {
        map_fields(fields, secret_fields, name, &mut self.0)
    }

    fn environment_variable(&mut self, instance_id: &str, variable: &Value) -> Value {
        map_environment_variable(instance_id, variable, &mut self.0)
    }
}

struct FieldValues<F>(F);

impl<F: FnMut(&Value, &str) -> Value> FieldValues<F> {
    fn map(&mut self, value: &Value, secret_name: &str) -> Value {
        if value.is_string() || is_secret_reference(value).is_some() {
            (self.0)(value, secret_name)
        } else {
            value.clone()
        }
    }
}

impl<F: FnMut(&Value, &str) -> Value> SecretFieldGroups for FieldValues<F> {
    fn fields(
        &mut self,
        fields: &Value,
        secret_fields: &[&str],
        name: &dyn Fn(&str, Option<&str>) -> String,
    ) -> Value {
        let Value::Object(fields) = fields else {
            return fields.clone();
        };
        let mut next = fields.clone();
        for field in secret_fields {
            let Some(value) = fields.get(*field) else {
                continue;
            };
            let mapped = match value {
                Value::Object(entries) if is_secret_reference(value).is_none() => entries
                    .iter()
                    .map(|(server_host, entry)| {
                        let host = js_trim(server_host).to_lowercase();
                        let secret_name = name(field, Some(&host));
                        (server_host.clone(), self.map(entry, &secret_name))
                    })
                    .collect::<Map<String, Value>>()
                    .into(),
                _ => self.map(value, &name(field, None)),
            };
            next.insert((*field).to_string(), mapped);
        }
        Value::Object(next)
    }
}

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

fn map_provider_instance(
    instance_id: &str,
    instance: &Value,
    groups: &mut dyn SecretFieldGroups,
) -> Value {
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
        next["config"] = groups.fields(&instance["config"], provider_secret_fields(driver), &name);
    }
    if let Some(environment) = instance["environment"].as_array() {
        next["environment"] = environment
            .iter()
            .map(|variable| groups.environment_variable(instance_id, variable))
            .collect();
    }
    next
}

/// Maps each secret of `settings`, literal or redacted, in the order the TypeScript visits them.
/// Secret references stay as they are; an environment variable holding one is still visited, with
/// an empty value.
pub fn map_settings_secrets(
    settings: &Value,
    map: impl FnMut(&SettingsSecret) -> SecretValue,
) -> Value {
    map_secret_field_groups(settings, &mut LiteralSecrets(map))
}

/// `mapSettingsSecretValues`: maps each value a secret field holds, literal or reference, with the
/// secret name of its slot. Provider environment variables stay as they are.
pub fn map_settings_secret_values(
    settings: &Value,
    map: impl FnMut(&Value, &str) -> Value,
) -> Value {
    map_secret_field_groups(settings, &mut FieldValues(map))
}

fn map_secret_field_groups(settings: &Value, groups: &mut dyn SecretFieldGroups) -> Value {
    if !settings.is_object() {
        return settings.clone();
    }
    let mut next = settings.clone();
    let entries = |key: &str| settings[key].as_object().cloned().unwrap_or_default();

    let instances: Map<String, Value> = entries("providerInstances")
        .iter()
        .map(|(id, instance)| (id.clone(), map_provider_instance(id, instance, groups)))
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
            (kind.clone(), groups.fields(fields, secrets, &name))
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
                (id.clone(), groups.fields(fields, &[secret], &name))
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
                groups.fields(host, &[secret], &name)
            })
            .collect();
    }

    next["cloudSpeechCredentials"] = groups.fields(
        &settings["cloudSpeechCredentials"],
        &["openai", "xai", "openrouter"],
        &|provider, _| format!("voice-cloud-{provider}"),
    );
    next
}

/// `withEchoedSecretReferences` (`serverSettings.ts`): a client shown a reference as a saved
/// secret sends that marker back, and keeps the reference.
pub fn with_echoed_secret_references(current: &Value, next: &Value) -> Value {
    let mut references = HashMap::new();
    map_settings_secret_values(current, |value, secret_name| {
        if is_secret_reference(value).is_some() {
            references.insert(secret_name.to_string(), value.clone());
        }
        value.clone()
    });
    if references.is_empty() {
        return next.clone();
    }
    map_settings_secret_values(next, |value, secret_name| {
        if value.as_str() == Some(SECRET_REDACTED) {
            references.get(secret_name).unwrap_or(value).clone()
        } else {
            value.clone()
        }
    })
}

/// `withoutRemovedSecretProviderReferences`: `next` with every reference to a secret provider that
/// `current` has and `next` dropped unset.
pub fn without_removed_secret_provider_references(current: &Value, next: &Value) -> Value {
    let kept = next["secretProviders"].as_object();
    let removed: HashSet<&str> = current["secretProviders"]
        .as_object()
        .into_iter()
        .flat_map(Map::keys)
        .filter(|id| !kept.is_some_and(|kept| kept.contains_key(*id)))
        .map(String::as_str)
        .collect();
    if removed.is_empty() {
        return next.clone();
    }
    let is_removed = |value: &Value| {
        is_secret_reference(value)
            .is_some_and(|reference| removed.contains(reference.provider.as_str()))
    };
    let mut fields = map_settings_secret_values(next, |value, _| {
        if is_removed(value) {
            Value::from("")
        } else {
            value.clone()
        }
    });
    for instance in fields["providerInstances"]
        .as_object_mut()
        .into_iter()
        .flat_map(Map::values_mut)
    {
        if let Some(environment) = instance
            .get_mut("environment")
            .and_then(Value::as_array_mut)
        {
            environment.retain(|variable| !is_removed(&variable["value"]));
        }
    }
    fields
}

fn gateway_origin(url: &str) -> String {
    reqwest::Url::parse(url).map_or_else(
        |_| url.to_string(),
        |parsed| parsed.origin().ascii_serialization(),
    )
}

/// `withoutRedirectedSimlockTokens`: a saved token goes only to the gateway it was saved for, so a
/// host that kept its token while its gateway moved to another origin loses it.
pub fn without_redirected_simlock_tokens(current: &Value, next: &Value) -> Value {
    let kept = |token: &Value, saved: &Value| {
        token.as_str() == Some(SECRET_REDACTED)
            || is_secret_reference(token).is_some_and(|token| {
                is_secret_reference(saved).is_some_and(|saved| {
                    token.provider == saved.provider && token.reference == saved.reference
                })
            })
    };
    let origin = |host: &Value| gateway_origin(host["gatewayUrl"].as_str().unwrap_or_default());
    let saved = current["simlockDeviceHosts"].as_array();
    let mut next = next.clone();
    for host in next["simlockDeviceHosts"]
        .as_array_mut()
        .into_iter()
        .flatten()
    {
        let previous = saved
            .into_iter()
            .flatten()
            .rfind(|saved| saved["id"] == host["id"]);
        if let Some(previous) = previous
            && origin(previous) != origin(host)
            && kept(&host["agentToken"], &previous["agentToken"])
        {
            host["agentToken"] = Value::from("");
        }
    }
    next
}

#[cfg(test)]
#[path = "settings_secrets_tests.rs"]
mod settings_secrets_tests;

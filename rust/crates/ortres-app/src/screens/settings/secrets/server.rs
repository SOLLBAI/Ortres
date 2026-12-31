//! The model as the server's configuration has it.

use gpui_kit::*;
use serde_json::{Map, Value, json};

use super::super::connected::{ServerState, holds_scope, ready_config};
use super::{PROVIDERS_MANAGE_SCOPE, SecretSettingsPatch, SecretsModel, is_secret_provider_slug};
use crate::data::{LOCAL_ENVIRONMENT, PROVIDERS_MANAGE};

impl SecretsModel {
    pub fn read(cx: &App) -> Self {
        let config = ready_config(cx);
        match (ServerState::read(cx), config) {
            (ServerState::Ready, Some(config)) => {
                Self::from_config(&config, holds_scope(PROVIDERS_MANAGE, cx))
            }
            _ => Self::from_fixture(&Value::Null),
        }
    }

    /// The settings of a connected server's configuration.
    pub fn from_config(config: &Value, can_manage: bool) -> Self {
        let settings = &config["settings"];
        let grants: &[&str] = if can_manage {
            &[PROVIDERS_MANAGE_SCOPE]
        } else {
            &[]
        };
        let label = config["environment"]["label"].as_str().unwrap_or_default();
        Self::from_fixture(&json!({
            "environment": {
                "environmentId": LOCAL_ENVIRONMENT,
                "label": label,
                "phase": "connected",
                "hasServerConfig": true,
                "secretProviderSettings": config["secretProviderSettings"] == true,
                "session": { "authenticated": true, "permissions": grants },
            },
            "providers": entries(&settings["secretProviders"], "id"),
            "settings": {
                "providerInstances": entries(&settings["providerInstances"], "instanceId"),
                "sourceControlHosts": hosts(&settings["sourceControlHosts"]),
                "usageLimitSources": entries(&settings["usageLimitSources"], "id"),
                "textGenerators": entries(&settings["textGenerators"], "id"),
                "easDeviceHosts": settings["easDeviceHosts"],
                "simlockDeviceHosts": settings["simlockDeviceHosts"],
                "cloudSpeechCredentials": speech(&settings["cloudSpeechCredentials"]),
            },
        }))
    }
}

/// A record of the settings as a list that names each entry under `id`.
fn entries(record: &Value, id: &str) -> Vec<Value> {
    record
        .as_object()
        .into_iter()
        .flatten()
        .map(|(key, entry)| {
            let mut entry = entry.clone();
            entry[id] = json!(key);
            entry
        })
        .collect()
}

/// Every field of a source control host that may name a secret, under the name the web app shows.
fn hosts(record: &Value) -> Vec<Value> {
    record
        .as_object()
        .into_iter()
        .flatten()
        .map(|(kind, host)| {
            let mut tokens = Map::new();
            for (field, value) in host.as_object().into_iter().flatten() {
                match value.as_object() {
                    Some(nested) if !is_reference(value) => tokens.extend(nested.clone()),
                    _ => {
                        tokens.insert(field.clone(), value.clone());
                    }
                }
            }
            json!({ "kind": kind, "tokens": tokens })
        })
        .collect()
}

fn is_reference(value: &Value) -> bool {
    value["reference"].is_string()
        && value["provider"]
            .as_str()
            .is_some_and(is_secret_provider_slug)
}

fn speech(record: &Value) -> Vec<Value> {
    record
        .as_object()
        .into_iter()
        .flatten()
        .map(|(provider, credential)| json!({ "provider": provider, "credential": credential }))
        .collect()
}

impl SecretSettingsPatch {
    /// The patch of `server.updateSettings`; a removed provider is `null`.
    pub fn to_json(&self) -> Value {
        let mut providers = Map::new();
        for (id, config) in &self.secret_providers {
            let entry = config.as_ref().map_or(Value::Null, |config| {
                json!({ "kind": config.kind, "label": config.label, "config": config.config })
            });
            providers.insert(id.clone(), entry);
        }
        json!({ "secretProviders": providers })
    }
}

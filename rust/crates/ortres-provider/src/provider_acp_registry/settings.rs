#![allow(dead_code)]
//! ACP Registry settings, ported from `packages/provider-acp-registry/src/settings.ts`.

use serde::de::{self, Deserializer};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// `AcpRegistryDistributionPreference` literals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AcpRegistryDistributionPreference {
    #[default]
    Auto,
    Binary,
    Npx,
    Uvx,
}

/// `AcpRegistrySettings`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpRegistrySettings {
    pub source: String,
    pub enabled: bool,
    pub agent_id: String,
    pub command_path: String,
    pub command_args: Vec<String>,
    pub auth_method_id: String,
    pub thinking: String,
    pub distribution: AcpRegistryDistributionPreference,
    pub custom_models: Vec<Value>,
}

impl Default for AcpRegistrySettings {
    fn default() -> Self {
        Self {
            source: "registry".to_owned(),
            enabled: true,
            agent_id: String::new(),
            command_path: String::new(),
            command_args: Vec::new(),
            auth_method_id: String::new(),
            thinking: String::new(),
            distribution: AcpRegistryDistributionPreference::Auto,
            custom_models: Vec::new(),
        }
    }
}

fn trimmed_setting(field: &str, value: Option<&Value>) -> Result<String, String> {
    match value {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(text)) => Ok(text.trim().to_owned()),
        Some(_) => Err(format!("{field} must be a string")),
    }
}

impl<'de> Deserialize<'de> for AcpRegistrySettings {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = Value::deserialize(deserializer)?;
        let object = raw
            .as_object()
            .ok_or_else(|| de::Error::custom("AcpRegistrySettings must be an object"))?;
        let defaults = Self::default();
        let source = match object.get("source") {
            None | Some(Value::Null) => defaults.source,
            Some(Value::String(text))
                if matches!(text.as_str(), "registry" | "local" | "m3-native") =>
            {
                text.clone()
            }
            Some(_) => {
                return Err(de::Error::custom(
                    "source must be registry, local or m3-native",
                ));
            }
        };
        let enabled = match object.get("enabled") {
            None | Some(Value::Null) => defaults.enabled,
            Some(Value::Bool(value)) => *value,
            Some(_) => return Err(de::Error::custom("enabled must be a boolean")),
        };
        let agent_id =
            trimmed_setting("agentId", object.get("agentId")).map_err(de::Error::custom)?;
        let command_path =
            trimmed_setting("commandPath", object.get("commandPath")).map_err(de::Error::custom)?;
        let command_args = match object.get("commandArgs") {
            None | Some(Value::Null) => defaults.command_args,
            Some(Value::Array(items)) => {
                let mut args = Vec::with_capacity(items.len());
                for item in items {
                    match item {
                        Value::String(text) => args.push(text.clone()),
                        _ => return Err(de::Error::custom("commandArgs must be strings")),
                    }
                }
                args
            }
            Some(_) => return Err(de::Error::custom("commandArgs must be an array")),
        };
        let auth_method_id = trimmed_setting("authMethodId", object.get("authMethodId"))
            .map_err(de::Error::custom)?;
        let thinking =
            trimmed_setting("thinking", object.get("thinking")).map_err(de::Error::custom)?;
        let distribution = match object.get("distribution") {
            None | Some(Value::Null) => defaults.distribution,
            Some(Value::String(text)) => {
                let parsed: AcpRegistryDistributionPreference =
                    serde_json::from_value(Value::String(text.clone())).map_err(|_| {
                        de::Error::custom("distribution must be auto, binary, npx or uvx")
                    })?;
                parsed
            }
            Some(_) => {
                return Err(de::Error::custom(
                    "distribution must be auto, binary, npx or uvx",
                ));
            }
        };
        let custom_models = match object.get("customModels") {
            None | Some(Value::Null) => defaults.custom_models,
            Some(Value::Array(items)) => {
                // `CustomModelSetting` is a slug or a `{ slug, name, capabilities }` entry.
                if items
                    .iter()
                    .any(|item| !item.is_object() && !item.is_string())
                {
                    return Err(de::Error::custom("customModels must be slugs or objects"));
                }
                items.clone()
            }
            Some(_) => return Err(de::Error::custom("customModels must be an array")),
        };
        Ok(Self {
            source,
            enabled,
            agent_id,
            command_path,
            command_args,
            auth_method_id,
            thinking,
            distribution,
            custom_models,
        })
    }
}

/// Sources that launch a fixed executable instead of an ACP Registry agent: `local` or `m3-native`.
pub fn is_local_acp_source(source: &str) -> bool {
    source != "registry"
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    #[test]
    fn defaults_match_the_schema_with_decoding_defaults() {
        let settings: AcpRegistrySettings =
            serde_json::from_value(json!({})).expect("default settings");
        assert_eq!(
            settings,
            AcpRegistrySettings {
                source: "registry".to_owned(),
                enabled: true,
                agent_id: String::new(),
                command_path: String::new(),
                command_args: Vec::new(),
                auth_method_id: String::new(),
                thinking: String::new(),
                distribution: AcpRegistryDistributionPreference::Auto,
                custom_models: Vec::new(),
            }
        );
    }

    #[test]
    fn decodes_values_and_trims_trimmed_string_fields() {
        let settings: AcpRegistrySettings = serde_json::from_value(json!({
            "source": "m3-native",
            "enabled": false,
            "agentId": " devin ",
            "commandPath": " /usr/bin/devin ",
            "commandArgs": ["--acp", " --stdio"],
            "authMethodId": " api-key ",
            "thinking": " high ",
            "distribution": "npx",
            "customModels": [{"id": "custom"}],
        }))
        .expect("settings");
        assert_eq!(settings.source, "m3-native");
        assert_eq!(settings.enabled, false);
        assert_eq!(settings.agent_id, "devin");
        assert_eq!(settings.command_path, "/usr/bin/devin");
        assert_eq!(settings.command_args, vec!["--acp", " --stdio"]);
        assert_eq!(settings.auth_method_id, "api-key");
        assert_eq!(settings.thinking, "high");
        assert_eq!(
            settings.distribution,
            AcpRegistryDistributionPreference::Npx
        );
        assert_eq!(settings.custom_models, vec![json!({"id": "custom"})]);
    }

    #[test]
    fn rejects_values_outside_the_literals() {
        for invalid in [
            json!({"source": "bogus"}),
            json!({"distribution": "bogus"}),
            json!({"enabled": "yes"}),
            json!({"agentId": 5}),
        ] {
            assert!(serde_json::from_value::<AcpRegistrySettings>(invalid).is_err());
        }
    }

    #[test]
    fn local_sources_are_anything_but_registry() {
        for source in ["registry", "local", "m3-native"] {
            assert_eq!(
                is_local_acp_source(source),
                source != "registry",
                "{source}"
            );
        }
    }

    #[test]
    fn distribution_literals_serialize_lowercase() {
        for (value, expected) in [
            (AcpRegistryDistributionPreference::Auto, "auto"),
            (AcpRegistryDistributionPreference::Binary, "binary"),
            (AcpRegistryDistributionPreference::Npx, "npx"),
            (AcpRegistryDistributionPreference::Uvx, "uvx"),
        ] {
            assert_eq!(
                serde_json::to_string(&value).unwrap(),
                format!("\"{expected}\"")
            );
        }
    }
}

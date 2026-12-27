#![allow(dead_code)]
//! ACP Registry settings, ported from `packages/provider-acp-registry/src/settings.ts`.

use ortres_shared::js_text::js_trim;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::provider_core::custom_model_setting::deserialize_custom_models;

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

/// `AcpRegistrySettings`. A missing field takes its default; `null` is refused.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AcpRegistrySettings {
    #[serde(deserialize_with = "deserialize_source")]
    pub source: String,
    pub enabled: bool,
    #[serde(deserialize_with = "deserialize_trimmed")]
    pub agent_id: String,
    #[serde(deserialize_with = "deserialize_trimmed")]
    pub command_path: String,
    pub command_args: Vec<String>,
    #[serde(deserialize_with = "deserialize_trimmed")]
    pub auth_method_id: String,
    #[serde(deserialize_with = "deserialize_trimmed")]
    pub thinking: String,
    pub distribution: AcpRegistryDistributionPreference,
    #[serde(deserialize_with = "deserialize_custom_models")]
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

fn deserialize_source<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let source = String::deserialize(deserializer)?;
    if matches!(source.as_str(), "registry" | "local" | "m3-native") {
        Ok(source)
    } else {
        Err(serde::de::Error::custom(
            "source must be registry, local or m3-native",
        ))
    }
}

/// `TrimmedString`.
fn deserialize_trimmed<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    Ok(js_trim(&String::deserialize(deserializer)?).to_owned())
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
            "customModels": [" one ", {"slug": " m ", "name": " M "}],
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
        assert_eq!(
            settings.custom_models,
            vec![json!(" one "), json!({"slug": "m", "name": "M"})]
        );
    }

    #[test]
    fn rejects_values_outside_the_literals() {
        for invalid in [
            json!({"source": "bogus"}),
            json!({"distribution": "bogus"}),
            json!({"enabled": "yes"}),
            json!({"agentId": 5}),
            json!({"commandArgs": [1]}),
            json!({"customModels": [{"foo": 1}]}),
        ] {
            assert!(
                serde_json::from_value::<AcpRegistrySettings>(invalid.clone()).is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn rejects_null_for_every_field() {
        let defaults = serde_json::to_value(AcpRegistrySettings::default()).unwrap();
        for field in defaults.as_object().unwrap().keys() {
            let settings = json!({ field: null });
            assert!(
                serde_json::from_value::<AcpRegistrySettings>(settings).is_err(),
                "{field}"
            );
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

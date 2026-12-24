#![allow(dead_code)]

//! Port of `packages/provider-kiro/src/settings.ts`: the Kiro instance settings. The form
//! annotations are in `client.rs`, next to the client definition that carries them.

use ortres_shared::js_text::js_trim;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::provider_core::custom_model_setting::deserialize_custom_models;

fn default_binary_path() -> String {
    "kiro-cli".to_owned()
}

/// `makeBinaryPathSetting("kiro-cli")`: trimmed, and the default when blank.
fn deserialize_binary_path<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let value = String::deserialize(deserializer)?;
    let trimmed = js_trim(&value);
    Ok(if trimmed.is_empty() {
        default_binary_path()
    } else {
        trimmed.to_owned()
    })
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KiroSettings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(
        default = "default_binary_path",
        deserialize_with = "deserialize_binary_path"
    )]
    pub binary_path: String,
    /// `CustomModelSetting` values.
    #[serde(default, deserialize_with = "deserialize_custom_models")]
    pub custom_models: Vec<Value>,
}

impl Default for KiroSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            binary_path: default_binary_path(),
            custom_models: Vec::new(),
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn decode(value: Value) -> Result<KiroSettings, serde_json::Error> {
        serde_json::from_value(value)
    }

    #[test]
    fn decodes_the_defaults() {
        let settings = decode(json!({})).unwrap();
        assert_eq!(settings, KiroSettings::default());
        assert_eq!(
            serde_json::to_string(&settings).unwrap(),
            r#"{"enabled":false,"binaryPath":"kiro-cli","customModels":[]}"#
        );
    }

    #[test]
    fn trims_the_binary_path() {
        for (configured, decoded) in [("  /opt/x  ", "/opt/x"), (" \u{feff} ", "kiro-cli")] {
            let settings = decode(json!({ "enabled": true, "binaryPath": configured })).unwrap();
            assert!(settings.enabled);
            assert_eq!(settings.binary_path, decoded);
        }
    }

    #[test]
    fn takes_custom_models_as_slugs_or_objects() {
        let models = json!(["one", { "slug": "two", "name": "Two" }]);
        let settings = decode(json!({ "customModels": models })).unwrap();
        assert_eq!(json!(settings.custom_models), models);
        assert!(decode(json!({ "customModels": [1] })).is_err());
    }
}

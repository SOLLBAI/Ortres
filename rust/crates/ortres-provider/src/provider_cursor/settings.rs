#![allow(dead_code)]

//! Port of `packages/provider-cursor/src/settings.ts`: the Cursor instance settings. The form
//! annotations are in `client.rs`, next to the client definition that carries them.

use ortres_shared::js_text::js_trim;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::provider_core::custom_model_setting::deserialize_custom_models;

/// `Schema.optionalKey(TrimmedString)`: a present key must be a string, so `null` is refused.
fn deserialize_trimmed<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    let value = String::deserialize(deserializer)?;
    Ok(Some(js_trim(&value).to_owned()))
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorSettings {
    #[serde(default)]
    pub enabled: bool,
    /// Preserves V1 CLI fields when V2's SDK rewrites shared settings.
    #[serde(
        default,
        deserialize_with = "deserialize_trimmed",
        skip_serializing_if = "Option::is_none"
    )]
    pub binary_path: Option<String>,
    #[serde(
        default,
        deserialize_with = "deserialize_trimmed",
        skip_serializing_if = "Option::is_none"
    )]
    pub api_endpoint: Option<String>,
    /// `CustomModelSetting` values.
    #[serde(default, deserialize_with = "deserialize_custom_models")]
    pub custom_models: Vec<Value>,
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn decode(value: Value) -> Result<CursorSettings, serde_json::Error> {
        serde_json::from_value(value)
    }

    #[test]
    fn decodes_the_defaults_and_leaves_absent_keys_out() {
        let settings = decode(json!({})).unwrap();
        assert_eq!(settings, CursorSettings::default());
        assert_eq!(
            serde_json::to_string(&settings).unwrap(),
            r#"{"enabled":false,"customModels":[]}"#
        );
    }

    #[test]
    fn keeps_the_v1_fields_trimmed() {
        let settings = decode(json!({
            "enabled": true,
            "binaryPath": " /opt/cursor-agent ",
            "apiEndpoint": " ",
        }))
        .unwrap();
        assert_eq!(settings.binary_path.as_deref(), Some("/opt/cursor-agent"));
        assert_eq!(settings.api_endpoint.as_deref(), Some(""));
        assert!(decode(json!({ "apiEndpoint": null })).is_err());
    }

    #[test]
    fn takes_custom_models_as_slugs_or_objects() {
        let models = json!(["one", { "slug": "two", "name": "Two" }]);
        let settings = decode(json!({ "customModels": models })).unwrap();
        assert_eq!(json!(settings.custom_models), models);
        assert!(decode(json!({ "customModels": [1] })).is_err());
    }
}

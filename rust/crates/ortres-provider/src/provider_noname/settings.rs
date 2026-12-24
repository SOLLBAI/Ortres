#![allow(dead_code)]

//! Port of `packages/provider-noname/src/settings.ts`: the NoName instance settings. The form
//! annotations are in `client.rs`, next to the client definition that carries them.

use ortres_shared::js_text::js_trim;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::provider_core::custom_model_setting::deserialize_custom_models;

pub const NONAME_DEFAULT_SERVER_URL: &str = "http://127.0.0.1:8890";

fn deserialize_trimmed<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    String::deserialize(deserializer).map(|value| js_trim(&value).to_owned())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NoNameSettings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default, deserialize_with = "deserialize_trimmed")]
    pub server_url: String,
    /// `CustomModelSetting` values.
    #[serde(default, deserialize_with = "deserialize_custom_models")]
    pub custom_models: Vec<Value>,
}

impl Default for NoNameSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            server_url: String::new(),
            custom_models: Vec::new(),
        }
    }
}

/// `noNameServerUrl`.
pub fn no_name_server_url(settings: &NoNameSettings) -> String {
    let url = if settings.server_url.is_empty() {
        NONAME_DEFAULT_SERVER_URL
    } else {
        &settings.server_url
    };
    url.trim_end_matches('/').to_owned()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn decode(value: Value) -> Result<NoNameSettings, serde_json::Error> {
        serde_json::from_value(value)
    }

    #[test]
    fn decodes_the_defaults() {
        let settings = decode(json!({})).unwrap();
        assert_eq!(settings, NoNameSettings::default());
        assert_eq!(
            serde_json::to_string(&settings).unwrap(),
            r#"{"enabled":false,"serverUrl":"","customModels":[]}"#
        );
    }

    #[test]
    fn trims_the_server_url() {
        for (configured, decoded) in [("  /opt/x  ", "/opt/x"), (" \u{feff} ", "")] {
            let settings = decode(json!({ "enabled": true, "serverUrl": configured })).unwrap();
            assert!(settings.enabled);
            assert_eq!(settings.server_url, decoded);
        }
    }

    #[test]
    fn takes_custom_models_as_slugs_or_objects() {
        let models = json!(["one", { "slug": "two", "name": "Two" }]);
        let settings = decode(json!({ "customModels": models })).unwrap();
        assert_eq!(json!(settings.custom_models), models);
        assert!(decode(json!({ "customModels": [1] })).is_err());
    }

    #[test]
    fn reads_the_server_url_without_trailing_slashes() {
        for (configured, url) in [
            ("", NONAME_DEFAULT_SERVER_URL),
            ("http://10.0.0.2:9000//", "http://10.0.0.2:9000"),
            ("http://10.0.0.2:9000/api", "http://10.0.0.2:9000/api"),
        ] {
            let settings = decode(json!({ "serverUrl": configured })).unwrap();
            assert_eq!(no_name_server_url(&settings), url);
        }
    }
}

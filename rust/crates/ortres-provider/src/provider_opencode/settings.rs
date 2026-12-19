#![allow(dead_code)]

//! Port of `packages/provider-opencode/src/settings.ts`.
//! Shared with the client settings form; keep schema code browser-safe.

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\u{9}'..='\u{d}'
            | '\u{20}'
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_space)
}

fn default_binary_path() -> String {
    "opencode".to_owned()
}

fn deserialize_binary_path<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    let trimmed = js_trim(&value);
    Ok(if trimmed.is_empty() {
        default_binary_path()
    } else {
        trimmed.to_owned()
    })
}

fn deserialize_server_url<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    Ok(js_trim(&value).to_owned())
}

fn default_enabled() -> bool {
    false
}

fn default_server_password() -> Value {
    Value::String(String::new())
}

fn deserialize_server_password<'de, D>(deserializer: D) -> Result<Value, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    match value {
        Value::String(text) => Ok(Value::String(js_trim(&text).to_owned())),
        Value::Object(_) => Ok(value),
        _ => Err(serde::de::Error::custom(
            "serverPassword must be a string or a secret reference",
        )),
    }
}

fn default_custom_models() -> Vec<Value> {
    Vec::new()
}

/// `OpenCodeSettings`: `enabled` defaults false, `binaryPath` defaults `"opencode"`
/// (trimmed; blank falls back to `"opencode"`), `serverUrl` defaults `""` (trimmed),
/// `serverPassword` defaults `""` (trimmed literal or secret reference object),
/// `customModels` defaults `[]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenCodeSettings {
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(
        default = "default_binary_path",
        deserialize_with = "deserialize_binary_path"
    )]
    pub binary_path: String,
    #[serde(default, deserialize_with = "deserialize_server_url")]
    pub server_url: String,
    #[serde(
        default = "default_server_password",
        deserialize_with = "deserialize_server_password"
    )]
    pub server_password: Value,
    #[serde(default = "default_custom_models")]
    pub custom_models: Vec<Value>,
}

impl Default for OpenCodeSettings {
    fn default() -> Self {
        Self {
            enabled: default_enabled(),
            binary_path: default_binary_path(),
            server_url: String::new(),
            server_password: default_server_password(),
            custom_models: default_custom_models(),
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn fills_the_decoding_defaults_for_an_empty_object() {
        let settings: OpenCodeSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(settings, OpenCodeSettings::default());
        assert!(!settings.enabled);
        assert_eq!(settings.binary_path, "opencode");
        assert_eq!(settings.server_url, "");
        assert_eq!(settings.server_password, json!(""));
        assert!(settings.custom_models.is_empty());
        assert_eq!(
            serde_json::to_string(&settings).unwrap(),
            r#"{"enabled":false,"binaryPath":"opencode","serverUrl":"","serverPassword":"","customModels":[]}"#
        );
    }

    #[test]
    fn trims_binary_path_and_server_url_with_the_opencode_fallback() {
        let settings: OpenCodeSettings = serde_json::from_str(
            r#"{"enabled":true,"binaryPath":"  /opt/opencode  ","serverUrl":"  http://127.0.0.1:4096  ","serverPassword":" secret ","customModels":["m1",{"slug":"m2","name":"M2"}]}"#,
        )
        .unwrap();
        assert!(settings.enabled);
        assert_eq!(settings.binary_path, "/opt/opencode");
        assert_eq!(settings.server_url, "http://127.0.0.1:4096");
        assert_eq!(settings.server_password, json!("secret"));
        assert_eq!(
            settings.custom_models,
            vec![json!("m1"), json!({"slug": "m2", "name": "M2"})]
        );

        let blank: OpenCodeSettings =
            serde_json::from_str(r#"{"binaryPath":"   ","serverUrl":" \t "}"#).unwrap();
        assert_eq!(blank.binary_path, "opencode");
        assert_eq!(blank.server_url, "");
    }

    #[test]
    fn keeps_a_secret_reference_for_the_password() {
        let settings: OpenCodeSettings = serde_json::from_str(
            r#"{"serverPassword":{"provider":"keychain","key":"opencode-token"}}"#,
        )
        .unwrap();
        assert_eq!(
            settings.server_password,
            json!({"provider": "keychain", "key": "opencode-token"})
        );
    }

    #[test]
    fn rejects_non_string_binary_paths_server_urls_and_passwords() {
        assert!(serde_json::from_str::<OpenCodeSettings>(r#"{"binaryPath":5}"#).is_err());
        assert!(serde_json::from_str::<OpenCodeSettings>(r#"{"serverUrl":true}"#).is_err());
        assert!(serde_json::from_str::<OpenCodeSettings>(r#"{"serverPassword":7}"#).is_err());
        assert!(serde_json::from_str::<OpenCodeSettings>(r#"{"enabled":"yes"}"#).is_err());
    }
}

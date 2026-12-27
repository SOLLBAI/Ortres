#![allow(dead_code)]

//! Port of `packages/provider-opencode/src/settings.ts`.
//! Shared with the client settings form; keep schema code browser-safe.

use ortres_shared::js_text::js_trim;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};

use crate::provider_core::custom_model_setting::deserialize_custom_models;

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
        _ => secret_reference(&value).ok_or_else(|| {
            serde::de::Error::custom("serverPassword must be a string or a secret reference")
        }),
    }
}

/// `SecretReference` of `packages/contracts/src/secretReference.ts`.
fn secret_reference(value: &Value) -> Option<Value> {
    let text = |key: &str, max: usize| {
        let text = js_trim(value.get(key)?.as_str()?);
        (!text.is_empty() && text.encode_utf16().count() <= max).then_some(text)
    };
    let provider = text("provider", 64)?;
    let reference = text("reference", 1024)?;
    let slug = provider
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'));
    (slug && !provider.starts_with(['_', '-']) && !reference.contains(['\r', '\n']))
        .then(|| json!({ "provider": provider, "reference": reference }))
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
    #[serde(default, deserialize_with = "deserialize_custom_models")]
    pub custom_models: Vec<Value>,
}

impl Default for OpenCodeSettings {
    fn default() -> Self {
        Self {
            enabled: default_enabled(),
            binary_path: default_binary_path(),
            server_url: String::new(),
            server_password: default_server_password(),
            custom_models: Vec::new(),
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

    fn password(value: Value) -> Option<Value> {
        let settings =
            serde_json::from_value::<OpenCodeSettings>(json!({ "serverPassword": value }));
        settings.ok().map(|settings| settings.server_password)
    }

    #[test]
    fn keeps_a_secret_reference_for_the_password() {
        assert_eq!(
            password(json!({ "provider": " keychain ", "reference": " opencode ", "extra": 1 })),
            Some(json!({ "provider": "keychain", "reference": "opencode" }))
        );
        let longest = json!({ "provider": "p".repeat(64), "reference": "\u{e9}".repeat(1024) });
        assert_eq!(password(longest.clone()), Some(longest));
    }

    #[test]
    fn rejects_a_password_that_is_no_secret_reference() {
        for refused in [
            json!({ "foo": 1 }),
            json!({ "provider": "keychain" }),
            json!({ "provider": " ", "reference": "r" }),
            json!({ "provider": "a b", "reference": "r" }),
            json!({ "provider": "-a", "reference": "r" }),
            json!({ "provider": "p".repeat(65), "reference": "r" }),
            json!({ "provider": "p", "reference": "a\nb" }),
            json!({ "provider": "p", "reference": "r".repeat(1025) }),
            Value::Null,
        ] {
            assert_eq!(password(refused.clone()), None, "{refused}");
        }
    }

    #[test]
    fn decodes_custom_models_as_the_contract_does() {
        let models = |models: Value| {
            let settings =
                serde_json::from_value::<OpenCodeSettings>(json!({ "customModels": models }));
            settings.ok().map(|settings| settings.custom_models)
        };
        assert_eq!(models(json!([1])), None);
        assert_eq!(models(json!([{ "slug": " " }])), None);
        assert_eq!(
            models(json!([{ "slug": " m " }])),
            Some(vec![json!({ "slug": "m" })])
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

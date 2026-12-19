//! `packages/provider-omp/src/settings.ts`: the Oh My Pi provider settings schema.

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

fn default_enabled() -> bool {
    false
}

fn default_binary_path() -> String {
    "omp".to_owned()
}

fn default_tool_profile() -> String {
    "auto".to_owned()
}

fn deserialize_binary_path<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    let trimmed = value.trim();
    if trimmed.is_empty() {
        Ok(default_binary_path())
    } else {
        Ok(trimmed.to_owned())
    }
}

fn deserialize_trimmed_string<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(String::deserialize(deserializer)?.trim().to_owned())
}

fn deserialize_tool_profile<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    match value.as_str() {
        "auto" | "full" | "lean" => Ok(value),
        _ => Err(serde::de::Error::custom(value)),
    }
}

fn deserialize_custom_models<'de, D>(deserializer: D) -> Result<Vec<Value>, D::Error>
where
    D: Deserializer<'de>,
{
    let models = Vec::<Value>::deserialize(deserializer)?;
    for model in &models {
        if !(model.is_string() || model.is_object()) {
            return Err(serde::de::Error::custom(model.to_string()));
        }
    }
    Ok(models)
}

/// `OmpSettings`: `enabled`, `binaryPath` (defaults to `"omp"`), `launchArgs`, `toolProfile`
/// (`"auto"` / `"full"` / `"lean"`, default `"auto"`) and `customModels`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OmpSettings {
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(
        default = "default_binary_path",
        deserialize_with = "deserialize_binary_path"
    )]
    pub binary_path: String,
    #[serde(default, deserialize_with = "deserialize_trimmed_string")]
    pub launch_args: String,
    #[serde(
        default = "default_tool_profile",
        deserialize_with = "deserialize_tool_profile"
    )]
    pub tool_profile: String,
    #[serde(default, deserialize_with = "deserialize_custom_models")]
    pub custom_models: Vec<Value>,
}

impl Default for OmpSettings {
    fn default() -> Self {
        Self {
            enabled: default_enabled(),
            binary_path: default_binary_path(),
            launch_args: String::new(),
            tool_profile: default_tool_profile(),
            custom_models: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    #[test]
    fn decodes_defaults_when_fields_are_missing() -> Result<(), Box<dyn std::error::Error>> {
        let settings: OmpSettings = serde_json::from_value(json!({}))?;
        assert_eq!(settings, OmpSettings::default());
        assert_eq!(settings.enabled, false);
        assert_eq!(settings.binary_path, "omp");
        assert_eq!(settings.launch_args, "");
        assert_eq!(settings.tool_profile, "auto");
        assert_eq!(settings.custom_models, Vec::<Value>::new());
        assert_eq!(
            serde_json::to_string(&settings)?,
            r#"{"enabled":false,"binaryPath":"omp","launchArgs":"","toolProfile":"auto","customModels":[]}"#
        );
        Ok(())
    }

    #[test]
    fn decodes_and_trims_all_fields() -> Result<(), Box<dyn std::error::Error>> {
        let settings: OmpSettings = serde_json::from_value(json!({
            "enabled": true,
            "binaryPath": "  /usr/local/bin/omp  ",
            "launchArgs": "  --mode rpc --verbose  ",
            "toolProfile": "lean",
            "customModels": ["local-model", {"slug": "custom-model"}]
        }))?;
        assert_eq!(settings.enabled, true);
        assert_eq!(settings.binary_path, "/usr/local/bin/omp");
        assert_eq!(settings.launch_args, "--mode rpc --verbose");
        assert_eq!(settings.tool_profile, "lean");
        assert_eq!(
            settings.custom_models,
            vec![json!("local-model"), json!({"slug": "custom-model"})]
        );
        Ok(())
    }

    #[test]
    fn empty_binary_path_falls_back_and_empty_launch_args_stay_empty()
    -> Result<(), Box<dyn std::error::Error>> {
        let settings: OmpSettings = serde_json::from_value(json!({
            "binaryPath": "   ",
            "launchArgs": "   "
        }))?;
        assert_eq!(settings.binary_path, "omp");
        assert_eq!(settings.launch_args, "");
        Ok(())
    }

    #[test]
    fn accepts_only_the_tool_profile_literals() -> Result<(), Box<dyn std::error::Error>> {
        for profile in ["auto", "full", "lean"] {
            let settings: OmpSettings = serde_json::from_value(json!({"toolProfile": profile}))?;
            assert_eq!(settings.tool_profile, profile);
        }
        assert!(serde_json::from_value::<OmpSettings>(json!({"toolProfile": "fast"})).is_err());
        assert!(serde_json::from_value::<OmpSettings>(json!({"toolProfile": "Auto"})).is_err());
        Ok(())
    }

    #[test]
    fn rejects_custom_model_entries_that_are_not_strings_or_objects() {
        assert!(serde_json::from_value::<OmpSettings>(json!({"customModels": [42]})).is_err());
        assert!(
            serde_json::from_value::<OmpSettings>(json!({"customModels": "not-an-array"})).is_err()
        );
    }
}

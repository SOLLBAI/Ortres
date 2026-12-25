#![allow(dead_code)]

//! Ported from `packages/provider-pi/src/settings.ts`.
//! Shared with the client settings form; keep schema code browser-safe.

use ortres_shared::js_text::js_trim;
use serde::{Deserialize, Deserializer, Serialize};

use crate::provider_core::custom_model_setting;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomModelEntry {
    pub slug: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum CustomModelSetting {
    Slug(String),
    Entry(CustomModelEntry),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ToolProfile {
    #[default]
    Auto,
    Full,
    Lean,
}

fn default_enabled() -> bool {
    false
}

fn default_binary_path() -> String {
    "pi".to_string()
}

fn default_launch_args() -> String {
    String::new()
}

fn default_tool_profile() -> ToolProfile {
    ToolProfile::Auto
}

fn default_custom_models() -> Vec<CustomModelSetting> {
    Vec::new()
}

/// `TrimmedString`.
fn deserialize_trimmed<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    Ok(js_trim(&String::deserialize(deserializer)?).to_owned())
}

/// `makeBinaryPathSetting("pi")`: trimmed, and the default when blank.
fn deserialize_binary_path<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let value = deserialize_trimmed(deserializer)?;
    Ok(if value.is_empty() {
        default_binary_path()
    } else {
        value
    })
}

/// `Schema.Array(CustomModelSetting)`: an entry's slug and name are trimmed, a bare slug is not.
fn deserialize_custom_models<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<CustomModelSetting>, D::Error> {
    custom_model_setting::deserialize_custom_models(deserializer)?
        .into_iter()
        .map(|model| {
            let mut model = serde_json::from_value(model).map_err(serde::de::Error::custom)?;
            if let CustomModelSetting::Entry(entry) = &mut model {
                entry.slug = js_trim(&entry.slug).to_owned();
                entry.name = entry.name.as_deref().map(|name| js_trim(name).to_owned());
            }
            Ok(model)
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PiSettings {
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(
        rename = "binaryPath",
        default = "default_binary_path",
        deserialize_with = "deserialize_binary_path"
    )]
    pub binary_path: String,
    #[serde(
        rename = "launchArgs",
        default = "default_launch_args",
        deserialize_with = "deserialize_trimmed"
    )]
    pub launch_args: String,
    #[serde(rename = "toolProfile", default = "default_tool_profile")]
    pub tool_profile: ToolProfile,
    #[serde(
        rename = "customModels",
        default = "default_custom_models",
        deserialize_with = "deserialize_custom_models"
    )]
    pub custom_models: Vec<CustomModelSetting>,
}

impl Default for PiSettings {
    fn default() -> Self {
        Self {
            enabled: default_enabled(),
            binary_path: default_binary_path(),
            launch_args: default_launch_args(),
            tool_profile: default_tool_profile(),
            custom_models: default_custom_models(),
        }
    }
}

// Form metadata kept byte for byte from TS

pub const BINARY_PATH_TITLE: &str = "Binary path";
pub const BINARY_PATH_DESCRIPTION: &str = "Path to the Pi coding agent binary.";
pub const BINARY_PATH_PLACEHOLDER: &str = "pi";
pub const BINARY_PATH_CLEAR_WHEN_EMPTY: &str = "omit";
pub const BINARY_PATH_FALLBACK: &str = "pi";

pub const LAUNCH_ARGS_TITLE: &str = "Launch arguments";
pub const LAUNCH_ARGS_DESCRIPTION: &str =
    "Additional CLI arguments passed to pi --mode rpc on session start.";
pub const LAUNCH_ARGS_CLEAR_WHEN_EMPTY: &str = "omit";

pub const TOOL_PROFILE_TITLE: &str = "T3 tools";
pub const TOOL_PROFILE_DESCRIPTION: &str = "Lean offers only orchestration, thread, project and worktree tools, which leaves more context for local models.";
pub const TOOL_PROFILE_CONTROL: &str = "select";
pub const TOOL_PROFILE_AUTO_LABEL: &str = "Automatic";
pub const TOOL_PROFILE_FULL_LABEL: &str = "Full";
pub const TOOL_PROFILE_LEAN_LABEL: &str = "Lean";

pub const ORDER: &[&str] = &["binaryPath", "launchArgs", "toolProfile"];

pub const ENABLED_HIDDEN: bool = true;
pub const CUSTOM_MODELS_HIDDEN: bool = true;

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    #[test]
    fn defaults_match_ts() {
        let settings = PiSettings::default();
        assert_eq!(settings.enabled, false);
        assert_eq!(settings.binary_path, "pi");
        assert_eq!(settings.launch_args, "");
        assert_eq!(settings.tool_profile, ToolProfile::Auto);
        assert_eq!(settings.custom_models.len(), 0);
    }

    #[test]
    fn binary_path_fallback_is_pi() {
        assert_eq!(BINARY_PATH_FALLBACK, "pi");
        assert_eq!(BINARY_PATH_PLACEHOLDER, "pi");
        assert_eq!(default_binary_path(), "pi");
    }

    #[test]
    fn titles_and_descriptions_preserved() {
        assert_eq!(BINARY_PATH_TITLE, "Binary path");
        assert_eq!(
            BINARY_PATH_DESCRIPTION,
            "Path to the Pi coding agent binary."
        );
        assert_eq!(LAUNCH_ARGS_TITLE, "Launch arguments");
        assert_eq!(
            LAUNCH_ARGS_DESCRIPTION,
            "Additional CLI arguments passed to pi --mode rpc on session start."
        );
        assert_eq!(TOOL_PROFILE_TITLE, "T3 tools");
        assert_eq!(
            TOOL_PROFILE_DESCRIPTION,
            "Lean offers only orchestration, thread, project and worktree tools, which leaves more context for local models."
        );
    }

    #[test]
    fn tool_profile_options_and_labels() {
        assert_eq!(TOOL_PROFILE_AUTO_LABEL, "Automatic");
        assert_eq!(TOOL_PROFILE_FULL_LABEL, "Full");
        assert_eq!(TOOL_PROFILE_LEAN_LABEL, "Lean");
        assert_eq!(TOOL_PROFILE_CONTROL, "select");
        assert_eq!(ToolProfile::default(), ToolProfile::Auto);
    }

    #[test]
    fn order_preserved() {
        assert_eq!(ORDER, &["binaryPath", "launchArgs", "toolProfile"]);
    }

    #[test]
    fn hidden_flags() {
        assert_eq!(ENABLED_HIDDEN, true);
        assert_eq!(CUSTOM_MODELS_HIDDEN, true);
    }

    #[test]
    fn clear_when_empty_omit() {
        assert_eq!(BINARY_PATH_CLEAR_WHEN_EMPTY, "omit");
        assert_eq!(LAUNCH_ARGS_CLEAR_WHEN_EMPTY, "omit");
    }

    #[test]
    fn serde_roundtrip_with_trimmed_defaults() {
        let json = json!({});
        let decoded: PiSettings = serde_json::from_value(json).unwrap();
        assert_eq!(decoded, PiSettings::default());

        let json2 = json!({
            "enabled": true,
            "binaryPath": "  pi  ",
            "launchArgs": "  --verbose  ",
            "toolProfile": "lean",
            "customModels": [" model-a ", {"slug": " model-b ", "name": " Model B "}]
        });
        let decoded2: PiSettings = serde_json::from_value(json2).unwrap();
        assert_eq!(decoded2.enabled, true);
        assert_eq!(decoded2.tool_profile, ToolProfile::Lean);
        assert_eq!(decoded2.binary_path, "pi");
        assert_eq!(decoded2.launch_args, "--verbose");
        assert_eq!(
            json!(decoded2.custom_models),
            json!([" model-a ", {"slug": "model-b", "name": "Model B"}])
        );

        let blank: PiSettings = serde_json::from_value(json!({ "binaryPath": " " })).unwrap();
        assert_eq!(blank.binary_path, "pi");
        for invalid in [
            json!({ "customModels": [{ "name": "Model B" }] }),
            json!({ "customModels": [{ "slug": " " }] }),
            json!({ "customModels": [1] }),
            json!({ "toolProfile": "fast" }),
        ] {
            assert!(serde_json::from_value::<PiSettings>(invalid).is_err());
        }
    }

    #[test]
    fn custom_model_setting_variants() {
        let slug = CustomModelSetting::Slug("my-model".to_string());
        let entry = CustomModelSetting::Entry(CustomModelEntry {
            slug: "my-model-2".to_string(),
            name: Some("My Model 2".to_string()),
            capabilities: None,
        });
        let json_slug = serde_json::to_value(&slug).unwrap();
        let json_entry = serde_json::to_value(&entry).unwrap();
        assert_eq!(json_slug, json!("my-model"));
        assert_eq!(json_entry["slug"], "my-model-2");
    }
}

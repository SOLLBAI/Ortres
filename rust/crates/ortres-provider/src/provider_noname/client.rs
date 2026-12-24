#![allow(dead_code)]

//! Port of `packages/provider-noname/src/client.ts`: NoName's settings form, label and glyph.
//!
//! `settingsSchema` is the schema of `settings.rs` as JSON field descriptors, the form
//! `ProviderSettingsSchema` holds in Rust; its `order` is in `extra`.

use std::collections::HashMap;

use serde_json::json;

use crate::provider_core::client::{
    ProviderClientDefinition, ProviderIcon, ProviderIconPath, ProviderIconPathFill,
    ProviderSettingsSchema, define_provider_client,
};

const TILE: &str = "M5 0H19A5 5 0 0 1 24 5V19A5 5 0 0 1 19 24H5A5 5 0 0 1 0 19V5A5 5 0 0 1 5 0Z";
const LETTER: &str = "M6.5 18V6H9L15 14.2V6H17.5V18H15L9 9.8V18Z";

fn fill(light: &str, dark: &str) -> ProviderIconPathFill {
    ProviderIconPathFill {
        light: light.to_owned(),
        dark: dark.to_owned(),
    }
}

fn noname_settings_schema() -> ProviderSettingsSchema {
    let hidden = json!({ "hidden": true });
    ProviderSettingsSchema {
        fields: HashMap::from([
            (
                "enabled".to_owned(),
                json!({ "type": "boolean", "default": false, "providerSettingsForm": hidden }),
            ),
            (
                "serverUrl".to_owned(),
                json!({
                    "type": "string",
                    "default": "",
                    "title": "Server URL",
                    "description": "Where NoName runs, as seen from this machine. Blank uses port 8890 here.",
                    "providerSettingsForm": { "placeholder": "http://127.0.0.1:8890", "clearWhenEmpty": "omit" },
                }),
            ),
            (
                "customModels".to_owned(),
                json!({ "type": "array", "default": [], "providerSettingsForm": hidden }),
            ),
        ]),
        extra: HashMap::from([(
            "providerSettingsFormSchema".to_owned(),
            json!({ "order": ["serverUrl"] }),
        )]),
    }
}

/// `noNameClient`.
pub fn no_name_client() -> ProviderClientDefinition {
    define_provider_client(ProviderClientDefinition {
        driver_kind: "noname".to_owned(),
        label: "NoName".to_owned(),
        icon: Some(ProviderIcon {
            view_box: "0 0 24 24".to_owned(),
            fill: fill("#1F6F5C", "#3FB58F"),
            paths: vec![
                // The letter is a hole in the tile, so a monochrome icon still shows it.
                ProviderIconPath {
                    d: format!("{TILE}{LETTER}"),
                    fill_rule: Some("evenodd".to_owned()),
                    fill: None,
                    gradient: None,
                },
            ],
        }),
        model_families: None,
        settings_schema: noname_settings_schema(),
        environment_fields: None,
        has_default_instance: None,
        badge_label: None,
        featured: Some(false),
        acp_registry_agent_ids: None,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::Value;

    use super::*;

    #[test]
    fn defines_the_noname_client() {
        let client = serde_json::to_value(no_name_client()).unwrap();
        assert_eq!(client["driverKind"], "noname");
        assert_eq!(client["label"], "NoName");
        assert_eq!(client["featured"], false);
        assert_eq!(client["icon"]["viewBox"], "0 0 24 24");
        assert_eq!(
            client["icon"]["fill"],
            json!({ "light": "#1F6F5C", "dark": "#3FB58F" })
        );
        for absent in ["modelFamilies", "hasDefaultInstance", "acpRegistryAgentIds"] {
            assert_eq!(client.get(absent), None);
        }
        assert_eq!(client.get("badgeLabel"), None);
        assert_eq!(client.get("environmentFields"), None);
        assert_eq!(
            client["icon"]["paths"],
            json!([{ "d": format!("{TILE}{LETTER}"), "fillRule": "evenodd" }])
        );
    }

    #[test]
    fn shows_only_the_server_url_in_the_form() {
        let schema = no_name_client().settings_schema;
        let hidden = |field: &str| schema.fields[field]["providerSettingsForm"]["hidden"].clone();
        assert_eq!(
            [
                hidden("enabled"),
                hidden("serverUrl"),
                hidden("customModels")
            ],
            [json!(true), Value::Null, json!(true)]
        );
        assert_eq!(
            schema.extra["providerSettingsFormSchema"]["order"],
            json!(["serverUrl"])
        );
        let defaults =
            serde_json::to_value(super::super::settings::NoNameSettings::default()).unwrap();
        for (name, field) in &schema.fields {
            assert_eq!(field["default"], defaults[name.as_str()], "{name}");
        }
    }
}

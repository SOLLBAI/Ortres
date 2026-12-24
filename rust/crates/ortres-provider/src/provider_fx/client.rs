#![allow(dead_code)]

//! Port of `packages/provider-fx/src/client.ts`: fx's settings form, label and glyph.
//!
//! `settingsSchema` is the schema of `settings.rs` as JSON field descriptors, the form
//! `ProviderSettingsSchema` holds in Rust; its `order` is in `extra`.

use std::collections::HashMap;

use serde_json::json;

use crate::provider_core::client::{
    ProviderClientDefinition, ProviderIcon, ProviderIconPath, ProviderIconPathFill,
    ProviderSettingsSchema, define_provider_client,
};

const MARK: &str = "M237.89 0C243.18 0 249.38 1.42 253.03 3.07L255.09 4.01L250.08 18.63L247.68 17.75C244.9 16.72 241.94 15.8 238.49 15.8C234.98 15.8 232.79 16.56 231.08 18.32C229.23 20.23 227.63 23.64 226.23 29.76L226.23 29.76L226.23 29.76L225.14 34.85H241.67L260.43 34.95L260.69 34.95L260.84 35.17L278.85 61.63L296.74 34.95H320.87L291.68 76.74L322.1 119.75H299.33L299.18 119.55L241.14 40.48L239.35 49.4H222.07L205.69 127.21C203.93 135.71 201.19 142.84 196.78 147.87C192.27 153.01 186.2 155.75 178.34 155.75C174.18 155.75 170.75 155.11 167.91 154.11L166.24 153.52V137.18L166.9 137.4L169.53 138.28C172.18 139.16 174.41 139.8 177.14 139.8C178.53 139.8 179.7 139.53 180.73 138.98C181.76 138.43 182.68 137.6 183.52 136.44C185.3 133.99 186.72 130.13 187.9 124.67L203.76 49.4H189.87L191.76 39.44L192.04 39.35L206.82 34.47L208.15 28.64C210.52 18.21 213.77 10.94 218.71 6.32C223.74 1.61 230.13 0 237.89 0ZM273.99 99.08L260.07 120.25H234.54L261 82.02L273.99 99.08Z";

fn fill(light: &str, dark: &str) -> ProviderIconPathFill {
    ProviderIconPathFill {
        light: light.to_owned(),
        dark: dark.to_owned(),
    }
}

fn fx_settings_schema() -> ProviderSettingsSchema {
    let hidden = json!({ "hidden": true });
    ProviderSettingsSchema {
        fields: HashMap::from([
            (
                "enabled".to_owned(),
                json!({ "type": "boolean", "default": false, "providerSettingsForm": hidden }),
            ),
            (
                "binaryPath".to_owned(),
                json!({
                    "type": "string",
                    "default": "fx",
                    "title": "Binary path",
                    "description": "Path to the fx binary. All fx instances on this machine share its fx login.",
                    "providerSettingsForm": { "placeholder": "fx", "clearWhenEmpty": "omit" },
                }),
            ),
            (
                "customModels".to_owned(),
                json!({ "type": "array", "default": [], "providerSettingsForm": hidden }),
            ),
        ]),
        extra: HashMap::from([(
            "providerSettingsFormSchema".to_owned(),
            json!({ "order": ["binaryPath"] }),
        )]),
    }
}

/// `fxClient`.
pub fn fx_client() -> ProviderClientDefinition {
    define_provider_client(ProviderClientDefinition {
        driver_kind: "fx".to_owned(),
        label: "fx".to_owned(),
        icon: Some(ProviderIcon {
            view_box: "166.241 0 155.861 156".to_owned(),
            fill: fill("#0F0F0F", "#F5F5F5"),
            paths: vec![ProviderIconPath {
                d: MARK.to_owned(),
                fill_rule: None,
                fill: None,
                gradient: None,
            }],
        }),
        model_families: None,
        settings_schema: fx_settings_schema(),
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
    fn defines_the_fx_client() {
        let client = serde_json::to_value(fx_client()).unwrap();
        assert_eq!(client["driverKind"], "fx");
        assert_eq!(client["label"], "fx");
        assert_eq!(client["featured"], false);
        assert_eq!(client["icon"]["viewBox"], "166.241 0 155.861 156");
        assert_eq!(
            client["icon"]["fill"],
            json!({ "light": "#0F0F0F", "dark": "#F5F5F5" })
        );
        for absent in ["modelFamilies", "hasDefaultInstance", "acpRegistryAgentIds"] {
            assert_eq!(client.get(absent), None);
        }
        assert_eq!(client.get("badgeLabel"), None);
        assert_eq!(client.get("environmentFields"), None);
        assert_eq!(client["icon"]["paths"], json!([{ "d": MARK }]));
    }

    #[test]
    fn shows_only_the_binary_path_in_the_form() {
        let schema = fx_client().settings_schema;
        let hidden = |field: &str| schema.fields[field]["providerSettingsForm"]["hidden"].clone();
        assert_eq!(
            [
                hidden("enabled"),
                hidden("binaryPath"),
                hidden("customModels")
            ],
            [json!(true), Value::Null, json!(true)]
        );
        assert_eq!(
            schema.extra["providerSettingsFormSchema"]["order"],
            json!(["binaryPath"])
        );
        let defaults = serde_json::to_value(super::super::settings::FxSettings::default()).unwrap();
        for (name, field) in &schema.fields {
            assert_eq!(field["default"], defaults[name.as_str()], "{name}");
        }
    }
}

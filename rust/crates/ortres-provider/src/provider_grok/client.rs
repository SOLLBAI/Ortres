#![allow(dead_code)]

//! Port of `packages/provider-grok/src/client.ts`: Grok's settings form, label and glyph.
//!
//! `settingsSchema` is the schema of `settings.rs` as JSON field descriptors, the form
//! `ProviderSettingsSchema` holds in Rust; its `order` is in `extra`.

use std::collections::HashMap;

use serde_json::json;

use crate::provider_core::client::{
    ProviderClientDefinition, ProviderIcon, ProviderIconPath, ProviderIconPathFill,
    ProviderSettingsSchema, define_provider_client,
};

const RIGHT: &str = "M9.26905 15.284L17.2479 9.36086C17.6391 9.07047 18.1981 9.18374 18.3845 9.63478C19.3655 12.0135 18.9272 14.8721 16.9755 16.8349C15.0238 18.7976 12.3082 19.228 9.8261 18.2477L7.1146 19.5102C11.0037 22.1834 15.7263 21.5223 18.6774 18.5525C21.0182 16.1985 21.7432 12.9897 21.0653 10.0961L21.0714 10.1023C20.0884 5.85143 21.3131 4.15233 23.8218 0.677913C23.8812 0.595532 23.9406 0.513151 24 0.428711L20.6987 3.74866V3.73836L9.267 15.2861";
const LEFT: &str = "M7.62249 16.7237C4.83113 14.0422 5.3124 9.89222 7.69417 7.49905C9.45541 5.72786 12.341 5.00497 14.86 6.06768L17.5653 4.81138C17.0779 4.45714 16.4533 4.07613 15.7365 3.80839C12.4966 2.46764 8.6178 3.13492 5.98413 5.78141C3.45081 8.32904 2.65415 12.2463 4.02219 15.5889C5.04412 18.0871 3.36889 19.8541 1.68137 21.6377C1.08337 22.2699 0.483318 22.9022 0 23.5716L7.62045 16.7257";

fn fill(light: &str, dark: &str) -> ProviderIconPathFill {
    ProviderIconPathFill {
        light: light.to_owned(),
        dark: dark.to_owned(),
    }
}

fn grok_settings_schema() -> ProviderSettingsSchema {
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
                    "default": "grok",
                    "title": "Binary path",
                    "description": "Path to the Grok CLI binary.",
                    "providerSettingsForm": { "placeholder": "grok", "clearWhenEmpty": "omit" },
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

/// `grokClient`.
pub fn grok_client() -> ProviderClientDefinition {
    define_provider_client(ProviderClientDefinition {
        driver_kind: "grok".to_owned(),
        label: "Grok".to_owned(),
        icon: Some(ProviderIcon {
            view_box: "0 0 24 24".to_owned(),
            fill: fill("#0F0F0F", "#F5F5F5"),
            paths: [RIGHT, LEFT]
                .map(|d| ProviderIconPath {
                    d: d.to_owned(),
                    fill_rule: None,
                    fill: None,
                    gradient: None,
                })
                .to_vec(),
        }),
        model_families: Some(vec!["Grok ".to_owned()]),
        settings_schema: grok_settings_schema(),
        environment_fields: None,
        has_default_instance: None,
        badge_label: None,
        featured: None,
        acp_registry_agent_ids: Some(vec!["grok-build".to_owned()]),
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::Value;

    use super::*;

    #[test]
    fn defines_the_grok_client() {
        let client = serde_json::to_value(grok_client()).unwrap();
        assert_eq!(client["driverKind"], "grok");
        assert_eq!(client["label"], "Grok");
        assert_eq!(client["modelFamilies"], json!(["Grok "]));
        assert_eq!(client["acpRegistryAgentIds"], json!(["grok-build"]));
        assert_eq!(
            client["icon"],
            json!({
                "viewBox": "0 0 24 24",
                "fill": { "light": "#0F0F0F", "dark": "#F5F5F5" },
                "paths": [{ "d": RIGHT }, { "d": LEFT }],
            })
        );
        for absent in [
            "featured",
            "hasDefaultInstance",
            "badgeLabel",
            "environmentFields",
        ] {
            assert_eq!(client.get(absent), None, "{absent}");
        }
    }

    #[test]
    fn shows_only_the_binary_path_in_the_form() {
        let schema = grok_client().settings_schema;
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
        let defaults =
            serde_json::to_value(super::super::settings::GrokSettings::default()).unwrap();
        for (name, field) in &schema.fields {
            assert_eq!(field["default"], defaults[name.as_str()], "{name}");
        }
    }
}

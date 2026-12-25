//! Port of `packages/provider-opencode/src/client.ts`: OpenCode's settings form, label and glyph.
//!
//! `settingsSchema` is the schema of `settings.rs` as JSON field descriptors, the form
//! `ProviderSettingsSchema` holds in Rust; its `order` is in `extra`.
// Nothing reads the definition until the client registry is built in Rust.
#![allow(dead_code)]

use std::collections::HashMap;

use serde_json::json;

use crate::provider_core::client::{
    ProviderClientDefinition, ProviderIcon, ProviderIconPath, ProviderIconPathFill,
    ProviderSettingsSchema, define_provider_client,
};

fn fill(light: &str, dark: &str) -> ProviderIconPathFill {
    ProviderIconPathFill {
        light: light.to_owned(),
        dark: dark.to_owned(),
    }
}

fn open_code_settings_schema() -> ProviderSettingsSchema {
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
                    "default": "opencode",
                    "title": "Binary path",
                    "description": "Path to the OpenCode binary.",
                    "providerSettingsForm": { "placeholder": "opencode", "clearWhenEmpty": "omit" },
                }),
            ),
            (
                "serverUrl".to_owned(),
                json!({
                    "type": "string",
                    "default": "",
                    "title": "Server URL",
                    "description": "Leave blank to let Ortres spawn the server when needed.",
                    "providerSettingsForm": {
                        "placeholder": "http://127.0.0.1:4096",
                        "clearWhenEmpty": "omit",
                    },
                }),
            ),
            (
                "serverPassword".to_owned(),
                json!({
                    "type": "string",
                    "default": "",
                    "settingsSecret": true,
                    "title": "Server password",
                    "description": "Stored separately on the host.",
                    "providerSettingsForm": {
                        "control": "password",
                        "placeholder": "Optional",
                        "clearWhenEmpty": "omit",
                    },
                }),
            ),
            (
                "customModels".to_owned(),
                json!({ "type": "array", "default": [], "providerSettingsForm": hidden }),
            ),
        ]),
        extra: HashMap::from([(
            "providerSettingsFormSchema".to_owned(),
            json!({ "order": ["binaryPath", "serverUrl", "serverPassword"] }),
        )]),
    }
}

/// `openCodeClient`.
pub fn open_code_client() -> ProviderClientDefinition {
    define_provider_client(ProviderClientDefinition {
        driver_kind: "opencode".to_owned(),
        label: "OpenCode".to_owned(),
        icon: Some(ProviderIcon {
            view_box: "0 0 32 40".to_owned(),
            fill: fill("#211E1E", "#F1ECEC"),
            paths: vec![
                ProviderIconPath {
                    d: "M24 32H8V16H24V32Z".to_owned(),
                    fill_rule: None,
                    fill: Some(fill("#CFCECD", "#4B4646")),
                    gradient: None,
                },
                ProviderIconPath {
                    d: "M24 8H8V32H24V8ZM32 40H0V0H32V40Z".to_owned(),
                    fill_rule: None,
                    fill: None,
                    gradient: None,
                },
            ],
        }),
        model_families: None,
        settings_schema: open_code_settings_schema(),
        environment_fields: None,
        has_default_instance: None,
        badge_label: None,
        featured: None,
        acp_registry_agent_ids: Some(vec!["opencode".to_owned(), "opencode-v2".to_owned()]),
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::Value;

    use super::*;

    #[test]
    fn defines_the_open_code_client() {
        let client = serde_json::to_value(open_code_client()).expect("json");
        assert_eq!(client["driverKind"], "opencode");
        assert_eq!(client["label"], "OpenCode");
        assert_eq!(
            client["acpRegistryAgentIds"],
            json!(["opencode", "opencode-v2"])
        );
        assert_eq!(client["icon"]["viewBox"], "0 0 32 40");
        assert_eq!(
            client["icon"]["fill"],
            json!({ "light": "#211E1E", "dark": "#F1ECEC" })
        );
        assert_eq!(
            client["icon"]["paths"],
            json!([
                { "d": "M24 32H8V16H24V32Z", "fill": { "light": "#CFCECD", "dark": "#4B4646" } },
                { "d": "M24 8H8V32H24V8ZM32 40H0V0H32V40Z" },
            ])
        );
        for absent in [
            "badgeLabel",
            "featured",
            "environmentFields",
            "modelFamilies",
        ] {
            assert_eq!(client.get(absent), None);
        }
    }

    #[test]
    fn shows_the_server_fields_in_order_and_keeps_the_password_secret() {
        let schema = open_code_client().settings_schema;
        let hidden = |field: &str| schema.fields[field]["providerSettingsForm"]["hidden"].clone();
        assert_eq!(
            [
                hidden("enabled"),
                hidden("serverUrl"),
                hidden("customModels")
            ],
            [json!(true), Value::Null, json!(true)]
        );
        assert_eq!(schema.fields["serverPassword"]["settingsSecret"], true);
        assert_eq!(
            schema.extra["providerSettingsFormSchema"]["order"],
            json!(["binaryPath", "serverUrl", "serverPassword"])
        );
        let defaults = serde_json::to_value(super::super::settings::OpenCodeSettings::default())
            .expect("json");
        for (name, field) in &schema.fields {
            assert_eq!(defaults[name], field["default"], "{name}");
        }
    }
}

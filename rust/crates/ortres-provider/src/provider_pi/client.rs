#![allow(dead_code)]

//! Port of `packages/provider-pi/src/client.ts`: Pi's settings form, label and glyph.
//!
//! `settingsSchema` is the schema of `settings.rs` as JSON field descriptors, the form
//! `ProviderSettingsSchema` holds in Rust; its `order` is in `extra`.

use std::collections::HashMap;

use serde_json::json;

use super::settings;
use crate::provider_core::client::{
    ProviderClientDefinition, ProviderIcon, ProviderIconPath, ProviderIconPathFill,
    ProviderSettingsSchema, define_provider_client,
};

fn pi_settings_schema() -> ProviderSettingsSchema {
    ProviderSettingsSchema {
        fields: HashMap::from([
            (
                "enabled".to_owned(),
                json!({
                    "type": "boolean",
                    "default": false,
                    "providerSettingsForm": { "hidden": settings::ENABLED_HIDDEN },
                }),
            ),
            (
                "binaryPath".to_owned(),
                json!({
                    "type": "string",
                    "default": settings::BINARY_PATH_FALLBACK,
                    "title": settings::BINARY_PATH_TITLE,
                    "description": settings::BINARY_PATH_DESCRIPTION,
                    "providerSettingsForm": {
                        "placeholder": settings::BINARY_PATH_PLACEHOLDER,
                        "clearWhenEmpty": settings::BINARY_PATH_CLEAR_WHEN_EMPTY,
                    },
                }),
            ),
            (
                "launchArgs".to_owned(),
                json!({
                    "type": "string",
                    "default": "",
                    "title": settings::LAUNCH_ARGS_TITLE,
                    "description": settings::LAUNCH_ARGS_DESCRIPTION,
                    "providerSettingsForm": {
                        "clearWhenEmpty": settings::LAUNCH_ARGS_CLEAR_WHEN_EMPTY,
                    },
                }),
            ),
            (
                "toolProfile".to_owned(),
                json!({
                    "type": "string",
                    "literals": ["auto", "full", "lean"],
                    "default": "auto",
                    "title": settings::TOOL_PROFILE_TITLE,
                    "description": settings::TOOL_PROFILE_DESCRIPTION,
                    "providerSettingsForm": {
                        "control": settings::TOOL_PROFILE_CONTROL,
                        "options": [
                            { "value": "auto", "label": settings::TOOL_PROFILE_AUTO_LABEL },
                            { "value": "full", "label": settings::TOOL_PROFILE_FULL_LABEL },
                            { "value": "lean", "label": settings::TOOL_PROFILE_LEAN_LABEL },
                        ],
                    },
                }),
            ),
            (
                "customModels".to_owned(),
                json!({
                    "type": "array",
                    "default": [],
                    "providerSettingsForm": { "hidden": settings::CUSTOM_MODELS_HIDDEN },
                }),
            ),
        ]),
        extra: HashMap::from([(
            "providerSettingsFormSchema".to_owned(),
            json!({ "order": settings::ORDER }),
        )]),
    }
}

/// `piClient`.
pub fn pi_client() -> ProviderClientDefinition {
    let path = |d: &str, fill_rule: Option<&str>| ProviderIconPath {
        d: d.to_owned(),
        fill_rule: fill_rule.map(str::to_owned),
        fill: None,
        gradient: None,
    };
    define_provider_client(ProviderClientDefinition {
        driver_kind: "pi".to_owned(),
        label: "Pi".to_owned(),
        icon: Some(ProviderIcon {
            view_box: "165.29 165.29 469.43 469.43".to_owned(),
            fill: ProviderIconPathFill {
                light: "#0F0F0F".to_owned(),
                dark: "#F5F5F5".to_owned(),
            },
            paths: vec![
                path(
                    "M165.29 165.29H517.36V400H400V517.36H282.65V634.72H165.29ZM282.65 282.65V400H400V282.65Z",
                    Some("evenodd"),
                ),
                path("M517.36 400H634.72V634.72H517.36Z", None),
            ],
        }),
        model_families: None,
        settings_schema: pi_settings_schema(),
        environment_fields: None,
        has_default_instance: None,
        badge_label: None,
        featured: None,
        acp_registry_agent_ids: Some(vec!["pi-acp".to_owned()]),
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn defines_the_pi_client() {
        let client = serde_json::to_value(pi_client()).unwrap();
        assert_eq!(client["driverKind"], "pi");
        assert_eq!(client["label"], "Pi");
        assert_eq!(client["acpRegistryAgentIds"], json!(["pi-acp"]));
        assert_eq!(
            client["icon"],
            json!({
                "viewBox": "165.29 165.29 469.43 469.43",
                "fill": { "light": "#0F0F0F", "dark": "#F5F5F5" },
                "paths": [
                    {
                        "d": "M165.29 165.29H517.36V400H400V517.36H282.65V634.72H165.29ZM282.65 282.65V400H400V282.65Z",
                        "fillRule": "evenodd",
                    },
                    { "d": "M517.36 400H634.72V634.72H517.36Z" },
                ],
            })
        );
        for absent in [
            "modelFamilies",
            "environmentFields",
            "hasDefaultInstance",
            "badgeLabel",
            "featured",
        ] {
            assert!(client.get(absent).is_none(), "{absent}");
        }
    }

    #[test]
    fn describes_each_setting() {
        let schema = pi_client().settings_schema;
        assert_eq!(schema.fields.len(), 5);
        assert_eq!(schema.fields["enabled"]["default"], false);
        assert_eq!(schema.fields["binaryPath"]["default"], "pi");
        assert_eq!(schema.fields["launchArgs"]["title"], "Launch arguments");
        assert_eq!(
            schema.fields["toolProfile"]["providerSettingsForm"]["options"][2],
            json!({ "value": "lean", "label": "Lean" })
        );
        for hidden in ["enabled", "customModels"] {
            assert_eq!(
                schema.fields[hidden]["providerSettingsForm"]["hidden"], true,
                "{hidden}"
            );
        }
        assert_eq!(
            schema.extra["providerSettingsFormSchema"]["order"],
            json!(["binaryPath", "launchArgs", "toolProfile"])
        );
    }
}

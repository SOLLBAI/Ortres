#![allow(dead_code)]

//! Port of `packages/provider-kiro/src/client.ts`: Kiro's settings form, label and glyph.
//!
//! `settingsSchema` is the schema of `settings.rs` as JSON field descriptors, the form
//! `ProviderSettingsSchema` holds in Rust; its `order` is in `extra`.

use std::collections::HashMap;

use serde_json::json;

use crate::provider_core::client::{
    ProviderClientDefinition, ProviderEnvironmentField, ProviderIcon, ProviderIconPath,
    ProviderIconPathFill, ProviderSettingsSchema, define_provider_client,
};

const TILE: &str = "M260 0H940A260 260 0 0 1 1200 260V940A260 260 0 0 1 940 1200H260A260 260 0 0 1 0 940V260A260 260 0 0 1 260 0Z";
const GHOST: &str = "M398.554 818.914C316.315 1001.03 491.477 1046.74 620.672 940.156C658.687 1059.66 801.052 970.473 852.234 877.795C964.787 673.567 919.318 465.357 907.64 422.374C827.637 129.443 427.623 128.946 358.8 423.865C342.651 475.544 342.402 534.18 333.458 595.051C328.986 625.86 325.507 645.488 313.83 677.785C306.873 696.424 297.68 712.819 282.773 740.645C259.915 783.881 269.604 867.113 387.87 823.883L399.051 818.914H398.554Z";
const LEFT_EYE: &str = "M636.123 549.353C603.328 549.353 598.359 510.097 598.359 486.742C598.359 465.623 602.086 448.977 609.293 438.293C615.504 428.852 624.697 424.131 636.123 424.131C647.555 424.131 657.492 428.852 664.447 438.541C672.398 449.474 676.623 466.12 676.623 486.742C676.623 525.998 661.471 549.353 636.375 549.353H636.123Z";
const RIGHT_EYE: &str = "M771.24 549.353C738.445 549.353 733.477 510.097 733.477 486.742C733.477 465.623 737.203 448.977 744.41 438.293C750.621 428.852 759.814 424.131 771.24 424.131C782.672 424.131 792.609 428.852 799.564 438.541C807.516 449.474 811.74 466.12 811.74 486.742C811.74 525.998 796.588 549.353 771.492 549.353H771.24Z";

fn fill(light: &str, dark: &str) -> ProviderIconPathFill {
    ProviderIconPathFill {
        light: light.to_owned(),
        dark: dark.to_owned(),
    }
}

fn kiro_settings_schema() -> ProviderSettingsSchema {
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
                    "default": "kiro-cli",
                    "title": "Binary path",
                    "description": "Path to the Kiro CLI binary.",
                    "providerSettingsForm": { "placeholder": "kiro-cli", "clearWhenEmpty": "omit" },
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

/// `kiroClient`.
pub fn kiro_client() -> ProviderClientDefinition {
    define_provider_client(ProviderClientDefinition {
        driver_kind: "kiro".to_owned(),
        label: "Kiro".to_owned(),
        icon: Some(ProviderIcon {
            view_box: "0 0 1200 1200".to_owned(),
            fill: fill("#9046FF", "#9046FF"),
            paths: vec![
                // The ghost is a hole in the tile, so a monochrome icon still shows it.
                ProviderIconPath {
                    d: format!("{TILE}{GHOST}{LEFT_EYE}{RIGHT_EYE}"),
                    fill_rule: Some("evenodd".to_owned()),
                    fill: None,
                    gradient: None,
                },
                ProviderIconPath {
                    d: GHOST.to_owned(),
                    fill_rule: None,
                    fill: Some(fill("#FFFFFF", "#FFFFFF")),
                    gradient: None,
                },
                ProviderIconPath {
                    d: LEFT_EYE.to_owned(),
                    fill_rule: None,
                    fill: Some(fill("#000000", "#000000")),
                    gradient: None,
                },
                ProviderIconPath {
                    d: RIGHT_EYE.to_owned(),
                    fill_rule: None,
                    fill: Some(fill("#000000", "#000000")),
                    gradient: None,
                },
            ],
        }),
        model_families: None,
        settings_schema: kiro_settings_schema(),
        environment_fields: Some(vec![ProviderEnvironmentField {
            name: "KIRO_API_KEY".to_owned(),
            label: "Kiro API key".to_owned(),
            description: Some(
                "Optional. Signs in without `kiro-cli login` (Kiro Pro and above).".to_owned(),
            ),
            placeholder: Some("Paste API key".to_owned()),
            sensitive: Some(true),
        }]),
        has_default_instance: None,
        badge_label: Some("Early Access".to_owned()),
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
    fn defines_the_kiro_client() {
        let client = serde_json::to_value(kiro_client()).unwrap();
        assert_eq!(client["driverKind"], "kiro");
        assert_eq!(client["label"], "Kiro");
        assert_eq!(client["featured"], false);
        assert_eq!(client["icon"]["viewBox"], "0 0 1200 1200");
        assert_eq!(
            client["icon"]["fill"],
            json!({ "light": "#9046FF", "dark": "#9046FF" })
        );
        for absent in ["modelFamilies", "hasDefaultInstance", "acpRegistryAgentIds"] {
            assert_eq!(client.get(absent), None);
        }
        assert_eq!(client["badgeLabel"], "Early Access");
        assert_eq!(
            client["environmentFields"],
            json!([{
                "name": "KIRO_API_KEY",
                "label": "Kiro API key",
                "description": "Optional. Signs in without `kiro-cli login` (Kiro Pro and above).",
                "placeholder": "Paste API key",
                "sensitive": true,
            }])
        );
        let black = json!({ "light": "#000000", "dark": "#000000" });
        assert_eq!(
            client["icon"]["paths"],
            json!([
                { "d": format!("{TILE}{GHOST}{LEFT_EYE}{RIGHT_EYE}"), "fillRule": "evenodd" },
                { "d": GHOST, "fill": { "light": "#FFFFFF", "dark": "#FFFFFF" } },
                { "d": LEFT_EYE, "fill": black },
                { "d": RIGHT_EYE, "fill": black },
            ])
        );
    }

    #[test]
    fn shows_only_the_binary_path_in_the_form() {
        let schema = kiro_client().settings_schema;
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
            serde_json::to_value(super::super::settings::KiroSettings::default()).unwrap();
        for (name, field) in &schema.fields {
            assert_eq!(field["default"], defaults[name.as_str()], "{name}");
        }
    }
}

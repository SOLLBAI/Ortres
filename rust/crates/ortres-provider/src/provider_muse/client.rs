#![allow(dead_code)]

//! Port of `packages/provider-muse/src/client.ts`: Muse's settings form, label and glyph.
//!
//! `settingsSchema` is the schema of `settings.rs` as JSON field descriptors, the form
//! `ProviderSettingsSchema` holds in Rust; its `order` is in `extra`.

use std::collections::HashMap;

use serde_json::json;

use crate::provider_core::client::{
    ProviderClientDefinition, ProviderIcon, ProviderIconGradient, ProviderIconGradientStop,
    ProviderIconPath, ProviderIconPathFill, ProviderSettingsSchema, define_provider_client,
};

const OUTLINE: &str = "m31.06,125.96c0,10.98 2.41,19.41 5.56,24.51 4.13,6.68 10.29,9.51 16.57,9.51 8.1,0 15.51-2.01 29.79-21.76 11.44-15.83 24.92-38.05 33.99-51.98l15.36-23.6c10.67-16.39 23.02-34.61 37.18-46.96 11.56-10.08 24.03-15.68 36.58-15.68 21.07,0 41.14,12.21 56.5,35.11 16.81,25.08 24.97,56.67 24.97,89.27 0,19.38-3.82,33.62-10.32,44.87-6.28,10.88-18.52,21.75-39.11,21.75l0-31.02c17.63,0 22.03-16.2 22.03-34.74 0-26.42-6.16-55.74-19.73-76.69-9.63-14.86-22.11-23.94-35.84-23.94-14.85,0-26.8,11.2-40.23,31.17-7.14,10.61-14.47,23.54-22.7,38.13l-9.06,16.05c-18.2,32.27-22.81,39.62-31.91,51.75-15.95,21.24-29.57,29.29-47.5,29.29-21.27,0-34.72-9.21-43.05-23.09-6.8-11.31-10.14-26.15-10.14-43.06z";
const RIGHT: &str = "m24.49,37.3c14.24-21.95 34.79-37.3 58.36-37.3 13.65,0 27.22,4.04 41.39,15.61 15.5,12.65 32.02,33.48 52.63,67.81l7.39,12.32c17.84,29.72 27.99,45.01 33.93,52.22 7.64,9.26 12.99,12.02 19.94,12.02 17.63,0 22.03-16.2 22.03-34.74l27.4-.86c0,19.38-3.82,33.62-10.32,44.87-6.28,10.88-18.52,21.75-39.11,21.75-12.8,0-24.14-2.78-36.68-14.61-9.64-9.08-20.91-25.21-29.58-39.71l-25.79-43.08c-12.94-21.62-24.81-37.74-31.68-45.04-7.39-7.85-16.89-17.33-32.05-17.33-12.27,0-22.69,8.61-31.41,21.78z";
const LEFT: &str = "m82.35,31.23c-12.27,0-22.69,8.61-31.41,21.78-12.33,18.61-19.88,46.33-19.88,72.95 0,10.98 2.41,19.41 5.56,24.51l-26.48,17.44c-6.8-11.31-10.14-26.15-10.14-43.06 0-30.75 8.44-62.8 24.49-87.55 14.24-21.95 34.79-37.3 58.36-37.3z";

/// A gradient from `(x1, y1)` to `(x2, y2)` through `(offset, color)` stops.
fn gradient(line: [f64; 4], stops: &[(f64, &str)]) -> ProviderIconGradient {
    let [x1, y1, x2, y2] = line;
    ProviderIconGradient {
        x1,
        y1,
        x2,
        y2,
        stops: stops
            .iter()
            .map(|(offset, color)| ProviderIconGradientStop {
                offset: *offset,
                color: (*color).to_owned(),
            })
            .collect(),
    }
}

fn path(d: &str, gradient: Option<ProviderIconGradient>) -> ProviderIconPath {
    ProviderIconPath {
        d: d.to_owned(),
        fill_rule: None,
        fill: None,
        gradient,
    }
}

fn muse_settings_schema() -> ProviderSettingsSchema {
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
                    "default": "muse",
                    "title": "Binary path",
                    "description": "Path to the Muse Code binary on this environment. Sign in with muse login on that host.",
                    "providerSettingsForm": { "placeholder": "muse", "clearWhenEmpty": "omit" },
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

/// `museClient`.
pub fn muse_client() -> ProviderClientDefinition {
    define_provider_client(ProviderClientDefinition {
        driver_kind: "muse".to_owned(),
        label: "Muse Code".to_owned(),
        icon: Some(ProviderIcon {
            view_box: "0 0 287.56 191".to_owned(),
            fill: ProviderIconPathFill {
                light: "#0081fb".to_owned(),
                dark: "#0081fb".to_owned(),
            },
            paths: vec![
                path(OUTLINE, None),
                path(
                    RIGHT,
                    Some(gradient(
                        [61.0, 117.0, 259.0, 127.0],
                        &[
                            (0.0, "#0064e1"),
                            (0.4, "#0064e1"),
                            (0.83, "#0073ee"),
                            (1.0, "#0082fb"),
                        ],
                    )),
                ),
                path(
                    LEFT,
                    Some(gradient(
                        [45.0, 139.0, 45.0, 66.0],
                        &[(0.0, "#0082fb"), (1.0, "#0064e0")],
                    )),
                ),
            ],
        }),
        model_families: Some(vec!["Muse ".to_owned()]),
        settings_schema: muse_settings_schema(),
        environment_fields: None,
        has_default_instance: None,
        badge_label: None,
        featured: None,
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
    fn defines_the_muse_client() {
        let client = serde_json::to_value(muse_client()).unwrap();
        assert_eq!(client["driverKind"], "muse");
        assert_eq!(client["label"], "Muse Code");
        assert_eq!(client["modelFamilies"], json!(["Muse "]));
        assert_eq!(
            client["icon"],
            json!({
                "viewBox": "0 0 287.56 191",
                "fill": { "light": "#0081fb", "dark": "#0081fb" },
                "paths": [
                    { "d": OUTLINE },
                    {
                        "d": RIGHT,
                        "gradient": {
                            "x1": 61.0, "y1": 117.0, "x2": 259.0, "y2": 127.0,
                            "stops": [
                                { "offset": 0.0, "color": "#0064e1" },
                                { "offset": 0.4, "color": "#0064e1" },
                                { "offset": 0.83, "color": "#0073ee" },
                                { "offset": 1.0, "color": "#0082fb" },
                            ],
                        },
                    },
                    {
                        "d": LEFT,
                        "gradient": {
                            "x1": 45.0, "y1": 139.0, "x2": 45.0, "y2": 66.0,
                            "stops": [
                                { "offset": 0.0, "color": "#0082fb" },
                                { "offset": 1.0, "color": "#0064e0" },
                            ],
                        },
                    },
                ],
            })
        );
        for absent in [
            "featured",
            "hasDefaultInstance",
            "badgeLabel",
            "environmentFields",
            "acpRegistryAgentIds",
        ] {
            assert_eq!(client.get(absent), None, "{absent}");
        }
    }

    #[test]
    fn shows_only_the_binary_path_in_the_form() {
        let schema = muse_client().settings_schema;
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
            serde_json::to_value(super::super::settings::MuseSettings::default()).unwrap();
        for (name, field) in &schema.fields {
            assert_eq!(field["default"], defaults[name.as_str()], "{name}");
        }
    }
}

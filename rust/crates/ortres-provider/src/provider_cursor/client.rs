#![allow(dead_code)]

//! Port of `packages/provider-cursor/src/client.ts`: Cursor's settings form, label and glyph.
//!
//! `settingsSchema` is the schema of `settings.rs` as JSON field descriptors, the form
//! `ProviderSettingsSchema` holds in Rust; its `order` is in `extra`.

use std::collections::HashMap;

use serde_json::json;

use crate::provider_core::client::{
    ProviderClientDefinition, ProviderEnvironmentField, ProviderIcon, ProviderIconPath,
    ProviderIconPathFill, ProviderSettingsSchema, define_provider_client,
};

const GLYPH: &str = "M457.43,125.94L244.42,2.96c-6.84-3.95-15.28-3.95-22.12,0L9.3,125.94c-5.75,3.32-9.3,9.46-9.3,16.11v247.99c0,6.65,3.55,12.79,9.3,16.11l213.01,122.98c6.84,3.95,15.28,3.95,22.12,0l213.01-122.98c5.75-3.32,9.3-9.46,9.3-16.11v-247.99c0-6.65-3.55-12.79-9.3-16.11h-.01ZM444.05,151.99l-205.63,356.16c-1.39,2.4-5.06,1.42-5.06-1.36v-233.21c0-4.66-2.49-8.97-6.53-11.31L24.87,145.67c-2.4-1.39-1.42-5.06,1.36-5.06h411.26c5.84,0,9.49,6.33,6.57,11.39h-.01Z";

fn cursor_settings_schema() -> ProviderSettingsSchema {
    let hidden = json!({ "hidden": true });
    ProviderSettingsSchema {
        fields: HashMap::from([
            (
                "enabled".to_owned(),
                json!({ "type": "boolean", "default": false, "providerSettingsForm": hidden }),
            ),
            (
                "binaryPath".to_owned(),
                json!({ "type": "string", "providerSettingsForm": hidden }),
            ),
            (
                "apiEndpoint".to_owned(),
                json!({ "type": "string", "providerSettingsForm": hidden }),
            ),
            (
                "customModels".to_owned(),
                json!({ "type": "array", "default": [], "providerSettingsForm": hidden }),
            ),
        ]),
        extra: HashMap::from([(
            "providerSettingsFormSchema".to_owned(),
            json!({ "order": [] }),
        )]),
    }
}

/// `cursorClient`.
pub fn cursor_client() -> ProviderClientDefinition {
    define_provider_client(ProviderClientDefinition {
        driver_kind: "cursor".to_owned(),
        label: "Cursor".to_owned(),
        icon: Some(ProviderIcon {
            view_box: "0 0 466.73 532.09".to_owned(),
            fill: ProviderIconPathFill {
                light: "#26251E".to_owned(),
                dark: "#EDECEC".to_owned(),
            },
            paths: vec![ProviderIconPath {
                d: GLYPH.to_owned(),
                fill_rule: None,
                fill: None,
                gradient: None,
            }],
        }),
        model_families: Some(vec!["Grok ".to_owned()]),
        settings_schema: cursor_settings_schema(),
        environment_fields: Some(vec![ProviderEnvironmentField {
            name: "CURSOR_API_KEY".to_owned(),
            label: "Cursor API key".to_owned(),
            description: Some("Optional. Overrides browser sign-in for this provider.".to_owned()),
            placeholder: Some("Paste API key".to_owned()),
            sensitive: Some(true),
        }]),
        has_default_instance: None,
        badge_label: None,
        featured: None,
        acp_registry_agent_ids: Some(vec!["cursor".to_owned()]),
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn defines_the_cursor_client() {
        let client = serde_json::to_value(cursor_client()).unwrap();
        assert_eq!(client["driverKind"], "cursor");
        assert_eq!(client["label"], "Cursor");
        assert_eq!(client["modelFamilies"], json!(["Grok "]));
        assert_eq!(client["acpRegistryAgentIds"], json!(["cursor"]));
        assert_eq!(
            client["environmentFields"],
            json!([{
                "name": "CURSOR_API_KEY",
                "label": "Cursor API key",
                "description": "Optional. Overrides browser sign-in for this provider.",
                "placeholder": "Paste API key",
                "sensitive": true,
            }])
        );
        assert_eq!(client["icon"]["paths"], json!([{ "d": GLYPH }]));
    }

    #[test]
    fn hides_every_setting_from_the_form() {
        let schema = cursor_client().settings_schema;
        assert_eq!(schema.fields.len(), 4);
        for (name, field) in &schema.fields {
            assert_eq!(field["providerSettingsForm"]["hidden"], true, "{name}");
        }
        assert_eq!(
            schema.extra["providerSettingsFormSchema"]["order"],
            json!([])
        );
    }
}

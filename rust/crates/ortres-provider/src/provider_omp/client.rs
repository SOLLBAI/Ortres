//! Ported from `packages/provider-omp/src/client.ts`.
//!
//! `settingsSchema` is the `OmpSettings` schema (`packages/provider-omp/src/settings.ts`) as
//! JSON field descriptors (type, decoding default, `providerSettingsForm` annotation), the
//! form `ProviderSettingsSchema` holds in Rust; the `order` option rides in `extra` as
//! `providerSettingsFormSchema`.

use std::collections::HashMap;

use serde_json::{Value, json};

use crate::provider_core::client::{
    ProviderClientDefinition, ProviderIcon, ProviderIconPath, ProviderIconPathFill,
    ProviderSettingsSchema, define_provider_client,
};

fn omp_settings_schema() -> ProviderSettingsSchema {
    let mut fields: HashMap<String, Value> = HashMap::new();
    fields.insert(
        "enabled".into(),
        json!({
            "type": "boolean",
            "default": false,
            "providerSettingsForm": { "hidden": true },
        }),
    );
    fields.insert(
        "binaryPath".into(),
        json!({
            "type": "string",
            "default": "omp",
            "title": "Binary path",
            "description": "Path to the Oh My Pi (omp) coding agent binary.",
            "providerSettingsForm": { "placeholder": "omp", "clearWhenEmpty": "omit" },
        }),
    );
    fields.insert(
        "launchArgs".into(),
        json!({
            "type": "string",
            "default": "",
            "title": "Launch arguments",
            "description": "Additional CLI arguments passed to omp --mode rpc on session start.",
            "providerSettingsForm": { "clearWhenEmpty": "omit" },
        }),
    );
    fields.insert(
        "toolProfile".into(),
        json!({
            "type": "string",
            "literals": ["auto", "full", "lean"],
            "default": "auto",
            "title": "T3 tools",
            "description": "Lean offers only orchestration, thread, project and worktree tools, which leaves more context for local models.",
            "providerSettingsForm": {
                "control": "select",
                "options": [
                    { "value": "auto", "label": "Automatic" },
                    { "value": "full", "label": "Full" },
                    { "value": "lean", "label": "Lean" },
                ],
            },
        }),
    );
    fields.insert(
        "customModels".into(),
        json!({
            "type": "array",
            "default": [],
            "providerSettingsForm": { "hidden": true },
        }),
    );
    let mut extra: HashMap<String, Value> = HashMap::new();
    extra.insert(
        "providerSettingsFormSchema".into(),
        json!({ "order": ["binaryPath", "launchArgs", "toolProfile"] }),
    );
    ProviderSettingsSchema { fields, extra }
}

/// `ompClient`.
pub fn omp_client() -> ProviderClientDefinition {
    define_provider_client(ProviderClientDefinition {
        driver_kind: "omp".into(),
        label: "OMP".into(),
        icon: Some(ProviderIcon {
            view_box: "0 0 24 24".into(),
            fill: ProviderIconPathFill {
                light: "#0F0F0F".into(),
                dark: "#F5F5F5".into(),
            },
            paths: vec![
                ProviderIconPath {
                    d: "M12 2.5C6.753 2.5 2.5 6.753 2.5 12S6.753 21.5 12 21.5 21.5 17.247 21.5 12 17.247 2.5 12 2.5ZM12 6.25A5.75 5.75 0 1 1 6.25 12 5.756 5.756 0 0 1 12 6.25Z".into(),
                    fill_rule: Some("evenodd".into()),
                    fill: None,
                    gradient: None,
                },
                ProviderIconPath {
                    d: "M12 9.25A2.75 2.75 0 1 0 14.75 12 2.75 2.75 0 0 0 12 9.25Z".into(),
                    fill_rule: None,
                    fill: None,
                    gradient: None,
                },
            ],
        }),
        model_families: None,
        settings_schema: omp_settings_schema(),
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
    use serde_json::json;

    use super::*;

    #[test]
    fn omp_client_identity_and_icon() {
        let client = omp_client();
        assert_eq!(client.driver_kind, "omp");
        assert_eq!(client.label, "OMP");
        let icon = client.icon.as_ref().expect("omp client has an icon");
        assert_eq!(icon.view_box, "0 0 24 24");
        assert_eq!(icon.fill.light, "#0F0F0F");
        assert_eq!(icon.fill.dark, "#F5F5F5");
        assert_eq!(icon.paths.len(), 2);
        assert_eq!(
            icon.paths[0].d,
            "M12 2.5C6.753 2.5 2.5 6.753 2.5 12S6.753 21.5 12 21.5 21.5 17.247 21.5 12 17.247 2.5 12 2.5ZM12 6.25A5.75 5.75 0 1 1 6.25 12 5.756 5.756 0 0 1 12 6.25Z"
        );
        assert_eq!(icon.paths[0].fill_rule.as_deref(), Some("evenodd"));
        assert_eq!(
            icon.paths[1].d,
            "M12 9.25A2.75 2.75 0 1 0 14.75 12 2.75 2.75 0 0 0 12 9.25Z"
        );
        assert_eq!(icon.paths[1].fill_rule, None);
    }

    #[test]
    fn omp_client_omits_optional_definition_fields() {
        let client = omp_client();
        assert_eq!(client.model_families, None);
        assert_eq!(client.environment_fields, None);
        assert_eq!(client.has_default_instance, None);
        assert_eq!(client.badge_label, None);
        assert_eq!(client.featured, None);
        assert_eq!(client.acp_registry_agent_ids, None);
        let encoded = serde_json::to_value(&client).expect("client definition serializes");
        assert_eq!(encoded["driverKind"], json!("omp"));
        assert_eq!(encoded["label"], json!("OMP"));
        assert_eq!(encoded["icon"]["viewBox"], json!("0 0 24 24"));
        assert!(encoded.get("modelFamilies").is_none());
        assert!(encoded.get("environmentFields").is_none());
        assert!(encoded.get("hasDefaultInstance").is_none());
        assert!(encoded.get("badgeLabel").is_none());
        assert!(encoded.get("featured").is_none());
        assert!(encoded.get("acpRegistryAgentIds").is_none());
    }

    #[test]
    fn omp_settings_schema_carries_fields_defaults_and_order() {
        let schema = omp_client().settings_schema;
        assert_eq!(schema.fields.len(), 5);
        assert_eq!(schema.fields["enabled"]["type"], json!("boolean"));
        assert_eq!(schema.fields["enabled"]["default"], json!(false));
        assert_eq!(
            schema.fields["enabled"]["providerSettingsForm"]["hidden"],
            json!(true)
        );
        assert_eq!(schema.fields["binaryPath"]["default"], json!("omp"));
        assert_eq!(schema.fields["binaryPath"]["title"], json!("Binary path"));
        assert_eq!(
            schema.fields["binaryPath"]["providerSettingsForm"]["placeholder"],
            json!("omp")
        );
        assert_eq!(schema.fields["launchArgs"]["default"], json!(""));
        assert_eq!(
            schema.fields["launchArgs"]["title"],
            json!("Launch arguments")
        );
        assert_eq!(
            schema.fields["toolProfile"]["literals"],
            json!(["auto", "full", "lean"])
        );
        assert_eq!(schema.fields["toolProfile"]["default"], json!("auto"));
        assert_eq!(
            schema.fields["toolProfile"]["providerSettingsForm"]["control"],
            json!("select")
        );
        assert_eq!(
            schema.fields["toolProfile"]["providerSettingsForm"]["options"][1]["label"],
            json!("Full")
        );
        assert_eq!(schema.fields["customModels"]["default"], json!([]));
        assert_eq!(
            schema.extra["providerSettingsFormSchema"]["order"],
            json!(["binaryPath", "launchArgs", "toolProfile"])
        );
    }
}

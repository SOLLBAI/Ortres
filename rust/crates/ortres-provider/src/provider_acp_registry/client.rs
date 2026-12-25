//! Port of `packages/provider-acp-registry/src/client.ts`: the ACP Registry's settings form,
//! label and glyph.
//!
//! `settingsSchema` is the schema of `settings.rs` as JSON field descriptors, the form
//! `ProviderSettingsSchema` holds in Rust; its `order` is in `extra`.

use std::collections::HashMap;

use serde_json::json;

use crate::provider_core::client::{
    ProviderClientDefinition, ProviderIcon, ProviderIconPath, ProviderIconPathFill,
    ProviderSettingsSchema, define_provider_client,
};

const MARK: &str = "M568.003 115.821L517.278 27.9661C507.183 10.4816 489.084 0.0227367 468.894 0.0227367C448.727 0.0227367 430.674 10.4361 420.556 27.8752L343.251 161.749H242.755C236.23 161.749 230.386 158.384 227.135 152.745C223.861 147.106 223.861 140.376 227.135 134.715L277.861 46.8603C281.112 41.2216 286.955 37.8338 293.481 37.8338C300.006 37.8338 305.827 41.1988 309.101 46.8603L312.125 52.0897C313.353 54.2042 315.604 55.5002 318.036 55.5002C320.469 55.5002 322.743 54.1815 323.948 52.067L337.385 28.5118C338.795 26.0335 338.522 22.9413 336.703 20.7586C325.699 7.57131 309.874 0 293.322 0C292.662 0 292.003 0 291.321 0.0454733C272.04 0.75031 254.76 11.1864 245.074 27.9434L200.215 105.657L155.81 29.1484C145.465 11.2092 126.594 0.0227367 106.608 0.0227367C105.949 0.0227367 105.289 0.0227367 104.607 0.06821C85.3265 0.773047 68.0467 11.2092 58.3608 27.9661L7.65806 115.821C-6.25678 139.899 -0.868187 168.82 21.05 187.759C29.8945 195.422 41.6039 199.628 54.0181 199.628H148.648C151.081 199.628 153.332 198.332 154.56 196.217L168.52 172.026C169.748 169.911 169.748 167.319 168.52 165.205C167.292 163.09 165.041 161.794 162.608 161.794H56.0417C49.5163 161.794 43.6729 158.429 40.4216 152.79C37.1475 147.152 37.1475 140.422 40.4216 134.76L91.1471 46.9057C94.3985 41.2671 100.242 37.8793 106.767 37.8793C113.293 37.8793 119.113 41.2443 122.387 46.9057L194.826 172.526C195.031 172.89 195.258 173.208 195.531 173.526C198.76 178.665 202.83 183.485 207.786 187.782C216.631 195.444 228.34 199.651 240.754 199.651H321.424L315.581 209.769C314.353 211.883 314.353 214.475 315.581 216.59C316.809 218.704 319.059 220 321.492 220H349.436C351.868 220 354.119 218.704 355.347 216.59L364.396 200.901L367.17 196.468C367.17 196.468 367.261 196.331 367.284 196.263L453.274 46.9285C456.525 41.2898 462.369 37.902 468.894 37.902C475.42 37.902 481.263 41.2671 484.514 46.9285L535.24 134.783C538.491 140.422 538.514 147.174 535.24 152.813C531.988 158.452 526.145 161.84 519.62 161.84H418.669C416.236 161.84 413.985 163.136 412.757 165.25L398.774 189.442C397.546 191.556 397.546 194.148 398.774 196.263C400.002 198.377 402.253 199.673 404.686 199.673H518.21C539.81 199.673 559.295 188.237 569.026 169.843C578.053 152.79 577.666 132.623 567.981 115.843L568.003 115.821Z";

fn acp_registry_settings_schema() -> ProviderSettingsSchema {
    let hidden = json!({ "hidden": true });
    let field = |name: &str, schema: serde_json::Value| (name.to_owned(), schema);
    ProviderSettingsSchema {
        fields: HashMap::from([
            field(
                "source",
                json!({
                    "type": "string",
                    "default": "registry",
                    "title": "ACP source",
                    "providerSettingsForm": {
                        "control": "select",
                        "options": [
                            { "value": "registry", "label": "ACP Registry" },
                            { "value": "local", "label": "Local command" },
                            { "value": "m3-native", "label": "M3 Native (bundled agent host)" },
                        ],
                    },
                }),
            ),
            field(
                "enabled",
                json!({ "type": "boolean", "default": true, "providerSettingsForm": hidden }),
            ),
            field(
                "agentId",
                json!({
                    "type": "string",
                    "default": "",
                    "title": "Registry agent ID",
                    "description":
                        "Agent identifier from the official ACP Registry, for example 'devin'.",
                    "providerSettingsForm": {
                        "placeholder": "devin", "clearWhenEmpty": "persist",
                    },
                }),
            ),
            field(
                "commandPath",
                json!({
                    "type": "string",
                    "default": "",
                    "title": "Executable override",
                    "description": "Executable on this environment. For registry agents, this overrides the distribution executable while keeping its arguments and environment.",
                    "providerSettingsForm": {
                        "placeholder": "Registry default", "clearWhenEmpty": "omit",
                    },
                }),
            ),
            field(
                "commandArgs",
                json!({ "type": "array", "default": [], "providerSettingsForm": hidden }),
            ),
            field(
                "authMethodId",
                json!({
                    "type": "string",
                    "default": "",
                    "title": "Authentication method",
                    "description": "Optional ACP authentication method ID. By default, the first agent-managed method is selected.",
                    "providerSettingsForm": { "placeholder": "auto", "clearWhenEmpty": "omit" },
                }),
            ),
            field(
                "thinking",
                json!({
                    "type": "string",
                    "default": "",
                    "title": "Thinking effort (Cline)",
                    "description": "Passed to Cline as --thinking. Reconnect the agent after changing it; other ACP agents ignore this setting.",
                    "providerSettingsForm": {
                        "control": "select",
                        "options": [
                            { "value": "", "label": "Default" },
                            { "value": "none", "label": "None" },
                            { "value": "low", "label": "Low" },
                            { "value": "medium", "label": "Medium" },
                            { "value": "high", "label": "High" },
                            { "value": "xhigh", "label": "Extra high" },
                        ],
                        "clearWhenEmpty": "omit",
                    },
                }),
            ),
            field(
                "distribution",
                json!({ "type": "string", "default": "auto", "providerSettingsForm": hidden }),
            ),
            field(
                "customModels",
                json!({ "type": "array", "default": [], "providerSettingsForm": hidden }),
            ),
        ]),
        extra: HashMap::from([(
            "providerSettingsFormSchema".to_owned(),
            json!({ "order": ["source", "agentId", "thinking", "commandPath", "authMethodId"] }),
        )]),
    }
}

/// `acpRegistryClient`.
pub fn acp_registry_client() -> ProviderClientDefinition {
    define_provider_client(ProviderClientDefinition {
        driver_kind: "acpRegistry".to_owned(),
        label: "ACP Registry".to_owned(),
        icon: Some(ProviderIcon {
            view_box: "0 0 576 220".to_owned(),
            fill: ProviderIconPathFill {
                light: "#000000".to_owned(),
                dark: "#FFFFFF".to_owned(),
            },
            paths: vec![ProviderIconPath {
                d: MARK.to_owned(),
                fill_rule: None,
                fill: None,
                gradient: None,
            }],
        }),
        model_families: None,
        settings_schema: acp_registry_settings_schema(),
        environment_fields: None,
        has_default_instance: Some(false),
        badge_label: None,
        featured: None,
        acp_registry_agent_ids: None,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn defines_the_acp_registry_client() {
        let client = serde_json::to_value(acp_registry_client()).unwrap();
        assert_eq!(client["driverKind"], "acpRegistry");
        assert_eq!(client["label"], "ACP Registry");
        assert_eq!(client["hasDefaultInstance"], false);
        assert_eq!(client["icon"]["viewBox"], "0 0 576 220");
        assert_eq!(
            client["icon"]["fill"],
            json!({ "light": "#000000", "dark": "#FFFFFF" })
        );
        assert_eq!(client["icon"]["paths"], json!([{ "d": MARK }]));
        for absent in [
            "modelFamilies",
            "featured",
            "badgeLabel",
            "environmentFields",
        ] {
            assert_eq!(client.get(absent), None);
        }
    }

    #[test]
    fn gives_each_setting_the_default_it_decodes_to() {
        let schema = acp_registry_client().settings_schema;
        let defaults =
            serde_json::to_value(crate::settings::AcpRegistrySettings::default()).unwrap();
        assert_eq!(schema.fields.len(), defaults.as_object().unwrap().len());
        for (name, field) in &schema.fields {
            assert_eq!(field["default"], defaults[name.as_str()], "{name}");
        }
        assert_eq!(
            schema.extra["providerSettingsFormSchema"]["order"],
            json!([
                "source",
                "agentId",
                "thinking",
                "commandPath",
                "authMethodId"
            ])
        );
    }
}

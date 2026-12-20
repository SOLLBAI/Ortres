#![allow(dead_code)]

//! Ported from `packages/provider-core/src/client.ts`.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderSettingsSchema {
    pub fields: HashMap<String, serde_json::Value>,
    #[serde(flatten)]
    #[serde(default)]
    pub extra: HashMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderEnvironmentField {
    pub name: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sensitive: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderIconGradient {
    pub x1: f64,
    pub y1: f64,
    pub x2: f64,
    pub y2: f64,
    pub stops: Vec<ProviderIconGradientStop>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderIconGradientStop {
    pub offset: f64,
    pub color: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderIconPathFill {
    pub light: String,
    pub dark: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderIconPath {
    pub d: String,
    #[serde(rename = "fillRule")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fill_rule: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fill: Option<ProviderIconPathFill>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gradient: Option<ProviderIconGradient>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderIcon {
    #[serde(rename = "viewBox")]
    pub view_box: String,
    pub fill: ProviderIconPathFill,
    pub paths: Vec<ProviderIconPath>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderClientDefinition {
    #[serde(rename = "driverKind")]
    pub driver_kind: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<ProviderIcon>,
    #[serde(rename = "modelFamilies")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_families: Option<Vec<String>>,
    #[serde(rename = "settingsSchema")]
    pub settings_schema: ProviderSettingsSchema,
    #[serde(rename = "environmentFields")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub environment_fields: Option<Vec<ProviderEnvironmentField>>,
    #[serde(rename = "hasDefaultInstance")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub has_default_instance: Option<bool>,
    #[serde(rename = "badgeLabel")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub badge_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub featured: Option<bool>,
    #[serde(rename = "acpRegistryAgentIds")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acp_registry_agent_ids: Option<Vec<String>>,
}

pub fn define_provider_client(definition: ProviderClientDefinition) -> ProviderClientDefinition {
    definition
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProviderClientRegistry {
    pub definitions: Vec<ProviderClientDefinition>,
    by_driver_kind: HashMap<String, ProviderClientDefinition>,
}

impl ProviderClientRegistry {
    pub fn get(&self, driver_kind: Option<&str>) -> Option<&ProviderClientDefinition> {
        match driver_kind {
            None => None,
            Some(kind) => self.by_driver_kind.get(kind),
        }
    }
}

pub fn make_provider_client_registry(
    definitions: Vec<ProviderClientDefinition>,
) -> Result<ProviderClientRegistry, String> {
    let mut by_driver_kind: HashMap<String, ProviderClientDefinition> = HashMap::new();
    for definition in &definitions {
        if by_driver_kind.contains_key(&definition.driver_kind) {
            return Err(format!(
                "Provider driver '{}' is defined more than once.",
                definition.driver_kind
            ));
        }
        by_driver_kind.insert(definition.driver_kind.clone(), definition.clone());
    }
    Ok(ProviderClientRegistry {
        definitions,
        by_driver_kind,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn empty_schema() -> ProviderSettingsSchema {
        ProviderSettingsSchema {
            fields: HashMap::new(),
            extra: HashMap::new(),
        }
    }

    fn make_definition(driver: &str) -> ProviderClientDefinition {
        ProviderClientDefinition {
            driver_kind: driver.to_string(),
            label: format!("{} label", driver),
            icon: None,
            model_families: None,
            settings_schema: empty_schema(),
            environment_fields: None,
            has_default_instance: None,
            badge_label: None,
            featured: None,
            acp_registry_agent_ids: None,
        }
    }

    #[test]
    fn define_provider_client_returns_same() {
        let def = make_definition("codex");
        let returned = define_provider_client(def.clone());
        assert_eq!(returned, def);
    }

    #[test]
    fn make_registry_stores_definitions() {
        let defs = vec![make_definition("codex"), make_definition("claude")];
        let registry = make_provider_client_registry(defs.clone()).unwrap();
        assert_eq!(registry.definitions.len(), 2);
        assert_eq!(registry.get(Some("codex")).unwrap().driver_kind, "codex");
        assert_eq!(registry.get(Some("claude")).unwrap().label, "claude label");
    }

    #[test]
    fn make_registry_get_none_for_undefined() {
        let defs = vec![make_definition("codex")];
        let registry = make_provider_client_registry(defs).unwrap();
        assert!(registry.get(None).is_none());
        assert!(registry.get(Some("unknown")).is_none());
    }

    #[test]
    fn make_registry_duplicate_throws() {
        let defs = vec![make_definition("codex"), make_definition("codex")];
        let err = make_provider_client_registry(defs).unwrap_err();
        assert_eq!(err, "Provider driver 'codex' is defined more than once.");
    }

    #[test]
    fn make_registry_with_empty() {
        let registry = make_provider_client_registry(vec![]).unwrap();
        assert!(registry.definitions.is_empty());
        assert!(registry.get(Some("any")).is_none());
    }

    #[test]
    fn provider_environment_field_optional() {
        let field = ProviderEnvironmentField {
            name: "api_key".to_string(),
            label: "API Key".to_string(),
            description: Some("desc".to_string()),
            placeholder: None,
            sensitive: Some(true),
        };
        assert_eq!(field.name, "api_key");
        assert_eq!(field.sensitive, Some(true));
    }

    #[test]
    fn provider_icon_gradient_stops() {
        let gradient = ProviderIconGradient {
            x1: 0.0,
            y1: 0.0,
            x2: 1.0,
            y2: 1.0,
            stops: vec![
                ProviderIconGradientStop {
                    offset: 0.0,
                    color: "#fff".to_string(),
                },
                ProviderIconGradientStop {
                    offset: 1.0,
                    color: "#000".to_string(),
                },
            ],
        };
        assert_eq!(gradient.stops.len(), 2);
        assert_eq!(gradient.x1, 0.0);
    }

    #[test]
    fn provider_client_definition_with_icon() {
        let icon = ProviderIcon {
            view_box: "0 0 24 24".to_string(),
            fill: ProviderIconPathFill {
                light: "#fff".to_string(),
                dark: "#000".to_string(),
            },
            paths: vec![ProviderIconPath {
                d: "M0 0".to_string(),
                fill_rule: Some("evenodd".to_string()),
                fill: None,
                gradient: None,
            }],
        };
        let def = ProviderClientDefinition {
            driver_kind: "codex".to_string(),
            label: "Codex".to_string(),
            icon: Some(icon),
            model_families: Some(vec!["Claude ".to_string()]),
            settings_schema: empty_schema(),
            environment_fields: None,
            has_default_instance: Some(true),
            badge_label: Some("beta".to_string()),
            featured: Some(false),
            acp_registry_agent_ids: Some(vec!["agent1".to_string()]),
        };
        assert_eq!(def.model_families.unwrap()[0], "Claude ");
        assert_eq!(def.has_default_instance, Some(true));
        assert_eq!(def.featured, Some(false));
    }
}

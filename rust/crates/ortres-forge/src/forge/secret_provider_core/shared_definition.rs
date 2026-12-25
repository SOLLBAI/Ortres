#![allow(dead_code, clippy::type_complexity)]
//! Secret provider definitions and registry, ported from
//! `packages/secret-provider-core/src/shared/definition.ts`.

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::Value;

/// `SecretProviderDefinition`.
pub struct SecretProviderDefinition<Config = Value> {
    pub kind: String,
    pub label: String,
    /// Rust stand-in for the Effect `Schema.Codec<Config, unknown>` config codec.
    pub config_schema: Arc<dyn Fn(&Value) -> Option<Config> + Send + Sync>,
    pub is_reference: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    pub reference_placeholder: String,
    pub invalid_reference_message: String,
}

impl<Config> Clone for SecretProviderDefinition<Config> {
    fn clone(&self) -> Self {
        Self {
            kind: self.kind.clone(),
            label: self.label.clone(),
            config_schema: Arc::clone(&self.config_schema),
            is_reference: Arc::clone(&self.is_reference),
            reference_placeholder: self.reference_placeholder.clone(),
            invalid_reference_message: self.invalid_reference_message.clone(),
        }
    }
}

/// `defineSecretProvider`.
pub fn define_secret_provider<Config>(
    definition: SecretProviderDefinition<Config>,
) -> SecretProviderDefinition<Config> {
    definition
}

/// `SecretProviderDefinitionRegistry`.
pub struct SecretProviderDefinitionRegistry {
    pub definitions: Vec<SecretProviderDefinition>,
    by_kind: HashMap<String, usize>,
}

impl SecretProviderDefinitionRegistry {
    /// `find` by kind.
    pub fn find(&self, kind: &str) -> Option<&SecretProviderDefinition> {
        self.by_kind
            .get(kind)
            .and_then(|index| self.definitions.get(*index))
    }
}

/// `makeSecretProviderDefinitionRegistry`: rejects duplicate kinds with the TS message.
pub fn make_secret_provider_definition_registry(
    definitions: Vec<SecretProviderDefinition>,
) -> Result<SecretProviderDefinitionRegistry, String> {
    let mut by_kind: HashMap<String, usize> = HashMap::new();
    for (index, definition) in definitions.iter().enumerate() {
        if by_kind.contains_key(&definition.kind) {
            return Err(format!(
                "Secret provider '{}' is defined more than once.",
                definition.kind
            ));
        }
        by_kind.insert(definition.kind.clone(), index);
    }
    Ok(SecretProviderDefinitionRegistry {
        definitions,
        by_kind,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    fn definition(kind: &str) -> SecretProviderDefinition {
        SecretProviderDefinition {
            kind: kind.to_owned(),
            label: "SecretProvider".to_owned(),
            config_schema: Arc::new(|value: &Value| value.is_object().then(|| value.clone())),
            is_reference: Arc::new(|reference: &str| !reference.is_empty()),
            reference_placeholder: "reference".to_owned(),
            invalid_reference_message: "invalid".to_owned(),
        }
    }

    #[test]
    fn define_secret_provider_returns_the_definition_unchanged() {
        let provider = define_secret_provider(definition("SecretProviderKind"));
        assert_eq!(provider.kind, "SecretProviderKind");
        assert_eq!(provider.label, "SecretProvider");
        assert!((provider.is_reference)("reference"));
        assert_eq!((provider.config_schema)(&json!({})), Some(json!({})));
    }

    #[test]
    fn registry_finds_definitions_by_kind_and_misses_unknown_kinds() {
        let registry = make_secret_provider_definition_registry(vec![
            definition("Vault"),
            definition("Other"),
        ])
        .expect("registry");
        assert_eq!(registry.definitions.len(), 2);
        assert_eq!(
            registry.find("Vault").map(|item| item.kind.as_str()),
            Some("Vault")
        );
        assert_eq!(
            registry.find("Other").map(|item| item.kind.as_str()),
            Some("Other")
        );
        assert!(registry.find("Missing").is_none());
    }

    #[test]
    fn registry_rejects_duplicate_kinds_with_the_ts_message() {
        let error = make_secret_provider_definition_registry(vec![
            definition("SecretProviderKind"),
            definition("SecretProviderKind"),
        ])
        .err()
        .expect("duplicate error");
        assert_eq!(
            error,
            "Secret provider 'SecretProviderKind' is defined more than once."
        );
    }

    #[test]
    fn empty_registry_finds_nothing() {
        let registry =
            make_secret_provider_definition_registry(Vec::new()).expect("empty registry");
        assert!(registry.definitions.is_empty());
        assert!(registry.find("SecretProviderKind").is_none());
    }
}

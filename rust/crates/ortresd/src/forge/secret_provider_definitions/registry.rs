#![allow(dead_code)]

//! Ported from `packages/secret-provider-definitions/src/registry.ts`.

use std::sync::{Arc, LazyLock};

use serde_json::Value;

use crate::forge::secret_provider_onepassword::shared_definition::definition as one_password_definition;
use crate::shared_definition::{
    SecretProviderDefinition, SecretProviderDefinitionRegistry,
    make_secret_provider_definition_registry,
};

/// `builtInSecretProviderDefinitions`.
#[allow(non_upper_case_globals)]
pub static built_in_secret_provider_definitions: LazyLock<
    Result<SecretProviderDefinitionRegistry, String>,
> = LazyLock::new(|| {
    let definition = &*one_password_definition;
    let config_schema = Arc::clone(&definition.config_schema);
    let value_definition = SecretProviderDefinition {
        kind: definition.kind.clone(),
        label: definition.label.clone(),
        config_schema: Arc::new(move |value: &Value| {
            config_schema(value).and_then(|config| serde_json::to_value(config).ok())
        }),
        is_reference: Arc::clone(&definition.is_reference),
        reference_placeholder: definition.reference_placeholder.clone(),
        invalid_reference_message: definition.invalid_reference_message.clone(),
    };
    make_secret_provider_definition_registry(vec![value_definition])
});

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    #[test]
    fn registry_contains_the_built_in_one_password_definition() {
        let registry = built_in_secret_provider_definitions
            .as_ref()
            .expect("built-in registry");
        assert_eq!(registry.definitions.len(), 1);
        let definition = registry
            .find("one_password")
            .expect("one_password definition");
        assert_eq!(definition.kind, "one_password");
        assert_eq!(definition.label, "1Password");
    }

    #[test]
    fn built_in_definition_keeps_one_password_reference_and_config_behavior() {
        let registry = built_in_secret_provider_definitions
            .as_ref()
            .expect("built-in registry");
        let definition = registry
            .find("one_password")
            .expect("one_password definition");
        assert!((definition.is_reference)("op://Private/OpenAI/credential"));
        assert!(!(definition.is_reference)("--help"));
        assert_eq!(
            (definition.config_schema)(&json!({ "account": "my-account" })),
            Some(json!({ "account": "my-account" }))
        );
        assert_eq!((definition.config_schema)(&json!({})), None);
    }
}

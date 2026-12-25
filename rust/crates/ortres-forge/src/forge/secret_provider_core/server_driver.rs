#![allow(dead_code, clippy::type_complexity)]
//! Secret provider driver definitions, ported from
//! `packages/secret-provider-core/src/server/driver.ts`.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::Value;

/// `SecretProviderDriverServices`: ChildProcessSpawner | FileSystem | SecureRandom.
/// A driver builds anything else it needs itself, so this is only the marker bound.
pub trait SecretProviderDriverServices: Send + Sync {}

impl<T: Send + Sync> SecretProviderDriverServices for T {}

/// `SecretProviderDefinition` from `../shared/definition.ts`.
pub struct SecretProviderDefinition {
    pub kind: String,
    pub label: String,
    /// Rust stand-in for the codec used by `Schema.is(definition.configSchema)`.
    pub config_schema: Arc<dyn Fn(&Value) -> Option<Value> + Send + Sync>,
    pub is_reference: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    pub reference_placeholder: String,
    pub invalid_reference_message: String,
}

impl Clone for SecretProviderDefinition {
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

type DriverReadFuture = Pin<Box<dyn Future<Output = Vec<Option<String>>> + Send>>;
type DriverRead = Arc<dyn Fn(&Value, &[String]) -> DriverReadFuture + Send + Sync>;

/// `SecretProviderDriver`.
pub struct SecretProviderDriver {
    pub kind: String,
    pub definition: SecretProviderDefinition,
    /// Values in input order; `None` (`undefined`) marks a reference that could not be read.
    pub read: DriverRead,
}

/// `defineSecretProviderDriver`: validates `config` with the definition's config schema before
/// delegating to the driver's read; an invalid config answers `None` for every reference.
pub fn define_secret_provider_driver(
    kind: String,
    definition: SecretProviderDefinition,
    read: DriverRead,
) -> SecretProviderDriver {
    let is_config = Arc::clone(&definition.config_schema);
    let driver_read = Arc::clone(&read);
    SecretProviderDriver {
        kind,
        definition,
        read: Arc::new(move |config: &Value, references: &[String]| {
            let references = references.to_vec();
            if (is_config)(config).is_some() {
                let driver_read = Arc::clone(&driver_read);
                let config = config.clone();
                Box::pin(async move { driver_read(&config, &references).await })
            } else {
                let count = references.len();
                Box::pin(async move { vec![None; count] })
            }
        }),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;
    use std::sync::Mutex;

    type Calls = Arc<Mutex<Vec<(Value, Vec<String>)>>>;

    fn definition() -> SecretProviderDefinition {
        SecretProviderDefinition {
            kind: "vault".to_owned(),
            label: "Vault".to_owned(),
            config_schema: Arc::new(|value: &Value| {
                value.as_str().map(|text| Value::String(text.to_owned()))
            }),
            is_reference: Arc::new(|reference: &str| reference.starts_with("vault:")),
            reference_placeholder: "vault:path/to/secret".to_owned(),
            invalid_reference_message: "Reference must start with vault:".to_owned(),
        }
    }

    fn driver() -> (SecretProviderDriver, Calls) {
        let calls: Calls = Arc::new(Mutex::new(Vec::new()));
        let calls_for_read = Arc::clone(&calls);
        let read: DriverRead = Arc::new(move |config: &Value, references: &[String]| {
            calls_for_read
                .lock()
                .unwrap()
                .push((config.clone(), references.to_vec()));
            let values: Vec<Option<String>> = references
                .iter()
                .map(|reference| {
                    if reference == "vault:missing" {
                        None
                    } else {
                        Some(format!("{reference}-secret"))
                    }
                })
                .collect();
            Box::pin(async move { values })
        });
        (
            define_secret_provider_driver("vault".to_owned(), definition(), read),
            calls,
        )
    }

    #[tokio::test]
    async fn valid_config_delegates_to_the_driver_read_in_order() {
        let (driver, calls) = driver();
        let values = (driver.read)(
            &json!("config"),
            &["vault:one".to_owned(), "vault:missing".to_owned()],
        )
        .await;
        assert_eq!(values, vec![Some("vault:one-secret".to_owned()), None]);
        assert_eq!(
            *calls.lock().unwrap(),
            vec![(
                json!("config"),
                vec!["vault:one".to_owned(), "vault:missing".to_owned()]
            )]
        );
    }

    #[tokio::test]
    async fn invalid_config_skips_the_driver_read_and_answers_none_for_each_reference() {
        let (driver, calls) = driver();
        let values = (driver.read)(
            &json!(42),
            &["vault:one".to_owned(), "vault:two".to_owned()],
        )
        .await;
        assert_eq!(values, vec![None, None]);
        assert!(calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn valid_config_with_no_references_still_delegates() {
        let (driver, calls) = driver();
        let values = (driver.read)(&json!("config"), &[]).await;
        assert_eq!(values, Vec::<Option<String>>::new());
        assert_eq!(*calls.lock().unwrap(), vec![(json!("config"), Vec::new())]);
    }

    #[test]
    fn keeps_the_driver_kind_and_definition_fields() {
        let (driver, _) = driver();
        assert_eq!(driver.kind, "vault");
        assert_eq!(driver.definition.kind, "vault");
        assert_eq!(driver.definition.label, "Vault");
        assert_eq!(
            driver.definition.reference_placeholder,
            "vault:path/to/secret"
        );
        assert_eq!(
            driver.definition.invalid_reference_message,
            "Reference must start with vault:"
        );
        assert!((driver.definition.is_reference)("vault:path"));
        assert!(!(driver.definition.is_reference)("other:path"));
    }

    #[test]
    fn service_marker_applies_to_driver_dependencies() {
        fn assert_services<T: SecretProviderDriverServices>() {}
        assert_services::<()>();
    }
}

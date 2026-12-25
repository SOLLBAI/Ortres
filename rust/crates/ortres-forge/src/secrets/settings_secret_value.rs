#![allow(dead_code)]
//! Settings secret resolution, ported from
//! `apps/server/src/secrets/settingsSecretValue.ts`.

use serde_json::{Map, Value};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretReference {
    pub provider: String,
    pub reference: String,
}

/// `SettingsSecretValue` from `packages/contracts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsSecretValue {
    Literal(String),
    Reference(SecretReference),
}

/// `SettingsSecretUnresolvedError` from `packages/contracts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsSecretUnresolvedError {
    pub provider: String,
}

impl SettingsSecretUnresolvedError {
    pub fn message(&self) -> String {
        format!(
            "Could not read the credential from the secret provider \"{}\". Unlock or fix it in Settings, then try again.",
            self.provider
        )
    }
}

/// `SettingsSecretSlot` / the internal `SecretReferenceField` and `SettingsSecretReference` shapes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretReferenceField {
    pub field: String,
    pub keyed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsSecretReference {
    pub field: String,
    pub key: Option<String>,
    pub reference: SecretReference,
}

/// `SecretResolver["Service"]` from `@ortres/secret-provider-core`.
#[allow(async_fn_in_trait)]
pub trait SecretResolver {
    async fn read(&self, references: &[SecretReference]) -> Vec<Option<String>>;
    async fn label(&self, provider: &str) -> String;
}

/// The references as the shared resolver spells them.
pub fn to_resolver_references(
    references: &[SecretReference],
) -> Vec<crate::server_secret_resolver::SecretReference> {
    references
        .iter()
        .map(|reference| crate::server_secret_resolver::SecretReference {
            provider: reference.provider.clone(),
            reference: reference.reference.clone(),
        })
        .collect()
}

impl SecretResolver for crate::server_secret_resolver::SecretResolver {
    async fn read(&self, references: &[SecretReference]) -> Vec<Option<String>> {
        crate::server_secret_resolver::SecretResolver::read(
            self,
            &to_resolver_references(references),
            false,
        )
        .await
    }

    async fn label(&self, provider: &str) -> String {
        crate::server_secret_resolver::SecretResolver::label(self, provider)
    }
}

fn is_js_space(ch: char) -> bool {
    matches!(
        ch,
        '\u{0009}'..='\u{000D}'
            | '\u{0020}'
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
            | '\u{FEFF}'
    )
}

fn js_trim(value: &str) -> &str {
    value.trim_matches(is_js_space)
}

fn valid_provider_slug(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes
        .first()
        .is_some_and(|byte| byte.is_ascii_alphanumeric())
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

pub fn is_secret_reference(value: &Value) -> Option<SecretReference> {
    let object = value.as_object()?;
    let provider = object.get("provider")?.as_str()?;
    let reference = object.get("reference")?.as_str()?;
    let provider_trimmed = js_trim(provider);
    if provider_trimmed.is_empty()
        || provider_trimmed.encode_utf16().count() > 64
        || !valid_provider_slug(provider_trimmed)
    {
        return None;
    }
    let reference_trimmed = js_trim(reference);
    if reference_trimmed.is_empty()
        || reference_trimmed.encode_utf16().count() > 1024
        || reference_trimmed.contains('\r')
        || reference_trimmed.contains('\n')
    {
        return None;
    }
    Some(SecretReference {
        provider: provider.to_owned(),
        reference: reference.to_owned(),
    })
}

pub fn secret_references_in_settings(
    schema: &[SecretReferenceField],
    settings: &Value,
) -> Vec<SettingsSecretReference> {
    let Some(values) = settings.as_object() else {
        return Vec::new();
    };
    let mut pending = Vec::new();
    for spec in schema {
        let value = values.get(&spec.field);
        if !spec.keyed {
            if let Some(reference) = value.and_then(is_secret_reference) {
                pending.push(SettingsSecretReference {
                    field: spec.field.clone(),
                    key: None,
                    reference,
                });
            }
            continue;
        }
        let Some(record) = value.and_then(Value::as_object) else {
            continue;
        };
        for (key, entry) in record {
            if let Some(reference) = is_secret_reference(entry) {
                pending.push(SettingsSecretReference {
                    field: spec.field.clone(),
                    key: Some(key.clone()),
                    reference,
                });
            }
        }
    }
    pending
}

pub fn with_settings_secrets(
    settings: &Value,
    slots: &[(String, Option<String>, String)],
) -> Value {
    let mut next: Map<String, Value> = match settings.as_object() {
        Some(object) => object.clone(),
        None => return settings.clone(),
    };
    for (field, key, value) in slots {
        match key {
            None => {
                next.insert(field.clone(), Value::String(value.clone()));
            }
            Some(key) => {
                let mut record: Map<String, Value> = next
                    .get(field)
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                record.insert(key.clone(), Value::String(value.clone()));
                next.insert(field.clone(), Value::Object(record));
            }
        }
    }
    Value::Object(next)
}

/// `resolveSettingsSecrets`: replaces declared `SettingsSecretValue` reference slots with the
/// secrets they name, read in one batch; unread or blank secrets keep their reference.
pub async fn resolve_settings_secrets<R: SecretResolver>(
    resolver: &R,
    schema: &[SecretReferenceField],
    settings: &Value,
) -> Value {
    let pending = secret_references_in_settings(schema, settings);
    if pending.is_empty() {
        return settings.clone();
    }
    let references: Vec<SecretReference> =
        pending.iter().map(|slot| slot.reference.clone()).collect();
    let values = resolver.read(&references).await;
    let slots: Vec<(String, Option<String>, String)> = pending
        .into_iter()
        .enumerate()
        .filter_map(|(index, slot)| {
            let value = values.get(index)?.clone()?;
            if js_trim(&value).is_empty() {
                None
            } else {
                Some((slot.field, slot.key, value))
            }
        })
        .collect();
    with_settings_secrets(settings, &slots)
}

/// `requireSettingsSecret`: a literal passes through; a reference reads its secret, or fails with
/// `SettingsSecretUnresolvedError` when unread or blank.
pub async fn require_settings_secret<R: SecretResolver>(
    resolver: &R,
    value: SettingsSecretValue,
) -> Result<String, SettingsSecretUnresolvedError> {
    let reference = match value {
        SettingsSecretValue::Literal(literal) => return Ok(literal),
        SettingsSecretValue::Reference(reference) => reference,
    };
    let values = resolver.read(std::slice::from_ref(&reference)).await;
    let secret = values.first().and_then(|value| value.clone());
    match secret {
        Some(secret) if !js_trim(&secret).is_empty() => Ok(secret),
        _ => Err(SettingsSecretUnresolvedError {
            provider: resolver.label(&reference.provider).await,
        }),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;
    use std::collections::HashMap;
    use std::sync::Mutex;

    struct MockResolver {
        values: HashMap<String, Option<String>>,
        labels: HashMap<String, String>,
        reads: Mutex<Vec<Vec<SecretReference>>>,
    }

    impl MockResolver {
        fn new(values: &[((&str, &str), Option<&str>)]) -> Self {
            Self {
                values: values
                    .iter()
                    .map(|((provider, reference), value)| {
                        (
                            format!("{provider}\u{0000}{reference}"),
                            value.map(str::to_owned),
                        )
                    })
                    .collect(),
                labels: HashMap::new(),
                reads: Mutex::new(Vec::new()),
            }
        }

        fn with_label(mut self, provider: &str, label: &str) -> Self {
            self.labels.insert(provider.to_owned(), label.to_owned());
            self
        }

        fn reads(&self) -> Vec<Vec<SecretReference>> {
            self.reads.lock().unwrap().clone()
        }
    }

    impl SecretResolver for MockResolver {
        async fn read(&self, references: &[SecretReference]) -> Vec<Option<String>> {
            self.reads.lock().unwrap().push(references.to_vec());
            references
                .iter()
                .map(|reference| {
                    self.values
                        .get(&format!(
                            "{}\u{0000}{}",
                            reference.provider, reference.reference
                        ))
                        .cloned()
                        .flatten()
                })
                .collect()
        }

        async fn label(&self, provider: &str) -> String {
            self.labels
                .get(provider)
                .cloned()
                .unwrap_or_else(|| provider.to_owned())
        }
    }

    fn field(field: &str, keyed: bool) -> SecretReferenceField {
        SecretReferenceField {
            field: field.to_owned(),
            keyed,
        }
    }

    fn reference_value(provider: &str, reference: &str) -> Value {
        json!({"provider": provider, "reference": reference})
    }

    fn reference(provider: &str, path: &str) -> SecretReference {
        SecretReference {
            provider: provider.to_owned(),
            reference: path.to_owned(),
        }
    }

    #[tokio::test]
    async fn resolve_returns_settings_unchanged_without_declared_references() {
        let resolver = MockResolver::new(&[]);
        let settings = json!({"apiKey": "literal", "other": {"provider": "v", "reference": "r"}});
        let result =
            resolve_settings_secrets(&resolver, &[field("apiKey", false)], &settings).await;
        assert_eq!(result, settings);
        let result = resolve_settings_secrets(&resolver, &[], &settings).await;
        assert_eq!(result, settings);
        assert!(resolver.reads().is_empty());
    }

    #[tokio::test]
    async fn resolve_replaces_a_field_reference_in_one_batch() {
        let resolver = MockResolver::new(&[(("vault", "api-key"), Some("secret-value"))]);
        let settings = json!({
            "apiKey": reference_value("vault", "api-key"),
            "other": "kept",
        });
        let result =
            resolve_settings_secrets(&resolver, &[field("apiKey", false)], &settings).await;
        assert_eq!(result, json!({"apiKey": "secret-value", "other": "kept"}));
        assert_eq!(resolver.reads(), vec![vec![reference("vault", "api-key")]]);
    }

    #[tokio::test]
    async fn resolve_replaces_only_references_in_keyed_record_slots() {
        let resolver = MockResolver::new(&[
            (("vault", "one"), Some("secret-1")),
            (("vault", "three"), Some("   ")),
        ]);
        let settings = json!({
            "credentials": {
                "one": reference_value("vault", "one"),
                "two": "literal",
                "three": reference_value("vault", "three"),
            },
        });
        let result =
            resolve_settings_secrets(&resolver, &[field("credentials", true)], &settings).await;
        assert_eq!(
            result,
            json!({
                "credentials": {
                    "one": "secret-1",
                    "two": "literal",
                    "three": {"provider": "vault", "reference": "three"},
                },
            })
        );
        assert_eq!(
            resolver.reads(),
            vec![vec![reference("vault", "one"), reference("vault", "three")]]
        );
    }

    #[tokio::test]
    async fn resolve_keeps_non_blank_value_and_drops_missing_or_blank_values() {
        let resolver = MockResolver::new(&[
            (("vault", "spaced"), Some(" token ")),
            (("vault", "blank"), Some("   ")),
            (("vault", "missing"), None),
        ]);
        let settings = json!({
            "a": reference_value("vault", "spaced"),
            "b": reference_value("vault", "blank"),
            "c": reference_value("vault", "missing"),
        });
        let schema = [field("a", false), field("b", false), field("c", false)];
        let result = resolve_settings_secrets(&resolver, &schema, &settings).await;
        assert_eq!(
            result,
            json!({
                "a": " token ",
                "b": {"provider": "vault", "reference": "blank"},
                "c": {"provider": "vault", "reference": "missing"},
            })
        );
    }

    #[tokio::test]
    async fn require_returns_literals_without_reading() {
        let resolver = MockResolver::new(&[]);
        let result = require_settings_secret(
            &resolver,
            SettingsSecretValue::Literal("literal-token".to_owned()),
        )
        .await;
        assert_eq!(result, Ok("literal-token".to_owned()));
        assert!(resolver.reads().is_empty());
    }

    #[tokio::test]
    async fn require_reads_a_reference_secret() {
        let resolver = MockResolver::new(&[(("vault", "api-key"), Some("resolved-token"))]);
        let result = require_settings_secret(
            &resolver,
            SettingsSecretValue::Reference(reference("vault", "api-key")),
        )
        .await;
        assert_eq!(result, Ok("resolved-token".to_owned()));
        assert_eq!(resolver.reads(), vec![vec![reference("vault", "api-key")]]);
    }

    #[tokio::test]
    async fn require_fails_when_the_secret_is_missing() {
        let resolver =
            MockResolver::new(&[(("vault", "api-key"), None)]).with_label("vault", "Work Vault");
        let error = require_settings_secret(
            &resolver,
            SettingsSecretValue::Reference(reference("vault", "api-key")),
        )
        .await;
        assert_eq!(
            error,
            Err(SettingsSecretUnresolvedError {
                provider: "Work Vault".to_owned(),
            })
        );
        assert_eq!(
            error.unwrap_err().message(),
            "Could not read the credential from the secret provider \"Work Vault\". Unlock or fix it in Settings, then try again."
        );
    }

    #[tokio::test]
    async fn require_fails_when_the_secret_is_blank_and_uses_the_provider_id_fallback() {
        let resolver = MockResolver::new(&[(("vault", "api-key"), Some("  "))]);
        let error = require_settings_secret(
            &resolver,
            SettingsSecretValue::Reference(reference("vault", "api-key")),
        )
        .await;
        assert_eq!(
            error,
            Err(SettingsSecretUnresolvedError {
                provider: "vault".to_owned(),
            })
        );
    }

    #[test]
    fn secret_reference_validation_matches_the_contract_shapes() {
        assert_eq!(
            is_secret_reference(&reference_value("vault", "path/to/key")),
            Some(reference("vault", "path/to/key"))
        );
        assert_eq!(
            is_secret_reference(&json!({"provider": "vault", "reference": " "})),
            None
        );
        assert_eq!(
            is_secret_reference(&json!({"provider": " vault", "reference": "x"})),
            Some(reference(" vault", "x"))
        );
        assert_eq!(is_secret_reference(&json!("literal")), None);
    }
}

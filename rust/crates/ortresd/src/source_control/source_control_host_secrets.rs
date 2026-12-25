#![allow(dead_code, async_fn_in_trait)]

//! Port of `apps/server/src/sourceControl/sourceControlHostSecrets.ts`.

use serde_json::{Map, Value};

use crate::server_secret_resolver::{self, SecretResolver};
use crate::settings_plain::js_trim;
use crate::settings_secret_value::{
    self, SecretReference, SecretReferenceField, is_secret_reference, resolve_settings_secrets,
    secret_references_in_settings,
};

/// Each host kind with secret settings, in definition order: the fields stored as secrets, then
/// the `(field, keyed by server host)` slots that accept a secret provider reference.
type HostSecretSchema = (
    &'static str,
    &'static [&'static str],
    &'static [(&'static str, bool)],
);

const HOST_SECRET_SCHEMAS: [HostSecretSchema; 4] = [
    ("github", &["tokens", "signIns"], &[("tokens", true)]),
    ("gitcafe", &["token"], &[("token", false)]),
    (
        "tanstack-source",
        &["tokens", "signIns"],
        &[("tokens", true)],
    ),
    (
        "bitbucket",
        &["accessToken", "apiToken"],
        &[("accessToken", false), ("apiToken", false)],
    ),
];

/// `SOURCE_CONTROL_HOST_SECRET_FIELDS.get(kind)`.
pub fn source_control_host_secret_fields(kind: &str) -> Option<&'static [&'static str]> {
    HOST_SECRET_SCHEMAS
        .iter()
        .find(|(schema_kind, _, _)| *schema_kind == kind)
        .map(|(_, fields, _)| *fields)
}

fn reference_fields(slots: &[(&str, bool)]) -> Vec<SecretReferenceField> {
    slots
        .iter()
        .map(|(field, keyed)| SecretReferenceField {
            field: (*field).to_owned(),
            keyed: *keyed,
        })
        .collect()
}

fn server_host_key(server_host: &str) -> String {
    js_trim(server_host).to_lowercase()
}

/// `SourceControlHostSecretSlot`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceControlHostSecretSlot {
    pub kind: String,
    pub field: String,
    pub server_host: Option<String>,
}

/// `sourceControlHostSecretName`: the secret store entry for one slot; names stay stable across
/// releases.
pub fn source_control_host_secret_name(slot: &SourceControlHostSecretSlot) -> String {
    let encode = crate::auth_utils::base64_url_encode;
    let base = format!(
        "source-control-{}-{}",
        encode(&slot.kind),
        encode(&slot.field)
    );
    match &slot.server_host {
        None => base,
        Some(host) => format!("{base}-{}", encode(&server_host_key(host))),
    }
}

/// `readSecretFieldValues`: the literal values of one field, by server host.
pub fn read_secret_field_values(value: &Value) -> Vec<(Option<String>, String)> {
    match value {
        Value::String(text) => vec![(None, text.clone())],
        Value::Object(entries) if is_secret_reference(value).is_none() => entries
            .iter()
            .filter_map(|(server_host, entry)| {
                entry
                    .as_str()
                    .map(|text| (Some(server_host_key(server_host)), text.to_owned()))
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// `writeSecretFieldValues`: `original` with its literal values replaced, references kept.
pub fn write_secret_field_values(original: &Value, values: &[(Option<String>, String)]) -> Value {
    if original.is_string() {
        let first = values.first().map(|(_, value)| value.clone());
        return Value::String(first.unwrap_or_default());
    }
    if is_secret_reference(original).is_some() {
        return original.clone();
    }
    let mut next = Map::new();
    if let Value::Object(entries) = original {
        for (server_host, entry) in entries {
            if is_secret_reference(entry).is_some() {
                next.insert(server_host_key(server_host), entry.clone());
            }
        }
    }
    for (server_host, value) in values {
        next.insert(
            server_host.clone().unwrap_or_default(),
            Value::String(value.clone()),
        );
    }
    Value::Object(next)
}

/// `collectSourceControlHostSecretReferences`: every secret provider reference held in any host
/// kind's credential fields.
pub fn collect_source_control_host_secret_references(hosts: &Value) -> Vec<SecretReference> {
    HOST_SECRET_SCHEMAS
        .iter()
        .flat_map(|(kind, _, slots)| {
            hosts
                .get(*kind)
                .map(|fields| secret_references_in_settings(&reference_fields(slots), fields))
                .unwrap_or_default()
        })
        .map(|slot| slot.reference)
        .collect()
}

/// `resolveSourceControlHostSecrets`: replaces each reference in one host kind's credential fields
/// with the secret it names.
pub async fn resolve_source_control_host_secrets<R: settings_secret_value::SecretResolver>(
    resolver: &R,
    hosts: &Value,
    kind: &str,
) -> Value {
    let schema = HOST_SECRET_SCHEMAS
        .iter()
        .find(|(schema_kind, _, _)| *schema_kind == kind);
    let (Some((_, _, slots)), Some(fields)) = (schema, hosts.get(kind)) else {
        return hosts.clone();
    };
    let resolved = resolve_settings_secrets(resolver, &reference_fields(slots), fields).await;
    let mut next = hosts.clone();
    if let Some(slot) = next.get_mut(kind) {
        *slot = resolved;
    }
    next
}

fn entries(value: Option<&Value>) -> Box<dyn Iterator<Item = &Value> + '_> {
    match value {
        Some(Value::Object(object)) => Box::new(object.values()),
        Some(Value::Array(items)) => Box::new(items.iter()),
        _ => Box::new(std::iter::empty()),
    }
}

/// Every reference in the settings that hold one, outside `sourceControlHosts` field by field as
/// the TS collectors read them.
fn settings_secret_references(settings: &Value) -> Vec<SecretReference> {
    let mut references = settings
        .get("sourceControlHosts")
        .map(collect_source_control_host_secret_references)
        .unwrap_or_default();
    for (collection, field) in [
        ("usageLimitSources", "managementKey"),
        ("inferenceServers", "apiKey"),
        ("textGenerators", "apiKey"),
        ("easDeviceHosts", "accessToken"),
        ("simlockDeviceHosts", "agentToken"),
    ] {
        references.extend(
            entries(settings.get(collection))
                .filter_map(|entry| entry.get(field))
                .filter_map(is_secret_reference),
        );
    }
    references
        .extend(entries(settings.get("cloudSpeechCredentials")).filter_map(is_secret_reference));
    references
}

/// The `invalidate` half of the secret resolver.
pub trait InvalidateSecrets {
    async fn invalidate(&self, references: Option<&[SecretReference]>);
}

impl InvalidateSecrets for SecretResolver {
    async fn invalidate(&self, references: Option<&[SecretReference]>) {
        let references = references.map(to_resolver_references);
        SecretResolver::invalidate(self, references.as_deref()).await;
    }
}

fn to_resolver_references(
    references: &[SecretReference],
) -> Vec<server_secret_resolver::SecretReference> {
    references
        .iter()
        .map(|reference| server_secret_resolver::SecretReference {
            provider: reference.provider.clone(),
            reference: reference.reference.clone(),
        })
        .collect()
}

impl settings_secret_value::SecretResolver for SecretResolver {
    async fn read(&self, references: &[SecretReference]) -> Vec<Option<String>> {
        SecretResolver::read(self, &to_resolver_references(references), false).await
    }

    async fn label(&self, provider: &str) -> String {
        SecretResolver::label(self, provider)
    }
}

/// `invalidateSettingsSecrets`: `None` settings (unreadable) clear every cached secret, so a
/// refresh never keeps a stale one.
pub async fn invalidate_settings_secrets<R: InvalidateSecrets>(
    resolver: &R,
    settings: Option<&Value>,
) {
    let references = settings.map(settings_secret_references);
    resolver.invalidate(references.as_deref()).await;
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::HashMap;
    use std::sync::Mutex;

    fn source(reference: &str) -> Value {
        json!({ "provider": "homelab", "reference": reference })
    }

    fn reference(reference: &str) -> SecretReference {
        SecretReference {
            provider: "homelab".to_owned(),
            reference: reference.to_owned(),
        }
    }

    fn hosts() -> Value {
        json!({
            "bitbucket": { "email": "me@example.test", "accessToken": source("bitbucket#token") },
            "gitcafe": { "token": source("missing#token") },
            "github": { "tokens": { "github.com": "ghp_literal" } },
        })
    }

    fn per_host_hosts() -> Value {
        json!({
            "github": {
                "tokens": { "github.com": source("github#token"), "ghe.acme.test": "ghp_literal" },
            },
        })
    }

    #[derive(Default)]
    struct CountingResolver {
        reads: Mutex<Vec<String>>,
    }

    impl settings_secret_value::SecretResolver for CountingResolver {
        async fn read(&self, references: &[SecretReference]) -> Vec<Option<String>> {
            references
                .iter()
                .map(|reference| {
                    self.reads
                        .lock()
                        .expect("lock")
                        .push(reference.reference.clone());
                    match reference.reference.as_str() {
                        "bitbucket#token" => Some("bb_from_provider".to_owned()),
                        "github#token" => Some("ghp_from_provider".to_owned()),
                        _ => None,
                    }
                })
                .collect()
        }

        async fn label(&self, provider: &str) -> String {
            provider.to_owned()
        }
    }

    impl CountingResolver {
        fn reads(&self) -> Vec<String> {
            self.reads.lock().expect("lock").clone()
        }
    }

    #[tokio::test]
    async fn replaces_only_the_requested_kinds_credential_references() {
        let resolver = CountingResolver::default();
        let resolved = resolve_source_control_host_secrets(&resolver, &hosts(), "bitbucket").await;
        let mut expected = hosts();
        expected["bitbucket"]["accessToken"] = json!("bb_from_provider");
        assert_eq!(resolved, expected);
        assert_eq!(resolver.reads(), ["bitbucket#token"]);
    }

    #[tokio::test]
    async fn keeps_a_reference_the_provider_cannot_read() {
        let resolver = CountingResolver::default();
        let resolved = resolve_source_control_host_secrets(&resolver, &hosts(), "gitcafe").await;
        assert_eq!(
            resolved["gitcafe"],
            json!({ "token": source("missing#token") })
        );
        assert_eq!(resolver.reads(), ["missing#token"]);
    }

    #[tokio::test]
    async fn leaves_the_resolver_unused_for_a_kind_without_a_reference() {
        let resolver = CountingResolver::default();
        let resolved = resolve_source_control_host_secrets(&resolver, &hosts(), "github").await;
        assert_eq!(resolved, hosts());
        assert!(resolver.reads().is_empty());
    }

    #[tokio::test]
    async fn replaces_a_per_host_token_reference_and_keeps_the_literal_beside_it() {
        let resolver = CountingResolver::default();
        let resolved =
            resolve_source_control_host_secrets(&resolver, &per_host_hosts(), "github").await;
        assert_eq!(
            resolved,
            json!({ "github": { "tokens": {
                "github.com": "ghp_from_provider",
                "ghe.acme.test": "ghp_literal",
            } } })
        );
        assert_eq!(resolver.reads(), ["github#token"]);
    }

    #[test]
    fn collects_the_references_held_in_credential_fields_and_skips_literals() {
        assert_eq!(
            collect_source_control_host_secret_references(&hosts()),
            [reference("missing#token"), reference("bitbucket#token")]
        );
        assert_eq!(
            collect_source_control_host_secret_references(&per_host_hosts()),
            [reference("github#token")]
        );
        assert!(
            collect_source_control_host_secret_references(&json!({
                "bitbucket": { "accessToken": "literal" },
                "github": { "tokens": { "github.com": "ghp_literal" } },
            }))
            .is_empty()
        );
    }

    struct CachingResolver {
        current: Mutex<&'static str>,
        cache: Mutex<HashMap<String, &'static str>>,
    }

    impl settings_secret_value::SecretResolver for CachingResolver {
        async fn read(&self, references: &[SecretReference]) -> Vec<Option<String>> {
            let current = *self.current.lock().expect("lock");
            let mut cache = self.cache.lock().expect("lock");
            references
                .iter()
                .map(|reference| {
                    let value = cache.entry(reference.reference.clone()).or_insert(current);
                    Some((*value).to_owned())
                })
                .collect()
        }

        async fn label(&self, provider: &str) -> String {
            provider.to_owned()
        }
    }

    impl InvalidateSecrets for CachingResolver {
        async fn invalidate(&self, references: Option<&[SecretReference]>) {
            let mut cache = self.cache.lock().expect("lock");
            match references {
                None => cache.clear(),
                Some(references) => {
                    for reference in references {
                        cache.remove(&reference.reference);
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn reads_a_collected_reference_again_once_it_is_invalidated() {
        let keys = [
            "cliproxy#key",
            "inference#key",
            "voice#key",
            "expo#token",
            "simlock#token",
        ];
        let resolver = CachingResolver {
            current: Mutex::new("stale"),
            cache: Mutex::new(keys.map(|key| (key.to_owned(), "stale")).into()),
        };
        let read = async || {
            resolve_source_control_host_secrets(&resolver, &hosts(), "bitbucket").await["bitbucket"]
                ["accessToken"]
                .clone()
        };
        assert_eq!(read().await, json!("stale"));
        *resolver.current.lock().expect("lock") = "rotated";
        let settings = json!({
            "sourceControlHosts": hosts(),
            "cloudSpeechCredentials": { "openai": source("voice#key"), "xai": "", "openrouter": "" },
            "usageLimitSources": {
                "referenced": { "managementKey": source("cliproxy#key") },
                "literal": { "managementKey": "plain-key" },
            },
            "inferenceServers": { "rtx": { "apiKey": source("inference#key") } },
            "textGenerators": {},
            "easDeviceHosts": [{ "accessToken": source("expo#token") }],
            "simlockDeviceHosts": [{ "agentToken": source("simlock#token") }],
        });
        invalidate_settings_secrets(&resolver, Some(&settings)).await;
        for key in keys {
            assert!(!resolver.cache.lock().expect("lock").contains_key(key));
        }
        assert_eq!(read().await, json!("rotated"));
        *resolver.current.lock().expect("lock") = "rotated again";
        invalidate_settings_secrets(&resolver, None).await;
        assert_eq!(read().await, json!("rotated again"));
    }

    #[test]
    fn names_each_secret_slot_by_kind_field_and_host() {
        let slot = |server_host: Option<&str>| {
            source_control_host_secret_name(&SourceControlHostSecretSlot {
                kind: "github".to_owned(),
                field: "tokens".to_owned(),
                server_host: server_host.map(str::to_owned),
            })
        };
        assert_eq!(slot(None), "source-control-Z2l0aHVi-dG9rZW5z");
        assert_eq!(
            slot(Some(" GitHub.com ")),
            "source-control-Z2l0aHVi-dG9rZW5z-Z2l0aHViLmNvbQ"
        );
    }

    #[test]
    fn writes_literal_values_back_beside_the_references() {
        let original = json!({ "GHE.test": source("github#token"), "github.com": "old" });
        assert_eq!(
            read_secret_field_values(&original),
            [(Some("github.com".to_owned()), "old".to_owned())]
        );
        assert_eq!(
            write_secret_field_values(
                &original,
                &[(Some("github.com".to_owned()), "new".to_owned())]
            ),
            json!({ "ghe.test": source("github#token"), "github.com": "new" })
        );
    }
}

#![allow(dead_code)]

//! Port of `packages/provider-cursor/src/server/credentialStore.ts`.

use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::provider_core::server_errors::ProviderCredentialError;
use crate::provider_core::server_provider_host::{
    ProviderCredentials, ProviderCredentialsBinding, ProviderHost,
};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Credentials {
    pub version: i64,
    pub backend_url: String,
    pub api_key: String,
    pub created_at_ms: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_expires_at_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
}

pub fn decode_credentials(raw: &str) -> Result<Credentials, String> {
    let credentials: Credentials = serde_json::from_str(raw).map_err(|error| error.to_string())?;
    if credentials.version != 1 {
        return Err("Unsupported credential version".to_owned());
    }
    if !credentials.created_at_ms.is_finite() {
        return Err("Invalid createdAtMs".to_owned());
    }
    if credentials
        .api_key_expires_at_ms
        .is_some_and(|value| !value.is_finite())
    {
        return Err("Invalid apiKeyExpiresAtMs".to_owned());
    }
    Ok(credentials)
}

pub fn encode_credentials(credentials: &Credentials) -> Result<String, String> {
    if credentials.version != 1 {
        return Err("Unsupported credential version".to_owned());
    }
    serde_json::to_string(credentials).map_err(|error| error.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorCredentialBinding {
    pub owner: String,
    pub key: String,
}

pub struct CursorCredentialStoreHandle {
    credentials: ProviderCredentials,
    instance_id: String,
}

impl CursorCredentialStoreHandle {
    pub fn load(&self) -> Option<Credentials> {
        let stored = (self.credentials.get)().ok().flatten()?;
        let text = String::from_utf8_lossy(&stored);
        decode_credentials(&text).ok()
    }

    pub fn save(&self, credentials: &Credentials) -> Result<(), String> {
        let encoded = encode_credentials(credentials)
            .map_err(|_| "Cursor returned an unsupported credential format.".to_owned())?;
        (self.credentials.set)(encoded.as_bytes()).map_err(|error| error.to_string())
    }

    pub fn clear(&self) -> Result<(), ProviderCredentialError> {
        (self.credentials.remove)()
    }

    pub fn instance_id(&self) -> &str {
        &self.instance_id
    }
}

pub struct CursorCredentialStore {
    pub store: CursorCredentialStoreHandle,
    pub binding: ProviderCredentialsBinding,
}

pub fn make_cursor_credential_store(
    host: &ProviderHost,
    instance_id: &str,
    legacy_file: Option<&str>,
) -> CursorCredentialStore {
    cursor_credential_store_over(
        (host.credentials)("cursor", instance_id),
        instance_id,
        legacy_file,
    )
}

/// [`make_cursor_credential_store`] over the host's credentials for `cursor` and this instance.
pub fn cursor_credential_store_over(
    credentials: ProviderCredentials,
    instance_id: &str,
    legacy_file: Option<&str>,
) -> CursorCredentialStore {
    if let Some(legacy_file) = legacy_file {
        let migration = (|| -> Result<(), String> {
            let Ok(legacy) = fs::read_to_string(legacy_file) else {
                return Ok(());
            };
            let stored = (credentials.get)().map_err(|error| error.to_string())?;
            let stored_is_valid = stored
                .as_ref()
                .is_some_and(|bytes| decode_credentials(&String::from_utf8_lossy(bytes)).is_ok());
            if !stored_is_valid && decode_credentials(&legacy).is_ok() {
                (credentials.set)(legacy.as_bytes()).map_err(|error| error.to_string())?;
            }
            fs::remove_file(legacy_file).map_err(|error| error.to_string())?;
            Ok(())
        })();
        // Matches `Effect.catch(logWarning)`.
        let _ = migration;
    }
    let binding = credentials.binding.clone();
    CursorCredentialStore {
        store: CursorCredentialStoreHandle {
            credentials,
            instance_id: instance_id.to_owned(),
        },
        binding,
    }
}

pub fn read_stored_cursor_api_key(host: &ProviderHost, instance_id: &str) -> Option<String> {
    let credentials = (host.credentials)("cursor", instance_id);
    unexpired_api_key(&(credentials.get)().ok().flatten()?)
}

/// The key of a stored sign-in, unless it has expired.
pub fn unexpired_api_key(stored: &[u8]) -> Option<String> {
    let decoded = decode_credentials(&String::from_utf8_lossy(stored)).ok()?;
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as f64)
        .unwrap_or(0.0);
    match decoded.api_key_expires_at_ms {
        None => Some(decoded.api_key),
        Some(expires) if expires > now_ms => Some(decoded.api_key),
        Some(_) => None,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use crate::provider_core::server_provider_host::{ProviderHostPaths, ProviderHostSettings};
    use futures::StreamExt;
    use futures::stream;
    use serde_json::json;

    fn test_host() -> ProviderHost {
        let stored: Arc<Mutex<HashMap<String, Option<Vec<u8>>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        ProviderHost {
            paths: ProviderHostPaths {
                cwd: "/repo".to_owned(),
                base_dir: "/state".to_owned(),
                state_dir: "/state".to_owned(),
                provider_status_cache_dir: "/state/provider-status".to_owned(),
                attachments_dir: "/state/attachments".to_owned(),
            },
            settings: ProviderHostSettings {
                get: Box::new(|| Ok(json!({}))),
                with_snapshot: Box::new(|snapshot| Ok(snapshot.clone())),
                changes: stream::empty().boxed(),
                subscribe: Box::new(|| Ok(stream::empty().boxed())),
            },
            should_run_background_work: Box::new(|_| false),
            await_server_ready: None,
            resolve_attachment_path: Box::new(|_| None),
            resolve_extracted_text_path: None,
            track_agent: None,
            credentials: Box::new(move |namespace, binding| {
                let key = format!("{binding}:{namespace}");
                let get_map = Arc::clone(&stored);
                let set_map = Arc::clone(&stored);
                let remove_map = Arc::clone(&stored);
                let get_key = key.clone();
                let set_key = key.clone();
                let remove_key = key.clone();
                ProviderCredentials {
                    binding: ProviderCredentialsBinding {
                        owner: "t3".to_owned(),
                        key,
                    },
                    get: Box::new(move || {
                        Ok(get_map
                            .lock()
                            .expect("stored lock")
                            .get(&get_key)
                            .cloned()
                            .flatten())
                    }),
                    set: Box::new(move |value| {
                        set_map
                            .lock()
                            .expect("stored lock")
                            .insert(set_key.clone(), Some(value.to_vec()));
                        Ok(())
                    }),
                    remove: Box::new(move || {
                        remove_map.lock().expect("stored lock").remove(&remove_key);
                        Ok(())
                    }),
                }
            }),
            compatibility: None,
        }
    }

    const LEGACY_FILE_TEXT: &str = r#"{
  "version": 1,
  "backendUrl": "https://api.cursor.com",
  "apiKey": "test-only-legacy-key",
  "createdAtMs": 100
}"#;

    fn migrate_case(legacy: &str, stored: Option<&str>) -> (Option<String>, bool) {
        let temp = tempfile::tempdir().expect("tempdir");
        let legacy_file = temp.path().join("cursor.json");
        fs::write(&legacy_file, legacy).expect("write legacy");
        let host = test_host();
        if let Some(stored) = stored {
            let credentials = (host.credentials)("cursor", "personal");
            (credentials.set)(stored.as_bytes()).expect("seed stored");
        }
        let migrated =
            make_cursor_credential_store(&host, "personal", Some(&legacy_file.to_string_lossy()));
        (
            migrated.store.load().map(|credentials| credentials.api_key),
            legacy_file.exists(),
        )
    }

    #[test]
    fn imports_a_legacy_sign_in_and_deletes_the_legacy_file() {
        let (api_key, exists) = migrate_case(LEGACY_FILE_TEXT, None);
        assert_eq!(api_key.as_deref(), Some("test-only-legacy-key"));
        assert!(!exists);
    }

    #[test]
    fn keeps_a_newer_stored_sign_in_and_deletes_the_legacy_file() {
        let stored = LEGACY_FILE_TEXT.replace("test-only-legacy-key", "test-only-current-key");
        let (api_key, exists) = migrate_case(LEGACY_FILE_TEXT, Some(&stored));
        assert_eq!(api_key.as_deref(), Some("test-only-current-key"));
        assert!(!exists);
    }

    #[test]
    fn replaces_a_damaged_stored_sign_in_and_deletes_the_legacy_file() {
        let (api_key, exists) = migrate_case(LEGACY_FILE_TEXT, Some("damaged"));
        assert_eq!(api_key.as_deref(), Some("test-only-legacy-key"));
        assert!(!exists);
    }

    #[test]
    fn discards_a_damaged_legacy_file() {
        let (api_key, exists) = migrate_case("damaged", None);
        assert_eq!(api_key, None);
        assert!(!exists);
    }

    #[test]
    fn restores_sdk_credentials_in_a_new_controller_and_keeps_another_account_when_signing_out() {
        let host = test_host();
        let personal = make_cursor_credential_store(&host, "personal", None);
        let work = make_cursor_credential_store(&host, "work", None);
        let credentials = Credentials {
            version: 1,
            backend_url: "https://api.cursor.com".to_owned(),
            api_key: "test-only-key".to_owned(),
            created_at_ms: 100.0,
            api_key_expires_at_ms: Some(1000.0),
            email: Some("test@example.com".to_owned()),
        };
        personal.store.save(&credentials).expect("save personal");
        work.store
            .save(&Credentials {
                api_key: "test-only-work-key".to_owned(),
                ..credentials.clone()
            })
            .expect("save work");
        let restored = make_cursor_credential_store(&host, "personal", None);
        assert_eq!(restored.store.load(), Some(credentials.clone()));
        let raw_personal = (host.credentials)("cursor", "personal");
        (raw_personal.set)(b"damaged credential").expect("damage");
        assert_eq!(restored.store.load(), None);
        restored.store.save(&credentials).expect("save again");
        restored.store.clear().expect("clear");
        assert_eq!(personal.store.load(), None);
        assert_eq!(
            work.store
                .load()
                .as_ref()
                .map(|stored| stored.api_key.as_str()),
            Some("test-only-work-key")
        );
    }

    fn optional_case(email: Option<&str>, expiry: Option<f64>) -> Credentials {
        let host = test_host();
        let store = make_cursor_credential_store(&host, "personal", None);
        let credentials = Credentials {
            version: 1,
            backend_url: "https://api.cursor.com".to_owned(),
            api_key: "test-only-key".to_owned(),
            created_at_ms: 100.0,
            api_key_expires_at_ms: expiry,
            email: email.map(str::to_owned),
        };
        store.store.save(&credentials).expect("save");
        let restored = make_cursor_credential_store(&host, "personal", None);
        restored.store.load().expect("load")
    }

    #[test]
    fn restores_sdk_credentials_with_an_undefined_email_in_a_new_store() {
        let restored = optional_case(None, Some(1000.0));
        assert_eq!(restored.email, None);
        assert_eq!(restored.api_key_expires_at_ms, Some(1000.0));
    }

    #[test]
    fn restores_sdk_credentials_with_an_undefined_expiry_in_a_new_store() {
        let restored = optional_case(Some("test@example.com"), None);
        assert_eq!(restored.email.as_deref(), Some("test@example.com"));
        assert_eq!(restored.api_key_expires_at_ms, None);
    }

    #[test]
    fn restores_sdk_credentials_with_both_optional_fields_undefined_in_a_new_store() {
        let restored = optional_case(None, None);
        assert_eq!(restored.email, None);
        assert_eq!(restored.api_key_expires_at_ms, None);
    }

    #[test]
    fn restores_sdk_credentials_with_both_optional_fields_omitted_in_a_new_store() {
        let host = test_host();
        let stored = Credentials {
            version: 1,
            backend_url: "https://api.cursor.com".to_owned(),
            api_key: "test-only-key".to_owned(),
            created_at_ms: 100.0,
            api_key_expires_at_ms: None,
            email: None,
        };
        let encoded = encode_credentials(&stored).expect("encode");
        assert!(!encoded.contains("apiKeyExpiresAtMs"));
        assert!(!encoded.contains("email"));
        let credentials = (host.credentials)("cursor", "personal");
        (credentials.set)(encoded.as_bytes()).expect("seed");
        let restored = make_cursor_credential_store(&host, "personal", None);
        assert_eq!(restored.store.load(), Some(stored));
    }
}

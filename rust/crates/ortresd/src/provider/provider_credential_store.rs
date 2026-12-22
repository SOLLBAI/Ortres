#![allow(dead_code)]
//! Port of `apps/server/src/provider/ProviderCredentialStore.ts`.
//!
//! `make` takes the secret store as an argument (the TS `ServerSecretStore` service). TS `remove`
//! is an Effect value; here it is a method.

use sha2::{Digest, Sha256};

use crate::auth_server_secret_store::{SecretStoreError, ServerSecretStore};

/// `ProviderCredentialStore` for one driver and binding.
pub struct ProviderCredentialStore<'a> {
    /// `binding: { owner: "t3", key }`
    pub owner: &'static str,
    pub key: String,
    secrets: &'a ServerSecretStore,
}

/// The secret name for a driver and binding: `provider-auth-<sha256>`. The tuple is hashed so
/// arbitrary bindings cannot escape or exceed a filename.
fn provider_auth_key(driver: &str, binding_id: &str) -> String {
    let driver_length = driver.encode_utf16().count();
    let tuple = format!("{driver_length}:{driver}{binding_id}");
    let binding_hash = hex::encode(Sha256::digest(tuple.as_bytes()));
    format!("provider-auth-{binding_hash}")
}

/// `make`
pub fn make<'a>(
    secrets: &'a ServerSecretStore,
    driver: &str,
    binding_id: &str,
) -> ProviderCredentialStore<'a> {
    ProviderCredentialStore {
        owner: "t3",
        key: provider_auth_key(driver, binding_id),
        secrets,
    }
}

impl ProviderCredentialStore<'_> {
    /// `get`
    pub fn get(&self) -> Result<Option<Vec<u8>>, SecretStoreError> {
        self.secrets.get(&self.key)
    }

    /// `set`
    pub fn set(&self, credentials: &[u8]) -> Result<(), SecretStoreError> {
        self.secrets.set(&self.key, credentials)
    }

    /// `remove`
    pub fn remove(&self) -> Result<(), SecretStoreError> {
        self.secrets.remove(&self.key)
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn the_key_is_a_fixed_length_hash_of_the_driver_and_binding() {
        let key = provider_auth_key("codex", "default");
        assert_eq!(key.len(), "provider-auth-".len() + 64);
        assert!(key.starts_with("provider-auth-"));
        assert_eq!(key, provider_auth_key("codex", "default"));
        assert!(
            key.bytes()
                .skip("provider-auth-".len())
                .all(|byte| byte.is_ascii_hexdigit())
        );
    }

    #[test]
    fn the_length_prefix_keeps_split_tuples_apart() {
        assert!(provider_auth_key("ab", "c") != provider_auth_key("a", "bc"));
    }
}

#![allow(dead_code)]
//! Port of `apps/server/src/assets/AssetSigner.ts`.

use std::convert::Infallible;

use crate::payload_signer::{self, PayloadSigner};

/// `AssetSigner`: signs asset and attachment-upload URLs; both share one key. The TS
/// `Context.Service` tag `ortres/assets/AssetSigner` maps to the `PayloadSigner` service type.
pub type AssetSigner<E = Infallible> = PayloadSigner<E>;

/// `layer`: `PayloadSigner.make("asset-access-signing-key")`. The server secret store is not
/// ported yet, so the secret loader is passed in explicitly (`E` is `SecretStoreError` in TS).
pub fn layer<E>(
    get_or_create_random: impl Fn(&str, usize) -> Result<Vec<u8>, E> + Send + Sync + 'static,
) -> AssetSigner<E> {
    payload_signer::make("asset-access-signing-key", get_or_create_random)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use super::*;

    #[test]
    fn layer_loads_the_shared_asset_signing_key_lazily_with_32_random_bytes() {
        let loaded: Arc<Mutex<Vec<(String, usize)>>> = Arc::new(Mutex::new(Vec::new()));
        let loads = Arc::new(AtomicUsize::new(0));
        let signer = {
            let loaded = Arc::clone(&loaded);
            let loads = Arc::clone(&loads);
            layer(move |name: &str, length: usize| {
                loads.fetch_add(1, Ordering::SeqCst);
                loaded.lock().unwrap().push((name.to_string(), length));
                Ok::<Vec<u8>, String>(vec![7u8; length])
            })
        };
        assert!(loaded.lock().unwrap().is_empty());
        let signature = signer.sign("attachments/thing.png").unwrap();
        assert!(signer.verify("attachments/thing.png", &signature).unwrap());
        assert!(signer.sign("attachments/other.png").is_ok());
        assert_eq!(
            *loaded.lock().unwrap(),
            vec![("asset-access-signing-key".to_string(), 32)]
        );
        assert_eq!(loads.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn layer_surfaces_secret_store_failures_on_first_use() {
        let signer = layer(|_, _| Err::<Vec<u8>, String>("store unavailable".to_string()));
        assert_eq!(
            signer.sign("attachments/a.png").unwrap_err(),
            "store unavailable"
        );
        assert_eq!(
            signer.verify("attachments/a.png", "anything").unwrap_err(),
            "store unavailable"
        );
    }

    #[test]
    fn asset_signer_alias_accepts_a_loaded_secret_signer() {
        let signer: AssetSigner = payload_signer::from_secret(b"shared-key").unwrap();
        let signature = signer.sign("assets/a.png").unwrap();
        assert!(signer.verify("assets/a.png", &signature).unwrap());
    }
}

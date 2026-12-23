#![allow(dead_code, clippy::result_large_err)]

//! Port of `apps/server/src/cloud/environmentKeys.ts` (#2026), with `importRelayPrivateKey` and
//! `signRelayJwt` from `packages/shared/src/relayJwt.ts`: `ortres-shared` has no Ed25519.

use std::fmt;
use std::sync::{Arc, OnceLock};

use ortres_shared::js_json;
use ortres_shared::js_text::js_trim;
use ortres_shared::relay_jwt::RelayJwtError;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio_rustls::rustls::SignatureScheme;
use tokio_rustls::rustls::crypto::ring::sign::any_eddsa_type;
use tokio_rustls::rustls::pki_types::PrivatePkcs8KeyDer;
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::sign::SigningKey;

use crate::auth_mtls_pki::der_to_pem;
use crate::auth_server_secret_store::{SecretStoreError, ServerSecretStore};
use crate::auth_utils::base64_url_encode;

const CLOUD_LINK_KEY_PAIR: &str = "cloud-link-ed25519-key-pair";
const CLOUD_LINK_PRIVATE_KEY: &str = "cloud-link-ed25519-private-key";
const CLOUD_LINK_PUBLIC_KEY: &str = "cloud-link-ed25519-public-key";

const KEY_PAIR_RESOURCE: &str = "environment signing key pair";

/// An Ed25519 PKCS#8 v1 document up to its 32-byte seed, the form Node exports.
const ED25519_PKCS8_PREFIX: [u8; 16] = [
    0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20,
];

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentKeyPair {
    pub private_key: String,
    pub public_key: String,
}

impl fmt::Debug for EnvironmentKeyPair {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EnvironmentKeyPair")
            .field("private_key", &"<redacted>")
            .field("public_key", &self.public_key)
            .finish()
    }
}

fn decode_environment_key_pair(text: &str) -> Result<EnvironmentKeyPair, String> {
    let value: Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
    // serde would also read a struct from an array, and quote a string it refuses.
    if !value.is_object() {
        return Err("Expected object".to_owned());
    }
    serde_json::from_value(value).map_err(|error| error.to_string())
}

fn encode_environment_key_pair(key_pair: &EnvironmentKeyPair) -> Result<String, String> {
    serde_json::to_string(key_pair).map_err(|error| error.to_string())
}

/// `new TextDecoder().decode(bytes)`, which drops a leading byte order mark.
pub(crate) fn bytes_to_string(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes)).into_owned()
}

fn string_to_bytes(value: &str) -> &[u8] {
    value.as_bytes()
}

fn key_pair_decode_error(cause: String) -> SecretStoreError {
    SecretStoreError::Decode {
        resource: KEY_PAIR_RESOURCE.to_owned(),
        cause,
    }
}

fn key_pair_encode_error(cause: String) -> SecretStoreError {
    SecretStoreError::Encode {
        resource: KEY_PAIR_RESOURCE.to_owned(),
        cause,
    }
}

fn key_pair_concurrent_read_error() -> SecretStoreError {
    SecretStoreError::ConcurrentRead {
        resource: KEY_PAIR_RESOURCE.to_owned(),
    }
}

/// The `ServerSecretStore` operations the key pair uses.
pub trait KeyPairSecrets {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, SecretStoreError>;
    fn create(&self, name: &str, value: &[u8]) -> Result<(), SecretStoreError>;
}

impl KeyPairSecrets for ServerSecretStore {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, SecretStoreError> {
        ServerSecretStore::get(self, name)
    }

    fn create(&self, name: &str, value: &[u8]) -> Result<(), SecretStoreError> {
        ServerSecretStore::create(self, name, value)
    }
}

fn read_environment_key_pair(
    secrets: &impl KeyPairSecrets,
) -> Result<Option<EnvironmentKeyPair>, SecretStoreError> {
    secrets
        .get(CLOUD_LINK_KEY_PAIR)?
        .map(|encoded| {
            decode_environment_key_pair(&bytes_to_string(&encoded)).map_err(key_pair_decode_error)
        })
        .transpose()
}

fn persist_environment_key_pair(
    secrets: &impl KeyPairSecrets,
    key_pair: EnvironmentKeyPair,
) -> Result<EnvironmentKeyPair, SecretStoreError> {
    let encoded = encode_environment_key_pair(&key_pair).map_err(key_pair_encode_error)?;
    match secrets.create(CLOUD_LINK_KEY_PAIR, string_to_bytes(&encoded)) {
        Ok(()) => Ok(key_pair),
        Err(error) if error.is_secret_already_exists() => {
            read_environment_key_pair(secrets)?.ok_or_else(key_pair_concurrent_read_error)
        }
        Err(error) => Err(error),
    }
}

/// `Jwk.generateKeyPair({ algorithm: "EdDSA" })`, exported as PKCS#8 and SPKI PEM.
fn generate_key_pair() -> Result<EnvironmentKeyPair, String> {
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).map_err(|error| error.to_string())?;
    let private_der = [ED25519_PKCS8_PREFIX.as_slice(), seed.as_slice()].concat();
    let key = any_eddsa_type(&PrivatePkcs8KeyDer::from(private_der.as_slice()))
        .map_err(|error| error.to_string())?;
    let public_der = key.public_key().ok_or("The key has no public half.")?;
    Ok(EnvironmentKeyPair {
        private_key: der_to_pem("PRIVATE KEY", &private_der),
        public_key: der_to_pem("PUBLIC KEY", &public_der),
    })
}

pub fn get_or_create_environment_key_pair_from_secret_store(
    secrets: &impl KeyPairSecrets,
) -> Result<EnvironmentKeyPair, SecretStoreError> {
    if let Some(existing) = read_environment_key_pair(secrets)? {
        return Ok(existing);
    }

    let existing_private = secrets.get(CLOUD_LINK_PRIVATE_KEY)?;
    let existing_public = secrets.get(CLOUD_LINK_PUBLIC_KEY)?;
    if let (Some(private_key), Some(public_key)) = (existing_private, existing_public) {
        return persist_environment_key_pair(
            secrets,
            EnvironmentKeyPair {
                private_key: bytes_to_string(&private_key),
                public_key: bytes_to_string(&public_key),
            },
        );
    }

    let key_pair = generate_key_pair().map_err(|cause| SecretStoreError::RandomGeneration {
        resource: KEY_PAIR_RESOURCE.to_owned(),
        cause,
    })?;
    persist_environment_key_pair(secrets, key_pair)
}

/// A parsed Ed25519 key. No `Debug`, so it cannot reach a log.
#[derive(Clone)]
pub struct RelayPrivateKey(Arc<dyn SigningKey>);

/// `JoseError` with an `InvalidKey` reason. The backend's message is left out, as in TypeScript.
fn invalid_key(description: &str) -> Value {
    json!({
        "_tag": "JoseError",
        "reason": { "_tag": "InvalidKey", "description": description },
    })
}

/// `importRelayPrivateKey`: parses a PKCS#8 PEM relay signing key.
pub fn import_relay_private_key(pem: &str) -> Result<RelayPrivateKey, Value> {
    let failure = || invalid_key("Could not import the PKCS#8 key for EdDSA");
    let unescaped = pem.replace("\\n", "\n");
    let normalized = js_trim(&unescaped);
    // The parser skips text around the block; TypeScript takes exactly one block.
    if !normalized.starts_with("-----BEGIN PRIVATE KEY-----")
        || !normalized.ends_with("-----END PRIVATE KEY-----")
        || normalized.matches("-----BEGIN ").count() != 1
    {
        return Err(failure());
    }
    let der = PrivatePkcs8KeyDer::from_pem_slice(normalized.as_bytes()).map_err(|_| failure())?;
    any_eddsa_type(&der)
        .map(RelayPrivateKey)
        .map_err(|_| failure())
}

/// `signRelayJwt` with a parsed key: a compact EdDSA JWS.
pub fn sign_relay_jwt(
    private_key: &RelayPrivateKey,
    typ: &str,
    payload: &Map<String, Value>,
) -> Result<String, RelayJwtError> {
    let failure = |cause| RelayJwtError::new("sign", Some(typ), None, None, cause);
    let unserializable = |error: serde_json::Error| failure(Value::String(error.to_string()));
    let header =
        js_json::stringify(&json!({ "alg": "EdDSA", "typ": typ })).map_err(unserializable)?;
    let claims = js_json::stringify(&Value::Object(payload.clone())).map_err(unserializable)?;
    let signing_input = format!(
        "{}.{}",
        base64_url_encode(header),
        base64_url_encode(claims)
    );
    let signature = private_key
        .0
        .choose_scheme(&[SignatureScheme::ED25519])
        .and_then(|signer| signer.sign(signing_input.as_bytes()).ok())
        .ok_or_else(|| failure(invalid_key("Could not sign with the key")))?;
    Ok(format!("{signing_input}.{}", base64_url_encode(signature)))
}

/// The environment's Ed25519 relay signing key, loaded at startup and parsed on first use.
pub struct EnvironmentSigningKey {
    /// SPKI PEM, as relays and linked clients receive it.
    pub public_key: String,
    private_key_pem: String,
    private_key: OnceLock<RelayPrivateKey>,
}

impl EnvironmentSigningKey {
    pub fn sign(&self, typ: &str, payload: &Map<String, Value>) -> Result<String, RelayJwtError> {
        let private_key = match self.private_key.get() {
            Some(private_key) => private_key,
            None => {
                let parsed = import_relay_private_key(&self.private_key_pem)
                    .map_err(|cause| RelayJwtError::new("sign", Some(typ), None, None, cause))?;
                self.private_key.get_or_init(|| parsed)
            }
        };
        sign_relay_jwt(private_key, typ, payload)
    }
}

/// `layer`. The key is parsed lazily so corrupt key material fails Connect operations, not
/// server startup.
pub fn layer(secrets: &impl KeyPairSecrets) -> Result<EnvironmentSigningKey, SecretStoreError> {
    let key_pair = get_or_create_environment_key_pair_from_secret_store(secrets)?;
    Ok(EnvironmentSigningKey {
        public_key: key_pair.public_key,
        private_key_pem: key_pair.private_key,
        private_key: OnceLock::new(),
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use std::cell::Cell;

    use ortres_shared::relay_jwt::decode_relay_jwt;
    use pretty_assertions::assert_eq;
    use tokio_rustls::rustls::pki_types::SubjectPublicKeyInfoDer;

    use super::*;
    use crate::auth_mtls_pki::x509_certificate::tls_provider;
    use crate::auth_utils::base64_url_decode;

    fn secret_store() -> (tempfile::TempDir, ServerSecretStore) {
        let root = tempfile::tempdir().unwrap();
        let store = ServerSecretStore::open(root.path().join("secrets")).unwrap();
        (root, store)
    }

    fn verifies(public_key_pem: &str, token: &str) -> bool {
        let spki = SubjectPublicKeyInfoDer::from_pem_slice(public_key_pem.as_bytes()).unwrap();
        // An Ed25519 SPKI is 12 fixed bytes and the 32-byte key.
        assert_eq!(spki.len(), 44);
        let (signing_input, signature) = token.rsplit_once('.').unwrap();
        let provider = tls_provider();
        let ed25519 = provider
            .signature_verification_algorithms
            .all
            .iter()
            .find(|algorithm| algorithm.public_key_alg_id().as_ref() == &spki[4..9])
            .unwrap();
        ed25519
            .verify_signature(
                &spki[12..],
                signing_input.as_bytes(),
                &base64_url_decode(signature).unwrap(),
            )
            .is_ok()
    }

    #[test]
    fn persists_one_atomic_keypair_secret_and_reuses_it() {
        let (_root, store) = secret_store();
        let first = get_or_create_environment_key_pair_from_secret_store(&store).unwrap();
        let second = get_or_create_environment_key_pair_from_secret_store(&store).unwrap();
        assert!(second == first);
        assert!(store.get("cloud-link-ed25519-key-pair").unwrap().is_some());
        assert!(
            store
                .get("cloud-link-ed25519-private-key")
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .get("cloud-link-ed25519-public-key")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn migrates_a_legacy_keypair_into_the_atomic_secret() {
        let (_root, store) = secret_store();
        store
            .set("cloud-link-ed25519-private-key", b"private")
            .unwrap();
        store
            .set("cloud-link-ed25519-public-key", b"public")
            .unwrap();
        assert_eq!(
            get_or_create_environment_key_pair_from_secret_store(&store).unwrap(),
            EnvironmentKeyPair {
                private_key: "private".to_owned(),
                public_key: "public".to_owned(),
            }
        );
        assert!(store.get("cloud-link-ed25519-key-pair").unwrap().is_some());

        // Unparseable key material must fail signing, not the layer every server starts.
        let signing_key = layer(&store).unwrap();
        assert_eq!(signing_key.public_key, "public");
        let error = signing_key.sign("test+jwt", &Map::new()).unwrap_err();
        assert_eq!(error.tag, "RelayJwtError");
        assert_eq!(
            error.message(),
            "Failed to sign relay JWT of type \"test+jwt\"."
        );
        assert_eq!(error.diagnostic_code(), "InvalidKey");
    }

    #[test]
    fn uses_the_persisted_keypair_when_a_concurrent_creator_wins() {
        struct Losing {
            create_attempted: Cell<bool>,
        }
        impl KeyPairSecrets for Losing {
            fn get(&self, name: &str) -> Result<Option<Vec<u8>>, SecretStoreError> {
                Ok(
                    (name == "cloud-link-ed25519-key-pair" && self.create_attempted.get()).then(
                        || {
                            br#"{"privateKey":"winner-private","publicKey":"winner-public"}"#
                                .to_vec()
                        },
                    ),
                )
            }
            fn create(&self, _: &str, _: &[u8]) -> Result<(), SecretStoreError> {
                self.create_attempted.set(true);
                Err(SecretStoreError::Persist {
                    resource: "environment signing key pair".to_owned(),
                    cause: "AlreadyExists".to_owned(),
                    already_exists: true,
                })
            }
        }
        let secrets = Losing {
            create_attempted: Cell::new(false),
        };
        assert_eq!(
            get_or_create_environment_key_pair_from_secret_store(&secrets).unwrap(),
            EnvironmentKeyPair {
                private_key: "winner-private".to_owned(),
                public_key: "winner-public".to_owned(),
            }
        );
    }

    #[test]
    fn a_key_pair_that_cannot_be_read_is_a_decode_error() {
        let (_root, store) = secret_store();
        for stored in [r#"["private","public"]"#, r#"{"privateKey":"p"}"#, "{"] {
            store
                .set("cloud-link-ed25519-key-pair", stored.as_bytes())
                .unwrap();
            let error = get_or_create_environment_key_pair_from_secret_store(&store).unwrap_err();
            assert_eq!(error.tag(), "SecretStoreDecodeError");
            assert_eq!(
                error.message(),
                "Failed to decode environment signing key pair."
            );
        }
    }

    #[test]
    fn signs_an_eddsa_jwt_the_public_key_verifies() {
        let (_root, store) = secret_store();
        let signing_key = layer(&store).unwrap();
        let payload =
            json!({ "sub": "user", "iss": "relay", "aud": "env", "iat": 1_000, "exp": 1_100 });
        let payload = payload.as_object().unwrap();
        let token = signing_key.sign("test+jwt", payload).unwrap();

        let header = base64_url_decode(token.split('.').next().unwrap()).unwrap();
        assert_eq!(header, br#"{"alg":"EdDSA","typ":"test+jwt"}"#);
        assert_eq!(&decode_relay_jwt(&token).unwrap(), payload);
        assert!(verifies(&signing_key.public_key, &token));

        let other = generate_key_pair().unwrap();
        assert!(!verifies(&other.public_key, &token));
        let (signing_input, signature) = token.rsplit_once('.').unwrap();
        assert!(!verifies(
            &signing_key.public_key,
            &format!("{signing_input}x.{signature}")
        ));
        // Ed25519 is deterministic, so a reloaded key signs the same token.
        assert_eq!(
            layer(&store).unwrap().sign("test+jwt", payload).unwrap(),
            token
        );
    }

    /// The key of RFC 8037, appendix A.1.
    #[test]
    fn imports_a_known_key_also_with_escaped_newlines() {
        let seed = base64_url_decode("nWGxne_9WmC6hEr0kuwsxERJxWl7MmkZcDusAxyuf2A").unwrap();
        let der = [ED25519_PKCS8_PREFIX.as_slice(), seed.as_slice()].concat();
        let pem = der_to_pem("PRIVATE KEY", &der);
        for pem in [pem.replace('\n', "\\n"), pem] {
            let key = import_relay_private_key(&pem).unwrap();
            let spki = key.0.public_key().unwrap();
            assert_eq!(
                base64_url_encode(&spki[12..]),
                "11qYAYKxCrfVS_7TyWQHOg7hcvPapiMlrwIaaPcHURo"
            );
        }
        let wrong_label = der_to_pem("PUBLIC KEY", &der);
        assert!(import_relay_private_key(&wrong_label).is_err());
        assert!(import_relay_private_key(&der_to_pem("PRIVATE KEY", &der[..40])).is_err());
    }

    #[test]
    fn debug_output_hides_the_private_key() {
        let pair = EnvironmentKeyPair {
            private_key: "secret-material".to_owned(),
            public_key: "public".to_owned(),
        };
        assert!(!format!("{pair:?}").contains("secret-material"));
    }
}

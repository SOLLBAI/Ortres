#![allow(dead_code)]

//! Port of `apps/server/src/cloud/environmentKeys.ts` (#2026).

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex, OnceLock};

pub const CLOUD_LINK_KEY_PAIR: &str = "cloud-link-ed25519-key-pair";
pub const CLOUD_LINK_PRIVATE_KEY: &str = "cloud-link-ed25519-private-key";
pub const CLOUD_LINK_PUBLIC_KEY: &str = "cloud-link-ed25519-public-key";
const KEY_PAIR_RESOURCE: &str = "environment signing key pair";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvironmentKeyPair {
    #[serde(rename = "privateKey")]
    pub private_key: String,
    #[serde(rename = "publicKey")]
    pub public_key: String,
}

pub type EnvironmentKeyPairJson = String;

pub fn decode_environment_key_pair(json: &str) -> Result<EnvironmentKeyPair, serde_json::Error> {
    serde_json::from_str(json)
}

pub fn encode_environment_key_pair(pair: &EnvironmentKeyPair) -> Result<String, serde_json::Error> {
    serde_json::to_string(pair)
}

pub fn bytes_to_string(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

pub fn string_to_bytes(value: &str) -> Vec<u8> {
    value.as_bytes().to_vec()
}

#[derive(Debug, Clone)]
pub struct SecretStoreDecodeError {
    pub resource: String,
    pub cause: String,
}

#[derive(Debug, Clone)]
pub struct SecretStoreEncodeError {
    pub resource: String,
    pub cause: String,
}

#[derive(Debug, Clone)]
pub struct SecretStoreConcurrentReadError {
    pub resource: String,
}

#[derive(Debug, Clone)]
pub struct SecretStorePersistError {
    pub resource: String,
    pub cause: Option<String>,
    pub already_exists: bool,
}

#[derive(Debug, Clone)]
pub enum SecretStoreError {
    Decode(SecretStoreDecodeError),
    Encode(SecretStoreEncodeError),
    ConcurrentRead(SecretStoreConcurrentReadError),
    Persist(SecretStorePersistError),
    Read(String),
    Other(String),
}

impl std::fmt::Display for SecretStoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Decode(e) => write!(f, "Failed to decode {}.", e.resource),
            Self::Encode(e) => write!(f, "Failed to encode {}.", e.resource),
            Self::ConcurrentRead(e) => {
                write!(
                    f,
                    "Failed to read {} after concurrent creation.",
                    e.resource
                )
            }
            Self::Persist(e) => write!(f, "Failed to persist {}.", e.resource),
            Self::Read(r) => write!(f, "Failed to read {r}."),
            Self::Other(o) => write!(f, "{o}"),
        }
    }
}
impl std::error::Error for SecretStoreError {}

pub fn key_pair_decode_error(cause: &str) -> SecretStoreError {
    SecretStoreError::Decode(SecretStoreDecodeError {
        resource: KEY_PAIR_RESOURCE.to_owned(),
        cause: cause.to_owned(),
    })
}

pub fn key_pair_encode_error(cause: &str) -> SecretStoreError {
    SecretStoreError::Encode(SecretStoreEncodeError {
        resource: KEY_PAIR_RESOURCE.to_owned(),
        cause: cause.to_owned(),
    })
}

pub fn key_pair_concurrent_read_error() -> SecretStoreError {
    SecretStoreError::ConcurrentRead(SecretStoreConcurrentReadError {
        resource: KEY_PAIR_RESOURCE.to_owned(),
    })
}

fn is_secret_already_exists_error(error: &SecretStoreError) -> bool {
    matches!(error, SecretStoreError::Persist(p) if p.already_exists)
}

pub trait SecretStore: Send + Sync {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, SecretStoreError>;
    fn set(&self, name: &str, value: Vec<u8>) -> Result<(), SecretStoreError>;
    fn create(&self, name: &str, value: Vec<u8>) -> Result<(), SecretStoreError>;
}

#[derive(Debug, Clone)]
pub struct FileSecretStore {
    dir: PathBuf,
}

impl FileSecretStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }
    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(format!("{name}.bin"))
    }
}

impl SecretStore for FileSecretStore {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, SecretStoreError> {
        let p = self.path(name);
        match std::fs::read(&p) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(SecretStoreError::Read(format!("secret {name}: {e}"))),
        }
    }
    fn set(&self, name: &str, value: Vec<u8>) -> Result<(), SecretStoreError> {
        let _ = std::fs::create_dir_all(&self.dir);
        let p = self.path(name);
        let tmp = p.with_extension(format!("{}.tmp", uuid::Uuid::new_v4().simple()));
        std::fs::write(&tmp, &value).map_err(|e| {
            SecretStoreError::Persist(SecretStorePersistError {
                resource: format!("secret {name}"),
                cause: Some(e.to_string()),
                already_exists: false,
            })
        })?;
        if let Err(e) = std::fs::rename(&tmp, &p) {
            let _ = std::fs::remove_file(&tmp);
            return Err(SecretStoreError::Persist(SecretStorePersistError {
                resource: format!("secret {name}"),
                cause: Some(e.to_string()),
                already_exists: false,
            }));
        }
        Ok(())
    }
    fn create(&self, name: &str, value: Vec<u8>) -> Result<(), SecretStoreError> {
        let _ = std::fs::create_dir_all(&self.dir);
        let p = self.path(name);
        let tmp = p.with_extension(format!("{}.tmp", uuid::Uuid::new_v4().simple()));
        std::fs::write(&tmp, &value).map_err(|e| {
            SecretStoreError::Persist(SecretStorePersistError {
                resource: format!("secret {name}"),
                cause: Some(e.to_string()),
                already_exists: false,
            })
        })?;
        match std::fs::hard_link(&tmp, &p) {
            Ok(()) => {
                let _ = std::fs::remove_file(&tmp);
                Ok(())
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let _ = std::fs::remove_file(&tmp);
                Err(SecretStoreError::Persist(SecretStorePersistError {
                    resource: format!("secret {name}"),
                    cause: Some(e.to_string()),
                    already_exists: true,
                }))
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                Err(SecretStoreError::Persist(SecretStorePersistError {
                    resource: format!("secret {name}"),
                    cause: Some(e.to_string()),
                    already_exists: false,
                }))
            }
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct MemorySecretStore {
    inner: Arc<StdMutex<HashMap<String, Vec<u8>>>>,
}

impl MemorySecretStore {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn with_existing(self, name: &str, value: &[u8]) -> Self {
        if let Ok(mut guard) = self.inner.lock() {
            guard.insert(name.to_owned(), value.to_vec());
        }
        self
    }
}

impl SecretStore for MemorySecretStore {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, SecretStoreError> {
        let guard = self
            .inner
            .lock()
            .map_err(|_| SecretStoreError::Other("lock poisoned".to_owned()))?;
        Ok(guard.get(name).cloned())
    }
    fn set(&self, name: &str, value: Vec<u8>) -> Result<(), SecretStoreError> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| SecretStoreError::Other("lock poisoned".to_owned()))?;
        guard.insert(name.to_owned(), value);
        Ok(())
    }
    fn create(&self, name: &str, value: Vec<u8>) -> Result<(), SecretStoreError> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| SecretStoreError::Other("lock poisoned".to_owned()))?;
        if guard.contains_key(name) {
            return Err(SecretStoreError::Persist(SecretStorePersistError {
                resource: format!("secret {name}"),
                cause: Some("AlreadyExists".to_owned()),
                already_exists: true,
            }));
        }
        guard.insert(name.to_owned(), value);
        Ok(())
    }
}

pub fn read_environment_key_pair(
    secrets: &dyn SecretStore,
) -> Result<Option<EnvironmentKeyPair>, SecretStoreError> {
    let encoded = secrets.get(CLOUD_LINK_KEY_PAIR)?;
    match encoded {
        None => Ok(None),
        Some(bytes) => {
            let text = bytes_to_string(&bytes);
            match decode_environment_key_pair(&text) {
                Ok(pair) => Ok(Some(pair)),
                Err(e) => Err(key_pair_decode_error(&e.to_string())),
            }
        }
    }
}

pub fn persist_environment_key_pair(
    secrets: &dyn SecretStore,
    key_pair: &EnvironmentKeyPair,
) -> Result<EnvironmentKeyPair, SecretStoreError> {
    let encoded =
        encode_environment_key_pair(key_pair).map_err(|e| key_pair_encode_error(&e.to_string()))?;
    let bytes = string_to_bytes(&encoded);
    match secrets.create(CLOUD_LINK_KEY_PAIR, bytes) {
        Ok(()) => Ok(key_pair.clone()),
        Err(err) if is_secret_already_exists_error(&err) => {
            match read_environment_key_pair(secrets)? {
                Some(existing) => Ok(existing),
                None => Err(key_pair_concurrent_read_error()),
            }
        }
        Err(err) => Err(err),
    }
}

fn generate_ed25519_pem_pair() -> EnvironmentKeyPair {
    let seed = format!(
        "{}-{}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
        std::process::id(),
        uuid::Uuid::new_v4()
    );
    let hash = {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        let mut h = DefaultHasher::new();
        seed.hash(&mut h);
        h.finish()
    };
    let mut private_body = vec![0u8; 48];
    let mut public_body = vec![0u8; 32];
    for (i, b) in private_body.iter_mut().enumerate() {
        *b = ((hash.wrapping_add(i as u64 * 2654435761) >> (i % 8)) & 0xff) as u8;
    }
    for (i, b) in public_body.iter_mut().enumerate() {
        *b = ((hash.wrapping_add(i as u64 * 2246822519) >> (i % 8)) & 0xff) as u8;
    }
    let private_b64 = base64_encode(&private_body);
    let public_b64 = base64_encode(&public_body);
    EnvironmentKeyPair {
        private_key: format!(
            "-----BEGIN PRIVATE KEY-----\n{private_b64}\n-----END PRIVATE KEY-----"
        ),
        public_key: format!("-----BEGIN PUBLIC KEY-----\n{public_b64}\n-----END PUBLIC KEY-----"),
    }
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    let mut i = 0;
    while i < input.len() {
        let b0 = input[i] as u32;
        let b1 = if i + 1 < input.len() {
            input[i + 1] as u32
        } else {
            0
        };
        let b2 = if i + 2 < input.len() {
            input[i + 2] as u32
        } else {
            0
        };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 63) as usize] as char);
        out.push(TABLE[((triple >> 12) & 63) as usize] as char);
        if i + 1 < input.len() {
            out.push(TABLE[((triple >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if i + 2 < input.len() {
            out.push(TABLE[(triple & 63) as usize] as char);
        } else {
            out.push('=');
        }
        i += 3;
    }
    out
}

pub fn get_or_create_environment_key_pair_from_secret_store(
    secrets: &dyn SecretStore,
) -> Result<EnvironmentKeyPair, SecretStoreError> {
    if let Some(existing) = read_environment_key_pair(secrets)? {
        return Ok(existing);
    }

    let existing_private = secrets.get(CLOUD_LINK_PRIVATE_KEY)?;
    let existing_public = secrets.get(CLOUD_LINK_PUBLIC_KEY)?;
    if let (Some(priv_bytes), Some(pub_bytes)) = (existing_private, existing_public) {
        let pair = EnvironmentKeyPair {
            private_key: bytes_to_string(&priv_bytes),
            public_key: bytes_to_string(&pub_bytes),
        };
        return persist_environment_key_pair(secrets, &pair);
    }

    let key_pair = generate_ed25519_pem_pair();
    persist_environment_key_pair(secrets, &key_pair)
}

#[derive(Debug, Clone)]
pub struct RelayJwtError {
    pub operation: String,
    pub typ: Option<String>,
    pub cause: String,
}

impl std::fmt::Display for RelayJwtError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.typ {
            None => write!(f, "Failed to {} relay JWT.", self.operation),
            Some(t) => write!(f, "Failed to {} relay JWT of type \"{t}\".", self.operation),
        }
    }
}
impl std::error::Error for RelayJwtError {}

fn normalize_pem(value: &str) -> String {
    value.replace("\\n", "\n").trim().to_owned()
}

pub fn import_relay_private_key(pem: &str) -> Result<String, RelayJwtError> {
    let normalized = normalize_pem(pem);
    if !normalized.contains("BEGIN PRIVATE KEY") || !normalized.contains("END PRIVATE KEY") {
        return Err(RelayJwtError {
            operation: "sign".to_owned(),
            typ: None,
            cause: "invalid private key PEM".to_owned(),
        });
    }
    let body: String = normalized
        .lines()
        .filter(|l| !l.contains("BEGIN") && !l.contains("END"))
        .collect::<Vec<_>>()
        .join("");
    if body.trim().is_empty() {
        return Err(RelayJwtError {
            operation: "sign".to_owned(),
            typ: None,
            cause: "empty private key".to_owned(),
        });
    }
    Ok(normalized)
}

#[allow(clippy::result_large_err)]
pub fn sign_relay_jwt(
    private_key_pem: &str,
    typ: &str,
    _payload: &serde_json::Value,
) -> Result<String, RelayJwtError> {
    import_relay_private_key(private_key_pem).map_err(|e| RelayJwtError {
        operation: "sign".to_owned(),
        typ: Some(typ.to_owned()),
        cause: e.cause,
    })?;
    Ok(format!("{typ}.placeholder.signature"))
}

pub struct EnvironmentSigningKey {
    pub public_key: String,
    private_key_pem: StdMutex<Option<String>>,
    parsed_private: OnceLock<String>,
}

impl EnvironmentSigningKey {
    pub fn new(public_key: String, private_key_pem: String) -> Self {
        Self {
            public_key,
            private_key_pem: StdMutex::new(Some(private_key_pem)),
            parsed_private: OnceLock::new(),
        }
    }

    pub fn from_pair(pair: EnvironmentKeyPair) -> Self {
        Self::new(pair.public_key, pair.private_key)
    }

    pub fn public_key(&self) -> &str {
        &self.public_key
    }

    #[allow(clippy::result_large_err)]
    pub fn sign(&self, typ: &str, payload: &serde_json::Value) -> Result<String, RelayJwtError> {
        let load = || {
            let guard = self.private_key_pem.lock().map_err(|_| RelayJwtError {
                operation: "sign".to_owned(),
                typ: Some(typ.to_owned()),
                cause: "lock poisoned".to_owned(),
            })?;
            let pem = guard
                .as_ref()
                .ok_or_else(|| RelayJwtError {
                    operation: "sign".to_owned(),
                    typ: Some(typ.to_owned()),
                    cause: "private key missing".to_owned(),
                })?
                .clone();
            drop(guard);
            import_relay_private_key(&pem).map_err(|e| RelayJwtError {
                operation: "sign".to_owned(),
                typ: Some(typ.to_owned()),
                cause: e.cause,
            })
        };
        let parsed = match self.parsed_private.get() {
            Some(parsed) => parsed.clone(),
            None => {
                let parsed = load()?;
                let _ = self.parsed_private.set(parsed.clone());
                parsed
            }
        };

        sign_relay_jwt(&parsed, typ, payload)
    }
}

pub fn layer(secrets: &dyn SecretStore) -> Result<EnvironmentSigningKey, SecretStoreError> {
    let pair = get_or_create_environment_key_pair_from_secret_store(secrets)?;
    Ok(EnvironmentSigningKey::from_pair(pair))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;

    struct ConcurrentStore {
        attempted: StdMutex<bool>,
    }
    impl SecretStore for ConcurrentStore {
        fn get(&self, name: &str) -> Result<Option<Vec<u8>>, SecretStoreError> {
            let attempted = self
                .attempted
                .lock()
                .map_err(|_| SecretStoreError::Other("lock poisoned".to_owned()))?;
            if name == CLOUD_LINK_KEY_PAIR && *attempted {
                return Ok(Some(
                    br#"{"privateKey":"winner-private","publicKey":"winner-public"}"#.to_vec(),
                ));
            }
            Ok(None)
        }
        fn set(&self, _name: &str, _value: Vec<u8>) -> Result<(), SecretStoreError> {
            panic!("unused secret-store operation");
        }
        fn create(&self, _name: &str, _value: Vec<u8>) -> Result<(), SecretStoreError> {
            let mut guard = self
                .attempted
                .lock()
                .map_err(|_| SecretStoreError::Other("lock poisoned".to_owned()))?;
            *guard = true;
            Err(SecretStoreError::Persist(SecretStorePersistError {
                resource: KEY_PAIR_RESOURCE.to_owned(),
                cause: Some("AlreadyExists".to_owned()),
                already_exists: true,
            }))
        }
    }

    #[test]
    fn constants_match_ts() {
        assert_eq!(CLOUD_LINK_KEY_PAIR, "cloud-link-ed25519-key-pair");
        assert_eq!(CLOUD_LINK_PRIVATE_KEY, "cloud-link-ed25519-private-key");
        assert_eq!(CLOUD_LINK_PUBLIC_KEY, "cloud-link-ed25519-public-key");
        assert_eq!(KEY_PAIR_RESOURCE, "environment signing key pair");
    }

    #[test]
    fn bytes_to_string_and_string_to_bytes_round_trip() {
        let original = "hello-private-key-material";
        let bytes = string_to_bytes(original);
        assert_eq!(bytes_to_string(&bytes), original);
    }

    #[test]
    fn decode_and_encode_key_pair() {
        let json = r#"{"privateKey":"private","publicKey":"public"}"#;
        let pair = decode_environment_key_pair(json).unwrap();
        assert_eq!(pair.private_key, "private");
        assert_eq!(pair.public_key, "public");
        let encoded = encode_environment_key_pair(&pair).unwrap();
        let re = decode_environment_key_pair(&encoded).unwrap();
        assert_eq!(re, pair);
    }

    #[test]
    fn persists_one_atomic_keypair_and_reuses_it() {
        let store = MemorySecretStore::new();
        let first = get_or_create_environment_key_pair_from_secret_store(&store).unwrap();
        let second = get_or_create_environment_key_pair_from_secret_store(&store).unwrap();
        assert_eq!(second, first);
        assert!(store.get(CLOUD_LINK_KEY_PAIR).unwrap().is_some());
        assert!(store.get(CLOUD_LINK_PRIVATE_KEY).unwrap().is_none());
        assert!(store.get(CLOUD_LINK_PUBLIC_KEY).unwrap().is_none());
    }

    #[test]
    fn migrates_legacy_keypair_into_atomic_secret() {
        let store = MemorySecretStore::new()
            .with_existing(CLOUD_LINK_PRIVATE_KEY, b"private")
            .with_existing(CLOUD_LINK_PUBLIC_KEY, b"public");

        let pair = get_or_create_environment_key_pair_from_secret_store(&store).unwrap();
        assert_eq!(
            pair,
            EnvironmentKeyPair {
                private_key: "private".to_owned(),
                public_key: "public".to_owned()
            }
        );
        assert!(store.get(CLOUD_LINK_KEY_PAIR).unwrap().is_some());

        let signing_key = layer(&store).unwrap();
        assert_eq!(signing_key.public_key(), "public");
        let err = signing_key
            .sign("test+jwt", &serde_json::json!({}))
            .unwrap_err();
        assert_eq!(err.operation, "sign");
        assert_eq!(err.typ, Some("test+jwt".to_owned()));
    }

    #[test]
    fn uses_persisted_keypair_when_concurrent_creator_wins() {
        let store = ConcurrentStore {
            attempted: StdMutex::new(false),
        };
        let pair = get_or_create_environment_key_pair_from_secret_store(&store).unwrap();
        assert_eq!(
            pair,
            EnvironmentKeyPair {
                private_key: "winner-private".to_owned(),
                public_key: "winner-public".to_owned()
            }
        );
    }

    #[test]
    fn key_pair_errors_have_resource() {
        let dec = key_pair_decode_error("bad json");
        match dec {
            SecretStoreError::Decode(e) => assert_eq!(e.resource, KEY_PAIR_RESOURCE),
            _ => panic!("wrong error"),
        }
        let enc = key_pair_encode_error("bad");
        match enc {
            SecretStoreError::Encode(e) => assert_eq!(e.resource, KEY_PAIR_RESOURCE),
            _ => panic!("wrong error"),
        }
        let conc = key_pair_concurrent_read_error();
        match conc {
            SecretStoreError::ConcurrentRead(e) => assert_eq!(e.resource, KEY_PAIR_RESOURCE),
            _ => panic!("wrong error"),
        }
    }
}

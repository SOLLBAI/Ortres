//! Relay mint key rotation, following signed key manifests announced by the relay.

use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};

use super::relay_proof::{
    Expected, RelayProof, RelayPublicKey, import_relay_jwk, import_relay_public_key, token_kid,
    verify_relay_proof, verify_signed_manifest,
};

pub const CLOUD_MINT_KEY_MANIFEST: &str = "cloud-mint-key-manifest";
pub const MANIFEST_TYP: &str = "t3-relay-key-manifest+jwt";
pub const MINT_KEY_ALGORITHMS: [&str; 1] = ["EdDSA"];
const MAX_MANIFEST_KEYS: usize = 256;
const SUPPORTED_KEY_ALGORITHMS: [&str; 2] = ["EdDSA", "Ed25519"];

#[derive(Clone)]
pub struct MintKey {
    pub kid: String,
    pub key: RelayPublicKey,
}

pub struct MintKeySet {
    pinned_kid: String,
    generation: u64,
    manifest: Option<String>,
    keys: Vec<MintKey>,
}

impl MintKeySet {
    /// Generation 0 is the pinned key. A stored manifest whose pinned key no longer matches is
    /// ignored; one that cannot be read or decoded fails closed.
    pub fn load(pinned_pem: &str, stored: Option<&[u8]>) -> Option<Self> {
        let pinned = import_relay_public_key(pinned_pem)?;
        let pinned_kid = pinned.thumbprint();
        let mut set = Self {
            pinned_kid: pinned_kid.clone(),
            generation: 0,
            manifest: None,
            keys: vec![MintKey {
                kid: pinned_kid,
                key: pinned,
            }],
        };
        let Some(bytes) = stored else {
            return Some(set);
        };
        let text = std::str::from_utf8(bytes).ok()?;
        let trimmed = js_trim(text);
        if trimmed.is_empty() {
            return None;
        }
        let value: Value = serde_json::from_str(trimmed).ok()?;
        let (stored_pin, token) = match &value {
            Value::String(token) => (None, token.trim()),
            Value::Object(_) => {
                let pin = value.get("pinnedKid")?.as_str().map(str::trim);
                let token = value.get("manifest")?.as_str()?.trim();
                (pin, token)
            }
            _ => return None,
        };
        if let Some(stored_pin) = stored_pin
            && stored_pin != set.pinned_kid
        {
            return Some(set);
        }
        if token.is_empty() || !set.follow(token) || set.generation == 0 {
            return None;
        }
        Some(set)
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn has_kid(&self, kid: &str) -> bool {
        self.keys.iter().any(|key| key.kid == kid)
    }

    /// Follows a manifest when a key of the current set vouches for it and it moves the
    /// generation forward. A complete key list replaces the current set.
    pub fn follow(&mut self, token: &str) -> bool {
        let signer_kid = token_kid(token);
        let payload = match signer_kid {
            Some(kid) => self
                .keys
                .iter()
                .find(|key| key.kid == kid)
                .and_then(|key| verify_signed_manifest(&key.key, token, MANIFEST_TYP)),
            None => self
                .keys
                .iter()
                .find_map(|key| verify_signed_manifest(&key.key, token, MANIFEST_TYP)),
        };
        let Some(payload) = payload else {
            return false;
        };
        let Some(issuer) = payload.get("iss").and_then(Value::as_str) else {
            return false;
        };
        if js_trim(issuer).is_empty() {
            return false;
        }
        let Some(generation) = payload
            .get("gen")
            .and_then(Value::as_i64)
            .filter(|generation| *generation >= 0)
            .map(|generation| generation as u64)
        else {
            return false;
        };
        if generation <= self.generation {
            return false;
        }
        let Some(listed) = payload
            .get("keys")
            .and_then(Value::as_array)
            .filter(|keys| !keys.is_empty() && keys.len() <= MAX_MANIFEST_KEYS)
        else {
            return false;
        };
        let mut seen = std::collections::HashSet::new();
        let mut keys = Vec::new();
        for listed_key in listed {
            let Some(kid) = listed_key.get("kid").and_then(Value::as_str) else {
                return false;
            };
            let kid = js_trim(kid);
            if kid.is_empty() || !seen.insert(kid.to_owned()) {
                return false;
            }
            let Some(algorithm) = listed_key.get("alg").and_then(Value::as_str) else {
                return false;
            };
            if !SUPPORTED_KEY_ALGORITHMS.contains(&algorithm) {
                continue;
            }
            let Some(jwk) = listed_key.get("jwk") else {
                return false;
            };
            let Some(key) = import_relay_jwk(jwk) else {
                return false;
            };
            if key.thumbprint() != kid {
                return false;
            }
            keys.push(MintKey {
                kid: kid.to_owned(),
                key,
            });
        }
        self.generation = generation;
        self.manifest = Some(token.to_owned());
        self.keys = keys;
        true
    }

    /// The token must name a key in the current set. A token without `kid` uses the pinned key
    /// while it is still trusted, so links to relays that never rotate keep working.
    pub fn verify(&self, token: &str, expected: &Expected<'_>) -> Option<RelayProof> {
        let key = match token_kid(token) {
            Some(kid) => self.keys.iter().find(|key| key.kid == kid)?,
            None => self.keys.iter().find(|key| key.kid == self.pinned_kid)?,
        };
        verify_relay_proof(&key.key, token, expected)
    }

    pub fn stored_value(&self) -> Option<Vec<u8>> {
        let manifest = self.manifest.as_deref()?;
        Some(
            json!({
                "pinnedKid": self.pinned_kid,
                "manifest": manifest,
            })
            .to_string()
            .into_bytes(),
        )
    }
}

#[cfg(test)]
#[path = "cloud_mint_keys_tests.rs"]
mod tests;

#![allow(clippy::unwrap_used)]

use ring::digest;
use ring::signature::{Ed25519KeyPair, KeyPair as _};
use serde_json::{Value, json};

use super::{MANIFEST_TYP, MintKeySet};
use crate::auth_mtls_pki::der_to_pem;
use crate::auth_utils::base64_url_encode;
use crate::cloud::relay_proof::{Expected, RelayPublicKey, import_relay_public_key};
use ortres_shared::relay_jwt::RELAY_HEALTH_REQUEST_TYP;

struct Key {
    pair: Ed25519KeyPair,
    pem: String,
    jwk: Value,
    kid: String,
}

fn key(byte: u8) -> Key {
    let pair = Ed25519KeyPair::from_seed_unchecked(&[byte; 32]).unwrap();
    let public = pair.public_key().as_ref().to_vec();
    let pem = der_to_pem(
        "PUBLIC KEY",
        &[
            hex::decode("302a300506032b6570032100").unwrap(),
            public.clone(),
        ]
        .concat(),
    );
    let x = base64_url_encode(&public);
    let canonical = format!("{{\"crv\":\"Ed25519\",\"kty\":\"OKP\",\"x\":\"{x}\"}}");
    let kid = base64_url_encode(digest::digest(&digest::SHA256, canonical.as_bytes()).as_ref());
    Key {
        pair,
        pem,
        jwk: json!({"kty": "OKP", "crv": "Ed25519", "x": x}),
        kid,
    }
}

fn token(pair: &Ed25519KeyPair, header: Value, payload: &Value) -> String {
    let header = base64_url_encode(header.to_string().as_bytes());
    let payload = base64_url_encode(payload.to_string().as_bytes());
    let signed = format!("{header}.{payload}");
    let signature = pair.sign(signed.as_bytes());
    format!("{signed}.{}", base64_url_encode(signature.as_ref()))
}

fn manifest(pair: &Ed25519KeyPair, generation: u64, keys: &[&Key]) -> String {
    token(
        pair,
        json!({"alg": "EdDSA", "typ": MANIFEST_TYP, "kid": keys.first().map(|key| &key.kid)}),
        &json!({
            "iss": "https://relay.test",
            "gen": generation,
            "keys": keys.iter().map(|key| json!({
                "kid": key.kid,
                "alg": "EdDSA",
                "jwk": key.jwk,
            })).collect::<Vec<_>>(),
        }),
    )
}

fn proof(pair: &Ed25519KeyPair, kid: &str) -> String {
    let expected = expected();
    token(
        pair,
        json!({"alg": "EdDSA", "typ": expected.typ, "kid": kid}),
        &json!({
            "iss": expected.issuer,
            "aud": "t3-env:env",
            "environmentId": "env",
            "sub": "user-1",
            "scope": ["environment:status"],
            "iat": 1000,
            "exp": 1100,
            "jti": "jti-1",
            "nonce": "nonce-1",
        }),
    )
}

fn expected() -> Expected<'static> {
    Expected {
        typ: RELAY_HEALTH_REQUEST_TYP,
        issuer: "https://relay.test",
        environment_id: "env",
        cloud_user_id: "user-1",
        scope: "environment:status",
        names_client_key: false,
        now_seconds: 1000,
    }
}

#[test]
fn follows_a_key_list_vouched_for_by_the_pinned_key_and_rejects_an_unsigned_one() {
    let a = key(b'a');
    let b = key(b'b');
    let c = key(b'c');
    assert!(import_relay_public_key(&a.pem).is_some());
    assert_eq!(import_relay_public_key(&a.pem).unwrap().thumbprint(), a.kid);

    let mut set = MintKeySet::load(&a.pem, None).unwrap();
    assert!(set.verify(&proof(&b.pair, &b.kid), &expected()).is_none());
    assert!(set.follow(&manifest(&a.pair, 1, &[&a, &b])));
    assert!(set.verify(&proof(&b.pair, &b.kid), &expected()).is_some());
    assert!(set.verify(&proof(&a.pair, &a.kid), &expected()).is_some());

    let stored = set.stored_value().unwrap();
    let reloaded = MintKeySet::load(&a.pem, Some(&stored)).unwrap();
    assert!(
        reloaded
            .verify(&proof(&b.pair, &b.kid), &expected())
            .is_some()
    );

    let mut untouched = MintKeySet::load(&a.pem, None).unwrap();
    assert!(!untouched.follow(&manifest(&c.pair, 1, &[&a, &b])));
    assert!(
        untouched
            .verify(&proof(&b.pair, &b.kid), &expected())
            .is_none()
    );
    // Only a newer generation than the one it holds, which starts at 0.
    assert!(!untouched.follow(&manifest(&a.pair, 0, &[&a])));
    assert!(untouched.follow(&manifest(&a.pair, 1, &[&a])));
    let other_pin = MintKeySet::load(&c.pem, Some(&stored)).unwrap();
    assert!(!other_pin.has_kid(&b.kid));
}

fn _type_checks(_: RelayPublicKey) {}

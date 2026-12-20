# 2026 X46 cloud environmentKeys analysis

Source: `apps/server/src/cloud/environmentKeys.ts` (154 lines).
Target: `rust/crates/ortresd/src/cloud/environment_keys.rs`.

Selected after preferred issues were already taken: #2321 (PR #3466), #2480 (PR #3462), #2481 (PR #3465), #2665 (PR #3470), #2305/#2307 branches exist. #2026 had no branch/PR/comment.

## Dependency status

| Dependency | Issue state | Actual Rust state |
|---|---|---|
| #1973 X843 relayJwt | **closed Done** (PR #3256) | **Partial**: `relay_jwt.rs` has constants (`RELAY_*_TYP`, `RELAY_HOOK_DELIVERY_HEADER`), `RelayJwtError`, `normalize_relay_issuer`, `decode_relay_jwt`. Missing `normalize_pem`, `import_relay_private_key`, `import_relay_public_key`, `require_ed_dsa`, `sign_relay_jwt`, `verify_relay_jwt`; PR title says "constants, errors and unverified decode". |
| #1134 X794... ServerSecretStore ("imports already available") | **open Backlog** | No `ServerSecretStore` module in `rust/`; only `ortresd/src/secrets/settings_secret_value.rs` and `forge/secret_provider_core/server_secret_resolver.rs`. Missing `get`/`set`/`create`/`get_or_create_random`/`remove`, `SecretStoreDecodeError`, `SecretStoreEncodeError`, `SecretStoreConcurrentReadError`, `SecretStorePersistError`, `is_secret_store_error`, `is_secret_already_exists_error`. |

**Status: BLOCKED.** Per #967 ("if code calls something not ported yet and not in Depends on, stop at that call"), the file cannot be ported standalone: `readEnvironmentKeyPair`/`persistEnvironmentKeyPair`/`getOrCreateEnvironmentKeyPairFromSecretStore` call the unported secret store, `EnvironmentSigningKey.sign` calls `importRelayPrivateKey`/`signRelayJwt` that are absent from the closed #1973 port, and key generation needs Ed25519 JWK generate/export (no ed25519/JWK dependency in `ortres-shared` or `ortresd` Cargo manifests; #967 allowed crate list has no Ed25519 JWK crate). No Rust written.

## Breakdown (when unblocked)

Declarations in scope → Rust mapping:
- Constants: `CLOUD_LINK_KEY_PAIR = "cloud-link-ed25519-key-pair"`, `CLOUD_LINK_PRIVATE_KEY = "cloud-link-ed25519-private-key"`, `CLOUD_LINK_PUBLIC_KEY = "cloud-link-ed25519-public-key"`, `KEY_PAIR_RESOURCE = "environment signing key pair"`.
- `EnvironmentKeyPair { private_key, public_key }` (JSON `privateKey`/`publicKey`), `EnvironmentKeyPairJson` (JSON string), `decodeEnvironmentKeyPair`/`encodeEnvironmentKeyPair` (`Schema.fromJsonString`; invalid JSON/schema → `SecretStoreDecodeError`/`SecretStoreEncodeError` with `resource = KEY_PAIR_RESOURCE`).
- `bytesToString`/`stringToBytes` (UTF-8 TextDecoder/TextEncoder; note TextDecoder replacement semantics).
- Error builders: `keyPairDecodeError`, `keyPairEncodeError`, `keyPairConcurrentReadError` (`SecretStoreConcurrentReadError { resource }`).
- `readEnvironmentKeyPair`: secrets.get(CLOUD_LINK_KEY_PAIR) → None → None; bytes decode error mapped to decode error; Some decoded.
- `persistEnvironmentKeyPair`: encode keypair; `secrets.create(name, bytes)`; on `SecretStoreAlreadyExists` (persist error AlreadyExists) re-read; re-read None → `keyPairConcurrentReadError`; other secret-store error rethrown; returns keyPair.
- `getOrCreateEnvironmentKeyPairFromSecretStore`: existing atomic secret → return; else legacy private+public pair → persist into atomic; else generate Ed25519 keypair (`Jwk.generateKeyPair({algorithm:"EdDSA"})`, export PKCS8 PEM private + SPKI PEM public) and persist.
- `EnvironmentSigningKey`: service with `publicKey` (SPKI PEM) and `sign({typ, payload})` that lazily imports the private key, maps import failure to `RelayJwtError { operation: "sign", typ }`, and signs with `signRelayJwt`; parse lazily so corrupt key material fails sign, not layer startup.
- `layer`: builds `EnvironmentSigningKey` from secret store + Signature service + `getOrCreateEnvironmentKeyPairFromSecretStore`.

## Tests (`apps/server/src/cloud/environmentKeys.test.ts`, 3 cases)

- `persists one atomic keypair secret and reuses it` — first == second; atomic key present; legacy keys absent.
- `migrates a legacy keypair into the atomic secret` — legacy private/public imported; atomic secret present; `EnvironmentSigningKey.publicKey == "public"`; signing with unparseable "private" yields `RelayJwtError` `_tag`.
- `uses the persisted keypair when a concurrent creator wins` — create raises AlreadyExists; re-read winner keypair and return it.

TS cases: 3, Rust cases: 0 (blocked).

## Unblocking dependencies

1. Port `ServerSecretStore` (or verify its issue PR) with error types/predicates.
2. Finish #1973 relayJwt: `importRelayPrivateKey`, `signRelayJwt` (Ed25519 PKCS8/SPKI PEM, EdDSA JWT); add an allowed Ed25519/PKCS8 dependency (or generate the key via existing crypto crate) for key generation.
3. Then port `environment_keys.rs` + the 3 tests.

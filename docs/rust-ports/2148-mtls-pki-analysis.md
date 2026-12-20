# #2148 X20 — auth/MtlsPki.ts lines 1–300

Branch: `feat/2148-mtls-pki` (single issue).

## Dependency status

| Dependency                                      | State  | Evidence                                                                                                                                                                                              |
| ----------------------------------------------- | ------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| #2110 X801 `packages/shared/src/atomicWrite.ts` | Merged | `rust/crates/ortres-shared/src/atomic_write.rs` exists (`write_file_string_atomically`); `ortres-shared` is a dependency of `ortresd`. Not called inside lines 1–300 (only imported for later parts). |

## Checklist

- [x] Read `apps/server/src/auth/MtlsPki.ts` lines 1–300.
- [x] Check #2110 merged in `origin/main`.
- [x] Created `rust/crates/ortresd/src/auth/mtls_pki/mod.rs`.
- [x] Added `#[path = "auth/mtls_pki/mod.rs"] mod auth_mtls_pki;` to `rust/crates/ortresd/src/main.rs`.
- [x] Ported every declaration in lines 1–300 (no TS test; 15 Rust tests cover code branches).
- [x] `cargo test -p ortresd`: 1459 passed, 0 failed, 5 ignored; report bin 11 passed.
- [x] `cargo clippy -p ortresd --all-targets -- -D warnings` clean.
- [x] `rustfmt --edition 2024 --check` clean.

## Declarations

- Constants: `OID_ECDSA_WITH_SHA256`, `OID_COMMON_NAME`, `OID_ORGANIZATION`, `OID_SUBJECT_KEY_ID`, `OID_KEY_USAGE`, `OID_SUBJECT_ALT_NAME`, `OID_BASIC_CONSTRAINTS`, `OID_AUTHORITY_KEY_ID`, `OID_EXT_KEY_USAGE`, `OID_SERVER_AUTH`, `OID_CLIENT_AUTH`, `DEFAULT_CA_TTL_DAYS`, `DEFAULT_SERVER_TTL_DAYS`, `DEFAULT_CLIENT_TTL_DAYS`, `SERVER_RENEWAL_LEAD_MS` — all ported as `pub const` with exact values.
- Schemas/types: `MtlsClientRecord`, `MtlsRegistryFile`, `MtlsRegistryJson` (alias to `String`), `decodeRegistryJson`, `encodeRegistryJson`, `MtlsPaths`, `MtlsServerMaterials`, `IssuedMtlsClientBundle`, `MtlsPkiError` — ported as serde camelCase structs and JSON helpers; `decode_registry_json` rejects `version != 1`; `MtlsPkiError::message` keeps `Local mTLS PKI failed (<operation>): <detail>`.
- Functions: `resolveMtlsPaths`, `derLength`, `derTag`, `derSequence`, `derSet`, `derIntegerBytes`, `derInteger`, `derBoolean`, `derBitString`, `derOctetString`, `derUtf8String`, `derOid`, `derExplicit`, `derTime`, `derName`, `derExtension`, `parseIpv4Bytes`, `parseIpv6Bytes`, `encodeSanExtension`, `computeKeyId`, `generateSerialNumber`, `derToPem`, `normalizeCertSerial`, `normalizeCertFingerprint` — all ported.
- Rust signature adaptations: `derTime` takes `&jiff::Timestamp` (UTC via `TimeZone::UTC.to_datetime`); `computeKeyId` takes SPKI DER bytes `&[u8]` (Node exported SPKI DER before hashing); `generateSerialNumber` returns `(Vec<u8>, String)` using `uuid::Uuid::new_v4()` random bytes (16 bytes, high bit cleared, low bit set, uppercase hex).

## Notes / questions

- `signX509Certificate` and all later functions start at line 301 and are out of scope (later parts of X20).
- `did: NodeCrypto.createHash`/`randomBytes`/`generateKeyPair` are Node APIs; this slice uses `sha2` + `uuid` already in `ortresd` dependencies. The later signing slice will need P-256 signing (`p256` is already a dependency).
- No TS test exists for this file; 15 Rust tests are derived from the code branches with constant/message values from the TS lines.

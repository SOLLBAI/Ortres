# #2093 X668 credentialStore — dependency analysis and port status

Source: `packages/provider-cursor/src/server/credentialStore.ts` (111 lines).
Target: `rust/crates/ortres-provider/src/provider_cursor/server_credential_store.rs` (registered in `ortres-provider/src/lib.rs` `provider_cursor` block).

## Selection note

#2086 `snapshotSettings` and #2087 `subagentProjection` were already taken by parallel workers (`feat/2086-snapshot-settings` PR #3492, `feat/2087-subagent-projection` PR #3503), so this task took the next free single-issue port #2093.

## Dependency check

- #1903 (X621 `ProviderHost.ts`) CLOSED: `rust/crates/ortres-provider/src/provider_core/server_provider_host.rs` provides `ProviderHost`, `ProviderCredentials` (`binding`, `get`, `set`, `remove`), `ProviderCredentialsBinding`, `ProviderCredentialError`. ✅
- `futures`, `serde_json`, `tempfile` already available in `ortres-provider`. ✅

Result: READY — implemented.

## Implemented declarations (all in scope)

- `Credentials { version: i64 (must be 1), backendUrl, apiKey, createdAtMs: f64, apiKeyExpiresAtMs?: f64, email?: String }` with camelCase serde and optional keys omitted when None (`optionalKey` behavior).
- `decodeCredentials(raw) -> Result<Credentials, String>`: JSON parse + version==1 + finite createdAtMs / optional expiry validation.
- `encodeCredentials(&Credentials) -> Result<String, String>`: version check + JSON serialization with optional fields omitted when None.
- `makeCursorCredentialStore(host, instanceId, legacyFile?) -> { store, binding }`:
  - obtains `host.credentials("cursor", instanceId)`.
  - legacy migration when legacyFile provided: reads file (read failure -> no-op, matching `Effect.option`); compares stored bytes via lossy UTF-8 `decodeCredentials`; if stored missing/invalid and legacy decodes, sets stored to legacy bytes; removes legacy file; migration errors are swallowed like TS `Effect.catch(logWarning)`.
  - returns store handle (`load`, `save`, `clear`) with the credentials binding; `save` maps encode errors to `"Cursor returned an unsupported credential format."`, load returns None for missing/invalid bytes, clear calls remove.
- `readStoredCursorApiKey(host, instanceId) -> Option<String>`: stored decode, returns apiKey when no expiry or expiry > current epoch ms, else None.
- Rust-specific handle structs `CursorCredentialStore`, `CursorCredentialStoreHandle`, `CursorCredentialBinding` map the TS returned `{ store, binding }` and `SdkCredentialStore` object shape.

## Tests

`credentialStore.test.ts` expanded cases: 4 legacy migration `it.effect.each` + 1 restore/sign-out case + 4 optional-field `it.effect.each` = **9 cases**; Rust **9** tests matching:
1. imports legacy sign-in (`test-only-legacy-key`, file deleted);
2. keeps newer stored sign-in (`test-only-current-key`, file deleted);
3. replaces damaged stored sign-in (`damaged` -> legacy key, file deleted);
4. discards damaged legacy file (`damaged` -> None, file deleted);
5. restores credentials in new controller, damaged stored -> None, resave, clear personal keeps work `test-only-work-key`;
6. undefined email restores expiry only;
7. undefined expiry restores email only;
8. both optional undefined -> both None;
9. both optional omitted in serialized JSON and restored equal.

Verify:
```
cargo fmt --check
cargo clippy -p ortres-provider --all-targets -- -D warnings
cargo test -p ortres-provider server_credential_store   # 9 passed
```

## Self-check notes

- No placeholders/unwrap/expect/panic outside `#[cfg(test)]`; exact strings (`"cursor"`, credential JSON keys, error detail).
- Uses the #1903 `ProviderHost`/`ProviderCredentials` port; no copied contract types.

# Rust port analysis: credentialStore (#2093 X668)

Source: `packages/provider-cursor/src/server/credentialStore.ts` (111 lines).
Target from issue: `rust/crates/ortres-provider/src/provider_cursor/server_credential_store.rs`.
Branch: `feat/2093-credential-store` (single issue only).
Status: **BLOCKED — docs only, no Rust file added.**

> The task message suggested `rust/crates/ortres-provider-cursor/src/credential_store.rs`, but no `ortres-provider-cursor` crate exists. The issue Files section names `rust/crates/ortres-provider/src/provider_cursor/server_credential_store.rs`.

## Dependency status

| Dependency                   | State  | Notes                                                                                                                                                                                                                                        |
| ---------------------------- | ------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| #1903 X621 `ProviderHost.ts` | CLOSED | `server_provider_host.rs` exists with `ProviderHost.credentials(provider, instance_id)` returning `ProviderCredentials { binding, get, set, remove }`; `ProviderSetupError` also exists in `provider_core/server_provider_auth_flow/mod.rs`. |

## TS test run

`npx vp test run src/server/credentialStore.test.ts` from `packages/provider-cursor` passed: **9 tests passed** (4 legacy migration `it.effect.each` cases + 1 restore/sign-out isolation case + 4 optional-field `it.effect.each` cases).

## Why blocked

1. `ProviderInstanceId` is imported from `@ortres/contracts`; no generated standalone `ProviderInstanceId` type exists in `ortres-types` (Rust uses bare `&str`/`String` in `ProviderHost.credentials`).
2. `SdkCredentialStore` and `StoredSdkCredentials` come from `@cursor/sdk`; only `CursorSdkError` is ported in `server_sdk.rs` (#1922). No SDK credential types exist yet in `ortres-provider`.
3. API model mismatch: TS `makeCursorCredentialStore` returns `{ store: SdkCredentialStore, binding }` where `load/save/clear` return Promises produced via `Effect.runPromiseWith`; Rust `ProviderCredentials` closures are synchronous `Result` functions. The port needs a decision on an async trait/struct vs sync closures and how `ProviderSetupError` errors surface from the SDK-facing methods.
4. Legacy migration uses Effect `FileSystem` (`readFileString` option, `remove`), `TextDecoder`/`TextEncoder`, and logs warning on caught migration failure; needs decisions for file helpers (existing `ortres-fs` vs `tokio::fs`) and warning/log sink.

## Checklist (declarations in scope)

- [ ] `Credentials` — NOT DONE: needs `decodeCredentials`/`encodeCredentials` serde model and optional-field omission semantics; blocked with the module group (no partial file added).
  - Shape: `{ version: 1, backendUrl: string, apiKey: string, createdAtMs: finite number, apiKeyExpiresAtMs?: finite number, email?: string }`.
- [ ] `decodeCredentials` — NOT DONE: blocked on shared `Credentials` serde model.
- [ ] `encodeCredentials` — NOT DONE: blocked on shared `Credentials` serde model (omit undefined optional fields; encode failure maps to `ProviderSetupError { instanceId, operation: "credentials", detail: "Cursor returned an unsupported credential format." }`).
- [ ] `makeCursorCredentialStore` — NOT DONE: blocked on missing `SdkCredentialStore` type, `ProviderInstanceId`, and async/sync store API decision; also legacy file migration helpers.
- [ ] `readStoredCursorApiKey` — NOT DONE: blocked on missing `ProviderInstanceId` and shared credential decode; behavior: return stored `apiKey` only when `apiKeyExpiresAtMs` is absent or `> now`, otherwise undefined.

## Behavior notes (for unblocked port)

- `makeCursorCredentialStore(instanceId, legacyFile?)` obtains `ProviderHost.credentials("cursor", instanceId)`.
- If `legacyFile` given: read legacy string (missing/error => skip); read stored bytes; if stored missing or decodes invalid AND legacy decodes valid, set stored to legacy bytes; then always remove legacy file (even if legacy damaged); migration catch logs warning `"Could not migrate legacy Cursor credentials"` and continues.
- `store.load`: `None` => undefined; `Some(bytes)` decode UTF-8 then decode credentials, invalid => undefined (never throws).
- `store.save`: encode credentials, map encode errors to `ProviderSetupError` with detail `"Cursor returned an unsupported credential format."`, then `credentials.set(bytes)`; undefined optional fields are omitted on encode.
- `store.clear`: `credentials.remove()`.
- `readStoredCursorApiKey`: `None` or undecodable => undefined; otherwise check expiry against current time in ms.
- Binding returned is `ProviderCredentials.binding` (owner/key; `ProviderHost` already scopes accounts).

## Tests to port once unblocked

`credentialStore.test.ts` 9 cases:

1. legacy imports: legacy valid + stored undefined => `test-only-legacy-key`.
2. keeps newer stored: legacy valid + stored valid current => `test-only-current-key`.
3. replaces damaged stored: legacy valid + stored "damaged" => `test-only-legacy-key`.
4. discards damaged legacy: legacy "damaged" + stored undefined => undefined; legacy file deleted in all four.
5. restore/sign-out isolation: save personal + work, create new store for personal, load equals credentials, corrupt personal => load undefined, save+clear personal => personal undefined and work keeps `test-only-work-key`.
   6.–9. optional fields in new store: undefined email, undefined expiry, both undefined, both omitted => only defined optional fields present on load.
   Each case also asserts legacy file no longer exists (`fileSystem.exists(legacyFile)` false).

## Unblock requirements / questions

1. Port/expose `@cursor/sdk` `SdkCredentialStore` and `StoredSdkCredentials` types (or approve a Rust trait/struct mapping).
2. Generate `ProviderInstanceId` in `ortres-types` (or approve bare `String` parameter per `ProviderHost`).
3. Decide async store interface vs sync `ProviderCredentials` closures and file-system helper choice for legacy migration.
4. Existing combined blocker analysis: PR #3409 (`docs/rust-ports/2090-2099-cursor-grok-analysis.md`) on branch `docs/2090-2099-cursor-grok-analysis`.

## Verification

Docs-only; no Rust files changed. `git diff --stat origin/main` contains only this analysis file.

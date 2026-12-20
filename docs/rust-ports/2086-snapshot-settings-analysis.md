# Rust port analysis: snapshotSettings (#2086 X641)

Source: `packages/provider-core/src/server/snapshotSettings.ts` (46 lines).
Target from issue: `rust/crates/ortres-provider/src/provider_core/server_snapshot_settings.rs`.
Status: **BLOCKED — docs only, no Rust file added.**

> The task message suggested `rust/crates/ortres-provider-core/src/snapshot_settings.rs`, but no `ortres-provider-core` crate exists. The issue Files section names `rust/crates/ortres-provider/src/provider_core/server_snapshot_settings.rs`.

## Dependency status

| Dependency                   | State  | Notes                                                                           |
| ---------------------------- | ------ | ------------------------------------------------------------------------------- |
| #1903 X621 `ProviderHost.ts` | CLOSED | `rust/crates/ortres-provider/src/provider_core/server_provider_host.rs` exists. |

## Existing Rust surface

- `ProviderHostSettings` exposes `get` / `with_snapshot` / `changes` / `subscribe` using untyped `serde_json::Value` settings and `String` errors.
- `ProviderHost` is passed explicitly and has no generated `ServerSettings` or `ServerSettingsError` type.

## Why blocked

- `snapshotSettings.ts` imports `ServerSettings` and `ServerSettingsError` from `@ortres/contracts`; no standalone generated `ServerSettings`/`ServerSettingsError` type exists in `ortres-types` (`server.rs` has settings field structs with `enableProviderUpdateChecks`, and only a `ServerSettingsError` enum tag variant).
- Per port rules, missing generated contract types go under QUESTIONS rather than writing a local copy.
- Need decisions for: generated `ServerSettings` vs existing `Value` snapshots, `ServerSettingsError` vs `String` host errors, `Equal.equals` deep-equality semantics for `haveProviderSnapshotSettingsChanged`, and the Rust return shape of the `{ getSettings, streamSettings }` pair.

## Checklist (declarations in scope)

- [ ] `ProviderSnapshotSettings` — NOT DONE: blocked on missing generated `ServerSettings` / `ServerSettingsError` and error model.
- [ ] `makeProviderSnapshotSettings` — NOT DONE: depends on `ServerSettings.enableProviderUpdateChecks`.
- [ ] `haveProviderSnapshotSettingsChanged` — NOT DONE: blocked by missing `ProviderSnapshotSettings` and deep-equality decision.
- [ ] `makeProviderSnapshotSettingsSource` — NOT DONE: `ProviderHost` settings use `Value` and `String` errors.

## Tests

There is no `snapshotSettings.test.ts`. No Rust tests were added because no Rust implementation was written. Once unblocked: test same/different `provider` and `enableProviderUpdateChecks` values, and `getSettings`/`streamSettings` mapping using code values.

## Verification

Docs-only; no Rust files changed. Related combined analysis: PR #3406 (`docs/2055-2086-analysis`, `docs/rust-ports/2055-2086-workflows-provider-analysis.md`).

## Unblock requirements

1. Generate standalone `ServerSettings` and `ServerSettingsError` in `ortres-types` (or approve using `Value` + `String`).
2. Add the `server_snapshot_settings` module line with explicit approval.
3. Implement the four scoped declarations and branch tests.

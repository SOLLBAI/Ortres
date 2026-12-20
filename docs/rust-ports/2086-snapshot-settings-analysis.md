# 2086 X641 snapshotSettings analysis

Source: `packages/provider-core/src/server/snapshotSettings.ts` (46 lines, no TS test).
Target: `rust/crates/ortres-provider/src/provider_core/server_snapshot_settings.rs` (the `ortres-provider-core` crate does not exist; provider-core modules live under `ortres-provider/src/provider_core/`).

## Dependency status

| Dependency | Status |
|---|---|
| #1903 X621 ProviderHost | Done/merged; `provider_core/server_provider_host.rs` provides `ProviderHostSettings` (`get`, `changes` stream). |

Ready.

## Ported

`rust/crates/ortres-provider/src/provider_core/server_snapshot_settings.rs` + `pub mod server_snapshot_settings;` in `provider_core/mod.rs`:
- `ProviderSnapshotSettings<Settings> { provider, enable_provider_update_checks }`.
- `make_provider_snapshot_settings` (private): reads `settings.enableProviderUpdateChecks` with default `true` matching ServerSettings decoding default.
- `have_provider_snapshot_settings_changed` (structural equality).
- `make_provider_snapshot_settings_source`: takes provider plus explicit ProviderHost settings parts (`settings_get` getter and `settings_changes` stream), returns initial `Result<ProviderSnapshotSettings, String>` and mapped `BoxStream`.
- 4 branch tests (no TS test exists): default/true/false flag decoding, change detection on provider/flag, initial + stream mapping, get error propagation. TS cases: 0, Rust cases: 4.

Verify: `cargo fmt --check`, `cargo clippy -p ortres-provider --all-targets -- -D warnings`, `cargo test -p ortres-provider server_snapshot_settings` (4 pass).

## QUESTIONS / adaptations

- `ServerSettings` and `ServerSettingsError` are not standalone generated types in `rust/crates/ortres-types` (settings live in generated RPC config structs with optional fields); the port accepts `serde_json::Value` settings and `String` errors, matching `ProviderHostSettings` in `server_provider_host.rs`. `enableProviderUpdateChecks` default true matches `packages/contracts/src/settings.ts`.
- `ProviderHost` is a service in TS; per rules it is passed explicitly as the settings getter and change stream because `ProviderHost` owns a non-clonable stream. `getSettings` is evaluated eagerly when building the source (TS Effect is lazy); streamSettings maps the host change stream.

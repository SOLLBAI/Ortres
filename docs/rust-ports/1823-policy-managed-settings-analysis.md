# #1823 X294 policy/managedSettings.ts analysis

Issue: [#1823](https://github.com/SOLLBAI/Ortres/issues/1823) — port part 1 of
`apps/server/src/policy/managedSettings.ts` (shared types and helpers) to
`rust/crates/ortresd/src/policy/managed_settings/mod.rs`.

## Dependencies

- Issue **Depends on**: nothing (start now).
- `apps/server/src/settingsSecrets.ts` is covered by umbrella #1134. The umbrella issue
  (#1134) is still open, but its parts are merged (e.g. #3118, #3107, #3125, #3130, #3135).
  Part 1 does not call `mapSettingsSecrets` (that call is in `makeManagedSettings`, which is not
  in the declarations in scope), so nothing from `settingsSecrets.ts` is needed here.
- `isRuntimeModeAbove` is in `packages/contracts/src/providerPolicy.ts`; no shared Rust type
  exists, so `RuntimeMode` is defined locally from the contract literals/ranks (same approach as
  `ortres-orchestration/src/dispatch_mode_limit.rs`).

## Branch

`feat/1823-policy-managed-settings`, based on `origin/main` `60bb93274`.

## Files

- `rust/crates/ortresd/src/policy/managed_settings/mod.rs` (port + 12 branch tests)
- `rust/crates/ortresd/src/main.rs` (module line `managed_settings`)

## Blockers / questions (why some declarations are NOT DONE)

- `ServerSettings` (and `ProjectSettingsOverrides`) have no generated Rust type in
  `rust/crates/ortres-types`; only RPC payload types are generated.
- `encodeSettings`, `decodeSettings` and `decodeSettingsExit` are the contract schema
  encode/decode for `ServerSettings`. The partial field decoders in
  `settings_plain.rs` / `settings_nested.rs` / `settings_models.rs` are private to
  `server_settings.rs`'s pipeline and are not a full schema encode/decode.
- `DEFAULT_SERVER_SETTINGS` (built by decoding `{}` with the `ServerSettings` schema) and
  `withIdleCompaction` have no Rust port yet; `unmanagedSettings.defaults` needs the former.

Because of these, settings values are handled as `serde_json::Value` in this port and
`encodeSettings`, `decodeSettings`, `decodeSettingsExit`, and `unmanagedSettings` are not
implemented (no stubs with made-up values).

## Checklist — declarations in scope

- [ ] `encodeSettings` — NOT DONE: missing generated `ServerSettings` schema/encoder.
- [ ] `decodeSettings` — NOT DONE: missing generated `ServerSettings` schema/decoder.
- [ ] `decodeSettingsExit` — NOT DONE: missing generated `ServerSettings` schema/decoder.
- [x] `PROJECT_OVERRIDE_KEYS` — 28 keys from `ProjectSettingsOverrides.fields` contract order.
- [x] `UNMANAGEABLE_KEYS` — 4 keys.
- [x] `DERIVED_FROM` — `compactIdleThreads -> idleCompaction`.
- [x] `OVERRIDDEN_BY` — `storageCleanup.worktree -> worktreeCleanup`.
- [x] `Segments` — `Vec<String>`.
- [x] `syncIdleCompaction` — sets `idleCompaction` and the legacy `compactIdleThreads` switch
      (inline contract behavior because `withIdleCompaction` is not ported).
- [x] `isRecord`.
- [x] `getPath`.
- [x] `current` — local variable loop in `get_path`.
- [x] `setPath` — sets, creates nested objects, and deletes with `None` (`undefined`).
- [x] `record` — local variable in `set_path`.
- [x] `fillMissing`.
- [x] `next` — local variable in `fill_missing`.
- [x] `jsonEqual`.
- [x] `leftKeys` / `rightKeys` — object key comparison in `json_equal` (JSON has no
      `undefined`-valued properties, so no filter is possible/needed).
- [x] `matchesLock`.
- [x] `addsKeys`.
- [x] `ManagedSettings` — struct with the interface fields over `Value`; `vetWrite` returns the
      tagged result object.
- [ ] `unmanagedSettings` — NOT DONE: `defaults` requires `DEFAULT_SERVER_SETTINGS`, which does
      not exist in Rust yet.
- [x] `Entry`.
- [x] `Lock`.
- [x] `lockTargets`.
- [x] `projects` / `projectTargets` — locals in `lock_targets`.
- [x] `clampDefaultRuntimeModes`.
- [x] `projectsAbove` — local in `clamp_default_runtime_modes`.

## Part 1 folder

The issue says the TS file is split into parallel parts and `mod.rs` holds the `mod` lines for
the other parts. No other part files exist yet and no sibling part issues are open, so no
`mod` lines for other parts were added.

## Tests

The TS file has no test file. 12 Rust tests cover the implemented branches: constants, `isRecord`,
`getPath`, `setPath` (create/overwrite/delete/non-object/empty segments), `fillMissing`,
`jsonEqual`, `matchesLock`, `addsKeys`, `lockTargets` (plain key, project override key, missing
overrides), `syncIdleCompaction`, `clampDefaultRuntimeModes` (no-op, global, project, both,
unknown mode), and runtime-mode ranking. TS cases: 0 (no TS test), Rust cases: 12.

## Verify

```text
cd rust
cargo fmt --check
cargo clippy --workspace -- -D warnings
cargo test -p ortresd
```

All pass.

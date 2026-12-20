# X1067 `packages/provider-acp-registry/src/` small files — Rust port analysis

Snapshot: `origin/main` at `60bb93274` (2026-12-19). Issue: #2648. Targets: `rust/crates/ortres-provider/src/provider_acp_registry/client.rs` (+ `server.rs`/same-folder files per TS).

**Result: BLOCKED by open `Depends on` issues and unported `provider-core/client` helpers.** This branch is docs-only (`feat/2648-provider-acp-registry`); no Rust code is drafted. Selected as a free unclaimed issue after manager-suggested #2024/#2028/#2029 (PR #3431 open) and #2026 (comment + PR #3477 already open) were taken.

## Dependency status

Issue `Depends on` lists:
- #2265 X558 `AcpRegistrySupport.ts` 1–301 — **OPEN / Backlog** with comments reporting BLOCKED (verified; PRs #3437/#3438 docs-only open).
- #2334–#2338 X559–X563 `AcpRegistrySupport.ts` remaining slices — open/Backlog.
- #2556 X564 `adapter.ts` 1–559 — open/Backlog.
- #2599 X570, #2624 X571, #2625 X572, #2626 X573 `driver.ts` slices — open/Backlog.
- #1893 X586 `settings.ts` — open/Backlog.
- #1899 X617 `packages/provider-core/src/client.ts` — open/Backlog.

Per rule 1, #2648 stops here: the registry support/driver/adapter/settings/client helpers are not merged. (Some merged sibling files exist: `server_acp_registry_runtime_coordinator.rs`, `server_extension_binary.rs`, `server_m3_native_acp.rs`, `settings.rs`, `server_copilot_acp.rs`, `server_devin_acp.rs`, `server_droid_acp.rs`, `server_omp_acp.rs`, `server_opencode_acp.rs`, `server_mcp_transport.rs`.)

## Files and declarations

- **`packages/provider-acp-registry/src/client.ts` (20+ lines):** `acpRegistryClient = defineProviderClient({ driverKind: ProviderDriverKind.make("acpRegistry"), label: "ACP Registry", settingsSchema: AcpRegistrySettings, hasDefaultInstance: false, icon: { viewBox: "0 0 576 220", fill: { light: "#000000", dark: "#FFFFFF" }, paths: [{ d: "<long SVG path from TS line 16>" }] } })`.
  - Needs `defineProviderClient` / provider client definition from `provider-core/client.ts` (#1899, not ported), `ProviderDriverKind` contract (not generated in `ortres-types` — see previous #2055/#2085/#2095 findings), `AcpRegistrySettings` schema from `./settings.ts` (#1893; Rust `provider_acp_registry/settings.rs` exists but schema bridge/port status to verify). SVG path literal must be copied byte for byte from TS.
  - Rust target mapping: `acpRegistryClient` -> `pub` const/definition or function returning provider client definition (no new public names beyond TS `acpRegistryClient`; exact types depend on #1899's Rust API shape).
- **`packages/provider-acp-registry/src/server.ts` (6 lines):**
  - `export { AcpRegistryDriver, type AcpRegistryDriverEnv } from "./server/driver.ts"`; `export { AcpRegistryAdapterV2Driver, type AcpRegistryAdapterV2DriverEnv } from "./server/adapter.ts"`; `export { acpRegistryManagedBinaryDirectories } from "./server/AcpRegistrySupport.ts"`.
  - In Rust re-exports map to `pub use`/re-export items from the target modules (or module files): `AcpRegistryDriver`, `AcpRegistryDriverEnv`, `AcpRegistryAdapterV2Driver`, `AcpRegistryAdapterV2DriverEnv`, `acpRegistryManagedBinaryDirectories`. All depend on #2556 (`adapter.ts`), #2599/#2624–#2626 (`driver.ts`), #2265 (`AcpRegistrySupport`), all unmerged. In Rust each TS file maps to a sibling Rust file/folder; `server.rs` is only re-exports, so porting it before the sources yields no usable public items and would be stubs (forbidden).

## Tests

No TypeScript test for these files (issue says write branch tests from code branches). Since the client definition has no behavior beyond object construction and the server file is pure re-exports, real tests need the ported `defineProviderClient`, settings schema, and modules; TS cases: 0, Rust cases: 0 (NOT DONE until dependencies exist).

## Blockers / questions

1. Wait for #2265, #2334–#2338, #2556, #2599, #2624–#2626, #1893, #1899 to merge and close.
2. Verify `ProviderDriverKind` generation in `ortres-types` and Rust `defineProviderClient` API from #1899; confirm mapping of `acpRegistryClient` const and SVG icon schema fields.
3. `provider_acp_registry/settings.rs` exists in Rust; verify whether it exposes the schema needed by `settingsSchema` or depends on #1893.
4. Branch `feat/2648-provider-acp-registry`; docs-only, no Rust code written; PR uses `Refs #2648`.

— Ortres

# X1103 `source-control-tanstack-source/src/server/driver.ts` — Rust port analysis

Snapshot: `origin/main` at `60bb93274` (2026-12-19). Issue: #2615. Target: `rust/crates/ortresd/src/forge/source_control_tanstack_source/server_driver.rs`.

**Result: BLOCKED by open `Depends on` issues and unported TanStack provider layers.** This branch is docs-only (`feat/2615-tanstack-source-driver`); no Rust code is drafted. Selected as a free unclaimed issue after manager-suggested #2026 (already has BLOCKED comment + PR #3477), #2028/#2029 (branches checked out in other worktrees + PR #3431), and #2033 (PR #3431) were all taken.

## Dependency status

| Dependency | State | Evidence |
| --- | --- | --- |
| #1996 X905 `source-control-core/server/driver.ts` | Closed Done, PR #3305 merged | `ortresd/src/forge/source_control_core/server_driver.rs` exists: `SourceControlMediaRequest`, `SourceControlSignIn`, `SourceControlDriverInstance`, `SourceControlDriverServices = Value`, `SourceControlDriver { kind, definition, make }`, `define_source_control_driver`. |
| #2467 X1018 `TanStackSourceApi.ts` | **Open / Backlog** | Confirmed open, no linked PR/comment; Rust `source_control_tanstack_source/` has no `server_tan_stack_source_api.rs`. |
| #2367 X1019 `TanStackSourceCredentials.ts` | Open / Backlog (listed) | Not ported. |
| #2533 / #2534 / #2588 / #2535 / #2589 X1020–X1024 TanStack issue tracker/PR provider/source-control provider | Open / Backlog (listed) | Not ported. |
| #2220 X1031 `src/shared/definition.ts` | **Open / Backlog** | Confirmed open, no linked PR; Rust folder has no `shared_definition.rs` (only `shared_icon.rs`, `server_tan_stack_source_auth_status.rs`, `server_tan_stack_source_listing.rs` from other issues). |

Per rule 1, #2615 stops here. (`provider_acp`/others recent ports don't include TanStack provider modules.)

## Additional missing inputs

- **`withOwnServices` is not in Rust `server_driver.rs`:** TS imports `defineSourceControlDriver, withOwnServices`; the Rust core driver module has `define_source_control_driver` but no `with_own_services` function (verify #1996 surface; targeted search of `server_driver.rs` shows only `define_source_control_driver`). Porting `driver` cannot compose `make: withOwnServices(makeInstance, services)` without that helper or `Layer.provideMerge` equivalent.
- **TanStack module layers absent:** `TanStackSourceApi.layer`, `TanStackSourceCredentials.layer`, `TanStackSourceSourceControlProvider.make`/`makeDiscovery`, `TanStackSourcePullRequestProvider.make`, `TanStackSourceIssueTracker.make` all unported.
- **Definition absent:** `definition` from `../shared/definition.ts` (#2220) missing; its `.kind` string is needed for driver `kind` field.
- **Effect `Layer` composition:** `services = TanStackSourceApi.layer.pipe(Layer.provideMerge(TanStackSourceCredentials.layer))`; `makeInstance = Effect.all({ sourceControl, discovery, pullRequests, issues })`; `driver = defineSourceControlDriver({ kind: definition.kind, definition, make: withOwnServices(makeInstance, services) })`. Rust mapping needs explicit service constructors/parameter passing (no Effect Layer); design depends on the unported providers' Rust APIs.

## Declarations in scope checklist

- `services` (private const): merged layer `TanStackSourceApi.layer` provided-merge `TanStackSourceCredentials.layer`; maps to explicit service assembly once both modules exist, likely private helper/const (no new public name).
- `makeInstance` (private const): Effect.all of `TanStackSourceSourceControlProvider.make`, `TanStackSourceSourceControlProvider.makeDiscovery`, `TanStackSourcePullRequestProvider.make`, `TanStackSourceIssueTracker.make`; maps to per-instance constructor returning struct with source_control/discovery/pull_requests/issues fields (private; exact types from unported providers).
- `driver` (exported const): `defineSourceControlDriver({ kind: definition.kind, definition, make: withOwnServices(makeInstance, services) })`; Rust `pub` item `DRIVER` or `driver` mapping to `SourceControlDriver` from core driver; requires `with_own_services` equivalent and `definition` port. No other logic/messages/constants in this 29-line file.

## Tests

No TypeScript test (`packages/source-control-tanstack-source/src/server/driver.test.ts` does not exist). Write Rust branch tests (driver kind/definition wiring and service injection) once dependencies exist; TS cases: 0, Rust cases: 0 (NOT DONE; no stubs).

## Blockers / questions

1. Wait for #2467, #2367, #2533, #2534, #2588, #2535, #2589, #2220 to merge; confirm #1996's `with_own_services` status (not present in `server_driver.rs`; either lives elsewhere or needs port/extension).
2. Rust service assembly for Effect `Layer.provideMerge` / `Effect.all` needs explicit constructor conventions from those provider ports; `definition.kind` string comes from #2220.
3. Branch `feat/2615-tanstack-source-driver`; docs-only, no Rust code written; PR uses `Refs #2615`.

— Ortres

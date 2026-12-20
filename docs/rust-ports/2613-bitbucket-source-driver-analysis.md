# X1091 `source-control-bitbucket/src/server/driver.ts` — Rust port analysis

Snapshot: `origin/main` at `60bb93274` (2026-12-19). Issue: #2613. Target: `rust/crates/ortresd/src/forge/source_control_bitbucket/server_driver.rs`.

**Result: BLOCKED by open `Depends on` issues and unported Bitbucket provider layers.** This branch is docs-only (`feat/2613-bitbucket-source-driver`); no Rust code is drafted. Selected as a free unclaimed issue after #2081 was already implemented in PR #3419 (branch `feat/2091-2094-2113-2081-cursor-shared`).

## Dependency status

| Dependency | State | Evidence |
| --- | --- | --- |
| #2285 / #2354 / #2355 / #2356 X883–X886 `BitbucketApi.ts` slices | Open / Backlog (issue lists; no linked PRs in tracker) | No `server_bitbucket_api` in Rust `source_control_bitbucket/` (only `shared_icon.rs`). |
| #2443 / #2523 X887–X888 `BitbucketPullRequestApi.ts` slices | Open / Backlog | Not ported. |
| #2581 X889 `BitbucketPullRequestProvider.ts` | Open / Backlog | Not ported. |
| #2444 X890 `BitbucketSourceControlProvider.ts` | Open / Backlog | Not ported. |
| #2196 X894 `src/shared/definition.ts` | Open / Backlog | Not ported (`definition.kind` unavailable). |
| #1996 X905 `source-control-core/server/driver.ts` | Closed Done, PR #3305 merged | `ortresd/src/forge/source_control_core/server_driver.rs`: `SourceControlDriverInstance`, `SourceControlDriverServices = Value`, `SourceControlDriver { kind, definition, make }`, `define_source_control_driver`; **`withOwnServices` is not present in this Rust file** (same gap as #2615). |

Per rule 1, #2613 stops here.

## Additional missing inputs

- **`withOwnServices` missing** from Rust core driver module; `make: withOwnServices(makeInstance, services)` cannot compose without it or a chosen Rust equivalent.
- **Bitbucket module layers absent:** `BitbucketPullRequestApi.layer`, `BitbucketApi.layer`, `BitbucketSourceControlProvider.make`/`makeDiscovery`, `BitbucketPullRequestProvider.make`; note `src/shared/definition.ts` (used for `definition`) absent; `Layer.provideMerge`/`Layer.orDie`, `Effect.all`, `Effect Layer` services have no Rust mapping yet.
- `Effect` service layering comment: "Every setting the API reads from the environment is optional, so reading them cannot fail."; `services = BitbucketPullRequestApi.layer.pipe(Layer.provideMerge(BitbucketApi.layer), Layer.orDie)`.

## Declarations in scope checklist

- `services` (private const): `BitbucketPullRequestApi.layer` provided-merge `BitbucketApi.layer` then `Layer.orDie`; Rust private assembly once API layers exist.
- `makeInstance` (private const): `Effect.all({ sourceControl: BitbucketSourceControlProvider.make, discovery: BitbucketSourceControlProvider.makeDiscovery, pullRequests: BitbucketPullRequestProvider.make })`; Rust per-instance constructor returning those services.
- `driver` (exported const): `defineSourceControlDriver({ kind: definition.kind, definition, make: withOwnServices(makeInstance, services) })`; maps to Rust `SourceControlDriver` item once `definition` (#2196), `withOwnServices` and providers exist.

## Tests

No TypeScript test (`driver.test.ts` absent). Write Rust branch tests (driver kind/definition wiring, driver service composition) once dependencies exist; TS cases: 0, Rust cases: 0 (NOT DONE; no stubs).

## Blockers / questions

1. Wait for #2285, #2354, #2355, #2356, #2443, #2523, #2581, #2444, #2196; confirm #1996's `withOwnServices` location/status (not in `server_driver.rs`).
2. Rust mapping of Effect `Layer.provideMerge`/`Layer.orDie`/`Effect.all` for driver service assembly.
3. Branch `feat/2613-bitbucket-source-driver`; docs-only, no Rust code written; PR uses `Refs #2613`.

— Ortres

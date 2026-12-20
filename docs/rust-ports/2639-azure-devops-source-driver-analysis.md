# X1090 `source-control-azure-devops/src/server/driver.ts` — Rust port analysis

Snapshot: `origin/main` at `8d5019038` (2026-12-19). Issue: #2639. Target: `rust/crates/ortresd/src/forge/source_control_azure_devops/server_driver.rs`.

**Result: BLOCKED by open `Depends on` issues and absent Azure provider modules.** This branch is docs-only (`feat/2639-azure-devops-source-driver`); no Rust code is drafted. Selected as a free unclaimed issue after #2117 was already implemented in open PR #3416 (branch `feat/2117-2122-bounded-remote-theme`).

## Dependency status

| Dependency | State | Evidence |
| --- | --- | --- |
| #2283 / #2353 X863–X864 `AzureDevOpsCli.ts` slices | Open / Backlog (issue tracker; no linked PRs) | Not ported; Rust `source_control_azure_devops/` has `server_azure_cli_launcher.rs`, `server_azure_dev_ops_blob_zip.rs`, `server_azure_dev_ops_change_request_template.rs`, `server_azure_dev_ops_diff.rs`, `shared_icon.rs`, no `server_azure_dev_ops_cli.rs`. |
| #2440 / #2521 X865–X866 `AzureDevOpsIssueTracker.ts` slices | Open / Backlog | Not ported. |
| #2441 / #2522 X867–X868 `AzureDevOpsPullRequestCli.ts` slices | Open / Backlog | Not ported. |
| #2580 / #2612 X869–X870 `AzureDevOpsPullRequestProvider.ts` slices | Open / Backlog | Not ported. |
| #2442 X871 `AzureDevOpsSourceControlProvider.ts` | Open / Backlog | Not ported (`discovery` static missing). |
| #2194 X881 `src/shared/definition.ts` | Open / Backlog | Not ported (`definition.kind` unavailable). |
| #1996 X905 `source-control-core/server/driver.ts` | Closed Done, PR #3305 merged | `server_driver.rs` has `SourceControlDriver*` types + `define_source_control_driver`; **`withOwnServices` is not present** (same gap as #2613/#2615). |

Per rule 1, #2639 stops here.

## Missing inputs beyond Depends on

- `withOwnServices` absent from Rust core driver; `make: withOwnServices(makeInstance, services)` cannot be expressed without it or a Rust equivalent.
- `AzureDevOpsPullRequestCli.layer`, `AzureDevOpsCli.layer`, provider `make`/`discovery`, `definition` (`shared/definition.ts`) all absent; Effect `Layer.provideMerge`, `Effect.all`, `Effect.succeed` service assembly has no Rust mapping yet.
- Existing sibling files (`server_azure_cli_launcher.rs`, `server_azure_dev_ops_blob_zip.rs`, `server_azure_dev_ops_change_request_template.rs`, `server_azure_dev_ops_diff.rs`, `shared_icon.rs`) do not implement the listed driver dependencies.

## Declarations in scope checklist (29 lines)

- `services` (private const): `AzureDevOpsPullRequestCli.layer.pipe(Layer.provideMerge(AzureDevOpsCli.layer))`; no `.orDie`; private Rust assembly once layers exist.
- `makeInstance` (private const): `Effect.all({ sourceControl: AzureDevOpsSourceControlProvider.make, discovery: Effect.succeed(AzureDevOpsSourceControlProvider.discovery), pullRequests: AzureDevOpsPullRequestProvider.make, issues: AzureDevOpsIssueTracker.make })`; note `discovery` is a static value wrapped in `Effect.succeed` (unlike Bitbucket/TanStack's `makeDiscovery`).
- `driver` (exported const): `defineSourceControlDriver({ kind: definition.kind, definition, make: withOwnServices(makeInstance, services) })`.

## Tests

No TypeScript test (`driver.test.ts` absent). Write Rust branch tests for driver kind/definition wiring and service composition once dependencies exist; TS cases: 0, Rust cases: 0 (NOT DONE; no stubs).

## Blockers / questions

1. Wait for #2283, #2353, #2440, #2521, #2441, #2522, #2580, #2612, #2442, #2194; confirm #1996 `withOwnServices` status (not in `server_driver.rs`).
2. Rust mapping for Effect `Layer.provideMerge`/`Effect.all`/`Effect.succeed` and static `discovery` value in driver assembly.
3. Branch `feat/2639-azure-devops-source-driver`; docs-only, no Rust code written; PR uses `Refs #2639`.

— Ortres

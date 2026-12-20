# 2085 X634 managedProvider analysis

Source: `packages/provider-core/src/server/managedProvider.ts` (478 lines).
Target: `rust/crates/ortres-provider/src/provider_core/server_managed_provider.rs`.

## Selection

- #2084 X628 libraryAssets was already taken: branches `feat/2074-2075-2084-workspace-assets` and `feat/light-x-batch3-2084-2119-2131` exist (plus `docs/2055-2086-analysis`).
- #2085 X634 managedProvider has no branch/PR/comment, so it was selected as the next free issue outside the #3407/#3411/#3431 batches. GitHub API was rate-limited while reading the issue, so the dependency table below is from repository state and the roadmap.

## Dependency status

| Dependency | Actual Rust state |
|---|---|
| #1903 X621 ProviderHost | `provider_core/server_provider_host.rs` exists (`ProviderHost`, `ProviderHostSettings` with get/with_snapshot/changes/subscribe, `should_run_background_work`, `await_server_ready`). |
| #1918 X649 usageLimits | `provider_core/server_usage_limits.rs` exists with `make_usage_limits`, `apply_usage_limits_update`, `resolve_usage_limits_after_probe`, window helpers. Missing/check: `ServerProviderUsageLimits` shape matches contracts. |
| Contracts (`ServerProvider`, `ManagedServerProvider`, `ServerProviderAuth`, `auth.status`) | **Missing from `rust/crates/ortres-types/src/server.rs`**: grep finds only `ServerProviderUpdateError`; no `ServerProvider`, `ManagedServerProvider`, provider status/auth structs. |

**Status: BLOCKED** — the file's service contract and every snapshot transition depend on the missing generated `ServerProvider` / `ManagedServerProvider` contract types (rules: list under QUESTIONS instead of writing a copied schema). In addition, the 15 Effect integration tests require platform fibers/scopes/PubSub/Queue/Semaphore and snapshot semantics that need the full service shape. No Rust written.

## Breakdown (when unblocked)

Declarations in scope → Rust mapping:
- `FAILED_CHECK_RECHECK_DELAY = "30 seconds"` (Duration 30s).
- `DeferringFailedCheck` context reference (bool, default false) → explicit `defer_failure: bool` parameter.
- `ProviderSnapshotState { snapshot, enrichmentGeneration, usageAuthLabel: undefined|string|null, checked }`.
- `withUsageLimits(snapshot, usageLimits)`: drop `usageLimits` key when falsy, preserve order.
- `makeManagedServerProvider(input)` returning `ManagedServerProvider` with:
  - `resolveMaintenance`, `getSnapshot`, `isAwaitingFirstCheck`, `refresh` (fresh resolveMaintenance → refreshSnapshot → tapError log → orDie), `applyUsageLimits`, `refreshUsage`, `streamChanges`.
  - Input callbacks: `getSettings`, `streamSettings`, `haveSettingsChanged`, `initialSnapshot`, `checkProvider`, optional `checkUsageLimits`, `invalidateUsageCache`, `enrichSnapshot`, `refreshInterval`, `refreshOnInterval`, `checkProviderOnSettingsChange`.
- Internal behaviours to preserve:
  - `refreshSemaphore` serializes `applySnapshot`/`refreshOnInterval`; `usageRefreshQueued` symbol claim ensures one queued refresh waits behind an in-flight one and stays claimed if the running one is interrupted (uninterruptibleMask + onInterrupt release).
  - `changesPubSub` unbounded, shutdown on scope close; `streamChanges` from PubSub.
  - `applySnapshotBase`: settings-changed/forceRefresh logic; unauthenticated enabled snapshot forces refresh; `checkProviderOnSettingsChange === false` bumps enrichment generation/restarts enrichment without probe; `usageBeforeProbe` preservation; deferred failed periodic check over ready provider sets `recheckPending` and returns old snapshot; account/workspace switch discards retained usage until probe; `resolveUsageLimitsAfterProbe` preserves partial/publication rules; workspaceId carry-over; usageAuthLabel carry-over/relabel; publish + restart enrichment.
  - `publishEnrichedSnapshot`: generation guard, label merge, usage merge, `Equal.equals` no-op suppression.
  - `restartSnapshotEnrichment`: interrupt previous fiber, skip when no enricher or snapshot disabled, fork in scope, ignoreCause log.
  - `applyUsageLimits`: complete when `complete && windows.length > 0` → `makeUsageLimits`; else `applyUsageLimitsUpdate`; relabel when windows>0 or complete clears label; no-op suppression.
  - `refreshUsage`: skip disabled/no limits/unsupported; release claim; invalidateUsageCache then getSettings then applySnapshotBase(forceRefresh) under semaphore; onInterrupt release.
  - `refreshOnInterval`: disabled no-op; usage recovery path (`needsUsageRecovery` probe → `resolveUsageLimitsAfterProbe` → publish) else provider refresh with `deferFailure`.
  - `shouldRefreshOnInterval`: disabled or no need → false; `host.shouldRunBackgroundWork({type:"provider-status"})` OR instance demand.
  - `getRefreshInterval`: explicit option or host settings `resolveServerBackgroundActivitySettings.providerHealthRefreshInterval` else `DEFAULT_PROVIDER_HEALTH_REFRESH_INTERVAL`; non-positive interval treated as 60s.
  - Settings stream loop ignores cause logging; periodic loop with recheck delay override and refreshIntervalChanges sliding(1) signal (subscription only when refreshInterval omitted); raceFirst sleep vs queue take; ignores cause logging.
  - Startup: `awaitServerReady` then lock + read settingsRef + applySnapshotBase(forceRefresh), forked scoped.
- External ports needed: `resolveServerBackgroundActivitySettings` (`ortres-shared/src/background_activity_settings.rs` exists), `DEFAULT_PROVIDER_HEALTH_REFRESH_INTERVAL` (exists in shared), `ProviderHost`, usage-limits helpers (exist), `ServerSettingsError` (check contract presence).

## Tests (`packages/provider-core/src/server/managedProvider.test.ts`, 15 cases)

1. invalidates cached usage and queues one refresh behind an in-flight refresh.
2. keeps the waiting usage refresh's claim when the running one is interrupted.
3. (conditional case around line 256) settings/enrichment flow.
4. holds the first provider check until server startup finishes.
5. skips periodic provider refreshes without foreground provider-status demand.
6. stops periodic recovery checks once the snapshot is ready.
7. rechecks a ready provider after one failed periodic check before publishing it.
8. reruns the provider check when streamed settings change.
9. keeps consuming settings changes after a provider check fails.
10. (case around line 570) refresh/usage queuing.
11. streams supplemental snapshot updates after the base provider check completes.
12. ignores stale enrichment callbacks after a newer refresh advances generation.
13. applies runtime usage updates onto the published snapshot.
14. drops an earlier plan override after a complete reading without a label.
15. keeps sparse usage unavailable after probe failure until a full probe recovers.

TS cases: 15, Rust cases: 0 (blocked).

## Unblocking

1. Generate/complete the missing contract types in `rust/crates/ortres-types` (`ServerProvider`, `ManagedServerProvider`, `ServerProviderAuth`, status enums, error types).
2. Confirm `ServerSettingsError` and any snapshot/usage types used by usageLimits exist in Rust.
3. Then port the service with `tokio::sync::{Semaphore, watch/broadcast}` + `futures::stream` and port all 15 tests using a fake ProviderHost.

# X461 `NativeMonitorClient.ts` lines 779–1127 — Rust port analysis

Snapshot: `origin/main` at `60bb93274` (2026-12-19). Issue: #2257. Target: `rust/crates/ortresd/src/resource_monitor/native_monitor_client/apply_collection_control.rs`.

**Result: BLOCKED.** Declared dependencies #2664, #2062, #1869 are closed/merged, but the Rust port of this file is still a partial skeleton (`mod.rs` has types/helpers, `decode_monitor_event.rs` has pure helpers; make/service internals from lines 317–778 are NOT DONE), the listed-available `config.ts` (#1021) is open/not ported, and the service/Effect runtime + shell/sidecar process transport required by lines 779–1127 is not ported. This branch is docs-only (`feat/2257-native-monitor-client`); no Rust code is drafted.

## Dependency status

| Dependency | State | Evidence |
| --- | --- | --- |
| #2664 X459 `NativeMonitorClient.ts` lines 1–316 | **Closed Done**, PR #3196 merged | `rust/crates/ortresd/src/resource_monitor/native_monitor_client/mod.rs` (663 lines) has constants, error structs/enum, `NativeMonitorClientHealth`, `NativeMonitorSnapshot`, unit `struct NativeMonitorClient`, `ClientState`, `CollectionControl`, `PendingHistoryRequest`, `initial_state`, `to_health`, `commit_collection_control_update`, `synchronize_collection_control_on_start`, `resolve_native_sample_interval_ms` (private), plus tests. |
| #2062 X464 `ResourceMonitorBinary.ts` | **Closed Done**, PR #3192 merged | `rust/crates/ortresd/src/resource_monitor/resource_monitor_binary.rs` exists (`ResourceMonitorBinary*` errors, `binary_name`, `resource_monitor_platform_key`, `resource_monitor_rust_target`, `make`, `layer`); used by `mod.rs` error enum. |
| #1869 X1061 `subscribeBeforeSnapshot.ts` | **Closed Done**, PR #3165 merged | `rust/crates/ortresd/src/utils/subscribe_before_snapshot.rs` exists; needed for `subscribeHealth: subscribeBeforeSnapshotWithoutMutex(healthChanges, health)`. |
| #1944 HostProcess (indirect) | Closed Done, PR #3164 merged | `ortres-shared/src/host_process.rs`. |
| `apps/server/src/config.ts` → **covered by #1021** (listed as already available) | **#1021 is open / Backlog**; no Rust config module | `rust/crates/ortresd/src/config.rs` does not exist; `Get-ChildItem rust/crates/ortresd/src/config*` is empty. `make()` yields `ServerConfig.ServerConfig` (`config = yield* ServerConfig.ServerConfig`) and uses config in startup/supervisor code that part 3's closure needs. #1021 is the SQLite-writer architecture issue, not a merged config port. |

Additional prerequisite missing for lines 779–1127:

- **Part 2 is partial:** `decode_monitor_event.rs` header states lines 317–778 are event decoding/command encoding/versioning/backoff/failure retention/sidecar guards, and "The rest of `make` (lines 365–778) is the state/supervisor setup inside a function that finishes in part 3 (#2257), so the function itself is listed as NOT DONE." There is no `writeCommand`, no `RESOURCE_MONITOR_PROTOCOL_VERSION` exported (`const` is private to `decode_monitor_event.rs:16`), no state `Ref`/`PubSub`/`Queue`/`Deferred`/`Semaphore` runtime, no `make()`, no supervisor spawn/restart loop, no event-stream reader.
- **Rust part 1 `NativeMonitorClient` is an empty marker struct** (`pub struct NativeMonitorClient;` at `mod.rs:198`), with none of the TS service interface methods (`capabilities`, `snapshots`, `readHistory`, `setExternalProcesses`, `setHostPowerState`, `sampleNow`, `processTable`, `retry`, `health`, `subscribeHealth`). There is no `layer`/`layerTest`.
- **Contract types:** `decode_monitor_event.rs:20-21` notes contract-generated resource monitor event types are not in `ortres-types` yet; `ResourceMonitorSnapshotEvent`, `ResourceMonitorProcessTableEntry`, `ResourceMonitorHelloEvent`, `ResourceMonitorExternalProcess`, `NativeMonitorSnapshot` payloads, power state shape are `serde_json::Value`-shaped locally or absent. `ReadHistory` results/failures need those typed events.
- **Shell/sidecar runtime:** `writeCommand(handle, command)` sends JSON lines to the native monitor child stdin and awaits replies; part 2 has `encode_monitor_command(command: &Value) -> Result<String, String>` but no handle/process object, no `ChildProcess`/stdin writer abstraction, no NDJSON reader loop, no fiber supervision, no `SecureRandom` uuid service (Rust `uuid` crate exists but Effect service isn't ported), no `Deferred` map wiring. This is the shell/runtime blocker noted in the task ("blocked by shell issues etc").

## Declarations in scope (lines 779–1127) checklist

All are inside the `make` Effect closure except `layer` and `layerTest`:

- `applyCollectionControl(previous, next)` (≈:784): reads state Ref; only when `canCommandNativeMonitorSidecar(current.status, Option.isSome(current.handle))`; if `previous.sampleIntervalMs !== next.sampleIntervalMs` writes `{version: RESOURCE_MONITOR_PROTOCOL_VERSION, type: "setSampleInterval", sampleIntervalMs: next.sampleIntervalMs}`; computes `wasStreaming = previous.liveSubscriberCount > 0`, `isStreaming = next.liveSubscriberCount > 0`; when changed writes `{version, type: "setStreaming", enabled: isStreaming}`.
- `updateCollectionControl(update)` (≈:810): `controlMutex.withPermits(1)(commitCollectionControlUpdate(collectionControl, appliedCollectionControl, update, applyCollectionControl).pipe(Effect.ensuring(publishHealth), Effect.asVoid))`. Existing Rust `commit_collection_control_update` mutates desired before apply and only updates applied after Ok; TS on apply failure leaves refs? (Effect Ref.set only after apply; `desiredState` is passed as Ref and `commitCollectionControlUpdate` gets desired/apply, so same semantics as Rust helper).
- `setHostPowerState(hostPower)` (≈:821): `updateCollectionControl(current => {...current, hostPower, sampleIntervalMs: resolveNativeSampleIntervalMs(hostPower, current.liveSubscriberCount)})`.
- `changeLiveSubscriberCount(delta: 1 | -1)` (≈:830): update with `liveSubscriberCount = Math.max(0, current.liveSubscriberCount + delta)` and recomputed `sampleIntervalMs = resolveNativeSampleIntervalMs(current.hostPower, liveSubscriberCount)`.
- `liveSnapshots` (≈:844): `Stream.unwrap(Effect.gen(...))`; subscribes `PubSub.subscribe(snapshots)`; `Effect.acquireRelease(changeLiveSubscriberCount(1), () => changeLiveSubscriberCount(-1).pipe(Effect.ignore))`; returns `Stream.fromSubscription(subscription)`. Preserve acquire/release subscriber counting, ignore release failure, PubSub sliding buffer 8.
- `setExternalProcesses(processes)` (≈:857): `Ref.set(externalProcesses, [...processes])`; read state; if `!canCommandNativeMonitorSidecar(status, handle)` return; else write `{version, type: "setExternalProcesses", processes: [...processes]}`.
- `readHistory(windowMs)` (≈:870): guard with `NativeMonitorUnavailable { reason: current.lastError ?? "sidecar is not running" }`; generate uuidV4 mapped to `NativeMonitorCommandFailed { operation: "createHistoryRequestId", cause }`; create `Deferred<ReadonlyArray<ResourceMonitorSnapshotEvent>, NativeMonitorClientError>`; insert `pendingHistories[requestId] = { deferred, snapshots: [] }`; `writeCommand(handle, {version, type: "readHistory", requestId, windowMs: Math.max(0, Math.round(windowMs))})`; await deferred with `HISTORY_REQUEST_TIMEOUT` (15_000ms) -> `NativeMonitorRequestTimedOut { operation: "readHistory", timeoutMs: 15000 }`; ensuring delete pendingHistories[requestId].
- `sampleNow()` (≈:909): same guard; uuid op `"createRequestId"`; `Deferred<NativeMonitorSnapshot>`; pendingSamples[requestId]; write `{version, type: "sampleNow", requestId}`; await `SAMPLE_REQUEST_TIMEOUT` (5_000ms) -> `NativeMonitorRequestTimedOut { operation: "sampleNow", timeoutMs: 5000 }`; ensuring delete pendingSamples[requestId].
- `processTable()` (≈:957): same guard; uuid op `"createRequestId"`; `Deferred<ReadonlyArray<ResourceMonitorProcessTableEntry>>`; pendingProcessTables[requestId]; write `{version, type: "processTable", requestId}`; await `PROCESS_TABLE_REQUEST_TIMEOUT` (5_000ms) -> `NativeMonitorRequestTimedOut { operation: "processTable", timeoutMs: 5000 }`; ensuring delete pendingProcessTables[requestId].
- `health` (≈:998): `currentHealth` (toHealth from latest state + sample interval); published on state/control updates via `publishHealth`.
- Service object returned by `make()` (≈:1000-1038):
  - `capabilities`: if hello Some -> `hello.capabilities`, else fail `NativeMonitorUnavailable { reason: current.lastError ?? "handshake is incomplete" }`.
  - `snapshots: liveSnapshots`.
  - `readHistory`, `setExternalProcesses`, `setHostPowerState`, `sampleNow`, `processTable`.
  - `retry`: if `!canRequestNativeMonitorRetry(current.status, handle.is_some())` -> `false`; else `Queue.offer(retryQueue, undefined)` -> `true` (sliding queue capacity 1).
  - `health`.
  - `subscribeHealth: subscribeBeforeSnapshotWithoutMutex(healthChanges, health)` (PubSub sliding buffer 4 + snapshot-before-subscribe util from #1869).
- `layer` (≈:1042): `Layer.effect(NativeMonitorClient, make())`.
- `layerTest(overrides = {})` (≈:1044-1127): default health `{status:"unavailable", hello:none, lastSampleAt:none, lastError:some("Resource monitor test implementation is unavailable."), restartCount:0, sampleIntervalMs: IDLE_SAMPLE_INTERVAL_MS}`; default capabilities all true (`cumulativeCpuTime`, `currentCpuPercent`, `residentMemory`, `virtualMemory`, `ioBytes`, `processStartTime`, `processTree`); `snapshots: Stream.empty`; `readHistory` fails `NativeMonitorUnavailable { reason: "No resource monitor history was configured for this test." }`; `setExternalProcesses`/`setHostPowerState` return void; `sampleNow` fails `"No resource monitor sample was configured for this test."`; `processTable` fails `"No resource monitor process table was configured for this test."`; `retry: false`; `health` override or default; `subscribeHealth` = overrides.subscribeHealth ?? health.map(initial => ({ latest: initial, changes: Stream.empty })); spread `...overrides` last so overrides replace defaults.

## Tests (required)

`apps/server/src/resourceMonitor/NativeMonitorClient.test.ts` has **2 `it.effect` cases** (count 2):
1. `retains desired demand and retries unapplied sidecar state` (L29)
2. `serializes startup synchronization with runtime control updates` (L80)

They use the Effect test harness, `layerTest`/`make` with mocked `ResourceMonitorBinary`/process spawner/config/clock to drive `setHostPowerState`, `changeLiveSubscriberCount` via `snapshots` acquisition, `retry`, and startup control sync. Existing Rust `mod.rs` tests cover only the pure `commit_collection_control_update` / `synchronize_collection_control_on_start` helpers (part 1), not the two TS cases through the service. A faithful port needs the make/layerTest runtime and shell/process mocks; TS cases: 2, Rust cases: 0 for #2257 scope (both listed under NOT DONE until runtime lands).

## Blockers / questions

1. **Shell/sidecar runtime not ported:** part 2's `make` state/supervisor/reader/writer (`writeCommand`, handle process stdin/NDJSON, restart/backoff loop, PubSub/Queue/Deferred/Ref/Semaphore, `SecureRandom` uuid, `ChildProcessSpawner`) is NOT DONE; #2257 declarations are body parts of that same `make` closure and cannot compile/run standalone.
2. **`ServerConfig` / `config.ts` listed available via #1021:** #1021 is open Backlog and no Rust `config.rs` exists; need the config port/dependency for `make`/startup.
3. **Contract event/process types missing in `ortres-types`:** `ResourceMonitorHelloEvent`, `ResourceMonitorSnapshotEvent`, `ResourceMonitorProcessTableEntry`, snapshot payload/power state types are not generated (noted in `decode_monitor_event.rs:20-21`); `NativeMonitorSnapshot` uses `Value` locally but readHistory/sampleNow/processTable need typed event streams/errors.
4. **Rust service API shape:** part 1 `NativeMonitorClient` is a unit struct with no methods; designing `struct NativeMonitorClient` with async methods + `Arc` state and `layer`/`layer_test` mappings needs a decision (and may require editing `mod.rs` outside this issue's allowed file `apply_collection_control.rs`). `layerTest` override merging with fields; `subscribeBeforeSnapshotWithoutMutex` Rust signature must be inspected (exists from #1869) and matched.
5. **Files:** only allowed `apply_collection_control.rs` + mod line; no Rust code written in this docs-only PR. When unblocked, add `pub mod apply_collection_control;` to `native_monitor_client/mod.rs` (or main's module tree) and port the 2 tests with the real harness.

— Ortres

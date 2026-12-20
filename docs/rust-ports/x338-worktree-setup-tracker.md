# X338 (#2048): WorktreeSetupTracker

Source: `apps/server/src/project/WorktreeSetupTracker.ts` (340 lines).
Target: `rust/crates/ortresd/src/project/worktree_setup_tracker.rs`; add it to the
`mod project { ... }` block in `rust/crates/ortresd/src/main.rs`.

## Dependency check

- `#1951` (X800, `packages/shared/src/assistantCitations.ts`) is merged on `origin/main`
  as PR #3338 (commit `5c04fa798`, included in the branch base `60bb93274`).
  `rust/crates/ortres-shared/src/assistant_citations.rs` exposes
  `splits_surrogate_pair(text: &str, offset: usize) -> bool`, working in UTF-16 code
  units exactly like JS.
- Contracts constants from `packages/contracts/src/worktreeSetup.ts`:
  `WORKTREE_SETUP_DETAIL_MAX_LENGTH = 200`, `WORKTREE_SETUP_TAIL_LINE_MAX_LENGTH = 400`,
  `WORKTREE_SETUP_ERROR_MAX_LENGTH = 1000`, stage order
  `["fetch", "checkout", "submodules", "setup-script", "agent"]`.
- `WorktreeSetupSnapshot` is not present in generated `ortres-types` (only a partial
  `ortres-client::worktree_setup` exists); see Questions. Define the full snapshot /
  stage domain structs in this module mirroring the contract JSON names (camelCase)
  unless typegen adds them first.

## Types / constants

- `TAIL_LINE_LIMIT = 4`; `FINISHED_RETENTION = 30 seconds`.
- `WorktreeSetupStageId` (`Fetch`, `Checkout`, `Submodules`, `SetupScript`, `Agent`),
  `WorktreeSetupStageStatus` (`Pending`, `Running`, `Done`, `Skipped`, `Warning`,
  `Failed`), `WorktreeSetupPhase` (`Running`, `Done`, `Failed`, `Cancelled`).
- `WorktreeSetupStage { id, status, started_at: Option<String>, ended_at:
  Option<String>, percent: Option<i32>, detail: Option<String>, tail: Vec<String> }`.
- `WorktreeSetupSnapshot { thread_id, phase, started_at, ended_at, branch, base_ref,
  worktree_path, setup_script: Option<SetupScript>, stages: Vec<Stage>, error:
  Option<String>, sequence: u64 }` (all nullable fields from contract).
- `empty_stage(id)` -> status Pending, all nullable None, tail empty.
- `clamp_text(text, max_length)` must use UTF-16 code units, not Rust `len()`/`chars()`:
  if `text.encode_utf16().count() <= max_length` return text; else compute
  `end = max_length - 2 if splits_surrogate_pair(text, max_length - 1) else max_length - 1`;
  slice first `end` UTF-16 units (lossy conversion safe because the split check keeps
  pairs intact) and append `"\u{2026}"`.
- `clamp_detail(Some(d)) -> Some(clamp_text(d, 200))`; `None -> None`.
- `first timestamp` helper: `iso::format(now_ms)` so `startedAt`/`endedAt` match Effect
  `DateTime.formatIso`.

## State and concurrency design

Effect uses `Ref<Map<ThreadId, TrackedSetup>>`, `PubSub` per change, detached retention
fibers, and sliding mailboxes of size 1. Rust equivalent:

```
struct TrackedSetup {
    snapshot: WorktreeSetupSnapshot,
    fiber: Option<SetupFiber>,
}

struct TrackerState {
    setups: HashMap<String, TrackedSetup>,         // insertion order if observable
    last_sequence_by_thread: HashMap<String, u64>,
    retention: HashMap<String, (u64, JoinHandle<()>)>, // generation id + task
}
```

- Wrap state in `Arc<tokio::sync::Mutex<TrackerState>>` (async methods). All mutations
  happen atomically under lock; publish after releasing the lock using a non-blocking
  event bus (same unbounded per-subscriber mpsc design as X296), preserving event order.
- `publish(thread_id, snapshot)` sends `(thread_id, Option<snapshot>)` to subscribers.
- `modify(thread_id, mutate)` (112-128): if no entry return `None`; apply mutate and
  set `sequence = existing.sequence + 1`; update `last_sequence_by_thread`; store and
  return new snapshot; publish after. Note mutate may clear fiber.
- `begin(148-174)`:
  - clear any retention task for thread;
  - `ordered = WORKTREE_SETUP_STAGE_ORDER.filter(|id| input.stages.contains(id))`
    (input order irrelevant; contract order wins);
  - sequence = `last_sequence.unwrap_or(-1) + 1`; record last sequence;
  - snapshot running, endedAt None, branch/baseRef from input, empty ordered stages,
    error None; store `{ snapshot, fiber: input.fiber }`; publish.
- `update(thread_id, mutate_closure)` -> modify with `|tracked| tracked.snapshot =
  mutate(&tracked.snapshot)`, discard result.
- `stage(thread_id, stage_id, patch)` (181-193): patch fields (status, started_at,
  ended_at, percent, detail); if patch includes `detail`, clamp it (`Some(s)` ->
  `Some(clamp_detail(Some(s)))`, explicit null -> None). Represent optional patch fields
  as `Option<Option<...>>` or a dedicated `StagePatch` with `Option<FieldUpdate<T>>`
  so "omitted" and "explicit null" stay distinct.
- `stageStatus(thread_id, stage_id, status, detail)` (195-220): compute `at = nowIso`
  once before update; for matching stage:
  `startedAt = entry.startedAt.or_else(|| (status == Pending).then_some(at))`
  i.e. if None and status is Pending stay None, else set `at`;
  `endedAt = if status in {Running, Pending} { None } else { entry.endedAt.or(Some(at)) }`;
  detail updated only when argument is present (null -> None, string -> clamped).
- `appendTail(thread_id, stage_id, line)` (222-235): clamp line to 400, push, keep last
  4 entries.
- `finish(thread_id, phase, error)` (237-275):
  - `endedAt = nowIso`; modify: clear fiber, set phase/endedAt, error = match
    None/null -> None else clamp 1000; running stages become Done->Done,
    Cancelled->Skipped, Failed->Failed with endedAt = endedAt; non-running untouched.
  - if no snapshot return `None`.
  - clear existing retention; spawn detached task that sleeps 30s, then `remove(thread)`
    (delete setup and publish null; delete `last_sequence_by_thread`; retention closure
    removes its own generation from map if still current); store retention handle.
  - return finished snapshot immediately.
- `markUncancellable(thread_id)` (277-284): if entry exists with fiber Some, set fiber
  None; do not change snapshot/sequence/event.
- `cancel(thread_id)` (286-296): read state; return false if missing, phase != Running,
  or fiber None; otherwise interrupt/await the fiber and return true.
- `get(thread_id)`: current snapshot clone or None.
- `stream(thread_id)` (301-324): one-slot sliding semantics:
  - subscribe to thread changes before reading initial snapshot; send initial snapshot
    first (even None), set `lastSequence = initial.sequence.unwrap_or(-1)`.
  - forward later changes for this thread; drop `snapshot.sequence <= lastSequence`;
    for None set `lastSequence = -1` and forward; coalesce to newest (watch channel or
    capacity-1 latest-value slot is a natural fit; a bounded channel with drop-oldest is
    the exact sliding mailbox).
- `SetupFiber`: the TS `Fiber.Fiber<unknown, unknown>` is used only for cancellation.
  Use a trait/struct with async `interrupt`; provide an implementation over
  `tokio::spawn`/`JoinHandle` abort+await so the cancellation test can observe a task
  being interrupted. Do not expose invented behavior beyond interrupt.

## Tests to port (`WorktreeSetupTracker.test.ts`, 6 cases)

1. records stage transitions, checkout progress, final phase (`fetch/checkout/agent`
   order, failed phase, error, statuses/detail, sequence increases).
2. stream emits current snapshot first then only newer ones; sequences monotonic; final
   tail `["line 1"]`.
3. a new setup on same thread keeps sequences increasing across finish/failed.
4. cancel interrupts bootstrap fiber and reports whether one was running; after finish
   cancel false; unknown thread false.
5. markUncancellable makes later cancel no-op while setup keeps running.
6. clamps stage detail (198 `a` + 🚀 tail -> 198 `a` + `…`) and finish error (998 `e` +
   🚀 -> 998 `e` + `…`) without splitting surrogate pairs (UTF-16 behavior).

Use current-thread or multi-thread Tokio tests; no wall-clock sleeps where avoidable;
cancellation tests can use `tokio::sync::Notify`/oneshot to signal task start.

## Questions / risks

- `WorktreeSetupSnapshot` full contract type is missing from `ortres-types`; check with
  typegen owners whether to regenerate it or keep a module-local serde struct.
- Retention task identity: use a generation number so clearing/interrupting an old
  retention cannot delete a newer setup or remove the new retention handle.
- `lastSequenceByThread` reset on remove after retention is intentional; preserve it so
  a later setup restarts at sequence 0 after subscribers saw null.

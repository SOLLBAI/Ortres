# Performance regression checks

## Wire and payload budgets

```bash
vp run test:perf:v2-wire
```

Exercises real V2 projections and client reducers. Payload budgets are enforced in
[`transferBudgetV2.integration.test.ts`](../../apps/server/integration/transferBudgetV2.integration.test.ts)
(whose opt-in objects are typed `Required` against contracts so new client opt-ins must be tested)
and reported in CI via `TransferBudgetReport.integration.ts`. Run this whenever changing projection
schemas, history paging, shell synchronization, or thread state.

Core wire invariants:

- **Bounded windows.** Cold opens, history pages, and resume catch-ups enforce byte and row bounds
  before decoding full payloads, and exclude finished runs and duplicate message tables outside the
  active window.
- **No raw tool bodies on thread snapshots.** Raw command output, dynamic-tool result bodies, and
  inline file-change bodies are omitted at the wire boundary (diffs and explicit transcript exports
  fetch full data on demand).
- **Live command output bypasses orchestration events.** Adapters stream raw command output to
  [`CommandOutputHub`](../../apps/server/src/orchestration-v2/CommandOutputHub.ts) ahead of event
  ingestion, and clients subscribe only while a command row is expanded. Never route output deltas
  through `turn_item.updated`—a busy command would flood the event store and stall every thread.
- **Incremental shell sync.** Initial shells send active navigation rows only (omitting archived
  rows, idle subagents, and older settled threads), and resumes send deltas rather than full
  snapshots.

## Server process metrics

[`scripts/server-metrics.ts`](../../scripts/server-metrics.ts) benchmarks server CPU, wakeups, RSS,
heap, and first-request latency against a fake Anthropic API and the real `claude` CLI:

- Always compare refs with `ab <checkoutA> <checkoutB>` on the same machine rather than comparing
  isolated runs.
- Use `scaling` to separate per-thread cost from fixed server overhead, and `--soak <minutes>` to
  spot rising heap slopes (leaks). A leak only shows in code the soak drives, so give a new
  subsystem with long-lived state a part in its workload.
- Steer server work by `working`: many worktree threads editing files at once with one client
  subscribed to all of them. Turns per minute that stay flat as threads are added mean the
  server, not the agents, is the bottleneck.
- Upper bounds no user hits daily, such as 20 clients reconnecting at once, run only with
  `--stress`; the default reconnect is a user's 3 devices holding 10 threads each.
- `--quick` shortens every window for a per-PR or nightly check; `compare` refuses to mix quick
  and full runs. `server-metrics --help` says which scenario to trust for what.
- Test macOS, Windows, and Linux with `--no-agent-scope`: Linux systemd agent scopes mask
  per-process polling paths that other platforms run.

## Fleet load test

`node apps/server/scripts/fleet-metrics.ts --threads N` (run from `apps/server`) starts a throwaway
server, launches N threads on [`fake-acp-agent.mjs`](../../scripts/perf/fake-acp-agent.mjs) (one
process can hold many sessions) and samples private memory, process counts and CPU per bucket in
the idle, launch, running, sessions-open, releasing and released phases. It runs the server with
`T3_PROVIDER_IDLE_TIMEOUT_MS` (default 120 s), samples sessions while they are still open, then
waits out the timeout plus a release grace (default 15 s) before sampling the released state, so
`memory.sessionsOpenMB` and `memory.afterReleaseMB` are separate. `--settle-seconds` (default
180 s) is the released-sampling window. `--harness m3-native` runs the bundled Rust host
instead, against [`fake-llm.mjs`](../../scripts/perf/fake-llm.mjs) (an OpenAI-compatible SSE
server outside the measured tree that also reports how many streams are open). [`budget.json`](../../scripts/perf/budget.json) sets
the target: `baseMB + perRunningThreadMB × N` and average CPU while running. It exits non-zero
when either budget is exceeded (one line per failing bucket), so run it before a perf-sensitive
change — CI is off, so the pre-push hook or this manual run is the gate. Baseline on 2026-12-08, 200 threads: one agent process plus one `conhost` per
thread, about one session start per second, 3.5 GB peak against a 2.4 GB budget. With #491,
#492 and #493 merged, `--harness m3-native --threads 1000 --turn-seconds 720`: all 1000 turns
streamed at once and finished on one host process, 8% average CPU, 6.2 GB peak (backend 4.6 GB,
host 1.4 GB) against a 4.8 GB budget. The backend grows most while turns finish and does not
shrink after them.

With `--ui` the same script is the app's RAM budget test (#493): the built server and web client,
100 threads in the sidebar, 10 running, one open in headless Chromium, in about 40 seconds on
macOS or Linux. It gates the peak private memory of the renderer and the backend on the `ui`
entry of `budget.json`. Both are over it on main, so it is not wired into CI: with nothing
running the renderer already goes from about 260 MB at one thread to 500 MB at 100, and the
running threads and the three kept detail streams add little on top.

```bash
vp run --filter @ortres/web build && vp run --filter ortres build:bundle
node apps/server/scripts/fleet-metrics.ts --ui --turn-seconds 90
```

## Persistence and background work invariants

- Event-store sequence cursors and startup recovery candidate selection must seek indexes rather
  than scan retained history or decode completed threads just to discover no work remains.
- Trace and provider logs must use asynchronous, serialized writes and rotation—synchronous appends
  stall the server event loop on slow disks (especially Windows).
- Background awareness and settlement work must coalesce per thread and ignore high-frequency
  transcript/tool-output deltas.

## Mobile looping animations

`apps/mobile/package.json` enables Reanimated's `DISABLE_COMMIT_PAUSING_MECHANISM` for iOS keyboard
avoidance without React Native's `preventShadowTreeCommitExhaustion`. Continuous Reanimated frames
(`withRepeat`) commit to the shadow tree every frame and can starve React's JS commits, freezing the
screen (or aborting in dev with `ShadowTree.cpp: assertion failed`). Use React Native's `Animated`
with `useNativeDriver: true` for looping animations that run beside heavy content (see
[`thread-work-log.tsx`](../../apps/mobile/src/features/threads/thread-work-log.tsx)).

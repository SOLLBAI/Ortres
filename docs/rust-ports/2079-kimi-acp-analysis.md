# X577 `kimiAcp.ts` — Rust port analysis

Snapshot: `origin/main` at `60bb93274` (2026-12-19). Issue: #2079. Target: `rust/crates/ortres-provider/src/provider_acp_registry/server_kimi_acp.rs`.

**Result: BLOCKED by unported Effect ACP/FileSystem runtime and two-stage Effect closure API.** Declared dependency #1944 is merged and the failure helpers exist in Rust, but `EffectAcpSchema.PromptResponse` (from `effect-acp/compat`), Effect `FileSystem`/`Path`/`Schedule`/`TestClock` seams, and a Rust mapping for the exported `Effect.fn` two-stage closure (`configuredHome -> sessionId -> check`) have no convention/port. This branch is docs-only (`feat/2079-kimi-acp`); no Rust code is drafted.

## Dependency status

| Dependency | State | Evidence |
| --- | --- | --- |
| #1944 X794 `HostProcess.ts` | Closed Done, PR #3164 merged | `ortres-shared/src/host_process.rs:135` `home_directory()`; needed by `configuredHome || join(HomeDirectory, ".kimi-code")`. |
| `provider-core/server/failure.ts` (`makeProviderFailure`, listed available) | Ported in Rust | `ortres-provider/src/provider_failure_text.rs:827` `make_provider_failure(&ProviderFailureInput<'_>) -> OrchestrationV2ProviderFailure`; contract struct `OrchestrationV2ProviderFailure` / `OrchestrationV2ProviderFailureClass` in `adapter_event.rs:6-27`. |
| `effect-acp/compat` `EffectAcpSchema.PromptResponse` | **Not ported** | `noOutcome` and `check(result)` are typed by `PromptResponse` (`stopReason` field read); Rust `provider_acp` has no compat schema/types (`provider_acp/` only client_policy, harness_memory_limit, text_flush_interval). Per rules stop/list missing rather than inventing a contract type. |
| Effect `FileSystem`, `Path`, `Schedule`, `Schema.fromJsonString`, `Effect.fn`, `TestClock`/`Queue` | **No Rust service seam/convention** | Target module needs readDirectory/exists/stat/open/readAlloc-until-EOF with finalizer, full-path join, JSON decode from line, retry 40×50ms while `KimiTurnNotEnded`, and test's `FileSystem.open` hook + `TestClock.adjust("50 millis")`. Rust has std/tokio fs/sleep and `serde_json`, but `tokio` in `ortres-provider` has no `test-util` for paused time, and no `FileSystem` injection abstraction exists. |

## Declarations in scope checklist (134 lines)

- `NATIVE_SESSION_ID = /^[\w-]+$/`: JS `\w` is ASCII `[A-Za-z0-9_]`; Rust regex must use `^[A-Za-z0-9_-]+$` (Rust `\w` is Unicode). Invalid session id -> `noOutcome`.
- `READ_CHUNK_BYTES = 65_536`.
- `KimiTurnEnded` (JSON string schema + type):
  - wire JSON object: `type: "turn.ended"`, `agentId: "main"`, `reason: String`, optional `error: { code?: String, message?: String, retryable?: Boolean }`; extra fields ignored (see test records `turnId`, `name`, `details`, `durationMs`, `time`);
  - Schema type includes an `error` object with optional fields; `decodeUnknownOption` returns None on invalid JSON / wrong literal / missing fields, does not throw.
- `decodeTurnEnded(line)` -> `Option<KimiTurnEnded>`.
- `KimiTurnNotEnded` (Schema.TaggedError with tag `"KimiTurnNotEnded"`, no fields; message = tag) — internal retry sentinel.
- `noOutcome(result)`: succeeds `None` (ignores PromptResponse).
- `turnFailure(ended)`:
  - if `reason !== "failed"` -> `None` (note test completed turn reason `"completed"` -> undefined, no failure);
  - `code = ended.error?.code`;
  - `makeProviderFailure({ message: ended.error?.message ?? "Kimi stopped this turn because of an error.", code: code ?? null, class: code === "provider.rate_limit" ? "usage_limit" : code === "provider.connection_error" ? "transport_error" : "provider_error", retryable: ended.error?.retryable ?? null })`;
  - Rust `ProviderFailureInput` takes borrowed str/options; verify `code: Option<&str>`, `retryable: Option<bool>`, class enum `UsageLimit`/`TransportError`/`ProviderError`; Rust failure struct always writes `code`/`retryable` as null when None (matches contract comment).
- `makeKimiPromptOutcomeWatch(configuredHome: Option<String>)`:
  - `sessionsDirectory = path.join(configuredHome || path.join(HomeDirectory, ".kimi-code"), "sessions")`;
  - returns `watch(sessionId)`; invalid id -> noOutcome;
  - `wirePath(workspace) = sessionsDirectory/workspace/sessionId/agents/main/wire.jsonl`;
  - `findWire`: `fs.readDirectory(sessionsDirectory)` -> `Effect.findFirst(workspaces, ws => fs.exists(wirePath(ws)))` -> Option<wirePath>; any error (readDirectory/exists) -> `orElseSucceed(None)`;
  - `before = findWire`; `startOffset = before.isSome ? stat(before).size (BigInt) catch -> 0 : 0` (rogue 0n means start from beginning when stat fails);
  - returns `check(result)`:
    - `result.stopReason !== "end_turn"` -> `None`;
    - `wire = before.isSome ? before : findWire`; None -> None (new session's log can appear with first prompt);
    - `offset = startOffset`, `ended = None`;
    - `readAppended` scoped to open file `{flag:"r"}`; loop `file.readAlloc(65_536, {position: offset})` until None/len 0; collect chunks; `bytes = concat`; `complete = bytes.lastIndexOf(0x0A) + 1` (0 if none); `offset += complete`; decode `bytes[..complete]` UTF-8 (Node `toString("utf8")` replacement on invalid) and `split("\n")`; skip lines `!line.includes('"turn.ended"')`; `decodeTurnEnded(line)` Some -> `ended = value` (last valid wins); if ended None -> fail `KimiTurnNotEnded`; else return ended;
    - retry `{ times: 40, schedule: spaced("50 millis"), while: error._tag === "KimiTurnNotEnded" }` (up to 40 retries after first attempt; other errors not retried);
    - `map(turnFailure)`; `catch(() => logWarning("Kimi's session log has no outcome for this turn.") -> None)`. Note catch swallows all remaining errors including open/read failures and retry exhaustion, logs warning, returns undefined.
- Export only `makeKimiPromptOutcomeWatch` (plus private names above); Rust mapping must not add public helper types. The returned two-stage function/callback type needs a Rust design (e.g. internal/private struct returned via `impl` or explicit state struct; but no new public names allowed unless it maps to TS declaration).

## Tests (required)

`packages/provider-acp-registry/src/server/kimiAcp.test.ts` has **1 `it.effect` case** in `it.layer(NodeServices.layer)("makeKimiPromptOutcomeWatch")`:
- `fails only the turn this prompt ended, once Kimi writes its outcome` (:35):
  - temp home; `sessions/wd_proj_1/<SESSION_ID>/agents/main/wire.jsonl` pre-filled with `failedTurn(0)` (earlier turn failure is history); session id `session_06abd65a-ab8c-4f7a-a504-9b105fc7cd0d`;
  - wraps FileSystem `open` to offer to `polls` Queue on finalizer (signals poll closed log / waiting for next);
  - completed turn: append `{type:"turn.ended",agentId:"main",turnId:1,reason:"completed"}\n`; `completed(endTurn)` resolves `undefined` (no failure);
  - failed turn: append `failedTurn(2).slice(0,40)` partial; fork `failed(endTurn)`; after a poll closes, append remainder; `TestClock.adjust("50 millis")`; join -> `{class:"provider_error", message:"upstream overloaded", code:"provider.overloaded", retryable:true}` (raw `name:APIProviderOverloadedError`, `details.statusCode:500`, extra fields ignored).
- Tests require NodeServices real temp FS, injected `open` hook + Queue, TestClock/Effect fibers. Rust port needs real tempdir test and tokio 50ms polling or a test-util feature; behavior can be tested without finalizer hook by appending the remainder after spawning the check and waiting for a poll interval, but that changes the test harness. TS cases: 1, Rust cases: 0 (NOT DONE).

## Blockers / questions

1. `EffectAcpSchema.PromptResponse` is not ported; decide whether Rust takes a plain stop-reason parameter (no invented type) or waits for an ACP compat schema port.
2. Effect `FileSystem`/`Path`/`Schedule`/`Effect.fn` mapping: decide explicit root path + sync/async fs calls, retry loop, and return type for the two-stage `makeKimiPromptOutcomeWatch(configuredHome)(sessionId)(result)` closure without introducing public names outside TS declarations. Including `FileSystem.open` hook/TestClock for tests is not available (`ortres-provider` tokio lacks `test-util`).
3. Confirm `make_provider_failure` Rust input fields/class mapping and failure serialization (null `code`/`retryable`, extra fields omitted) match TS output in test.
4. Branch `feat/2079-kimi-acp`; docs-only, no Rust code written; PR uses `Refs #2079`.

— Ortres

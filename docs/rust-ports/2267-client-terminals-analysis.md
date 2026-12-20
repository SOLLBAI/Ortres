# X610 `clientTerminals.ts` lines 1–478 — Rust port analysis

Snapshot: `origin/main` at `60bb93274` (2026-12-19). Issue: #2267. Target: `rust/crates/ortres-provider/src/provider_acp/server_client_terminals/mod.rs` (the crate is `ortres-provider`; there is no `ortres-provider-acp` crate in the workspace).

**Result: BLOCKED by unchecked `Depends on` shell issues and missing ACP/process-runtime ports.** This branch is docs-only (`feat/2267-client-terminals`); no Rust code is drafted.

## Dependency status (issue checkboxes)

| Dependency | Issue state | Linked PR state | Verdict |
| --- | --- | --- | --- |
| #1944 X794 `HostProcess.ts` | Closed Done | PR #3164 merged | merged |
| #2120 X847 `shell.ts` 1–304 | Closed Done | PR #3184 merged | merged |
| #2188 X848 `shell.ts` 305–604 | **Open / In review** | PR #3181 merged, closesIssue true | issue not Closed/Done (open In review) |
| #2189 X849 `shell.ts` 605–926 | **Open / In progress** | PR #3186 **closed (not merged)**, closesIssue true | **NOT merged** |
| #2190 X850 `shell.ts` 927–1236 | Closed Done | PR #3200 merged | merged |
| #2191 X851 `shell.ts` 1237–1390 | **Open / In review** | PR #3189 merged, closesIssue true | issue not Closed/Done (open In review) |

Per rule 1 (“If any box is not merged yet, stop and report `BLOCKED`”), #2267 stops here: #2189's PR is closed unmerged and #2188/#2191 issues are still open (In review). Existing Rust shell files on main: `ortres-shared/src/shell/{mod.rs, command_resolution_cache_max_entries.rs, is_command_available.rs, resolve_command_path.rs, windows_environment_value_command.rs}` exist from merged PRs, but the issue checkboxes are not all Done; wait for #2189 to merge and #2188/#2191 to close before consuming the shell helpers.

## Additional blockers beyond declared deps

- **`EffectAcpSchema` / `EffectAcpErrors` types not in `ortres-types`:** targeted search across `rust/crates` finds no `CreateTerminalRequest`, `CreateTerminalResponse`, `TerminalOutputRequest/Response`, `WaitForTerminalExitRequest/Response`, `KillTerminalRequest/Response`, `ReleaseTerminalRequest/Response`, `TerminalExitStatus`, `AcpRequestError`, or typed `SessionNotification`/`ToolCallContent` structs. Rust `ortres-provider` handles ACP payloads as raw JSON in `acp_decode.rs`/`acp_normalize.rs`; `provider_failure.rs:323` only matches the `"AcpRequestError"` tag string. Per rules, missing generated types belong in QUESTIONS, not local copies. This affects every service method signature, `AcpTerminalOutputSnapshot.exitStatus`, `ManagedAcpTerminal.exit`, and `resolveEmbeddedTerminalContent`.
- **Process/runtime abstraction for terminals:** `makeAcpClientTerminals` needs a child-process spawner equivalent providing:
  - `ChildProcess.make(command, args, {cwd, env, shell, forceKillAfter})` plus `spawner.spawn` with Error mapping to `AcpRequestError.internalError(message, undefined, {cause})`;
  - live child handle with `stdout`/`stderr` byte streams, `exitCode` fiber, `kill({forceKillAfter})`, and `Scope.close(terminalScope, Exit.void)` disposal; `ChildProcessSpawner` Effect service is not ported in `ortres-provider`.
  - Effect concurrency primitives used throughout: `Semaphore.make(1)` (`creationPermit`, create serialization), `Scope.make` + `Effect.provideService(Scope, ...)` + `onExit` close failure, `Deferred.make/await/succeed`, `Effect.uninterruptibleMask(restore)` around spawn, `Effect.forkDetach` for pumps, `Fiber.join`, `Effect.timeoutOption(OUTPUT_DRAIN_GRACE = "1 second")`, `logWarning` on operation failures, `Effect.uninterruptible` for release/disposeAll + concurrent `forEach`.
  - `HostProcess.isWindows`, `HostProcess.Environment` (Rust has `platform()`/`environment()` in `ortres-shared/src/host_process.rs`), and `SpawnExecutableResolution`/`gitForWindowsBash` (Rust shell has `SpawnExecutableResolution` and `git_for_windows_bash` in `ortres-shared/src/shell`).
  - `Channel.decodeText("utf-8", { ignoreBOM: true })` + encodeText pump: each pipe needs an independent UTF-8 decoder preserving literal BOMs; Rust can use tokio byte streams + manual incremental UTF-8 decoder, but the child/stdout abstraction and cancellation semantics must be designed (no `ChildProcessSpawner` in `ortres-provider`).
- **Missing `resolveEmbeddedTerminalContent` from declaration list:** TS file is 478 lines; the issue's declaration list ends at `makeAcpClientTerminals` (:180) and omits `resolveEmbeddedTerminalContent` at L454. It is in scope lines 1–478 and must be included in the port/self-check (it maps terminal ToolCallContent to text from buffered snapshot or `[terminal <terminalId>]`), unless the issue scope is corrected. Also local helpers (`OutputBufferState` shape, `trimOutputStart`, `appendOutput`, `readOutput`, `terminalExitSignal`, `acpTerminalCommand`, `mergeEnvironments`, `enforceTotalOutputLimit`, `pruneReleasedSnapshots`, `requireTerminal`, `logged`) are in lines 1–478; some are listed, some not; all are needed for behavior.

## Declarations in scope checklist

- Constants: `MAX_LIVE_TERMINALS = 16`, `MAX_UNRELEASED_TERMINALS = 64`, `MAX_RETAINED_TERMINALS = 32`, `MAX_RETAINED_OUTPUT_BYTES = 16 * 1024 * 1024`, `DEFAULT_OUTPUT_BYTE_LIMIT = 4 * 1024 * 1024`, `MAX_OUTPUT_BYTE_LIMIT = 8 * 1024 * 1024`, `OUTPUT_DRAIN_GRACE = "1 second"`.
- `terminalRequestError(message, cause?)`: builds `EffectAcpErrors.AcpRequestError.internalError(message, undefined, cause === undefined ? {} : { cause })`; exact message strings must be preserved.
- `OutputBufferState { chunks: Vec<Vec<u8>>, bytes: usize, truncated: bool, limit: usize }`:
  - `trimOutputStart(state, bytes)`: trims up to `min(bytes,state.bytes)` from front; if head <= remaining drop chunk else `head.subarray(remaining)`; subtracts bytes; sets `truncated = true` for each trimmed step.
  - `appendOutput(state, chunk)`: pushes chunk, adds bytes; if `bytes > limit` calls `trimOutputStart(bytes - limit)`.
  - `readOutput(state)`: concatenates chunks into byte buffer; if `truncated`, advances start past UTF-8 continuation bytes `(byte & 0xC0) === 0x80`; decodes UTF-8 (Node `Buffer.toString("utf8")` replacement behavior, not error).
  - `terminalExitSignal(error)`: if `error instanceof Error` takes `error.cause`, else undefined; message = cause Error message else error Error message else ""; regex `/signal: '([^']+)'/u` capture first group or null.
- Interfaces:
  - `AcpTerminalOutputSnapshot { output: String, truncated: bool, exitStatus: Option<TerminalExitStatus> }` (TS `exitStatus: ... | undefined`).
  - `ManagedAcpTerminal { terminalId, sessionId, commandLine, buffer, exit: Deferred<WaitForTerminalExitResponse>, kill: Effect<void>, dispose: Effect<void>, exitStatus, released }`.
  - `AcpClientTerminals` methods: `create`, `output`, `waitForExit`, `kill`, `release`, `readOutputSnapshot(sessionId, terminalId)`, `readCommandLine(terminalId)`, `disposeAll` (all Effect methods return `AcpRequestError`; sync snapshots return `Option`).
  - `AcpClientTerminalsOptions { shellCommands?: bool, defaultCwd: String, environment?: ProcessEnv, environmentForSession?: (sessionId)->ProcessEnv|undefined, forceKillAfter?: Duration.Input }`.
- `acpTerminalCommand(input)`:
  - options `{cwd: request.cwd ?? defaultCwd, env: environment, forceKillAfter}`;
  - `isShellSource = shellCommands === true && (args?.length ?? 0) === 0`;
  - if shell source and `posixShell !== undefined` (Windows): spawn `posixShell ["-c", "chcp.com 65001 >/dev/null 2>&1\n" + request.command]` (exact backslash-n + command);
  - else spawn `request.command` with `request.args ?? []`, `{...options, shell: isShellSource}`.
- `mergeEnvironments(isWindows, layers)`: Map keyed by `name.toUpperCase()` when Windows else exact name; later layer replaces earlier; returns object preserving `[name,value]` of last occurrence (value may be undefined); order is Map insertion order of first set? JS `Map.set` on existing key preserves original insertion position while replacing value; use IndexMap or preserve position semantics.
- `makeAcpClientTerminals(options)`:
  - `forceKillAfter = options.forceKillAfter ?? "5 seconds"`; `isWindows = HostProcess.isWindows`; resolve executable service; `creationPermit = Semaphore(1)`; `terminals: Map<string, ManagedAcpTerminal>`; `nextTerminalNumber = 1`.
  - `enforceTotalOutputLimit`: excess = sum(buffer.bytes over terminals) - MAX_RETAINED_OUTPUT_BYTES; if <=0 return; iterate terminals in insertion order, `trimOutputStart(terminal.buffer, excess)`, reduce excess by before-after, stop when <=0.
  - `pruneReleasedSnapshots`: released = terminals in insertion order where `released`; retainedBytes sum; while `released.length > MAX_RETAINED_TERMINALS || retainedBytes > MAX_RETAINED_OUTPUT_BYTES` shift oldest, subtract its buffer bytes, delete by terminalId.
  - `requireTerminal(sessionId, terminalId, operation)`: missing OR terminal.sessionId !== sessionId OR terminal.released -> error `ACP ${operation} received an unknown terminal ID '${terminalId}'.`; else terminal.
  - `create(request)`: `creationPermit.withPermit(Effect.uninterruptibleMask(restore => ...))`:
    - liveCount = unreleased && exitStatus undefined count; unreleasedCount = !released count;
    - if unreleasedCount >= 64 -> error `ACP terminal/create exceeded the limit of 64 unreleased terminals.`;
    - if liveCount >= 16 -> error `ACP terminal/create exceeded the limit of 16 concurrent terminals.`;
    - inheritedEnvironment: entries of `options.environment ?? yield* HostProcess.Environment` excluding names whose upper starts with `"T3_ACP_MCP_"` or equals `"ORTRES_THREAD_ID"`;
    - merge layers: inheritedEnvironment, `options.environmentForSession?.(request.sessionId) ?? {}`, `(request.env ?? []).map(v => [v.name, v.value])`;
    - gitExecutable = isWindows && options.shellCommands === true ? `resolveExecutable("git","win32",environment)` : undefined; posixShell = undefined if no git else `gitForWindowsBash(gitExecutable)`;
    - terminalScope = Scope.make(); child = `restore(spawner.spawn(acpTerminalCommand(...)).pipe(provideService(terminalScope), mapError(cause => terminalRequestError("Could not start terminal command '<command>'.", cause))))` with `onExit` close scope on failure using `Exit.void`;
    - terminalId = `t3-term-${nextTerminalNumber++}`;
    - record `commandLine = [request.command, ...(request.args ?? [])].join(" ")`; buffer limit `min(request.outputByteLimit ?? 4MiB, 8MiB)`; `exit` Deferred; `kill = child.kill({forceKillAfter}).pipe(ignore)`; `dispose = Scope.close(terminalScope, Exit.void).pipe(ignore)`; exitStatus undefined; released false; insert into terminals;
    - pumps: for stdout and stderr independently decode UTF-8 ignoreBOM, re-encode text, runForEach chunk -> appendOutput + enforceTotalOutputLimit, ignore stream errors; `forkDetach` both;
    - exit watcher `forkDetach`: map `child.exitCode` failure -> `{exitCode: null, signal: terminalExitSignal(error)}`, success -> `{exitCode: Number(code), signal: null}`; join both pump fibers discard; `timeoutOption(OUTPUT_DRAIN_GRACE)`; then set `record.exitStatus = status` and `Deferred.succeed(record.exit, status)`;
    - returns `{terminalId}`.
  - `output(request)`: requireTerminal(..., "terminal/output") map to `{output: readOutput, truncated, exitStatus included only if defined}`.
  - `waitForExit(request)`: requireTerminal(..., "terminal/wait_for_exit") then `Deferred.await(exit)`.
  - `kill(request)`: requireTerminal(..., "terminal/kill") then `terminal.kill`, `Effect.as({})`.
  - `release(request)`: `Effect.uninterruptible(requireTerminal(..., "terminal/release") -> set released=true -> dispose -> Deferred.await(exit) -> pruneReleasedSnapshots -> {})`.
  - `readOutputSnapshot(sessionId, terminalId)`: missing or different session -> None; else `{output, truncated, exitStatus: terminal.exitStatus}` (exitStatus undefined allowed).
  - `readCommandLine(terminalId)`: Option commandLine.
  - `disposeAll`: `Effect.uninterruptible(Effect.suspend(() => forEach(terminals.values(), set released=true -> dispose -> await exit, {concurrency:"unbounded", discard:true}).andThen(pruneReleasedSnapshots)))`.
  - `logged(operation, handler)`: wraps handler, `tapError` logs warning `"ACP client terminal operation failed"` with `{operation, detail: error.message}`; used for create/output/waitForExit/kill/release.
  - returned service object with those methods + sync snapshots/commandLine + disposeAll.
- `resolveEmbeddedTerminalContent(notification, readOutputSnapshot)`: if update.sessionUpdate not `"tool_call"`/`"tool_call_update"` return unchanged; content missing or no entry type `"terminal"` return unchanged; map entries: non-terminal unchanged; terminal -> snapshot by `(notification.sessionId, entry.terminalId)`; `{type:"content", content:{type:"text", text: snapshot === undefined ? "[terminal ${terminalId}]" : snapshot.output}}`; return `{...notification, update:{...update, content: mapped}}` (preserve other notification/update fields).

## Tests (required)

`packages/provider-acp/src/server/clientTerminals.test.ts` has **12 test cases**:
1. `runs a command, buffers output, and reports the exit status` (:28)
2. `preserves UTF-8 when stderr interleaves a split stdout character` (:54)
3. `resolves terminal environment from the requesting ACP session` (:100)
4. `runs Devin shell source with arguments, pipes, and session fallback variables` (:157)
5. `kills long-running commands and rejects released terminal handles` (:202)
6. `answers wait_for_exit when a background child keeps the output pipes open` (:234)
7. `force-kills commands that ignore SIGTERM and resolves wait_for_exit` (:335)
8. `reserves terminal capacity across concurrent creates` (:389)
9. `bounds unreleased terminal handles without invalidating existing ids` (:411)
10. `bounds aggregate output retained across unreleased terminals` (:442)
11. `rejects terminal handles from a different ACP session` (:473)
12. `rewrites terminal content into text from the buffered snapshot` (:505)

Most are `it.live`/`it.effect` with real child processes (shell commands, sleep, SIGTERM-ignoring processes, concurrent creates) and fake/real spawners; they need the child-process/Effect runtime and ACP schema types above. TS cases: 12, Rust cases ported: 0 (NOT DONE until dependencies/runtime exist).

## Blockers / questions

1. **#2189 not merged** (PR #3186 closed unmerged) and **#2188/#2191 still open In review** despite merged linked PRs; per rule 1 wait until all checkboxes Done. Confirm whether open In review issues with merged PRs count as "merged" for dependency gating (manager/issue clarification), but #2189 is unequivocally unmerged.
2. **ACP schema/errors missing from `ortres-types`:** decide generation/wiring for `CreateTerminalRequest/Response`, `TerminalOutputRequest/Response`, `WaitForTerminalExitRequest/Response`, `KillTerminalRequest/Response`, `ReleaseTerminalRequest/Response`, `TerminalExitStatus`, `SessionNotification`, `ToolCallContent`, and `AcpRequestError` (with `internalError` message/cause behavior). Do not define local copies per rule.
3. **Rust child-process/stream seam:** decide the abstraction replacing Effect `ChildProcessSpawner`/`ChildProcess` (`spawn` with `{cwd,env,shell,forceKillAfter}`, stdout/stderr byte streams, `exitCode`, `kill`, `Scope.close`), incremental UTF-8 decode with `ignoreBOM:true`, `Deferred`/`Fiber`/`Scope`/`Semaphore`/timeout semantics. `tokio::process` is available in `ortres-provider` but no repo convention/service for a mockable spawner and real child tests exists yet (shell issues + shell/process runtime blockers).
4. **Missing declaration in issue list:** `resolveEmbeddedTerminalContent` at L454 is in lines 1–478 but omitted from `Declarations in scope`; it is required for test case 12. Confirm adding it to the issue checklist rather than leaving NOT DONE.
5. **Files:** target path in issue is `rust/crates/ortres-provider/src/provider_acp/server_client_terminals/mod.rs` (no `ortres-provider-acp` crate; manager message path differed); only that file + its `mod` line may be edited. No Rust code written in this docs-only PR.

— Ortres

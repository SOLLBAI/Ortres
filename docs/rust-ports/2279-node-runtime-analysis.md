# 2279 X829 nodeRuntime.ts analysis

Source: `packages/shared/src/nodeRuntime.ts` (92 lines).
Target: `rust/crates/ortres-shared/src/node_runtime.rs`.

## Dependency status

| Dependency | Status | Notes |
|---|---|---|
| #1944 X794 HostProcess | Done/merged | `host_process.rs` has `environment`, `executable_path`, `arguments`, `is_executable`, `platform` |
| #2120 X847 shell.ts 1–304 | Done/merged | PR #3184 |
| #2190 X850 shell.ts 927–1236 | Done/merged | `shell/resolve_command_path.rs` (contains `prefer_git_for_windows_binary` etc.) |
| #2188 X848 shell.ts 305–604 | **open (In review)** | PR #3181 merged, closesIssue true, issue not closed |
| #2189 X849 shell.ts 605–926 | **open (In progress)** | PR #3186 closed not merged; PR #3200 merged closesIssue false |
| #2191 X851 shell.ts 1237–1390 | **open (In review)** | PR #3189 merged, closesIssue true, issue not closed |

**Status: BLOCKED** by #2188, #2189, #2191 (same shell gate as #2247/#2265/#2273/#2278). No Rust written.

Import gaps found:
- `resolveCommandPath` and `CommandResolutionCache` from shell.ts are not exposed in the Rust shell module: `shell/mod.rs` only exports `resolve_command_path.rs` (which is lines 927–1236 helpers) and `is_command_available.rs`/`command_resolution_cache_max_entries.rs` exist but are not wired (`command_resolution_cache_max_entries.rs` exposes `resolve_command_path_for_platform`, not the TS `resolveCommandPath` wrapper).
- `HostProcess` helpers needed are present in `host_process.rs`.

## Breakdown (when unblocked)

Declarations in scope → Rust mapping:
- `NodeRuntimeFeature`: literals `"Local device support"`, `"Device automation"`, `"Antigravity"`, `"Antigravity sign-in"`.
- `nodeRuntimeUnavailableMessage(feature)`: `` `${feature} requires Node.js. Install Node.js and make sure node is on PATH, then retry.` ``.
- `NodeRuntimeUnavailableError`: tagged error `{ feature, cause? }`, message from `nodeRuntimeUnavailableMessage`.
- `SelfInvocation { command, entrypoint: Option<String> }`.
- `resolveSelfInvocation()`: `command = host_process::executable_path()`; if `is_executable()` → `{ command, entrypoint: None }`; otherwise entrypoint = `arguments().get(1)` resolved to an absolute path (`Path.resolve`, not canonicalize).
- `selfInvocationArgs(invocation, args)`: args unchanged when entrypoint is None; else `[entrypoint, ...args]`.
- `resolveNodeExecutable(feature, environment?)`:
  - `executable_path`; if not `is_executable()` (running under Node) return it unchanged.
  - env = provided or `HostProcess.Environment`; on win32 resolve `"node.exe"` with env `{...env, PATHEXT: ".EXE"}`, else resolve `"node"`; use a fresh `CommandResolutionCache`.
  - null resolved path → `NodeRuntimeUnavailableError { feature }`.
  - `nodePath = path.resolve(resolvedNodePath)`; `realPath(nodePath)` error → error with `cause`; if realpath equals `executable_path` → unavailable error.
  - stat both executable and nodePath (optional); if both exist, same `dev`, both have `ino`, host ino > 0 and equal inos → unavailable error (hard-linked standalone alias); this check is POSIX metadata/dev+ino (on Windows `ino`/`dev` semantics need platform handling).
  - return `nodePath` (launcher name kept intact for argv[0] dispatch).

## Tests (`packages/shared/src/nodeRuntime.test.ts`, 8 cases)

- Self invocation (2): runs entrypoint script with current runtime; passes subcommands straight to standalone executable.
- Node runtime selection (6): keeps current Node/Electron runtime without Node on PATH; uses installed Node instead of standalone Ortres executable; finds newly installed runtime immediately after a failed lookup (cache reset); uses `node.exe` even when Windows batch wrappers come first on PATH; reports install guidance when Windows only has batch runtime wrappers; rejects hard-linked node alias pointing back at standalone app.

TS cases: 8, Rust cases: 0 (blocked).

## Verify (after port)

```
cd rust
cargo fmt --check
cargo clippy --workspace -- -D warnings
cargo test -p ortres-shared
```

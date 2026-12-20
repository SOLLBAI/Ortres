# 2247 X375 ClaudeExecutable analysis

Source: `apps/server/src/provider/Drivers/ClaudeExecutable.ts` (105 lines).
Target: `rust/crates/ortresd/src/provider/drivers/claude_executable.rs`.

## Dependency status

| Dependency | Issue state | Linked PR |
|---|---|---|
| #1944 X794 HostProcess | Done/merged | — |
| #2120 X847 shell.ts 1–304 | Done/merged | PR #3184 |
| #2188 X848 shell.ts 305–604 | **open (In review)** | PR #3181 merged, closesIssue true, issue not closed |
| #2189 X849 shell.ts 605–926 | **open (In progress)** | PR #3186 closed (not merged), PR #3200 merged closesIssue false |
| #2190 X850 shell.ts 927–1236 | Done/merged | — |
| #2191 X851 shell.ts 1237–1390 | **open (In review)** | PR #3189 merged, closesIssue true, issue not closed |

**Status: BLOCKED** by #2188, #2189, #2191 per the #967 rule ("If any box is not merged yet, stop and report BLOCKED"). No Rust written for X375 on this pass.

Note for unblocking: the file's only shell import is `SpawnExecutableResolution`, and `rust/crates/ortres-shared/src/shell/mod.rs` already exports `SpawnExecutableResolution` / `resolve_spawn_executable_with_node` from #2120. `shell/mod.rs` currently declares only `pub mod resolve_command_path;` for the split parts, so the shell part files exist but are not wired into the module. Once #2188/#2189/#2191 close (or the dependency list is relaxed to #1944 + #2120), X375 can be ported immediately.

## Breakdown (when unblocked)

Declarations and Rust mapping:
- `WINDOWS_SHIM_EXTENSIONS` → `WINDOWS_SHIM_EXTENSIONS: [&str; 3] = [".cmd", ".bat", ".ps1"]`.
- `isWindowsClaudeLauncherShimPath` → Windows `Path` extension (after last `\`/`/`, lowercased) tested against the set. `NodePath.win32.extname` semantics on the raw string (handles `C:\...\claude.CMD` and mixed case), not host `Path` extension.
- `PACKAGE_ENTRY_CANDIDATES` → `[&[&str]; 3]` rows: `node_modules/@anthropic-ai/claude-code/bin/claude.exe`, `node_modules/@anthropic-ai/claude-code/cli.js`, `../Packages/Anthropic.ClaudeCode_Microsoft.Winget.Source_8wekyb3d8bbwe/claude.exe`.
- `ExecutableFileCheck` → `Box<dyn Fn(&str) -> bool + Send + Sync>` / type alias.
- `isExistingFile` → `std::fs::metadata(path).map(|m| m.is_file()).unwrap_or(false)`.
- `ClaudeExecutableFileCheck` → injectable check value (default `isExistingFile`), passed explicitly instead of Effect Context.Reference.
- `resolveClaudeSdkExecutablePath(binaryPath, environment)`:
  - non-`win32` returns `binaryPath` unchanged (uses `ortres-shared::host_process::platform()`, not host-dependent `cfg`).
  - calls `SpawnExecutableResolution` resolver (injected) with `(binaryPath, platform, environment)`; `None` falls back to `binaryPath`.
  - if resolved extension is not a shim, returns resolved.
  - shim directory = win32 dirname of resolved; join each candidate; first existing file wins.
  - otherwise logs warning `"Claude launcher shim resolved but no known package entry was found next to it; the Claude Agent SDK cannot spawn launcher scripts directly."` with `{ binaryPath, resolvedShimPath }` and returns original `binaryPath`.
- `claudeProgramReader(binaryPath, environment)` → returns a callable/closure reading `realpath` of the resolved executable; swallows errors to `None` (`undefined`); uses platform from HostProcess.
- `claudeProgramWasReplaced(startedFrom, now)` → `startedFrom.is_some() && now.is_some() && startedFrom != now`.

## Risks / notes

- All path manipulation must use Windows semantics regardless of host OS (tests run on POSIX with Windows literal paths `C:\...`). Use an internal win32 helper, not `std::path::Path` on the host (on POSIX `Path` treats `\` as a normal char).
- `environment` is `ProcessEnv` map; Rust `HashMap<String, String>` (case sensitivity on Windows env keys is inherited from caller).
- `resolveClaudeSdkExecutablePath` logs via `Effect.logWarning`; Rust has no tracing dep in `ortresd`? Check `tracing` availability before wiring logging.

## Test checklist (from `ClaudeExecutable.test.ts`, 7 cases)

`resolveClaudeSdkExecutablePath` with injected platform `win32`, resolver result, and file check:
- [ ] follows npm launcher shim (`claude.cmd`) to `node_modules\@anthropic-ai\claude-code\bin\claude.exe` when both exe and cli.js exist.
- [ ] follows WinGet `Links\claude.cmd` to `..\Packages\Anthropic.ClaudeCode_Microsoft.Winget.Source_8wekyb3d8bbwe\claude.exe`.
- [ ] follows `.bat` and `.ps1` shims the same way (2 assertions in one case).
- [ ] normalizes mixed-case shim extension (`claude.CMD`).
- [ ] falls back to `cli.js` when no native exe exists.
- [ ] returns configured `"claude"` when a shim has no known package entry.
`claudeProgramReader` / `claudeProgramWasReplaced`:
- [ ] follows bare `"claude"` through `PATH` symlink (`versions/1.0.0` → repoint to `1.0.1`), reports not replaced before update and replaced after; requires symlink support (POSIX or developer-mode Windows).

TS cases: 7. Rust cases: 0 (blocked).

## Verify (after port)

```
cd rust
cargo fmt --check
cargo clippy --workspace -- -D warnings
cargo test -p ortresd
```

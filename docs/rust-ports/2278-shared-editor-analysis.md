# 2278 X812 shared editor.ts analysis

Source: `packages/shared/src/editor.ts` (243 lines, no TypeScript test).
Target: `rust/crates/ortres-shared/src/editor.rs`.

## Dependency status

| Dependency | Status | Notes |
|---|---|---|
| #1944 X794 HostProcess | Done/merged | — |
| #2120 X847 shell.ts 1–304 | Done/merged | PR #3184 |
| #2190 X850 shell.ts 927–1236 | Done/merged | — |
| #2188 X848 shell.ts 305–604 | **open (In review)** | PR #3181 merged, closesIssue true, issue not closed |
| #2189 X849 shell.ts 605–926 | **open (In progress)** | PR #3186 closed not merged; PR #3200 merged closesIssue false |
| #2191 X851 shell.ts 1237–1390 | **open (In review)** | PR #3189 merged, closesIssue true, issue not closed |

**Status: BLOCKED** by #2188, #2189, #2191 per the #967 rule. No Rust written (same gate as #2265, #2273, #2247).

Import gaps found while checking:
- `resolveCommandPath` exists in `rust/crates/ortres-shared/src/shell/resolve_command_path.rs` and `isCommandAvailable` in `shell/is_command_available.rs`, but `shell/mod.rs` only declares `pub mod resolve_command_path;` — `is_command_available` is not wired.
- `resolveCommandPaths` was not found in any Rust shell file.
- `EDITORS` from `@ortres/contracts` was not located by name in `rust/crates/ortres-types` (need to confirm the generated editor descriptor type/enum and its `id`, `label`, `commands`, `baseArgs`, `launchStyle` fields before porting).

## Breakdown (when unblocked)

Declarations in scope → Rust mapping:
- `Editor` = contract `EDITORS[number]` descriptor (id, label, commands: string[] | null, baseArgs optional, launchStyle `"line-column"` for JetBrains).
- `isPrereleaseZedPath(filePath)`: split on `/`/`\`, drop last segment, find *last* folder whose lowercase contains `"zed"`, return true when it contains `"nightly"` or `"preview"`; nearest Zed folder wins (handles a user named `zedpreview`).
- `installNames`: map for vscode → `["Visual Studio Code"]`, vscode-insiders → `["Visual Studio Code - Insiders"]`, antigravity → `["Antigravity IDE"]` (not Antigravity.app Hub), idea → `["IntelliJ IDEA","IntelliJ IDEA CE","IntelliJ IDEA Ultimate"]`, pycharm → `["PyCharm","PyCharm CE"]`, rider → `["Rider","JetBrains Rider"]`; other editors default to `[editor.label]`.
- `isVersionedBundle(entry, name)`: entry starts with `"{name} "` and ends with `".app"` and middle matches `/^\d[\d.]*$/`.
- `isEditorCommand(command, isZed)`: spawn `command --version` (stdin/stderr ignore, 1s forceKillAfter), read first stdout line + exit code; success requires exitCode == 0 and (not Zed or stdout starts with `"Zed"`); 2-second timeout returns `!isZed`; any error/spawn failure returns false. Rejects OpenZFS `zed` daemon and Cursor Agent CLI `cursor` script.
- `resolveEditorCommand(editor, env)`:
  - `commands === null` → None.
  - platform darwin/linux/win32 branches:
    - non-win32 default: first available command via `isCommandAvailable(command, env)`; win32 Zed: iterate commands with `resolveCommandPaths` until stable (not prerelease path), return first command when `stable === matches[0]`, otherwise stable path; fallback first command with any match.
  - Candidate list: darwin app bundles under `$HOME/Applications` and `/Applications` (exact name + versioned bundle for installNames; JetBrains/Zed use MacOS/<cli|command> vs VSCode Resources/app/bin/<command|code>); JetBrains Toolbox scripts under `~/Library/Application Support/JetBrains/Toolbox/scripts` with empty suffix.
    - win32: `%LOCALAPPDATA%/Programs`, ProgramFiles, ProgramFiles(x86), ProgramW6432; JetBrains Toolbox scripts with `.cmd`, JetBrains directories entries exact or `name ` prefix → `bin/<command>64.exe` and `bin/<command>.exe`; non-JetBrains VSCode/Insiders/label dirs → `resources/app/bin/<command>.cmd`, `resources/app/bin/code.cmd`, `bin/<command>.cmd`, `bin/code.cmd`, Zed also `bin/zed.exe` and `zed.exe`.
    - linux: `~/.local/bin`, `/usr/local/bin`, `/usr/bin`, `/snap/bin`; JetBrains toolbox under `XDG_DATA_HOME` or `~/.local/share`; Zed prefers `zeditor` then `zed` (bare + dirs); others all commands in dirs.
  - `preferBundle` adds raw commands last; Toolbox numbered scripts `command<N><suffix>` appended after canonical candidates sorted by length then localeCompare.
  - Probe loop: `probeZed` / `probeCursor` resolve all PATH matches for bare command (`until: () => false`), otherwise single `resolveCommandPath`; skip null/duplicate resolved paths; probe `isEditorCommand` for Cursor or Zed's `zed` basename; reject failures; return `{ command: resolved === matches[0] ? candidate : resolved, baseArgs }`, with Kiro on darwin/win32 clearing baseArgs to `[]`.
  - `preferBundle` = darwin Zed; `preferZeditor` = linux Zed; `probeCursor` = non-win32 Cursor.

## Tests

No TS test (`editor.test.ts` absent). Per rules: write Rust tests from code branches (values from constants/messages) once unblocked:
- `isPrereleaseZedPath` nightly/preview paths, nearest folder wins, non-zed path, user named `zedpreview`.
- `isVersionedBundle` exact versioned names, prefix mismatch (`Insiders`), non-numeric version, missing `.app`.
- `installNames` entries.
- `resolveEditorCommand` branches: commands null; win32 Zed stable vs prerelease resolution order; darwin app bundle candidates + Zed bundle preference + JetBrains toolbox; linux zeditor preference; Cursor probe rejection; Kiro baseArgs clearing; Toolbox numbered-script ordering; not-found → None. Needs injectable fs/command/resolver/probe closures.

TS cases: 0, Rust cases: 0 (blocked).

## Verify (after port)

```
cd rust
cargo fmt --check
cargo clippy --workspace -- -D warnings
cargo test -p ortres-shared
```

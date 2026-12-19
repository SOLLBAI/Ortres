# X812 `editor.ts` — Rust port analysis

Snapshot: `origin/main` at `60bb93274` (2026-12-19). Issue: #2278. Target: `rust/crates/ortres-shared/src/editor.rs`.

**Result: BLOCKED by unchecked `Depends on` shell issues and missing contract/runtime helpers.** This branch is docs-only (`docs/2278-shared-editor`; the standard `feat/2278-shared-editor` branch already exists in another worktree/at old base in this checkout). No Rust code is drafted.

## Dependency status

| Dependency | Issue state | Linked PR state | Verdict |
| --- | --- | --- | --- |
| #1944 X794 `HostProcess.ts` | Closed Done | PR #3164 merged | merged |
| #2120 X847 `shell.ts` 1–304 | Closed Done | PR #3184 merged | merged |
| #2188 X848 `shell.ts` 305–604 | **Open / In review** | PR #3181 merged, closesIssue true | not Closed/Done |
| #2189 X849 `shell.ts` 605–926 | **Open / In progress** | PR #3186 **closed (not merged)**, closesIssue true | **NOT merged** |
| #2190 X850 `shell.ts` 927–1236 | Closed Done | PR #3200 merged | merged |
| #2191 X851 `shell.ts` 1237–1390 | **Open / In review** | PR #3189 merged, closesIssue true | not Closed/Done |

Per rule 1 (“If any box is not merged yet, stop and report `BLOCKED`”), #2278 stops here. #2189's PR is closed unmerged and #2188/#2191 issues remain open In review.

Existing Rust shell files on main: `ortres-shared/src/shell/{mod.rs, command_resolution_cache_max_entries.rs, is_command_available.rs, resolve_command_path.rs, windows_environment_value_command.rs}`. `is_command_available(command, Option<&CommandAvailabilityOptions>)` exists; `resolve_command_path.rs` currently exposes `prefer_git_for_windows_binary`, `git_for_windows_bash`, `npm_shim_executable`, `XcodeGitLocation`, `SpawnCommandOptions`, `runs_git_without_console` (lines 79-292) — **no `resolve_command_path(command, ...)` / `resolve_command_paths(command, ...)` functions were found by targeted search**, so the #2190 "merged" surface is incomplete for this file's needs (verify with #2190 owner before consuming).

## Additional blockers beyond declared deps

- **`EDITORS` contract type missing in Rust:** `editor.ts` imports `type { EDITORS } from "@ortres/contracts"` and defines `Editor = (typeof EDITORS)[number]`; generated `ortres-types/src/server.rs` only has RPC `ServerGetConfigSuccessAvailableEditorsItem` variants, not the full `Editor` descriptor shape (`id,label,commands,baseArgs?,launchStyle?`). Per rule use generated contracts; if missing list in QUESTIONS, do not copy locally.
- **Effect services → Rust:** `resolveEditorCommand` uses Effect `FileSystem.FileSystem` (`readDirectory` with `Effect.orElseSucceed(() => [])`), `Path.Path` (`join`, `basename`), `HostProcess.Platform`; `isEditorCommand` uses `ChildProcessSpawner.ChildProcessSpawner` (`spawn(ChildProcess.make(command, ["--version"], {stdin:"ignore", stderr:"ignore", forceKillAfter:"1 second"}))`, `handle.stdout` `Stream.decodeText` + `runHead`, `handle.exitCode`, `Effect.all` concurrent unbounded, `Effect.scoped`, `Effect.timeoutOrElse` 2 seconds, `Effect.catchCause` -> false). Rust `ortres-shared` has `host_process::platform()`, but no Effect-style filesystem/path/spawner service abstractions or conventions for scoped child runs/stream decode; those are the shell/runtime blockers noted for this batch.
- **JS string behaviors to preserve:** `localeCompare` sort tie-break in toolbox entries (`a.length - b.length || a.localeCompare(b)`), `String.prototype.toLowerCase()` on folder names, `Array.prototype.findLast`, `startsWith("Zed")` case-sensitive, `path.basename(candidate) === "zed"` on platform-specific separators, `Object` env keys exact (`HOME`, `LOCALAPPDATA`, `ProgramFiles`, `ProgramFiles(x86)`, `ProgramW6432`, `XDG_DATA_HOME`). Rust `str::to_lowercase`/sort must emulate JS ordering/Unicode where tests depend.

## Declarations in scope checklist

- `Editor` type alias (`EDITORS[number]`; missing generated Rust type — QUESTIONS).
- `isPrereleaseZedPath(filePath: string) -> bool`: split on `/[\\/]/`, `.slice(0, -1)`, find last folder whose lowercase contains `"zed"`; `undefined` or neither `"nightly"` nor `"preview"` substring -> false.
- `installNames: Partial<Record<Editor["id"], ReadonlyArray<string>>>`:
  - `vscode: ["Visual Studio Code"]`
  - `vscode-insiders: ["Visual Studio Code - Insiders"]`
  - `antigravity: ["Antigravity IDE"]` (comment: `Antigravity.app` is Hub, not IDE)
  - `idea: ["IntelliJ IDEA", "IntelliJ IDEA CE", "IntelliJ IDEA Ultimate"]`
  - `pycharm: ["PyCharm", "PyCharm CE"]`
  - `rider: ["Rider", "JetBrains Rider"]`
- `isVersionedBundle(entry: string, name: string) -> bool`: `entry.startsWith(`${name} `) && entry.endsWith(".app")` and middle slice `^\d[\d.]*$`.
- `isEditorCommand(command: string, isZed: boolean) -> Effect<boolean>`:
  - spawn `<command> --version` with `stdin: ignore`, `stderr: ignore`, `forceKillAfter: "1 second"`;
  - concurrently read first stdout text chunk (`decodeText` + `runHead`, None -> `""`) and exit code;
  - true only exitCode === 0 and (`!isZed || stdout.startsWith("Zed")`);
  - 2-second timeout returns `!isZed`; any spawn/other cause -> false; scoped handle cleanup.
- `resolveEditorCommand(editor: Editor, env: ProcessEnv) -> Option<{command, baseArgs}>`:
  - `editor.commands === null` -> None; `baseArgs = "baseArgs" in editor ? editor.baseArgs : []`; `platform = HostProcess.Platform`;
  - `preferBundle = platform === "darwin" && editor.id === "zed"`; `preferZeditor = platform === "linux" && editor.id === "zed"`; `probeCursor = editor.id === "cursor" && platform !== "win32"`.
  - Windows + zed branch: `isStable(resolved) = !isPrereleaseZedPath`; for each `editor.commands`: `matches = resolveCommandPaths(command, {env, until: isStable})`; `stable = matches.find(isStable)`; if stable: `isFirst = firstCommand === undefined && stable === matches[0]`; return `{command: isFirst ? command : stable, baseArgs}`; else track first command with matches; after loop if firstCommand set return it with baseArgs.
  - Else if `!preferBundle && !preferZeditor && !probeCursor`: for each command if `isCommandAvailable(command, {env})` -> return `{command, baseArgs}`.
  - Candidate collection: `path join`; `home = env.HOME`; `names = installNames[editor.id] ?? [editor.label]`; `command = editor.commands[0]`; `jetbrains = editor.launchStyle === "line-column"`; `candidates = probeCursor ? [...editor.commands] : []`; `toolbox`.
    - **darwin:** roots `[home && home/Applications, "/Applications"]`; each root `readDirectory` fallback `[]`; bundles Set of `${name}.app` plus entries matching exact or `isVersionedBundle(entry,name)`; for each bundle: `contents = root/bundle/Contents`; push `contents/MacOS/${editor.id==="zed"?"cli":command}` if jetbrains or zed, else `contents/Resources/app/bin/${command}` and `contents/Resources/app/bin/code`; if home && jetbrains toolbox `{dir: home/Library/Application Support/JetBrains/Toolbox/scripts, suffix: ""}` and push `dir/command`.
    - **win32:** roots `[env.LOCALAPPDATA && LOCALAPPDATA/Programs, env.ProgramFiles, env["ProgramFiles(x86)"], env.ProgramW6432].filter(truthy)`; if jetbrains: if LOCALAPPDATA toolbox `{dir: LOCALAPPDATA/JetBrains/Toolbox/scripts, suffix: ".cmd"}` and push `dir/${command}.cmd`; for each directory in roots.flatMap(root=>[root, root/JetBrains]): readDirectory fallback `[]`; entries equal name or startsWith `${name} ` -> push `directory/entry/bin/${command}64.exe` and `directory/entry/bin/${command}.exe`; else non-jetbrains: `name = vscode ? "Microsoft VS Code" : vscode-insiders ? "Microsoft VS Code Insiders" : editor.label`; for each root push `root/name/resources/app/bin/${command}.cmd`, `.../code.cmd`, `root/name/bin/${command}.cmd`, `root/name/bin/code.cmd`; if zed add `root/name/bin/zed.exe`, `root/name/zed.exe`.
    - **linux:** dirs `[home && home/.local/bin, "/usr/local/bin", "/usr/bin", "/snap/bin"]`; `dataHome = env.XDG_DATA_HOME || (home ? home/.local/share : undefined)`; if jetbrains && dataHome: toolbox `{dir: dataHome/JetBrains/Toolbox/scripts, suffix: ""}` and dirs push; if preferZeditor: for name in `["zeditor","zed"]` push `name` and each `dir/name`; else for each dir × each command push `dir/name`.
  - if preferBundle push `...editor.commands`; if toolbox: readDirectory fallback `[]`; entries startWith command, endWith suffix, middle `^\d+$`; sort by length then localeCompare; map `dir/entry`.
  - probe loop: `probeZed = editor.id === "zed" && platform !== "win32"`; `rejected: Set`; for candidate:
    - matches = `(probeZed || probeCursor) && candidate === command ? resolveCommandPaths(candidate, {env, until: () => false}) : [resolveCommandPath(candidate, {env})]`;
    - for resolved: skip null or rejected; `probed = probeCursor || (probeZed && basename(candidate) === "zed")`; if probed and !`isEditorCommand(resolved, probeZed)` -> add rejected continue; return `{command: resolved === matches[0] ? candidate : resolved, baseArgs: editor.id === "kiro" && (darwin || win32) ? [] : baseArgs}`;
  - none.

## Tests (required)

**No TS test file** (`packages/shared/src/editor.test.ts` does not exist). Write Rust tests from the code's own branches (one per branch): prerelease path detection (nightly/preview/zedpreview/ordinary/Windows separators), install names map, versioned bundle matching/rejection, editor probe timeout/catch/zed prefix, resolveEditorCommand early null/availability branches, darwin bundles/versioned/toolbox, win32 jetbrains/non-jetbrains/zed exe candidates, linux zeditor/commands/toolbox, toolbox numeric suffix sorting, cursor/zed probe rejection/fallback, kiro baseArgs clearing, output shape/command rewriting; values from code constants/messages. TS cases: 0 (no test file), Rust cases: 0 until unblocked.

## Blockers / questions

1. **#2189 not merged** (PR #3186 closed unmerged) and **#2188/#2191 open In review**; wait for all dependency boxes Done/clarify whether merged linked PRs for open In review issues may be consumed.
2. **Missing shell functions:** `resolve_command_path`/`resolve_command_paths` from `shell.ts` #2190 are not present in `ortres-shared/src/shell/resolve_command_path.rs` despite #2190 Closed; either they live elsewhere (search found none) or the #2190 port is incomplete and must land first.
3. **Contract `EDITORS` type:** not generated in `ortres-types` as a full descriptor; decide generation/wiring (do not copy locally).
4. **Filesystem/path/spawner abstractions:** need Effect `FileSystem.readDirectory` (fallback []), `Path.join`/`basename`, `ChildProcessSpawner` scoped probe with 1s force kill/2s timeout; select Rust seam (std/tokio process, injectable spawner/fs for tests). No Rust code written in this docs-only PR.

— Ortres

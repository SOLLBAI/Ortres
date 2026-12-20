# X68 `DeviceToolchain.ts` — Rust port analysis

Snapshot: `origin/main` at `60bb93274` (2026-12-19). Issue: #2307. Target: `rust/crates/ortresd/src/device/device_toolchain.rs`.

**Result: BLOCKED by missing contract type and service-injection/runtime gaps.** Declared dependency #2244 is merged, but `DeviceToolVersions` is not generated in `ortres-types`, the declaration list omits `deviceToolVersions` (required by 2 of 3 tests), and Effect `FileSystem`/`Path`/`ProcessRunner` service mocks used by the 3 tests have no Rust equivalent. This branch is docs-only (`docs/2307-device-toolchain-analysis`; the standard `feat/2307-device-toolchain` branch already exists in another worktree at old base in this checkout). No Rust code is drafted.

## Dependency status

| Dependency | State | Evidence |
| --- | --- | --- |
| #2244 X325 `processRunner.ts` 1–409 | Closed Done, PR #3199 merged | `rust/crates/ortresd/src/process_runner/mod.rs`: `ProcessRunInput` (:31), `ProcessRunOutput` (:48), `ProcessRunError` enum (:243), `ProcessSpawnError { command, argument_count, cwd, spawn_cwd, resolved_command, resolved_argument_count, shell, cause: serde_json::Value }` (:85), `ProcessRunner` struct (:287), `make`/`layer` (:296/:313), `pub async fn run(&self, ProcessRunInput) -> Result<ProcessRunOutput, ProcessRunError>` (:697). Tests mock a `ProcessRunner.ProcessRunner` service with custom `run`; Rust `ProcessRunner` is a concrete struct with a `ChildProcessSpawner` dependency, not a mockable trait. |

Existing Rust device layout: `rust/crates/ortresd/src/device/{mod.rs, agent_device_target.rs, device_host.rs, device_hub_node_args.rs, eas_project_id.rs, device_actions/…, device_hub_operations/…}`; `main.rs` declares `mod device;`. `device_toolchain.rs` does not exist; there are no Rust `DEVICE_HUB_VERSION`/`AGENT_DEVICE_VERSION` constants.

## Blockers beyond declared deps

1. **Contract `DeviceToolVersions` missing in Rust:** TS imports `type { DeviceToolVersions } from "@ortres/contracts"` (:1) and `deviceToolVersions` returns `{ hub, agent }` satisfying it. Targeted search across `rust/crates/ortres-types/src` finds no `DeviceToolVersions`/`RequiredVersion`/`installedVersions` type. Per rule list under QUESTIONS instead of writing a local copy. Also source data file `apps/server/src/device/deviceToolVersions.json` has `{ "agent-device": "0.21.41", "expo-device-hub": "0.26.1" }`; no Rust constants exist — decide `include_str!`/generated constants source.
2. **Declaration list omission:** TS is **281 lines**; `deviceToolVersions` is exported at :241-280 and is required by test cases 2 and 3, but the issue's “Declarations in scope” list stops at `installedAgentDeviceEntry` and omits it. It must be added/corrected for the self-check; otherwise a faithful port is incomplete.
3. **Effect services in input/usage:**
   - `installTool`/`ensureTool`/`isInstalled`/`isToolInstalled`/`installedAgentDeviceEntry`/`deviceToolVersions` yield `FileSystem.FileSystem`, `Path.Path`, `ProcessRunner.ProcessRunner`; `deviceToolVersions` also uses Effect error matching `reason._tag === "NotFound"`, `Effect.catchIf`, `Effect.filter`, `Effect.orElseSucceed`.
   - Rust has no Effect `FileSystem`/`Path` service injection: tests provide `FileSystem.makeNoop({ readDirectory: () => PlatformError.systemError({ _tag: "PermissionDenied", ... }) })` and `NodeServices.layer` scoped temp dirs; `ortresd` modules use `std::fs` directly, which cannot express the unreadable-inventory test (`/unreadable` + PermissionDenied) portably.
   - `ProcessRunner` mock in tests returns a custom `ProcessRunOutput` with exit code 1 without spawning; Rust concrete `ProcessRunner::run` needs a fake `ChildProcessSpawner` or a new trait/closure seam (new public API shape) to reproduce.
   - `isCommandNotFound(error)` checks `error._tag === "ProcessSpawnError" && error.cause instanceof PlatformError.PlatformError && error.cause.reason._tag === "NotFound"`; Rust `ProcessSpawnError.cause` is `serde_json::Value`, so the check must inspect JSON `_tag`/`reason._tag` (`NotFound`) and `ProcessRunOutput.code` handling; `npm` spawn not-found falls back to `pnpm --package=npm@11 dlx npm <installArgs>` with same timeout, then maps to `DeviceToolchainInstallError { reason: "npm_not_found" }` if still spawn-not-found.
4. **Effect concurrency/fs/timeout:** global `installLock = Semaphore.makeUnsafe(1)` serializes `ensureTool` across Layers; `INSTALL_TIMEOUT = Duration.minutes(10)` passed to runner; `Effect.ensuring` always removes staging recursively/force/ignores errors; `Effect.scoped` temp directory management in tests; `fs.makeTempDirectory` uses `prefix: ".staging-"` under `parentDir`; `fs.rename` catch fallback checks `isInstalled` and succeeds if a concurrent publish already completed, else fails with cause; `fs.exists(...).pipe(Effect.orElseSucceed(() => false))`.
5. **PlatformError / ProcessRunError cause fidelity:** tests assert `error.cause`.toBe(result) and message only (no secrets leak: stderr has `https://private:credential@example.test/package` but message excludes it). Rust error structs need `cause: Value` or typed payload preserving this while Display message stays exactly the two strings.

## Declarations in scope checklist (281 lines; includes omitted `deviceToolVersions`)

- Constants:
  - `DEVICE_HUB_PACKAGE = "expo-device-hub"`; `DEVICE_HUB_VERSION = DEVICE_TOOL_VERSIONS["expo-device-hub"]` ("0.26.1" in current JSON);
  - `AGENT_DEVICE_PACKAGE = "agent-device"`; `AGENT_DEVICE_VERSION = DEVICE_TOOL_VERSIONS["agent-device"]` ("0.21.41");
  - `INSTALL_TIMEOUT = Duration.minutes(10)`; `installLock = Semaphore.makeUnsafe(1)`.
- `DeviceToolPaths { installDir, entryPath, sentinelPath }`; `DeviceToolchainPaths { hub, agentDevice }`.
- `DeviceToolchainInstallError` (tag `"DeviceToolchainInstallError"`; fields `tool`, `step`, optional `exitCode: Number`, optional `reason: "npm_not_found"`, optional defect `cause`):
  - `reason === "npm_not_found"` -> message `"Device support needs npm, which is not on the Ortres server's PATH. Install npm (it comes with Node.js from nodejs.org), restart Ortres, then retry."`;
  - else `exitCode === undefined ? "Installing ${tool} failed while ${step}." : "Installing ${tool} failed while ${step} (exit code ${exitCode})."` (note suffix ` (exit code N)`).
- `ToolSpec { name, version, entry: string[] }`:
  - `HUB_SPEC = { name: "expo-device-hub", version: DEVICE_HUB_VERSION, entry: ["dist","server","cli.mjs"] }`;
  - `AGENT_DEVICE_SPEC = { name: "agent-device", version: AGENT_DEVICE_VERSION, entry: ["bin","agent-device.mjs"] }`.
- `toolPaths(path, baseDir, spec)`:
  - `installDir = path.join(baseDir, "tools", spec.name, spec.version)`;
  - `entryPath = path.join(installDir, "node_modules", spec.name, ...spec.entry)`;
  - `sentinelPath = path.join(installDir, ".install-complete")`.
- `deviceToolchainPaths(path, baseDir)`: `{ hub: toolPaths(HUB_SPEC), agentDevice: toolPaths(AGENT_DEVICE_SPEC) }`.
- `agentDeviceStateDir(path, stateDir)`: `path.join(stateDir, "device", "agent-device")`.
- `isInstalled(fs, paths, version)`:
  - concurrently `fs.exists(paths.entryPath)` and `fs.readFileString(paths.sentinelPath).pipe(Effect.option)`; any error (`orElseSucceed`) -> `[false, None]`;
  - true iff entry exists && sentinel is Some && `sentinel.trim() === version` (git-like newline in sentinel trimmed).
- `isCommandNotFound(error: ProcessRunError)`: `_tag === "ProcessSpawnError"` && cause is PlatformError && `cause.reason._tag === "NotFound"`.
- `installTool(spec, paths)`:
  - `fail(step)(cause) = DeviceToolchainInstallError { tool: spec.name, step, cause }`;
  - if `isInstalled(fs, paths, spec.version)` -> return paths;
  - `parentDir = dirname(paths.installDir)`;
  - `fs.remove(paths.installDir, {recursive:true, force:true})` error -> fail(`"removing an incomplete install"`);
  - `fs.makeDirectory(parentDir, {recursive:true})` error -> fail(`"preparing the install directory"`);
  - `stagingDir = fs.makeTempDirectory({directory: parentDir, prefix: ".staging-"})` error -> fail(`"preparing the install directory"`);
  - `installArgs = ["install","--prefix",stagingDir,"--no-fund","--no-audit","${spec.name}@${spec.version}"]`;
  - runner.run(`{command:"npm", args: installArgs, timeout: INSTALL_TIMEOUT}`); on `ProcessSpawnError`:
    - if `isCommandNotFound` -> run `pnpm` with args `["--package=npm@11","dlx","npm", ...installArgs]`, same timeout;
    - else fail error;
  - map error: if `isCommandNotFound(cause)` -> `DeviceToolchainInstallError { tool, step: "running npm install", reason: "npm_not_found", cause }`; else fail(`"running npm install"`)(cause);
  - if `result.code !== 0` -> error `{ tool, step: "running npm install", exitCode: Number(result.code), cause: result }`;
  - `stagedEntry = path.join(stagingDir, "node_modules", spec.name, ...spec.entry)`; `fs.exists(stagedEntry)` error -> false; if false -> error `{ tool, step: "verifying the installed entry point" }` (no cause);
  - `fs.writeFileString(path.join(stagingDir, ".install-complete"), "${spec.version}\n")` error -> fail(`"recording the completed install"`);
  - `fs.rename(stagingDir, paths.installDir)`; on any failure check `isInstalled(fs, paths, spec.version)`; if published true -> void else fail(`"publishing the install"`)(cause);
  - return paths;
  - outer `Effect.ensuring(fs.remove(stagingDir, {recursive:true, force:true}).pipe(Effect.ignore))`.
- `ensureTool(baseDir, spec, select)`:
  - `paths = deviceToolchainPaths(path, baseDir)`; `installLock.withPermit(installTool(spec, select(paths)))` (lock held only around install; `select` hub/agentDevice).
- `ensureDeviceHub(baseDir) = ensureTool(baseDir, HUB_SPEC, p => p.hub)`.
- `ensureAgentDevice(baseDir) = ensureTool(baseDir, AGENT_DEVICE_SPEC, p => p.agentDevice)`.
- `isToolInstalled(baseDir, spec, select)` -> `isInstalled(fs, select(paths), spec.version)`.
- `isDeviceHubInstalled(baseDir)` / `isAgentDeviceInstalled(baseDir)`.
- `installedAgentDeviceEntry(baseDir, versions)`:
  - for each version in order: `toolPaths(path, baseDir, {...AGENT_DEVICE_SPEC, version})`; if `isInstalled(fs, paths, version)` return `paths.entryPath`; none -> `null`.
  - Never installs.
- `deviceToolVersions(baseDir, running = {})` (**omitted from issue declaration list**, lines 241-280):
  - inspect spec: directory `baseDir/tools/${spec.name}`; `fs.readDirectory`; catch only `reason._tag === "NotFound"` -> `[]` (other errors propagate to outer `Effect.orElseSucceed(() => undefined)`);
  - filter names matching `/^[0-9]+\.[0-9]+\.[0-9]+(?:-[a-zA-Z0-9.-]+)?$/` (semver with optional prerelease; no `+build`; note anchored; Rust regex ASCII `[0-9]`/`[a-zA-Z]`); for each: `toolPaths(..., {...spec, version})`; `fs.readFileString(sentinelPath)` catch NotFound -> `null`; valid iff `sentinel?.trim() === version && exists(entryPath)`;
  - return `{ requiredVersion: spec.version, installedVersions: versions.sort() (lexicographic JS sort), runningVersion: (spec.name === "expo-device-hub" ? running.hub : running.agent) ?? null }`;
  - outer returns `{ hub: inspect(HUB_SPEC), agent: inspect(AGENT_DEVICE_SPEC) } satisfies DeviceToolVersions`; any error in either -> `undefined`.
  - Tests use sentinel `"wrong"` for required version (still entry exists), `.staging-123` directory name ignored by regex, and agent directory missing -> NotFound -> installedVersions `[]`.

## Tests (required)

`apps/server/src/device/DeviceToolchain.test.ts` has **3 `it.effect` cases**:
1. `failed installation cleans staging and exposes only a safe failure message` (:17): custom ProcessRunner returns exit code 1 + stderr containing a credential URL; asserts error.message exactly `"Installing expo-device-hub failed while running npm install (exit code 1)."`, `error.cause === result`, `isDeviceHubInstalled(baseDir) === false`, and `tools/expo-device-hub` directory empty (scoped temp + cleanup).
2. `inventory reports only completed versions without installing the required version` (:47): creates version dirs `0.9.0` (sentinel `0.9.0`), `DEVICE_HUB_VERSION` (sentinel `"wrong"`), `.staging-123` (sentinel `.staging-123`), each with entry file; `deviceToolVersions(base)` equals `{ hub: { requiredVersion: DEVICE_HUB_VERSION, installedVersions: ["0.9.0"], runningVersion: null }, agent.installedVersions: [] }`; `isDeviceHubInstalled === false`.
3. `unreadable inventory stays unknown instead of reporting no installs` (:78): FileSystem noop failing `readDirectory` with PlatformError `PermissionDenied`; `deviceToolVersions("/unreadable")` resolves `undefined`.

TS cases: 3, Rust cases ported: 0 (NOT DONE until contract type and service seams are resolved). The tests require NodeServices layer/FileSystem injection/ProcessRunner mock and scoped temp directories; Rust tests need equivalent injected fs/runner/test context and contract type.

## Blockers / questions

1. **`DeviceToolVersions` contract missing in `ortres-types`:** add/regenerate the type (from `packages/contracts`) before returning it; do not copy a local struct per rule. Also decide how Rust gets `DEVICE_HUB_VERSION`/`AGENT_DEVICE_VERSION` from `deviceToolVersions.json` (`include_str!` + parse vs constants; only allowed file is `device_toolchain.rs` + mod line).
2. **Declare `deviceToolVersions` in scope:** issue declaration list omits it though it is in the 281-line file and required by 2/3 tests; update issue or confirm inclusion.
3. **Service seam for tests:** define how Rust functions accept `FileSystem`/`Path`/`ProcessRunner` (explicit `&ProcessRunner` cannot be mocked for test 1; `std::fs` cannot reproduce test 3's injected PermissionDenied). Options: trait/closure parameters or test context struct (new API names not in TS declarations → QUESTIONS), or direct `std::fs` + spawner fake (`ChildProcessSpawner` trait can return exit 1) with OS-dependent `/unreadable` behavior (not parity for test 3).
4. **`isCommandNotFound` on Rust `ProcessRunError`:** Rust `ProcessSpawnError.cause` is `Value`; confirm exact shape (`_tag`/`reason._tag`) produced by `ChildProcessSpawner` errors and how to detect NotFound without inventing values; `ProcessRunOutput.code` mapping from spawner exit code.
5. **Global install lock:** Rust needs a process-global `tokio::sync::Mutex`/`Semaphore` equivalent (e.g. static/OnceLock) for `installLock`; `INSTALL_TIMEOUT` 10 minutes passed as timeout format; check `ProcessRunInput.timeout` type.
6. **Branch conflict:** `feat/2307-device-toolchain` already exists in another worktree at old base; this docs-only PR uses `docs/2307-device-toolchain-analysis`. No Rust code written.

— Ortres

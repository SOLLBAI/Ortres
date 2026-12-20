# X48 `pinnedRuntime.ts` lines 1–336 — Rust port analysis

Snapshot: `origin/main` at `60bb93274` (2026-12-19). Issue: #2305. Target: `rust/crates/ortresd/src/cloud/pinned_runtime/mod.rs`.

**Result: BLOCKED by scope/runtime gaps.** All declared dependencies (including #1768, omitted from the manager message but present in the issue body) are closed/merged, but lines 1–336 cut through functions whose helpers and tests live outside the slice, and the Effect `HttpClient`/filesystem/clock/retry runtime needed by `fetchReleaseAsset`/`downloadArchive` has no Rust service abstraction or test harness. This branch is docs-only (`docs/2305-pinned-runtime-analysis`; the standard `feat/2305-pinned-runtime` branch already exists in another worktree at old base in this checkout). No Rust code is drafted.

## Dependency status

| Dependency | State | Evidence |
| --- | --- | --- |
| #1768 X54 `cloud/serviceProtocol.ts` (in issue Depends on) | Closed Done, PR #2980 merged | `ortresd/src/cloud/service_protocol.rs` exists: `SERVICE_STATE_FILE`, `is_exact_service_version` (:436), `parse_service_state` (:673), plus launcher protocol; note these are used by later parts, not lines 1–336 (only `isExactServiceVersion` etc imported at top). |
| #2244 X325 `processRunner.ts` 1–409 | Closed Done, PR #3199 merged | `ortresd/src/process_runner/mod.rs`: `ProcessRunInput` (:31), `ProcessRunOutput` (:48), `ProcessRunError` (:243), `ChildProcessSpawner`/`ChildProcessHandle` traits (:265-285), `ProcessRunner` struct (:287), `make`/`layer` (:296/:313), `pub async fn run(&self, ProcessRunInput) -> Result<ProcessRunOutput, ProcessRunError>` (:697). |
| #1944 X794 `HostProcess.ts` | Closed Done, PR #3164 merged | `ortres-shared/src/host_process.rs` (`platform()`, `home_directory()`, `environment()`). |
| #1953 X803 `cliRelease.ts` | Closed Done, PR #3248 merged | `ortres-shared/src/cli_release.rs`: `CLI_RELEASE_CHECKSUMS_FILE` (:16), `cli_archive_platform_key` (:29), `cli_archive_tar_command` (:38), `cli_archive_file_name` (:50), `cli_release_asset_url` (:113), `parse_checksums` (:144). |
| `windowsSystem.ts` → #1289 (listed available) | Closed | `ortres-shared/src/windows_system.rs:11` `windows_powershell_path(&dyn Fn(&str)->Option<String>)`. |

Rust dependencies present in `ortresd/Cargo.toml`: `reqwest 0.12` (stream/json/http2/rustls-tls-manual-roots), `sha2 0.10`, `hex 0.4`, `jiff`, `regex`, `tokio`; `ortres-shared` path dep. So the low-level crates exist, but the Effect services/test seams do not.

## Scope boundary blockers (lines 1–336)

- **Lines 1–336 end at the `publishedArchive` doc comment (:336); `publishedArchive` body is :337-359 (outside scope).** `downloadArchive` (:264-295) calls `yield* publishedArchive(input, platformKey)` at :275. Under the rule “If the code calls something that is not ported yet and is not in Depends on, stop at that call, leave that function out, list it under NOT DONE”, `downloadArchive` cannot be completed in this part unless scope includes `publishedArchive` (or the split moves to :296).
- **`installFromArchive` (:297-334) is inside lines 1–336 but omitted from the issue's “Declarations in scope” list.** The list stops at `downloadArchive`/`platformKey`; it also includes local variable names (`status`, `bytes`, `offset`, `chunks`, `received`, `contentRange`, `length`, `total`, `attemptStart`) instead of `installFromArchive`, `isUnpublishedRelease`, `publishedArchive`. Confirm/correct the declaration list before porting.
- **All 19 TS tests are outside lines 1–336:** `pinnedRuntime.test.ts` has **19 `it.effect`/`it` test declarations** in two `it.layer` blocks, covering `ensurePinnedRuntimeInstalled` (:495), `isUnpublishedRelease` (:364), `isVersionExecutable` (:581), `prunePinnedRuntimes` (:932), launcher lookup (:997) and Windows shim; none test only the pure lines 1–336 helpers. They indirectly exercise `fetchReleaseAsset`/`downloadArchive`/`installFromArchive` through `ensurePinnedRuntimeInstalled`, but the issue rule “port every case” cannot be satisfied until later parts exist. `TS cases: 19, Rust cases: 0`.

## Additional blockers beyond declared deps

- **Effect `HttpClient` service absent in Rust:** `fetchReleaseAsset` depends on `HttpClient.execute(HttpClientRequest.get(url))`, `HttpClientRequest.setHeader("range", ...)`, `HttpClientResponse.filterStatusOk`, status/headers/streaming body, `response.request.url`, and `HttpClientError` reasons `TimeoutError`, `DecodeError`, `StatusCodeError`; tests use `HttpClient.make` to return custom 200/206/416/404/502 responses and inspect request URLs/headers. Rust has direct `reqwest` but no injectable HTTP client trait/service; constructing retry/stream semantics without a test seam would not port the test cases.
- **Effect retry/stream/clock/semaphore/fs abstractions:** `DOWNLOAD_RETRY = { times: 3, schedule: Schedule.exponential("2 seconds") }`, per-chunk `Stream.timeoutOrElse(PINNED_RUNTIME_DOWNLOAD_STALL_TIMEOUT)`, whole-response `Effect.timeout(1 minute)`, `PINNED_RUNTIME_INSTALL_TIMEOUT = 10 minutes`, process-level `Semaphore.makeUnsafe(1)`, `Effect.suspend` retaining chunks/received across retries, `Effect.tryPromise(crypto.subtle.digest)`, `FileSystem.FileSystem` (`writeFile`, `remove({force:true})`), `Path.Path`, `ProcessRunner` service. Rust has tokio/reqwest/sha2/hex/std::fs/ProcessRunner but no agreed service-injection pattern (especially mocked FileSystem/HttpClient/Clock used by NodeServices tests).
- **`PinnedRuntimeInstallInput` Rust shape:** includes `fs`, `path` services (Effect), `runner: ProcessRunner["Service"]` (Rust `ProcessRunner` is a concrete struct, not a trait/service), `validate: (paths) -> Effect<void, InstallError | PreflightBlockedError>` callback, `platform`, `arch`, `httpClient`, optional `releaseBaseUrl`, optional `requirePublishedRelease`, optional `onProgress` callback. Design of a Rust equivalent (trait objects/closures) is required; `validate` is used only in later parts (:398/:450/:488), not in lines 1–336 except in the input type.

## Declarations in scope checklist (lines 1–336)

- Constants:
  - `PINNED_RUNTIME_DIR = "runtime"`, `PINNED_RUNTIME_INSTALL_TIMEOUT = Duration.minutes(10)`, `PINNED_RUNTIME_DOWNLOAD_STALL_TIMEOUT = Duration.minutes(1)`, `PINNED_RUNTIME_ARCHIVE_FILE = "t3-runtime-archive"`, `pinnedRuntimeInstallLock = Semaphore.makeUnsafe(1)`.
  - `DOWNLOAD_RETRY = { times: 3, schedule: Schedule.exponential("2 seconds") }`.
  - `CONTENT_RANGE = /^bytes (\d+)-\d+\/(\d+|\*)$/`.
- `PinnedRuntimePaths { versionDir, entryPath, sentinelPath }`.
- `pinnedRuntimeCommand(paths)` -> `{ command: entryPath, args: [] }`.
- `pinnedRuntimeVersionsDir(path, baseDir)` -> `path.join(baseDir, "runtime", "versions")`.
- `pinnedRuntimePaths(path, baseDir, version, platform)`: `versionDir = versionsDir/version`; `entryPath = versionDir/(win32 ? "t3.exe" : "t3")`; `sentinelPath = versionDir/.install-complete`.
- `PinnedRuntimeInstallError` (TaggedError tag `"PinnedRuntimeInstallError"`): optional `exitCode`, `stdoutLength`, `stderrLength`, `httpStatus: Number`, `downloadHost: String`, optional defect `cause`; message: `exitCode === undefined ? "Pinned runtime install failed while ${step}." : "Pinned runtime install failed while ${step} (exit code ${exitCode})."`; fields: `step: String`.
- `PinnedRuntimePreflightBlockedError` (tag `"PinnedRuntimePreflightBlockedError"`): `version: String`, `reason: String`; message returns `reason`.
- `PinnedRuntimeProgress` union: `{stage:"download", received:number, total:number|undefined}` or `{stage:"verify"|"extract"|"validate"|"cached"}`.
- `PinnedRuntimeInstallInput` (see shape above; `platform: NodeJS.Platform`, `arch: string`, etc.).
- `isTransientDownloadFailure(error: HttpClientError | TimeoutError)`: `_tag === "TimeoutError"` -> true; `error.reason._tag === "DecodeError"` -> true; `response?.status` defined and `>= 500 || === 429 || === 408`; else false. (Note ordering: TimeoutError has no `reason`; TypeScript discriminant).
- `concatChunks(chunks, length)`: allocate `Uint8Array(length)`, copy each chunk at offset sequentially, assumes sum <= length.
- `fetchReleaseAsset(httpClient, url, step, resume, onProgress?)`:
  - state `chunks=[]`, `received=0` outside retry (`Effect.fn` closure), reset only when `!resume` inside `Effect.suspend`;
  - GET `url` with `range: bytes=${received}-` when `received > 0`;
  - `filterOrElse(received > 0 && status === 416, filterStatusOk)`: if held bytes and 416, returns `concatChunks(chunks, received)` without body;
  - timeout overall `PINNED_RUNTIME_DOWNLOAD_STALL_TIMEOUT`;
  - response handling: 206 content-range regex from header `content-range ?? ""`; 206 where `Number(contentRange?.[1]) !== received` -> reset chunks/received and throw `HttpClientError` with `DecodeError` description `"partial content does not resume the bytes already received"`; when contentRange null resets chunks/received; `length = Number(contentRange === null ? headers["content-length"] : contentRange[2])`; `total = Number.isFinite(length) && length > 0 ? length : undefined`; progress download received/total; `attemptStart = received`; stream chunks with per-chunk 1-minute timeout failing `TimeoutError`; each chunk push, received += byteLength, progress; after stream if `resume && contentRange !== null && total !== undefined && received > attemptStart && received < total` -> DecodeError description `"partial content ended before the declared total"`; if `total === undefined && received > 0` -> progress download received/total=received; return concatChunks(chunks, received);
  - retry 3 times exp 2s while `isTransientDownloadFailure`;
  - map error: `PinnedRuntimeInstallError { step: cause._tag === "TimeoutError" ? "${step} (timed out)" : step, httpStatus: isHttpClientError(cause) && cause.reason._tag === "StatusCodeError" ? cause.reason.response.status : undefined, downloadHost: URL.parse(isHttpClientError(cause) ? cause.request.url : url)?.host, cause }`.
- `downloadArchive(input)`:
  - `platformKey = cliArchivePlatformKey(platform, arch)`; undefined -> install error step `selecting a t3 release archive for ${platform}-${arch}`;
  - progress `{stage:"download", received:0, total:undefined}`;
  - `publishedArchive(input, platformKey)` (outside scope :337) -> `{fileName, expected}`;
  - `fetchReleaseAsset(httpClient, cliReleaseAssetUrl(version, fileName, releaseBaseUrl), "downloading the t3 release archive", true, onProgress)`;
  - progress `{stage:"verify"}`;
  - SHA-256 digest of archive (tryPromise error -> install error step `"verifying the t3 release archive"` with cause);
  - hex digest lower != expected -> install error step `"verifying the t3 release archive checksum"`;
  - return archive.
- `installFromArchive(input, stagingDir, archive)` (in line range, omitted from issue declaration list):
  - `archivePath = path.join(stagingDir, "t3-runtime-archive")`; `fs.writeFile(archivePath, archive)` error -> step `"writing the t3 release archive"` cause;
  - progress `{stage:"extract"}`; `extractStep = "extracting the t3 release archive"`;
  - `runner.run({ command: cliArchiveTarCommand(platform, process.env), args: ["-xf", archivePath, "-C", stagingDir, "--strip-components=1"], timeout: 10 minutes })`; run error -> step extractStep cause; result.code !== 0 -> step extractStep with `exitCode: Number(result.code)`, `stdoutLength: result.stdout.length`, `stderrLength: result.stderr.length`;
  - `fs.remove(archivePath, {force:true})` ignored.
- Not included in lines 1–336 but imported/used later: `publishedArchive`, `isPinnedRuntimeInstallError`, `isUnpublishedRelease`, `installPinnedRuntime`, `ensurePinnedRuntimeInstalled`, launcher/prune helpers; do NOT port here.

## Tests (required)

No Rust code/tests written. `pinnedRuntime.test.ts` has 19 cases covering later functions (as listed above); they are NOT DONE for #2305 until scope is extended or tests are re-scoped to part 1 constants/pure helpers. When scope includes `publishedArchive`/`ensurePinnedRuntimeInstalled`, port every case with identical release server mocks (HttpClient), temp FileSystem, ProcessRunner mock tar, TestClock/Deferred/fiber tests, Windows shim casing, PATH launcher lookup, etc.

## Questions / next steps

1. **Scope boundary:** move part-1 split to include `publishedArchive` (:337-359) (and possibly `isUnpublishedRelease` :364) or agree that `downloadArchive` is NOT DONE because it calls unported `publishedArchive`. Also correct declaration list to include `installFromArchive` and remove local variable names.
2. **Test scope:** 19 TS tests cannot run against lines 1–336 alone; confirm whether part 1 should have its own branch tests from constants/errors while full test port waits for later parts, like other split issues.
3. **Rust service seam:** choose injectable Http/FileSystem/Path/Clock/runner context (or trait) for `PinnedRuntimeInstallInput` so release-server and filesystem failure tests can be ported; `reqwest`, `sha2`, `hex`, `ProcessRunner` callable but no `HttpClient`/FS service abstraction exists.
4. **Branch conflict:** `feat/2305-pinned-runtime` already exists in another worktree at old base; this PR uses `docs/2305-pinned-runtime-analysis`. No Rust code written in this docs-only PR.

— Ortres

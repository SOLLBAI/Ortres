# #2044–#2048 preview browser, listeners and worktree setup analysis

Scope: #2044 (X299 `preview/PreviewBrowser.ts`), #2045 (X300 `preview/PreviewBrowserHost.ts`),
#2047 (X323 `process/windowsTcpListeners.ts`), #2048 (X338 `project/WorktreeSetupTracker.ts`).

Branch: `feat/2044-2047-2048-preview-browser`, based on `origin/main` `60bb93274`.

## Dependency check

| Issue | Depends on | State |
| --- | --- | --- |
| #2044 X299 | #1880 X548 `zipArchive.ts` | merged (PR #3368); `rust/crates/ortresd/src/zip_archive.rs` present |
| #2044 X299 | #1944 X794 `HostProcess.ts` | merged (PR #3164); `ortres_shared::host_process::{platform, architecture}` present |
| #2044 X299 | `config.ts` covered by #1021 | **open**; `ServerConfig.baseDir` port is still missing |
| #2045 X300 | #1944 X794 `HostProcess.ts` | merged (PR #3164) |
| #2047 X323 | #1971 X838 `preview.ts` | merged (PR #3255); `ortres_shared::preview::LSOF_LOCAL_HOST_TOKENS` present |
| #2048 X338 | #1951 X800 `assistantCitations.ts` | merged (PR #3338); `ortres_shared::assistant_citations::splits_surrogate_pair` present |

The worktree branch started at `c7ff95224`, which predates #1951. `origin/main` `60bb93274` was
merged into the branch before porting so `splits_surrogate_pair` is available.

## #2044 X299 PreviewBrowser

Target: `rust/crates/ortresd/src/preview/preview_browser/mod.rs`, wired in `main.rs` as
`preview::preview_browser`.

Checklist:

- [x] `VERSION`, `ARCHIVES` (via `chrome_archive`), `chromePlatform`, `PreviewBrowserRelease`,
      `previewBrowserRelease`, `megabytes` — exact pinned version, sizes and SHA-256 hashes.
- [x] `PreviewBrowserInstallError`, `isInstallError`, `PreviewBrowserInstallingError`,
      `PreviewBrowserUnsupportedError` — exact contract tags and messages.
- [x] `PreviewBrowser`, `PreviewBrowserOptions`, `DOWNLOAD_TIMEOUT` (15 minutes),
      `STAGING_STALE_AFTER_MS` (one hour), `wrapFailure`, `InstallState`,
      `makePreviewBrowser` (public `make_preview_browser` plus a private platform/arch/HTTP
      constructor for tests).
- [x] `fs`, `path`, `http`, `serviceScope`, `platform`, `arch`, `release`, `wait`, `installRoot`,
      `executableName`, `gate`: state/progress fields on `PreviewBrowserInner`, a private HTTP
      abstraction (`ReqwestHttp` in production, `FakeHttp` in tests), detached install task, and
      explicit `installed_executable` checks.
- [x] Download: status check, content-length vs pinned size (unless encoded), `wx` file with
      mode 0600, progress counter, oversized rejection while streaming, incremental SHA-256, exact
      final size + hash check, 15-minute timeout, `wrapFailure` network detail.
- [x] Extract: uses `crate::zip_archive::open_zip_archive`, rejects entries outside the top
      directory, `..` segments, absolute entries, wrong unix types, encrypted entries and
      unsupported compression; streams entries to `wx` files; applies unix modes on non-Windows;
      requires `chrome-headless-shell` in the archive.
- [x] Install: staging `.install-*` directory under the install root, download/extract/rename,
      retention of the newest other non-dot version, stale `.install-*` cleanup after one hour,
      removes other older entries.
- [x] Tests: 8 Rust cases matching the 8 expanded `PreviewBrowser.test.ts` cases (two retained
      version cases, hash/short/oversized download retries, three unsafe archive entries).
- [ ] `layer` (TS lines 441–446) **NOT DONE**: it reads `ServerConfig.baseDir` from #1021, which
      is still open. Callers can pass `base_dir` to `make_preview_browser` directly.

HTTP note: `PreviewBrowser` keeps an internal `HttpClient` trait with a `reqwest` implementation.
No new crate was added; tests inject the response stream without touching the network.

## #2045 X300 PreviewBrowserHost

Already implemented by Kilo 3 in open PR #3411
(`rust/crates/ortresd/src/preview/preview_browser_host.rs`). Verified against
`PreviewBrowserHost.ts`: all declarations in scope are present (`SETUP_SUBCOMMAND`,
`NO_SANDBOX_SIGNATURE`, `ROOT_SANDBOX_SIGNATURE`, `sandboxDisabled`, `USERNS_RESTRICTION`,
`APPARMOR_PROFILE_PATH`, `APPARMOR_PROFILE`, `DEBIAN_PACKAGES`, the three error structs,
`PreviewBrowserHostError`, `MISSING_LIBRARY`, `LOADER_ERROR`, `diagnoseLaunchFailure`,
`missingLibraries`, `usernsRestricted`, `sandboxBlocked`) and the PR ports the 4
`PreviewBrowserHost.test.ts` cases plus a branch test. **No additional parts needed here; track
#2045 in PR #3411.**

## #2047 X323 windowsTcpListeners

Target: `rust/crates/ortresd/src/process/windows_tcp_listeners.rs`, wired in `main.rs`.

Checklist:

- [x] `NETSTAT_TIMEOUT` (`"5 seconds"`), `NETSTAT_MAX_OUTPUT_BYTES` (16 MiB).
- [x] `WindowsTcpListener { port, pid }`, `parseWindowsTcpListenerLine`, `parseWindowsTcpListeners`,
      `exitedWithError`, `queryWindowsTcpListeners`.
- [x] `parseWindowsTcpListenerLine` uses JS trimming/whitespace splitting, requires `TCP`
      (case-insensitive), foreign endpoint `:0`, a last colon after the host, hosts from
      `LSOF_LOCAL_HOST_TOKENS` or `"::"`, decimal port `1..=65535`, and an optional positive
      integer pid.
- [x] `parseWindowsTcpListeners` splits on `\r?\n` and keeps order.
- [x] `queryWindowsTcpListeners` runs `-ano -p tcp` and `-ano -p tcpv6` concurrently through the
      existing `ProcessRunner`, propagates runner errors, and returns `None` when either exits
      nonzero.
- [x] Tests: no TS test file exists; 12 branch tests cover line parsing, all branch rejections,
      CRLF/blank lines, `exitedWithError`, and both query outcomes with a fake process spawner.

## #2048 X338 WorktreeSetupTracker

Target: `rust/crates/ortresd/src/project/worktree_setup_tracker.rs`, wired in `main.rs`.

Checklist:

- [x] `WorktreeSetupTracker` (`make`, `layer`, `begin`, `update`, `stage`, `stageStatus`,
      `appendTail`, `finish`, `markUncancellable`, `cancel`, `get`, `stream`).
- [x] `TAIL_LINE_LIMIT` (4), `FINISHED_RETENTION` (30 seconds), `clampText` (UTF-16 code units
      using `splits_surrogate_pair`), `clampDetail` (200), error clamp (1000), `nowIso`,
      `TrackedSetup`, `emptyStage`, contract stage order.
- [x] Contract-shaped serde structs (`WorktreeSetupSnapshot`, `WorktreeSetupStage`,
      `WorktreeSetupStageId`, `WorktreeSetupStageStatus`, `WorktreeSetupPhase`) with camelCase
      JSON fields; generated types do not include the full snapshot.
- [x] Per-thread monotonic sequences kept across finish/failed and reset after retention removes
      the setup; detached 30-second retention task guarded by generation; `markUncancellable`;
      async `cancel` over an interruptible `SetupFiber`; stream emits the current snapshot first
      and drops stale sequences.
- [x] Tests: 6 Rust cases matching the 6 `WorktreeSetupTracker.test.ts` cases (transitions,
      stream order/tail, sequence continuity, cancel, markUncancellable, surrogate-pair clamping).

## Verify

```text
cd rust
cargo fmt --check
cargo clippy --workspace -- -D warnings
cargo test -p ortresd
```

All three pass on the branch.

## Verification notes and open items

- `PreviewBrowser.test.ts` and `WorktreeSetupTracker.test.ts` could not be executed locally
  before porting because this worktree has no `node_modules` (`vite-plus` missing); expected
  values come from the TS tests and contracts.
- #2044 `layer` stays open until #1021 provides `ServerConfig.baseDir`.
- #2045 remains owned by PR #3411.

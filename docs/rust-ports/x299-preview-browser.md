# X299 (#2044): PreviewBrowser

Source: `apps/server/src/preview/PreviewBrowser.ts` lines 1-447.
Target: `rust/crates/ortresd/src/preview/preview_browser/mod.rs`; wire into the
`mod preview { ... }` block in `rust/crates/ortresd/src/main.rs`.

## Dependency check

- `#1880` (X548, `zipArchive.ts`) closed/merged as PR #3368.
  `rust/crates/ortresd/src/zip_archive.rs` exposes
  `open_zip_archive<E>(archive_path, make_error) -> Result<zip::ZipArchive<File>, E>`
  with exact error details. `zip` 2 is already an `ortresd` dependency.
- `#1944` (X794, `HostProcess.ts`) closed/merged as PR #3164.
  `rust/crates/ortres-shared/src/host_process.rs` exposes `platform() -> &'static str`
  and `architecture() -> &'static str`.
- `#1021` (`config.ts` / `ServerConfig.baseDir`) is still open and no `ServerConfig`
  module exists in `ortresd`. `makePreviewBrowser` only needs `base_dir` as an option,
  so the core implementation is portable now; the final `layer` equivalent (lines
  441-446) is **blocked** until the config port supplies `baseDir`. Record that in the
  issue report as NOT DONE for `layer` only, unless config lands first.

## Constants and exact strings

Copy byte-for-byte from the TS:

- `VERSION = "158.0.8127.88"`
- `ARCHIVES` (6 entries, exact `bytes` and `sha256`):
  `linux64`, `linux-arm64`, `mac-arm64`, `mac-x64`, `win32`, `win64` (lines 29-54).
- `DOWNLOAD_TIMEOUT = 15 minutes`; `STAGING_STALE_AFTER_MS = 3_600_000`.
- Default `wait = 45 seconds`.
- `chromePlatform(platform, arch)` mapping (lines 56-68):
  - linux x64 -> `linux64`, linux arm64 -> `linux-arm64`, else none.
  - darwin arm64 -> `mac-arm64`, darwin x64 -> `mac-x64`, else none.
  - win32 ia32 -> `win32`; win32 x64 or arm64 -> `win64`; else none.
- `previewBrowserRelease`: URL template
  `https://storage.googleapis.com/chrome-for-testing-public/{VERSION}/{chrome}/chrome-headless-shell-{chrome}.zip`.
- `megabytes(bytes) = round(bytes / 1_000_000)` (JS Math.round semantics: half up).
- Error messages:
  - `PreviewBrowserInstallError`: `T3 could not install its headless browser: {detail} Try again.`
  - `PreviewBrowserInstallingError`: `T3 is installing its headless browser ({progress}). Try again in a minute.`
    where progress is `unpacking` or `{mb(downloadedBytes)} of {mb(totalBytes)} MB downloaded`.
  - `PreviewBrowserUnsupportedError`: `T3's headless browser is not available on {platform}-{arch}: Chrome for Testing has no headless shell for it.`
- Install error details:
  - `The download size did not match the pinned release.`
  - `The download was larger than the pinned release.`
  - `The download failed its size or SHA-256 check. Nothing was installed.`
  - `The archive contains an unexpected or unsafe entry.`
  - `The archive does not contain chrome-headless-shell.`
  - wrapper details: `The download from storage.googleapis.com failed. Check this machine's network access.`,
    `Could not unpack the browser. Check free disk space in T3's home directory.`,
    `Could not save the browser in T3's home directory.`, and `The install stopped.`

## Service/state design

`PreviewBrowserOptions { base_dir: PathBuf, release: ReleaseChoice, wait: Duration }`
with `ReleaseChoice = Auto | Unsupported | Pinned(PreviewBrowserRelease)` to preserve
`release?: T | null` (undefined = auto, null = unsupported). Default wait 45s.

`make_preview_browser(options)` returns a cloneable `PreviewBrowser`:

- `platform` and `arch`: pass in explicitly (or read from `host_process::platform()`)
  so tests for win32/linux behavior do not depend on the host.
- `installRoot = baseDir/tools/chrome-headless-shell/{release.platform or platform-arch}`.
- `executableName = "chrome-headless-shell.exe"` on win32 else `"chrome-headless-shell"`.
- `state: Arc<tokio::sync::Mutex<InstallState>>`:
  - `Idle`
  - `Installing { done: watch/oneshot shared result }`
  - `Installed { executable: PathBuf }`
  - `Failed { error: PreviewBrowserInstallError }`
- `gate: Arc<tokio::sync::Semaphore>` with 1 permit (Effect `Semaphore.make(1)`).
- `progress: Arc<Mutex<Progress { downloaded_bytes: u64, unpacking: bool }>>` shared
  with the detached install task.
- Detached install task: `tokio::spawn` (service-scoped in TS); callers wait on a
  shared result (`tokio::sync::watch` or `Shared` future) with `tokio::time::timeout(wait)`.
  On timeout return `PreviewBrowserInstallingError` with exact progress snapshot;
  install keeps running. On error observed while awaiting, clear failed state only if
  it is still the same error instance (`clearFailure`).
- `join(release)` under gate permit:
  - installing -> return current installing handle.
  - failed -> reset to idle and return the failed state once.
  - stat installed executable (file; on unix mode & 0o111 != 0; stat errors -> none);
    if found -> `Installed`.
  - otherwise reset progress, create Deferred-like cell, set `Installing`, spawn install
    task. Task completion updates state under the gate permit then resolves the cell.
- `installed()` is lazy: on each call, if release is null -> `Ok(None)`, else stat the
  versioned path and return `Some`/`None` (never triggers installation).
- `executable()`: if release null -> `UnsupportedError`; join; Installed -> path;
  Failed -> returned error; Installing -> await result with timeout, on timeout map to
  `InstallingError`; on error from await call `clearFailure`.

## Download and extract details

Download (`197-243`):

- GET release URL; fail on non-2xx.
- `content-length`: if present and content-encoding is absent or `identity`, parse
  number and reject if `!= release.bytes` with the size-mismatch detail.
- Stream chunks to file with create-new (`wx`) and mode `0o600`; increment
  `progress.downloadedBytes`; if exceeding `release.bytes`, fail with "larger" detail;
  update SHA-256 incrementally.
- After stream: require exact byte count and lowercase hex digest == `release.sha256`,
  else fail with "size or SHA-256" detail.
- Apply 15-minute timeout; map failures through `wrapFailure(download detail)` but keep
  an existing `PreviewBrowserInstallError` unchanged.

Extract (`245-304`):

- Open via `open_zip_archive(archive_path, |detail, cause| PreviewBrowserInstallError { detail, cause })`.
- `root = format!("chrome-headless-shell-{}/", release.platform)`.
- Create destination directory. For each entry:
  - `unixMode = externalFileAttributes >>> 16`; `unixType = unixMode & 0o170000`.
  - `isDirectory = fileName.endsWith("/")`.
  - relative only if `fileName.startsWith(root)`; otherwise reject unsafe.
  - `target = resolve(destination, relative)`; reject if relative empty/target null,
    non-root target does not start with `destination + path.sep`, or any `/` segment
    is `..`.
  - reject `unixType` not `0`, dir `0o040000`, file `0o100000`; reject encrypted
    (`generalPurposeBitFlag & 1 != 0`); reject compression method not `0` or `8`.
  - reject with "unexpected or unsafe entry" detail.
  - directories: create recursive. Files: create parent dirs, stream entry to new file
    (`wx`), map stream errors through `Could not unpack the browser.`; on non-win32
    chmod `unixMode & 0o777`; mark found when relative == executableName.
- If no executable entry found -> "does not contain chrome-headless-shell" detail.
- Wrap errors with unpack detail.

Install (`306-354`):

- Create install root; create staging temp dir inside install root with `.install-`
  prefix (same filesystem); download to `staging/download.zip`; set
  `progress.unpacking = true`; extract to `staging/browser`; remove existing
  `install_root/{version}`; rename unpacked -> destination.
- Cleanup entries in install root after rename:
  - keep `release.version`; keep newest other non-dot entry by descending numeric
    localeCompare (`0.10.0` > `0.9.0`); keep dot dirs unless stale `.install-*`.
  - remove everything else recursively; `.install-*` only removed when mtime is null
    (treat as now) or older than one hour; stat failures/cleanup failures log warning
    `Could not remove an old preview browser.` and continue.
- Return `install_root/{version}/{executableName}`; map install error detail.

## Tests to port (`PreviewBrowser.test.ts`, 8 cases)

The test file has `it.effect.each` cases; count expanded cases:

1. retains another version when installing `0.8.0`.
2. retains another version when installing `1.2.3`.
   (Both: keep newer other version by numeric compare, remove stale `.install-*`
   older than 1h, keep recent `.install-other`, preserve modes 0755/0644, one request,
   second `executable` cached, `installed` Some, file contents `strings`.)
3. rejects a hash mismatch, installs nothing, retries (requests == 2).
4. rejects a short download, installs nothing, retries.
5. rejects an oversized download, installs nothing, retries.
6. rejects a parent-directory entry (`ROOT + "../escape"`).
7. rejects an absolute entry (`"/escape"`).
8. rejects an entry outside the top directory (`"escape"`).

Harnesses need injectable HTTP (trait returning status/headers/byte stream), explicit
platform/arch (`linux` for fixture modes, win32 for executable suffix), and the zip
fixture builder from the TS test (raw ZIP bytes or `zip` crate writer with unix
external attrs). Keep exact error class/message regex expectations.

## Blockers / questions

- `layer` (441-446) depends on the still-missing `ServerConfig`; expose
  `make_preview_browser` with `base_dir` first and wire `layer` once config exists.
- Choose the HTTP abstraction: `reqwest` is already an `ortresd` dependency and can
  stream; add a small internal trait around request execution so tests never touch the
  network.
- Check `reqwest::Client` TLS roots: release workflow uses `rustls-tls-manual-roots`
  in other crate manifests; align with existing `reqwest` configuration.

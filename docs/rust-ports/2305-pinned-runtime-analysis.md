# 2305 X48 pinnedRuntime 1-336 analysis (refs #2305)

## Status
- #1768 X54 serviceProtocol CLOSED READY (isExactServiceVersion, parseServiceState, SERVICE_STATE_FILE)
- #2244 X325 processRunner 1-409 CLOSED READY (ProcessRunner)
- #1944 X794 HostProcess CLOSED READY
- #1953 X803 cliRelease CLOSED READY (CLI_RELEASE_CHECKSUMS_FILE, cliArchiveFileName, cliArchivePlatformKey, cliArchiveTarCommand, cliReleaseAssetUrl, CliArchivePlatformKey, parseChecksums)

All READY unblocked after checking #1768 now CLOSED.

## Declarations in scope 1-336
- PINNED_RUNTIME_DIR runtime
- PINNED_RUNTIME_INSTALL_TIMEOUT Duration.minutes 10 = 600 secs
- PINNED_RUNTIME_DOWNLOAD_STALL_TIMEOUT Duration.minutes 1 = 60 secs
- PINNED_RUNTIME_ARCHIVE_FILE t3-runtime-archive
- Separate layers share one install lock across this process.
- pinnedRuntimeInstallLock Semaphore.makeUnsafe 1
- PinnedRuntimePaths versionDir entryPath sentinelPath
- pinnedRuntimeCommand paths => {command paths.entryPath args []}
- pinnedRuntimeVersionsDir path Path baseDir string => string path.join baseDir PINNED_RUNTIME_DIR versions
- pinnedRuntimePaths path Path baseDir string version string platform NodeJS.Platform => PinnedRuntimePaths versionDir path.join versionsDir version entryPath path.join versionDir platform === win32 ? t3.exe : t3 sentinelPath path.join versionDir .install-complete
- PinnedRuntimeInstallError TaggedError PinnedRuntimeInstallError step String exitCode optional Number stdoutLength optional Number stderrLength optional Number httpStatus optional Number downloadHost optional String cause optional Defect message exitCode === undefined ? Pinned runtime install failed while ${step}. : Pinned runtime install failed while ${step} (exit code ${exitCode}).
- PinnedRuntimePreflightBlockedError TaggedError version String reason String message reason
- PinnedRuntimeProgress stage download received number total number|undefined | stage verify | extract | validate | cached
- Comment Tar writes executable before native packages; only validated install gets sentinel.
- PinnedRuntimeInstallInput baseDir string version string fs FileSystem path Path runner ProcessRunner Service validate (paths) => Effect void InstallError | PreflightBlockedError platform NodeJS.Platform arch string httpClient HttpClient releaseBaseUrl? string requirePublishedRelease? bool onProgress? (progress) => void
- GitHub release downloads intermittently answer 5xx during incidents; a retry usually lands.
- DOWNLOAD_RETRY times 3 schedule Schedule.exponential 2 seconds
- isTransientDownloadFailure error HttpClientError | TimeoutError => bool A slow link stalls past bound and then recovers; the retry resumes from bytes held. TimeoutError true, DecodeError true (Body bytes are read raw, so DecodeError is body that failed after host answered), status >=500 || 429 || 408
- CONTENT_RANGE regex /^bytes (\d+)-\d+\/(\d+|\*)$/
- concatChunks chunks ReadonlyArray Uint8Array length number => Uint8Array bytes new Uint8Array length offset 0 for chunk of chunks bytes.set chunk offset offset += chunk.byteLength return bytes
- fetchReleaseAsset Effect.fn cloud.pinned_runtime.fetch_release_asset httpClient HttpClient url string step string resume bool onProgress? => Effect Uint8Array: Bytes from earlier attempts outlive retry so stalled download resumes with Range, chunks Array Uint8Array received 0 Bound stalls while holding install lock but allow transfers that keep receiving bytes to finish regardless of total duration, suspend if !resume chunks = [] received = 0 return httpClient.execute received>0 ? get url setHeader range bytes=${received}- : get url, filterOrElse response received>0 && status 416 else filterStatusOk, timeout DOWNLOAD_STALL_TIMEOUT, flatMap response if status 416 return concatChunks chunks received, contentRange response status 206 ? CONTENT_RANGE exec headers content-range ?? "" : null, if status 206 && Number(contentRange?.[1]) !== received chunks=[] received=0 return HttpClientError DecodeError request response description partial content does not resume bytes already received, if contentRange null chunks=[] received=0, length Number contentRange null ? headers content-length : contentRange[2], total isFinite length && length>0 ? length : undefined, onProgress download received total, attemptStart received, stream pipe timeoutOrElse duration DOWNLOAD_STALL_TIMEOUT orElse Stream.fail TimeoutError, runForEach chunk push chunk received+=byteLength onProgress download received total, A server may end 206 before declared total retry asks for rest: if resume && contentRange !== null && total !== undefined && received>attemptStart && received<total return HttpClientError DecodeError description partial content ended before declared total, if total undefined && received>0 onProgress download received total received, return concatChunks chunks received, retry times schedule while isTransientDownloadFailure, mapError cause => PinnedRuntimeInstallError step cause._tag TimeoutError ? `${step} (timed out)` : step httpStatus isHttpClientError && reason _tag StatusCodeError ? response.status : undefined downloadHost URL.parse isHttpClientError ? request.url : url ?.host cause
- downloadArchive Effect.fn cloud.pinned_runtime.download_archive input PinnedRuntimeInstallInput: platformKey cliArchivePlatformKey platform arch if undefined return PinnedRuntimeInstallError step selecting a t3 release archive for ${platform}-${arch}, httpClient input.httpClient onProgress download received 0 total undefined, {fileName expected} yield* publishedArchive input platformKey, archive yield* fetchReleaseAsset httpClient cliReleaseAssetUrl version fileName releaseBaseUrl downloading the t3 release archive true onProgress, onProgress verify, digest tryPromise crypto.subtle.digest SHA-256 archive catch cause PinnedRuntimeInstallError step verifying the t3 release archive cause, if Hex.encode digest !== expected return PinnedRuntimeInstallError step verifying the t3 release archive checksum, return archive
- installFromArchive Effect.fn cloud.pinned_runtime.install_archive input stagingDir string archive Uint8Array: fs path archivePath path.join stagingDir PINNED_RUNTIME_ARCHIVE_FILE writeFile archivePath archive pipe mapError cause PinnedRuntimeInstallError step writing the t3 release archive cause, onProgress extract, extractStep extracting the t3 release archive Strip archive's stem directory so executable lands at <versionDir>/t3, runner.run command cliArchiveTarCommand platform process.env args [-xf archivePath -C stagingDir --strip-components=1] timeout PINNED_RUNTIME_INSTALL_TIMEOUT pipe mapError cause PinnedRuntimeInstallError step extractStep cause filterOrFail result code===0 result => PinnedRuntimeInstallError step extractStep exitCode Number code stdoutLength result.stdout.length stderrLength result.stderr.length, remove archivePath force true ignore
- publishedArchive Effect.fn cloud.pinned_runtime.published_archive input platformKey CliArchivePlatformKey (remaining beyond 336 lines, not in scope for part 1 but noted)

## Tests
pinnedRuntime.test.ts: port every case – tests for version dir, paths, command, errors, isTransientDownloadFailure, concatChunks etc.

## Rust plan
- File rust/crates/ortresd/src/cloud/pinned_runtime/mod.rs holds shared types and mod lines for other parts – use what part 1 defines; do not redefine
- Types: PinnedRuntimePaths, PinnedRuntimeInstallError with message formatting exitCode handling, PinnedRuntimePreflightBlockedError, PinnedRuntimeProgress enum Download {received total Option} Verify Extract Validate Cached, PinnedRuntimeInstallInput, constants PINNED_RUNTIME_DIR runtime, INSTALL_TIMEOUT 10 minutes 600 secs, DOWNLOAD_STALL 1 minute 60 secs, ARCHIVE_FILE t3-runtime-archive, DOWNLOAD_RETRY times 3 schedule 2 seconds exponential, CONTENT_RANGE regex ^bytes (\d+)-\d+/(\d+|\*)$, concatChunks, isTransientDownloadFailure status Option u16 is_timeout bool is_decode_error bool => true if timeout or decode error or status >=500 or 429 or 408, FetchReleaseAssetState chunks received etc
- Functions: pinned_runtime_versions_dir base_dir => PathBuf join runtime versions, pinned_runtime_paths base_dir version platform => PinnedRuntimePaths versionDir entryPath t3.exe vs t3 sentinelPath .install-complete, pinned_runtime_command paths => (command entryPath args empty), pinned_runtime_install_error message formatting, etc
- Verification: cargo fmt --check, cargo clippy --workspace -- -D warnings, cargo test -p ortresd

## Files
- rust/crates/ortresd/src/cloud/pinned_runtime/mod.rs and mod line in lib.rs/main.rs
- Only allowed files

## Self-check for READY
- All declarations in scope 1-336 ported or NOT DONE listed with reason
- Strings exact: runtime, t3-runtime-archive, Pinned runtime install failed while ${step}. etc exact from TS

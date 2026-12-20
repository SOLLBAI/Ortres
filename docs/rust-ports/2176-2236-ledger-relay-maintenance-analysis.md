# X721, X841, X189, X271, X276 port analysis

Issues: #2176 (X721 OpenCodeServerLedger), #2186 (X841 relayClient 1–453), #2233 (X189 ProjectionMaintenance), #2235 (X271 os-jank), #2236 (X276 AuthConnectDevices).

## Dependency status

| Issue | Depends on | Status | Result |
|---|---|---|---|
| #2176 | #1944, #2110 | Done/merged | Ready |
| #2186 | #1944, #2110 | Done/merged | Ready (part 1 only) |
| #2233 | #2116, #2184, #2185 | Done/merged | Ready |
| #2235 | #1944, #2120, #2188, #2189, #2190, #2191 | #1944/#2120/#2190 done; **#2188/#2189/#2191 open (In review)**; `shell/mod.rs` only declares `resolve_command_path` | **BLOCKED — docs only** |
| #2236 | #1820, #2116, #2184, #2185 | Done/merged | Ready |

## Port status on branch `feat/2176-2186-2233-2235-2236-opencode-relay`

### #2176 X721 OpenCodeServerLedger — ported (draft complete for pure + ledger methods)

File: `rust/crates/ortres-provider/src/provider_opencode/server_open_code_server_ledger.rs` (+ mod line in `lib.rs`).
- Types/JSON: `ProcessIdentity`, `OpenCodeServerEntry`, `OpenCodeServerEntryJson`, `decodeEntry`, `encodeEntry`.
- Constants: `ENTRY_DIRECTORY`, `ENTRY_FILE` matcher, `STOP_POLL_INTERVAL`, `STOP_POLL_ATTEMPTS`, `DARWIN_PS_LINE` parser.
- Helpers: `parseDarwinPs`, `runsServe`, `signalGroup` (uses `claude_process::signal_process_group`), `groupExists` (shell `kill -0`).
- Service: `make`, `track` (returns `TrackHandle` with `forget`), `reapOrphans`, `stopOrphan`, `reapEntry`, `layer`, `layerTest`.
- Tests: 4 pure tests (entry JSON modern/legacy/invalid, Darwin ps parsing, `runsServe`, entry file matcher).
- NOT DONE: porting the live TS tests that spawn real process groups (8 `describe.each` cases plus 2 startup tests). They need POSIX `/bin/sh` group spawning; the pure/ledger logic is covered by unit tests. `track` warning logs and `groupExists` EPERM/ESRCH distinction rely on shell stderr wording.

### #2186 X841 relayClient lines 1–453 — draft part 1

File: `rust/crates/ortres-shared/src/relay_client/mod.rs` (+ mod line in `lib.rs`).
- Constants: `CLOUDFLARED_VERSION`, `CLOUDFLARED_MIN_VERSION`, `CLOUDFLARED_PATH_ENV_NAME`, `CLOUDFLARED_DOWNLOAD_TIMEOUT`, `INSTALL_LOCK_RETRY_*`, `INSTALL_LOCK_LEGACY_STALE_MS`, `VERSION_PROBE_TIMEOUT`, `INSTALL_VALIDATION_TIMEOUT`, `ACTIVATE_RETRY_*`, `VERSION_PATTERN`.
- Types: `RelayClientExecutableSource`, `RelayClientStatus`, `AvailableRelayClient`, `RelayClientLockRemoveError`, `RelayClientInstallError` + reason, `isRelayClientInstallError`, `CloudflaredCommandError`, `CloudflaredReleaseAsset`/archive, `CLOUDFLARED_RELEASE_ASSETS`, `CloudflaredConfig`, `CloudflaredRelayClientOptions`, `RelayClientShape`.
- Helpers: `trimmedString`, `isPinnedManagedRelayClient`, `executableFileName`, `resolveReleaseAsset`, `parseVersion`/`compareCloudflaredVersions`, `parseCloudflaredVersionOutput`, `parseLockOwnerPid`, `processIsAlive`, `isLockContention`, `wrapInstallFailure`.
- `RelayClient`: `resolve` (override/managed/older managed/PATH) and `pruneManagedVersions`.
- Tests: 5 tests (version parse/order, release asset/executable/pinned, lock pid/contention, trimmed string, missing resolve).
- NOT DONE: `install`, `installWithProgress`, `downloadAsset`, `runCommand`, `acquireInstallLock`, `releaseOwnedLock`, `installUnlocked`, `removeEmptyLock`, `renameWhenUnlocked`, version probe cache, `layerCloudflared` (lines 454–721, part 2). `installSemaphore`, HTTP digest flow and Node platform-error mapping need the rest of the file. `processIsAlive` on Windows assumes alive (needs platform helper). Overview comments in TS tests (9 cases incl. install lock/cancellation/checksum/PATH) not yet ported in full; pure version-selection cases are partly represented.

### #2233 X189 ProjectionMaintenance — ported

File: `rust/crates/ortres-orchestration/src/projection_maintenance.rs` (+ mod line in `lib.rs`).
- `ProjectionMaintenanceError`, `ProjectionMaintenanceV2Shape`, `ProjectionMaintenanceV2`, `RETAINED_EVENT_HISTORY` (`RETAINED_EVENT_HISTORY_MS`), `PAGE_SIZE`, `REFERENCE_SCAN_WINDOW`, `MetadataRow`, `layer`, `pruneEventStore` (writeMetadata, readPromptReferences, pruneEvents, pruneImportedLegacyHistory).
- Uses `ortres-store::shell_snapshot::ORCHESTRATION_V2_PROJECTION_SCHEMA_VERSION`.
- Tests: 4 in-memory SQLite tests covering mark pass, retained-day prune with anchor protection, borrowed head anchor, row appended during pass, imported legacy history.
- QUESTIONS: `EVENT_LOG_PRUNE_MARK` / `EVENT_LOG_PRUNED_THROUGH` were not exported by the Rust `OrchestrationEventStore` port (#1102); constants defined here with the TS string values. The async `Effect` transaction/yield boundaries are represented by `between_pages: &mut dyn FnMut()`.

### #2235 X271 os-jank — BLOCKED (docs only)

Dependencies #2188, #2189, #2191 are still open (In review) and `rust/crates/ortres-shared/src/shell/mod.rs` only declares `resolve_command_path`. The functions os-jank imports (`listLoginShellCandidates`, `readEnvironmentFromLoginShell`, `readPathFromLaunchctl`, `mergePathEntries`, `mergePathValues`, `resolveWindowsEnvironment`, `setWindowsPath`, `buildEnvironmentCaptureCommand`, `extractEnvironmentValues`) are not exported from the Rust module. Re-run once shell parts 2/3/5 close.

### #2236 X276 AuthConnectDevices — ported

File: `rust/crates/ortres-store/src/auth_connect_devices.rs` (+ mod line in `lib.rs`).
- `AuthConnectDeviceRecord`, `TrustInput`, `ThumbprintInput`, `RemoveAllExceptInput`, `AuthConnectDeviceRepository` (`trust`, `isTrusted`, `list`, `remove`, `removeAllExcept`), `sqlError`, `make`, `layer`.
- 5 SQLite tests cover insert/refresh COALESCE, ordering, remove, removeAllExcept, error mapping.
- QUESTIONS: `AuthClientMetadata` is not present in `rust/crates/ortres-types`; `client` is stored as `Option<serde_json::Value>` preserving the JSON column shape without redefining the contract type.

## Verification

```
cd rust
cargo fmt --check
cargo clippy -p ortres-shared -p ortres-provider -p ortres-store -p ortres-orchestration --all-targets -- -D warnings
cargo test -p ortres-store auth_connect_devices
cargo test -p ortres-provider server_open_code_server_ledger
cargo test -p ortres-orchestration projection_maintenance
cargo test -p ortres-shared relay_client
```

All 18 tests pass; clippy/fmt clean on the touched crates. Full-workspace clippy is not run per AGENTS.md.

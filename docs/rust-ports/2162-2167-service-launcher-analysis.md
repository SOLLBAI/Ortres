# Service launcher and usage transcript reader port analysis (X480–X483, X519)

Issues: #2162 (X480), #2163 (X481), #2164 (X482), #2165 (X483), #2167 (X519).
Source: `apps/server/src/serviceLauncher.ts` (1670 lines), `apps/server/src/usage/usageTranscriptReader.ts` (481 lines).

## Dependency status

| Dependency | Status |
|---|---|
| #1768 X360 serviceProtocol | Done, merged |
| #1769 X361 noCopyOnWrite | Done, merged |
| #2066 X407 serviceLauncher 1–303 | Done, merged (PR #3370); code in `rust/crates/ortresd/src/service_launcher/mod.rs` |
| #1770 X428 serviceSelectionLock | Done, merged (`cloud/service_selection_lock.rs`) |
| #1771 X429 userManagerOom | Done, merged (`cloud/user_manager_oom.rs`) |
| #1829 X518 agentSessionJson | Done, merged |
| #2067 X518 usageTranscriptReader 1–304 | **Open / Backlog — not merged** |

X480–X483 are ready to port. **X519 (#2167) is blocked by #2067**: `readTranscriptRecords` (lines 305–481) uses `TranscriptParsePosition`, `GUARD_LENGTH`, `guardMatches` and `fnv1a` from lines 1–304, and its streaming parser uses `createTranscriptJsonReader` from #1829. No Rust `usage` module exists yet (`rust/crates/ortresd/src/usage/` is absent).

## Gaps in the part-1 port (#2066)

Lines 1–303 contain declarations that #2066 did not port but X480–X483 call:

- `readSystemdUnitDirectory`, `serviceUnitFromEnvironment`, `SERVICE_UNIT_PROGRAMS`, `repointServiceUnit`
- `SERVICE_LOG_MAX_BYTES`, `SERVICE_LOG_CHECK_INTERVAL_MS`, `boundServiceLog`
- `serviceTaskName` and `serviceLauncherLockPath` are inside the X481 range (lines 807–810), not part 1.

These need a small follow-up task on `service_launcher/mod.rs` before `Launcher` and `main` can compile.

## Why the line splits cannot be one-file-per-part for the Launcher

The issue ranges cut through single methods:

- X481 ends at line 1073 inside `#serviceStartDiskSpaceBlocker`; X482 starts at line 1074 (`resolvedDatabasePath`).
- X482 ends at line 1536 inside `#reclaimStateDir`; X483 starts at line 1537 (`owned`).
- The `Launcher` class spans lines 903–1578 and is one state machine.

The file split works for the standalone helpers, but a Rust `Launcher` needs one coherent implementation (the draft keeps the four issue files and documents which methods are not ported yet instead of splitting a method).

## Rust blockers beyond issue dependencies

1. **Child-process IPC.** The launcher spawns `t3 serve` with Node's `child_process` IPC channel and exchanges `ServiceLauncherParentMessage` / `ServiceLauncherChildMessage` (`sendMessage`, `message` events, `stop` over IPC on Windows). `std::process`/`tokio::process` has no equivalent. `Launcher.#startChild`, `#handleMessage`, `#handleUpdateRequest`, `#beginTrial`, `#handlePrepared`, `#handleExit`, `#terminate` and `main` cannot be ported faithfully until the launcher↔runtime IPC transport is designed (Node-compatible IPC or a pipe+JSON-lines protocol shared with `ortresd`).
2. **Free disk space probe.** `filesystemBackupSpaceProbe.readFreeBytes` uses `fs.statfs` (`bavail * bsize`). No allowed crate in `ortresd` exposes `statvfs`/`GetDiskFreeSpaceEx` (rustix has only the `process` feature; no libc/unsafe). The draft makes `BackupSpaceProbe.read_free_bytes` required and returns a clear error when absent; a platform helper in `ortres-shared`/`ortres-fs` is the prerequisite.
3. **macOS clone check.** `backupCanClone` uses `statfs` filesystem type on Darwin. The draft implements the Linux `cp --reflink=always` probe and conservatively returns false on Darwin (falls back to full copy).
4. **`stateDirOwned` liveness probe.** `process.kill(pid, 0)` needs a platform helper (no unsafe/libc in `ortresd`). Not ported.
5. **`node:util` `parseEnv`.** The draft ports the dotenv cases covered by `serviceLauncher.test.ts` (`export`, comments, quotes, multiline, escapes, unquoted trailing comments); exotic Node parser cases should be checked against the JS implementation before cutover.
6. **Windows console/schtasks behavior** (`process.stdin` close watch, `/End` task on failure, `serviceUnitFromEnvironment`) belongs to `main`/part 1 follow-up and is not ported.

## Draft Rust in this change

`rust/crates/ortresd/src/service_launcher/`:

- `service_log_path.rs` (X480): `service_log_path`, `database_backup_dir`, `database_backup_file`, `path_exists`, `read_service_environment` (+ `parse_env`), `sync_file`, `sync_directory`, `run_cp`, `copy_database_file`, `stat_database_files`, `backup_can_clone` (Linux), `database_backup_blocker` (with injected `BackupSpaceProbe`), `copy_without_opening`, `start_online_database_backup` (rusqlite WAL snapshot), `backup_database_once`.
- `restore_marker_path.rs` (X481): `restore_marker_path`, `database_restore_pending`, `mark_database_restore_pending`, `restore_target`, `restore_database_backup`, `discard_database_backup`, `read_service_state`, `adopt_legacy_service_state`, `encode_service_state_pretty`, `write_service_state`, `replace_file_durably`, `runtime_exists`, `terminal_update`, `service_task_name`, `service_launcher_lock_path`, `serving_lock_path`, `try_acquire_sqlite_lock`, `service_launcher_is_running`, `service_launcher_is_serving`, `wait_for_service_launcher_exit`, `service_state_path`.
- `resolved_database_path.rs` (X482): `resolved_database_path`, `free_bytes`, `service_start_disk_space_blocker`.
- `owned.rs` (X483): `LauncherOptions`, `required_base_dir` (`main` base-dir validation).

Not ported yet (see blockers above): `send_message`, `wait_for_exit`, `terminate_child`, `state_dir_owned`, `Launcher` class and methods, `main`, `SERVICE_UNIT_PROGRAMS`/`repoint_service_unit`/`service_unit_from_environment`/`bound_service_log`.

## Checklist

### #2162 X480 serviceLauncher 304–620

- [x] `service_log_path`
- [x] `database_backup_dir`, `database_backup_file`, `path_exists`
- [x] `read_service_environment` + `parse_env`
- [x] `sync_file`, `sync_directory`, `run_cp`, `copy_database_file`
- [x] `stat_database_files`, `backup_can_clone` (Linux; Darwin statfs pending)
- [x] `database_backup_blocker` (injected probe; default free-space probe pending platform helper)
- [x] `copy_without_opening`, `start_online_database_backup`, `backup_database_once`
- [x] Tests: env cases, backup round trip/skip existing/abort, blocker thresholds, online backup start
- [ ] Default `filesystemBackupSpaceProbe.readFreeBytes` (needs platform helper)
- [ ] Darwin `backup_can_clone` filesystem-type/dev check

### #2163 X481 serviceLauncher 621–1073

- [x] `restore_marker_path`, `database_restore_pending`, `mark_database_restore_pending`
- [x] `restore_target`, `restore_database_backup`, `discard_database_backup`
- [x] `read_service_state`, `adopt_legacy_service_state`, `write_service_state`, `replace_file_durably`
- [x] `runtime_exists`, `terminal_update`
- [x] `service_task_name`, `service_launcher_lock_path`, `serving_lock_path`, `try_acquire_sqlite_lock`, `service_launcher_is_running`, `service_launcher_is_serving`, `wait_for_service_launcher_exit`
- [ ] `send_message`, `wait_for_exit`, `terminate_child` (child IPC transport decision)
- [ ] `state_dir_owned` (process liveness helper)
- [ ] `Launcher` constructor/fields/`run`/lock/serving claim/log/enqueue/fatal/stop/clearTimer/disk deferral (IPC + timers)

### #2164 X482 serviceLauncher 1074–1536

- [x] `resolved_database_path`, `service_start_disk_space_blocker` (pure part; free probe injected)
- [ ] `Launcher.#startTrial`, `#startChild` (spawn with IPC, output pipes, prepared timer)
- [ ] `Launcher.#handleMessage`, `#handleUpdateRequest`, `#beginTrial`, `#handlePrepared`, `#repointServiceUnit`
- [ ] `Launcher.#handlePreparedTimeout`, `#handleExit`, `#idleWhileStateDirOwned`

### #2165 X483 serviceLauncher 1537–1670

- [x] `LauncherOptions`, `required_base_dir`
- [ ] `Launcher.#reclaimStateDir`, `#returnToPrevious`
- [ ] `main` (service manager environment, `service.env`, log bounding, stderr/stdin handling, Windows schtasks `/End`)
- [ ] Missing part-1 declarations (`serviceUnitFromEnvironment`, `repointServiceUnit`, `boundServiceLog`, `SERVICE_UNIT_PROGRAMS`)

### #2167 X519 usageTranscriptReader 305–481 — BLOCKED

- [ ] Wait for #2067 (X518 lines 1–304) to merge
- [ ] `read_chunks` (plain buffered chunks + zstd decompression; zstd crate needs verification against allowed list)
- [ ] `transcript_line_gate` (ASCII byte marker gate)
- [ ] `read_transcript_records` (resume guard, streaming threshold, line streaming with tail records, malformed timestamps, position hash, compressed files cached full parse)
- [ ] Port all 15 cases in `usageTranscriptReader.test.ts` (needs #2067 fixtures/types and `TranscriptUsageFormat` parsing)

## Verification

```
cd rust
cargo fmt --check
cargo clippy -p ortresd --all-targets -- -D warnings
cargo test -p ortresd service_launcher
```

Current draft: 23 service_launcher tests pass, fmt and clippy clean.

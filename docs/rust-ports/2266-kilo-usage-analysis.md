# #2266 X576 — kiloUsage.ts analysis

## Scope

- TS: `packages/provider-acp-registry/src/server/kiloUsage.ts` (276 lines)
- Proposed target: `rust/crates/ortres-provider/src/provider_acp_registry/server_kilo_usage.rs`

## Dependency status

| Dependency | State | Notes |
| --- | --- | --- |
| #1944 X794 `HostProcess.ts` | CLOSED / COMPLETED | `ortres-shared` host process helpers available |
| #2116 X830 `nodeSqliteClient.ts` lines 1–314 | CLOSED / COMPLETED | `rust/crates/ortres-shared/src/node_sqlite_client/mod.rs` on `origin/main` |
| #2184 X831 `nodeSqliteClient.ts` lines 315–640 | CLOSED / COMPLETED | `worker_request.rs` on `origin/main` |
| #2185 X832 `nodeSqliteClient.ts` lines 641–1195 | CLOSED / COMPLETED | `start_failure.rs` on `origin/main` |
| #1129 S25 `server.getUsageSummary` | OPEN (RPC summary issue) | Not required for the `usage.ts` record types: `UsageRecord` / `UsageTokenTotals` / `totalTokens` are already ported in `rust/crates/ortres-provider/src/usage_record.rs` via closed #1210 and #1127. The reader does not depend on the open RPC handler. |
| `pathExpansion.ts` | already ported | `ortres_paths::expand_home_path` in `rust/crates/ortres-paths/src/lib.rs` |

## Existing implementation on `origin/main`

`kiloUsage.ts` is already ported and merged on `origin/main` via PR #3141 (commit `adf17f2d5`, *"feat(rust): port OpenCode, Kilo and Antigravity usage readers and a multi-driver scanSummary"*), consolidated with OpenCode in:

- `rust/crates/ortresd/src/usage_opencode.rs` — file header explicitly names `packages/provider-acp-registry/src/server/kiloUsage.ts` (`parseKiloMessage`, `readKiloUsage`, `kiloUsageReader.scan`).
- `rust/crates/ortresd/src/usage_scan_drivers_tests.rs` — golden fixture test over `rust/fixtures/golden/usage.scanDrivers`, which contains three Kilo scan scenarios.

Creating a second implementation under `rust/crates/ortres-provider/src/provider_acp_registry/server_kilo_usage.rs` would duplicate live code and split behavior across two readers, so this task is docs-only.

## Checklist: declarations in scope → existing Rust

| TS declaration | Existing Rust in `usage_opencode.rs` / related | Status |
| --- | --- | --- |
| `object`, `tokens`, `text` | `object`, `text` (lines 235–249); `token_count` from usage helpers (`usage_record.rs`/`usage_claude`) | ported |
| `FREE_MODEL_PATTERN` | `kilo_free` (lines 259–263, `/[:/_-]free$/i`) | ported |
| `parseKiloMessage` | `parse_message(ScanDriver::Kilo, ...)` (lines 266–368), including reasoning-in-output, free-model zero cost and `kilo:<id>` dedupe key | ported |
| `KiloUsageReadResult` | `ScanRead` (lines 373–379) | ported |
| `isNotFound` | `ErrorKind::NotFound` handling in `read_directory` / `list_databases` | ported |
| `MESSAGE_BATCH_SIZE` | folded into the single ordered SQL query `KILO_QUERY` + `read_kilo_database` (lines 610–649); cold read returns same rows | ported (no 512-row batching loop) |
| `isSymbolicLink` | `is_symbolic_link` (lines 57–59) | ported |
| `entryInfo` | symlink check + `std::fs::metadata` in `list_databases` (lines 452–478) | ported |
| `scanLock` | no global semaphore; `read_scan_usage` / SQLite read-only connections run concurrently without shared mutable state | ported (different synchronization model; `usage_service` calls reader synchronously) |
| `readKiloUsage` | `read_scan_usage(ScanDriver::Kilo, root, since_ms)` (lines 744–811) + `read_kilo_database` | ported |
| `resolveKiloDataDirs` | `scan_data_dirs(ScanDriver::Kilo, ...)` (lines 824–865), `KILO_DATA_DIR`, `XDG_DATA_HOME`, home expansion | ported |
| `KiloUsageReaderEnv` | explicit `EnvLookup` / `home_directory` / `real_path` arguments in `scan_reader_sources` | ported (plain Rust) |
| `kiloUsageReader` | `ScanDriver::Kilo`, `scan_reader_sources` (lines 883–912); partial message `"Some Kilo Code history could not be read."` at line 213 | ported |

## Tests / verification

- `cargo test -p ortresd usage_opencode::tests::scan_readers_match_node` passes on `origin/main` (`1 passed; 0 failed; 1448 filtered out`); the golden `usage.scanDrivers` fixture has three Kilo `scan` entries plus a `kilo_free` helper assertion in `usage_scan_drivers_tests.rs`.
- `packages/provider-acp-registry/src/server/kiloUsage.test.ts` has 2 test cases (`parseKiloMessage` and `kiloUsageReader.scan`). In the existing consolidated port these paths are covered by the golden fixture and `kilo_free` test rather than one-for-one ported TS cases; no direct Rust unit test for `parse_message(ScanDriver::Kilo, ...)` exists in the consolidated module.

## Recommendation

Close #2266 as already implemented by #3141, or open a dedicated follow-up if exact one-for-one porting of the 2 TS test cases into `usage_opencode.rs` is desired.

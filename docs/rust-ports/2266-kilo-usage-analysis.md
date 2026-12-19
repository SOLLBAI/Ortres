# #2266 X576 kiloUsage — dependency analysis and port status

Source: `packages/provider-acp-registry/src/server/kiloUsage.ts` (276 lines).
Issue target: `rust/crates/ortres-provider/src/provider_acp_registry/server_kilo_usage.rs`
(manager note named `rust/crates/ortres-provider-acp-registry/src/kilo_usage.rs`, but that crate does not exist; issue file path followed). Module registered in `rust/crates/ortres-provider/src/lib.rs`.

## Dependency check (origin/main 60bb93274)

| Dep | State | Rust artifact |
| --- | --- | --- |
| #1944 X794 HostProcess | CLOSED | `rust/crates/ortres-shared/src/host_process.rs` (`home_directory`) ✅ |
| #2116 X830 nodeSqliteClient 1-314 | CLOSED | `rust/crates/ortres-shared/src/node_sqlite_client/mod.rs` ✅ |
| #2184 X831 nodeSqliteClient 315-640 | CLOSED | `rust/crates/ortres-shared/src/node_sqlite_client/worker_request.rs` etc. ✅ |
| #2185 X832 nodeSqliteClient 641-1195 | CLOSED | node_sqlite_client modules ✅ |
| usage.ts (#1210/#1129/#1127) | `usage_record.rs` in ortres-provider provides `UsageRecord`, `UsageProviderKind::Kilo`, `UsageSpeed`, `UsageTokenTotals`, `total_tokens`, `token_count`; `ortres-provider` already depends on `rusqlite` (bundled), `serde_json`, `tokio` | ✅ (issue's explicit Depends on list all merged; #1129 remains open as a separate server summary endpoint but its usage record types needed here are present) |
| pathExpansion | `ortres-paths::expand_home_path` exists | ✅ |

Result: READY — Rust implementation written.

Note: `rust/crates/ortresd/src/usage_opencode.rs` already contains an ortresd-level port of the same kilo reader under a different issue; this issue's file is the provider-crate port requested by the issue and does not duplicate build wiring in ortresd.

## Implemented declarations

- Helpers: `object`, `tokens`, `text`, `FREE_MODEL_PATTERN` (`(?:[:/_-]free)$`, case-insensitive), `is_free_model`.
- `parse_kilo_message(source, fallback)`: JSON parse failure -> None; non-object parsed -> empty object; role present and not `"assistant"` -> None; model precedence `modelID` -> `model.id` -> `model.modelID`, missing -> None; timestamp `time.created` if non-null numeric/finite else fallback, invalid -> None; token totals (input, cache.read, cache.write, output + reasoning, reasoning); total 0 -> None; reported cost only if finite and (`> 0` or free model with `0`), else None; provider `kilo`, speed `standard`, dedupe key `kilo:{id}` when id non-empty, fallback id/session precedence over message id/sessionID.
- `KiloUsageReadResult { files: Vec<KiloUsageFile { path, records }>, missing, error }`, `KiloUsageFile`.
- `is_not_found`, `MESSAGE_BATCH_SIZE = 512`, `is_symbolic_link`, `entry_info` (Symlink with no mtime vs stat File/Directory), `scan_lock` mutex (Semaphore(1) equivalent).
- `read_kilo_usage(root, since_ms)`: read directory errors -> NotFound means missing, other error sets error; filters `/^kilo(?:-[a-zA-Z0-9_-]+)?\.db$/`, rejects symlinks/dirs/broken entries with NotFound skipped and other stat errors set error and clear names; sorts `kilo.db` first then locale compare; opens read-only (`READ_ONLY|NO_MUTEX|URI`), `PRAGMA busy_timeout = 100`; checks `message` table (missing -> error); runs exact projection SQL with `time_created >= ? AND json_valid(data) AND json_extract(data,'$.role') = 'assistant' ORDER BY time_created`; batches 512; appends with `timestampMs >= sinceMs` and dedupe set; SQL/open errors set error and continue; returns `{files, missing: !found && !error, error}`.
- `resolve_kilo_data_dirs(environment)`: `KILO_DATA_DIR` comma split + trim + non-empty, else default `$XDG_DATA_HOME` (only if absolute) or `$HOME/.local/share`, joined `kilo`; expand home via `expand_home_path`, resolve absolute, canonicalize with fallback to resolved, dedupe preserving order.
- `KiloUsageReaderEnv` alias, inline scan result shapes mapped to `KiloUsageInstance`, `KiloUsageScanInput`, `KiloUsageSource` (Rust counterpart of inline TS types), `KiloUsageReader` with `kind()` = `"scan"`, `provider()` = `"kilo"`, `scan` (collect unique roots across instances, per-root result: files None when missing && !error, status partial/ok, error message `"Some Kilo Code history could not be read."`), `pub static kilo_usage_reader`.

## Tests

`kiloUsage.test.ts`: TS cases 2, Rust cases 2 (same inputs/expected values):
1. `parseKiloMessage` default message (provider kilo, timestamp, session, model, cost 0 for `-free`, totals input100/cacheRead30/cacheWrite10/output25/reasoning5, dedupe `kilo:message-1`; paid model cost None; role user None).
2. `kiloUsageReader` scan from temp `kilo/kilo.db` with message-1/message-2 assistant and message-3 user: one source root, files len 1, dedupe keys `["kilo:message-1","kilo:message-2"]`, second model `claude-opus-5.5`, cost None.

Verify run:
```
cargo fmt --check
cargo clippy -p ortres-provider --all-targets -- -D warnings
cargo test -p ortres-provider server_kilo_usage   # 2 passed
```

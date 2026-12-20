# #2149 X39 — cloud/RelayClientLedger.ts

Branch: `feat/2149-relay-client-ledger` (single issue).

## Dependency status

| Dependency                                      | State  | Evidence                                                                                                    |
| ----------------------------------------------- | ------ | ----------------------------------------------------------------------------------------------------------- |
| #1944 X794 `packages/shared/src/HostProcess.ts` | Merged | `rust/crates/ortres-shared/src/host_process.rs` (`platform()`); vendored via `ortres_shared::host_process`. |
| #2110 X801 `packages/shared/src/atomicWrite.ts` | Merged | `rust/crates/ortres-shared/src/atomic_write.rs` (`write_file_string_atomically`).                           |

## Checklist

- [x] Read `apps/server/src/cloud/RelayClientLedger.ts` (258 lines) and `RelayClientLedger.test.ts` (112 lines).
- [x] Checked #1944 and #2110 merged in `origin/main`.
- [x] Created `rust/crates/ortresd/src/cloud/relay_client_ledger.rs`.
- [x] Added `#[path = "relay_client_ledger.rs"] pub mod relay_client_ledger;` in `main.rs`'s `mod cloud` block.
- [x] Ported every declaration in the file.
- [x] Ported both TS test scenarios across both observed platforms (`linux`, `darwin`): 2 test bodies x 2 platforms; plus branch tests.
- [x] `cargo test -p ortresd`: 1450 passed, 0 failed, 5 ignored; report bin 11 passed.
- [x] `cargo clippy -p ortresd --all-targets -- -D warnings` clean.
- [x] `rustfmt --edition 2024 --check` clean.

## Declarations (all ported)

- `ProcessIdentity`, `RelayClientEntry`, `RelayClientEntryJson` (String alias), `decodeEntry` (`Option<RelayClientEntry>`, rejects `version != 1`), `encodeEntry` (`Result<String, serde_json::Error>`).
- `RelayClientLedger` — struct with `track(pid) -> Box<dyn FnOnce()>` (records immediately, returned closure removes the entry) and `reap_orphans()`.
- `ENTRY_DIRECTORY = "relay-clients"`, `ENTRY_FILE` regex `^\d+\.json$`, `STOP_POLL_INTERVAL = "50 millis"`, `STOP_POLL_ATTEMPTS = 40`, `ObservedProcess`, `DARWIN_PS_LINE` regex.
- `processExists`, `signal` — public functions; platform implementations use `kill -0`/`kill -<SIG>` on Unix and `tasklist`/`taskkill` on Windows because the workspace denies `unsafe_code`.
- `make(stateDir, ownerPid?)`, `layer(stateDir)`, `layerTest()` — `make` maps the Effect `{track, reapOrphans}` object onto the `RelayClientLedger` struct; `layer` reaps before returning; `layer_test` tracks as a no-op.

## Behaviour notes / adaptations

- Effect services mapped to std: `FileSystem` → `std::fs`, `Path` → `std::path`, `ChildProcessSpawner` → `std::process::Command` (`/bin/ps` with `LC_ALL=C`, `TZ=UTC`, `-ww -o pid=,stat=,lstart=,args=`, 5s timeout), `HostProcess.Platform` → `host_process::platform()`.
- Logging uses `eprintln!` with the TS messages (`Could not record the relay client...`, `Could not forget a stopped relay client`, `Could not clean up a recorded relay client`, `Stopping a relay client left by a previous Ortres server`).
- Tests inject a fake process table/observer via the private `make_with_ops` seam so the two TS live-process scenarios run on Windows too; they assert the same inputs/expected outcomes (orphan stopped, adopted kept, `["<adopted>.json"]`; recycled pid not signalled, entry removed, `[]`).
- TS cases: 2 `it.live` bodies × 2 observed platforms on Linux = 4; Rust covers both bodies on both `linux` and `darwin` (4 combinations) plus 4 branch/unit tests (6 test fns total).

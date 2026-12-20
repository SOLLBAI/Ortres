# Rust port analysis: #2170 #2171 #2176 #2186 #2231 (ACP / relay / MCP)

Base: `origin/main` `60bb93274`. Dependency verification and port status for the five
heavy X-list issues in this batch.

| Issue | Port | TS source | Dependency check | Rust status |
| --- | --- | --- | --- | --- |
| #2170 | X566 | `packages/provider-acp-registry/src/server/authenticationState.ts` | #1893 settings.rs present; #2110 atomic_write.rs present | **READY — implemented** |
| #2171 | X578 | `packages/provider-acp-registry/src/server/learnedModelOptions.ts` | #2110 atomic_write.rs present; provider_options.rs present; contract types missing | **PARTIAL — store implemented; 3 contract-dependent functions NOT DONE** |
| #2176 | X721 | `packages/provider-opencode/src/server/OpenCodeServerLedger.ts` | #1944/#2110 present, but processGroup Rust port lacks probe/groupExists | **BLOCKED — docs only** |
| #2186 | X841 | `packages/shared/src/relayClient.ts` lines 1–453 | #1944/#2110 present, but ortres-shared has no HttpClient/ChildProcessSpawner/Cache/Config | **BLOCKED — docs only** |
| #2231 | X120 | `apps/server/src/mcpApps/McpAppModelContext.ts` | #2116/#2184/#2185 types present, but no SqlClient/migrations/table port | **BLOCKED — docs only** |

Verification run locally:

```
cargo fmt --check
cargo clippy -p ortres-provider --all-targets -- -D warnings
cargo test -p ortres-provider server_authentication_state   # 3 passed
cargo test -p ortres-provider server_learned_model_options  # 5 passed
```

## #2170 X566 authenticationState — READY / implemented

Dependencies:
- #1893 merged: `rust/crates/ortres-provider/src/provider_acp_registry/settings.rs`
  (`AcpRegistrySettings`, `is_local_acp_source`; exported at `crate::settings`).
- #2110 merged: `ortres_shared::atomic_write::write_file_string_atomically`.

File: `rust/crates/ortres-provider/src/provider_acp_registry/server_authentication_state.rs`
(module registered in `src/lib.rs` `provider_acp_registry`).

Ported:
- `decode_state` (`StoredState { binding, authenticated }` serde decode; damaged/missing
  file treated as no saved state), `encode_json` (`serde_json`), `hash` (JSON stringify
  then SHA-256 hex), `make_acp_registry_authentication_state`.
- `AcpRegistryAuthenticationState { file_path, binding, state, lock }` with `get()` and
  `set(bool)`; `set` serialized by a mutex and persists with `write_file_string_atomically`
  (`{"binding":...,"authenticated":...}`), ignoring write failures like `Effect.ignore`.
- Binding excludes cosmetic settings (uses `is_local_acp_source` for
  `source`/`commandArgs` conditional, `agentId`, `commandPath`, `distribution`,
  `authMethodId`, sorted `environment` entries, and fixed profile key list
  `HOME, XDG_CONFIG_HOME, XDG_DATA_HOME, XDG_STATE_HOME, APPDATA, LOCALAPPDATA`
  mapped to `null` when absent). File name is
  `acp-auth-{sha256(JSON.stringify(instanceId))}.json`.
- On construction: `confirmed = saved.binding == binding && saved.authenticated`; a saved
  record with another binding is overwritten with `authenticated: false`.
- Strings/keys checked against TS: `acp-auth-`, `.json`, `binding`, `authenticated`,
  profile names, `ORTRES`-independent fields exactly as TS.

Tests: TS cases 3, Rust cases 3 (same scenarios: restore across recreation/restart;
binding changes for agent/method/executable/environment/process env + no token contents in
cache files; damaged confirmation + second instance independent).

## #2171 X578 learnedModelOptions — PARTIAL (store implemented)

Dependencies:
- #2110 `atomic_write.rs` present. `provider_options.rs` has `ProviderOptionDescriptor`
  and `ModelCapabilities` (serde camelCase/untagged) and is in `ortres-provider`.
- Missing dependencies for three functions, per "if a needed contract type is missing,
  list it under QUESTIONS instead of writing your own copy":
  - `ServerProvider`, `ServerProviderModel`, `ServerSettings`,
    `ServerModelPreferences` are not in `rust/crates/ortres-types` (generated schema has
    per-RPC DTOs, not these canonical objects).
  - `AcpRegistryLiveConfiguration` from `probe.ts` is not ported yet.

File: `rust/crates/ortres-provider/src/provider_acp_registry/server_learned_model_options.rs`
(module registered in `src/lib.rs`).

Ported:
- `AcpRegistryLearnedModelOptions` (`BTreeMap<String, Vec<ProviderOptionDescriptor>>`).
- `decode_stored` (`{binding, version: string|null, models: Record<string,
  ProviderOptionDescriptor[]>}`), `hash` (SHA-256 of JSON stringify), `LearnedState`,
  `SavedLearnedState`, `LearnedOptionSource { Live, Discovered }`,
  `make_acp_registry_learned_model_options_store`.
- Store methods mirror TS: `get`, `set_version` (null/same version no-op; when previous
  version is null keep models learned this run; merge saved models for same version under
  learned-this-run models; clear `saved`), `learn` (discovered never overwrites existing;
  live replaces; equal options no-op), `clear`. File name
  `acp-model-options-{hash(instanceId)}.json`; binding hash includes `source`, `agentId`,
  `commandPath`, `commandArgs`, `distribution`; saved state trusted only when binding
  matches; write failures ignored (warning in TS).
- Tests (no TS test file): Rust 5 branch tests covering saved restore/version switch,
  pre-version learning merge, live vs discovered overwrite rules, clear/binding
  mismatch/damaged file, hash + decode invalid/shape.

NOT DONE (blocked on missing types, not invented):
- `acp_registry_current_model_options` — needs ported `AcpRegistryLiveConfiguration`
  (fields `currentModelId`, `configOptions`, `modelOptionIds?`, `modelsFromModelSelect?`)
  and its contract types.
- `with_acp_registry_learned_model_options` — needs `ServerProvider`/`ServerProviderModel`
  types and `createModelCapabilities` equivalent (provider_options has no factory helper).
- `acp_registry_models_to_discover` — needs `ServerProvider`, `ServerSettings`,
  `favorites`, `providerModelPreferences` types.
Once contracts/`probe.ts` are ported, these can be implemented directly from the TS
branches (select filtering, custom/default/already-learned/reasoning-select skip,
favorites → modelOrder → catalog ranking).

## #2176 X721 OpenCodeServerLedger — BLOCKED (docs only)

Dependency check:
- #1944 `host_process.rs` present; #2110 `atomic_write.rs` present.
- Imported `packages/provider-core/src/server/processGroup.ts` (#1235) Rust equivalent
  `ortres_provider::claude_process::signal_process_group(pid, ProcessSignal)` supports
  only `Kill` and `Term` and refuses `pid <= 1`; the ledger's `groupExists` uses
  `signalProcessGroup(pgid, 0)` as a non-destructive liveness probe and catches `ESRCH`.
  There is no Rust port of the numeric-0 probe / `signalProcessGroup(pgid, NodeJS.Signals)`
  API in the allowed files. `ChildProcessSpawner.string(ChildProcess.make(...))` has no
  direct port in ortres-provider (no `ProcessRunner` equivalent there).

Breakdown for the dedicated pass:
- Target `rust/crates/ortres-provider/src/provider_opencode/server_open_code_server_ledger.rs`.
- Types: `ProcessIdentity { pid, startTime }`, `OpenCodeServerEntry { version: 1,
  pgid, pid, startTime, command, args?, port, stateDir, owner }`, JSON decode/encode;
  `ObservedProcess { pid, pgid, startTime, command, zombie }`.
- Constants/regex: `ENTRY_DIRECTORY = "opencode-servers"`, `ENTRY_FILE = /^\d+\.json$/`,
  `STOP_POLL_INTERVAL = "50 millis"`, `STOP_POLL_ATTEMPTS = 40`, `DARWIN_PS_LINE`
  regex, `runsServe` = command endsWith `" " + args.join(" ")`.
- Platform behavior: linux reads `/proc/{pid}/stat` (fields after last `)`: pgid at
  index 2, startTime index 19; `/proc/{pid}/cmdline` NUL->space trailing NUL removed;
  observeGroup scans `/proc` numeric dirs filtered by pgid concurrency 16; darwin runs
  `/bin/ps -ww -o pid=,pgid=,stat=,lstart=,args=` with `LC_ALL=C TZ=UTC`, timeout 5s;
  others observe undefined / group empty.
- Lifecycle: `make({stateDir, ownerPid?})` captures owner identity at startup; `track`
  returns cleanup remove entry (force) and no-ops when platform not linux/darwin; picks
  live leader or group member matching serve args (or first non-zombie); writes entry
  atomically; logs warning when cannot record while group exists. `reapOrphans` reads
  directory, concurrent entry reap; `reapEntry` only if `stateDir` matches, skips if owner
  still running, otherwise `stopOrphan` verifies same pid/startTime/pgid and command or
  serve args, SIGTERM, polls 40×50ms while group exists, SIGKILL if still alive; always
  removes entry file. `layer` forks reapOrphans scoped; `layerTest` track no-op.
- Tests (`OpenCodeServerLedger.test.ts`, platform-parametrized describe.each for linux
  and darwin): port cases for stopped-server group orphan reap (tracks entry then kills owner),
  live group member tracking and cleanup (`stops a running server as soon as its group
  exits`), and reaps stale entry only with matching command/startTime/pgid. Needs real
  POSIX child groups + signal-0 probe, hence blocked on the processGroup helper gap.

## #2186 X841 relayClient lines 1–453 — BLOCKED (docs only)

Dependency check:
- #1944 `host_process.rs` present; #2110 `atomic_write.rs` (`is_windows_rename_lock`)
  present.
- `ortres-shared/Cargo.toml` has no `reqwest`/HTTP client, no child-process spawner, no
  `Cache`, `Config`, `Semaphore`, or SecureRandom service; the module's
  `makeCloudflaredRelayClient` requires `ChildProcessSpawner`, `SecureRandom`, `Digest`,
  `FileSystem`, `HttpClient`, `Path` and downloads/extracts binaries. Implementing it
  inside `ortres-shared` would require crate dependency/service ports not in Depends on.
  The pure helpers (version parse/compare, release assets, status types) are small and
  can be ported once the runtime service layer decision is made.

Breakdown for the dedicated pass:
- Constants: `CLOUDFLARED_VERSION = "2026.10.4"`, `CLOUDFLARED_MIN_VERSION = "2026.10.3"`,
  `CLOUDFLARED_PATH_ENV_NAME = "ORTRES_CLOUDFLARED_PATH"`, download timeout 10 min,
  `CLOUDFLARED_RELEASE_ASSETS` 6 entries with exact URLs/sha256/archive kind,
  `INSTALL_LOCK_RETRY_COUNT = 100`, retry delay 100ms, legacy stale 30 min,
  `VERSION_PROBE_TIMEOUT = "10 seconds"`, `INSTALL_VALIDATION_TIMEOUT = "2 minutes"`,
  `ACTIVATE_RETRY_COUNT = 40`, `ACTIVATE_RETRY_DELAY = "250 millis"`, `VERSION_PATTERN`.
- Types: `RelayClientExecutableSource` (override/managed/path), `RelayClientStatus`
  (available/missing/unsupported), `AvailableRelayClient`,
  `RelayClientInstallError` reasons (download_failed, invalid_checksum, install_locked,
  managed_by_policy, override_missing, unsupported_platform, validation_failed,
  write_failed), `RelayClientLockRemoveError` message
  `Could not remove the relay client lock {lockPath}.`, `CloudflaredCommandError`,
  `CloudflaredReleaseAsset` (binary/tgz), `CloudflaredConfig` / `trimmedString`.
- Functions: `compareCloudflaredVersions`, `parseCloudflaredVersionOutput`
  (`"cloudflared version 2026.5.2 (built ...)"` -> `"2026.5.2"`; `"Incorrect Usage"` ->
  null; compare `2025.10.0 > 2025.6.1`, `2023.8.2 < 2025.6.1`), `isPinnedManagedRelayClient`
  (source managed && version pinned), `executableFileName` (`cloudflared.exe` on win32),
  `resolveReleaseAsset(platform, arch)`.
- Runtime (make/resolve): managed root `baseDir/tools/cloudflared`,
  `managedPathFor(version) = root/{version}/{platform}-{arch}/cloudflared(.exe)`;
  version probe `cloudflared version` with 10s timeout and cache capacity 16 infinite TTL
  on success/non-null else zero; compatible candidate requires version >= min, managed
  expected version mismatch logs warning and skips; PATH search reads hydrated env.PATH,
  trims on win32 only, POSIX empty segment resolves cwd/executable absolute, strips
  surrounding quotes, warns incompatible; resolve order override -> pinned managed ->
  older managed versions sorted desc -> PATH -> missing/unsupported.
  `pruneManagedVersions` retains newest older version, removes older recursively with
  logs; tests in `relayClient.test.ts` cover lock contention/stale lock/cancellation,
  checksum mismatch, concurrent install serialization, hydrated PATH, version selection,
  outdated override, self-updated managed fallback, staging lock failures
  (`Could not stage the relay client.`).

## #2231 X120 McpAppModelContext — BLOCKED (docs only)

Dependency check:
- #2116/#2184/#2185 merged; `rust/crates/ortres-shared/src/node_sqlite_client/` has
  Rust types/worker source (`SqliteClientConfig`, `WorkerRequest`, `WorkerReply`, etc.),
  but no `SqlClient` executor/service, no `runMigrations` port, and no
  `mcp_app_model_context` table or orchestration projection schema in Rust (`rg` finds
  no `mcp_app_model_context` under `rust/`). Implementing the SQL service inside `ortresd`
  would require the SQLite client/migration layer, outside this issue's files.
  Conceptually `ortresd` already depends on `rusqlite`, so once the migrations/store
  port lands this file is straightforward.

Breakdown:
- `MCP_APP_MODEL_CONTEXT_MAX_BYTES = 16 * 1024`.
- `McpAppModelContextError` tagged error with optional defect cause.
- `McpAppModelContextEntry { itemId, server, tool, text }`.
- Service `set` (trim empty -> DELETE by thread_id + item_id; else INSERT ... ON CONFLICT
  UPDATE text, updated_at with `DateTime.formatIso(now)`), `forThread` (CTE `boundary`
  selecting max run ordinal for thread where payload `freshContext = 1`, status <>
  'queued', not cancelled-without-start/restartContinuation, and first user_message has
  null scheduledTaskId; select entries joined to turn_items and runs, keep run.status
  null or non-rolled_back same thread, ordinal >= boundary min_ordinal; order by
  updated_at, item_id; readOnly).
- `forProvider(modelContext, threadId)`: catches read errors -> empty + warning log;
  maps entries to `{ key: "mcp_app_" + itemId.replace(/[^\w.-]/g, "_"), text }`.
- `layer` uses SqlClient; `layerEmpty` no-op set and empty forThread.
- Tests (`McpAppModelContext.test.ts`, 2 cases): keeps only apps in thread history
  including fork lineage, drops entries attached to rolled-back run/missing item, empty
  text deletes; drops pre-/clear notes but keeps a restarted scheduled fresh run's note.
  Port both after SQLite client/migrations/table are ported.

## Issue comment plan

Comment each issue with the status above: #2170 implemented + verify; #2171 partial store
with NOT DONE type blockers; #2176/#2186/#2231 blocked with dependency gap evidence and
breakdown notes. All link the PR.

# Rust port analysis: CodexUsageHistory (#2260 X515)

Source: `apps/server/src/usage/CodexUsageHistory.ts` (111 lines).
Target: `rust/crates/ortresd/src/usage/codex_usage_history.rs`.
Branch: `feat/2260-codex-usage-history` (single issue only).

## Dependency status

| Dependency                                | State  | Notes                                                                                                                                                                   |
| ----------------------------------------- | ------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| #2116 X830 `nodeSqliteClient.ts` 1–314    | CLOSED | SQLite read-only/worker port merged; this file also follows the existing usage readers' `rusqlite` read pattern (`usage_opencode::open_read_only` / direct connection). |
| #2184 X831 `nodeSqliteClient.ts` 315–640  | CLOSED | Merged.                                                                                                                                                                 |
| #2185 X832 `nodeSqliteClient.ts` 641–1195 | CLOSED | Merged.                                                                                                                                                                 |
| #1771 X1041 `codexModelOptions.ts`        | CLOSED | `codex_model_options::get_codex_service_tier_option_value` already exists and is reused.                                                                                |

Imports used:

- `crate::usage_pricing::UsageSpeed`
- `crate::codex_model_options::get_codex_service_tier_option_value`
- `crate::usage_claude::parse_json_line` (JS-compatible JSON parse behavior)
- `crate::list_folders::is_js_space` (JS trim whitespace for `TrimmedNonEmptyString`)

Note: `rust/crates/ortresd/src/usage_codex_history.rs` already exists from the earlier Codex usage driver work (#3136) and is used by `usage_service.rs`. The issue target is the separate `usage/codex_usage_history.rs` module with the full service declarations (`CodexUsageHistoryReadError`, `CodexUsageHistory`, `make`, `layer`). Both currently coexist; a follow-up can consolidate them once the RPC callers move.

## Breakdown / checklist

- [x] `CodexUsageHistoryReadError`: `requestedTurnCount`, `cause`, message `"Could not read historical Codex usage tiers."`, `Display`/`Error`.
- [x] `decodeSelection`: port `Schema.decodeUnknownOption(Schema.fromJsonString(ModelSelection))` including:
  - JSON parse / non-object / null rejection
  - `instanceId` preferred over legacy string `provider`
  - `ProviderInstanceId` trim + slug validation (`[A-Za-z][A-Za-z0-9_-]*`, max 64)
  - `TrimmedNonEmptyString` model trim and blank rejection
  - `ProviderOptionSelections`: array of `{id, value}` trimmed strings/booleans, legacy object coercion, `options: null` omitted
- [x] `encodeTurnIds`: JSON string array encoding for deduplicated native turn ids (order preserved like `new Set`).
- [x] `CodexUsageHistoryRequest`: `sessionId`, `nativeTurnId`, `model`.
- [x] `CodexUsageHistory`: `resolve(requests)` returning `HashMap<CodexUsageHistoryRequest, UsageSpeed>`; empty requests short-circuit without SQL; SQL failure maps to `CodexUsageHistoryReadError` with requested count and cause.
- [x] SQL ported byte-for-byte except template substitution `${turnIdsJson}` becomes SQLite bind `?1`:
  - first `run.updated` event with status `running` for the attempt ordered by sequence (missing selection does not fall through)
  - codex-driver filter, `json_each` turn-id filter, left join on attempt/thread/provider_thread
  - duplicate native turn ids are ambiguous and resolve nothing
  - session id, model, and non-string `serviceTier` mismatches are skipped
  - tier mapping: `fast`/`priority` → fast, `ultrafast` → ultrafast, missing/`default`/`standard` → standard, other values unresolved.
- [x] `make(connection)` / `layer(connection)`: service owns the SQLite connection behind a mutex.
- [x] Tests: no TS test file exists. Five Rust tests cover the code branches (encode ids, selection decode shapes, empty requests, query failure error shape, tier/mismatch/ambiguity resolution).

## Verification

Run from `rust/`:

```text
cargo fmt --check
cargo clippy --workspace -- -D warnings
cargo test -p ortresd
```

Reference TS test: there is no `apps/server/src/usage/CodexUsageHistory.test.ts` in the repository, so there is no TS case to mirror. The existing golden recording `rust/fixtures/golden/usage.codexHistory/node.ndjson` exercises the same SQL/tier branches through `usage_codex_history.rs`.

Results:

- `cargo fmt --check`: passed.
- `cargo clippy --workspace -- -D warnings`: passed.
- `cargo test -p ortresd`: 1449 passed, 0 failed, 5 ignored; `ortresd-report` 11 passed.
- New module tests: 5 passed (`codex_usage_history::tests::*`).

## Notes / follow-ups

- `ModelSelection` generated Rust type is not exposed by `ortres-types`; `decodeSelection` mirrors the existing root `usage_codex_history.rs` decoder (including legacy `provider` and options-object coercion) instead of defining a new contract copy.
- `usage_codex_history.rs` (root) and `usage/codex_usage_history.rs` duplicate the resolution logic; consolidate once RPC consumers switch to the service.
- One string literal differs from the TS template: the SQL parameter `?1` replaces `${turnIdsJson}` because `rusqlite` binds the JSON string instead of interpolating it.
- Test row values use minimal fixture inputs (`s-*`, `m`, `t-*`) for in-memory SQLite setup; all constants/error messages/tier values come from the TS source.

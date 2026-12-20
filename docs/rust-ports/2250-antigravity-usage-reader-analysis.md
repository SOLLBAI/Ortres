# #2250 X386 — antigravityUsageReader.ts lines 1–340 analysis

## Dependency status

| Issue | Scope | State |
| --- | --- | --- |
| #2116 | `packages/shared/src/nodeSqliteClient.ts` lines 1–314 | CLOSED / COMPLETED; `rust/crates/ortres-shared/src/node_sqlite_client/mod.rs` present on `origin/main` |
| #2184 | `packages/shared/src/nodeSqliteClient.ts` lines 315–640 | CLOSED / COMPLETED; `worker_request.rs` present |
| #2185 | `packages/shared/src/nodeSqliteClient.ts` lines 641–1195 | CLOSED / COMPLETED; `start_failure.rs` present |

All dependencies are ready.

## Existing implementation on `origin/main`

The file is already ported and merged on `origin/main` through PR #3141 (commit `adf17f2d5`, *"feat(rust): port OpenCode, Kilo and Antigravity usage readers and a multi-driver scanSummary"*), as a single consolidated module:

- `rust/crates/ortresd/src/usage_antigravity.rs` — full port of `antigravityUsageReader.ts` (protobuf decoder, `readDatabase`, `readAntigravityUsage`, `antigravityRateModel`, and `AntigravityUsage.ts` scan helpers).
- Registered in `rust/crates/ortresd/src/main.rs` as `mod usage_antigravity;`.

Writing a second implementation under `rust/crates/ortresd/src/provider/drivers/antigravity_usage_reader/mod.rs` would duplicate live code and create two divergent readers, so this task is docs-only rather than adding a duplicate module.

## Checklist: lines 1–340 declarations mapped to existing Rust

| TS declarations (lines 1–340) | Existing Rust in `usage_antigravity.rs` | Status |
| --- | --- | --- |
| `FieldValue`, `Fields`, `fields`, `varint`, tag/wire decoding | `FieldValue` (enum, lines 31–36), `Fields`, `varint`, `fields` (lines 47–113) | ported |
| `numberAt`, `bytesAt`, `nested`, `textAt`, `timestamp` | `number_at`, `bytes_at`, `nested`, `text_at`, `timestamp` (lines 116–148) | ported |
| `MODEL_IDS` | `known_model` (lines 150–195) | ported |
| `antigravityRateModel`, `base` | `is_flash_routing_alias`, `antigravity_rate_model` (lines 197–236) | ported |
| `withRateModel` | folded into `to_record` (`rate_model` assignment, lines 979–1000) | ported |
| `modelName` | `replace_parenthesized_suffix`, `dash_whitespace`, `reorder_claude`, `model_name` (lines 238–329) | ported (returns `None` to hand back non-ASCII names) |
| `isConcreteModel`, `rememberModel` | `is_concrete_model`, `remember_model` (lines 331–359) | ported |
| `Metadata`, `metadata` | `Metadata`, `metadata` (lines 361–435), with `Invalid`/`ReadFailure::HandBack` | ported |
| `blob`, `UsageCandidate` | inline blob validation in `read_metadata`; `Candidate` (lines 437–452) | ported |
| `AntigravityDatabaseDecodeError`, `GENERATION_PAGE_ROWS`, `STEP_PAGE_ROWS`, `readDatabase` | `Invalid`/`ReadFailure`, paged `read_metadata` and `read_database` / `read_database_in` (lines 459–568) | ported (failure mapped to per-database error / Node hand-back) |

## Tests / verification

- `cargo test -p ortresd scan_readers_match_node` passes on `origin/main`: the golden fixture `rust/fixtures/golden/usage.scanDrivers` contains an `antigravity` scan entry and the Rust reader matches Node's `files`/`errors` output.
- `apps/server/src/provider/Drivers/antigravityUsageReader.test.ts` has 13 integration cases covering the full reader. In the existing consolidated port, Antigravity behavior is covered by the golden `usage.scanDrivers` scenario plus the hand-back tests in `usage_scan_drivers_tests.rs`; those TS cases were not ported one-for-one into `usage_antigravity.rs`.
- No source changes are included in this PR; see the comment on #2250 for tracking.

## Recommendation

Close #2250 (and the sibling split #2324) as already implemented by #3141, or open a dedicated follow-up if exact one-for-one porting of the 13 TS test cases into the consolidated module is desired.

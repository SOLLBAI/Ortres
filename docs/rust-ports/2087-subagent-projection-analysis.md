# 2087 X643 — subagentProjection.ts lines 309–620 analysis

## Status: READY — ported

- TS source: `packages/provider-core/src/server/subagentProjection.ts` lines 309–620 (of 620)
- Rust target: `rust/crates/ortres-provider/src/provider_core/server_subagent_projection/result_of_run.rs`
- Module line added in `server_subagent_projection/mod.rs`: `pub mod result_of_run;`

## Dependency status

| Dependency | State |
| --- | --- |
| #1916 X642 subagentProjection.ts lines 1–308 (`mod.rs`) | CLOSED / COMPLETED; part 1 helpers used from `super` |
| Imports already available: IdAllocator (#1216), orchestrationV2PendingBackgroundWork (#1273/#1272), orchestrationV2ThreadError (#1270) | Part 1 already provides equivalents (`with_stop_notice`, `run_ran_after`, `parse_iso_to_epoch_millis`, `monitor_update_run_ids`); `is_orchestration_v2_work_active` is public in `ortres-shared::orchestration_timing`. Two helpers are NOT public in Rust on main (see QUESTIONS below) and are included as private helpers in this file. |

## Declarations checklist (lines 309–620)

All ported into `result_of_run.rs`:

- `resultOfRun` — ported (`result_of_run`, returns JSON `{ text, messageId, turnItemId }` matching TS shape; prefers turn-item messageId, falls back to latest message by updatedAt/createdAt; failure report context; stop notice; executed-model note).
- Local `turnItem`, `messages`, `message`, `failure`, `reportBeforeFailure`, `report`, `text`, `executedModel` — ported inside `result_of_run`.
- `subagentHoldsCompletion` — ported (`subagent_holds_completion`).
- `delegatedTaskProgress` — ported (`delegated_task_progress`; local helpers `terminal`, `monitorRuns`, `workRuns`, `held`, `active`, `userRunIds`, `awaitsUserRun`, `children`, `resultRun` implemented inline; returns JSON `{ state, resultRun, onlyAwaitsUserRun }`).
- `writtenIds` — ported (private).
- `endOrphanedNativeSubagent` — ported (`end_orphaned_native_subagent`, generic over allocator error; local `subagent`, `node`, `item`, `scope`, `events`).
- `endRunlessRootTurns` — ported (`end_runless_root_turns`, generic over allocator error; local `endedNodeIds`, `endedItemIds`, `endedProviderTurnIds`, `scope`, `events`; status downgrade for command_execution/dynamic_tool; streaming false for reasoning/assistant_message).

Contract structs are represented as JSON `Value` shapes, consistent with part 1 (`mod.rs`) and the missing generated contract structs.

## Tests

`packages/provider-core/src/server/subagentProjection.test.ts` has **1 case** (only `subagentThreadTitle`, already ported in part 1 `mod.rs::tests`). TS cases: 1, Rust cases: 1 matching (part 1) + 5 additional branch tests in `result_of_run.rs` covering `result_of_run` (failure/completed/fallback/executed model), `subagent_holds_completion`, `delegated_task_progress` (working/waiting/result_available/onlyAwaitsUserRun), `end_orphaned_native_subagent`, and `end_runless_root_turns`.

Verification: `cargo fmt --check`, `cargo clippy -p ortres-provider --all-targets -- -D warnings`, `cargo test -p ortres-provider provider_core::server_subagent_projection::result_of_run::tests` (5 passed).

## SELF-CHECK / QUESTIONS

- **String literals**: all event types, field names, statuses and fallback messages are copied from the TS lines; `"background_task"`/`"awaited"`/`"kind"` come from the imported `orchestrationV2PendingBackgroundWork.ts` helper (listed as already available).
- **QUESTIONS**: `latestProviderTurnForAttempt` (contracts) and `backgroundWorkHoldsCompletion` (shared orchestrationV2PendingBackgroundWork) are listed as already available imports but no public Rust port exists on `main` (`latest_provider_turn_for_attempt` is private in `ortres-orchestration/src/notification_mailbox.rs`; `background_work_holds_completion` is private in `ortres-shared/src/agent_awareness.rs`). They are included as private helpers in `result_of_run.rs` with identical behavior; promote them to shared/public modules in a follow-up if desired.
- **No invented pub names**: all `pub` items map to scope declarations (`result_of_run`, `subagent_holds_completion`, `delegated_task_progress`, `end_orphaned_native_subagent`, `end_runless_root_turns`); helpers are private.
- **No placeholders**; no production `unwrap/expect/panic/Default::default()/println!/dbg!`.
- **Files**: issue-allowed `result_of_run.rs` + `mod.rs` mod line; plus this manager-requested analysis doc.

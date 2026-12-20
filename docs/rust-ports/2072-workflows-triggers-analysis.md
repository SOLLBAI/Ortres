# #2072 X537 — workflows/triggers.ts

Branch: `feat/2072-workflows-triggers` (single issue)  
Result: **implemented** — all declarations ported with 8 branch tests.

## Dependency status

| Dependency                                          | Issue | GitHub | Actual Rust state                                                                                                                                                                                                                      |
| --------------------------------------------------- | ----- | ------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| X466 Schedule.ts                                    | #1854 | CLOSED | `rust/crates/ortresd/src/scheduled_tasks/schedule.rs`: `parse_time_of_day(&str) -> Option<(i64, i64)>`, `ScheduledTaskSchedule` (`Interval { every_ms }`, `FixedTime { time_of_day, weekdays }`) with matching serde field names/tags. |
| X1063 workflows/options.ts                          | #1875 | CLOSED | `rust/crates/ortresd/src/workflows/options.rs`: `duration_of(what, &Value) -> Result<Duration, String>`, `check_options(what, Option<&Value>, allowed)`; exact error messages reused.                                                  |
| WorkflowForge `Issue` / `PullRequest` payload types | —     | —      | Not ported in Rust; only used as TS type parameters on `Trigger<Issue>` / `Trigger<PullRequest>`. `issues_opened` / `pull_requests_opened` use `Trigger<serde_json::Value>` (no runtime behavior difference); listed under QUESTIONS.  |

## Checklist

- [x] Read `apps/server/src/workflows/triggers.ts` (156 lines) and dependency ports.
- [x] Checked #1854 and #1875 closed and present in `origin/main`.
- [x] Created `rust/crates/ortresd/src/workflows/triggers.rs`.
- [x] Added `#[path = "triggers.rs"] pub mod triggers;` in `main.rs`'s `mod workflows`.
- [x] Ported every declaration in scope.
- [x] `cargo test -p ortresd`: 1452 passed, 0 failed, 5 ignored (+ report bin 11 passed).
- [x] `cargo clippy -p ortresd --all-targets -- -D warnings` clean.
- [x] `rustfmt --edition 2024 --check` clean.

## Declarations in scope

| Declaration                      | Rust name              | Status                                                                                                                                                                                                             |
| -------------------------------- | ---------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `Tick` (schema + type)           | `Tick`                 | ported — serde struct `{ scheduledAt }`.                                                                                                                                                                           |
| `WebhookRequest` (schema + type) | `WebhookRequest`       | ported — serde struct `{ method, headers, query, body }`.                                                                                                                                                          |
| `ScheduleTrigger`                | `ScheduleTrigger`      | ported — `{ kind, id, schedule: ScheduledTaskSchedule }`.                                                                                                                                                          |
| `WebhookTrigger`                 | `WebhookTrigger`       | ported — `{ kind, name, key: Option<Box<dyn Fn(&WebhookRequest)->Option<String> + Send + Sync>> }`.                                                                                                                |
| `OpenedTrigger`                  | `OpenedTrigger`        | ported — `{ kind, id, project, labels?, query? }`.                                                                                                                                                                 |
| `Trigger<Fires>`                 | `Trigger<Fires>`       | ported — enum with `Schedule`, `Webhook`, `Opened` arms each carrying `trigger` + `fires: Option<Box<dyn Fn(&Fires)+Send+Sync>>`; manual `Debug` impl.                                                             |
| `every`                          | `every`                | ported — parses via `duration_of`, rejects `< 60_000 ms` with exact message, builds interval schedule + `every:<ms>` id.                                                                                           |
| `daily`                          | `daily`                | ported — `check_options`, time validation via `parse_time_of_day` before weekday validation (same order as TS), weekday 0..6 check with exact message, sorted weekday id (`all` when absent), fixed-time schedule. |
| `webhook`                        | `webhook`              | ported — `check_options(..., ["key"])`, optional key callback passed explicitly (options JSON is validated for unknown keys).                                                                                      |
| `checkTriggers`                  | `check_triggers`       | ported — duplicate schedule/trigger/webhook-name errors with exact strings; webhook id `webhook:<name>`.                                                                                                           |
| `openedId`                       | `opened_id`            | ported — JSON tuple `[kind, project, sortedLabels ?? [], query ?? ""]`.                                                                                                                                            |
| `issuesOpened`                   | `issues_opened`        | ported — `check_options("issues.opened", ["project","labels","query"])`, preserves original label order on trigger while id sorts labels.                                                                          |
| `pullRequestsOpened`             | `pull_requests_opened` | ported — `check_options("pullRequests.opened", ["project","query"])`.                                                                                                                                              |

Imports in scope also referenced: `schedule`/`everyMs`/`timeOfDay`/`weekdays` JSON field names, `checkOptions`/`durationOf`.

## Tests (TS cases: 0, Rust cases: 8)

No TS test exists for this file; 8 branch tests derived from the code:

1. `tick_and_webhook_request_use_the_contract_json_shapes`
2. `every_builds_an_interval_trigger_and_rejects_short_durations`
3. `daily_builds_fixed_time_trigger_with_sorted_weekday_id`
4. `daily_rejects_bad_time_bad_weekdays_and_unknown_options`
5. `webhook_builds_trigger_key_and_rejects_unknown_options`
6. `check_triggers_refuses_duplicate_schedules_hooks_and_opened_triggers`
7. `opened_id_and_opened_triggers_keep_tuple_order_and_sorted_labels`
8. `opened_triggers_reject_unknown_options`

## Questions / adaptations

- `Issue` and `PullRequest` from `WorkflowForge.ts` are not ported; `issues_opened` / `pull_requests_opened` return `Trigger<serde_json::Value>` until those types exist.
- `webhook` accepts the optional `key` callback as a separate Rust parameter (not representable in `serde_json::Value`); the options JSON is still validated for the allowed `key` name.
- `check_triggers` is generic over `Fires`; a mixed-payload array in TS must use a shared `Fires` type (e.g. `serde_json::Value`) in Rust.
- `Trigger<Fires>` is a Rust enum over the union arms instead of a TS intersection; `fires` is optional on every arm.

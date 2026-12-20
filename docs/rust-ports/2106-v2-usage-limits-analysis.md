# #2106 X759 — OpenCode v2 usageLimits analysis

Source: `packages/provider-opencode/src/server/v2/usageLimits.ts` (200 lines)
Target: `rust/crates/ortres-provider/src/provider_opencode/server_v2_usage_limits.rs` + module line in `rust/crates/ortres-provider/src/lib.rs`
Branch: `feat/2106-opencode-v2-usage-limits` (single issue)

## Dependency status

- #1918 (X649 `packages/provider-core/src/server/usageLimits.ts`): CLOSED. `rust/crates/ortres-provider/src/provider_core/server_usage_limits.rs` is present; `provider_core/mod.rs` does not yet declare it, so `server_v2_usage_limits.rs` includes it with `#[path = "../provider_core/server_usage_limits.rs"]` (same pattern as the #2105 port) until the core module line lands.
- Tests: the issue says there is no TS test for this file, but `packages/provider-opencode/src/server/v2/OpenCode2Client.test.ts` (lines 284–503) exercises `api.usageLimits` for the three main cases; those cases are ported into Rust tests.

## Declaration checklist

| TS declaration | Rust | Status |
| --- | --- | --- |
| `Instant` | `Instant` newtype with finite/range deserialize | ported |
| `Meter` | `Meter` | ported |
| `BudgetModel` | `BudgetModel` | ported |
| `ResponseBody` | `ResponseBody` (+ inline `ResponseBodyData`, `ResponseBodyLocation`, `Workspace`, `GoUsage`, `Budget`) | ported |
| `Providers` | `Providers` (+ inline `Provider`) | ported |
| `ErrorBody` | `ErrorBody` | ported |
| `probeFailedMessage` | `PROBE_FAILED_MESSAGE` | ported |
| `resetTime` | `reset_time` | ported |
| `budgetPercent` | `budget_percent` | ported |
| `readServerUsageLimits` | `read_server_usage_limits` (HTTP base URL + password passed explicitly, matching OpenCode2Client context) | ported |

## Behavior / test checklist

- [x] 404 / 405 / 200 `text/html` SPA fallback -> `None`
- [x] non-2xx -> `probeFailed` with trimmed `ErrorBody.message` (or default message when absent/invalid)
- [x] 200 `data: null` -> `unsupported` (no message)
- [x] Zen-only (`!go && budgets.length === 0`) -> `unsupported` + optional `externalUsage`
- [x] `externalUsage` keeps only valid `http:`/`https:` URLs, trims workspace name or falls back to id
- [x] provider fetch only when a budget has `coverage === "all" && per === "set"`; failures default to `[]`
- [x] Go rolling/weekly/monthly windows, `limited` -> 100%, labels with `·`, durations 300/10080/omitted
- [x] budget per-model windows when all models have spend; aggregate `Most used model` fallback with empty `modelIds`
- [x] shared/combined scope, All spend vs model names, providerIds/modelIds branches, zero/negative limit -> 100
- [x] 5s timeout and decode failures -> `probeFailed` default message
- [x] integration cases from `OpenCode2Client.test.ts` (window order/values, labels, reset ISO, external usage switching, invalid URL schemes, SPA, status/body matrix)

Verification:
- `cargo fmt -p ortres-provider -- --check`
- `cargo clippy -p ortres-provider --all-targets -- -D warnings`
- `cargo test -p ortres-provider provider_opencode::server_v2_usage_limits`
- `cargo test -p ortres-provider`

## Follow-ups

- Add `pub mod server_usage_limits;` in `provider_core/mod.rs` and drop the inline `#[path]` include in both opencode usage-limit ports.

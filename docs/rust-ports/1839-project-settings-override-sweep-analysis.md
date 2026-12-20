# #1839 X397 — provider/ProjectSettingsOverrideSweep.ts

Branch: `feat/1839-project-settings-override-sweep` (single issue)  
Result: **PARTIAL** — `deletedProjectOverridePatch` ported with tests; `sweep` blocked.

## Dependency status

| Dependency                                | Issue | GitHub   | Actual Rust state                                                                                                                                                                                                                                                                                                 |
| ----------------------------------------- | ----- | -------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| serverSettings getSettings/updateSettings | #1134 | **OPEN** | `rust/crates/ortresd/src/server_settings.rs` has read-side `get_settings` / `answer_from_file` / `SettingsClient`, but **no** `ServerSettingsService`, `update_settings` or settings write path. #1134 is still open and its issue title is only the `server.getSettings` answer; `updateSettings` is not merged. |
| serverSettings plain fields               | #1131 | CLOSED   | `server_settings.rs` includes field decoding/defaults.                                                                                                                                                                                                                                                            |
| ProjectStore                              | #1103 | CLOSED   | `ProjectRow` shape exists in `ortres-orchestration/src/project_commands.rs` and `ortresd/src/task_folder.rs`, but `ProjectStore.ProjectStoreV2.list({ includeDeleted: true })` is **not ported** in Rust (no ProjectStore service/list API).                                                                      |
| contracts `ProjectSettingsOverrides`      | —     | —        | `ortres-types/src/server.rs` generates `ServerGetConfigSuccessSettingsProjectSettingsOverridesValue`, but `ortresd` does not depend on `ortres-types` (and the generated name is the server config projection, not a shared type import). Per crate convention contract-shaped values use `serde_json::Value`.    |

## Checklist

- [x] Read `apps/server/src/provider/ProjectSettingsOverrideSweep.ts` (45 lines).
- [x] Checked #1134 (OPEN), #1131 (CLOSED), #1103 (CLOSED) and inspected Rust settings/project APIs.
- [x] Created `rust/crates/ortresd/src/provider/project_settings_override_sweep.rs`.
- [x] Added `#[path = "project_settings_override_sweep.rs"] pub mod project_settings_override_sweep;` inside `mod provider` in `main.rs`.
- [x] Ported `deletedProjectOverridePatch` and 3 branch tests (`worktreeCleanup` kept, `providerInstances` cleared, null kept, undefined/absent returns null).
- [ ] `sweep` — NOT DONE (blocked; see below).
- [x] `cargo test -p ortresd` green (1447 passed, 5 ignored; first full run hit one unrelated flaky test, retry clean); `cargo clippy -p ortresd --all-targets -- -D warnings` clean; `rustfmt --edition 2024 --check` clean.

## Declarations in scope

| Declaration                   | Rust name                        | Status                                                                                                                                                                                                                                                                                  |
| ----------------------------- | -------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `deletedProjectOverridePatch` | `deleted_project_override_patch` | **ported** — takes `Option<&serde_json::Value>` and returns `Option<serde_json::Value>`; returns `{ worktreeCleanup, providerInstances: {} }` when `worktreeCleanup` is present (including `null`), else `null`/`None`.                                                                 |
| `sweep`                       | `sweep`                          | **NOT DONE**: calls `Settings.ServerSettingsService` (`getSettings`, `updateSettings` — #1134 open, no Rust `update_settings`/service) and `ProjectStore.ProjectStoreV2.list({ includeDeleted: true })` (not ported). Also relies on `NodeUtil.isDeepStrictEqual` for merge comparison. |

## Tests

- No TypeScript test exists for this file (TS cases: 0).
- Rust tests (3) are derived from the code branches of `deletedProjectOverridePatch`, using contract-shaped values from `settings.test.ts` / `ProjectSettingsOverrides`: undefined entry, entry without `worktreeCleanup`, entry with `worktreeCleanup` + other fields, and `worktreeCleanup: null`.
- `sweep` test cases: 0 (blocked with the function).

## What would unblock `sweep`

1. Merge #1134 (at least `ServerSettingsService.getSettings`/`updateSettings` in Rust, including writing `projectSettingsOverrides`).
2. Port `ProjectStoreV2.list({ includeDeleted: true })` returning `projectId` and `deletedAt` rows.
3. Deep equality for JSON values (`serde_json::Value` equality matches for object/array order-insensitive maps; array order matters as in `isDeepStrictEqual`).

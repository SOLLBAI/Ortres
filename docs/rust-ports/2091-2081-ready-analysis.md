# Ready Rust port analysis: #2091, #2094, #2113, #2081

Batch analysis status at implementation time: all dependency issues were merged (#1922, #1944, #1971, #1964).

| Issue | TS source | Rust target | Declarations ported | Tests |
| --- | --- | --- | --- | --- |
| #2091 X655 | `packages/provider-cursor/src/server/CursorSdk.ts` | `rust/crates/ortres-provider/src/provider_cursor/server_cursor_sdk.rs` | `CURSOR_SHELL_SPAWN_MARKERS`, `isCursorShellSpawnFailure`, `isCursorClosedStreamWrite`, `isCursorStallAbort`, `onUnhandledRejection`, `decodeCursorCliConfig`, `readCursorCliUseHttp1ForAgent`, `CursorSdk`; **NOT DONE: `layer`** (process `unhandledRejection` listener and JS `Cursor.configure` runtime bridge not wired) | 12 TS cases ported (6 guard + 6 agent transport), plus 2 extra guard tests |
| #2094 X671 | `packages/provider-cursor/src/server/skills.ts` | `rust/crates/ortres-provider/src/provider_cursor/server_skills.rs` | All 23 declarations in scope, including `parseSkillFrontmatter`, discovery/probe functions, mention rewriting, slash names, invocation append | 7 TS cases ported, plus 1 extra helper test |
| #2113 X1088 | 6 files in `packages/shared/src/` | `rust/crates/ortres-shared/src/{env_trampoline,error_tag,inline_skills,oauth_callback,provider_auth_return_url,t3_project_file}.rs` | All declarations in scope; `ortres-types` has no `T3ProjectFile`, so the validated decoded object is `serde_json::Map<String, Value>` | 13 TS cases ported (6 inline skills + 5 auth return URL + 2 project file), plus extra tests for the 3 untested files |
| #2081 X613 | `packages/provider-acp/src/server/mcpOverAcpBridge.ts` | `rust/crates/ortres-provider/src/provider_acp/server_mcp_over_acp_bridge.rs` | All declarations in scope, including the Rust Fetch adapter (request/response/future/implementation types) replacing `fetchImplementation` | 5 TS cases ported |

## Repo layout note

The checkout has a single `ortres-provider` crate with `provider_cursor/` and `provider_acp/` module folders, not separate `ortres-provider-cursor` / `ortres-provider-acp` crates. The files follow the issue targets and are registered in `ortres-provider/src/lib.rs`; shared files use one Rust file per TS file as requested by #2113.

## Verification

- `cargo fmt --check`
- `cargo check -p ortres-provider`
- `cargo clippy -p ortres-shared -p ortres-provider --all-targets -- -D warnings`
- `cargo test -p ortres-shared` (460 passed)
- `cargo test -p ortres-provider` (1016 passed, 2 pre-existing ignored)

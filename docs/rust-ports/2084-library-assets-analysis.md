# #2084 X628 libraryAssets — dependency analysis and port status

Source: `packages/provider-core/src/server/libraryAssets.ts` (115 lines).
Target: `rust/crates/ortres-provider/src/provider_core/server_library_assets.rs` (module registered in `provider_core/mod.rs`).

## Dependency check

- #1910 (X635 `packages/provider-core/src/server/mcpScope.ts`) CLOSED: `rust/crates/ortres-provider/src/provider_core/server_mcp_scope.rs` exists with `MarketplaceMcpSessionScope`, `MarketplaceMcpInstallation`, `read_marketplace_mcp_installations`, `marketplace_installation_applies_to_session`. ✅
- Imports already available: none additional needed. Uses existing `serde`, `serde_json`, `tokio`, `std::fs` and `tempfile` (tests).

Result: READY — implemented.

## Implemented declarations (all in scope)

- `LibraryMcpServer { name, transport ("stdio"|"http"|"sse"), command?, args, env?, url?, headers? }` with `skip_serializing_if = Option::is_none` matching TS optional spread fields.
- `LibraryMcpSelection { servers, disabledTools }` (`#[serde(rename_all = "camelCase")]`).
- `LIBRARY_MCP_FILE_NAME = "mcp.json"`.
- `is_record`: JSON object check (`matches!(value, Value::Object(_))`).
- `string_record`: object entries whose values are strings -> `BTreeMap`; empty or non-record -> `None`.
- `library_directory_of(base_dir)`: joins `"library"` using OS path.
- `read_library_mcp_selection(base_dir, scope)`:
  - read `<base>/library/mcp.json`; IO/JSON parse failure or non-object -> `{ servers: [], disabledTools: {} }`.
  - `read_marketplace_mcp_installations(library_directory)`.
  - Iterate groups in order `mcpServers`, `mcp`, `servers`; each group must be a JSON object; for each `rawName, raw`: trim name, skip empty/seen/non-record, mark seen before disabled check (matches TS), skip if `disabled === true`.
  - If installation exists: skip unless `marketplace_installation_applies_to_session(installation, scope)`; when `disabled_tools` non-empty set `disabledTools[name] = installation.disabled_tools`.
  - Trim `url`/`command` strings; non-empty command -> stdio server with `args` mapped via JS `String(...)` semantics for primitives (string/number/bool/null/array join) or `[]`, optional env; else non-empty url -> sse when `type === "sse"` or `transport === "sse"` else http, `args: []`, optional headers; otherwise skip.
  - Returns selections in insertion order of groups/entries.

## Tests

`libraryAssets.test.ts`: TS cases 4, Rust cases 4 matching:
1. `reads stdio and remote servers from every group` -> memory stdio (env TOKEN x) and search sse (headers X y), mcp disabled skipped, disabledTools empty.
2. `returns nothing for a missing or malformed library` -> missing temp path and array JSON both empty selection.
3. `keeps only the servers whose Marketplace scope matches the session` -> project-a memory only, disabledTools empty.
4. `reports the tools Marketplace turned off for the server` -> global memory server, disabledTools `{ memory: ["create_entities"] }`.

Verify:
```
cargo fmt --check
cargo clippy -p ortres-provider --all-targets -- -D warnings
cargo test -p ortres-provider server_library_assets   # 4 passed
```

## Self-check notes

- No placeholders/unwrap/expect/panic outside `#[cfg(test)]`; exact strings/keys (`mcp.json`, `mcpServers`, `mcp`, `servers`, `stdio`, `http`, `sse`, `disabled`, `type`, `transport`, `env`, `headers`, `command`, `args`, `url`).
- `LibraryMcpServer`/`LibraryMcpSelection` types are the TS interfaces (not contracts); `MarketplaceMcpSessionScope`/`MarketplaceMcpInstallation` reused from the #1910 port.

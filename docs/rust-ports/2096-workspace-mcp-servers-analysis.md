# 2096 X675 workspaceMcpServers analysis

Source: `packages/provider-cursor/src/server/workspaceMcpServers.ts` (177 lines, no TS test).
Target: `rust/crates/ortres-provider/src/provider_cursor/server_workspace_mcp_servers.rs` (provider-cursor modules live under `ortres-provider/src/provider_cursor/`; there is no `ortres-provider-cursor` crate).

## Dependency / import status

| Item | State |
|---|---|
| #1944 HostProcess | Merged (PR #3164): `host_process::environment()`, `home_directory()`, `platform()` exist. |
| `spawnAndCollect` from `provider-core/server/snapshotProbe.ts` (issue says covered by #1211/#1097) | **Not ported**: no `snapshot_probe` module / `spawn_and_collect` in `rust/crates/ortres-provider/src/provider_core/` (also noted in #2273 analysis). |
| `jsonc-parser` (`parseJsonc(..., allowTrailingComma: true)`, `errors.length === 0 ? value : null`) | **No Rust crate**: `serde_json` rejects comments and trailing commas; no jsonc crate in `rust/Cargo.toml` or `ortres-provider/Cargo.toml`; adding one needs crate approval (#967). |
| `@cursor/sdk` `McpServerConfig` | **Missing** contract/type in Rust; output mapping needs a decision. |
| Existing analysis | Already in `docs/rust-ports/2090-2099-cursor-grok-analysis.md` (open PR #3409). |

**Status: BLOCKED** — `cursorWorkspaceMcpServers` needs the unported `spawnAndCollect` helper, JSONC parsing (new crate or shared parser), and an output shape for `McpServerConfig`. Per #967 rules no Rust written; pure helpers remain unported because the entry function cannot be completed.

## Breakdown (when unblocked)

Declarations in scope → Rust mapping:
- Regex constants:
  - `PLACEHOLDER_PATTERN`: `\$\{(?:env:([A-Za-z_][A-Za-z0-9_]*)|([^:}]+)(?::-([^}]*))?)\}` (global) — `${env:NAME}` → env value or `""`; `${NAME}` → workspace var → environment name → fallback → original match; fallback `:-default`; unmatched stays literal.
  - `WORKSPACE_VARIABLE_PATTERN`: `\$\{(?:workspaceFolder|workspaceFolderBasename|userHome|pathSeparator|\/)\}`.
  - `WORKSPACE_PATH_PATTERN`: `^\$\{(?:workspaceFolder|userHome)\}[\\/]`.
  - `SCRIPT_INTERPRETERS`: `["node","bun","tsx","python","python3"]` (basename minus extension-level `.exe` case-insensitive, path stripped of directories).
- `StringRecord` = map of string→string; `CursorMcpFile` = `{ mcpServers: Record<name, StdioServer | RemoteServer> }` where Stdio has optional `type: "stdio"`, required `command`, optional `args: string[]`, `env: StringRecord`, `cwd`, `startupTimeoutSec: number`; Remote has optional `type: "http"|"sse"`, required `url`. `decodeCursorMcpFile` decodes to optional config; `decodeDisabledServers` parses JSON string array.
- `expand(value, resolve)`: recursive string / array / plain-object transform (object key order preserved).
- `needsWorkspaceExpansion(server)`: non-object/null → false; has own `envFile` or `enabledTools` → false; true when `command` or `cwd` matches `WORKSPACE_VARIABLE_PATTERN`, or `command` basename (strip dirs, strip `.exe` case-insensitive) is in `SCRIPT_INTERPRETERS` and `args[0]` is a string matching `WORKSPACE_PATH_PATTERN`.
- `cursorProjectSlug(projectRoot)`: replace `[^a-zA-Z0-9]` with `-`, collapse `-+`, trim leading/trailing `-`.
- `cursorWorkspaceMcpServers(cwd, environment, options{includeProject})`:
  - read JSONC file; parse errors → null; NotFound → skip; other read errors propagate (Effect catches only NotFound).
  - `projectRoot` from `git rev-parse --show-toplevel` cwd `cwd`; only `code == 0` uses trimmed stdout, otherwise `cwd`.
  - user config `~/.cursor/mcp.json`; project config `<projectRoot>/.cursor/mcp.json` first when `includeProject`.
  - `userHome` from HostProcess; `CURSOR_DATA_DIR` or `join(home, ".cursor")`; disabled names from `<data>/projects/<slug>/mcp-disabled.json` (NotFound → `[]`), lazily loaded once.
  - variables map: `workspaceFolder` projectRoot, `workspaceFolderBasename` basename, `userHome`, `pathSeparator` and `/` = `path.sep`.
  - expand before validating (`"type": "${env:TYPE}"` valid); skip None config; iterate decoded `config.value.mcpServers`, skip seen names, plugin- prefix always skipped for inline expansion, check `rawServers[name]` for workspace expansion, skip disabled, add `{ ...server, cwd: server.cwd ?? projectRoot }`.
  - input precedence: project first then user; duplicate server name first wins; plugin definitions take precedence in SDK (inline never overrides `plugin-`).

## Tests

No TS test (`workspaceMcpServers.test.ts` absent). Planned branch tests (once unblocked): placeholder grammar (`${env:NAME}`, `${NAME}`, `${NAME:-default}`, missing env → `""`, unmatched stays), workspace variables + pathSeparator, recursive expand arrays/objects, `needsWorkspaceExpansion` (envFile/enabledTools exclusions, script interpreters with args[0] path, `.exe`, non-script args label ignored), `cursorProjectSlug`, JSONC comment/trailing-comma handling, project vs user precedence + duplicate skip, plugin- skip, disabled list JSON + NotFound, git root success/failure fallback, includeProject=false.

TS cases: 0, Rust cases: 0 (blocked).

## Unblocking

1. Port `spawnAndCollect` (snapshotProbe) or use an existing Rust process collector helper.
2. Decide JSONC parsing: add an approved jsonc crate or extend `ortres-shared` with a JSONC stripper/parser.
3. Decide Rust shape for `McpServerConfig` output (serde_json::Value or contracts type).

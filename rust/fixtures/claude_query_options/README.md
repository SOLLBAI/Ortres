# claude_query_options goldens

Node's real `makeClaudeQueryOptions` (`apps/server/src/orchestration-v2/Adapters/ClaudeAdapterV2.ts`)
and `compileClaudeModelSelection` (`apps/server/src/claudeModelOptions.ts`, bundled catalog) on
the fake inputs of `scenarios.json`. No CLI runs and no file is read: the adapter reads the
`--append-system-prompt-file` text and `--settings` before this call, so the scenarios pass them in
as `appendSystemPromptFileText` and `sdkSettings`.

A callback in an input is `true`. In `node.ndjson` a callback is `true` again and a hook group's
`hooks` is its `hookCount`, as `rust/fixtures/claude_launch/scenarios.json` writes options, so the
recorded options also feed `build_claude_launch`. Each line also holds the compiled selection
(`apiModelId`, `effort`, `settings`, `pinnedAlias`), which the Rust test passes in.

| Scenario | Covers |
|---|---|
| `minimal` | new session, default preset tools, thinking summaries |
| `everything` | resume, title, workspace folders (names with `<>`, a newline, U+2028, backticks, an empty and a long name; a path with `<>` and a tab), extra roots, attachments, `--add-dir`/`--plugin-dir` forms, `--append-system-prompt` with a `--` value plus file text with CRLF, `--settings` folded, array-index and other extra args, auto-compact window, tool search override, sdk settings merged under the selection, T3 MCP with device tools, every callback |
| `settings-path-and-skip` | a settings path replaced by selection settings, bare `--dangerously-skip-permissions`, `--thinking-display omitted`, a bare `--plugin-dir`, no cwd |
| `no-thinking-path-kept` | thinking off, `--permission-mode` beats `--dangerously-skip-permissions=false`, device tools without T3 MCP (no hook), `onStop` |
| `compact-window-on-path` | an auto-compact window over a settings path |
| `many-folders` | 40 folders over the 3,600-byte budget (`Not listed`) |
| `workspace-without-cwd` | a custom model, a workspace without cwd, `--append-system-prompt=` (empty), `--thinking-display shown` |
| `settings-path-kept` | a settings path kept as is with thinking on, `--permission-mode=` (empty), a bare `--thinking-display`, T3 MCP without device tools |

## Recording

From a directory whose `node_modules` is a checkout's `apps/server/node_modules` (a junction):

```sh
ORTRES_SRC=file:///<checkout>/apps/server/src/ node record.mts scenarios.json \
  | grep '^{"name"' > node.ndjson
```

Recorded with Node 24.21 on Windows from `c36f8ba2a`.

## `runtime_query_policy.ndjson`

`claudeRuntimeQueryPolicyForRuntimePolicy` (exported from `ClaudeAdapterV2.ts`) over a grid of
runtime policies (interaction mode, approval policy, runtime mode, sandbox policy) and bypass
availabilities, one `{ runtimePolicy, availability?, output }` line per case. From the same kind
of scratch directory:

```sh
ORTRES_SRC=file:///<checkout>/apps/server/src/ node runtime_query_policy.mts > runtime_query_policy.ndjson
```

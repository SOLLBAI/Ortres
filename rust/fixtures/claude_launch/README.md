# Claude Agent SDK launch goldens

`node.ndjson` records what `@anthropic-ai/claude-agent-sdk` 0.3.321 `query()` does with each
`scenarios.json` options object before the CLI answers. For each scenario it holds:

- the `spawnClaudeCodeProcess` options: `command`, `args`, `cwd`, and `env`, sorted by key;
- the first stdin frame, the `initialize` `control_request`, both as `request` and as
  `requestJson` (`JSON.stringify` of the request, so key order and string escapes are compared too).

When `query()` throws, the scenario records only the error message.

The scenarios mark callbacks as follows:
- `canUseTool: true` and `onUserDialog: true` become stub functions;
- each hook matcher's `hookCount` becomes that many stub callbacks.

The recorder installs `spawnClaudeCodeProcess`, as `ClaudeAdapterV2` does, and hands back a fake
child process, so no CLI runs. The prompt is a stream that never yields, as in the adapter. The
values are fake.

The `bundled-resume` case is not recorded. Without `pathToClaudeCodeExecutable`, the SDK needs its
optional native package, which is not installed here. The adapter always installs
`spawnClaudeCodeProcess`, so `--await-initialize` and `--debug-file` never apply anyway.

Re-record (read-only, from any directory):

```
node record.mjs "file:///<checkout>/apps/server/node_modules/@anthropic-ai/claude-agent-sdk/sdk.mjs" scenarios.json node.ndjson
```

`crates/ortres-provider/src/claude_launch_tests.rs` replays every scenario through
`build_claude_launch` and compares byte for byte.

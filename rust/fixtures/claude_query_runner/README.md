# claude_query_runner goldens

Node's real `readClaudeLaunchArgSettings`, `claudeHistoryEndsOnFailedRequest` and
`claudeResumeSessionAt` (`apps/server/src/orchestration-v2/Adapters/ClaudeAdapterV2.ts`) on the fake
inputs of `scenarios.json`. No CLI runs.

- `files` are written under a fresh temporary root: `home/` is the home directory (`~`), `project/`
  the thread's cwd. `{root}` in a launch argument is that root with `/` separators.
- Each `settings` line of `node.ndjson` holds the decoded object or the error message. Paths are
  written with the root as `<root>` and `/` separators, so the Rust test compares on any platform.
- Each `history` line holds `claudeHistoryEndsOnFailedRequest` and
  `claudeResumeSessionAt(history) ?? resumeSessionAt` for the history up to `resumeSessionAt`, as
  the query runner's open cuts it.

`readClaudeAppendSystemPromptFile` is not exported, so its cases are unit tests in
`claude_query_runner_tests.rs`, written from its source.

## Recording

From a directory whose `node_modules` is a checkout's `apps/server/node_modules` (a junction),
holding copies of `record.mts` and `scenarios.json`:

```sh
ORTRES_SRC=file:///<checkout>/apps/server/src/ node record.mts scenarios.json > node.ndjson
```

Remove the junction afterwards (`rmdir`, which leaves its target alone).

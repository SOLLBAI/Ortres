# claude_session_runtime goldens

The `ProviderAdapterV2Event`s the **real TS Claude adapter** (`ClaudeAdapterV2.ts`) emits when it
replays CLI transcripts that are already in the repo
(`apps/server/src/orchestration-v2/testkit/fixtures/<name>/claude_transcript.ndjson`). No CLI runs
and no account is used: the transcripts drive the adapter through the testkit's fake query runner.

Each `<name>.ndjson` line is either

- `{"call": "startTurn" | "interruptTurn", "input": ...}`: the input orchestration passed to the
  adapter (the replay's temporary cwd is written as `<cwd>`), or
- `{"event": ...}`: one event, in emission order.

The first line is `{"call": "openSession", "input": ...}`: the session record the adapter built,
which its `provider_session.updated` events (the startup phase) re-emit. `golden.mjs` replaces the
replay's temporary cwd with `<cwd>` in every line.

`claude_session_runtime_tests.rs` walks the same transcript the way the replay query runner does
(`query.open` starts a process, `prompt.offer` starts the next recorded turn, `query.interrupt`
interrupts it, inbound frames are SDK messages, `runtime_exit` ends the process), feeds the
recorded inputs to `ClaudeSessionRuntime`, and asserts the same event list. Timestamps come from
each side's clock, so ISO timestamps are compared as `<time>`; ids are compared exactly (the Rust
runtime derives them from the same inputs).

## Recording

From a scratch directory outside the repo whose `node_modules` is a junction to a checkout's
`apps/server/node_modules`, holding copies of `record.mts` and `golden.mjs`:

```sh
ORTRES_SRC=file:///<checkout>/apps/server/src/ node record.mts \
  simple multi_turn turn_interrupt turn_interrupt_mid_tool claude_result_is_error \
  tool_call_read_only > out.tsv
ORTRES_SRC=file:///<checkout>/apps/server/src/ node record.mts \
  queued_turn tool_call_workspace_never web_search turn_interrupt_restart claude_idle_resume \
  multi_turn_restart > out2.tsv
ORTRES_SRC=file:///<checkout>/apps/server/src/ node record.mts \
  tool_call_read_only_on_request tool_call_restricted_granular tool_call_denied_write \
  command_output_streaming claude_mcp_tool_presentation > out3.tsv
ORTRES_SRC=file:///<checkout>/apps/server/src/ node record.mts thread_rollback usage_limit message_steering > out4.tsv
ORTRES_SRC=file:///<checkout>/apps/server/src/ node record.mts \
  subagent claude_nested_subagent_model claude_compact_after_peer_turn \
  claude_compact_after_peer_turn_no_echo > out5.tsv
node golden.mjs out.tsv <repo>/rust/fixtures/claude_session_runtime
node golden.mjs out2.tsv <repo>/rust/fixtures/claude_session_runtime
node golden.mjs out3.tsv <repo>/rust/fixtures/claude_session_runtime
node golden.mjs out4.tsv <repo>/rust/fixtures/claude_session_runtime
node golden.mjs out5.tsv <repo>/rust/fixtures/claude_session_runtime
```

`compactThread` (startTurn with the `/compact` prompt) is logged under its own name; the replay
starts it like startTurn. A continuation turn has no `prompt.offer` in the transcript: the replay
starts the next recorded turn whose message is provider-created once the runtime has asked for a
continuation and no turn is active.

`respondToRuntimeRequest` calls are logged too: the replay answers the transcript's
`permission.request` frames with them, and checks the permission result against the transcript's
`permission.response`. The TS harness seeds its random source per fixture, so the UUID at the end of
each runtime request id is the same in every golden; the Rust test host returns it.

`record.mts` runs `runReplayFixture` (`ProviderReplayFixtures.ts`) with
`ClaudeOrchestratorReplayHarness`, wrapping its adapter registry layer so every Claude session's
`events` stream is tapped and its turn calls are logged. Remove the junction afterwards (`rmdir`,
which leaves its target alone).

Recorded on Windows with Node 24.21. `claude_result_is_error` ends with an unrelated assertion of
the TS fixture test (`expected 'missing' to equal 'ready'`, a checkpoint check after the run on this
machine); every adapter event is emitted before it. `command_output_streaming` likewise ends with the fixture test's own
`the running command must stream its output` assertion: the CLI's live output file is not read on
this machine (and task output tails are not ported). The adapter events before it are recorded
as they were emitted.

# Projection run payload goldens

Recorded from Node for `rust/crates/ortres-store/src/projection_run_payloads.rs` (O49b, #3096).

- `cases.json`: `{ schema, name, payload }` entries, where `payload` is a stored `payload_json`
  text and `schema` names the decode `ProjectionStore` runs on it: `run`
  (`OrchestrationV2RunJson`), `run_attempt` (`OrchestrationV2RunAttemptJson`), `node`
  (`OrchestrationV2ExecutionNodeJson`), `subagent` (`OrchestrationV2SubagentJson`), `message`
  (`OrchestrationV2ConversationMessageJson`) or `plan` (`OrchestrationV2PlanArtifact`).
- `expected.json`: for each case name, the compact `JSON.stringify` text of
  `Schema.decodeUnknownExit(Schema.fromJsonString(<schema>))` followed by
  `Schema.encodeSync(Schema.toCodecJson(<type schema>))`, or `null` when Node's decode fails. The
  generator also checks that encoding with the stored schema itself gives the same text.

`generate.mts` writes both files; its header says how to run it. The cases are built by the
script, never written by hand. The Rust tests list the few cases they hand back to Node on purpose.

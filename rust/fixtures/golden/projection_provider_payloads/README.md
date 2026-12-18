# Projection provider payload goldens

Recorded from Node for `rust/crates/ortres-store/src/projection_provider_payloads.rs` (O49c,
#3097).

- `cases.json`: `{ schema, name, payload }` entries, where `payload` is a stored `payload_json`
  text and `schema` names the decode `ProjectionStore` runs on it: `provider_session`
  (`OrchestrationV2ProviderSessionJson`), `provider_thread` (`OrchestrationV2ProviderThreadJson`),
  `provider_turn` (`OrchestrationV2ProviderTurnJson`), `runtime_request`
  (`OrchestrationV2RuntimeRequestJson`), `checkpoint_scope` (`OrchestrationV2CheckpointScopeJson`),
  `checkpoint` (`OrchestrationV2CheckpointJson`), `context_handoff`
  (`OrchestrationV2ContextHandoffJson`) or `context_transfer` (`OrchestrationV2ContextTransferJson`).
- `expected.json`: for each case name, the compact `JSON.stringify` text of
  `Schema.decodeUnknownExit(Schema.fromJsonString(<schema>))` followed by
  `Schema.encodeSync(Schema.toCodecJson(<type schema>))`, or `null` when Node's decode fails. The
  generator also checks that encoding with the stored schema itself gives the same text.

`generate.mts` writes both files; its header says how to run it. The cases are built by the
script, never written by hand. The Rust tests list the few cases they hand back to Node on purpose.

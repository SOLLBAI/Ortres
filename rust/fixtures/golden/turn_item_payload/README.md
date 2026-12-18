# Turn item payload goldens

Recorded from Node for `rust/crates/ortres-store/src/turn_item_payload.rs` (O49a, #3095).

- `cases.json`: `{ name, payload }` pairs, where `payload` is a stored
  `orchestration_v2_projection_turn_items.payload_json` text.
- `expected.json`: for each case name, the compact `JSON.stringify` text of
  `Schema.decodeUnknownExit(Schema.fromJsonString(OrchestrationV2TurnItemJson))` followed by
  `Schema.encodeSync(Schema.toCodecJson(OrchestrationV2TurnItem))`, or `null` when Node's decode
  fails. The generator also checks that encoding with `OrchestrationV2TurnItemJson` gives the same
  text.

`generate.mts` writes both files; its header says how to run it. The cases are built by the
script, never written by hand. The Rust test lists the few cases it hands back to Node on purpose.

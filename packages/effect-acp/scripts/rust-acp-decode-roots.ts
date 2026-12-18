// The ACP wire decoders Ortres reads, by name, for the Rust port (rust/schema/acp-decode.json).
// `CompatAgentRpcs` / `CompatClientRpcs` are imported as they are. The decoders below are private
// to protocol.ts, client.ts and AntigravityProtocol.ts, so they are repeated here verbatim; keep
// them in step with those files.
import * as Schema from "effect/Schema";

import * as AcpSchemaV1 from "../src/_generated/schema-v1.gen.ts";
import * as AcpSchemaV2 from "../src/_generated/schema.gen.ts";
import * as AcpRpcs from "../src/rpc.ts";
import * as AcpSchema from "../src/schema.ts";

// protocol.ts `decodeSessionUpdate`.
const SessionUpdateNotification = Schema.Union([
  // Claude ACP v2 reports prompt failures on idle; alpha.3 omits that field.
  Schema.Struct({
    ...AcpSchema.UpdateSessionNotification.fields,
    update: Schema.Struct({
      sessionUpdate: Schema.Literal("state_update"),
      state: Schema.Literal("idle"),
      stopReason: Schema.optionalKey(Schema.NullOr(AcpSchema.StopReason)),
      usage: Schema.optionalKey(Schema.NullOr(AcpSchema.Usage)),
      error: Schema.optionalKey(Schema.NullOr(AcpSchema.Error)),
      _meta: AcpSchema.UpdateSessionNotification.fields._meta,
    }),
  }),
  // fx reports command cancellation outside ACP's standard tool fields.
  Schema.Struct({
    ...AcpSchemaV1.SessionNotification.fields,
    update: Schema.Struct({
      ...AcpSchemaV1.ToolCallUpdate.fields,
      sessionUpdate: Schema.Literals(["tool_call", "tool_call_update"]),
      command_result: Schema.Json,
    }),
  }),
  AcpSchema.UpdateSessionNotification,
  AcpSchemaV1.SessionNotification,
]);

// client.ts `decodeNoticeUpdate`.
const NoticeUpdate = Schema.Struct({
  sessionUpdate: Schema.Literal("notice"),
  severity: Schema.String,
  title: Schema.NonEmptyString,
  description: Schema.optionalKey(Schema.NullOr(Schema.String)),
  _meta: Schema.optionalKey(Schema.NullOr(Schema.Record(Schema.String, Schema.Json))),
});

export const roots: ReadonlyArray<readonly [name: string, schema: Schema.Top]> = [
  ["session_update", SessionUpdateNotification],
  // protocol.ts `decodeElicitationComplete`.
  ["elicitation_complete", AcpSchema.CompleteElicitationNotification],
  // client.ts `decodeElicitationRequest`.
  [
    "elicitation_request",
    Schema.Union([AcpSchemaV2.CreateElicitationRequest, AcpSchemaV1.CreateElicitationRequest]),
  ],
  ["notice_update", NoticeUpdate],
  // client.ts `decodeMessageMcpNotification`.
  ["message_mcp_notification", AcpSchemaV2.MessageMcpNotification],
  // AntigravityProtocol.ts `decodeToolCallContent` (effect-acp/schema-v1 `ToolCallContent`).
  ["tool_call_content_v1", AcpSchemaV1.ToolCallContent],
  ["error_v2", AcpSchemaV2.Error],
  ["error_v1", AcpSchemaV1.Error],
  // What the client reads back from the agent: each agent method's result.
  ...[...AcpRpcs.CompatAgentRpcs.requests].map(
    ([method, rpc]) => [`response:${method}`, rpc.successSchema] as const,
  ),
  // What the agent sends the client: each client method's params.
  ...[...AcpRpcs.CompatClientRpcs.requests].map(
    ([method, rpc]) => [`request:${method}`, rpc.payloadSchema] as const,
  ),
];

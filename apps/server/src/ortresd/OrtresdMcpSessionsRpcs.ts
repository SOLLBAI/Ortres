import { ThreadId } from "@ortres/contracts";
import * as Schema from "effect/Schema";
import { Rpc, RpcGroup } from "effect/rpc";

const HtmlReference = Schema.Struct({
  attachmentId: Schema.String,
  title: Schema.String,
  height: Schema.Number,
  heights: Schema.optionalKey(Schema.Array(Schema.Tuple([Schema.Number, Schema.Number]))),
});

/**
 * What the tools of `/mcp` did, for the agent sessions ortresd runs: see OrtresdMcpSessions.ts.
 * The payloads hold the agent's own text: never log one.
 */
export class OrtresdMcpSessionsRpcs extends RpcGroup.make(
  Rpc.make("internal.mcpSessions.recordHtmlRender", {
    payload: {
      threadId: ThreadId,
      html: Schema.String,
      path: Schema.optionalKey(Schema.String),
      title: Schema.String,
      height: Schema.Number,
      reference: HtmlReference,
    },
    success: Schema.Null,
  }),
  // Whether the page was still there.
  Rpc.make("internal.mcpSessions.takeHtmlRender", {
    payload: { threadId: ThreadId, reference: HtmlReference },
    success: Schema.Boolean,
  }),
  Rpc.make("internal.mcpSessions.toolResultEpoch", {
    payload: { threadId: ThreadId },
    success: Schema.Int,
  }),
  Rpc.make("internal.mcpSessions.recordToolResult", {
    payload: {
      threadId: ThreadId,
      toolName: Schema.String,
      input: Schema.Unknown,
      output: Schema.Unknown,
      providerSessionId: Schema.optionalKey(Schema.String),
      epoch: Schema.optionalKey(Schema.Int),
    },
    success: Schema.Null,
  }),
) {}

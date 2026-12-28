import {
  PreviewAdjustInput,
  PreviewCloseInput,
  PreviewError,
  PreviewEvent,
  PreviewListInput,
  PreviewListResult,
  PreviewOpenInput,
  PreviewReportStatusInput,
  PreviewResizeInput,
  PreviewSessionSnapshot,
  PreviewTabId,
  ThreadId,
} from "@ortres/contracts";
import * as Schema from "effect/Schema";
import { Rpc, RpcGroup } from "effect/rpc";

const Tab = { threadId: ThreadId, tabId: PreviewTabId };
const change = { success: Schema.Null, error: PreviewError };

/** The preview sessions, which ortresd holds: see OrtresdPreviews.ts. */
export class OrtresdPreviewsRpcs extends RpcGroup.make(
  // `open` in two steps: the session exists only once `publishOpen` has it.
  Rpc.make("internal.preview.prepareOpen", {
    payload: { ...PreviewOpenInput.fields, automationOwner: Schema.optionalKey(Schema.String) },
    success: PreviewSessionSnapshot,
    error: PreviewError,
  }),
  Rpc.make("internal.preview.publishOpen", {
    payload: { snapshot: PreviewSessionSnapshot },
    success: Schema.Null,
  }),
  Rpc.make("internal.preview.reportStatus", {
    payload: {
      ...PreviewReportStatusInput.fields,
      serverControlled: Schema.optionalKey(Schema.Boolean),
    },
    ...change,
  }),
  Rpc.make("internal.preview.markHeadless", { payload: Tab, ...change }),
  Rpc.make("internal.preview.announce", { payload: Tab, ...change }),
  Rpc.make("internal.preview.requestReveal", {
    payload: { ...Tab, force: Schema.Boolean },
    ...change,
  }),
  Rpc.make("internal.preview.resize", {
    payload: PreviewResizeInput,
    success: PreviewSessionSnapshot,
    error: PreviewError,
  }),
  Rpc.make("internal.preview.adjust", {
    payload: PreviewAdjustInput,
    success: PreviewSessionSnapshot,
    error: PreviewError,
  }),
  Rpc.make("internal.preview.close", { payload: PreviewCloseInput, ...change }),
  Rpc.make("internal.preview.list", { payload: PreviewListInput, success: PreviewListResult }),
  Rpc.make("internal.preview.events", {
    // `null` once subscribed, then the events.
    success: Schema.NullOr(PreviewEvent),
    stream: true,
  }),
) {}

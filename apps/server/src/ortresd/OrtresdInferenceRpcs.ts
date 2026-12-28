import {
  InferenceImageCheckInput,
  InferenceImageCheckResult,
  InferenceRequestPurpose,
  InferenceServerId,
  InferenceServerSnapshot,
  ThreadId,
} from "@ortres/contracts";
import * as Schema from "effect/Schema";
import { Rpc, RpcGroup } from "effect/rpc";

const Snapshots = Schema.Array(InferenceServerSnapshot);

/** The state of the model servers, which ortresd owns: see OrtresdInference.ts. */
export class OrtresdInferenceRpcs extends RpcGroup.make(
  // Holds the servers' API keys: never log this payload.
  Rpc.make("internal.inference.settings", {
    payload: { cacheDir: Schema.String, settings: Schema.Unknown },
    success: Schema.Null,
  }),
  Rpc.make("internal.inference.current", { success: Snapshots }),
  Rpc.make("internal.inference.refresh", {
    payload: { id: Schema.optionalKey(InferenceServerId) },
    success: Snapshots,
  }),
  Rpc.make("internal.inference.changes", { success: Snapshots, stream: true }),
  Rpc.make("internal.inference.checkImages", {
    payload: InferenceImageCheckInput,
    success: InferenceImageCheckResult,
  }),
  /** One null once the ticket has a slot, which is free again when the stream ends. */
  Rpc.make("internal.inference.admit", {
    payload: {
      serverId: InferenceServerId,
      purpose: InferenceRequestPurpose,
      threadId: Schema.optionalKey(ThreadId),
    },
    success: Schema.Null,
    error: Schema.TaggedStruct("InferenceAdmissionError", {
      reason: Schema.Literals(["queue_full", "timed_out"]),
      message: Schema.String,
    }),
    stream: true,
  }),
) {}

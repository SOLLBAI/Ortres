/** The `internal.resources.*` methods of ortresd: see OrtresdResourceMonitor.ts. */
import {
  DesktopHostSnapshot,
  NonNegativeInt,
  ResourceMonitorHistory,
  ResourceMonitorHistoryBucket,
  ResourceMonitorHistoryInput,
  ResourceMonitorProcessTableEntry,
  ResourceMonitorRetryResult,
  ResourceMonitorSnapshot,
  ResourceMonitorSourceStatus,
} from "@ortres/contracts";
import * as Schema from "effect/Schema";
import { Rpc, RpcGroup } from "effect/rpc";

const DesktopHealth = Schema.Struct({
  status: ResourceMonitorSourceStatus,
  lastSampleAt: Schema.NullOr(Schema.String),
  lastError: Schema.NullOr(Schema.String),
});

const AttributionDelta = Schema.Struct({
  component: Schema.String,
  operation: Schema.String,
  logicalReadBytes: NonNegativeInt,
  logicalWriteBytes: NonNegativeInt,
  count: NonNegativeInt,
  durationMs: NonNegativeInt,
});

export class OrtresdResourceRpcs extends RpcGroup.make(
  /** The sampler lives while this stream is open. */
  Rpc.make("internal.resources.run", {
    payload: { rootPid: NonNegativeInt, binaryPath: Schema.String, desktopHealth: DesktopHealth },
    success: Schema.Struct({ ready: Schema.Literal(true) }),
    stream: true,
  }),
  Rpc.make("internal.resources.subscribe", { success: ResourceMonitorSnapshot, stream: true }),
  Rpc.make("internal.resources.latest", { success: ResourceMonitorSnapshot }),
  Rpc.make("internal.resources.refresh", {
    success: Schema.Union([
      Schema.Struct({ snapshot: ResourceMonitorSnapshot }),
      Schema.Struct({ error: Schema.String }),
    ]),
  }),
  Rpc.make("internal.resources.history", {
    payload: ResourceMonitorHistoryInput,
    success: Schema.Struct({
      history: ResourceMonitorHistory,
      legacyBackendBuckets: Schema.Array(ResourceMonitorHistoryBucket),
    }),
  }),
  Rpc.make("internal.resources.retry", { success: ResourceMonitorRetryResult }),
  Rpc.make("internal.resources.processTable", {
    success: Schema.Union([
      Schema.Struct({ processes: Schema.Array(ResourceMonitorProcessTableEntry) }),
      Schema.Struct({ error: Schema.String }),
    ]),
  }),
  Rpc.make("internal.resources.attribute", {
    payload: { entries: Schema.Array(AttributionDelta) },
    success: Schema.Null,
  }),
  Rpc.make("internal.resources.desktop", {
    payload: { snapshot: Schema.optionalKey(DesktopHostSnapshot), health: DesktopHealth },
    success: Schema.Null,
  }),
) {}

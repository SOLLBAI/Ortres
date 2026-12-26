import type {
  HostPowerSnapshot,
  ResourceMonitorAggregate,
  ResourceMonitorHealth,
  ResourceMonitorHistory,
  ResourceMonitorHistoryBucket,
  ResourceMonitorHistoryInput,
  ResourceMonitorRetryResult,
  ResourceMonitorSnapshot,
} from "@ortres/contracts";
import * as Context from "effect/Context";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
import type * as Scope from "effect/Scope";
import type * as Stream from "effect/Stream";

import type * as DesktopHostChannel from "./DesktopHostChannel.ts";
import type * as ResourceAttribution from "./ResourceAttribution.ts";

export type ResourceMonitorHistoryWithLegacyBuckets = ResourceMonitorHistory & {
  readonly legacyBackendBuckets?: ReadonlyArray<ResourceMonitorHistoryBucket>;
};

export class ResourceMonitorRefreshFailed extends Schema.TaggedError<ResourceMonitorRefreshFailed>()(
  "ResourceMonitorRefreshFailed",
  {
    operation: Schema.String,
    cause: Schema.Defect(),
  },
) {
  override get message(): string {
    return `Resource monitoring operation '${this.operation}' failed.`;
  }
}

/** ortresd samples the processes; see OrtresdResourceMonitor.ts. */
export class ResourceMonitor extends Context.Service<
  ResourceMonitor,
  {
    readonly latest: Effect.Effect<ResourceMonitorSnapshot>;
    readonly changes: Stream.Stream<ResourceMonitorSnapshot>;
    readonly subscribe: Effect.Effect<
      {
        readonly latest: ResourceMonitorSnapshot;
        readonly changes: Stream.Stream<ResourceMonitorSnapshot>;
      },
      never,
      Scope.Scope
    >;
    readonly readHistory: (
      input: ResourceMonitorHistoryInput,
    ) => Effect.Effect<ResourceMonitorHistoryWithLegacyBuckets>;
    readonly refresh: Effect.Effect<ResourceMonitorSnapshot, ResourceMonitorRefreshFailed>;
    readonly retry: Effect.Effect<ResourceMonitorRetryResult>;
  }
>()("ortres/resourceMonitor/ResourceMonitor") {}

const SAMPLE_INTERVAL_MS = 1_000;

const NOTHING: ResourceMonitorAggregate = {
  processCount: 0,
  currentCpuPercent: 0,
  cpuTimeMs: 0,
  currentRssBytes: 0,
  peakRssBytes: 0,
  ioReadBytes: 0,
  ioWriteBytes: 0,
  ioReadBytesPerSecond: 0,
  ioWriteBytesPerSecond: 0,
  processStarts: 0,
  processExits: 0,
};
const NO_GROUPS = { backend: NOTHING, electron: NOTHING, monitor: NOTHING, allT3: NOTHING };

function unknownPower(updatedAt: DateTime.Utc): HostPowerSnapshot {
  return {
    source: "unknown",
    idle: "unknown",
    idleSeconds: null,
    locked: "unknown",
    suspended: false,
    onBattery: "unknown",
    lowPowerMode: "unknown",
    thermalState: "unknown",
    stale: true,
    updatedAt,
  };
}

/** The monitor while nothing samples. It still has what the desktop app reports of the host. */
export const makeUnavailable = (input: {
  readonly desktop: DesktopHostChannel.DesktopHostChannel["Service"];
  readonly attribution: ResourceAttribution.ResourceAttribution["Service"];
  readonly reason: Effect.Effect<string>;
}): Pick<ResourceMonitor["Service"], "latest" | "readHistory" | "refresh" | "retry"> => {
  const health = Effect.gen(function* () {
    const desktop = yield* input.desktop.health;
    return {
      native: {
        status: "unavailable",
        lastSampleAt: Option.none(),
        lastError: Option.some(yield* input.reason),
      },
      desktop: {
        status: desktop.status,
        lastSampleAt: desktop.lastSampleAt,
        lastError: desktop.lastError,
      },
      sidecarVersion: Option.none(),
      sidecarPid: Option.none(),
      restartCount: 0,
      collectionDurationMicros: 0,
      scannedProcessCount: 0,
      retainedProcessCount: 0,
      inaccessibleProcessCount: 0,
    } satisfies ResourceMonitorHealth;
  });
  const latest = Effect.gen(function* () {
    const readAt = yield* DateTime.now;
    const desktop = yield* input.desktop.latest;
    return {
      readAt,
      sampleIntervalMs: SAMPLE_INTERVAL_MS,
      processes: [],
      groups: NO_GROUPS,
      power: Option.match(desktop, {
        onNone: () => unknownPower(readAt),
        onSome: (snapshot) => snapshot.power,
      }),
      speedLimitPercent: Option.flatMap(desktop, (snapshot) => snapshot.speedLimitPercent),
      attribution: yield* input.attribution.snapshot,
      health: yield* health,
    } satisfies ResourceMonitorSnapshot;
  });
  return {
    latest,
    readHistory: Effect.fn("ResourceMonitor.unavailable.readHistory")(function* (range) {
      return {
        readAt: yield* DateTime.now,
        ...range,
        sampleIntervalMs: SAMPLE_INTERVAL_MS,
        retainedSampleCount: 0,
        buckets: [],
        topProcesses: [],
        health: yield* health,
      };
    }),
    refresh: Effect.flatMap(input.reason, (cause) =>
      Effect.fail(new ResourceMonitorRefreshFailed({ operation: "refresh", cause })),
    ),
    retry: Effect.map(latest, (snapshot) => ({ accepted: false, snapshot })),
  };
};

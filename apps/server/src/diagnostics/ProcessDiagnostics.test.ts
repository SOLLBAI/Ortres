import { describe, expect, it } from "@effect/vitest";
import type { ResourceMonitorProcess } from "@ortres/contracts";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";

import * as DesktopHostChannel from "../resourceMonitor/DesktopHostChannel.ts";
import * as ResourceAttribution from "../resourceMonitor/ResourceAttribution.ts";
import * as ResourceMonitor from "../resourceMonitor/ResourceMonitor.ts";
import * as ProcessDiagnostics from "./ProcessDiagnostics.ts";

// ProcessDiagnostics treats process.pid as the server, so the fixture PID is an
// offset from it. A fixed PID collides whenever the test worker is assigned it.
const SERVER_PID = process.pid;
const CHILD_PID = SERVER_PID + 1;
const SAMPLED_AT = DateTime.makeUnsafe("2026-05-05T10:00:00.000Z");

const child = (
  fields: Pick<ResourceMonitorProcess, "category" | "command" | "ppid">,
): ResourceMonitorProcess => ({
  ...fields,
  identity: { pid: CHILD_PID, startTimeMs: 2_000 },
  childPids: [],
  depth: 1,
  name: fields.command,
  status: "Running",
  cpuPercent: 1.5,
  cpuTimeMs: 60,
  residentBytes: 2_048,
  peakResidentBytes: 2_048,
  virtualBytes: 4_096,
  ioReadBytes: 300,
  ioWriteBytes: 400,
  ioReadBytesPerSecond: 0,
  ioWriteBytesPerSecond: 0,
  ioSemantics: "storage",
  runTimeMs: 4_000,
  firstSeenAt: SAMPLED_AT,
  lastSeenAt: SAMPLED_AT,
});

/** A monitor whose last sample is `processes`; `refresh` reads it again unless it is `stale`. */
const layerMonitorFor = (processes: ReadonlyArray<ResourceMonitorProcess>, stale = false) =>
  Layer.effect(
    ResourceMonitor.ResourceMonitor,
    Effect.gen(function* () {
      const unavailable = ResourceMonitor.makeUnavailable({
        desktop: yield* DesktopHostChannel.DesktopHostChannel,
        attribution: yield* ResourceAttribution.ResourceAttribution,
        reason: Effect.succeed("collector unavailable"),
      });
      const latest = Effect.map(unavailable.latest, (snapshot) => ({ ...snapshot, processes }));
      return {
        ...(yield* ResourceMonitor.ResourceMonitor),
        latest,
        refresh: stale ? unavailable.refresh : latest,
      };
    }),
  ).pipe(
    Layer.provide(
      Layer.mergeAll(
        Layer.mock(ResourceMonitor.ResourceMonitor)({}),
        DesktopHostChannel.layerTest(),
        ResourceAttribution.layer,
      ),
    ),
  );

describe("ProcessDiagnostics", () => {
  it.effect("rejects stale process identities before signaling", () =>
    Effect.gen(function* () {
      const layerMonitor = layerMonitorFor([]);
      const layer = ProcessDiagnostics.layer.pipe(Layer.provide(layerMonitor));

      const result = yield* Effect.service(ProcessDiagnostics.ProcessDiagnostics).pipe(
        Effect.flatMap((processDiagnostics) =>
          processDiagnostics.signal({
            pid: CHILD_PID,
            startTimeMs: 2_000,
            signal: "SIGINT",
          }),
        ),
        Effect.provide(layer),
      );

      expect(result).toEqual({
        pid: CHILD_PID,
        signal: "SIGINT",
        signaled: false,
        message: Option.some(
          `Process ${CHILD_PID} no longer matches the selected process identity.`,
        ),
      });
    }),
  );

  it.effect("refuses to signal when a fresh identity check cannot be collected", () =>
    Effect.gen(function* () {
      const layerMonitor = layerMonitorFor(
        [child({ category: "provider-root", command: "codex app-server", ppid: SERVER_PID })],
        true,
      );
      const layer = ProcessDiagnostics.layer.pipe(Layer.provide(layerMonitor));

      const result = yield* Effect.service(ProcessDiagnostics.ProcessDiagnostics).pipe(
        Effect.flatMap((processDiagnostics) =>
          processDiagnostics.signal({
            pid: CHILD_PID,
            startTimeMs: 2_000,
            signal: "SIGINT",
          }),
        ),
        Effect.provide(layer),
      );

      expect(result).toEqual({
        pid: CHILD_PID,
        signal: "SIGINT",
        signaled: false,
        message: Option.some(
          `Could not refresh process ${CHILD_PID}; refusing to signal a stale identity.`,
        ),
      });
    }),
  );

  it.effect("rejects Electron processes as signal targets", () =>
    Effect.gen(function* () {
      const layerMonitor = layerMonitorFor([
        child({ category: "electron-main", command: "electron", ppid: 1 }),
      ]);
      const layer = ProcessDiagnostics.layer.pipe(Layer.provide(layerMonitor));

      const result = yield* Effect.service(ProcessDiagnostics.ProcessDiagnostics).pipe(
        Effect.flatMap((processDiagnostics) =>
          processDiagnostics.signal({
            pid: CHILD_PID,
            startTimeMs: 2_000,
            signal: "SIGKILL",
          }),
        ),
        Effect.provide(layer),
      );

      expect(result).toEqual({
        pid: CHILD_PID,
        signal: "SIGKILL",
        signaled: false,
        message: Option.some(`Process ${CHILD_PID} is not a signalable T3 backend descendant.`),
      });

      const diagnostics = yield* Effect.service(ProcessDiagnostics.ProcessDiagnostics).pipe(
        Effect.flatMap((processDiagnostics) => processDiagnostics.read),
        Effect.provide(layer),
      );
      expect(diagnostics.processes).toEqual([]);
      expect(diagnostics.processCount).toBe(0);
      expect(diagnostics.totalCpuPercent).toBe(0);
      expect(diagnostics.totalRssBytes).toBe(0);
    }),
  );
});

/**
 * What this server answers for one sample. ortresd's tests read the same file and must answer
 * the same (rust/crates/ortresd/src/resource_monitor/resource_monitor/bridge_tests.rs).
 */
import { assert, it } from "@effect/vitest";
import {
  ResourceMonitorHistory,
  ResourceMonitorRetryResult,
  ResourceMonitorSnapshotEvent,
  ServerProcessDiagnosticsResult,
  ServerProcessResourceHistoryResult,
  ServerSignalProcessResult,
} from "@ortres/contracts";
import * as Config from "effect/Config";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
import * as TestClock from "effect/testing/TestClock";
import * as NodeFileSystem from "@effect/platform-node/NodeFileSystem";

import * as ProcessDiagnostics from "../diagnostics/ProcessDiagnostics.ts";
import * as ProcessResourceMonitor from "../diagnostics/ProcessResourceMonitor.ts";
import * as DesktopHostChannel from "../resourceMonitor/DesktopHostChannel.ts";
import * as NativeMonitorClient from "../resourceMonitor/NativeMonitorClient.ts";
import * as ResourceAttribution from "../resourceMonitor/ResourceAttribution.ts";
import * as ResourceMonitor from "../resourceMonitor/ResourceMonitor.ts";

const FIXTURE = new URL(
  "../../../../rust/fixtures/golden/resource-monitor/node.json",
  import.meta.url,
).pathname.replace(/^\/([A-Za-z]:)/, "$1");

/** The server's pid in the fixture. No process is signalled: every case refuses. */
const SERVER_PID = 4_000_000;
const SAMPLED_AT = 1_777_975_200_000;

const sampled = (pid: number, ppid: number, name: string) => ({
  pid,
  ppid,
  startTimeMs: 2_000,
  runTimeMs: 4_000,
  name,
  command: name,
  status: "Running",
  cpuPercent: 1.5,
  cpuTimeMs: 60,
  residentBytes: 2_048,
  virtualBytes: 4_096,
  ioReadBytes: 300,
  ioWriteBytes: 400,
  ioSemantics: "storage" as const,
});

const sample: ResourceMonitorSnapshotEvent = {
  version: 3,
  type: "snapshot",
  sequence: 1,
  sampledAtUnixMs: SAMPLED_AT,
  collectionDurationMicros: 250,
  scannedProcessCount: 3,
  retainedProcessCount: 3,
  inaccessibleProcessCount: 0,
  processes: [
    sampled(SERVER_PID, 1, "node"),
    sampled(SERVER_PID + 1, SERVER_PID, "codex"),
    sampled(SERVER_PID + 2, SERVER_PID + 1, "rg"),
  ],
};

const layerMonitor = ResourceMonitor.layer.pipe(
  Layer.provide(
    Layer.mergeAll(
      NativeMonitorClient.layerTest({
        sampleNow: Effect.succeed({ generation: 0, snapshot: sample }),
        readHistory: () => Effect.succeed([sample]),
        retry: Effect.succeed(true),
        health: Effect.succeed({
          status: "healthy",
          hello: Option.none(),
          lastSampleAt: Option.some(DateTime.makeUnsafe(SAMPLED_AT)),
          lastError: Option.none(),
          restartCount: 0,
          sampleIntervalMs: 1_000,
        }),
      }),
      DesktopHostChannel.layerTest({
        health: Effect.succeed({
          status: "unavailable",
          lastSampleAt: Option.none(),
          lastError: Option.none(),
        }),
      }),
      ResourceAttribution.layer,
    ),
  ),
);

const encodeResourceMonitorHistory = Schema.encodeUnknownEffect(
  Schema.toCodecJson(ResourceMonitorHistory),
);
const encodeResourceMonitorRetryResult = Schema.encodeUnknownEffect(
  Schema.toCodecJson(ResourceMonitorRetryResult),
);
const encodeServerProcessDiagnosticsResult = Schema.encodeUnknownEffect(
  Schema.toCodecJson(ServerProcessDiagnosticsResult),
);
const encodeServerProcessResourceHistoryResult = Schema.encodeUnknownEffect(
  Schema.toCodecJson(ServerProcessResourceHistoryResult),
);
const encodeServerSignalProcessResult = Schema.encodeUnknownEffect(
  Schema.toCodecJson(ServerSignalProcessResult),
);

const answers = Effect.gen(function* () {
  const monitor = yield* ResourceMonitor.ResourceMonitor;
  const diagnostics = yield* ProcessDiagnostics.make();
  const history = yield* ProcessResourceMonitor.make();
  const window = { windowMs: 60_000, bucketMs: 60_000 };
  const signal = (pid: number, startTimeMs: number) =>
    Effect.flatMap(diagnostics.signal({ pid, startTimeMs, signal: "SIGINT" }), (result) =>
      encodeServerSignalProcessResult(result),
    );
  return {
    sample,
    getProcessDiagnostics: yield* encodeServerProcessDiagnosticsResult(yield* diagnostics.read),
    getProcessResourceHistory: yield* encodeServerProcessResourceHistoryResult(
      yield* history.readHistory(window),
    ),
    getResourceMonitorHistory: yield* encodeResourceMonitorHistory(
      yield* monitor.readHistory(window),
    ),
    retryResourceMonitor: yield* encodeResourceMonitorRetryResult(yield* monitor.retry),
    signalServer: yield* signal(SERVER_PID, 2_000),
    signalStale: yield* signal(SERVER_PID + 1, 1),
  };
});

/** `readAt` is the time of the call. */
const timeless = (value: unknown) =>
  JSON.parse(
    JSON.stringify(value, (key, entry: unknown) => (key === "readAt" ? "" : entry)),
  ) as unknown;

it.effect("answers the resource methods as recorded for ortresd", () =>
  Effect.gen(function* () {
    const pid = process.pid;
    yield* Effect.acquireRelease(
      Effect.sync(() => Object.defineProperty(process, "pid", { value: SERVER_PID })),
      () => Effect.sync(() => Object.defineProperty(process, "pid", { value: pid })),
    );
    // ortresd's test sets the same time: history keeps what falls in the window before it.
    yield* TestClock.setTime(SAMPLED_AT + 1_000);
    const actual = timeless(yield* answers.pipe(Effect.provide(layerMonitor)));
    const files = yield* FileSystem.FileSystem;
    if (yield* Config.withDefault(Config.Boolean("RECORD_GOLDEN"), false)) {
      yield* files.writeFileString(FIXTURE, `${JSON.stringify(actual, null, 2)}\n`);
    }
    assert.deepStrictEqual(actual, JSON.parse(yield* files.readFileString(FIXTURE)));
  }).pipe(Effect.provide(NodeFileSystem.layer)),
);

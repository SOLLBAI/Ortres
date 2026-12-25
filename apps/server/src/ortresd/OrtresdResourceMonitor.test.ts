import { assert, it } from "@effect/vitest";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Queue from "effect/Queue";
import * as Stream from "effect/Stream";
import { RpcClientDefect, RpcClientError } from "effect/rpc/RpcClientError";
import * as TestClock from "effect/testing/TestClock";

import * as DesktopHostChannel from "../resourceMonitor/DesktopHostChannel.ts";
import * as NativeMonitorClient from "../resourceMonitor/NativeMonitorClient.ts";
import * as ResourceAttribution from "../resourceMonitor/ResourceAttribution.ts";
import * as ResourceMonitor from "../resourceMonitor/ResourceMonitor.ts";
import * as ResourceMonitorBinary from "../resourceMonitor/ResourceMonitorBinary.ts";
import * as OrtresdResourceMonitor from "./OrtresdResourceMonitor.ts";

type Client = OrtresdResourceMonitor.OrtresdResourceClient["Service"];
type Attributed = Parameters<Client["internal.resources.attribute"]>[0];

const unreachable = Effect.die("ortresd is not reachable");

/** A fake ortresd: what a test does not answer fails as an unreachable one does. */
const fakeClient = (answers: Partial<Record<keyof Client, unknown>>) =>
  Layer.succeed(OrtresdResourceMonitor.OrtresdResourceClient, {
    "internal.resources.run": () => Stream.concat(Stream.succeed({ ready: true }), Stream.never),
    "internal.resources.subscribe": () => Stream.die("ortresd is not reachable"),
    "internal.resources.latest": () => unreachable,
    "internal.resources.refresh": () => unreachable,
    "internal.resources.history": () => unreachable,
    "internal.resources.retry": () => unreachable,
    "internal.resources.processTable": () => unreachable,
    "internal.resources.attribute": () => Effect.succeed(null),
    "internal.resources.desktop": () => Effect.succeed(null),
    ...answers,
  } as unknown as Client);

/** The sampler this server would run itself. */
const local = (built: { value: boolean }) =>
  Layer.effectDiscard(Effect.sync(() => (built.value = true))).pipe(
    Layer.merge(
      ResourceMonitor.layer.pipe(
        Layer.provideMerge(
          NativeMonitorClient.layerTest({
            processTable: Effect.succeed([{ pid: 1, ppid: 0, name: "local" }]),
          }),
        ),
        Layer.provide(DesktopHostChannel.layerTest()),
        Layer.provide(ResourceAttribution.layer),
      ),
    ),
  );

const services = (
  answers: Partial<Record<keyof Client, unknown>>,
  built = { value: false },
  demanded: Array<boolean> = [],
) =>
  OrtresdResourceMonitor.layerRemote(local(built)).pipe(
    Layer.provide(fakeClient(answers)),
    Layer.provideMerge(ResourceAttribution.layer),
    Layer.provide(
      Layer.mergeAll(
        DesktopHostChannel.layerTest({
          health: Effect.succeed({
            status: "stopped",
            lastSampleAt: Option.none(),
            lastError: Option.some("no desktop"),
          }),
          setDiagnosticsDemand: (enabled) => Effect.sync(() => void demanded.push(enabled)),
        }),
        Layer.succeed(ResourceMonitorBinary.ResourceMonitorBinary, {
          resolve: Effect.succeed("/monitor"),
        }),
      ),
    ),
  );

const processNames = Effect.flatMap(NativeMonitorClient.NativeMonitorClient, (client) =>
  Effect.map(client.processTable, (processes) => processes.map((process) => process.name)),
);

it.effect("has ortresd sample this process, and starts no sampler of its own", () =>
  Effect.gen(function* () {
    const built = { value: false };
    const started = yield* Deferred.make<unknown>();
    const names = yield* processNames.pipe(
      Effect.provide(
        services(
          {
            "internal.resources.run": (input: unknown) =>
              Stream.fromEffect(Deferred.succeed(started, input)).pipe(
                Stream.map(() => ({ ready: true })),
                Stream.concat(Stream.never),
              ),
            "internal.resources.processTable": () =>
              Effect.succeed({ processes: [{ pid: 2, ppid: 1, name: "ortresd's" }] }),
          },
          built,
        ),
      ),
    );
    assert.deepStrictEqual(names, ["ortresd's"]);
    assert.deepStrictEqual(yield* Deferred.await(started), {
      rootPid: process.pid,
      binaryPath: "/monitor",
      desktopHealth: { status: "stopped", lastSampleAt: null, lastError: "no desktop" },
    });
    assert.isFalse(built.value);
  }),
);

it.effect("uses its own sampler while ortresd cannot run one", () =>
  Effect.gen(function* () {
    const names = yield* processNames.pipe(
      Effect.provide(
        services({ "internal.resources.run": () => Stream.die("Unknown request tag") }),
      ),
    );
    assert.deepStrictEqual(names, ["local"]);
  }),
);

it.effect("is unavailable for a request that does not reach ortresd", () =>
  Effect.gen(function* () {
    const built = { value: false };
    const error = yield* Effect.flip(processNames.pipe(Effect.provide(services({}, built))));
    assert.strictEqual(error._tag, "NativeMonitorUnavailable");
    assert.isFalse(built.value);
  }),
);

it.effect("sends ortresd what was recorded since the last send", () =>
  Effect.gen(function* () {
    const sent = yield* Queue.unbounded<Attributed>();
    yield* Effect.gen(function* () {
      const attribution = yield* ResourceAttribution.ResourceAttribution;
      const record = attribution.record({
        component: "provider-event-log",
        operation: "native.append",
        logicalWriteBytes: 10,
      });
      const delta = {
        component: "provider-event-log",
        operation: "native.append",
        logicalReadBytes: 0,
        logicalWriteBytes: 10,
        count: 1,
        durationMs: 0,
      };
      yield* record;
      assert.deepStrictEqual(yield* Queue.take(sent), { entries: [delta] });
      yield* record;
      assert.deepStrictEqual(yield* Queue.take(sent), { entries: [delta] });
    }).pipe(
      Effect.provide(
        services({
          "internal.resources.attribute": (input: Attributed) =>
            Effect.as(Queue.offer(sent, input), null),
        }),
      ),
    );
  }),
);

it.effect("reports a refresh ortresd's sampler could not do as this monitor does", () =>
  Effect.gen(function* () {
    const error = yield* Effect.flatMap(ResourceMonitor.ResourceMonitor, (monitor) =>
      Effect.flip(monitor.refresh),
    ).pipe(
      Effect.provide(
        services({ "internal.resources.refresh": () => Effect.succeed({ error: "no sidecar" }) }),
      ),
    );
    assert.strictEqual(error._tag, "ResourceMonitorRefreshFailed");
  }),
);

it.effect("asks the desktop for samples while ortresd's monitor is streamed", () =>
  Effect.gen(function* () {
    const demanded: Array<boolean> = [];
    yield* Effect.gen(function* () {
      const monitor = yield* ResourceMonitor.ResourceMonitor;
      const snapshot = yield* monitor.latest;
      const latest = yield* monitor.changes.pipe(Stream.runHead);
      // The first element of the stream is `latest`; `changes` follows it.
      assert.deepStrictEqual(
        Option.map(latest, (value) => value.sampleIntervalMs),
        Option.some(8),
      );
      assert.strictEqual(snapshot.sampleIntervalMs, 7);
    }).pipe(
      Effect.provide(
        services(
          {
            "internal.resources.latest": () => Effect.succeed({ sampleIntervalMs: 7 }),
            "internal.resources.subscribe": () =>
              Stream.make({ sampleIntervalMs: 7 }, { sampleIntervalMs: 8 }),
          },
          { value: false },
          demanded,
        ),
      ),
    );
    assert.deepStrictEqual(demanded, [true, false]);
  }),
);

const disconnected = new RpcClientError({
  reason: new RpcClientDefect({ message: "socket closed", cause: null }),
});

/** A `run` that stays up until `drop`; `runs` receives each one that is asked for. */
const droppable = Effect.gen(function* () {
  const runs = yield* Queue.unbounded<number>();
  const drop = yield* Deferred.make<never, RpcClientError>();
  let count = 0;
  const run = () => {
    const number = ++count;
    return Stream.fromEffect(Queue.offer(runs, number)).pipe(
      Stream.map(() => ({ ready: true })),
      Stream.concat(number === 1 ? Stream.fromEffect(Deferred.await(drop)) : Stream.never),
    );
  };
  return { run, runs, drop: Deferred.fail(drop, disconnected), count: () => count };
});

it.effect("starts no sampler of its own when the connection drops", () =>
  Effect.gen(function* () {
    const built = { value: false };
    const connection = yield* droppable;
    let up = true;
    yield* Effect.gen(function* () {
      yield* Queue.take(connection.runs);
      assert.deepStrictEqual(yield* processNames, ["ortresd's"]);
      up = false;
      yield* connection.drop;
      const error = yield* Effect.flip(processNames);
      assert.strictEqual(error._tag, "NativeMonitorUnavailable");
      up = true;
      yield* TestClock.adjust("5 seconds");
      assert.strictEqual(yield* Queue.take(connection.runs), 2);
      yield* TestClock.adjust("1 second");
      assert.deepStrictEqual(yield* processNames, ["ortresd's"]);
    }).pipe(
      Effect.provide(
        services(
          {
            "internal.resources.run": connection.run,
            "internal.resources.processTable": () =>
              Effect.suspend(() =>
                up
                  ? Effect.succeed({ processes: [{ pid: 2, ppid: 1, name: "ortresd's" }] })
                  : Effect.fail(disconnected),
              ),
          },
          built,
        ),
      ),
    );
    assert.isFalse(built.value);
  }),
);

it.effect("keeps a subscription across a dropped connection", () =>
  Effect.gen(function* () {
    const connection = yield* droppable;
    yield* Effect.gen(function* () {
      yield* Queue.take(connection.runs);
      const monitor = yield* ResourceMonitor.ResourceMonitor;
      const { latest, changes } = yield* monitor.subscribe;
      assert.strictEqual(latest.sampleIntervalMs, 1);
      const next = yield* changes.pipe(Stream.runHead, Effect.forkChild);
      yield* connection.drop;
      yield* TestClock.adjust("5 seconds");
      assert.strictEqual(yield* Queue.take(connection.runs), 2);
      assert.deepStrictEqual(
        Option.map(yield* Fiber.join(next), (value) => value.sampleIntervalMs),
        Option.some(2),
      );
    }).pipe(
      Effect.scoped,
      Effect.provide(
        services({
          "internal.resources.run": connection.run,
          "internal.resources.subscribe": () =>
            Stream.suspend(() =>
              Stream.concat(Stream.make({ sampleIntervalMs: connection.count() }), Stream.never),
            ),
        }),
      ),
    );
  }),
);

it.effect("does not wait for ever on an ortresd that does not answer", () =>
  Effect.gen(function* () {
    const built = { value: false };
    const asked = yield* Deferred.make<void>();
    yield* Effect.gen(function* () {
      const monitor = yield* ResourceMonitor.ResourceMonitor;
      const latest = yield* Effect.forkChild(monitor.latest);
      yield* Deferred.await(asked);
      yield* TestClock.adjust("10 seconds");
      assert.strictEqual((yield* Fiber.join(latest)).health.native.status, "unavailable");
    }).pipe(
      Effect.provide(
        services(
          {
            "internal.resources.latest": () =>
              Effect.andThen(Deferred.succeed(asked, undefined), Effect.never),
          },
          built,
        ),
      ),
    );
    assert.isFalse(built.value);
  }),
);

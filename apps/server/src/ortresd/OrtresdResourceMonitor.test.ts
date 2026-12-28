import { assert, it } from "@effect/vitest";
import type * as Cause from "effect/Cause";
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
    "internal.resources.attribute": () => Effect.succeed(null),
    "internal.resources.desktop": () => Effect.succeed(null),
    ...answers,
  } as unknown as Client);

const services = (
  answers: Partial<Record<keyof Client, unknown>>,
  demanded: { readonly push: (enabled: boolean) => unknown } = Array<boolean>(),
) =>
  OrtresdResourceMonitor.layerRemote.pipe(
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

const latest = Effect.flatMap(ResourceMonitor.ResourceMonitor, (monitor) => monitor.latest);
const nativeError = Effect.map(latest, ({ health }) => Option.getOrNull(health.native.lastError));

it.effect("has ortresd sample this process", () =>
  Effect.gen(function* () {
    const started = yield* Deferred.make<unknown>();
    const snapshot = yield* latest.pipe(
      Effect.provide(
        services({
          "internal.resources.run": (input: unknown) =>
            Stream.fromEffect(Deferred.succeed(started, input)).pipe(
              Stream.map(() => ({ ready: true })),
              Stream.concat(Stream.never),
            ),
          "internal.resources.latest": () => Effect.succeed({ sampleIntervalMs: 7 }),
        }),
      ),
    );
    assert.strictEqual(snapshot.sampleIntervalMs, 7);
    assert.deepStrictEqual(yield* Deferred.await(started), {
      rootPid: process.pid,
      binaryPath: "/monitor",
      desktopHealth: { status: "stopped", lastSampleAt: null, lastError: "no desktop" },
    });
  }),
);

it.effect("is unavailable, and says why, while ortresd cannot sample or be reached", () =>
  Effect.gen(function* () {
    const refused = yield* nativeError.pipe(
      Effect.provide(
        services({ "internal.resources.run": () => Stream.die("Unknown request tag") }),
      ),
    );
    assert.strictEqual(refused, "ortresd cannot sample resources");
    const silent = yield* nativeError.pipe(Effect.provide(services({})));
    assert.strictEqual(silent, "ortresd is not reachable");
  }),
);

it.effect("is unavailable without ortresd", () =>
  Effect.gen(function* () {
    const monitor = yield* ResourceMonitor.ResourceMonitor;
    const snapshot = yield* monitor.latest;
    assert.strictEqual(snapshot.health.native.status, "unavailable");
    assert.deepStrictEqual(snapshot.processes, []);
    assert.deepStrictEqual(
      snapshot.health.native.lastError,
      Option.some("Resource monitoring needs Ortres's Rust server, which is not running here."),
    );
    assert.strictEqual((yield* Effect.flip(monitor.refresh))._tag, "ResourceMonitorRefreshFailed");
    assert.isFalse((yield* monitor.retry).accepted);
  }).pipe(
    Effect.provide(
      OrtresdResourceMonitor.layerUnavailable.pipe(
        Layer.provide(Layer.merge(DesktopHostChannel.layerTest(), ResourceAttribution.layer)),
      ),
    ),
  ),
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
          demanded,
        ),
      ),
    );
    assert.deepStrictEqual(demanded, [true, false]);
  }),
);

it.effect("asks the desktop for samples while clients stream from ortresd itself", () =>
  Effect.gen(function* () {
    const demanded = yield* Queue.unbounded<boolean>();
    const events = yield* Queue.unbounded<
      { ready: true } | { diagnosticsDemand: boolean },
      Cause.Done
    >();
    yield* Queue.offer(events, { ready: true });
    yield* Effect.gen(function* () {
      const monitor = yield* ResourceMonitor.ResourceMonitor;
      yield* Queue.offer(events, { diagnosticsDemand: true });
      assert.isTrue(yield* Queue.take(demanded));
      // This server's own stream comes and goes beside it.
      yield* Effect.scoped(monitor.subscribe);
      yield* Queue.offer(events, { diagnosticsDemand: false });
      assert.isFalse(yield* Queue.take(demanded));
      // A `run` that ends takes its demand with it.
      yield* Queue.offer(events, { diagnosticsDemand: true });
      assert.isTrue(yield* Queue.take(demanded));
      yield* Queue.end(events);
      assert.isFalse(yield* Queue.take(demanded));
    }).pipe(
      Effect.provide(
        services(
          {
            "internal.resources.run": () => Stream.fromQueue(events),
            "internal.resources.subscribe": () => Stream.make({ sampleIntervalMs: 7 }),
          },
          { push: (enabled) => Queue.offerUnsafe(demanded, enabled) },
        ),
      ),
    );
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

it.effect("comes back after the connection drops", () =>
  Effect.gen(function* () {
    const connection = yield* droppable;
    let up = true;
    yield* Effect.gen(function* () {
      yield* Queue.take(connection.runs);
      assert.strictEqual((yield* latest).sampleIntervalMs, 7);
      up = false;
      yield* connection.drop;
      assert.strictEqual(yield* nativeError, "ortresd is not reachable");
      up = true;
      yield* TestClock.adjust("5 seconds");
      assert.strictEqual(yield* Queue.take(connection.runs), 2);
      yield* TestClock.adjust("1 second");
      assert.strictEqual((yield* latest).sampleIntervalMs, 7);
    }).pipe(
      Effect.provide(
        services({
          "internal.resources.run": connection.run,
          "internal.resources.latest": () =>
            Effect.suspend(() =>
              up ? Effect.succeed({ sampleIntervalMs: 7 }) : Effect.fail(disconnected),
            ),
        }),
      ),
    );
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
    const asked = yield* Deferred.make<void>();
    yield* Effect.gen(function* () {
      const monitor = yield* ResourceMonitor.ResourceMonitor;
      const latest = yield* Effect.forkChild(monitor.latest);
      yield* Deferred.await(asked);
      yield* TestClock.adjust("10 seconds");
      assert.strictEqual((yield* Fiber.join(latest)).health.native.status, "unavailable");
    }).pipe(
      Effect.provide(
        services({
          "internal.resources.latest": () =>
            Effect.andThen(Deferred.succeed(asked, undefined), Effect.never),
        }),
      ),
    );
  }),
);

/**
 * Behind ortresd its sampler is the only one (bridge.rs in rust/crates/ortresd). While it cannot be
 * reached the monitor is unavailable: sampling here would put a second sampler beside ortresd's.
 */
import type {
  DesktopHostSnapshot,
  ResourceAttributionEntry,
  ResourceMonitorSnapshot,
} from "@ortres/contracts";
import * as Cause from "effect/Cause";
import * as Context from "effect/Context";
import * as DateTime from "effect/DateTime";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Queue from "effect/Queue";
import * as Result from "effect/Result";
import * as Schedule from "effect/Schedule";
import * as Stream from "effect/Stream";
import * as SubscriptionRef from "effect/SubscriptionRef";
import type { RpcClient, RpcGroup } from "effect/rpc";
import type { RpcClientError } from "effect/rpc/RpcClientError";

import * as DesktopHostChannel from "../resourceMonitor/DesktopHostChannel.ts";
import * as NativeMonitorClient from "../resourceMonitor/NativeMonitorClient.ts";
import * as ResourceAttribution from "../resourceMonitor/ResourceAttribution.ts";
import * as ResourceMonitor from "../resourceMonitor/ResourceMonitor.ts";
import * as ResourceMonitorBinary from "../resourceMonitor/ResourceMonitorBinary.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import { OrtresdResourceRpcs } from "./OrtresdResourceRpcs.ts";

export class OrtresdResourceClient extends Context.Service<
  OrtresdResourceClient,
  RpcClient.RpcClient<RpcGroup.Rpcs<typeof OrtresdResourceRpcs>, RpcClientError>
>()("ortres/ortresd/OrtresdResourceMonitor/OrtresdResourceClient") {}

const desktopHealthWire = (health: DesktopHostChannel.DesktopHostChannelHealth) => ({
  status: health.status,
  lastSampleAt: Option.getOrNull(Option.map(health.lastSampleAt, DateTime.formatIso)),
  lastError: Option.getOrNull(health.lastError),
});

/** What was recorded since `sent`, which is brought up to date. */
function attributionDeltas(
  entries: ReadonlyArray<ResourceAttributionEntry>,
  sent: Map<string, ResourceAttributionEntry>,
): Array<ResourceAttributionEntry> {
  const deltas: Array<ResourceAttributionEntry> = [];
  for (const entry of entries) {
    const key = `${entry.component}\u0000${entry.operation}`;
    const before = sent.get(key);
    if (before === entry) continue;
    sent.set(key, entry);
    deltas.push({
      component: entry.component,
      operation: entry.operation,
      logicalReadBytes: entry.logicalReadBytes - (before?.logicalReadBytes ?? 0),
      logicalWriteBytes: entry.logicalWriteBytes - (before?.logicalWriteBytes ?? 0),
      count: entry.count - (before?.count ?? 0),
      durationMs: entry.durationMs - (before?.durationMs ?? 0),
    });
  }
  return deltas;
}

/** How long ortresd has to answer before a call counts as not answered. */
const CALL_TIMEOUT = "10 seconds";

const unreachable = Effect.fail(
  new NativeMonitorClient.NativeMonitorUnavailable({ reason: "ortresd is not reachable" }),
);

/** The sidecar as it reads while a sampling ortresd cannot be reached. Starts nothing. */
const layerUnreachableNative = Layer.succeed(
  NativeMonitorClient.NativeMonitorClient,
  NativeMonitorClient.NativeMonitorClient.of({
    capabilities: unreachable,
    snapshots: Stream.empty,
    readHistory: Effect.fn("OrtresdResourceMonitor.unreachable.readHistory")(() => unreachable),
    setExternalProcesses: Effect.fn("OrtresdResourceMonitor.unreachable.setExternalProcesses")(
      () => Effect.void,
    ),
    setHostPowerState: Effect.fn("OrtresdResourceMonitor.unreachable.setHostPowerState")(
      () => Effect.void,
    ),
    sampleNow: unreachable,
    processTable: unreachable,
    retry: Effect.succeed(false),
    health: Effect.succeed({
      status: "unavailable",
      hello: Option.none(),
      lastSampleAt: Option.none(),
      lastError: Option.some("ortresd is not reachable"),
      restartCount: 0,
      sampleIntervalMs: 1_000,
    }),
    subscribeHealth: Effect.succeed({
      latest: {
        status: "unavailable",
        hello: Option.none(),
        lastSampleAt: Option.none(),
        lastError: Option.some("ortresd is not reachable"),
        restartCount: 0,
        sampleIntervalMs: 1_000,
      },
      changes: Stream.empty,
    }),
  }),
);

const interruptOr = <A, E, R>(cause: Cause.Cause<unknown>, other: Effect.Effect<A, E, R>) =>
  Cause.hasInterruptsOnly(cause) ? Effect.interrupt : other;

const make = Effect.fnUntraced(function* <E, R>(
  localLayer: Layer.Layer<
    ResourceMonitor.ResourceMonitor | NativeMonitorClient.NativeMonitorClient,
    E,
    R
  >,
) {
  const client = yield* OrtresdResourceClient;
  const binary = yield* ResourceMonitorBinary.ResourceMonitorBinary;
  const desktop = yield* DesktopHostChannel.DesktopHostChannel;
  const attribution = yield* ResourceAttribution.ResourceAttribution;
  const scope = yield* Effect.scope;
  const context = yield* Effect.context<R>();

  // Its sidecar starts when it is built: only once ortresd is known not to sample.
  const local = yield* Effect.cached(
    Layer.buildWithScope(localLayer, scope).pipe(Effect.provide(context), Effect.orDie),
  );
  const unavailable = yield* Effect.cached(
    Layer.buildWithScope(
      ResourceMonitor.layer.pipe(
        Layer.provideMerge(layerUnreachableNative),
        Layer.provide(Layer.succeed(DesktopHostChannel.DesktopHostChannel, desktop)),
        Layer.provide(Layer.succeed(ResourceAttribution.ResourceAttribution, attribution)),
      ),
      scope,
    ),
  );

  /** `local` for good once chosen; otherwise the number of the `run` that is up, or `down`. */
  const connection = yield* SubscriptionRef.make<number | "down" | "local">("down");
  const current = () => SubscriptionRef.getUnsafe(connection);
  const fallbackServices = Effect.suspend(() => (current() === "local" ? local : unavailable));
  const fallbackMonitor = Effect.map(
    fallbackServices,
    Context.get(ResourceMonitor.ResourceMonitor),
  );
  const fallbackNative = Effect.map(
    fallbackServices,
    Context.get(NativeMonitorClient.NativeMonitorClient),
  );

  let runs = 0;
  const started = yield* Deferred.make<void>();

  const sendAttribution = Effect.fnUntraced(function* (
    sent: Map<string, ResourceAttributionEntry>,
  ) {
    const snapshot = yield* attribution.snapshot;
    const entries = attributionDeltas(snapshot.entries, sent);
    if (entries.length > 0) {
      yield* client["internal.resources.attribute"]({ entries }).pipe(Effect.timeout(CALL_TIMEOUT));
    }
  });

  const sendDesktop = Effect.fnUntraced(function* (snapshot: Option.Option<DesktopHostSnapshot>) {
    const health = desktopHealthWire(yield* desktop.health);
    yield* client["internal.resources.desktop"](
      Option.isSome(snapshot) ? { snapshot: snapshot.value, health } : { health },
    ).pipe(Effect.timeout(CALL_TIMEOUT));
  });

  /** Runs for as long as one `run` does: everything ortresd's monitor is told. */
  const feed = Effect.scoped(
    Effect.gen(function* () {
      const desktopSnapshots = yield* desktop.subscribe;
      const desktopHealth = yield* desktop.subscribeHealth;
      yield* sendDesktop(desktopSnapshots.latest).pipe(Effect.ignore);
      yield* SubscriptionRef.set(connection, ++runs);
      yield* Deferred.succeed(started, undefined);
      const sent = new Map<string, ResourceAttributionEntry>();
      yield* Effect.all(
        [
          (attribution.changes ?? Stream.empty).pipe(
            // A dropped connection ends `run` too, and the next one is sent the totals.
            Stream.runForEach(() => Effect.ignore(sendAttribution(sent))),
          ),
          Stream.merge(
            desktopSnapshots.changes.pipe(Stream.map(Option.some)),
            desktopHealth.changes.pipe(Stream.map(() => Option.none<DesktopHostSnapshot>())),
          ).pipe(Stream.runForEach((snapshot) => Effect.ignore(sendDesktop(snapshot)))),
        ],
        { concurrency: "unbounded", discard: true },
      );
    }),
  );

  const binaryPath = yield* Effect.option(binary.resolve);
  if (Option.isSome(binaryPath)) {
    yield* Effect.gen(function* () {
      const health = desktopHealthWire(yield* desktop.health);
      const runScope = yield* Effect.scope;
      yield* client["internal.resources.run"]({
        rootPid: process.pid,
        binaryPath: binaryPath.value,
        desktopHealth: health,
      }).pipe(Stream.runForEach(() => Effect.forkIn(feed, runScope)));
    }).pipe(
      Effect.scoped,
      Effect.ensuring(Effect.suspend(() => SubscriptionRef.set(connection, "down"))),
      Effect.catchCause((cause) => {
        // An RpcClientError is the connection; anything else is ortresd saying no.
        const refused = runs === 0 && Result.isFailure(Cause.findError(cause));
        return interruptOr(
          cause,
          Effect.andThen(
            refused ? SubscriptionRef.set(connection, "local") : Effect.void,
            Effect.logWarning("ortresd is not sampling resources", { cause }),
          ),
        );
      }),
      Effect.ensuring(Deferred.succeed(started, undefined)),
      // A dropped connection ends ortresd's monitor; ask for it again.
      Effect.repeat({
        schedule: Schedule.spaced("5 seconds"),
        while: () => current() !== "local",
      }),
      Effect.forkScoped,
    );
  } else {
    // The local monitor reports why the binary is unusable.
    yield* SubscriptionRef.set(connection, "local");
    yield* Deferred.succeed(started, undefined);
  }
  yield* Deferred.await(started).pipe(Effect.timeoutOption(CALL_TIMEOUT));

  /** `remote` while ortresd samples; `fallback` otherwise, or when it does not answer. */
  const orFallback = <A, E, E2>(
    remote: Effect.Effect<A, E>,
    fallback: Effect.Effect<A, E2>,
  ): Effect.Effect<A, E2> =>
    Effect.suspend(() =>
      typeof current() === "number"
        ? remote.pipe(
            Effect.timeout(CALL_TIMEOUT),
            Effect.catchCause((cause) => interruptOr(cause, fallback)),
          )
        : fallback,
    );

  let demanding = 0;
  const demand = Effect.acquireRelease(
    Effect.suspend(() =>
      demanding++ === 0 ? desktop.setDiagnosticsDemand(true).pipe(Effect.ignore) : Effect.void,
    ),
    () =>
      Effect.suspend(() =>
        --demanding === 0 ? desktop.setDiagnosticsDemand(false).pipe(Effect.ignore) : Effect.void,
      ),
  );

  /** ortresd's snapshots, resumed on every new `run`: a subscription outlives a dropped one. */
  const snapshots = SubscriptionRef.changes(connection).pipe(
    Stream.switchMap((state) =>
      state === "down"
        ? Stream.empty
        : state === "local"
          ? Stream.unwrap(
              Effect.map(
                Effect.flatMap(
                  local,
                  (services) => Context.get(services, ResourceMonitor.ResourceMonitor).subscribe,
                ),
                ({ latest, changes }) => Stream.concat(Stream.make(latest), changes),
              ),
            )
          : client["internal.resources.subscribe"]().pipe(
              Stream.catchCause(() => Stream.empty),
              Stream.repeat(Schedule.spaced("5 seconds")),
            ),
    ),
  );
  const unavailableLatest = Effect.flatMap(
    unavailable,
    (services) => Context.get(services, ResourceMonitor.ResourceMonitor).latest,
  );

  const remoteSubscribe = Effect.gen(function* () {
    yield* demand;
    const queue = yield* Queue.sliding<ResourceMonitorSnapshot>(8);
    const up = typeof current() === "number";
    yield* snapshots.pipe(
      Stream.runForEach((snapshot) => Queue.offer(queue, snapshot)),
      Effect.forkScoped,
    );
    const first = up
      ? yield* Queue.take(queue).pipe(Effect.timeoutOption(CALL_TIMEOUT))
      : Option.none<ResourceMonitorSnapshot>();
    const latest = Option.isSome(first) ? first.value : yield* unavailableLatest;
    return { latest, changes: Stream.fromQueue(queue) };
  });
  const subscribe: ResourceMonitor.ResourceMonitor["Service"]["subscribe"] = Effect.suspend(() =>
    current() === "local"
      ? Effect.flatMap(
          local,
          (services) => Context.get(services, ResourceMonitor.ResourceMonitor).subscribe,
        )
      : remoteSubscribe,
  );

  const monitor = ResourceMonitor.ResourceMonitor.of({
    latest: orFallback(
      client["internal.resources.latest"](),
      Effect.flatMap(fallbackMonitor, (monitor) => monitor.latest),
    ),
    changes: Stream.unwrap(Effect.map(subscribe, ({ changes }) => changes)),
    subscribe,
    readHistory: Effect.fn("OrtresdResourceMonitor.readHistory")((input) =>
      orFallback(
        client["internal.resources.history"](input).pipe(
          Effect.map(({ history, legacyBackendBuckets }) => ({
            ...history,
            legacyBackendBuckets,
          })),
        ),
        Effect.flatMap(fallbackMonitor, (monitor) => monitor.readHistory(input)),
      ),
    ),
    refresh: orFallback(
      client["internal.resources.refresh"](),
      Effect.flatMap(fallbackMonitor, (monitor) =>
        Effect.map(monitor.refresh, (snapshot) => ({ snapshot })),
      ),
    ).pipe(
      Effect.flatMap((result) =>
        "snapshot" in result
          ? Effect.succeed(result.snapshot)
          : Effect.fail(
              new ResourceMonitor.ResourceMonitorRefreshFailed({
                operation: "refresh",
                cause: result.error,
              }),
            ),
      ),
    ),
    retry: orFallback(
      client["internal.resources.retry"](),
      Effect.flatMap(fallbackMonitor, (monitor) => monitor.retry),
    ),
  });

  const native = <A, E, R>(
    use: (client: NativeMonitorClient.NativeMonitorClient["Service"]) => Effect.Effect<A, E, R>,
  ) => Effect.flatMap(fallbackNative, use);

  // Only `processTable` is read outside the monitor, by the terminals.
  const nativeClient = NativeMonitorClient.NativeMonitorClient.of({
    capabilities: native((client) => client.capabilities),
    snapshots: Stream.unwrap(Effect.map(fallbackNative, (client) => client.snapshots)),
    readHistory: Effect.fn("OrtresdResourceMonitor.readHistory")((windowMs) =>
      native((client) => client.readHistory(windowMs)),
    ),
    setExternalProcesses: Effect.fn("OrtresdResourceMonitor.setExternalProcesses")((processes) =>
      native((client) => client.setExternalProcesses(processes)),
    ),
    setHostPowerState: Effect.fn("OrtresdResourceMonitor.setHostPowerState")((snapshot) =>
      native((client) => client.setHostPowerState(snapshot)),
    ),
    sampleNow: native((client) => client.sampleNow),
    processTable: orFallback(
      client["internal.resources.processTable"](),
      native((client) => Effect.map(client.processTable, (processes) => ({ processes }))),
    ).pipe(
      Effect.flatMap((result) =>
        "processes" in result
          ? Effect.succeed(result.processes)
          : Effect.fail(new NativeMonitorClient.NativeMonitorUnavailable({ reason: result.error })),
      ),
    ),
    retry: native((client) => client.retry),
    health: native((client) => client.health),
    subscribeHealth: native((client) => client.subscribeHealth),
  });

  return Context.make(ResourceMonitor.ResourceMonitor, monitor).pipe(
    Context.add(NativeMonitorClient.NativeMonitorClient, nativeClient),
  );
});

/** `ResourceMonitor` and `NativeMonitorClient` over ortresd's sampler, or else over `local`. */
export const layerRemote = <E, R>(
  local: Layer.Layer<
    ResourceMonitor.ResourceMonitor | NativeMonitorClient.NativeMonitorClient,
    E,
    R
  >,
) => Layer.effectContext(make(local));

const layerLocal = ResourceMonitor.layer.pipe(Layer.provideMerge(NativeMonitorClient.layer));

const layerClient = Layer.effect(
  OrtresdResourceClient,
  Effect.map(OrtresdInternal.OrtresdInternal, (client) => client),
).pipe(Layer.provide(OrtresdInternal.layerFromConfig));

/** The one sampler of this server: ortresd's when ortresd started it, else its own. */
export const layer = Layer.unwrap(
  OrtresdInternal.OrtresdInternalConfig.pipe(
    Effect.map(
      Option.match({
        onNone: () => layerLocal,
        onSome: () => layerRemote(layerLocal).pipe(Layer.provide(layerClient)),
      }),
    ),
  ),
);

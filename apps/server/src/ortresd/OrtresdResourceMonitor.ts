/**
 * ortresd samples this server's processes (bridge.rs in rust/crates/ortresd). While it cannot be
 * reached the monitor is unavailable.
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

const interruptOr = <A, E, R>(cause: Cause.Cause<unknown>, other: Effect.Effect<A, E, R>) =>
  Cause.hasInterruptsOnly(cause) ? Effect.interrupt : other;

const UNREACHABLE = "ortresd is not reachable";

const make = Effect.gen(function* () {
  const client = yield* OrtresdResourceClient;
  const binary = yield* ResourceMonitorBinary.ResourceMonitorBinary;
  const desktop = yield* DesktopHostChannel.DesktopHostChannel;
  const attribution = yield* ResourceAttribution.ResourceAttribution;

  /** The number of the `run` that is up; `refused` for good, `down` while it is asked for. */
  const connection = yield* SubscriptionRef.make<number | "down" | "refused">("down");
  const current = () => SubscriptionRef.getUnsafe(connection);
  let reason = UNREACHABLE;
  const refuse = (message: string) =>
    Effect.suspend(() => {
      reason = message;
      return SubscriptionRef.set(connection, "refused");
    });
  const unavailable = ResourceMonitor.makeUnavailable({
    desktop,
    attribution,
    reason: Effect.sync(() => reason),
  });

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

  let demanding = 0;
  const holdDemand = Effect.suspend(() =>
    demanding++ === 0 ? desktop.setDiagnosticsDemand(true).pipe(Effect.ignore) : Effect.void,
  );
  const releaseDemand = Effect.suspend(() =>
    --demanding === 0 ? desktop.setDiagnosticsDemand(false).pipe(Effect.ignore) : Effect.void,
  );
  const demand = Effect.acquireRelease(holdDemand, () => releaseDemand);

  /** Held while clients stream the monitor from ortresd itself. */
  let ortresdDemands = false;
  const setOrtresdDemand = (wanted: boolean) =>
    Effect.suspend(() => {
      if (wanted === ortresdDemands) return Effect.void;
      ortresdDemands = wanted;
      return wanted ? holdDemand : releaseDemand;
    }).pipe(Effect.uninterruptible);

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

  const binaryPath = yield* Effect.result(binary.resolve);
  if (Result.isSuccess(binaryPath)) {
    yield* Effect.gen(function* () {
      const health = desktopHealthWire(yield* desktop.health);
      const runScope = yield* Effect.scope;
      yield* client["internal.resources.run"]({
        rootPid: process.pid,
        binaryPath: binaryPath.success,
        desktopHealth: health,
      }).pipe(
        Stream.runForEach((event) =>
          "ready" in event
            ? Effect.asVoid(Effect.forkIn(feed, runScope))
            : setOrtresdDemand(event.diagnosticsDemand),
        ),
      );
    }).pipe(
      Effect.scoped,
      Effect.ensuring(setOrtresdDemand(false)),
      Effect.ensuring(SubscriptionRef.set(connection, "down")),
      Effect.catchCause((cause) => {
        // An RpcClientError is the connection; anything else is ortresd saying no.
        const refused = runs === 0 && Result.isFailure(Cause.findError(cause));
        return interruptOr(
          cause,
          Effect.andThen(
            refused ? refuse("ortresd cannot sample resources") : Effect.void,
            Effect.logWarning("ortresd is not sampling resources", { cause }),
          ),
        );
      }),
      Effect.ensuring(Deferred.succeed(started, undefined)),
      // A dropped connection ends ortresd's monitor; ask for it again.
      Effect.repeat({
        schedule: Schedule.spaced("5 seconds"),
        while: () => current() !== "refused",
      }),
      Effect.forkScoped,
    );
  } else {
    yield* refuse(binaryPath.failure.message);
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

  /** ortresd's snapshots, resumed on every new `run`: a subscription outlives a dropped one. */
  const snapshots = SubscriptionRef.changes(connection).pipe(
    Stream.switchMap((state) =>
      typeof state === "number"
        ? client["internal.resources.subscribe"]().pipe(
            Stream.catchCause(() => Stream.empty),
            Stream.repeat(Schedule.spaced("5 seconds")),
          )
        : Stream.empty,
    ),
  );
  const subscribe = Effect.gen(function* () {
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
    const latest = Option.isSome(first) ? first.value : yield* unavailable.latest;
    return { latest, changes: Stream.fromQueue(queue) };
  });
  return ResourceMonitor.ResourceMonitor.of({
    latest: orFallback(client["internal.resources.latest"](), unavailable.latest),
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
        unavailable.readHistory(input),
      ),
    ),
    refresh: orFallback(
      client["internal.resources.refresh"](),
      Effect.map(unavailable.refresh, (snapshot) => ({ snapshot })),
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
    retry: orFallback(client["internal.resources.retry"](), unavailable.retry),
  });
});

/** The monitor over the `OrtresdResourceClient` it is given. */
export const layerRemote = Layer.effect(ResourceMonitor.ResourceMonitor, make);

export const layerUnavailable = Layer.effect(
  ResourceMonitor.ResourceMonitor,
  Effect.gen(function* () {
    const unavailable = ResourceMonitor.makeUnavailable({
      desktop: yield* DesktopHostChannel.DesktopHostChannel,
      attribution: yield* ResourceAttribution.ResourceAttribution,
      reason: Effect.succeed(
        "Resource monitoring needs Ortres's Rust server, which is not running here.",
      ),
    });
    return {
      ...unavailable,
      changes: Stream.fromEffect(unavailable.latest),
      subscribe: Effect.map(unavailable.latest, (latest) => ({ latest, changes: Stream.empty })),
    };
  }),
);

const layerClient = Layer.effect(
  OrtresdResourceClient,
  Effect.map(OrtresdInternal.OrtresdInternal, (client) => client),
).pipe(Layer.provide(OrtresdInternal.layerFromConfig));

/** The sampler of ortresd, when it started this server. */
export const layer = Layer.unwrap(
  OrtresdInternal.OrtresdInternalConfig.pipe(
    Effect.map(
      Option.match({
        onNone: () => layerUnavailable,
        onSome: () => layerRemote.pipe(Layer.provide(layerClient)),
      }),
    ),
  ),
);

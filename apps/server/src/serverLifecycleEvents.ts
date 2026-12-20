import type { ServerLifecycleStreamEvent } from "@ortres/contracts";
import * as Context from "effect/Context";
import * as Deferred from "effect/Deferred";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as PubSub from "effect/PubSub";
import * as Queue from "effect/Queue";
import * as Ref from "effect/Ref";
import * as Schedule from "effect/Schedule";
import * as Stream from "effect/Stream";

import * as OrtresdInternal from "./ortresd/OrtresdInternal.ts";

type LifecycleEventInput = OrtresdInternal.ServerLifecycleEventInput;

interface SnapshotState {
  readonly sequence: number;
  readonly events: ReadonlyArray<ServerLifecycleStreamEvent>;
}

export class ServerLifecycleEvents extends Context.Service<
  ServerLifecycleEvents,
  {
    readonly publish: (event: LifecycleEventInput) => Effect.Effect<ServerLifecycleStreamEvent>;
    readonly snapshot: Effect.Effect<SnapshotState>;
    readonly stream: Stream.Stream<ServerLifecycleStreamEvent>;
    /** Completes once the first ready event is published. */
    readonly awaitReady: Effect.Effect<void>;
  }
>()("ortres/serverLifecycleEvents") {}

const make = Effect.fn("ServerLifecycleEvents.make")(function* (
  forward?: (event: LifecycleEventInput) => Effect.Effect<void>,
) {
  const pubsub = yield* PubSub.unbounded<ServerLifecycleStreamEvent>();
  const ready = yield* Deferred.make<void>();
  const state = yield* Ref.make<SnapshotState>({
    sequence: 0,
    events: [],
  });

  return {
    publish: (event) =>
      Ref.modify(state, (current) => {
        const nextSequence = current.sequence + 1;
        const nextEvent = {
          ...event,
          sequence: nextSequence,
        } satisfies ServerLifecycleStreamEvent;
        const nextEvents = [
          nextEvent,
          ...current.events.filter((entry) => entry.type !== nextEvent.type),
        ];
        return [nextEvent, { sequence: nextSequence, events: nextEvents }] as const;
      }).pipe(
        Effect.tap((event) => PubSub.publish(pubsub, event)),
        Effect.tap((event) =>
          event.type === "ready" ? Deferred.succeed(ready, undefined) : Effect.void,
        ),
        Effect.tap((event) => (forward ? forward(event) : Effect.void)),
      ),
    snapshot: Ref.get(state),
    awaitReady: Deferred.await(ready),
    get stream() {
      return Stream.fromPubSub(pubsub);
    },
  } satisfies ServerLifecycleEvents["Service"];
});

export const layer = Layer.effect(ServerLifecycleEvents, make());

const backoff = Schedule.exponential("1 second").pipe(
  Schedule.modifyDelay(({ duration }) =>
    Effect.succeed(Duration.min(duration, Duration.minutes(1))),
  ),
);

/**
 * Behind ortresd, which owns the lifecycle log: local state stays the source
 * for this process, and every published event is also forwarded there.
 */
export const layerOrtresdProxy = Layer.effect(
  ServerLifecycleEvents,
  Effect.gen(function* () {
    const ortresd = yield* OrtresdInternal.OrtresdInternal;
    const queue = yield* Queue.unbounded<LifecycleEventInput>();
    const forward = (event: LifecycleEventInput) =>
      ortresd["internal.lifecycle.publish"](event).pipe(
        Effect.tapCause((cause) =>
          Effect.logWarning("ortresd did not publish a lifecycle event; retrying", { cause }),
        ),
        Effect.retry(backoff),
        Effect.asVoid,
      );
    yield* Effect.forkScoped(Effect.forever(Queue.take(queue).pipe(Effect.flatMap(forward))), {
      startImmediately: true,
    });
    return yield* make((event) => Queue.offer(queue, event).pipe(Effect.asVoid));
  }),
);

/** `layerOrtresdProxy` when ortresd started this server, `layer` otherwise. */
export const layerFromEnvironment = Layer.unwrap(
  Effect.map(
    OrtresdInternal.OrtresdInternalConfig,
    Option.match({
      onNone: () => layer,
      onSome: () => layerOrtresdProxy.pipe(Layer.provide(OrtresdInternal.layerFromConfig)),
    }),
  ),
);

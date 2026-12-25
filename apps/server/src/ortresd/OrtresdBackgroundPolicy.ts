import type { ResolvedBackgroundActivitySettings } from "@ortres/shared/backgroundActivitySettings";
import * as Cause from "effect/Cause";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Queue from "effect/Queue";
import * as Schedule from "effect/Schedule";
import * as Stream from "effect/Stream";

import * as BackgroundPolicy from "../background/BackgroundPolicy.ts";
import * as HostPowerMonitor from "../background/HostPowerMonitor.ts";
import * as ServerSettings from "../serverSettings.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import * as OrtresdTables from "./OrtresdTables.ts";

/** A policy question is asked before a poll, which must not wait long for the answer. */
const ANSWER_TIMEOUT = Duration.seconds(2);
const RETRY_DELAY = Duration.seconds(5);

const wireSettings = (settings: ResolvedBackgroundActivitySettings) => ({
  profile: settings.profile,
  pauseWhenHostLocked: settings.pauseWhenHostLocked,
  pauseWhenHostLowPower: settings.pauseWhenHostLowPower,
  pauseWhenClientLowPower: settings.pauseWhenClientLowPower,
  pauseWhenOnBattery: settings.pauseWhenOnBattery,
});

/**
 * `BackgroundPolicy` in ortresd, which holds the leases of the clients it serves and of those this
 * server does. The policy here keeps only the latter, and answers when ortresd does not: the
 * clients ortresd serves are gone with it.
 */
export const layerProxy = Layer.effect(
  BackgroundPolicy.BackgroundPolicy,
  Effect.gen(function* () {
    const ortresd = yield* OrtresdInternal.OrtresdInternal;
    const hostPowerMonitor = yield* HostPowerMonitor.HostPowerMonitor;
    const serverSettings = yield* ServerSettings.ServerSettingsService;
    const here = yield* BackgroundPolicy.make();

    const configure = Effect.gen(function* () {
      yield* ortresd["internal.background.configure"]({
        hostPower: yield* hostPowerMonitor.snapshot,
        settings: wireSettings(yield* BackgroundPolicy.resolveSettings(serverSettings)),
      });
    }).pipe(Effect.timeout(ANSWER_TIMEOUT));

    // Subscribed before the first send, so a change during it is not missed.
    const changed = yield* Queue.sliding<null>(1);
    yield* Effect.forEach(
      [
        Stream.map(hostPowerMonitor.streamChanges, () => null),
        Stream.map(serverSettings.streamChanges, () => null),
      ],
      (changes) =>
        Stream.runForEach(changes, () => Queue.offer(changed, null)).pipe(
          Effect.forkScoped({ startImmediately: true }),
        ),
      { discard: true },
    );
    yield* Queue.offer(changed, null);
    yield* Queue.take(changed).pipe(
      Effect.andThen(
        configure.pipe(
          Effect.sandbox,
          Effect.tapError((cause) =>
            Effect.logDebug("ortresd did not take the background policy's settings; retrying", {
              cause,
            }),
          ),
          Effect.retry(Schedule.spaced(RETRY_DELAY)),
        ),
      ),
      Effect.forever,
      Effect.forkScoped,
    );

    const ask = <A, E>(there: Effect.Effect<A, E>, local: Effect.Effect<A>): Effect.Effect<A> =>
      there.pipe(
        Effect.timeout(ANSWER_TIMEOUT),
        Effect.catchCause((cause) =>
          Cause.hasInterruptsOnly(cause)
            ? Effect.interrupt
            : Effect.logDebug("ortresd did not answer for the background policy", { cause }).pipe(
                Effect.andThen(local),
              ),
        ),
        // A connection's finalizer calls this, where the timeout could not end the request.
        Effect.interruptible,
      );

    return BackgroundPolicy.BackgroundPolicy.of({
      reportClientActivity: Effect.fn("OrtresdBackgroundPolicy.reportClientActivity")(
        function* (sessionId, rpcClientId, input) {
          yield* here.reportClientActivity(sessionId, rpcClientId, input);
          yield* ask(
            ortresd["internal.background.report"]({
              sessionId,
              rpcClientId,
              input: {
                ...input,
                clientId: OrtresdTables.wireInput(input.clientId),
                scopes: OrtresdTables.wireInput(input.scopes),
              },
            }).pipe(Effect.asVoid),
            Effect.void,
          );
        },
      ),
      removeRpcClient: Effect.fn("OrtresdBackgroundPolicy.removeRpcClient")(
        function* (sessionId, rpcClientId) {
          yield* here.removeRpcClient(sessionId, rpcClientId);
          yield* ask(
            ortresd["internal.background.removeClient"]({ sessionId, rpcClientId }).pipe(
              Effect.asVoid,
            ),
            Effect.void,
          );
        },
      ),
      snapshot: ask(ortresd["internal.background.snapshot"]({}), here.snapshot),
      shouldRunScopeWork: Effect.fn("OrtresdBackgroundPolicy.shouldRunScopeWork")(
        function* (scope) {
          return yield* ask(
            ortresd["internal.background.shouldRun"]({ scope: OrtresdTables.wireInput(scope) }),
            here.shouldRunScopeWork(scope),
          );
        },
      ),
      shouldRunOpportunisticWork: ask(
        ortresd["internal.background.shouldRun"]({}),
        here.shouldRunOpportunisticWork,
      ),
    });
  }),
);

/** The policy in ortresd when it started this server, and here otherwise. */
export const layer = Layer.unwrap(
  Effect.map(
    OrtresdInternal.OrtresdInternalConfig,
    Option.match({
      onNone: () => BackgroundPolicy.layer,
      onSome: () => layerProxy.pipe(Layer.provide(OrtresdInternal.layerFromConfig)),
    }),
  ),
);

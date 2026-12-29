import * as Cause from "effect/Cause";
import * as Effect from "effect/Effect";
import { HttpServer } from "effect/http";
import * as Layer from "effect/Layer";
import * as Queue from "effect/Queue";
import * as Schedule from "effect/Schedule";
import * as Stream from "effect/Stream";

import * as CloudLink from "../cloud/CloudLink.ts";
import * as ConnectReachability from "../cloud/ConnectReachability.ts";
import * as ManagedEndpointRuntime from "../cloud/ManagedEndpointRuntime.ts";
import { pendingServiceUpdateExists } from "../cloud/updateHandoff.ts";
import * as ServerConfig from "../config.ts";
import { isMtlsEnabled } from "../auth/MtlsServer.ts";
import * as AgentAwarenessRelay from "../relay/AgentAwarenessRelay.ts";
import * as ServerActivation from "../serverActivation.ts";
import { localListener } from "../startupAccess.ts";
import { SidecarHost } from "../sidecar.ts";
import { OrtresdAuthCalls } from "./OrtresdAuthRpcs.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";

/** ortresd answers the routes that need it. */
const dies = (what: string) => () =>
  Effect.die(`${what} was called in this server, but ortresd owns Ortres Connect`);

/** Each event of ortresd, for as long as this server runs. ortresd keeps what nobody took yet. */
const follow = <E, R>(
  events: () => Stream.Stream<null, E>,
  onEvent: Effect.Effect<unknown, never, R>,
) =>
  Stream.suspend(events).pipe(
    Stream.runForEach(() => onEvent),
    Effect.catchCause((cause) =>
      Cause.hasInterruptsOnly(cause)
        ? Effect.interrupt
        : Effect.logWarning("Lost the Ortres Connect events of ortresd, so asking for them again"),
    ),
    Effect.andThen(Effect.sleep("1 second")),
    Effect.forever,
  );

const makeRuntime = Effect.gen(function* () {
  const ortresd = yield* OrtresdAuthCalls;
  const connections = yield* Queue.sliding<void>(1);
  yield* follow(
    () => ortresd["internal.connect.tunnelConnected"](),
    Queue.offer(connections, undefined),
  ).pipe(Effect.forkScoped);
  return ManagedEndpointRuntime.CloudManagedEndpointRuntime.of({
    // Without an answer there is no known tunnel, so nobody is let in or invited through one.
    inspectConnector: ortresd["internal.connect.inspectConnector"]().pipe(
      Effect.timeout("10 seconds"),
      Effect.catchCause((cause) =>
        Cause.hasInterruptsOnly(cause)
          ? Effect.interrupt
          : Effect.logWarning("ortresd did not say which tunnel runs").pipe(Effect.as(null)),
      ),
      Effect.withSpan("OrtresdConnect.inspectConnector"),
    ),
    tunnelConnected: Stream.fromQueue(connections),
    applyConfig: dies("CloudManagedEndpointRuntime.applyConfig"),
    readinessChanged: Stream.never,
    recoveryRequests: Stream.never,
    requestRecovery: dies("CloudManagedEndpointRuntime.requestRecovery"),
    restartConnector: dies("CloudManagedEndpointRuntime.restartConnector"),
    withLinkStateLock: dies("CloudManagedEndpointRuntime.withLinkStateLock"),
  });
});

/** The tunnel that ortresd runs, for what is left in this server. */
export const layerRuntime = Layer.effect(
  ManagedEndpointRuntime.CloudManagedEndpointRuntime,
  makeRuntime,
).pipe(Layer.provide(OrtresdInternal.layerFromConfig));

/** For the routes that ortresd answers before they reach this server. */
export const layerLink = Layer.merge(
  Layer.succeed(
    CloudLink.CloudLink,
    CloudLink.CloudLink.of({
      linkProof: dies("CloudLink.linkProof"),
      applyRelayConfig: dies("CloudLink.applyRelayConfig"),
      linkState: dies("CloudLink.linkState"),
      unlink: dies("CloudLink.unlink"),
      updatePreferences: dies("CloudLink.updatePreferences"),
      updateLiveActivityPreference: dies("CloudLink.updateLiveActivityPreference"),
      answerHealthRequest: dies("CloudLink.answerHealthRequest"),
      mintCredential: dies("CloudLink.mintCredential"),
      reconcileDesiredLinkIfStillDesired: dies("CloudLink.reconcileDesiredLinkIfStillDesired"),
      registerManagedTunnelRecovery: dies("CloudLink.registerManagedTunnelRecovery"),
      recoverManagedTunnel: dies("CloudLink.recoverManagedTunnel"),
      startManagedTunnelIfOriginConfirmed: dies("CloudLink.startManagedTunnelIfOriginConfirmed"),
      releaseManagedTunnelOnShutdown: dies("CloudLink.releaseManagedTunnelOnShutdown"),
    }),
  ),
  Layer.succeed(
    ConnectReachability.ConnectReachability,
    ConnectReachability.ConnectReachability.of({
      check: dies("ConnectReachability.check")(),
      latest: dies("ConnectReachability.latest")(),
    }),
  ),
);

/**
 * Has ortresd bring the stored link up once this server is the active one and listens, and give
 * the tunnel back when it ends. `parked` runs once this server may be activated.
 */
export const layerStart = (parked: Effect.Effect<void>) =>
  Layer.effectDiscard(
    Effect.gen(function* () {
      const ortresd = yield* OrtresdAuthCalls;
      const config = yield* ServerConfig.ServerConfig;
      const awarenessRelay = yield* AgentAwarenessRelay.AgentAwarenessRelay;
      yield* follow(
        () => ortresd["internal.connect.catchUps"](),
        awarenessRelay.requestCatchUp(),
      ).pipe(Effect.forkScoped);
      // ortresd limits what the relay may take of this, and goes on when this server is gone.
      const stop = ortresd["internal.connect.stop"]().pipe(
        Effect.timeout("20 seconds"),
        Effect.catchCause(() => Effect.logWarning("ortresd did not say that Ortres Connect ended")),
        Effect.asVoid,
      );
      // As in server.ts: a trial of an update cleans up itself, and a failed standby must not end
      // the tunnel of the active server.
      const stopsBeforeActivation = yield* pendingServiceUpdateExists;
      if (stopsBeforeActivation) yield* Effect.addFinalizer(() => stop);
      yield* ServerActivation.forkParked(
        Effect.gen(function* () {
          if (!stopsBeforeActivation) yield* Effect.addFinalizer(() => stop);
          const server = yield* HttpServer.HttpServer;
          const listener = yield* localListener(yield* SidecarHost, server.address);
          if (listener === undefined) return;
          const scheme = isMtlsEnabled(config) ? "https" : "http";
          // Asked again, ortresd does nothing, so a lost answer costs nothing.
          yield* ortresd["internal.connect.start"]({
            localOrigin: `${scheme}://${listener.urlHost}:${listener.port}`,
          }).pipe(
            Effect.timeout("10 seconds"),
            Effect.sandbox,
            Effect.tapError(() =>
              Effect.logWarning("ortresd did not start Ortres Connect, so asking again"),
            ),
            Effect.retry(Schedule.spaced("5 seconds")),
            Effect.orDie,
          );
        }),
      );
      yield* parked;
    }),
  ).pipe(Layer.provide(OrtresdInternal.layerFromConfig));

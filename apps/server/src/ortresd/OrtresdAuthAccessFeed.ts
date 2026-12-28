import { AuthAccessStreamEvent, AuthSessionId } from "@ortres/contracts";
import * as Effect from "effect/Effect";
import * as Queue from "effect/Queue";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";

import { toAuthAccessStreamEvent } from "../auth/authAccessStreamEvent.ts";
import * as PairingGrantStore from "../auth/PairingGrantStore.ts";
import * as SessionStore from "../auth/SessionStore.ts";

const encodeEvent = Schema.encodeEffect(Schema.toCodecJson(AuthAccessStreamEvent));
// ortresd numbers the events and marks its client's session.
const NOBODY = AuthSessionId.make("ortresd");

/**
 * What `subscribeAuthAccess` needs of this server while ortresd answers it
 * (auth/access_stream.rs): first the sessions with a live socket, which only this process knows,
 * then each change.
 */
export const make = Effect.gen(function* () {
  const pairingGrants = yield* PairingGrantStore.PairingGrantStore;
  const sessions = yield* SessionStore.SessionStore;
  return Stream.unwrap(
    Effect.gen(function* () {
      const changes = yield* Queue.unbounded<
        PairingGrantStore.BootstrapCredentialChange | SessionStore.SessionCredentialChange
      >();
      // Each store subscribes only when consumed, so start both before the sessions are read.
      yield* Effect.forkScoped(
        Stream.runForEach(pairingGrants.streamChanges, (change) => Queue.offer(changes, change)),
        { startImmediately: true },
      );
      yield* Effect.forkScoped(
        Stream.runForEach(sessions.streamChanges, (change) => Queue.offer(changes, change)),
        { startImmediately: true },
      );
      const active = yield* sessions.listActive().pipe(Effect.orDie);
      const ready: unknown = {
        type: "ready",
        connectedSessionIds: active
          .filter((session) => session.connected)
          .map((session) => session.sessionId),
      };
      return Stream.concat(
        Stream.make(ready),
        Stream.fromQueue(changes).pipe(
          Stream.mapEffect((change): Effect.Effect<unknown> =>
            change.type === "connectDevicesChanged"
              ? Effect.succeed({ type: change.type })
              : encodeEvent(toAuthAccessStreamEvent(change, 0, NOBODY)).pipe(Effect.orDie),
          ),
        ),
      );
    }),
  );
});

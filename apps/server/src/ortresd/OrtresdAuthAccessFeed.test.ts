import { assert, it } from "@effect/vitest";
import { AuthSessionId } from "@ortres/contracts";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Stream from "effect/Stream";

import * as PairingGrantStore from "../auth/PairingGrantStore.ts";
import * as SessionStore from "../auth/SessionStore.ts";
import * as OrtresdAuthAccessFeed from "./OrtresdAuthAccessFeed.ts";

const at = DateTime.makeUnsafe("2027-01-15T07:00:00.000Z");
const session = (sessionId: string, connected: boolean) => ({
  sessionId: AuthSessionId.make(sessionId),
  subject: "owner",
  scopes: ["orchestration:read" as const],
  method: "bearer-access-token" as const,
  client: { deviceType: "desktop" as const },
  issuedAt: at,
  expiresAt: at,
  lastConnectedAt: null,
  connected,
  current: false,
});

it.effect("tells the connected sessions first, then each change as clients are sent it", () =>
  Effect.gen(function* () {
    const layerStores = Layer.mergeAll(
      Layer.mock(PairingGrantStore.PairingGrantStore)({
        streamChanges: Stream.make({ type: "connectDevicesChanged" as const }),
      }),
      Layer.mock(SessionStore.SessionStore)({
        cookieName: "test",
        legacyCookieName: undefined,
        streamChanges: Stream.make({
          type: "clientUpserted" as const,
          clientSession: session("one", true),
        }),
        listActive: () => Effect.succeed([session("one", true), session("two", false)]),
      }),
    );
    const told = yield* OrtresdAuthAccessFeed.make.pipe(
      Effect.flatMap((feed) => feed.pipe(Stream.take(3), Stream.runCollect)),
      Effect.provide(layerStores),
    );
    assert.deepEqual(Array.from(told), [
      { type: "ready", connectedSessionIds: ["one"] },
      { type: "connectDevicesChanged" },
      {
        version: 1,
        revision: 0,
        type: "clientUpserted",
        payload: {
          sessionId: "one",
          subject: "owner",
          scopes: ["orchestration:read"],
          permissions: ["orchestration:read"],
          method: "bearer-access-token",
          client: { deviceType: "desktop" },
          issuedAt: "2027-01-15T07:00:00.000Z",
          expiresAt: "2027-01-15T07:00:00.000Z",
          lastConnectedAt: null,
          connected: true,
          current: false,
        },
      },
    ]);
  }),
);

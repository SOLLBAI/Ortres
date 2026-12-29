import * as NodeAssert from "node:assert/strict";
import * as NodeTest from "node:test";

import { watchAccess } from "./auth-revocation-flow.mjs";

/** What the flow records of a feed that sends these events. */
function recorded(events) {
  let send;
  const feed = watchAccess({ stream: (_method, _payload, onEvent) => (send = onEvent) });
  events.forEach((event, index) => send({ version: 1, revision: index + 1, ...event }));
  return feed.take(events.length);
}

const session = (sessionId, client, connected) => ({
  type: "clientUpserted",
  payload: { sessionId, client, lastConnectedAt: connected ? "now" : null, connected },
});
const paired = session("s-1", { label: "phone", ipAddress: "127.0.0.1" }, false);
const pairedInAnotherKeyOrder = session("s-1", { ipAddress: "127.0.0.1", label: "phone" }, false);
const connected = session("s-1", { label: "phone", ipAddress: "127.0.0.1" }, true);
const removed = (sessionId) => ({ type: "clientRemoved", payload: { sessionId } });

NodeTest.test("the order of the keys in an event makes no difference", async () => {
  NodeAssert.deepEqual(
    await recorded([pairedInAnotherKeyOrder, connected]),
    await recorded([paired, connected]),
  );
});

NodeTest.test("a session that would end up shown as not connected is noticed", async () => {
  const { events } = await recorded([paired, connected]);
  NodeAssert.deepEqual(
    events.map((event) => event.payload.connected),
    [false, true],
  );
  NodeAssert.notDeepEqual((await recorded([connected, paired])).events, events);
});

NodeTest.test("sessions that end together may be told about in any order", async () => {
  const known = [paired, session("s-2", { label: "tablet" }, false)];
  const one = await recorded([...known, removed("s-1"), removed("s-2")]);
  const other = await recorded([...known, removed("s-2"), removed("s-1")]);
  NodeAssert.deepEqual(one.events, other.events);
});

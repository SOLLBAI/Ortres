/** Ending sessions over HTTP and with the CLI while their sockets are open, and a restart. */
import { authClient, bearer, comparable } from "./auth-requests.mjs";
import { sleep, unwrapExit } from "./harness.mjs";

const READ = "orchestration:read";
const NOBODY = "00000000-0000-4000-8000-000000000000";
const UUID = /[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}/g;
const TICKET = "/api/auth/websocket-ticket/rpc";

/** Watches who has access, and knows the sessions and codes by the labels they were given. */
export function watchAccess(client) {
  const events = [];
  const labels = new Map();
  const ids = new Map();
  const ofCommands = new Set();
  let taken = 0;
  const learn = (id, label) => {
    if (label === undefined || ids.get(label) === id) return;
    labels.set(id, label);
    ids.set(label, id);
  };
  client.stream("subscribeAuthAccess", {}, (event) => {
    const { payload } = event;
    const links = payload.pairingLinks ?? (event.type === "pairingLinkUpserted" ? [payload] : []);
    for (const { id, label } of links) learn(id, label && `code of ${label}`);
    const sessions = payload.clientSessions ?? (event.type === "clientUpserted" ? [payload] : []);
    for (const { sessionId, client: { label } = {} } of sessions) learn(sessionId, label);
    // A `t3` command works in a short session of its own. Node never tells about it, as the command
    // writes it from another process; ortresd, which makes it for the command, does.
    if (event.type === "clientUpserted" && payload.client?.label === "t3 cli") {
      ofCommands.add(payload.sessionId);
    }
    events.push(event);
  });
  const named = (value) => {
    let text = JSON.stringify(comparable(value));
    for (const [id, label] of labels) text = text.replaceAll(id, `<${label}>`);
    // The code the server made for itself at its start, which it never lists.
    return JSON.parse(text.replace(UUID, "<not listed>"));
  };
  const isCompared = ({ payload }) => !ofCommands.has(payload.sessionId);
  const until = async (ready) => {
    const started = Date.now();
    while (!ready() && Date.now() - started < 5000) await sleep(20);
  };
  return {
    named,
    /** The session of a label, once the server told about it. */
    async idOf(label) {
      await until(() => ids.has(label));
      if (!ids.has(label)) throw new Error(`The access feed never named ${label}`);
      return ids.get(label);
    },
    /**
     * The next `count` events, and any that come right behind them, without their numbers. Sessions
     * that end together are told about in no fixed order, so the events are sorted by whom they are
     * about. Those about one session keep their order: the last one is what a client goes on showing.
     */
    async take(count) {
      await until(() => events.slice(taken).filter(isCompared).length >= count);
      await sleep(250);
      const next = events.slice(taken);
      taken = events.length;
      const revisions = next.map(({ revision }) => revision);
      return {
        inOrder: revisions.every((revision, index) => revision === revisions[0] + index),
        events: next
          .filter(isCompared)
          .map(({ revision: _revision, ...event }) => named(event))
          .map((event) => [event.payload.sessionId ?? event.payload.id ?? "", event])
          .sort(([left], [right]) => (left < right ? -1 : left > right ? 1 : 0))
          .map(([, event]) => event),
      };
    },
  };
}

export const authRevocationFlow = {
  name: "auth-revocation",
  async run({ startPeer, repoRoot }, record) {
    let backend = await startPeer();
    let stopped = false;
    const open = [];
    try {
      const { client, tmp, token } = backend;
      const auth = authClient(backend, repoRoot, record);
      const { call, cli } = auth;
      const admin = bearer(token);
      const feed = watchAccess(client);
      record("feed: at the start", await feed.take(1));

      /** Pairs, opens a socket and proves that it answers. */
      const enter = async (label, scopes) => {
        const own = await auth.pair(label, scopes);
        const headers = bearer(own);
        const unused = await auth.ticketFor(headers);
        const socket = await auth.connect({ wsTicket: await auth.ticketFor(headers) });
        open.push(socket);
        unwrapExit(await socket.request("server.getSettings", {}), `${label}: settings`);
        return { label, headers, unused, socket, id: await feed.idOf(label) };
      };
      /** What a revoked session finds: a closed socket, and no way back with what it holds. */
      const isOut = async (step, session) => {
        const ending = await session.socket.closed();
        record(`${step}: socket`, ending);
        if (typeof ending === "string") throw new Error(`${step}: the socket is ${ending}`);
        await call(`${step}: token`, 401, "POST", TICKET, { headers: session.headers });
        await auth.upgrade(`${step}: ticket from before`, 401, { wsTicket: session.unused });
      };
      const isIn = async (step, session) => {
        unwrapExit(await session.socket.request("server.getSettings", {}), step);
        await call(undefined, 200, "POST", TICKET, { headers: session.headers });
        record(step, "socket and token still work");
      };
      const revoke = (step, status, headers, sessionId) =>
        call(step, status, "POST", "/api/auth/clients/revoke", { headers, json: { sessionId } });

      const phone = await enter("phone", [READ]);
      // The code, the code taken, the session, the open socket.
      record("feed: a phone pairs and connects", await feed.take(4));
      phone.socket.close();
      record("feed: the phone disconnects", await feed.take(1));
      phone.socket = await auth.connect({ wsTicket: await auth.ticketFor(phone.headers) });
      open.push(phone.socket);
      const tablet = await enter("tablet");
      const laptop = await enter("laptop");
      await feed.take(9);

      const refused = [];
      phone.socket.stream(
        "subscribeAuthAccess",
        {},
        () => {},
        (exit) => refused.push(exit),
      );
      await sleep(300);
      record("phone: feed without its scope", refused);
      if (refused.length !== 1) throw new Error("The access feed did not refuse the phone");
      await revoke("phone: revoke without the scope", 403, phone.headers, laptop.id);
      await call("phone: revoke all others", 403, "POST", "/api/auth/clients/revoke-others", {
        headers: phone.headers,
      });
      await revoke("laptop: revoke itself", 403, laptop.headers, laptop.id);
      await revoke("revoke with no credential", 401, {}, laptop.id);
      await revoke("revoke an unknown session", 200, admin, NOBODY);
      await isIn("laptop: after the refusals", laptop);

      await revoke("revoke the phone over HTTP", 200, admin, phone.id);
      await isOut("phone after HTTP", phone);
      await revoke("revoke the phone again", 200, admin, phone.id);
      record("feed: the phone is revoked", await feed.take(2));

      const revokeByCli = async (id) => feed.named(await cli("session", "revoke", id));
      // The CLI asks with a session of its own, so it can end any other, unlike the laptop itself.
      const [ended, unknown] = await Promise.all([revokeByCli(laptop.id), revokeByCli(NOBODY)]);
      record("revoke the laptop with the CLI", ended);
      record("revoke an unknown session with the CLI", unknown);
      await isOut("laptop after the CLI", laptop);
      record("feed: the laptop is revoked", await feed.take(2));
      await isIn("tablet: after the others went", tablet);

      const desk = await enter("desk");
      const spare = await auth.createCode(undefined, { label: "spare" });
      await feed.take(5);
      await call("revoke all others", 200, "POST", "/api/auth/clients/revoke-others", {
        headers: admin,
      });
      await isOut("tablet after all others", tablet);
      await isOut("desk after all others", desk);
      await auth.exchange("a code from before all others went", 401, spare.credential);
      // Each session twice, the spare code, and the code the server made for itself at its start.
      record("feed: all others are revoked", await feed.take(6));
      await call("revoke all others again", 200, "POST", "/api/auth/clients/revoke-others", {
        headers: admin,
      });
      unwrapExit(await client.request("server.getSettings", {}), "The session that revoked");

      const kept = await enter("kept");
      const gone = await enter("gone");
      await revoke(undefined, 200, admin, gone.id);
      const code = await auth.createCode(undefined, { label: "unspent" });
      const browserCode = await auth.createCode(undefined, { label: "browser" });
      const browser = await call(undefined, 200, "POST", "/api/auth/browser-session", {
        json: { credential: browserCode.credential },
      });
      const cookie = browser.headers.getSetCookie()[0].split(";")[0].split("=").slice(1).join("=");
      const revokedCode = await auth.createCode(undefined, { label: "revoked" });
      await call(undefined, 200, "POST", "/api/auth/pairing-links/revoke", {
        headers: admin,
        json: { id: revokedCode.id },
      });

      stopped = true;
      await backend.stop({ keep: true });
      backend = await startPeer({ tmp, token });
      stopped = false;
      const after = authClient(backend, repoRoot, record);
      const again = watchAccess(backend.client);
      record("restart: who has access", await again.take(1));
      const state = async (step, headers) =>
        (await after.call(step, 200, "GET", "/api/auth/session", { headers })).body;
      const { auth: descriptor } = await state("restart: the kept session", kept.headers);
      // The name has the port in it, and this server listens on another one.
      const signedIn = await state("restart: a browser", {
        cookie: `${descriptor.sessionCookieName}=${cookie}`,
      });
      if (!signedIn.authenticated) throw new Error("The restart signed the browser out");
      await after.call("restart: the kept session asks", 200, "POST", TICKET, {
        headers: kept.headers,
      });
      await after.upgrade("restart: a ticket from before", 101, { wsTicket: kept.unused });
      for (const session of [phone, laptop, tablet, desk, gone]) {
        const step = `restart: ${session.label}`;
        await after.call(step, 401, "POST", TICKET, { headers: session.headers });
      }
      await after.upgrade("restart: a revoked session's ticket", 401, { wsTicket: gone.unused });
      await after.exchange("restart: a revoked code", 401, revokedCode.credential);
      await after.exchange("restart: an unspent code", 200, code.credential);
      await after.exchange("restart: the spent code", 401, code.credential);
    } finally {
      for (const socket of open) socket.close();
      if (!stopped) await backend.stop();
    }
  },
};

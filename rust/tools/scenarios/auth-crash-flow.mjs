/**
 * The server is killed while clients are connected: nobody gets in until one starts again.
 */
import * as NodeFS from "node:fs";

import { authClient, bearer } from "./auth-requests.mjs";
import { sleep, unwrapExit } from "./harness.mjs";

const TICKET = "/api/auth/websocket-ticket/rpc";
const DOWNLOAD = "/api/preview-stream/download";

const check = (ok, message) => {
  if (!ok) throw new Error(message);
};

export const authCrashFlow = {
  name: "auth-crash",
  async run({ startPeer, repoRoot }, record) {
    let backend = await startPeer();
    const { tmp, token, origin } = backend;
    const open = [];
    try {
      const auth = authClient(backend, repoRoot, record);
      const { call } = auth;

      const phone = bearer(await auth.pair("phone"));
      const issued = JSON.parse(await auth.cli("session", "issue", "--json", "--label", "gone"));
      const gone = bearer(issued.token);
      const tickets = {
        socket: await auth.ticketFor(phone),
        media: await auth.ticketFor(phone, "/media"),
      };
      await call(undefined, 200, "POST", "/api/auth/clients/revoke", {
        headers: bearer(token),
        json: { sessionId: issued.sessionId },
      });

      /** The status of each way in that `phone` holds, at one address. */
      const tryAll = async (at) => {
        const ask = (path, options) =>
          fetch(`${at}${path}`, { ...options, signal: AbortSignal.timeout(5000) }).then(
            async (response) => {
              await response.body?.cancel();
              return response.status;
            },
            () => "no answer",
          );
        const [socket, media, ticket] = await Promise.all([
          Promise.race([
            auth.askUpgrade({ wsTicket: tickets.socket }, { at }).then(
              ({ status }) => status,
              () => "no answer",
            ),
            sleep(5000).then(() => "no answer"),
          ]),
          ask(`${DOWNLOAD}?${new URLSearchParams({ wsTicket: tickets.media })}`),
          ask(TICKET, { method: "POST", headers: phone }),
        ]);
        return { socket, media, ticket };
      };
      // There is no such download, which only a client that is let in is told.
      const LET_IN = { socket: 101, media: 404, ticket: 200 };
      const before = await tryAll(origin);
      record("before: at the server", before);
      check(
        JSON.stringify(before) === JSON.stringify(LET_IN),
        `The phone did not get in: ${JSON.stringify(before)}`,
      );
      const socket = await auth.connect({ wsTicket: await auth.ticketFor(phone) }, origin);
      open.push(socket);
      unwrapExit(await socket.request("server.getSettings", {}), "server.getSettings");

      const crashed = backend;
      backend = undefined;
      await crashed.crash(async () => {
        const isClosed = typeof (await socket.closed()) !== "string";
        record("crash: sockets closed", isClosed);
        check(isClosed, "A socket outlived the server");
        const answers = new Set();
        for (let round = 0; round < 5; round += 1) {
          const answer = await tryAll(origin);
          answers.add(JSON.stringify(answer));
          for (const [way, status] of Object.entries(answer)) {
            check(status !== LET_IN[way], `The phone got in by its ${way} without a server`);
          }
          await sleep(400);
        }
        // Not compared: what is left of the server depends on which one it was.
        console.log(`[auth-crash] answers without a server: ${[...answers].join(", ")}`);
      });

      backend = await startPeer({ tmp, token });
      const after = authClient(backend, repoRoot, record);
      await after.call("restart: the phone", 200, "POST", TICKET, { headers: phone });
      await after.upgrade("restart: its ticket from before", 101, { wsTicket: tickets.socket });
      await after.call("restart: the revoked session", 401, "POST", TICKET, { headers: gone });
      const { credential } = await after.createCode(undefined);
      await after.exchange("restart: a new device", 200, credential);
      const sessions = JSON.parse(await after.cli("session", "list", "--json"));
      check(
        sessions.some(({ client }) => client?.label === "phone"),
        "The CLI does not see the phone",
      );
    } finally {
      for (const socket of open) socket.close();
      if (backend === undefined) NodeFS.rmSync(tmp, { recursive: true, force: true });
      else await backend.stop();
    }
  },
};

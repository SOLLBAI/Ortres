/**
 * ortresd is killed while clients are connected: nobody gets in until a server starts again. Only a
 * run with `--rust-auth` shows what Node does alone, when it is ortresd that signs clients in.
 */
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import { authClient, bearer } from "./auth-requests.mjs";
import { isSignInTaken, sleep, unwrapExit } from "./harness.mjs";

const TICKET = "/api/auth/websocket-ticket/rpc";
const DOWNLOAD = "/api/preview-stream/download";

const check = (ok, message) => {
  if (!ok) throw new Error(message);
};

export const authCrashFlow = {
  name: "auth-crash",
  async run({ startPeer, repoRoot }, record) {
    let listeners;
    const prepare = (folder) => {
      listeners = NodePath.join(folder, "listeners");
      const hook = new URL("./note-listeners.mjs", import.meta.url).href;
      return {
        env: {
          NODE_OPTIONS: `${process.env.NODE_OPTIONS ?? ""} --import=${hook}`,
          SCENARIO_LISTENERS: listeners,
        },
      };
    };
    let backend = await startPeer({ prepare });
    const { tmp, token, origin } = backend;
    const open = [];
    try {
      const auth = authClient(backend, repoRoot, record);
      const { call } = auth;

      // Node's own address, where it answers without ortresd in between.
      const isAlone = ["node", "without-node"].includes(backend.backend);
      const ports =
        backend.backend === "without-node"
          ? [new URL(origin).port]
          : [...new Set(NodeFS.readFileSync(listeners, "utf8").trim().split("\n"))];
      const doors = [];
      for (const port of ports) {
        const door = `http://127.0.0.1:${port}`;
        const found = await fetch(`${door}/.well-known/t3/environment`).catch(() => undefined);
        await found?.body?.cancel();
        if (found?.status === 200) doors.push(door);
      }
      const inner = doors.find((door) => door !== origin) ?? origin;
      check(doors.includes(inner), "Node listens nowhere");
      check((inner === origin) === isAlone, "Node is not behind ortresd");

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
      // Node hands no ticket out while ortresd signs clients in, so that one may differ.
      const direct = await tryAll(inner);
      check(
        direct.socket === LET_IN.socket && direct.media === LET_IN.media,
        "The phone did not get in at Node's own address, so its refusal there would prove nothing",
      );

      // A Node that signs clients in itself goes on doing so for the moment it is left alone.
      const refusing = isSignInTaken(backend.home) ? [origin, inner] : [origin];
      const sockets = [];
      for (const at of refusing) {
        const socket = await auth.connect({ wsTicket: await auth.ticketFor(phone) }, at);
        open.push(socket);
        sockets.push(socket);
        unwrapExit(await socket.request("server.getSettings", {}), "server.getSettings");
      }

      const crashed = backend;
      backend = undefined;
      await crashed.crash(async () => {
        const endings = await Promise.all(sockets.map((socket) => socket.closed()));
        const isClosed = endings.every((ending) => typeof ending !== "string");
        record("crash: sockets closed", isClosed);
        check(isClosed, "A socket outlived ortresd");
        const answers = new Set();
        // Node asks for its connection back once a second.
        for (let round = 0; round < 5; round += 1) {
          for (const at of refusing) {
            const answer = await tryAll(at);
            answers.add(`${at === origin ? "server" : "Node"} ${JSON.stringify(answer)}`);
            for (const [way, status] of Object.entries(answer)) {
              check(status !== LET_IN[way], `The phone got in by its ${way} without ortresd`);
            }
          }
          await sleep(400);
        }
        // Not compared: what is left of the server depends on who started it.
        console.log(`[auth-crash] answers without ortresd: ${[...answers].join(", ")}`);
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

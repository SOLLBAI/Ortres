/** Sign-in as every part of the server asks for it, then the same home on Node and back again. */
import * as NodeNet from "node:net";

import { authClient, bearer, comparable, mcpApp, signInMcpApp } from "./auth-requests.mjs";
import { sleep, unwrapExit } from "./harness.mjs";

const READ = "orchestration:read";
const TICKET = "/api/auth/websocket-ticket/rpc";
const OTHERS = "/api/auth/clients/revoke-others";

const check = (ok, message) => {
  if (!ok) throw new Error(message);
};

/** What `/mcp` answers a client that opens a session: the status alone, as this is about who asks. */
async function openMcp(origin, token) {
  const response = await fetch(`${origin}/mcp`, {
    method: "POST",
    headers: {
      ...bearer(token),
      "content-type": "application/json",
      accept: "application/json, text/event-stream",
    },
    body: JSON.stringify({
      jsonrpc: "2.0",
      id: 1,
      method: "initialize",
      params: {
        protocolVersion: "2025-06-18",
        capabilities: {},
        clientInfo: { name: "scenario", version: "1.0.0" },
      },
    }),
  });
  await response.body?.cancel();
  return response.status;
}

/** A program on this machine that sends back what it gets, and its port. */
async function startEcho() {
  const server = NodeNet.createServer((socket) => {
    socket.on("error", () => {});
    socket.pipe(socket);
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  return { port: server.address().port, close: () => server.close() };
}

async function openTunnel(origin, port, ticket) {
  const query = new URLSearchParams({ port: String(port), wsTicket: ticket });
  const ws = new WebSocket(`${origin.replace(/^http/, "ws")}/api/preview/tunnel?${query}`);
  ws.binaryType = "arraybuffer";
  const closed = new Promise((resolve) => ws.addEventListener("close", () => resolve("closed")));
  await new Promise((resolve, reject) => {
    ws.addEventListener("open", resolve);
    ws.addEventListener("error", () => reject(new Error("The preview tunnel did not open")));
  });
  return {
    close: () => ws.close(),
    closed: () => Promise.race([closed, sleep(5000).then(() => "still open after 5 seconds")]),
    echo: (text) =>
      new Promise((resolve, reject) => {
        ws.addEventListener("message", ({ data }) => resolve(Buffer.from(data).toString("utf8")), {
          once: true,
        });
        closed.then(() => reject(new Error("The preview tunnel closed")));
        ws.send(Buffer.from(text));
      }),
  };
}

export const authServerFlow = {
  name: "auth-server",
  async run({ startPeer, repoRoot }, record) {
    const [first, peer] = await Promise.allSettled([startPeer(), startPeer()]);
    const running = new Set([first, peer].flatMap(({ value }) => value ?? []));
    const open = [];
    let echo;
    try {
      for (const { reason } of [first, peer]) if (reason !== undefined) throw reason;
      let backend = first.value;
      const linked = peer.value;
      const { tmp, token, client } = backend;
      const auth = authClient(backend, repoRoot, record);
      const { call, cli, exchange } = auth;
      const admin = bearer(token);
      const cookieOf = (answer) => ({ cookie: answer.headers.getSetCookie()[0].split(";")[0] });
      const enter = async (headers) => {
        const socket = await auth.connect({ wsTicket: await auth.ticketFor(headers) });
        open.push(socket);
        unwrapExit(await socket.request("server.getSettings", {}), "server.getSettings");
        return socket;
      };
      const isClosed = async (step, socket) => {
        const ending = await socket.closed();
        record(step, ending);
        check(ending !== "still open after 5 seconds", `${step}: the socket is ${ending}`);
      };
      const mcp = async (step, status, own, server = backend) => {
        const answer = await openMcp(server.origin, own);
        record(step, answer);
        check(answer === status, `${step}: HTTP ${answer} instead of ${status}`);
      };

      // The app opens a desktop server without a link.
      let owner;
      if (backend.backend === "desktop") {
        const { credential } = await auth.createCode(undefined);
        owner = cookieOf(
          await call(undefined, 200, "POST", "/api/auth/browser-session", { json: { credential } }),
        );
      } else {
        const link = new URL(backend.startupLink() ?? "missing:");
        const credential = new URLSearchParams(link.hash.slice(1)).get("token");
        check(link.origin === backend.origin && credential, "The server printed no link to itself");
        const use = (step, status) =>
          call(step, status, "POST", "/api/auth/browser-session", { json: { credential } });
        owner = cookieOf(await use("startup link", 200));
        await use("startup link again", 401);
      }

      // The commands beside the running server.
      const issued = JSON.parse(await cli("session", "issue", "--json", "--label", "from the CLI"));
      record("CLI session", { scopes: issued.scopes, subject: issued.subject });
      const made = await enter(bearer(issued.token));
      const code = JSON.parse(await cli("pairing", "create", "--json", "--label", "CLI code"));
      const [sessions, codes] = (
        await Promise.all([cli("session", "list", "--json"), cli("pairing", "list", "--json")])
      ).map((text) => JSON.parse(text));
      const listed = sessions.find(({ sessionId }) => sessionId === issued.sessionId);
      // Whether it is connected only the server knows, which not every command asks.
      record("CLI lists the session", { label: listed?.client?.label });
      check(listed !== undefined, "The CLI does not see its own session");
      const shown = codes.find(({ id }) => id === code.id);
      record("CLI lists the code", { label: shown?.label });
      check(shown !== undefined, "The CLI does not see its own code");
      const outputs = JSON.stringify([sessions, codes]);
      check(!outputs.includes(issued.token), "A list has a token in it");
      check(!outputs.includes(code.credential), "A list has a code in it");
      await Promise.all([
        cli("session", "revoke", issued.sessionId),
        cli("pairing", "revoke", code.id),
      ]);
      await isClosed("CLI revoked: socket", made);
      await call("CLI revoked: token", 401, "POST", TICKET, { headers: bearer(issued.token) });
      await exchange("CLI revoked: code", 401, code.credential);

      // The routes that take a ticket for media, one of which stays open.
      const phone = bearer(await auth.pair("phone"));
      const download = async (step, status, query) =>
        call(step, status, "GET", `/api/preview-stream/download?${new URLSearchParams(query)}`);
      await download("media: no ticket", 401, {});
      await download("media: a ticket", 404, { wsTicket: await auth.ticketFor(phone, "/media") });
      await download("media: a ticket for the socket", 401, {
        wsTicket: await auth.ticketFor(phone),
      });
      const reader = bearer(await auth.pair("files only", ["filesystem:read"]));
      await download("media: without the scope", 403, {
        wsTicket: await auth.ticketFor(reader, "/media"),
      });
      echo = await startEcho();
      const unused = await auth.ticketFor(phone, "/media");
      const tunnel = await openTunnel(
        backend.origin,
        echo.port,
        await auth.ticketFor(phone, "/media"),
      );
      open.push(tunnel);
      record("tunnel: echo", await tunnel.echo("hello"));
      const phoneSocket = await enter(phone);
      const { clientSessions } = await new Promise((resolve) => {
        const feed = client.stream("subscribeAuthAccess", {}, ({ type, payload }) => {
          if (type !== "snapshot") return;
          feed.interrupt();
          resolve(payload);
        });
      });
      const phoneId = clientSessions.find((session) => session.client.label === "phone").sessionId;
      await call("revoke the phone", 200, "POST", "/api/auth/clients/revoke", {
        headers: admin,
        json: { sessionId: phoneId },
      });
      await isClosed("phone revoked: tunnel", tunnel);
      await isClosed("phone revoked: socket", phoneSocket);
      await download("phone revoked: media", 401, { wsTicket: unused });

      // An app that signs in to `/mcp`, let in by its owner's browser and by a code.
      const app = await mcpApp(auth);
      const approval = async (headers) =>
        (
          await call(undefined, 200, "POST", "/oauth/mcp/approval", {
            headers,
            json: app.authorization,
          })
        ).body;
      const page = await approval(owner);
      record("app: the owner's page", {
        name: page.clientName,
        access: page.oneClickAccess,
        mayApprove: typeof page.csrfToken,
      });
      record("app: a stranger's page", typeof (await approval({})).csrfToken);
      const decision = { _tag: "browser-session", access: "read-only", csrfToken: page.csrfToken };
      const refused = await call(undefined, 400, "POST", "/oauth/mcp/decision", {
        json: { authorization: app.authorization, decision },
      });
      record("app: a stranger approves", comparable(refused.body));
      const granted = await app.exchange(200, await app.decide(decision, owner));
      record("app: token", comparable(granted.body));
      const appToken = granted.body.access_token;
      await mcp("app: opens /mcp", 200, appToken);
      await call("app: not on /ws", 401, "POST", TICKET, { headers: bearer(appToken) });
      await mcp("a device: not on /mcp", 401, token);
      await call(undefined, 200, "POST", "/oauth/mcp/revoke", { form: { token: appToken } });
      await mcp("app: after it signed out", 401, appToken);
      const byCode = await signInMcpApp(auth, "full-access");
      await mcp("app: let in by a code", 200, byCode);

      // What an app reads before its owner is asked, and how it learns that this failed.
      const read = (path) => call(undefined, 200, "GET", `/.well-known/${path}`);
      const documents = await Promise.all(
        ["oauth-protected-resource/mcp", "oauth-authorization-server"].map(read),
      );
      record(
        "app: documents",
        documents.map(({ body }) =>
          JSON.parse(JSON.stringify(body).replaceAll(backend.origin, "<server>")),
        ),
      );
      const authorize = async (status, change = {}) => {
        const query = new URLSearchParams({ ...app.authorization, ...change });
        const path = `/oauth/mcp/authorize?${query}`;
        const answer = await call(undefined, status, "GET", path);
        return { query, location: answer.headers.get("location"), body: answer.body };
      };
      const asked = await authorize(302);
      check(asked.location === `/connect-agent?${asked.query}`, "The app is not sent to the page");
      const told = new URL((await authorize(302, { code_challenge_method: "plain" })).location);
      record("app: without a safe challenge", told.searchParams.get("error"));
      check(told.searchParams.get("iss") === backend.origin, "The refusal names no issuer");
      const unknown = await authorize(400, { client_id: "unknown.app" });
      record("app: unknown", unknown.body);
      const denied = await call(undefined, 200, "POST", "/oauth/mcp/decision", {
        json: { authorization: app.authorization, decision: { _tag: "deny" } },
      });
      record("app: denied", new URL(denied.body.redirectTo).searchParams.get("error"));

      // Another environment that links here with full access gets codes for its own clients.
      for (const server of [client, linked.client]) {
        const patch = { linkedEnvironmentsEnabled: true };
        unwrapExit(await server.request("server.updateSettings", { patch }), "linked environments");
      }
      const away = authClient(linked, repoRoot, record);
      const ask = async (method, payload) =>
        unwrapExit(await client.request(`peerLinks.${method}`, payload), `peerLinks.${method}`);
      const link = async (pairingCode, access) =>
        ask("link", { url: linked.origin, pairingCode, access });
      const { environmentId } = await link(
        (await away.createCode(undefined)).credential,
        "full-access",
      );
      const forClient = await ask("pairClient", { environmentId });
      record("peer: code for a client", forClient.type);
      check(forClient.type === "credential", `No code for a client: ${forClient.reason}`);
      await away.exchange("peer: the client pairs there", 200, forClient.credential);
      const forLink = await ask("pairLink", { environmentId, access: "read-only" });
      record("peer: code for a link", forLink.type);
      check(forLink.type === "credential", `No code for a link: ${forLink.reason}`);
      record("peer: links with it", (await link(forLink.credential, "read-only")).access);
      const linkToken = await signInMcpApp(auth, "full-access", { link: true });
      const thread = "/api/links/thread/item?thread=missing&item=missing";
      await call("peer: a thread, as nobody", 401, "GET", thread);
      await call("peer: a thread, as an app", 403, "GET", thread, { headers: bearer(byCode) });
      await call("peer: a missing thread", 404, "GET", thread, { headers: bearer(linkToken) });

      // Ending every other session ends a sign-in that was approved and not finished.
      const desk = await enter(bearer(await auth.pair("desk")));
      const waiting = await mcpApp(auth);
      const { credential } = await auth.createCode(undefined, { access: "read-only" });
      const approved = await waiting.decide({
        _tag: "pairing-code",
        access: "read-only",
        code: credential,
      });
      await call("revoke all others", 200, "POST", OTHERS, { headers: admin });
      await isClosed("all others: socket", desk);
      record("all others: approved app", comparable((await waiting.exchange(400, approved)).body));
      await mcp("all others: app", 401, byCode);

      const kept = bearer(await auth.pair("kept", [READ]));
      const keptTicket = await auth.ticketFor(kept);
      const keptApp = await signInMcpApp(auth, "read-only");
      const unspent = await auth.createCode(undefined, { label: "unspent" });
      const goOn = async (options) => {
        running.delete(backend);
        await backend.stop({ keep: true });
        backend = await startPeer({ tmp, token, ...options });
        running.add(backend);
        return authClient(backend, repoRoot, record);
      };
      /** With the same rows, key and tokens, whoever wrote them. */
      const isSame = async (step, on) => {
        await on.call(`${step}: the kept session`, 200, "POST", TICKET, { headers: kept });
        await on.call(`${step}: the phone`, 401, "POST", TICKET, { headers: phone });
        await mcp(`${step}: the kept app`, 200, keptApp);
        await mcp(`${step}: the app that signed out`, 401, appToken);
      };

      const alone = await goOn({ backend: "node" });
      await isSame("on Node", alone);
      await alone.upgrade("on Node: a ticket from before", 101, { wsTicket: keptTicket });
      await alone.exchange("on Node: the unspent code", 200, unspent.credential);
      const nodeCode = await alone.createCode(undefined, { label: "of Node" });
      const nodeSession = bearer(await alone.pair("made by Node"));

      const back = await goOn({});
      await isSame("back again", back);
      await back.call("back again: Node's session", 200, "POST", TICKET, { headers: nodeSession });
      await back.exchange("back again: Node's code", 200, nodeCode.credential);
      await back.exchange("back again: the code spent on Node", 401, unspent.credential);
    } finally {
      for (const socket of open) socket.close();
      echo?.close();
      await Promise.all([...running].map((server) => server.stop()));
    }
  },
};

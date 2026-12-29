/** A server that asks its clients for a certificate, and what sign-in then says of its address. */
import * as NodeFS from "node:fs";
import * as NodeHttps from "node:https";
import * as NodePath from "node:path";

import { authClient, bearer, comparable } from "./auth-requests.mjs";

const check = (ok, message) => {
  if (!ok) throw new Error(message);
};

/** The answer, or `undefined` when the server cut the connection without one. */
const ask = (origin, { agent, method = "GET", path, headers = {}, json }) =>
  new Promise((resolve, reject) => {
    const body = json === undefined ? undefined : JSON.stringify(json);
    const request = NodeHttps.request(`${origin}${path}`, {
      agent,
      method,
      headers: { ...(body ? { "content-type": "application/json" } : {}), ...headers },
      timeout: 15_000,
    });
    request.on("timeout", () => reject(new Error(`${path}: no answer`)));
    request.on("error", () => resolve(undefined));
    request.on("upgrade", (response, socket) => {
      socket.on("error", () => {});
      socket.destroy();
      resolve({ status: response.statusCode });
    });
    request.on("response", (response) => {
      let text = "";
      response.setEncoding("utf8");
      response.on("data", (data) => (text += data));
      response.on("error", () => resolve(undefined));
      response.on("end", () => {
        const isJson = response.headers["content-type"]?.startsWith("application/json");
        resolve({
          status: response.statusCode,
          cookies: response.headers["set-cookie"] ?? [],
          body: isJson ? JSON.parse(text) : text,
        });
      });
    });
    request.end(body);
  });

export const authMtlsFlow = {
  name: "auth-mtls",
  mtls: true,
  async run({ startPeer, repoRoot }, record) {
    const server = await startPeer({ mtls: true });
    const agents = [];
    try {
      const { origin } = server;
      check(origin.startsWith("https://"), `The server published ${origin}`);
      const { cli } = authClient(server, repoRoot, record);
      const issue = async (label) => {
        const folder = NodePath.join(server.tmp, label);
        const issued = JSON.parse(
          await cli("mtls", "issue", "--label", label, "--out-dir", folder, "--json"),
        );
        return {
          id: issued.client.id,
          cert: NodeFS.readFileSync(issued.certPath),
          key: NodeFS.readFileSync(issued.keyPath),
          ca: NodeFS.readFileSync(issued.caCertPath),
        };
      };
      const agentOf = (options) => {
        const agent = new NodeHttps.Agent({ keepAlive: true, maxSockets: 1, ...options });
        agents.push(agent);
        return agent;
      };
      const [phone, laptop] = [await issue("phone"), await issue("laptop")];
      const { ca, cert, key } = phone;
      const onPhone = agentOf({ ca, cert, key });
      const statusOf = async (agent) =>
        (await ask(origin, { agent, path: "/api/auth/session" }))?.status ?? "cut off";

      record("with a certificate", await statusOf(onPhone));
      record("without a certificate", await statusOf(agentOf({ ca })));
      record("over TLS 1.2", await statusOf(agentOf({ ca, cert, key, maxVersion: "TLSv1.2" })));

      const post = (path, options) =>
        ask(origin, { agent: onPhone, method: "POST", path, ...options });
      const code = await post("/api/auth/pairing-token", {
        headers: bearer(server.token),
        json: {},
      });
      check(code?.status === 200, `No pairing code: HTTP ${code?.status}`);
      const { credential } = code.body;
      const signedIn = await post("/api/auth/browser-session", { json: { credential } });
      record("cookie", {
        status: signedIn.status,
        attributes: signedIn.cookies.map((cookie) =>
          cookie
            .split("; ")
            .slice(1)
            .filter((attribute) => !/^(expires|max-age)=/i.test(attribute)),
        ),
      });
      const document = await ask(origin, {
        agent: onPhone,
        path: "/.well-known/oauth-protected-resource/mcp",
      });
      record("address in the documents", {
        status: document.status,
        body: JSON.parse(JSON.stringify(document.body).replaceAll(origin, "<server>")),
      });
      const ticket = await post("/api/auth/websocket-ticket/rpc", {
        headers: bearer(server.token),
      });
      record("ticket", { status: ticket.status, body: comparable(ticket.body) });
      const query = new URLSearchParams({
        orchestrationProtocol: "2",
        wsTicket: ticket.body.ticket,
      });
      const upgraded = await ask(origin, {
        agent: agentOf({ ca, cert, key }),
        path: `/ws?${query}`,
        headers: {
          connection: "Upgrade",
          upgrade: "websocket",
          "sec-websocket-version": "13",
          "sec-websocket-key": Buffer.alloc(16, 1).toString("base64"),
        },
      });
      record("socket", upgraded?.status ?? "cut off");

      // The connection of the phone is still open.
      await cli("mtls", "revoke", phone.id);
      record("revoked: the open connection", await statusOf(onPhone));
      record("revoked: a new connection", await statusOf(agentOf({ ca, cert, key })));
      record(
        "revoked: another certificate",
        await statusOf(agentOf({ ca: laptop.ca, cert: laptop.cert, key: laptop.key })),
      );
    } finally {
      for (const agent of agents) agent.destroy();
      await server.stop();
    }
  },
};

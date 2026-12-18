// Records Node's raw `server.getSettings` answer for every SettingsClient combination.
// Usage: node record.mjs --url http://127.0.0.1:PORT --token-file FILE --fixture NAME --out FILE
import * as NodeFS from "node:fs";
import * as NodeUtil from "node:util";

const { values } = NodeUtil.parseArgs({
  options: {
    url: { type: "string" },
    "token-file": { type: "string" },
    fixture: { type: "string" },
    out: { type: "string" },
  },
});

// SETTINGS_SECRET_REFERENCES_CAPABILITY and HTTP_USAGE_LIMIT_SOURCES_CAPABILITY in
// packages/contracts/src/environment.ts.
const CLIENTS = [
  { secretReferences: false, httpUsageLimitSources: false, capabilities: [] },
  { secretReferences: true, httpUsageLimitSources: false, capabilities: ["settingsSecretReferences"] },
  { secretReferences: false, httpUsageLimitSources: true, capabilities: ["httpUsageLimitSources"] },
  {
    secretReferences: true,
    httpUsageLimitSources: true,
    capabilities: ["settingsSecretReferences", "httpUsageLimitSources"],
  },
];

const token = NodeFS.readFileSync(values["token-file"], "utf8").trim();
const origin = new URL(values.url);

async function ticket() {
  const response = await fetch(`${origin.origin}/api/auth/websocket-ticket/rpc`, {
    method: "POST",
    headers: { authorization: `Bearer ${token}` },
  });
  if (!response.ok) throw new Error(`ticket: ${response.status}`);
  return (await response.json()).ticket;
}

async function getSettings(capabilities) {
  const url = new URL(origin.origin);
  url.protocol = "ws:";
  url.pathname = "/ws";
  url.search = `?orchestrationProtocol=2&wsTicket=${encodeURIComponent(await ticket())}${
    capabilities.length > 0 ? `&clientCapabilities=${capabilities.join(",")}` : ""
  }`;
  const socket = new WebSocket(url);
  return await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error("timeout")), 30_000);
    socket.addEventListener("open", () => {
      socket.send(
        JSON.stringify({
          _tag: "Request",
          id: "1",
          tag: "server.getSettings",
          payload: {},
          headers: [],
        }),
      );
    });
    socket.addEventListener("message", (event) => {
      for (const line of String(event.data).split("\n")) {
        if (line.length === 0) continue;
        const message = JSON.parse(line);
        if (message._tag === "Ping") {
          socket.send(JSON.stringify({ _tag: "Pong" }));
          continue;
        }
        if (message._tag === "Exit" && message.requestId === "1") {
          clearTimeout(timer);
          socket.close();
          resolve(message.exit);
        }
      }
    });
    socket.addEventListener("error", (error) => reject(error));
  });
}

const lines = [];
for (const client of CLIENTS) {
  const exit = await getSettings(client.capabilities);
  if (exit._tag !== "Success") throw new Error(`failure: ${JSON.stringify(exit)}`);
  lines.push(
    JSON.stringify({
      fixture: values.fixture,
      client: {
        secretReferences: client.secretReferences,
        httpUsageLimitSources: client.httpUsageLimitSources,
      },
      value: exit.value,
    }),
  );
}
NodeFS.appendFileSync(values.out, `${lines.join("\n")}\n`);
console.log(`recorded ${lines.length} answers for ${values.fixture}`);

// Records Node's `server.checkSecretSource`. The server must find fake-op.mjs as `op` on its PATH.
// Usage: node record.mjs --url http://127.0.0.1:PORT --token-file FILE --out FILE
import * as NodeFS from "node:fs";
import * as NodeUtil from "node:util";

const { values } = NodeUtil.parseArgs({
  options: { url: { type: "string" }, "token-file": { type: "string" }, out: { type: "string" } },
});
const CASES = [
  ["a readable secret", "vault", "op://Work/Model/key"],
  ["spaces around the reference", " vault ", " op://Work/Model/key "],
  ["a secret 1Password refuses", "vault", "op://Work/Model/locked"],
  ["a secret of spaces", "vault", "op://Work/Model/spaces"],
  ["text that is no 1Password reference", "vault", "--help"],
  ["a provider that is not in the settings", "gone", "op://Work/Model/key"],
  ["a kind of provider this server cannot read", "other", "op://Work/Model/key"],
];

const token = NodeFS.readFileSync(values["token-file"], "utf8").trim();
const origin = new URL(values.url).origin;
const ticket = await fetch(`${origin}/api/auth/websocket-ticket/rpc`, {
  method: "POST",
  headers: { authorization: `Bearer ${token}` },
}).then((response) => response.json());
const url = new URL("/ws", origin);
url.protocol = "ws:";
url.search = `?orchestrationProtocol=2&wsTicket=${encodeURIComponent(ticket.ticket)}`;
const socket = new WebSocket(url);
await new Promise((resolve, reject) => {
  socket.addEventListener("open", resolve);
  socket.addEventListener("error", reject);
});
const waiting = new Map();
socket.addEventListener("message", (event) => {
  for (const line of String(event.data).split("\n")) {
    if (line.length === 0) continue;
    const message = JSON.parse(line);
    if (message._tag === "Ping") socket.send(JSON.stringify({ _tag: "Pong" }));
    if (message._tag === "Exit") waiting.get(message.requestId)?.(message.exit);
  }
});
let id = 0;
const call = (tag, payload) =>
  new Promise((resolve) => {
    id += 1;
    waiting.set(String(id), resolve);
    socket.send(
      JSON.stringify({ _tag: "Request", id: String(id), tag, payload, headers: [] }),
    );
  });

const method = "server.checkSecretSource";
const lines = [];
for (const [name, provider, reference] of CASES) {
  const payload = { source: { provider, reference } };
  lines.push(JSON.stringify({ name, method, payload, exit: await call(method, payload) }));
}
NodeFS.writeFileSync(values.out, `${lines.join("\n")}\n`);
socket.close();
console.log(`recorded ${lines.length} answers`);

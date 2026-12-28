// Records Node's `provider.consumeResetCredit` for usage limit sources, and the snapshots of those
// sources. fake-hub.mjs must be running.
// Usage: node record.mjs --url http://127.0.0.1:PORT --token-file FILE --out FILE
import * as NodeFS from "node:fs";
import * as NodeUtil from "node:util";

const { values } = NodeUtil.parseArgs({
  options: { url: { type: "string" }, "token-file": { type: "string" }, out: { type: "string" } },
});
const CASES = [
  ["a redeemed credit", "hub", "codex one.json", "soon"],
  ["a credit redeemed before", "hub", "codex one.json", "again"],
  ["a hub that cannot clear its cooldown", "hub", "cooling.json", "soon"],
  ["nothing to reset", "hub", "codex one.json", "idle"],
  ["no such credit", "hub", "codex one.json", "none"],
  ["an outcome Node does not know", "hub", "codex one.json", "odd"],
  ["a provider that fails", "hub", "codex one.json", "down"],
  ["spaces around the ids", "hub", " codex one.json ", " soon "],
  ["an account that is disabled", "hub", "off.json", "soon"],
  ["an account of another provider", "hub", "claude.json", "soon"],
  ["a hub that refuses the key", "refused", "codex one.json", "soon"],
  ["a hub without a key", "keyless", "codex one.json", "soon"],
  ["a source that is off", "off", "codex one.json", "soon"],
  ["a source that is no hub", "quota", "plan", "soon"],
  ["a source that is not in the settings", "gone", "codex one.json", "soon"],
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
let snapshots;
let read;
const wasRead = new Promise((resolve) => (read = resolve));
socket.addEventListener("message", (event) => {
  for (const line of String(event.data).split("\n")) {
    if (line.length === 0) continue;
    const message = JSON.parse(line);
    if (message._tag === "Ping") socket.send(JSON.stringify({ _tag: "Pong" }));
    if (message._tag === "Chunk") {
      socket.send(JSON.stringify({ _tag: "Ack", requestId: message.requestId }));
      const updates = message.values.filter(({ type }) => type === "usageLimitSourcesUpdated");
      snapshots = updates.at(-1)?.payload.sources ?? snapshots;
      if (snapshots?.length > 0) read();
    }
    if (message._tag === "Exit") waiting.get(message.requestId)?.(message.exit);
  }
});
let id = 0;
const call = (tag, payload) =>
  new Promise((resolve) => {
    id += 1;
    waiting.set(String(id), resolve);
    socket.send(JSON.stringify({ _tag: "Request", id: String(id), tag, payload, headers: [] }));
  });

void call("subscribeServerConfig", { usageLimitSources: true });
await wasRead;
const lines = [JSON.stringify({ name: "the snapshots", snapshots })];
const method = "provider.consumeResetCredit";
for (const [name, sourceId, accountId, creditId] of CASES) {
  const payload = { sourceId, accountId, creditId };
  lines.push(JSON.stringify({ name, method, payload, exit: await call(method, payload) }));
}
const text = lines.join("\n").replaceAll(/"checkedAt":"[^"]*"/g, '"checkedAt":"<time>"');
NodeFS.writeFileSync(values.out, `${text}\n`);
socket.close();
console.log(`recorded ${lines.length} answers`);

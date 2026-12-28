// Records `node.ndjson` from `cases.json`: every reply as it is on the wire, and in the last line the
// events that `subscribePreviewEvents` sent during the cases. See ../README.md for the server.
// node record.mjs <http url> <token file> > node.ndjson
import * as NodeFS from "node:fs";

const [url, tokenFile] = process.argv.slice(2);
const cases = JSON.parse(NodeFS.readFileSync(new URL("cases.json", import.meta.url), "utf8"));
const token = NodeFS.readFileSync(tokenFile, "utf8").trim();
const reply = await fetch(`${url}/api/auth/websocket-ticket/rpc`, {
  method: "POST",
  headers: { authorization: `Bearer ${token}` },
});
const { ticket } = await reply.json();
const socket = new WebSocket(
  `${url.replace(/^http/, "ws")}/ws?orchestrationProtocol=2&wsTicket=${encodeURIComponent(ticket)}`,
);
await new Promise((resolve, reject) => {
  socket.addEventListener("open", resolve);
  socket.addEventListener("error", reject);
});

const events = [];
const waiting = new Map();
socket.addEventListener("message", ({ data }) => {
  for (const message of [JSON.parse(data)].flat()) {
    if (message._tag === "Chunk") {
      events.push(...message.values);
      socket.send(JSON.stringify({ _tag: "Ack", requestId: message.requestId }));
    } else if (message._tag === "Exit") waiting.get(message.requestId)?.(message.exit);
  }
});
const send = (id, tag, payload) =>
  socket.send(JSON.stringify({ _tag: "Request", id, tag, payload, headers: [] }));
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

send("1", "subscribePreviewEvents", {});
await sleep(1000);
for (const [index, { name, method, payload }] of cases.entries()) {
  const id = String(index + 2);
  const exit = await new Promise((resolve) => {
    waiting.set(id, resolve);
    send(id, method, payload);
  });
  console.log(JSON.stringify({ name, method, payload, exit }));
  // `preview.list` sorts by the millisecond of the last change.
  await sleep(20);
}
await sleep(1000);
console.log(
  JSON.stringify({ name: "events", method: "subscribePreviewEvents", payload: {}, events }),
);
socket.close();

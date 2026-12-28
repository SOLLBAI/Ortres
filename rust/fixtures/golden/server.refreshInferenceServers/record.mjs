// Records Node's `server.refreshInferenceServers` and `server.checkInferenceModelImages` against
// the made-up model server of server.json, which this script runs. Times read as "<time>".
// Usage: node record.mjs --url http://127.0.0.1:PORT --token-file FILE --out FILE
import * as NodeFS from "node:fs";
import * as NodeHttp from "node:http";
import * as NodeUtil from "node:util";
import * as NodeZlib from "node:zlib";

const { values } = NodeUtil.parseArgs({
  options: { url: { type: "string" }, "token-file": { type: "string" }, out: { type: "string" } },
});
const fixture = JSON.parse(NodeFS.readFileSync(new URL("server.json", import.meta.url), "utf8"));

const COLOURS = {
  "230,30,30": "red",
  "30,170,60": "green",
  "30,70,220": "blue",
  "240,220,30": "yellow",
  "0,0,0": "black",
  "255,255,255": "white",
  "245,140,20": "orange",
  "130,40,170": "purple",
};

/** The colour of the first pixel of the PNG in a chat request, if it has one. */
function colourIn(chat) {
  const url = chat.messages[0].content.find((part) => part.type === "image_url")?.image_url.url;
  if (url === undefined) return undefined;
  const png = Buffer.from(url.slice(url.indexOf(",") + 1), "base64");
  const start = png.indexOf("IDAT");
  const pixels = NodeZlib.inflateSync(png.subarray(start + 4, start + 4 + png.readUInt32BE(start - 4)));
  return COLOURS[[pixels[1], pixels[2], pixels[3]].join(",")];
}

/** `qwen3-vl` names colours, `qwen3` refuses images. The Rust test answers the same. */
function chat(body) {
  const request = JSON.parse(body);
  if (request.messages === undefined) return { status: 400, body: '{"error":"messages required"}' };
  const colour = colourIn(request);
  if (colour !== undefined && request.model !== "qwen3-vl") {
    return { status: 400, body: '{"error":"no images"}' };
  }
  const content = colour === undefined ? "None." : `It is ${colour}.`;
  return {
    status: 200,
    body: JSON.stringify({ choices: [{ message: { content }, finish_reason: "stop" }] }),
  };
}

const models = NodeHttp.createServer(async (request, response) => {
  let body = "";
  for await (const chunk of request) body += chunk;
  const isKeyed = request.url.startsWith("/v1/");
  const answer =
    isKeyed && request.headers.authorization !== `Bearer ${fixture.key}`
      ? { status: 401, body: '{"error":"api key required"}' }
      : `${request.method} ${request.url}` === "POST /v1/chat/completions"
        ? chat(body)
        : (fixture.routes[`${request.method} ${request.url}`] ?? { status: 404, body: "" });
  const headers = { "content-type": "application/json" };
  if (answer.location !== undefined) headers.location = answer.location;
  response.writeHead(answer.status, headers);
  response.end(answer.body);
});
await new Promise((resolve) => models.listen(fixture.port, "127.0.0.1", resolve));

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

const REFRESH = "server.refreshInferenceServers";
const CHECK = "server.checkInferenceModelImages";
const cases = [
  ["probes every server", REFRESH, {}],
  ["probes one server", REFRESH, { id: "gpu" }],
  ["probes nothing for a server it does not know", REFRESH, { id: "other" }],
  ["a model that reads images", CHECK, { serverId: "gpu", model: "qwen3-vl" }],
  ["a model whose server refuses images", CHECK, { serverId: "gpu", model: " qwen3 " }],
  ["shows what the checks found", REFRESH, { id: "gpu" }],
  ["a server that is not registered", CHECK, { serverId: "other", model: "qwen3" }],
  ["a server that is off", CHECK, { serverId: "off", model: "qwen3" }],
  ["a server that is not ready", CHECK, { serverId: "locked", model: "qwen3" }],
  ["a model that is not served", CHECK, { serverId: "gpu", model: "other" }],
  ["a server without the chat API", CHECK, { serverId: "llama", model: "gemma" }],
];
const lines = [];
for (const [name, method, payload] of cases) {
  const exit = await call(method, payload);
  const text = JSON.stringify({ name, method, payload, exit });
  lines.push(text.replaceAll(/"checkedAt":"[^"]*"/g, '"checkedAt":"<time>"'));
}
NodeFS.writeFileSync(values.out, `${lines.join("\n")}\n`);
socket.close();
models.close();
models.closeAllConnections();
console.log(`recorded ${lines.length} answers`);

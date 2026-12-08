// An OpenAI-compatible /v1/chat/completions server for load tests: every request streams
// FLEET_CHUNKS text deltas FLEET_CHUNK_MS apart. Prints its port on stdout once listening;
// GET /stats reports streams started, open and completed.
import * as NodeHttp from "node:http";

const chunks = Number(process.env.FLEET_CHUNKS ?? 20);
const chunkMs = Number(process.env.FLEET_CHUNK_MS ?? 100);
const chunkText = process.env.FLEET_CHUNK_TEXT ?? "lorem ipsum dolor sit ";
let streams = 0;
let active = 0;
let completed = 0;

const frame = (id, delta, finishReason = null) =>
  `data: ${JSON.stringify({
    id,
    object: "chat.completion.chunk",
    created: Math.floor(Date.now() / 1000),
    model: "fleet-fake",
    choices: [{ index: 0, delta, finish_reason: finishReason }],
  })}\n\n`;

const server = NodeHttp.createServer((request, response) => {
  if (request.method === "GET" && request.url === "/stats") {
    response.writeHead(200, { "content-type": "application/json" });
    response.end(JSON.stringify({ streams, active, completed }));
    return;
  }
  if (request.method !== "POST" || !request.url?.endsWith("/chat/completions")) {
    response.writeHead(404).end();
    return;
  }
  request.resume();
  request.on("end", () => {
    streams += 1;
    active += 1;
    const id = `fleet-${streams}`;
    response.writeHead(200, { "content-type": "text/event-stream", "cache-control": "no-cache" });
    response.write(frame(id, { role: "assistant", content: "" }));
    let sent = 0;
    const timer = setInterval(() => {
      if (sent < chunks) {
        response.write(frame(id, { content: chunkText }));
        sent += 1;
        return;
      }
      clearInterval(timer);
      completed += 1;
      response.write(frame(id, {}, "stop"));
      response.end("data: [DONE]\n\n");
    }, chunkMs);
    response.on("close", () => {
      clearInterval(timer);
      active -= 1;
    });
  });
});
server.keepAliveTimeout = 120_000;
server.listen(0, "127.0.0.1", () => {
  process.stdout.write(`${server.address().port}\n`);
});

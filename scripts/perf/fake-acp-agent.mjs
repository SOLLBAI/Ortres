// A stdio ACP agent for load tests: many sessions on one process, each turn streams text chunks.
// FLEET_CHUNKS chunks of FLEET_CHUNK_TEXT, FLEET_CHUNK_MS apart (defaults 20 × 4 words, 100 ms).
// A prompt containing `fleet-chunks=N` sends N chunks instead.
import * as NodeReadline from "node:readline";

const chunks = Number(process.env.FLEET_CHUNKS ?? 20);
const chunkMs = Number(process.env.FLEET_CHUNK_MS ?? 100);
const chunkText = process.env.FLEET_CHUNK_TEXT ?? "lorem ipsum dolor sit ";
const models = ["fleet-fake"];
const sessions = new Map();
let nextSession = 0;

const write = (message) => process.stdout.write(`${JSON.stringify(message)}\n`);
const reply = (id, result) => write({ jsonrpc: "2.0", id, result });
const fail = (id, code, message) => write({ jsonrpc: "2.0", id, error: { code, message } });
const update = (sessionId, text) =>
  write({
    jsonrpc: "2.0",
    method: "session/update",
    params: {
      sessionId,
      update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text } },
    },
  });

const newSession = (sessionId) => {
  sessions.set(sessionId, { timer: null, promptId: null });
  return {
    sessionId,
    models: {
      currentModelId: models[0],
      availableModels: models.map((modelId) => ({ modelId, name: modelId })),
    },
  };
};

const finish = (session, stopReason) => {
  if (session.timer !== null) clearInterval(session.timer);
  session.timer = null;
  if (session.promptId !== null) reply(session.promptId, { stopReason });
  session.promptId = null;
};

const prompt = (id, sessionId, content) => {
  const session = sessions.get(sessionId);
  if (session === undefined) return fail(id, -32602, "Unknown session");
  if (session.promptId !== null) finish(session, "cancelled");
  session.promptId = id;
  const total = Number(/fleet-chunks=(\d+)/.exec(JSON.stringify(content))?.[1] ?? chunks);
  let sent = 0;
  session.timer = setInterval(() => {
    update(sessionId, chunkText);
    sent += 1;
    if (sent >= total) finish(session, "end_turn");
  }, chunkMs);
};

for await (const line of NodeReadline.createInterface({ input: process.stdin })) {
  if (line.trim() === "") continue;
  const request = JSON.parse(line);
  if (request.method === "session/cancel") {
    const session = sessions.get(request.params?.sessionId);
    if (session !== undefined) finish(session, "cancelled");
    continue;
  }
  if (request.method === undefined || request.id === undefined) continue;
  switch (request.method) {
    case "initialize":
      reply(request.id, {
        protocolVersion: 1,
        agentInfo: { name: "fleet-fake", version: "1" },
        agentCapabilities: { loadSession: true },
      });
      break;
    case "session/new":
      nextSession += 1;
      reply(request.id, newSession(`fleet-${process.pid}-${nextSession}`));
      break;
    case "session/load":
      newSession(request.params.sessionId);
      reply(request.id, {});
      break;
    case "session/set_model":
    case "session/set_mode":
    case "session/set_config_option":
      reply(request.id, {});
      break;
    case "session/prompt":
      prompt(request.id, request.params.sessionId, request.params.prompt);
      break;
    default:
      fail(request.id, -32601, "Method not found");
  }
}

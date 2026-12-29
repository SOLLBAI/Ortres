// Stands in for an ACP agent whose tool calls end without their results, as real ones do. Each turn
// calls two tools of the server's `/mcp` and then reports both calls without what they returned.
import * as NodeFS from "node:fs";
import * as NodeReadline from "node:readline";

const PAGE = { html: "<p>Scenario page</p>", title: "Scenario page", height: 240 };

const [log] = process.argv.slice(2);
const sessions = new Map();
const write = (message) =>
  process.stdout.write(`${JSON.stringify({ jsonrpc: "2.0", ...message })}\n`);

/** The JSON of an answer that is one message or a stream of them. */
async function messagesOf(response) {
  const text = await response.text();
  if (!response.ok) throw new Error(`/mcp answered ${response.status}: ${text}`);
  if (text === "") return [];
  if (!response.headers.get("content-type")?.includes("text/event-stream")) {
    return [JSON.parse(text)].flat();
  }
  return text
    .split("\n")
    .filter((line) => line.startsWith("data:"))
    .map((line) => JSON.parse(line.slice("data:".length)));
}

async function openMcp({ url, authorization }) {
  const sent = {
    "content-type": "application/json",
    accept: "application/json, text/event-stream",
    authorization,
  };
  let nextId = 0;
  const post = async (message) => {
    const body = JSON.stringify({ jsonrpc: "2.0", ...message });
    const response = await fetch(url, { method: "POST", headers: sent, body });
    const session = response.headers.get("mcp-session-id");
    if (session !== null) sent["mcp-session-id"] = session;
    return messagesOf(response);
  };
  const request = async (method, params) => {
    const id = `scenario-${nextId++}`;
    const answer = (await post({ id, method, params })).find((message) => message.id === id);
    if (answer?.result === undefined) {
      throw new Error(`${method} failed: ${JSON.stringify(answer)}`);
    }
    return answer.result;
  };
  const { protocolVersion } = await request("initialize", {
    protocolVersion: "2025-06-18",
    capabilities: {},
    clientInfo: { name: "scenario-agent", version: "1.0.0" },
  });
  sent["mcp-protocol-version"] = protocolVersion;
  await post({ method: "notifications/initialized" });
  return (name, input) => request("tools/call", { name, arguments: input });
}

async function prompt({ sessionId, prompt: parts }) {
  // The bridge this names does the same: it passes each message on to the server's address.
  const { env } = sessions.get(sessionId).find((server) => server.name === "t3-code");
  const variable = (wanted) => env.find(({ name }) => name === wanted).value;
  const callTool = await openMcp({
    url: variable("T3_ACP_MCP_ENDPOINT"),
    authorization: variable("T3_ACP_MCP_AUTHORIZATION"),
  });
  const say = (update) => write({ method: "session/update", params: { sessionId, update } });
  const text = parts.map((part) => part.text ?? "").join("\n");
  const number = /Show turn (\d+)/.exec(text)[1];
  for (const [tool, input] of [
    ["html_render", PAGE],
    ["send_to_user", { message: `Message of turn ${number}` }],
  ]) {
    const call = { toolCallId: `${tool}-${number}`, title: `mcp__t3-code__${tool}` };
    say({ sessionUpdate: "tool_call", ...call, kind: "other", status: "pending", rawInput: input });
    const result = await callTool(tool, input);
    NodeFS.appendFileSync(log, `${JSON.stringify({ tool, isError: result.isError === true })}\n`);
    say({ sessionUpdate: "tool_call_update", ...call, status: "completed" });
  }
  say({
    sessionUpdate: "agent_message_chunk",
    content: { type: "text", text: `Both tools answered in turn ${number}.` },
  });
  return { stopReason: "end_turn" };
}

const open = (sessionId, { mcpServers = [] }) => {
  sessions.set(sessionId, mcpServers);
  return { sessionId };
};

const requests = {
  initialize: () => ({
    protocolVersion: 1,
    agentInfo: { name: "scenario-agent", version: "1.0.0" },
    agentCapabilities: { loadSession: true },
    authMethods: [],
  }),
  "session/new": (params) => open("scenario-session", params),
  "session/load": (params) => open(params.sessionId, params) && {},
  "session/prompt": prompt,
};

NodeReadline.createInterface({ input: process.stdin })
  .on("line", async (line) => {
    const { id, method, params } = JSON.parse(line);
    if (method === undefined || id === undefined) return;
    if (!Object.hasOwn(requests, method)) {
      write({ id, error: { code: -32601, message: `Method not found: ${method}` } });
      return;
    }
    try {
      write({ id, result: await requests[method](params ?? {}) });
    } catch (error) {
      NodeFS.appendFileSync(log, `${JSON.stringify({ failed: error.message })}\n`);
      write({ id, error: { code: -32603, message: error.message } });
    }
  })
  .on("close", () => process.exit(0));

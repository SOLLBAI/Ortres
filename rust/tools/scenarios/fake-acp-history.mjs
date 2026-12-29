// Stands in for an ACP agent with sessions from before: it replays one when it is loaded, and goes
// on in it. Every process of it writes what it was asked to the log.
import * as NodeFS from "node:fs";
import * as NodeReadline from "node:readline";

const [log] = process.argv.slice(2);
const SESSION = { sessionId: "earlier", cwd: "/work/earlier", title: "Earlier work" };
const HISTORY = [
  ["user_message_chunk", "Fix the build"],
  ["agent_message_chunk", "Fixed it"],
];
const write = (message) =>
  process.stdout.write(`${JSON.stringify({ jsonrpc: "2.0", ...message })}\n`);
const say = (sessionId, sessionUpdate, text) =>
  write({
    method: "session/update",
    params: { sessionId, update: { sessionUpdate, content: { type: "text", text } } },
  });

const requests = {
  initialize: () => ({
    protocolVersion: 1,
    agentInfo: { name: "scenario-agent", version: "1.0.0" },
    agentCapabilities: { loadSession: true, sessionCapabilities: { list: {}, resume: {} } },
    authMethods: [],
  }),
  "session/new": () => ({ sessionId: "new" }),
  "session/list": () => ({ sessions: [SESSION] }),
  "session/load": ({ sessionId }) => {
    for (const [kind, text] of HISTORY) say(sessionId, kind, text);
    return {};
  },
  "session/resume": () => ({}),
  "session/prompt": ({ sessionId, prompt }) => {
    const text = prompt.map((part) => part.text ?? "").join("\n");
    const number = /Go on (\d+)/.exec(text)?.[1] ?? "?";
    say(sessionId, "agent_message_chunk", `Went on ${number} in ${sessionId}`);
    return { stopReason: "end_turn" };
  },
};

NodeReadline.createInterface({ input: process.stdin })
  .on("line", (line) => {
    const { id, method, params = {} } = JSON.parse(line);
    if (method === undefined || id === undefined) return;
    const { sessionId = null } = params;
    NodeFS.appendFileSync(log, `${JSON.stringify({ method, sessionId })}\n`);
    if (Object.hasOwn(requests, method)) write({ id, result: requests[method](params) });
    else write({ id, error: { code: -32601, message: `Method not found: ${method}` } });
  })
  .on("close", () => process.exit(0));

// Stands in for an ACP agent that keeps its turn open: it writes down how it reaches the server's
// `/mcp`, and ends the turn once the flow has made its own calls there.
import * as NodeFS from "node:fs";
import * as NodeReadline from "node:readline";

const [door, release] = process.argv.slice(2);
const sessions = new Map();
const write = (message) =>
  process.stdout.write(`${JSON.stringify({ jsonrpc: "2.0", ...message })}\n`);

const open = (sessionId, { mcpServers = [] }) => {
  sessions.set(sessionId, mcpServers);
  return { sessionId };
};

async function prompt({ sessionId }) {
  const { env } = sessions.get(sessionId).find((server) => server.name === "t3-code");
  const variable = (wanted) => env.find(({ name }) => name === wanted).value;
  NodeFS.writeFileSync(
    `${door}.new`,
    JSON.stringify({
      url: variable("T3_ACP_MCP_ENDPOINT"),
      authorization: variable("T3_ACP_MCP_AUTHORIZATION"),
    }),
    { mode: 0o600 },
  );
  NodeFS.renameSync(`${door}.new`, door);
  while (!NodeFS.existsSync(release)) await new Promise((resolve) => setTimeout(resolve, 50));
  return { stopReason: "end_turn" };
}

const requests = {
  initialize: () => ({
    protocolVersion: 1,
    agentInfo: { name: "scenario-holder", version: "1.0.0" },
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
    write({ id, result: await requests[method](params ?? {}) });
  })
  .on("close", () => process.exit(0));

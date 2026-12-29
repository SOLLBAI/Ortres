// A fake ACP agent: node agent.cjs <profile> <state folder>. Every process shares the state in the
// folder and writes each request it reads to requests.ndjson there.
const fs = require("node:fs");
const path = require("node:path");

const [profile, folder] = process.argv.slice(2);
const stateFile = path.join(folder, "state.json");
const initial = {
  configured: null,
  sessions: [
    {
      sessionId: "s1",
      cwd: "/work/one",
      title: "  First session  ",
      updatedAt: "2026-01-02T03:04:05Z",
    },
    {
      sessionId: "s2",
      cwd: "/work/two",
      additionalDirectories: ["/extra", " /padded "],
      title: null,
    },
    { sessionId: "s3", cwd: "/work/three", title: "   " },
    { sessionId: " padded ", cwd: "/work/four" },
  ],
};
const read = () =>
  fs.existsSync(stateFile) ? JSON.parse(fs.readFileSync(stateFile, "utf8")) : initial;
const write = (state) => fs.writeFileSync(stateFile, JSON.stringify(state));

const capable = profile !== "bare";
const failure = {
  auth: { code: -32000, message: "Authentication required" },
  forgetful: { code: -32603, message: "No history" },
  broken: { code: -32603, message: "The agent failed", data: { detail: "on purpose" } },
}[profile];

const answers = {
  initialize: () => ({
    protocolVersion: 1,
    agentInfo: { name: "fake-agent", version: "1.0.0" },
    agentCapabilities: capable
      ? {
          loadSession: true,
          sessionCapabilities: { list: {}, delete: {}, resume: {} },
          providers: {},
          auth: { logout: {} },
        }
      : {},
    authMethods: [],
  }),
  "session/new": () => ({ sessionId: "probe-session" }),
  "session/load": () => ({}),
  "session/resume": () => ({}),
  "session/list": ({ cursor }) =>
    cursor === undefined
      ? { sessions: read().sessions, nextCursor: "page-2" }
      : { sessions: [{ sessionId: `after-${cursor}`, cwd: "/work/later" }] },
  "session/delete": ({ sessionId }) => {
    const state = read();
    write({
      ...state,
      sessions: state.sessions.filter((session) => session.sessionId !== sessionId),
    });
    return {};
  },
  "providers/list": () => ({
    providers: [
      {
        providerId: "main",
        supported: ["openai", "anthropic"],
        required: false,
        current: read().configured,
      },
      { providerId: "builtin", supported: ["openai", " padded "], required: true, current: null },
      {
        providerId: "odd",
        supported: [],
        required: false,
        current: { apiType: "openai", baseUrl: "ftp://host" },
      },
      { providerId: " padded ", supported: ["openai"], required: false },
    ],
  }),
  "providers/set": ({ apiType, baseUrl }) => {
    write({ ...read(), configured: { apiType, baseUrl } });
    return {};
  },
  "providers/disable": () => {
    write({ ...read(), configured: null });
    return {};
  },
};

/** What a "storied" agent replays of a session before it answers session/load. */
const history = (sessionId) =>
  [
    ["user_message_chunk", "Fix the build"],
    ["agent_thought_chunk", "Look at the log"],
    ["agent_message_chunk", "Fixed it"],
  ].map(([sessionUpdate, text]) => ({
    jsonrpc: "2.0",
    method: "session/update",
    params: { sessionId, update: { sessionUpdate, content: { type: "text", text } } },
  }));

const refuses = (method, params) =>
  profile === "forgetful"
    ? method === "session/load"
    : (method.startsWith("providers/") && !(profile === "exits" && method === "providers/list")) ||
      method === "session/list" ||
      (method === "session/delete" && params.sessionId !== "probe-session");

require("node:readline")
  .createInterface({ input: process.stdin })
  .on("line", (line) => {
    const { id, method, params = {} } = JSON.parse(line);
    if (method === undefined || id === undefined) return;
    fs.appendFileSync(
      path.join(folder, "requests.ndjson"),
      `${JSON.stringify({ method, params })}\n`,
    );
    if (profile === "exits" && refuses(method, params)) {
      fs.writeSync(2, "gone\n");
      process.exit(3);
    }
    const reply =
      failure !== undefined && refuses(method, params)
        ? { error: failure }
        : answers[method]
          ? { result: answers[method](params) }
          : { error: { code: -32601, message: `No ${method}` } };
    if (profile === "storied" && method === "session/load") {
      for (const update of history(params.sessionId))
        process.stdout.write(`${JSON.stringify(update)}\n`);
    }
    process.stdout.write(`${JSON.stringify({ jsonrpc: "2.0", id, ...reply })}\n`);
  })
  .on("close", () => process.exit(0));

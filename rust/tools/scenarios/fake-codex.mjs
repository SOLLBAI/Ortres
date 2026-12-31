// Stands in for `codex app-server`. It answers from this file alone, and what a turn does follows
// from the words of the message: "run" asks for approval, "wait" stays open until it is stopped,
// "app" shows an MCP app of a server beside one that needs a sign-in, which ends the turn, "stream"
// streams output, "tools" calls MCP tools and reports usage, "fail" ends in an error, "crash" exits,
// "limit" uses up the plan for a few seconds, or with "hour" for that long, and "long" answers with
// a page of text. `codex exec` writes the texts that a server wants, such as titles.
import * as NodeCrypto from "node:crypto";
import * as NodeFS from "node:fs";
import * as NodeHttp from "node:http";
import * as NodePath from "node:path";
import * as NodeReadline from "node:readline";

const VERSION = "0.156.1";
const MODEL = "scenario-codex";
const COMMAND = "echo approved";

const [root, ...args] = process.argv.slice(2);
const codexHome = process.env.CODEX_HOME ?? "";
const inside = NodePath.relative(NodePath.resolve(root), NodePath.resolve(codexHome));
const allowed =
  codexHome !== "" && inside !== "" && !inside.startsWith("..") && !NodePath.isAbsolute(inside);
const log = (entry) =>
  NodeFS.appendFileSync(
    NodePath.join(root, "codex.ndjson"),
    `${JSON.stringify({ pid: process.pid, ...entry })}\n`,
  );

if (args.includes("--version")) {
  console.log(`codex-cli ${VERSION}`);
  process.exit(0);
}
if (args.includes("--help")) process.exit(0);
const command = ["app-server", "exec", "mcp"].find((name) => args.includes(name));
log({ args, refused: !allowed || command === undefined });
if (!allowed) {
  console.error("The scenario Codex runs only with a CODEX_HOME of its own.");
  process.exit(1);
}
if (command === undefined) process.exit(1);
if (command === "mcp") {
  console.log("[]");
  process.exit(0);
}
if (command === "exec") {
  const fileOf = (option) => args[args.indexOf(option) + 1];
  const { properties } = JSON.parse(NodeFS.readFileSync(fileOf("--output-schema"), "utf8"));
  const values = Object.entries(properties).map(([name, { type }]) => [
    name,
    type === "string" ? `Scenario ${name}` : false,
  ]);
  NodeFS.writeFileSync(fileOf("--output-last-message"), JSON.stringify(Object.fromEntries(values)));
  process.exit(0);
}

const threads = NodePath.join(codexHome, "scenario-threads");
NodeFS.mkdirSync(threads, { recursive: true });
const threadFile = (id) => NodePath.join(threads, `${NodePath.basename(String(id))}.json`);
const saveThread = (thread) => NodeFS.writeFileSync(threadFile(thread.id), JSON.stringify(thread));
const loadThread = (id) =>
  NodeFS.existsSync(threadFile(id))
    ? JSON.parse(NodeFS.readFileSync(threadFile(id), "utf8"))
    : undefined;

const write = (message) => process.stdout.write(`${JSON.stringify(message)}\n`);
const notify = (method, params) => write({ method, params });
const seconds = () => Math.floor(Date.now() / 1000);

const wireThread = ({ id, cwd, createdAt }) => ({
  id,
  extra: null,
  sessionId: id,
  forkedFromId: null,
  parentThreadId: null,
  preview: "",
  projectId: null,
  ephemeral: false,
  historyMode: "legacy",
  modelProvider: "openai",
  createdAt,
  updatedAt: createdAt,
  recencyAt: createdAt,
  status: { type: "idle" },
  path: threadFile(id),
  cwd,
  cliVersion: VERSION,
  source: "vscode",
  canAcceptDirectInput: true,
  threadSource: null,
  agentNickname: null,
  agentRole: null,
  gitInfo: null,
  name: null,
  turns: [],
});

const openThread = (thread) => ({
  thread: wireThread(thread),
  model: MODEL,
  modelProvider: "openai",
  serviceTier: null,
  cwd: thread.cwd,
  runtimeWorkspaceRoots: [thread.cwd],
  instructionSources: [],
  approvalPolicy: "on-request",
  approvalsReviewer: "user",
  sandbox: { type: "readOnly", networkAccess: false },
  activePermissionProfile: null,
  reasoningEffort: "medium",
  multiAgentMode: "explicitRequestOnly",
});

const wireTurn = (turn, status) => ({
  id: turn.id,
  items: [],
  itemsView: "notLoaded",
  status,
  error: null,
  startedAt: turn.startedAt,
  completedAt: status === "inProgress" ? null : seconds(),
  durationMs: status === "inProgress" ? null : 1,
});

const running = new Map();
const approvals = new Map();
let nextRequest = 0;

const item = (turn, phase, value) =>
  notify(`item/${phase}`, {
    item: value,
    threadId: turn.threadId,
    turnId: turn.id,
    [phase === "started" ? "startedAtMs" : "completedAtMs"]: Date.now(),
  });

const agentMessage = (id, text) => ({
  type: "agentMessage",
  id,
  text,
  phase: "final_answer",
  memoryCitation: null,
});

const sendMessage = (turn, text) => {
  const id = `msg_${NodeCrypto.randomUUID()}`;
  item(turn, "started", agentMessage(id, ""));
  notify("item/agentMessage/delta", {
    threadId: turn.threadId,
    turnId: turn.id,
    itemId: id,
    delta: text,
  });
  item(turn, "completed", agentMessage(id, text));
};

const finish = (turn, status) => {
  running.delete(turn.id);
  notify("thread/status/changed", { threadId: turn.threadId, status: { type: "idle" } });
  notify("turn/completed", { threadId: turn.threadId, turn: wireTurn(turn, status) });
};

const LIMIT = {
  message: "You've hit your usage limit.",
  codexErrorInfo: "usageLimitExceeded",
  additionalDetails: null,
};

const useUp = (turn, windowSeconds) => {
  const window = (usedPercent, resetsAt) => ({ usedPercent, windowDurationMins: 300, resetsAt });
  const rateLimits = (primary) =>
    notify("account/rateLimits/updated", {
      rateLimits: {
        limitId: "codex",
        limitName: null,
        primary,
        secondary: null,
        credits: null,
        planType: null,
        rateLimitReachedType: null,
      },
    });
  rateLimits(window(100, seconds() + windowSeconds));
  setTimeout(() => rateLimits(window(0, seconds() + 3600)), windowSeconds * 1000).unref();
  const { threadId, id: turnId } = turn;
  notify("error", { error: LIMIT, willRetry: false, threadId, turnId });
  running.delete(turnId);
  notify("thread/status/changed", { threadId, status: { type: "idle" } });
  notify("turn/completed", { threadId, turn: { ...wireTurn(turn, "failed"), error: LIMIT } });
};

const answer = (turn, text) => {
  sendMessage(turn, `${text} Turn ${turn.number} of this thread.`);
  finish(turn, "completed");
};

/** What a long chat is made of: a heading, prose, a list, a table and code. */
const longAnswer = (number) =>
  [
    `## Step ${number}`,
    "The reader keeps only what the screen shows, and reads the rest again when asked. ".repeat(8),
    ...Array.from({ length: 6 }, (_, at) => `- Point ${at + 1} of step ${number}, in **bold** and \`code\`.`),
    "",
    "| Part | Before | After |",
    "| --- | --- | --- |",
    ...Array.from({ length: 4 }, (_, at) => `| part-${at} | ${number * 10 + at} | ${number + at} |`),
    "",
    "```ts",
    ...Array.from({ length: 20 }, (_, at) => `export const value${at} = (input: number) => input + ${number};`),
    "```",
    "",
  ].join("\n");

const commandItem = (turn, id, status, output, command = COMMAND) => ({
  type: "commandExecution",
  id,
  command,
  cwd: turn.cwd,
  processId: null,
  source: "agent",
  status,
  commandActions: [{ type: "unknown", command }],
  aggregatedOutput: output,
  exitCode: output === null ? null : 0,
  durationMs: output === null ? null : 1,
});

/** Resolves once the flow has written this file, so that it decides when a command goes on. */
const released = (name) =>
  new Promise((resolve) => {
    const timer = setInterval(() => {
      if (!NodeFS.existsSync(NodePath.join(root, name))) return;
      clearInterval(timer);
      resolve();
    }, 20);
  });

/** "stream": a command that prints, and ends when the flow releases it. */
const streamOutput = async (turn) => {
  const itemId = `exec-${NodeCrypto.randomUUID()}`;
  const chunks = ["\u001b[32mbuilding\u001b[0m\n10%", "\r100%\ndone\n"];
  item(turn, "started", commandItem(turn, itemId, "inProgress", null, "make"));
  for (const [index, delta] of chunks.entries()) {
    if (index > 0) await released("print");
    notify("item/commandExecution/outputDelta", {
      threadId: turn.threadId,
      turnId: turn.id,
      itemId,
      delta,
    });
  }
  await released("end");
  item(turn, "completed", commandItem(turn, itemId, "completed", chunks.join(""), "make"));
  answer(turn, "The command printed.");
};

const askToRun = (turn) => {
  const itemId = `exec-${NodeCrypto.randomUUID()}`;
  const requestId = nextRequest++;
  item(turn, "started", commandItem(turn, itemId, "inProgress", null));
  approvals.set(requestId, { turn, itemId });
  write({
    id: requestId,
    method: "item/commandExecution/requestApproval",
    params: {
      kind: "command",
      threadId: turn.threadId,
      turnId: turn.id,
      itemId,
      startedAtMs: Date.now(),
      reason: "The scenario asks before it runs.",
      command: COMMAND,
      cwd: turn.cwd,
      commandActions: [{ type: "unknown", command: COMMAND }],
    },
  });
};

const onApproval = (requestId, result) => {
  const { turn, itemId } = approvals.get(requestId);
  approvals.delete(requestId);
  const decision = result?.decision;
  log({ decision, thread: turn.threadId });
  notify("serverRequest/resolved", { threadId: turn.threadId, requestId });
  if (decision === "accept") {
    item(turn, "completed", commandItem(turn, itemId, "completed", "approved\n"));
    answer(turn, "The command ran.");
  } else {
    item(turn, "completed", commandItem(turn, itemId, "declined", null));
    answer(turn, "The command was refused.");
  }
};

const APP = { server: "weather", tool: "get_weather", uri: "ui://weather/dashboard" };
const SIGN_IN_SERVER = "locked";
const readOnly = (name, extra) => ({
  name,
  title: null,
  description: `The scenario's ${name}`,
  inputSchema: { type: "object" },
  annotations: { readOnlyHint: true, title: `Title of ${name}` },
  ...extra,
});
const mcpServer = (name, runtimeStatus, tools) => ({
  name,
  authStatus: "unsupported",
  resources: [],
  resourceTemplates: [],
  runtimeStatus,
  tools: Object.fromEntries(tools.map((tool) => [tool.name, tool])),
});
let signedIn = false;

const showApp = (turn) => {
  const call = {
    type: "mcpToolCall",
    id: `mcp-${NodeCrypto.randomUUID()}`,
    server: APP.server,
    tool: APP.tool,
    arguments: { city: "Oslo" },
    mcpAppResourceUri: APP.uri,
  };
  item(turn, "started", { ...call, status: "inProgress" });
  item(turn, "completed", {
    ...call,
    status: "completed",
    result: { content: [{ type: "text", text: "Sunny" }], structuredContent: { temp: 21 } },
  });
  notify("mcpServer/startupStatus/updated", {
    threadId: turn.threadId,
    name: SIGN_IN_SERVER,
    status: "failed",
    error: `The ${SIGN_IN_SERVER} MCP server is not logged in. Run \`codex mcp login ${SIGN_IN_SERVER}\`.`,
    failureReason: null,
  });
};

/** Codex waits for the browser at an address of its own. */
const logIn = async ({ name, threadId }) => {
  const callback = NodeHttp.createServer((request, response) => {
    log({ callback: request.url });
    response.end("Signed in.", () => {
      callback.close();
      signedIn = true;
      notify("mcpServer/oauthLogin/completed", { name, threadId, success: true });
      const turn = [...running.values()].find((one) => one.threadId === threadId);
      if (turn !== undefined) answer(turn, "Signed in.");
    });
  });
  await new Promise((resolve) => callback.listen(0, "127.0.0.1", resolve));
  const page = new URL("https://locked.example/authorize");
  const redirect = `http://127.0.0.1:${callback.address().port}/callback`;
  page.searchParams.set("redirect_uri", redirect);
  page.searchParams.set("state", "scenario-state");
  return { authorizationUrl: page.href };
};

const requests = {
  initialize: () => ({
    userAgent: `ortres_scenarios/${VERSION} (scenario)`,
    codexHome,
    platformFamily: "unix",
    platformOs: "linux",
  }),
  // Only a ChatGPT account has usage limits; the flow that looks at them leaves the marker.
  "account/read": () => ({
    account: NodeFS.existsSync(NodePath.join(root, "chatgpt-account"))
      ? { type: "chatgpt", email: "scenario@example.com", planType: "plus" }
      : { type: "apiKey" },
    requiresOpenaiAuth: true,
  }),
  "config/read": () => ({ config: {}, origins: {} }),
  "account/rateLimits/read": () => ({
    rateLimits: NodeFS.existsSync(limitsFile)
      ? JSON.parse(NodeFS.readFileSync(limitsFile, "utf8"))
      : { limitId: "codex", primary: null, secondary: null },
  }),
  "skills/list": () => ({ data: [] }),
  "mcpServerStatus/list": ({ serverName }) => ({
    data: [
      mcpServer(APP.server, "connected", [
        readOnly(APP.tool, { _meta: { ui: { resourceUri: APP.uri } } }),
        readOnly("model_only", { _meta: { ui: { visibility: ["model"] } } }),
      ]),
      mcpServer(SIGN_IN_SERVER, signedIn ? "connected" : "authenticationRequired", []),
    ].filter(({ name }) => name === serverName),
    nextCursor: null,
  }),
  "mcpServer/tool/call": ({ server, tool, arguments: input }) => ({
    content: [{ type: "text", text: `${server} ran ${tool} for ${input.city}` }],
    structuredContent: input,
  }),
  "mcpServer/resource/read": ({ uri }) => ({
    contents: [
      {
        uri,
        mimeType: "text/html;profile=mcp-app",
        text: "<!doctype html><html><body><p>Weather</p></body></html>",
      },
    ],
  }),
  "mcpServer/oauth/login": logIn,
  "model/list": () => ({
    data: [
      {
        id: MODEL,
        model: MODEL,
        displayName: "Scenario Codex",
        description: "Answers from a script.",
        hidden: false,
        isDefault: true,
        defaultReasoningEffort: "medium",
        supportedReasoningEfforts: [{ reasoningEffort: "medium", description: "Medium" }],
      },
    ],
    nextCursor: null,
  }),
  "thread/start": ({ cwd }) => {
    const thread = {
      id: NodeCrypto.randomUUID(),
      cwd: cwd ?? process.cwd(),
      createdAt: seconds(),
      turns: 0,
    };
    saveThread(thread);
    return openThread(thread);
  },
  "thread/resume": ({ threadId }) => {
    const thread = loadThread(threadId);
    if (thread === undefined) throw new Error(`no rollout found for thread id ${threadId}`);
    return openThread(thread);
  },
  "thread/read": ({ threadId }) => {
    const thread = loadThread(threadId);
    if (thread === undefined) throw new Error(`no rollout found for thread id ${threadId}`);
    return { thread: wireThread(thread) };
  },
  // What the user may send next. An answer that looks like the server's own wake is not for them.
  "thread/sample": ({ threadId }) => {
    const { turns } = loadThread(threadId);
    return { text: turns === 2 ? "Delegated task 1 is done." : ` Go on after turn ${turns}\n` };
  },
  "thread/name/set": () => ({}),
  "thread/inject_items": () => ({}),
  "thread/unsubscribe": () => ({ status: "unsubscribed" }),
  "turn/interrupt": ({ turnId }) => {
    const turn = running.get(turnId);
    if (turn === undefined) throw new Error("no active turn to interrupt");
    setImmediate(() => finish(turn, "interrupted"));
    return {};
  },
};

const mcpCall = (turn, tool, outcome) => {
  const call = {
    type: "mcpToolCall",
    id: `call-${NodeCrypto.randomUUID()}`,
    server: "scenario",
    tool,
    arguments: { query: tool },
  };
  item(turn, "started", { ...call, status: "inProgress" });
  if (outcome !== undefined) item(turn, "completed", { ...call, ...outcome, durationMs: 1 });
};

const tokens = (inputTokens, cachedInputTokens, outputTokens, reasoningOutputTokens) => ({
  inputTokens,
  cachedInputTokens,
  outputTokens,
  reasoningOutputTokens,
  totalTokens: inputTokens + outputTokens,
});

const tokenUsage = (turn, last, total) =>
  notify("thread/tokenUsage/updated", {
    threadId: turn.threadId,
    turnId: turn.id,
    tokenUsage: { last, total, modelContextWindow: 200_000 },
  });

/** 2100-01-01, so that a reset time never lies in the past. */
const RESETS_AT = 4_102_444_800;
const limitsFile = NodePath.join(codexHome, "scenario-limits.json");
const rateLimits = (usedPercent) => {
  const snapshot = {
    limitId: "codex",
    primary: { usedPercent, windowDurationMins: 300, resetsAt: RESETS_AT },
    secondary: { usedPercent: 7, windowDurationMins: 10_080, resetsAt: RESETS_AT },
  };
  NodeFS.writeFileSync(limitsFile, JSON.stringify(snapshot));
  notify("account/rateLimits/updated", { rateLimits: snapshot });
};

const useTools = (turn) => {
  mcpCall(turn, "lookup", {
    status: "completed",
    result: { content: [{ type: "text", text: "Found it." }], structuredContent: { hits: 1 } },
  });
  mcpCall(turn, "explode", { status: "failed", error: { message: "The tool broke." } });
  tokenUsage(turn, tokens(1000, 200, 50, 10), tokens(1000, 200, 50, 10));
  tokenUsage(turn, tokens(1500, 900, 70, 20), tokens(2500, 1100, 120, 30));
  rateLimits(42);
  answer(turn, "Tools used.");
};

const fail = (turn, error) => {
  notify("error", { threadId: turn.threadId, turnId: turn.id, willRetry: false, error });
  running.delete(turn.id);
  notify("thread/status/changed", { threadId: turn.threadId, status: { type: "idle" } });
  notify("turn/completed", {
    threadId: turn.threadId,
    turn: { ...wireTurn(turn, "failed"), error },
  });
};

/** Leaves a message behind, then exits once it is written. */
const crash = (turn) => {
  sendMessage(turn, "About to crash.");
  process.stdout.write("", () => process.exit(1));
};

const startTurn = (id, { threadId, input }) => {
  const thread = loadThread(threadId);
  if (thread === undefined) throw new Error(`thread not found: ${threadId}`);
  thread.turns += 1;
  saveThread(thread);
  const turn = {
    id: NodeCrypto.randomUUID(),
    threadId,
    cwd: thread.cwd,
    number: thread.turns,
    startedAt: seconds(),
  };
  running.set(turn.id, turn);
  write({ id, result: { turn: { ...wireTurn(turn, "inProgress"), startedAt: null } } });
  notify("thread/status/changed", { threadId, status: { type: "active", activeFlags: [] } });
  notify("turn/started", { threadId, turn: wireTurn(turn, "inProgress") });
  const prompt = input.map((part) => part.text ?? "").join("\n");
  log({ prompt });
  // A server may put a note of its own above the message; only the message says what to do.
  const text = prompt.split("User message:\n").at(-1);
  if (/\bstream\b/i.test(text)) void streamOutput(turn);
  else if (/\brun\b/i.test(text)) askToRun(turn);
  else if (/\bapp\b/i.test(text)) showApp(turn);
  else if (/\bwait\b/i.test(text)) sendMessage(turn, "Waiting.");
  else if (/\btools\b/i.test(text)) useTools(turn);
  else if (/\bfail\b/i.test(text)) {
    fail(turn, {
      message: "The model failed.",
      codexErrorInfo: "internalServerError",
      additionalDetails: "Upstream said no.",
    });
  } else if (/\blimit\b/i.test(text)) useUp(turn, /\bhour\b/i.test(text) ? 3600 : 12);
  else if (/\bcrash\b/i.test(text)) crash(turn);
  else if (/\blong\b/i.test(text)) answer(turn, longAnswer(turn.number));
  else answer(turn, "Hello.");
};

NodeReadline.createInterface({ input: process.stdin }).on("line", async (line) => {
  const { id, method, params, result } = JSON.parse(line);
  if (method === undefined) {
    if (approvals.has(id)) onApproval(id, result);
    return;
  }
  log({ method, thread: params?.threadId });
  if (id === undefined) return;
  try {
    if (method === "turn/start") startTurn(id, params);
    else if (Object.hasOwn(requests, method)) {
      write({ id, result: await requests[method](params ?? {}) });
    } else write({ id, error: { code: -32601, message: `Method not found: ${method}` } });
  } catch (error) {
    write({ id, error: { code: -32600, message: error.message } });
  }
});

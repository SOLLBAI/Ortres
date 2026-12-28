// Stands in for `codex app-server`. It answers from this file alone, and what a turn does follows
// from the words of the message: "run" asks for approval, "wait" stays open until it is stopped, and
// "limit" uses up the plan for a few seconds, or with "hour" for that long. `codex exec` writes the
// texts that a server wants, such as titles.
import * as NodeCrypto from "node:crypto";
import * as NodeFS from "node:fs";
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

const commandItem = (turn, id, status, output) => ({
  type: "commandExecution",
  id,
  command: COMMAND,
  cwd: turn.cwd,
  processId: null,
  source: "agent",
  status,
  commandActions: [{ type: "unknown", command: COMMAND }],
  aggregatedOutput: output,
  exitCode: output === null ? null : 0,
  durationMs: output === null ? null : 1,
});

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

const requests = {
  initialize: () => ({
    userAgent: `ortres_scenarios/${VERSION} (scenario)`,
    codexHome,
    platformFamily: "unix",
    platformOs: "linux",
  }),
  "account/read": () => ({ account: { type: "apiKey" }, requiresOpenaiAuth: true }),
  "config/read": () => ({ config: {}, origins: {} }),
  "skills/list": () => ({ data: [] }),
  "mcpServerStatus/list": () => ({ data: [], nextCursor: null }),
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
  const text = input.map((part) => part.text ?? "").join("\n");
  if (/\brun\b/i.test(text)) askToRun(turn);
  else if (/\bwait\b/i.test(text)) sendMessage(turn, "Waiting.");
  else if (/\blimit\b/i.test(text)) useUp(turn, /\bhour\b/i.test(text) ? 3600 : 12);
  else answer(turn, "Hello.");
};

NodeReadline.createInterface({ input: process.stdin }).on("line", (line) => {
  const { id, method, params, result } = JSON.parse(line);
  if (method === undefined) {
    if (approvals.has(id)) onApproval(id, result);
    return;
  }
  log({ method, thread: params?.threadId });
  if (id === undefined) return;
  try {
    if (method === "turn/start") startTurn(id, params);
    else if (Object.hasOwn(requests, method)) write({ id, result: requests[method](params ?? {}) });
    else write({ id, error: { code: -32601, message: `Method not found: ${method}` } });
  } catch (error) {
    write({ id, error: { code: -32600, message: error.message } });
  }
});

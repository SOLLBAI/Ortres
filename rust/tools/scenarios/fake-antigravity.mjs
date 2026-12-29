// Stands in for `agy`. Its command line holds options a script cannot put behind Node's own, and on
// Windows Ortres starts it without a shell, so it is a copy of Node under the name `agy` that loads
// this file through NODE_OPTIONS. The variable reaches other Node processes too, which must not
// notice. What a turn does follows from the words of the message, as in fake-acp-providers.mjs.
import * as NodeCrypto from "node:crypto";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeReadline from "node:readline";

const COMMAND = "echo approved";
const EDITED = "src/math.ts";
const BEFORE = "export const sum = (a: number, b: number) => a + b;";
const AFTER = "export const sum = (a: number, b: number) => b + a;";
const OPTIONS = [
  { optionId: "allow_once", name: "Allow once", kind: "allow_once" },
  { optionId: "allow_always", name: "Allow always", kind: "allow_always" },
  { optionId: "reject_once", name: "Reject", kind: "reject_once" },
];
const MODES = [
  { value: "default", name: "Default" },
  { value: "plan", name: "Plan" },
];
const LOGIN =
  "https://accounts.google.com/o/oauth2/auth?response_type=code&client_id=scenario" +
  "&redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback";

const root = process.env.SCENARIO_ANTIGRAVITY_ROOT;
const isAgent = NodePath.parse(process.execPath).name.toLowerCase() === "agy";
if (isAgent && root) {
  await (process.argv.includes("--login") ? logIn() : serve());
} else if (process.argv[1] === import.meta.filename) {
  // `agy` on PATH, which nothing may start: the instance names its own program.
  const [, folder, ...args] = process.argv.slice(2);
  log(folder, { args, refused: true });
  process.exit(1);
}

function log(folder, entry) {
  NodeFS.appendFileSync(
    NodePath.join(folder, "agent.ndjson"),
    `${JSON.stringify({ pid: process.pid, ...entry })}\n`,
  );
}

/** What a command line names, and whether everything about it is the scenario's own. */
function begin() {
  const [command, ...args] = process.argv.slice(1);
  const profile = args[args.indexOf("--gemini-dir") + 1] ?? "";
  const home = NodePath.join(NodePath.dirname(NodePath.resolve(root)), "user");
  const refused =
    NodePath.basename(command ?? "") !== "acp" ||
    !args.includes("--gemini-dir") ||
    NodePath.resolve(process.env.HOME ?? "") !== home ||
    !NodePath.resolve(profile).startsWith(NodePath.dirname(NodePath.resolve(root)));
  log(root, { args: args.map((arg) => (arg === profile ? "<profile>" : arg)), refused });
  if (refused) process.exit(1);
  const folder = NodePath.join(profile, args[args.indexOf("--app-data-dir") + 1]);
  return { folder, token: NodePath.join(folder, "acp_token.json") };
}

/** The code is the name of the account, so that a turn can say whose it is. */
async function logIn() {
  const { folder, token } = begin();
  console.log("Open this link to sign in:");
  console.log(`${LOGIN}&state=${NodeCrypto.randomUUID()}`);
  const lines = NodeReadline.createInterface({ input: process.stdin });
  const account = await new Promise((resolve) => {
    lines.once("line", resolve);
    lines.once("close", () => resolve(""));
  });
  if (account === "") process.exit(1);
  NodeFS.mkdirSync(folder, { recursive: true });
  NodeFS.writeFileSync(token, JSON.stringify({ account }));
  log(root, { signedIn: account });
  process.exit(0);
}

async function serve() {
  const { token } = begin();
  const sessions = NodePath.join(root, "sessions");
  NodeFS.mkdirSync(sessions, { recursive: true });
  const fileOf = (id) => NodePath.join(sessions, `${NodePath.basename(String(id))}.json`);
  const save = (session) =>
    NodeFS.writeFileSync(fileOf(session.sessionId), JSON.stringify(session));
  const load = (id) => {
    if (!NodeFS.existsSync(fileOf(id))) throw new Error(`Session not found: ${id}`);
    return JSON.parse(NodeFS.readFileSync(fileOf(id), "utf8"));
  };
  // Read once, as the real one does: a process keeps the account it started with.
  let account;

  const running = new Map();
  const asked = new Map();
  let nextRequest = 1;
  const write = (message) =>
    process.stdout.write(`${JSON.stringify({ jsonrpc: "2.0", ...message })}\n`);
  const update = ({ sessionId }, value) =>
    write({ method: "session/update", params: { sessionId, update: value } });
  const request = (method, params, onAnswer) => {
    const id = `scenario-${nextRequest++}`;
    asked.set(id, onAnswer);
    write({ id, method, params });
  };
  const say = (turn, text) =>
    update(turn.session, {
      sessionUpdate: "agent_message_chunk",
      content: { type: "text", text },
    });
  const finish = (turn, stopReason) => {
    running.delete(turn.session.sessionId);
    const inputTokens = 1887 + turn.session.turns;
    const usage = {
      inputTokens,
      outputTokens: 34,
      thoughtTokens: 31,
      cachedReadTokens: 100,
      totalTokens: inputTokens + 34 + 31 + 100,
    };
    write({ id: turn.requestId, result: { stopReason, usage } });
  };
  const answer = (turn, text) => {
    say(turn, `${text} Turn ${turn.session.turns} for ${account}.`);
    finish(turn, "end_turn");
  };

  /** Asks to run `tool`, then runs it or not. */
  const ask = (turn, tool, run) => {
    const toolCallId = `call-${NodeCrypto.randomUUID()}`;
    const { sessionId } = turn.session;
    update(turn.session, { sessionUpdate: "tool_call", toolCallId, ...tool, status: "pending" });
    request(
      "session/request_permission",
      { sessionId, toolCall: { toolCallId, ...tool, status: "pending" }, options: OPTIONS },
      ({ outcome }) => {
        const chosen = OPTIONS.find(({ optionId }) => optionId === outcome?.optionId);
        log(root, { decision: chosen?.kind ?? outcome?.outcome, session: sessionId });
        const change = (fields) =>
          update(turn.session, { sessionUpdate: "tool_call_update", toolCallId, ...fields });
        if (chosen?.kind !== "allow_once") {
          change({ status: "failed" });
          answer(turn, "That was refused.");
          return;
        }
        change({ status: "in_progress" });
        change({ status: "completed", rawOutput: run() });
        answer(turn, "That is done.");
      },
    );
  };
  const askToRun = (turn) =>
    ask(
      turn,
      {
        title: `Run ${COMMAND}?`,
        kind: "execute",
        rawInput: { CommandLine: COMMAND, Cwd: turn.session.cwd },
      },
      () => ({ combinedOutput: "approved\n", exitCode: 0 }),
    );
  const askToEdit = (turn) => {
    const path = NodePath.join(turn.session.cwd, EDITED);
    const line = 1;
    ask(
      turn,
      {
        title: "Run edit_file?",
        kind: "edit",
        content: [{ type: "diff", path, oldText: BEFORE, newText: AFTER }],
        locations: [{ path, line }],
        rawInput: {
          TargetFile: path,
          TargetContent: BEFORE,
          ReplacementContent: AFTER,
          StartLine: line,
          EndLine: line,
        },
      },
      () => {
        NodeFS.writeFileSync(path, NodeFS.readFileSync(path, "utf8").replace(BEFORE, AFTER));
        return { file_path: path };
      },
    );
  };

  const startTurn = (requestId, { sessionId, prompt }) => {
    const session = load(sessionId);
    session.turns += 1;
    save(session);
    const turn = { requestId, session };
    running.set(sessionId, turn);
    // What Ortres puts before the message holds these words too.
    const whole = prompt.map((part) => part.text ?? "").join("\n");
    const message = /<user_request>([\s\S]*)<\/user_request>/.exec(whole)?.[1] ?? whole;
    const text = message.trimEnd().split("\n").at(-1);
    if (/\brun\b/i.test(text)) askToRun(turn);
    else if (/\bedit\b/i.test(text)) askToEdit(turn);
    else if (/\bwait\b/i.test(text)) say(turn, "Waiting.");
    else if (/\bfail\b/i.test(text)) {
      running.delete(sessionId);
      write({ id: requestId, error: { code: -32603, message: "The scenario model is down." } });
    } else answer(turn, "Hello.");
  };

  const select = (id, category, currentValue, options) => ({
    id,
    name: id,
    category,
    type: "select",
    currentValue,
    options,
  });
  const opened = ({ config = {} }) => ({
    configOptions: [
      select("model", "model", config.model ?? "scenario-agy", [
        { value: "scenario-agy", name: "Scenario Antigravity" },
        { value: "scenario-other", name: "Scenario Other" },
      ]),
      select("mode", "mode", config.mode ?? "default", MODES),
    ],
  });
  const signedIn = () => {
    if (account !== undefined) return;
    const error = new Error("Authentication required");
    error.code = -32000;
    throw error;
  };
  const requests = {
    initialize: () => ({
      protocolVersion: 1,
      agentCapabilities: {
        loadSession: true,
        promptCapabilities: { image: true, audio: true, embeddedContext: true },
        mcpCapabilities: { http: true, sse: true },
        sessionCapabilities: { list: {}, resume: {}, close: {} },
        auth: { logout: {} },
        _meta: { antigravity: { systemPrompt: { append: true } } },
      },
      agentInfo: { name: "antigravity-acp", title: "Google Antigravity", version: "1.5.8" },
      authMethods: [{ id: "oauth-personal", name: "Log in with Google" }],
    }),
    authenticate: () => {
      if (NodeFS.existsSync(token)) account = JSON.parse(NodeFS.readFileSync(token)).account;
      signedIn();
      return {};
    },
    logout: () => {
      NodeFS.rmSync(token, { force: true });
      account = undefined;
      return {};
    },
    "session/new": ({ cwd }) => {
      signedIn();
      const session = { sessionId: NodeCrypto.randomUUID(), cwd, turns: 0 };
      save(session);
      return { sessionId: session.sessionId, ...opened(session) };
    },
    "session/resume": ({ sessionId }) => {
      signedIn();
      return opened(load(sessionId));
    },
    "session/close": () => ({}),
    "session/set_config_option": ({ sessionId, configId, value }) => {
      const session = load(sessionId);
      session.config = { ...session.config, [configId]: value };
      save(session);
      return opened(session);
    },
  };

  const lines = NodeReadline.createInterface({ input: process.stdin });
  lines.on("line", (line) => {
    const { id, method, params, result } = JSON.parse(line);
    if (method === undefined) {
      asked.get(id)?.(result ?? {});
      asked.delete(id);
      return;
    }
    const { sessionId: session, configId, value } = params ?? {};
    log(root, { method, session, configId, value });
    if (method === "session/cancel") {
      const turn = running.get(session);
      if (turn !== undefined) finish(turn, "cancelled");
      return;
    }
    if (id === undefined) return;
    try {
      if (method === "session/prompt") startTurn(id, params);
      else if (Object.hasOwn(requests, method)) {
        write({ id, result: requests[method](params ?? {}) });
      } else {
        log(root, { unknown: method });
        write({ id, error: { code: -32601, message: `Method not found: ${method}` } });
      }
    } catch (error) {
      write({ id, error: { code: error.code ?? -32603, message: error.message } });
    }
  });
  await new Promise((resolve) => lines.once("close", resolve));
  process.exit(0);
}

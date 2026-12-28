// Stands in for `kiro-cli` and `grok` in their ACP mode. It answers from this file alone, in the
// shapes of the transcripts recorded for the replay tests, and what a turn does follows from the
// words of the message: "run" asks for approval, "ask" puts a question (Grok), "wait" stays open
// until it is stopped.
import * as NodeCrypto from "node:crypto";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeReadline from "node:readline";

const COMMAND = "echo approved";

const [kind, root, ...args] = process.argv.slice(2);
const logged = (entry) =>
  NodeFS.appendFileSync(
    NodePath.join(root, "agent.ndjson"),
    `${JSON.stringify({ pid: process.pid, ...entry })}\n`,
  );
const reply = (text) => {
  console.log(text);
  process.exit(0);
};

const kiro = {
  version: "kiro-cli 2.32.0",
  serves: () => args[0] === "acp",
  commands: {
    "whoami --format json": '{"accountType":"BuilderId","email":null}',
    "chat --list-models --format json": JSON.stringify({
      models: [
        { model_id: "auto", model_name: "Auto" },
        { model_id: "scenario-kiro", model_name: "Scenario Kiro" },
      ],
      default_model: "auto",
    }),
  },
  sessionId: () => `sess_${NodeCrypto.randomUUID()}`,
  initialize: () => ({
    protocolVersion: 2,
    agentCapabilities: {
      loadSession: true,
      promptCapabilities: { image: true, embeddedContext: true },
      mcpCapabilities: { http: true, sse: true },
      sessionCapabilities: {
        list: {},
        close: {},
        delete: {},
        fork: { _meta: { kiro: { messageId: true } } },
      },
      _meta: {
        kiro: { checkpoints: true, sessionList: true, extensionMethods: ["_kiro/session/compact"] },
      },
    },
    authMethods: [],
  }),
  opened: () => ({
    modes: {
      availableModes: [{ id: "vibe", name: "Default", description: "General coding assistance" }],
      currentModeId: "vibe",
    },
  }),
  options: [
    { optionId: "accept", name: "Allow", kind: "allow_once" },
    { optionId: "always-accept", name: "Always allow", kind: "allow_always" },
    { optionId: "reject", name: "Deny", kind: "reject_once" },
    { optionId: "always-reject", name: "Always deny", kind: "reject_always" },
  ],
  began(turn) {
    const info = (kiroMeta) =>
      update(turn.session, { sessionUpdate: "session_info_update", _meta: { kiro: kiroMeta } });
    info({ userMessageId: NodeCrypto.randomUUID(), kind: "user_message_id_assigned" });
    info({ turnStart: true, kind: "turn_start", messageId: `${turn.id}-turn-start` });
  },
  ended(turn, stopReason) {
    update(turn.session, {
      sessionUpdate: "session_info_update",
      _meta: {
        kiro: {
          turnEnd: { stopReason },
          kind: "turn_end",
          stopReason,
          messageId: `${turn.id}-turn-end`,
        },
      },
    });
    return {};
  },
};

const GROK_MODELS = {
  currentModelId: "scenario-grok",
  availableModels: [
    { modelId: "scenario-grok", name: "Scenario Grok", description: "Answers from a script." },
  ],
};

const grok = {
  version: "grok 1.0.41",
  serves: () => args.includes("agent") && args.at(-1) === "stdio",
  commands: {
    models: "You are logged in with grok.com.\n\nAvailable models:\n  * scenario-grok (default)",
    "inspect --json": '{"skills":[]}',
  },
  sessionId: () => NodeCrypto.randomUUID(),
  initialize: () => ({
    protocolVersion: 1,
    agentCapabilities: {
      loadSession: true,
      promptCapabilities: { image: false, audio: false, embeddedContext: true },
      mcpCapabilities: { http: true, sse: true },
      sessionCapabilities: { list: {}, resume: {}, close: {} },
      auth: {},
    },
    authMethods: [{ id: "cached_token", name: "cached_token", description: "Cached token" }],
    _meta: { modelState: GROK_MODELS },
  }),
  opened: () => ({ models: GROK_MODELS }),
  options: [
    { optionId: "allow-once", name: "Yes", kind: "allow_once" },
    {
      optionId: "reject-once",
      name: "No, and tell Grok what to do differently",
      kind: "reject_once",
    },
  ],
  began() {},
  ended(turn, stopReason) {
    const { sessionId } = turn.session;
    const promptId = turn.promptId;
    if (promptId === undefined) return {};
    notify("_x.ai/session_notification", {
      sessionId,
      update: { sessionUpdate: "turn_completed", prompt_id: promptId, stop_reason: stopReason },
    });
    notify("_x.ai/session/prompt_complete", { sessionId, promptId, stopReason, agentResult: null });
    return { _meta: { sessionId, requestId: promptId, promptId } };
  },
};

const agent = { kiro, grok }[kind];

if (args.includes("--version")) reply(agent.version);
const command = agent.commands[args.join(" ")];
if (command !== undefined) reply(command);

// The scenario gives the agent a home of its own; anything else would be the user's.
const home = process.env.HOME ?? "";
const expected = NodePath.join(NodePath.dirname(NodePath.resolve(root)), "user");
const refused = !agent.serves() || home === "" || NodePath.resolve(home) !== expected;
logged({ args, refused });
if (refused) {
  console.error(`The scenario ${kind} does not serve this: ${args.join(" ")}`);
  process.exit(1);
}

const sessions = NodePath.join(root, "sessions");
NodeFS.mkdirSync(sessions, { recursive: true });
const sessionFile = (id) => NodePath.join(sessions, `${NodePath.basename(String(id))}.json`);
const save = (session) =>
  NodeFS.writeFileSync(sessionFile(session.sessionId), JSON.stringify(session));
const load = (id) => {
  if (!NodeFS.existsSync(sessionFile(id))) throw new Error(`Session not found: ${id}`);
  return JSON.parse(NodeFS.readFileSync(sessionFile(id), "utf8"));
};

const running = new Map();
const asked = new Map();
let nextRequest = 1;
const write = (message) =>
  process.stdout.write(`${JSON.stringify({ jsonrpc: "2.0", ...message })}\n`);
const notify = (method, params) => write({ method, params });
const update = ({ sessionId }, value) => notify("session/update", { sessionId, update: value });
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
  const extra = agent.ended(turn, stopReason);
  write({ id: turn.requestId, result: { stopReason, ...extra } });
};

const answer = (turn, text) => {
  say(turn, `${text} Turn ${turn.session.turns} of this session.`);
  finish(turn, "end_turn");
};

const askToRun = (turn) => {
  const toolCallId = `call-${NodeCrypto.randomUUID()}`;
  const tool = {
    toolCallId,
    title: COMMAND,
    kind: "execute",
    rawInput: { command: COMMAND },
  };
  update(turn.session, { sessionUpdate: "tool_call", ...tool, status: "pending" });
  request(
    "session/request_permission",
    {
      sessionId: turn.session.sessionId,
      toolCall: { ...tool, status: "pending" },
      options: agent.options,
    },
    ({ outcome }) => {
      const chosen = agent.options.find(({ optionId }) => optionId === outcome?.optionId);
      logged({ decision: chosen?.kind ?? outcome?.outcome, session: turn.session.sessionId });
      const allowed = chosen?.kind === "allow_once";
      update(turn.session, {
        sessionUpdate: "tool_call_update",
        toolCallId,
        status: allowed ? "completed" : "failed",
        ...(allowed
          ? { content: [{ type: "content", content: { type: "text", text: "approved\n" } }] }
          : {}),
      });
      answer(turn, allowed ? "The command ran." : "The command was refused.");
    },
  );
};

const askQuestion = (turn) => {
  const question = "Which color do you prefer?";
  request(
    "_x.ai/ask_user_question",
    {
      method: "x.ai/ask_user_question",
      params: {
        sessionId: turn.session.sessionId,
        toolCallId: `call-${NodeCrypto.randomUUID()}`,
        questions: [
          {
            id: "color",
            question,
            multiSelect: null,
            options: [
              { label: "Red", description: "Choose the color red." },
              { label: "Blue", description: "Choose the color blue." },
            ],
          },
        ],
        mode: "default",
      },
    },
    ({ outcome, answers }) => {
      logged({ outcome, answers, session: turn.session.sessionId });
      answer(turn, `You chose ${answers?.[question]?.join(", ")}.`);
    },
  );
};

const startTurn = (requestId, { sessionId, prompt, _meta }) => {
  const session = load(sessionId);
  session.turns += 1;
  save(session);
  const turn = { id: NodeCrypto.randomUUID(), requestId, session, promptId: _meta?.promptId };
  running.set(sessionId, turn);
  agent.began(turn);
  // The instructions Ortres puts around the message hold these words too.
  const whole = prompt.map((part) => part.text ?? "").join("\n");
  const text = /<user_request>([\s\S]*)<\/user_request>/.exec(whole)?.[1] ?? whole;
  if (/\brun\b/i.test(text)) askToRun(turn);
  else if (kind === "grok" && /\bask\b/i.test(text)) askQuestion(turn);
  else if (/\bwait\b/i.test(text)) say(turn, "Waiting.");
  else answer(turn, "Hello.");
};

const requests = {
  initialize: agent.initialize,
  authenticate: () => ({}),
  "session/new": ({ cwd }) => {
    const session = { sessionId: agent.sessionId(), cwd, turns: 0 };
    save(session);
    return { sessionId: session.sessionId, ...agent.opened() };
  },
  "session/load": ({ sessionId }) => {
    load(sessionId);
    return agent.opened();
  },
  "session/resume": ({ sessionId }) => {
    load(sessionId);
    return agent.opened();
  },
  "session/close": () => ({}),
  "session/set_config_option": () => ({ configOptions: [] }),
  "session/set_model": () => ({}),
  "_kiro/config/template": () => ({ configOptions: [] }),
};

NodeReadline.createInterface({ input: process.stdin }).on("line", (line) => {
  const { id, method, params, result } = JSON.parse(line);
  if (method === undefined) {
    asked.get(id)?.(result ?? {});
    asked.delete(id);
    return;
  }
  const { sessionId: session, configId, value, modelId } = params ?? {};
  logged({ method, session, configId, value, modelId });
  if (method === "session/cancel") {
    const turn = running.get(session);
    if (turn !== undefined) finish(turn, "cancelled");
    return;
  }
  if (id === undefined) return;
  try {
    if (method === "session/prompt") startTurn(id, params);
    else if (Object.hasOwn(requests, method)) write({ id, result: requests[method](params ?? {}) });
    else {
      logged({ unknown: method });
      write({ id, error: { code: -32601, message: `Method not found: ${method}` } });
    }
  } catch (error) {
    write({ id, error: { code: -32603, message: error.message } });
  }
});

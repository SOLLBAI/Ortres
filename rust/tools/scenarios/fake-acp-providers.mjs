// Stands in for `kiro-cli`, `grok` and `fx` in their ACP mode. It answers from this file alone, in the
// shapes of the transcripts recorded for the replay tests, and what a turn does follows from the
// words of the message: "run" asks for approval, "ask" puts a question (Grok), "wait" stays open
// until it is stopped, "fail" ends in an error of the agent and "crash" ends its process.
import * as NodeCrypto from "node:crypto";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeReadline from "node:readline";

const COMMAND = "echo approved";
const FAILURE = "The scenario agent refused the request.";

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
    const usagePercentage = 9.5;
    update(turn.session, {
      sessionUpdate: "session_info_update",
      _meta: {
        kiro: { contextUsage: { usagePercentage }, kind: "context_usage", usagePercentage },
      },
    });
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
  failed(turn) {
    const kiro = { turnEnd: { stopReason: "error" }, kind: "turn_end", stopReason: "error" };
    update(turn.session, {
      sessionUpdate: "session_info_update",
      _meta: { kiro: { ...kiro, messageId: `${turn.id}-turn-end` } },
    });
    return {
      code: -32000,
      message: FAILURE,
      data: { errorType: "InvalidModelError", retryErrorType: "CLIENT_ERROR" },
    };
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
    const used = {
      inputTokens: 1887 + turn.session.turns,
      outputTokens: 34,
      totalTokens: 1921 + turn.session.turns,
      cachedReadTokens: 100,
      cacheCreationTokens: 0,
      reasoningTokens: 31,
    };
    notify("_x.ai/session_notification", {
      sessionId,
      update: {
        sessionUpdate: "turn_completed",
        prompt_id: promptId,
        stop_reason: stopReason,
        usage: used,
      },
    });
    notify("_x.ai/session/prompt_complete", { sessionId, promptId, stopReason, agentResult: null });
    return {
      _meta: {
        sessionId,
        requestId: promptId,
        promptId,
        ...used,
        modelId: GROK_MODELS.currentModelId,
        usage: used,
      },
    };
  },
  failed({ session: { sessionId }, promptId }) {
    const message = `API error (status 400 Bad Request): invalid_request_error: ${FAILURE}`;
    const tell = (told) => notify("_x.ai/session_notification", { sessionId, update: told });
    tell({ sessionUpdate: "retry_state", type: "failed", error_type: "api", message });
    tell({
      sessionUpdate: "turn_completed",
      prompt_id: promptId,
      stop_reason: "error",
      agent_result: message,
      elapsed_ms: 5,
    });
    notify("_x.ai/session/prompt_complete", {
      sessionId,
      promptId,
      stopReason: "error",
      agentResult: message,
    });
    return { code: -32603, message: "Internal error", data: { message, http_status: 400 } };
  },
};

const select = (id, name, category, currentValue, values) => ({
  id,
  name,
  category,
  type: "select",
  currentValue,
  options: values.map((value) => ({ value, name: value })),
});
const FX_OPTIONS = [
  select("provider", "Provider", "model", "gateway", ["gateway", "codex"]),
  select("model", "Model", "model", "scenario-fx", ["scenario-fx", "scenario-other"]),
  select("mode", "Session Mode", "mode", "ask", ["code", "ask"]),
  select("effort", "Reasoning Effort", "thought_level", "low", ["low", "medium", "high"]),
];

const fx = {
  version: "fx 0.0.13",
  serves: () => args[0] === "acp",
  commands: {
    "status --json": '{"auth":"scenario","model":"scenario-fx","model_source":"gateway"}',
    "models --json": '{"ids":["scenario-fx","scenario-other"]}',
  },
  sessionId: () => NodeCrypto.randomUUID(),
  initialize: () => ({
    protocolVersion: 1,
    agentCapabilities: {
      loadSession: true,
      promptCapabilities: { image: true, audio: false, embeddedContext: true },
      mcpCapabilities: { http: true, sse: true, acp: true },
      sessionCapabilities: { list: {}, resume: {}, close: {}, systemPrompt: {} },
      _meta: { fx: { steering: true } },
    },
    agentInfo: { name: "fx", title: "fx", version: "0.0.13" },
    authMethods: [],
  }),
  opened: (session) => ({ configOptions: configured(FX_OPTIONS, session) }),
  tool: { name: "bash", _meta: { fx: { toolCall: { internal: false } } } },
  options: [
    { optionId: "allow_once", name: "Allow once", kind: "allow_once" },
    { optionId: "allow_always", name: "Allow for this session", kind: "allow_always" },
    { optionId: "reject_once", name: "Reject", kind: "reject_once" },
  ],
  began() {},
  ended(turn, stopReason) {
    if (stopReason === "cancelled") return { usage: {} };
    const inputTokens = 1887 + turn.session.turns;
    update(turn.session, { sessionUpdate: "usage_update", used: inputTokens + 9, size: 200_000 });
    return { usage: { inputTokens, outputTokens: 9, reasoningTokens: 0 } };
  },
  failed: () => ({ code: -32603, message: FAILURE }),
};

const configured = (options, { config = {} }) =>
  options.map((option) => ({ ...option, currentValue: config[option.id] ?? option.currentValue }));

const agent = { kiro, grok, fx }[kind];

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

const fail = (turn) => {
  running.delete(turn.session.sessionId);
  write({ id: turn.requestId, error: agent.failed(turn) });
};

/** Sessions whose user allowed the command for good. */
const allowed = new Set();

const askToRun = (turn) => {
  const toolCallId = `call-${NodeCrypto.randomUUID()}`;
  const tool = {
    toolCallId,
    title: COMMAND,
    kind: "execute",
    rawInput: { command: COMMAND },
    ...agent.tool,
  };
  update(turn.session, { sessionUpdate: "tool_call", ...tool, status: "pending" });
  const ended = (ran) => {
    update(turn.session, {
      sessionUpdate: "tool_call_update",
      toolCallId,
      status: ran ? "completed" : "failed",
      ...(ran
        ? { content: [{ type: "content", content: { type: "text", text: "approved\n" } }] }
        : {}),
    });
    answer(turn, ran ? "The command ran." : "The command was refused.");
  };
  // A command takes a moment; the server stores two states as one when they come at once.
  if (allowed.has(turn.session.sessionId)) return setTimeout(ended, 200, true);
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
      if (chosen?.kind === "allow_always") allowed.add(turn.session.sessionId);
      ended(chosen?.kind.startsWith("allow") === true);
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
  else if (/\bfail\b/i.test(text)) fail(turn);
  else if (/\bcrash\b/i.test(text)) process.exit(1);
  else answer(turn, "Hello.");
};

const requests = {
  initialize: agent.initialize,
  authenticate: () => ({}),
  "session/new": ({ cwd }) => {
    const session = { sessionId: agent.sessionId(), cwd, turns: 0 };
    save(session);
    return { sessionId: session.sessionId, ...agent.opened(session) };
  },
  "session/load": ({ sessionId }) => {
    return agent.opened(load(sessionId));
  },
  "session/resume": ({ sessionId }) => {
    return agent.opened(load(sessionId));
  },
  "session/close": () => ({}),
  "session/set_config_option": ({ sessionId, configId, value }) => {
    if (kind !== "fx") return { configOptions: [] };
    const session = load(sessionId);
    session.config = { ...session.config, [configId]: value };
    save(session);
    return agent.opened(session);
  },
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

// Stands in for `opencode serve`, as version 1.x or 2.x. It answers from this file alone, in the
// shapes of the transcripts recorded for the replay tests, and what a turn does follows from the
// words of the message: "run" asks for approval, "ask" puts a question, "wait" stays open until it
// is stopped, "fail" ends in an error of the model's provider and "crash" ends the server.
import * as NodeCrypto from "node:crypto";
import * as NodeFS from "node:fs";
import * as NodeHttp from "node:http";
import * as NodePath from "node:path";

const COMMAND = "echo approved";
const QUESTION = "Which color do you prefer?";
const HEADER = "Color preference";
const COLORS = [
  { label: "Red", description: "Choose the color red" },
  { label: "Blue", description: "Choose the color blue" },
];

const [generation, root, ...args] = process.argv.slice(2);
const VERSION = { 1: "1.18.32", 2: "2.0.18" }[generation];
const logged = (entry) =>
  NodeFS.appendFileSync(
    NodePath.join(root, "agent.ndjson"),
    `${JSON.stringify({ pid: process.pid, ...entry })}\n`,
  );

if (args.includes("--version")) {
  console.log(VERSION);
  process.exit(0);
}
// The scenario gives the agent a home of its own; anything else would be the user's.
const home = process.env.HOME ?? "";
const expected = NodePath.join(NodePath.dirname(NodePath.resolve(root)), "user");
const password = process.env[generation === "1" ? "OPENCODE_SERVER_PASSWORD" : "OPENCODE_PASSWORD"];
const refused =
  args[0] !== "serve" || !password || home === "" || NodePath.resolve(home) !== expected;
logged({ args, refused });
if (refused) {
  console.error(`The scenario OpenCode does not serve this: ${args.join(" ")}`);
  process.exit(1);
}
const flag = (name) => args.find((arg) => arg.startsWith(`--${name}=`))?.slice(name.length + 3);

const sessions = NodePath.join(root, "sessions");
NodeFS.mkdirSync(sessions, { recursive: true });
const sessionFile = (id) => NodePath.join(sessions, `${NodePath.basename(String(id))}.json`);
const save = (session) => NodeFS.writeFileSync(sessionFile(session.id), JSON.stringify(session));
const load = (id) =>
  NodeFS.existsSync(sessionFile(id))
    ? JSON.parse(NodeFS.readFileSync(sessionFile(id), "utf8"))
    : undefined;

let made = 0;
/** An id that sorts by time, as OpenCode's do. */
const newId = (prefix) => {
  const time = Date.now().toString(16).padStart(12, "0");
  const count = String(made++).padStart(4, "0");
  const random = NodeCrypto.randomBytes(6).toString("hex");
  return `${prefix}_${time.slice(0, 8)}-${time.slice(8)}-${count}-8000-${random}`;
};
const NO_TOKENS = { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } };
const spent = ({ turns }) => ({
  input: 1787 + turns,
  output: 21,
  reasoning: 5,
  cache: { read: 100, write: 0 },
});

const streams = new Set();
const send = (event) => {
  for (const stream of streams) stream.write(`data: ${JSON.stringify(event)}\n\n`);
};
/** Turns by session, and what a request waits for by its id. */
const running = new Map();
const asked = new Map();
/** Sessions whose user allowed the command for good. */
const allowed = new Set();
const crash = () => setTimeout(() => process.exit(1), 100);

/** The model servers that Ortres linked through the config it gives the process. */
const LINKED = Object.entries(
  JSON.parse(process.env.OPENCODE_CONFIG_CONTENT ?? "{}").provider ?? {},
).filter(([id]) => id.startsWith("t3-"));
/** Asks a linked server, the way OpenCode does, and answers what it said. */
const generate = async (sessionID, providerID, model) => {
  const { options } = LINKED.find(([id]) => id === providerID)[1];
  const key = options.apiKey.replace(/^\{env:(\w+)\}$/, (_, name) => process.env[name]);
  const response = await fetch(`${options.baseURL}/chat/completions`, {
    method: "POST",
    headers: {
      "content-type": "application/json",
      authorization: `Bearer ${key}`,
      ...(generation === "2" && { "x-opencode-session-id": sessionID }),
    },
    body: JSON.stringify({ model, messages: [{ role: "user", content: "Scenario OpenCode" }] }),
  });
  if (!response.ok) throw new Error(`The gateway answered ${response.status}`);
  return (await response.json()).choices[0].message.content;
};
const isLinked = (providerID) => LINKED.some(([id]) => id === providerID);

const FAILURE = "The scenario provider refused the request.";
const wantedBy = (text) => {
  // Without the earlier messages that Ortres repeats to a new session.
  const latest = text.split("\n\nUser message:\n").at(-1);
  return (
    ["run", "ask", "wait", "fail", "crash"].find((word) =>
      new RegExp(`\\b${word}\\b`, "i").test(latest),
    ) ?? "answer"
  );
};
const closing = (text, session) => `${text} Turn ${session.turns} of this session.`;
const OK = { status: 200, body: true };
const NO_CONTENT = { status: 204 };

function version1() {
  const MODEL = {
    id: "scenario",
    providerID: "scenario",
    api: { id: "scenario", url: "http://scenario.invalid", npm: "@ai-sdk/openai-compatible" },
    name: "Scenario",
    capabilities: {
      temperature: false,
      reasoning: false,
      attachment: false,
      toolcall: true,
      input: { text: true, audio: false, image: false, video: false, pdf: false },
      output: { text: true, audio: false, image: false, video: false, pdf: false },
      interleaved: false,
    },
    cost: { input: 0, output: 0, cache: { read: 0, write: 0 } },
    limit: { context: 200_000, output: 32_000 },
    status: "active",
    options: {},
    headers: {},
    release_date: "2026-01-01",
  };
  const event = (type, properties) => send({ id: newId("evt"), type, properties });
  const status = (sessionID, type) => event("session.status", { sessionID, status: { type } });
  const wire = ({ id, directory, title, permission, created }) => ({
    id,
    slug: "scenario",
    version: VERSION,
    projectID: "global",
    directory,
    title,
    ...(permission === undefined ? {} : { permission }),
    time: { created, updated: created },
  });
  const assistant = (turn, fields = {}) => {
    turn.info = { ...turn.info, ...fields };
    event("message.updated", { sessionID: turn.session.id, info: turn.info });
  };
  const part = (turn, value) =>
    event("message.part.updated", {
      sessionID: turn.session.id,
      part: { ...value, messageID: turn.info.id, sessionID: turn.session.id },
      time: Date.now(),
    });
  const say = (turn, text) => {
    const start = Date.now();
    const id = newId("prt");
    part(turn, { id, type: "text", text: "", time: { start } });
    part(turn, { id, type: "text", text, time: { start, end: start } });
  };
  const idle = (turn) => {
    running.delete(turn.session.id);
    status(turn.session.id, "idle");
  };
  const answer = (turn, text) => {
    say(turn, closing(text, turn.session));
    const tokens = spent(turn.session);
    const reason = "stop";
    part(turn, { id: newId("prt"), type: "step-finish", reason, tokens, cost: 0 });
    assistant(turn, {
      finish: reason,
      tokens,
      time: { ...turn.info.time, completed: Date.now() },
    });
    idle(turn);
  };
  const tool = (turn, name, input) => {
    const id = newId("prt");
    const callID = newId("call");
    const start = Date.now();
    const show = (state) => part(turn, { id, type: "tool", tool: name, callID, state });
    show({ status: "pending", input: {}, raw: "" });
    show({ status: "running", input, time: { start } });
    return {
      callID,
      completed: (output, metadata) =>
        show({
          status: "completed",
          input,
          output,
          title: input.description ?? "Asked 1 question",
          metadata,
          time: { start, end: Date.now() },
        }),
      failed: (error) => show({ status: "error", input, error, time: { start, end: Date.now() } }),
    };
  };
  const askToRun = (turn) => {
    const call = tool(turn, "bash", { command: COMMAND, description: "Print approved" });
    const id = newId("per");
    const { id: sessionID } = turn.session;
    const ran = () => {
      call.completed("approved\n", { output: "approved\n", exit: 0, truncated: false });
      answer(turn, "The command ran.");
    };
    // A command takes a moment; the server stores two states as one when they come at once.
    if (allowed.has(sessionID)) return setTimeout(ran, 200);
    asked.set(id, ({ reply }) => {
      logged({ decision: reply, session: sessionID });
      event("permission.replied", { sessionID, requestID: id, reply });
      if (reply === "always") allowed.add(sessionID);
      if (reply === "once" || reply === "always") ran();
      else {
        call.failed("The user rejected permission to use this specific tool call.");
        answer(turn, "The command was refused.");
      }
    });
    event("permission.asked", {
      id,
      sessionID,
      permission: "bash",
      patterns: [COMMAND],
      metadata: {},
      always: ["echo *"],
      tool: { messageID: turn.info.id, callID: call.callID },
    });
  };
  const fail = (turn) => {
    const error = {
      name: "APIError",
      data: { message: FAILURE, statusCode: 400, isRetryable: false },
    };
    event("session.error", { sessionID: turn.session.id, error });
    assistant(turn, { error, time: { ...turn.info.time, completed: Date.now() } });
    idle(turn);
  };
  const askQuestion = (turn) => {
    const questions = [{ question: QUESTION, header: HEADER, options: COLORS, multiple: false }];
    const call = tool(turn, "question", { questions });
    const id = newId("que");
    const { id: sessionID } = turn.session;
    asked.set(id, ({ answers }) => {
      logged({ answers, session: sessionID });
      event("question.replied", { sessionID, requestID: id, answers });
      call.completed(`User answered: ${answers.flat().join(", ")}`, { answers, truncated: false });
      answer(turn, `You chose ${answers.flat().join(", ")}.`);
    });
    event("question.asked", {
      id,
      sessionID,
      questions,
      tool: { messageID: turn.info.id, callID: call.callID },
    });
  };
  const prompt = (session, { messageID, model, agent, parts }) => {
    session.turns += 1;
    save(session);
    const now = Date.now();
    const user = messageID ?? newId("msg");
    const turn = {
      session,
      info: {
        id: newId("msg"),
        parentID: user,
        role: "assistant",
        mode: agent ?? "build",
        agent: agent ?? "build",
        path: { cwd: session.directory, root: "/" },
        cost: 0,
        tokens: NO_TOKENS,
        modelID: model?.modelID ?? MODEL.id,
        providerID: model?.providerID ?? MODEL.providerID,
        time: { created: now },
        sessionID: session.id,
      },
    };
    running.set(session.id, turn);
    event("message.updated", {
      sessionID: session.id,
      info: {
        id: user,
        role: "user",
        sessionID: session.id,
        time: { created: now },
        agent: turn.info.agent,
        model: { providerID: turn.info.providerID, modelID: turn.info.modelID },
      },
    });
    const text = parts.map((one) => one.text ?? "").join("\n");
    event("message.part.updated", {
      sessionID: session.id,
      part: { id: newId("prt"), type: "text", text, messageID: user, sessionID: session.id },
      time: now,
    });
    status(session.id, "busy");
    assistant(turn);
    const wanted = wantedBy(text);
    if (wanted === "run") askToRun(turn);
    else if (wanted === "ask") askQuestion(turn);
    else if (wanted === "wait") say(turn, "Waiting.");
    else if (wanted === "fail") fail(turn);
    else if (wanted === "crash") crash();
    else if (isLinked(turn.info.providerID)) {
      generate(session.id, turn.info.providerID, turn.info.modelID).then(
        (said) => answer(turn, said),
        () => fail(turn),
      );
    } else answer(turn, "Hello.");
    return NO_CONTENT;
  };
  const abort = ({ id }) => {
    const turn = running.get(id);
    if (turn !== undefined) {
      const error = {
        name: "MessageAbortedError",
        data: { message: "The operation was aborted." },
      };
      event("session.error", { sessionID: id, error });
      assistant(turn, { error, time: { ...turn.info.time, completed: Date.now() } });
      idle(turn);
    }
    return OK;
  };
  const settle = (id, body) => {
    asked.get(id)?.(body);
    asked.delete(id);
    return OK;
  };
  const ok = (body) => ({ status: 200, body });
  return {
    events: "/event",
    connected: () => ({ id: newId("evt"), type: "server.connected", properties: {} }),
    find: (id) => {
      const session = load(id);
      if (session !== undefined) return session;
      throw Object.assign(new Error(id), {
        answer: {
          status: 404,
          body: { name: "NotFoundError", data: { message: `Session not found: ${id}` } },
        },
      });
    },
    routes: [
      ["GET", "/global/health", () => ok({ healthy: true, version: VERSION })],
      [
        "GET",
        "/provider",
        () =>
          ok({
            all: [
              {
                id: "scenario",
                name: "Scenario",
                source: "config",
                env: [],
                options: {},
                models: { scenario: MODEL },
              },
              ...LINKED.map(([id, { name, models }]) => ({
                id,
                name,
                source: "config",
                env: [],
                options: {},
                models: Object.fromEntries(
                  Object.keys(models).map((model) => [
                    model,
                    { ...MODEL, id: model, providerID: id, name: model },
                  ]),
                ),
              })),
            ],
            default: { scenario: "scenario" },
            connected: ["scenario", ...LINKED.map(([id]) => id)],
          }),
      ],
      [
        "GET",
        "/agent",
        () =>
          ok([
            { name: "build", mode: "primary", native: true, permission: [], options: {} },
            { name: "plan", mode: "primary", native: true, permission: [], options: {} },
          ]),
      ],
      ["GET", "/skill", () => ok([])],
      ["GET", "/command", () => ok([])],
      ["GET", "/mcp", () => ok({})],
      ["POST", "/mcp", ({ body }) => ok({ [body.name]: { status: "connected" } })],
      ["POST", "/mcp/:name/disconnect", () => OK],
      [
        "GET",
        "/session/status",
        () => ok(Object.fromEntries([...running.keys()].map((id) => [id, { type: "busy" }]))),
      ],
      [
        "POST",
        "/session",
        ({ body, directory }) => {
          const session = {
            id: newId("ses"),
            directory,
            title: body?.title ?? "New session",
            permission: body?.permission,
            created: Date.now(),
            turns: 0,
          };
          save(session);
          return ok(wire(session));
        },
      ],
      ["GET", "/session/:session", ({ session }) => ok(wire(session))],
      [
        "PATCH",
        "/session/:session",
        ({ session, body }) => {
          const next = { ...session, ...body };
          save(next);
          return ok(wire(next));
        },
      ],
      ["GET", "/session/:session/children", () => ok([])],
      ["GET", "/session/:session/message", () => ok([])],
      ["POST", "/session/:session/prompt_async", ({ session, body }) => prompt(session, body)],
      ["POST", "/session/:session/abort", ({ session }) => abort(session)],
      ["POST", "/permission/:id/reply", ({ id, body }) => settle(id, body)],
      ["POST", "/question/:id/reply", ({ id, body }) => settle(id, body)],
    ],
  };
}

function version2() {
  const PROVIDER = "scenario";
  const REF = { id: "scenario", providerID: PROVIDER, variant: "default" };
  const MODEL = {
    id: "scenario",
    modelID: "scenario",
    providerID: PROVIDER,
    name: "Scenario",
    package: "@opencode/ai/providers/openai-compatible",
    settings: {},
    capabilities: { tools: true, input: ["text"], output: ["text"] },
    variants: [],
    time: { released: 1_760_659_200_000 },
    cost: [{ input: 0, output: 0, cache: { read: 0, write: 0 } }],
    status: "active",
    enabled: true,
    limit: { context: 200_000, input: 160_000, output: 32_000 },
  };
  /** The versions of the durable events that are not at their first. */
  const REVISION = { "session.tool.success": 2, "session.tool.failed": 2 };
  const base = (type, data) => ({ id: newId("evt"), created: Date.now(), type, data });
  const passing = (session, type, data) =>
    send({ ...base(type, data), location: { directory: session.directory } });
  const durable = (session, type, data = {}) => {
    const seq = session.seq++;
    save(session);
    send({
      ...base(type, { sessionID: session.id, ...data }),
      location: { directory: session.directory },
      durable: { aggregateID: session.id, seq, version: REVISION[type] ?? 1 },
    });
  };
  const wire = ({ id, directory, title, permissions, model, agent, created }) => ({
    id,
    projectID: "global",
    model,
    ...(agent ? { agent } : {}),
    cost: 0,
    tokens: NO_TOKENS,
    time: { created, updated: created },
    title,
    permissions,
    location: { directory },
  });
  const beginStep = (turn) => {
    turn.message = newId("msg");
    durable(turn.session, "session.step.started", {
      agent: turn.session.agent || "build",
      model: turn.session.model,
      assistantMessageID: turn.message,
      started: Date.now(),
    });
  };
  const say = (turn, text) => {
    const at = { assistantMessageID: turn.message, ordinal: 0 };
    durable(turn.session, "session.text.started", at);
    passing(turn.session, "session.text.delta", {
      sessionID: turn.session.id,
      ...at,
      delta: text,
    });
    return () => durable(turn.session, "session.text.ended", { ...at, text });
  };
  const endStep = (turn, finish, rawFinish) =>
    durable(turn.session, "session.step.ended", {
      assistantMessageID: turn.message,
      finish,
      rawFinish,
      cost: 0,
      tokens: spent(turn.session),
      files: [],
    });
  const streamed = (turn) =>
    durable(turn.session, "session.step.streamed", { assistantMessageID: turn.message });
  const answer = (turn, text) => {
    say(turn, closing(text, turn.session))();
    streamed(turn);
    endStep(turn, "stop", "stop");
    running.delete(turn.session.id);
    durable(turn.session, "session.execution.succeeded");
  };
  const tool = (turn, name, input) => {
    const id = newId("call");
    const at = { assistantMessageID: turn.message, id };
    durable(turn.session, "session.tool.input.started", { ...at, name });
    durable(turn.session, "session.tool.input.ended", { ...at, text: JSON.stringify(input) });
    durable(turn.session, "session.tool.called", { ...at, input, executed: false });
    streamed(turn);
    const next = (text) => {
      endStep(turn, "tool-calls", "tool_calls");
      beginStep(turn);
      answer(turn, text);
    };
    return {
      id,
      completed(output, metadata, text) {
        durable(turn.session, "session.tool.success", {
          ...at,
          content: [{ type: "text", text: output }],
          metadata,
          executed: false,
        });
        next(text);
      },
      failed(message, text) {
        durable(turn.session, "session.tool.failed", {
          ...at,
          error: { type: "tool.execution", message },
          executed: false,
        });
        next(text);
      },
    };
  };
  const askToRun = (turn) => {
    const call = tool(turn, "shell", { command: COMMAND });
    const { id: sessionID } = turn.session;
    const ran = () => {
      const metadata = { status: "completed", truncated: false, exit: 0 };
      call.completed("approved\n", metadata, "The command ran.");
    };
    const { permissions } = turn.session;
    if (permissions.some((rule) => rule.resource === "echo *" && rule.effect === "allow")) {
      return setTimeout(ran, 200);
    }
    const pending = {
      id: newId("per"),
      sessionID,
      action: "shell",
      resources: [COMMAND],
      save: ["echo *"],
      source: { type: "tool", messageID: turn.message, id: call.id },
    };
    asked.set(pending.id, {
      permission: pending,
      settle({ decision }) {
        logged({ decision, session: sessionID });
        passing(turn.session, "permission.replied", {
          sessionID,
          requestID: pending.id,
          reply: decision,
        });
        if (decision === "once") ran();
        else {
          call.failed(`Unable to execute command: ${COMMAND}`, "The command was refused.");
        }
      },
    });
    passing(turn.session, "permission.asked", pending);
  };
  const fail = (turn) => {
    const error = { type: "provider.unknown", message: FAILURE };
    running.delete(turn.session.id);
    durable(turn.session, "session.step.failed", {
      assistantMessageID: turn.message,
      error,
      cost: 0,
      tokens: NO_TOKENS,
      files: [],
    });
    durable(turn.session, "session.execution.failed", { error });
  };
  const askQuestion = (turn) => {
    const questions = [{ question: QUESTION, header: HEADER, options: COLORS }];
    const call = tool(turn, "question", { questions });
    const { id: sessionID } = turn.session;
    const form = {
      id: newId("frm"),
      sessionID,
      title: "Questions",
      metadata: { kind: "question", tool: { messageID: turn.message, id: call.id } },
      fields: [
        {
          key: "q0",
          title: HEADER,
          description: QUESTION,
          type: "string",
          options: COLORS.map((color) => ({ value: color.label, ...color })),
          custom: true,
        },
      ],
    };
    asked.set(form.id, {
      form,
      settle({ answer: given }) {
        logged({ answers: given, session: sessionID });
        passing(turn.session, "form.replied", { id: form.id, sessionID, answer: given });
        call.completed(
          `User has answered your questions: "${QUESTION}"="${given.q0}".`,
          { answers: [[given.q0]], truncated: false },
          `You chose ${given.q0}.`,
        );
      },
    });
    passing(turn.session, "form.created", { form });
  };
  const start = (session, inboxID, text) => {
    const turn = { session };
    running.set(session.id, turn);
    durable(session, "session.execution.started");
    durable(session, "session.inbox.delivered", { inboxID });
    beginStep(turn);
    const wanted = wantedBy(text);
    if (wanted === "run") askToRun(turn);
    else if (wanted === "ask") askQuestion(turn);
    else if (wanted === "wait") say(turn, "Waiting.");
    else if (wanted === "fail") fail(turn);
    else if (wanted === "crash") crash();
    else if (isLinked(session.model.providerID)) {
      generate(session.id, session.model.providerID, session.model.id).then(
        (said) => answer(turn, said),
        () => fail(turn),
      );
    } else answer(turn, "Hello.");
  };
  const prompt = (session, { id, text, delivery }) => {
    session.turns += 1;
    const inboxID = id ?? newId("msg");
    const item = { type: "user", payload: { text }, delivery: delivery ?? "steer" };
    durable(session, "session.inbox.enqueued", { inboxID, item });
    setImmediate(() => start(session, inboxID, text));
    return ok({
      data: { id: inboxID, sessionID: session.id, time: { created: Date.now() }, ...item },
    });
  };
  const interrupt = (session) => {
    const turn = running.get(session.id);
    if (turn !== undefined) {
      running.delete(session.id);
      setImmediate(() => {
        durable(turn.session, "session.step.failed", {
          assistantMessageID: turn.message,
          error: { type: "aborted", message: "Step interrupted" },
          cost: 0,
          tokens: NO_TOKENS,
          files: [],
        });
        durable(turn.session, "session.execution.interrupted", { reason: "user" });
      });
    }
    return ok({ interrupted: turn !== undefined });
  };
  const settle = (id, body) => {
    asked.get(id)?.settle(body);
    asked.delete(id);
    return NO_CONTENT;
  };
  const change = (session, fields) => {
    // The client sends null for what it leaves as it is.
    for (const [key, value] of Object.entries(fields)) if (value !== null) session[key] = value;
    save(session);
    return NO_CONTENT;
  };
  const ok = (body) => ({ status: 200, body });
  const list =
    (data) =>
    ({ directory }) =>
      ok({ location: { directory }, data });
  const pendingOf =
    (field) =>
    ({ session }) =>
      ok({
        data: [...asked.values()].flatMap((one) =>
          one[field]?.sessionID === session.id ? [one[field]] : [],
        ),
      });
  return {
    events: "/api/event",
    connected: () => ({ ...base("server.connected", {}) }),
    find: (id) => {
      // A running turn holds the newest copy.
      const session = running.get(id)?.session ?? load(id);
      if (session !== undefined) return session;
      throw Object.assign(new Error(id), {
        answer: {
          status: 404,
          body: {
            _tag: "SessionNotFoundError",
            sessionID: id,
            message: `Session not found: ${id}`,
          },
        },
      });
    },
    routes: [
      [
        "GET",
        "/api/info",
        () =>
          ok({
            version: VERSION,
            pid: process.pid,
            urls: [],
            paths: { tmp: NodePath.join(root, "tmp") },
          }),
      ],
      [
        "GET",
        "/api/model",
        list([
          MODEL,
          ...LINKED.flatMap(([providerID, { models }]) =>
            Object.keys(models).map((id) => ({ ...MODEL, id, modelID: id, providerID, name: id })),
          ),
        ]),
      ],
      [
        "GET",
        "/api/provider",
        list([
          {
            id: PROVIDER,
            integrationID: PROVIDER,
            name: "Scenario",
            activation: "auto",
            package: "@ai-sdk/openai-compatible",
            settings: {},
          },
          ...LINKED.map(([id, { name }]) => ({
            id,
            integrationID: id,
            name,
            activation: "auto",
            package: "@ai-sdk/openai-compatible",
            settings: {},
          })),
        ]),
      ],
      [
        "GET",
        "/api/agent",
        list(
          ["build", "plan"].map((id) => ({
            id,
            name: id,
            request: { settings: {}, headers: {}, body: {} },
            mode: "primary",
            hidden: false,
            permissions: [{ action: "*", resource: "*", effect: "allow" }],
          })),
        ),
      ],
      ["GET", "/api/skill", list([])],
      ["GET", "/api/command", list([])],
      ["GET", "/api/mcp", list([])],
      ["GET", "/api/shell", list([])],
      ["PUT", "/api/experimental/mcp/:name", () => NO_CONTENT],
      ["DELETE", "/api/experimental/mcp/:name", () => NO_CONTENT],
      ["GET", "/api/experimental/job", () => ok({ data: [] })],
      [
        "GET",
        "/api/session/active",
        () =>
          ok({
            data: Object.fromEntries([...running.keys()].map((id) => [id, { type: "running" }])),
          }),
      ],
      [
        "POST",
        "/api/session",
        ({ body }) => {
          const session = {
            id: newId("ses"),
            directory: body.location.directory,
            title: body.title ?? "New session",
            permissions: body.permissions ?? [],
            model: { ...REF, ...body.model },
            agent: body.agent,
            created: Date.now(),
            turns: 0,
            seq: 0,
          };
          durable(session, "session.created", {
            slug: "scenario",
            version: VERSION,
            projectID: "global",
            location: { directory: session.directory },
            subpath: "",
            title: session.title,
            permissions: session.permissions,
            model: session.model,
          });
          return ok({ data: wire(session) });
        },
      ],
      ["GET", "/api/session/:session", ({ session }) => ok({ data: wire(session) })],
      ["PATCH", "/api/session/:session", ({ session, body }) => change(session, body)],
      ["POST", "/api/session/:session/agent", ({ session, body }) => change(session, body)],
      ["POST", "/api/session/:session/model", ({ session, body }) => change(session, body)],
      ["GET", "/api/session/:session/message", () => ok({ data: [], cursor: {} })],
      ["GET", "/api/session/:session/permission", pendingOf("permission")],
      ["GET", "/api/session/:session/form", pendingOf("form")],
      ["POST", "/api/session/:session/prompt", ({ session, body }) => prompt(session, body)],
      ["POST", "/api/session/:session/interrupt", ({ session }) => interrupt(session)],
      [
        "POST",
        "/api/session/:session/synthetic",
        ({ session, body }) =>
          ok({
            data: {
              id: newId("msg"),
              sessionID: session.id,
              time: { created: Date.now() },
              type: "synthetic",
              payload: { text: body.text },
              delivery: body.delivery ?? "steer",
            },
          }),
      ],
      ["POST", "/api/session/:session/permission/:id/reply", ({ id, body }) => settle(id, body)],
      ["POST", "/api/session/:session/form/:id/reply", ({ id, body }) => settle(id, body)],
      ["PUT", "/api/experimental/session/:session/instructions/entries/:name", () => NO_CONTENT],
      ["DELETE", "/api/experimental/session/:session/instructions/entries/:name", () => NO_CONTENT],
    ],
  };
}

const ABSENT = ["/api/info", "/global/health", "/api/experimental/usage/limits"];
const api = generation === "1" ? version1() : version2();
const routes = api.routes.map(([method, path, answer]) => ({
  method,
  path,
  answer,
  matches: new RegExp(`^${path.replace(/:(\w+)/g, "(?<$1>[^/]+)")}$`),
}));
const authorization = `Basic ${Buffer.from(`opencode:${password}`, "utf8").toString("base64")}`;

const respond = (response, { status, body }) => {
  if (body === undefined) return response.writeHead(status).end();
  return response
    .writeHead(status, { "content-type": "application/json" })
    .end(JSON.stringify(body));
};

const server = NodeHttp.createServer(async (request, response) => {
  const url = new URL(request.url, "http://127.0.0.1");
  const chunks = [];
  for await (const chunk of request) chunks.push(chunk);
  const text = Buffer.concat(chunks).toString("utf8");
  if (request.headers.authorization !== authorization) return respond(response, { status: 401 });
  if (request.method === "GET" && url.pathname === api.events) {
    response.writeHead(200, { "content-type": "text/event-stream" });
    response.write(`data: ${JSON.stringify(api.connected())}\n\n`);
    streams.add(response);
    logged({ follows: true });
    response.on("close", () => streams.delete(response));
    return undefined;
  }
  for (const route of routes) {
    const found = request.method === route.method && route.matches.exec(url.pathname);
    if (!found) continue;
    const params = Object.fromEntries(
      Object.entries(found.groups ?? {}).map(([key, value]) => [key, decodeURIComponent(value)]),
    );
    try {
      const session = params.session === undefined ? undefined : api.find(params.session);
      if (session !== undefined || route.method === "POST") {
        logged({ call: `${route.method} ${route.path}`, session: params.session });
      }
      const header = request.headers["x-opencode-directory"];
      const directory =
        url.searchParams.get("directory") ??
        url.searchParams.get("location[directory]") ??
        (header === undefined ? process.cwd() : decodeURIComponent(header));
      const body = text === "" ? undefined : JSON.parse(text);
      return respond(response, route.answer({ ...params, session, directory, body }));
    } catch (error) {
      if (error.answer !== undefined) return respond(response, error.answer);
      logged({ unknown: `${request.method} ${url.pathname}: ${error.stack}` });
      return respond(response, { status: 500, body: { message: error.message } });
    }
  }
  // Both versions serve their web page at a path they do not know, also at these of the other one
  // and of later versions.
  if (!ABSENT.includes(url.pathname)) {
    logged({ unknown: `${request.method} ${url.pathname}` });
  }
  return response.writeHead(200, { "content-type": "text/html" }).end("<!doctype html>\n");
});
server.listen(Number(flag("port") ?? 0), flag("hostname") ?? "127.0.0.1", () => {
  console.log(`opencode server listening on http://127.0.0.1:${server.address().port}`);
});

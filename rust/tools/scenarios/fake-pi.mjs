// Stands in for `pi --mode rpc` and `omp --mode rpc`. It answers from this file alone, in the
// shapes of the transcripts recorded for the replay tests, and what a turn does follows from the
// words of the message: "run" asks for approval the way Ortres's Pi extension does, "ask" puts an
// extension's question, "wait" stays open until it is stopped, "fail" ends in an error of the
// model's provider and "crash" ends the process.
import * as NodeCrypto from "node:crypto";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeReadline from "node:readline";

const COMMAND = "echo approved";
const MODEL = {
  type: "chat",
  id: "scenario",
  name: "Scenario",
  api: "openai-completions",
  provider: "scenario",
  reasoning: false,
  input: ["text"],
  cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
  contextWindow: 200_000,
  maxTokens: 8_000,
};
const NO_COST = { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 };
const NO_USAGE = {
  input: 0,
  output: 0,
  cacheRead: 0,
  cacheWrite: 0,
  totalTokens: 0,
  cost: NO_COST,
};

const [kind, root, ...args] = process.argv.slice(2);
const logged = (entry) =>
  NodeFS.appendFileSync(
    NodePath.join(root, "agent.ndjson"),
    `${JSON.stringify({ pid: process.pid, ...entry })}\n`,
  );

if (args.includes("--version")) {
  console.log("1.0.0");
  process.exit(0);
}

// The scenario gives the agent a home of its own; anything else would be the user's.
const home = process.env.HOME ?? "";
const expected = NodePath.join(NodePath.dirname(NodePath.resolve(root)), "user");
const serves = args[args.indexOf("--mode") + 1] === "rpc";
if (!serves || home === "" || NodePath.resolve(home) !== expected) {
  logged({ args, refused: true });
  console.error(`The scenario ${kind} does not serve this: ${args.join(" ")}`);
  process.exit(1);
}
/** A status check, which Pi keeps no session of. */
const ephemeral = args.includes("--no-session");

const sessions = NodePath.join(root, "sessions");
NodeFS.mkdirSync(sessions, { recursive: true });

const newSession = () => {
  const id = NodeCrypto.randomUUID();
  const session = {
    id,
    file: NodePath.join(sessions, `${id}.jsonl`),
    entries: [],
    name: undefined,
  };
  if (!ephemeral) {
    const header = { type: "session", version: 3, id, timestamp: new Date(), cwd: process.cwd() };
    NodeFS.writeFileSync(session.file, `${JSON.stringify(header)}\n`);
  }
  return session;
};
const openSession = (file) => {
  const [header, ...entries] = NodeFS.readFileSync(file, "utf8")
    .trim()
    .split("\n")
    .map((line) => JSON.parse(line));
  const name = entries.findLast((entry) => entry.type === "session_info")?.name;
  return { id: header.id, file, entries, name };
};
const resumed = args.indexOf("--session");
let session = resumed < 0 ? newSession() : openSession(args[resumed + 1]);

const leaf = () => session.entries.at(-1)?.id ?? null;
const keep = (entry) => {
  const kept = {
    // Pi's are 8 characters, which a comparison could not tell from other text.
    id: NodeCrypto.randomUUID(),
    parentId: leaf(),
    timestamp: new Date().toISOString(),
    ...entry,
  };
  session.entries.push(kept);
  if (!ephemeral) NodeFS.appendFileSync(session.file, `${JSON.stringify(kept)}\n`);
};
const messages = () => session.entries.filter((entry) => entry.type === "message");
const turns = () => messages().filter(({ message }) => message.role === "user").length;

const write = (record) => process.stdout.write(`${JSON.stringify(record)}\n`);
const respond = ({ id, type }, data) =>
  write({ id, type: "response", command: type, success: true, ...(data && { data }) });

let turn = null;
const asked = new Map();

const ask = (dialog, onAnswer) => {
  const id = NodeCrypto.randomUUID();
  asked.set(id, onAnswer);
  write({ type: "extension_ui_request", id, ...dialog });
};

const assistant = (content, usage, stopReason, extra) => ({
  role: "assistant",
  content,
  api: MODEL.api,
  provider: MODEL.provider,
  model: MODEL.id,
  usage,
  stopReason,
  timestamp: Date.now(),
  ...extra,
});
const streamed = (assistantMessageEvent, usage = NO_USAGE) =>
  write({ type: "message_update", usage, assistantMessageEvent });

const begin = () => {
  write({ type: "turn_start" });
  write({ type: "message_start", message: assistant([], NO_USAGE, "pending") });
};
const say = (text) => {
  streamed({ type: "text_start", contentIndex: 0 });
  streamed({ type: "text_delta", contentIndex: 0, delta: text });
};
const end = (message, toolResults = []) => {
  write({ type: "message_end", message });
  keep({ type: "message", message });
  if (toolResults.length === 0) write({ type: "turn_end", message, toolResults });
};
const settle = () => {
  turn = null;
  write({ type: "agent_end", messages: [], willRetry: false });
  write({ type: "agent_settled" });
};

const answer = (text) => {
  const whole = `${text} Turn ${turns()} of this session.`;
  const usage = {
    input: 1787 + turns(),
    output: 21,
    cacheRead: 100,
    cacheWrite: 0,
    totalTokens: 1908 + turns(),
    cost: NO_COST,
  };
  begin();
  say(whole);
  streamed({ type: "text_end", contentIndex: 0, content: whole }, usage);
  end(assistant([{ type: "text", text: whole }], usage, "stop"));
  settle();
};

const askToRun = () => {
  const toolCallId = `call_${NodeCrypto.randomUUID()}`;
  const input = { command: COMMAND };
  const call = { type: "toolCall", id: toolCallId, name: "bash", arguments: input };
  begin();
  const message = assistant([call], NO_USAGE, "toolUse");
  end(message, [toolCallId]);
  write({ type: "tool_execution_start", toolCallId, toolName: "bash", args: input });
  ask({ method: "confirm", title: "Allow bash?", message: COMMAND }, ({ confirmed }) => {
    logged({ decision: confirmed === true ? "accept" : "decline", session: session.id });
    const isError = confirmed !== true;
    const text = isError ? "bash was declined in Ortres." : "approved\n";
    const result = { content: [{ type: "text", text }], details: {} };
    write({ type: "tool_execution_end", toolCallId, toolName: "bash", result, isError });
    const told = { role: "toolResult", toolCallId, toolName: "bash", ...result, isError };
    write({ type: "message_start", message: told });
    write({ type: "message_end", message: told });
    keep({ type: "message", message: told });
    write({ type: "turn_end", message, toolResults: [told] });
    answer(isError ? "The command was refused." : "The command ran.");
  });
};

const askQuestion = () =>
  ask(
    { method: "select", title: "Which color do you prefer?", options: ["Red", "Blue"] },
    ({ value }) => {
      logged({ answer: value, session: session.id });
      answer(`You chose ${value}.`);
    },
  );

const requests = {
  get_state: () => ({
    model: MODEL,
    thinkingLevel: "off",
    isStreaming: turn !== null,
    isCompacting: false,
    steeringMode: "one-at-a-time",
    followUpMode: "one-at-a-time",
    sessionFile: ephemeral ? undefined : session.file,
    sessionId: session.id,
    sessionName: session.name,
    autoCompactionEnabled: true,
    messageCount: messages().length,
    pendingMessageCount: 0,
  }),
  get_available_models: () => ({ models: [MODEL] }),
  get_commands: () => ({ commands: [] }),
  get_entries: ({ since }) => {
    const after = session.entries.findIndex((entry) => entry.id === since);
    return { entries: session.entries.slice(after + 1), leafId: leaf() };
  },
  get_session_stats: () => {
    const usage = messages().findLast(({ message }) => message.usage?.totalTokens > 0);
    const tokens = usage?.message.usage.totalTokens ?? 0;
    return {
      sessionFile: session.file,
      sessionId: session.id,
      totalMessages: messages().length,
      cost: 0,
      contextUsage: {
        tokens,
        contextWindow: MODEL.contextWindow,
        percent: (tokens / MODEL.contextWindow) * 100,
      },
    };
  },
  set_model: ({ provider, modelId }) => {
    if (provider !== MODEL.provider || modelId !== MODEL.id) throw new Error("Model not found");
    keep({ type: "model_change", provider, modelId });
    return MODEL;
  },
  set_session_name: ({ name }) => {
    session.name = name;
    keep({ type: "session_info", name });
    write({ type: "session_info_changed", name });
  },
  switch_session: ({ sessionPath }) => {
    session = openSession(sessionPath);
    return { cancelled: false };
  },
  new_session: () => {
    session = newSession();
    return { cancelled: false };
  },
  clear_queue: () => ({ steering: [], followUp: [] }),
};

const fail = () => {
  begin();
  end(assistant([], NO_USAGE, "error", { errorMessage: "The scenario provider refused it." }));
  settle();
};

const prompt = (request) => {
  // The instructions Ortres puts around the message hold these words too.
  const { message } = request;
  const text = /<user_request>([\s\S]*)<\/user_request>/.exec(message)?.[1] ?? message;
  respond(request, { disposition: "started" });
  turn = {};
  const user = { role: "user", content: [{ type: "text", text: message }], timestamp: Date.now() };
  write({ type: "agent_start" });
  write({ type: "message_start", message: user });
  write({ type: "message_end", message: user });
  keep({ type: "message", message: user });
  if (/\brun\b/i.test(text)) askToRun();
  else if (/\bask\b/i.test(text)) askQuestion();
  else if (/\bwait\b/i.test(text)) {
    begin();
    say("Waiting.");
  } else if (/\bfail\b/i.test(text)) fail();
  else if (/\bcrash\b/i.test(text)) process.exit(1);
  else answer("Hello.");
};

const abort = (request) => {
  if (turn !== null) {
    end(assistant([], NO_USAGE, "error", { errorMessage: "This operation was aborted" }));
    settle();
  }
  respond(request);
};

if (!ephemeral) logged({ args: args.filter((arg) => arg.startsWith("--")) });
const lines = NodeReadline.createInterface({ input: process.stdin });
lines.on("line", (line) => {
  const request = JSON.parse(line);
  const { type } = request;
  if (type === "extension_ui_response") {
    asked.get(request.id)?.(request);
    asked.delete(request.id);
    return;
  }
  if (!ephemeral) logged({ method: type, session: session.id });
  try {
    if (type === "prompt") prompt(request);
    else if (type === "abort") abort(request);
    else if (Object.hasOwn(requests, type)) respond(request, requests[type](request));
    else {
      logged({ unknown: type });
      throw new Error(`Unknown command: ${type}`);
    }
  } catch (error) {
    write({
      id: request.id,
      type: "response",
      command: type,
      success: false,
      error: error.message,
    });
  }
});
lines.on("close", () => process.exit(0));

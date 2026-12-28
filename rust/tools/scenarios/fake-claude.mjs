// Stands in for the Claude CLI in its stream-json mode. It answers from this file alone, and what a
// turn does follows from the words of the message, as the conditions in `turn` name them. The ids of
// its messages and tool calls follow from the turn, so that two backends show the same ones.
import * as NodeCrypto from "node:crypto";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeReadline from "node:readline";

const VERSION = "2.1.300";
const COMMAND = "echo approved";

const [root, ...args] = process.argv.slice(2);
const configDir = process.env.CLAUDE_CONFIG_DIR ?? "";
const inside = NodePath.relative(NodePath.resolve(root), NodePath.resolve(configDir));
const allowed =
  configDir !== "" && inside !== "" && !inside.startsWith("..") && !NodePath.isAbsolute(inside);
const log = (entry) =>
  NodeFS.appendFileSync(
    NodePath.join(root, "claude.ndjson"),
    `${JSON.stringify({ pid: process.pid, ...entry })}\n`,
  );
const option = (name) => {
  const index = args.findIndex((arg) => arg === name || arg.startsWith(`${name}=`));
  if (index === -1) return undefined;
  return args[index] === name ? args[index + 1] : args[index].slice(name.length + 1);
};

if (args.includes("--version")) {
  console.log(`${VERSION} (Claude Code)`);
  process.exit(0);
}
const streams = option("--input-format") === "stream-json";
log({ event: "start", args, refused: !allowed || !streams });
if (!allowed || !streams) {
  console.error("The scenario Claude runs only stream-json, with a CLAUDE_CONFIG_DIR of its own.");
  process.exit(1);
}

const resumed = option("--resume");
const sessionId = resumed ?? option("--session-id") ?? NodeCrypto.randomUUID();
const model = option("--model") ?? "claude-haiku-4-5";
const partial = args.includes("--include-partial-messages");
const replaysUser = args.includes("--replay-user-messages");
const project = NodePath.join(
  configDir,
  "projects",
  NodeFS.realpathSync(process.cwd()).replace(/[^a-zA-Z0-9]/g, "-"),
);
const transcript = NodePath.join(project, `${NodePath.basename(sessionId)}.jsonl`);
const history =
  resumed !== undefined && NodeFS.existsSync(transcript)
    ? NodeFS.readFileSync(transcript, "utf8")
        .trim()
        .split("\n")
        .map((line) => JSON.parse(line))
    : [];
if (resumed !== undefined && history.length === 0) {
  console.error(`No conversation found with session ID: ${resumed}`);
  process.exit(1);
}

const isPrompt = (entry) => entry.type === "user" && typeof entry.message.content === "string";
let turns = history.filter(isPrompt).length;
let last = history.at(-1)?.uuid ?? null;
// The thread names its items after the message ids, so they are the same on every backend.
let parts = 0;

const write = (frame) => process.stdout.write(`${JSON.stringify(frame)}\n`);
const emit = (frame) => write({ uuid: NodeCrypto.randomUUID(), session_id: sessionId, ...frame });
const save = (type, uuid, message) => {
  NodeFS.mkdirSync(project, { recursive: true });
  const entry = {
    parentUuid: last,
    isSidechain: false,
    userType: "external",
    cwd: process.cwd(),
    sessionId,
    version: VERSION,
    type,
    message,
    uuid,
    timestamp: new Date().toISOString(),
  };
  NodeFS.appendFileSync(transcript, `${JSON.stringify(entry)}\n`);
  last = uuid;
};

const usage = () => ({
  input_tokens: 10,
  cache_creation_input_tokens: 0,
  cache_read_input_tokens: 0,
  output_tokens: 5,
  service_tier: "standard",
});

const assistant = (block, { parent = null, tokens = usage(), of = model, extra = {} } = {}) => {
  const uuid = NodeCrypto.randomUUID();
  const message = {
    model: of,
    id: `msg_scenario_${turns}_${(parts += 1)}`,
    type: "message",
    role: "assistant",
    content: [block],
    stop_reason: null,
    stop_sequence: null,
    usage: tokens,
  };
  const stream = (event) => emit({ type: "stream_event", event, parent_tool_use_id: null });
  // The CLI streams the parts of the main conversation only.
  const streamed = partial && parent === null && of === model;
  if (streamed) {
    const text = block.type === "text";
    stream({ type: "message_start", message: { ...message, content: [] } });
    stream({
      type: "content_block_start",
      index: 0,
      content_block: text ? { type: "text", text: "" } : { ...block, input: {} },
    });
    stream({
      type: "content_block_delta",
      index: 0,
      delta: text
        ? { type: "text_delta", text: block.text }
        : { type: "input_json_delta", partial_json: JSON.stringify(block.input) },
    });
  }
  emit({ type: "assistant", message, parent_tool_use_id: parent, uuid, ...extra });
  if (streamed) {
    stream({ type: "content_block_stop", index: 0 });
    stream({
      type: "message_delta",
      delta: { stop_reason: block.type === "text" ? "end_turn" : "tool_use", stop_sequence: null },
      usage: tokens,
    });
    stream({ type: "message_stop" });
  }
  if (parent === null) save("assistant", uuid, message);
};

const say = (text) => assistant({ type: "text", text });

const result = (fields) =>
  emit({
    type: "result",
    is_error: false,
    duration_ms: 1,
    duration_api_ms: 1,
    num_turns: 1,
    stop_reason: "end_turn",
    total_cost_usd: 0,
    usage: usage(),
    modelUsage: {},
    permission_denials: [],
    ...fields,
  });

const done = (text, fields = {}) => {
  say(text);
  result({ subtype: "success", result: text, ...fields });
};

const toolUse = (id, name, input, options) =>
  assistant({ type: "tool_use", id, name, input }, options);

/** The `user` frame that carries what a tool answered. */
const toolResult = (id, content, { isError = false, parent = null, extra = {} } = {}) => {
  const uuid = NodeCrypto.randomUUID();
  const message = {
    role: "user",
    content: [{ tool_use_id: id, type: "tool_result", content, is_error: isError }],
  };
  emit({ type: "user", message, parent_tool_use_id: parent, uuid, ...extra });
  if (parent === null) save("user", uuid, message);
};

const task = (subtype, fields) => emit({ type: "system", subtype, ...fields });

const rateLimit = (info) =>
  emit({
    type: "rate_limit_event",
    rate_limit_info: { rateLimitType: "five_hour", resetsAt: 1_893_456_000, ...info },
  });

/** A turn that the API refused, as the CLI reports it. */
const apiFailure = (status, error, text) => {
  assistant(
    { type: "text", text },
    { of: "<synthetic>", tokens: { input_tokens: 0, output_tokens: 0 }, extra: { error } },
  );
  result({
    subtype: "success",
    is_error: true,
    api_error_status: status,
    stop_reason: "stop_sequence",
    result: text,
  });
};

/** What ends the wait of the running turn, by the id of the request or `interrupt`. */
const waiting = new Map();

const ask = async (toolName, toolUseId, input) => {
  const requestId = NodeCrypto.randomUUID();
  const answer = new Promise((resolve) => waiting.set(requestId, resolve));
  write({
    type: "control_request",
    request_id: requestId,
    request: {
      subtype: "can_use_tool",
      tool_name: toolName,
      display_name: toolName,
      input,
      tool_use_id: toolUseId,
      permission_suggestions: [],
    },
  });
  return answer;
};

const words = (content) =>
  typeof content === "string"
    ? content
    : content.flatMap((block) => (block.type === "text" ? [block.text] : [])).join("\n");

async function turn(frame) {
  const text = words(frame.message.content);
  const uuid = frame.uuid ?? NodeCrypto.randomUUID();
  turns += 1;
  parts = 0;
  log({ event: "turn", session: sessionId, turn: turns, prompt: text });
  save("user", uuid, { role: "user", content: text });
  emit({
    type: "system",
    subtype: "init",
    agents: [],
    apiKeySource: "none",
    claude_code_version: VERSION,
    cwd: process.cwd(),
    tools: ["Bash"],
    mcp_servers: [],
    model,
    permissionMode: option("--permission-mode") ?? "default",
    slash_commands: [],
    output_style: "default",
    skills: [],
    plugins: [],
  });
  if (replaysUser) {
    emit({ ...frame, uuid, parent_tool_use_id: null, isReplay: true });
  }

  if (/\buse the tools\b/i.test(text)) {
    const found = `toolu_${turns}_found`;
    toolUse(found, "Read", { file_path: "src/math.ts" });
    toolResult(found, "1\texport const sum = 1;");
    const missing = `toolu_${turns}_missing`;
    toolUse(missing, "Read", { file_path: "src/missing.ts" });
    toolResult(missing, "File does not exist.", { isError: true });
    done("One file was read and one was missing.");
    return;
  }
  if (/\bdelegate\b/i.test(text)) {
    const id = `toolu_${turns}_agent`;
    const child = `toolu_${turns}_child`;
    const description = "Read math.ts";
    const prompt = "Read src/math.ts and say what it exports.";
    const answer = "It exports sum.";
    const spent = (total_tokens) => ({ total_tokens, tool_uses: 1, duration_ms: 1 });
    const ids = { task_id: "scenariotask1", tool_use_id: id };
    toolUse(id, "Agent", { description, prompt, subagent_type: "general-purpose" });
    task("task_started", { ...ids, description, prompt, task_type: "local_agent" });
    emit({
      type: "user",
      message: { role: "user", content: [{ type: "text", text: prompt }] },
      parent_tool_use_id: id,
    });
    toolUse(child, "Read", { file_path: "src/math.ts" }, { parent: id });
    task("task_progress", {
      ...ids,
      description: "Reading math.ts",
      usage: spent(100),
      last_tool_name: "Read",
    });
    toolResult(child, "1\texport const sum = 1;", { parent: id });
    assistant({ type: "text", text: answer }, { parent: id });
    task("task_notification", {
      ...ids,
      status: "completed",
      output_file: "",
      summary: description,
      usage: spent(200),
    });
    toolResult(id, [{ type: "text", text: answer }]);
    done("The subagent finished.");
    return;
  }
  if (/\bpropose a plan\b/i.test(text)) {
    const id = `toolu_${turns}_plan`;
    const input = { plan: "# Plan\n\n1. Add a product function.\n2. Test it." };
    toolUse(id, "ExitPlanMode", input);
    const answer = await ask("ExitPlanMode", id, input);
    log({ event: "plan", behavior: answer.behavior, message: answer.message ?? null });
    toolResult(id, answer.message ?? "Approved", { isError: answer.behavior !== "allow" });
    done("The plan is ready.");
    return;
  }
  if (/\bask me\b/i.test(text)) {
    const id = `toolu_${turns}_question`;
    const input = {
      questions: [
        {
          question: "Which colour?",
          header: "Colour",
          options: [{ label: "Red", description: "Warm" }, { label: "Blue" }],
          multiSelect: false,
        },
        {
          question: "Which files?",
          options: [
            { label: "Source", description: "src" },
            { label: "Tests", description: "tests" },
          ],
          multiSelect: true,
        },
      ],
    };
    toolUse(id, "AskUserQuestion", input);
    const answer = await ask("AskUserQuestion", id, input);
    const answers = answer.updatedInput?.answers ?? null;
    log({ event: "answer", behavior: answer.behavior, updatedInput: answer.updatedInput ?? null });
    toolResult(id, `User has answered your questions: ${JSON.stringify(answers)}`);
    done(`You chose ${answers?.["Which colour?"]} and ${answers?.["Which files?"]}.`);
    return;
  }
  if (/\breport usage\b/i.test(text)) {
    const tokens = {
      input_tokens: 1000,
      cache_creation_input_tokens: 200,
      cache_read_input_tokens: 300,
      output_tokens: 70,
      service_tier: "standard",
    };
    rateLimit({ status: "allowed_warning", utilization: 0.42 });
    assistant({ type: "text", text: "Usage reported." }, { tokens });
    result({
      subtype: "success",
      result: "Usage reported.",
      usage: tokens,
      total_cost_usd: 0.01,
      modelUsage: {
        [model]: {
          inputTokens: 1000,
          outputTokens: 70,
          cacheReadInputTokens: 300,
          cacheCreationInputTokens: 200,
          webSearchRequests: 0,
          costUSD: 0.01,
          contextWindow: 200_000,
          maxOutputTokens: 32_000,
        },
      },
    });
    return;
  }
  if (/\bhit the limit\b/i.test(text)) {
    rateLimit({ status: "rejected", utilization: 1 });
    apiFailure(429, "rate_limit", "API Error: 429 The scenario limit is reached.");
    return;
  }
  if (/\bexpire\b/i.test(text)) {
    apiFailure(
      401,
      "authentication_failed",
      "Failed to authenticate. API Error: 401 Invalid authentication credentials",
    );
    return;
  }
  if (/\bfail\b/i.test(text)) {
    say("Failing.");
    result({
      subtype: "error_during_execution",
      is_error: true,
      stop_reason: null,
      errors: ["The scenario turn failed."],
    });
    return;
  }
  if (/\bcrash\b/i.test(text)) {
    say("Crashing.");
    process.stderr.write("The scenario Claude crashed.\n", () => process.exit(3));
    return new Promise(() => {});
  }
  if (/\bwait\b/i.test(text)) {
    say("Waiting.");
    await new Promise((resolve) => waiting.set("interrupt", resolve));
    result({ subtype: "error_during_execution", is_error: true, stop_reason: null, errors: [] });
    return;
  }
  if (/\brun\b/i.test(text)) {
    const id = `toolu_${NodeCrypto.randomUUID().replaceAll("-", "")}`;
    const input = { command: COMMAND, description: "Say approved" };
    toolUse(id, "Bash", input);
    const answer = await ask("Bash", id, input);
    log({ event: "decision", behavior: answer.behavior });
    const accepted = answer.behavior === "allow";
    toolResult(id, accepted ? "approved" : (answer.message ?? "Refused"), {
      isError: !accepted,
      extra: accepted ? { tool_use_result: { stdout: "approved", stderr: "" } } : {},
    });
    done(accepted ? "The command ran." : "The command did not run.");
    return;
  }
  done(`Hello. Turn ${turns} of this thread.`);
}

const answers = {
  initialize: () => ({
    commands: [],
    agents: [],
    output_style: "default",
    available_output_styles: ["default"],
    models: [{ value: model, displayName: "Scenario Claude", description: "Answers from a file" }],
    account: { tokenSource: "scenario", apiProvider: "firstParty" },
    pid: process.pid,
  }),
  // An account with limits, so that the limits a turn reports have somewhere to show.
  get_usage: () => ({
    rate_limits_available: true,
    rate_limits: { five_hour: { utilization: 7, resets_at: "2030-01-01T00:00:00Z" } },
  }),
  mcp_set_servers: () => ({ added: [], removed: [], errors: {} }),
  mcp_status: () => ({ mcpServers: [] }),
  interrupt: () => ({ still_queued: [] }),
};

let queue = Promise.resolve();
NodeReadline.createInterface({ input: process.stdin })
  .on("line", (line) => {
    if (line.trim() === "") return;
    const frame = JSON.parse(line);
    if (frame.type === "user") {
      queue = queue.then(() => turn(frame));
    } else if (frame.type === "control_response") {
      const { request_id: id, response } = frame.response;
      waiting.get(id)?.(response);
      waiting.delete(id);
    } else if (frame.type === "control_request") {
      const { subtype, mode } = frame.request;
      log({ event: "request", subtype, mode });
      write({
        type: "control_response",
        response: {
          subtype: "success",
          request_id: frame.request_id,
          response: answers[subtype]?.() ?? {},
        },
      });
      if (subtype === "interrupt") {
        waiting.get("interrupt")?.();
        waiting.delete("interrupt");
      }
    }
  })
  .on("close", () => {
    log({ event: "end" });
    process.exit(0);
  });

// Stands in for the Claude CLI in its stream-json mode. It answers from this file alone, and what a
// turn does follows from the words of the message: "run" asks for approval, "wait" stays open until
// it is stopped.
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

const assistant = (block) => {
  const uuid = NodeCrypto.randomUUID();
  const message = {
    model,
    id: `msg_${NodeCrypto.randomUUID()}`,
    type: "message",
    role: "assistant",
    content: [block],
    stop_reason: null,
    stop_sequence: null,
    usage: usage(),
  };
  const stream = (event) => emit({ type: "stream_event", event, parent_tool_use_id: null });
  if (partial) {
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
  emit({ type: "assistant", message, parent_tool_use_id: null, uuid });
  if (partial) {
    stream({ type: "content_block_stop", index: 0 });
    stream({
      type: "message_delta",
      delta: { stop_reason: block.type === "text" ? "end_turn" : "tool_use", stop_sequence: null },
      usage: usage(),
    });
    stream({ type: "message_stop" });
  }
  save("assistant", uuid, message);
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

const done = (text) => {
  say(text);
  result({ subtype: "success", result: text });
};

/** What ends the wait of the running turn, by the id of the request or `interrupt`. */
const waiting = new Map();

const ask = async (toolUseId, input) => {
  const requestId = NodeCrypto.randomUUID();
  const answer = new Promise((resolve) => waiting.set(requestId, resolve));
  write({
    type: "control_request",
    request_id: requestId,
    request: {
      subtype: "can_use_tool",
      tool_name: "Bash",
      display_name: "Bash",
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
  log({ event: "turn", session: sessionId, turn: turns });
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

  if (/\bwait\b/i.test(text)) {
    say("Waiting.");
    await new Promise((resolve) => waiting.set("interrupt", resolve));
    result({ subtype: "error_during_execution", is_error: true, stop_reason: null, errors: [] });
    return;
  }
  if (/\brun\b/i.test(text)) {
    const id = `toolu_${NodeCrypto.randomUUID().replaceAll("-", "")}`;
    const input = { command: COMMAND, description: "Say approved" };
    assistant({ type: "tool_use", id, name: "Bash", input });
    const answer = await ask(id, input);
    log({ event: "decision", behavior: answer.behavior });
    const accepted = answer.behavior === "allow";
    const message = {
      role: "user",
      content: [
        {
          tool_use_id: id,
          type: "tool_result",
          content: accepted ? "approved" : (answer.message ?? "Refused"),
          is_error: !accepted,
        },
      ],
    };
    const toolResult = NodeCrypto.randomUUID();
    emit({
      type: "user",
      message,
      parent_tool_use_id: null,
      uuid: toolResult,
      ...(accepted ? { tool_use_result: { stdout: "approved", stderr: "" } } : {}),
    });
    save("user", toolResult, message);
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
      const { subtype } = frame.request;
      log({ event: "request", subtype });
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

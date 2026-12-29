// Stands in for the Claude CLI in its stream-json mode. It answers from this file alone, and what a
// turn does follows from the words of the message, see `turnsByWord`. The frames follow the
// recordings in apps/server/src/orchestration-v2/testkit/fixtures.
//
// The server names messages and items after Claude's ids, across all threads. A flow with one thread
// that shows such ids puts the file `fixed-ids` beside the log: they then follow from the turn, and
// are the same on every backend.
import * as NodeCrypto from "node:crypto";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeReadline from "node:readline";

const COMMAND = "echo approved";

const [root, ...args] = process.argv.slice(2);
const updated = NodePath.join(root, "updated-to");
const VERSION = NodeFS.existsSync(updated) ? NodeFS.readFileSync(updated, "utf8") : "2.1.300";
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
if (args[0] === "update") {
  // `provider-update` in provider-update-flow.mjs says how it ends, once it has seen it run.
  NodeFS.writeFileSync(NodePath.join(root, "updating"), "");
  const verdict = NodePath.join(root, "update-ends");
  while (!NodeFS.existsSync(verdict)) await new Promise((resolve) => setTimeout(resolve, 50));
  if (NodeFS.readFileSync(verdict, "utf8") === "failed") {
    console.error("Error: No space left on device\nTry running claude doctor");
    process.exit(1);
  }
  NodeFS.writeFileSync(updated, "2.1.301");
  console.log("Successfully updated from 2.1.300 to version 2.1.301");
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

let permissionMode = option("--permission-mode") ?? "default";
let mcpServers = [];
/** The uuids of the messages that the running turn answers, which every frame of it names. */
let prompts = [];

const isPrompt = (entry) => entry.type === "user" && typeof entry.message.content === "string";
let turns = history.filter(isPrompt).length;
let last = history.at(-1)?.uuid ?? null;
const fixedIds = NodeFS.existsSync(NodePath.join(root, "fixed-ids"));
let parts = 0;

const write = (frame) => process.stdout.write(`${JSON.stringify(frame)}\n`);
const emit = (frame) => write({ uuid: NodeCrypto.randomUUID(), session_id: sessionId, ...frame });
const newId = (prefix) => `${prefix}_${NodeCrypto.randomUUID()}`;
const save = (type, uuid, fields) => {
  NodeFS.mkdirSync(project, { recursive: true });
  const entry = {
    parentUuid: last,
    isSidechain: false,
    userType: "external",
    cwd: process.cwd(),
    sessionId,
    version: VERSION,
    type,
    ...fields,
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

/** Sends one block of an answer, of a subagent when `parent` names the tool call that started it. */
const assistant = (block, { parent = null, tokens = usage(), of = model, extra = {} } = {}) => {
  const uuid = NodeCrypto.randomUUID();
  const message = {
    model: of,
    id: fixedIds ? `msg_scenario_${turns}_${(parts += 1)}` : newId("msg"),
    type: "message",
    role: "assistant",
    content: [block],
    stop_reason: null,
    stop_sequence: null,
    usage: tokens,
  };
  const about = {
    parent_tool_use_id: parent,
    ...(parent === null && prompts.length > 0 ? { user_message_uuids: prompts } : {}),
  };
  const stream = (event) => emit({ type: "stream_event", event, ...about });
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
  emit({ type: "assistant", message, ...about, uuid, ...extra });
  if (streamed) {
    stream({ type: "content_block_stop", index: 0 });
    stream({
      type: "message_delta",
      delta: { stop_reason: block.type === "text" ? "end_turn" : "tool_use", stop_sequence: null },
      usage: usage(),
    });
    stream({ type: "message_stop" });
  }
  if (parent === null) save("assistant", uuid, { message });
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
    ...(prompts.length > 0 ? { user_message_uuids: prompts } : {}),
    ...fields,
  });

const done = (text) => {
  say(text);
  result({ subtype: "success", result: text });
};

const callTool = (name, input, { parent, id = newId("toolu") } = {}) => {
  assistant({ type: "tool_use", id, name, input }, { parent });
  return id;
};

/** What a tool gave back, with `details` as the CLI's own record of it. */
const toolResult = (id, content, { details, parent = null, refused = false } = {}) => {
  const uuid = NodeCrypto.randomUUID();
  const message = {
    role: "user",
    content: [{ tool_use_id: id, type: "tool_result", content, is_error: refused }],
  };
  emit({
    type: "user",
    message,
    parent_tool_use_id: parent,
    uuid,
    ...(details === undefined ? {} : { tool_use_result: details }),
  });
  if (parent === null) save("user", uuid, { message });
};

const system = (subtype, fields) => emit({ type: "system", subtype, ...fields });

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

/** What ends a wait of the running turn: by the id of a request, `interrupt` or `steer`. */
const waiting = new Map();

const ask = async (toolName, toolUseId, input) => {
  const requestId = NodeCrypto.randomUUID();
  const answer = new Promise((resolve) => waiting.set(requestId, resolve));
  // The SDK hands a request on at once, before the frames that it still has in its queue.
  await new Promise((resolve) => setTimeout(resolve, 200));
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
  const decided = await answer;
  log({ event: "decision", behavior: decided.behavior });
  return decided;
};

/** Calls a tool that the user has to allow, and says how it went. */
const askToUse = async (name, input, output, details, [ran, refused]) => {
  const id = callTool(name, input);
  const answer = await ask(name, id, input);
  const accepted = answer.behavior === "allow";
  toolResult(id, accepted ? output : (answer.message ?? "Refused"), {
    refused: !accepted,
    ...(accepted ? { details } : {}),
  });
  done(accepted ? ran : refused);
};

/** Resolves once the flow puts the file `end-task` beside the log. */
const taskEnds = async () => {
  const file = NodePath.join(root, "end-task");
  while (!NodeFS.existsSync(file)) await new Promise((resolve) => setTimeout(resolve, 25));
  NodeFS.rmSync(file);
};

/** The background tasks, by id, each with what happens when the user stops it. */
const tasks = new Map();

const startTask = (toolUseId, type, description, fields = {}, onStop = () => {}) => {
  const id = newId("task");
  tasks.set(id, { frame: { task_id: id, task_type: type, description }, toolUseId, onStop });
  if (fields.is_backgrounded !== false) tellTasks();
  system("task_started", {
    task_id: id,
    tool_use_id: toolUseId,
    description,
    is_backgrounded: true,
    task_type: type,
    ...fields,
  });
  return id;
};

let announcedTasks = "[]";
// The workflow task is not part of the background roster; announcing it made both adapters emit
// a no-op provider-thread update whose persistence raced run teardown.
const tellTasks = () => {
  const next = JSON.stringify(
    [...tasks.values()]
      .filter(({ frame }) => frame.task_type !== "local_workflow")
      .map(({ frame }) => frame),
  );
  if (next === announcedTasks) return;
  announcedTasks = next;
  system("background_tasks_changed", { tasks: JSON.parse(next) });
};

const endTask = (id, status, summary, fields = {}) => {
  const task = tasks.get(id);
  tasks.delete(id);
  tellTasks();
  system("task_updated", {
    task_id: id,
    patch: { status: status === "stopped" ? "killed" : status, end_time: Date.now() },
  });
  system("task_notification", {
    task_id: id,
    tool_use_id: task.toolUseId,
    status,
    output_file: "",
    summary,
    ...fields,
  });
};

/** The turn that Claude starts by itself once a background task is over. */
const wake = (text) => {
  init();
  say(text);
  result({ subtype: "success", result: text, origin: { kind: "task-notification" } });
};

const words = (content) =>
  typeof content === "string"
    ? content
    : content.flatMap((block) => (block.type === "text" ? [block.text] : [])).join("\n");

const init = () =>
  system("init", {
    agents: [],
    apiKeySource: "none",
    claude_code_version: VERSION,
    cwd: process.cwd(),
    tools: ["Bash"],
    mcp_servers: mcpServers.map((name) => ({ name, status: "connected" })),
    model,
    permissionMode,
    slash_commands: [],
    output_style: "default",
    skills: [],
    plugins: [],
  });

const lifecycle = (uuid, state) => emit({ type: "command_lifecycle", command_uuid: uuid, state });

const QUESTIONS = [
  {
    question: "Which colour?",
    header: "Colour",
    options: [
      { label: "Red", description: "The warm one" },
      { label: "Blue", description: "The cool one" },
    ],
    multiSelect: false,
  },
  {
    question: "Which sizes?",
    header: "Sizes",
    options: [
      { label: "Small", description: "For one" },
      { label: "Large", description: "For many" },
    ],
    multiSelect: true,
  },
];

const AGENT_USAGE = { total_tokens: 40, tool_uses: 1, duration_ms: 5 };

/** What a turn does, by the first of these that its message holds. */
const turnsByWord = [
  [
    /^\/compact\b/,
    () => {
      system("status", { status: "compacting" });
      system("status", { status: null, compact_result: "success" });
      init();
      const uuid = NodeCrypto.randomUUID();
      const metadata = { trigger: "manual", pre_tokens: 27445, post_tokens: 1192 };
      emit({ type: "system", subtype: "compact_boundary", compact_metadata: metadata, uuid });
      save("system", uuid, { subtype: "compact_boundary", compactMetadata: metadata });
      const user = (content, fields) =>
        emit({
          type: "user",
          message: { role: "user", content },
          parent_tool_use_id: null,
          ...fields,
        });
      user("This session is being continued from a previous conversation.", {
        isReplay: false,
        isSynthetic: true,
      });
      user("<local-command-stdout>Compacted </local-command-stdout>", { isReplay: true });
      result({
        subtype: "success",
        result: "",
        num_turns: 0,
        stop_reason: null,
        local_command: "compact",
      });
    },
  ],
  [
    /\buse the tools\b/i,
    () => {
      const found = callTool("Read", { file_path: "src/math.ts" }, { id: `toolu_${turns}_found` });
      toolResult(found, "1\texport const sum = 1;");
      const missing = callTool(
        "Read",
        { file_path: "src/missing.ts" },
        { id: `toolu_${turns}_missing` },
      );
      toolResult(missing, "File does not exist.", { refused: true });
      done("One file was read and one was missing.");
    },
  ],
  [
    /\bdelegate this\b/i,
    () => {
      const description = "Read math.ts";
      const prompt = "Read src/math.ts and say what it exports.";
      const answer = "It exports sum.";
      const spent = (total_tokens) => ({ total_tokens, tool_uses: 1, duration_ms: 1 });
      const input = { description, prompt, subagent_type: "general-purpose" };
      const id = callTool("Agent", input, { id: `toolu_${turns}_agent` });
      const about = { task_id: "scenariotask1", tool_use_id: id };
      system("task_started", { ...about, description, prompt, task_type: "local_agent" });
      emit({
        type: "user",
        message: { role: "user", content: [{ type: "text", text: prompt }] },
        parent_tool_use_id: id,
      });
      const child = callTool(
        "Read",
        { file_path: "src/math.ts" },
        { parent: id, id: `toolu_${turns}_child` },
      );
      system("task_progress", {
        ...about,
        description: "Reading math.ts",
        usage: spent(100),
        last_tool_name: "Read",
      });
      toolResult(child, "1\texport const sum = 1;", { parent: id });
      assistant({ type: "text", text: answer }, { parent: id });
      system("task_notification", {
        ...about,
        status: "completed",
        output_file: "",
        summary: description,
        usage: spent(200),
      });
      toolResult(id, [{ type: "text", text: answer }]);
      done("The subagent finished.");
    },
  ],
  [
    /\bpropose a plan\b/i,
    async () => {
      const input = { plan: "# Plan\n\n1. Add a product function.\n2. Test it." };
      const id = callTool("ExitPlanMode", input, { id: `toolu_${turns}_plan` });
      const answer = await ask("ExitPlanMode", id, input);
      log({ event: "plan", behavior: answer.behavior, message: answer.message ?? null });
      toolResult(id, answer.message ?? "Approved", { refused: answer.behavior !== "allow" });
      done("The plan is ready.");
    },
  ],
  [
    /\bask me about files\b/i,
    async () => {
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
      const id = callTool("AskUserQuestion", input, { id: `toolu_${turns}_question` });
      const answer = await ask("AskUserQuestion", id, input);
      const given = answer.updatedInput?.answers ?? null;
      const updatedInput = answer.updatedInput ?? null;
      log({ event: "answer", behavior: answer.behavior, updatedInput });
      toolResult(id, `User has answered your questions: ${JSON.stringify(given)}`);
      done(`You chose ${given?.["Which colour?"]} and ${given?.["Which files?"]}.`);
    },
  ],
  [
    /\breport usage\b/i,
    () => {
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
    },
  ],
  [
    /\bhit the limit\b/i,
    () => {
      rateLimit({ status: "rejected", utilization: 1 });
      apiFailure(429, "rate_limit", "API Error: 429 The scenario limit is reached.");
    },
  ],
  [
    /\bexpire\b/i,
    () =>
      apiFailure(
        401,
        "authentication_failed",
        "Failed to authenticate. API Error: 401 Invalid authentication credentials",
      ),
  ],
  [
    /\bfail\b/i,
    () => {
      say("Failing.");
      result({
        subtype: "error_during_execution",
        is_error: true,
        stop_reason: null,
        errors: ["The scenario turn failed."],
      });
    },
  ],
  [
    /\bcrash\b/i,
    () => {
      say("Crashing.");
      process.stderr.write("The scenario Claude crashed.\n", () => process.exit(3));
      return new Promise(() => {});
    },
  ],
  [/\bimplement\b/i, () => done("The plan is carried out.")],
  [
    /\bplan\b/i,
    async () => {
      const input = { plan: "# Greeting\n\n1. Say hello\n2. Say goodbye" };
      const id = callTool("ExitPlanMode", input);
      const answer = await ask("ExitPlanMode", id, input);
      toolResult(id, answer.message ?? "Approved", { refused: answer.behavior !== "allow" });
      done("The plan waits for you.");
    },
  ],
  [
    /\bask\b/i,
    async () => {
      const input = { questions: QUESTIONS };
      const id = callTool("AskUserQuestion", input);
      const answer = await ask("AskUserQuestion", id, input);
      const given = Object.entries(answer.updatedInput?.answers ?? {})
        .map(([question, value]) => `"${question}"="${value}"`)
        .join(", ");
      toolResult(id, `User has answered your questions: ${given}.`, {
        details: { questions: QUESTIONS, answers: answer.updatedInput?.answers ?? {} },
      });
      done(`Your answers: ${given}.`);
    },
  ],
  // Takes the next message in the middle of the turn, at the end of a tool call as Claude does.
  [
    /\bwork\b/i,
    async () => {
      const steered = new Promise((resolve) => waiting.set("steer", resolve));
      const id = callTool("Bash", { command: "echo working", description: "Work" });
      const steer = await steered;
      toolResult(id, "working", { details: { stdout: "working", stderr: "" } });
      lifecycle(steer.uuid, "started");
      prompts = [...prompts, steer.uuid];
      if (replaysUser) emit({ ...steer, parent_tool_use_id: null, isReplay: true });
      const text = words(steer.message.content);
      save("attachment", steer.uuid, { attachment: { type: "queued_command", prompt: text } });
      done(`I heard: ${text}`);
      lifecycle(steer.uuid, "completed");
    },
  ],
  [
    /\bdelegate\b/i,
    () => {
      const input = { description: "Read the greeting", prompt: "Read hello.txt" };
      const id = callTool("Agent", input);
      const task = startTask(id, "local_agent", input.description, {
        is_backgrounded: false,
        subagent_type: "general-purpose",
        spawn_depth: 1,
        prompt: input.prompt,
      });
      emit({
        type: "user",
        message: { role: "user", content: [{ type: "text", text: input.prompt }] },
        parent_tool_use_id: id,
      });
      const read = callTool("Read", { file_path: "hello.txt" }, { parent: id });
      system("task_progress", {
        task_id: task,
        tool_use_id: id,
        description: "Reading hello.txt",
        usage: AGENT_USAGE,
        last_tool_name: "Read",
      });
      toolResult(read, "1\thello", { parent: id });
      assistant({ type: "text", text: "The file says hello." }, { parent: id });
      tasks.delete(task);
      system("task_notification", {
        task_id: task,
        tool_use_id: id,
        status: "completed",
        output_file: "",
        summary: input.description,
        usage: AGENT_USAGE,
      });
      const content = [{ type: "text", text: "The file says hello." }];
      toolResult(id, content, {
        details: {
          status: "completed",
          prompt: input.prompt,
          agentId: task,
          agentType: "general-purpose",
          content,
          totalDurationMs: 5,
          totalTokens: 40,
          totalToolUseCount: 1,
          usage: usage(),
        },
      });
      done("My agent read hello.");
    },
  ],
  [
    /\bbackground\b/i,
    () => {
      const description = "Background sleep";
      const input = { command: "sleep 8 && echo done", description, run_in_background: true };
      const id = callTool("Bash", input);
      const task = startTask(id, "local_bash", description);
      toolResult(id, `Command running in background with ID: ${task}.`, {
        details: { stdout: "", stderr: "", interrupted: false, backgroundTaskId: task },
      });
      done("The task is started.");
      taskEnds().then(() => {
        endTask(task, "completed", `Background command "${description}" completed (exit code 0)`);
        queue = queue.then(() => wake("The task is over."));
      });
    },
  ],
  [
    /\bworkflow\b/i,
    () => {
      const transcriptDir = NodePath.join(root, "workflow");
      NodeFS.mkdirSync(transcriptDir, { recursive: true });
      const member = {
        type: "assistant",
        uuid: "workflow-line-1",
        message: {
          role: "assistant",
          stop_reason: "end_turn",
          id: "msg_member",
          content: [{ type: "text", text: "The first member is done." }],
        },
      };
      NodeFS.writeFileSync(
        NodePath.join(transcriptDir, "agent-a1.jsonl"),
        `${JSON.stringify(member)}\n`,
      );
      const id = callTool("Workflow", { script: "alpha.js" });
      const description = "Run the alpha workflow";
      const task = startTask(id, "local_workflow", description, { workflow_name: "alpha" }, () => {
        // Claude tells of the members it stopped as failed.
        progress("error");
        endTask(task, "stopped", description);
        queue = queue.then(() => wake("The workflow is stopped."));
      });
      toolResult(id, [{ type: "text", text: "Workflow launched." }], {
        details: { taskType: "local_workflow", runId: "wf_alpha", transcriptDir },
      });
      const agent = (index, state, fields) => ({
        type: "workflow_agent",
        index,
        label: `alpha:${index}`,
        agentId: `a${index}`,
        state,
        phaseIndex: 1,
        phaseTitle: "Alpha",
        promptPreview: `Do part ${index}`,
        ...fields,
      });
      const progress = (second) =>
        system("task_progress", {
          task_id: task,
          tool_use_id: id,
          description: "Alpha: alpha:2",
          usage: AGENT_USAGE,
          workflow_progress: [
            { type: "workflow_phase", index: 1, title: "Alpha" },
            agent(1, "done", { resultPreview: "The first member is done." }),
            agent(2, second),
          ],
        });
      progress("progress");
      done("The workflow runs.");
    },
  ],
  [
    /\blook up\b/i,
    () => {
      const found = { title: "Greetings" };
      return askToUse(
        "mcp__library__search",
        { query: "hello" },
        JSON.stringify(found),
        { content: JSON.stringify(found), structuredContent: found },
        ["The library knows it.", "The library was not asked."],
      );
    },
  ],
  // The words of fake-codex.mjs: the limit resets after 12 seconds, or after an hour.
  [
    /\blimit\b/i,
    (text) => {
      const seconds = /\bfor an hour\b/i.test(text) ? 3600 : 12;
      const info = {
        status: "rejected",
        rateLimitType: "five_hour",
        resetsAt: Math.floor(Date.now() / 1000) + seconds,
        overageStatus: "rejected",
        overageDisabledReason: "org_level_disabled",
        isUsingOverage: false,
      };
      emit({ type: "rate_limit_event", rate_limit_info: info });
      const message = "You've hit your session limit";
      const uuid = NodeCrypto.randomUUID();
      const answer = {
        model: "<synthetic>",
        id: newId("msg"),
        type: "message",
        role: "assistant",
        content: [{ type: "text", text: message }],
        stop_reason: "stop_sequence",
        stop_sequence: "",
        usage: { ...usage(), input_tokens: 0, output_tokens: 0 },
      };
      emit({
        type: "assistant",
        message: answer,
        parent_tool_use_id: null,
        uuid,
        error: "rate_limit",
        is_api_error_message: true,
        api_error_status: 429,
        api_error_type: "rate_limit_error",
        api_error_params: { rate_limit_info: info },
        user_message_uuids: prompts,
      });
      save("assistant", uuid, { message: answer, isApiErrorMessage: true });
      result({
        subtype: "success",
        is_error: true,
        result: message,
        stop_reason: "stop_sequence",
        terminal_reason: "api_error",
        api_error_status: 429,
        api_error_type: "rate_limit_error",
      });
    },
  ],
  [
    /\bwait\b/i,
    async () => {
      const interrupted = new Promise((resolve) => waiting.set("interrupt", resolve));
      say("Waiting.");
      await interrupted;
      result({ subtype: "error_during_execution", is_error: true, stop_reason: null, errors: [] });
    },
  ],
  [
    /\brun\b/i,
    () =>
      askToUse(
        "Bash",
        { command: COMMAND, description: "Say approved" },
        "approved",
        { stdout: "approved", stderr: "" },
        ["The command ran.", "The command did not run."],
      ),
  ],
  [/^/, () => done(`Hello. Turn ${turns} of this thread.`)],
];

async function turn(frame) {
  const text = words(frame.message.content);
  const uuid = frame.uuid ?? NodeCrypto.randomUUID();
  turns += 1;
  parts = 0;
  prompts = [uuid];
  log({ event: "turn", session: sessionId, turn: turns, mode: permissionMode, prompt: text });
  save("user", uuid, { message: { role: "user", content: text } });
  lifecycle(uuid, "started");
  init();
  if (replaysUser) {
    emit({ ...frame, uuid, parent_tool_use_id: null, isReplay: true });
  }
  const [, act] = turnsByWord.find(([word]) => word.test(text));
  await act(text);
  lifecycle(uuid, "completed");
  prompts = [];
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
  mcp_set_servers: ({ servers }) => {
    mcpServers = Object.keys(servers ?? {});
    log({ event: "mcp servers", names: mcpServers });
    return { added: mcpServers, removed: [], errors: {} };
  },
  set_permission_mode: ({ mode }) => {
    permissionMode = mode;
    return { mode };
  },
  mcp_status: () => ({ mcpServers: [] }),
  interrupt: () => ({ still_queued: [] }),
};

let queue = Promise.resolve();
NodeReadline.createInterface({ input: process.stdin })
  .on("line", (line) => {
    if (line.trim() === "") return;
    const frame = JSON.parse(line);
    if (frame.type === "user") {
      if (frame.uuid !== undefined) lifecycle(frame.uuid, "queued");
      const steer = waiting.get("steer");
      if (steer !== undefined && frame.priority === "next") {
        waiting.delete("steer");
        steer(frame);
        return;
      }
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
          response: answers[subtype]?.(frame.request) ?? {},
        },
      });
      if (subtype === "interrupt") {
        waiting.get("interrupt")?.();
        waiting.delete("interrupt");
      }
      if (subtype === "stop_task") tasks.get(frame.request.task_id)?.onStop();
    }
  })
  .on("close", () => {
    log({ event: "end" });
    process.exit(0);
  });

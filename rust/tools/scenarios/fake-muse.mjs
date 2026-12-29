// Stands in for `muse serve`. It answers from this file alone, in the shapes of the transcripts
// recorded for the replay tests and of the SDK's protocol types, and what a turn does follows from
// the words of the message: "run" asks for approval, "ask" puts a question, "fail" fails, "crash"
// ends the process, "wait" stays open until it is stopped.
import * as NodeCrypto from "node:crypto";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeReadline from "node:readline";

const COMMAND = "echo approved";
const MODEL = "scenario-muse";
const OBSERVED = Date.parse("2030-01-01T00:00:00.000Z");
const HOUR = 3_600_000;

const [kind, root, ...args] = process.argv.slice(2);
const logged = (entry) =>
  NodeFS.appendFileSync(
    NodePath.join(root, "agent.ndjson"),
    `${JSON.stringify({ pid: process.pid, ...entry })}\n`,
  );

if (args.includes("--version")) {
  console.log("muse 1.4.3-R5018.1");
  process.exit(0);
}

// The scenario gives the agent a home of its own; anything else would be the user's.
const home = process.env.HOME ?? "";
const expected = NodePath.join(NodePath.dirname(NodePath.resolve(root)), "user");
if (args[0] !== "serve" || home === "" || NodePath.resolve(home) !== expected) {
  logged({ args, refused: true });
  console.error(`The scenario ${kind} does not serve this: ${args.join(" ")}`);
  process.exit(1);
}
/** A status check, which only lists models. */
const readOnly = args.includes("--disable-shell");

const sessions = NodePath.join(root, "sessions");
NodeFS.mkdirSync(sessions, { recursive: true });
const file = (id) => NodePath.join(sessions, `${id}.json`);
let session = null;
const keep = () => NodeFS.writeFileSync(file(session.id), JSON.stringify(session));

const write = (message) =>
  process.stdout.write(`${JSON.stringify({ jsonrpc: "2.0", ...message })}\n`);
let events = 0;
const notify = (method, params) =>
  write({
    method,
    params: { sessionId: session.id, viewCursor: `v:${session.id}:${++events}`, ...params },
    emittedAtMs: Date.now(),
  });

const described = () => ({
  sessionId: session.id,
  path: file(session.id),
  status: "idle",
  activeTurnId: null,
  createdAt: session.createdAt,
  updatedAt: session.createdAt,
  workspaceRoot: process.cwd(),
  providerId: "meta",
  modelId: session.modelId,
  turnCount: session.turns,
  forkedFrom: null,
  approvalMode: { mode: session.approvalMode, source: "startup", lastCommandId: null },
  createdByClient: { name: "t3_code", version: "1" },
  kind: "root",
});

let turn = null;
const approvals = new Map();
const questions = new Map();
let asked = 0;

const item = (event, fields) =>
  notify(`item/${event}`, {
    item: { turnId: turn.id, recordedAt: new Date().toISOString(), ...fields },
  });
const say = (text) => {
  const itemId = NodeCrypto.randomUUID();
  item("started", { itemId, kind: "agentMessage", revision: 1, status: "inProgress", text: "" });
  notify("item/delta", { itemId, field: "text", delta: text });
  return () =>
    item("completed", { itemId, kind: "agentMessage", revision: 2, status: "completed", text });
};
const end = (fields) => {
  const { id } = turn;
  turn = null;
  notify("session/statusChanged", { status: "idle" });
  notify("turn/completed", { turnId: id, durationMs: 1, ...fields });
};
const answer = (text) => {
  say(`${text} Turn ${session.turns} of this session.`)();
  const usage = {
    inputTokens: 1787 + session.turns,
    outputTokens: 21,
    cachedTokens: 100,
    cacheWriteTokens: 0,
    cacheReadTokens: 100,
    reasoningTokens: 5,
  };
  const promptTokens = usage.inputTokens;
  const usedTokens = promptTokens + usage.outputTokens;
  notify("session/tokenUsage", {
    turnId: turn.id,
    modelId: session.modelId,
    usage,
    promptTokens,
    totalTokens: usedTokens,
  });
  notify("session/contextUsage", { windowTokens: 1_007_997, usedTokens, pressure: "normal" });
  // The account's, so it names no session.
  write({
    method: "usage/changed",
    params: {
      observedAtMs: OBSERVED + session.turns,
      tier: "Scenario",
      window: {
        usedPercent: session.turns,
        windowDurationMins: 300,
        resetsAtMs: OBSERVED + 5 * HOUR,
      },
      weekly: { usedPercent: 2, resetsAtMs: OBSERVED + 168 * HOUR },
    },
  });
  end({ terminal: "completed" });
};

const runCommand = (itemId, callId, args) => {
  const call = { itemId, kind: "toolCall", tool: "bash", callId, args };
  item("started", { ...call, revision: 1, status: "inProgress" });
  const visibleOutput = JSON.stringify({
    command: COMMAND,
    exit_code: 0,
    terminal_status: "completed",
    output: "approved\n",
    truncated: false,
  });
  item("completed", { ...call, revision: 2, status: "completed", visibleOutput });
  answer("The command ran.");
};

/** Once the workspace allows the command, no session asks again. */
const rule = NodePath.join(root, "allowed");
const askToRun = () => {
  const approvalId = NodeCrypto.randomUUID();
  const callId = `call_${NodeCrypto.randomUUID()}`;
  const rawArgs = JSON.stringify({ command: COMMAND, description: "Print a word" });
  if (NodeFS.existsSync(rule)) return runCommand(approvalId, callId, rawArgs);
  const requirementId = { approvalId, sourceIndex: 0 };
  const params = {
    approvalId,
    turnId: turn.id,
    taskId: approvalId,
    itemId: approvalId,
    toolCallId: callId,
    toolName: "bash",
    rawArgs,
    subject: {
      kind: "shell",
      command: COMMAND,
      workspaceRoot: process.cwd(),
      stages: [
        {
          requirementId,
          position: 1,
          totalStages: 1,
          argv: COMMAND.split(" "),
          argvComplete: true,
          resolution: { kind: "unresolved" },
        },
      ],
    },
    currentRequirementId: requirementId,
    availableChoices: [
      { choiceId: "allow_once", label: "Allow once", decision: "approved", scope: "once" },
      {
        choiceId: "allow_local_prefix",
        label: "Always allow in this workspace: echo ...",
        decision: "approvedPolicyAmendment",
        scope: "localPersistent",
        rulePreview: "Always allow in this workspace: echo ...",
      },
      {
        choiceId: "abort",
        label: "Reject",
        decision: "abort",
        scope: "once",
        acceptsFeedback: true,
      },
    ],
    protectedWrite: false,
    judgeEscalated: false,
  };
  notify("session/statusChanged", { status: "running", attention: ["approvalPending"] });
  write({
    id: ++asked,
    method: "approval/request",
    params: { sessionId: session.id, viewCursor: `v:${session.id}:${events}`, ...params },
  });
  notify("approval/requested", params);
  approvals.set(approvalId, (choiceId, commandId) => {
    logged({ decision: choiceId, session: session.id });
    const lasting = choiceId === "allow_local_prefix";
    const allowed = lasting || choiceId === "allow_once";
    if (lasting) NodeFS.writeFileSync(rule, "");
    notify("session/statusChanged", { status: "running" });
    notify("approval/resolved", {
      approvalId,
      itemId: approvalId,
      turnId: turn.id,
      decision: lasting ? "approvedPolicyAmendment" : allowed ? "approved" : "abort",
      policyResult: allowed ? "allow" : "deny",
      resolvedBy: "user",
      decidedByCommandId: commandId,
      decidedAt: new Date().toISOString(),
    });
    if (!allowed) return answer("The command was refused.");
    runCommand(approvalId, callId, rawArgs);
  });
};

const askQuestion = () => {
  const userInputId = NodeCrypto.randomUUID();
  const params = {
    userInputId,
    turnId: turn.id,
    itemId: userInputId,
    toolCallId: `call_${NodeCrypto.randomUUID()}`,
    toolName: "ask_user",
    questions: [
      {
        id: "color",
        header: "Color",
        question: "Which color do you prefer?",
        options: [{ label: "Red" }, { label: "Blue" }],
        selection: { mode: "single" },
      },
    ],
  };
  write({
    id: ++asked,
    method: "userInput/request",
    params: { sessionId: session.id, viewCursor: `v:${session.id}:${events}`, ...params },
  });
  notify("userInput/requested", params);
  questions.set(userInputId, (answers, commandId) => {
    logged({ answers, session: session.id });
    notify("userInput/settled", {
      userInputId,
      answers,
      clarification: null,
      decidedAt: new Date().toISOString(),
      decidedByCommandId: commandId,
      outcome: "answered",
      reason: null,
    });
    answer(`You chose ${answers[0]?.selectedLabel}.`);
  });
};

const accepted = ({ commandId }, fields) => ({ commandId, status: "accepted", ...fields });
const settle = (waiting, id, ...given) => {
  const settled = waiting.get(id);
  if (settled === undefined) throw new Error(`Nothing waits for ${id}`);
  waiting.delete(id);
  return () => settled(...given);
};

/** Each returns the result, and what happens after it was sent. */
const requests = {
  initialize: () => [
    {
      serverInfo: { name: "muse", version: "1.4.3" },
      userAgent: "muse-build/1.4.3 (scenario)",
      museHome: NodePath.join(home, ".local", "share", "muse"),
      platformFamily: NodePath.sep === "\\" ? "windows" : "unix",
      platformOs: NodePath.sep === "\\" ? "windows" : "linux",
      schema: {
        version: 1,
        fingerprint: "sha256:4cb671082574037fc1070a136db7c0c8dc24e65e78cf3d209a10944ff9f9845f",
      },
      grantedCapabilities: readOnly ? [] : ["sessionMcp"],
      experimentalApi: false,
      sessionDurability: "durable",
    },
  ],
  "model/list": () => [
    {
      providerId: "meta",
      profileId: null,
      source: "catalog",
      models: [
        {
          modelId: MODEL,
          displayLabel: "Scenario Muse",
          providerId: "meta",
          isDefault: true,
          variants: ["low", "high"],
          defaultReasoningEffort: "high",
        },
      ],
    },
  ],
  "session/start": (params) => {
    session = {
      id: params.sessionId,
      modelId: params.modelId ?? MODEL,
      approvalMode: params.approvalMode,
      createdAt: new Date().toISOString(),
      turns: 0,
    };
    keep();
    notify("session/started", { session: described() });
    return [{ session: described(), viewCursor: `v:${session.id}:1` }];
  },
  "session/resume": ({ sessionId }) => {
    session = JSON.parse(NodeFS.readFileSync(file(sessionId), "utf8"));
    const history = { items: null, mode: "none", noneReason: "excluded", snapshot: null };
    const viewCursor = `v:${session.id}:1`;
    return [{ session: described(), history, pendingRequests: [], viewCursor }];
  },
  "session/setApprovalMode": (params) => {
    session.approvalMode = params.mode;
    const effectiveMode = {
      mode: params.mode,
      source: "approvalReconfigure",
      lastCommandId: params.commandId,
    };
    return [accepted(params, { applyOutcome: "completed", effectiveMode })];
  },
  "session/setModel": (params) => {
    session.modelId = params.model.modelId;
    keep();
    return [accepted(params)];
  },
  "turn/start": (params) => {
    turn = { id: params.commandId };
    session.turns += 1;
    keep();
    const result = accepted(params, {
      turnId: turn.id,
      startedNewTurn: true,
      disposition: "started",
    });
    // The instructions Ortres puts before the message hold these words too.
    const text = params.displayText ?? params.input.at(-1).text;
    return [
      result,
      () => {
        notify("session/statusChanged", { status: "running" });
        notify("turn/started", { turnId: turn.id, commandId: turn.id });
        item("completed", {
          itemId: NodeCrypto.randomUUID(),
          kind: "userMessage",
          revision: 1,
          status: "completed",
          text: params.input.map((part) => part.text ?? "").join("\n"),
          displayText: text,
          commandId: turn.id,
        });
        if (/\brun\b/i.test(text)) askToRun();
        else if (/\bask\b/i.test(text)) askQuestion();
        else if (/\bfail\b/i.test(text)) {
          const message = "The scenario model is overloaded.";
          end({ terminal: "failed", error: { kind: "modelError", message, retryable: false } });
        } else if (/\bcrash\b/i.test(text)) process.exit(1);
        else if (/\bwait\b/i.test(text)) say("Waiting.");
        else answer("Hello.");
      },
    ];
  },
  "turn/interrupt": (params) => [
    accepted(params, { turnId: params.turnId }),
    () => {
      if (turn?.id === params.turnId)
        end({ terminal: "cancelled", reason: "cancelled during model step" });
    },
  ],
  "approval/decide": (params) => [
    accepted(params, { approvalId: params.approvalId, terminal: true }),
    settle(approvals, params.approvalId, params.choiceId, params.commandId),
  ],
  "userInput/answer": (params) => [
    accepted(params, { userInputId: params.userInputId }),
    settle(questions, params.userInputId, params.answers, params.commandId),
  ],
};

if (!readOnly) logged({ args });
const lines = NodeReadline.createInterface({ input: process.stdin });
lines.on("line", (line) => {
  const { id, method, params } = JSON.parse(line);
  if (method === undefined || id === undefined) return;
  if (!readOnly) logged({ method, session: params?.sessionId, modelId: params?.modelId });
  try {
    if (!Object.hasOwn(requests, method)) {
      logged({ unknown: method });
      throw new Error(`Unknown method: ${method}`);
    }
    const [result, next] = requests[method](params);
    write({ id, result });
    next?.();
  } catch (error) {
    const data = { kind: "internal", retryable: false };
    write({ id, error: { code: -32_603, message: error.message, data } });
  }
});
lines.on("close", () => process.exit(0));

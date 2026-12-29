// Stands in for `@cursor/sdk`. The server and its Cursor worker load this file first
// (`NODE_OPTIONS`), and it answers their `require` of the SDK. The updates have the shapes of the
// transcripts recorded for the replay tests. What a turn does follows from the words of the
// message: "run" runs a command, "wait" stays open until it is stopped, "fail" ends in an error and
// "crash" ends the worker. Cursor's SDK asks for no approval and puts no question.
const NodeCrypto = require("node:crypto");
const NodeFS = require("node:fs");
const NodeModule = require("node:module");
const NodePath = require("node:path");

const root = process.env.SCENARIO_CURSOR_ROOT;
const COMMAND = "echo approved";
const MAX_TOKENS = 200_000;

const fileOf = (agentId) => NodePath.join(root, `${agentId}.json`);
const load = (agentId) => JSON.parse(NodeFS.readFileSync(fileOf(agentId), "utf8"));
const save = (agent) => NodeFS.writeFileSync(fileOf(agent.agentId), JSON.stringify(agent));
const logged = (entry) =>
  NodeFS.appendFileSync(
    NodePath.join(root, "agent.ndjson"),
    `${JSON.stringify({ pid: process.pid, ...entry })}\n`,
  );

/** The user's words without what Ortres puts around them, whose instructions hold the words too. */
const wordsOf = (message) => {
  const whole = typeof message === "string" ? message : message.text;
  const latest = whole
    .split(/which may continue or change that request:\n\n|\n\nUser message:\n/)
    .at(-1);
  return /<user_request>([\s\S]*)<\/user_request>/.exec(latest)?.[1] ?? latest;
};

function startRun(agentId, message, { model, onDelta }) {
  const state = load(agentId);
  const run = {
    runId: `run-${NodeCrypto.randomUUID()}`,
    agentId,
    turnNumber: state.runs.length + 1,
    status: "running",
    startCheckpointRef: { blobId: state.head },
    latestCheckpointRef: { blobId: state.head },
  };
  state.runs.push(run);
  save(state);
  logged({ call: "send", session: agentId, modelId: model?.id });

  let end;
  const done = new Promise((resolve) => (end = resolve));
  const emit = (update) => onDelta?.({ update });
  const finish = async (status, result, error) => {
    const usage = {
      inputTokens: 1887 + run.turnNumber,
      outputTokens: 21,
      cacheReadTokens: 100,
      cacheWriteTokens: 0,
    };
    if (status === "finished") await emit({ type: "turn-ended", usage });
    const after = load(agentId);
    const ended = after.runs.find(({ runId }) => runId === run.runId);
    ended.status = status;
    // The SDK saves the conversation only at the end of a turn.
    if (status === "finished") {
      after.head = NodeCrypto.createHash("sha256").update(run.runId).digest("hex");
      ended.latestCheckpointRef = { blobId: after.head };
    }
    save(after);
    end({
      id: run.runId,
      requestId: NodeCrypto.randomUUID(),
      status,
      ...(result === undefined ? {} : { result }),
      ...(error === undefined ? {} : { error }),
      model,
      durationMs: 5,
      ...(status === "finished" ? { usage: { ...usage, totalTokens: 2008 + run.turnNumber } } : {}),
    });
  };
  const text = wordsOf(message);
  void (async () => {
    // The caller has the run before its first update.
    await new Promise((resolve) => setImmediate(resolve));
    await emit({ type: "thinking-delta", text: "Reading the message." });
    await emit({ type: "thinking-completed", thinkingDurationMs: 2 });
    if (/\bwait\b/i.test(text)) {
      await emit({ type: "text-delta", text: "Waiting." });
      return;
    }
    if (/\bcrash\b/i.test(text)) process.exit(1);
    if (/\bfail\b/i.test(text)) {
      await finish("error", undefined, { message: "Connection failed repeatedly" });
      return;
    }
    if (/\brun\b/i.test(text)) {
      const call = { callId: `tool_${NodeCrypto.randomUUID()}`, modelCallId: run.runId };
      const toolCall = { type: "shell", args: { command: COMMAND } };
      await emit({ type: "tool-call-started", ...call, toolCall });
      // A command takes a moment; the server stores two states as one when they come at once.
      await new Promise((resolve) => setTimeout(resolve, 200));
      const value = { exitCode: 0, signal: "", stdout: "approved\n", stderr: "", executionTime: 1 };
      const result = { status: "success", value };
      await emit({ type: "tool-call-completed", ...call, toolCall: { ...toolCall, result } });
    }
    const answer = `Hello. Turn ${run.turnNumber} of this session.`;
    await emit({ type: "text-delta", text: answer });
    await emit({ type: "step-completed", stepId: 1, stepDurationMs: 3 });
    await finish("finished", answer);
  })();
  return {
    id: run.runId,
    agentId,
    wait: () => done,
    steer: async () => "revert_to_followup",
    async cancel() {
      logged({ call: "cancel", session: agentId });
      await finish("cancelled");
    },
  };
}

function open(call, agentId, { apiKey, model }) {
  if (!apiKey) throw new Error("The SDK was opened without an API key");
  load(agentId);
  logged({ call, session: agentId, modelId: model?.id });
  return {
    agentId,
    send: async (message, options) => startRun(agentId, message, { model, ...options }),
    close: () => logged({ call: "close", session: agentId }),
  };
}

const unknown = (name) => () => {
  logged({ unknown: name });
  throw new Error(`The scenario's Cursor SDK has no ${name}`);
};

const resume = async (agentId, options) => open("resume", agentId, options);
const page = (agentId) => ({ items: load(agentId).runs });

class CursorSdkError extends Error {}

const sdk = {
  Agent: {
    create: async (options) => {
      const agentId = `agent-${NodeCrypto.randomUUID()}`;
      save({ agentId, runs: [], head: "00" });
      return open("create", agentId, options);
    },
    resume,
    listRuns: unknown("Agent.listRuns"),
    cancelRun: unknown("Agent.cancelRun"),
    messages: { list: async () => [] },
  },
  createAgentPlatform: async () => ({
    prewarmLocalWorkspace: async () => async () => {},
    resumeAgent: resume,
    listRuns: async (agentId) => page(agentId),
    cancelRun: unknown("platform.cancelRun"),
    getAgentMessages: async () => [],
    store: {
      getRun: async (agentId, runId) => load(agentId).runs.find((run) => run.runId === runId),
      listRuns: async (agentId) => page(agentId),
    },
    checkpointStore: {
      loadLatest: async (agentId) => ({
        tokenDetails: { usedTokens: 1908 + load(agentId).runs.length, maxTokens: MAX_TOKENS },
      }),
      getBlobStore: unknown("checkpointStore.getBlobStore"),
      saveCheckpoint: unknown("checkpointStore.saveCheckpoint"),
    },
  }),
  Cursor: { configure() {}, auth: { login: unknown("Cursor.auth.login") } },
  CursorSdkError,
  AuthenticationError: class AuthenticationError extends CursorSdkError {},
  ConfigurationError: class ConfigurationError extends CursorSdkError {},
};

const sqlite = {
  SqliteLocalAgentStore: {
    open: async () => ({
      agents: {},
      runs: {},
      checkpoints: {},
      runEvents: {},
      dispose: async () => {},
    }),
  },
};

const replaced = new Map([
  ["@cursor/sdk", sdk],
  ["@cursor/sdk/sqlite", sqlite],
]);
const loadModule = NodeModule._load;
NodeModule._load = function (request, ...rest) {
  return replaced.get(request) ?? loadModule.call(this, request, ...rest);
};

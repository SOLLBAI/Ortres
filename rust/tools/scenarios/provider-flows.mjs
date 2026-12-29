import * as NodeFS from "node:fs";
import * as NodeHttp from "node:http";
import * as NodePath from "node:path";

import { dispatch } from "./codex-flow.mjs";
import {
  createProject,
  getProjection,
  launchThread,
  makeIds,
  summarizeProjection,
  waitForPendingRequest,
  waitForThread,
} from "./flows.mjs";
import { makeGitRepository, sleep, TERMINAL_RUN_STATUSES } from "./harness.mjs";

const ENDPOINT_VARIABLES =
  /^(KIRO|GROK|XAI|OPENCODE|FX|PI|OMP|AI_GATEWAY|CURSOR|AGY|ANTIGRAVITY|GEMINI|GOOGLE)_/i;

function writeProgram(folder, name, script, args) {
  NodeFS.mkdirSync(folder, { recursive: true });
  const quoted = [script, ...args].map((arg) => `"${arg}"`).join(" ");
  if (NodePath.sep === "\\") {
    const program = NodePath.join(folder, `${name}.cmd`);
    NodeFS.writeFileSync(program, `@"${process.execPath}" ${quoted} %*\r\n`);
    return program;
  }
  const program = NodePath.join(folder, name);
  NodeFS.writeFileSync(program, `#!/bin/sh\nexec "${process.execPath}" ${quoted} "$@"\n`);
  NodeFS.chmodSync(program, 0o755);
  return program;
}

/**
 * Keeps the machine's own agent out: the user's home is an empty folder, no variable of the agent
 * is passed on, and the scenario program is the first of its name on PATH.
 */
export function isolate(tmp, repoRoot, { program: name, script, kind, variables }) {
  const root = NodePath.join(tmp, "agent");
  const userHome = NodePath.join(tmp, "user");
  // Without it PowerShell keeps its cache in the working directory.
  NodeFS.mkdirSync(NodePath.join(userHome, "AppData", "Local"), { recursive: true });
  const program = writeProgram(
    NodePath.join(root, "bin"),
    name,
    NodePath.join(repoRoot, "rust/tools/scenarios", script),
    [kind, root],
  );
  const pathKey = Object.keys(process.env).find((key) => key.toUpperCase() === "PATH") ?? "PATH";
  const inherited = Object.keys(process.env).filter((key) => ENDPOINT_VARIABLES.test(key));
  const file = NodePath.join(root, "agent.ndjson");
  return {
    program,
    env: {
      ...Object.fromEntries(inherited.map((key) => [key, ""])),
      HOME: userHome,
      USERPROFILE: userHome,
      [pathKey]: `${NodePath.dirname(program)}${NodePath.delimiter}${process.env[pathKey] ?? ""}`,
      ...variables?.(root, repoRoot),
    },
    log: () =>
      NodeFS.readFileSync(file, "utf8")
        .trim()
        .split("\n")
        .map((line) => JSON.parse(line)),
  };
}

/** Cursor's public API, as far as a status check reads it. */
async function serveCursorApi() {
  const answers = {
    "/v1/me": { apiKeyName: "scenario", createdAt: "2026-01-01T00:00:00.000Z" },
    "/v1/models": { items: [{ id: "scenario-cursor", displayName: "Scenario Cursor" }] },
  };
  const server = NodeHttp.createServer(({ url, headers }, response) => {
    const allowed = headers.authorization === "Bearer scenario-key";
    const answer = allowed ? answers[url] : { error: { message: "Wrong key" } };
    response.writeHead(allowed ? (answer === undefined ? 404 : 200) : 401, {
      "content-type": "application/json",
    });
    response.end(JSON.stringify(answer ?? {}));
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  return {
    env: { CURSOR_BACKEND_URL: `http://127.0.0.1:${server.address().port}` },
    close: () => {
      server.closeAllConnections();
      server.close();
    },
  };
}

/**
 * The same conversation with every agent: a message, a command that is approved, one that is
 * refused, a question where the agent has one, a stop, and a message after a restart. An agent
 * without `decisions` asks for no approval, so its commands run at once.
 */
function turnsFlow({
  name,
  driver,
  model,
  agent,
  question,
  decisions,
  turnCalls,
  instance = ({ program }) => ({ config: { binaryPath: program } }),
  serve,
}) {
  const instanceId = `scenario-${name}`;
  const MODEL = { instanceId, model };
  return {
    name,
    threads: true,
    async run({ startPeer, repoRoot }, record) {
      const ids = makeIds();
      let fake;
      const api = await serve?.();
      const start = (tmp) =>
        startPeer({
          tmp,
          prepare(folder) {
            fake ??= isolate(folder, repoRoot, agent);
            return {
              env: { ...fake.env, ...api?.env },
              settings: {
                projectSettingsFolded: true,
                defaultModelSelection: MODEL,
                providerInstances: {
                  [instanceId]: {
                    driver,
                    displayName: "Scenario agent",
                    enabled: true,
                    ...instance(fake),
                  },
                },
              },
            };
          },
        });

      let server = await start();
      const { threadId } = ids;
      let step = 100;
      const nextId = () =>
        ids.projectId.replace(/[0-9a-f]{12}$/, (step++).toString(16).padStart(12, "0"));
      const send = (text) =>
        dispatch(server.client, {
          type: "message.dispatch",
          createdBy: "user",
          creationSource: "web",
          commandId: nextId(),
          threadId,
          messageId: nextId(),
          text,
          attachments: [],
          modelSelection: MODEL,
          dispatchMode: { type: "start_immediately" },
        });
      const respond = (requestId, fields) =>
        dispatch(server.client, {
          type: "runtime-request.respond",
          commandId: nextId(),
          threadId,
          requestId,
          ...fields,
        });
      const decide = async (decision) => {
        const pending = await waitForPendingRequest(server.client, threadId);
        await respond(pending.id, { decision });
        return { kind: pending.kind, responseCapability: pending.responseCapability };
      };
      const choose = async (label) => {
        const pending = await waitForPendingRequest(server.client, threadId);
        const { turnItems } = await getProjection(server.client, threadId);
        const { questions } = turnItems.find((item) => item.requestId === pending.id);
        await respond(pending.id, {
          answers: Object.fromEntries(questions.map((one) => [one.id, label])),
        });
        return { kind: pending.kind, questions };
      };
      let ordinal = 1;
      const ended = async (status) => {
        const over = ordinal++;
        const run = await waitForThread(server.client, threadId, ({ runs }) =>
          runs.find(
            (one) =>
              one.ordinal === over &&
              TERMINAL_RUN_STATUSES.has(one.status) &&
              (one.status === "failed" || one.checkpointId !== null),
          ),
        );
        if (run.status !== status) {
          const { turnItems } = await getProjection(server.client, threadId);
          const last = turnItems.findLast((item) => item.runId === run.id);
          throw new Error(`Run ${over} is ${run.status}, not ${status}: ${JSON.stringify(last)}`);
        }
      };

      try {
        const workspace = makeGitRepository(NodePath.join(server.tmp, "workspace-agent"));
        await createProject(server.client, ids, workspace, "Agent Project");
        await launchThread(server.client, {
          commandId: ids.launchCommandId,
          threadId,
          projectId: ids.projectId,
          title: "Agent thread",
          modelSelection: MODEL,
          runtimeMode: "approval-required",
          initialMessage: { messageId: ids.firstMessageId, text: "Say hello", attachments: [] },
        });
        await ended("completed");

        await send("Please run the command");
        if (decisions) record(`${name}.approval.accepted`, await decide("accept"));
        await ended("completed");

        if (decisions) {
          await send("Please run the command again");
          record(`${name}.approval.refused`, await decide("decline"));
          await ended("completed");
        }

        if (question) {
          await send("Please ask me");
          record(`${name}.question`, await choose("Blue"));
          await ended("completed");
        }

        await send("Please wait");
        const waiting = await waitForThread(server.client, threadId, ({ runs }) =>
          runs.find((run) => run.ordinal === ordinal && run.status === "running"),
        );
        // The run counts as running before the agent has the turn; stop one that has begun.
        const deadline = Date.now() + 60_000;
        const begun = ({ messages }) => messages.some((message) => message.text === "Waiting.");
        while (!begun(await getProjection(server.client, threadId))) {
          if (Date.now() > deadline) throw new Error("The agent did not begin the turn to stop");
          await sleep(50);
        }
        await dispatch(server.client, {
          type: "run.interrupt",
          commandId: nextId(),
          threadId,
          runId: waiting.id,
        });
        await ended("interrupted");
        record(
          `${name}.beforeRestart`,
          summarizeProjection(await getProjection(server.client, threadId)),
        );

        await server.stop({ keep: true });
        server = await start(server.tmp);
        await send("Say hello after the restart");
        await ended("completed");
        const projection = await getProjection(server.client, threadId);
        record(`${name}.afterRestart`, summarizeProjection(projection));
        record(
          `${name}.usage`,
          projection.providerTurns.map(({ ordinal, status, tokenUsage, turnTokenUsage }) => ({
            ordinal,
            status,
            tokenUsage: tokenUsage && { ...tokenUsage, updatedAt: undefined },
            turnTokenUsage,
          })),
        );
        record(
          `${name}.items`,
          projection.turnItems
            .filter((item) => ["command_execution", "user_input_request"].includes(item.type))
            .map(({ type, status, title, input, output, questions, answers }) => ({
              type,
              status,
              title,
              input,
              output,
              questions,
              answers,
            })),
        );

        const log = fake.log();
        const wrong = log.filter((entry) => entry.refused || entry.unknown);
        if (wrong.length > 0) {
          throw new Error(`The agent was asked for more than it knows: ${JSON.stringify(wrong)}`);
        }
        const turns = log.filter(({ method, call }) => turnCalls.includes(method ?? call));
        if (turns.length !== ordinal - 1 || new Set(turns.map((turn) => turn.session)).size !== 1) {
          throw new Error(
            `Not ${ordinal - 1} turns in one native session: ${JSON.stringify(turns)}`,
          );
        }
        const last = projection.messages.findLast((message) => message.role === "assistant")?.text;
        if (last !== `Hello. Turn ${ordinal - 1} of this session.`) {
          throw new Error(`The thread was not continued after the restart: ${last}`);
        }
        const answers = log.flatMap(({ decision }) => (decision === undefined ? [] : [decision]));
        if (JSON.stringify(answers) !== JSON.stringify(decisions ?? [])) {
          throw new Error(`The agent heard ${JSON.stringify(answers)}`);
        }
        const { session } = turns[0];
        record(
          `${name}.native`,
          log.flatMap(({ method, call, configId, value, modelId, ...entry }) =>
            entry.session === session && (method ?? call) !== undefined
              ? [{ call: method ?? call, configId, value, modelId }]
              : [],
          ),
        );
      } finally {
        await server.stop();
        api?.close();
      }
    },
  };
}

const openCode = (name, version, turnCall) =>
  turnsFlow({
    name,
    driver: "opencode",
    model: "scenario/scenario",
    agent: { program: "opencode", script: "fake-opencode.mjs", kind: version },
    question: true,
    decisions: ["once", "reject"],
    turnCalls: [turnCall],
  });

const pi = (kind) =>
  turnsFlow({
    name: `${kind}-turns`,
    driver: kind,
    model: "scenario/scenario",
    agent: { program: kind, script: "fake-pi.mjs", kind },
    question: true,
    decisions: ["accept", "decline"],
    turnCalls: ["prompt"],
  });

export const providerFlows = [
  openCode("opencode-turns", "1", "POST /session/:session/prompt_async"),
  openCode("opencode2-turns", "2", "POST /api/session/:session/prompt"),
  turnsFlow({
    name: "kiro-turns",
    driver: "kiro",
    model: "scenario-kiro",
    agent: { program: "kiro-cli", script: "fake-acp-providers.mjs", kind: "kiro" },
    question: false,
    decisions: ["allow_once", "reject_once"],
    turnCalls: ["session/prompt"],
  }),
  turnsFlow({
    name: "grok-turns",
    driver: "grok",
    model: "scenario-grok",
    agent: { program: "grok", script: "fake-acp-providers.mjs", kind: "grok" },
    question: true,
    decisions: ["allow_once", "reject_once"],
    turnCalls: ["session/prompt"],
  }),
  turnsFlow({
    name: "fx-turns",
    driver: "fx",
    model: "gateway:scenario-fx",
    agent: { program: "fx", script: "fake-acp-providers.mjs", kind: "fx" },
    question: false,
    decisions: ["allow_once", "reject_once"],
    turnCalls: ["session/prompt"],
  }),
  pi("pi"),
  pi("omp"),
  turnsFlow({
    name: "cursor-turns",
    driver: "cursor",
    model: "scenario-cursor",
    // Cursor has no program: its SDK is a module, which the servers and the worker load.
    agent: {
      program: "cursor-agent",
      script: "fake-cursor.cjs",
      kind: "cursor",
      variables: (root, repoRoot) => ({
        SCENARIO_CURSOR_ROOT: root,
        NODE_OPTIONS: `--require "${NodePath.join(repoRoot, "rust/tools/scenarios/fake-cursor.cjs").replaceAll("\\", "/")}"`,
      }),
    },
    question: false,
    turnCalls: ["send"],
    instance: () => ({
      // Not Cursor's own endpoint, so that nothing asks for the account's limits.
      config: { apiEndpoint: "http://127.0.0.1:9" },
      environment: [{ name: "CURSOR_API_KEY", value: "scenario-key", sensitive: false }],
    }),
    serve: serveCursorApi,
  }),
];

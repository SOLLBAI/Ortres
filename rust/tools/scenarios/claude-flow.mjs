import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeURL from "node:url";

import { dispatch } from "./codex-flow.mjs";
import {
  createProject,
  getProjection,
  launchThread,
  summarizeProjection,
  waitForPendingRequest,
  waitForThread,
} from "./flows.mjs";
import {
  createPathMask,
  makeGitRepository,
  sleep,
  TERMINAL_RUN_STATUSES,
  unwrapExit,
} from "./harness.mjs";

export const INSTANCE = "scenarioClaude";
export const MODEL = { instanceId: INSTANCE, model: "claude-haiku-4-5" };
/**
 * The thread's own ids are part of the ids of its plans, requests and subagents, so they do not
 * depend on how many flows ran before this one.
 */
const fixedId = (n) => `c1a0de00-${n.toString(16).padStart(4, "0")}-4000-8000-000000000000`;

/** A program named `claude` that both servers start the same way as the real one. */
function writeProgram(folder, script, root) {
  NodeFS.mkdirSync(folder, { recursive: true });
  if (NodePath.sep === "\\") {
    // The servers do not start a launcher script; they look for the package beside it.
    const entry = NodePath.join(folder, "node_modules/@anthropic-ai/claude-code/cli.js");
    NodeFS.mkdirSync(NodePath.dirname(entry), { recursive: true });
    const url = NodeURL.pathToFileURL(script).href;
    NodeFS.writeFileSync(
      entry,
      `process.argv.splice(2, 0, ${JSON.stringify(root)});\nimport(${JSON.stringify(url)});\n`,
    );
    const program = NodePath.join(folder, "claude.cmd");
    NodeFS.writeFileSync(program, `@"${process.execPath}" "${entry}" %*\r\n`);
    return program;
  }
  const program = NodePath.join(folder, "claude");
  NodeFS.writeFileSync(
    program,
    `#!/bin/sh\nexec "${process.execPath}" "${script}" "${root}" "$@"\n`,
  );
  NodeFS.chmodSync(program, 0o755);
  return program;
}

/**
 * Keeps the machine's own Claude out: the user's home is an empty folder, no credential of the
 * environment is passed on, and the scenario program is the first `claude` on PATH.
 */
export function isolate(tmp, repoRoot, folder = "bin") {
  const root = NodePath.join(tmp, "claude");
  const userHome = NodePath.join(tmp, "user");
  const configDir = NodePath.join(root, "home");
  NodeFS.mkdirSync(configDir, { recursive: true });
  // Without it PowerShell keeps its cache in the working directory.
  NodeFS.mkdirSync(NodePath.join(userHome, "AppData", "Local"), { recursive: true });
  const program = writeProgram(
    NodePath.join(root, folder),
    NodePath.join(repoRoot, "rust/tools/scenarios/fake-claude.mjs"),
    root,
  );
  const pathKey = Object.keys(process.env).find((key) => key.toUpperCase() === "PATH") ?? "PATH";
  const inherited = Object.keys(process.env).filter((key) => /^(ANTHROPIC|CLAUDE)/i.test(key));
  const log = () =>
    NodeFS.readFileSync(NodePath.join(root, "claude.ndjson"), "utf8")
      .trim()
      .split("\n")
      .map((line) => JSON.parse(line));
  return {
    root,
    program,
    configDir,
    providerInstances: {
      [INSTANCE]: {
        driver: "claudeAgent",
        displayName: "Scenario Claude",
        enabled: true,
        config: { binaryPath: program, homePath: configDir },
      },
    },
    env: {
      ...Object.fromEntries(inherited.map((key) => [key, ""])),
      HOME: userHome,
      USERPROFILE: userHome,
      [pathKey]: `${NodePath.dirname(program)}${NodePath.delimiter}${process.env[pathKey] ?? ""}`,
    },
    log,
    check() {
      const refused = log().filter((entry) => entry.refused);
      if (refused.length > 0) {
        throw new Error(`Claude was started outside its scenario home: ${JSON.stringify(refused)}`);
      }
    },
  };
}

const HIDDEN = new Set([
  "id",
  "threadId",
  "runId",
  "nodeId",
  "providerThreadId",
  "providerTurnId",
  "parentItemId",
  "nativeItemRef",
  "ordinal",
  "startedAt",
  "completedAt",
  "updatedAt",
  // Carries the thread id of the backend; `hasCheckpoint` tells whether there is one.
  "checkpointId",
]);

const plain = (value) =>
  Object.fromEntries(Object.entries(value).filter(([key]) => !HIDDEN.has(key)));

/** What the thread shows for the runs from `first` on, without ids and times. */
function shown(projection, first) {
  const ordinals = new Map(projection.runs.map((run) => [run.id, run.ordinal]));
  return {
    runs: projection.runs
      .filter((run) => run.ordinal >= first)
      .map(({ ordinal, status, checkpointId }) => ({
        ordinal,
        status,
        hasCheckpoint: checkpointId !== null,
      })),
    items: projection.turnItems
      .filter((entry) => ordinals.get(entry.runId) >= first)
      .toSorted((a, b) => ordinals.get(a.runId) - ordinals.get(b.runId) || a.ordinal - b.ordinal)
      .map((entry) => ({ run: ordinals.get(entry.runId), ...plain(entry) })),
    usage: projection.providerTurns
      .toSorted((a, b) => a.ordinal - b.ordinal)
      .map(({ ordinal, status, tokenUsage }) => {
        const { updatedAt: _, ...numbers } = tokenUsage ?? {};
        return { ordinal, status, tokens: tokenUsage === undefined ? null : numbers };
      }),
  };
}

/** The items with what each tool answered, which the projection withholds until a client asks. */
async function withOutputs(client, threadId, projection) {
  const outputs = [];
  for (const { id, type } of projection.turnItems.filter((entry) => entry.outputOmitted)) {
    const { item } = unwrapExit(
      await client.request("orchestration.getTurnItem", { threadId, itemId: id }),
      "orchestration.getTurnItem",
    );
    outputs.push({ type, output: item.output ?? null });
  }
  return outputs;
}

/** The permission mode the CLI was in at each turn: how it was started, or what it was told since. */
function permissionModes(log) {
  const modes = new Map();
  return log.flatMap(({ pid, event, args, subtype, mode }) => {
    if (event === "start") {
      const words = args.flatMap((arg) => arg.split("="));
      const index = words.indexOf("--permission-mode");
      modes.set(pid, index === -1 ? "default" : words[index + 1]);
    }
    if (subtype === "set_permission_mode") modes.set(pid, mode);
    return event === "turn" ? [modes.get(pid)] : [];
  });
}

async function waitForLimits(client, usedPercent) {
  const deadline = Date.now() + 30_000;
  for (;;) {
    const config = unwrapExit(await client.request("server.getConfig", {}), "server.getConfig");
    const limits = config.providers.find((one) => one.instanceId === INSTANCE)?.usageLimits;
    if (limits?.windows?.some((window) => window.usedPercent === usedPercent)) {
      const { checkedAt: _, ...rest } = limits;
      return rest;
    }
    if (Date.now() > deadline) {
      throw new Error(`Claude never showed ${usedPercent}% used: ${JSON.stringify(limits)}`);
    }
    await sleep(50);
  }
}

export const claudeFlow = {
  name: "claude-turns",
  threads: true,
  async run({ startPeer, repoRoot }, record) {
    const ids = {
      projectId: fixedId(1),
      threadId: fixedId(2),
      launchCommandId: fixedId(3),
      firstMessageId: fixedId(4),
      projectCommandId: fixedId(5),
    };
    let claude;
    const settings = {
      projectSettingsFolded: true,
      defaultModelSelection: MODEL,
    };
    const start = (tmp) =>
      startPeer({
        tmp,
        prepare(folder) {
          claude ??= isolate(folder, repoRoot);
          NodeFS.writeFileSync(NodePath.join(claude.root, "fixed-ids"), "");
          return {
            env: claude.env,
            settings: {
              ...settings,
              providerInstances: claude.providerInstances,
            },
          };
        },
      });

    let server = await start();
    // This server is not the runner's own, so its folder has a name the runner does not mask.
    const mask = createPathMask([
      ["PEER_TMP", server.tmp],
      ["PEER_TMP", NodeFS.realpathSync(server.tmp)],
    ]);
    const note = (step, value) => record(step, JSON.parse(mask(JSON.stringify(value))));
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
    const respond = async (decision) => {
      const pending = await waitForPendingRequest(server.client, threadId);
      await dispatch(server.client, {
        type: "runtime-request.respond",
        commandId: nextId(),
        threadId,
        requestId: pending.id,
        decision,
      });
      return { kind: pending.kind, responseType: pending.responseCapability?.type ?? null };
    };
    const ended = async (ordinal, status) => {
      let seen;
      const run = await waitForThread(
        server.client,
        threadId,
        ({ runs }) => {
          seen = runs.find((one) => one.ordinal === ordinal);
          // A run that failed has no checkpoint.
          return seen !== undefined &&
            TERMINAL_RUN_STATUSES.has(seen.status) &&
            (seen.status === "failed" || seen.checkpointId !== null)
            ? seen
            : undefined;
        },
        30_000,
      ).catch((error) => {
        throw new Error(`Run ${ordinal} is ${seen?.status}: ${error.message}`);
      });
      if (run.status !== status) {
        throw new Error(`Run ${ordinal} is ${run.status}, not ${status}`);
      }
    };

    try {
      const workspace = makeGitRepository(NodePath.join(server.tmp, "workspace-claude"));
      await createProject(server.client, ids, workspace, "Claude Project");
      await launchThread(server.client, {
        commandId: ids.launchCommandId,
        threadId,
        projectId: ids.projectId,
        title: "Claude thread",
        modelSelection: MODEL,
        runtimeMode: "approval-required",
        initialMessage: { messageId: ids.firstMessageId, text: "Say hello", attachments: [] },
      });
      await ended(1, "completed");

      await send("Please run the command");
      note("claude.approval.accepted", await respond("accept"));
      await ended(2, "completed");

      await send("Please run the command again");
      note("claude.approval.refused", await respond("decline"));
      await ended(3, "completed");

      await send("Please wait");
      const waiting = await waitForThread(server.client, threadId, ({ runs }) =>
        runs.find((run) => run.ordinal === 4 && run.status === "running"),
      );
      // The run counts as running before Claude has the turn; stop one that Claude has begun.
      const deadline = Date.now() + 60_000;
      const begun = ({ messages }) => messages.some((message) => message.text === "Waiting.");
      while (!begun(await getProjection(server.client, threadId))) {
        if (Date.now() > deadline) throw new Error("Claude did not begin the turn to stop");
        await sleep(50);
      }
      await dispatch(server.client, {
        type: "run.interrupt",
        commandId: nextId(),
        threadId,
        runId: waiting.id,
      });
      await ended(4, "interrupted");
      note(
        "claude.beforeRestart",
        summarizeProjection(await getProjection(server.client, threadId)),
      );

      await server.stop({ keep: true });
      server = await start(server.tmp);
      await send("Say hello after the restart");
      await ended(5, "completed");
      const projection = await getProjection(server.client, threadId);
      note("claude.afterRestart", summarizeProjection(projection));
      note(
        "claude.commands",
        projection.turnItems
          .filter((entry) => entry.type === "command_execution")
          .map(({ status, input }) => ({ status, input })),
      );

      const log = claude.log();
      const turns = log.filter((entry) => entry.event === "turn");
      if (turns.length !== 5 || new Set(turns.map((entry) => entry.session)).size !== 1) {
        throw new Error(`Not five turns in one native session: ${JSON.stringify(turns)}`);
      }
      const last = projection.messages.findLast((message) => message.role === "assistant")?.text;
      if (last !== "Hello. Turn 5 of this thread.") {
        throw new Error(`The thread was not continued after the restart: ${last}`);
      }
      const { session, pid } = turns.at(-1);
      const args = log.find((entry) => entry.event === "start" && entry.pid === pid)?.args ?? [];
      note("claude.native", {
        decisions: log.flatMap((entry) => (entry.event === "decision" ? [entry.behavior] : [])),
        interrupts: log.filter((entry) => entry.subtype === "interrupt").length,
        resumed: args.some((arg) => arg === "--resume" || arg.startsWith("--resume=")),
        resumedSession: args.some((arg) => arg.includes(session)),
      });
      // Each of these records what the threads show from its first run on.
      const turn = async (ordinal, text, status = "completed") => {
        await send(text);
        await ended(ordinal, status);
      };
      const view = async (step, first) => {
        const now = await getProjection(server.client, threadId);
        const seen = shown(now, first);
        note(`claude.${step}.runs`, seen.runs);
        note(`claude.${step}.items`, seen.items);
        return { now, seen };
      };
      const expect = (what, actual, expected) => {
        if (JSON.stringify(actual) !== JSON.stringify(expected)) {
          throw new Error(`${what}: ${JSON.stringify(actual)}, not ${JSON.stringify(expected)}`);
        }
      };
      const setMode = (interactionMode) =>
        dispatch(server.client, {
          type: "thread.interaction-mode.set",
          commandId: nextId(),
          threadId,
          interactionMode,
        });
      const native = (event) => claude.log().filter((entry) => entry.event === event);

      await turn(6, "Please use the tools");
      {
        const { now, seen } = await view("tools", 6);
        const outputs = await withOutputs(server.client, threadId, {
          turnItems: now.turnItems.filter(
            (entry) => now.runs.find((run) => run.id === entry.runId)?.ordinal === 6,
          ),
        });
        note("claude.tools.outputs", outputs);
        const calls = seen.items.filter(
          (entry) => !["user_message", "assistant_message", "checkpoint"].includes(entry.type),
        );
        expect(
          "Tool calls",
          calls.map((entry) => entry.status),
          ["completed", "failed"],
        );
      }

      await turn(7, "Please delegate this");
      {
        const { now } = await view("subagent", 7);
        note("claude.subagent.tasks", now.subagents.map(plain));
        expect(
          "Subagents",
          now.subagents.map((entry) => [entry.status, entry.result]),
          [["completed", "It exports sum."]],
        );
        const childThreadId = now.subagents[0].childThreadId;
        const child = await getProjection(server.client, childThreadId);
        note(
          "claude.subagent.child",
          child.turnItems.toSorted((a, b) => a.ordinal - b.ordinal).map(plain),
        );
        note(
          "claude.subagent.childOutputs",
          await withOutputs(server.client, childThreadId, child),
        );
      }

      await setMode("plan");
      await turn(8, "Please propose a plan");
      let planned;
      {
        const { now } = await view("plan", 8);
        note("claude.plan.plans", now.plans.map(plain));
        planned = now.plans.find((plan) => plan.kind === "proposed_plan");
        if (planned === undefined) throw new Error("The turn proposed no plan");
        note(
          "claude.plan.native",
          native("plan").map(({ behavior, message }) => ({ behavior, message })),
        );
      }
      await setMode("default");
      await dispatch(server.client, {
        type: "message.dispatch",
        createdBy: "user",
        creationSource: "web",
        commandId: nextId(),
        threadId,
        messageId: nextId(),
        text: "Implement the plan",
        attachments: [],
        modelSelection: MODEL,
        sourcePlanRef: { threadId, planId: planned.id },
        dispatchMode: { type: "start_immediately" },
      });
      await ended(9, "completed");
      {
        const { now } = await view("implement", 9);
        note("claude.implement.plans", now.plans.map(plain));
        const modes = permissionModes(claude.log()).slice(7, 9);
        note("claude.implement.modes", modes);
        expect("The modes of the two turns", modes[0] === "plan" && modes[1] !== "plan", true);
      }

      await send("Please ask me about files");
      {
        const pending = await waitForPendingRequest(server.client, threadId);
        const asked = await getProjection(server.client, threadId);
        note(
          "claude.question.asked",
          plain(asked.turnItems.findLast((entry) => entry.type === "user_input_request")),
        );
        note("claude.question.request", {
          kind: pending.kind,
          responseType: pending.responseCapability?.type ?? null,
        });
        await dispatch(server.client, {
          type: "runtime-request.respond",
          commandId: nextId(),
          threadId,
          requestId: pending.id,
          answers: { "Which colour?": "Blue", "Which files?": ["Source", "Tests"] },
        });
        await ended(10, "completed");
        const { now } = await view("question", 10);
        note(
          "claude.question.native",
          native("answer").map(({ behavior, updatedInput }) => ({ behavior, updatedInput })),
        );
        expect(
          "The answer",
          now.messages.findLast((message) => message.role === "assistant")?.text,
          "You chose Blue and Source, Tests.",
        );
      }

      // A probe that is still running would replace the limits that the turn reports.
      await waitForLimits(server.client, 7);
      await turn(11, "Please report usage");
      {
        const { seen } = await view("usage", 11);
        note("claude.usage.turns", seen.usage);
        note("claude.usage.limits", await waitForLimits(server.client, 42));
      }

      await turn(12, "Please fail", "failed");
      await turn(13, "Please hit the limit", "failed");
      note("claude.failures.limits", await waitForLimits(server.client, 100));
      await turn(14, "Let the sign-in expire", "failed");
      await turn(15, "Please crash", "failed");
      await turn(16, "Say hello once more");
      {
        const { now, seen } = await view("failures", 12);
        note("claude.failures.messages", summarizeProjection(now).messages);
        for (const run of [12, 13, 14, 15]) {
          if (!seen.items.some((entry) => entry.run === run && entry.type === "error")) {
            throw new Error(`Run ${run} shows no error`);
          }
        }
        const prompts = native("turn");
        // With any note that the server put above the message.
        note("claude.failures.prompt", prompts.at(-1).prompt);
        expect("Native sessions", new Set(prompts.map((entry) => entry.session)).size, 1);
      }

      claude.check();
    } finally {
      await server.stop();
    }
  },
};

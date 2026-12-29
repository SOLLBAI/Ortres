import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import {
  createProject,
  getProjection,
  launchThread,
  makeIds,
  summarizeProjection,
  waitForPendingRequest,
  waitForRun,
  waitForThread,
} from "./flows.mjs";
import {
  createPathMask,
  makeGitRepository,
  sleep,
  TERMINAL_RUN_STATUSES,
  unwrapExit,
} from "./harness.mjs";
import { expect, expectEqual, Flow } from "./thread-flows.mjs";

export const INSTANCE = "scenarioCodex";
export const MODEL = { instanceId: INSTANCE, model: "scenario-codex" };

/** A program named `codex` that both servers start the same way as the real one. */
function writeProgram(folder, script, root) {
  NodeFS.mkdirSync(folder, { recursive: true });
  if (NodePath.sep === "\\") {
    const program = NodePath.join(folder, "codex.cmd");
    NodeFS.writeFileSync(program, `@"${process.execPath}" "${script}" "${root}" %*\r\n`);
    return program;
  }
  const program = NodePath.join(folder, "codex");
  NodeFS.writeFileSync(
    program,
    `#!/bin/sh\nexec "${process.execPath}" "${script}" "${root}" "$@"\n`,
  );
  NodeFS.chmodSync(program, 0o755);
  return program;
}

/**
 * Keeps the machine's own Codex out: the user's home is an empty folder, and the scenario program
 * is the first `codex` on PATH, because a server also asks that one for its version.
 */
export function isolate(tmp, repoRoot) {
  const root = NodePath.join(tmp, "codex");
  const userHome = NodePath.join(tmp, "user");
  const userCodexHome = NodePath.join(userHome, ".codex");
  NodeFS.mkdirSync(NodePath.join(root, "home"), { recursive: true });
  // Without it PowerShell keeps its cache in the working directory.
  NodeFS.mkdirSync(NodePath.join(userHome, "AppData", "Local"), { recursive: true });
  const program = writeProgram(
    NodePath.join(root, "bin"),
    NodePath.join(repoRoot, "rust/tools/scenarios/fake-codex.mjs"),
    root,
  );
  const pathKey = Object.keys(process.env).find((key) => key.toUpperCase() === "PATH") ?? "PATH";
  const log = () =>
    NodeFS.readFileSync(NodePath.join(root, "codex.ndjson"), "utf8")
      .trim()
      .split("\n")
      .map((line) => JSON.parse(line));
  return {
    root,
    program,
    codexHome: NodePath.join(root, "home"),
    env: {
      HOME: userHome,
      USERPROFILE: userHome,
      CODEX_HOME: userCodexHome,
      OPENAI_API_KEY: "",
      [pathKey]: `${NodePath.dirname(program)}${NodePath.delimiter}${process.env[pathKey] ?? ""}`,
    },
    log,
    check() {
      const refused = log().filter((entry) => entry.refused);
      if (refused.length > 0) {
        throw new Error(`Codex was started outside its scenario home: ${JSON.stringify(refused)}`);
      }
      if (NodeFS.existsSync(userCodexHome)) {
        throw new Error(`A server wrote to the Codex home of the user: ${userCodexHome}`);
      }
    },
  };
}

/** The settings of a server whose only provider is the scenario's Codex. */
function codexSettings(codex) {
  return {
    projectSettingsFolded: true,
    defaultModelSelection: MODEL,
    providerInstances: {
      [INSTANCE]: {
        driver: "codex",
        displayName: "Scenario Codex",
        enabled: true,
        config: { binaryPath: codex.program, homePath: codex.codexHome },
      },
    },
  };
}

export function dispatch(client, command) {
  return client
    .request("orchestration.dispatchCommand", command)
    .then((exit) => unwrapExit(exit, `orchestration.dispatchCommand(${command.type})`));
}

/** Follows the setup card of a new worktree to its end. */
function waitForSetup(client, threadId, timeoutMs = 60_000) {
  return new Promise((resolve, reject) => {
    const finish = (settle, value) => {
      clearTimeout(timer);
      subscription.interrupt();
      settle(value);
    };
    const timer = setTimeout(
      () => finish(reject, new Error(`The worktree of ${threadId} was not set up in time`)),
      timeoutMs,
    );
    const subscription = client.stream("subscribeWorktreeSetup", { threadId }, (setup) => {
      if (setup !== null && setup.phase !== "running") finish(resolve, setup);
    });
  });
}

/** What the thread shows for the runs from `first` on, without ids and times. */
function shown(projection, first) {
  const ordinals = new Map(projection.runs.map((run) => [run.id, run.ordinal]));
  const hidden = new Set([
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
      .map((entry) => ({
        run: ordinals.get(entry.runId),
        ...Object.fromEntries(Object.entries(entry).filter(([key]) => !hidden.has(key))),
        // The id that the scenario Codex gives a message is new each time.
        ...(entry.messageId === undefined
          ? {}
          : { messageId: entry.messageId.replace(/msg_[0-9a-f-]{36}$/, "msg") }),
      })),
    usage: projection.providerTurns
      .toSorted((a, b) => a.ordinal - b.ordinal)
      .map(({ ordinal, status, tokenUsage }) => {
        const { updatedAt: _, ...numbers } = tokenUsage ?? {};
        return { ordinal, status, tokens: tokenUsage === undefined ? null : numbers };
      }),
  };
}

/** Waits until the server config shows the Codex instance as `condition` wants it. */
async function waitForProvider(client, what, condition) {
  const deadline = Date.now() + 30_000;
  for (;;) {
    const config = unwrapExit(await client.request("server.getConfig", {}), "server.getConfig");
    const provider = config.providers.find((one) => one.instanceId === INSTANCE);
    if (provider !== undefined && condition(provider)) return provider;
    if (Date.now() > deadline) {
      throw new Error(`Codex never showed ${what}: ${JSON.stringify(provider?.usageLimits)}`);
    }
    await sleep(50);
  }
}

async function waitForLimits(client, usedPercent) {
  const { usageLimits } = await waitForProvider(client, `${usedPercent}% used`, (provider) =>
    provider.usageLimits?.windows?.some((window) => window.usedPercent === usedPercent),
  );
  const { checkedAt: _, ...limits } = usageLimits;
  return limits;
}

export const codexFlow = {
  name: "codex-turns",
  async run({ startPeer, repoRoot }, record) {
    const ids = makeIds();
    let codex;
    const start = (tmp) =>
      startPeer({
        tmp,
        prepare(folder) {
          codex ??= isolate(folder, repoRoot);
          NodeFS.writeFileSync(NodePath.join(folder, "codex", "chatgpt-account"), "");
          return { env: codex.env, settings: codexSettings(codex) };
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
      const workspace = makeGitRepository(NodePath.join(server.tmp, "workspace-codex"));
      await createProject(server.client, ids, workspace, "Codex Project");
      await launchThread(server.client, {
        commandId: ids.launchCommandId,
        threadId,
        projectId: ids.projectId,
        title: "Codex thread",
        modelSelection: MODEL,
        runtimeMode: "approval-required",
        initialMessage: { messageId: ids.firstMessageId, text: "Say hello", attachments: [] },
      });
      await ended(1, "completed");

      await send("Please run the command");
      record("codex.approval.accepted", await respond("accept"));
      await ended(2, "completed");

      await send("Please run the command again");
      record("codex.approval.refused", await respond("decline"));
      await ended(3, "completed");

      await send("Please wait");
      const waiting = await waitForThread(server.client, threadId, ({ runs }) =>
        runs.find((run) => run.ordinal === 4 && run.status === "running"),
      );
      // The run counts as running before Codex has the turn; stop one that Codex has begun.
      const deadline = Date.now() + 60_000;
      const begun = ({ messages }) => messages.some((message) => message.text === "Waiting.");
      while (!begun(await getProjection(server.client, threadId))) {
        if (Date.now() > deadline) throw new Error("Codex did not begin the turn to stop");
        await sleep(50);
      }
      await dispatch(server.client, {
        type: "run.interrupt",
        commandId: nextId(),
        threadId,
        runId: waiting.id,
      });
      await ended(4, "interrupted");
      record(
        "codex.beforeRestart",
        summarizeProjection(await getProjection(server.client, threadId)),
      );

      await server.stop({ keep: true });
      server = await start(server.tmp);
      await send("Say hello after the restart");
      await ended(5, "completed");
      const projection = await getProjection(server.client, threadId);
      record("codex.afterRestart", summarizeProjection(projection));
      record(
        "codex.commands",
        projection.turnItems
          .filter((entry) => entry.type === "command_execution")
          .map(({ status, input }) => ({ status, input })),
      );

      const log = codex.log();
      const turns = log.filter((entry) => entry.method === "turn/start");
      const native = new Set(turns.map((entry) => entry.thread));
      if (turns.length !== 5 || native.size !== 1) {
        throw new Error(`Not five turns in one native thread: ${JSON.stringify(turns)}`);
      }
      const last = projection.messages.findLast((message) => message.role === "assistant")?.text;
      if (last !== "Hello. Turn 5 of this thread.") {
        throw new Error(`The thread was not continued after the restart: ${last}`);
      }
      record("codex.native", {
        decisions: log.flatMap((entry) => (entry.decision === undefined ? [] : [entry.decision])),
        started: log.filter((entry) => entry.method === "thread/start").length,
        interrupts: log.filter((entry) => entry.method === "turn/interrupt").length,
        resumed: log.some((entry) => entry.method === "thread/resume"),
      });

      // A probe that is still running would replace the limits that the turn reports.
      await waitForProvider(server.client, "its account", (one) => one.usageLimits !== undefined);
      await send("Please use the tools");
      await ended(6, "completed");
      record("codex.limits.used", await waitForLimits(server.client, 42));
      await send("Please fail");
      await ended(7, "failed");
      await send("Please hit the limit");
      await ended(8, "failed");
      record("codex.limits.reached", await waitForLimits(server.client, 100));
      await send("Please crash");
      await ended(9, "failed");
      await send("Say hello once more");
      await ended(10, "completed");
      const later = await getProjection(server.client, threadId);
      const view = shown(later, 6);
      record("codex.later.runs", view.runs);
      record("codex.later.items", view.items);
      // The projection withholds what a tool answered; a client asks for it per item.
      const outputs = [];
      for (const { id } of later.turnItems.filter((entry) => entry.outputOmitted === true)) {
        const { item } = unwrapExit(
          await server.client.request("orchestration.getTurnItem", { threadId, itemId: id }),
          "orchestration.getTurnItem",
        );
        outputs.push({ toolName: item.toolName ?? null, output: item.output });
      }
      record("codex.later.outputs", outputs);
      record("codex.later.usage", view.usage);
      record("codex.later.messages", summarizeProjection(later).messages);
      // With any note that the server put above the message.
      record("codex.later.prompt", codex.log().findLast((entry) => entry.prompt)?.prompt);

      const calls = view.items.filter((entry) => entry.run === 6 && entry.type === "dynamic_tool");
      const statuses = calls.map((entry) => entry.status).join();
      const used = view.usage.find((entry) => entry.ordinal === 6)?.tokens?.usedTokens;
      if (statuses !== "completed,failed" || used !== 1570) {
        throw new Error(`MCP calls ${statuses}, ${used} tokens used`);
      }
      for (const run of [7, 8, 9]) {
        if (!view.items.some((entry) => entry.run === run && entry.type === "error")) {
          throw new Error(`Run ${run} shows no error`);
        }
      }
      const answered = later.messages.findLast((message) => message.role === "assistant")?.text;
      if (answered !== "Hello. Turn 10 of this thread.") {
        throw new Error(`The thread was not continued after the crash: ${answered}`);
      }

      const worktreeLaunch = {
        commandId: nextId(),
        threadId: nextId(),
        projectId: ids.projectId,
        title: "Worktree thread",
        modelSelection: MODEL,
        workspaceStrategy: { type: "worktree", baseRef: "main", branch: "scenario/worktree" },
        initialMessage: { messageId: nextId(), text: "Say hello", attachments: [] },
      };
      const launched = await launchThread(server.client, worktreeLaunch);
      const setup = await waitForSetup(server.client, launched.threadId);
      const run = await waitForRun(server.client, launched.threadId, 1);
      const repeated = await launchThread(server.client, worktreeLaunch);
      const { thread } = await getProjection(server.client, launched.threadId);
      if (!NodeFS.existsSync(NodePath.join(thread.worktreePath ?? "", ".git"))) {
        throw new Error(`The thread has no worktree: ${thread.worktreePath}`);
      }
      const cancel = await server.client.request("worktreeSetup.cancel", {
        threadId: launched.threadId,
      });
      record("codex.worktree", {
        phase: setup.phase,
        baseRef: setup.baseRef,
        error: setup.error,
        stages: setup.stages.map(({ id, status }) => ({ id, status })),
        branch: thread.branch,
        run: run.status,
        resumed: [launched.resumed, repeated.resumed],
        runs: repeated.projection.runs.length,
        cancel: unwrapExit(cancel, "worktreeSetup.cancel"),
      });
      codex.check();
    } finally {
      await server.stop();
    }
  },
};

/** The plan runs out twice: once the server goes on by itself, once the user decides otherwise. */
export const codexLimitFlow = {
  name: "codex-limit",
  async run(context, record) {
    const { repoRoot, startPeer } = context;
    let codex;
    const server = await startPeer({
      prepare(folder) {
        codex = isolate(folder, repoRoot);
        const settings = {
          ...codexSettings(codex),
          autoResumeLimitedThreads: true,
          textGenerationModelSelection: MODEL,
          textGenerationModelSelectionExplicit: true,
        };
        return { env: codex.env, settings };
      },
    });
    const maskPaths = createPathMask([
      ["TMP", server.tmp],
      ["REPO", repoRoot],
    ]);
    const { client, home } = server;
    const flow = new Flow("codex-limit", { ...context, backend: server, client, home, maskPaths });
    const launch = async (name, text) => {
      await launchThread(client, {
        commandId: flow.id(`launch-${name}`),
        threadId: flow.id(name),
        projectId: flow.projectId,
        title: "New thread",
        generateTitle: true,
        modelSelection: MODEL,
        initialMessage: { messageId: flow.id(`${name}-first`), text, attachments: [] },
      });
      return flow.openThread(name);
    };
    const titled = (thread, title) =>
      thread.until(`the title ${title}`, () => thread.records.get(thread.id)?.title === title);

    try {
      await flow.open();
      let resumed = await launch("resumed", "Reach the limit");
      await resumed.over("resumed-first", "failed");
      const next = await resumed.until("the run after the limit", () =>
        [...resumed.records.values()].find((run) => run.ordinal === 2 && run.checkpointId != null),
      );
      expectEqual(next.status, "completed", "The run after the limit");
      expectEqual(
        await resumed.said(),
        [
          "user: Reach the limit",
          "user: Continue where you left off.",
          "assistant: Hello. Turn 2 of this thread.",
        ],
        "The messages around the limit",
      );
      await titled(resumed, "Scenario title");
      resumed = await flow.openAtRest(resumed);
      await resumed.command("thread.metadata.update", "rename", { title: "Mine" });
      await resumed.command("thread.metadata.update", "regenerate", { regenerateTitle: true });
      await flow.quiet();
      await titled(resumed, "Scenario title");

      let waiting = await launch("waiting", "Reach the limit for an hour");
      const limited = await waiting.over("waiting-first", "failed");
      const armed = await waiting.until(
        "the plan to go on",
        () => waiting.records.get(waiting.id)?.limitRecovery,
      );
      expect(armed.runId === limited.id && armed.autoResume, "The plan to go on", armed);
      waiting = await flow.openAtRest(waiting);
      const { runId, resetAt } = armed;
      await waiting.command("thread.metadata.update", "snooze", {
        limitRecovery: { runId, resetAt, autoResume: false, snooze: true },
      });
      const { thread } = await waiting.projection();
      record("a wait that the user chose", {
        autoResume: thread.limitRecovery.autoResume,
        snoozedToTheReset: thread.snoozedUntil !== null,
      });
      await waiting.send("goes-on", { text: "Say hello", modelSelection: MODEL });
      await waiting.over("goes-on");
      await flow.compare(record);
      codex.check();
    } finally {
      flow.close();
      await server.stop();
    }
  },
};

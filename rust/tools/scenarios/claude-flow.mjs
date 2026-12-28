import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeURL from "node:url";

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

const INSTANCE = "scenarioClaude";
const MODEL = { instanceId: INSTANCE, model: "claude-haiku-4-5" };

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
function isolate(tmp, repoRoot) {
  const root = NodePath.join(tmp, "claude");
  const userHome = NodePath.join(tmp, "user");
  const configDir = NodePath.join(root, "home");
  NodeFS.mkdirSync(configDir, { recursive: true });
  // Without it PowerShell keeps its cache in the working directory.
  NodeFS.mkdirSync(NodePath.join(userHome, "AppData", "Local"), { recursive: true });
  const program = writeProgram(
    NodePath.join(root, "bin"),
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
    program,
    configDir,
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

export const claudeFlow = {
  name: "claude-turns",
  async run({ startPeer, repoRoot }, record) {
    const ids = makeIds();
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
          return {
            env: claude.env,
            settings: {
              ...settings,
              providerInstances: {
                [INSTANCE]: {
                  driver: "claudeAgent",
                  displayName: "Scenario Claude",
                  enabled: true,
                  config: { binaryPath: claude.program, homePath: claude.configDir },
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
      const run = await waitForThread(server.client, threadId, ({ runs }) =>
        runs.find(
          (one) =>
            one.ordinal === ordinal &&
            TERMINAL_RUN_STATUSES.has(one.status) &&
            one.checkpointId !== null,
        ),
      );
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
      record("claude.approval.accepted", await respond("accept"));
      await ended(2, "completed");

      await send("Please run the command again");
      record("claude.approval.refused", await respond("decline"));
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
      record(
        "claude.beforeRestart",
        summarizeProjection(await getProjection(server.client, threadId)),
      );

      await server.stop({ keep: true });
      server = await start(server.tmp);
      await send("Say hello after the restart");
      await ended(5, "completed");
      const projection = await getProjection(server.client, threadId);
      record("claude.afterRestart", summarizeProjection(projection));
      record(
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
      record("claude.native", {
        decisions: log.flatMap((entry) => (entry.event === "decision" ? [entry.behavior] : [])),
        interrupts: log.filter((entry) => entry.subtype === "interrupt").length,
        resumed: args.some((arg) => arg === "--resume" || arg.startsWith("--resume=")),
        resumedSession: args.some((arg) => arg.includes(session)),
      });
      claude.check();
    } finally {
      await server.stop();
    }
  },
};

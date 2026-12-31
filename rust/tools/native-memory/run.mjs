/**
 * The memory of the native app with a long chat open, app and server together, on Windows private
 * bytes. It records the chat on a server of its own through the scenario's Codex, then opens the
 * app on it in a window of 1512 by 811.
 *
 *   node rust/tools/native-memory/run.mjs --ortresd <exe> --app <exe> --out <folder>
 */
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import { parseArgs } from "node:util";

import { isolate, MODEL, INSTANCE } from "../scenarios/codex-flow.mjs";
import { createProject, launchThread, makeIds, waitForRun } from "../scenarios/flows.mjs";
import { killTree, makeGitRepository, sleep, startBackend, unwrapExit } from "../scenarios/harness.mjs";
import { measure, withoutAgents } from "../scenarios/memory.mjs";

const TURNS = 60;
const SETTLED_MS = 30_000;
const IDLE_MS = 60_000;
const WINDOW = { x: 0, y: 0, width: 1512, height: 811, maximized: false };

const { values } = parseArgs({
  options: { ortresd: { type: "string" }, app: { type: "string" }, out: { type: "string" } },
});
const repoRoot = NodePath.resolve(import.meta.dirname, "../../..");
const out = NodePath.resolve(values.out);
NodeFS.mkdirSync(out, { recursive: true });

let codex;
const backend = await startBackend({
  backend: "without-node",
  repoRoot,
  ortresdPath: NodePath.resolve(values.ortresd),
  prepare(folder) {
    codex = isolate(folder, repoRoot);
    return {
      env: codex.env,
      settings: {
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
      },
    };
  },
});

/** The requests the server answered from `since` on, by method, the most frequent first. */
function requestsSince(since) {
  const log = NodePath.join(backend.home, "userdata", "logs", "ortresd-rpc.ndjson");
  const counts = {};
  for (const line of NodeFS.readFileSync(log, "utf8").split("\n")) {
    if (line === "") continue;
    const { t, m } = JSON.parse(line);
    if (t >= since) counts[m] = (counts[m] ?? 0) + 1;
  }
  return Object.fromEntries(Object.entries(counts).sort(([, a], [, b]) => b - a));
}

const mebibytes = (bytes) => Math.round((bytes / 1024 / 1024) * 10) / 10;

/** Every process of the server's tree on its own, and whether it is counted as the server's. */
function processes(when) {
  const measured = backend.memory();
  const counted = new Set(withoutAgents(measured, backend.tmp).map(({ pid }) => pid));
  return measured.processes.map(({ pid, parent, name, memory }) => ({
    when,
    pid,
    parent,
    // Windows gives the name of the program before its command line.
    program: /^(?:\S*[\\/])?([^\s\\/:]+)/.exec(name)?.[1] ?? name,
    mebibytes: mebibytes(memory),
    server: pid === measured.root,
    counted: counted.has(pid),
  }));
}

let app;
try {
  const bySplit = processes("fresh server");
  const ids = makeIds();
  const workspace = makeGitRepository(NodePath.join(backend.tmp, "workspace"));
  await createProject(backend.client, ids, workspace, "Memory project");
  const message = (turn) => `Write the long report, part ${turn}.`;
  await launchThread(backend.client, {
    commandId: ids.launchCommandId,
    threadId: ids.threadId,
    projectId: ids.projectId,
    title: "A long chat",
    modelSelection: MODEL,
    initialMessage: { messageId: ids.firstMessageId, text: message(1), attachments: [] },
  });
  await waitForRun(backend.client, ids.threadId, 1);
  for (let turn = 2; turn <= TURNS; turn += 1) {
    unwrapExit(
      await backend.client.request("orchestration.dispatchCommand", {
        type: "message.dispatch",
        createdBy: "user",
        creationSource: "web",
        commandId: `${ids.secondCommandId}-${turn}`,
        threadId: ids.threadId,
        messageId: `${ids.secondMessageId}-${turn}`,
        text: message(turn),
        attachments: [],
        modelSelection: MODEL,
        dispatchMode: { type: "start_immediately" },
      }),
      "message.dispatch",
    );
    await waitForRun(backend.client, ids.threadId, turn);
  }
  codex.check();
  bySplit.push(...processes(`after ${TURNS} turns`));
  // Only the app is a client while it is measured.
  backend.client.close();

  // A profile of its own: the app's choices, and no desktop app's to take over.
  const profile = NodePath.join(backend.tmp, "profile");
  const choices = NodePath.join(profile, "ortres-native");
  NodeFS.mkdirSync(choices, { recursive: true });
  NodeFS.writeFileSync(
    NodePath.join(choices, "client-settings.json"),
    JSON.stringify({ windowBounds: WINDOW }),
  );
  const tokenFile = NodePath.join(profile, "token");
  NodeFS.writeFileSync(tokenFile, backend.token);
  const open = (page) =>
    NodeChildProcess.spawn(
    NodePath.resolve(values.app),
      ["--server", backend.origin, "--token-file", tokenFile, "--page", page],
      {
        env: { ...process.env, APPDATA: profile, LOCALAPPDATA: profile, USERPROFILE: profile },
        stdio: "inherit",
      },
    );
  const mapOf = (id) =>
    JSON.parse(
      NodeChildProcess.execFileSync(
        "powershell.exe",
        [
          "-NoProfile",
          "-ExecutionPolicy",
          "Bypass",
          "-File",
          NodePath.join(import.meta.dirname, "map.ps1"),
          "-Id",
          String(id),
        ],
        { encoding: "utf8" },
      ),
    );
  // The window as it first opens, before the chat.
  app = open("/new");
  await sleep(SETTLED_MS);
  if (app.exitCode !== null) throw new Error(`The app ended with code ${app.exitCode}`);
  const newThread = mapOf(app.pid);
  const ended = new Promise((resolve) => app.once("exit", resolve));
  killTree(app);
  await ended;
  app = open(`/local/${ids.threadId}`);
  await sleep(SETTLED_MS);
  // Nothing is touched for a minute, so what is asked now is asked again and again.
  const idleFrom = Date.now();
  await sleep(IDLE_MS);
  const idle = requestsSince(idleFrom);
  if (app.exitCode !== null) throw new Error(`The app ended with code ${app.exitCode}`);

  const shown = JSON.parse(
    NodeChildProcess.execFileSync(
      "powershell.exe",
      [
        "-NoProfile",
        "-ExecutionPolicy",
        "Bypass",
        "-File",
        NodePath.join(import.meta.dirname, "look.ps1"),
        "-Id",
        String(app.pid),
        "-Picture",
        NodePath.join(out, "window.png"),
      ],
      { encoding: "utf8" },
    ),
  );
  const chat = mapOf(app.pid);
  bySplit.push(...processes("chat open and idle"));
  const server = measure(backend);
  const serverMap = mapOf(bySplit.find((one) => one.server).pid);
  const report = {
    turns: TURNS,
    window: `${shown.width}x${shown.height}`,
    app: mebibytes(shown.privateBytes),
    server: server.total,
    together: Math.round((mebibytes(shown.privateBytes) + server.total) * 10) / 10,
    newThread,
    chat,
    serverMap,
    processes: bySplit,
    requestsInAnIdleMinute: idle,
  };
  NodeFS.writeFileSync(NodePath.join(out, "memory.json"), `${JSON.stringify(report, null, 2)}\n`);
  const line = `App ${report.app} MiB + server ${report.server} MiB = ${report.together} MiB (window ${report.window}, ${TURNS} turns)`;
  const requests = Object.entries(idle).map(([method, count]) => `| ${method} | ${count} |`);
  const row = (name, map) =>
    `| ${name} | ${map.privateMiB} | ${map.stacksMiB} | ${map.threads} | ${map.largestMiB.join(", ")} |`;
  const text = [
    line,
    "",
    "| Window | Private MiB | Stacks MiB | Threads | Largest allocations, MiB |",
    "| --- | --- | --- | --- | --- |",
    row("New thread", newThread),
    row("Chat", chat),
    row("ortresd", serverMap),
    "",
    "| When | Process | pid | parent | Private MiB | Counted |",
    "| --- | --- | --- | --- | --- | --- |",
    ...bySplit.map(
      (one) =>
        `| ${one.when} | ${one.server ? "the server" : one.program} | ${one.pid} | ${one.parent} | ${one.mebibytes} | ${one.counted ? "yes" : "no, agent"} |`,
    ),
    "",
    requests.length === 0 ? "No request in an idle minute." : "| Method, idle minute | Requests |",
    ...(requests.length === 0 ? [] : ["| --- | --- |", ...requests]),
    "",
  ].join("\n");
  console.log(text);
  if (process.env.GITHUB_STEP_SUMMARY) NodeFS.appendFileSync(process.env.GITHUB_STEP_SUMMARY, text);
} finally {
  if (app?.pid !== undefined && app.exitCode === null) killTree(app);
  await backend.stop();
}

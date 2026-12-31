/**
 * The peak memory of ortresd for each call that opening a large team makes, on Windows. Every call
 * gets a server started anew on the same home, so the peak of one does not hide the next.
 *
 *   node rust/tools/native-memory/rpc.mjs --ortresd <exe> [--out <folder>]
 */
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import { parseArgs } from "node:util";

import { isolate, INSTANCE, MODEL } from "../scenarios/codex-flow.mjs";
import { createProject, launchThread, makeIds, waitForRun } from "../scenarios/flows.mjs";
import { makeGitRepository, sleep, startBackend, unwrapExit } from "../scenarios/harness.mjs";

const MEMBERS = 7;
const TASKS = 243;
const TURNS = 30;

const { values } = parseArgs({ options: { ortresd: { type: "string" }, out: { type: "string" } } });
const repoRoot = NodePath.resolve(import.meta.dirname, "../../..");

let codex;
const start = (options) =>
  startBackend({
    backend: "without-node",
    repoRoot,
    ortresdPath: NodePath.resolve(values.ortresd),
    prepare(folder) {
      codex ??= isolate(folder, repoRoot);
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
    ...options,
  });

/** A team of the size seen in use: 5 MB, more than half of it messages. */
function teamDocument(projectId) {
  const words = (count) => "The part is read, changed and checked again before it ships. ".repeat(count);
  const agents = Array.from({ length: MEMBERS }, (_, at) => ({
    id: `agent-${at}`,
    name: `Member ${at}`,
    groupId: "group",
    x: at * 100,
    y: 0,
    status: "idle",
    prompt: words(330),
  }));
  const tasks = Array.from({ length: TASKS }, (_, at) => ({
    id: `task-${at}`,
    title: `Task ${at}`,
    status: "done",
    assigneeId: `agent-${at % MEMBERS}`,
    detail: words(112),
    history: Array.from({ length: 8 }, (_, step) => ({ at: step, by: "agent-0", note: "seen" })),
  }));
  const messages = Object.fromEntries(
    agents.map(({ id }) => [
      id,
      Array.from({ length: 330 }, (_, at) => ({
        id: `${id}-message-${at}`,
        role: at % 2 ? "assistant" : "user",
        text: words(17),
        createdAt: at,
      })),
    ]),
  );
  return JSON.stringify({
    version: 1,
    projectId,
    agents,
    edges: [],
    groups: [{ id: "group", name: "Team" }],
    tasks,
    messages,
    groupRequests: tasks.slice(0, 200).map(({ id }) => ({ id: `request-${id}`, text: words(34) })),
    events: [],
    updatedAt: 0,
  });
}

const counters = (pid) =>
  JSON.parse(
    NodeChildProcess.execFileSync(
      "powershell.exe",
      [
        "-NoProfile",
        "-Command",
        `$p = Get-Process -Id ${pid}; @{ now = $p.PrivateMemorySize64; peak = $p.PeakPagedMemorySize64 } | ConvertTo-Json -Compress`,
      ],
      { encoding: "utf8" },
    ),
  );
const mebibytes = (bytes) => Math.round((bytes / 1024 / 1024) * 10) / 10;

const ids = makeIds();
let backend = await start({});
const { tmp, token } = backend;
let document;
try {
  const workspace = makeGitRepository(NodePath.join(tmp, "workspace"));
  await createProject(backend.client, ids, workspace, "Memory project");
  document = teamDocument(ids.projectId);
  unwrapExit(
    await backend.client.request("teamWorkspace.save", {
      projectId: ids.projectId,
      state: document,
    }),
    "teamWorkspace.save",
  );
  const message = (turn) => `Write the long report, part ${turn}.`;
  await launchThread(backend.client, {
    commandId: ids.launchCommandId,
    threadId: ids.threadId,
    projectId: ids.projectId,
    title: "A member's chat",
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
} finally {
  await backend.stop({ keep: true });
}

const call = (method, payload) => async (client) =>
  void unwrapExit(await client.request(method, payload), method);
const get = (messagesPerConversation) =>
  call("teamWorkspace.get", {
    projectId: ids.projectId,
    ...(messagesPerConversation === undefined ? {} : { messagesPerConversation }),
  });
const save = call("teamWorkspace.save", {
  projectId: ids.projectId,
  get state() {
    return document;
  },
});
const openThread = (client) =>
  new Promise((resolve, reject) => {
    const thread = client.stream(
      "orchestration.subscribeThread",
      { threadId: ids.threadId },
      () => {
        thread.interrupt();
        resolve();
      },
      (exit) => reject(new Error(`The thread ended: ${JSON.stringify(exit).slice(0, 300)}`)),
    );
  });
const claim = call("teamWorkspace.claimRequest", {
  projectId: ids.projectId,
  requestId: "request-task-1",
  clientId: "memory",
});
const opening = [get(1), get(40), claim, save, get(40)];

const scenarios = {
  nothing: [],
  "team read, last message each": [get(1)],
  "team read, 40 messages each": [get(40)],
  "team read, whole": [get(undefined)],
  "team save": [save],
  "claim a request": [claim],
  "open a member's chat": [openThread],
  "the opening of a team": opening,
  "the opening, ten times": Array.from({ length: 10 }, () => opening).flat(),
};

const lines = [
  `Team document: ${mebibytes(document.length)} MiB. ortresd, private MiB:`,
  "",
  "| Calls | Before | Peak | 5 s after |",
  "| --- | --- | --- | --- |",
];
for (const [name, calls] of Object.entries(scenarios)) {
  backend = await start({ tmp, token });
  try {
    await sleep(3000);
    const before = counters(backend.child.pid);
    for (const one of calls) await one(backend.client);
    await sleep(5000);
    const after = counters(backend.child.pid);
    const row = [name, mebibytes(before.now), mebibytes(after.peak), mebibytes(after.now)];
    lines.push(`| ${row.join(" | ")} |`);
    console.log(row.join("  "));
  } finally {
    await backend.stop({ keep: true });
  }
}
codex.check();

const report = `${lines.join("\n")}\n`;
console.log(report);
if (process.env.GITHUB_STEP_SUMMARY) NodeFS.appendFileSync(process.env.GITHUB_STEP_SUMMARY, report);
if (values.out) {
  NodeFS.mkdirSync(values.out, { recursive: true });
  NodeFS.writeFileSync(NodePath.join(values.out, "rpc.md"), report);
}

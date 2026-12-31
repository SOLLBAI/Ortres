/**
 * The memory of ortresd for the calls that opening a large team makes, on Windows: the peak, what
 * stays while the client is connected, after it left, and with a second small client. Every case
 * gets a server started anew on the same home. With --umdh it instead prints which call stacks hold
 * the memory, idle and after an opening; the program then has to be marked with `gflags +ust`.
 *
 *   node rust/tools/native-memory/rpc.mjs --ortresd <exe> [--umdh <umdh.exe>] [--out <folder>]
 */
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import { parseArgs } from "node:util";

import { isolate, INSTANCE, MODEL } from "../scenarios/codex-flow.mjs";
import { createProject, launchThread, makeIds, waitForRun } from "../scenarios/flows.mjs";
import {
  createRpcClient,
  makeGitRepository,
  sleep,
  startBackend,
  unwrapExit,
} from "../scenarios/harness.mjs";

const MEMBERS = 7;
const TASKS = 243;
const TURNS = 30;

const { values } = parseArgs({
  options: { ortresd: { type: "string" }, umdh: { type: "string" }, out: { type: "string" } },
});
const repoRoot = NodePath.resolve(import.meta.dirname, "../../..");

/** The web and native app ask for large answers in parts, which the harness's client cannot join. */
let inParts = true;
globalThis.WebSocket = class extends globalThis.WebSocket {
  addEventListener(type, listener, options) {
    if (type !== "message") return super.addEventListener(type, listener, options);
    let held = "";
    super.addEventListener(
      type,
      ({ data }) => {
        if (data.startsWith("\u001e")) {
          held += data.slice(1);
          return;
        }
        const whole = held + data;
        held = "";
        listener({ data: whole });
      },
      options,
    );
  }
};

async function connect(origin, token) {
  const response = await fetch(`${origin}/api/auth/websocket-ticket/rpc`, {
    method: "POST",
    headers: { authorization: `Bearer ${token}` },
  });
  const { ticket } = await response.json();
  const url = new URL("/ws", origin.replace(/^http/, "ws"));
  url.search = `?orchestrationProtocol=2&wsTicket=${encodeURIComponent(ticket)}`;
  if (inParts) url.search += "&frameParts=1";
  const client = createRpcClient(url.toString());
  await client.ready;
  return client;
}

const disconnect = async (client) => {
  const closed = new Promise((resolve) => client.ws.addEventListener("close", resolve));
  client.close();
  await closed;
};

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

const powershell = (args) =>
  NodeChildProcess.execFileSync("powershell.exe", ["-NoProfile", "-ExecutionPolicy", "Bypass", ...args], {
    encoding: "utf8",
  });
const heapOf = (pid) =>
  powershell(["-File", NodePath.join(import.meta.dirname, "heap.ps1"), "-Id", String(pid)]).trim();

async function measureMemory() {
  const cases = {
    nothing: [[], true],
    "team read, 40 messages each": [[get(40)], true],
    "team save": [[save], true],
    "the opening of a team": [opening, true],
    "the opening, without frame parts": [opening, false],
  };
  const lines = [
    `Team document: ${mebibytes(document.length)} MiB. ortresd, private MiB:`,
    "",
    "| Calls | Before | Peak | Connected | Client gone | Second small client |",
    "| --- | --- | --- | --- | --- | --- |",
  ];
  const heaps = [];
  for (const [name, [calls, parts]] of Object.entries(cases)) {
    inParts = parts;
    backend = await start({ tmp, token });
    try {
      const { pid } = backend.child;
      await disconnect(backend.client);
      let client = await connect(backend.origin, token);
      await sleep(3000);
      const before = counters(pid);
      for (const one of calls) await one(client);
      await sleep(5000);
      const connected = counters(pid);
      heaps.push(`${name}, connected\n${heapOf(pid)}`);
      await disconnect(client);
      await sleep(5000);
      const gone = counters(pid);
      heaps.push(`${name}, client gone\n${heapOf(pid)}`);
      client = await connect(backend.origin, token);
      await claim(client);
      await sleep(5000);
      const second = counters(pid);
      client.close();
      const row = [before.now, connected.peak, connected.now, gone.now, second.now].map(mebibytes);
      lines.push(`| ${[name, ...row].join(" | ")} |`);
    } finally {
      await backend.stop({ keep: true });
    }
  }
  return `${lines.join("\n")}\n\n\`\`\`\n${heaps.join("\n\n")}\n\`\`\`\n`;
}

/** The stacks of a `umdh` log, those holding the most first. */
function largestStacks(log, count) {
  const stacks = [];
  for (const block of log.split(/\r?\n\r?\n/)) {
    const [head, ...frames] = block.trim().split(/\r?\n/);
    const bytes = /^([0-9A-Fa-f]+) bytes (?:\+ [0-9A-Fa-f]+ at [0-9A-Fa-f]+ by|in (?:0x)?[0-9A-Fa-f]+ allocations)/.exec(head);
    if (bytes === null) continue;
    stacks.push({ bytes: Number.parseInt(bytes[1], 16), frames });
  }
  return { total: stacks.reduce((sum, { bytes }) => sum + bytes, 0), top: stacks.sort((a, b) => b.bytes - a.bytes).slice(0, count) };
}

/** Frames that say who asked, not how the memory was made. */
const telling = (frames) =>
  frames
    .map((frame) => frame.trim().replace(/^[0-9A-Fa-f`]+\s*:\s*/, ""))
    .filter((frame) => !/^(ntdll!|ortresd!(alloc::|__rdl_|__rust_|std::alloc|realloc|malloc))/i.test(frame))
    .slice(0, 9);

async function heldByStacks() {
  const out = values.out ?? tmp;
  NodeFS.mkdirSync(out, { recursive: true });
  const dump = (name) => {
    const file = NodePath.join(out, `${name}.umdh.txt`);
    NodeChildProcess.execFileSync(values.umdh, [`-p:${backend.child.pid}`, `-f:${file}`], {
      env: { ...process.env, _NT_SYMBOL_PATH: NodePath.dirname(NodePath.resolve(values.ortresd)) },
      stdio: "inherit",
    });
    const log = NodeFS.readFileSync(file, "utf8");
    const { total, top } = largestStacks(log, 30);
    const text = top.map(({ bytes, frames }) => `${(bytes / 1024).toFixed(0)} KiB\n  ${telling(frames).join("\n  ")}`);
    const sample = top.length === 0 ? [log.slice(0, 4000)] : [];
    return `## ${name}: ${mebibytes(total)} MiB in the stacks read\n\`\`\`\n${[...text, ...sample].join("\n")}\n\`\`\`\n`;
  };
  backend = await start({ tmp, token });
  try {
    await disconnect(backend.client);
    await sleep(10_000);
    const idle = dump("idle");
    const client = await connect(backend.origin, token);
    for (const one of opening) await one(client);
    await disconnect(client);
    await sleep(5000);
    return `${idle}\n${dump("after an opening, client gone")}`;
  } finally {
    await backend.stop({ keep: true });
  }
}

const report = values.umdh === undefined ? await measureMemory() : await heldByStacks();
codex.check();
console.log(report);
if (process.env.GITHUB_STEP_SUMMARY) NodeFS.appendFileSync(process.env.GITHUB_STEP_SUMMARY, report);
if (values.out) {
  NodeFS.mkdirSync(values.out, { recursive: true });
  NodeFS.writeFileSync(NodePath.join(values.out, values.umdh ? "stacks.md" : "rpc.md"), report);
}

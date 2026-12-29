// @effect-diagnostics nodeBuiltinImport:off globalConsole:off globalDate:off - Records what the real `t3 thread` prints and asks of a server.
import { requireGoldenPath } from "./rust-golden-home.ts";
import {
  makeDatabase,
  makeFolder,
  plain,
  recordParsed,
  run,
  writeGolden,
} from "./rust-command-line-recorder.ts";

import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodeHttp from "node:http";
import type * as NodeNet from "node:net";
import * as NodePath from "node:path";

const [target] = process.argv.slice(2);
if (target === undefined) {
  throw new Error("Usage: rust-command-line-thread-golden.ts <output.json>");
}
const output = NodePath.resolve(target);

type Json =
  | null
  | boolean
  | number
  | string
  | ReadonlyArray<Json>
  | { readonly [key: string]: Json };

/** What the server says to one tool call: a `CallToolResult`, or a JSON-RPC error. */
type Answer = { readonly result: Json } | { readonly error: Json };

interface Case {
  readonly name: string;
  readonly args: ReadonlyArray<string>;
  /** In turn for each call of a tool; the last one is for every call after it. */
  readonly answers: Readonly<Record<string, ReadonlyArray<Answer>>>;
  /** Needs the repository that `makeRepository` makes. */
  readonly git?: true;
}

const data = (value: Json): Answer => ({ result: { structuredContent: value } });
const refusal = (text: string): Answer => ({
  result: { isError: true, content: [{ type: "text", text }] },
});

const time = "2026-01-01T00:00:00.000Z";
const project = (id: string, title: string, workspaceRoot: string) => ({
  id,
  title,
  workspaceRoot,
});
const projects = (list: ReadonlyArray<Json>, nextCursor: number | null = null) =>
  data({ projects: list, nextCursor });
const app = projects([project("project-1", "Shop", "$/app")]);

const item = (threadId: string, more: { readonly [key: string]: Json } = {}) => ({
  threadId,
  projectId: "project-1",
  title: `Title of ${threadId}`,
  createdBy: "user",
  creationSource: "web",
  status: "idle",
  latestRunId: null,
  providerInstanceId: "codex",
  model: "test",
  runtimeMode: "full-access",
  interactionMode: "default",
  linkedPullRequest: null,
  settled: false,
  settledAt: null,
  snoozed: false,
  snoozedUntil: null,
  parentThreadId: null,
  relationshipToParent: null,
  itemCount: 0,
  createdAt: time,
  updatedAt: time,
  ...more,
});
const link = {
  projectId: "project-1",
  repository: "o/r",
  number: 7,
  url: "https://example.test/o/r/pull/7",
};
const everything = {
  link: "https://example.test/thread",
  latestRunId: "run-1",
  linkedPullRequest: link,
  pullRequests: [
    {
      url: link.url,
      host: "example.test",
      repository: "o/r",
      number: 7,
      source: "agent",
      state: null,
      watching: true,
      watchStartedAt: time,
    },
  ],
  pullRequestCount: 1,
  openPullRequestCount: 1,
  settled: true,
  settledAt: time,
  pinned: true,
  blockedOnThreadWait: false,
  pendingBackgroundTasks: [
    { kind: "command", taskId: " task ", description: "Tests", awaited: true },
    { taskId: "two", kind: "subagent", childThreadId: "child" },
  ],
  delegatedFrom: { title: "Remote", threadId: "remote", environmentId: "env-1" },
};
const listed = (threads: ReadonlyArray<Json>, nextCursor: number | null = null) =>
  data({ projectId: "project-1", currentThreadId: null, threads, nextCursor, total: 9 });

const detail = (more: { readonly [key: string]: Json } = {}) => ({
  ...item("thread-1"),
  activeRunId: null,
  titleRegeneration: null,
  branch: null,
  worktreePath: null,
  runCount: 1,
  pendingRequestCount: 0,
  archived: false,
  ...more,
});
const turn = (
  position: number,
  type: string,
  text: string | null,
  more: { readonly [key: string]: Json } = {},
) => ({
  position,
  visibility: "local",
  sourceThreadId: "thread-1",
  itemId: `item-${position}`,
  runId: "run-1",
  messageId: null,
  createdBy: type === "user_message" ? "user" : "agent",
  creationSource: "web",
  type,
  status: "completed",
  title: null,
  text,
  textTruncated: false,
  updatedAt: time,
  ...more,
});
const runOf = (ordinal: number, status: string) => ({
  runId: `run-${ordinal}`,
  ordinal,
  status,
  providerInstanceId: "codex",
  model: "test",
  requestedAt: time,
  startedAt: time,
  completedAt: null,
});
const page = (
  items: ReadonlyArray<Json>,
  more: { readonly [key: string]: Json } = {},
  thread: { readonly [key: string]: Json } = {},
) =>
  data({
    thread: detail(thread),
    recentRuns: [],
    items,
    nextPosition: null,
    hasMore: false,
    ...more,
  });
const waited = (runId: string, status: string, more: { readonly [key: string]: Json } = {}) =>
  data({ threadId: "thread-1", runId, status, timedOut: false, ...more });
const timedOut = waited("run-1", "running", { timedOut: true });
const launched = data({ runId: "run-1", projectId: "project-1", threadId: "thread-1" });
const sent = (delivery: string) =>
  data({
    delivery,
    status: "queued",
    runId: "run-1",
    messageId: "message-1",
    threadId: "thread-1",
  });
const reply = turn(1, "assistant_message", "All done.");
const list = ["thread", "list", "--project", "project-1"];
const start = ["thread", "start", "project-1"];
const send = ["thread", "send", "thread-1", "Go on"];
const show = ["thread", "show", "thread-1"];
const one = { t3_project_list: [app] };

const failure = (code: string, message: string) =>
  refusal(JSON.stringify({ _tag: "OrchestratorMcpFailure", code, message }));

const cases: ReadonlyArray<Case> = [
  {
    name: "lists every page without subagents",
    args: list,
    answers: {
      t3_project_list: [
        projects([project("other", "Other", "$/lib")], 1),
        projects([project("project-1", "Shop", "$/app")]),
      ],
      t3_thread_list: [
        listed(
          [
            item("one", { status: "running" }),
            item("two", { parentThreadId: "one", relationshipToParent: "subagent" }),
          ],
          2,
        ),
        listed([
          item("three", { parentThreadId: "one", relationshipToParent: "fork", status: "waiting" }),
          item("four", { ...everything, status: "interrupted", title: "Émoji 😀" }),
        ]),
      ],
    },
  },
  {
    name: "prints a list as JSON in the order of the contract, without what it does not know",
    args: [...list, "--json"],
    answers: {
      ...one,
      t3_thread_list: [listed([item(" one ", { ...everything, unknown: 1 }), item("two")])],
    },
  },
  { name: "prints an empty list", args: list, answers: { ...one, t3_thread_list: [listed([])] } },
  {
    name: "prints an empty list as JSON",
    args: [...list, "--json"],
    answers: { ...one, t3_thread_list: [listed([])] },
  },
  {
    name: "refuses a list that does not fit the contract",
    args: list,
    answers: { ...one, t3_thread_list: [listed([item("one", { status: "asleep" })])] },
  },
  {
    name: "refuses a list with a blank id",
    args: list,
    answers: { ...one, t3_thread_list: [listed([item(" ")])] },
  },
  {
    name: "refuses a result without data",
    args: list,
    answers: { t3_project_list: [{ result: { content: [] } }] },
  },
  {
    name: "finds the project of this folder",
    args: ["thread", "list"],
    answers: {
      t3_project_list: [projects([project("here", "Here", "$")])],
      t3_thread_list: [listed([])],
    },
  },
  {
    name: "finds the deepest project of a path that is not there",
    args: ["thread", "list", "--project", "app/inner/gone"],
    answers: {
      t3_project_list: [
        projects([
          project("all", "All", "$"),
          project("inner", "Inner", "$/app/inner"),
          project("app", "App", "$/app"),
          project("sibling", "Sibling", "$/app/inn"),
        ]),
      ],
      t3_thread_list: [listed([])],
    },
  },
  {
    name: "finds no project",
    args: ["thread", "list", "--project", "lib"],
    answers: one,
  },
  {
    name: "finds the project of a worktree",
    args: ["thread", "list", "--project", "worktree/part"],
    git: true,
    answers: {
      t3_project_list: [
        projects([project("part", "Part", "$/repository/part"), project("lib", "Lib", "$/lib")]),
      ],
      t3_thread_list: [listed([])],
    },
  },
  {
    name: "does not choose between two projects of a worktree",
    args: ["thread", "list", "--project", "worktree"],
    git: true,
    answers: {
      t3_project_list: [
        projects([project("one", "One", "$/repository"), project("two", "Two", "$/second")]),
      ],
    },
  },
  {
    name: "finds no project of a worktree",
    args: ["thread", "list", "--project", "worktree"],
    git: true,
    answers: { t3_project_list: [projects([project("part", "Part", "$/repository/part")])] },
  },
  {
    name: "says what a tool refused",
    args: list,
    answers: {
      ...one,
      t3_thread_list: [failure("target_required", "Say which project.")],
    },
  },
  {
    name: "says the text of another refusal",
    args: list,
    answers: { ...one, t3_thread_list: [refusal("Plain text")] },
  },
  {
    name: "says the text of a refusal with an unknown code",
    args: list,
    answers: { ...one, t3_thread_list: [failure("new_code", "Say which project.")] },
  },
  {
    name: "says that a tool failed without a word",
    args: list,
    answers: { ...one, t3_thread_list: [{ result: { isError: true } }] },
  },
  {
    name: "says that the arguments were refused",
    args: list,
    answers: { ...one, t3_thread_list: [{ error: { code: -32602, message: "Bad\n  value" } }] },
  },
  {
    name: "says that the request was refused",
    args: list,
    answers: { ...one, t3_thread_list: [{ error: { code: -32000, message: "Not now" } }] },
  },
  {
    name: "names a tool that the server has not",
    args: list,
    answers: {
      t3_project_list: [{ error: { code: -32602, message: "Tool 't3_project_list' not found" } }],
    },
  },
  {
    name: "starts",
    args: [...start, " First line \nSecond"],
    answers: { ...one, t3_thread_launch: [launched] },
  },
  {
    name: "starts with every option",
    args: [
      ...start,
      "Fix it",
      "--title",
      " A title ",
      "--generate-title",
      "--provider",
      "claude",
      "--model",
      "big",
      "--option",
      "effort=high",
      "--option= fastMode = true ",
      "--option",
      "x=a=b",
      "--option",
      "y=false",
      "--worktree",
      "main",
      "--branch",
      "fix",
      "--profile",
      "reviewer",
      "--output-schema",
      "docs/schema.json",
      "--json",
    ],
    answers: { ...one, t3_thread_launch: [launched] },
  },
  {
    name: "shortens a long title",
    args: [...start, `${"a".repeat(78)}😀 and more`],
    answers: { ...one, t3_thread_launch: [launched] },
  },
  {
    name: "does not wait for a thread without a run",
    args: [...start, "Fix it", "--wait"],
    answers: {
      ...one,
      t3_thread_launch: [data({ threadId: "thread-1", projectId: "project-1", runId: null })],
    },
  },
  { name: "needs a message", args: [...start, " "], answers: {} },
  { name: "needs a message from stdin", args: [...start, "-"], answers: {} },
  { name: "needs a title", args: [...start, "x", "--title", " "], answers: {} },
  { name: "needs a model", args: [...start, "x", "--provider", "a"], answers: {} },
  { name: "needs a provider", args: [...start, "x", "--model", "a"], answers: {} },
  { name: "needs both for an option", args: [...start, "x", "--option", "a=b"], answers: {} },
  {
    name: "needs a value of an option",
    args: [...start, "x", "--provider", "a", "--model", "b", "--option", "effort="],
    answers: {},
  },
  {
    name: "takes an option once",
    args: [...start, "x", "--provider", "a", "--model", "b", "--option", "a=1", "--option", "a=2"],
    answers: {},
  },
  { name: "needs a base for a branch", args: [...start, "x", "--branch", "b"], answers: {} },
  {
    name: "needs a schema that is there",
    args: [...start, "x", "--output-schema", "docs/none.json"],
    answers: {},
  },
  {
    name: "needs a schema that is an object",
    args: [...start, "x", "--output-schema", "docs/list.json"],
    answers: {},
  },
  { name: "sends", args: send, answers: { t3_thread_send: [sent("started")] } },
  { name: "queues", args: send, answers: { t3_thread_send: [sent("queued")] } },
  {
    name: "sends with a schema and prints JSON",
    args: [
      "thread",
      "send",
      " thread-1 ",
      "Go on",
      "--json",
      "--output-schema",
      "docs/schema.json",
    ],
    answers: { t3_thread_send: [sent("steered")] },
  },
  { name: "needs a thread id", args: ["thread", "send", " ", "Go on"], answers: {} },
  {
    name: "shows a thread",
    args: show,
    answers: {
      t3_thread_read: [
        page([], {}, { itemCount: 3 }),
        page([
          turn(0, "user_message", "Hello"),
          turn(1, "tool_call", "ls"),
          turn(2, "user_message", "Woken", { createdBy: "system" }),
          turn(3, "assistant_message", null),
        ]),
      ],
    },
  },
  {
    name: "shows where a thread that failed runs and what it waits for",
    args: show,
    answers: {
      t3_thread_read: [
        page(
          [],
          {},
          {
            status: "failed",
            latestRunId: "run-1",
            worktreePath: "/worktree",
            pendingRequestCount: 2,
          },
        ),
        page(
          [],
          {},
          {
            status: "failed",
            latestRunId: "run-1",
            worktreePath: "/worktree",
            pendingRequestCount: 2,
          },
        ),
        page([
          turn(0, "error", "First"),
          turn(1, "error", "Last"),
          turn(2, "assistant_message", "x"),
        ]),
      ],
    },
  },
  {
    name: "shows the end of a long thread as JSON",
    args: [...show, "--messages", "3", "--json"],
    answers: {
      t3_thread_read: [
        page([], {}, { ...everything, itemCount: 450, lastTitleRegeneration: null }),
        page([turn(350, "tool_call", "x"), turn(399, "assistant_message", "Later")], {
          nextPosition: 399,
          hasMore: true,
        }),
        page([turn(449, "user_message", "Last")], {}, { branch: "main", itemCount: 451 }),
        page(
          [
            turn(150, "user_message", "Old"),
            turn(200, "assistant_message", "Cut", { textTruncated: true, nextTextOffset: 3 }),
            turn(349, "user_message", "Late"),
            turn(350, "user_message", "Known"),
          ],
          { nextPosition: 350, hasMore: true },
        ),
        page([turn(200, "assistant_message", " off", { textTruncated: true, nextTextOffset: 7 })]),
        page([turn(200, "assistant_message", " here.")]),
      ],
    },
  },
  {
    name: "shows no message",
    args: [...show, "--messages", "-2"],
    answers: {
      t3_thread_read: [page([], {}, { itemCount: 1 }), page([reply, turn(2, "user_message", "x")])],
    },
  },
];

/** Those that ask more than once, so that a test needs a clock of its own. */
const waits: ReadonlyArray<Case> = [
  {
    name: "waits for the run of a start and prints its reply",
    args: [...start, "Fix it", "--wait"],
    answers: {
      ...one,
      t3_thread_launch: [launched],
      t3_thread_wait: [timedOut, waited("run-2", "completed")],
      t3_thread_read: [
        page([]),
        page([], { recentRuns: [runOf(2, "completed"), runOf(1, "completed")] }),
        page([
          turn(0, "assistant_message", "Before", { runId: "run-1" }),
          turn(1, "assistant_message", "First", { runId: "run-2" }),
          turn(2, "assistant_message", "All", {
            runId: "run-2",
            textTruncated: true,
            nextTextOffset: 3,
          }),
        ]),
        page([turn(2, "assistant_message", " done.")]),
      ],
    },
  },
  {
    name: "prints the reply, the run and the output as JSON",
    args: [...send, "--wait", "--json"],
    answers: {
      t3_thread_send: [sent("queued")],
      t3_thread_wait: [
        timedOut,
        waited("run-1", "completed", { output: { b: [1, 2.5], a: null } }),
      ],
      t3_thread_read: [page([reply])],
    },
  },
  {
    name: "says why a run failed",
    args: [...send, "--wait"],
    answers: {
      t3_thread_send: [sent("queued")],
      t3_thread_wait: [timedOut, waited("run-1", "failed")],
      t3_thread_read: [page([turn(0, "error", "Out of credits"), reply])],
    },
  },
  {
    name: "says that a run was interrupted, also as JSON",
    args: [...send, "--wait", "--json"],
    answers: {
      t3_thread_send: [sent("queued")],
      t3_thread_wait: [timedOut, waited("run-1", "interrupted")],
      t3_thread_read: [page([])],
    },
  },
  {
    name: "stops for a question",
    args: [...send, "--wait", "--json"],
    answers: {
      t3_thread_send: [sent("queued")],
      t3_thread_wait: [timedOut],
      t3_thread_read: [page([]), page([], {}, { pendingRequestCount: 1 })],
    },
  },
  {
    name: "leaves the question of a later run",
    args: [...send, "--wait"],
    answers: {
      t3_thread_send: [sent("queued")],
      t3_thread_wait: [timedOut, timedOut, waited("run-1", "completed")],
      t3_thread_read: [page([], {}, { pendingRequestCount: 1 }), page([reply])],
    },
  },
  {
    name: "follows the run that background work woke",
    args: [...send, "--wait", "--json"],
    answers: {
      t3_thread_send: [sent("started")],
      t3_thread_wait: [
        waited("run-0", "idle"),
        waited("run-1", "completed"),
        timedOut,
        waited("run-1", "completed", { resultRun: { runId: "run-1", status: "completed" } }),
        waited("run-1", "completed", {
          resultRun: { runId: "run-2", status: "completed" },
          output: 5,
        }),
      ],
      t3_thread_read: [
        page([], { recentRuns: [runOf(1, "completed")] }),
        page([]),
        page([], { recentRuns: [runOf(1, "completed")] }),
        page([], { recentRuns: [runOf(1, "completed")] }),
        page([], { recentRuns: [runOf(1, "completed"), runOf(2, "running")] }),
        page([reply]),
        page([], { recentRuns: [runOf(1, "completed"), runOf(2, "completed")] }),
        page([reply]),
        page([reply, turn(4, "assistant_message", "Woken and done.", { runId: "run-2" })]),
      ],
    },
  },
  {
    name: "gives up on a wake that does not come",
    args: [...send, "--wait"],
    answers: {
      t3_thread_send: [sent("started")],
      t3_thread_wait: [
        waited("run-0", "idle"),
        waited("run-1", "completed"),
        timedOut,
        waited("run-1", "completed"),
      ],
      t3_thread_read: [page([reply], { recentRuns: [runOf(1, "completed")] })],
    },
  },
  {
    name: "keeps its reply when someone else sends",
    args: [...send, "--wait"],
    answers: {
      t3_thread_send: [sent("started")],
      t3_thread_wait: [
        waited("run-0", "idle"),
        waited("run-1", "completed"),
        waited("run-1", "completed", { resultRun: { runId: "run-2", status: "failed" } }),
      ],
      t3_thread_read: [
        page([], { recentRuns: [runOf(1, "completed"), runOf(2, "failed")] }),
        page([reply, turn(3, "user_message", "Mine", { runId: "run-2" })]),
      ],
    },
  },
  {
    name: "stops for the question of a woken run",
    args: [...send, "--wait"],
    answers: {
      t3_thread_send: [sent("started")],
      t3_thread_wait: [waited("run-0", "idle"), waited("run-1", "completed"), timedOut],
      t3_thread_read: [
        page([], { recentRuns: [runOf(1, "completed")] }),
        page([], {}, { pendingRequestCount: 1 }),
      ],
    },
  },
  {
    name: "gives the result of a woken run that failed",
    args: [...send, "--wait", "--json"],
    answers: {
      t3_thread_send: [sent("started")],
      t3_thread_wait: [
        waited("run-0", "idle"),
        waited("run-1", "completed"),
        waited("run-1", "completed", { resultRun: { runId: "run-2", status: "failed" } }),
      ],
      t3_thread_read: [
        page([], { recentRuns: [runOf(1, "completed"), runOf(2, "failed")] }),
        page([reply]),
        page([turn(3, "error", "It broke", { runId: "run-2" })]),
      ],
    },
  },
];

interface Message {
  readonly id?: Json;
  readonly method?: string;
  readonly params?: { readonly name: string; readonly arguments: Json };
}

const deep = (value: unknown, change: (text: string) => string): unknown =>
  JSON.parse(JSON.stringify(value), (_, inner: unknown) =>
    typeof inner === "string" ? change(inner) : inner,
  );

let answers: Case["answers"] = {};
let folder = "";
let calls: Array<unknown> = [];
let wire: Array<unknown> = [];
const server = NodeHttp.createServer((request, response) => {
  let body = "";
  request.setEncoding("utf8").on("data", (text: string) => (body += text));
  request.on("end", () => {
    const message: Message = body === "" ? {} : JSON.parse(body);
    wire.push({
      method: request.method,
      url: request.url,
      isSignedIn: /^Bearer \S+$/u.test(request.headers.authorization ?? ""),
      session: request.headers["mcp-session-id"] ?? null,
      version: request.headers["mcp-protocol-version"] ?? null,
      message,
    });
    const say = (status: number, value?: unknown) => {
      const type = value === undefined ? {} : { "content-type": "application/json" };
      response.writeHead(status, { "mcp-session-id": "session-1", ...type });
      response.end(value === undefined ? undefined : JSON.stringify(value));
    };
    if (message.method === "initialize") {
      say(200, { jsonrpc: "2.0", id: message.id, result: { protocolVersion: "2025-06-18" } });
    } else if (message.method === "tools/call" && message.params !== undefined) {
      const { name, arguments: given } = message.params;
      const before = calls.filter((call) => (call as { tool: string }).tool === name).length;
      calls.push({ tool: name, arguments: given });
      const known = answers[name];
      const answer = known?.[Math.min(before, known.length - 1)];
      if (answer === undefined) throw new Error(`Nobody expects ${name}`);
      const said = deep(answer, (text) => text.replace(/^\$/u, () => folder)) as Answer;
      say(200, { jsonrpc: "2.0", id: message.id, ...said });
    } else {
      say(202);
    }
  });
});
await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
const origin = `http://127.0.0.1:${(server.address() as NodeNet.AddressInfo).port}`;

const git = (cwd: string, args: ReadonlyArray<string>) =>
  NodeChildProcess.execFileSync("git", args, { cwd: requireGoldenPath(cwd), stdio: "pipe" });

/** `worktree` and `second` are worktrees of `repository`. */
const makeRepository = () => {
  const repository = NodePath.join(folder, "repository");
  NodeFS.mkdirSync(NodePath.join(repository, "part"), { recursive: true });
  NodeFS.writeFileSync(NodePath.join(repository, "part", "file"), "x");
  git(repository, ["init", "--quiet", "-b", "main"]);
  git(repository, ["add", "."]);
  const who = ["-c", "user.name=Test", "-c", "user.email=test@example.test"];
  git(repository, [...who, "-c", "commit.gpgsign=false", "commit", "--quiet", "-m", "One"]);
  for (const name of ["worktree", "second"]) {
    git(repository, ["worktree", "add", "--quiet", "-b", name, NodePath.join(folder, name)]);
  }
};

const write = (path: string, contents: unknown) =>
  NodeFS.writeFileSync(NodePath.join(folder, path), JSON.stringify(contents));
const recordServer = (pid: number, at: string) =>
  write("home/userdata/server-runtime.json", {
    version: 1,
    pid,
    port: 1,
    origin: at,
    startedAt: time,
  });

const record = async (list: ReadonlyArray<Case>) => {
  const recorded = [];
  for (const each of list) {
    answers = each.answers;
    calls = [];
    const { code, stdout, stderr } = await run(each.args, folder);
    recorded.push({
      ...each,
      code,
      stdout: plain(stdout, folder),
      stderr: plain(stderr, folder),
      calls: deep(calls, (text) => plain(text, folder)),
    });
  }
  return recorded;
};

const parsed = await recordParsed([
  ["thread", "--help"],
  ["thread"],
  ["thread", "list", "--help"],
  ["thread", "start", "--help"],
  ["thread", "send", "--help"],
  ["thread", "show", "--help"],
  ["thread", "shw"],
  ["thread", "list", "extra"],
  ["thread", "list", "--dev-url", "http://a.test"],
  ["thread", "start"],
  ["thread", "start", "app"],
  ["thread", "start", "app", "x", "y"],
  ["thread", "start", "app", "x", "--option"],
  ["thread", "start", "app", "x", "--title", "a", "--title", "b"],
  ["thread", "send", "one"],
  ["thread", "show"],
  ["thread", "show", "one", "--messages", "many"],
  ["thread", "show", "one", "--messages", "1.5"],
]);
folder = makeFolder("thread");
await makeDatabase(folder);
NodeFS.mkdirSync(NodePath.join(folder, "app", "inner"));
write("docs/schema.json", { type: "object", properties: { a: { type: "number", minimum: 1 } } });
write("docs/list.json", []);
makeRepository();
const none = await run(["thread", "list"], folder);
// Above the highest process id of Linux.
recordServer(4_194_305, origin);
const dead = await run(["thread", "list"], folder);
if (wire.length > 0) throw new Error("A dead server was asked");
recordServer(process.pid, origin);
const recorded = await record(cases);
const waiting = await record(waits);
wire = [];
await record(cases.slice(0, 1));
const wireOfFirst = wire;
const sessions = await run(["auth", "session", "list", "--json"], folder);
if (JSON.parse(sessions.stdout).length > 0) throw new Error("A session was left");
await new Promise((resolve) => server.close(resolve));
const closed = await run(["thread", "list"], folder);
const said = ({ code, stdout, stderr }: typeof none) => ({
  code,
  stdout: plain(stdout, folder),
  stderr: plain(stderr, folder).replace(origin, "<origin>"),
});
writeGolden(output, {
  parsed,
  cases: recorded,
  waits: waiting,
  wire: wireOfFirst,
  none: said(none),
  dead: said(dead),
  closed: said(closed),
});

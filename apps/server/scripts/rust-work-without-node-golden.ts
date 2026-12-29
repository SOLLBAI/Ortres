// @effect-diagnostics nodeBuiltinImport:off globalConsole:off globalDate:off processEnv:off - Records what this server answers and does for scheduled tasks, clones and team saves, for ortresd without Node.
import "./rust-golden-home.ts";

import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { ScheduledTaskId, ThreadId } from "@ortres/contracts";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import * as Logger from "effect/Logger";
import * as Option from "effect/Option";
import * as Scope from "effect/Scope";
import * as SqlClient from "effect/sql/SqlClient";
import * as TestClock from "effect/testing/TestClock";

import { decodeRuntimeConfig } from "../src/cloud/config.ts";
import * as ServerConfig from "../src/config.ts";
import * as RuntimeLayer from "../src/orchestration-v2/runtimeLayer.ts";
import * as ThreadLaunchService from "../src/orchestration-v2/ThreadLaunchService.ts";
import * as ThreadManagementService from "../src/orchestration-v2/ThreadManagementService.ts";
import * as OrtresdProjectClones from "../src/ortresd/OrtresdProjectClones.ts";
import * as SqlitePersistence from "../src/persistence/Sqlite.ts";
import * as ManagedPolicy from "../src/policy/ManagedPolicy.ts";
import * as ManagedProjectFolders from "../src/project/ManagedProjectFolders.ts";
import * as ProjectEnrichmentService from "../src/project/ProjectEnrichmentService.ts";
import * as ProjectFaviconResolver from "../src/project/ProjectFaviconResolver.ts";
import * as RepositoryIdentityResolver from "../src/project/RepositoryIdentityResolver.ts";
import * as ScheduledTaskService from "../src/scheduledTasks/ScheduledTaskService.ts";
import * as Scheduler from "../src/scheduling/Scheduler.ts";
import * as SecretRequests from "../src/secrets/SecretRequests.ts";
import * as ServerSettings from "../src/serverSettings.ts";
import { workflowWriteRefusal } from "../src/team/teamLiveWork.ts";
import * as VcsStatusBroadcaster from "../src/vcs/VcsStatusBroadcaster.ts";
import * as WorkspacePaths from "../src/workspace/WorkspacePaths.ts";

const [target] = process.argv.slice(2);
if (target === undefined) {
  throw new Error("Usage: rust-work-without-node-golden.ts <output.json>");
}
const output = NodePath.resolve(target);
// Fixed times are read in the server's zone.
process.env.TZ = "UTC";

type Json = Record<string, unknown>;
const silent = Logger.layer([]);

const member = (id: string, more: Json = {}): Json => ({
  id,
  name: `Name of ${id}`,
  role: "Member",
  providerInstanceId: "codex",
  harness: "Codex",
  model: "gpt-5",
  skills: [],
  status: "idle",
  currentTask: "",
  progress: 0,
  parentId: id === "m" ? null : "m",
  groupId: "team-1",
  threadId: `thread-${id}`,
  instructions: "",
  maxDelegationDepth: 3,
  executionMode: "manual",
  x: 0,
  y: 0,
  ...more,
});
const link = (id: string, source: string, to: string, more: Json = {}): Json => ({
  id,
  source,
  target: to,
  kind: "delegation",
  condition: "always",
  ...more,
});
const team = (more: Json = {}, members: Json = {}): Json => ({
  version: 1,
  projectId: "project-1",
  agents: ["m", "w", "o"].map((id) => member(id, members[id] as Json | undefined)),
  edges: [link("e1", "m", "w"), link("e2", "m", "o")],
  groups: [
    { id: "team-1", name: "Delivery", leaderId: "m" },
    { id: "team-2", name: "Other" },
  ],
  tasks: [],
  updatedAt: "2026-12-05T00:00:00.000Z",
  ...more,
});
const running = (status: string) => [
  { messageId: "ask-1", agentId: "m", groupId: "team-1", status },
];
const answered = (more: Json = {}) => ({
  "team-1": [
    { id: "ask-1", role: "user", text: "draw it" },
    { id: "answer-1", senderId: "m", requestId: "ask-1", workflowApplied: true, ...more },
  ],
});
const moved = team({}, { w: { x: 120 } });
const task = (agentId: string, status: string): Json => ({
  id: `task-${agentId}`,
  agentId,
  title: "Work",
  status,
  progress: 10,
  startedAt: "2026-12-05T00:00:00.000Z",
  finishedAt: null,
  result: "",
});

/** The members' shells, by thread. A thread that is not named has none. */
type Shells = Readonly<Record<string, Json>>;
const idle: Json = { status: "idle", activeRunId: null, pendingRuntimeRequest: null };
const refusals: ReadonlyArray<readonly [string, unknown, unknown, Shells]> = [
  ["same", team(), team(), { "thread-w": { ...idle, activeRunId: "run-1" } }],
  ["moved.idle", team(), moved, { "thread-w": idle }],
  ["moved.noShells", team(), moved, {}],
  ["moved.run", team(), moved, { "thread-w": { ...idle, activeRunId: "run-1" } }],
  [
    "moved.question",
    team(),
    moved,
    { "thread-o": { ...idle, pendingRuntimeRequest: { kind: "approval" } } },
  ],
  ["moved.activity", team(), moved, { "thread-o": { ...idle, activityRunStatus: "running" } }],
  ...["queued", "preparing", "starting", "running", "waiting", "failed", "completed"].map(
    (status) => [`moved.${status}`, team(), moved, { "thread-m": { ...idle, status } }] as const,
  ),
  ["marked", team({}, { w: { status: "running" } }), moved, {}],
  ["task", team({ tasks: [task("w", "running")] }), moved, {}],
  ["prompt", team({}, { o: { status: "running" } }), team({}, { o: { instructions: "Go" } }), {}],
  ["parent", team({}, { o: { status: "running" } }), team({}, { o: { parentId: "w" } }), {}],
  ["negativeZero", team({}, { o: { status: "running" } }), team({}, { o: { x: -0 } }), {}],
  [
    "links.order",
    team({}, { o: { status: "running" } }),
    team({ edges: [link("e2", "m", "o"), link("e1", "m", "w")] }),
    {},
  ],
  [
    "links.loops",
    team({}, { o: { status: "running" } }),
    team({ edges: [link("e1", "m", "w", { maxLoops: 2 }), link("e2", "m", "o")] }),
    {},
  ],
  [
    "links.removed",
    team({}, { o: { status: "running" } }),
    team({ edges: [link("e1", "m", "w")] }),
    {},
  ],
  [
    "member.added",
    team({}, { o: { status: "running" } }),
    team({ agents: [...(team().agents as ReadonlyArray<Json>), member("n")] }),
    {},
  ],
  [
    "member.removed",
    team({}, { o: { status: "running" } }),
    team({ agents: [member("m"), member("w")], edges: [link("e1", "m", "w")] }),
    {},
  ],
  [
    "member.otherTeam",
    team({}, { o: { status: "running" } }),
    team({}, { w: { groupId: "team-2" } }),
    {},
  ],
  [
    "statuses",
    team(),
    team({}, { w: { status: "running" } }),
    { "thread-w": { status: "running" } },
  ],
  ["unreadable.stored", "{", moved, {}],
  ["unreadable.next", team({}, { w: { status: "running" } }), { agents: [] }, {}],
  ...(
    [
      ["applied", answered(), running("done"), {}],
      ["applied.other", answered(), running("done"), { "thread-w": { status: "running" } }],
      ["applied.midRun", answered(), running("running"), {}],
      ["applied.notApplied", answered({ workflowApplied: false }), running("done"), {}],
      ["applied.byOther", answered({ senderId: "w" }), running("done"), {}],
      ["applied.known", answered({ id: "ask-1" }), running("done"), {}],
      ["applied.noRequests", answered(), undefined, {}],
    ] as const
  ).map(
    ([name, messages, groupRequests, shells]) =>
      [
        name,
        team(
          {
            groupRequests: running("running"),
            messages: { "team-1": [{ id: "ask-1", role: "user", text: "draw it" }] },
            tasks: [task("m", "running")],
          },
          { m: { status: "running" } },
        ),
        team({ messages, groupRequests }, { w: { instructions: "Fix it." } }),
        { "thread-m": { status: "running" }, ...shells },
      ] as const,
  ),
];
/** What a document can lack and Node still reads: only the four lists are certain. */
const sparse = (hand: Json = {}, more: Json = {}): Json => ({
  agents: [
    { id: "m", name: "lead", groupId: "team-1" },
    { id: "w", name: "hand", groupId: "team-1", threadId: "thread-w", ...hand },
  ],
  edges: [{ source: "m", target: "w", kind: "delegation", condition: "" }],
  groups: [{ id: "team-1" }],
  tasks: [],
  ...more,
});
const oddLink = (kind: string) => ({ edges: [{ source: "m", target: "w", kind }] });
const sparseRefusals: typeof refusals = [
  ["sparse.idle", sparse(), sparse({ x: 5 }), {}],
  ["sparse.running", sparse({ status: "running" }), sparse({ x: 5 }), {}],
  ["sparse.same", sparse({ status: "running" }), sparse(), {}],
  ["sparse.live", sparse(), sparse({ x: 5 }), { "thread-w": { ...idle, status: "running" } }],
  [
    "sparse.task",
    sparse({}, { tasks: [{ agentId: "w", status: "queued" }] }),
    sparse({ x: 5 }),
    {},
  ],
  ["sparse.taskDone", sparse({}, { tasks: [{ agentId: "w" }] }), sparse({ x: 5 }), {}],
  ["sparse.links", sparse({ status: "running" }), sparse({}, { edges: [] }), {}],
  ["sparse.linkKind", sparse({ status: "running" }), sparse({}, oddLink("unheard-of")), {}],
  [
    "sparse.sameLinkKind",
    sparse({ status: "running" }, oddLink("odd")),
    sparse({}, oddLink("odd")),
    {},
  ],
  ["sparse.status", sparse({ status: "unheard-of" }), sparse({ x: 5 }), {}],
  ["sparse.nullParent", sparse({ status: "running" }), sparse({ parentId: null }), {}],
  ["sparse.fraction", sparse({ status: "running", x: 1.5 }), sparse({ x: 1.25 }), {}],
  ["sparse.textPlace", sparse({ status: "running", x: 5 }), sparse({ x: "5" }), {}],
  ["sparse.cutEmoji", sparse({ status: "running", instructions: "\ud83d" }), sparse(), {}],
  [
    "sparse.sameCutEmoji",
    sparse({ status: "running", instructions: "\ud83d" }),
    sparse({ instructions: "\ud83d" }),
    {},
  ],
  ["broken.entries", sparse({ status: "running" }, { edges: [1, "x"] }), sparse({ x: 5 }), {}],
  ["broken.noList", { ...sparse({ status: "running" }), tasks: {} }, sparse({ x: 5 }), {}],
  ["broken.stored", "not json", sparse({ x: 5 }), {}],
];
const text = (value: unknown) => (typeof value === "string" ? value : JSON.stringify(value));
const recordRefusals = Effect.forEach(
  [...refusals, ...sparseRefusals],
  ([name, before, after, shells]) => {
    // JSON has no negative zero, which a client's own text can hold.
    const next = name === "negativeZero" ? text(after).replaceAll('"x":0', '"x":-0') : text(after);
    return workflowWriteRefusal(text(before), next).pipe(
      Effect.provide(
        Layer.mock(ThreadManagementService.ThreadManagementService)({
          getThreadShell: (threadId) => Effect.succeed((shells[threadId] ?? null) as never),
        }),
      ),
      Effect.map((refusal) => ({
        name,
        payload: { stored: text(before), next },
        shells,
        answer: refusal,
      })),
    );
  },
);

const tunnel = (tunnelName: string) =>
  JSON.stringify({
    providerKind: "cloudflare_tunnel",
    connectorToken: "token",
    tunnelId: "tunnel",
    tunnelName,
  });
const key = "0123456789abcdef";
const origins = (
  [
    ["none", null, null],
    ["noTunnel", "https://relay.example", null],
    ["noRelay", null, tunnel(`t3-${key}`)],
    ["both", "https://relay.example", tunnel(`t3-${key}`)],
    ["slashes", "https://relay.example//", tunnel(`t3-env-${key}`)],
    ["mark", "\ufeffhttps://relay.example", `\ufeff${tunnel(`t3-${key}`)}`],
    ["emptyRelay", "", tunnel(`t3-${key}`)],
    ["shortKey", "https://relay.example", tunnel("t3-0123")],
    ["upperKey", "https://relay.example", tunnel("t3-0123456789ABCDEF")],
    ["broken", "https://relay.example", "{"],
  ] as const
).map(([name, relayUrl, config]) => {
  const decode = (value: string) => new TextDecoder().decode(new TextEncoder().encode(value));
  const decoded = config === null ? Option.none() : decodeRuntimeConfig(decode(config));
  // The two steps of `layerScheduledTaskWebhookOrigin`, which server.ts keeps to itself.
  const relayHookBaseUrl =
    relayUrl === null || config === null
      ? null
      : ScheduledTaskService.relayHookBaseUrl({
          relayUrl: decode(relayUrl),
          tunnelName: Option.isSome(decoded) ? decoded.value.tunnelName : undefined,
        });
  return { name, relayUrl, config, answer: { relayHookBaseUrl } };
});

const layerProjects = RuntimeLayer.layerProjectService.pipe(
  Layer.provideMerge(ProjectEnrichmentService.layer),
  Layer.provideMerge(
    Layer.mergeAll(
      Layer.succeed(WorkspacePaths.WorkspacePaths, {
        normalizeWorkspaceRoot: (root) => Effect.succeed(root.replace(/\/$/, "")),
        resolveRelativePathWithinRoot: () => Effect.die("unused"),
      }),
      Layer.mock(RepositoryIdentityResolver.RepositoryIdentityResolver)({
        resolve: () => Effect.succeed(null),
      }),
      Layer.succeed(ProjectFaviconResolver.ProjectFaviconResolver, {
        invalidate: () => Effect.void,
        resolvePath: () => Effect.succeed(null),
      }),
      Layer.mock(VcsStatusBroadcaster.VcsStatusBroadcaster)({
        refreshStatus: () => Effect.die("unused"),
      }),
    ),
  ),
  Layer.provideMerge(SqlitePersistence.layerMemory),
  Layer.provideMerge(ServerSettings.layerTest()),
  Layer.provide(ServerConfig.layerTest(process.cwd(), { prefix: "work-golden-" })),
  Layer.provide(Layer.mergeAll(NodeServices.layer, NodeCrypto.layer)),
);
const clone = (projectId: string, workspaceRoot: string, more: Json = {}): Json => ({
  projectId,
  title: "Repo",
  workspaceRoot,
  ...more,
});
const recordClones = Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  const handlers = yield* OrtresdProjectClones.makeHandlers;
  const steps: Array<Json> = [];
  for (const [name, tag, payload] of [
    ["create", "projectCloneCreate", clone("p1", "/work/repo")],
    ["create.again", "projectCloneCreate", clone("p1", "/work/repo")],
    ["create.taken", "projectCloneCreate", clone("p2", "/work/repo/")],
    ["create.takenAgain", "projectCloneCreate", clone("p2", "/work/repo/")],
    ["create.other", "projectCloneCreate", clone("p2", "/work/other")],
    ["create.malformed", "projectCloneCreate", { projectId: "p3" }],
    ["done", "projectCloneDone", { projectId: "p1", workspaceRoot: "/work/repo" }],
    ["done.again", "projectCloneDone", { projectId: "p1", workspaceRoot: "/work/repo" }],
    ["done.unknown", "projectCloneDone", { projectId: "p9", workspaceRoot: "/work/none" }],
  ] as const) {
    const exit = yield* Effect.exit(handlers[tag](payload) as Effect.Effect<unknown>);
    const projects = yield* sql`SELECT project_id, title, workspace_root
      FROM projection_projects ORDER BY project_id`;
    steps.push({
      name,
      tag,
      payload,
      ...(Exit.isSuccess(exit) ? { answer: exit.value ?? null } : {}),
      projects,
    });
  }
  return steps;
}).pipe(
  Effect.provide(
    OrtresdProjectClones.layerRegister.pipe(
      Layer.provideMerge(OrtresdProjectClones.layer),
      Layer.provideMerge(layerProjects),
    ),
  ),
);

const HOUR = 60 * 60 * 1_000;
const DAY = 24 * HOUR;
/** 2026-12-28T12:00:00.000Z, a Monday. */
const START = 1_798_459_200_000;
const interval = { type: "interval", everyMs: HOUR };
const daily = { type: "fixed_time", timeOfDay: "13:00" };
const iso = (after: number) => new Date(START + after).toISOString();

type Step =
  | {
      readonly task: string;
      readonly schedule: Json;
      readonly next: string;
      readonly status: string;
    }
  | { readonly start: string }
  | { readonly stop: string }
  /** Every service at once. */
  | { readonly tick: ReadonlyArray<string> }
  | { readonly runNow: string; readonly on: string }
  | { readonly sql: string }
  | { readonly passes: number };
const due = (name: string, schedule: Json, after: number, status = "never"): Step => ({
  task: name,
  schedule,
  next: iso(after),
  status,
});
const scenarios: Readonly<Record<string, ReadonlyArray<Step>>> = {
  "a run that a crash cut is told and not run again": [
    due("cut", interval, 0, "running"),
    due("other", interval, HOUR),
    { start: "a" },
    { tick: ["a"] },
    { passes: HOUR },
    { tick: ["a"] },
    { stop: "a" },
    { start: "b" },
    { tick: ["b"] },
  ],
  "times that passed while the server was away": [
    due("interval", interval, 0),
    due("daily", daily, HOUR),
    { passes: DAY + 3 * HOUR },
    { start: "a" },
    { tick: ["a"] },
    { tick: ["a"] },
    { stop: "a" },
    { start: "b" },
    { tick: ["b"] },
  ],
  "a daily time a little late": [
    due("daily", daily, HOUR),
    { start: "a" },
    { tick: ["a"] },
    { passes: HOUR + 60_000 },
    { tick: ["a"] },
  ],
  "two servers over one database": [
    due("one", interval, 0),
    { start: "a" },
    { start: "b" },
    { tick: ["a", "b"] },
    { tick: ["b", "a"] },
    { passes: HOUR },
    { tick: ["b", "a"] },
  ],
  "a clock that is set back and ahead": [
    due("one", interval, 0),
    { start: "a" },
    { tick: ["a"] },
    { passes: -2 * HOUR },
    { tick: ["a"] },
    { stop: "a" },
    { start: "b" },
    { tick: ["b"] },
    { passes: 2 * HOUR },
    { tick: ["b"] },
    { passes: 30 * DAY },
    { tick: ["b"] },
    { tick: ["b"] },
  ],
  "by hand": [
    due("one", interval, HOUR),
    { start: "a" },
    { runNow: "one", on: "a" },
    { runNow: "none", on: "a" },
    { sql: "UPDATE scheduled_tasks SET last_run_status = 'running'" },
    { runNow: "one", on: "a" },
    { tick: ["a"] },
    { stop: "a" },
    { start: "b" },
    { runNow: "one", on: "b" },
  ],
};

const runScenario = Effect.fn("runScenario")(function* (steps: ReadonlyArray<Step>) {
  yield* TestClock.setTime(START);
  const sql = yield* SqlClient.SqlClient;
  let launches: Array<string> = [];
  const servers = new Map<
    string,
    {
      readonly scope: Scope.Closeable;
      readonly service: ScheduledTaskService.ScheduledTaskService["Service"];
      readonly tick: Effect.Effect<void>;
    }
  >();
  const start = Effect.fn("start")(function* (name: string) {
    let tick: Effect.Effect<void> = Effect.void;
    const scope = yield* Scope.make();
    const layerServices = Layer.mergeAll(
      ManagedPolicy.layerTest(),
      Layer.mock(ThreadLaunchService.ThreadLaunchService)({
        launch: (input) =>
          Effect.sync(() => {
            launches.push(String(input.initialMessage?.scheduledTaskId));
            return { threadId: ThreadId.make(`thread-${launches.length}`) } as never;
          }),
      }),
      Layer.mock(ManagedProjectFolders.ManagedProjectFolders)({
        namedProjectsRoot: "/projects",
        isScratchProject: () => Effect.succeed(false),
      }),
      Layer.mock(ThreadManagementService.ThreadManagementService)({
        getThreadShell: () =>
          Effect.succeed({ projectId: "project-1", deletedAt: null, archivedAt: null } as never),
        getProjectThreadRecords: () => Effect.succeed({ runs: [] } as never),
      }),
      Layer.mock(SecretRequests.SecretRequests)({}),
      NodeCrypto.layer,
      Layer.succeed(Scheduler.Scheduler, {
        register: (source, run) =>
          Effect.map(Effect.context(), (context) => {
            if (source === "scheduled-tasks") {
              tick = run.pipe(Effect.provideContext(context as never), Effect.orDie);
            }
          }) as never,
      }),
    );
    const context = yield* Layer.buildWithScope(
      ScheduledTaskService.layer.pipe(Layer.provide(layerServices)),
      scope,
    );
    const service = yield* ScheduledTaskService.ScheduledTaskService.pipe(
      Effect.provideContext(context),
    );
    servers.set(name, { scope, service, tick });
  });
  const server = (name: string) => {
    const found = servers.get(name);
    if (found === undefined) throw new Error(`${name} does not run`);
    return found;
  };
  const recorded: Array<Json> = [];
  for (const step of steps) {
    launches = [];
    let answer: unknown;
    if ("task" in step) {
      const at = iso(-HOUR);
      yield* sql`INSERT INTO scheduled_tasks ${sql.insert({
        task_id: step.task,
        title: step.task,
        prompt: "Run the check.",
        enabled: 1,
        schedule_json: JSON.stringify(step.schedule),
        project_id: "project-1",
        thread_id: null,
        workspace_strategy_json: '{"type":"root"}',
        model_selection_json: '{"instanceId":"codex","model":"gpt-5"}',
        runtime_mode: "full-access",
        interaction_mode: "default",
        created_by: "user",
        creation_source: "web",
        created_at: at,
        updated_at: at,
        next_run_at: step.next,
        last_run_at: step.status === "running" ? at : null,
        last_run_status: step.status,
        last_run_error: null,
        run_count: 0,
      })}`;
    } else if ("start" in step) {
      yield* start(step.start);
    } else if ("stop" in step) {
      yield* Scope.close(server(step.stop).scope, Exit.void);
      servers.delete(step.stop);
    } else if ("tick" in step) {
      yield* Effect.all(
        step.tick.map((name) => server(name).tick),
        { concurrency: "unbounded" },
      );
    } else if ("runNow" in step) {
      const ran = yield* Effect.exit(
        server(step.on).service.runNow({ id: ScheduledTaskId.make(step.runNow) }),
      );
      answer = Exit.isSuccess(ran) ? null : Option.getOrThrow(Exit.findErrorOption(ran)).message;
    } else if ("sql" in step) {
      yield* sql.unsafe(step.sql);
    } else {
      const now = yield* Effect.clockWith((clock) => clock.currentTimeMillis);
      yield* TestClock.setTime(now + step.passes);
    }
    const rows = yield* sql`SELECT task_id, next_run_at, last_run_at, last_run_status,
      last_run_error, run_count FROM scheduled_tasks ORDER BY task_id`;
    recorded.push({
      ...step,
      ...(answer === undefined ? {} : { answer }),
      launches: launches.toSorted(),
      rows,
    });
  }
  yield* Effect.forEach(servers.values(), ({ scope }) => Scope.close(scope, Exit.void));
  return recorded;
});
const recordSchedules = Effect.forEach(Object.entries(scenarios), ([name, steps]) =>
  runScenario(steps).pipe(
    Effect.provide(Layer.mergeAll(SqlitePersistence.layerMemory, TestClock.layer())),
    Effect.map((recorded) => ({ name, steps: recorded })),
  ),
);

const recording = await Effect.runPromise(
  Effect.all({
    refusals: recordRefusals,
    clones: recordClones,
    schedules: recordSchedules,
  }).pipe(Effect.scoped, Effect.provide(silent)) as Effect.Effect<Json>,
);
const all = { ...recording, origins };
NodeFS.mkdirSync(NodePath.dirname(output), { recursive: true });
NodeFS.writeFileSync(output, `${JSON.stringify(all, null, 1)}\n`);
console.log(
  Object.entries(all)
    .map(([name, list]) => `${(list as ReadonlyArray<unknown>).length} ${name}`)
    .join(", "),
);

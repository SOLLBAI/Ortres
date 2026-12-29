// Records how Node answers `orchestrationDispatch` about projects and threads. From a checkout with
// dependencies installed, run: node rust/fixtures/golden/thread_dispatch/record.mts
// `--check` records again and fails if a byte differs.
import { goldenHome } from "../../../../apps/server/scripts/rust-golden-home.ts";

import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeURL from "node:url";

import { Effect, Exit, makeWorld, Orchestrator } from "../orchestrator/world.mts";

type Any = any;
const here = NodePath.dirname(NodeURL.fileURLToPath(import.meta.url));
const root = NodePath.resolve(here, "../../../..");
const fromRoot = (file: string) => import(NodeURL.pathToFileURL(NodePath.join(root, file)).href);
const server = (module: string) => fromRoot(`apps/server/src/${module}.ts`);
const effect = (module: string) => fromRoot(`apps/server/node_modules/effect/dist/${module}.js`);
const platform = (module: string) =>
  fromRoot(`apps/server/node_modules/@effect/platform-node/dist/${module}.js`);

const Layer = await effect("Layer");
const SecureRandom = await effect("crypto/SecureRandom");
const NodeCrypto = await platform("NodeCrypto");
const NodeServices = await platform("NodeServices");
const CloudManagedEndpointRuntime = await server("cloud/ManagedEndpointRuntime");
const Sqlite = await server("persistence/Sqlite");
const ServerConfig = await server("config");
const ServerSettings = await server("serverSettings");
const RuntimeLayer = await server("orchestration-v2/runtimeLayer");
const CommandReceiptStore = await server("orchestration-v2/CommandReceiptStore");
const ProjectStore = await server("orchestration-v2/ProjectStore");
const ProviderSessionManager = await server("orchestration-v2/ProviderSessionManager");
const ThreadLaunchService = await server("orchestration-v2/ThreadLaunchService");
const ThreadManagementService = await server("orchestration-v2/ThreadManagementService");
const OrtresdDispatch = await server("ortresd/OrtresdDispatch");
const ProjectEnrichmentService = await server("project/ProjectEnrichmentService");
const ProjectFaviconResolver = await server("project/ProjectFaviconResolver");
const ProjectService = await server("project/ProjectService");
const ProjectSetupScriptRunner = await server("project/ProjectSetupScriptRunner");
const RepositoryIdentityResolver = await server("project/RepositoryIdentityResolver");
const PullRequestService = await server("pullRequest/PullRequestService");
const ScheduledTaskService = await server("scheduledTasks/ScheduledTaskService");
const VcsStatusBroadcaster = await server("vcs/VcsStatusBroadcaster");
const WorkspacePaths = await server("workspace/WorkspacePaths");

const layerIdentities = Layer.mock(RepositoryIdentityResolver.RepositoryIdentityResolver)({
  resolve: () => Effect.succeed(null),
});
/** What no recorded request reaches, for both dispatchers. */
const layerUnused = Layer.mergeAll(
  SecureRandom.layerWebCrypto,
  layerIdentities,
  Layer.mock(PullRequestService.PullRequestService)({}),
  Layer.mock(ProjectSetupScriptRunner.ProjectSetupScriptRunner)({}),
  Layer.mock(ScheduledTaskService.ScheduledTaskService)({}),
  Layer.mock(ThreadLaunchService.ThreadLaunchService)({}),
  Layer.mock(CloudManagedEndpointRuntime.CloudManagedEndpointRuntime)({
    inspectConnector: Effect.succeed(null),
  }),
);
const layerDispatch = OrtresdDispatch.layerRegister.pipe(
  Layer.provideMerge(OrtresdDispatch.layer),
  Layer.provide(layerUnused),
);

const answersOf = (requests: ReadonlyArray<Any>) =>
  Effect.gen(function* () {
    const { orchestrationDispatch } = yield* OrtresdDispatch.makeHandlers;
    const steps: Array<Any> = [];
    for (const [name, op, input] of requests) {
      const payload = { op, input };
      const exit = yield* Effect.exit(orchestrationDispatch(payload));
      // A defect has no `answer`.
      const answer = Exit.isSuccess(exit) ? { answer: exit.value } : {};
      steps.push({ name, payload, ...answer });
    }
    return steps;
  });

const project = (id: string, workspaceRoot: string, commandId = `command:${id}`) => ({
  commandId,
  projectId: id,
  title: "Repo",
  workspaceRoot,
});
const update = (commandId: string, projectId: string, more = {}) => ({
  commandId,
  projectId,
  ...more,
});
const projects = await Effect.runPromise(
  answersOf([
    ["create", "projectCreate", project("p1", "/work/repo")],
    ["create again", "projectCreate", project("p1", "/work/repo")],
    ["create where another is", "projectCreate", project("p2", "/work/repo")],
    ["create with a used command", "projectCreate", project("p3", "/work/none", "command:p1")],
    ["create malformed", "projectCreate", { projectId: "p3" }],
    ["create without a title", "projectCreate", { ...project("p3", "/work/none"), title: "" }],
    [
      "create with a blank title",
      "projectCreate",
      { ...project("p3", "/work/none"), title: " \t" },
    ],
    [
      "create with space around the title",
      "projectCreate",
      { ...project("p6", "/work/six"), title: " Six " },
    ],
    [
      "bootstrap without a title",
      "projectBootstrap",
      { ...project("p3", "/work/none"), title: "" },
    ],
    ["bootstrap where one is", "projectBootstrap", project("p4", "/work/repo")],
    ["bootstrap a new one", "projectBootstrap", project("p5", "/work/new")],
    [
      "update the icon",
      "projectUpdate",
      update("command:icon", "p1", { projectIcon: { kind: "emoji", emoji: "🚀" } }),
    ],
    ["update nothing", "projectUpdate", update("command:nothing", "p1")],
    ["update an unknown one", "projectUpdate", update("command:unknown", "p9")],
    ["update malformed", "projectUpdate", { projectId: "p1" }],
  ]).pipe(
    Effect.provide(
      layerDispatch.pipe(
        Layer.provide(
          Layer.mergeAll(
            Layer.mock(ThreadManagementService.ThreadManagementService)({}),
            Layer.mock(Orchestrator.OrchestratorV2)({}),
            Layer.mock(ProjectStore.ProjectStoreV2)({}),
          ),
        ),
        Layer.provide(
          RuntimeLayer.layerProjectService.pipe(
            Layer.provideMerge(ProjectEnrichmentService.layer),
            Layer.provide(
              Layer.mergeAll(
                Layer.succeed(WorkspacePaths.WorkspacePaths, {
                  normalizeWorkspaceRoot: (path: string) => Effect.succeed(path.replace(/\/$/, "")),
                  resolveRelativePathWithinRoot: () => Effect.die("unused"),
                }),
                layerIdentities,
                Layer.succeed(ProjectFaviconResolver.ProjectFaviconResolver, {
                  invalidate: () => Effect.void,
                  resolvePath: () => Effect.succeed(null),
                }),
                Layer.mock(VcsStatusBroadcaster.VcsStatusBroadcaster)({
                  refreshStatus: () => Effect.die("unused"),
                }),
              ),
            ),
            Layer.provideMerge(Sqlite.layerMemory),
            Layer.provide(ServerSettings.layerTest()),
            Layer.provide(
              ServerConfig.layerTest(process.cwd(), NodePath.join(goldenHome, "projects")),
            ),
            Layer.provide(Layer.mergeAll(NodeServices.layer, NodeCrypto.layer)),
          ),
        ),
      ),
    ),
    Effect.scoped,
  ),
);

const thread = {
  type: "thread.create",
  commandId: "command:create",
  threadId: "a",
  projectId: "p",
  title: "Thread",
  modelSelection: { instanceId: "codex", model: "gpt-5.4" },
  runtimeMode: "full-access",
  interactionMode: "default",
  branch: null,
  worktreePath: null,
  createdBy: "user",
  creationSource: "web",
};
const card = (commandId: string, threadId: string) => ({
  type: "link_request.record",
  commandId,
  threadId,
  runId: "run",
  nodeId: "node",
  turnItemId: "item",
  reason: "To run the tests there",
  linkStatus: "pending",
});
const share = (commandId: string, threadId: string, shareId: string) => ({
  commandId,
  threadId,
  shareId,
  host: "env.t3.test",
  expiresAt: "2026-05-02T00:00:00.000Z",
});
const world = makeWorld({});
const threads = await world.run(
  Effect.gen(function* () {
    const orchestrator = yield* Orchestrator.OrchestratorV2;
    yield* orchestrator.dispatch(thread);
    yield* world.idle;
    return yield* answersOf([
      ["share", "guestShareOpen", share("command:share", "a", "share-1")],
      ["share again", "guestShareOpen", share("command:share", "a", "share-1")],
      ["share an unknown thread", "guestShareOpen", share("command:share-none", "none", "s")],
      ["a card of an unknown run", "linkRequestRecord", card("command:card", "a")],
      ["a card of an unknown thread", "linkRequestRecord", card("command:card-none", "none")],
      [
        "adopt the folder of an unknown thread",
        "adoptFolder",
        { commandId: "command:adopt-none", threadId: "none", projectId: "p" },
      ],
      [
        "adopt a command that another thread sent",
        "adoptFolder",
        { commandId: "command:share", threadId: "none", projectId: "p" },
      ],
      [
        "adopt into the same project",
        "adoptFolder",
        { commandId: "command:adopt", threadId: "a", projectId: "p" },
      ],
    ]).pipe(
      Effect.provide(
        layerDispatch.pipe(
          Layer.provide(Layer.mock(ProjectService.ProjectService)({})),
          Layer.provide(
            ThreadManagementService.layer.pipe(
              Layer.provide(
                Layer.mergeAll(
                  Layer.mock(ProviderSessionManager.ProviderSessionManagerV2)({}),
                  ServerSettings.layerTest(),
                ),
              ),
            ),
          ),
          Layer.provide(
            Layer.succeed(
              CommandReceiptStore.CommandReceiptStoreV2,
              yield* CommandReceiptStore.CommandReceiptStoreV2,
            ),
          ),
        ),
      ),
    );
  }),
);

const text = `${JSON.stringify({ thread, projects, threads }, null, 2)}\n`;
if (text.includes(JSON.stringify(root).slice(1, -1)))
  throw new Error("this machine's folders are in the recording");
const file = NodePath.join(here, "node.json");
if (process.argv[2] === "--check") {
  if (NodeFS.readFileSync(file, "utf8") !== text) throw new Error(`${file} is not what Node does`);
} else NodeFS.writeFileSync(file, text);
console.log(`${projects.length + threads.length} answers`);
process.exit(0);

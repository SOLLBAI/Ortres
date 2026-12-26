import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, it } from "@effect/vitest";
import {
  type Project,
  ProjectId,
  ProviderInstanceId,
  type TerminalAttachStreamEvent,
  type TerminalEvent,
  type TerminalMetadataStreamEvent,
  TerminalProviderInstanceNotFoundError,
  TerminalSessionLookupError,
  type TerminalSessionSnapshot,
  ThreadId,
} from "@ortres/contracts";
import * as Cause from "effect/Cause";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Fiber from "effect/Fiber";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Path from "effect/Path";
import * as Queue from "effect/Queue";
import * as Stream from "effect/Stream";
import * as TestClock from "effect/testing/TestClock";
import { RpcTest } from "effect/rpc";

import * as ServerConfig from "../config.ts";
import * as GitWorkflowService from "../git/GitWorkflowService.ts";
import * as ThreadManagementService from "../orchestration-v2/ThreadManagementService.ts";
import * as PortScanner from "../preview/PortScanner.ts";
import * as ProjectService from "../project/ProjectService.ts";
import * as ServerSettings from "../serverSettings.ts";
import * as TerminalManager from "../terminal/Manager.ts";
import * as TaskFolders from "../workspace/TaskFolders.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import * as OrtresdInternalTestkit from "./OrtresdInternalTestkit.ts";
import * as OrtresdTerminals from "./OrtresdTerminals.ts";

const target = { threadId: "thread-1", terminalId: "term-1" };
const cwd = "/work/repo";
const snapshot: TerminalSessionSnapshot = {
  ...target,
  cwd,
  worktreePath: null,
  status: "running",
  pid: 7,
  history: "",
  exitCode: null,
  exitSignal: null,
  label: "Terminal 1",
  updatedAt: "2026-01-01T00:00:00.000Z",
};
const output = (data: string): TerminalEvent => ({ type: "output", ...target, data });

const ortresd = {
  ...OrtresdInternalTestkit.tableDeferrals,
  ...OrtresdInternalTestkit.vcsDeferrals,
  "internal.terminal.start": () => Effect.succeed(true),
};
const fakeClient = RpcTest.makeClient(OrtresdInternal.OrtresdInternalRpcs, {
  disableFatalDefects: true,
});

/** The manager this server uses while `client` reaches ortresd. */
const proxyOver = Effect.fnUntraced(function* (client: OrtresdInternal.OrtresdInternal["Service"]) {
  const services = yield* Layer.build(
    OrtresdTerminals.layerManagerProxy(() => ({})).pipe(
      Layer.provideMerge(OrtresdTerminals.layer),
      Layer.provide(Layer.succeed(OrtresdInternal.OrtresdInternal, client)),
      Layer.provide(PortScanner.layerTest),
      Layer.provide(ServerSettings.layerTest()),
      Layer.provideMerge(ServerConfig.layerTest(cwd, { prefix: "ortres-terminals-" })),
      Layer.provideMerge(NodeServices.layer),
    ),
  );
  const manager = yield* TerminalManager.TerminalManager.pipe(Effect.provide(services));
  return { manager, services };
});

it.effect("starts ortresd's terminals in this server's folders and passes calls on", () =>
  Effect.gen(function* () {
    const started: Array<unknown> = [];
    const calls: Array<unknown> = [];
    const missing = new TerminalSessionLookupError(target);
    const client = yield* fakeClient.pipe(
      Effect.provide(
        OrtresdInternal.OrtresdInternalRpcs.toLayer({
          ...ortresd,
          "internal.terminal.start": (input) =>
            Effect.sync(() => {
              started.push(input);
              return true;
            }),
          "internal.terminal.open": (input) =>
            Effect.sync(() => {
              calls.push(input);
              return snapshot;
            }),
          "internal.terminal.write": (input) =>
            Effect.sync(() => {
              calls.push(input);
              return null;
            }),
          "internal.terminal.clear": () => Effect.fail(missing),
          "internal.terminal.hasActiveSubprocess": () => Effect.succeed(false),
        }),
      ),
    );
    const { manager, services } = yield* proxyOver(client);
    const config = yield* ServerConfig.ServerConfig.pipe(Effect.provide(services));
    const path = yield* Path.Path.pipe(Effect.provide(services));
    assert.deepStrictEqual(started, [
      {
        logsDir: config.terminalLogsDir,
        managedBinaryCacheDir: config.providerStatusCacheDir,
        managedBinaryToolsDir: path.join(config.baseDir, "tools"),
      },
    ]);
    assert.deepStrictEqual(yield* manager.open({ ...target, cwd, env: undefined }), snapshot);
    yield* manager.write({ ...target, data: "ls\r" });
    yield* manager.write({ ...target, data: "\u001b[?1;2c", reply: true }, "viewer-1");
    assert.deepStrictEqual(calls, [
      { input: { ...target, cwd }, restores: false },
      { input: { ...target, data: "ls\r" } },
      { input: { ...target, data: "\u001b[?1;2c", reply: true }, viewerId: "viewer-1" },
    ]);
    const error = yield* Effect.flip(manager.clear(target));
    assert.instanceOf(error, TerminalSessionLookupError);
    assert.isFalse(yield* manager.hasActiveSubprocess({ threadId: "thread-1" }));
  }).pipe(Effect.scoped),
);

it.effect("starts no shell here when ortresd does not answer, and keeps such a thread open", () =>
  Effect.gen(function* () {
    const client = yield* fakeClient.pipe(
      Effect.provide(
        OrtresdInternal.OrtresdInternalRpcs.toLayer({
          ...ortresd,
        }),
      ),
    );
    const { manager } = yield* proxyOver(client);
    const opened = yield* Effect.exit(manager.open({ ...target, cwd }));
    assert.isTrue(Exit.isFailure(opened) && Cause.hasDies(opened.cause));
    assert.isTrue(yield* manager.hasActiveSubprocess({ threadId: "thread-1" }));
    yield* manager.closeOnSettle({ threadId: "thread-1" });
    yield* manager.closeIdle(target);
  }).pipe(Effect.scoped),
);

it.effect("says why it opens no terminal without one in ortresd, and cleans up all the same", () =>
  Effect.gen(function* () {
    const client = yield* fakeClient.pipe(
      Effect.provide(
        OrtresdInternal.OrtresdInternalRpcs.toLayer({
          ...ortresd,
          "internal.terminal.start": () => Effect.succeed(false),
        }),
      ),
    );
    const { manager } = yield* proxyOver(client);
    const refused = yield* Effect.flip(manager.open({ ...target, cwd }));
    assert.strictEqual(
      refused.message,
      "Terminals need Ortres's Rust server, which is not running here.",
    );
    const attached = yield* Effect.flip(
      Stream.runDrain(manager.attachOutputStream({ ...target, cwd }, "viewer-1")),
    );
    assert.strictEqual(attached._tag, "TerminalsUnavailableError");
    yield* manager.close(target);
    assert.isFalse(yield* manager.hasActiveSubprocess({ threadId: "thread-1" }));
    const metadata: Array<unknown> = [];
    yield* manager.subscribeMetadata((event) => Effect.sync(() => void metadata.push(event)));
    assert.deepStrictEqual(metadata, [{ type: "snapshot", terminals: [] }]);
  }).pipe(Effect.scoped),
);

it.effect("lets ortresd restore the folder of a launch that has a recovery", () =>
  Effect.gen(function* () {
    const restores: Array<boolean> = [];
    const attachEvent: TerminalAttachStreamEvent = { type: "snapshot", snapshot };
    const client = yield* fakeClient.pipe(
      Effect.provide(
        OrtresdInternal.OrtresdInternalRpcs.toLayer({
          ...ortresd,
          "internal.terminal.open": (input) =>
            Effect.sync(() => {
              restores.push(input.restores);
              return snapshot;
            }),
          "internal.terminal.attach": (input) =>
            Stream.sync(() => {
              restores.push(input.restores);
              return attachEvent;
            }),
        }),
      ),
    );
    const { manager } = yield* proxyOver(client);
    const attach = manager.attachOutputStream({ ...target, cwd }, "viewer-1");
    // Without one, as for a setup script, a missing folder is an error at once.
    yield* manager.open({ ...target, cwd });
    yield* Stream.runDrain(attach);
    assert.deepStrictEqual(restores, [false, false]);

    const recovering = Effect.provideService(
      TerminalManager.TerminalCwdRecovery,
      () => Effect.void,
    );
    yield* manager.open({ ...target, cwd }).pipe(recovering);
    assert.deepStrictEqual([...(yield* Stream.runCollect(attach).pipe(recovering))], [attachEvent]);
    assert.deepStrictEqual(restores, [false, false, true, true]);
  }).pipe(Effect.scoped),
);

it.effect("a subscription misses nothing after it returns, and nothing comes once it stops", () =>
  Effect.gen(function* () {
    const wanted: Array<unknown> = [];
    const events = yield* Queue.unbounded<TerminalEvent | null>();
    const client = yield* fakeClient.pipe(
      Effect.provide(
        OrtresdInternal.OrtresdInternalRpcs.toLayer({
          ...ortresd,
          "internal.terminal.events": (only) => {
            wanted.push(only);
            return Stream.fromQueue(events);
          },
        }),
      ),
    );
    const { manager } = yield* proxyOver(client);
    const received = yield* Queue.unbounded<TerminalEvent>();
    const subscribing = yield* Effect.forkChild(
      manager.subscribe((event) => Effect.asVoid(Queue.offer(received, event)), undefined, target),
    );
    yield* TestClock.adjust(0);
    assert.isUndefined(subscribing.pollUnsafe());
    yield* Queue.offer(events, null);
    const stop = yield* Fiber.join(subscribing);
    assert.deepStrictEqual(wanted, [target]);

    yield* Queue.offer(events, output("a"));
    yield* Queue.offer(events, output("b"));
    assert.deepStrictEqual(yield* Queue.take(received), output("a"));
    assert.deepStrictEqual(yield* Queue.take(received), output("b"));
    stop();
    yield* Queue.offer(events, output("late"));
    yield* TestClock.adjust(0);
    assert.strictEqual(yield* Queue.size(received), 0);
  }).pipe(Effect.scoped),
);

it.effect("terminal metadata starts with the snapshot and comes again after a lost stream", () =>
  Effect.gen(function* () {
    let subscriptions = 0;
    const first: TerminalMetadataStreamEvent = { type: "snapshot", terminals: [] };
    const removed: TerminalMetadataStreamEvent = { type: "remove", ...target };
    const client = yield* fakeClient.pipe(
      Effect.provide(
        OrtresdInternal.OrtresdInternalRpcs.toLayer({
          ...ortresd,
          "internal.terminal.metadata": () => {
            subscriptions += 1;
            return subscriptions === 1
              ? Stream.make(first)
              : Stream.make(first, removed).pipe(Stream.concat(Stream.never));
          },
        }),
      ),
    );
    const { manager } = yield* proxyOver(client);
    const received: Array<TerminalMetadataStreamEvent> = [];
    yield* manager.subscribeMetadata((event) => Effect.sync(() => void received.push(event)));
    assert.deepStrictEqual(received, [first]);
    yield* TestClock.adjust("1 second");
    assert.deepStrictEqual(received, [first, first, removed]);
  }).pipe(Effect.scoped),
);

it.effect("answers what a launch needs, and dies before this server can", () =>
  Effect.gen(function* () {
    const terminals = yield* OrtresdTerminals.OrtresdTerminals;
    const handlers = yield* OrtresdTerminals.makeHandlers;
    const launch = { threadId: "thread-1", cwd };
    const unregistered: ReadonlyArray<Effect.Effect<unknown>> = [
      handlers.terminalPrepareLaunch(launch),
      handlers.terminalRestoreWorktree(launch),
      handlers.terminalPorts(target),
    ];
    for (const handler of unregistered) {
      assert.isTrue(Exit.isFailure(yield* Effect.exit(handler)));
    }

    const ports: Array<unknown> = [];
    const unknown = new TerminalProviderInstanceNotFoundError({
      providerInstanceId: ProviderInstanceId.make("gone"),
    });
    yield* terminals.registerProcesses({
      providerEnvironment: ({ providerInstanceId, env }) =>
        providerInstanceId === "gone"
          ? Effect.fail(unknown)
          : Effect.succeed({ ...env, HOME: "/instance" }),
      ports: (input) => Effect.sync(() => void ports.push(input)),
    });
    assert.deepStrictEqual(
      yield* handlers.terminalProviderEnvironment({ providerInstanceId: "codex", env: { A: "1" } }),
      { env: { A: "1", HOME: "/instance" } },
    );
    assert.deepStrictEqual(
      yield* handlers.terminalProviderEnvironment({ providerInstanceId: "gone", env: {} }),
      {
        error: { _tag: "TerminalProviderInstanceNotFoundError", providerInstanceId: "gone" },
      } as never,
    );
    assert.isNull(yield* handlers.terminalPorts({ ...target, processIds: [1, 2] }));
    assert.isNull(yield* handlers.terminalPorts(target));
    assert.deepStrictEqual(ports, [{ ...target, processIds: [1, 2] }, target]);
  }).pipe(Effect.provide(OrtresdTerminals.layer)),
);

it.effect("prepares a thread's own launches and restores its missing folder", () =>
  Effect.gen(function* () {
    const fileSystem = yield* FileSystem.FileSystem;
    const path = yield* Path.Path;
    const { baseDir } = yield* ServerConfig.ServerConfig;
    const root = path.resolve(baseDir, "scratch");
    const worktreePath = path.join(root, "idle");
    const project = { id: ProjectId.make("project-1"), workspaceRoot: root } as Project;
    const registered = OrtresdTerminals.layerRegister.pipe(
      Layer.provideMerge(OrtresdTerminals.layer),
      Layer.provide(
        Layer.mergeAll(
          Layer.mock(ThreadManagementService.ThreadManagementService)({
            getThreadShell: (id) =>
              Effect.succeed(
                id === "thread-1"
                  ? ({ id, projectId: project.id, worktreePath, branch: null } as never)
                  : null,
              ),
          }),
          Layer.mock(ProjectService.ProjectService)({
            getById: () => Effect.succeedSome(project),
          }),
          Layer.mock(GitWorkflowService.GitWorkflowService)({}),
          Layer.mock(TaskFolders.TaskFolders)({}),
          ServerSettings.layerTest(),
        ),
      ),
    );
    yield* Effect.gen(function* () {
      const handlers = yield* OrtresdTerminals.makeHandlers;
      const inside = { threadId: ThreadId.make("thread-1"), cwd: path.join(worktreePath, "src") };
      const elsewhere = { ...inside, cwd: path.resolve(baseDir, "elsewhere") };
      const stranger = { ...inside, threadId: "thread-2" };
      // The lease must cover the worktree root, not the folder the terminal opens in.
      assert.deepStrictEqual(yield* handlers.terminalPrepareLaunch(inside), { worktreePath });
      assert.isNull(yield* handlers.terminalPrepareLaunch(elsewhere));
      assert.isNull(yield* handlers.terminalPrepareLaunch(stranger));

      assert.isFalse(yield* handlers.terminalRestoreWorktree(elsewhere));
      assert.isFalse(yield* handlers.terminalRestoreWorktree(stranger));
      assert.isFalse(yield* fileSystem.exists(worktreePath));
      assert.isTrue(yield* handlers.terminalRestoreWorktree(inside));
      assert.isTrue(yield* fileSystem.exists(worktreePath));
    }).pipe(Effect.provide(registered));
  }).pipe(
    Effect.provide(
      ServerConfig.layerTest(cwd, { prefix: "ortres-terminals-" }).pipe(
        Layer.provideMerge(NodeServices.layer),
      ),
    ),
  ),
);

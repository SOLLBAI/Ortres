import { assert, it } from "@effect/vitest";
import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import {
  ProjectId,
  TaskError,
  TaskFolderError,
  TaskId,
  TeamWorkspaceError,
  type TaskCreateInput,
  type TaskFolder,
} from "@ortres/contracts";
import * as NodeSqliteClient from "@ortres/shared/nodeSqliteClient";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Queue from "effect/Queue";
import * as Stream from "effect/Stream";
import { RpcTest } from "effect/rpc";
import * as RpcClientError from "effect/rpc/RpcClientError";
import * as SqlClient from "effect/sql/SqlClient";

import { runMigrations } from "../persistence/Migrations.ts";
import * as TaskService from "../tasks/TaskService.ts";
import * as TeamWorkspaceService from "../team/TeamWorkspaceService.ts";
import * as TaskFolderStore from "../workspace/TaskFolderStore.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import * as OrtresdInternalTestkit from "./OrtresdInternalTestkit.ts";
import * as OrtresdTables from "./OrtresdTables.ts";

const projectId = ProjectId.make("project-1");
const deferral = { _tag: "OrtresdDefer" };

type Client = Context.Service.Shape<typeof OrtresdInternal.OrtresdInternal>;

/** The services over ortresd's client, with `overrides` in place of the fake's deferrals. */
const layerWith = (overrides: Partial<Client> = {}) =>
  Layer.mergeAll(
    OrtresdTables.layerTaskServiceProxy.pipe(Layer.provide(TaskService.layer)),
    OrtresdTables.layerTeamWorkspaceServiceProxy.pipe(Layer.provide(TeamWorkspaceService.layer)),
    OrtresdTables.layerTaskFolderStoreProxy.pipe(Layer.provide(TaskFolderStore.layer)),
  ).pipe(
    Layer.provide(
      Layer.effect(
        OrtresdInternal.OrtresdInternal,
        RpcTest.makeClient(OrtresdInternal.OrtresdInternalRpcs, { disableFatalDefects: true }).pipe(
          Effect.map((client) => ({ ...client, ...overrides })),
        ),
      ).pipe(
        Layer.provide(
          OrtresdInternal.OrtresdInternalRpcs.toLayer({
            ...OrtresdInternalTestkit.tableDeferrals,
            "internal.ping": () => Effect.succeed("pong" as const),
            "internal.ticks": () => Stream.empty,
            "internal.vcs.streamBranchStatus": () => Stream.never,
            "internal.vcs.refreshBranchStatus": () => Effect.die(deferral),
            "internal.vcs.streamBranchChanges": () => Stream.never,
            "internal.vcs.readLocalStatus": () => Effect.die(deferral),
            "internal.vcs.readRemoteDetails": () => Effect.die(deferral),
            "internal.vcs.readRemoteStatus": () => Effect.die(deferral),
            "internal.vcs.streamStatus": () => Stream.die(deferral),
            "internal.vcs.getStatus": () => Effect.die(deferral),
            "internal.vcs.refreshStatus": () => Effect.die(deferral),
            "internal.vcs.refreshLocalStatus": () => Effect.die(deferral),
            "internal.vcs.refreshPullRequestStatus": () => Effect.die(deferral),
            "internal.vcs.refreshAfterCheckout": () => Effect.die(deferral),
            "internal.projects.forgetRepositoryIdentities": () => Effect.succeed(null),
            "internal.lifecycle.publish": () => Effect.succeed(null),
            "internal.vcs.nodeRequests": () => Stream.never,
            "internal.vcs.answer": () => Effect.succeed(null),
          }),
        ),
      ),
    ),
    Layer.provideMerge(
      Layer.mergeAll(
        NodeSqliteClient.layer({ filename: ":memory:" }),
        NodeCrypto.layer,
        NodeServices.layer,
      ),
    ),
  );

const lost = Effect.fail(
  new RpcClientError.RpcClientError({
    reason: new RpcClientError.RpcClientDefect({ message: "socket closed", cause: "closed" }),
  }),
);

it("sends no undefined and no half emoji", () => {
  assert.deepStrictEqual(
    OrtresdTables.wireInput({
      title: "cut \ud83d",
      teamId: undefined,
      dueAt: null,
      list: [{ label: "ok 😀", path: undefined }],
    }) as unknown,
    { title: "cut \ufffd", dueAt: null, list: [{ label: "ok 😀" }] },
  );
});

const folder: TaskFolder = {
  root: "/trees/topic",
  projectId,
  projectRoot: "/shop",
  anchor: "/shop",
  projectPath: "/trees/topic",
  projectIsWorktree: true,
  repositories: [],
};

it.effect("writes here when ortresd leaves the tables to this server", () =>
  Effect.gen(function* () {
    yield* runMigrations();
    const tasks = yield* TaskService.TaskService;
    const teams = yield* TeamWorkspaceService.TeamWorkspaceService;
    const { task } = yield* tasks.create({ projectId, title: "Mine" });
    const started = yield* tasks.setStatus({ id: task.id, status: "in_progress" });
    assert.strictEqual(started.task.status, "in_progress");
    const lists = yield* Stream.runCollect(tasks.subscribeList({ projectId }).pipe(Stream.take(1)));
    assert.strictEqual(Array.from(lists)[0]?.tasks.length, 1);
    const saved = yield* teams.save({ projectId, state: "{}" });
    assert.strictEqual((yield* teams.get({ projectId })).revision, saved.revision);
    const folders = yield* TaskFolderStore.TaskFolderStore;
    yield* folders.put(folder);
    assert.deepStrictEqual(yield* folders.findContaining(folder.root), folder);
    yield* folders.remove(folder.root);
    assert.deepStrictEqual(yield* folders.list, []);
  }).pipe(Effect.provide(layerWith())),
);

it.effect("a write ortresd did not answer fails and is not repeated here", () =>
  Effect.gen(function* () {
    yield* runMigrations();
    const tasks = yield* TaskService.TaskService;
    const teams = yield* TeamWorkspaceService.TeamWorkspaceService;
    const refused = yield* Effect.flip(
      tasks.create({ id: TaskId.make("task-1"), projectId, title: "Lost" }),
    );
    assert.instanceOf(refused, TaskError);
    assert.match(refused.message, /could not be confirmed/);
    assert.strictEqual(refused.taskId, "task-1");
    assert.deepStrictEqual((yield* tasks.list({ projectId })).tasks, []);

    const unsaved = yield* Effect.flip(teams.save({ projectId, state: "{}" }));
    assert.instanceOf(unsaved, TeamWorkspaceError);
    assert.strictEqual(unsaved.message, "The team workspace could not be saved.");
    assert.isNull((yield* teams.get({ projectId })).state);

    const stopped = yield* Effect.flip(Stream.runDrain(tasks.subscribeList({ projectId })));
    assert.instanceOf(stopped, TaskError);
  }).pipe(
    Effect.provide(
      layerWith({
        "internal.tasks.create": (() => lost) as unknown as Client["internal.tasks.create"],
        "internal.teamWorkspace.save": (() =>
          lost) as unknown as Client["internal.teamWorkspace.save"],
        "internal.tasks.streamChanges": (() =>
          Stream.fromEffect(lost)) as unknown as Client["internal.tasks.streamChanges"],
      }),
    ),
  ),
);

it.effect("sends task folder writes to ortresd, and an unanswered one fails", () => {
  const sent: Array<unknown> = [];
  return Effect.gen(function* () {
    yield* runMigrations();
    const folders = yield* TaskFolderStore.TaskFolderStore;
    yield* folders.put(folder);
    const unremoved = yield* Effect.flip(folders.remove(folder.root));
    assert.instanceOf(unremoved, TaskFolderError);
    assert.strictEqual(unremoved.message, "Could not read task folders.");
    assert.deepStrictEqual(sent, [folder]);
    // Stored by ortresd, not here.
    assert.deepStrictEqual(yield* folders.list, []);
  }).pipe(
    Effect.provide(
      layerWith({
        "internal.taskFolders.put": ((input: TaskFolder) =>
          Effect.sync(() => {
            sent.push(input);
            return null;
          })) as unknown as Client["internal.taskFolders.put"],
        "internal.taskFolders.remove": (() =>
          lost) as unknown as Client["internal.taskFolders.remove"],
      }),
    ),
  );
});

it.effect("passes ortresd's refusals on and asks it to check a client's workflow edits", () => {
  const saves: Array<boolean> = [];
  const refusal = TaskError.make({
    message: "That task no longer exists.",
    taskId: TaskId.make("t"),
  });
  return Effect.gen(function* () {
    yield* runMigrations();
    const tasks = yield* TaskService.TaskService;
    const teams = yield* TeamWorkspaceService.TeamWorkspaceService;
    const refused = yield* Effect.flip(tasks.claim({ id: TaskId.make("t"), teamId: "team" }));
    assert.strictEqual(refused.message, refusal.message);
    yield* teams.save({ projectId, state: "{}" });
    yield* teams.save(
      { projectId, state: "{}" },
      { refuseWorkflowEdit: () => Effect.die("ortresd asks for this itself") },
    );
    assert.deepStrictEqual(saves, [false, true]);
  }).pipe(
    Effect.provide(
      layerWith({
        "internal.tasks.claim": (() =>
          Effect.fail(refusal)) as unknown as Client["internal.tasks.claim"],
        "internal.teamWorkspace.save": ((input: { readonly checkWorkflow: boolean }) =>
          Effect.sync(() => {
            saves.push(input.checkWorkflow);
            return { updatedAt: "2026-01-01T00:00:00.000Z", revision: "r" };
          })) as unknown as Client["internal.teamWorkspace.save"],
      }),
    ),
  );
});

it.effect("a subscriber here sees writes ortresd announces", () =>
  Effect.gen(function* () {
    const changes = yield* Queue.unbounded<null>();
    yield* Effect.gen(function* () {
      yield* runMigrations();
      const tasks = yield* TaskService.TaskService;
      const sql = yield* SqlClient.SqlClient;
      const input: TaskCreateInput = { projectId, title: "From a tool" };
      yield* tasks.create(input);
      yield* Queue.offer(changes, null);
      const seen: Array<string | undefined> = [];
      yield* tasks.subscribeList({ projectId }).pipe(
        Stream.take(2),
        Stream.runForEach((list) =>
          Effect.gen(function* () {
            seen.push(list.tasks[0]?.title);
            if (seen.length > 1) return;
            // As ortresd's own connection writes it.
            yield* sql`UPDATE agent_tasks SET title = 'Renamed in ortresd'`.pipe(Effect.orDie);
            yield* Queue.offer(changes, null);
          }),
        ),
      );
      assert.deepStrictEqual(seen, ["From a tool", "Renamed in ortresd"]);
    }).pipe(
      Effect.provide(
        layerWith({
          "internal.tasks.streamChanges": (() =>
            Stream.fromQueue(changes)) as unknown as Client["internal.tasks.streamChanges"],
        }),
      ),
    );
  }),
);

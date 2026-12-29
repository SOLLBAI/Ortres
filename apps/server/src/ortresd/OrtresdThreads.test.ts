import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, it } from "@effect/vitest";
import {
  CommandId,
  type OrchestrationV2ServerCommand,
  ProjectId,
  ProviderInstanceId,
  ProviderSessionId,
  RunId,
  ThreadId,
  type WorktreeSetupStreamEvent,
} from "@ortres/contracts";
import * as IdAllocator from "@ortres/provider-core/server/IdAllocator";
import * as ConfigProvider from "effect/ConfigProvider";
import * as Context from "effect/Context";
import * as DateTime from "effect/DateTime";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as PubSub from "effect/PubSub";
import * as Queue from "effect/Queue";
import * as Ref from "effect/Ref";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";
import * as SqlClient from "effect/sql/SqlClient";

import * as ServerConfig from "../config.ts";
import {
  DispatchModeLimit,
  type DispatchModeRefusal,
} from "../orchestration-v2/DispatchModeLimit.ts";
import * as EventSink from "../orchestration-v2/EventSink.ts";
import * as LegacyV1ThreadImporter from "../orchestration-v2/legacy/LegacyV1ThreadImporter.ts";
import * as Orchestrator from "../orchestration-v2/Orchestrator.ts";
import * as ProjectionStore from "../orchestration-v2/ProjectionStore.ts";
import * as ProjectStore from "../orchestration-v2/ProjectStore.ts";
import * as ProviderRuntimeRecoveryService from "../orchestration-v2/ProviderRuntimeRecoveryService.ts";
import * as ProviderSessionManager from "../orchestration-v2/ProviderSessionManager.ts";
import * as PullRequestSyncReactor from "../orchestration-v2/PullRequestSyncReactor.ts";
import * as RuntimeLayer from "../orchestration-v2/runtimeLayer.ts";
import * as ThreadLaunchService from "../orchestration-v2/ThreadLaunchService.ts";
import * as ThreadManagementService from "../orchestration-v2/ThreadManagementService.ts";
import * as SqlitePersistence from "../persistence/Sqlite.ts";
import * as ProjectEnrichmentService from "../project/ProjectEnrichmentService.ts";
import * as ProjectService from "../project/ProjectService.ts";
import * as WorktreeSetupTracker from "../project/WorktreeSetupTracker.ts";
import * as ProviderInstanceRegistry from "../provider/ProviderInstanceRegistry.ts";
import * as ProviderRegistry from "../provider/ProviderRegistry.ts";
import { ServerActivation } from "../serverActivation.ts";
import * as ServerSettings from "../serverSettings.ts";
import * as WorkspacePaths from "../workspace/WorkspacePaths.ts";
import * as OrtresdInternalTestkit from "./OrtresdInternalTestkit.ts";
import * as OrtresdThreads from "./OrtresdThreads.ts";

const at = "2026-01-01T00:00:00.000Z";
const projectId = ProjectId.make("project-1");
const threadId = ThreadId.make("thread-1");

const deletedProject = {
  id: projectId,
  title: "Project",
  workspaceRoot: "/work/project",
  repositoryIdentity: null,
  faviconPath: null,
  defaultModelSelection: null,
  defaultThreadEnvMode: null,
  autoPull: false,
  projectIcon: null,
  scripts: [],
  trackedFolders: [],
  pinnedAt: null,
  archivedAt: null,
  createdAt: at,
  updatedAt: at,
  deletedAt: at,
};

interface Call {
  readonly method: string;
  readonly input: unknown;
  readonly limit?: unknown;
}

/** This server's services over a fake ortresd that shares its database. */
const setup = Effect.fn("setup")(function* (
  answer: (call: Call, sql: SqlClient.SqlClient) => Effect.Effect<unknown, Schema.Json>,
  activation: Effect.Effect<void> = Effect.never,
) {
  const calls: Array<Call> = [];
  const order: Array<string> = [];
  const commits = yield* Queue.unbounded<number>();
  const setups = yield* Queue.unbounded<WorktreeSetupStreamEvent>();
  const base = yield* Layer.build(
    RuntimeLayer.layerEventInfrastructure.pipe(
      Layer.provideMerge(
        Layer.mergeAll(
          SqlitePersistence.layerMemory,
          ServerConfig.layerTest(process.cwd(), { prefix: "ortresd-threads-" }),
        ),
      ),
      Layer.provideMerge(NodeServices.layer),
    ),
  );
  const sql = Context.get(base, SqlClient.SqlClient);
  const { environment } = yield* OrtresdInternalTestkit.serveFake(
    {},
    {
      "internal.orchestration.instances": () =>
        Effect.sync(() => {
          order.push("instances");
          return null;
        }),
      "internal.orchestration.begin": () =>
        Effect.sync(() => {
          order.push("begin");
          return null;
        }),
      "internal.orchestration.stop": () =>
        Effect.sync(() => {
          order.push("stop");
          return null;
        }),
      "internal.orchestration.worktreeSetup": () => Stream.fromQueue(setups),
      "internal.orchestration.committed": () => Stream.fromQueue(commits),
      "internal.orchestration.call": (call) => {
        calls.push(call);
        order.push(call.method);
        return answer(call, sql);
      },
    },
  );
  const changes = yield* PubSub.unbounded<void>();
  const sink = yield* Queue.unbounded<ReadonlyArray<number>>();
  const services = yield* Layer.build(
    Layer.mergeAll(
      OrtresdThreads.layerEventSink,
      OrtresdThreads.layerOrchestrator,
      OrtresdThreads.layerProjectService,
      OrtresdThreads.layerProviderSessionManager,
      OrtresdThreads.layerProviderRuntimeRecovery,
      OrtresdThreads.layerThreadLaunch,
      OrtresdThreads.layerWorktreeSetupTracker,
      OrtresdThreads.layerThreadReactors.pipe(
        Layer.provide(Layer.succeed(ServerActivation, activation)),
      ),
    ).pipe(
      Layer.provide(
        Layer.mergeAll(
          Layer.succeedContext(base),
          IdAllocator.layer.pipe(Layer.provide(NodeCrypto.layer)),
          ProjectStore.layer.pipe(Layer.provide(Layer.succeedContext(base))),
          Layer.mock(ProjectionStore.ProjectionStoreV2)({}),
          Layer.mock(LegacyV1ThreadImporter.LegacyV1ThreadImporter)({}),
          Layer.mock(WorkspacePaths.WorkspacePaths)({}),
          ServerSettings.layerTest(),
          Layer.mock(ProjectEnrichmentService.ProjectEnrichmentService)({
            peek: () =>
              Effect.succeed({
                repositoryIdentity: null,
                faviconPath: null,
                repositoryIdentityResolved: false,
              }),
            invalidate: (roots) =>
              Effect.sync(() => {
                order.push(...Array.from(roots, (root) => `invalidate ${root}`));
              }),
          }),
          Layer.mock(Orchestrator.OrchestratorV2)({}),
          Layer.mock(ThreadManagementService.ThreadManagementService)({
            getThreadProjection: (id) => Effect.succeed({ thread: { id } } as never),
          }),
          Layer.mock(EventSink.EventSinkV2)({
            publishStored: (events) =>
              Effect.suspend(() => {
                order.push("publish");
                return Queue.offer(
                  sink,
                  events.map(({ sequence }) => sequence),
                );
              }).pipe(Effect.asVoid),
          }),
          Layer.mock(ProviderInstanceRegistry.ProviderInstanceRegistry)({
            listInstances: Effect.succeed([]),
            listUnavailable: Effect.succeed([]),
            subscribeChanges: PubSub.subscribe(changes),
          }),
          Layer.mock(ProviderRegistry.ProviderRegistry)({
            getProviders: Effect.succeed([]),
            streamChanges: Stream.never,
          }),
          ConfigProvider.layer(ConfigProvider.fromEnv({ env: environment })),
        ),
      ),
    ),
  );
  return { calls, commits, order, services, setups, sql, published: sink };
});

/** Commits as ortresd does: in the database only. */
const deleteProject = Effect.fn("deleteProject")(function* (
  sql: SqlClient.SqlClient,
  version: number,
) {
  const rows = yield* sql<{ readonly sequence: number }>`
    INSERT INTO orchestration_events (
      event_id, aggregate_kind, stream_id, stream_version, event_type, occurred_at, actor_kind,
      payload_json, metadata_json, application_event_version
    ) VALUES (
      ${`event-${version}`}, 'project', ${projectId}, ${version}, 'project.deleted', ${at}, 'server',
      ${JSON.stringify({ projectId, deletedAt: at })}, '{}', 2
    ) RETURNING sequence
  `;
  return rows[0]!.sequence;
});

it.live("asks nothing of ortresd before it began, and tells the readers here what it commits", () =>
  Effect.gen(function* () {
    const fake = yield* setup((_call, sql) =>
      Effect.gen(function* () {
        yield* sql`
          INSERT INTO projection_projects ${sql.insert({
            project_id: projectId,
            title: "Project",
            workspace_root: "/work/project",
            scripts_json: "[]",
            created_at: at,
            updated_at: at,
            deleted_at: at,
            auto_pull: 0,
          })}
        `;
        return { project: deletedProject, publishThrough: yield* deleteProject(sql, 1) };
      }).pipe(Effect.orDie),
    );
    const projects = Context.get(fake.services, ProjectService.ProjectService);
    const recovery = Context.get(
      fake.services,
      ProviderRuntimeRecoveryService.ProviderRuntimeRecoveryService,
    );
    const deleting = yield* projects
      .delete({ commandId: CommandId.make("command-1"), projectId, force: true })
      .pipe(Effect.forkScoped);
    yield* recovery.recover;
    assert.deepStrictEqual(yield* Fiber.join(deleting), deletedProject);
    // Told before the caller goes on, and only once.
    const [first] = yield* Queue.take(fake.published);
    assert.deepStrictEqual(
      fake.order.filter((step) => step !== "instances"),
      ["begin", "projects.mutate", "invalidate /work/project", "publish"],
    );
    assert.strictEqual(fake.order[0], "instances");
    assert.deepStrictEqual(fake.calls[0]?.input, {
      type: "project.delete",
      commandId: "command-1",
      projectId,
      force: true,
    });

    // What an agent's turn commits, which nobody here asked for.
    const sequence = yield* deleteProject(fake.sql, 2);
    yield* Queue.offer(fake.commits, first!);
    yield* Queue.offer(fake.commits, sequence);
    assert.deepStrictEqual(yield* Queue.take(fake.published), [sequence]);
  }).pipe(Effect.scoped),
);

it.live("refuses a project in ortresd's own words, and changes none here", () =>
  Effect.gen(function* () {
    const conflict = {
      _tag: "ProjectConflictError",
      projectId,
      workspaceRoot: "/work/project",
      conflictingProjectId: "project-2",
    };
    const missing = {
      _tag: "ProjectOperationError",
      operation: "normalize-workspace",
      projectId,
      workspaceRoot: "/work/project",
      cause: { name: "WorkspaceRootNotExistsError", message: "There is no such folder." },
    };
    const answers: Array<Schema.Json> = [conflict, missing];
    const fake = yield* setup(() => Effect.failSync(() => answers.shift() ?? null));
    yield* Context.get(fake.services, ProviderRuntimeRecoveryService.ProviderRuntimeRecoveryService)
      .recover;
    const projects = Context.get(fake.services, ProjectService.ProjectService);
    const create = projects.create({
      commandId: CommandId.make("command-1"),
      projectId,
      title: "Project",
      workspaceRoot: "/work/project",
    });
    const refused = yield* Effect.flip(create);
    assert.instanceOf(refused, ProjectService.ProjectConflictError);
    assert.strictEqual(refused.conflictingProjectId, "project-2");
    const failed = yield* Effect.flip(create);
    assert.instanceOf(failed, ProjectService.ProjectOperationError);
    assert.strictEqual(failed.operation, "normalize-workspace");
    assert.strictEqual((failed.cause as Error).message, "There is no such folder.");
    const lost = yield* Effect.flip(create);
    assert.instanceOf(lost, ProjectService.ProjectOperationError);
    assert.strictEqual(lost.operation, "dispatch-project-command");
  }).pipe(Effect.scoped),
);

it.live("gives back ortresd's own error, and says when there was no answer", () =>
  Effect.gen(function* () {
    const command = {
      type: "thread.archive",
      commandId: CommandId.make("command-1"),
      threadId,
    } as unknown as OrchestrationV2ServerCommand;
    const fake = yield* setup(({ method }) =>
      method === "dispatch"
        ? Effect.fail({ _tag: "OrchestratorProjectionError", threadId })
        : Effect.die("broken"),
    );
    yield* Context.get(fake.services, ProviderRuntimeRecoveryService.ProviderRuntimeRecoveryService)
      .recover;
    const orchestrator = Context.get(fake.services, Orchestrator.OrchestratorV2);
    const sessions = Context.get(fake.services, ProviderSessionManager.ProviderSessionManagerV2);
    const refused = yield* Effect.flip(orchestrator.dispatch(command));
    assert.instanceOf(refused, Orchestrator.OrchestratorProjectionError);
    const unanswered = yield* Effect.flip(sessions.close(ProviderSessionId.make("session-1")));
    assert.instanceOf(unanswered, ProviderSessionManager.ProviderSessionCloseError);
    // A guess would let a sign-out or a cleanup go on under a live agent.
    assert.isTrue(
      Exit.isFailure(yield* Effect.exit(sessions.isLive(ProviderSessionId.make("session-1")))),
    );
  }).pipe(Effect.scoped),
);

it.live("never writes or runs an agent in this server", () =>
  Effect.gen(function* () {
    const fake = yield* setup(() => Effect.die("asked"));
    const sink = Context.get(fake.services, EventSink.EventSinkV2);
    const sessions = Context.get(fake.services, ProviderSessionManager.ProviderSessionManagerV2);
    for (const local of [
      sink.writeWithEffects({ events: [], effects: [] }),
      sink.commitCommand({} as never),
      sink.commitProjectCommand({} as never),
      sink.commitRejectedProjectCommand({} as never),
      sink.withProviderBatch(Effect.void),
      sessions.open({} as never),
    ]) {
      assert.isTrue(Exit.hasDies(yield* Effect.exit<unknown, unknown, never>(local)));
    }
    // It ends at once, though ortresd never began.
    yield* sessions.shutdown;
    assert.deepStrictEqual(fake.order, []);
  }).pipe(Effect.scoped),
);

it.live("has ortresd act on its threads once this server is in charge, until it does", () =>
  Effect.gen(function* () {
    const activated = yield* Deferred.make<void>();
    const started = yield* Queue.unbounded<number>();
    let asked = 0;
    const fake = yield* setup(({ method }) => {
      if (method !== "reactors.start") return Effect.succeed(null);
      asked += 1;
      return Queue.offer(started, asked).pipe(
        Effect.andThen(asked === 1 ? Effect.die("Node does not answer yet") : Effect.succeed(null)),
      );
    }, Deferred.await(activated));
    const steps = () => fake.order.filter((step) => step !== "instances");
    yield* Context.get(fake.services, ProviderRuntimeRecoveryService.ProviderRuntimeRecoveryService)
      .recover;
    const reactor = Context.get(fake.services, PullRequestSyncReactor.PullRequestSyncReactor);
    const key = { host: "github.com", repository: "owner/repository", number: 7 };
    yield* reactor.requestSync(key);
    assert.deepStrictEqual(steps(), ["begin", "reactors.syncPullRequest"]);
    assert.deepStrictEqual(fake.calls[0]?.input, key);

    yield* Deferred.succeed(activated, undefined);
    yield* Queue.take(started);
    yield* Queue.take(started);
    yield* reactor.requestSync(key);
    assert.deepStrictEqual(steps().slice(2), [
      "reactors.start",
      "reactors.start",
      "reactors.syncPullRequest",
    ]);
  }).pipe(Effect.scoped),
);

const launchInput = {
  commandId: CommandId.make("launch-1"),
  threadId,
  projectId,
  title: "New thread",
  modelSelection: { instanceId: ProviderInstanceId.make("codex"), model: "gpt-5.4" },
  runtimeMode: "full-access",
  interactionMode: "default",
  workspaceStrategy: { type: "root" },
  createdBy: "user",
  creationSource: "web",
} satisfies ThreadLaunchService.ThreadLaunchInput;

it.live("launches in ortresd once it began, and reads the thread here after its commit", () =>
  Effect.gen(function* () {
    const fake = yield* setup((_call, sql) =>
      deleteProject(sql, 1).pipe(
        Effect.orDie,
        Effect.map((publishThrough) => ({ threadId, resumed: false, sequence: 7, publishThrough })),
      ),
    );
    const launches = Context.get(fake.services, ThreadLaunchService.ThreadLaunchService);
    const recovery = Context.get(
      fake.services,
      ProviderRuntimeRecoveryService.ProviderRuntimeRecoveryService,
    );
    const launching = yield* launches.launch(launchInput).pipe(Effect.forkScoped);
    yield* recovery.recover;
    const launched = yield* Fiber.join(launching);
    assert.deepStrictEqual(launched, {
      threadId,
      resumed: false,
      sequence: 7,
      projection: { thread: { id: threadId } } as never,
    });
    assert.strictEqual((yield* Queue.take(fake.published)).length, 1);
    assert.deepStrictEqual(
      fake.order.filter((step) => step !== "instances"),
      ["begin", "launch", "publish"],
    );
    assert.deepStrictEqual(fake.calls[0]?.input, launchInput);
  }).pipe(Effect.scoped),
);

it.live("tells a refused launch from one that nobody knows the end of", () =>
  Effect.gen(function* () {
    const cause = {
      _tag: "OrchestratorSubagentThreadReadOnlyError",
      commandId: "launch-1",
      threadId,
    };
    const refusals: Array<Effect.Effect<never, Schema.Json>> = [
      Effect.fail({
        _tag: "ThreadLaunchError",
        operation: "dispatch-message",
        commandId: "launch-1",
        projectId,
        threadId,
        cause,
      }),
      Effect.fail({
        _tag: "ThreadLaunchError",
        operation: "resolve-project",
        commandId: "launch-1",
        projectId,
        cause: { name: "Error", message: "Project not found." },
      }),
      Effect.die("broken"),
    ];
    const fake = yield* setup(() => refusals.shift()!);
    yield* Context.get(fake.services, ProviderRuntimeRecoveryService.ProviderRuntimeRecoveryService)
      .recover;
    const launches = Context.get(fake.services, ThreadLaunchService.ThreadLaunchService);
    const refused = Effect.gen(function* () {
      const error = yield* Effect.flip(launches.launch(launchInput));
      assert.instanceOf(error, ThreadLaunchService.ThreadLaunchError);
      return error as ThreadLaunchService.ThreadLaunchError;
    });
    const readOnly = yield* refused;
    assert.strictEqual(readOnly.operation, "dispatch-message");
    // By its class the message intake knows that the message was not stored.
    assert.instanceOf(readOnly.cause, Orchestrator.OrchestratorSubagentThreadReadOnlyError);
    const missing = yield* refused;
    assert.strictEqual(missing.operation, "resolve-project");
    assert.strictEqual((missing.cause as Error).message, "Project not found.");
    assert.strictEqual((yield* refused).operation, "update-thread");
  }).pipe(Effect.scoped),
);

it.live("gives ortresd the caller's mode limit, and learns which thread was above it", () =>
  Effect.gen(function* () {
    const refusal: DispatchModeRefusal = {
      threadId,
      mode: "runtime",
      runtimeMode: "full-access",
      interactionMode: "default",
    };
    const fake = yield* setup(({ limit }) =>
      Effect.fail({
        _tag: "OrchestratorThreadAboveModeLimitError",
        commandId: "command-1",
        ...refusal,
        ...(limit === undefined ? {} : { dispatchModeRefusal: { ...refusal } }),
      }),
    );
    yield* Context.get(fake.services, ProviderRuntimeRecoveryService.ProviderRuntimeRecoveryService)
      .recover;
    const retry = Context.get(
      fake.services,
      ThreadLaunchService.ThreadLaunchService,
    ).retryPreparation({
      commandId: CommandId.make("command-1"),
      threadId,
      runId: RunId.make("run-1"),
    });
    const refused = yield* Ref.make<DispatchModeRefusal | undefined>(undefined);
    const limited = yield* Effect.flip(
      Effect.provideService(retry, DispatchModeLimit, {
        runtimeMode: "auto",
        interactionMode: "plan",
        refused,
      }),
    );
    assert.instanceOf(limited, Orchestrator.OrchestratorThreadAboveModeLimitError);
    assert.deepStrictEqual(yield* Ref.get(refused), refusal);
    assert.deepStrictEqual(fake.calls[0]?.limit, { runtimeMode: "auto", interactionMode: "plan" });
    yield* Effect.flip(retry);
    assert.notProperty(fake.calls[1], "limit");
  }).pipe(Effect.scoped),
);

it.live("follows and cancels the worktree setups of ortresd", () =>
  Effect.gen(function* () {
    const fake = yield* setup(() => Effect.succeed(true));
    yield* Context.get(fake.services, ProviderRuntimeRecoveryService.ProviderRuntimeRecoveryService)
      .recover;
    const tracker = Context.get(fake.services, WorktreeSetupTracker.WorktreeSetupTracker);
    const running = {
      threadId,
      phase: "running",
      startedAt: at,
      endedAt: null,
      branch: null,
      baseRef: "main",
      worktreePath: null,
      setupScript: null,
      stages: [],
      error: null,
      sequence: 0,
    } satisfies WorktreeSetupStreamEvent;
    yield* Queue.offerAll(fake.setups, [running, null]);
    const seen = yield* tracker.stream(threadId).pipe(Stream.take(2), Stream.runCollect);
    assert.deepStrictEqual(seen, [running, null]);
    assert.isTrue(yield* tracker.cancel(threadId));
    assert.deepInclude(fake.calls[0], { method: "cancelSetup", input: { threadId } });
    // A setup that this server began would be one that no client sees.
    assert.isTrue(Exit.hasDies(yield* Effect.exit(tracker.markUncancellable(threadId))));
  }).pipe(Effect.scoped),
);

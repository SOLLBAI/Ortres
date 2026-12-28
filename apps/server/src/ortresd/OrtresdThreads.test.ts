import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, it } from "@effect/vitest";
import {
  CommandId,
  type OrchestrationV2ServerCommand,
  ProjectId,
  ProviderSessionId,
  ThreadId,
} from "@ortres/contracts";
import * as ConfigProvider from "effect/ConfigProvider";
import * as Context from "effect/Context";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as PubSub from "effect/PubSub";
import * as Queue from "effect/Queue";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";
import * as SqlClient from "effect/sql/SqlClient";

import * as ServerConfig from "../config.ts";
import * as EventSink from "../orchestration-v2/EventSink.ts";
import * as Orchestrator from "../orchestration-v2/Orchestrator.ts";
import * as ProviderRuntimeRecoveryService from "../orchestration-v2/ProviderRuntimeRecoveryService.ts";
import * as ProviderSessionManager from "../orchestration-v2/ProviderSessionManager.ts";
import * as RuntimeLayer from "../orchestration-v2/runtimeLayer.ts";
import * as SqlitePersistence from "../persistence/Sqlite.ts";
import * as ProviderInstanceRegistry from "../provider/ProviderInstanceRegistry.ts";
import * as ProviderRegistry from "../provider/ProviderRegistry.ts";
import * as OrtresdInternalTestkit from "./OrtresdInternalTestkit.ts";
import * as OrtresdThreads from "./OrtresdThreads.ts";

const at = "2026-01-01T00:00:00.000Z";
const projectId = ProjectId.make("project-1");
const threadId = ThreadId.make("thread-1");

interface Call {
  readonly method: string;
  readonly input: unknown;
}

/** This server's services over a fake ortresd that shares its database. */
const setup = Effect.fn("setup")(function* (
  answer: (call: Call, sql: SqlClient.SqlClient) => Effect.Effect<unknown, Schema.Json>,
) {
  const calls: Array<Call> = [];
  const order: Array<string> = [];
  const commits = yield* Queue.unbounded<number>();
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
      OrtresdThreads.layerProviderSessionManager,
      OrtresdThreads.layerProviderRuntimeRecovery,
    ).pipe(
      Layer.provide(
        Layer.mergeAll(
          Layer.succeedContext(base),
          Layer.mock(Orchestrator.OrchestratorV2)({}),
          Layer.mock(EventSink.EventSinkV2)({
            publishStored: (events) =>
              Queue.offer(
                sink,
                events.map(({ sequence }) => sequence),
              ).pipe(Effect.asVoid),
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
  return { calls, commits, order, services, sql, published: sink };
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
        const sequence = yield* deleteProject(sql, 1).pipe(Effect.orDie);
        return {
          receipt: {
            commandId: "command-1",
            projectId,
            commandType: "project.delete",
            acceptedAt: at,
            resultSequence: sequence,
            status: "accepted",
            error: null,
          },
          committed: true,
        };
      }),
    );
    const sink = Context.get(fake.services, EventSink.EventSinkV2);
    const recovery = Context.get(
      fake.services,
      ProviderRuntimeRecoveryService.ProviderRuntimeRecoveryService,
    );
    const committing = yield* sink
      .commitProjectCommand({
        commandId: CommandId.make("command-1"),
        projectId,
        commandType: "project.delete",
        acceptedAt: DateTime.makeUnsafe(at),
        event: { type: "project.deleted" } as never,
      })
      .pipe(Effect.forkScoped);
    yield* recovery.recover;
    const { receipt } = yield* Fiber.join(committing);
    assert.strictEqual(DateTime.formatIso(receipt.acceptedAt), at);
    // Told before the caller goes on, and only once.
    assert.deepStrictEqual(yield* Queue.take(fake.published), [receipt.resultSequence]);
    assert.deepStrictEqual(
      fake.order.filter((step) => step !== "instances"),
      ["begin", "commitProjectCommand"],
    );
    assert.strictEqual(fake.order[0], "instances");
    assert.deepInclude(fake.calls[0]?.input as object, { acceptedAt: at });

    // What an agent's turn commits, which nobody here asked for.
    const sequence = yield* deleteProject(fake.sql, 2);
    yield* Queue.offer(fake.commits, receipt.resultSequence);
    yield* Queue.offer(fake.commits, sequence);
    assert.deepStrictEqual(yield* Queue.take(fake.published), [sequence]);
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

import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import { expect, it } from "@effect/vitest";
import { EnvironmentId, ProjectId, ProviderInstanceId, TaskId, ThreadId } from "@t3tools/contracts";
import * as NodeSqliteClient from "@t3tools/shared/nodeSqliteClient";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Stream from "effect/Stream";
import { McpSchema, McpServer } from "effect/ai";

import * as ThreadManagement from "../../../orchestration-v2/ThreadManagementService.ts";
import { runMigrations } from "../../../persistence/Migrations.ts";
import * as TaskService from "../../../tasks/TaskService.ts";
import * as McpHttpServer from "../../McpHttpServer.ts";
import * as McpInvocationContext from "../../McpInvocationContext.ts";
import * as McpToolAccess from "../../McpToolAccess.ts";
import { liveThreadShell } from "../../McpToolAccess.testkit.ts";
import * as TaskHandlers from "./handlers.ts";
import { TasksToolkit } from "./tools.ts";

const threadId = ThreadId.make("thread:tasks");
const projectId = ProjectId.make("project:tasks");

const layerDependencies = Layer.mergeAll(
  TaskService.layer.pipe(
    Layer.provideMerge(
      Layer.mergeAll(NodeSqliteClient.layer({ filename: ":memory:" }), NodeCrypto.layer),
    ),
  ),
  Layer.succeed(McpInvocationContext.McpInvocationContext, {
    environmentId: EnvironmentId.make("environment:tasks"),
    requestNamespace: "provider:tasks",
    thread: {
      threadId,
      providerSessionId: "provider:tasks",
      providerInstanceId: ProviderInstanceId.make("codex"),
    },
    client: undefined,
    capabilities: new Set(["orchestration" as const]),
    issuedAt: 0,
  }),
  Layer.mock(ThreadManagement.ThreadManagementService)({
    getThreadShell: () => Effect.succeed(liveThreadShell(threadId)),
  }),
);

const layerTasksServer = McpHttpServer.toolkitRegistration(TasksToolkit, TaskHandlers.layer).pipe(
  Layer.provideMerge(layerDependencies),
);

const callClient = McpSchema.McpServerClient.of({
  clientId: 1,
  protocolVersion: "2025-06-18",
  clientCapabilities: {},
  clientInfo: { name: "tasks-test", version: "1" },
  initializePayload: {
    protocolVersion: "2025-06-18",
    capabilities: {},
    clientInfo: { name: "tasks-test", version: "1" },
  },
  getClient: Effect.die("unused"),
});

it.effect("acts as the calling agent and returns the service's refusal", () =>
  Effect.gen(function* () {
    yield* runMigrations();
    const tasks = yield* TaskService.TaskService;
    const toolkit = yield* TasksToolkit;
    const setStatus = (params: Parameters<typeof toolkit.handle<"t3_task_set_status">>[1]) =>
      toolkit.handle("t3_task_set_status", params).pipe(
        Stream.unwrap,
        Stream.runCollect,
        Effect.map((parts) => parts.at(-1)?.result),
      );
    const create = (params: Parameters<typeof toolkit.handle<"t3_task_create">>[1]) =>
      toolkit.handle("t3_task_create", params).pipe(
        Stream.unwrap,
        Stream.runCollect,
        Effect.map((parts) => parts.at(-1)?.result),
      );

    const backlog = yield* tasks.create({
      id: TaskId.make("backlog"),
      projectId,
      title: "Ship it",
      requiresConfirmation: true,
    });
    const part = yield* tasks.create({
      id: TaskId.make("part"),
      projectId,
      title: "Do the part",
      parentTaskId: backlog.task.id,
    });

    expect(Object.keys(toolkit.tools)).not.toContain("t3_task_confirm");

    // Claiming to be the user changes nothing: the call is the calling thread's.
    const started = yield* setStatus({
      id: part.task.id,
      status: "in_progress",
      actor: { type: "user" },
    } as Parameters<typeof toolkit.handle<"t3_task_set_status">>[1]);
    expect(started).toMatchObject({
      task: { status: "in_progress", updatedBy: { type: "agent", id: threadId } },
    });

    expect(yield* setStatus({ id: part.task.id, status: "blocked" })).toMatchObject({
      code: "invalid_request",
      message: "A blocked task needs a reason.",
    });

    yield* setStatus({ id: part.task.id, status: "done" });
    expect(yield* setStatus({ id: backlog.task.id, status: "done" })).toMatchObject({
      code: "invalid_request",
      message: "This task is waiting for the user to confirm it.",
    });

    // Creating it already done is the same confirmation by another route.
    expect(
      yield* create({
        projectId,
        title: "Already closed",
        requiresConfirmation: true,
        status: "done",
      }),
    ).toMatchObject({
      code: "invalid_request",
      message: "This task is waiting for the user to confirm it.",
    });

    // An agent may still create its own finished part, which needs no confirmation.
    expect(yield* create({ projectId, title: "Finished part", status: "done" })).toMatchObject({
      task: { status: "done", updatedBy: { type: "agent", id: threadId } },
    });
  }).pipe(
    Effect.provide(
      McpToolAccess.HandlersLayer.layer(TaskHandlers.layer).pipe(
        Layer.provideMerge(layerDependencies),
      ),
    ),
  ),
);

it.effect("a task refusal reaches the model as an MCP error result", () =>
  Effect.gen(function* () {
    yield* runMigrations();
    const tasks = yield* TaskService.TaskService;
    const server = yield* McpServer.McpServer;
    const part = yield* tasks.create({
      id: TaskId.make("part-mcp"),
      projectId,
      title: "Do the part",
    });

    const result = yield* server
      .callTool({
        name: "t3_task_set_status",
        arguments: { id: part.task.id, status: "blocked" },
      })
      .pipe(Effect.provideService(McpSchema.McpServerClient, callClient));

    expect(result.isError).toBe(true);
    const first = result.content[0];
    expect(first?.type).toBe("text");
    const refusal = first?.type === "text" ? JSON.parse(first.text) : undefined;
    expect(refusal).toMatchObject({
      code: "invalid_request",
      message: "A blocked task needs a reason.",
    });
  }).pipe(
    Effect.provide(
      layerTasksServer.pipe(Layer.provideMerge(McpHttpServer.layerInProcessMcpServer)),
    ),
  ),
);

import { OrchestratorMcpFailure, TaskError, type TaskActor } from "@t3tools/contracts";
import * as Effect from "effect/Effect";

import * as TaskService from "../../../tasks/TaskService.ts";
import * as McpInvocationContext from "../../McpInvocationContext.ts";
import * as McpToolAccess from "../../McpToolAccess.ts";
import { TasksToolkit } from "./tools.ts";

const failure = (error: TaskError) =>
  new OrchestratorMcpFailure({ code: "invalid_request", message: error.message });

/** A model is never the user, whatever client it runs in: confirming stays a person's call. */
const callerActor = McpInvocationContext.McpInvocationContext.pipe(
  Effect.map((scope): TaskActor => {
    if (scope.thread !== undefined) return { type: "agent", id: scope.thread.threadId };
    const label = scope.client?.label.trim();
    return label ? { type: "agent", label } : { type: "agent" };
  }),
);

const asCaller =
  <Input, A>(run: (input: Input & { readonly actor: TaskActor }) => Effect.Effect<A, TaskError>) =>
  (input: Input) =>
    callerActor.pipe(
      Effect.flatMap((actor) => run({ ...input, actor })),
      Effect.mapError(failure),
    );

const make = Effect.gen(function* () {
  const tasks = yield* TaskService.TaskService;

  return {
    t3_task_list: McpToolAccess.reads((input) => tasks.list(input).pipe(Effect.mapError(failure))),
    t3_task_get: McpToolAccess.reads((input) => tasks.detail(input).pipe(Effect.mapError(failure))),
    t3_task_create: McpToolAccess.writes(asCaller(tasks.create)),
    t3_task_claim: McpToolAccess.writes(asCaller(tasks.claim)),
    t3_task_set_status: McpToolAccess.writes(asCaller(tasks.setStatus)),
    t3_task_add_update: McpToolAccess.writes(asCaller(tasks.addUpdate)),
  } satisfies McpToolAccess.Handlers<typeof TasksToolkit.tools>;
});

export const layer = McpToolAccess.toLayer(TasksToolkit, make);

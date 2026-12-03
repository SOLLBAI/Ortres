import { OrchestratorMcpFailure, TaskError } from "@t3tools/contracts";
import * as Effect from "effect/Effect";

import * as TaskService from "../../../tasks/TaskService.ts";
import * as McpToolAccess from "../../McpToolAccess.ts";
import { TasksToolkit } from "./tools.ts";

const failure = (error: TaskError) =>
  new OrchestratorMcpFailure({ code: "invalid_request", message: error.message });

const make = Effect.gen(function* () {
  const tasks = yield* TaskService.TaskService;

  return {
    t3_task_list: McpToolAccess.reads((input) => tasks.list(input).pipe(Effect.mapError(failure))),
    t3_task_get: McpToolAccess.reads((input) => tasks.detail(input).pipe(Effect.mapError(failure))),
    t3_task_create: McpToolAccess.writes((input) =>
      tasks.create(input).pipe(Effect.mapError(failure)),
    ),
    t3_task_claim: McpToolAccess.writes((input) =>
      tasks.claim(input).pipe(Effect.mapError(failure)),
    ),
    t3_task_set_status: McpToolAccess.writes((input) =>
      tasks.setStatus(input).pipe(Effect.mapError(failure)),
    ),
    t3_task_add_update: McpToolAccess.writes((input) =>
      tasks.addUpdate(input).pipe(Effect.mapError(failure)),
    ),
    t3_task_confirm: McpToolAccess.writes((input) =>
      tasks.confirm(input).pipe(Effect.mapError(failure)),
    ),
  } satisfies McpToolAccess.Handlers<typeof TasksToolkit.tools>;
});

export const layer = McpToolAccess.toLayer(TasksToolkit, make);

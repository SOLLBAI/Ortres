import {
  TaskClaimInput,
  TaskCreateInput,
  TaskDetailInput,
  TaskDetailResult,
  TaskListInput,
  TaskListResult,
  TaskMutationResult,
  TaskStatusInput,
  TaskUpdateActionInput,
  OrchestratorMcpFailure,
} from "@ortres/contracts";
import { Tool, Toolkit } from "effect/ai";
import * as Struct from "effect/Struct";

import * as TaskService from "../../../tasks/TaskService.ts";
import * as ThreadManagementService from "../../../orchestration-v2/ThreadManagementService.ts";
import * as McpInvocationContext from "../../McpInvocationContext.ts";

// Writes act as the calling agent (see handlers.ts), so the parameters leave out `actor`.
const shared = {
  failure: OrchestratorMcpFailure,
  failureMode: "return" as const,
  dependencies: [
    TaskService.TaskService,
    McpInvocationContext.McpInvocationContext,
    ThreadManagementService.ThreadManagementService,
  ],
};

const TaskListTool = Tool.make("t3_task_list", {
  ...shared,
  description:
    "List a project's tasks with their parent rollup, one bounded page at a time (default 500, pass limit and cursor to page further). Each task carries only its newest updatesPerTask entries (default 50; pass 0 or 1 for a light list). Use t3_task_get for a task's full history. Team parts carry a parentTaskId; ad-hoc work has none.",
  parameters: TaskListInput,
  success: TaskListResult,
})
  .annotate(Tool.Readonly, true)
  .annotate(Tool.Destructive, false);

const TaskGetTool = Tool.make("t3_task_get", {
  ...shared,
  description: "Read one task with its children, dependencies, rollup and update history.",
  parameters: TaskDetailInput,
  success: TaskDetailResult,
})
  .annotate(Tool.Readonly, true)
  .annotate(Tool.Destructive, false);

const TaskCreateTool = Tool.make("t3_task_create", {
  ...shared,
  description:
    "Create a backlog item or an agent part. Pass parentTaskId to attach a part to a backlog item; omit it for ad-hoc work.",
  parameters: TaskCreateInput.mapFields(Struct.omit(["actor"])),
  success: TaskMutationResult,
}).annotate(Tool.Destructive, true);

const TaskClaimTool = Tool.make("t3_task_claim", {
  ...shared,
  description:
    "Claim a backlog item for one team. A backlog item can belong to only one team; repeating the same claim is a no-op.",
  parameters: TaskClaimInput.mapFields(Struct.omit(["actor"])),
  success: TaskMutationResult,
}).annotate(Tool.Destructive, true);

const TaskSetStatusTool = Tool.make("t3_task_set_status", {
  ...shared,
  description:
    "Move a task to another status. A backlog item can be marked done only after every part is done or cancelled; a backlog item with no parts is ready. Cancelled parts do not block completion, but failed parts still do. When it requires confirmation, it can be marked done only after the user confirms it.",
  parameters: TaskStatusInput.mapFields(Struct.omit(["actor"])),
  success: TaskMutationResult,
}).annotate(Tool.Destructive, true);

const TaskAddUpdateTool = Tool.make("t3_task_add_update", {
  ...shared,
  description:
    "Record progress, a note, an artifact or a needs-you flag for a part. Setting needsUser raises the parent's Needs your decision badge until the part finishes.",
  parameters: TaskUpdateActionInput.mapFields(Struct.omit(["actor"])),
  success: TaskMutationResult,
}).annotate(Tool.Destructive, true);

export const TasksToolkit = Toolkit.make(
  TaskListTool,
  TaskGetTool,
  TaskCreateTool,
  TaskClaimTool,
  TaskSetStatusTool,
  TaskAddUpdateTool,
);

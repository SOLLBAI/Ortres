import {
  TaskClaimInput,
  TaskConfirmInput,
  TaskCreateInput,
  TaskDetailInput,
  TaskDetailResult,
  TaskListInput,
  TaskListResult,
  TaskMutationResult,
  TaskStatusInput,
  TaskUpdateActionInput,
  OrchestratorMcpFailure,
} from "@t3tools/contracts";
import { Tool, Toolkit } from "effect/ai";
import * as Schema from "effect/Schema";

import * as TaskService from "../../../tasks/TaskService.ts";
import * as ThreadManagementService from "../../../orchestration-v2/ThreadManagementService.ts";
import * as McpInvocationContext from "../../McpInvocationContext.ts";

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
    "List a project's tasks with their parent rollup. Team parts carry a parentTaskId; ad-hoc work has none.",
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
  parameters: Schema.Struct(TaskCreateInput.fields),
  success: TaskMutationResult,
}).annotate(Tool.Destructive, true);

const TaskClaimTool = Tool.make("t3_task_claim", {
  ...shared,
  description:
    "Claim a backlog item for one team. A backlog item can belong to only one team; repeating the same claim is a no-op.",
  parameters: TaskClaimInput,
  success: TaskMutationResult,
}).annotate(Tool.Destructive, true);

const TaskSetStatusTool = Tool.make("t3_task_set_status", {
  ...shared,
  description:
    "Move a task to another status. A backlog item can be marked done only after every part is done and, when it requires confirmation, only after the user confirms it.",
  parameters: TaskStatusInput,
  success: TaskMutationResult,
}).annotate(Tool.Destructive, true);

const TaskAddUpdateTool = Tool.make("t3_task_add_update", {
  ...shared,
  description:
    "Record progress, a note, an artifact or a needs-you flag for a part. Setting needsUser raises the parent's Needs your decision badge until the part finishes.",
  parameters: TaskUpdateActionInput,
  success: TaskMutationResult,
}).annotate(Tool.Destructive, true);

const TaskConfirmTool = Tool.make("t3_task_confirm", {
  ...shared,
  description:
    "Confirm a backlog item whose parts are all done. Only the user may confirm; coordinators mark done directly only when the item does not require confirmation.",
  parameters: TaskConfirmInput,
  success: TaskMutationResult,
}).annotate(Tool.Destructive, true);

export const TasksToolkit = Toolkit.make(
  TaskListTool,
  TaskGetTool,
  TaskCreateTool,
  TaskClaimTool,
  TaskSetStatusTool,
  TaskAddUpdateTool,
  TaskConfirmTool,
);

import { OrchestratorMcpFailure } from "@t3tools/contracts";
import * as Schema from "effect/Schema";
import { McpSchema, Tool, Toolkit } from "effect/ai";

import * as ThreadManagementService from "../../../orchestration-v2/ThreadManagementService.ts";
import * as McpInvocationContext from "../../McpInvocationContext.ts";

// The team chat runs in the web app, which reads these calls from the caller's thread when its
// turn ends and sends each task to that member's session. The call itself only records the task.
const TeamHandoffTool = Tool.make("team_handoff", {
  description:
    "In an agent team chat, hand a task to another member. It is sent when your turn ends, and the member's reply comes back to you. Call once per member. Outside a team chat it does nothing.",
  parameters: Schema.Struct({
    to: Schema.String.check(Schema.isMinLength(1), Schema.isMaxLength(200)).annotate({
      description: "The member's name, exactly as in the team roster.",
    }),
    task: Schema.String.check(Schema.isMinLength(1), Schema.isMaxLength(20_000)).annotate({
      description:
        "Everything the member needs: the goal, the details, and what done looks like. They see only this.",
    }),
  }),
  success: Schema.Struct({
    to: Schema.String,
    task: Schema.String,
    message: Schema.String,
  }),
  failure: OrchestratorMcpFailure,
  failureMode: "return",
  dependencies: [
    McpInvocationContext.McpInvocationContext,
    ThreadManagementService.ThreadManagementService,
  ],
})
  .annotate(Tool.Title, "Hand a task to a team member")
  // It changes nothing on disk, so read-only sandboxes and plan mode may use it.
  .annotate(Tool.Readonly, true)
  .annotate(Tool.Destructive, false)
  .annotate(Tool.Idempotent, false)
  .annotate(Tool.OpenWorld, false)
  .annotate(McpSchema.EnabledWhen, McpInvocationContext.hiddenFromOutsideClients);

const TeamSilentTool = Tool.make("team_silent", {
  description:
    "In an agent team chat, keep this turn out of the chat: call it when nothing you write now needs the user, such as when you only read replies or handed out more work. What you write stays in your session; your team_handoff calls are still sent. Outside a team chat it does nothing.",
  // No `parameters`: Tool.EmptyParams serializes to the `type: "object"` schema MCP clients expect.
  success: Schema.Struct({ message: Schema.String }),
  failure: OrchestratorMcpFailure,
  failureMode: "return",
  dependencies: [
    McpInvocationContext.McpInvocationContext,
    ThreadManagementService.ThreadManagementService,
  ],
})
  .annotate(Tool.Title, "Keep this turn out of the team chat")
  .annotate(Tool.Readonly, true)
  .annotate(Tool.Destructive, false)
  .annotate(Tool.Idempotent, true)
  .annotate(Tool.OpenWorld, false)
  .annotate(McpSchema.EnabledWhen, McpInvocationContext.hiddenFromOutsideClients);

const queueDependencies = [
  McpInvocationContext.McpInvocationContext,
  ThreadManagementService.ThreadManagementService,
];

const QueueKey = Schema.String.check(Schema.isMinLength(1), Schema.isMaxLength(80)).annotate({
  description: "Your short name for the task, unique in the team's queue, e.g. `api-login`.",
});
const QueueTo = Schema.Array(
  Schema.String.check(Schema.isMinLength(1), Schema.isMaxLength(200)),
).annotate({
  description:
    "Members who may take it, by roster name. Empty or left out: any member. Name one only when the task needs that member.",
});
const QueueAfter = Schema.Array(QueueKey).annotate({
  description: "Keys of queued tasks that must be done first.",
});
const QueueTaskText = Schema.String.check(
  Schema.isMinLength(1),
  Schema.isMaxLength(20_000),
).annotate({
  description:
    "Everything the member needs: the goal, the details, and what done looks like. They see only this.",
});
const QueueReview = Schema.Boolean.annotate({
  description:
    "Wake you with its result before the work goes on, to check it. Otherwise results wake you only as the team's setting says.",
});
const QueueResult = Schema.Struct({ message: Schema.String });

const TeamQueueAddTool = Tool.make("team_queue_add", {
  description:
    "Team manager only: put tasks in the team's queue. Whenever a member is free, the team chat gives it the next task it may take: urgent ones first, then in order, once the tasks it waits for are done. The member's reply comes back to you. Use it for several tasks; for one task to a member now, use team_handoff.",
  parameters: Schema.Struct({
    tasks: Schema.Array(
      Schema.Struct({
        key: QueueKey,
        task: QueueTaskText,
        to: Schema.optional(QueueTo),
        after: Schema.optional(QueueAfter),
        urgent: Schema.optional(Schema.Boolean).annotate({
          description: "Goes before the tasks that are not urgent.",
        }),
        review: Schema.optional(QueueReview),
      }),
    ).check(Schema.isMinLength(1), Schema.isMaxLength(50)),
  }),
  success: QueueResult,
  failure: OrchestratorMcpFailure,
  failureMode: "return",
  dependencies: queueDependencies,
})
  .annotate(Tool.Title, "Queue team tasks")
  .annotate(Tool.Readonly, true)
  .annotate(Tool.Destructive, false)
  .annotate(Tool.Idempotent, false)
  .annotate(Tool.OpenWorld, false)
  .annotate(McpSchema.EnabledWhen, McpInvocationContext.hiddenFromOutsideClients);

const TeamQueueEditTool = Tool.make("team_queue_edit", {
  description:
    "Team manager only: change a task still waiting in the team's queue. Fields left out stay as they are; `to: []` lets any member take it. A task a member already took cannot be changed.",
  parameters: Schema.Struct({
    key: QueueKey,
    task: Schema.optional(QueueTaskText),
    to: Schema.optional(QueueTo),
    after: Schema.optional(QueueAfter),
    urgent: Schema.optional(Schema.Boolean),
    review: Schema.optional(QueueReview),
  }),
  success: QueueResult,
  failure: OrchestratorMcpFailure,
  failureMode: "return",
  dependencies: queueDependencies,
})
  .annotate(Tool.Title, "Change a queued team task")
  .annotate(Tool.Readonly, true)
  .annotate(Tool.Destructive, false)
  .annotate(Tool.Idempotent, false)
  .annotate(Tool.OpenWorld, false)
  .annotate(McpSchema.EnabledWhen, McpInvocationContext.hiddenFromOutsideClients);

const TeamQueueRemoveTool = Tool.make("team_queue_remove", {
  description:
    "Team manager only: take tasks that are still waiting out of the team's queue. A task a member already took is not stopped.",
  parameters: Schema.Struct({
    keys: Schema.Array(QueueKey).check(Schema.isMinLength(1), Schema.isMaxLength(50)),
  }),
  success: QueueResult,
  failure: OrchestratorMcpFailure,
  failureMode: "return",
  dependencies: queueDependencies,
})
  .annotate(Tool.Title, "Remove queued team tasks")
  .annotate(Tool.Readonly, true)
  .annotate(Tool.Destructive, false)
  .annotate(Tool.Idempotent, false)
  .annotate(Tool.OpenWorld, false)
  .annotate(McpSchema.EnabledWhen, McpInvocationContext.hiddenFromOutsideClients);

const TeamQueueSendTool = Tool.make("team_queue_send", {
  description:
    "Team manager only: give a queued task to one member next, before anything else in the queue. It starts as soon as that member is free (right away if it is).",
  parameters: Schema.Struct({
    key: QueueKey,
    to: Schema.String.check(Schema.isMinLength(1), Schema.isMaxLength(200)).annotate({
      description: "The member's name, exactly as in the team roster.",
    }),
  }),
  success: QueueResult,
  failure: OrchestratorMcpFailure,
  failureMode: "return",
  dependencies: queueDependencies,
})
  .annotate(Tool.Title, "Give a queued team task to a member next")
  .annotate(Tool.Readonly, true)
  .annotate(Tool.Destructive, false)
  .annotate(Tool.Idempotent, false)
  .annotate(Tool.OpenWorld, false)
  .annotate(McpSchema.EnabledWhen, McpInvocationContext.hiddenFromOutsideClients);

export const TeamToolkit = Toolkit.make(
  TeamHandoffTool,
  TeamSilentTool,
  TeamQueueAddTool,
  TeamQueueEditTool,
  TeamQueueRemoveTool,
  TeamQueueSendTool,
);

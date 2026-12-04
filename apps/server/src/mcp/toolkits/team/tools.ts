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

export const TeamToolkit = Toolkit.make(TeamHandoffTool);

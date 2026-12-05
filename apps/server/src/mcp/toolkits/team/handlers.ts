import * as Effect from "effect/Effect";

import * as McpToolAccess from "../../McpToolAccess.ts";
import { TeamToolkit } from "./tools.ts";

// The team chat applies queue changes when the manager's turn ends, as it does hand-offs.
const queued = (what: string) =>
  `${what} when your turn ends. The team chat gives queued tasks to free members and brings their replies back to you.`;

const handlers = {
  team_handoff: McpToolAccess.actsAsCaller((input) =>
    Effect.succeed({
      to: input.to,
      task: input.task,
      message: `Queued for ${input.to}; it is sent when your turn ends. Don't repeat the task in your reply.`,
    }),
  ),
  team_silent: McpToolAccess.actsAsCaller(() =>
    Effect.succeed({
      message: "This turn stays out of the team chat. End your turn without repeating anything.",
    }),
  ),
  team_queue_add: McpToolAccess.actsAsCaller((input) =>
    Effect.succeed({ message: queued(`${input.tasks.length} task(s) go in the queue`) }),
  ),
  team_queue_edit: McpToolAccess.actsAsCaller((input) =>
    Effect.succeed({ message: queued(`"${input.key}" changes`) }),
  ),
  team_queue_remove: McpToolAccess.actsAsCaller((input) =>
    Effect.succeed({ message: queued(`${input.keys.length} task(s) leave the queue`) }),
  ),
  team_queue_send: McpToolAccess.actsAsCaller((input) =>
    Effect.succeed({ message: queued(`"${input.key}" goes to ${input.to} next`) }),
  ),
} satisfies McpToolAccess.Handlers<typeof TeamToolkit.tools>;

export const layer = McpToolAccess.toLayer(TeamToolkit, handlers);

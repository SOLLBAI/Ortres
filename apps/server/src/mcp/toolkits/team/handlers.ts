import * as Effect from "effect/Effect";

import * as McpToolAccess from "../../McpToolAccess.ts";
import { TeamToolkit } from "./tools.ts";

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
} satisfies McpToolAccess.Handlers<typeof TeamToolkit.tools>;

export const layer = McpToolAccess.toLayer(TeamToolkit, handlers);

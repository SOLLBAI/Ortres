import type { RuntimeMode } from "@t3tools/contracts";

import type { WorkspaceAgent, WorkspaceGroup } from "./types";

/**
 * The runtime mode a member's session runs in. Execution mode is the agent-level setting;
 * runtime mode is what the provider receives, so every session start must go through this map.
 */
export type ExecutionMode = WorkspaceAgent["executionMode"];

/**
 * The access level a member actually runs with: its own explicit choice wins, a member following
 * the team takes the team's default, and the fallback is the supervised default every agent
 * starts from. Every session start goes through here so member, team and MCP-started sessions
 * all resolve the same way.
 */
export function resolveExecutionMode(
  agent: Pick<WorkspaceAgent, "executionMode" | "followsTeamAccess">,
  group: Pick<WorkspaceGroup, "defaultExecutionMode"> | null | undefined,
): ExecutionMode {
  if (agent.followsTeamAccess === true && group?.defaultExecutionMode !== undefined) {
    return group.defaultExecutionMode;
  }
  return agent.executionMode;
}

export function runtimeModeForExecutionMode(executionMode: ExecutionMode): RuntimeMode {
  switch (executionMode) {
    case "manual":
      return "approval-required";
    case "supervised":
      return "auto-accept-edits";
    case "autonomous":
      return "full-access";
  }
}

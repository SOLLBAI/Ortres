import type { RuntimeMode } from "@t3tools/contracts";

import type { ExecutionMode } from "./types";

/** What a member runs in when neither it nor its team has picked a mode. */
export const DEFAULT_EXECUTION_MODE: ExecutionMode = "supervised";

type AgentModeInfo = {
  readonly executionMode?: ExecutionMode | undefined;
  readonly executionModeSource?: "member" | "team" | undefined;
};
type TeamModeInfo = { readonly executionMode?: ExecutionMode | undefined };

/**
 * The runtime mode a member's session runs in. Execution mode is the agent-level setting;
 * runtime mode is what the provider receives, so every session start must go through this map.
 */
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

/** The access mode a member really runs in: its own choice, else the team's, else the default. */
export function resolveExecutionMode(
  agent: AgentModeInfo,
  group: TeamModeInfo | null | undefined,
): ExecutionMode {
  if (agent.executionModeSource === "team") {
    return group?.executionMode ?? DEFAULT_EXECUTION_MODE;
  }
  return agent.executionMode ?? group?.executionMode ?? DEFAULT_EXECUTION_MODE;
}

/** Whether a member follows its team's mode rather than owning one. */
export function followsTeamExecutionMode(
  agent: AgentModeInfo,
  group: TeamModeInfo | null | undefined,
): boolean {
  return group != null && agent.executionModeSource === "team";
}

/**
 * What the team's mode menu shows: the mode every member resolves to, or `mixed` when they
 * differ. An empty team falls back to the team's stored value.
 */
export function teamExecutionMode(
  members: ReadonlyArray<AgentModeInfo>,
  group: TeamModeInfo,
): ExecutionMode | "mixed" {
  if (members.length === 0) return group.executionMode ?? DEFAULT_EXECUTION_MODE;
  const first = resolveExecutionMode(members[0]!, group);
  return members.every((member) => resolveExecutionMode(member, group) === first) ? first : "mixed";
}

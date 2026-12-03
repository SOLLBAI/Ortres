import type { AgentsWorkspaceState, WorkspaceAgent, WorkspaceGroup } from "./types";
import { enforceTeamManagers } from "./teamManager";
import { newId } from "./workspaceData";

export function addTeamToState(
  current: AgentsWorkspaceState,
  group: WorkspaceGroup,
  agents: ReadonlyArray<WorkspaceAgent>,
  leaderId: string,
): AgentsWorkspaceState {
  // A double submit or a retried save must not append the same team twice.
  if (current.groups.some((existing) => existing.id === group.id)) return current;
  return enforceTeamManagers({
    ...current,
    groups: [...current.groups, group],
    agents: [...current.agents, ...agents.map((agent) => ({ ...agent, groupId: group.id }))],
    edges: [
      ...current.edges,
      ...agents
        .filter((agent) => agent.id !== leaderId)
        .map((agent) => ({
          id: newId(),
          source: leaderId,
          target: agent.id,
          kind: "delegation" as const,
          condition: "always" as const,
        })),
    ],
    updatedAt: new Date().toISOString(),
  });
}

import { useEffect, useSyncExternalStore } from "react";

import { agentsWorkspaceProjectKey } from "../agentsWorkspace/agentsProjectSelection";
import { isAgentInDeletedGroup } from "../agentsWorkspace/teamDeletion";
import { teamRuntimeRegistry } from "../agentsWorkspace/teamRuntimeRegistry";
import type { AgentsWorkspaceState } from "../agentsWorkspace/types";

export interface AssignableAgent {
  readonly id: string;
  readonly name: string;
  readonly role: string;
  /** The team the agent belongs to, or null for a standalone agent. */
  readonly teamName: string | null;
}

/** A project's assignable names: live agents and team members, one entry per name. */
export function assignableAgentsFromWorkspace(
  state: Pick<AgentsWorkspaceState, "agents" | "groups">,
): ReadonlyArray<AssignableAgent> {
  const teamNames = new Map(
    state.groups
      .filter((group) => group.deletedAt === undefined)
      .map((group) => [group.id, group.name]),
  );
  const seen = new Set<string>();
  return state.agents.flatMap((agent) => {
    const name = agent.name.trim();
    if (name.length === 0 || seen.has(name) || isAgentInDeletedGroup(state, agent)) return [];
    seen.add(name);
    return [
      {
        id: agent.id,
        name,
        role: agent.role,
        teamName: agent.groupId === null ? null : (teamNames.get(agent.groupId) ?? null),
      },
    ];
  });
}

/**
 * The project's agents and team members, as names the user can assign tasks to. The app-level
 * team runtime owns the roster, so retaining it here keeps the picker current even when the
 * Agents page is closed.
 */
export function useProjectAssignableAgents(project: {
  readonly environmentId: string;
  readonly id: string;
}): ReadonlyArray<AssignableAgent> {
  const key = agentsWorkspaceProjectKey(project);
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- starts the app-level team runtime so its roster is available outside the Agents page
  useEffect(() => teamRuntimeRegistry.retain(key), [key]);
  const workspace = useSyncExternalStore(teamRuntimeRegistry.subscribe, () =>
    teamRuntimeRegistry.workspace(key),
  );

  return workspace === null ? [] : assignableAgentsFromWorkspace(workspace.state);
}
